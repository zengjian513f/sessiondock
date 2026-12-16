//! Lazy session index: directory walk + `stat` + bounded
//! per-file head/tail summaries, cached by file stamp, read in parallel.
//! Design: docs/read-model.md. No startup parse, no session or byte caps,
//! one file's change never fails the list. Summaries are the only source for
//! `/api/sessions` rows, ownership/fork graphs, native ids and trash file sets.
//!
//! # Public API (the `SessionStore` facade in `sessions/mod.rs` is the caller)
//!
//! ```text
//! let index = Index::new(roots, codex_index);        // roots canonicalized once
//! let snapshot = index.refresh(force)?;              // Arc<IndexSnapshot>
//! snapshot.row_arcs()      -> &[Arc<Value>] sorted row arcs (updated desc, uid asc)
//! snapshot.sessions()      -> &[Value] the sorted rows (materialized on demand)
//! snapshot.sig()           -> &str     sha1 of the serialized rows
//! snapshot.candidate(uid)  -> Option<&CandidateRef>  path/source/stamp/native id/owner
//! snapshot.candidates()    -> iterator over every physical entry (agents included)
//! snapshot.agent(owner, id)-> Option<&CandidateRef>  a healthy agent of `owner`
//! snapshot.thread(src, id) -> Result<&CandidateRef>  Codex fixed-prefix parent (501/409)
//! snapshot.catalog()       -> crate::runtime::NativeCatalog (verified, from summaries)
//! list_document_at(rows, sig, built_at) -> Value     assemble signed list envelope
//! ```
//!
//! `refresh(false)` returns the previous snapshot within [`CHECK_TTL`] unless
//! the Codex name index changed; `refresh(true)` rescans. A rescan is a
//! directory walk (the recursive shapes) plus one `stat`
//! per file. File symlinks and Claude project/session directory aliases are
//! followed (`glob`); recursive Codex directory aliases are not
//! entered. Only files whose stamp
//! (`dev/ino/size/mtime_ns`) changed are re-read, on a bounded pool of
//! [`DEFAULT_WORKERS`] threads, each read bounded to the head/tail sizes in
//! [`summary`]. A file whose stamp changes across the read is re-read up to
//! [`READ_ATTEMPTS`] times and otherwise published with the stamp of the bytes
//! read; a file that vanishes is simply absent from the snapshot.
//!
//! Rows carry no `cursor`: the message cursor's `anchor` needs the projection
//! of the whole file and belongs to the per-session view. `CandidateRef`
//! exposes `committed` and `cursor_head` so the facade seeds the physical
//! `cursor: {end, head}` of every supported row (docs/history-pages.md).
//! Persisted metadata enrichment (stars, fork visibility, pins) is applied by
//! the facade per row on top of `row_arcs()`, streaming SHA-1 over row bytes
//! and assembling envelopes on demand via [`list_document_at`].
//!
//! One more bounded read serves `agent_items[].active`: for each
//! Claude main transcript that owns a sidecar whose last turn is open, the
//! stop notices are scanned from the owner file incrementally by committed
//! offset ([`agent_stops`]), cached by the owner's stamp, in the same
//! parallel pool. A hot refresh with unchanged stamps reads nothing; an
//! owner an active CLI appends to is read from its last consumed LF only.
//!
//! # What summaries cannot know (documented deltas from the old full parse)
//!
//! - `supported`/`migration_warnings` reflect only the head and tail:
//!   content-shape errors and bad `history_base` fail the row, corrupt lines,
//!   duplicate `session_meta` and unknown record kinds are counted, all only
//!   when they fall in those regions; Claude lineage notes (missing ancestor,
//!   cycle, missing leaf) and content-block notes need the projection and
//!   appear on the detail view only. Unknown-kind counts are exact for files the tail covers whole
//!   (≤ 512 KiB) and partial otherwise; they count records regardless of the
//!   active lineage. Complete native files are opened on demand.
//! - Corrections of the old rows: Codex `updated` is the latest
//!   conversation activity timestamp (or creation time), a Codex rollout
//!   without a user message is titled `(无标题) <stem[:16]>`, Claude titles
//!   follow `_title_from_text` (first plain line, 90 chars) and custom titles
//!   are kept verbatim, Claude `cwd` falls back to the tail majority and then
//!   the project directory name.
//! - Native ids and conflicts come from the head/tail records seen.
//! - A Codex head is 120 pieces, a Claude head 40.
//! - Current Claude/Codex models and Codex turn/activity state use a scalar scan
//!   (`native_state`): backwards to the latest model/boundary/activity on cold reads,
//!   only new complete lines on append.
//!   Metadata windows cannot close a turn merely by losing its start event.

pub mod agent_stops;
pub mod graph;
pub mod names;
mod native_state;
pub mod summary;
mod titles;
mod watch;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cap_fs_ext::{DirExt, MetadataExt};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, Metadata};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use super::{NativeCatalogEntry, SessionError, SessionRoots, uid_for};
use agent_stops::{StopScan, Stops};
use graph::CutCheck;
use summary::owner_path;
use summary::{DataFile, HEAD_BYTES, Input, RowSummary, SidecarBytes, TAIL_BYTES};

/// Rows younger than this are reused by `refresh(false)`.
pub const CHECK_TTL: Duration = Duration::from_millis(500);
/// Summary reads run on at most this many threads.
pub const DEFAULT_WORKERS: usize = 16;
/// Re-reads when a file's stamp changes across a summary read.
pub const READ_ATTEMPTS: usize = 3;
/// File version: `dev/ino/size/mtime_ns`. Equal stamps mean the cached
/// summary is still the summary of these bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Stamp {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime_ns: u128,
}

impl Stamp {
    fn of(meta: &Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.len(),
            mtime_ns: meta
                .modified()
                .ok()
                .map(cap_std::time::SystemTime::into_std)
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |duration| duration.as_nanos()),
        }
    }
}

/// One physical entry of the candidate table.
#[derive(Clone, Debug)]
pub struct CandidateRef {
    pub uid: String,
    pub source: &'static str,
    pub root: PathBuf,
    /// Display/UID path: the JSONL file, or the Grok session directory.
    pub path: PathBuf,
    /// The JSONL data file (Grok: `chat_history.jsonl`, may not exist).
    pub data: PathBuf,
    /// `agent-*.meta.json` (Claude sidecar) or `summary.json` (Grok).
    pub summary_path: Option<PathBuf>,
    /// Data file stamp; `None` only for a Grok session without a chat file.
    pub stamp: Option<Stamp>,
    pub summary_stamp: Option<Stamp>,
    /// Agent id for sidecar transcripts and Codex subagent rollouts.
    pub agent_id: Option<String>,
    /// Root owner uid of a healthy agent (the main session it is listed under).
    pub owner: Option<String>,
    /// Why an agent has no owner: 409 ambiguous Codex id, or 501 when its owner
    /// is not indexed (no row at all) or the relation is broken.
    /// Opening the agent's uid directly answers with this error.
    pub owner_error: Option<SessionError>,
    pub summary: Arc<RowSummary>,
}

impl CandidateRef {
    /// Native immutable rollout identity, independent of the stable thread id.
    /// Initial files end in the thread UUID; rotated files append `_rolloutUUID`.
    /// Legacy/non-native filenames keep the older ordinal-based resolver.
    pub fn codex_rollout_id(&self) -> Option<&str> {
        if self.source != "codex" || self.summary.native_id.as_ref().ok() != Some(&self.summary.sid)
        {
            return None;
        }
        codex_rollout_id(&self.data, &self.summary.sid)
    }
    /// A subagent transcript (owned or not).
    pub fn is_agent(&self) -> bool {
        self.agent_id.is_some()
    }
    /// Offset after the last complete record, when the tail showed it.
    pub fn committed(&self) -> Option<u64> {
        self.summary.committed
    }
    /// `rs-m2-1` physical head hash of the committed prefix.
    pub fn cursor_head(&self) -> Option<&str> {
        self.summary.cursor_head.as_deref()
    }
}

/// Parse the native filename only when its stable identity agrees with the
/// session_meta header. Used both by summaries and independently parsed prefixes.
pub(crate) fn codex_rollout_id<'a>(path: &'a Path, sid: &str) -> Option<&'a str> {
    let name = path
        .file_name()?
        .to_str()?
        .strip_prefix("rollout-")?
        .strip_suffix(".jsonl")?;
    let timestamp = name.get(..19)?;
    chrono::NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%dT%H-%M-%S").ok()?;
    let ids = name.get(19..)?.strip_prefix('-')?;
    let (thread, rollout) = ids.split_once('_').unwrap_or((ids, ids));
    let uuid = |s: &str| {
        s.len() == 36
            && s.bytes().enumerate().all(|(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }
            })
    };
    (uuid(thread) && uuid(rollout) && thread == sid).then_some(rollout)
}

type Candidates = im::OrdMap<String, Arc<CandidateRef>>;

