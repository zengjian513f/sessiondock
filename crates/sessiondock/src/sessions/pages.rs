//! Finite history pages. Grants hold checkpoints, never retained native views.
use super::{Event, MessageQuery, Selected, SessionError, ViewSnapshot, media_projection};
use crate::{files::FileService, media::MediaStore};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::Write,
    sync::Mutex,
    time::{Duration, Instant},
};

const MAX_GRANTS: usize = 1024;
const GRANT_TTL: Duration = Duration::from_secs(10 * 60);
/// Events per page unless `PageStore::with_page_events` says otherwise
/// (`SESSIONDOCK_HISTORY_PAGE_EVENTS`, default 2000). The
/// 8 MiB JSON / 128-image / 24 MiB image targets below group a page. A
/// larger individual event gets its own page so history always advances.
pub const DEFAULT_PAGE_EVENTS: usize = 2000;
#[derive(Default)]
pub(crate) struct HistoryPageOptions {
    pub tool_tails: bool,
    pub backward: bool,
    pub limit: Option<usize>,
}
const MAX_IMAGES: usize = 128;
const MAX_IMAGE_BYTES: usize = 24 * 1024 * 1024;
const MAX_JSON_BYTES: usize = 8 * 1024 * 1024;
// Keep more of a recent tool-heavy turn visible while bounding the opening work.
// Explicit history pages retain their larger grouping targets.
const WINDOW_HEAD_EVENTS: usize = 5;
const WINDOW_TAIL_EVENTS: usize = 200;
const WINDOW_JSON_BYTES: usize = 2 * 1024 * 1024;
/// Typed images shown inline per message; the rest continue through media pages.
pub(super) const DISPLAY_LIMIT: usize = media_projection::DISPLAY_LIMIT;

