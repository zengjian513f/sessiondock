//! Initialize the single sidebar parent from an observed local CLI launch.
//! Native file ownership identifies the child; inherited session IDs or an
//! owning CLI ancestor identify its initiator, including detached dispatchers.
//! Explicit attachment/detachment wins permanently. No native history is edited.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use indexmap::IndexMap;

use super::procscan::{ANCESTRY_DEPTH, SPAWN_ENV, Scan, SessionRow, resolve_path};
use crate::{
    metadata::{MetadataError, MetadataStore, NestParent},
    state::AppState,
};

/// Every possible spawner uid along the chain.
fn spawn_candidates(
    scan: &Scan,
    pid: u32,
    uid: &str,
    by_key: &HashMap<(&str, &str), &str>,
    pid_owner: &HashMap<u32, &str>,
) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut current = pid;
    for _ in 0..ANCESTRY_DEPTH {
        if current != pid
            && let Some(&owner) = pid_owner.get(&current)
            && owner != uid
        {
            found.insert(owner.to_owned());
        }
        let Some(parent) = scan.tree.parent(current) else {
            break;
        };
        // The tmux server is shared by every session: its environment says
        // nothing about one of them and nothing above it can either.
        if parent.name.starts_with("tmux") {
            break;
        }
        let env = scan.tree.spawn_env(current);
        for (key, family) in SPAWN_ENV {
            if let Some(raw_val) = env.get(key) {
                let found_owner = if raw_val.bytes().all(|b| !b.is_ascii_uppercase()) {
                    by_key.get(&(family, raw_val.as_str())).copied()
                } else {
                    let lower = raw_val.to_ascii_lowercase();
                    by_key.get(&(family, lower.as_str())).copied()
                };
                if let Some(owner) = found_owner
                    && owner != uid
                {
                    found.insert(owner.to_owned());
                }
            }
        }
        if let Some(claude_pid) = env
            .get("CLAUDE_PID")
            .and_then(|value| value.parse::<u32>().ok())
            && let Some(&owner) = pid_owner.get(&claude_pid)
            && owner != uid
        {
            found.insert(owner.to_owned());
        }
        if parent.ppid <= 1 || parent.ppid == current {
            break;
        }
        current = parent.ppid;
    }
    found
}

// Process ancestry describes a launch/resume, not necessarily session creation.
// In particular an inherited identity must never make a newer session the
// creator of an older one. Existing display cycles are checked under the metadata writer lock.
fn newer_than_child(parent: &SessionRow, child: &SessionRow) -> bool {
    matches!((parent.created_ts(), child.created_ts()),
        (Some(parent), Some(child)) if parent > child)
}

