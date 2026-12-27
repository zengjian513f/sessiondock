//! Read-only live status; never upgrades observations into CLI authority.
//! Managed host observations and native process discovery are
//! merged into the legacy `uids` / `tmux_uids` / `started_at` envelope.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::Arc,
};

use axum::{
    Json,
    extract::{RawQuery, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use crate::{
    error::ApiError,
    lifecycle::model::{BindingState, State as LaunchState},
    polls::{LiveKey, ScanState},
    runtime::{
        ExitReceipt, Generation, ManagedRuntime, RuntimeSnapshot, SharedError, SharedObservation,
        procscan::{Scan, ScanError, ScanSnapshot, SessionRow},
    },
    state::AppState,
};

/// Recursion bound: continued-in hops examined.
const CONTINUED_HOPS: usize = 8;

const UNCONFIGURED: &str =
    "尚未实现外部 CLI 进程探测；受控 host 的部分观察不能据此接管或停止会话。";
const PARTIAL: &str = "仅观察显式配置的受控 host 实例；未列出的会话运行状态未知，不表示已停止，也不能据此接管或停止会话。";
const SCAN_FAILED: &str =
    "进程表扫描失败；本次只有受控 host 实例的观察，未列出的会话运行状态未知。";

fn external_scan_result(
    result: Result<ScanSnapshot, ScanError>,
) -> Result<Option<Arc<Scan>>, ApiError> {
    match result {
        Ok(snapshot) => Ok(Some(snapshot.scan)),
        // Off `/proc`, an empty observation is returned
        // when that provider is unavailable. Absence of evidence never grants
        // PID control; managed host observation remains independently usable.
        Err(ScanError::UnsupportedPlatform) => Ok(None),
        Err(error @ ScanError::Failed) => Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "process_scan_unavailable",
            format!("无法核对会话进程：{error}"),
        )),
    }
}

fn proc_scanner(state: &AppState) -> Arc<crate::runtime::procscan::ProcScanner> {
    state.proc_scan.clone().unwrap_or_else(|| {
        Arc::new(crate::runtime::procscan::ProcScanner::new(
            "/proc".into(),
            None,
            crate::runtime::procscan::SessionRoots::default(),
        ))
    })
}

/// One process-table snapshot over a frozen session-list document. The map is
/// `is_live(row, force=True)` for every row, including Grok's
/// active-session evidence when it exposes no PID. Callers can protect a whole
/// trash batch without rescanning once per UID.
pub(crate) async fn observe_external_all(
    state: &AppState,
    document: &Value,
) -> Result<BTreeMap<String, bool>, ApiError> {
    let sessions = SessionRow::from_list(document);
    let scan = external_scan_result(proc_scanner(state).snapshot_for(true, &sessions).await)?;
    Ok(sessions
        .iter()
        .map(|session| {
            (
                session.uid.clone(),
                scan.as_ref().is_some_and(|scan| scan.is_live(session)),
            )
        })
        .collect())
}

/// The scan merged with the managed observations (`/api/live` body).
#[derive(Default)]
struct Merged {
    uids: Vec<String>,
    tmux_uids: Vec<String>,
    working_uids: Vec<String>,
    /// `(node_id, source, sid)` of other machines' sessions with work here.
    remote_working: BTreeSet<(String, String, String)>,
    started: BTreeMap<String, f64>,
}

fn seed_managed_status(response: &mut Value, running: &[String], started: &BTreeMap<String, f64>) {
    response["uids"] = json!(running);
    // A running managed instance owns an attachable ptyhost console even when
    // this platform has no native process scanner (notably Windows). A
    // successful scan later rebuilds this list in session order and adds
    // native tmux/inherited-pane matches.
    response["tmux_uids"] = json!(running);
    response["started_at"] = json!(started);
}

/// The per-request fields of a `/api/live` body: how the two source
/// caches answered.
struct Volatile {
    managed: Option<Value>,
    scan: Option<Value>,
    draft_epoch: u64,
}

