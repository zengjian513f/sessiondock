//! Node adapter for the shared process-links protocol. Remote links are held
//! for the lifetime of an observed process incarnation, not a socket or PID.
pub(crate) mod sync;

use crate::{error::ApiError, runtime::procscan::parse_created, state::AppState};
use process_links::{
    Binding, Incoming, Link, Outgoing, Process, Published, Report, Session, linux,
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Mutex, OnceLock},
    time::Instant,
};

#[derive(Default)]
struct Cache {
    boot_id: String,
    links: BTreeMap<Process, Link>,
    local: BTreeMap<Process, (String, Session)>,
    incoming: BTreeMap<Process, process_links::Connection>,
    report: Option<(Instant, Report)>,
    first_seen: BTreeMap<Process, f64>,
    /// Owning CLI process → (its session, the session that launched it).
    spawners: BTreeMap<Process, (Session, Session)>,
    bindings: BTreeMap<Process, Binding>,
}
static CACHES: OnceLock<Mutex<HashMap<String, Cache>>> = OnceLock::new();
fn caches() -> &'static Mutex<HashMap<String, Cache>> {
    CACHES.get_or_init(Default::default)
}
fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

async fn legacy_report(state: &AppState) -> Result<Report, ApiError> {
    let node_id = state
        .local_node_id
        .as_deref()
        .map(str::to_owned)
        .unwrap_or_default();
    {
        let caches = caches().lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, report)) = caches.get(&node_id).and_then(|c| c.report.as_ref())
            && at.elapsed().as_secs_f64() < 1.0
        {
            return Ok(report.clone());
        }
    }
    let Some(scanner) = &state.proc_scan else {
        return Ok(Report {
            version: 1,
            node_id,
            boot_id: String::new(),
            supported: false,
            sampled_at: now(),
            outgoing: vec![],
            incoming: vec![],
            bindings: vec![],
            connections: vec![],
            collector: None,
        });
    };
    let polls = state.polls.clone();
    let (document, rows) = state
        .reader
        .run_wait(&state.shutdown, move |store| {
            let document = store.recent_document()?;
            let rows = polls.topology(&document);
            Ok((document, rows))
        })
        .await?;
    let scanned = scanner.snapshot(false).await.map_err(|_| {
        ApiError::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "process_scan_failed",
            "进程采样失败",
        )
    })?;
    let root = scanner.root().to_path_buf();
    let disk = state
        .metadata
        .as_ref()
        .map(|m| m.directory().join("process-links.json"));
    let scan = scanned.scan;
    let sdk_owners = state.native_sdks.resource_process_owners(&rows).await;
    tokio::task::spawn_blocking(move || {
        let snapshot = linux::collect(&root);
        let owned = scan.attribution_processes(&rows);
        let titles: HashMap<_, _> = document["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| Some((v["uid"].as_str()?, v["title"].as_str()?)))
            .collect();
        let refs: HashMap<_, _> = rows
            .iter()
            .map(|r| {
                let title = titles.get(r.uid.as_str()).map(|title| (*title).to_string());
                (
                    r.uid.clone(),
                    Session {
                        node_id: node_id.clone(),
                        source: r.source.clone(),
                        sid: r.sid.clone(),
                        title,
                        created: parse_created(&r.created),
                    },
                )
            })
            .collect();
        let mut owners = BTreeMap::new();
        for (uid, process) in sdk_owners {
            if snapshot
                .entries
                .get(&process.pid)
                .is_some_and(|entry| entry.process == process)
                && let Some(session) = refs.get(&uid)
            {
                owners.insert(process.pid, (uid, session.clone()));
            }
        }
        for (uid, pids) in owned {
            for pid in pids.into_iter().filter(|p| *p > 0) {
                if let Some(session) = refs.get(&uid) {
                    owners.insert(pid as u32, (uid.clone(), session.clone()));
                }
            }
        }
        let by_sid: HashMap<_, _> = rows
            .iter()
            .filter_map(|r| {
                refs.get(&r.uid).map(|s| {
                    (
                        (r.source.clone(), r.sid.to_lowercase()),
                        (r.uid.clone(), s.clone()),
                    )
                })
            })
            .collect();
        let mut caches = caches().lock().unwrap_or_else(|e| e.into_inner());
        let cache = caches.entry(node_id.clone()).or_default();
        if cache.boot_id != snapshot.boot_id {
            *cache = Cache::default();
            cache.boot_id = snapshot.boot_id.clone();
            if let Some(saved) = disk
                .as_ref()
                .and_then(|p| std::fs::read(p).ok())
                .and_then(|raw| serde_json::from_slice::<Published>(&raw).ok())
                && saved.boot_id == snapshot.boot_id
                && !saved.boot_id.is_empty()
            {
                cache.links = saved
                    .links
                    .into_iter()
                    .map(|v| (v.process.clone(), v))
                    .collect();
            }
        }
        cache.links.retain(|p, _| {
            snapshot
                .entries
                .get(&p.pid)
                .is_some_and(|e| e.process == *p)
        });
        cache.first_seen.retain(|p, _| {
            snapshot
                .entries
                .get(&p.pid)
                .is_some_and(|e| e.process == *p)
        });
        cache.spawners.retain(|p, _| {
            snapshot
                .entries
                .get(&p.pid)
                .is_some_and(|e| e.process == *p)
        });
        let sampled_at = now();
        let resolve = |pid: u32| {
            let mut current = pid;
            let mut seen = HashSet::new();
            let stale =
                linux::launcher_identities(&snapshot, pid, |e| owners.contains_key(&e.process.pid));
            while current > 1 && seen.insert(current) {
                let entry = snapshot.entries.get(&current)?;
                if entry.shared_parent {
                    return None;
                }
                if let Some(owner) = owners.get(&current) {
                    return Some(owner.clone());
                }
                for key in entry.identities.iter().filter(|key| !stale.contains(key)) {
                    if let Some(owner) = by_sid.get(key) {
                        return Some(owner.clone());
                    }
                }
                current = entry.parent;
            }
            None
        };
        cache.local = snapshot
            .entries
            .values()
            .filter_map(|e| resolve(e.process.pid).map(|s| (e.process.clone(), s)))
            .collect();
        cache.incoming.clear();
        let mut outgoing = Vec::new();
        let mut incoming = Vec::new();
        let mut bindings = Vec::new();
        for entry in snapshot.entries.values() {
            if entry.shared_parent {
                continue;
            }
            let mut current = entry.process.pid;
            let mut seen = HashSet::new();
            let mut remote = cache.links.get(&entry.process).cloned();
            while current > 1 && seen.insert(current) {
                let Some(ancestor) = snapshot.entries.get(&current) else {
                    break;
                };
                if ancestor.shared_parent {
                    break;
                }
                if remote.is_none() {
                    remote = cache.links.get(&ancestor.process).cloned();
                }
                if let Some(connection) = &ancestor.connection {
                    incoming.push(Incoming {
                        connection_at: None,
                        process: entry.process.clone(),
                        started_at: entry.started_at,
                        connection: connection.clone(),
                    });
                    cache
                        .incoming
                        .insert(entry.process.clone(), connection.clone());
                    break;
                }
                current = ancestor.parent;
            }
            let local = cache.local.get(&entry.process).map(|(_, s)| s.clone());
            if let Some(session) = local.or_else(|| remote.as_ref().map(|v| v.session.clone())) {
                let previous = cache
                    .links
                    .get(&entry.process)
                    .map(|link| link.observed_at)
                    .unwrap_or(sampled_at);
                let first_observed_at = *cache
                    .first_seen
                    .entry(entry.process.clone())
                    .or_insert(previous);
                let launch_chain = remote
                    .as_ref()
                    .map(|v| v.launch_chain.clone())
                    .unwrap_or_default();
                bindings.push(Binding {
                    process: entry.process.clone(),
                    session: session.clone(),
                    initiator: remote.map(|v| v.session),
                    first_observed_at,
                    launch_chain: launch_chain.clone(),
                    spawner: None,
                });
                if !entry.multiplexed && entry.sockets.len() == 1 {
                    outgoing.push(Outgoing {
                        launch_chain,
                        process: entry.process.clone(),
                        started_at: entry.started_at,
                        connection: entry.sockets[0].clone(),
                        session,
                    });
                }
            }
        }
        // Same nearest-launcher rule as the collector, without fork events.
        let by_pid: HashMap<u32, Session> = bindings
            .iter()
            .map(|b| (b.process.pid, b.session.clone()))
            .collect();
        for binding in &mut bindings {
            if !owners.contains_key(&binding.process.pid) {
                continue;
            }
            let parent = snapshot
                .entries
                .get(&binding.process.pid)
                .and_then(|e| by_pid.get(&e.parent));
            let kept = cache
                .spawners
                .get(&binding.process)
                .filter(|(owned, _)| {
                    owned.source == binding.session.source && owned.sid == binding.session.sid
                })
                .map(|(_, spawner)| spawner);
            binding.spawner = process_links::engine::spawner(
                &binding.session,
                kept,
                parent,
                None,
                binding.initiator.as_ref(),
            );
            if let Some(spawner) = &binding.spawner {
                cache.spawners.insert(
                    binding.process.clone(),
                    (binding.session.clone(), spawner.clone()),
                );
            }
        }
        process_links::engine::local_launch_chains(
            &node_id,
            &snapshot,
            &mut bindings,
            cache.bindings.values(),
            &mut outgoing,
        );
        cache.bindings = bindings
            .iter()
            .map(|b| (b.process.clone(), b.clone()))
            .collect();
        let report = Report {
            connections: vec![],
            version: 1,
            node_id,
            boot_id: snapshot.boot_id,
            supported: true,
            sampled_at,
            outgoing,
            incoming,
            bindings,
            collector: None,
        };
        cache.report = Some((Instant::now(), report.clone()));
        report
    })
    .await
    .map_err(|_| {
        ApiError::new(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "process_links_failed",
            "进程关联失败",
        )
    })
}

