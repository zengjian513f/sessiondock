//! Bounded LRU view and inherited-prefix caches plus single-owner open leases.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Instant;

use serde_json::Value;

use super::super::{Candidate, SessionError, budgets, records, restamp};
use super::parse::{
    FileSource, Pin, build, leaf_pin, parse_candidate, parse_candidate_retaining, validate_request,
    view_meta,
};
use super::snapshot::{Event, Parsed, View, ViewParts, ViewSnapshot};
use crate::metadata::TimelinePin;

/// LRU bounds of the view cache (default 16 entries / 128 MiB; docs/read-model.md).
/// Runtime view budgets: `SESSIONDOCK_CACHE_ENTRIES` /
/// `SESSIONDOCK_VIEW_CACHE_MB`.
fn view_limit() -> usize {
    budgets::caches().view_entries
}
fn view_byte_limit() -> usize {
    budgets::caches().view_bytes
}

/// Retained inherited prefixes: a handful of parents, within the view byte
/// budget (serialized event bytes, like the view LRU).
const PREFIX_ENTRIES: usize = 8;

/// Everything `Views` needs to build ONE logical view, as the index knows it.
/// Candidates carry the index's last stamps; `Views` restamps them itself and
/// treats any difference as an append/rewrite of that one file.
#[derive(Clone)]
pub(crate) struct ViewRequest {
    /// Canonical owner UID (`source:sha1(path)[:16]` of the main session).
    pub uid: String,
    /// Exact agent id (`""` for the main transcript); the id must match an
    /// entry of `row["agent_items"]` when `selected` is given.
    pub agent: String,
    /// The owner's (main session's) candidate file.
    pub owner: Candidate,
    /// The agent's own file (Claude `agent-<id>.jsonl` sidecar, Codex subagent
    /// rollout) when `agent` is not empty; `None` selects the owner itself.
    pub selected: Option<Candidate>,
    /// A Codex agent can display its own transcript while its owner's
    /// initial rollout is missing from the index.
    pub owner_missing_initial_rollout: bool,
    /// Persisted Claude display pin of the owner (main sessions only).
    pub pin: Option<TimelinePin>,
    /// The owner's published list row (topology, names and metadata already
    /// applied by the index); `messages.meta` is this row, so the
    /// view's metadata comes from here, never from a second derivation.
    pub row: Value,
}

impl ViewRequest {
    /// The index already establishes ownership for a Codex agent even when
    /// its main conversation cannot be projected. Its history is readable
    /// independently, while native operations still need a readable owner.
    pub(super) fn requires_owner_history(&self) -> bool {
        self.selected.is_some() && !self.owner_missing_initial_rollout
    }
}

/// How `Views` obtains the files a view depends on beyond the request:
/// inherited Codex fixed prefixes name their parent by native thread id.
/// Implementations resolve against the index; `Views` never joins paths.
pub(crate) trait Dependencies {
    /// The unique main (non-subagent) `source` transcript whose native thread
    /// id is `thread_id`. Errors use the established retry/contract codes:
    /// 501 when the parent is not indexed or is a subagent file, 409 when the
    /// id is ambiguous.
    fn thread(&self, source: &str, thread_id: &str) -> Result<Candidate, SessionError>;
    fn thread_from(
        &self,
        source: &str,
        thread_id: &str,
        _child: &str,
        _base: &Value,
    ) -> Result<Candidate, SessionError> {
        self.thread(source, thread_id)
    }
}

#[derive(Clone)]
struct FileEntry {
    parsed: Arc<Parsed>,
    encoded: usize,
    used: Instant,
}

/// One inherited fixed prefix, with the stamp of the parent file it was read
/// from: an unchanged stamp lets a rebuild of the child skip re-reading it.
#[derive(Clone)]
pub(super) struct Prefix {
    pub(super) child: String,
    pub(super) base: Value,
    /// The thread id the child declared for this parent.
    pub(super) thread: String,
    pub(super) candidate: Candidate,
    pub(super) cut: usize,
    pub(super) digest: Value,
}