fn cache_report(hit: bool, age: std::time::Duration, ttl: std::time::Duration) -> Value {
    json!({
        "hit": hit,
        "age_ms": u64::try_from(age.as_millis()).unwrap_or(u64::MAX),
        "ttl_ms": u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX),
    })
}

fn finish(mut response: Value, volatile: Volatile) -> Value {
    if let (Some(report), Some(managed)) = (volatile.managed, response["managed"].as_object_mut()) {
        managed.insert("cache".into(), report);
    }
    if let Some(scan) = response["scan"].as_object_mut()
        && let Some(report) = volatile.scan
    {
        scan.insert("cache".into(), report);
    }
    response["draft_epoch"] = json!(volatile.draft_epoch);
    response
}

/// Legacy envelope. Without the scan, `uids` lists only sessions whose managed
/// instance is verified running and everything else is unknown, never
/// stopped. With the scan (Linux, explicit switch) the answer is:
/// `uids` = sessions with a live CLI process (list order), `tmux_uids` those
/// running under tmux or a managed host, `started_at[uid]` the earliest CLI
#[derive(serde::Deserialize)]
pub struct RuntimeQuery {
    uid: String,
}

/// `GET /api/session/runtime?uid=`: the run-status of ONE session without a
/// full-fleet scan. Switching to a session only needs to know how to open it
/// (SDK vs terminal vs external), which does not justify re-scanning every
/// process and probing every host. SDK status is read fresh from the in-memory
/// session map; external/tmux membership comes from the most recent cached
/// `/api/live` body. A background full `/api/live` refresh (fired by the client
/// off the critical path) corrects any staleness. `known` reflects whether a
/// live baseline exists yet.
pub async fn session_runtime(
    State(state): State<AppState>,
    axum::extract::Query(query): axum::extract::Query<RuntimeQuery>,
) -> Result<Response, ApiError> {
    let uid = query.uid;
    // Fresh, in-memory SDK status (no scan, no host probe).
    let mut sdk = state.native_sdks.loaded_uids().iter().any(|u| u == &uid);
    if !sdk && let Some(codex) = &state.codex_sdk {
        let loaded = codex.live_threads().await;
        sdk = codex.live_session_uids(&loaded).iter().any(|u| u == &uid);
        // Like /api/live: an indexed Codex row whose thread the app-server has
        // loaded is SDK-owned. Resolve this one row's sid from the published
        // list (cached within OPEN_TTL), not a process scan.
        if !sdk && uid.starts_with("codex:") && !loaded.is_empty() {
            let wanted = uid.clone();
            let sid = state
                .reader
                .run(move |store| {
                    let document = store.recent_document()?;
                    Ok(document["sessions"].as_array().and_then(|rows| {
                        rows.iter()
                            .find(|row| row["uid"].as_str() == Some(&wanted))
                            .and_then(|row| row["sid"].as_str().map(str::to_owned))
                    }))
                })
                .await
                .ok()
                .flatten();
            sdk = sid.is_some_and(|sid| loaded.contains(&sid));
        }
    }
    // External/tmux/working from the last assembled live body, if any.
    let cached = state.polls.latest_live();
    let contains = |field: &str| -> bool {
        cached
            .as_ref()
            .and_then(|live| live[field].as_array())
            .is_some_and(|arr| arr.iter().any(|item| item.as_str() == Some(&uid)))
    };
    let known = cached
        .as_ref()
        .and_then(|live| live["known"].as_bool())
        .unwrap_or(false);
    let in_uids = contains("uids");
    let body = json!({
        "uid": uid,
        "known": known,
        "sdk": sdk,
        "tmux": contains("tmux_uids"),
        "working": contains("working_uids"),
        // "running" mirrors /api/live's `uids` membership (any observed run),
        // unioned with fresh SDK status so a just-opened SDK session counts.
        "running": in_uids || sdk,
        // A non-SDK owner (external CLI/terminal) currently holds the session.
        "external": in_uids && !sdk,
    });
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response())
}