#[derive(Clone)]
pub(crate) struct PageGrant {
    uid: String,
    agent: String,
    checkpoint: MessageQuery,
    rename: Option<(usize, String)>,
    next: usize,
    stop: usize,
    total: usize,
    issued: Instant,
}
/// Read-only recovery descriptor. This is a checkpoint, not terminal or file
/// authority; the selected view must validate it before returning any events.
#[derive(Deserialize, Serialize)]
struct PageResume {
    uid: String,
    agent: String,
    start: u64,
    head: String,
    anchor: String,
    stop: usize,
    total: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rename: Option<(usize, String)>,
}
/// Continuation of one message's typed images. Binds the exact event by its
/// non-status index, checkpoint and content identity; holds no payloads.
#[derive(Clone)]
pub(crate) struct MediaGrant {
    pub(super) uid: String,
    pub(super) agent: String,
    pub(super) checkpoint: MessageQuery,
    pub(super) rename: Option<(usize, String)>,
    pub(super) index: usize,
    pub(super) identity: String,
    pub(super) offset: usize,
    pub(super) total: usize,
    pub(super) issued: Instant,
    /// Continuation token already handed out for this page, so repeated reads
    /// (retries, replays) return one stable `next` instead of minting grants.
    pub(super) next: Option<String>,
}
#[derive(Clone)]
enum Grant {
    Page(PageGrant),
    Media(MediaGrant),
}
impl Grant {
    fn issued(&self) -> Instant {
        match self {
            Self::Page(grant) => grant.issued,
            Self::Media(grant) => grant.issued,
        }
    }
    fn issued_mut(&mut self) -> &mut Instant {
        match self {
            Self::Page(grant) => &mut grant.issued,
            Self::Media(grant) => &mut grant.issued,
        }
    }
    fn scope(&self) -> (&str, &str) {
        match self {
            Self::Page(grant) => (&grant.uid, &grant.agent),
            Self::Media(grant) => (&grant.uid, &grant.agent),
        }
    }
}
struct Kind {
    malformed: &'static str,
    missing: &'static str,
    foreign: &'static str,
    expired: &'static str,
}
const PAGE_KIND: Kind = Kind {
    malformed: "历史页游标格式无效",
    missing: "历史页不存在或已淘汰，请重新载入会话",
    foreign: "历史页不属于所选会话或子代理",
    expired: "历史页已过期，请重新载入会话",
};
const MEDIA_KIND: Kind = Kind {
    malformed: "图片分页游标格式无效",
    missing: "图片分页不存在或已淘汰，请重新载入会话",
    foreign: "图片分页不属于所选会话或子代理",
    expired: "图片分页已过期，请重新载入会话",
};
pub struct PageStore {
    grants: Mutex<BTreeMap<String, Grant>>,
    page_events: usize,
}
impl Default for PageStore {
    fn default() -> Self {
        Self::with_page_events(DEFAULT_PAGE_EVENTS)
    }
}
impl PageStore {
    /// A store whose history pages select at most `page_events` events
    /// (clamped to 1..=10000), using soft byte and image targets.
    pub fn with_page_events(page_events: usize) -> Self {
        Self {
            grants: Mutex::new(BTreeMap::new()),
            page_events: page_events.clamp(1, 10_000),
        }
    }
    /// The configured event cap of one history page.
    pub fn page_events(&self) -> usize {
        self.page_events
    }
    fn issue(&self, mut grant: Grant) -> Result<String, SessionError> {
        let mut grants = self
            .grants
            .lock()
            .map_err(|_| SessionError::new(503, "历史分页暂不可用"))?;
        let now = Instant::now();
        grants.retain(|_, grant| now.duration_since(grant.issued()) < GRANT_TTL);
        while grants.len() >= MAX_GRANTS {
            let key = grants
                .iter()
                .min_by_key(|(_, grant)| grant.issued())
                .map(|(key, _)| key.clone())
                .expect("full cache");
            grants.remove(&key);
        }
        *grant.issued_mut() = now;
        for _ in 0..8 {
            let mut bytes = [0; 16];
            getrandom::fill(&mut bytes).map_err(|_| SessionError::new(503, "历史分页暂不可用"))?;
            let token = bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            if !grants.contains_key(&token) {
                grants.insert(token.clone(), grant);
                return Ok(token);
            }
        }
        Err(SessionError::new(503, "历史分页暂不可用"))
    }
    fn issue_page(&self, grant: PageGrant) -> Result<String, SessionError> {
        self.issue(Grant::Page(grant))
    }
    pub(super) fn issue_media(&self, grant: MediaGrant) -> Result<String, SessionError> {
        self.issue(Grant::Media(grant))
    }
    /// Remember `next` as the continuation of media grant `token`. Not a
    /// refresh: the TTL and content of `token` stay exactly as issued.
    fn link_media(&self, token: &str, next: &str) -> Result<(), SessionError> {
        let mut grants = self
            .grants
            .lock()
            .map_err(|_| SessionError::new(503, "历史分页暂不可用"))?;
        if let Some(Grant::Media(grant)) = grants.get_mut(token) {
            grant.next = Some(next.to_owned());
        }
        Ok(())
    }
    fn find(
        &self,
        token: &str,
        uid: &str,
        agent: &str,
        kind: &Kind,
    ) -> Result<Grant, SessionError> {
        if token.len() != 32
            || !token
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(SessionError::new(400, kind.malformed));
        }
        let mut grants = self
            .grants
            .lock()
            .map_err(|_| SessionError::new(503, "历史分页暂不可用"))?;
        let grant = grants
            .get(token)
            .ok_or_else(|| SessionError::new(404, kind.missing))?;
        if grant.scope() != (uid, agent) {
            return Err(SessionError::new(403, kind.foreign));
        }
        if grant.issued().elapsed() >= GRANT_TTL {
            grants.remove(token);
            return Err(SessionError::new(410, kind.expired));
        }
        Ok(grant.clone())
    }
    pub(crate) fn lookup(
        &self,
        token: &str,
        uid: &str,
        agent: &str,
    ) -> Result<PageGrant, SessionError> {
        match self.find(token, uid, agent, &PAGE_KIND)? {
            Grant::Page(grant) => Ok(grant),
            Grant::Media(_) => Err(SessionError::new(404, PAGE_KIND.missing)),
        }
    }
    pub(crate) fn lookup_media(
        &self,
        token: &str,
        uid: &str,
        agent: &str,
    ) -> Result<MediaGrant, SessionError> {
        match self.find(token, uid, agent, &MEDIA_KIND)? {
            Grant::Media(grant) => Ok(grant),
            Grant::Page(_) => Err(SessionError::new(404, MEDIA_KIND.missing)),
        }
    }
    pub(crate) fn lookup_or_resume(
        &self,
        token: &str,
        uid: &str,
        agent: &str,
        resume: Option<&str>,
        next: Option<usize>,
    ) -> Result<PageGrant, SessionError> {
        match self.lookup(token, uid, agent) {
            Err(error) if matches!(error.status, 404 | 410) && resume.is_some() => {
                let resume: PageResume = serde_json::from_str(resume.unwrap())
                    .map_err(|_| SessionError::new(400, "历史分页恢复检查点无效"))?;
                if resume.uid != uid || resume.agent != agent {
                    return Err(SessionError::new(403, PAGE_KIND.foreign));
                }
                Ok(PageGrant {
                    uid: resume.uid,
                    agent: resume.agent,
                    checkpoint: MessageQuery {
                        start: resume.start,
                        head: resume.head,
                        anchor: resume.anchor,
                        ..Default::default()
                    },
                    rename: resume.rename,
                    next: next.ok_or_else(|| SessionError::new(400, "历史分页恢复范围缺失"))?,
                    stop: resume.stop,
                    total: resume.total,
                    issued: Instant::now(),
                })
            }
            result => result,
        }
    }
}