async fn legacy_publish(state: &AppState, published: Published) -> Result<usize, ApiError> {
    let current = legacy_report(state).await?;
    let Some(scanner) = &state.proc_scan else {
        return Ok(0);
    };
    let root = scanner.root().to_path_buf();
    let metadata = state.metadata.clone();
    let node_id = current.node_id;
    tokio::task::spawn_blocking(move || {
        let mut caches = caches().lock().unwrap_or_else(|e| e.into_inner());
        let Some(cache) = caches.get_mut(&node_id) else {
            return Ok(0);
        };
        if cache.boot_id != published.boot_id || cache.boot_id.is_empty() {
            return Ok(0);
        }
        let mut count = 0;
        for link in published.links {
            if !crate::hub::identity::is_node_id(&link.session.node_id)
                || link.session.source.is_empty()
                || link.session.sid.is_empty()
                || cache.incoming.get(&link.process) != Some(&link.connection)
                || linux::identity(&root, link.process.pid).map(|v| v.0)
                    != Some(link.process.clone())
            {
                continue;
            }
            let link = if let Some(saved) = cache.links.get_mut(&link.process) {
                // The owner is stable, but a later coordinator round may learn
                // earlier SSH hops that were not yet observed on the source node.
                if saved.launcher == link.launcher {
                    for launch in link.launch_chain {
                        if !saved
                            .launch_chain
                            .iter()
                            .any(|v| v.process == launch.process)
                        {
                            saved.launch_chain.push(launch);
                        }
                    }
                }
                saved.clone()
            } else {
                link
            };
            // First verified launch is stable for this incarnation even if the
            // connection tuple later gets reused. Never reassign old work.
            cache.links.entry(link.process.clone()).or_insert(link);
            count += 1;
        }
        cache.report = None;
        if let Some(metadata) = &metadata {
            let body = Published {
                boot_id: cache.boot_id.clone(),
                links: cache.links.values().cloned().collect(),
            };
            let path = metadata.directory().join("process-links.json");
            let bytes = serde_json::to_vec(&body).expect("process links serialize");
            if std::fs::read(&path).ok().as_ref() != Some(&bytes) {
                use std::io::Write;
                let temp = path.with_extension(format!("tmp-{}", std::process::id()));
                let result = (|| -> std::io::Result<()> {
                    let mut options = std::fs::OpenOptions::new();
                    options.write(true).create(true).truncate(true);
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::OpenOptionsExt;
                        options.mode(0o600);
                    }
                    let mut file = options.open(&temp)?;
                    file.write_all(&bytes)?;
                    file.sync_all()?;
                    std::fs::rename(&temp, &path)?;
                    Ok(())
                })();
                if result.is_err() {
                    let _ = std::fs::remove_file(temp);
                }
                result.map_err(|_| {
                    ApiError::new(
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        "process_links_save_failed",
                        "进程关联保存失败",
                    )
                })?;
            }
        }
        drop(caches);
        Ok(count)
    })
    .await
    .map_err(|_| {
        ApiError::new(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "process_links_failed",
            "进程关联失败",
        )
    })?
}