/// main-process start. `?force=1` bypasses
/// every cache. The assembled body is kept while the scan, the
/// managed observation, the lifecycle generation and the list topology are
/// the ones it was built from (`polls::PollCache`); only the two `cache`
/// reports are per request.
pub async fn live(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
) -> Result<Response, ApiError> {
    let force = query
        .as_deref()
        .is_some_and(|query| query.split('&').any(|pair| pair == "force=1"));
    let mut value = live_document(&state, force).await?;
    if query
        .as_deref()
        .is_some_and(|q| q.split('&').any(|pair| pair == "identity=sid"))
    {
        let node = state
            .node
            .as_ref()
            .map(|n| n.node_id.as_str())
            .or(state.local_node_id.as_deref())
            .unwrap_or("")
            .to_owned();
        let mut pending = state.native_sdks.pending();
        let codex = state.codex_sdk.clone();
        value = state
            .reader
            .run(move |store| {
                if let Some(sdk) = codex {
                    pending.extend(sdk.pending().map_err(|e| crate::sessions::SessionError {
                        status: 503,
                        message: e.to_string(),
                    })?);
                }
                let pool = store.search_arc_pool()?;
                Ok(crate::session_links::public::live(
                    &value,
                    pool.rows.iter().map(Arc::as_ref).chain(&pending),
                    &node,
                ))
            })
            .await?;
    }
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response())
}

pub(super) use self::live_document as live_value;

pub(crate) async fn live_document(state: &AppState, force: bool) -> Result<Value, ApiError> {
    let generation = lifecycle_generation(state);
    let shared = match &state.runtime {
        Some(runtime) => Some(shared(state, runtime, force).await?),
        None => None,
    };
    #[cfg(not(windows))]
    let scanned = proc_scanner(state).snapshot(force).await;
    // Wait for a reader like the SSE coordinators: the legacy poller must
    // not see a spurious `reader_busy` from liveness. Only the topology
    // fields leave the reader; the document itself is neither cloned nor
    // decorated. SDK ancestry also needs this topology on platforms without
    // process scanning; native observation is independent of /proc support.
    #[cfg(not(windows))]
    let needs_rows = scanned.is_ok() || state.codex_sdk.is_some();
    #[cfg(windows)]
    let needs_rows = true;
    let rows: Arc<[SessionRow]> = if needs_rows {
        let polls = state.polls.clone();
        state
            .reader
            .run_wait(&state.shutdown, move |store| {
                let document = store.recent_document()?;
                Ok(polls.topology(&document))
            })
            .await?
    } else {
        Arc::from([])
    };
    #[cfg(windows)]
    let scanned = proc_scanner(state).snapshot_for(force, &rows).await;
    let mut sdk_uids = BTreeSet::new();
    let mut sdk_child_uids = BTreeSet::new();
    let mut retained_sdk_uids = BTreeSet::new();
    sdk_uids.extend(state.native_sdks.loaded_uids());
    let external_sdk_uids: Vec<_> = scanned
        .as_ref()
        .ok()
        .map(|snapshot| {
            rows.iter()
                .filter(|row| {
                    snapshot.scan.desktop.contains(&row.uid)
                        || (row.source == "kiro"
                            && snapshot.scan.kiro_acp.contains_key(row.sid_lower()))
                })
                .map(|row| row.uid.clone())
                .collect()
        })
        .unwrap_or_default();
    if let Some(sdk) = &state.codex_sdk {
        let loaded = sdk.live_threads().await;
        let attached = sdk.loaded_threads().await;
        let retained = sdk.retained_threads().await;
        // A closed parent can leave native spawned threads loaded. Keep this
        // separate from exact SDK ownership: observation must not reopen it.
        for row in rows.iter().filter(|row| row.source == "codex") {
            for id in row.agent_ids.iter().filter(|id| loaded.contains(id)) {
                sdk_child_uids.insert(row.uid.clone());
                let child = format!("{}:{id}", row.uid);
                if attached.contains(id) {
                    sdk_uids.insert(child.clone());
                }
                sdk_child_uids.insert(child);
            }
        }
        retained_sdk_uids.extend(
            rows.iter()
                .filter(|row| {
                    row.source == "codex"
                        && (retained.contains(&row.sid)
                            || (!loaded.contains(&row.sid)
                                && row.agent_ids.iter().any(|id| retained.contains(id))))
                })
                .map(|row| row.uid.clone()),
        );
        retained_sdk_uids.extend(sdk.live_session_uids(&retained));
        sdk_uids.extend(
            rows.iter()
                .filter(|row| row.source == "codex" && loaded.contains(&row.sid))
                .map(|row| row.uid.clone()),
        );
        sdk_uids.extend(sdk.live_session_uids(&loaded));
    }
    let key = LiveKey {
        scan: match &scanned {
            Ok(snapshot) => ScanState::Scan(snapshot.scan.clone()),
            Err(ScanError::UnsupportedPlatform) => ScanState::Unsupported,
            Err(ScanError::Failed) => ScanState::Failed,
        },
        runtime: shared.as_ref().map(|shared| shared.snapshot.clone()),
        generation,
        remote_generation: crate::runtime::process_links::remote_generation(),
        sdk_uids: sdk_uids.into_iter().collect(),
        sdk_child_uids: sdk_child_uids.into_iter().collect(),
        retained_sdk_uids: retained_sdk_uids.into_iter().collect(),
        rows,
    };
    let managed_report = match (&shared, &state.runtime) {
        (Some(shared), Some(runtime)) => Some(cache_report(
            shared.cached,
            shared.age,
            runtime.limits().cache_ttl,
        )),
        _ => None,
    };
    let scan_report = scanned
        .as_ref()
        .ok()
        .map(|snapshot| cache_report(snapshot.cached, snapshot.age, crate::runtime::procscan::TTL));
    if !force && let Some(cached) = state.polls.live(&key) {
        return Ok(finish(
            (*cached).clone(),
            Volatile {
                managed: managed_report,
                scan: scan_report,
                draft_epoch: state.ui_events.draft_epoch(),
            },
        ));
    }
    let mut response = assemble(state, shared.as_ref(), scanned, &key).await?;
    response["sdk_uids"] = json!(key.sdk_uids);
    response["sdk_child_uids"] = json!(key.sdk_child_uids);
    response["retained_sdk_uids"] = json!(key.retained_sdk_uids);
    response["external_sdk_uids"] = json!(external_sdk_uids);
    if !key.sdk_uids.is_empty()
        && let Some(uids) = response["uids"].as_array_mut()
    {
        let mut present: HashSet<String> = uids
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        for uid in &key.sdk_uids {
            if present.insert(uid.clone()) {
                uids.push(json!(uid));
            }
        }
    }
    let response = Arc::new(response);
    state.polls.store_live(key, response.clone());
    Ok(finish(
        (*response).clone(),
        Volatile {
            managed: managed_report,
            scan: scan_report,
            draft_epoch: state.ui_events.draft_epoch(),
        },
    ))
}