pub(super) struct ViewValidation {
    pub(super) owner: Option<Candidate>,
    pub(super) prefixes: Vec<Prefix>,
    pub(super) pin: Option<TimelinePin>,
}

#[derive(Clone)]
struct CachedView {
    snapshot: Arc<ViewSnapshot>,
    owner: Option<Arc<Parsed>>,
    inherited_encoded: usize,
    used: Instant,
}

/// One projected inherited prefix `[0, cut)` of a parent file (events with
/// physical end zero), shared by every view and transient search projection
/// that declares it: ten forks of one gigabyte parent read it once, not ten
/// times. An entry is valid only for exactly the stamp it was read with.
pub(super) struct PrefixEntry {
    pub(super) candidate: Candidate,
    pub(super) meta: Value,
    pub(super) events: Arc<Vec<Event>>,
    pub(super) digest: String,
    pub(super) encoded: usize,
    pub(super) used: Instant,
}

/// Bounded LRU of inherited prefixes keyed by (parent uid, cut).
#[derive(Default)]
pub(crate) struct PrefixCache {
    entries: BTreeMap<(String, usize), PrefixEntry>,
    pub(super) eviction: u64,
    view_bytes: usize,
}

impl PrefixCache {
    fn evict(&mut self, uid: &str, retired: &mut Retired) {
        self.eviction = self.eviction.wrapping_add(1);
        let keys = self
            .entries
            .keys()
            .filter(|(parent, _)| parent == uid)
            .cloned()
            .collect::<Vec<_>>();
        for key in keys {
            retired
                .prefixes
                .push(self.entries.remove(&key).expect("selected prefix"));
        }
    }

    fn bytes(&self) -> usize {
        self.entries
            .values()
            .map(|entry| entry.encoded)
            .fold(0, usize::saturating_add)
    }

    fn reserve_views(&mut self, bytes: usize, retired: &mut Retired) {
        self.view_bytes = bytes;
        while self.bytes().saturating_add(bytes) > view_byte_limit() {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            retired
                .prefixes
                .push(self.entries.remove(&oldest).expect("selected prefix"));
        }
    }

    pub(super) fn get(
        &mut self,
        candidate: &Candidate,
        cut: usize,
    ) -> Option<(Value, Arc<Vec<Event>>, String)> {
        let key = (candidate.uid.clone(), cut);
        let entry = self.entries.get_mut(&key)?;
        if entry.candidate != *candidate {
            return None;
        }
        entry.used = Instant::now();
        Some((
            entry.meta.clone(),
            entry.events.clone(),
            entry.digest.clone(),
        ))
    }

    pub(super) fn insert(&mut self, cut: usize, entry: PrefixEntry, retired: &mut Retired) {
        let encoded = entry.encoded;
        let limit = view_byte_limit().saturating_sub(self.view_bytes);
        if encoded > limit {
            retired.prefixes.push(entry);
            return;
        }
        let bytes = |entries: &BTreeMap<(String, usize), PrefixEntry>| {
            entries
                .values()
                .map(|entry| entry.encoded)
                .fold(0usize, usize::saturating_add)
        };
        while !self.entries.is_empty()
            && (self.entries.len() >= PREFIX_ENTRIES
                || bytes(&self.entries).saturating_add(encoded) > limit)
        {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone())
                .expect("nonempty");
            retired
                .prefixes
                .push(self.entries.remove(&oldest).expect("selected prefix"));
        }
        let key = (entry.candidate.uid.clone(), cut);
        if let Some(old) = self.entries.insert(key, entry) {
            retired.prefixes.push(old);
        }
    }
}

