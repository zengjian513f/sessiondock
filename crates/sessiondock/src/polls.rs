//! Response caches of the two liveness polls every open tab repeats every
//! 3 s: `/api/live` and `/api/term/list` (docs/liveness.md "Response caches").
//! Both answers are pure functions of a few source snapshots that already
//! have their own freshness windows — the `/proc` scan (3 s), the shared
//! managed observation (2 s), the published session list (`OPEN_TTL`, 3 s)
//! and the lifecycle receipt list — so a hot request only checks that those
//! sources are the ones the entry was assembled from and hands back the
//! same document. The predecessor kept the same caches (`_live_views`,
//! `_panes`); the shapes and orderings are unchanged.
//!
//! Invalidation: every source identity is part of the key, and the
//! lifecycle mutation counter ([`crate::lifecycle::service::LifecycleService::generation`])
//! turns over after every create, kill, takeover, bind, stop or discard, so
//! an API mutation misses at once while a change made behind the server's
//! back (a host started by another backend, a session file appended) shows
//! up when its source refreshes, within one poll interval. `?force=1`
//! bypasses both caches and re-populates them.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::body::Bytes;
use indexmap::IndexMap;
use serde_json::Value;

use crate::{
    file_version::FileVersion,
    lifecycle::model::Record,
    runtime::{
        Generation, RuntimeSnapshot,
        procscan::{ActiveProcesses, Scan, SessionRow},
    },
    terminal::final_screen,
};

/// How long an assembled `/api/term/list` is served: the receipt list and
/// the host discovery behind it carry no version of their own, so the
/// entry expires like the predecessor's `PANES_TTL`.
pub const TERM_LIST_TTL: Duration = Duration::from_secs(2);
/// How long one refreshed receipt list (`LifecycleService::list`, every live
/// receipt probed through its host) serves both the exit receipts of the
/// shared managed observation and `/api/term/list.pending`, so the two
/// polls of one 2 s window cost one list instead of two.
pub const RECEIPTS_TTL: Duration = Duration::from_secs(2);

/// The process-table half of a `/api/live` key.
#[derive(Clone)]
pub enum ScanState {
    /// One completed scan, by identity (the scanner republishes the same
    /// `Arc` within its TTL).
    Scan(Arc<Scan>),
    Unsupported,
    Failed,
}

impl ScanState {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Scan(a), Self::Scan(b)) => Arc::ptr_eq(a, b),
            (Self::Unsupported, Self::Unsupported) | (Self::Failed, Self::Failed) => true,
            _ => false,
        }
    }
}

/// Everything a `/api/live` answer is a function of. `rows`
/// are the list topology — the list-row fields the scan
/// pairs processes with — so a session file that only grew (a new
/// published list with the same topology) keeps the entry.
pub struct LiveKey {
    pub scan: ScanState,
    /// The shared managed observation, by identity; `None` without a host
    /// directory.
    pub runtime: Option<Arc<RuntimeSnapshot>>,
    pub generation: Generation,
    pub remote_generation: u64,
    pub rows: Arc<[SessionRow]>,
    pub sdk_uids: Vec<String>,
    pub sdk_child_uids: Vec<String>,
    pub retained_sdk_uids: Vec<String>,
}

impl LiveKey {
    fn same(&self, other: &Self) -> bool {
        self.scan.same(&other.scan)
            && match (&self.runtime, &other.runtime) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
            && self.generation == other.generation
            && self.remote_generation == other.remote_generation
            && (Arc::ptr_eq(&self.rows, &other.rows) || self.rows == other.rows)
            && self.sdk_uids == other.sdk_uids
            && self.sdk_child_uids == other.sdk_child_uids
            && self.retained_sdk_uids == other.retained_sdk_uids
    }
}

struct LiveEntry {
    key: LiveKey,
    /// The assembled body without its per-request fields (`managed.cache`,
    /// `scan.cache`, `scan.spawned_recorded`), which the handler fills in.
    response: Arc<Value>,
}

struct TermEntry {
    sdk_sessions: Vec<Value>,
    built: Instant,
    generation: Generation,
    value: Arc<Value>,
    bytes: Bytes,
}

struct ReceiptsEntry {
    built: Instant,
    generation: Generation,
    records: Arc<Vec<Record>>,
}

pub struct CatalogDocCache {
    node_id: String,
    document: Arc<Value>,
    pub by_uid: HashMap<String, process_links::Session>,
    pub sessions: Vec<process_links::Session>,
    pub identities: BTreeMap<(String, String), String>,
}

