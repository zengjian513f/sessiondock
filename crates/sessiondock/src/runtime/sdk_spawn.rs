//! Capture the initiator while a direct local SDK request is alive.
//! The caller can report a new native thread even after its CLI has exited.
use super::procscan::{SessionRow, parse_created};
use crate::{error::ApiError, metadata::NestParent, state::AppState};
use axum::http::StatusCode;
use process_links::{Process, linux};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
    sync::Arc,
    time::Duration,
};

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Initiator {
    parent: NestParent,
    identities: Vec<((String, String), String)>,
}

pub async fn capture(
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
    // The CLI scan skips sdkhost trees. Dedicated SDKs independently verify
    // ownership through their native session checkpoints and live host status.
    let sdk_owners = if scan.tree.is_sdkhost_descendant(owner.pid) {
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
        let mut ssh = false;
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
            ssh |= entry.connection.is_some();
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
            ssh,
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
    let parent = if parent.is_some() {
        parent
    } else if ssh && state.local_node_id.is_some() {
        // A short SSH dispatcher stays alive waiting for this HTTP reply. Give
        // the existing fleet coordinator time to observe both socket endpoints;
        // never turn SSH_CONNECTION alone into a session identity.
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let caller = lineage.first()?;
                if !same_process(&root, caller) {
                    return None;
                }
                if let Ok(report) = super::process_links::report(state).await
                    && report.boot_id == boot_id
                    && report.supported
                {
                    for process in &lineage {
                        if let Some(binding) =
                            report.bindings.iter().find(|b| b.process == *process)
                            && Some(binding.session.node_id.as_str())
                                != state.local_node_id.as_deref()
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
        .flatten()
    } else {
        None
    };
    Ok(parent.map(|parent| Initiator { parent, identities }))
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
    let initiator = capture_from_rows(state, peer, rows.clone())
        .await?
        .filter(|initiator| initiator.parent.node_id.is_none())
        .ok_or_else(identity_error)?;
    let parent = initiator.parent;
    let mut parent_rows = rows
        .iter()
        .filter(|row| row.source == parent.source && row.sid == parent.sid);
    let parent_created = parent_rows
        .next()
        .and_then(|row| parse_created(&row.created))
        .filter(|_| parent_rows.next().is_none())
        .ok_or_else(identity_error)?;
    let continued: BTreeSet<_> = rows
        .iter()
        .filter_map(|row| row.continued_in.as_deref())
        .collect();
    let mut children = BTreeMap::new();
    for row in rows
        .iter()
        .filter(|row| row.source == "codex" && thread_ids.contains(&row.sid))
    {
        children
            .entry(row.sid.as_str())
            .and_modify(|entry| *entry = None)
            .or_insert(Some(row));
    }
    let mut report = ExternalLaunchReport {
        recorded: Vec::new(),
        pending: Vec::new(),
        skipped: Vec::new(),
    };
    let mut accepted = Vec::new();
    let mut updates = Vec::new();
    for sid in thread_ids {
        match children.get(sid.as_str()) {
            Some(Some(row))
                if !(row.source == parent.source && row.sid == parent.sid)
                    && row.forked_from_id.is_empty()
                    && !continued.contains(row.uid.as_str())
                    && parse_created(&row.created)
                        .is_some_and(|created| created >= parent_created) =>
            {
                accepted.push((sid, row.uid.as_str()));
                updates.push((row.uid.clone(), parent.clone()));
            }
            Some(_) => report.skipped.push(sid),
            None => report.pending.push(sid),
        }
    }
    let identities = initiator.identities.into_iter().collect();
    let before = metadata.snapshot();
    let after = metadata.initialize_nest_parents(&updates, &identities)?;
    if !Arc::ptr_eq(&before, &after) {
        state.ui_events.publish_sessions();
    }
    for (sid, uid) in accepted {
        if after.nest_parent(uid).is_some_and(|existing| {
            existing.source == parent.source
                && existing.sid == parent.sid
                && existing.node_id.is_none()
        }) {
            report.recorded.push(sid);
        } else {
            report.skipped.push(sid);
        }
    }
    Ok(report)
}

pub fn record(
    state: &AppState,
    uid: &str,
    source: &str,
    sid: &str,
    initiator: Option<Initiator>,
) -> Result<(), ApiError> {
    if record_metadata(state.metadata.as_deref(), uid, source, sid, initiator)? {
        state.ui_events.publish_sessions();
    }
    state.reader.store.invalidate_inventory();
    Ok(())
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
        let updated = if let Some(mut initiator) = initiator {
            initiator
                .identities
                .push(((source.to_owned(), sid.to_owned()), uid.to_owned()));
            store.initialize_nest_parents(
                &[(uid.to_owned(), initiator.parent)],
                &initiator.identities.into_iter().collect(),
            )?
        } else {
            store.initialize_nest_decision(uid)?
        };
        return Ok(!std::sync::Arc::ptr_eq(&previous, &updated));
    }
    Ok(false)
}