/// Immutable published list state.
#[derive(Debug)]
pub struct IndexSnapshot {
    sessions: Vec<Arc<Value>>,
    flat_sessions: OnceLock<Vec<Value>>,
    sig: String,
    keys_generation: u64,
    candidates: Candidates,
    aliases: Arc<BTreeMap<String, String>>,
    codex_parents: Arc<BTreeSet<String>>,
    /// (source, native sid) → uids of every entry declaring it.
    threads: Arc<BTreeMap<(String, String), Vec<String>>>,
    /// Immutable Codex rollout UUID → all matching physical entries.
    rollouts: Arc<BTreeMap<String, Vec<String>>>,
    /// Owner uid → uids of its healthy agents.
    agents: Arc<BTreeMap<String, Vec<String>>>,
    catalog: im::OrdMap<String, Arc<graph::CatalogSeed>>,
}

impl IndexSnapshot {
    pub fn sessions(&self) -> &[Value] {
        self.flat_sessions
            .get_or_init(|| self.sessions.iter().map(|row| (**row).clone()).collect())
            .as_slice()
    }
    pub(super) fn row_arcs(&self) -> &[Arc<Value>] {
        &self.sessions
    }
    pub(super) fn keys_generation(&self) -> u64 {
        self.keys_generation
    }
    pub fn sig(&self) -> &str {
        &self.sig
    }
    pub fn candidate(&self, uid: &str) -> Option<&CandidateRef> {
        self.candidates
            .get(uid)
            .or_else(|| {
                self.aliases
                    .get(uid)
                    .and_then(|canonical| self.candidates.get(canonical))
            })
            .map(Arc::as_ref)
    }
    pub fn candidates(&self) -> impl Iterator<Item = &CandidateRef> {
        self.candidates.values().map(Arc::as_ref)
    }
    /// The healthy agent `id` listed under the main session `owner`
    /// (`row["agent_items"]`), by exact id; never by joining paths.
    pub fn agent(&self, owner: &str, id: &str) -> Option<&CandidateRef> {
        self.agents
            .get(owner)?
            .iter()
            .filter_map(|uid| self.candidates.get(uid))
            .find(|entry| entry.agent_id.as_deref() == Some(id))
            .map(Arc::as_ref)
    }
    /// The unique main (non-subagent) `source` transcript declaring the
    /// native thread id `sid`: a Codex fixed-prefix parent
    /// (`views::Dependencies::thread`). 501 when unindexed or a subagent
    /// file, 409 when the id is ambiguous — the graph's own rules.
    pub fn thread(&self, source: &str, sid: &str) -> Result<&CandidateRef, SessionError> {
        if source != "codex" {
            return Err(SessionError::new(501, "此数据源没有分叉父历史"));
        }
        if sid.is_empty() {
            return Err(SessionError::new(501, "历史依赖或子代理缺少父线程 ID"));
        }
        match self
            .threads
            .get(&(source.to_owned(), sid.to_owned()))
            .map(Vec::as_slice)
        {
            Some([uid]) => {
                let entry = &self.candidates[uid];
                if entry.summary.agent.is_some() {
                    return Err(SessionError::new(
                        501,
                        "分叉历史不能把子代理文件当作主线程父历史",
                    ));
                }
                Ok(entry)
            }
            Some(_) => Err(SessionError::new(409, "父线程 ID 在已配置索引中存在歧义")),
            None => Err(SessionError::new(
                501,
                "父线程不在已配置索引中，请确认显式数据源包含其原生文件",
            )),
        }
    }
    pub fn thread_from(
        &self,
        source: &str,
        sid: &str,
        child: &str,
        base: &Value,
    ) -> Result<&CandidateRef, SessionError> {
        if source == "codex"
            && let Some(parent) = graph::rollout_parent(&self.candidates, &self.rollouts, sid)
        {
            return parent;
        }
        if source == "codex"
            && let Some(ids) = self.threads.get(&(source.to_owned(), sid.to_owned()))
            && ids.len() > 1
        {
            return graph::physical_parent(
                ids.iter()
                    .map(|uid| self.candidates[uid].as_ref())
                    .collect(),
                child,
                base,
            )
            .ok_or_else(|| SessionError::new(409, "父线程 ID 在已配置索引中存在歧义"));
        }
        self.thread(source, sid)
    }

    /// The declared physical fixed-prefix chain of a main Codex transcript,
    /// nearest parent first, from summaries alone (`Graph::chain` without the
    /// cut check): `(parent, cut)` pairs an open will read. Errors are the
    /// graph's own 501/409/413 codes, so a search-text version can carry the
    /// same failure the row shows instead of parsing the leaf to find it.
    pub fn physical_chain(&self, uid: &str) -> Result<Vec<(&CandidateRef, u64)>, SessionError> {
        let mut current = self
            .candidates
            .get(uid)
            .map(Arc::as_ref)
            .ok_or_else(|| SessionError::new(404, "会话不存在"))?;
        let mut chain = Vec::new();
        let mut seen = std::collections::BTreeSet::from([uid.to_owned()]);
        while let Some((sid, cut)) = graph::history_link(current)? {
            let parent = self.thread_from(
                "codex",
                sid,
                &current.uid,
                &current.summary.codex.as_ref().unwrap().history_base,
            )?;
            if !seen.insert(parent.uid.clone()) {
                return Err(SessionError::new(501, "分叉历史依赖存在循环"));
            }
            chain.push((parent, cut));
            current = parent;
        }
        Ok(chain)
    }
    /// Verified runtime identity catalog from this snapshot's summaries.
    pub fn catalog(&self) -> crate::runtime::NativeCatalog {
        let mut catalog = crate::runtime::NativeCatalog::from_native_entries(
            self.catalog
                .values()
                .map(|seed| NativeCatalogEntry {
                    uid: seed.uid.clone(),
                    source: seed.source.to_owned(),
                    declared_ids: seed.declared_ids.clone(),
                    scope: seed.scope.clone(),
                    subagent: seed.subagent,
                })
                .collect(),
            self.sessions(),
        );
        for ids in self.threads.values() {
            if let Some(entries) = graph::generations(
                ids.iter()
                    .map(|uid| self.candidates[uid].as_ref())
                    .collect(),
            ) && entries
                .iter()
                .all(|entry| self.physical_chain(&entry.uid).is_ok())
            {
                let latest = &entries.last().unwrap().uid;
                catalog.alias_generations(
                    &entries
                        .iter()
                        .map(|entry| entry.uid.clone())
                        .collect::<Vec<_>>(),
                    latest,
                );
            }
        }
        catalog
    }
}

pub(super) fn list_document_at(rows: Vec<Value>, sig: String, built_at: f64) -> Value {
    Value::Object(serde_json::Map::from_iter([
        ("sessions".into(), Value::Array(rows)),
        ("sig".into(), Value::String(sig)),
        ("built_at".into(), Value::from(built_at)),
    ]))
}

pub(super) fn epoch_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// A candidate as discovered by the walk, before any file content is read.
#[derive(Clone, Debug)]
struct Discovered {
    source: &'static str,
    root: PathBuf,
    path: PathBuf,
    data: PathBuf,
    summary_path: Option<PathBuf>,
    stamp: Option<Stamp>,
    summary_stamp: Option<Stamp>,
    events_stamp: Option<Stamp>,
    agent_id: Option<String>,
}

impl Discovered {
    fn jsonl(source: &'static str, root: &Path, path: PathBuf, stamp: Stamp) -> Self {
        Self {
            source,
            root: root.to_path_buf(),
            data: path.clone(),
            path,
            summary_path: None,
            stamp: Some(stamp),
            summary_stamp: None,
            events_stamp: None,
            agent_id: None,
        }
    }

    fn mirror(
        source: &'static str,
        root: &Path,
        path: PathBuf,
        stamp: Option<Stamp>,
        summary_stamp: Stamp,
    ) -> Self {
        Self {
            source,
            root: root.to_path_buf(),
            summary_path: Some(path.join(super::opencode::SUMMARY_FILE)),
            data: path.join(super::opencode::MESSAGES_FILE),
            path,
            stamp,
            summary_stamp: Some(summary_stamp),
            events_stamp: None,
            agent_id: None,
        }
    }

    fn key(&self) -> CacheKey {
        CacheKey {
            stamp: self.stamp,
            summary_stamp: self.summary_stamp,
            events_stamp: self.events_stamp,
        }
    }

    fn entry(&self, cached: &Cached) -> Option<CandidateRef> {
        let uid = if self.source == "kiro" {
            cached.kiro_identity.as_ref()?.0.clone()
        } else {
            uid_for(self.source, &self.path)
        };
        Some(CandidateRef {
            uid,
            source: self.source,
            root: self.root.clone(),
            path: self.path.clone(),
            data: self.data.clone(),
            summary_path: self.summary_path.clone(),
            stamp: cached.key.stamp,
            summary_stamp: cached.key.summary_stamp,
            agent_id: cached
                .summary
                .agent
                .as_ref()
                .map(|agent| agent.id.clone())
                .or_else(|| self.agent_id.clone()),
            owner: None,
            owner_error: None,
            summary: cached.summary.clone(),
        })
    }