struct CatalogWireEntry {
    node_id: String,
    boot_id: String,
    document: Arc<Value>,
    owners: Vec<process_links::agent::Owner>,
    full_bytes: Arc<[u8]>,
    bindings_bytes: Arc<[u8]>,
}

#[cfg(target_os = "linux")]
fn local_directory(path: &Path) -> bool {
    rustix::fs::statfs(path).is_ok_and(|s| {
        matches!(
            s.f_type as u64,
            0xef53 | 0x9123683e | 0x58465342 | 0x01021994 | 0x794c7630
        )
    })
}

#[cfg(not(target_os = "linux"))]
fn local_directory(_: &Path) -> bool {
    false
}

struct FinalScreensCache {
    root: PathBuf,
    local_dir: bool,
    dir_version: Option<FileVersion>,
    by_id: HashMap<String, (FileVersion, final_screen::Entry)>,
    newest: BTreeMap<String, final_screen::Entry>,
}

type TopologyCache = (Arc<Value>, Arc<[SessionRow]>);
type ActiveProcessesCache = (Arc<Scan>, Arc<[SessionRow]>, Arc<ActiveProcesses>);
type AttributionCache = (
    Arc<Scan>,
    Arc<[SessionRow]>,
    Arc<IndexMap<String, Vec<i64>>>,
);
pub type CatalogFrames = (Arc<[u8]>, Arc<[u8]>);

#[derive(Default)]
pub struct PollCache {
    live: Mutex<Option<LiveEntry>>,
    topology: Mutex<Option<TopologyCache>>,
    catalog_doc: Mutex<Option<Arc<CatalogDocCache>>>,
    active_processes: Mutex<Option<ActiveProcessesCache>>,
    attribution: Mutex<Option<AttributionCache>>,
    catalog_wire: Mutex<Option<CatalogWireEntry>>,
    term_list: Mutex<Option<TermEntry>>,
    receipts: Mutex<Option<ReceiptsEntry>>,
    final_screens: Mutex<Option<FinalScreensCache>>,
    settled_continuations: Mutex<Option<(u64, HashSet<String>)>>,
    /// Single flight for the receipt list refresh: a second poll arriving
    /// during one waits for it instead of asking the coordinator again.
    pub receipts_flight: tokio::sync::Mutex<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl PollCache {
    /// Cached topology rows extracted from a published `recent_document`.
    pub fn topology(&self, document: &Arc<Value>) -> Arc<[SessionRow]> {
        {
            let cache = lock(&self.topology);
            if let Some((cached_doc, rows)) = cache.as_ref()
                && Arc::ptr_eq(cached_doc, document)
            {
                return rows.clone();
            }
        }
        let built: Arc<[SessionRow]> = topology(document).into();
        *lock(&self.topology) = Some((document.clone(), built.clone()));
        built
    }

    /// The `/api/live` body assembled from exactly these sources.
    pub fn live(&self, key: &LiveKey) -> Option<Arc<Value>> {
        let cache = lock(&self.live);
        let entry = cache.as_ref()?;
        entry.key.same(key).then(|| entry.response.clone())
    }

    pub fn store_live(&self, key: LiveKey, response: Arc<Value>) {
        *lock(&self.live) = Some(LiveEntry { key, response });
    }

    /// The most recently assembled `/api/live` body regardless of key. Used by
    /// the cheap per-session runtime read, which must not recompute a full-fleet
    /// scan: it reports fresh SDK status plus the last known external/tmux
    /// membership, and a background full refresh corrects any staleness.
    pub fn latest_live(&self) -> Option<Arc<Value>> {
        lock(&self.live)
            .as_ref()
            .map(|entry| entry.response.clone())
    }

    /// The `/api/term/list` bytes assembled under `generation`, younger than [`TERM_LIST_TTL`].
    pub fn term_list(&self, generation: Generation, sdk_sessions: &[Value]) -> Option<Bytes> {
        let cache = lock(&self.term_list);
        let entry = cache.as_ref()?;
        (entry.generation == generation
            && entry.built.elapsed() < TERM_LIST_TTL
            && entry.sdk_sessions == sdk_sessions)
            .then(|| entry.bytes.clone())
    }

    /// The `/api/term/list` JSON value assembled under `generation`, younger than [`TERM_LIST_TTL`].
    pub fn term_list_value(
        &self,
        generation: Generation,
        sdk_sessions: &[Value],
    ) -> Option<Arc<Value>> {
        let cache = lock(&self.term_list);
        let entry = cache.as_ref()?;
        (entry.generation == generation
            && entry.built.elapsed() < TERM_LIST_TTL
            && entry.sdk_sessions == sdk_sessions)
            .then(|| entry.value.clone())
    }

    pub fn store_term_list(
        &self,
        generation: Generation,
        sdk_sessions: Vec<Value>,
        value: Arc<Value>,
        bytes: Bytes,
    ) {
        *lock(&self.term_list) = Some(TermEntry {
            built: Instant::now(),
            sdk_sessions,
            generation,
            value,
            bytes,
        });
    }
}

impl PollCache {
    /// The receipt list refreshed under `generation` less than
    /// [`RECEIPTS_TTL`] ago.
    pub fn receipts(&self, generation: Generation) -> Option<Arc<Vec<Record>>> {
        self.receipts_at(generation, Instant::now())
    }