fn agent_socket(state: &AppState) -> Option<std::path::PathBuf> {
    if !state.resource_agent_enabled || state.local_node_id.is_none() {
        return None;
    }
    let configured = std::env::var_os("SESSIONDOCK_RESOURCE_AGENT_SOCKET");
    let path = configured
        .as_ref()
        .map(std::path::PathBuf::from)
        .unwrap_or_else(process_links::agent::socket_path);
    // Private proc fixtures must never talk to a production collector.
    if state.proc_scan.as_ref()?.root() != std::path::Path::new("/proc")
        && configured.is_none()
        && std::env::var_os("RESOURCE_AGENT_SOCKET").is_none()
    {
        return None;
    }
    path.exists().then_some(path)
}
struct EncodedCatalog {
    node_id: String,
    boot_id: String,
    full_bytes: std::sync::Arc<[u8]>,
    bindings_bytes: std::sync::Arc<[u8]>,
    doc_cache: std::sync::Arc<crate::polls::CatalogDocCache>,
}

async fn agent_catalog(state: &AppState) -> Result<EncodedCatalog, ApiError> {
    use process_links::agent::Owner;
    let node_id = state
        .local_node_id
        .as_deref()
        .map(str::to_owned)
        .unwrap_or_default();
    let polls = state.polls.clone();
    let catalog_node = node_id.clone();
    let (document, rows, doc_cache) = state
        .reader
        .run_wait(&state.shutdown, move |store| {
            let document = store.recent_document()?;
            let rows = polls.topology(&document);
            let doc_cache = polls.catalog_doc(&catalog_node, &document, &rows);
            Ok((document, rows, doc_cache))
        })
        .await?;
    let scanner = state.proc_scan.as_ref().ok_or_else(|| {
        ApiError::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "collector_unavailable",
            "采集器不可用",
        )
    })?;
    let scanned = scanner.snapshot(false).await.map_err(|_| {
        ApiError::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "process_scan_failed",
            "进程采样失败",
        )
    })?;
    let owned = state.polls.attribution(&scanned.scan, &rows);
    let mut owners = Vec::new();
    for (uid, process) in state.native_sdks.resource_process_owners(&rows).await {
        if let Some(session) = doc_cache.by_uid.get(&uid) {
            owners.push(Owner {
                process,
                session: session.clone(),
            });
        }
    }
    for (uid, pids) in owned.as_ref() {
        if let Some(session) = doc_cache.by_uid.get(uid) {
            for pid in pids {
                if let Ok(pid) = u32::try_from(*pid)
                    && let Some((process, _)) = linux::identity(scanner.root(), pid)
                {
                    owners.push(Owner {
                        process,
                        session: session.clone(),
                    });
                }
            }
        }
    }
    let boot_id = std::fs::read_to_string(scanner.root().join("sys/kernel/random/boot_id"))
        .unwrap_or_default()
        .trim()
        .to_owned();
    owners.sort_by(|a, b| a.process.cmp(&b.process));
    let (full_bytes, bindings_bytes) = state
        .polls
        .catalog_wire(&node_id, &boot_id, &document, &owners, &doc_cache.sessions)
        .map_err(|_| {
            ApiError::new(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "collector_catalog_encode_failed",
                "采集目录编码失败",
            )
        })?;
    Ok(EncodedCatalog {
        node_id,
        boot_id,
        full_bytes,
        bindings_bytes,
        doc_cache,
    })
}
async fn remember_agent_parents(
    state: &AppState,
    report: &Report,
    doc_cache: Option<std::sync::Arc<crate::polls::CatalogDocCache>>,
) -> Result<(), ApiError> {
    let Some(metadata) = &state.metadata else {
        return Ok(());
    };
    if !report
        .bindings
        .iter()
        .any(|binding| binding.spawner.is_some())
    {
        return Ok(());
    }
    // Every owning process that names a spawner must name the same one. Like
    // local spawn discovery, a session created before its earliest launched
    // process started was resumed by that launch, not created.
    let scan = state.proc_scan.as_ref().and_then(|scanner| scanner.last());
    struct Launch<'a> {
        child: &'a Session,
        parent: &'a Session,
        started: Option<f64>,
        conflict: bool,
    }
    let mut launches: BTreeMap<(&str, &str), Launch> = BTreeMap::new();
    for binding in &report.bindings {
        let Some(parent) = binding.spawner.as_ref() else {
            continue;
        };
        let child = &binding.session;
        let started = scan
            .as_ref()
            .and_then(|scan| scan.tree.start_seconds(binding.process.start));
        let launch = launches
            .entry((child.source.as_str(), child.sid.as_str()))
            .or_insert(Launch {
                child,
                parent,
                started,
                conflict: false,
            });
        launch.conflict |= launch.parent != parent;
        launch.started = match (launch.started, started) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
    }
    let candidates: Vec<_> =
        launches
            .into_values()
            .filter(|launch| {
                !launch.conflict
                    && launch.child.node_id == report.node_id
                    && !(launch.parent.node_id == launch.child.node_id
                        && launch.parent.source == launch.child.source
                        && launch.parent.sid == launch.child.sid)
                    && launch.parent.created.zip(launch.child.created).is_some_and(
                        |(parent_created, child_created)| parent_created <= child_created,
                    )
                    && !launch.started.is_some_and(|started| {
                        launch
                            .child
                            .created
                            .is_some_and(|created| created + 1.0 < started)
                    })
            })
            .collect();
    if candidates.is_empty() {
        return Ok(());
    }
    let doc_cache = if let Some(doc_cache) = doc_cache {
        doc_cache
    } else {
        let node_id = state
            .local_node_id
            .as_deref()
            .map(str::to_owned)
            .unwrap_or_default();
        let polls = state.polls.clone();
        state
            .reader
            .run_wait(&state.shutdown, move |store| {
                let document = store.recent_document()?;
                let rows = polls.topology(&document);
                Ok(polls.catalog_doc(&node_id, &document, &rows))
            })
            .await?
    };
    let parents: Vec<_> = candidates
        .into_iter()
        .filter_map(|launch| {
            let Launch { child, parent, .. } = launch;
            Some((
                doc_cache
                    .identities
                    .get(&(child.source.clone(), child.sid.clone()))?
                    .to_string(),
                crate::metadata::NestParent {
                    binding: None,
                    source: parent.source.clone(),
                    sid: parent.sid.clone(),
                    node_id: (parent.node_id != child.node_id).then(|| parent.node_id.clone()),
                },
            ))
        })
        .collect();
    if parents.is_empty() {
        return Ok(());
    }
    if let Ok(false) = metadata.snapshot().needs_initial_nest_parents(&parents) {
        return Ok(());
    }
    let metadata = metadata.clone();
    tokio::task::spawn_blocking(move || {
        metadata.initialize_nest_parents(&parents, &doc_cache.identities)
    })
    .await
    .map_err(|_| {
        ApiError::new(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "collector_metadata_failed",
            "关联保存失败",
        )
    })?
    .map_err(ApiError::from)?;
    Ok(())
}
pub async fn report(state: &AppState) -> Result<Report, ApiError> {
    catalog_report(state, true).await
}