    fn cached_entry(&self, cached: &mut Cached) -> Option<Arc<CandidateRef>> {
        let agent_id = cached
            .summary
            .agent
            .as_ref()
            .map(|agent| agent.id.as_str())
            .or(self.agent_id.as_deref());
        if let Some(existing) = &cached.entry {
            let same_uid = if self.source == "kiro" {
                cached
                    .kiro_identity
                    .as_ref()
                    .is_some_and(|identity| identity.0 == existing.uid)
            } else {
                true
            };
            if same_uid
                && existing.source == self.source
                && existing.root == self.root
                && existing.path == self.path
                && existing.data == self.data
                && existing.summary_path == self.summary_path
                && existing.stamp == cached.key.stamp
                && existing.summary_stamp == cached.key.summary_stamp
                && existing.agent_id.as_deref() == agent_id
                && existing.owner.is_none()
                && existing.owner_error.is_none()
                && Arc::ptr_eq(&existing.summary, &cached.summary)
            {
                return Some(Arc::clone(existing));
            }
        }
        let built = self.entry(cached).map(Arc::new);
        cached.entry = built.clone();
        built
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CacheKey {
    stamp: Option<Stamp>,
    summary_stamp: Option<Stamp>,
    events_stamp: Option<Stamp>,
}

type KiroIdentity = Arc<(String, Vec<String>)>;

#[derive(Clone)]
struct Cached {
    key: CacheKey,
    summary: Arc<RowSummary>,
    native_state: Option<native_state::Scan>,
    kiro_identity: Option<KiroIdentity>,
    entry: Option<Arc<CandidateRef>>,
}

struct CachedRow {
    index: usize,
    standalone: bool,
    row: Arc<Value>,
    bytes: Arc<[u8]>,
}

struct AssembledRow {
    uid: String,
    standalone: bool,
    row: Arc<Value>,
    bytes: Arc<[u8]>,
}

fn row_order(left: &Value, right: &Value) -> std::cmp::Ordering {
    right["updated"]
        .as_str()
        .cmp(&left["updated"].as_str())
        .then_with(|| left["uid"].as_str().cmp(&right["uid"].as_str()))
}

#[derive(Default)]
struct State {
    discovery: watch::DiscoveryCache,
    discovery_generation: Option<u64>,
    discovered_len: usize,
    keys_generation: u64,
    cache: HashMap<PathBuf, Cached>,
    rows: HashMap<String, CachedRow>,
    title_names: Option<Arc<names::NameIndex>>,
    /// (parent data path, parent stamp, cut) → boundary check outcome.
    cuts: HashMap<(PathBuf, Stamp, u64), CutCheck>,
    /// Claude owner data path → incremental stop-notice scan (kept while
    /// the owner is indexed, so a resumed agent continues from the last
    /// consumed offset).
    stops: HashMap<PathBuf, StopScan>,
    names: Option<Arc<names::NameIndex>>,
    snapshot: Option<Arc<IndexSnapshot>>,
    checked: Option<Instant>,
}

impl State {
    /// Replace one relationship-free row. The graph fallback still handles
    /// membership, changes to native identity and any possible dependencies.
    fn refresh_independent(
        &mut self,
        candidate: &Discovered,
        read: &ReadOutcome,
    ) -> Option<Arc<IndexSnapshot>> {
        if read.transient || read.key != candidate.key() {
            return None;
        }
        let cached = self.cache.get(&candidate.path)?;
        if cached.kiro_identity != read.kiro_identity {
            return None;
        }
        let mut cached = Cached {
            key: read.key,
            summary: read.summary.clone(),
            native_state: read.native_state.clone(),
            kiro_identity: read.kiro_identity.clone(),
            entry: None,
        };
        let updated = Arc::new(candidate.entry(&cached)?);
        cached.entry = Some(Arc::clone(&updated));
        let previous = self.snapshot.as_ref()?;
        let original = previous.candidates.get(&updated.uid)?;
        let at = self.rows.get(&updated.uid)?;
        if !at.standalone
            || original.is_agent()
            || updated.is_agent()
            || original.summary.agent.is_some()
            || updated.summary.agent.is_some()
            || original.source != updated.source
            || original.path != updated.path
            || original.root != updated.root
            || original.data != updated.data
            || original.summary_path != updated.summary_path
            || original.summary.sid != updated.summary.sid
            || original.summary.forked_from_id != updated.summary.forked_from_id
            || original.summary.continued_in_sid != updated.summary.continued_in_sid
            || updated.summary.continued_in_sid.is_some()
            || original.summary.codex != updated.summary.codex
            || original.codex_rollout_id() != updated.codex_rollout_id()
            || (updated.source == "codex"
                && (previous.codex_parents.contains(&updated.summary.sid)
                    || updated
                        .codex_rollout_id()
                        .is_some_and(|id| previous.codex_parents.contains(id))))
        {
            return None;
        }

        let (mut row, seed) = graph::independent(&updated);
        if let Some(names) = &self.names {
            names.enrich_independent(&mut row, &updated);
        }
        let exact: Arc<[u8]> = serde_json::to_vec(&row).expect("row serialize").into();
        let row = Arc::new(row);
        let mut rows = previous.sessions.clone();
        rows.remove(at.index);
        let insertion = rows.partition_point(|other| row_order(other, &row).is_lt());
        rows.insert(insertion, Arc::clone(&row));
        let slot = self.rows.get_mut(&updated.uid)?;
        slot.row = row;
        slot.bytes = exact;
        let mut hasher = Sha1::new();
        hasher.update(b"[");
        for (index, row) in rows.iter().enumerate() {
            if index != 0 {
                hasher.update(b",");
            }
            let cached = self
                .rows
                .get_mut(row["uid"].as_str().expect("indexed row"))
                .expect("indexed row");
            cached.index = index;
            hasher.update(&cached.bytes);
        }
        hasher.update(b"]");
        let sig = format!("{:x}", hasher.finalize());
        let mut candidates = previous.candidates.clone();
        let mut catalog = previous.catalog.clone();
        catalog.insert(updated.uid.clone(), Arc::new(seed));
        candidates.insert(updated.uid.clone(), updated);
        let snapshot = Arc::new(IndexSnapshot {
            sessions: rows,
            flat_sessions: OnceLock::new(),
            sig,
            keys_generation: previous.keys_generation,
            candidates,
            catalog,
            aliases: previous.aliases.clone(),
            codex_parents: previous.codex_parents.clone(),
            threads: previous.threads.clone(),
            rollouts: previous.rollouts.clone(),
            agents: previous.agents.clone(),
        });
        self.cache.insert(candidate.path.clone(), cached);
        self.snapshot = Some(snapshot.clone());
        Some(snapshot)
    }
}

pub struct Index {
    roots: SessionRoots,
    root_error: Option<String>,
    codex_index: Option<PathBuf>,
    workers: usize,
    state: Mutex<State>,
    invalidated: AtomicBool,
}

impl Index {
    /// Existing roots are canonicalized once. Missing native roots stay
    /// configured and are retried on each discovery pass.
    /// A name index without a Codex root is simply unused.
    pub fn new(roots: SessionRoots, codex_index: Option<PathBuf>) -> Self {
        Self::with_workers(roots, codex_index, DEFAULT_WORKERS)
    }

    pub fn with_workers(roots: SessionRoots, codex_index: Option<PathBuf>, workers: usize) -> Self {
        let mut root_error = None;
        let mut freeze = |configured: Option<PathBuf>| {
            configured.map(|path| match path.canonicalize() {
                Ok(canonical) if canonical.is_dir() => canonical,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    std::path::absolute(&path).unwrap_or(path)
                }
                _ => {
                    root_error = Some("已配置的数据源目录不存在或不可访问".to_owned());
                    path
                }
            })
        };
        let roots = SessionRoots {
            claude: freeze(roots.claude),
            codex: freeze(roots.codex),
            grok: freeze(roots.grok),
            grok_unified: freeze(roots.grok_unified),
            opencode: freeze(roots.opencode),
            agy: freeze(roots.agy),
            kiro: freeze(roots.kiro),
            codebuddy: freeze(roots.codebuddy),
            droid: freeze(roots.droid),
            omp: freeze(roots.omp),
        };
        Self {
            roots,
            root_error,
            codex_index,
            workers: workers.max(1),
            state: Mutex::new(State::default()),
            invalidated: AtomicBool::new(false),
        }
    }

    /// Seed a separate on-demand inventory with already parsed file summaries.
    /// Its first refresh still walks its own roots and validates every stamp.
    /// Never wait on ordinary readers or share their inventory lock.
    pub fn seed_summaries(&self, other: &Self) {
        let Ok(mut state) = self.state.try_lock() else {
            return;
        };
        if state.snapshot.is_some() || !state.cache.is_empty() {
            return;
        }
        let Ok(source) = other.state.try_lock() else {
            return;
        };
        state.cache.clone_from(&source.cache);
    }

    /// A native publication/removal bypasses the TTL on the next read. This
    /// does not wait behind a directory walk or perform one on the writer.
    pub fn invalidate(&self) {
        self.invalidated.store(true, Ordering::Release);
    }

    /// `refresh` with a caller-chosen reuse window: the previous snapshot is
    /// returned while it is younger than `ttl` (opening a
    /// view tolerates a few seconds of list staleness — the view `stat`s its
    /// own files — so the SSE publisher's 500 ms probes stop walking the
    /// roots every time).
    pub fn refresh_within(
        &self,
        force: bool,
        ttl: Duration,
    ) -> Result<Arc<IndexSnapshot>, SessionError> {
        if let Some(reason) = &self.root_error {
            return Err(SessionError::new(400, reason));
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| SessionError::new(500, "会话索引锁不可用"))?;
        if self.invalidated.swap(false, Ordering::AcqRel) {
            state.checked = None;
        }
        if !force
            && let Some(snapshot) = &state.snapshot
            && state.checked.is_some_and(|at| at.elapsed() < ttl)
            && !self.names_changed(&state)?
        {
            return Ok(snapshot.clone());
        }
        let (discovered, discovery_gen) = state.discovery.discover(&self.roots)?;
        if state.snapshot.is_some()
            && state.discovery_generation == Some(discovery_gen)
            && state.discovered_len == state.cache.len()
            && !self.names_changed(&state)?
        {
            state.checked = Some(Instant::now());
            return Ok(state.snapshot.clone().expect("checked above"));
        }
        // Unchanged walk: the same files with the same stamps
        // and the same names file describe the snapshot already published —
        // every row, cut and stop scan is a function of those stamps. Skip the
        // rebuild (graph, rows, serialization, signature) and only refresh
        // the TTL, so the SSE publisher's 500 ms probes and every `open`
        // past the TTL avoid rebuilding rows when stamps match.
        if state.snapshot.is_some()
            && discovered.len() == state.cache.len()
            && discovered.iter().all(|candidate| {
                state
                    .cache
                    .get(&candidate.path)
                    .is_some_and(|cached| cached.key == candidate.key())
            })
            && !self.names_changed(&state)?
        {
            state.discovery_generation = Some(discovery_gen);
            state.discovered_len = discovered.len();
            state.checked = Some(Instant::now());
            return Ok(state.snapshot.clone().expect("checked above"));
        }
        let names = self
            .codex_index
            .as_deref()
            .map(|path| names::load(path, state.names.as_ref()))
            .transpose()?;

        // Warm path: every unchanged stamp reuses its summary in place; only
        // changed or new files are read, in parallel.
        let pending: Vec<&Discovered> = discovered
            .iter()
            .filter(|candidate| {
                state
                    .cache
                    .get(&candidate.path)
                    .is_none_or(|cached| cached.key != candidate.key())
            })
            .collect();
        let results = self.read_all(&pending, &state.cache);
        let live_paths: HashSet<&Path> = discovered
            .iter()
            .map(|candidate| candidate.path.as_path())
            .collect();
        let same_names = match (&state.names, &names) {
            (None, None) => true,
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            _ => false,
        };
        // A single existing path changed; the set test also excludes a
        // concurrent removal hidden by a duplicated discovery path.
        if same_names
            && live_paths.len() == discovered.len()
            && live_paths.len() == state.cache.len()
            && let ([candidate], [Some(read)]) = (pending.as_slice(), results.as_slice())
            && let Some(snapshot) = state.refresh_independent(candidate, read)
        {
            state.discovery_generation = Some(discovery_gen);
            state.checked = Some(Instant::now());
            return Ok(snapshot);
        }
        state
            .cache
            .retain(|path, _| live_paths.contains(path.as_path()));
        let mut transient = Vec::new();
        for (candidate, outcome) in pending.into_iter().zip(results) {
            let Some(read) = outcome else {
                state.cache.remove(&candidate.path);
                continue;
            };
            if read.transient {
                transient.push(candidate.path.clone());
            }
            let mut cached = Cached {
                key: read.key,
                summary: read.summary,
                native_state: read.native_state,
                kiro_identity: read.kiro_identity,
                entry: None,
            };
            cached.entry = candidate.entry(&cached).map(Arc::new);
            state.cache.insert(candidate.path.clone(), cached);
        }

        let mut entries = Candidates::new();
        let mut aliases = BTreeMap::new();
        for candidate in discovered.iter() {
            let Some(cached) = state.cache.get_mut(&candidate.path) else {
                continue;
            };
            if candidate.source == "kiro"
                && let Some(identity) = &cached.kiro_identity
            {
                let (uid, old_uids) = identity.as_ref();
                for alias in old_uids.iter().filter(|alias| *alias != uid) {
                    aliases.insert(alias.clone(), uid.clone());
                }
            }
            if let Some(entry) = candidate.cached_entry(cached) {
                entries.insert(entry.uid.clone(), entry);
            }
        }
        let stops = self.refresh_stops(&mut state, &entries);
        let mut cuts = std::mem::take(&mut state.cuts);
        let mut next_cuts = HashMap::new();
        let mut check = |parent: &CandidateRef, cut: u64| -> CutCheck {
            let Some(stamp) = parent.stamp else {
                return CutCheck::Unreadable;
            };
            let key = (parent.data.clone(), stamp, cut);
            let outcome = cuts
                .remove(&key)
                .unwrap_or_else(|| check_cut(&parent.root, &parent.data, stamp, cut));
            next_cuts.insert(key, outcome);
            outcome
        };
        let mut aliases_by_uid: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (alias, uid) in &aliases {
            aliases_by_uid.entry(uid).or_default().push(alias);
        }
        let built = {
            let prev_snapshot = state.snapshot.as_ref();
            let prev_rows = &state.rows;
            graph::build(
                &entries,
                &mut check,
                &stops,
                prev_snapshot.map(|snap| &snap.catalog),
                |uid, entry| {
                    (entry.source != "codex" || same_names)
                        && (entry.source != "kiro" || !aliases_by_uid.contains_key(uid))
                        && prev_snapshot.is_some_and(|snap| {
                            snap.candidates.get(uid).is_some_and(|prev_entry| {
                                prev_entry.source == entry.source
                                    && prev_entry.path == entry.path
                                    && prev_entry.stamp.is_none() == entry.stamp.is_none()
                                    && Arc::ptr_eq(&prev_entry.summary, &entry.summary)
                            }) && prev_rows.get(uid).is_some_and(|cached| {
                                cached.standalone
                                    && snap
                                        .row_arcs()
                                        .get(cached.index)
                                        .is_some_and(|row| row["uid"].as_str() == Some(uid))
                            })
                        })
                },
            )
        };
        state.cuts = next_cuts;
        let mut agents: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (agent, owner) in &built.owners {
            if let Some(entry) = entries.get_mut(agent).map(Arc::make_mut) {
                entry.owner = Some(owner.clone());
            }
            agents.entry(owner.clone()).or_default().push(agent.clone());
        }
        for (agent, error) in built.agent_errors {
            if let Some(entry) = entries.get_mut(&agent).map(Arc::make_mut) {
                entry.owner_error = Some(error);
            }
        }
        let mut threads: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
        let mut codex_parents = BTreeSet::new();
        for (uid, entry) in &entries {
            if let Some(codex) = &entry.summary.codex {
                codex_parents.extend(
                    [
                        codex.forked_from_id.as_str(),
                        codex.history_base["thread_id"].as_str().unwrap_or_default(),
                        codex.parent_thread_id.as_str(),
                    ]
                    .into_iter()
                    .filter(|sid| !sid.is_empty())
                    .map(str::to_owned),
                );
            }
            if !entry.summary.sid.is_empty() {
                threads
                    .entry((entry.source.to_owned(), entry.summary.sid.clone()))
                    .or_default()
                    .push(uid.clone());
            }
        }
        let mut fresh_meta = Vec::with_capacity(built.fresh_rows.len());
        let mut fresh_values = Vec::with_capacity(built.fresh_rows.len());
        for (uid, standalone, row) in built.fresh_rows {
            let standalone = standalone
                && (row["source"] != "kiro" || !aliases_by_uid.contains_key(uid.as_str()));
            fresh_meta.push((uid, standalone));
            fresh_values.push(row);
        }
        if let Some(names) = &names {
            names.enrich(&mut fresh_values, &entries);
        }
        for row in &mut fresh_values {
            if row["source"] == "kiro"
                && let Some(uid) = row["uid"].as_str()
                && let Some(previous) = aliases_by_uid.get(uid)
            {
                row["aliases"] = json!(previous);
            }
        }
        let total_rows = built.reused_uids.len() + fresh_values.len();
        let mut reused = Vec::new();
        if let Some(snap) = &state.snapshot {
            let prev_sessions = snap.row_arcs();
            reused.resize_with(prev_sessions.len(), || None);
            for uid in built.reused_uids {
                let cached = &state.rows[&uid];
                reused[cached.index] = Some(AssembledRow {
                    uid,
                    standalone: true,
                    row: Arc::clone(&prev_sessions[cached.index]),
                    bytes: Arc::clone(&cached.bytes),
                });
            }
        }
        let mut fresh: Vec<_> = fresh_meta
            .into_iter()
            .zip(fresh_values)
            .map(|((uid, standalone), row)| AssembledRow {
                uid,
                standalone,
                bytes: serde_json::to_vec(&row).expect("row serialize").into(),
                row: Arc::new(row),
            })
            .collect();
        fresh.sort_by(|left, right| row_order(&left.row, &right.row));
        let mut fresh = fresh.into_iter().peekable();
        let mut reused = reused.into_iter().flatten().peekable();
        let sorted = std::iter::from_fn(|| match (reused.peek(), fresh.peek()) {
            (Some(left), Some(right)) if row_order(&left.row, &right.row).is_gt() => fresh.next(),
            (Some(_), _) => reused.next(),
            (None, _) => fresh.next(),
        });
        let mut hasher = Sha1::new();
        hasher.update(b"[");
        let mut rows = Vec::with_capacity(total_rows);
        let mut next_rows = HashMap::with_capacity(total_rows);
        for (index, item) in sorted.enumerate() {
            if index > 0 {
                hasher.update(b",");
            }
            hasher.update(&item.bytes);
            rows.push(Arc::clone(&item.row));
            next_rows.insert(
                item.uid,
                CachedRow {
                    index,
                    standalone: item.standalone,
                    row: item.row,
                    bytes: item.bytes,
                },
            );
        }
        hasher.update(b"]");
        let sig = format!("{:x}", hasher.finalize());
        state.keys_generation = state.keys_generation.wrapping_add(1).max(1);
        let snapshot = Arc::new(IndexSnapshot {
            sessions: rows,
            flat_sessions: OnceLock::new(),
            sig,
            keys_generation: state.keys_generation,
            rollouts: Arc::new(built.rollouts),
            candidates: entries,
            aliases: Arc::new(aliases),
            codex_parents: Arc::new(codex_parents),
            threads: Arc::new(threads),
            agents: Arc::new(agents),
            catalog: built.catalog,
        });
        let has_transient = !transient.is_empty();
        for path in transient {
            state.cache.remove(&path);
        }
        state.discovery_generation = (!has_transient).then_some(discovery_gen);
        state.discovered_len = discovered.len();
        state.rows = next_rows;
        state.names = names;
        state.snapshot = Some(snapshot.clone());
        state.checked = Some(Instant::now());
        Ok(snapshot)
    }

    /// Claude subagent stop notices per owner uid, for the owners that have
    /// a sidecar whose last turn is open (the only ones whose `active` can
    /// be true). Cached by the owner's stamp: an unchanged owner costs
    /// nothing, a grown one is read from its last consumed LF, all in the
    /// bounded pool. Scans of owners that stay indexed are retained.
    fn refresh_stops(&self, state: &mut State, entries: &Candidates) -> BTreeMap<String, Stops> {
        let mains: HashMap<&Path, &CandidateRef> = entries
            .values()
            .map(Arc::as_ref)
            .filter(|entry| entry.source == "claude" && entry.summary.agent.is_none())
            .map(|entry| (entry.path.as_path(), entry))
            .collect();
        let mut needed: BTreeMap<&str, &CandidateRef> = BTreeMap::new();
        let codex_parents: BTreeSet<&str> = entries
            .values()
            .filter_map(|entry| {
                (entry.source == "codex"
                    && entry.summary.agent.as_ref().is_some_and(|a| a.open_turn))
                .then(|| {
                    entry
                        .summary
                        .codex
                        .as_ref()
                        .map(|meta| meta.parent_thread_id.as_str())
                })
                .flatten()
            })
            .collect();
        // Include every physical generation of the direct parent. A restored
        // parent can report an unloaded agent whose old rollout is still open.
        for entry in entries.values() {
            if entry.source == "codex" && codex_parents.contains(entry.summary.sid.as_str()) {
                needed.insert(entry.uid.as_str(), entry);
            }
        }
        for entry in entries.values() {
            if entry.source != "claude"
                || !entry
                    .summary
                    .agent
                    .as_ref()
                    .is_some_and(|agent| agent.open_turn)
            {
                continue;
            }
            if let Some(owner) = owner_path(&entry.path)
                && let Some(owner) = mains.get(owner.as_path())
            {
                needed.insert(owner.uid.as_str(), owner);
            }
        }
        let mut previous = std::mem::take(&mut state.stops);
        let mut result = BTreeMap::new();
        let mut pending = Vec::new();
        for (uid, owner) in needed {
            let Some(stamp) = owner.stamp else {
                continue;
            };
            match previous.remove(&owner.data) {
                Some(scan) if scan.stamp() == Some(stamp) => {
                    result.insert(uid.to_owned(), scan.stops().clone());
                    state.stops.insert(owner.data.clone(), scan);
                }
                scan => pending.push((owner, stamp, scan.unwrap_or_default())),
            }
        }
        let scanned = parallel_map(self.workers, pending, |(owner, stamp, mut scan)| {
            agent_stops::update(&mut scan, &owner.root, &owner.data, stamp);
            (owner, scan)
        });
        for (owner, scan) in scanned {
            result.insert(owner.uid.clone(), scan.stops().clone());
            state.stops.insert(owner.data.clone(), scan);
        }
        if !previous.is_empty() {
            let live_data: HashSet<&Path> =
                entries.values().map(|entry| entry.data.as_path()).collect();
            for (path, scan) in previous {
                if live_data.contains(path.as_path()) {
                    state.stops.insert(path, scan);
                }
            }
        }
        result
    }

    fn names_changed(&self, state: &State) -> Result<bool, SessionError> {
        self.codex_index
            .as_deref()
            .map(|path| names::changed(path, state.names.as_deref()))
            .transpose()
            .map(|changed| changed.unwrap_or(false))
    }

    fn read_all(
        &self,
        pending: &[&Discovered],
        cache: &HashMap<PathBuf, Cached>,
    ) -> Vec<Option<ReadOutcome>> {
        parallel_map(self.workers, pending.to_vec(), |candidate| {
            read_candidate(
                candidate,
                cache
                    .get(&candidate.path)
                    .and_then(|cached| cached.native_state.as_ref()),
            )
        })
    }
}

fn discover_walk(roots: &SessionRoots) -> Result<Vec<Discovered>, SessionError> {
    let mut found = Vec::new();
    for (source, configured) in roots.discovery_roots() {
        let Some(root) = configured else { continue };
        let dir = match Dir::open_ambient_dir(root, ambient_authority()) {
            Ok(dir) => dir,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                return Err(SessionError::new(
                    503,
                    format!("{source} 数据源目录暂时不可枚举"),
                ));
            }
        };
        dir.entries()
            .map_err(|_| SessionError::new(503, format!("{source} 数据源目录暂时不可枚举")))?;
        let mut walk = Walk {
            root,
            found: &mut found,
        };
        match source {
            "claude" | "codebuddy" => walk.project_sessions(&dir, source)?,
            "droid" => walk.droid(&dir)?,
            "omp" => walk.omp(&dir)?,
            "codex" => walk.codex(&dir, PathBuf::new())?,
            "opencode" | "agy" => walk.database_mirror(&dir, source)?,
            "kiro" => walk.database_mirror(&dir, "kiro")?,
            _ => walk.grok(&dir)?,
        }
    }
    Ok(found)
}

