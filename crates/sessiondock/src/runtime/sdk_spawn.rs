//! Capture the initiator while a direct local SDK request is alive.
//! The caller can report a new native thread even after its CLI has exited.
use super::procscan::{SessionRow, parse_created};
use crate::{
    error::ApiError,
    metadata::{MetadataError, MetadataStore, NestParent, Reporter, SshLaunch, ThreadDecision},
    state::AppState,
};
use axum::http::StatusCode;
use process_links::{Process, linux};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
    sync::Arc,
    time::Duration,
};

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct CreateContext {
    pub initiator: Option<Initiator>,
    pub continuation: Option<crate::metadata::Predecessor>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub(crate) enum Initiator {
    Resolved {
        parent: NestParent,
        identities: Vec<((String, String), String)>,
    },
    Ssh(SshLaunch),
}

pub(crate) async fn capture(
    state: &AppState,
    peer: Option<SocketAddr>,
) -> Result<Option<Initiator>, ApiError> {
    let Some(peer) = peer.filter(|p| p.ip().is_loopback()) else {
        return Ok(None);
    };
    if state.proc_scan.is_none() {
        return Ok(None);
    }
    let Ok(document) = state.reader.run(|store| store.list(true)).await else {
        return Ok(None);
    };
    capture_from_rows(state, peer, SessionRow::from_list(&document).into()).await
}

async fn capture_from_rows(
    state: &AppState,
    peer: SocketAddr,
    rows: Arc<[SessionRow]>,
) -> Result<Option<Initiator>, ApiError> {
    let Some(scanner) = state.proc_scan.clone() else {
        return Ok(None);
    };
    let root = scanner.root().to_path_buf();
    // Anchor runtime lookups to the process tree observed for this live socket.
    let caller = tokio::task::spawn_blocking(move || {
        let snapshot = linux::collect(scanner.root());
        let owners = linux::local_socket_owners(scanner.root(), peer, &snapshot);
        let [owner] = owners.as_slice() else {
            return None;
        };
        let scan = scanner.scan_blocking();
        Some((snapshot, owner.clone(), scan))
    })
    .await
    .ok()
    .flatten();
    let Some((snapshot, owner, scan)) = caller else {
        return Ok(None);
    };
    // Start above the socket owner: the sessiondock operator command is a
    // client here, even though its executable name also identifies a host.
    // Dedicated SDKs verify ownership through checkpoints and live host status.
    let inside_sdkhost = snapshot
        .entries
        .get(&owner.pid)
        .is_some_and(|entry| scan.tree.is_sdkhost_descendant(entry.parent));
    let sdk_owners = if inside_sdkhost {
        state.native_sdks.resource_process_owners(&rows).await
    } else {
        Vec::new()
    };
    let observation_root = root.clone();
    let observed = tokio::task::spawn_blocking(move || {
        let owned = scan.attribution_processes(&rows);
        let mut by_pid: BTreeMap<_, _> = owned
            .iter()
            .flat_map(|(uid, pids)| {
                pids.iter()
                    .filter(|pid| **pid > 0)
                    .map(move |pid| (*pid as u32, uid))
            })
            .collect();
        for (uid, process) in &sdk_owners {
            if snapshot.entries.get(&process.pid).is_some_and(|entry| {
                entry.process == *process && same_process(&observation_root, process)
            }) {
                by_pid.insert(process.pid, uid);
            }
        }
        let by_key: BTreeMap<_, _> = rows
            .iter()
            .map(|r| ((r.source.clone(), r.sid.to_ascii_lowercase()), r))
            .collect();
        let stale = linux::launcher_identities(&snapshot, owner.pid, |e| {
            by_pid.contains_key(&e.process.pid)
        });
        let mut pid = owner.pid;
        let mut seen = BTreeSet::new();
        let mut parent = None;
        let mut lineage = Vec::new();
        let mut connection = None;
        while pid > 1 && seen.insert(pid) {
            // The current-UID snapshot ends at the privileged sshd monitor.
            // Keep the observable lineage for the coordinator to verify.
            let Some(entry) = snapshot.entries.get(&pid) else {
                break;
            };
            if entry.shared_parent {
                break;
            }
            lineage.push(entry.process.clone());
            if connection.is_none() {
                connection = entry.connection.clone();
            }
            parent = by_pid
                .get(&pid)
                .and_then(|uid| rows.iter().find(|r| r.uid.as_str() == uid.as_str()))
                .or_else(|| {
                    entry
                        .identities
                        .iter()
                        .filter(|key| !stale.contains(key))
                        .find_map(|key| by_key.get(key).copied())
                });
            if parent.is_some() {
                break;
            }
            pid = entry.parent;
        }

        if !same_process(&observation_root, &owner) {
            return None;
        }
        Some((
            parent.map(|parent| NestParent {
                binding: None,
                node_id: None,
                source: parent.source.clone(),
                sid: parent.sid.clone(),
            }),
            lineage,
            connection.zip(snapshot.entries.get(&owner.pid).map(|e| e.started_at)),
            snapshot.boot_id,
            rows.iter()
                .map(|r| ((r.source.clone(), r.sid.clone()), r.uid.clone()))
                .collect(),
        ))
    })
    .await
    .ok()
    .flatten();
    let Some((parent, lineage, ssh, boot_id, identities)) = observed else {
        return Ok(None);
    };
    if let Some(parent) = parent {
        return Ok(Some(Initiator::Resolved { parent, identities }));
    }
    let (Some((connection, started_at)), Some(node_id), Some(caller)) =
        (ssh, state.local_node_id.as_deref(), lineage.first())
    else {
        return Ok(None);
    };
    if boot_id.is_empty() {
        return Ok(None);
    }
    // A short SSH dispatcher stays alive waiting for this HTTP reply. Give
    // the existing fleet coordinator time to observe both socket endpoints;
    // never turn SSH_CONNECTION alone into a session identity.
    let mut connection_at = None;
    let parent = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let caller = lineage.first()?;
            if !same_process(&root, caller) {
                return None;
            }
            if let Ok(report) = super::process_links::report(state).await
                && report.boot_id == boot_id
                && report.supported
            {
                if let Some(at) = report
                    .incoming
                    .iter()
                    .find(|i| i.process == *caller && i.connection == connection)
                    .and_then(|i| i.connection_at)
                {
                    connection_at = Some(at);
                }
                for process in &lineage {
                    if let Some(binding) = report.bindings.iter().find(|b| b.process == *process)
                        && Some(binding.session.node_id.as_str()) != state.local_node_id.as_deref()
                        && same_process(&root, caller)
                        && same_process(&root, process)
                    {
                        return Some(NestParent {
                            binding: None,
                            node_id: Some(binding.session.node_id.clone()),
                            source: binding.session.source.clone(),
                            sid: binding.session.sid.clone(),
                        });
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .ok()
    .flatten();
    Ok(Some(match parent {
        Some(parent) => Initiator::Resolved { parent, identities },
        None => Initiator::Ssh(SshLaunch {
            caller: process_links::ProcessKey {
                node_id: node_id.to_owned(),
                boot_id,
                process: caller.clone(),
            },
            connection,
            started_at,
            connection_at,
        }),
    }))
}

fn same_process(root: &std::path::Path, process: &Process) -> bool {
    linux::identity(root, process.pid).is_some_and(|(current, _)| current == *process)
}

#[derive(serde::Serialize)]
pub struct ExternalLaunchReport {
    recorded: Vec<String>,
    pending: Vec<String>,
    skipped: Vec<String>,
}

/// The dispatcher supplies the exact IDs from new SDK threads' start events.
/// Native inventory verifies their identity; the request socket identifies
/// the dispatcher independently of the lifetime of any child process.
pub async fn record_external(
    state: &AppState,
    peer: SocketAddr,
    thread_ids: BTreeSet<String>,
) -> Result<ExternalLaunchReport, ApiError> {
    let metadata = state.metadata.clone().ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "metadata_disabled",
            "此机器未启用会话元数据",
        )
    })?;
    let document = state.reader.run(|store| store.list(true)).await?;
    let rows: Arc<[SessionRow]> = SessionRow::from_list(&document).into();
    let identity_error = || {
        ApiError::new(
            StatusCode::CONFLICT,
            "sdk_launch_parent_unknown",
            "无法从分发器进程确认本机发起会话",
        )
    };
    let Some(Initiator::Resolved { parent, .. }) =
        capture_from_rows(state, peer, rows.clone()).await?
    else {
        return Err(identity_error());
    };
    if parent.node_id.is_some() {
        return Err(identity_error());
    }
    let mut owners = rows
        .iter()
        .filter(|row| row.source == parent.source && row.sid == parent.sid);
    let owner = owners
        .next()
        .filter(|_| owners.next().is_none())
        .ok_or_else(identity_error)?;
    let reporter = Reporter {
        uid: owner.uid.clone(),
        created: parse_created(&owner.created).ok_or_else(identity_error)?,
        parent,
    };
    let before = metadata.snapshot().revision();
    let result = resolve_reported_threads(&metadata, &rows, Some((&thread_ids, &reporter)))?;
    if before != metadata.snapshot().revision() {
        state.ui_events.publish_sessions();
    }
    Ok(result)
}

/// Use the same identity, chronology and explicit-decision checks whether
/// native history is visible during the report or only after a restart.
pub(crate) fn resolve_reported_threads(
    metadata: &MetadataStore,
    rows: &[SessionRow],
    report: Option<(&BTreeSet<String>, &Reporter)>,
) -> Result<ExternalLaunchReport, MetadataError> {
    let continued: BTreeSet<_> = rows
        .iter()
        .filter_map(|r| r.continued_in.as_deref())
        .collect();
    let mut unique = BTreeMap::new();
    for row in rows {
        unique
            .entry((row.source.as_str(), row.sid.as_str()))
            .and_modify(|r| *r = None)
            .or_insert(Some(row));
    }
    let identities = unique
        .iter()
        .filter_map(|((source, sid), r)| {
            r.map(|r| ((source.to_string(), sid.to_string()), r.uid.clone()))
        })
        .collect();
    let decide = |sid: &str, reporter: Option<&Reporter>| {
        let Some(child) = unique.get(&("codex", sid)) else {
            return ThreadDecision::Pending;
        };
        let Some(child) = child else {
            return ThreadDecision::Skip;
        };
        let Some(owner) = reporter else {
            // Conflicting dispatcher reports cannot be disambiguated by replaying just one.
            return ThreadDecision::Conflict(child.uid.clone());
        };
        let Some(parent) = unique.get(&(owner.parent.source.as_str(), owner.parent.sid.as_str()))
        else {
            return ThreadDecision::Pending;
        };
        if parent.is_some_and(|p| p.uid == owner.uid)
            && child.uid != owner.uid
            && child.forked_from_id.is_empty()
            && !continued.contains(child.uid.as_str())
            && parse_created(&child.created).is_some_and(|t| t >= owner.created)
        {
            ThreadDecision::Attach(child.uid.clone())
        } else {
            ThreadDecision::Skip
        }
    };
    let after = metadata.apply_thread_report(report, &identities, decide)?;
    let mut result = ExternalLaunchReport {
        recorded: vec![],
        pending: vec![],
        skipped: vec![],
    };
    if let Some((ids, owner)) = report {
        for sid in ids {
            if after.reported_threads().contains_key(sid) {
                result.pending.push(sid.clone());
            } else if let ThreadDecision::Attach(uid) = decide(sid, Some(owner))
                && after.nest_parent(&uid) == Some(&owner.parent)
            {
                result.recorded.push(sid.clone());
            } else {
                result.skipped.push(sid.clone());
            }
        }
    }
    Ok(result)
}

pub(crate) fn record_create_context(
    store: Option<&MetadataStore>,
    row: &serde_json::Value,
    context: CreateContext,
) -> Result<bool, ApiError> {
    let uid = row["uid"].as_str().ok_or_else(|| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "native_sdk_identity",
            "创建回执缺少会话身份",
        )
    })?;
    let mut changed = false;
    if let (Some(store), Some(edge)) = (store, context.continuation) {
        let before = store.snapshot();
        changed = !Arc::ptr_eq(&before, &store.initialize_continuation(uid, edge)?);
    }
    Ok(record_metadata(
        store,
        uid,
        row["source"].as_str().unwrap_or_default(),
        row["sid"].as_str().unwrap_or_default(),
        context.initiator,
    )? || changed)
}

pub(crate) fn record_metadata(
    store: Option<&crate::metadata::MetadataStore>,
    uid: &str,
    source: &str,
    sid: &str,
    initiator: Option<Initiator>,
) -> Result<bool, ApiError> {
    if let Some(store) = store {
        let previous = store.snapshot();
        let updated = match initiator {
            Some(Initiator::Resolved {
                parent,
                mut identities,
            }) => {
                identities.push(((source.to_owned(), sid.to_owned()), uid.to_owned()));
                store.initialize_nest_parents(
                    &[(uid.to_owned(), parent)],
                    &identities.into_iter().collect(),
                )?
            }
            Some(Initiator::Ssh(launch)) => {
                let updated = store.reserve_ssh_launch(uid, &launch)?;
                if !Arc::ptr_eq(&previous, &updated) {
                    crate::log::transition(
                        "info",
                        "sdk.launch_pending",
                        serde_json::json!({"uid":uid,"source":source,"sid":sid,"caller":launch.caller}),
                    );
                }
                updated
            }
            None => store.initialize_nest_decision(uid)?,
        };
        return Ok(!std::sync::Arc::ptr_eq(&previous, &updated));
    }
    Ok(false)
}