async fn catalog_report(state: &AppState, connections: bool) -> Result<Report, ApiError> {
    catalog_exchange(state, connections, None)
        .await
        .map(|(report, _)| report)
}

pub async fn catalog_exchange(
    state: &AppState,
    connections: bool,
    cursor: Option<&str>,
) -> Result<(Report, Option<String>), ApiError> {
    if let Some(path) = agent_socket(state) {
        let encoded = agent_catalog(state).await?;
        let node_id = encoded.node_id;
        let boot_id = encoded.boot_id;
        let doc_cache = encoded.doc_cache;
        let wire = if connections {
            encoded.full_bytes
        } else {
            encoded.bindings_bytes
        };
        let cursor = cursor.map(str::to_owned);
        if let Ok(Ok((report, revision))) = tokio::task::spawn_blocking(move || {
            if let Some(cursor) = cursor {
                process_links::agent::connection_report(&path, &wire, &cursor)
            } else if connections {
                process_links::agent::request_encoded_typed::<Report>(&path, &wire)
                    .map(|r| (r, None))
            } else {
                process_links::agent::bindings_encoded(&path, &wire).map(|r| (r, None))
            }
        })
        .await
            && report.node_id == node_id
            && report.boot_id == boot_id
        {
            remember_agent_parents(state, &report, Some(doc_cache)).await?;
            return Ok((report, revision));
        }
    }
    let report = legacy_report(state).await?;
    remember_agent_parents(state, &report, None).await?;
    Ok((report, None))
}
/// Bindings of this machine's processes owned by sessions on other machines,
/// for live work display. Empty without a node identity or attribution.
pub async fn remote_bindings(state: &AppState) -> Vec<Binding> {
    let Some(node_id) = state.local_node_id.as_deref().map(str::to_owned) else {
        return Vec::new();
    };
    let mut report = None;
    if let Some(path) = agent_socket(state) {
        report = tokio::task::spawn_blocking(move || {
            process_links::agent::bindings(&path, &process_links::agent::Request::Report)
        })
        .await
        .ok()
        .and_then(Result::ok)
        .filter(|report| report.node_id == node_id);
    }
    if report.is_none() {
        report = legacy_report(state).await.ok();
    }
    report
        .filter(|report| report.supported)
        .map(|report| {
            report
                .bindings
                .into_iter()
                .filter(|binding| binding.session.node_id != node_id)
                .collect()
        })
        .unwrap_or_default()
}
static REMOTE_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn remote_generation() -> u64 {
    REMOTE_GENERATION.load(std::sync::atomic::Ordering::Relaxed)
}