/// `items.map(work)` in order, on at most `workers` scoped threads (the
/// bounded pool every list-time file read shares).
fn parallel_map<T: Send, R: Send>(
    workers: usize,
    items: Vec<T>,
    work: impl Fn(T) -> R + Sync,
) -> Vec<R> {
    let workers = workers.min(items.len());
    if workers <= 1 {
        return items.into_iter().map(work).collect();
    }
    let items: Vec<Mutex<Option<T>>> = items.into_iter().map(Some).map(Mutex::new).collect();
    let slots: Vec<Mutex<Option<R>>> = items.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(index) else {
                        break;
                    };
                    let Some(item) = item.lock().ok().and_then(|mut item| item.take()) else {
                        continue;
                    };
                    let outcome = work(item);
                    if let Ok(mut slot) = slots[index].lock() {
                        *slot = Some(outcome);
                    }
                }
            });
        }
    });
    slots
        .into_iter()
        .map(|slot| slot.into_inner().ok().flatten().expect("every item mapped"))
        .collect()
}

struct ReadOutcome {
    key: CacheKey,
    summary: Arc<RowSummary>,
    native_state: Option<native_state::Scan>,
    kiro_identity: Option<KiroIdentity>,
    /// An I/O failure (permissions, a link or directory where a file should
    /// be): published for this snapshot but not cached, so a fix that leaves
    /// the stamp unchanged (chmod) is noticed by the next refresh.
    transient: bool,
}

