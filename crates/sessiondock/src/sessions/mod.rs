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

mod history;
pub(crate) mod index;
pub(crate) use index::codex_rollout_id;
pub mod agy;
pub(crate) mod grok_unified;
pub(crate) mod kiro;
mod native_input;
mod native_media;
pub mod opencode;
mod pages;
mod views;
pub(crate) use pages::HistoryPageOptions;
pub use pages::PageStore;
pub use views::ViewSnapshot;
pub(crate) use views::{
    Dependencies, Event, MessageBody, Parsed, Selected, ViewRequest, Views, search_text,
    validate_message_query,
};
mod providers;
pub(crate) use providers::claude_active_records;
pub(crate) use providers::droid::{
    internal_reminder as droid_internal_reminder, message_role as droid_message_role,
};
mod records;
pub(crate) use records::scanner as native_json;
pub(crate) use records::string_reader::JsonStringReader;
mod scope;
pub(crate) mod sidebar;
pub(crate) mod text;
pub(crate) use scope::CatalogEntry as NativeCatalogEntry;

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::UNIX_EPOCH;

use axum::body::Bytes;

use crate::metadata::{MetadataSnapshot, MetadataStore};
use serde::Deserialize;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

pub(crate) use index::{CandidateRef, IndexSnapshot};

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
}

impl SessionRoots {
    pub fn from_config(config: &crate::config::Config) -> Self {
        config.roots.clone()
    }

    pub(crate) fn grok_home(&self) -> Option<&Path> {
        self.grok
            .as_deref()
            .filter(|root| root.ends_with("sessions"))
            .and_then(Path::parent)
    }