struct Budget {
    events: usize,
    images: usize,
    image_bytes: usize,
    json_bytes: usize,
    json_target: usize,
}
impl Default for Budget {
    fn default() -> Self {
        Self {
            events: 0,
            images: 0,
            image_bytes: 0,
            json_bytes: 64 * 1024,
            json_target: MAX_JSON_BYTES,
        }
    }
}
impl Budget {
    /// Admit `event` (at non-status `position` of `snapshot`) into the page.
    /// The serialized length and discovered references come from the view's
    /// encoder when it has them; only the rename event is measured here.
    fn take_at(
        &mut self,
        snapshot: &ViewSnapshot,
        position: usize,
        event: &Event,
        limit: usize,
    ) -> Result<bool, SessionError> {
        match snapshot.view.entry(position, event) {
            Some(entry) => self.admit(event, entry.message_len, entry.discovered, limit),
            None => self.take(event, limit),
        }
    }
    /// `take_at` measuring the event itself.
    fn take(&mut self, event: &Event, limit: usize) -> Result<bool, SessionError> {
        if self.events >= limit {
            return Ok(false);
        }
        let mut counter = Counter(0);
        serde_json::to_writer(&mut counter, &event.message)
            .map_err(|_| SessionError::new(500, "历史消息序列化失败"))?;
        let discovered = crate::media::discover(&event.message).len();
        self.admit(event, counter.0, discovered, limit)
    }
    fn admit(
        &mut self,
        event: &Event,
        json_len: usize,
        discovered: usize,
        limit: usize,
    ) -> Result<bool, SessionError> {
        if self.events >= limit {
            return Ok(false);
        }
        // Only the inline-displayed prefix is charged; the remainder is paged
        // separately through media grants and never enters this response.
        let displayed = event.media.len().min(DISPLAY_LIMIT);
        let image_bytes = event.media[..displayed]
            .iter()
            .filter(|image| image.file_ref().is_none())
            .map(|image| {
                if image.native_span().is_some() {
                    image.resident_len()
                } else {
                    image.encoded_len() / 4 * 3
                }
            })
            .sum::<usize>();
        let json_bytes = json_len
            .saturating_add((displayed + discovered) * 8192)
            .saturating_add(32);
        if self.events > 0
            && (self.images.saturating_add(displayed) > MAX_IMAGES
                || self.image_bytes.saturating_add(image_bytes) > MAX_IMAGE_BYTES
                || self.json_bytes.saturating_add(json_bytes) > self.json_target)
        {
            return Ok(false);
        }
        self.events += 1;
        self.images += displayed;
        self.image_bytes = self.image_bytes.saturating_add(image_bytes);
        self.json_bytes = self.json_bytes.saturating_add(json_bytes);
        Ok(true)
    }
}
struct Counter(usize);
impl Write for Counter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len());
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(super) fn window(
    snapshot: &ViewSnapshot,
    pages: &PageStore,
) -> Result<(usize, usize, Value), SessionError> {
    let view = &snapshot.view;
    let total = view.message_count();
    let mut budget = Budget {
        json_target: WINDOW_JSON_BYTES,
        ..Budget::default()
    };
    // Silent protocol events (Claude queue operations) must not displace
    // conversation bubbles. Keep them in the contiguous wire range for CLI
    // echo reconciliation, but count only visible events toward the window.
    // Byte/media budgets still bound the response, including silent events.
    let mut stop = total;
    let mut tail_visible = 0;
    while stop > 0
        && tail_visible < WINDOW_TAIL_EVENTS
        && budget.take_at(
            snapshot,
            stop - 1,
            view.selected_at(stop - 1).event,
            usize::MAX,
        )?
    {
        stop -= 1;
        tail_visible += usize::from(view.selected_at(stop).event.message["silent"] != true);
    }
    // The event target can land inside a long tool-heavy turn, leaving its
    // user input in the gap and only a folded process/reply on the page.
    // Complete that boundary turn when the existing byte/media budget allows.
    // Do not cross into an older turn or infer a turn for untagged records.
    if tail_visible == WINDOW_TAIL_EVENTS
        && let Some(turn) = view.selected_at(stop).event.message["turn_id"]
            .as_str()
            .filter(|turn| !turn.is_empty())
    {
        while stop > 0
            && view.selected_at(stop - 1).event.message["turn_id"] == turn
            && budget.take_at(
                snapshot,
                stop - 1,
                view.selected_at(stop - 1).event,
                usize::MAX,
            )?
        {
            stop -= 1;
        }
    }
    // Droid can emit several visible context blocks before the first prompt.
    // Include that prompt in the contiguous head when it fits the same budget.
    let opening_prompt = if snapshot.view.meta["source"] == "droid" {
        view.first_user().filter(|&position| position < stop)
    } else {
        None
    };
    let mut start = 0;
    let mut head_visible = 0;
    while start < stop
        && (head_visible < WINDOW_HEAD_EVENTS || opening_prompt.is_some_and(|index| start <= index))
        && budget.take_at(snapshot, start, view.selected_at(start).event, usize::MAX)?
    {
        head_visible += usize::from(view.selected_at(start).event.message["silent"] != true);
        start += 1;
    }
    if start == stop {
        return Ok((total, total, Value::Null));
    }
    let checkpoint = snapshot.checkpoint();
    let rename = snapshot.checkpoint_rename_state(&checkpoint);
    let grant = PageGrant {
        uid: snapshot.view.meta["uid"].as_str().unwrap_or("").into(),
        agent: snapshot.view.meta["agent_id"].as_str().unwrap_or("").into(),
        checkpoint,
        rename: rename.clone(),
        next: start,
        stop,
        total,
        issued: Instant::now(),
    };
    let resume = PageResume {
        uid: grant.uid.clone(),
        agent: grant.agent.clone(),
        start: grant.checkpoint.start,
        head: grant.checkpoint.head.clone(),
        anchor: grant.checkpoint.anchor.clone(),
        stop,
        total,
        rename,
    };
    let token = pages.issue_page(grant)?;
    Ok((
        start,
        stop,
        json!({"head":start,"tail":total-stop,"omitted":stop-start,"cursor":token,"resume":resume,"batch":WINDOW_TAIL_EVENTS}),
    ))
}