struct Walk<'a> {
    root: &'a Path,
    found: &'a mut Vec<Discovered>,
}

// Codex home scratch data can contain recovery copies with live rollout IDs.
fn codex_history_subdir(at_root: bool, name: &str) -> bool {
    !at_root || name != "tmp"
}

fn utf8_name(entry: &cap_std::fs::DirEntry) -> Option<String> {
    entry.file_name().to_str().map(str::to_owned)
}

/// Directory children of `dir`, following ordinary directory aliases. An
/// unreadable subdirectory hides only its own files, never the list.
fn subdirectories(dir: &Dir, path: &Path) -> Vec<String> {
    let mut names = Vec::new();
    let Ok(entries) = dir.entries() else {
        return names;
    };
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let Some(name) = utf8_name(&entry) else {
            continue;
        };
        if kind.is_dir()
            || kind.is_symlink()
                && std::fs::metadata(path.join(&name)).is_ok_and(|meta| meta.is_dir())
        {
            names.push(name);
        }
    }
    names.sort();
    names
}

// Windows volume/file identities require metadata obtained from an open handle.
// Unix stat already carries the identity and avoids opening every discovery entry.
fn file_metadata(path: &Path) -> std::io::Result<Metadata> {
    #[cfg(windows)]
    {
        let metadata = std::fs::metadata(path)?;
        if !metadata.is_file() {
            return Err(std::io::Error::other("expected a regular history file"));
        }
        Metadata::from_file(&std::fs::File::open(path)?)
    }
    #[cfg(not(windows))]
    {
        std::fs::metadata(path).map(Metadata::from_just_metadata)
    }
}