/// `{uid: {source, sid}}` without a per-scan memo
/// for every owned session whose chain names another listed session.
/// `sdk_owners` supplies verified `(uid, pid)` pairs for SDK-hosted CLIs so
/// nested headless CLIs launched under `sdkhost` inherit their SDK parent.
fn spawn_parents_where(
    scan: &Scan,
    sessions: &[SessionRow],
    owned: &IndexMap<String, Vec<i64>>,
    sdk_owners: &[(String, u32)],
    mut allow_child: impl FnMut(&str) -> bool,
) -> BTreeMap<String, NestParent> {
    let mut pending_owned: Vec<(&String, &Vec<i64>)> = owned
        .iter()
        .filter(|(uid, pids)| pids.iter().any(|pid| *pid > 0) && allow_child(uid))
        .collect();
    let pending_opencode: Vec<&SessionRow> = if scan.opencode.is_empty() {
        Vec::new()
    } else {
        sessions
            .iter()
            .filter(|row| {
                row.source == "opencode"
                    && row.cwd.is_some()
                    && allow_child(&row.uid)
                    && row.created_ts().is_some_and(|created| {
                        scan.opencode
                            .values()
                            .any(|process| process.started <= created + OPENCODE_BIRTH_SLACK)
                    })
            })
            .collect()
    };
    if pending_owned.is_empty() && pending_opencode.is_empty() {
        return BTreeMap::new();
    }
    let rows: HashMap<&str, &SessionRow> = sessions
        .iter()
        .map(|session| (session.uid.as_str(), session))
        .collect();
    if !pending_owned.is_empty() {
        let continued_targets: std::collections::HashSet<&str> = sessions
            .iter()
            .filter_map(|row| row.continued_in.as_deref())
            .collect();
        pending_owned.retain(|(uid, pids)| {
            let Some(&row) = rows.get(uid.as_str()) else {
                return false;
            };
            if continued_targets.contains(uid.as_str()) {
                return false;
            }
            // A later resume is a new process, not a newly created session.
            !matches!(
                (row.created_ts(), scan.started_at(pids)),
                (Some(created), Some(started)) if created + 1.0 < started
            )
        });
    }
    if pending_owned.is_empty() && pending_opencode.is_empty() {
        return BTreeMap::new();
    }
    let by_key: HashMap<(&str, &str), &str> = sessions
        .iter()
        .filter(|session| !session.sid.is_empty())
        .map(|session| {
            (
                (session.source.as_str(), session.sid_lower()),
                session.uid.as_str(),
            )
        })
        .collect();
    let mut pid_owner: HashMap<u32, &str> = HashMap::new();
    for (uid, pid) in sdk_owners {
        if *pid > 0 {
            pid_owner.insert(*pid, uid.as_str());
        }
    }
    for (uid, pids) in owned {
        for pid in pids.iter().filter(|pid| **pid > 0) {
            pid_owner.insert(pid.unsigned_abs() as u32, uid.as_str());
        }
    }
    let mut found = BTreeMap::new();
    for (uid, pids) in pending_owned {
        let mut candidates = BTreeSet::new();
        for pid in pids.iter().filter(|pid| **pid > 0) {
            candidates.extend(spawn_candidates(
                scan,
                pid.unsigned_abs() as u32,
                uid,
                &by_key,
                &pid_owner,
            ));
        }
        candidates.remove(uid);
        let Some(parent) = latest_parent(&candidates, &rows, rows[uid.as_str()]) else {
            continue;
        };
        found.insert(
            uid.clone(),
            NestParent {
                binding: None,
                node_id: None,
                source: parent.source.clone(),
                sid: parent.sid.clone(),
            },
        );
    }
    for child in pending_opencode {
        if found.contains_key(&child.uid) {
            continue;
        }
        if let Some(parent) = opencode_parent(scan, child, &rows, &by_key, &pid_owner) {
            found.insert(
                child.uid.clone(),
                NestParent {
                    binding: None,
                    node_id: None,
                    source: parent.source.clone(),
                    sid: parent.sid.clone(),
                },
            );
        }
    }
    found
}

/// The most recently created listed candidate that is not younger than `child`.
fn latest_parent<'a>(
    candidates: &BTreeSet<String>,
    rows: &HashMap<&str, &'a SessionRow>,
    child: &SessionRow,
) -> Option<&'a SessionRow> {
    candidates
        .iter()
        .filter_map(|candidate| rows.get(candidate.as_str()).copied())
        .filter(|parent| !newer_than_child(parent, child))
        .max_by(|a, b| a.created.cmp(&b.created).then_with(|| a.uid.cmp(&b.uid)))
}

/// Seconds a session's recorded birth may precede its process's start tick.
const OPENCODE_BIRTH_SLACK: f64 = 1.0;

/// OpenCode (`opencode run` from a tool shell) exposes no session id on its
/// command line or in its open files, so a top-level session is paired with the
/// OpenCode processes that were already running in its directory when it was
/// created. Every such process must lead to the same spawner; a process with
/// none (a user's own TUI there) or a different one leaves the row a root. A
/// native subagent child (`parent_id`) is not an external top-level launch.
fn opencode_parent<'a>(
    scan: &Scan,
    child: &SessionRow,
    rows: &HashMap<&str, &'a SessionRow>,
    by_key: &HashMap<(&str, &str), &str>,
    pid_owner: &HashMap<u32, &str>,
) -> Option<&'a SessionRow> {
    if scan.opencode.is_empty() {
        return None;
    }
    let raw_cwd = child.cwd.as_deref()?;
    let created = child.created_ts()?;
    if !scan
        .opencode
        .values()
        .any(|process| process.started <= created + OPENCODE_BIRTH_SLACK)
    {
        return None;
    }
    let cwd = resolve_path(raw_cwd);
    let mut chosen: Option<&SessionRow> = None;
    let mut matched = false;
    for (pid, process) in &scan.opencode {
        if process.cwd != cwd || process.started > created + OPENCODE_BIRTH_SLACK {
            continue;
        }
        let candidates = spawn_candidates(scan, *pid, &child.uid, by_key, pid_owner);
        let parent = latest_parent(&candidates, rows, child)?;
        if chosen.is_some_and(|known| known.uid != parent.uid) {
            return None;
        }
        chosen = Some(parent);
        matched = true;
    }
    if !matched || opencode_subagent(child) {
        return None;
    }
    chosen
}

