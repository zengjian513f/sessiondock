//! Search-text production: where the body of one candidate comes from, in
//! this order — the persistent cache at the candidate's current version, a
//! still-current view in the LRU (borrowed, then remembered), else a
//! transient projection under the shared parse-slot budget, matched and
//! dropped (never retained: keeping decoded records resident to decode only
//! appended bytes would cost several times the file per active session,
//! against the read model's memory rule). One producer
//! per uid; a second search waits and re-reads the cache. Bodies are built only
//! on search requests (docs/read-model.md "搜索").
//!
//! The query's prefilter runs on the cache's resident folded copy first, so
//! a body that cannot match is never opened (its version is still taken
//! from `stat`, the contract being that an append is visible to the next
//! search). A cache hit can backfill a missing folded copy in bounded UTF-8
//! chunks, then stream the original text for matching.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use super::{
    Outcome, PreparedSearch, Scanned, Scanner, SearchError, body,
    cache::{CHUNK_BYTES, Cached, Folded, Hit, Lookup, ParseSlots, SearchCache, TextReader},
};
use crate::sessions::{SearchArcPool, SearchVersion, SessionError, SessionStore};
use serde_json::json;

/// The in-flight budget shared by whole-body matching and folded backfills.
pub const WHOLE_BODY_BUDGET: u64 = 64 * 1024 * 1024;
const WHOLE_BODY_UNIT: u64 = 8 * 1024 * 1024;

/// Hand freed heap back to the OS after parses: transient projections leave
/// glibc arenas fragmented, and a search must not raise the resident set for
/// good. glibc only; a no-op elsewhere (and harmless under another global
/// allocator, whose memory it does not manage).
pub fn release_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> i32;
        }
        // SAFETY: glibc's malloc_trim takes no pointers and is thread-safe.
        unsafe {
            malloc_trim(0);
        }
    }
}

fn cancelled_error() -> SessionError {
    SessionError {
        status: 499,
        message: "搜索已取消".to_owned(),
    }
}

fn match_identity(
    query: &PreparedSearch,
    identity: &str,
    cancelled: &AtomicBool,
) -> Result<Outcome, SearchError> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(SearchError::cancelled());
    }
    if !query.prefilter().is_none() {
        let mut folded_stack = [0u8; 256];
        if identity.is_ascii() && identity.len() <= folded_stack.len() {
            for (dst, src) in folded_stack[..identity.len()]
                .iter_mut()
                .zip(identity.as_bytes())
            {
                *dst = src.to_ascii_uppercase();
            }
            if !query.admits(&folded_stack[..identity.len()]) {
                return Ok(None);
            }
        } else {
            let folded = super::fold::fold(identity);
            if !query.admits(&folded) {
                return Ok(None);
            }
        }
    }
    super::matches(query, identity, cancelled)
}

/// The body of one candidate for matching.
pub enum Source {
    Text(TextReader),
    Error { status: u16, message: String },
}

impl From<Hit> for Source {
    fn from(hit: Hit) -> Self {
        match hit {
            Hit::Text(reader) => Source::Text(reader),
            Hit::Error { status, message } => Source::Error { status, message },
        }
    }
}

impl From<Cached> for Source {
    fn from(cached: Cached) -> Self {
        match cached {
            Cached::Text(text) => Source::Text(TextReader::memory(text)),
            Cached::Error { status, message } => Source::Error { status, message },
        }
    }
}

type FoldedSource = (Source, Option<Arc<Folded>>);

pub struct SearchService {
    pub store: Arc<SessionStore>,
    pub cache: Arc<SearchCache>,
    pub slots: Arc<ParseSlots>,
    whole_reads: ParseSlots,
    pub workers: usize,
    /// Bodies produced (parsed) so far; a search that moved it trims the heap.
    produced: AtomicUsize,
}