/// File entries with their target stamps, matching `Path.is_file()`/`stat()`.
fn files(dir: &Dir, path: &Path) -> Vec<(String, Stamp)> {
    let mut found = Vec::new();
    let Ok(entries) = dir.entries() else {
        return found;
    };
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_file() && !kind.is_symlink() {
            continue;
        }
        let Some(name) = utf8_name(&entry) else {
            continue;
        };
        let Ok(meta) = file_metadata(&path.join(&name)) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        found.push((name, Stamp::of(&meta)));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

fn collect_jsonl_files(
    source: &'static str,
    root: &Path,
    dir_path: &Path,
    listed: Vec<(String, Stamp)>,
    out: &mut Vec<Discovered>,
) {
    for (name, stamp) in listed {
        if name.ends_with(".jsonl") && stamp.size > 0 {
            out.push(Discovered::jsonl(source, root, dir_path.join(name), stamp));
        }
    }
}

fn collect_subagents(
    source: &'static str,
    root: &Path,
    dir_path: &Path,
    listed: &[(String, Stamp)],
    out: &mut Vec<Discovered>,
) {
    let sidecars: HashMap<&str, Stamp> = listed
        .iter()
        .filter(|(name, _)| source == "claude" && name.ends_with(".meta.json"))
        .map(|(name, stamp)| (name.as_str(), *stamp))
        .collect();
    for (name, stamp) in listed {
        let Some(stem) = name.strip_suffix(".jsonl") else {
            continue;
        };
        let Some(id) = stem.strip_prefix("agent-") else {
            continue;
        };
        if stamp.size == 0 {
            continue;
        }
        let sidecar = format!("{stem}.meta.json");
        let summary_stamp = sidecars.get(sidecar.as_str()).copied();
        let path = dir_path.join(name);
        out.push(Discovered {
            source,
            root: root.to_path_buf(),
            data: path.clone(),
            path,
            summary_path: summary_stamp.map(|_| dir_path.join(&sidecar)),
            stamp: Some(*stamp),
            summary_stamp,
            events_stamp: None,
            agent_id: Some(id.to_owned()),
        });
    }
}

fn collect_omp_subagents(
    root: &Path,
    dir_path: &Path,
    listed: &[(String, Stamp)],
    out: &mut Vec<Discovered>,
) {
    for (name, stamp) in listed {
        if name.starts_with('.') || name == "changes.jsonl" || stamp.size == 0 {
            continue;
        }
        let Some(stem) = name.strip_suffix(".jsonl") else {
            continue;
        };
        if stem.is_empty() {
            continue;
        }
        let path = dir_path.join(name);
        out.push(Discovered {
            source: "omp",
            root: root.to_path_buf(),
            data: path.clone(),
            path,
            summary_path: None,
            stamp: Some(*stamp),
            summary_stamp: None,
            events_stamp: None,
            agent_id: Some(stem.to_owned()),
        });
    }
}

impl Walk<'_> {
    /// `<root>/<project>/<sid>.jsonl` and `<root>/<project>/<sid>/subagents/agent-*.jsonl`.
    fn project_sessions(&mut self, root: &Dir, source: &'static str) -> Result<(), SessionError> {
        for project in subdirectories(root, self.root) {
            let project_path = self.root.join(&project);
            let Ok(project_dir) = Dir::open_ambient_dir(&project_path, ambient_authority()) else {
                continue;
            };
            collect_jsonl_files(
                source,
                self.root,
                &project_path,
                files(&project_dir, &project_path),
                self.found,
            );
            for session in subdirectories(&project_dir, &project_path) {
                let session_path = project_path.join(&session);
                let Ok(agents_dir) =
                    Dir::open_ambient_dir(session_path.join("subagents"), ambient_authority())
                else {
                    continue;
                };
                let agents_path = session_path.join("subagents");
                let listed = files(&agents_dir, &agents_path);
                collect_subagents(source, self.root, &agents_path, &listed, self.found);
            }
        }
        Ok(())
    }

    fn droid(&mut self, root: &Dir) -> Result<(), SessionError> {
        collect_jsonl_files(
            "droid",
            self.root,
            self.root,
            files(root, self.root),
            self.found,
        );
        for project in subdirectories(root, self.root) {
            let project_path = self.root.join(&project);
            let Ok(project_dir) = Dir::open_ambient_dir(&project_path, ambient_authority()) else {
                continue;
            };
            collect_jsonl_files(
                "droid",
                self.root,
                &project_path,
                files(&project_dir, &project_path),
                self.found,
            );
        }
        Ok(())
    }

    /// `<root>/<encoded-cwd>/<ts>_<sid>.jsonl` and `<root>/<encoded-cwd>/<ts>_<sid>/<agent>.jsonl`.
    fn omp(&mut self, root: &Dir) -> Result<(), SessionError> {
        for project in subdirectories(root, self.root) {
            let project_path = self.root.join(&project);
            let Ok(project_dir) = Dir::open_ambient_dir(&project_path, ambient_authority()) else {
                continue;
            };
            let listed = files(&project_dir, &project_path)
                .into_iter()
                .filter(|(name, _)| !name.starts_with('.'))
                .collect();
            collect_jsonl_files("omp", self.root, &project_path, listed, self.found);
            for session in subdirectories(&project_dir, &project_path) {
                let session_path = project_path.join(&session);
                let Ok(session_dir) = Dir::open_ambient_dir(&session_path, ambient_authority())
                else {
                    continue;
                };
                let sub_listed = files(&session_dir, &session_path);
                collect_omp_subagents(self.root, &session_path, &sub_listed, self.found);
            }
        }
        Ok(())
    }

    /// History JSONL under the root, excluding its scratch directory.
    fn codex(&mut self, dir: &Dir, relative: PathBuf) -> Result<(), SessionError> {
        let path = self.root.join(&relative);
        collect_jsonl_files("codex", self.root, &path, files(dir, &path), self.found);
        for child in subdirectories(dir, &path) {
            if !codex_history_subdir(relative.as_os_str().is_empty(), &child) {
                continue;
            }
            let Ok(child_dir) = dir.open_dir_nofollow(&child) else {
                continue;
            };
            self.codex(&child_dir, relative.join(&child))?;
        }
        Ok(())
    }

    /// `<root>/<cwd>/<session>/summary.json` (+ optional `chat_history.jsonl`).
    fn grok(&mut self, root: &Dir) -> Result<(), SessionError> {
        for project in subdirectories(root, self.root) {
            let Ok(project_dir) = root.open_dir_nofollow(&project) else {
                continue;
            };
            let project_path = self.root.join(&project);
            for session in subdirectories(&project_dir, &project_path) {
                let path = self.root.join(&project).join(&session);
                if !std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_dir()) {
                    continue;
                }
                if let Some(found) = discover_grok_dir(self.root, path) {
                    self.found.push(found);
                }
            }
        }
        Ok(())
    }

    /// `<mirror>/<project>/<session>/` with `summary.json` and an optional
    /// `messages.jsonl` (`sessions::opencode`). A session whose summary is
    /// not there yet is not listed; a missing message file is an empty history.
    fn database_mirror(&mut self, root: &Dir, source: &'static str) -> Result<(), SessionError> {
        for project in subdirectories(root, self.root) {
            let Ok(project_dir) = root.open_dir_nofollow(&project) else {
                continue;
            };
            let project_path = self.root.join(&project);
            for session in subdirectories(&project_dir, &project_path) {
                let path = project_path.join(&session);
                if !self.try_mirror_entry(path.clone(), source) {
                    continue;
                }
                if source == "kiro" {
                    let agents_path = path.join("agents");
                    if let Ok(agents) = Dir::open_ambient_dir(&agents_path, ambient_authority()) {
                        for agent in subdirectories(&agents, &agents_path) {
                            self.try_mirror_entry(agents_path.join(agent), source);
                        }
                    }
                }
            }
        }
        Ok(())
    }
    fn try_mirror_entry(&mut self, path: PathBuf, source: &'static str) -> bool {
        let Ok(summary) = file_metadata(&path.join(super::opencode::SUMMARY_FILE)) else {
            return false;
        };
        if !summary.is_file() {
            return false;
        }
        let stamp = file_metadata(&path.join(super::opencode::MESSAGES_FILE))
            .ok()
            .filter(|meta| meta.is_file())
            .map(|meta| Stamp::of(&meta));
        self.found.push(Discovered::mirror(
            source,
            self.root,
            path,
            stamp,
            Stamp::of(&summary),
        ));
        true
    }
}