fn opencode_subagent(child: &SessionRow) -> bool {
    let Ok(text) = std::fs::read_to_string(std::path::Path::new(&child.path).join("summary.json"))
    else {
        return true;
    };
    let Ok(summary) = serde_json::from_str::<serde_json::Value>(&text) else {
        return true;
    };
    summary["session"]["parent_id"]
        .as_str()
        .is_some_and(|parent| !parent.is_empty())
}

fn has_sdkhost_child(scan: &Scan, owned: &IndexMap<String, Vec<i64>>) -> bool {
    let owned_pids = owned
        .values()
        .flatten()
        .filter(|pid| **pid > 0)
        .map(|pid| pid.unsigned_abs() as u32);
    // OpenCode runs without a SID enter spawn discovery through cwd and birth
    // time, so their ancestry needs SDK ownership even without an owned PID.
    owned_pids
        .chain(scan.opencode.keys().copied())
        .any(|pid| scan.tree.is_sdkhost_descendant(pid))
}

pub fn sdk_parent_owners(
    handle: &tokio::runtime::Handle,
    native_sdks: &crate::native_sdk::NativeSdks,
    scan: &Scan,
    sessions: &[SessionRow],
    owned: &IndexMap<String, Vec<i64>>,
) -> Vec<(String, u32)> {
    if !has_sdkhost_child(scan, owned) {
        return Vec::new();
    }
    handle
        .block_on(native_sdks.resource_process_owners(sessions))
        .into_iter()
        .map(|(uid, process)| (uid, process.pid))
        .collect()
}

fn can_initialize_nest_parent(snapshot: &crate::metadata::MetadataSnapshot, uid: &str) -> bool {
    snapshot.nest_initialized(uid) != Some(true) && snapshot.nest_parent(uid).is_none()
}

pub(crate) fn has_pending_discovery(
    snapshot: &crate::metadata::MetadataSnapshot,
    scan: &Scan,
    sessions: &[SessionRow],
    owned: &IndexMap<String, Vec<i64>>,
) -> bool {
    if owned.iter().any(|(uid, pids)| {
        pids.iter().any(|pid| *pid > 0) && can_initialize_nest_parent(snapshot, uid)
    }) {
        return true;
    }
    if scan.opencode.is_empty() {
        return false;
    }
    sessions.iter().any(|row| {
        row.source == "opencode"
            && row.cwd.is_some()
            && can_initialize_nest_parent(snapshot, &row.uid)
            && row.created_ts().is_some_and(|created| {
                scan.opencode
                    .values()
                    .any(|process| process.started <= created + OPENCODE_BIRTH_SLACK)
            })
    })
}

/// Save only previously undecided attachments. The metadata lock rechecks the
/// decision so a concurrent user detach cannot be overwritten by this scan.
pub fn record(
    metadata: &MetadataStore,
    scan: &Scan,
    sessions: &[SessionRow],
    owned: &IndexMap<String, Vec<i64>>,
    sdk_owners: &[(String, u32)],
) -> Result<(), MetadataError> {
    let mut snapshot = metadata.snapshot();
    let mut refreshed = false;
    if !snapshot.reported_threads().is_empty() {
        super::sdk_spawn::resolve_reported_threads(metadata, sessions, None)?;
        refreshed = true;
    }
    if snapshot.has_uninitialized_local_nest_parents() {
        let by_key: HashMap<_, _> = sessions
            .iter()
            .map(|row| ((row.source.as_str(), row.sid.as_str()), row))
            .collect();
        let invalid: Vec<_> = sessions
            .iter()
            .filter_map(|child| {
                if snapshot.nest_initialized(&child.uid) != Some(false) {
                    return None;
                }
                let parent = snapshot.nest_parent(&child.uid)?;
                if parent.node_id.is_some() {
                    return None;
                }
                let row = by_key.get(&(parent.source.as_str(), parent.sid.as_str()))?;
                (newer_than_child(row, child)
                    || row.continued_in.as_deref() == Some(child.uid.as_str()))
                .then(|| (child.uid.clone(), parent.clone()))
            })
            .collect();
        if !invalid.is_empty() {
            metadata.discard_invalid_initial_nest_parents(&invalid)?;
            refreshed = true;
        }
    }
    if refreshed {
        snapshot = metadata.snapshot();
    }
    let found: Vec<_> = spawn_parents_where(scan, sessions, owned, sdk_owners, |uid| {
        can_initialize_nest_parent(&snapshot, uid)
    })
    .into_iter()
    .collect();
    if !found.is_empty() && snapshot.needs_initial_nest_parents(&found)? {
        let identities = sessions
            .iter()
            .map(|row| ((row.source.clone(), row.sid.clone()), row.uid.clone()))
            .collect();
        metadata.initialize_nest_parents(&found, &identities)?;
    }
    Ok(())
}

