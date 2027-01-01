//! Immutable parsed candidate and resolved logical view snapshot structures.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Value, json};

use super::super::{
    Candidate, MessageQuery, NativeScope, PageStore, SessionError, hash, native_input, providers,
    restamp,
};
use super::body::{self, MessageBody};
use super::cache::{Dependencies, ViewRequest, ViewValidation, recompose};
use super::encoded::{self, EncodedEvents};
use super::parse::{leaf_pin, validate_request};
use super::select::{anchor, select_batch, validate_message_query};
use crate::metadata::TimelinePin;

#[derive(Clone)]
pub(crate) struct Event {
    pub end: u64,
    pub message: Arc<Value>,
    // Private payloads are never part of serialized messages/search/logs.
    pub media: Vec<crate::media::NativeImage>,
}

/// A non-status event chosen for projection together with its absolute index
/// among the view's non-status events, so a media grant can re-find it later.
#[derive(Clone, Copy)]
pub(crate) struct Selected<'a> {
    pub index: usize,
    pub event: &'a Event,
}

/// One candidate file, fully streamed and projected. Immutable once built;
/// the AST it came from lives (bounded) in the shared `RecordCache` only to
/// speed up the next incremental extension.
pub(crate) struct Parsed {
    pub candidate: Candidate,
    pub raw_index: native_input::RawIndex,
    pub committed: usize,
    pub meta: Value,
    /// Errors apply only to native-scope consumers, not compatible history display.
    pub native_id: Result<String, SessionError>,
    pub events: Vec<Event>,
    /// The serialized form of `events` (docs/read-model.md "视图字节缓存"):
    /// exact message bytes for hot reads, the committed semantic digest and
    /// the LRU accounting, all from one serialization pass at parse time.
    pub encoded: EncodedEvents,
    pub unsupported: Option<String>,
    pub raw_error: Option<String>,
    /// The persisted Claude display pin these events were projected with
    /// (main sessions only). A different pin means a different logical view.
    pub pin: Option<TimelinePin>,
    /// Small forward-reducer state, charged to the view LRU. Native ASTs stay
    /// exclusively in RecordCache; eviction there prevents projection reuse.
    pub(super) append_projection: Option<providers::AppendProjection>,
}

impl Parsed {
    pub fn prefix_hash(&self, end: usize) -> String {
        self.raw_index
            .prefix_hash(end as u64)
            .expect("caller validated the physical JSONL checkpoint")
    }

    pub fn head(&self, end: usize) -> String {
        super::select::head(self.raw_index.head_bytes(), end)
    }

    /// `projection_digest(events, committed)`, computed while encoding.
    pub fn semantic_digest(&self) -> &str {
        self.encoded.digest()
    }

    /// Serialized message bytes plus resident media, the unit of the view
    /// budgets (the retained JSON bytes are the same figure, so a view is
    /// charged once for both its tree and its bytes; see docs/read-model.md).
    pub(super) fn encoded_bytes(&self) -> usize {
        accounted_bytes(&self.encoded, self.events.iter()).saturating_add(
            self.append_projection
                .as_ref()
                .map_or(0, providers::AppendProjection::retained_weight),
        )
    }
}

/// Serialized message bytes plus resident media of one encoded event list.
pub(super) fn accounted_bytes<'a>(
    encoded: &EncodedEvents,
    events: impl Iterator<Item = &'a Event>,
) -> usize {
    events
        .flat_map(|event| event.media.iter())
        .map(crate::media::NativeImage::resident_len)
        .fold(encoded.total_len(), usize::saturating_add)
}

/// Encode a projected event list, retaining its bytes for hot reads.
pub(super) fn encode_events(
    events: &[Event],
    retain: bool,
    previous: Option<encoded::Previous<'_>>,
) -> Result<EncodedEvents, SessionError> {
    EncodedEvents::build(events, retain, previous)
        .map_err(|_| SessionError::new(500, "消息序列化失败"))
}