pub async fn publish(state: &AppState, published: Published) -> Result<usize, ApiError> {
    if let Some(path) = agent_socket(state) {
        let payload = published.clone();
        if let Ok(Ok(report)) = tokio::task::spawn_blocking(move || {
            process_links::agent::bindings(&path, &process_links::agent::Request::Publish(payload))
        })
        .await
            && Some(report.node_id.as_str()) == state.local_node_id.as_deref()
        {
            remember_agent_parents(state, &report, None).await?;
            REMOTE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Ok(report.bindings.len());
        }
    }
    let count = legacy_publish(state, published).await?;
    report(state).await?;
    REMOTE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Ok(count)
}
pub async fn demand_pss(state: &AppState, session: &process_links::Session, inclusive: bool) {
    if let Some(path) = agent_socket(state) {
        let request = process_links::agent::Request::PssDemand {
            session: session.clone(),
            inclusive,
        };
        // Old collectors reject the new operation; their existing resource path remains usable.
        let _ = tokio::task::spawn_blocking(move || process_links::agent::request(&path, &request))
            .await;
    }
}

pub async fn session_resource_row(
    state: &AppState,
    session: &process_links::Session,
    inclusive: bool,
) -> serde_json::Value {
    demand_pss(state, session, inclusive).await;
    let node_id = state.local_node_id.as_deref().unwrap_or_default();
    if let Some(path) = agent_socket(state) {
        let request = process_links::agent::Request::SessionResources {
            session: session.clone(),
            inclusive,
        };
        if let Ok(Some(projected)) = tokio::task::spawn_blocking(move || {
            let value = process_links::agent::request(&path, &request).ok()?;
            serde_json::from_value(value).ok()
        })
        .await
        {
            return crate::hub::resources::projected_node_row(node_id, &state.hostname, projected);
        }
    }
    // Collectors from an earlier release only provide the full resource view.
    crate::hub::resources::node_row(
        node_id,
        &state.hostname,
        resources(state).await,
        session,
        inclusive,
    )
}
pub async fn resources(state: &AppState) -> serde_json::Value {
    if let Some(path) = agent_socket(state)
        && let Ok(Ok(value)) = tokio::task::spawn_blocking(move || {
            process_links::agent::request(&path, &process_links::agent::Request::Resources)
        })
        .await
        && value["node_id"].as_str() == state.local_node_id.as_deref()
    {
        return value;
    }
    serde_json::json!({"version":1,"node_id":state.local_node_id.as_deref().unwrap_or_default(),"availability":"unavailable","reason":"collector_not_available","samples":null})
}
/// Keep the independent collector's session catalog fresh without requiring an
/// open browser or a running fleet Hub. Failure is isolated to monitoring.
pub fn spawn(state: AppState) {
    if !state.resource_agent_enabled || state.local_node_id.is_none() {
        return;
    }
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = state.shutdown.cancelled() => break,
                _ = async { if agent_socket(&state).is_some() { let _ = catalog_report(&state, false).await; } } => {},
            }
            tokio::select! { _ = state.shutdown.cancelled() => break, _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {} }
        }
    });
}

pub async fn probe(
    state: &AppState,
    enabled: bool,
    lease_id: Option<String>,
    lease_seconds: Option<u64>,
) -> Result<serde_json::Value, ApiError> {
    let path = agent_socket(state).ok_or_else(|| {
        ApiError::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "collector_unavailable",
            "此机器未安装资源采集服务",
        )
    })?;
    tokio::task::spawn_blocking(move || {
        process_links::agent::request(
            &path,
            &process_links::agent::Request::Probe {
                enabled,
                lease_id,
                lease_seconds,
            },
        )
    })
    .await
    .map_err(|_| {
        ApiError::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "probe_failed",
            "探测请求失败",
        )
    })?
    .map_err(|_| {
        ApiError::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "probe_unavailable",
            "此机器暂时无法开启探测，请检查采集服务",
        )
    })
}