/// The cached view with the request's row: the same snapshot when the
/// published row is unchanged, otherwise the same immutable parts under a
/// new meta (star, rename, agent menu) without touching any file.
pub(super) fn recompose(
    request: &ViewRequest,
    snapshot: &Arc<ViewSnapshot>,
) -> Result<Arc<ViewSnapshot>, SessionError> {
    let old = &snapshot.view;
    let meta = view_meta(request, &old.parsed)?;
    if old.meta == meta {
        return Ok(snapshot.clone());
    }
    let next_view = Arc::new(View::new(ViewParts {
        parsed: old.parsed.clone(),
        meta,
        inherited: old.inherited.clone(),
        inherited_encoded: old.inherited_encoded.clone(),
        identity: old.identity.clone(),
        native_scope: old.native_scope.clone(),
        sources: old.sources.clone(),
        dependencies: old.dependencies.clone(),
    }));
    let same_rename = old.rename_at == next_view.rename_at
        && old.rename.as_ref().map(|event| &event.message)
            == next_view.rename.as_ref().map(|event| &event.message);
    let file_references = if same_rename {
        snapshot.file_references.clone()
    } else {
        Arc::new(OnceLock::new())
    };
    Ok(Arc::new(ViewSnapshot::with_caches(
        next_view,
        snapshot.validation.clone(),
        file_references,
        snapshot.native_spans.clone(),
    )))
}

/// Bounded LRU of opened sessions. The list never opens through it; it
/// only borrows what a cached view already knows (`view_decorations`).
#[derive(Default)]
pub(crate) struct Views {
    files: BTreeMap<String, FileEntry>,
    views: BTreeMap<(String, String), CachedView>,
    records: records::RecordCache,
    /// Shared with the store's transient (search) projections.
    prefixes: Arc<Mutex<PrefixCache>>,
    /// Bumped whenever a `(uid, agent)` entry is inserted, replaced by a
    /// different snapshot or removed — exactly the changes that can alter
    /// what the list borrows from this cache. Shared with the facade
    /// (`revision_handle`) so the list's serialized-bytes cache can compare
    /// it without taking this lock.
    revision: Arc<AtomicU64>,
    /// Only active opens have a gate. No idle per-UID cache or lock table.
    flights: BTreeMap<String, Weak<Flight>>,
    /// An eviction prevents overlapping builds from repopulating the cache,
    /// including dependencies not yet resolved when the eviction occurred.
    eviction: u64,
}

impl Views {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// The inherited-prefix cache, to share with `search_text`.
    pub(crate) fn prefixes(&self) -> Arc<Mutex<PrefixCache>> {
        self.prefixes.clone()
    }

    /// The counter behind [`Views::revision`], readable without the lock.
    pub(crate) fn revision_handle(&self) -> Arc<AtomicU64> {
        self.revision.clone()
    }

    /// The current revision of the cached-view set (see the field).
    pub(crate) fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    fn bump(&self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
    }

    fn byte_limit(&self) -> usize {
        view_byte_limit()
    }