    fn discovery_roots(&self) -> [(&'static str, &Option<PathBuf>); 9] {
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
}

#[derive(Clone, Debug)]
pub struct SessionError {
    pub status: u16,
    pub message: String,
}

impl SessionError {
    pub(crate) const CHANGED_DURING_READ: &str = "会话在读取期间变化，请重试";

    fn new(status: u16, message: impl Into<String>) -> Self {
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

/// `dev/ino/ctime` identity plus size and mtime of one native file: the unit
/// views invalidate on (the index keys its summaries by `dev/ino/size/mtime`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FileStamp {
    pub size: u64,
    pub modified: u128,
    pub identity: String,
    pub file_identity: String,
}

impl FileStamp {
    /// The same file version as an index stamp: size, mtime and `dev/ino`
    /// (the index does not record ctime).
    fn matches(&self, stamp: &index::Stamp) -> bool {
        self.size == stamp.size
            && self.modified == stamp.mtime_ns
            && self.file_identity == format!("{}:{}", stamp.dev, stamp.ino)
    }
}

/// One native file to open: its provider, configured root, display path,
/// data file, optional summary sidecar and the stamps it was last seen with.
/// Paths come from the index's directory walk only (`CandidateRef`), never
/// from a request; `Views` restamps before every open.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Candidate {
    pub uid: String,
    pub source: &'static str,
    pub root: PathBuf,
    pub path: PathBuf,
    pub data: PathBuf,
    pub summary: Option<PathBuf>,
    pub stamps: Vec<FileStamp>,
}

impl Candidate {
    /// Grok's summary is mandatory; chat_history.jsonl may genuinely not exist.
    /// [summary] represents that absence, while [chat, summary] represents a
    /// present chat (including a zero-byte file). Other providers keep [data].
    pub(crate) fn data_stamp(&self) -> Option<&FileStamp> {
        if matches!(self.source, "grok" | "opencode" | "agy" | "kiro")
            && self.summary.is_some()
            && self.stamps.len() == 1
        {
            None
        } else {
            self.stamps.first()
        }
    }
    pub(crate) fn summary_stamp(&self) -> Option<&FileStamp> {
        self.summary.as_ref().and_then(|_| self.stamps.last())
    }

    /// The index entry as an openable candidate. Stamps are left empty on
    /// purpose: `Views` re-`stat`s and treats any difference from its cached
    /// parse as an append or rewrite of that one file.
    fn of(entry: &CandidateRef) -> Self {
        Self {
            uid: entry.uid.clone(),
            source: entry.source,
            root: entry.root.clone(),
            path: entry.path.clone(),
            data: entry.data.clone(),
            summary: entry.summary_path.clone(),
            stamps: Vec::new(),
        }
    }

    /// Whether a parse made from this (restamped) candidate describes exactly
    /// the file version the index published for `entry`.
    fn is_version_of(&self, entry: &CandidateRef) -> bool {
        self.path == entry.path
            && match (self.data_stamp(), entry.stamp) {
                (Some(stamp), Some(index)) => stamp.matches(&index),
                (None, None) => true,
                _ => false,
            }
            && match (self.summary_stamp(), entry.summary_stamp) {
                (Some(stamp), Some(index)) => stamp.matches(&index),
                (None, None) => true,
                _ => false,
            }
    }
}

type CrossRowInputs = (
    bool,
    bool,
    Option<crate::metadata::NestParent>,
    Option<String>,
    Vec<crate::metadata::Predecessor>,
);

type ProjectedRowCache = Option<(bool, usize, Arc<Value>)>;

pub type PublishedPair = (Option<Arc<Value>>, Option<Arc<Value>>);

#[derive(Clone)]
struct PublishedRow {
    uid: Arc<str>,
    index_row: Arc<Value>,
    enrich_inputs: CrossRowInputs,
    enriched: Arc<Value>,
    enriched_bytes: Arc<[u8]>,
    wire_row: Arc<Value>,
    wire_bytes: Arc<[u8]>,
    collapsed_wire_row: Option<Arc<Value>>,
    collapsed_wire_bytes: Option<Arc<[u8]>>,
    sidebar: sidebar::RowSidebar,
    projected_cache: Arc<Mutex<ProjectedRowCache>>,
    ui: crate::ui_events::NormalizedRowUi,
}

impl PublishedRow {
    fn in_project(&self, project: &crate::project_scope::ProjectScope) -> bool {
        self.ui
            .cwd
            .as_deref()
            .is_some_and(|path| project.contains(path))
    }

    fn projected_wire_row(&self, open: bool, count: usize) -> Arc<Value> {
        let mut cache = self
            .projected_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((cached_open, cached_count, cached_row)) = cache.as_ref()
            && *cached_open == open
            && *cached_count == count
        {
            return Arc::clone(cached_row);
        }
        let base = if open {
            &self.wire_row
        } else {
            self.collapsed_wire_row.as_ref().unwrap_or(&self.wire_row)
        };
        let mut row = (**base).clone();
        row["child_count"] = json!(count);
        let arc = Arc::new(row);
        *cache = Some((open, count, Arc::clone(&arc)));
        arc
    }
}

fn write_row_with_child_count(out: &mut Vec<u8>, base_bytes: &[u8], count: usize) {
    if let Some(prefix) = base_bytes.strip_suffix(b"}") {
        out.extend_from_slice(prefix);
        if prefix.ends_with(b"{") {
            out.extend_from_slice(b"\"child_count\":");
        } else {
            out.extend_from_slice(b",\"child_count\":");
        }
        serde_json::to_writer(&mut *out, &count).expect("usize serializes");
        out.push(b'}');
    } else {
        out.extend_from_slice(base_bytes);
    }
}

/// The list as published by the facade: the index snapshot it came from,
/// the metadata revision applied and the signed rows. `built_at` and `sig`
/// are kept while the rows are unchanged, so a forced rescan that finds
/// nothing new republishes the same document.
struct Published {
    index: Arc<IndexSnapshot>,
    metadata: Option<Arc<MetadataSnapshot>>,
    pending_deletions: Arc<BTreeSet<(String, String)>>,
    rows: Vec<PublishedRow>,
    total_wire_bytes: usize,
    sig: String,
    built_at: f64,
    doc_token: Arc<()>,
    document: OnceLock<Arc<Value>>,
    /// uid → position in `rows`.
    positions: Arc<HashMap<Arc<str>, usize>>,
}

impl Published {
    fn document(&self) -> &Arc<Value> {
        self.document.get_or_init(|| {
            let sessions = self
                .rows
                .iter()
                .map(|row| (*row.enriched).clone())
                .collect();
            Arc::new(index::list_document_at(
                sessions,
                self.sig.clone(),
                self.built_at,
            ))
        })
    }
    fn row(&self, uid: &str) -> Option<&Value> {
        self.positions
            .get(uid)
            .and_then(|position| self.rows.get(*position))
            .map(|row| row.enriched.as_ref())
    }
    fn metadata_revision(&self) -> Option<u64> {
        self.metadata.as_ref().map(|snapshot| snapshot.revision())
    }
}

/// The candidate list one search scans, frozen at admission: rows in the
/// published `updated` order plus the index they came from so each view can
/// be built on demand. Views are not retained by the pool; a cached one is
/// borrowed, a miss is streamed and dropped (docs/read-model.md "搜索").
pub struct SearchPool {
    /// Shared with the store's row cache: the same rows serve every search
    /// over the same published list and registry.
    pub rows: Arc<Vec<Value>>,
    published: Arc<Published>,
}

impl SearchPool {
    pub fn row(&self, uid: &str) -> Option<&Value> {
        self.published.row(uid)
    }

    pub fn agent_uid(&self, owner: &str, id: &str) -> Result<&str, SessionError> {
        self.published
            .index
            .agent(owner, id)
            .map(|entry| entry.uid.as_str())
            .ok_or_else(|| SessionError::new(404, "子代理不存在或不属于此主会话"))
    }
}

pub struct SearchArcPool {
    /// Shared row `Arc`s from the published list: zero `Value` deep-clones
    /// until a search candidate actually matches.
    pub rows: Arc<Vec<Arc<Value>>>,
    published: Arc<Published>,
}

impl SearchArcPool {
    pub fn row(&self, uid: &str) -> Option<&Value> {
        self.published.row(uid)
    }

    pub fn agent_uid(&self, owner: &str, id: &str) -> Result<&str, SessionError> {
        self.published
            .index
            .agent(owner, id)
            .map(|entry| entry.uid.as_str())
            .ok_or_else(|| SessionError::new(404, "子代理不存在或不属于此主会话"))
    }

    // Internal search keys may name an owned sidecar; public history access
    // continues to require the owner uid plus agent id through `prepare`.
    fn prepare(&self, uid: &str) -> Result<Prepared, SessionError> {
        let entry = self
            .published
            .index
            .candidate(uid)
            .ok_or_else(|| SessionError::new(404, "会话不存在"))?;
        match (&entry.owner, &entry.agent_id) {
            (Some(owner), Some(agent)) => prepare(&self.published, owner, agent),
            _ => prepare(&self.published, uid, ""),
        }
    }
}

/// The candidate rows of the last search pool, reused while the published
/// list is the same (a search that parsed
/// nothing then allocates no rows).
struct SearchRows {
    published: Arc<Published>,
    rows: Arc<Vec<Value>>,
}

struct SearchArcRows {
    published: Arc<Published>,
    rows: Arc<Vec<Arc<Value>>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchFileStamp {
    pub size: u64,
    pub modified: u128,
    pub identity: String,
}

impl SearchFileStamp {
    pub fn to_json(&self) -> Value {
        json!([self.size, self.modified.to_string(), self.identity])
    }

    pub fn matches_json(&self, value: &Value) -> bool {
        let Some(items) = value.as_array() else {
            return false;
        };
        items.len() == 3
            && items[0].is_u64()
            && items[0].as_u64() == Some(self.size)
            && items[1]
                .as_str()
                .is_some_and(|text| eq_u128_decimal(text, self.modified))
            && items[2].as_str() == Some(self.identity.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchChainParent {
    pub path: String,
    pub cut: u64,
    pub data: Option<SearchFileStamp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchChainVersion {
    Parents(Vec<SearchChainParent>),
    Error { status: u16, message: String },
}

impl SearchChainVersion {
    pub fn to_json(&self) -> Value {
        match self {
            Self::Parents(parents) => Value::Array(
                parents
                    .iter()
                    .map(|parent| {
                        json!([
                            parent.path,
                            parent.cut,
                            parent.data.as_ref().map(SearchFileStamp::to_json),
                        ])
                    })
                    .collect(),
            ),
            Self::Error { status, message } => json!({"error": [status, message]}),
        }
    }

    pub fn matches_json(&self, value: &Value) -> bool {
        match self {
            Self::Parents(parents) => value.as_array().is_some_and(|items| {
                items.len() == parents.len()
                    && items.iter().zip(parents).all(|(item, parent)| {
                        item.as_array().is_some_and(|arr| {
                            arr.len() == 3
                                && arr[0].as_str() == Some(parent.path.as_str())
                                && arr[1].is_u64()
                                && arr[1].as_u64() == Some(parent.cut)
                                && match &parent.data {
                                    Some(stamp) => stamp.matches_json(&arr[2]),
                                    None => arr[2].is_null(),
                                }
                        })
                    })
            }),
            Self::Error { status, message } => value.as_object().is_some_and(|map| {
                map.len() == 1
                    && map
                        .get("error")
                        .and_then(Value::as_array)
                        .is_some_and(|arr| {
                            arr.len() == 2
                                && arr[0].is_u64()
                                && arr[0].as_u64() == Some(u64::from(*status))
                                && arr[1].as_str() == Some(message.as_str())
                        })
            }),
        }
    }
}

/// Lossless structural version key for one searchable view (`SessionStore::search_version`):
/// exact field-for-field representation of the on-disk `SCHEMA = 2` JSON version object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchVersionKey {
    pub source: &'static str,
    pub path: String,
    pub data: Option<SearchFileStamp>,
    pub pin: Option<(String, u64)>,
    pub chain: SearchChainVersion,
}

impl SearchVersionKey {
    pub fn to_json(&self) -> Value {
        json!({
            "source": self.source,
            "path": self.path,
            "data": self.data.as_ref().map(SearchFileStamp::to_json),
            "pin": self.pin.as_ref().map(|(tip, stale_end)| json!([tip, stale_end])),
            "chain": self.chain.to_json(),
        })
    }

    pub fn matches_json(&self, value: &Value) -> bool {
        let Some(map) = value.as_object() else {
            return false;
        };
        map.len() == 5
            && map.get("source").and_then(Value::as_str) == Some(self.source)
            && map.get("path").and_then(Value::as_str) == Some(self.path.as_str())
            && map.get("data").is_some_and(|data| match &self.data {
                Some(stamp) => stamp.matches_json(data),
                None => data.is_null(),
            })
            && map.get("pin").is_some_and(|pin| match &self.pin {
                Some((tip, stale_end)) => pin.as_array().is_some_and(|arr| {
                    arr.len() == 2
                        && arr[0].as_str() == Some(tip.as_str())
                        && arr[1].is_u64()
                        && arr[1].as_u64() == Some(*stale_end)
                }),
                None => pin.is_null(),
            })
            && map
                .get("chain")
                .is_some_and(|chain| self.chain.matches_json(chain))
    }
}

/// The version of one main view's searchable text (`SessionStore::search_version`):
/// a structural key that changes exactly when a parse could yield a different
/// body, plus the data file's `dev:ino` and size for the search-text cache's
/// parse budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchVersion {
    pub key: SearchVersionKey,
    pub data: Option<(String, u64)>,
}

fn eq_u128_decimal(text: &str, mut n: u128) -> bool {
    let mut buf = [0u8; 39];
    let mut pos = buf.len();
    if n == 0 {
        pos -= 1;
        buf[pos] = b'0';
    } else {
        while n > 0 {
            pos -= 1;
            buf[pos] = b'0' + (n % 10) as u8;
            n /= 10;
        }
    }
    text.as_bytes() == &buf[pos..]
}

/// One published list plus the index behind it, for consumers that need
/// rows and the verified native catalog from the same snapshot (trash file
/// sets, lifecycle resume/takeover, `/api/live`). No file is parsed for it.
pub struct SessionSnapshot {
    pub list: Value,
    index: Arc<IndexSnapshot>,
}

impl SessionSnapshot {
    /// All physical candidates from exactly the publication behind `list`.
    /// Transfer planning must not rescan midway through graph traversal.
    pub fn index(&self) -> &IndexSnapshot {
        &self.index
    }
    /// Control identity evidence from the index summaries of this snapshot.
    pub fn native_catalog(&self) -> crate::runtime::NativeCatalog {
        self.index.catalog()
    }
}

type ListPreparation<'a> = dyn Fn(&[Value]) -> Result<(), SessionError> + 'a;

type PreparedIdentity = (usize, String, String, String);

struct ListState {
    published: Option<Arc<Published>>,
    /// Identity and birth evidence prepared for an HTTP list. A partial native
    /// header can keep the same UID/SID while its creation time/cwd completes.
    prepared_identities: HashMap<String, PreparedIdentity>,
    prepared_seen: Vec<u64>,
    prepared_epoch: u64,
    prepared_signature: Option<String>,
    /// Owner uids that vanished from the index since the views were last
    /// touched; applied before the next use of the view cache.
    evictions: Vec<String>,
    search_rows: Option<SearchRows>,
    search_arc_rows: Option<SearchArcRows>,
}

const SERIALIZED_LIST_CACHE_CAP: usize = 16;

/// The serialized `/api/sessions` body of one view (docs/read-model.md
/// "列表响应字节缓存"): the exact bytes a hot request returns while the view
/// document (`sig`, `built_at`, rows) and the cached-view set it borrowed
/// decorations from are the ones it was rendered for.
struct SerializedList {
    /// Logical published-document token (`Arc::ptr_eq` across identical publications).
    doc_token: Arc<()>,
    /// `Views::revision` when the decorations were borrowed.
    revision: u64,
    bytes: Bytes,
    prepared: crate::list_sync::PreparedArcList,
    projection: String,
}

struct UiSessionsCache {
    doc_token: Arc<()>,
    revision: u64,
    snapshot: Arc<crate::ui_events::SessionsSnapshot>,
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
        Self::with_metadata(roots, None)
    }

    pub fn with_metadata(roots: SessionRoots, metadata: Option<Arc<MetadataStore>>) -> Self {
        Self::with_metadata_and_names(roots, metadata, None)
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
                search_rows: None,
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

    /// Publish the list: the index rows (TTL-cached unless `force`) with the
    /// index cursors, the persisted metadata and the timeline pins applied,
    /// re-signed. Cheap when neither the index nor the metadata changed.
    /// Runs the directory walk: call it on a blocking executor.
    fn publish(&self, force: bool) -> Result<Arc<Published>, SessionError> {
        self.publish_within(force, index::CHECK_TTL)
    }

    /// `publish` reusing an index younger than `ttl` (see `Index::refresh_within`).
    fn publish_within(
        &self,
        force: bool,
        ttl: std::time::Duration,
    ) -> Result<Arc<Published>, SessionError> {
        self.publish_prepared(force, ttl, None)
    }

    fn publish_prepared(
        &self,
        force: bool,
        ttl: std::time::Duration,
        prepare: Option<&ListPreparation<'_>>,
    ) -> Result<Arc<Published>, SessionError> {
        let mut state = self.list_state()?;
        let index = self.index.refresh_within(force, ttl)?;
        if let Some(prepare) = prepare
            && state.prepared_signature.as_deref() != Some(index.sig())
        {
            let rows = index.row_arcs();
            let same_inventory = if rows.len() == state.prepared_identities.len() {
                state.prepared_epoch = state.prepared_epoch.wrapping_add(1);
                if state.prepared_epoch == 0 {
                    state.prepared_seen.fill(0);
                    state.prepared_epoch = 1;
                }
                let epoch = state.prepared_epoch;
                let ListState {
                    prepared_identities,
                    prepared_seen,
                    ..
                } = &mut *state;
                rows.iter().all(|row| {
                    let uid = row["uid"].as_str().unwrap_or("");
                    let sid = row["sid"].as_str().unwrap_or("");
                    let created = row["created"].as_str().unwrap_or("");
                    let cwd = row["cwd"].as_str().unwrap_or("");
                    let Some((slot, k_sid, k_created, k_cwd)) = prepared_identities.get(uid) else {
                        return false;
                    };
                    if k_sid != sid || k_created != created || k_cwd != cwd {
                        return false;
                    }
                    let Some(mark) = prepared_seen.get_mut(*slot) else {
                        return false;
                    };
                    if *mark == epoch {
                        return false;
                    }
                    *mark = epoch;
                    true
                })
            } else {
                false
            };
            if !same_inventory {
                let subset = rows.iter().all(|row| {
                    let uid = row["uid"].as_str().unwrap_or("");
                    let sid = row["sid"].as_str().unwrap_or("");
                    let created = row["created"].as_str().unwrap_or("");
                    let cwd = row["cwd"].as_str().unwrap_or("");
                    state.prepared_identities.get(uid).is_some_and(
                        |(_, k_sid, k_created, k_cwd)| {
                            k_sid == sid && k_created == created && k_cwd == cwd
                        },
                    )
                });
                if !subset {
                    // Prepare this exact inventory before taking the metadata snapshot.
                    // Internal readers/background ticks and incomplete birth metadata
                    // must not consume the first-list gate for a completed native header.
                    prepare(index.sessions())?;
                }
                let mut identities: HashMap<String, PreparedIdentity> =
                    HashMap::with_capacity(rows.len());
                for row in rows {
                    let uid = row["uid"].as_str().unwrap_or("");
                    let sid = row["sid"].as_str().unwrap_or("");
                    let created = row["created"].as_str().unwrap_or("");
                    let cwd = row["cwd"].as_str().unwrap_or("");
                    let next_slot = identities.len();
                    identities
                        .entry(uid.to_owned())
                        .and_modify(|entry| {
                            entry.1.clear();
                            entry.1.push_str(sid);
                            entry.2.clear();
                            entry.2.push_str(created);
                            entry.3.clear();
                            entry.3.push_str(cwd);
                        })
                        .or_insert_with(|| {
                            (
                                next_slot,
                                sid.to_owned(),
                                created.to_owned(),
                                cwd.to_owned(),
                            )
                        });
                }
                state.prepared_seen.clear();
                state.prepared_seen.resize(identities.len(), 0);
                state.prepared_epoch = 0;
                state.prepared_identities = identities;
            }
            match &mut state.prepared_signature {
                Some(sig) => {
                    sig.clear();
                    sig.push_str(index.sig());
                }
                slot @ None => *slot = Some(index.sig().to_owned()),
            }
        }
        let pending_deletions = self
            .trash
            .as_ref()
            .map(|trash| trash.pending_deletions())
            .transpose()
            .map_err(|error| SessionError::new(error.status, error.message))?
            .unwrap_or_default();
        if let Some(metadata) = &self.metadata
            && state
                .published
                .as_ref()
                .is_none_or(|p| p.index.sig() != index.sig())
        {
            let continued: Vec<Value> = index
                .row_arcs()
                .iter()
                .filter(|r| r["source"] == "codex" && r["continued_in"].is_string())
                .map(|r| (**r).clone())
                .collect();
            if !continued.is_empty()
                && let Err(error) = metadata.observe_continued_records(&continued)
            {
                crate::log::warn(
                    "sessions.continued_index.write",
                    json!({"error":error.message}),
                );
            }
        }
        let metadata = self.metadata_snapshot();
        let revision = metadata.as_ref().map(|snapshot| snapshot.revision());
        if let Some(previous) = &state.published {
            if Arc::ptr_eq(&previous.index, &index)
                && previous.metadata_revision() == revision
                && previous.pending_deletions == pending_deletions
            {
                return Ok(previous.clone());
            }
            if previous.index.sig() == index.sig()
                && previous.metadata_revision() == revision
                && previous.pending_deletions == pending_deletions
            {
                // Same rows from a fresh walk: keep the document (and its
                // built_at), adopt the newest stamps.
                let gone = if previous.index.keys_generation() != index.keys_generation() {
                    previous
                        .index
                        .candidates()
                        .filter(|entry| {
                            entry.owner.is_none() && index.candidate(&entry.uid).is_none()
                        })
                        .map(|entry| entry.uid.clone())
                        .collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                let published = Arc::new(Published {
                    index,
                    metadata,
                    pending_deletions,
                    rows: previous.rows.clone(),
                    total_wire_bytes: previous.total_wire_bytes,
                    sig: previous.sig.clone(),
                    built_at: previous.built_at,
                    doc_token: Arc::clone(&previous.doc_token),
                    document: previous.document.clone(),
                    positions: Arc::clone(&previous.positions),
                });
                state.evictions.extend(gone);
                state.published = Some(published.clone());
                return Ok(published);
            }
        }
        let row_arcs = index.row_arcs();
        let plans = metadata.as_ref().map(|meta| {
            meta.plan_enrich_arcs(row_arcs, |uid| {
                index
                    .candidate(uid)
                    .map(|entry| entry.summary.created.as_str())
            })
        });
        let can_reuse_rows = state.published.as_ref().is_some_and(|prev| {
            prev.metadata_revision() == revision && prev.pending_deletions == pending_deletions
        });
        let mut published_rows = Vec::with_capacity(row_arcs.len());
        let mut positions = HashMap::with_capacity(row_arcs.len());
        let mut total_wire_bytes = 0usize;
        let mut hasher = Sha1::new();
        hasher.update(b"[");
        let mut plans_iter = plans.into_iter().flatten();
        for (position, curr_arc) in row_arcs.iter().enumerate() {
            let plan: CrossRowInputs =
                plans_iter
                    .next()
                    .unwrap_or((false, false, None, None, Vec::new()));
            let uid_opt = curr_arc["uid"].as_str();
            let uid_str = uid_opt.unwrap_or_default();
            let reused = if can_reuse_rows {
                state.published.as_ref().and_then(|prev| {
                    let &prev_pos = prev.positions.get(uid_str)?;
                    let prev_row = prev.rows.get(prev_pos)?;
                    (prev_row.uid.as_ref() == uid_str
                        && Arc::ptr_eq(&prev_row.index_row, curr_arc)
                        && !plan.1
                        && !prev_row.enrich_inputs.1
                        && prev_row.enrich_inputs == plan)
                        .then(|| prev_row.clone())
                })
            } else {
                None
            };
            let pub_row = reused.unwrap_or_else(|| {
                build_published_row(
                    Arc::clone(curr_arc),
                    plan,
                    &index,
                    metadata.as_deref(),
                    &pending_deletions,
                )
            });
            if position > 0 {
                hasher.update(b",");
            }
            hasher.update(&pub_row.enriched_bytes);
            total_wire_bytes = total_wire_bytes.saturating_add(pub_row.wire_bytes.len());
            if uid_opt.is_some() {
                positions.insert(Arc::clone(&pub_row.uid), position);
            }
            published_rows.push(pub_row);
        }
        hasher.update(b"]");
        let sig = format!("{:x}", hasher.finalize());
        let mut built_at = index::epoch_now();
        let mut doc_token = Arc::new(());
        let mut document = OnceLock::new();
        if let Some(previous) = &state.published {
            if previous.sig == sig {
                built_at = previous.built_at;
                if previous.rows.len() == published_rows.len()
                    && previous
                        .rows
                        .iter()
                        .zip(&published_rows)
                        .all(|(a, b)| Arc::ptr_eq(&a.enriched, &b.enriched))
                {
                    doc_token = Arc::clone(&previous.doc_token);
                    document = previous.document.clone();
                }
            }
            // Views of sessions that vanished from the roots are dropped on
            // the next view-cache use; changed files invalidate themselves.
            if previous.index.keys_generation() != index.keys_generation() {
                let gone = previous
                    .index
                    .candidates()
                    .filter(|entry| entry.owner.is_none() && index.candidate(&entry.uid).is_none())
                    .map(|entry| entry.uid.clone())
                    .collect::<Vec<_>>();
                state.evictions.extend(gone);
            }
        }
        let published = Arc::new(Published {
            index,
            metadata,
            pending_deletions,
            rows: published_rows,
            total_wire_bytes,
            sig,
            built_at,
            doc_token,
            document,
            positions: Arc::new(positions),
        });
        state.published = Some(published.clone());
        Ok(published)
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

    pub fn list(&self, force: bool) -> Result<Value, SessionError> {
        let published = self.publish(force)?;
        let mut document = (**published.document()).clone();
        // Never wait for an open in progress: a list is independent of the
        // sessions being parsed; their anchors simply stay absent.
        let decorations = self.views.try_lock().ok().map(|views| views.decorations());
        if let Some(views) = decorations {
            view_decorations(&mut document, &views, &published);
        }
        Ok(document)
    }

    /// The same membership as the forced session list, without cloning or
    /// decorating the list response just to look up one UID.
    pub(crate) fn has_listed_session(&self, uid: &str) -> Result<bool, SessionError> {
        Ok(self.publish(true)?.row(uid).is_some())
    }

    pub fn published_row(
        &self,
        force: bool,
        uid: &str,
    ) -> Result<Option<Arc<Value>>, SessionError> {
        let published = self.publish(force)?;
        Ok(published
            .positions
            .get(uid)
            .and_then(|&pos| published.rows.get(pos))
            .map(|row| Arc::clone(&row.enriched)))
    }

    pub fn published_pair(
        &self,
        force: bool,
        first: &str,
        second: Option<&str>,
    ) -> Result<PublishedPair, SessionError> {
        let published = self.publish(force)?;
        let lookup = |uid: &str| {
            published
                .positions
                .get(uid)
                .and_then(|&pos| published.rows.get(pos))
                .map(|row| Arc::clone(&row.enriched))
        };
        Ok((lookup(first), second.and_then(lookup)))
    }

    pub fn relation_info(&self, force: bool, uid: &str) -> Result<Option<Value>, SessionError> {
        let published = self.publish(force)?;
        if !published.positions.contains_key(uid) {
            return Ok(None);
        }
        let patched = self
            .views
            .try_lock()
            .ok()
            .map(|views| decorated_rows(&published, &views.decorations(), true))
            .unwrap_or_default();
        let refs: Vec<&Value> = published
            .rows
            .iter()
            .enumerate()
            .map(|(pos, row)| patched.get(&pos).unwrap_or(row.enriched.as_ref()))
            .collect();
        Ok(crate::metadata::relations::info_rows(
            &refs, false, None, uid,
        ))
    }

    pub fn top_level_catalog_bytes(&self, force: bool) -> Result<Vec<u8>, SessionError> {
        let published = self.publish(force)?;
        let mut patched = self
            .views
            .try_lock()
            .ok()
            .map(|views| decorated_rows(&published, &views.decorations(), true))
            .unwrap_or_default();
        let mut out = Vec::with_capacity(
            published
                .total_wire_bytes
                .saturating_add(published.rows.len())
                .saturating_add(128),
        );
        out.extend_from_slice(b"{\"sessions\":[");
        let mut first = true;
        for (pos, row) in published.rows.iter().enumerate() {
            if !crate::metadata::relations::top_level(&row.enriched) {
                continue;
            }
            if !first {
                out.push(b',');
            }
            first = false;
            if let Some(mut decorated) = patched.remove(&pos) {
                if let Some(object) = decorated.as_object_mut() {
                    object.remove("agent_items");
                }
                serde_json::to_writer(&mut out, &decorated).expect("serde_json::Value serializes");
            } else if Arc::ptr_eq(&row.enriched, &row.wire_row) {
                let bytes = row.collapsed_wire_bytes.as_ref().unwrap_or(&row.wire_bytes);
                out.extend_from_slice(bytes);
            } else {
                let mut collapsed = (*row.enriched).clone();
                if let Some(object) = collapsed.as_object_mut() {
                    object.remove("agent_items");
                }
                serde_json::to_writer(&mut out, &collapsed).expect("serde_json::Value serializes");
            }
        }
        let built_at_value = Value::from(published.built_at);
        out.extend_from_slice(b"],\"sig\":");
        serde_json::to_writer(&mut out, &published.sig).expect("serde_json::Value serializes");
        out.extend_from_slice(b",\"built_at\":");
        serde_json::to_writer(&mut out, &built_at_value).expect("serde_json::Value serializes");
        out.push(b'}');
        Ok(out)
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

    /// The list for liveness pairing (`/api/live`, the spawner tick): rows
    /// up to `OPEN_TTL` old are good enough to pair processes with sessions,
    /// so the 3 s poll shares one walk with the SSE publisher instead of
    /// forcing its own every time the roots changed.
    pub fn list_recent(&self) -> Result<Value, SessionError> {
        let published = self.publish_within(false, OPEN_TTL)?;
        let mut document = (**published.document()).clone();
        let decorations = self.views.try_lock().ok().map(|views| views.decorations());
        if let Some(views) = decorations {
            view_decorations(&mut document, &views, &published);
        }
        Ok(document)
    }

    /// `list_recent` without the clone and the view decorations: the
    /// published document itself (rows, `sig`, `built_at`), for consumers
    /// that read topology fields only (`/api/live`) and key their own
    /// caches on its identity. The same `Arc` comes back while the rows
    /// and metadata are unchanged.
    pub fn recent_document(&self) -> Result<Arc<Value>, SessionError> {
        Ok(self.publish_within(false, OPEN_TTL)?.document().clone())
    }

    /// The published list with cached cursor decorations and wire warnings.
    pub fn list_view(&self, force: bool) -> Result<Value, SessionError> {
        self.list_view_unless(force, "")
    }

    /// Normalized session-list and cursor snapshot for `/api/events`, cached
    /// across observer ticks while the published document and view-decoration
    /// revision stay unchanged.
    pub(crate) fn ui_sessions_snapshot(
        &self,
    ) -> Result<Arc<crate::ui_events::SessionsSnapshot>, SessionError> {
        let published = self.publish(false)?;
        let mut cache = self
            .ui_sessions
            .lock()
            .map_err(|_| SessionError::new(500, "会话事件缓存锁不可用"))?;
        if let Some(entry) = cache.as_ref()
            && Arc::ptr_eq(&entry.doc_token, &published.doc_token)
            && entry.revision == self.views_revision.load(Ordering::Acquire)
        {
            return Ok(entry.snapshot.clone());
        }
        let cached = self
            .views
            .try_lock()
            .ok()
            .map(|views| (views.decorations(), views.revision()));
        let (mut patched, revision) = match cached {
            Some((views, revision)) => (decorated_wire_rows(&published, &views), Some(revision)),
            None => (HashMap::new(), None),
        };
        let mut items = Vec::with_capacity(published.rows.len());
        for (pos, row) in published.rows.iter().enumerate() {
            if let Some(decorated) = patched.remove(&pos) {
                items.push(crate::ui_events::normalize_row_ui(
                    decorated,
                    Some(&row.uid),
                ));
            } else {
                items.push(row.ui.clone());
            }
        }
        let snapshot = Arc::new(crate::ui_events::SessionsSnapshot::from_node_rows(items));
        if let Some(revision) = revision {
            *cache = Some(UiSessionsCache {
                doc_token: Arc::clone(&published.doc_token),
                revision,
                snapshot: snapshot.clone(),
            });
        }
        Ok(snapshot)
    }

    /// `list_view`, except that when the view's signature equals `sig` the
    /// caller gets `{"unchanged": true, "sig": …}` without the document being
    /// cloned, decorated or serialized (the legacy page polls
    /// `/api/sessions?sig=` every 8 s from every tab; the signature covers
    /// rows and metadata only, never view decorations).
    pub fn list_view_unless(&self, force: bool, sig: &str) -> Result<Value, SessionError> {
        let published = self.publish(force)?;
        if !force && !sig.is_empty() && published.sig == sig {
            return Ok(json!({"unchanged": true, "sig": sig}));
        }
        Ok(self.render_wire_value(&published).0)
    }

    /// Run topology preparation once per newly listed native identity, before
    /// metadata enrichment/signing. The inventory cannot advance between preparation
    /// and rendering; process discovery itself belongs to the caller.
    pub(crate) fn list_view_bytes_prepared(
        &self,
        force: bool,
        sig: &str,
        projection: Option<(&[sidebar::ExpandedParent], &str)>,
        project: Option<&crate::project_scope::ProjectScope>,
        prepare: impl Fn(&[Value]) -> Result<(), SessionError>,
    ) -> Result<(Bytes, Option<crate::list_sync::PreparedArcList>), SessionError> {
        let published = self.publish_prepared(force, index::CHECK_TTL, Some(&prepare))?;
        self.published_view_bytes(published, force, sig, projection, project)
    }

    fn published_view_bytes(
        &self,
        published: Arc<Published>,
        force: bool,
        sig: &str,
        projection: Option<(&[sidebar::ExpandedParent], &str)>,
        project: Option<&crate::project_scope::ProjectScope>,
    ) -> Result<(Bytes, Option<crate::list_sync::PreparedArcList>), SessionError> {
        let mut projection_key = projection.map_or_else(String::new, |(expanded, _)| {
            format!(
                ":main:{}",
                serde_json::to_string(expanded).expect("expanded parents serialize")
            )
        });
        if let Some(project) = project {
            projection_key.push_str(":project:");
            projection_key.push_str(project.path());
        }
        let view_sig = if projection_key.is_empty() {
            published.sig.clone()
        } else {
            format!("{}{}", published.sig, projection_key)
        };
        if !force && !sig.is_empty() && view_sig == sig {
            let unchanged = json!({"unchanged": true, "sig": sig});
            return Ok((
                Bytes::from(serde_json::to_vec(&unchanged).expect("serde_json::Value serializes")),
                None,
            ));
        }
        let mut caches = self
            .serialized
            .lock()
            .map_err(|_| SessionError::new(500, "会话列表缓存锁不可用"))?;
        if !force {
            let current_revision = self.views_revision.load(Ordering::Acquire);
            if let Some(idx) = caches.iter().position(|entry| {
                entry.projection == projection_key
                    && Arc::ptr_eq(&entry.doc_token, &published.doc_token)
                    && entry.revision == current_revision
            }) {
                let entry = caches.remove(idx).expect("matched cache index");
                let out = (entry.bytes.clone(), Some(entry.prepared.clone()));
                caches.push_back(entry);
                return Ok(out);
            }
        }
        let cached = self
            .views
            .try_lock()
            .ok()
            .map(|views| (views.decorations(), views.revision()));
        let (mut patched, revision) = match cached {
            Some((views, revision)) => (decorated_wire_rows(&published, &views), Some(revision)),
            None => (HashMap::new(), None),
        };
        let (mut out, session_arcs, child_counts) = if let Some((expanded, node_id)) = projection {
            let plan = sidebar::plan(
                published
                    .rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| project.is_none_or(|scope| row.in_project(scope)))
                    .map(|(pos, row)| (pos, &row.sidebar)),
                expanded,
                node_id,
            );
            let est_bytes = plan.retained.iter().fold(160usize, |acc, item| {
                let row = &published.rows[item.pos];
                let base_len = if item.open {
                    row.wire_bytes.len()
                } else {
                    row.collapsed_wire_bytes
                        .as_ref()
                        .map_or(row.wire_bytes.len(), |bytes| bytes.len())
                };
                acc.saturating_add(base_len).saturating_add(28)
            });
            let mut out = Vec::with_capacity(est_bytes);
            out.extend_from_slice(b"{\"sessions\":[");
            let mut session_arcs = Vec::with_capacity(plan.retained.len());
            for (out_idx, item) in plan.retained.iter().enumerate() {
                if out_idx > 0 {
                    out.push(b',');
                }
                let row = &published.rows[item.pos];
                if let Some(mut decorated) = patched.remove(&item.pos) {
                    if !item.open
                        && let Some(object) = decorated.as_object_mut()
                    {
                        object.remove("agent_items");
                    }
                    decorated["child_count"] = json!(item.child_count);
                    serde_json::to_writer(&mut out, &decorated)
                        .expect("serde_json::Value serializes");
                    session_arcs.push(Arc::new(decorated));
                } else {
                    let base_bytes = if item.open {
                        &row.wire_bytes
                    } else {
                        row.collapsed_wire_bytes.as_ref().unwrap_or(&row.wire_bytes)
                    };
                    write_row_with_child_count(&mut out, base_bytes, item.child_count);
                    session_arcs.push(row.projected_wire_row(item.open, item.child_count));
                }
            }
            (out, session_arcs, Some(plan.child_counts))
        } else {
            let (est_bytes, est_rows) = if let Some(scope) = project {
                published
                    .rows
                    .iter()
                    .filter(|row| row.in_project(scope))
                    .fold((128usize, 0usize), |(bytes, count), row| {
                        (bytes.saturating_add(row.wire_bytes.len() + 1), count + 1)
                    })
            } else {
                (
                    published
                        .total_wire_bytes
                        .saturating_add(published.rows.len())
                        .saturating_add(128),
                    published.rows.len(),
                )
            };
            let mut out = Vec::with_capacity(est_bytes);
            out.extend_from_slice(b"{\"sessions\":[");
            let mut session_arcs = Vec::with_capacity(est_rows);
            let mut first = true;
            for (pos, row) in published.rows.iter().enumerate() {
                if let Some(scope) = project
                    && !row.in_project(scope)
                {
                    continue;
                }
                if !first {
                    out.push(b',');
                }
                first = false;
                if let Some(decorated) = patched.remove(&pos) {
                    serde_json::to_writer(&mut out, &decorated)
                        .expect("serde_json::Value serializes");
                    session_arcs.push(Arc::new(decorated));
                } else {
                    out.extend_from_slice(&row.wire_bytes);
                    session_arcs.push(Arc::clone(&row.wire_row));
                }
            }
            (out, session_arcs, None)
        };
        let built_at_value = Value::from(published.built_at);
        out.extend_from_slice(b"],\"sig\":");
        serde_json::to_writer(&mut out, &view_sig).expect("serde_json::Value serializes");
        out.extend_from_slice(b",\"built_at\":");
        serde_json::to_writer(&mut out, &built_at_value).expect("serde_json::Value serializes");
        let mut envelope = serde_json::Map::with_capacity(3);
        envelope.insert("sig".into(), Value::String(view_sig));
        envelope.insert("built_at".into(), built_at_value);
        if let Some(child_counts) = child_counts {
            out.extend_from_slice(b",\"child_counts\":");
            serde_json::to_writer(&mut out, &child_counts).expect("serde_json::Value serializes");
            envelope.insert("child_counts".into(), child_counts);
        }
        out.push(b'}');
        let bytes = Bytes::from(out);
        let prepared = crate::list_sync::PreparedArcList {
            rows_token: Arc::new(()),
            envelope,
            collections: vec![("sessions", "uid", Arc::new(session_arcs))],
        };
        if let Some(revision) = revision {
            caches.retain(|entry| entry.projection != projection_key);
            if caches.len() >= SERIALIZED_LIST_CACHE_CAP {
                caches.pop_front();
            }
            caches.push_back(SerializedList {
                doc_token: Arc::clone(&published.doc_token),
                revision,
                bytes: bytes.clone(),
                prepared: prepared.clone(),
                projection: projection_key,
            });
        }
        Ok((bytes, Some(prepared)))
    }

    /// The published list rendered for the wire: assembled from pre-stripped
    /// `wire_row`s, decorated from the view cache when its lock is free (an
    /// open in progress is never waited for; anchors then stay absent and
    /// `None` says so).
    fn render_wire_value(&self, published: &Published) -> (Value, Option<u64>) {
        let cached = self
            .views
            .try_lock()
            .ok()
            .map(|views| (views.decorations(), views.revision()));
        let (mut patched, revision) = match cached {
            Some((views, revision)) => (decorated_wire_rows(published, &views), Some(revision)),
            None => (HashMap::new(), None),
        };
        let mut sessions = Vec::with_capacity(published.rows.len());
        for (pos, row) in published.rows.iter().enumerate() {
            if let Some(decorated) = patched.remove(&pos) {
                sessions.push(decorated);
            } else {
                sessions.push((*row.wire_row).clone());
            }
        }
        (
            index::list_document_at(sessions, published.sig.clone(), published.built_at),
            revision,
        )
    }

    pub fn messages(&self, uid: &str, query: &MessageQuery) -> Result<Value, SessionError> {
        validate_message_query(query)?;
        self.snapshot(uid, &query.agent)?.messages(query)
    }

    /// Rows and the verified native catalog from one fresh index snapshot.
    /// Run on the blocking reader (directory walk).
    pub fn search_snapshot(&self) -> Result<SessionSnapshot, SessionError> {
        let published = self.publish(true)?;
        Ok(SessionSnapshot {
            list: (**published.document()).clone(),
            index: published.index.clone(),
        })
    }

    /// Freeze the candidate list for callers expecting owned `Vec<Value>` rows.
    /// Run on the blocking reader.
    pub fn search_pool(&self) -> Result<SearchPool, SessionError> {
        let published = self.publish(false)?;
        if let Some(cached) = &self.list_state()?.search_rows
            && Arc::ptr_eq(&cached.published, &published)
        {
            return Ok(SearchPool {
                rows: cached.rows.clone(),
                published,
            });
        }
        let rows: Arc<Vec<Value>> = Arc::new(
            published
                .rows
                .iter()
                .map(|row| (*row.wire_row).clone())
                .collect(),
        );
        self.list_state()?.search_rows = Some(SearchRows {
            published: published.clone(),
            rows: rows.clone(),
        });
        Ok(SearchPool { rows, published })
    }

    /// Freeze the candidate list for one search without deep-cloning rows.
    /// Run on the blocking reader.
    pub fn search_arc_pool(&self) -> Result<SearchArcPool, SessionError> {
        let published = self.publish(false)?;
        if let Some(cached) = &self.list_state()?.search_arc_rows
            && Arc::ptr_eq(&cached.published, &published)
        {
            return Ok(SearchArcPool {
                rows: cached.rows.clone(),
                published,
            });
        }
        let rows: Arc<Vec<Arc<Value>>> = Arc::new(
            published
                .rows
                .iter()
                .map(|row| Arc::clone(&row.wire_row))
                .collect(),
        );
        self.list_state()?.search_arc_rows = Some(SearchArcRows {
            published: published.clone(),
            rows: rows.clone(),
        });
        Ok(SearchArcPool { rows, published })
    }

    /// The cached view when it still describes the current files, without
    /// streaming anything.
    pub fn search_view_cached(
        &self,
        pool: &SearchArcPool,
        uid: &str,
    ) -> Result<Option<Arc<ViewSnapshot>>, SessionError> {
        let prepared = pool.prepare(uid)?;
        let deps = IndexDeps {
            index: &prepared.published.index,
        };
        drop(self.views()?);
        Views::cached_current(&self.views, &prepared.request, &deps)
    }

    /// A one-off projection of the main view outside every lock; nothing is
    /// retained (search-text cache misses of idle sessions).
    pub fn search_text_transient(
        &self,
        pool: &SearchArcPool,
        uid: &str,
    ) -> Result<String, SessionError> {
        let prepared = pool.prepare(uid)?;
        let deps = IndexDeps {
            index: &prepared.published.index,
        };
        let prefixes = self.views()?.prefixes();
        search_text(&prepared.request, &deps, Some(&prefixes))
    }

    /// Everything the searchable text of the main view depends on, from
    /// `stat` and the index alone (no file content): the data file version,
    /// the Claude display pin and the declared Codex fixed-prefix chain with
    /// each parent's version — or the graph error that makes it unreadable.
    /// Metadata sidecars, names and rows never enter the text, so they are
    /// deliberately not part of it. 503 when a file cannot be stamped.
    pub fn search_version(
        &self,
        pool: &SearchArcPool,
        uid: &str,
    ) -> Result<SearchVersion, SessionError> {
        let index = &pool.published.index;
        let owner = index
            .candidate(uid)
            .ok_or_else(|| SessionError::new(404, "会话不存在"))?;
        if owner.is_agent() && owner.owner.is_none() {
            return Err(owner
                .owner_error
                .clone()
                .unwrap_or_else(|| SessionError::new(404, "子代理必须通过所属主会话访问")));
        }
        let (data, data_stamp) = match search_data_stamp(owner)? {
            Some(file_stamp) => (
                Some((file_stamp.file_identity, file_stamp.size)),
                Some(SearchFileStamp {
                    size: file_stamp.size,
                    modified: file_stamp.modified,
                    identity: file_stamp.identity,
                }),
            ),
            None => (None, None),
        };
        let pin = (!owner.is_agent()
            && owner.source == "claude"
            && !is_claude_subagent_path(owner.source, &owner.data))
        .then(|| {
            pool.published
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.timeline(uid))
                .map(|pin| (pin.tip.clone(), pin.stale_end))
        })
        .flatten();
        let chain = match index.physical_chain(uid) {
            Ok(chain) => {
                let mut parents = Vec::with_capacity(chain.len());
                for (parent, cut) in chain {
                    let parent_data =
                        search_data_stamp(parent)?.map(|file_stamp| SearchFileStamp {
                            size: file_stamp.size,
                            modified: file_stamp.modified,
                            identity: file_stamp.identity,
                        });
                    parents.push(SearchChainParent {
                        path: parent.path.to_string_lossy().into_owned(),
                        cut,
                        data: parent_data,
                    });
                }
                SearchChainVersion::Parents(parents)
            }
            Err(error) => SearchChainVersion::Error {
                status: error.status,
                message: error.message,
            },
        };
        Ok(SearchVersion {
            key: SearchVersionKey {
                source: owner.source,
                path: owner.path.to_string_lossy().into_owned(),
                data: data_stamp,
                pin,
                chain,
            },
            data,
        })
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
            loop {
                // A request may have waited behind another open. Resolve the
                // newest published row, pin and dependency graph before admitting
                // its result; recomposition and all stats run outside cache locks.
                // Metadata can change while no other request has published a
                // list yet. Refresh its snapshot here as well as the index TTL.
                let published = self.publish_within(false, OPEN_TTL)?;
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
            // The view read a newer version of its file than the index
            // published (an append, rewrite or a Grok chat created between
            // the last walk and this open): rescan once so the row the view
            // reports as `meta` (size, updated, title, chat_exists) describes
            // the same bytes. The cached view is reused, only its row changes.
            // (Pacing this rescan was tried and rejected: the
            // read-model tests and docs promise that `meta` and the bytes
            // agree; the walk+rebuild per observed append stays, see
            // docs/performance.md.)
            Ok(snapshot) if !force && !rescanned && !leaf_is_published(&prepared, &snapshot) => {
                self.open_pass(uid, agent, true, true)
            }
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
        Ok(self.publish_within(force, OPEN_TTL)?.index.catalog())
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

    fn metadata_snapshot(&self) -> Option<Arc<MetadataSnapshot>> {
        self.metadata.as_ref().map(|store| store.snapshot())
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
    if owner.source == "agy" {
        let leaf = selected.unwrap_or(owner);
        row["background_timers"] = json!(leaf.summary.background_timers);
        row["background_commands"] = json!(leaf.summary.background_commands);
        if selected.is_none() {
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

fn build_published_row(
    index_row: Arc<Value>,
    enrich_inputs: CrossRowInputs,
    index: &IndexSnapshot,
    metadata: Option<&MetadataSnapshot>,
    pending_deletions: &BTreeSet<(String, String)>,
) -> PublishedRow {
    let mut row = (*index_row).clone();
    index_cursors(&mut row, index);
    if let Some(metadata) = metadata {
        metadata.apply_row_enrich(&mut row, &enrich_inputs);
        timeline_pin_row(&mut row, index, metadata);
    }
    if !pending_deletions.is_empty() {
        let source = row["source"].as_str().unwrap_or_default();
        let sid = row["sid"].as_str().unwrap_or_default();
        if pending_deletions
            .iter()
            .any(|(del_src, del_sid)| del_src == source && del_sid == sid)
        {
            row["pending_delete"] = json!(true);
        }
    }
    let enriched_bytes: Arc<[u8]> = serde_json::to_vec(&row).expect("row serialize").into();
    let uid: Arc<str> = Arc::from(row["uid"].as_str().unwrap_or_default());
    let has_removable_warnings = (row["supported"] != false
        && row.get("migration_warnings").is_some())
        || row
            .get("agent_items")
            .and_then(Value::as_array)
            .is_some_and(|items| {
                items.iter().any(|item| {
                    item["supported"] != false && item.get("migration_warnings").is_some()
                })
            });
    let (enriched, wire_row, wire_bytes, ui) = if has_removable_warnings {
        let mut stripped = row.clone();
        strip_single_row_warnings(&mut stripped);
        let wire_bytes: Arc<[u8]> = serde_json::to_vec(&stripped).expect("row serialize").into();
        let ui = crate::ui_events::normalize_row_ui(stripped.clone(), Some(&uid));
        (Arc::new(row), Arc::new(stripped), wire_bytes, ui)
    } else {
        let ui = crate::ui_events::normalize_row_ui(row.clone(), Some(&uid));
        let enriched = Arc::new(row);
        let wire_row = Arc::clone(&enriched);
        let wire_bytes = Arc::clone(&enriched_bytes);
        (enriched, wire_row, wire_bytes, ui)
    };
    let sidebar = sidebar::RowSidebar::from_wire_row(&wire_row);
    let (collapsed_wire_row, collapsed_wire_bytes) = if wire_row
        .as_object()
        .is_some_and(|object| object.contains_key("agent_items"))
    {
        let mut collapsed = (*wire_row).clone();
        if let Some(object) = collapsed.as_object_mut() {
            object.remove("agent_items");
        }
        let bytes: Arc<[u8]> = serde_json::to_vec(&collapsed)
            .expect("row serialize")
            .into();
        (Some(Arc::new(collapsed)), Some(bytes))
    } else {
        (None, None)
    };
    PublishedRow {
        uid,
        index_row,
        enrich_inputs,
        enriched,
        enriched_bytes,
        wire_row,
        wire_bytes,
        collapsed_wire_row,
        collapsed_wire_bytes,
        sidebar,
        projected_cache: Arc::new(Mutex::new(None)),
        ui,
    }
}

/// The physical part of the message cursor from the index: `{end, head}`
/// of the committed prefix, for supported rows and their agent items. The
/// semantic `anchor` needs the projection and is added from a cached view.
fn index_cursors(row: &mut Value, index: &IndexSnapshot) {
    let Some(uid) = row["uid"].as_str() else {
        return;
    };
    let uid = uid.to_owned();
    if row["supported"] != false
        && let Some(entry) = index.candidate(&uid)
        && let Some(cursor) = index_cursor(entry)
    {
        row["cursor"] = cursor;
    }
    // `get_mut`, never `row["agent_items"]`: IndexMut would insert a null.
    if let Some(items) = row.get_mut("agent_items").and_then(Value::as_array_mut) {
        for item in items {
            if item["supported"] != false
                && let Some(id) = item["id"].as_str()
                && let Some(entry) = index.agent(&uid, id)
                && let Some(cursor) = index_cursor(entry)
            {
                item["cursor"] = cursor;
            }
        }
    }
}

fn index_cursor(entry: &CandidateRef) -> Option<Value> {
    match (entry.committed(), entry.cursor_head()) {
        (Some(end), Some(head)) => Some(json!({"end": end, "head": head})),
        // A Grok/OpenCode/Agy/Kiro session without a chat file projects to an empty history.
        _ if matches!(entry.source, "grok" | "opencode" | "agy" | "kiro")
            && entry.stamp.is_none() =>
        {
            Some(json!({"end": 0, "head": views::head(&[], 0)}))
        }
        _ => None,
    }
}

/// The persisted Claude display pin on its row, from the metadata alone:
/// `retired:false` is certain while the file has not grown past the pinned
/// boundary; otherwise retirement needs the projection and comes from the
/// cached view (`view_decorations`) or the opened session.
fn timeline_pin_row(row: &mut Value, index: &IndexSnapshot, metadata: &MetadataSnapshot) {
    let Some(uid) = row["uid"].as_str() else {
        return;
    };
    let Some(entry) = index.candidate(uid) else {
        return;
    };
    if entry.source != "claude" || entry.is_agent() {
        return;
    }
    let Some(pin) = metadata.timeline(uid) else {
        return;
    };
    let mut value = json!({
        "target": pin.target, "tip": pin.tip, "stale_end": pin.stale_end,
        "pinned_at": pin.pinned_at, "native_rewind": false,
    });
    if pin.cli {
        value["cli"] = json!(true);
    }
    if entry.committed() == Some(pin.stale_end) {
        value["retired"] = json!(false);
    }
    row["timeline_pin"] = value;
}

/// Public list rows carry `migration_warnings` only when unsupported (the
/// fatal reason, like the batch-35 contract); the non-fatal notes of a
/// supported row (and of its `agent_items`) stay in the detail `meta` only.
/// Nothing in the frontend reads it.
fn strip_single_row_warnings(row: &mut Value) {
    fn strip(row: &mut Value) {
        if row["supported"] != false
            && let Some(object) = row.as_object_mut()
        {
            object.remove("migration_warnings");
        }
    }
    strip(row);
    // `get_mut`, never `row["agent_items"]`: IndexMut would insert a null.
    for item in row
        .get_mut("agent_items")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        strip(item);
    }
}

fn decorated_wire_rows(
    published: &Published,
    views: &BTreeMap<(String, String), Arc<ViewSnapshot>>,
) -> HashMap<usize, Value> {
    decorated_rows(published, views, false)
}

fn decorated_rows(
    published: &Published,
    views: &BTreeMap<(String, String), Arc<ViewSnapshot>>,
    use_enriched: bool,
) -> HashMap<usize, Value> {
    let mut patched = HashMap::new();
    if views.is_empty() {
        return patched;
    }
    let index = &published.index;
    for ((uid, agent), view) in views {
        let Some(&pos) = published.positions.get(uid.as_str()) else {
            continue;
        };
        let Some(base) = published
            .rows
            .get(pos)
            .filter(|row| row.uid.as_ref() == uid.as_str())
        else {
            continue;
        };
        let source_row = if use_enriched {
            &base.enriched
        } else {
            &base.wire_row
        };
        if agent.is_empty() {
            if let Some(entry) = index.candidate(uid)
                && view.view.parsed.candidate.is_version_of(entry)
                && view.view.parsed.pin
                    == pin_for(
                        published.metadata.as_ref(),
                        &view.view.parsed.candidate,
                        uid,
                    )
            {
                let row = patched.entry(pos).or_insert_with(|| (**source_row).clone());
                if row["cursor"].is_object() {
                    row["cursor"]["anchor"] = json!(view.anchor);
                }
                if row["timeline_pin"].is_object() && view.view.meta["timeline_pin"].is_object() {
                    row["timeline_pin"] = view.view.meta["timeline_pin"].clone();
                }
            }
        } else if let Some(entry) = index.agent(uid, agent)
            && view.view.parsed.candidate.is_version_of(entry)
            && source_row.get("agent_items").is_some_and(Value::is_array)
        {
            let row = patched.entry(pos).or_insert_with(|| (**source_row).clone());
            if let Some(items) = row.get_mut("agent_items").and_then(Value::as_array_mut) {
                for item in items {
                    if item["id"].as_str() == Some(agent.as_str()) && item["cursor"].is_object() {
                        item["cursor"]["anchor"] = json!(view.anchor);
                    }
                }
            }
        }
    }
    patched
}

/// Borrow from the view cache what the list cannot derive itself, for every
/// row whose cached view is exactly the file version (and pin) the index
/// published: the semantic `cursor.anchor` and the pin's retirement state.
fn view_decorations(
    document: &mut Value,
    views: &BTreeMap<(String, String), Arc<ViewSnapshot>>,
    published: &Published,
) {
    if views.is_empty() {
        return;
    }
    let index = &published.index;
    let Some(rows) = document["sessions"].as_array_mut() else {
        return;
    };
    for ((uid, agent), view) in views {
        let Some(&pos) = published.positions.get(uid.as_str()) else {
            continue;
        };
        let Some(row) = rows
            .get_mut(pos)
            .filter(|row| row["uid"].as_str() == Some(uid.as_str()))
        else {
            continue;
        };
        if agent.is_empty() {
            if let Some(entry) = index.candidate(uid)
                && view.view.parsed.candidate.is_version_of(entry)
                && view.view.parsed.pin
                    == pin_for(
                        published.metadata.as_ref(),
                        &view.view.parsed.candidate,
                        uid,
                    )
            {
                if row["cursor"].is_object() {
                    row["cursor"]["anchor"] = json!(view.anchor);
                }
                if row["timeline_pin"].is_object() && view.view.meta["timeline_pin"].is_object() {
                    row["timeline_pin"] = view.view.meta["timeline_pin"].clone();
                }
            }
        } else if let Some(entry) = index.agent(uid, agent)
            && view.view.parsed.candidate.is_version_of(entry)
            && let Some(items) = row.get_mut("agent_items").and_then(Value::as_array_mut)
        {
            for item in items {
                if item["id"].as_str() == Some(agent.as_str()) && item["cursor"].is_object() {
                    item["cursor"]["anchor"] = json!(view.anchor);
                }
            }
        }
    }
}

/// Resolved pin request: the tip to display and the committed boundary whose
/// later native records retire it. Not a native operation of any kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RewindTarget {
    pub tip: String,
    pub stale_end: u64,
}

pub(crate) fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha1::digest(bytes))
}

pub(crate) fn path_text(path: &Path) -> std::borrow::Cow<'_, str> {
    let text = path.to_string_lossy();
    #[cfg(windows)]
    let text: std::borrow::Cow<'_, str> = {
        // `str(Path.resolve())` uses an ordinary drive/UNC spelling,
        // while Rust canonicalize returns the Win32 verbatim `\\?\` form.
        // UIDs are a hash of that spelling and must stay identical whether
        // the caller passes a configured path or its canonicalized equivalent.
        let spelled = if let Some(rest) = text.strip_prefix("\\\\?\\UNC\\") {
            format!("\\\\{rest}").replace('/', "\\")
        } else if let Some(rest) = text.strip_prefix("\\\\?\\") {
            rest.replace('/', "\\")
        } else {
            text.replace('/', "\\")
        };
        spelled.into()
    };
    text
}

pub(crate) fn uid_for(source: &str, path: &Path) -> String {
    format!("{source}:{}", &hash(path_text(path).as_bytes())[..16])
}

fn timestamp(nanos: u128) -> String {
    chrono::DateTime::from_timestamp(
        (nanos / 1_000_000_000) as i64,
        (nanos % 1_000_000_000) as u32,
    )
    .unwrap_or_default()
    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub(crate) fn stamp(path: &Path) -> Result<FileStamp, SessionError> {
    let file =
        fs::File::open(path).map_err(|_| SessionError::new(503, "已配置的会话文件暂时不可读取"))?;
    file_stamp(&file)
}

pub(super) fn file_stamp(file: &fs::File) -> Result<FileStamp, SessionError> {
    #[cfg(windows)]
    let metadata = cap_std::fs::Metadata::from_file(file)
        .map_err(|_| SessionError::new(503, "已配置的会话文件暂时不可读取"))?;
    #[cfg(not(windows))]
    let metadata = file
        .metadata()
        .map_err(|_| SessionError::new(503, "已配置的会话文件暂时不可读取"))?;
    if !metadata.is_file() {
        return Err(SessionError::new(403, "会话输入必须是普通文件"));
    }
    Ok(metadata_stamp(&metadata))
}

#[cfg(not(windows))]
fn metadata_stamp(metadata: &fs::Metadata) -> FileStamp {
    let modified = metadata
        .modified()
        .unwrap_or(UNIX_EPOCH)
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let identity = {
        use std::os::unix::fs::MetadataExt;
        format!(
            "{}:{}:{}:{}",
            metadata.dev(),
            metadata.ino(),
            metadata.ctime(),
            metadata.ctime_nsec()
        )
    };
    let file_identity = {
        use std::os::unix::fs::MetadataExt;
        format!("{}:{}", metadata.dev(), metadata.ino())
    };
    FileStamp {
        size: metadata.len(),
        modified,
        identity,
        file_identity,
    }
}

#[cfg(windows)]
fn metadata_stamp(metadata: &cap_std::fs::Metadata) -> FileStamp {
    use cap_fs_ext::MetadataExt;
    let modified = metadata
        .modified()
        .ok()
        .map(cap_std::time::SystemTime::into_std)
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_nanos());
    let file_identity = format!("{}:{}", metadata.dev(), metadata.ino());
    FileStamp {
        size: metadata.len(),
        modified,
        identity: file_identity.clone(),
        file_identity,
    }
}

pub(crate) fn trusted_path(root: &Path, path: &Path) -> Result<(), SessionError> {
    if !path.starts_with(root) {
        return Err(SessionError::new(403, "会话输入路径越过已配置的数据源边界"));
    }
    Ok(())
}

pub(crate) fn restamp(candidate: &Candidate) -> Result<Candidate, SessionError> {
    let mut next = candidate.clone();
    next.stamps.clear();
    let has_data = if matches!(candidate.source, "grok" | "opencode" | "agy" | "kiro") {
        trusted_path(&candidate.root, &candidate.path)?;
        fs::metadata(&candidate.data).is_ok_and(|metadata| metadata.is_file())
    } else {
        true
    };
    if has_data {
        trusted_path(&candidate.root, &candidate.data)?;
        next.stamps.push(stamp(&candidate.data)?);
    }
    if let Some(summary) = &candidate.summary {
        trusted_path(&candidate.root, summary)?;
        let summary_stamp = stamp(summary)?;
        next.stamps.push(summary_stamp);
    }
    Ok(next)
}

fn search_data_stamp(entry: &CandidateRef) -> Result<Option<FileStamp>, SessionError> {
    let has_data = if matches!(entry.source, "grok" | "opencode" | "agy" | "kiro") {
        trusted_path(&entry.root, &entry.path)?;
        fs::metadata(&entry.data).is_ok_and(|metadata| metadata.is_file())
    } else {
        true
    };
    let data = if has_data {
        trusted_path(&entry.root, &entry.data)?;
        Some(stamp(&entry.data)?)
    } else {
        None
    };
    if let Some(summary) = &entry.summary_path {
        trusted_path(&entry.root, summary)?;
        let _ = stamp(summary)?;
    }
    Ok(data)
}

fn is_claude_subagent_path(source: &str, data: &Path) -> bool {
    source == "claude"
        && data
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "subagents")
        && data
            .file_stem()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("agent-"))
            .is_some_and(|agent| !agent.is_empty())
}

fn claude_agent_of(candidate: &Candidate) -> String {
    if candidate.source == "claude"
        && candidate
            .data
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "subagents")
    {
        candidate
            .data
            .file_stem()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("agent-"))
            .unwrap_or("")
    } else {
        ""
    }
    .to_owned()
}

/// The persisted display pin that applies to this physical entry: Claude main
/// sessions only. Anything else parses exactly as before.
fn pin_for(
    metadata: Option<&Arc<MetadataSnapshot>>,
    candidate: &Candidate,
    uid: &str,
) -> Option<crate::metadata::TimelinePin> {
    if candidate.source != "claude" || !claude_agent_of(candidate).is_empty() {
        return None;
    }
    metadata?.timeline(uid).cloned()
}

mod media_projection;