/// The resolved logical view behind a [`ViewSnapshot`]: one parsed leaf plus
/// the fixed inherited prefix events (physical end zero) that precede it.
pub(crate) struct View {
    pub parsed: Arc<Parsed>,
    pub meta: Value,
    pub inherited: Arc<Vec<Event>>,
    /// The serialized form of `inherited`, shared with the previous build
    /// of this view when the chain was reused.
    pub inherited_encoded: Arc<EncodedEvents>,
    pub identity: String,
    pub native_scope: Result<NativeScope, SessionError>,
    /// Every candidate file this view was projected from, leaf first, then
    /// inherited parents. Native span reads authorize against these stamps.
    pub sources: Vec<Candidate>,
    /// Owner UIDs whose entries this view depends on (leaf, owner, parents).
    pub dependencies: Vec<String>,
    /// A Codex main session renamed through the
    /// name index shows the local `/rename <name>` as an inferred, uncounted
    /// `command` event at `renamed_at` (before the first later message).
    /// Derived from `meta` alone, so a rename recomposes without a reparse;
    /// its physical end is 0 — a full read carries it, an append never does.
    pub rename: Option<Event>,
    /// The non-status position the rename event occupies in `events()`.
    pub rename_at: Option<usize>,
}

/// Where a non-status position of a view's `events()` lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Slot {
    Inherited(usize),
    Leaf(usize),
    Rename,
}

/// The `View` fields every constructor derives the same way.
pub(crate) struct ViewParts {
    pub parsed: Arc<Parsed>,
    pub meta: Value,
    pub inherited: Arc<Vec<Event>>,
    pub inherited_encoded: Arc<EncodedEvents>,
    pub identity: String,
    pub native_scope: Result<NativeScope, SessionError>,
    pub sources: Vec<Candidate>,
    pub dependencies: Vec<String>,
}

impl View {
    /// Compose a view; the rename event and its position follow from `meta`.
    pub(crate) fn new(parts: ViewParts) -> Self {
        let rename = rename_event(&parts.meta);
        let rename_at = rename.as_ref().map(|rename| {
            let at = rename.message["ts"].as_str().unwrap_or("");
            let mut position = 0;
            for event in parts.inherited.iter().chain(parts.parsed.events.iter()) {
                if event.message["ts"].as_str().is_some_and(|ts| ts > at) {
                    break;
                }
                if event.message["role"] != "status" {
                    position += 1;
                }
            }
            position
        });
        Self {
            parsed: parts.parsed,
            meta: parts.meta,
            inherited: parts.inherited,
            inherited_encoded: parts.inherited_encoded,
            identity: parts.identity,
            native_scope: parts.native_scope,
            sources: parts.sources,
            dependencies: parts.dependencies,
            rename,
            rename_at,
        }
    }

    /// Non-status position → the event list it lives in and its index there.
    pub(crate) fn slot(&self, position: usize) -> Slot {
        let position = match self.rename_at {
            Some(at) if position == at => return Slot::Rename,
            Some(at) if position > at => position - 1,
            _ => position,
        };
        let inherited = self.inherited_encoded.message_count();
        if position < inherited {
            Slot::Inherited(position)
        } else {
            Slot::Leaf(position - inherited)
        }
    }

    pub(crate) fn message_count(&self) -> usize {
        self.inherited_encoded.message_count()
            + self.parsed.encoded.message_count()
            + usize::from(self.rename.is_some())
    }

    pub(super) fn position_with_rename(&self, position: usize) -> usize {
        position + usize::from(self.rename_at.is_some_and(|at| at <= position))
    }

    pub(crate) fn first_user(&self) -> Option<usize> {
        self.inherited_encoded
            .first_user()
            .or_else(|| {
                self.parsed
                    .encoded
                    .first_user()
                    .map(|position| self.inherited_encoded.message_count() + position)
            })
            .map(|position| self.position_with_rename(position))
    }