    /// File I/O, version checks, metadata recomposition and provider work
    /// run outside the shared cache lock. The lease serializes only opens of
    /// this owner; a dependency never acquires another owner's gate.
    pub(crate) fn open<'a>(
        shared: &'a Mutex<Self>,
        request: &ViewRequest,
        deps: &dyn Dependencies,
    ) -> Result<PendingView<'a>, SessionError> {
        validate_request(request)?;
        let lease = OpenLease::acquire(shared, &request.uid)?;
        let key = (request.uid.clone(), request.agent.clone());
        let (previous, prefixes, eviction) = {
            let cache = lock_views(shared)?;
            (
                cache.views.get(&key).cloned(),
                cache.prefixes.clone(),
                cache.eviction,
            )
        };
        let owner = restamp(&request.owner)?;
        let selected = request.selected.as_ref().map(restamp).transpose()?;
        let leaf = selected.clone().unwrap_or_else(|| owner.clone());
        let pin = leaf_pin(request, &leaf);
        let mut files = CachedFiles {
            shared,
            eviction,
            files: BTreeMap::new(),
            records: Vec::new(),
            trim: Trim::None,
        };
        let cached = if let Some(cached) = previous.as_ref()
            && cached.snapshot.is_current(
                &leaf,
                request.requires_owner_history().then_some(&owner),
                pin.as_ref(),
                deps,
            )? {
            let mut cached = cached.clone();
            cached.snapshot = recompose(request, &cached.snapshot)?;
            cached.used = Instant::now();
            cached
        } else {
            let built = build(
                request,
                deps,
                &mut files,
                Some(&prefixes),
                owner,
                selected,
                pin.clone(),
                previous
                    .as_ref()
                    .map(|cached| cached.snapshot.validation.prefixes.as_slice()),
                previous.as_ref().map(|cached| {
                    (
                        cached.snapshot.view.inherited.clone(),
                        cached.snapshot.view.inherited_encoded.clone(),
                    )
                }),
                true,
            )?;
            CachedView {
                snapshot: Arc::new(ViewSnapshot::new(
                    Arc::new(built.view),
                    Arc::new(ViewValidation {
                        owner: built.owner.as_ref().map(|owner| owner.candidate.clone()),
                        prefixes: built.prefixes,
                        pin,
                    }),
                )),
                owner: built.owner,
                inherited_encoded: built.inherited_encoded,
                used: Instant::now(),
            }
        };
        Ok(PendingView {
            retired: Retired::default(),
            lease,
            key,
            cached,
            files,
        })
    }

    /// Clone a bounded cache entry under lock, then stat/resolve/recompose
    /// without blocking independent opens or list decorations.
    pub(crate) fn cached_current(
        shared: &Mutex<Self>,
        request: &ViewRequest,
        deps: &dyn Dependencies,
    ) -> Result<Option<Arc<ViewSnapshot>>, SessionError> {
        validate_request(request)?;
        let key = (request.uid.clone(), request.agent.clone());
        let (cached, eviction) = {
            let cache = lock_views(shared)?;
            (cache.views.get(&key).cloned(), cache.eviction)
        };
        let Some(cached) = cached else {
            return Ok(None);
        };
        let Some(snapshot) = cached.snapshot.recheck(request, deps)? else {
            return Ok(None);
        };
        let mut cache = lock_views(shared)?;
        if cache.eviction != eviction {
            return Ok(None);
        }
        let Some(current) = cache.views.get_mut(&key) else {
            return Ok(None);
        };
        if !Arc::ptr_eq(&current.snapshot, &cached.snapshot) {
            return Ok(None);
        }
        current.used = Instant::now();
        Ok(Some(snapshot))
    }

    /// Drop every view of this owner UID and the parsed files behind them.
    pub(crate) fn evict(&mut self, uid: &str) -> Retired {
        let mut retired = Retired::default();
        self.eviction = self.eviction.wrapping_add(1);
        let keys = self
            .views
            .iter()
            .filter(|(key, cached)| {
                key.0 == uid
                    || cached
                        .snapshot
                        .view
                        .dependencies
                        .iter()
                        .any(|dependency| dependency == uid)
            })
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        if !keys.is_empty() {
            self.bump();
        }
        for key in keys {
            retired
                .views
                .push(self.views.remove(&key).expect("selected view"));
        }
        self.flights.remove(uid);
        retired.records.push(self.records.evict(uid));
        if let Ok(mut prefixes) = self.prefixes.lock() {
            prefixes.evict(uid, &mut retired);
        }
        if let Some(file) = self.files.remove(uid) {
            retired.files.push(file);
        }
        self.prune(&mut retired);
        retired
    }

    /// The bounded set of immutable snapshots borrowed by list rendering.
    /// Decorations and row cloning run after releasing the cache lock.
    pub(crate) fn decorations(&self) -> BTreeMap<(String, String), Arc<ViewSnapshot>> {
        self.views
            .iter()
            .map(|(key, cached)| (key.clone(), cached.snapshot.clone()))
            .collect()
    }

    fn bytes(&self) -> usize {
        self.files
            .values()
            .map(|entry| entry.encoded)
            .chain(self.views.values().map(|cached| cached.inherited_encoded))
            .fold(0, usize::saturating_add)
    }

    /// Views whose files were evicted or replaced are stale; drop them, then
    /// keep the view count within its bound (files are bounded on insert).
    fn prune(&mut self, retired: &mut Retired) {
        while self.files.len() > view_limit() || self.bytes() > self.byte_limit() {
            let Some(oldest) = self
                .files
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            retired
                .files
                .push(self.files.remove(&oldest).expect("selected file"));
        }
        let before = self.views.len();
        let files = &self.files;
        let stale = self
            .views
            .iter()
            .filter(|(_, cached)| {
                let current = |parsed: &Arc<Parsed>| {
                    files
                        .get(&parsed.candidate.uid)
                        .is_some_and(|entry| Arc::ptr_eq(&entry.parsed, parsed))
                };
                !current(&cached.snapshot.view.parsed) || !cached.owner.as_ref().is_none_or(current)
            })
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        for key in stale {
            retired
                .views
                .push(self.views.remove(&key).expect("selected view"));
        }
        while self.views.len() > view_limit() {
            let oldest = self
                .views
                .iter()
                .min_by_key(|(_, cached)| cached.used)
                .map(|(key, _)| key.clone());
            let Some(oldest) = oldest else { break };
            retired
                .views
                .push(self.views.remove(&oldest).expect("selected view"));
        }
        if self.views.len() != before {
            self.bump();
        }
        if let Ok(mut prefixes) = self.prefixes.lock() {
            prefixes.reserve_views(self.bytes(), retired);
        }
    }
}

