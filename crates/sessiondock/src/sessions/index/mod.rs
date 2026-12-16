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
//! [`reader::READ_ATTEMPTS`] times and otherwise published with the stamp of the bytes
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
mod reader;
mod snapshot;
pub mod summary;
mod titles;
mod walk;
mod watch;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use super::{SessionError, SessionRoots};
use agent_stops::{StopScan, Stops};
use graph::CutCheck;
use reader::{
    KiroIdentity, ReadOutcome, StampedSource, check_cut, open_indexed, parallel_map,
    prefix_ordinal, read_candidate,
};
use snapshot::{Candidates, row_order};
use summary::owner_path;
use summary::{DataFile, RowSummary, TAIL_BYTES};
use walk::{CacheKey, Discovered};

pub(crate) use snapshot::codex_rollout_id;
pub use snapshot::{CandidateRef, IndexSnapshot, Stamp};
pub(crate) use snapshot::{epoch_now, list_document_at};
pub(crate) use walk::directory_size;

/// Rows younger than this are reused by `refresh(false)`.
pub const CHECK_TTL: Duration = Duration::from_millis(500);
/// Summary reads run on at most this many threads.
pub const DEFAULT_WORKERS: usize = 16;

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