    pub(crate) fn selected_at(&self, index: usize) -> Selected<'_> {
        Selected {
            index,
            event: self.message_at(index).expect("encoded message position"),
        }
    }

    pub(crate) fn message_at(&self, position: usize) -> Option<&Event> {
        match self.slot(position) {
            Slot::Inherited(index) => self
                .inherited
                .get(self.inherited_encoded.event_index(index)?),
            Slot::Leaf(index) => self
                .parsed
                .events
                .get(self.parsed.encoded.event_index(index)?),
            Slot::Rename => self.rename.as_ref(),
        }
    }

    /// The encoder's entry for `event` at non-status `position`, proven by
    /// identity: the event list the position maps to must hold this very
    /// event there (`None` for the rename event, or should a caller's
    /// position ever disagree with the view's numbering — then the event is
    /// measured and serialized from itself, never from another's bytes).
    pub(crate) fn entry(&self, position: usize, event: &Event) -> Option<&encoded::Entry> {
        let (encoded, events, local): (&EncodedEvents, &[Event], usize) = match self.slot(position)
        {
            Slot::Inherited(index) => (&self.inherited_encoded, &self.inherited, index),
            Slot::Leaf(index) => (&self.parsed.encoded, &self.parsed.events, index),
            Slot::Rename => return None,
        };
        let held = events.get(encoded.event_index(local)?)?;
        std::ptr::eq(held, event).then(|| encoded.message_entry(local))?
    }

    pub fn events(&self) -> impl Iterator<Item = &Event> + '_ {
        WithRename {
            base: self
                .inherited
                .iter()
                .chain(self.parsed.events.iter())
                .peekable(),
            rename: self.rename.as_ref(),
        }
    }

    pub(super) fn texts(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.events().filter_map(|event| {
            let role = event.message["role"].as_str()?;
            if role == "status" || event.message["inferred"] == true {
                return None;
            }
            Some((role, event.message["text"].as_str().unwrap_or("")))
        })
    }
}

/// The `/rename` command event
/// of a renamed Codex main view (`event_id` `rename:<sid>:<renamed_at>`, the
/// id the frontend also uses to merge its own copy).
pub(crate) fn rename_event(meta: &Value) -> Option<Event> {
    if meta["source"] != "codex" || meta["agent_id"].as_str().is_some_and(|id| !id.is_empty()) {
        return None;
    }
    let at = meta["renamed_at"].as_str().filter(|at| !at.is_empty())?;
    let name = meta["renamed_to"]
        .as_str()
        .filter(|name| !name.is_empty())?;
    let sid = meta["sid"].as_str().unwrap_or("");
    Some(Event {
        end: 0,
        message: Arc::new(json!({
            "role": "command", "text": format!("/rename {name}"), "ts": at,
            "name": null, "args": null, "counted": false, "inferred": true,
            "event_id": format!("rename:{sid}:{at}"),
        })),
        media: Vec::new(),
    })
}

/// The view's events with the rename event (if any) spliced in before the
/// first event whose `ts` is later than the rename.
struct WithRename<'a, I: Iterator<Item = &'a Event>> {
    base: std::iter::Peekable<I>,
    rename: Option<&'a Event>,
}

impl<'a, I: Iterator<Item = &'a Event>> Iterator for WithRename<'a, I> {
    type Item = &'a Event;
    fn next(&mut self) -> Option<&'a Event> {
        if let Some(rename) = self.rename {
            let at = rename.message["ts"].as_str().unwrap_or("");
            let later = self
                .base
                .peek()
                .is_none_or(|next| next.message["ts"].as_str().is_some_and(|ts| ts > at));
            if later {
                self.rename = None;
                return Some(rename);
            }
        }
        self.base.next()
    }
}

pub(super) type NativeSpans = BTreeMap<(u64, u64), Vec<(usize, usize)>>;

/// Immutable logical view. It owns no open files, and producing a client batch
/// never re-enters the inventory or reparses native history. Heavy serialization
/// must still run on the bounded reader worker.
pub struct ViewSnapshot {
    pub(crate) view: Arc<View>,
    pub(crate) head: String,
    pub(crate) anchor: String,
    revision: String,
    media_revision: String,
    pub(super) validation: Arc<ViewValidation>,
    pub(super) file_references: Arc<OnceLock<crate::files::ReferenceIndex>>,
    pub(super) native_spans: Arc<OnceLock<NativeSpans>>,
}

fn view_media_revision(view: &View, head: &str, anchor: &str) -> String {
    let rename = view.rename.as_ref().map(|event| {
        (
            event.message["event_id"].as_str().unwrap_or(""),
            event.message["text"].as_str().unwrap_or(""),
            view.rename_at,
        )
    });
    crate::files::FileService::media_content_key(
        view.meta["uid"].as_str().unwrap_or(""),
        view.meta["agent_id"].as_str().filter(|id| !id.is_empty()),
        &view.identity,
        view.inherited_encoded.digest(),
        view.parsed.committed,
        head,
        view.parsed.semantic_digest(),
        anchor,
        rename,
    )
}