/// Content identity of one projected message, independent of media fields
/// (which are never part of `Event::message`) and of random descriptor tokens.
pub(super) fn event_identity(event: &Event) -> String {
    super::hash(&serde_json::to_vec(&event.message).expect("JSON values serialize"))
}

/// Continuation marker for a message whose typed images exceed the inline
/// limit. A grant is issued only when a page store is available; other callers
/// still report the remainder so no consumer mistakes 16 for the total.
pub(super) fn media_more(
    snapshot: &ViewSnapshot,
    selected: &Selected<'_>,
    pages: Option<&PageStore>,
) -> Result<Option<Value>, SessionError> {
    let total = selected.event.media.len();
    if total <= DISPLAY_LIMIT {
        return Ok(None);
    }
    let cursor = match pages {
        Some(pages) => {
            let checkpoint = snapshot.checkpoint();
            let rename = snapshot.checkpoint_rename_state(&checkpoint);
            Value::String(pages.issue_media(MediaGrant {
                uid: snapshot.view.meta["uid"].as_str().unwrap_or("").into(),
                agent: snapshot.view.meta["agent_id"].as_str().unwrap_or("").into(),
                checkpoint,
                rename,
                index: selected.index,
                identity: event_identity(selected.event),
                offset: DISPLAY_LIMIT,
                total,
                issued: Instant::now(),
                next: None,
            })?)
        }
        None => Value::Null,
    };
    Ok(Some(json!({
        "remaining": total - DISPLAY_LIMIT, "total": total, "cursor": cursor,
    })))
}