impl SearchService {
    /// Each sidecar matches its own semantic body. Never combine terms from
    /// different views to satisfy AND or include unmatched siblings.
    pub fn scan_session(
        &self,
        pool: &SearchArcPool,
        uid: &str,
        query: &PreparedSearch,
        cancelled: &AtomicBool,
        buffer: &mut Vec<u8>,
    ) -> Scanned {
        let mut main = None;
        let mut agents = Vec::new();
        let mut errors = Vec::new();
        let Some(row) = pool.row(uid) else {
            return Scanned::Error(SessionError {
                status: 404,
                message: "会话不存在".into(),
            });
        };
        let candidates = std::iter::once(None).chain(
            row["agent_items"]
                .as_array()
                .into_iter()
                .flatten()
                .map(Some),
        );
        for agent in candidates {
            let id = agent.and_then(|item| item["id"].as_str()).unwrap_or("");
            let mut scanned = match if agent.is_some() {
                pool.agent_uid(uid, id)
            } else {
                Ok(uid)
            } {
                Ok(key) => self.scan(pool, key, query, cancelled, buffer),
                Err(error) => Scanned::Error(error),
            };
            // Identity lookup is independent of the semantic body/cache and
            // also works for histories whose body cannot be projected. Keep
            // existing body hit counts/snippets when the body itself matches.
            if matches!(scanned, Scanned::Matched(None))
                || matches!(&scanned, Scanned::Error(error) if error.status != 499)
            {
                let mut stack_id = [0u8; 256];
                let heap_id: String;
                let identity = if agent.is_some() {
                    id
                } else {
                    let sid = row["sid"].as_str().unwrap_or("");
                    let needed = sid.len() + 1 + uid.len();
                    if needed <= stack_id.len() {
                        stack_id[..sid.len()].copy_from_slice(sid.as_bytes());
                        stack_id[sid.len()] = b'\n';
                        stack_id[sid.len() + 1..needed].copy_from_slice(uid.as_bytes());
                        std::str::from_utf8(&stack_id[..needed]).expect("UTF-8 identity segments")
                    } else {
                        heap_id = format!("{sid}\n{uid}");
                        heap_id.as_str()
                    }
                };
                match match_identity(query, identity, cancelled) {
                    Ok(Some(outcome)) => scanned = Scanned::Matched(Some(outcome)),
                    Ok(None) => {}
                    Err(error) => {
                        return Scanned::Error(SessionError {
                            status: error.status,
                            message: error.message,
                        });
                    }
                }
            }
            match scanned {
                Scanned::Matched(outcome) => {
                    if let Some(item) = agent {
                        if let Some((count, capped, snippet)) = outcome {
                            let mut item = item.clone();
                            if item["supported"] != false
                                && let Some(object) = item.as_object_mut()
                            {
                                object.remove("migration_warnings");
                            }
                            item["hits"] = json!(count);
                            item["hits_capped"] = json!(capped);
                            item["snippet"] = json!(snippet);
                            agents.push(item);
                        }
                    } else {
                        main = outcome;
                    }
                }
                Scanned::Error(error) => {
                    if error.status == 499 {
                        return Scanned::Error(error);
                    }
                    let mut error = json!({"uid":uid, "source":row["source"],
                        "name":agent.unwrap_or(row)["title"], "status":error.status,
                        "code":if error.status == 501 { "unsupported_history" } else { "session_error" },
                        "error":error.message});
                    if agent.is_some() {
                        error["agent"] = json!(id);
                    }
                    errors.push(error);
                }
                Scanned::Session { .. } => unreachable!("scan returns one view"),
            }
        }
        Scanned::Session {
            main,
            agents,
            errors,
        }
    }

    pub fn open(
        store: Arc<SessionStore>,
        cache_dir: Option<std::path::PathBuf>,
        cache_bytes: u64,
        fold_bytes: u64,
        workers: usize,
    ) -> std::io::Result<Self> {
        Ok(Self {
            store,
            cache: Arc::new(SearchCache::open(cache_dir, cache_bytes, fold_bytes)?),
            slots: Arc::new(ParseSlots::new(workers)),
            whole_reads: ParseSlots::with_unit(
                (WHOLE_BODY_BUDGET / WHOLE_BODY_UNIT) as usize,
                WHOLE_BODY_UNIT,
            ),
            workers: workers.max(1),
            produced: AtomicUsize::new(0),
        })
    }

    /// Number of bodies parsed so far (monotonic).
    pub fn produced(&self) -> usize {
        self.produced.load(Ordering::Relaxed)
    }

    /// Backfill eligible cache hits under the same transient memory budget
    /// as whole-body matching. Unreadable entries are dropped and rebuilt.
    fn folded_hit(
        &self,
        uid: &str,
        version: &SearchVersion,
        already_folded: bool,
        hit: Hit,
        cancelled: &AtomicBool,
        buffer: &mut Vec<u8>,
    ) -> Result<Option<FoldedSource>, SessionError> {
        let Hit::Text(mut reader) = hit else {
            return Ok(Some((hit.into(), None)));
        };
        let mut built_folded = None;
        if !already_folded
            && let Some(capacity) = self.cache.folded_capacity(reader.len())
            && !self.cache.has_folded(uid, version)
        {
            let bytes = (capacity as u64).saturating_add(CHUNK_BYTES as u64);
            let _budget = self
                .whole_reads
                .acquire(self.whole_reads.weight(bytes), cancelled)
                .ok_or_else(cancelled_error)?;
            if !self.cache.has_folded(uid, version) {
                match self
                    .cache
                    .backfill_folded(uid, version, &mut reader, buffer, capacity)
                {
                    Ok(folded) => built_folded = folded,
                    Err(_) => {
                        self.cache.remove(uid);
                        return Ok(None);
                    }
                }
            }
        }
        Ok(Some((Source::Text(reader), built_folded)))
    }