impl std::fmt::Debug for ViewSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the messages: identity and cursor only.
        f.debug_struct("ViewSnapshot")
            .field("uid", &self.view.meta["uid"])
            .field("agent_id", &self.view.meta["agent_id"])
            .field("end", &self.view.parsed.committed)
            .field("revision", &self.revision)
            .finish()
    }
}

impl ViewSnapshot {
    pub(super) fn new(view: Arc<View>, validation: Arc<ViewValidation>) -> Self {
        Self::with_caches(
            view,
            validation,
            Arc::new(OnceLock::new()),
            Arc::new(OnceLock::new()),
        )
    }

    pub(super) fn with_caches(
        view: Arc<View>,
        validation: Arc<ViewValidation>,
        file_references: Arc<OnceLock<crate::files::ReferenceIndex>>,
        native_spans: Arc<OnceLock<NativeSpans>>,
    ) -> Self {
        let head = view.parsed.head(view.parsed.committed);
        let anchor = anchor(&view, view.parsed.committed);
        let media_revision = view_media_revision(&view, &head, &anchor);
        let revision = hash(
            &serde_json::to_vec(&json!([
                view.meta,
                head,
                anchor,
                view.parsed.raw_index.length(),
                view.parsed
                    .candidate
                    .data_stamp()
                    .map(|stamp| stamp.modified.to_string()),
            ]))
            .expect("JSON snapshot identity"),
        );
        Self {
            view,
            head,
            anchor,
            revision,
            media_revision,
            validation,
            file_references,
            native_spans,
        }
    }

