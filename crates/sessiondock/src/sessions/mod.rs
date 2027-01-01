//! Session read model: the lazy index (`index/`) is the only inventory, and
//! per-session views (`views/`) are built on demand. Design: docs/read-model.md.
//!
//! `SessionStore` is a thin facade. A list is the index's rows (directory
//! walk + `stat` + bounded head/tail summaries, no file is ever parsed
//! whole) decorated with the persisted metadata and re-signed; a session is
//! opened by streaming exactly its file(s) through `Views`, which keeps a
//! bounded LRU. Nothing here retains message objects for sessions nobody
//! opened, and one file's change never fails the list. Native files are
//! never modified.

pub mod agy;
pub(crate) mod grok_unified;
mod history;
pub(crate) mod index;
pub(crate) mod kiro;
mod media_projection;
mod native_input;
mod native_media;
pub mod opencode;
mod pages;
mod preview;
mod providers;
mod publish;
mod records;
mod scope;
mod search_support;
pub(crate) mod sidebar;
mod stamps;
pub(crate) mod text;
mod views;

pub(crate) use index::codex_rollout_id;
pub(crate) use index::{CandidateRef, IndexSnapshot};
pub(crate) use pages::HistoryPageOptions;
pub use pages::PageStore;
pub(crate) use providers::claude_active_records;
pub(crate) use providers::droid::{
    internal_reminder as droid_internal_reminder, message_role as droid_message_role,
};
pub use publish::PublishedPair;
pub(crate) use records::scanner as native_json;
pub(crate) use records::string_reader::JsonStringReader;
pub(crate) use scope::CatalogEntry as NativeCatalogEntry;
pub use search_support::{
    SearchArcPool, SearchChainParent, SearchChainVersion, SearchFileStamp, SearchVersion,
    SearchVersionKey, SessionSnapshot,
};
pub(crate) use stamps::{
    Candidate, FileStamp, hash, path_text, restamp, stamp, trusted_path, uid_for,
};
pub use views::ViewSnapshot;
pub(crate) use views::{
    Dependencies, Event, MessageBody, Parsed, Selected, ViewRequest, Views, search_text,
};

// Submodules (`native_input`, `opencode`, `views`) import these from `super`.
use publish::{ListState, Published, SERIALIZED_LIST_CACHE_CAP, SerializedList, UiSessionsCache};
use stamps::{claude_agent_of, file_stamp, pin_for, timestamp};

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::metadata::MetadataStore;
use serde::Deserialize;
use serde_json::{Value, json};

/// Resident-memory hygiene. glibc keeps freed memory in
/// per-thread arenas and rarely returns it on its own; with 256 runtime
/// threads a dropped 300 MB projection stayed in RSS. `malloc_trim(0)` walks
/// every arena and gives free pages back, so an explicit trim after each
/// fresh parse, eviction, large response and search keeps RSS honest.
/// Capping the arena count (`M_ARENA_MAX=2`) was measured and rejected: with
/// the parallel index reads and blocking readers it turned malloc into a
/// futex storm (564k vs 2.6k futex calls over ten `/proc` scans) and cost
/// more CPU than it saved memory. Non-glibc targets compile to no-ops.
pub mod memory {
    /// Return free heap to the OS. Cheap when nothing is free; never blocks
    /// on other threads' allocations.
    pub fn release() {
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        // SAFETY: malloc_trim(0) releases free memory at the top of arenas
        // and free pages inside them; it touches no live allocation.
        unsafe {
            libc::malloc_trim(0);
        }
    }

    /// How long a large response gets to leave the process before the
    /// coalesced trim runs (loopback sends 50 MB in well under this).
    const SOON: std::time::Duration = std::time::Duration::from_millis(500);