/// Cache payloads unlinked under lock and destroyed after unlock.
#[derive(Default)]
pub(crate) struct Retired {
    files: Vec<FileEntry>,
    views: Vec<CachedView>,
    pub(super) prefixes: Vec<PrefixEntry>,
    records: Vec<records::RecordCache>,
    asts: Vec<records::RetiredRecords>,
}

fn lock_views(shared: &Mutex<Views>) -> Result<MutexGuard<'_, Views>, SessionError> {
    shared
        .lock()
        .map_err(|_| SessionError::new(500, "会话视图锁不可用"))
}

#[derive(Default)]
struct Flight {
    busy: Mutex<bool>,
    ready: Condvar,
}

struct OpenLease<'a> {
    shared: &'a Mutex<Views>,
    uid: String,
    flight: Arc<Flight>,
}

impl<'a> OpenLease<'a> {
    fn acquire(shared: &'a Mutex<Views>, uid: &str) -> Result<Self, SessionError> {
        let flight = {
            let mut cache = lock_views(shared)?;
            match cache.flights.get(uid).and_then(Weak::upgrade) {
                Some(flight) => flight,
                None => {
                    let flight = Arc::new(Flight::default());
                    cache
                        .flights
                        .insert(uid.to_owned(), Arc::downgrade(&flight));
                    flight
                }
            }
        };
        let mut busy = flight
            .busy
            .lock()
            .map_err(|_| SessionError::new(500, "会话构建锁不可用"))?;
        while *busy {
            busy = flight
                .ready
                .wait(busy)
                .map_err(|_| SessionError::new(500, "会话构建锁不可用"))?;
        }
        *busy = true;
        drop(busy);
        Ok(Self {
            shared,
            uid: uid.to_owned(),
            flight,
        })
    }
}

impl Drop for OpenLease<'_> {
    fn drop(&mut self) {
        if let Ok(mut busy) = self.flight.busy.lock() {
            *busy = false;
            self.flight.ready.notify_all();
        }
        if let Ok(mut cache) = self.shared.lock()
            && Arc::strong_count(&self.flight) == 1
            && cache
                .flights
                .get(&self.uid)
                .is_some_and(|flight| Weak::ptr_eq(flight, &Arc::downgrade(&self.flight)))
        {
            cache.flights.remove(&self.uid);
        }
    }
}