    /// Still describes exactly these files: leaf/owner stamps and pin
    /// unchanged, and every inherited parent still resolves (through the
    /// index) to the same file with the same stamp. A parent that became
    /// ambiguous or vanished surfaces its own error here, not a stale view.
    pub(super) fn is_current(
        &self,
        leaf: &Candidate,
        owner: Option<&Candidate>,
        pin: Option<&TimelinePin>,
        deps: &dyn Dependencies,
    ) -> Result<bool, SessionError> {
        if self.view.parsed.candidate != *leaf
            || self.validation.pin.as_ref() != pin
            || self.validation.owner.as_ref() != owner
        {
            return Ok(false);
        }
        for prefix in &self.validation.prefixes {
            let resolved = deps.thread_from(
                prefix.candidate.source,
                &prefix.thread,
                &prefix.child,
                &prefix.base,
            )?;
            if resolved.path != prefix.candidate.path
                || restamp(&prefix.candidate)? != prefix.candidate
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Recheck a publisher-held view with the same owner, pin and parent
    /// tests used by ordinary cache hits.
    pub(crate) fn recheck(
        self: &Arc<Self>,
        request: &ViewRequest,
        deps: &dyn Dependencies,
    ) -> Result<Option<Arc<Self>>, SessionError> {
        validate_request(request)?;
        let owner = restamp(&request.owner)?;
        let leaf = request
            .selected
            .as_ref()
            .map(restamp)
            .transpose()?
            .unwrap_or_else(|| owner.clone());
        if !self.is_current(
            &leaf,
            request.requires_owner_history().then_some(&owner),
            leaf_pin(request, &leaf).as_ref(),
            deps,
        )? {
            return Ok(None);
        }
        recompose(request, self).map(Some)
    }

    pub fn revision(&self) -> &str {
        &self.revision
    }

    /// Metadata from this exact validated native view, without serializing its
    /// potentially large message body. Callers must not infer a different scope.
    pub fn metadata(&self) -> &Value {
        &self.view.meta
    }

    /// Native identity proven by the records of this exact view.
    pub fn native_scope(&self) -> Result<NativeScope, SessionError> {
        self.view.native_scope.clone()
    }

    pub(crate) fn grok_background_tasks(&self) -> Result<Value, SessionError> {
        let scope = self.native_scope()?;
        let candidate = &self.view.parsed.candidate;
        if scope.source != "grok" || candidate.source != "grok" {
            return Ok(Value::Null);
        }
        let path = candidate.path.join("updates.jsonl");
        super::super::trusted_path(&candidate.root, &path)?;
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Value::Null),
            _ => return Err(SessionError::new(503, "原生后台任务记录暂时不可读取")),
        }
        let stamp = super::super::stamp(&path)?;
        use crate::grok_sdk::BackgroundLog;
        use std::{collections::VecDeque, io::Read};
        type Key = (std::path::PathBuf, String);
        type Entry = (Key, super::super::FileStamp, Arc<(BackgroundLog, Value)>);
        static CACHE: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());
        const CACHE_ENTRIES: usize = 16;
        let key = (path.clone(), scope.session_id);
        let cached = {
            let mut cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
            cache
                .iter()
                .position(|(entry, _, _)| entry == &key)
                .map(|index| {
                    let entry = cache.remove(index).expect("cached background tasks");
                    let cached = (entry.1.clone(), entry.2.clone());
                    cache.push_back(entry);
                    cached
                })
        };
        let read_error = || SessionError::new(503, "原生后台任务记录在读取期间变化");
        let mut log = BackgroundLog::default();
        if let Some((version, previous)) = cached {
            if version == stamp {
                native_input::CheckedNative::open_prefix(&candidate.root, &path, &stamp, 0)?
                    .finish()?;
                return Ok(previous.1.clone());
            }
            // Native writers can append and rewrite old frames in one update.
            // Reuse decoded state only after verifying every committed byte.
            if previous.0.committed <= stamp.size {
                let mut prefix = native_input::CheckedNative::open_prefix(
                    &candidate.root,
                    &path,
                    &stamp,
                    previous.0.committed,
                )?;
                let mut fingerprint = crate::fingerprint::Fingerprint::new();
                let mut chunk = [0; 32 * 1024];
                loop {
                    let n = prefix.read(&mut chunk).map_err(|_| read_error())?;
                    if n == 0 {
                        break;
                    }
                    fingerprint.update(&chunk[..n]);
                }
                prefix.finish()?;
                if fingerprint.finalize() == previous.0.fingerprint.finalize() {
                    log = previous.0.clone();
                }
            }
        }
        let mut input = native_input::CheckedNative::open_range(
            &candidate.root,
            &path,
            &stamp,
            log.committed,
            stamp.size,
        )?;
        log.append(std::io::BufReader::new(&mut input), &key.1)
            .map_err(|_| read_error())?;
        input.finish()?;
        let result = log.result();
        let mut cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
        cache.retain(|(entry, _, _)| entry != &key);
        if cache.len() == CACHE_ENTRIES {
            cache.pop_front();
        }
        cache.push_back((key, stamp, Arc::new((log, result.clone()))));
        Ok(result)
    }

    /// Same append selection as messages, without serializing message bodies or
    /// issuing media/file grants for conversations the browser has not opened.
    pub(crate) fn unread_summary(&self, query: &MessageQuery) -> Result<Value, SessionError> {
        validate_message_query(query)?;
        let selection = select_batch(self, query, None)?;
        let incoming = selection
            .selected
            .iter()
            .filter(|selected| {
                let message = &selected.event.message;
                message["counted"] != false
                    && matches!(
                        message["role"].as_str(),
                        Some(
                            "assistant"
                                | "assistant·subagent"
                                | "thinking"
                                | "tool"
                                | "tool_result"
                                | "question"
                        )
                    )
            })
            .count();
        Ok(json!({"reset": selection.reset, "start": selection.start,
            "end": self.view.parsed.committed, "version": {"head": self.head},
            "anchor": self.anchor, "incoming": incoming}))
    }

    /// The HTTP/SSE batch as bytes: the same document `messages_with_pages`
    /// produces, with every cacheable message spliced from the view's
    /// retained serialization instead of cloned and re-serialized
    /// (docs/read-model.md "视图字节缓存"). Run on the bounded reader.
    pub(crate) fn messages_body(
        &self,
        query: &MessageQuery,
        media: &crate::media::MediaStore,
        files: Option<&crate::files::FileService>,
        pages: &PageStore,
    ) -> Result<MessageBody, SessionError> {
        validate_message_query(query)?;
        let selection = select_batch(self, query, Some(pages))?;
        body::message_body(self, selection, media, files, pages, query.tools == "tail")
    }

    pub(crate) fn valid_checkpoint(&self, query: &MessageQuery) -> bool {
        let start = usize::try_from(query.start).unwrap_or(usize::MAX);
        let parsed = &self.view.parsed;
        start <= parsed.committed
            && parsed.raw_index.is_checkpoint(query.start)
            && if start == parsed.committed {
                query.head == self.head && query.anchor == self.anchor
            } else {
                query.head == parsed.head(start) && query.anchor == anchor(&self.view, start)
            }
    }

    pub(crate) fn media_scope<'a>(
        &'a self,
        files: &'a crate::files::FileService,
    ) -> Result<crate::files::ScopedFiles<'a>, crate::files::FileError> {
        let meta = &self.view.meta;
        let refs = self.view.events().flat_map(|event| {
            event
                .media
                .iter()
                .filter_map(crate::media::NativeImage::file_ref)
        });
        files.scoped_media_iter(
            meta["uid"].as_str().unwrap_or(""),
            meta["agent_id"].as_str().filter(|id| !id.is_empty()),
            meta["cwd"].as_str().unwrap_or(""),
            self.view.events().map(|event| &*event.message),
            refs,
            Some(&self.media_revision),
        )
    }

    pub(crate) fn file_references(&self) -> &crate::files::ReferenceIndex {
        self.file_references.get_or_init(|| {
            let messages = self
                .view
                .events()
                .filter(|event| event.message["role"] != "status")
                .map(|event| &*event.message);
            crate::files::ReferenceIndex::new(messages)
        })
    }

    pub(crate) fn input_history(&self) -> Value {
        let history: Vec<Value> = self
            .view
            .events()
            .filter_map(|event| {
                let message = &event.message;
                (matches!(message["role"].as_str(), Some("user" | "command"))
                    && message["counted"] != false
                    && !message["text"].as_str().unwrap_or("").trim().is_empty())
                .then(|| json!({"text": message["text"], "ts": message["ts"]}))
            })
            .collect();
        json!({"history": history, "end": self.view.parsed.committed,
            "version": self.version(), "anchor": self.anchor})
    }

    pub(super) fn version(&self) -> Value {
        let parsed = &self.view.parsed;
        json!({"size": parsed.raw_index.length(),
            "exists": parsed.candidate.data_stamp().is_some(),
            "mtime": parsed.candidate.data_stamp().map(|stamp| stamp.modified / 1_000_000),
            "head": self.head})
    }

    /// Searchable semantic body: `(role, text)` of every non-status event
    /// in timeline order, without media, cursors or private payloads. The
    /// inferred rename event is not searchable.
    pub fn texts(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.view.texts()
    }

    /// The candidate (with the stamp that produced this view) a native span
    /// belongs to: membership in the full current branch first, then the
    /// exact source file. Never an external root or a fresh replacement stamp.
    pub(crate) fn native_source(
        &self,
        span: &crate::media::NativeSpan,
    ) -> Result<&Candidate, SessionError> {
        // Use physical offsets only to find candidates. Equality of the
        // complete descriptor still proves current-branch membership.
        let events = &self.view.inherited;
        let leaf = &self.view.parsed.events;
        let spans = self.native_spans.get_or_init(|| {
            let mut spans = BTreeMap::<_, Vec<_>>::new();
            for (event_index, event) in events.iter().chain(leaf).enumerate() {
                for (image_index, image) in event.media.iter().enumerate() {
                    if let Some(span) = image.native_span() {
                        spans
                            .entry((span.start, span.end))
                            .or_default()
                            .push((event_index, image_index));
                    }
                }
            }
            spans
        });
        if !spans
            .get(&(span.start, span.end))
            .into_iter()
            .flatten()
            .any(|&(event, image)| {
                let event = if event < events.len() {
                    &events[event]
                } else {
                    &leaf[event - events.len()]
                };
                event.media[image].native_span() == Some(span)
            })
        {
            return Err(SessionError::new(
                409,
                "图片已不属于当前会话分支，请重新加载会话",
            ));
        }
        self.view
            .sources
            .iter()
            .find(|candidate| candidate.root == span.root && candidate.data == span.path)
            .ok_or_else(|| SessionError::new(403, "图片缺少当前原生来源授权"))
    }
}