    fn source_at(
        &self,
        pool: &SearchArcPool,
        uid: &str,
        version: &SearchVersion,
        already_folded: bool,
        cancelled: &AtomicBool,
        buffer: &mut Vec<u8>,
    ) -> Result<FoldedSource, SessionError> {
        if let Lookup::Hit(hit) = self.cache.get(uid, version)
            && let Some(source) =
                self.folded_hit(uid, version, already_folded, hit, cancelled, buffer)?
        {
            return Ok(source);
        }
        // A view the LRU still holds for exactly these files costs nothing.
        if let Some(view) = self.store.search_view_cached(pool, uid)? {
            let text = body(&view);
            drop(view);
            let cached = Cached::Text(Arc::new(text));
            let built_folded = if self.store.search_version(pool, uid)? == *version {
                self.cache.put(uid, version, &cached)
            } else {
                None
            };
            return Ok((cached.into(), built_folded));
        }
        let _producer = self.cache.inflight(uid);
        if let Lookup::Hit(hit) = self.cache.get(uid, version)
            && let Some(source) =
                self.folded_hit(uid, version, already_folded, hit, cancelled, buffer)?
        {
            return Ok(source);
        }
        let bytes = version.data.as_ref().map_or(0, |(_, size)| *size);
        let Some(_slot) = self.slots.acquire(self.slots.weight(bytes), cancelled) else {
            return Err(cancelled_error());
        };
        let cached = match self.store.search_text_transient(pool, uid) {
            Ok(text) => Cached::Text(Arc::new(text)),
            Err(error) if Cached::cacheable_error(error.status) => Cached::Error {
                status: error.status,
                message: error.message,
            },
            Err(error) => return Err(error),
        };
        // Never persist a body under a version that changed while it was
        // being read; the next search parses once more.
        let built_folded = if self.store.search_version(pool, uid)? == *version {
            self.cache.put(uid, version, &cached)
        } else {
            None
        };
        let produced = self.produced.fetch_add(1, Ordering::Relaxed) + 1;
        // Each worker thread's arena keeps the high-water mark of its largest
        // projection until trimmed; without this a cold pass over many
        // sessions sits at (threads × largest parse) of freed-but-resident
        // heap. Trim after every large parse and every 32 small ones.
        if bytes >= super::cache::SLOT_BYTES || produced.is_multiple_of(32) {
            release_memory();
        }
        Ok((cached.into(), built_folded))
    }

    /// Match one candidate for a search request: the prefilter over the
    /// resident folded copy first (no file is touched for a body it rules
    /// out), then cached bodies stream through `buffer` chunk by chunk; a
    /// query that may match across newlines reads the body whole under the
    /// whole-body budget.
    pub fn scan(
        &self,
        pool: &SearchArcPool,
        uid: &str,
        query: &PreparedSearch,
        cancelled: &AtomicBool,
        buffer: &mut Vec<u8>,
    ) -> Scanned {
        let version = match self.store.search_version(pool, uid) {
            Ok(version) => version,
            Err(error) => return Scanned::Error(error),
        };
        let filtered = !query.prefilter().is_none();
        let folded = filtered.then(|| self.cache.folded(uid, &version)).flatten();
        if let Some(folded) = &folded
            && !query.admits(&folded.text)
        {
            return Scanned::Matched(None);
        }
        let (reader, built_folded) =
            match self.source_at(pool, uid, &version, folded.is_some(), cancelled, buffer) {
                Ok((Source::Text(reader), built_folded)) => (reader, built_folded),
                Ok((Source::Error { status, message }, _)) => {
                    return Scanned::Error(SessionError { status, message });
                }
                Err(error) => return Scanned::Error(error),
            };
        // The folded copy made just now (first service of this version).
        if filtered
            && folded.is_none()
            && let Some(folded) = built_folded.or_else(|| self.cache.folded(uid, &version))
            && !query.admits(&folded.text)
        {
            return Scanned::Matched(None);
        }
        match self.matches(reader, uid, query, cancelled, buffer) {
            Ok(outcome) => Scanned::Matched(outcome),
            Err(error) => Scanned::Error(SessionError {
                status: error.status,
                message: error.message,
            }),
        }
    }

    fn matches(
        &self,
        reader: TextReader,
        uid: &str,
        query: &PreparedSearch,
        cancelled: &AtomicBool,
        buffer: &mut Vec<u8>,
    ) -> Result<Outcome, SearchError> {
        let mut scanner = Scanner::new(query);
        if query.chunkable() {
            let result = reader.for_each_chunk(buffer, |chunk, last| {
                scanner.feed(chunk, last, cancelled)?;
                Ok(scanner.wants_more())
            });
            if let Err(error) = result {
                if error.status != 499 {
                    self.cache.remove(uid);
                }
                return Err(error);
            }
            return Ok(scanner.finish());
        }
        let Some(_budget) = self
            .whole_reads
            .acquire(self.whole_reads.weight(reader.len()), cancelled)
        else {
            return Err(SearchError::cancelled());
        };
        let text = reader.read_all().map_err(|error| {
            self.cache.remove(uid);
            SearchError::new(503, "session_error", error.to_string())
        })?;
        scanner.feed(&text, true, cancelled)?;
        Ok(scanner.finish())
    }
}