impl ViewSnapshot {
    /// The live checkpoint of this validated view, as grants record it.
    fn checkpoint(&self) -> MessageQuery {
        MessageQuery {
            start: self.view.parsed.committed as u64,
            head: self.head.clone(),
            anchor: self.anchor.clone(),
            ..Default::default()
        }
    }
    fn checkpoint_rename_state(&self, checkpoint: &MessageQuery) -> Option<(usize, String)> {
        let at = self.view.rename_at?;
        let rename = self.view.rename.as_ref()?;
        let encoded = &self.view.parsed.encoded;
        let leaf = if checkpoint.start == self.view.parsed.committed as u64 {
            encoded.message_count()
        } else {
            encoded.message_count_through(checkpoint.start)
        };
        let base = self.view.inherited_encoded.message_count() + leaf;
        Some((
            at.min(base),
            format!(
                "{}\0{}",
                rename.message["event_id"].as_str().unwrap_or(""),
                rename.message["text"].as_str().unwrap_or(""),
            ),
        ))
    }
    fn validate_grant_scope(
        &self,
        uid: &str,
        agent: &str,
        checkpoint: &MessageQuery,
        rename: &Option<(usize, String)>,
    ) -> Result<(), SessionError> {
        if self.view.meta["uid"].as_str() != Some(uid)
            || self.view.meta["agent_id"].as_str().unwrap_or("") != agent
            || !self.valid_checkpoint(checkpoint)
            || self.checkpoint_rename_state(checkpoint) != *rename
        {
            return Err(SessionError::new(
                409,
                "历史页对应的时间线已变化，请重新载入会话",
            ));
        }
        Ok(())
    }
    /// The authorized leaf prefix, with all inherited messages and the
    /// optional synthetic rename (both have physical end zero).
    fn checkpoint_message_count(&self, checkpoint: &MessageQuery) -> usize {
        let view = &self.view;
        let encoded = &view.parsed.encoded;
        let leaf = if checkpoint.start == view.parsed.committed as u64 {
            encoded.message_count()
        } else {
            encoded.message_count_through(checkpoint.start)
        };
        view.inherited_encoded.message_count() + leaf + usize::from(view.rename_at.is_some())
    }