/// A result awaiting the facade's current-index/pin check. Uncommitted work
/// owns its ASTs and parsed files; eviction or a failed build drops it all.
pub(crate) struct PendingView<'a> {
    retired: Retired,
    lease: OpenLease<'a>,
    key: (String, String),
    cached: CachedView,
    files: CachedFiles<'a>,
}

impl PendingView<'_> {
    pub(in crate::sessions) fn snapshot(&self) -> &ViewSnapshot {
        &self.cached.snapshot
    }

    pub(crate) fn refresh(
        &mut self,
        request: &ViewRequest,
        deps: &dyn Dependencies,
    ) -> Result<(), SessionError> {
        self.cached.snapshot = self
            .cached
            .snapshot
            .recheck(request, deps)?
            .ok_or_else(|| SessionError::new(503, SessionError::CHANGED_DURING_READ))?;
        Ok(())
    }

    /// Called only while the facade holds its short publication guard. No
    /// filesystem or provider work is performed here; displaced ASTs leave
    /// with PendingView and are freed after the shared locks are released.
    pub(crate) fn publish(&mut self, cache: &mut Views) -> Result<Arc<ViewSnapshot>, SessionError> {
        if !cache
            .flights
            .get(&self.key.0)
            .is_some_and(|flight| Weak::ptr_eq(flight, &Arc::downgrade(&self.lease.flight)))
        {
            return Err(SessionError::new(503, "会话视图已失效，请重试"));
        }
        if cache.eviction != self.files.eviction {
            // The facade just validated this snapshot against the latest
            // published owner, pin and dependency graph. An unrelated deletion
            // must not make that valid read fail. Return it without retaining
            // any overlapping work, so an evicted entry cannot come back.
            return Ok(self.cached.snapshot.clone());
        }
        let now = Instant::now();
        for (id, mut entry) in std::mem::take(&mut self.files.files) {
            entry.used = now;
            if let Some(old) = cache.files.insert(id, entry) {
                self.retired.files.push(old);
            }
        }
        // AST cache admission remains globally bounded, not per owner.
        for records in std::mem::take(&mut self.files.records) {
            self.retired.asts.push(cache.records.absorb(records));
        }
        let snapshot = self.cached.snapshot.clone();
        for id in &snapshot.view.dependencies {
            if let Some(entry) = cache.files.get_mut(id) {
                entry.used = now;
            }
        }
        let changed = cache
            .views
            .get(&self.key)
            .is_none_or(|old| !Arc::ptr_eq(&old.snapshot, &snapshot));
        self.cached.used = now;
        if let Some(old) = cache.views.insert(self.key.clone(), self.cached.clone()) {
            self.retired.views.push(old);
        }
        if changed {
            cache.bump();
        }
        cache.prune(&mut self.retired);
        Ok(snapshot)
    }
}

#[derive(Clone, Copy)]
enum Trim {
    None,
    Soon,
    Now,
}

struct CachedFiles<'a> {
    shared: &'a Mutex<Views>,
    eviction: u64,
    files: BTreeMap<String, FileEntry>,
    records: Vec<records::RecordCache>,
    trim: Trim,
}

impl Drop for CachedFiles<'_> {
    fn drop(&mut self) {
        self.records.clear();
        self.files.clear();
        match self.trim {
            Trim::None => {}
            Trim::Soon => crate::sessions::memory::release_soon(),
            Trim::Now => crate::sessions::memory::release(),
        }
    }
}