/// The lifecycle mutation counter, `0` without the service.
pub(crate) fn lifecycle_generation(state: &AppState) -> Generation {
    state
        .lifecycle
        .as_ref()
        .map_or(0, |service| service.generation())
}

/// Build the `/api/live` body from the sources in `key` (without the
/// per-request fields).
async fn assemble(
    state: &AppState,
    shared: Option<&SharedObservation>,
    scanned: Result<ScanSnapshot, ScanError>,
    key: &LiveKey,
) -> Result<Value, ApiError> {
    let mut response = json!({"enabled":false,"known":false,"partial":true,
        "unavailable_reason":UNCONFIGURED,
        "uids":[],"tmux_uids":[],"started_at":{},"managed":null});
    // Managed running uids in list-independent order, their start times, the
    // host session roots and the uids the host
    // records declare (the pane named for a session).
    let mut managed_running: Vec<String> = Vec::new();
    let mut managed_started: BTreeMap<String, f64> = BTreeMap::new();
    let mut managed_pids: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    let mut host_roots: BTreeSet<u32> = BTreeSet::new();
    let mut host_uids: BTreeSet<String> = BTreeSet::new();
    if let Some(shared) = shared {
        let snapshot: &RuntimeSnapshot = &shared.snapshot;
        for uid in snapshot.running_uids() {
            managed_running.push(uid.to_owned());
            if let Some(pid) = snapshot.sessions[uid].pid {
                managed_pids.insert(uid.to_owned(), vec![i64::from(pid)]);
            }
            if let Some(at) = snapshot.sessions[uid].started_at {
                managed_started.insert(uid.to_owned(), at);
            }
        }
        host_roots.extend(snapshot.hosts.iter().map(|host| host.summary.pid));
        host_uids.extend(
            snapshot
                .hosts
                .iter()
                .filter_map(|host| host.native_uid().map(str::to_owned)),
        );
        response["enabled"] = json!(true);
        response["known"] = json!(snapshot.known);
        response["unavailable_reason"] = json!(PARTIAL);
        seed_managed_status(&mut response, &managed_running, &managed_started);
        let managed = serde_json::to_value(snapshot).map_err(|_| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "runtime_encoding",
                "受控进程观察无法编码",
            )
        })?;
        response["managed"] = managed;
    }
    let scanner = proc_scanner(state);
    let mut scan_report = json!({"enabled": true, "root": scanner.root().to_string_lossy()});
    #[cfg(windows)]
    if scanner.root() == std::path::Path::new("/proc") {
        scan_report = json!({"enabled":true,"provider":"windows","partial":true});
    }
    match scanned {
        Ok(snapshot) => {
            let scan = snapshot.scan.clone();
            let sessions = key.rows.clone();
            let polls = state.polls.clone();
            let metadata = state.metadata.clone();
            let native_sdks = state.native_sdks.clone();
            let handle = tokio::runtime::Handle::current();
            let remote = crate::runtime::process_links::remote_bindings(state).await;
            let sdk_uids = key.sdk_uids.clone();
            let sdk_process_owners: Vec<(String, u32)> = if sdk_uids
                .iter()
                .any(|uid| !uid.starts_with("codex:") && !uid.starts_with("opencode:"))
            {
                state
                    .native_sdks
                    .resource_process_owners(&sessions)
                    .await
                    .into_iter()
                    .map(|(uid, process)| (uid, process.pid))
                    .collect()
            } else {
                Vec::new()
            };
            // Pairing and ancestry walks read the process table: off the reactor.
            let merged = tokio::task::spawn_blocking(move || {
                let active = polls.active_processes(&scan, &sessions);
                if let Some(metadata) = metadata {
                    let meta_snapshot = metadata.snapshot();
                    let pending_discovery = crate::runtime::spawn::has_pending_discovery(
                        &meta_snapshot,
                        &scan,
                        &sessions,
                        &active.owned,
                    );
                    let has_uninitialized = meta_snapshot.has_uninitialized_local_nest_parents();
                    if pending_discovery
                        || has_uninitialized
                        || !meta_snapshot.reported_threads().is_empty()
                    {
                        let sdk_owners = if pending_discovery || has_uninitialized {
                            crate::runtime::spawn::sdk_parent_owners(
                                &handle,
                                &native_sdks,
                                &scan,
                                &sessions,
                                &active.owned,
                            )
                        } else {
                            Vec::new()
                        };
                        if let Err(error) = crate::runtime::spawn::record(
                            &metadata,
                            &scan,
                            &sessions,
                            &active.owned,
                            &sdk_owners,
                        ) {
                            crate::log::warn(
                                "runtime.nest_discovery_failed",
                                serde_json::json!({"error": error.to_string()}),
                            );
                        }
                    }
                }
                let managed_running_set: HashSet<&str> =
                    managed_running.iter().map(String::as_str).collect();
                let by_uid: Option<HashMap<&str, &SessionRow>> = (!managed_running.is_empty()
                    || !host_uids.is_empty()
                    || !host_roots.is_empty())
                .then(|| {
                    sessions
                        .iter()
                        .map(|session| (session.uid.as_str(), session))
                        .collect()
                });
                let mut merged = Merged::default();
                let live: BTreeSet<&str> = active
                    .uids
                    .iter()
                    .map(String::as_str)
                    .chain(managed_running_set.iter().copied())
                    .collect();
                merged.uids = sessions
                    .iter()
                    .filter(|session| live.contains(session.uid.as_str()))
                    .map(|session| session.uid.clone())
                    .collect();
                if let Some(by_uid_map) = &by_uid {
                    let mut seen_extra: HashSet<&str> = HashSet::new();
                    for uid in &managed_running {
                        if !by_uid_map.contains_key(uid.as_str()) && seen_extra.insert(uid.as_str())
                        {
                            merged.uids.push(uid.clone());
                        }
                    }
                }
                for uid in &merged.uids {
                    let pids = active.owned.get(uid).map_or(&[][..], Vec::as_slice);
                    // Managed = it is the CLI of a pane itself (a managed
                    // instance runs under its host by construction), or a
                    // continued Claude session that inherited the origin's
                    // pane; a grandchild the pane's CLI spawned is not, it
                    // has no console of its own.
                    if managed_running_set.contains(uid.as_str())
                        || scan.tree.in_tmux(pids)
                        || scan.tree.hosted(pids, &host_roots)
                        || by_uid
                            .as_ref()
                            .and_then(|map| map.get(uid.as_str()))
                            .is_some_and(|session| {
                                inherits_pane(&scan, &sessions, session, &host_uids, &host_roots)
                            })
                    {
                        merged.tmux_uids.push(uid.clone());
                    }
                    if let Some(at) = scan
                        .started_at(pids)
                        .or_else(|| managed_started.get(uid).copied())
                    {
                        merged.started.insert(uid.clone(), at);
                    }
                }
                let mut working_live = live;
                working_live.extend(sdk_uids.iter().map(String::as_str));
                merged.working_uids = if managed_pids.is_empty() && sdk_process_owners.is_empty() {
                    scan.tree
                        .working_uids(&sessions, &active.owned, &working_live)
                } else {
                    let mut owners = active.owned.clone();
                    for (uid, pids) in managed_pids {
                        owners.entry(uid).or_default().extend(pids);
                    }
                    for (uid, pid) in sdk_process_owners {
                        owners.entry(uid).or_default().push(i64::from(pid));
                    }
                    scan.tree.working_uids(&sessions, &owners, &working_live)
                };
                merged.remote_working = scan.tree.remote_working(&remote);
                merged
            })
            .await
            .map_err(|_| {
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "live_failed",
                    "进程表配对失败",
                )
            })?;
            response["enabled"] = json!(true);
            response["known"] = json!(true);
            response["partial"] = json!(cfg!(windows));
            response
                .as_object_mut()
                .expect("object")
                .remove("unavailable_reason");
            response["uids"] = json!(merged.uids);
            response["tmux_uids"] = json!(merged.tmux_uids);
            response["working_uids"] = json!(merged.working_uids);
            response["remote_working"] = json!(
                merged
                    .remote_working
                    .iter()
                    .map(|(node_id, source, sid)| json!({"node_id": node_id, "source": source, "sid": sid}))
                    .collect::<Vec<_>>()
            );
            response["started_at"] = json!(merged.started);
            if let Some(managed) = response["managed"].as_object_mut() {
                managed.insert("external_detection".into(), json!("proc_scan"));
            }
            scan_report["stats"] = json!(snapshot.scan.stats);
        }
        Err(ScanError::UnsupportedPlatform) => {
            scan_report["status"] = json!("unsupported_platform");
        }
        Err(ScanError::Failed) => {
            scan_report["status"] = json!("failed");
            response["unavailable_reason"] = json!(SCAN_FAILED);
        }
    }
    response["scan"] = scan_report;
    Ok(response)
}