    /// `release`, off the request path: a large response body (tens of MB
    /// for a full read) is freed on whichever thread finished sending it
    /// and would otherwise stay in that arena; a hot read itself allocates
    /// nothing else worth a ~10 ms trim. One sleeping thread coalesces
    /// requests and trims once per burst, `SOON` after its last request
    /// (a burst that never pauses is trimmed every `4 × SOON` at most).
    pub fn release_soon() {
        use std::sync::{OnceLock, mpsc};
        static TRIMMER: OnceLock<mpsc::SyncSender<()>> = OnceLock::new();
        let sender = TRIMMER.get_or_init(|| {
            let (sender, receiver) = mpsc::sync_channel::<()>(1);
            std::thread::Builder::new()
                .name("memory-trim".into())
                .spawn(move || {
                    while receiver.recv().is_ok() {
                        for _ in 0..4 {
                            std::thread::sleep(SOON);
                            if receiver.try_recv().is_err() {
                                break;
                            }
                        }
                        release();
                    }
                })
                .expect("spawn the memory trim thread");
            sender
        });
        // A full slot means a trim is already pending.
        let _ = sender.try_send(());
    }
}

pub(crate) mod budgets {
    const KIB: usize = 1024;
    const MIB: usize = 1024 * KIB;
    /// 视图缓存：LRU 条数 + 序列化消息合计字节（默认值；运行时以
    /// [`caches()`] 为准，可用环境变量覆盖）。
    pub const VIEW_CACHE_ENTRIES: usize = 16;
    pub const VIEW_CACHE_BYTES: usize = 128 * MIB;
    pub const INLINE_STRING_BYTES: usize = 64 * 1024;
    /// Reusable decoded-AST cache behind incremental append: one entry per
    /// cached view, weight-bounded like the view cache. Its weight is a
    /// conservative estimate of the resident `serde_json::Value` tree, so
    /// this is the knob that decides how much of an open file stays in RAM
    /// between appends (defaults; runtime values in [`caches()`]).
    pub const AST_CACHE_ENTRIES: usize = 8;
    pub const AST_CACHE_BYTES: usize = 64 * MIB;

    /// Resident-memory budgets of the two in-process caches.
    /// Fixed once at startup from `Config::caches`; `caches()` before
    /// `configure` (library tests) yields the defaults above.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Caches {
        /// Parsed-file / view LRU entries (`SESSIONDOCK_CACHE_ENTRIES`).
        pub view_entries: usize,
        /// Serialized message bytes the view LRU keeps (`SESSIONDOCK_VIEW_CACHE_MB`).
        pub view_bytes: usize,
        /// Decoded-AST entries kept for append reuse (same entry count).
        pub ast_entries: usize,
        /// Estimated resident AST bytes kept (`SESSIONDOCK_AST_CACHE_MB`; 0
        /// keeps no AST: every append re-decodes its file).
        pub ast_bytes: usize,
    }
    impl Default for Caches {
        fn default() -> Self {
            Self {
                view_entries: VIEW_CACHE_ENTRIES,
                view_bytes: VIEW_CACHE_BYTES,
                ast_entries: AST_CACHE_ENTRIES,
                ast_bytes: AST_CACHE_BYTES,
            }
        }
    }
    static CACHES: std::sync::OnceLock<Caches> = std::sync::OnceLock::new();
    /// The process-wide cache budgets.
    pub fn caches() -> &'static Caches {
        CACHES.get_or_init(Caches::default)
    }
    /// Fix the budgets for this process. The first call wins; a later call
    /// with different values reports `false` (the caller logs it).
    pub fn configure(caches: Caches) -> bool {
        *CACHES.get_or_init(|| caches) == caches
    }
}

const CURSOR_SCHEMA: &str = "rs-m2-1";
/// How old the published list may be when a view is opened;
/// `/api/sessions` keeps the index's own 500 ms window.
const OPEN_TTL: std::time::Duration = std::time::Duration::from_secs(3);

#[derive(Clone, Debug, Default)]
pub struct SessionRoots {
    pub claude: Option<PathBuf>,
    pub codex: Option<PathBuf>,
    pub grok: Option<PathBuf>,
    /// Private projection of Grok's agent-host SQLite sessions, alongside legacy Grok files.
    pub grok_unified: Option<PathBuf>,
    /// SessionDock's OpenCode mirror (`sessions::opencode`), not OpenCode's
    /// own data directory.
    pub opencode: Option<PathBuf>,
    /// Private mirror of Agy's native summary database and complete transcripts.
    pub agy: Option<PathBuf>,
    /// Kiro sessions root (`~/.kiro/sessions` by default, or `SESSIONDOCK_KIRO_ROOT`).
    pub kiro: Option<PathBuf>,
    /// CodeBuddy projects root (`~/.codebuddy/projects`, or `SESSIONDOCK_CODEBUDDY_ROOT`).
    pub codebuddy: Option<PathBuf>,
    pub droid: Option<PathBuf>,
    /// Oh My Pi sessions root (`~/.omp/agent/sessions` by default, or `SESSIONDOCK_OMP_ROOT`).
    pub omp: Option<PathBuf>,
}