impl FileSource for CachedFiles<'_> {
    fn file(
        &mut self,
        candidate: Candidate,
        pin: Pin<'_>,
    ) -> Result<(Arc<Parsed>, usize), SessionError> {
        let id = candidate.uid.clone();
        let matches = |entry: &FileEntry| {
            entry.parsed.candidate == candidate
                && match pin {
                    Pin::Exact(pin) => entry.parsed.pin.as_ref() == pin,
                    Pin::Any => true,
                }
        };
        if let Some(entry) = self.files.get(&id).filter(|entry| matches(entry)) {
            return Ok((entry.parsed.clone(), entry.encoded));
        }
        let (previous, mut records) = {
            let mut cache = lock_views(self.shared)?;
            let previous = cache.files.get(&id).cloned();
            if let Some(entry) = previous.as_ref().filter(|entry| matches(entry)) {
                self.files.insert(id, entry.clone());
                return Ok((entry.parsed.clone(), entry.encoded));
            }
            (previous, cache.records.checkout(&id))
        };
        let pin = match pin {
            Pin::Exact(pin) => pin,
            Pin::Any => None,
        };
        let previous_parsed = previous.as_ref().map(|entry| entry.parsed.as_ref());
        self.trim = match (previous_parsed, self.trim) {
            (Some(_), Trim::None) => Trim::Soon,
            (Some(_), current) => current,
            (None, _) => Trim::Now,
        };
        let parsed = Arc::new(parse_candidate(
            candidate,
            previous_parsed,
            &mut records,
            pin.cloned(),
        )?);
        let small_append = previous_parsed.is_some_and(|old| {
            old.committed > 0
                && parsed.raw_index.probe_digest() == Some(old.raw_index.committed_digest())
                && parsed.committed.saturating_sub(old.committed) <= 256 * 1024
        });
        if !small_append {
            self.trim = Trim::Now;
        }
        let encoded = parsed.encoded_bytes();
        self.records.push(records);
        self.files.insert(
            id,
            FileEntry {
                parsed: parsed.clone(),
                encoded,
                used: Instant::now(),
            },
        );
        Ok((parsed, encoded))
    }

    fn retains(&self) -> bool {
        true
    }
}

/// Cold, unretained parses for one transient build (search misses).
struct ColdFiles {
    records: records::RecordCache,
}

impl FileSource for ColdFiles {
    fn file(
        &mut self,
        candidate: Candidate,
        pin: Pin<'_>,
    ) -> Result<(Arc<Parsed>, usize), SessionError> {
        let pin = match pin {
            Pin::Exact(pin) => pin,
            Pin::Any => None,
        };
        let parsed = Arc::new(parse_candidate_retaining(
            candidate,
            None,
            &mut self.records,
            pin.cloned(),
            false,
        )?);
        // Nothing will extend this parse: free the decoded records now, not
        // when the whole transient open ends (search cold paths run several
        // of these at once; the AST is the bulk of a projection's memory).
        self.records = records::RecordCache::with_budget(0, 0);
        let encoded = parsed.encoded_bytes();
        Ok((parsed, encoded))
    }

    fn retains(&self) -> bool {
        false
    }
}

/// Extract one session's search body without constructing detail bytes or
/// checkpoints. The ASTs it decoded are dropped with this call; inherited prefixes go
/// through the shared prefix cache (when given), so forks of one parent do
/// not stream that parent once per search miss.
pub(crate) fn search_text(
    request: &ViewRequest,
    deps: &dyn Dependencies,
    prefixes: Option<&Mutex<PrefixCache>>,
) -> Result<String, SessionError> {
    validate_request(request)?;
    let owner = restamp(&request.owner)?;
    let selected = request.selected.as_ref().map(restamp).transpose()?;
    let leaf = selected.clone().unwrap_or_else(|| owner.clone());
    let pin = leaf_pin(request, &leaf);
    let mut files = ColdFiles {
        records: records::RecordCache::with_budget(0, 0),
    };
    let built = build(
        request, deps, &mut files, prefixes, owner, selected, pin, None, None, false,
    )?;
    Ok(crate::search::body_texts(built.view.texts()))
}