    fn receipts_at(&self, generation: Generation, now: Instant) -> Option<Arc<Vec<Record>>> {
        let cache = lock(&self.receipts);
        let entry = cache.as_ref()?;
        (entry.generation == generation
            && now.saturating_duration_since(entry.built) < RECEIPTS_TTL)
            .then(|| entry.records.clone())
    }

    pub fn store_receipts(&self, generation: Generation, records: Arc<Vec<Record>>) {
        self.store_receipts_at(generation, records, Instant::now());
    }

    fn store_receipts_at(&self, generation: Generation, records: Arc<Vec<Record>>, built: Instant) {
        *lock(&self.receipts) = Some(ReceiptsEntry {
            built,
            generation,
            records,
        });
    }

    /// Cached collector session catalog + `(source, sid) -> uid` map for a published `document`.
    pub fn catalog_doc(
        &self,
        node_id: &str,
        document: &Arc<Value>,
        rows: &[SessionRow],
    ) -> Arc<CatalogDocCache> {
        {
            let cache = lock(&self.catalog_doc);
            if let Some(entry) = cache.as_ref()
                && entry.node_id == node_id
                && Arc::ptr_eq(&entry.document, document)
            {
                return entry.clone();
            }
        }
        let titles: HashMap<_, _> = document["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| Some((v["uid"].as_str()?, v["title"].as_str()?)))
            .collect();
        let mut by_uid = HashMap::with_capacity(rows.len());
        let mut sessions = Vec::with_capacity(rows.len());
        let mut identities = BTreeMap::new();
        for row in rows {
            let session = process_links::Session {
                node_id: node_id.to_owned(),
                source: row.source.clone(),
                sid: row.sid.clone(),
                title: titles.get(row.uid.as_str()).map(|s| (*s).to_owned()),
                created: row.created_ts(),
            };
            identities.insert((row.source.clone(), row.sid.clone()), row.uid.clone());
            by_uid.insert(row.uid.clone(), session.clone());
            sessions.push(session);
        }
        sessions.sort_by(|a, b| (&a.source, &a.sid).cmp(&(&b.source, &b.sid)));
        let built = Arc::new(CatalogDocCache {
            node_id: node_id.to_owned(),
            document: document.clone(),
            by_uid,
            sessions,
            identities,
        });
        *lock(&self.catalog_doc) = Some(built.clone());
        built
    }

    /// Cached `Scan::active_processes` result for an unchanged `(scan, rows)` pair.
    pub fn active_processes(
        &self,
        scan: &Arc<Scan>,
        rows: &Arc<[SessionRow]>,
    ) -> Arc<ActiveProcesses> {
        {
            let cache = lock(&self.active_processes);
            if let Some((cached_scan, cached_rows, active)) = cache.as_ref()
                && Arc::ptr_eq(cached_scan, scan)
                && Arc::ptr_eq(cached_rows, rows)
            {
                return active.clone();
            }
        }
        let active = Arc::new(scan.active_processes(rows));
        *lock(&self.active_processes) = Some((scan.clone(), rows.clone(), active.clone()));
        active
    }

    /// Cached `Scan::attribution_processes` result for an unchanged `(scan, rows)` pair.
    pub fn attribution(
        &self,
        scan: &Arc<Scan>,
        rows: &Arc<[SessionRow]>,
    ) -> Arc<IndexMap<String, Vec<i64>>> {
        {
            let cache = lock(&self.attribution);
            if let Some((cached_scan, cached_rows, owned)) = cache.as_ref()
                && Arc::ptr_eq(cached_scan, scan)
                && Arc::ptr_eq(cached_rows, rows)
            {
                return owned.clone();
            }
        }
        let active = self.active_processes(scan, rows);
        let owned = Arc::new(scan.attribution_from_active(rows, &active));
        *lock(&self.attribution) = Some((scan.clone(), rows.clone(), owned.clone()));
        owned
    }

    /// Pre-serialized `Request::Catalog` frames (`bindings_only` false/true) for unchanged inputs.
    pub fn catalog_wire(
        &self,
        node_id: &str,
        boot_id: &str,
        document: &Arc<Value>,
        owners: &[process_links::agent::Owner],
        sessions: &[process_links::Session],
    ) -> std::io::Result<CatalogFrames> {
        {
            let cache = lock(&self.catalog_wire);
            if let Some(entry) = cache.as_ref()
                && entry.node_id == node_id
                && entry.boot_id == boot_id
                && Arc::ptr_eq(&entry.document, document)
                && entry.owners == owners
            {
                return Ok((entry.full_bytes.clone(), entry.bindings_bytes.clone()));
            }
        }
        let request = process_links::agent::Request::Catalog(process_links::agent::Catalog {
            node_id: node_id.to_owned(),
            boot_id: boot_id.to_owned(),
            owners: owners.to_vec(),
            sessions: sessions.to_vec(),
        });
        let full_bytes: Arc<[u8]> = process_links::agent::encode_request(&request, false)?.into();
        let bindings_bytes: Arc<[u8]> =
            process_links::agent::encode_request(&request, true)?.into();
        *lock(&self.catalog_wire) = Some(CatalogWireEntry {
            node_id: node_id.to_owned(),
            boot_id: boot_id.to_owned(),
            document: document.clone(),
            owners: owners.to_vec(),
            full_bytes: full_bytes.clone(),
            bindings_bytes: bindings_bytes.clone(),
        });
        Ok((full_bytes, bindings_bytes))
    }

    /// Newest final screen per host name under `root`, caching each
    /// `screens/<id>/meta.json` by `(id, FileVersion)` and pruning removed directories.
    pub fn final_screens(&self, root: &Path) -> BTreeMap<String, final_screen::Entry> {
        let screens_dir = root.join(final_screen::SCREENS_SUBDIR);
        let dir_version = FileVersion::read(&screens_dir);
        let has_root_cache = {
            let cache = lock(&self.final_screens);
            if let Some(cached) = cache.as_ref().filter(|cached| cached.root == root) {
                if cached.local_dir && dir_version.is_some() && cached.dir_version == dir_version {
                    return cached.newest.clone();
                }
                true
            } else {
                false
            }
        };
        if !has_root_cache {
            let local_dir = dir_version.is_some() && local_directory(&screens_dir);
            let listed = final_screen::list(root).unwrap_or_default();
            let mut by_id = HashMap::with_capacity(listed.len());
            let mut newest = BTreeMap::new();
            for entry in listed {
                if let Some(version) =
                    FileVersion::read(&screens_dir.join(&entry.id).join("meta.json"))
                {
                    by_id.insert(entry.id.clone(), (version, entry.clone()));
                }
                newest.entry(entry.name.clone()).or_insert(entry);
            }
            let dir_version = if local_dir {
                FileVersion::read(&screens_dir).filter(|after| Some(after) == dir_version.as_ref())
            } else {
                None
            };
            *lock(&self.final_screens) = Some(FinalScreensCache {
                root: root.to_path_buf(),
                local_dir,
                dir_version,
                by_id,
                newest: newest.clone(),
            });
            return newest;
        }
        let entries = match std::fs::read_dir(&screens_dir) {
            Ok(entries) => entries,
            Err(error) => {
                if error.kind() == std::io::ErrorKind::NotFound {
                    let mut cache = lock(&self.final_screens);
                    if let Some(cached) = cache.as_mut().filter(|cached| cached.root == root) {
                        cached.by_id.clear();
                        cached.newest.clear();
                        cached.dir_version = None;
                        cached.local_dir = false;
                    }
                }
                return BTreeMap::new();
            }
        };
        let mut found = Vec::new();
        let mut incomplete_dir = false;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(id) = name.to_str() else { continue };
            let path = entry.path();
            if !final_screen::valid_id(id) || !path.is_dir() {
                continue;
            }
            let meta_path = path.join("meta.json");
            let Some(version) = FileVersion::read(&meta_path) else {
                incomplete_dir = true;
                continue;
            };
            found.push((id.to_owned(), meta_path, version));
        }
        let mut resolved = Vec::with_capacity(found.len());
        let mut misses = Vec::new();
        let mut seen_ids = HashSet::with_capacity(found.len());
        {
            let cache = lock(&self.final_screens);
            let same_root = cache.as_ref().filter(|cached| cached.root == root);
            for (id, meta_path, version) in found {
                seen_ids.insert(id.clone());
                if let Some((cached_ver, cached_entry)) =
                    same_root.and_then(|cached| cached.by_id.get(&id))
                    && cached_ver == &version
                {
                    resolved.push(cached_entry.clone());
                } else {
                    misses.push((id, meta_path));
                }
            }
        }
        let mut loaded = Vec::with_capacity(misses.len());
        for (id, meta_path) in misses {
            let Ok(mut file) = std::fs::File::open(&meta_path) else {
                incomplete_dir = true;
                continue;
            };
            let Ok(metadata) = file.metadata() else {
                incomplete_dir = true;
                continue;
            };
            let Some(actual_version) = FileVersion::from_metadata(&metadata) else {
                incomplete_dir = true;
                continue;
            };
            let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or(0));
            if file.read_to_end(&mut bytes).is_err() {
                incomplete_dir = true;
                continue;
            }
            let Ok(meta) = serde_json::from_slice::<Value>(&bytes) else {
                incomplete_dir = true;
                continue;
            };
            let entry = parse_final_screen_entry(id.clone(), &meta);
            resolved.push(entry.clone());
            loaded.push((id, actual_version, entry));
        }
        resolved.sort_by(|a, b| {
            b.created_ms
                .cmp(&a.created_ms)
                .then_with(|| b.id.cmp(&a.id))
        });
        let mut newest = BTreeMap::new();
        for entry in resolved {
            newest.entry(entry.name.clone()).or_insert(entry);
        }
        let local_dir = dir_version.is_some() && local_directory(&screens_dir);
        let settled_dir_version = if local_dir && !incomplete_dir {
            FileVersion::read(&screens_dir).filter(|after| Some(after) == dir_version.as_ref())
        } else {
            None
        };
        {
            let mut cache = lock(&self.final_screens);
            let target = match cache.as_mut() {
                Some(existing) if existing.root == root => existing,
                _ => {
                    *cache = Some(FinalScreensCache {
                        root: root.to_path_buf(),
                        local_dir,
                        dir_version: None,
                        by_id: HashMap::with_capacity(seen_ids.len()),
                        newest: BTreeMap::new(),
                    });
                    cache.as_mut().expect("initialized cache")
                }
            };
            target.local_dir = local_dir;
            target.dir_version = settled_dir_version;
            target.newest = newest.clone();
            target.by_id.retain(|id, _| seen_ids.contains(id));
            for (id, version, entry) in loaded {
                target.by_id.insert(id, (version, entry));
            }
        }
        newest
    }