impl SessionRoots {
    pub(crate) fn grok_home(&self) -> Option<&Path> {
        self.grok
            .as_deref()
            .filter(|root| root.ends_with("sessions"))
            .and_then(Path::parent)
    }

    pub(super) fn discovery_roots(&self) -> [(&'static str, &Option<PathBuf>); 10] {
        [
            ("claude", &self.claude),
            ("codex", &self.codex),
            ("grok", &self.grok),
            ("grok", &self.grok_unified),
            ("opencode", &self.opencode),
            ("agy", &self.agy),
            ("kiro", &self.kiro),
            ("codebuddy", &self.codebuddy),
            ("droid", &self.droid),
            ("omp", &self.omp),
        ]
    }
}

/// Identity proven by native records and inventory ownership, independent of
/// display metadata and of any delivery implementation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeScope {
    pub source: String,
    pub uid: String,
    pub session_id: String,
    pub agent_id: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct MessageQuery {
    pub agent: String,
    pub start: u64,
    pub head: String,
    pub anchor: String,
    /// Legacy query parameters are strings, not JSON booleans.
    pub append: String,
    pub window: String,
    pub preview_batch: String,
    pub tools: String,
    pub tool_index: Option<usize>,
    pub tool_end: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct SessionError {
    pub status: u16,
    pub message: String,
}

impl SessionError {
    pub(crate) const CHANGED_DURING_READ: &str = "会话在读取期间变化，请重试";

    pub(crate) fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SessionError {}

/// Resolved pin request: the tip to display and the committed boundary whose
/// later native records retire it. Not a native operation of any kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RewindTarget {
    pub tip: String,
    pub stale_end: u64,
}

/// Dependency resolution over one index snapshot: Codex `history_base`
/// parents by native thread id, with the graph's 501/409 codes. Paths are
/// never joined; they come from indexed candidates.
struct IndexDeps<'a> {
    index: &'a IndexSnapshot,
}

impl Dependencies for IndexDeps<'_> {
    fn thread_from(
        &self,
        source: &str,
        thread_id: &str,
        child: &str,
        base: &Value,
    ) -> Result<Candidate, SessionError> {
        self.index
            .thread_from(source, thread_id, child, base)
            .map(Candidate::of)
    }

    fn thread(&self, source: &str, thread_id: &str) -> Result<Candidate, SessionError> {
        self.index.thread(source, thread_id).map(Candidate::of)
    }
}

/// A view request assembled from one published list.
struct Prepared {
    published: Arc<Published>,
    request: ViewRequest,
}

pub struct SessionStore {
    trash: Option<Arc<crate::trash::TrashService>>,
    index: index::Index,
    metadata: Option<Arc<MetadataStore>>,
    list: Mutex<ListState>,
    views: Mutex<Views>,
    /// `Views::revision`, readable without the view cache lock.
    views_revision: Arc<AtomicU64>,
    /// Serialized list body; its lock also makes
    /// concurrent renders of one view single-flight (the second waits and
    /// then hits). Never held while waiting for the list or view lock.
    serialized: Mutex<VecDeque<SerializedList>>,
    ui_sessions: Mutex<Option<UiSessionsCache>>,
}

impl SessionStore {
    pub fn new(roots: SessionRoots) -> Self {
        Self::with_metadata_and_names(roots, None, None)
    }