fn discover_grok_dir(root: &Path, path: PathBuf) -> Option<Discovered> {
    let summary_file = path.join("summary.json");
    let summary = file_metadata(&summary_file)
        .ok()
        .filter(|meta| meta.is_file())?;
    // Only a genuinely absent, inaccessible, or non-file chat is an empty history.
    let chat_file = path.join("chat_history.jsonl");
    let chat = file_metadata(&chat_file)
        .ok()
        .filter(|meta| meta.is_file())
        .map(|meta| Stamp::of(&meta));
    let events_stamp = file_metadata(&path.join("events.jsonl"))
        .ok()
        .filter(|meta| meta.is_file())
        .map(|meta| Stamp::of(&meta));
    Some(Discovered {
        source: "grok",
        root: root.to_path_buf(),
        data: chat_file,
        summary_path: Some(summary_file),
        path,
        stamp: chat,
        summary_stamp: Some(Stamp::of(&summary)),
        events_stamp,
        agent_id: None,
    })
}

/// The bytes of every regular
/// file under the Grok session directory, recursively. Symlinked directories
/// are not entered (`rglob` recurses with `follow_symlinks=False`), a
/// symlinked file counts its target's size like `Path.is_file()`; the walk
/// is not otherwise capped. `None` when the directory cannot be opened.
pub(crate) fn directory_size(root: &Path, dir: &Path) -> Option<u64> {
    let relative = dir.strip_prefix(root).ok()?;
    let mut handle = Dir::open_ambient_dir(root, ambient_authority()).ok()?;
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return None;
        };
        handle = handle.open_dir_nofollow(name).ok()?;
    }
    let mut total = 0;
    directory_size_in(&handle, &mut total);
    Some(total)
}

fn directory_size_in(dir: &Dir, total: &mut u64) {
    let Ok(entries) = dir.entries() else {
        return;
    };
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if let Ok(child) = dir.open_dir_nofollow(entry.file_name()) {
                directory_size_in(&child, total);
            }
            continue;
        }
        if !kind.is_file() && !kind.is_symlink() {
            continue;
        }
        // A link counts its target like `Path.is_file()`/`stat()` do, as
        // long as the target stays inside this directory's sandbox.
        let meta = if kind.is_symlink() {
            dir.metadata(entry.file_name())
        } else {
            entry.metadata()
        };
        if let Ok(meta) = meta
            && meta.is_file()
        {
            *total = total.saturating_add(meta.len());
        }
    }
}

/// Open an indexed path with link-following.
/// The path itself must still have been discovered below `root`.
fn open_indexed(root: &Path, path: &Path) -> std::io::Result<std::fs::File> {
    path.strip_prefix(root)
        .map_err(|_| std::io::Error::other("path outside root"))?;
    let file = std::fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    Ok(file)
}

enum FileRead {
    Vanished,
    Unreadable,
    Data {
        head: Option<Vec<u8>>,
        tail: Vec<u8>,
        tail_start: u64,
        stamp: Stamp,
    },
}

/// One opened file version: its stamp and bounded range reads. Real files
/// are cap-std handles; tests substitute a source whose stamp moves.
trait StampedSource {
    fn stamp(&mut self) -> Option<Stamp>;
    fn read_range(&mut self, start: u64, length: u64) -> std::io::Result<Vec<u8>>;
}

impl StampedSource for std::fs::File {
    fn stamp(&mut self) -> Option<Stamp> {
        Metadata::from_file(self).ok().map(|meta| Stamp::of(&meta))
    }
    fn read_range(&mut self, start: u64, length: u64) -> std::io::Result<Vec<u8>> {
        read_exact_at(self, start, length)
    }
}

/// Head/tail bytes of a data file, re-read while its stamp moves under us:
/// `stat`, read head/tail sized by that stamp, `stat` again; a moved stamp
/// re-opens up to [`READ_ATTEMPTS`] times and the last attempt is published
/// with the stamp its bytes belong to.
fn read_data(root: &Path, path: &Path) -> FileRead {
    let mut last = None;
    for _ in 0..READ_ATTEMPTS {
        let mut file = match open_indexed(root, path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return FileRead::Vanished;
            }
            Err(_) => return FileRead::Unreadable,
        };
        let Some(before) = file.stamp() else {
            return FileRead::Unreadable;
        };
        let size = before.size;
        let (head, tail, tail_start) = if size <= TAIL_BYTES {
            let Ok(whole) = file.read_range(0, size) else {
                return FileRead::Unreadable;
            };
            (None, whole, 0)
        } else {
            let Ok(head) = file.read_range(0, HEAD_BYTES) else {
                return FileRead::Unreadable;
            };
            let start = size - TAIL_BYTES;
            let Ok(tail) = file.read_range(start, TAIL_BYTES) else {
                return FileRead::Unreadable;
            };
            (Some(head), tail, start)
        };
        let Some(after) = file.stamp() else {
            return FileRead::Unreadable;
        };
        let read = FileRead::Data {
            head,
            tail,
            tail_start,
            stamp: before,
        };
        if after == before {
            return read;
        }
        last = Some(read);
    }
    last.unwrap_or(FileRead::Unreadable)
}

fn read_exact_at(
    file: &mut (impl Read + Seek),
    start: u64,
    length: u64,
) -> std::io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(start))?;
    if length == 0 {
        return Ok(Vec::new());
    }
    let mut buffer = Vec::new();
    if let Ok(capacity) = usize::try_from(length) {
        let _ = buffer.try_reserve_exact(capacity.saturating_add(1));
    }
    file.take(length).read_to_end(&mut buffer)?;
    Ok(buffer)
}

enum SidecarRead {
    Vanished,
    Bytes(Vec<u8>, Stamp),
    Failed(Option<Stamp>, String),
}

/// Whole-file read of a sidecar, bounded by its observed source length.
fn read_sidecar(root: &Path, path: &Path, label: &str) -> SidecarRead {
    let mut last = None;
    for _ in 0..READ_ATTEMPTS {
        let mut file = match open_indexed(root, path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return SidecarRead::Vanished;
            }
            Err(_) => return SidecarRead::Failed(None, format!("{label}暂时不可读取")),
        };
        let Ok(before) = Metadata::from_file(&file) else {
            return SidecarRead::Failed(None, format!("{label}暂时不可读取"));
        };
        let before = Stamp::of(&before);
        let Ok(bytes) = read_exact_at(&mut file, 0, before.size) else {
            return SidecarRead::Failed(Some(before), format!("{label}暂时不可读取"));
        };
        let Ok(after) = Metadata::from_file(&file) else {
            return SidecarRead::Failed(Some(before), format!("{label}暂时不可读取"));
        };
        let after = Stamp::of(&after);
        let read = SidecarRead::Bytes(bytes, before);
        if after == before {
            return read;
        }
        last = Some(read);
    }
    last.unwrap_or_else(|| SidecarRead::Failed(None, format!("{label}暂时不可读取")))
}

fn kiro_identity_from_bytes(bytes: &[u8]) -> Option<KiroIdentity> {
    crate::sessions::kiro::identity_from_summary_bytes(bytes).map(Arc::new)
}