/// The first HTTP publication of new identities must use current process
/// evidence, even if /api/live cached a scan before their CLI was launched.
/// Called on the blocking reader with the inventory that will be signed.
pub fn prepare_list(
    scanner: &super::procscan::ProcScanner,
    metadata: &MetadataStore,
    native_sdks: &crate::native_sdk::NativeSdks,
    handle: &tokio::runtime::Handle,
    rows: &[serde_json::Value],
) -> Result<(), MetadataError> {
    let sessions: Vec<_> = rows.iter().filter_map(SessionRow::from_value).collect();
    let scan = scanner.scan_blocking();
    let active = scan.active_processes(&sessions);
    let meta_snapshot = metadata.snapshot();
    let pending_discovery = has_pending_discovery(&meta_snapshot, &scan, &sessions, &active.owned);
    let has_uninitialized = meta_snapshot.has_uninitialized_local_nest_parents();
    if !pending_discovery && !has_uninitialized && meta_snapshot.reported_threads().is_empty() {
        return Ok(());
    }
    let sdk_owners = if pending_discovery || has_uninitialized {
        sdk_parent_owners(handle, native_sdks, &scan, &sessions, &active.owned)
    } else {
        Vec::new()
    };
    record(metadata, &scan, &sessions, &active.owned, &sdk_owners)
}

async fn tick(state: &AppState) -> Result<(), String> {
    if let Some(service) = &state.lifecycle {
        crate::api::lifecycle::shared_records(state, service, false)
            .await
            .map_err(|error| error.message)?;
    }
    if let Some(store) = state.metadata.clone() {
        let sdks = state.native_sdks.clone();
        tokio::task::spawn_blocking(move || sdks.recover_create_origins(&store))
            .await
            .map_err(|e| e.to_string())??;
    }
    let (Some(scanner), Some(metadata)) = (&state.proc_scan, &state.metadata) else {
        return Ok(());
    };
    let polls = state.polls.clone();
    let reader_polls = polls.clone();
    let sessions = state
        .reader
        .run_wait(&state.shutdown, move |store| {
            let document = store.recent_document()?;
            Ok(reader_polls.topology(&document))
        })
        .await
        .map_err(|error| error.message)?;
    let snapshot = scanner
        .snapshot(false)
        .await
        .map_err(|error| error.to_string())?;
    let metadata = metadata.clone();
    let native_sdks = state.native_sdks.clone();
    let handle = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        let active = polls.active_processes(&snapshot.scan, &sessions);
        let meta_snapshot = metadata.snapshot();
        let pending_discovery =
            has_pending_discovery(&meta_snapshot, &snapshot.scan, &sessions, &active.owned);
        let has_uninitialized = meta_snapshot.has_uninitialized_local_nest_parents();
        if !pending_discovery && !has_uninitialized && meta_snapshot.reported_threads().is_empty() {
            return Ok(());
        }
        let sdk_owners = if pending_discovery || has_uninitialized {
            sdk_parent_owners(
                &handle,
                &native_sdks,
                &snapshot.scan,
                &sessions,
                &active.owned,
            )
        } else {
            Vec::new()
        };
        record(
            &metadata,
            &snapshot.scan,
            &sessions,
            &active.owned,
            &sdk_owners,
        )
        .map_err(|error| error.message)
    })
    .await
    .map_err(|_| "nest discovery failed".to_owned())?
}

pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = state.shutdown.cancelled() => return,
                result = tick(&state) => {
                    if let Err(error) = result {
                        crate::log::warn(
                            "runtime.nest_discovery_failed",
                            serde_json::json!({"error": error.to_string()}),
                        );
                    }
                }
            }
            tokio::select! {
                _ = state.shutdown.cancelled() => return,
                _ = tokio::time::sleep(std::time::Duration::from_secs(10)) => {}
            }
        }
    });
}