/// Continued-in fallback: a Claude session no
/// pane owns inherits the pane of the listed row whose `continued_in` names
/// it. The continued JSONL's process runs under the origin TUI's daemon child,
/// so by process tree it is not the pane's CLI, but the list shows only the
/// continued session and the console follows it (up to eight hops). The
/// origin owns a pane when a host record declares its uid (the pane
/// named for the session) or one of its CLI processes descends from a host's
/// session root; a spawned grandchild is not a continuation and never inherits.
fn inherits_pane(
    scan: &Scan,
    sessions: &[SessionRow],
    session: &SessionRow,
    host_uids: &BTreeSet<String>,
    host_roots: &BTreeSet<u32>,
) -> bool {
    if host_uids.is_empty() && host_roots.is_empty() {
        return false;
    }
    let mut current = session;
    for _ in 0..CONTINUED_HOPS {
        let Some(origin) = continued_origin(sessions, current) else {
            return false;
        };
        if host_uids.contains(&origin.uid) {
            return true;
        }
        let pids: Vec<i64> = scan.pids_of(origin).into_iter().collect();
        if scan.tree.hosted(&pids, host_roots) {
            return true;
        }
        current = origin;
    }
    false
}

/// The first listed row whose `continued_in`
/// names this Claude session; other sources have none.
fn continued_origin<'a>(
    sessions: &'a [SessionRow],
    session: &SessionRow,
) -> Option<&'a SessionRow> {
    if session.source != "claude" {
        return None;
    }
    sessions.iter().find(|row| {
        row.continued_in.as_deref() == Some(session.uid.as_str()) && row.uid != session.uid
    })
}