/// Summarize one discovered candidate; `None` when its files vanished.
fn read_candidate(
    candidate: &Discovered,
    previous_turn: Option<&native_state::Scan>,
) -> Option<ReadOutcome> {
    let data = match candidate.stamp {
        Some(_) => match read_data(&candidate.root, &candidate.data) {
            FileRead::Vanished
                if matches!(candidate.source, "grok" | "opencode" | "agy" | "kiro") =>
            {
                None
            }
            FileRead::Vanished => return None,
            FileRead::Unreadable => {
                let summary = unreadable(candidate);
                let kiro_identity = (candidate.source == "kiro")
                    .then(|| crate::sessions::kiro::identity_for_projection(&candidate.path))
                    .flatten()
                    .map(Arc::new);
                return Some(ReadOutcome {
                    key: candidate.key(),
                    summary: Arc::new(summary),
                    native_state: None,
                    kiro_identity,
                    transient: true,
                });
            }
            FileRead::Data {
                head,
                tail,
                tail_start,
                stamp,
            } => Some((head, tail, tail_start, stamp)),
        },
        None => None,
    };
    let mut transient = false;
    let sidecar = match &candidate.summary_path {
        Some(path) => {
            let label = if candidate.source == "grok" {
                "Grok summary.json "
            } else if candidate.source == "opencode" {
                "OpenCode summary.json "
            } else if candidate.source == "agy" {
                "Agy summary.json "
            } else if candidate.source == "kiro" {
                "Kiro projection summary.json "
            } else {
                "子代理元数据 (meta.json) "
            };
            match read_sidecar(&candidate.root, path, label) {
                SidecarRead::Vanished
                    if matches!(candidate.source, "grok" | "opencode" | "agy" | "kiro") =>
                {
                    return None;
                }
                SidecarRead::Vanished => None,
                SidecarRead::Bytes(bytes, stamp) => Some((Some(bytes), Some(stamp), None)),
                SidecarRead::Failed(stamp, reason) => {
                    transient = reason.contains("不可读取");
                    Some((None, stamp, Some(reason)))
                }
            }
        }
        None => None,
    };
    let data_file = data
        .as_ref()
        .map(|(head, tail, tail_start, stamp)| DataFile {
            head: head
                .as_deref()
                .unwrap_or_else(|| &tail[..tail.len().min(HEAD_BYTES as usize)]),
            tail,
            tail_start: *tail_start,
            stamp: *stamp,
        });
    let sidecar_bytes = sidecar
        .as_ref()
        .map(|(bytes, stamp, reason)| match (bytes, reason) {
            (Some(bytes), _) => SidecarBytes::Bytes {
                bytes,
                stamp: stamp.expect("bytes carry their stamp"),
            },
            (None, reason) => SidecarBytes::Failed {
                stamp: *stamp,
                reason: reason.clone().unwrap_or_default(),
            },
        });
    let mut summary = summary::summarize(&Input {
        source: candidate.source,
        path: &candidate.path,
        agent_id: candidate.agent_id.as_deref(),
        data: data_file,
        sidecar: sidecar_bytes,
    });
    let mut turn_scan = None;
    if matches!(
        candidate.source,
        "codex" | "claude" | "omp" | "codebuddy" | "droid"
    ) && let Some(data_file) = &data_file
    {
        let scan = native_state::read(
            data_file,
            || open_indexed(&candidate.root, &candidate.data),
            previous_turn,
            candidate.source,
            summary.agent.is_some(),
        );
        match scan {
            Ok(scan) => {
                summary.model = scan.model.clone();
                match candidate.source {
                    "codex" => {
                        if let Some(title) = &scan.first_user_title {
                            summary.title = summary::clip(title, 110);
                            if let Some(codex) = &mut summary.codex {
                                codex.has_user_title = true;
                            }
                        }
                        summary.updated = scan
                            .activity_at
                            .clone()
                            .unwrap_or_else(|| summary.created.clone());
                        if let Some(agent) = &mut summary.agent {
                            agent.open_turn = matches!(scan.turn, Some("working" | "waiting"));
                            agent.turn_at = scan.turn_at.clone();
                        } else {
                            summary.turn = scan.turn;
                        }
                    }
                    "claude" => {
                        if let Some(ts) = &scan.activity_at {
                            summary.updated = ts.clone();
                        }
                        if let Some(agent) = &mut summary.agent {
                            agent.open_turn = matches!(scan.turn, Some("working" | "waiting"));
                        } else {
                            summary.turn = scan.turn;
                        }
                    }
                    "omp" => {
                        if let Some(ts) = &scan.activity_at {
                            summary.updated = ts.clone();
                        }
                        if let Some(agent) = &mut summary.agent {
                            agent.open_turn = matches!(scan.turn, Some("working"));
                        } else {
                            summary.turn = scan.turn;
                        }
                    }
                    "codebuddy" | "droid" => {
                        if let Some(ts) = &scan.activity_at {
                            summary.updated = ts.clone();
                        }
                    }
                    _ => {}
                }
                turn_scan = Some(scan);
            }
            Err(error) => {
                crate::log::warn(
                    "native_state.read_failed",
                    serde_json::json!({
                        "source": candidate.source, "error": error.to_string(),
                    }),
                );
                summary = unreadable(candidate);
                transient = true;
            }
        }
    }
    // Grok `size` is the whole session directory (updates.jsonl,
    // events, tool definitions…), refreshed with the summary/chat stamps
    // exactly as here: the cached summary carries the size read with it.
    if candidate.source == "grok"
        && let Some(size) = directory_size(&candidate.root, &candidate.path)
    {
        summary.size = size;
    }
    let mut events_stamp = candidate.key().events_stamp;
    if candidate.source == "grok" {
        match read_data(&candidate.root, &candidate.path.join("events.jsonl")) {
            FileRead::Data {
                head,
                tail,
                tail_start,
                stamp,
            } => {
                events_stamp = Some(stamp);
                let events = DataFile {
                    head: head
                        .as_deref()
                        .unwrap_or_else(|| &tail[..tail.len().min(HEAD_BYTES as usize)]),
                    tail: &tail,
                    tail_start,
                    stamp,
                };
                if let Some(updated) = summary::grok::activity_updated(&events) {
                    summary.updated = updated;
                }
            }
            FileRead::Unreadable => transient = true,
            FileRead::Vanished => events_stamp = None,
        }
    }
    let kiro_identity = if candidate.source == "kiro" {
        sidecar
            .as_ref()
            .and_then(|(bytes, _, _)| bytes.as_deref())
            .and_then(kiro_identity_from_bytes)
    } else {
        None
    };
    Some(ReadOutcome {
        key: CacheKey {
            events_stamp,
            stamp: data.as_ref().map(|(_, _, _, stamp)| *stamp),
            summary_stamp: sidecar.as_ref().and_then(|(_, stamp, _)| *stamp),
        },
        summary: Arc::new(summary),
        native_state: turn_scan,
        kiro_identity,
        transient,
    })
}

/// A row for a file that exists but cannot be read (permissions, I/O).
fn unreadable(candidate: &Discovered) -> RowSummary {
    let mut summary = summary::summarize(&Input {
        source: candidate.source,
        path: &candidate.path,
        agent_id: candidate.agent_id.as_deref(),
        data: None,
        sidecar: None,
    });
    summary.size = candidate.stamp.map_or(0, |stamp| stamp.size);
    if let Some(stamp) = candidate.stamp {
        summary.created = summary::iso_seconds(stamp.mtime_ns);
        summary.updated = summary.created.clone();
    }
    summary.unsupported = Some("会话文件暂时不可读取".to_owned());
    summary.warnings.clear();
    summary
}

/// Read only the record immediately before a declared generation boundary.
/// A byte offset alone can also fit an older, larger rollout; the native
/// ordinal proves which physical prefix the continuation actually names.
fn prefix_ordinal(entry: &CandidateRef, cut: u64) -> Option<u64> {
    let stamp = entry.stamp?;
    if cut == 0 || cut > stamp.size {
        return None;
    }
    let mut file = open_indexed(&entry.root, &entry.data).ok()?;
    if Stamp::of(&Metadata::from_file(&file).ok()?) != stamp {
        return None;
    }
    let mut size = 4096_u64.min(cut);
    loop {
        let start = cut - size;
        let bytes = read_exact_at(&mut file, start, size).ok()?;
        if bytes.last() != Some(&b'\n') {
            return None;
        }
        let line = &bytes[..bytes.len() - 1];
        let begin = memchr::memrchr(b'\n', line).map(|i| i + 1);
        if begin.is_some() || start == 0 {
            let record: Value = serde_json::from_slice(&line[begin.unwrap_or(0)..]).ok()?;
            if Stamp::of(&Metadata::from_file(&file).ok()?) != stamp {
                return None;
            }
            return record["ordinal"].as_u64()?.checked_add(1);
        }
        size = size.saturating_mul(2).min(cut);
    }
}

/// One-byte probe: is `cut` a line boundary of the parent at this stamp?
fn check_cut(root: &Path, data: &Path, stamp: Stamp, cut: u64) -> CutCheck {
    if cut > stamp.size {
        return CutCheck::BeyondEnd;
    }
    if cut == 0 {
        return CutCheck::Boundary;
    }
    let Ok(mut file) = open_indexed(root, data) else {
        return CutCheck::Unreadable;
    };
    let Ok(meta) = Metadata::from_file(&file) else {
        return CutCheck::Unreadable;
    };
    if Stamp::of(&meta) != stamp {
        return CutCheck::Unreadable;
    }
    match read_exact_at(&mut file, cut - 1, 1) {
        Ok(byte) if byte == b"\n" => CutCheck::Boundary,
        Ok(byte) if byte.len() == 1 => CutCheck::NotBoundary,
        _ => CutCheck::Unreadable,
    }
}