    /// The optional Codex name index is an explicit file, never inferred from
    /// a session directory or the user's home. Native files stay read-only.
    /// Existing roots are canonicalized once; missing native roots are skipped
    /// until they reappear, without blocking other sources.
    pub fn with_metadata_and_names(
        roots: SessionRoots,
        metadata: Option<Arc<MetadataStore>>,
        index_path: Option<PathBuf>,
    ) -> Self {
        let views = Views::new();
        let views_revision = views.revision_handle();
        Self {
            trash: None,
            index: index::Index::new(roots, index_path),
            metadata,
            list: Mutex::new(ListState {
                published: None,
                prepared_identities: HashMap::new(),
                prepared_seen: Vec::new(),
                prepared_epoch: 0,
                prepared_signature: None,
                evictions: Vec::new(),
                search_arc_rows: None,
            }),
            views: Mutex::new(views),
            views_revision,
            serialized: Mutex::new(VecDeque::with_capacity(SERIALIZED_LIST_CACHE_CAP)),
            ui_sessions: Mutex::new(None),
        }
    }

    pub fn with_trash(mut self, trash: Option<Arc<crate::trash::TrashService>>) -> Self {
        self.trash = trash;
        self
    }

    fn list_state(&self) -> Result<MutexGuard<'_, ListState>, SessionError> {
        self.list
            .lock()
            .map_err(|_| SessionError::new(500, "会话索引锁不可用"))
    }

    /// The view cache, with the evictions of vanished sessions applied.
    /// Briefly uses list -> views order, shared with final view admission.
    fn views(&self) -> Result<MutexGuard<'_, Views>, SessionError> {
        let mut state = self.list_state()?;
        let mut views = self
            .views
            .lock()
            .map_err(|_| SessionError::new(500, "会话视图锁不可用"))?;
        let retired = std::mem::take(&mut state.evictions)
            .into_iter()
            .map(|uid| views.evict(&uid))
            .collect::<Vec<_>>();
        drop(state);
        if retired.is_empty() {
            return Ok(views);
        }
        drop(views);
        drop(retired);
        self.views
            .lock()
            .map_err(|_| SessionError::new(500, "会话视图锁不可用"))
    }

    /// Calls must run on a bounded blocking executor, not a Tokio reactor.
    /// `force` rescans the roots; otherwise rows younger than the index TTL
    /// are reused. The published document is decorated with what the view
    /// cache currently knows (`cursor.anchor`, pin retirement) for sessions
    /// whose cached view is the same file version the index published;
    /// `sig` covers the index rows and metadata only, so opening a session
    /// never changes the signature.
    pub(crate) fn codex_name(&self, sid: &str) -> Result<Option<String>, SessionError> {
        self.index.codex_name(sid)
    }

    /// Reuse parsed headers for the transfer's separate inventory; directory
    /// discovery and stamp validation still happen on its first read.
    pub fn seed_inventory(&self, reader: &Self) {
        self.index.seed_summaries(&reader.index);
    }

    /// Native writers announce a committed membership change without eagerly
    /// rebuilding the entire list. The next list/history read refreshes it.
    pub fn invalidate_inventory(&self) {
        self.index.invalidate();
    }

    /// Open (or refresh) the view of `(uid, agent)`: the index is refreshed
    /// within its TTL so SSE-only clients discover new files, duplicate SIDs
    /// and changed ownership without list polling; the view itself re-`stat`s
    /// its files and extends or rebuilds. Run on the bounded blocking reader.
    pub fn snapshot(&self, uid: &str, agent: &str) -> Result<Arc<ViewSnapshot>, SessionError> {
        self.open(uid, agent, false)
    }

    pub(crate) fn watch_snapshot(
        &self,
        uid: &str,
        agent: &str,
        held: Option<&Arc<ViewSnapshot>>,
    ) -> Result<Arc<ViewSnapshot>, SessionError> {
        if let Some(held) = held {
            let prepared = self.prepare_within(uid, agent, false, OPEN_TTL)?;
            if leaf_is_published(&prepared, held) {
                let deps = IndexDeps {
                    index: &prepared.published.index,
                };
                if let Ok(Some(snapshot)) = held.recheck(&prepared.request, &deps)
                    && self
                        .list_state()?
                        .published
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &prepared.published))
                {
                    return Ok(snapshot);
                }
            }
        }
        self.snapshot(uid, agent)
    }

    fn open(&self, uid: &str, agent: &str, force: bool) -> Result<Arc<ViewSnapshot>, SessionError> {
        self.open_pass(uid, agent, force, false)
    }

    /// One open against the published list (`OPEN_TTL` old at most), plus at
    /// most one forced second pass (`rescanned`) that re-aligns the row with
    /// bytes the view already read.
    fn open_pass(
        &self,
        uid: &str,
        agent: &str,
        force: bool,
        rescanned: bool,
    ) -> Result<Arc<ViewSnapshot>, SessionError> {
        let prepared = self.prepare_within(uid, agent, force, OPEN_TTL)?;
        let deps = IndexDeps {
            index: &prepared.published.index,
        };
        drop(self.views()?);
        let opened = Views::open(&self.views, &prepared.request, &deps).and_then(|mut pending| {
            // A native append can be newer than the list. Refresh the row
            // while we still hold the parsed view. Publishing first and then
            // opening again rereads the whole file if it did not fit the LRU.
            let mut align_row =
                !force && !rescanned && !leaf_is_published(&prepared, pending.snapshot());
            loop {
                // A request may have waited behind another open. Resolve the
                // newest published row, pin and dependency graph before admitting
                // its result; recomposition and all stats run outside cache locks.
                // Metadata can change while no other request has published a
                // list yet. Refresh its snapshot here as well as the index TTL.
                let published = self.publish_within(std::mem::take(&mut align_row), OPEN_TTL)?;
                let latest = prepare(&published, uid, agent)?;
                let deps = IndexDeps {
                    index: &published.index,
                };
                pending.refresh(&latest.request, &deps)?;
                // Publication takes list -> views briefly. No views-locked path
                // acquires list, file gates or does I/O, so this cannot form a
                // dependency-lock cycle. It also drains deletions atomically with
                // admission, preventing an evicted build from coming back.
                let mut state = self.list_state()?;
                if !state
                    .published
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &published))
                {
                    // Reconcile the existing build again; unrelated list changes
                    // do not invalidate the bytes already checked for this owner.
                    drop(state);
                    continue;
                }
                let mut views = self
                    .views
                    .lock()
                    .map_err(|_| SessionError::new(500, "会话视图锁不可用"))?;
                let retired = std::mem::take(&mut state.evictions)
                    .into_iter()
                    .map(|uid| views.evict(&uid))
                    .collect::<Vec<_>>();
                let result = pending.publish(&mut views);
                drop(views);
                drop(state);
                drop(retired);
                break result;
            }
        });
        match opened {
            Ok(snapshot) => Ok(snapshot),
            // A parent or agent file created, replaced or removed since the
            // index last walked the roots: rescan once and retry.
            Err(error) if !force && !rescanned && matches!(error.status, 404 | 409 | 501 | 503) => {
                self.open_pass(uid, agent, true, true)
            }
            Err(error) => Err(error),
        }
    }

    fn prepare_within(
        &self,
        uid: &str,
        agent: &str,
        force: bool,
        ttl: std::time::Duration,
    ) -> Result<Prepared, SessionError> {
        // A view opens against a list up to OPEN_TTL old: new files, changed
        // ownership and duplicate SIDs still show up within seconds, while the
        // view itself re-`stat`s the files it displays.
        let published = self.publish_within(force, ttl)?;
        match prepare(&published, uid, agent) {
            Ok(prepared) => Ok(prepared),
            Err(error) if !force && matches!(error.status, 404 | 409 | 501) => {
                let published = self.publish(true)?;
                prepare(&published, uid, agent)
            }
            Err(error) => Err(error),
        }
    }

    /// Resolve native identity from the same fresh, restamped immutable view
    /// used by history reads. Must run on a bounded blocking executor.
    pub fn native_scope(&self, uid: &str, agent: &str) -> Result<NativeScope, SessionError> {
        self.snapshot(uid, agent)?.native_scope()
    }

    /// Native ids and agent ownership from one fresh index snapshot (head/tail
    /// records of every file, no full parse). No public display SID/name is
    /// used as binding evidence. Run on the bounded blocking reader executor.
    pub fn native_catalog(&self) -> Result<crate::runtime::NativeCatalog, SessionError> {
        Ok(self.publish(true)?.index.catalog())
    }

    /// Display observations may reuse the same bounded-age index as history
    /// opens. They must not force another root walk after the history reader
    /// just published it. Control/identity admission still uses native_catalog.
    pub(crate) fn observed_catalog(
        &self,
        force: bool,
    ) -> Result<crate::runtime::NativeCatalog, SessionError> {
        // The catalog comes entirely from the immutable index. Decorating
        // the full list here would also wait on metadata and trash I/O.
        Ok(self.index.refresh_within(force, OPEN_TTL)?.catalog())
    }

    /// Validate an operator-chosen Claude node against the freshly opened
    /// main view and return the tip to pin plus the boundary it applies to.
    /// Reads native bytes only; persisting the pin is the caller's step, and
    /// nothing here signals the CLI. Run on the bounded blocking executor.
    pub fn claude_rewind_target(
        &self,
        uid: &str,
        target: &str,
    ) -> Result<RewindTarget, SessionError> {
        let snapshot = self.open(uid, "", true)?;
        views::claude_rewind_target(&snapshot.view.parsed, target)
    }
}