/// Shared, single-flight observation for display. Admission and the frozen
/// native catalog are only taken when a refresh really runs; waiters reuse it.
/// Also the Codex approval poller's instance lookup (`bridge::live`).
pub(crate) async fn shared(
    state: &AppState,
    runtime: &ManagedRuntime,
    force: bool,
) -> Result<SharedObservation, ApiError> {
    let generation = lifecycle_generation(state);
    tokio::select! {
        biased;
        _ = state.shutdown.cancelled() => Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "shutdown", "服务正在关闭")),
        result = runtime.observe_shared(force, generation, async || {
            let permit = admit(state).await?;
            let catalog = state
                .reader
                .run(move |store| store.observed_catalog(force))
                .await?;
            let receipts = exit_receipts(state, force).await?;
            Ok::<_, ApiError>((permit, catalog, receipts))
        }) => result.map_err(|error| match error {
            SharedError::Prepare(error) => error,
            SharedError::Runtime => unavailable(),
        }),
    }
}

/// Durable lifecycle exit receipts for operator-bound instances. A receipt
/// names one exact instance; the runtime never lets it outrank a newer
/// reachable instance of the same session.
async fn exit_receipts(state: &AppState, force: bool) -> Result<Vec<ExitReceipt>, ApiError> {
    let Some(service) = &state.lifecycle else {
        return Ok(Vec::new());
    };
    let records = super::lifecycle::shared_records(state, service, force).await?;
    Ok(records
        .iter()
        .filter(|record| record.state() == LaunchState::Exited)
        .filter_map(|record| {
            let binding = record.binding()?;
            (binding.state() == BindingState::Confirmed).then(|| ExitReceipt {
                uid: binding.spec().uid().to_owned(),
                host: record.host_name().to_owned(),
                instance_id: record.instance_id().to_owned(),
            })
        })
        .collect())
}

/// One of `Pools::runtime_probes` permits, queued until available.
async fn admit(state: &AppState) -> Result<tokio::sync::OwnedSemaphorePermit, ApiError> {
    crate::state::admit(&state.runtime_probes, "runtime_busy").await
}

fn unavailable() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "runtime_unavailable",
        "受控 host 目录不可用或超出观察预算",
    )
}

/// Fresh admission for claim, attach, unleased send, stop and process-evidence
/// binding. No stale cross-request cache is used to authorize a new
/// ownership claim; the display lists (`/api/live`, `/api/term/list`) read
/// the shared observation instead.
pub(crate) async fn observe(state: &AppState) -> Result<Option<RuntimeSnapshot>, ApiError> {
    if let Some(runtime) = &state.runtime {
        let _permit = admit(state).await?;
        let observed = tokio::select! {
            biased;
            _ = state.shutdown.cancelled() => return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "shutdown", "服务正在关闭")),
            result = async {
                let catalog = state.reader.run_wait(&state.shutdown, |store| store.native_catalog()).await?;
                runtime.observe(&catalog).await.map_err(|_| unavailable())
            } => result?,
        };
        return Ok(Some(observed));
    }
    Ok(None)
}