    pub fn continuation_settled(&self, metadata_revision: u64, record_id: &str) -> bool {
        let cache = lock(&self.settled_continuations);
        cache
            .as_ref()
            .is_some_and(|(rev, ids)| *rev == metadata_revision && ids.contains(record_id))
    }

    pub fn mark_continuation_settled(&self, metadata_revision: u64, record_id: String) {
        let mut cache = lock(&self.settled_continuations);
        match cache.as_mut() {
            Some((rev, ids)) if *rev == metadata_revision => {
                ids.insert(record_id);
            }
            _ => {
                let mut ids = HashSet::new();
                ids.insert(record_id);
                *cache = Some((metadata_revision, ids));
            }
        }
    }
}

fn parse_final_screen_entry(id: String, meta: &Value) -> final_screen::Entry {
    let num = |key: &str| meta.get(key).and_then(Value::as_u64).unwrap_or(0);
    final_screen::Entry {
        id,
        name: meta
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        created_ms: num("created_ms"),
        ended_ms: num("ended_ms"),
        exit: meta.get("exit").cloned().unwrap_or(Value::Null),
    }
}

/// The list rows paired with processes, in published order.
pub fn topology(document: &Value) -> Vec<SessionRow> {
    document["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(SessionRow::from_value)
        .collect()
}