/// Assemble the view request for `(uid, agent)` from one published list:
/// the owner's candidate, the agent's own file when an agent is selected,
/// the owner's persisted pin and its published row (topology, names and
/// metadata already applied — the view's `meta`).
fn prepare(published: &Arc<Published>, uid: &str, agent: &str) -> Result<Prepared, SessionError> {
    let index = &published.index;
    let owner = index
        .candidate(uid)
        .ok_or_else(|| SessionError::new(404, "会话不存在"))?;
    let uid = owner.uid.as_str();
    if owner.is_agent() {
        return Err(owner
            .owner_error
            .clone()
            .unwrap_or_else(|| SessionError::new(404, "子代理必须通过所属主会话访问")));
    }
    let selected = if agent.is_empty() {
        None
    } else {
        Some(
            index
                .agent(uid, agent)
                .ok_or_else(|| SessionError::new(404, "子代理不存在或不属于此主会话"))?,
        )
    };
    let mut row = published
        .row(uid)
        .cloned()
        .ok_or_else(|| SessionError::new(503, "会话行尚未发布，请重试"))?;
    if matches!(owner.source, "agy" | "opencode") {
        let leaf = selected.unwrap_or(owner);
        row["background_timers"] = json!(leaf.summary.background_timers);
        row["background_commands"] = json!(leaf.summary.background_commands);
        if owner.source == "agy" && selected.is_none() {
            let agents = row["agent_items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|item| {
                    item["id"]
                        .as_str()
                        .and_then(|id| index.agent(uid, id))
                        .is_some_and(|child| {
                            !child.summary.background_timers.is_empty()
                                || !child.summary.background_commands.is_empty()
                        })
                })
                .map(|item| json!({"id": item["id"], "title": item["title"]}))
                .collect::<Vec<_>>();
            row["background_task_agents"] = json!(agents);
        }
    }
    let owner_candidate = Candidate::of(owner);
    Ok(Prepared {
        request: ViewRequest {
            uid: uid.to_owned(),
            agent: agent.to_owned(),
            pin: pin_for(published.metadata.as_ref(), &owner_candidate, uid),
            owner: owner_candidate,
            selected: selected.map(Candidate::of),
            owner_missing_initial_rollout: selected.is_some() && index.missing_initial_rollout(uid),
            row,
        },
        published: published.clone(),
    })
}

/// Whether the file the view was projected from is the version the index
/// published for it (the main file, or the agent's own file).
fn leaf_is_published(prepared: &Prepared, snapshot: &ViewSnapshot) -> bool {
    published_entry(prepared)
        .is_some_and(|entry| snapshot.view.parsed.candidate.is_version_of(entry))
}

fn published_entry(prepared: &Prepared) -> Option<&CandidateRef> {
    let index = &prepared.published.index;
    if prepared.request.agent.is_empty() {
        index.candidate(&prepared.request.uid)
    } else {
        index.agent(&prepared.request.uid, &prepared.request.agent)
    }
}

/// A display tail must start on a UTF-8 boundary even for multi-byte output.
pub(crate) fn tool_tail(text: &str) -> &str {
    &text[text.ceil_char_boundary(text.len().saturating_sub(4096))..]
}