    fn checkpoint_message(&self, index: usize, total: usize) -> Option<Selected<'_>> {
        if index >= total {
            return None;
        }
        // If the rename follows appended messages, filtering those messages
        // puts it last in the checkpoint. Use its current position when
        // looking up the event and its encoded bytes.
        let position = if index + 1 == total {
            self.view.rename_at.map_or(index, |at| index.max(at))
        } else {
            index
        };
        self.view.message_at(position).map(|event| Selected {
            index: position,
            event,
        })
    }

    /// Start a chronological read spanning every event in this checkpoint.
    pub(crate) fn first_history_page_body(
        &self,
        media: &MediaStore,
        files: Option<&FileService>,
        pages: &PageStore,
        options: &HistoryPageOptions,
    ) -> Result<Vec<u8>, SessionError> {
        let checkpoint = self.checkpoint();
        let total = self.checkpoint_message_count(&checkpoint);
        if total == 0 {
            let page = json!({"cursor":null,"next":null,"start":0,"end":0,"stop":0,"remaining":0});
            let body = json!({
                "messages": [],
                "page": page,
                "presentation": {"version": 1, "spans": []},
            });
            return Ok(serde_json::to_vec(&body).expect("JSON values serialize"));
        }
        let rename = self.checkpoint_rename_state(&checkpoint);
        let grant = PageGrant {
            uid: self.view.meta["uid"].as_str().unwrap_or_default().into(),
            agent: self.view.meta["agent_id"]
                .as_str()
                .unwrap_or_default()
                .into(),
            checkpoint,
            rename,
            next: 0,
            stop: total,
            total,
            issued: Instant::now(),
        };
        let cursor = pages.issue_page(grant.clone())?;
        self.history_page_body(grant, &cursor, media, files, pages, options)
    }

    /// Splice the selected page from the view's retained serialization.
    pub(crate) fn history_page_body(
        &self,
        grant: PageGrant,
        token: &str,
        media: &MediaStore,
        files: Option<&FileService>,
        pages: &PageStore,
        options: &HistoryPageOptions,
    ) -> Result<Vec<u8>, SessionError> {
        self.validate_grant_scope(&grant.uid, &grant.agent, &grant.checkpoint, &grant.rename)?;
        let total = self.checkpoint_message_count(&grant.checkpoint);
        if total != grant.total || grant.next >= grant.stop || grant.stop > total {
            return Err(SessionError::new(409, "历史页范围已变化，请重新载入会话"));
        }
        let (selected, page) = self.page_selection(&grant, token, pages, options)?;
        let mut body = Vec::new();
        body.extend_from_slice(b"{\"messages\":");
        super::views::body::write_messages(
            self,
            &selected,
            media,
            files,
            pages,
            &mut body,
            options.tool_tails,
        )?;
        body.extend_from_slice(b",\"page\":");
        serde_json::to_writer(&mut body, &page)
            .map_err(|_| SessionError::new(500, "历史页响应序列化失败"))?;
        body.extend_from_slice(b",\"presentation\":");
        super::views::write_presentation_plan(&mut body, &selected, None)
            .map_err(|_| SessionError::new(500, "历史页展示计划序列化失败"))?;
        body.push(b'}');
        Ok(body)
    }

    /// The events of one page under the byte/image/event budget, plus its
    /// `page` descriptor (a continuation grant is issued when the gap remains).
    fn page_selection<'a>(
        &'a self,
        grant: &PageGrant,
        token: &str,
        pages: &PageStore,
        options: &HistoryPageOptions,
    ) -> Result<(Vec<Selected<'a>>, Value), SessionError> {
        let mut budget = Budget::default();
        let backward = options.backward;
        let limit = options.limit.unwrap_or(pages.page_events()).max(1);
        let (mut start, mut end) = if backward {
            (grant.stop, grant.stop)
        } else {
            (grant.next, grant.next)
        };
        let select = |index| {
            self.checkpoint_message(index, grant.total)
                .expect("validated checkpoint message index")
        };
        let mut selected = Vec::new();
        if backward {
            while start > grant.next {
                let item = select(start - 1);
                if !budget.take_at(self, item.index, item.event, limit)? {
                    break;
                }
                selected.push(item);
                start -= 1;
            }
            selected.reverse();
        } else {
            while end < grant.stop {
                let item = select(end);
                if !budget.take_at(self, item.index, item.event, limit)? {
                    break;
                }
                selected.push(item);
                end += 1;
            }
        }
        if end == start {
            return Err(SessionError::new(413, "此历史页无法在读取预算内推进"));
        }
        let remaining = grant.stop - grant.next - (end - start);
        let next = if remaining > 0 {
            let mut next = grant.clone();
            if backward {
                next.stop = start;
            } else {
                next.next = end;
            }
            Some(pages.issue_page(next)?)
        } else {
            None
        };
        let page = json!({"cursor":token,"next":next,"start":start,"end":end,"stop":grant.stop,"remaining":remaining});
        Ok((selected, page))
    }

    /// One further batch of a single message's typed images. Descriptors are
    /// registered exactly as the inline projection registers them; the live
    /// cursor and the message list are never touched.
    pub(crate) fn media_page_body(
        &self,
        grant: MediaGrant,
        token: &str,
        media: &MediaStore,
        files: Option<&FileService>,
        pages: &PageStore,
    ) -> Result<Vec<u8>, SessionError> {
        self.validate_grant_scope(&grant.uid, &grant.agent, &grant.checkpoint, &grant.rename)
            .map_err(|_| SessionError::new(409, "图片分页对应的时间线已变化，请重新载入会话"))?;
        let total = self.checkpoint_message_count(&grant.checkpoint);
        let Some(Selected { event, .. }) = self.checkpoint_message(grant.index, total) else {
            return Err(SessionError::new(
                409,
                "图片分页对应的消息已不在时间线中，请重新载入会话",
            ));
        };
        if event_identity(event) != grant.identity || event.media.len() != grant.total {
            return Err(SessionError::new(
                409,
                "图片分页对应的消息已变化，请重新载入会话",
            ));
        }
        if grant.offset < DISPLAY_LIMIT || grant.offset >= grant.total {
            return Err(SessionError::new(409, "图片分页范围已变化，请重新载入会话"));
        }
        let end = (grant.offset + DISPLAY_LIMIT).min(grant.total);
        let items = media_projection::project_range(self, event, grant.offset..end, media, files)?;
        if items.len() != end - grant.offset {
            return Err(SessionError::new(413, "此图片分页无法在读取预算内推进"));
        }
        let next = if end < grant.total {
            // Reuse the continuation issued by an earlier read of this page
            // while it is still present, valid and describes the same range.
            let linked = grant.next.as_deref().filter(|next| {
                pages
                    .lookup_media(next, &grant.uid, &grant.agent)
                    .is_ok_and(|linked| {
                        linked.offset == end
                            && linked.total == grant.total
                            && linked.index == grant.index
                            && linked.identity == grant.identity
                            && linked.checkpoint.start == grant.checkpoint.start
                            && linked.checkpoint.head == grant.checkpoint.head
                            && linked.checkpoint.anchor == grant.checkpoint.anchor
                            && linked.rename == grant.rename
                    })
            });
            match linked {
                Some(next) => Some(next.to_owned()),
                None => {
                    let mut next = grant.clone();
                    next.offset = end;
                    next.next = None;
                    let issued = pages.issue_media(next)?;
                    pages.link_media(token, &issued)?;
                    Some(issued)
                }
            }
        } else {
            None
        };
        let response = json!({"media":items,"page":{"cursor":token,"next":next,"start":grant.offset,"end":end,"total":grant.total,"remaining":grant.total-end}});
        serde_json::to_vec(&response).map_err(|_| SessionError::new(500, "图片分页响应序列化失败"))
    }
}
