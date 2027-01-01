//! Byte rendering of message batches: the `/api/messages` document and the
//! history pages with `messages` spliced from the view's retained
//! serialization (docs/read-model.md "视图字节缓存"). The document is
//! byte-for-byte what `serde_json::to_vec` of the `Value` renderer produces:
//! every cacheable message is that message's exact `to_vec` output, and the
//! fields around the array are serialized by serde_json from the same
//! `json!` values.

use serde_json::{Value, json};

use super::{Selected, Selection, SessionError, Slot, ViewSnapshot, media_projection, pages};
use crate::{files::FileService, media::MediaStore, sessions::PageStore};

/// One `/api/messages` (or SSE) document, complete except for its closing
/// brace so the handler can append the per-request `prompt` field.
pub struct MessageBody {
    open: Vec<u8>,
    end: u64,
    head: String,
    anchor: String,
    /// Non-status positions of the messages in the document, for the
    /// Claude prompt check (`bridge::live`) that scans the batch's messages.
    positions: Vec<usize>,
}

impl MessageBody {
    /// The complete document, with `"prompt": <prompt>` and the per-session
    /// `"cli": <state>` (docs/cli-state.md) appended when given.
    pub fn finish_with(mut self, prompt: Option<&Value>, cli: Option<&Value>) -> Vec<u8> {
        if let Some(prompt) = prompt {
            self.open.extend_from_slice(b",\"prompt\":");
            serde_json::to_writer(&mut self.open, prompt).expect("serde_json::Value serializes");
        }
        if let Some(cli) = cli {
            self.open.extend_from_slice(b",\"cli\":");
            serde_json::to_writer(&mut self.open, cli).expect("serde_json::Value serializes");
        }
        self.open.push(b'}');
        self.open
    }
    /// Echo digests and record times of the batch's user/command messages
    /// and Claude enqueue entries, in order, for queued sends
    /// (`conversation::cli_state`).
    pub fn echoes(&self, snapshot: &ViewSnapshot) -> Vec<crate::conversation::cli_state::Echo> {
        let mut found = Vec::new();
        for &wanted in &self.positions {
            let Some(event) = snapshot.view.message_at(wanted) else {
                break;
            };
            let message = &event.message;
            let enqueue = match message["role"].as_str() {
                Some("user" | "command") => false,
                Some("queue_operation") if message["operation"] == "enqueue" => true,
                _ => continue,
            };
            let text = message["text"].as_str().unwrap_or("");
            let ts = message["ts"]
                .as_str()
                .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
                .map(|at| at.timestamp_millis() as f64 / 1000.0);
            found.push(crate::conversation::cli_state::Echo {
                hash: crate::conversation::cli_state::echo_hash(text),
                text: text.to_owned(),
                ts,
                enqueue,
            });
        }
        found
    }
    /// The finished document's size without a `prompt` field.
    pub fn size(&self) -> usize {
        self.open.len() + 1
    }
    pub fn end(&self) -> u64 {
        self.end
    }
    pub fn head(&self) -> &str {
        &self.head
    }
    pub fn anchor(&self) -> &str {
        &self.anchor
    }
    /// Whether one of the batch's messages answers Claude tool call
    /// `tool_id` (an `answer`/`tool_result` with that `call_id`).
    pub fn answers(&self, snapshot: &ViewSnapshot, tool_id: &str) -> bool {
        if tool_id.is_empty() {
            return false;
        }
        for &wanted in &self.positions {
            let Some(event) = snapshot.view.message_at(wanted) else {
                return false;
            };
            let message = &event.message;
            if message["call_id"].as_str() == Some(tool_id)
                && matches!(message["role"].as_str(), Some("answer" | "tool_result"))
            {
                return true;
            }
        }
        false
    }
}

/// Render one selected batch (`select_batch`) as bytes.
pub(super) fn message_body(
    snapshot: &ViewSnapshot,
    selection: Selection<'_>,
    media: &MediaStore,
    files: Option<&FileService>,
    pages: &PageStore,
    tool_tails: bool,
) -> Result<MessageBody, SessionError> {
    let (head, split, tail) = super::batch_fields_without_presentation(snapshot, &selection);
    let view = &snapshot.view;
    let msg_bytes = if tool_tails {
        0
    } else {
        selection.selected.iter().fold(0usize, |acc, item| {
            let len = view
                .entry(item.index, item.event)
                .map_or(256, |entry| entry.message_len);
            acc.saturating_add(len).saturating_add(1)
        })
    };
    let mut open = Vec::with_capacity(
        msg_bytes
            .saturating_add(selection.selected.len().saturating_mul(16))
            .saturating_add(2048),
    );
    serde_json::to_writer(&mut open, &head).map_err(serialize_error)?;
    // `head` is a non-empty object: drop its brace, continue the object.
    debug_assert_eq!(open.last(), Some(&b'}'));
    open.pop();
    open.extend_from_slice(b",\"messages\":");
    write_messages(
        snapshot,
        &selection.selected,
        media,
        files,
        pages,
        &mut open,
        tool_tails,
    )?;
    open.extend_from_slice(b",\"presentation\":");
    super::write_presentation_plan(&mut open, &selection.selected, split)
        .map_err(serialize_error)?;
    for (key, value) in tail.as_object().expect("object above") {
        open.push(b',');
        serde_json::to_writer(&mut open, key).map_err(serialize_error)?;
        open.push(b':');
        serde_json::to_writer(&mut open, value).map_err(serialize_error)?;
    }
    let parsed = &snapshot.view.parsed;
    Ok(MessageBody {
        open,
        end: parsed.committed as u64,
        head: parsed.head(parsed.committed),
        anchor: snapshot.anchor.clone(),
        positions: selection
            .selected
            .iter()
            .map(|selected| selected.index)
            .collect(),
    })
}

fn serialize_error(_: serde_json::Error) -> SessionError {
    SessionError::new(500, "消息序列化失败")
}

/// Write `[m0,m1,…]` for `selected`. Runs of consecutive positions inside
/// one event list whose projection is a pure function of the event are
/// copied from the retained bytes in one piece; typed-media and discovered-
/// reference messages are projected per request exactly as the `Value`
/// renderer does (descriptor registration, `media_more` grants, file
/// tokens), and lists without retained bytes serialize straight from the
/// event, without a clone.
pub(crate) fn write_messages(
    snapshot: &ViewSnapshot,
    selected: &[Selected<'_>],
    media: &MediaStore,
    files: Option<&FileService>,
    pages: &PageStore,
    out: &mut Vec<u8>,
    tool_tails: bool,
) -> Result<(), SessionError> {
    let view = &snapshot.view;
    let tool_tails = tool_tails && snapshot.is_codex();
    // Per-request projection for the messages that need it, in one batch
    // (one descriptor registration, like the whole-batch projection).
    let mut msg_bytes = 0usize;
    let mut special = Vec::new();
    for (index, item) in selected.iter().enumerate() {
        match view.entry(item.index, item.event) {
            Some(entry) => {
                msg_bytes = msg_bytes
                    .saturating_add(entry.message_len)
                    .saturating_add(1);
                if entry.special {
                    special.push((index, item.event));
                }
            }
            None => {
                msg_bytes = msg_bytes.saturating_add(256);
                special.push((index, item.event));
            }
        }
    }
    if !tool_tails {
        out.reserve(msg_bytes.saturating_add(512));
    }
    let projected = if special.is_empty() {
        Vec::new()
    } else {
        let events: Vec<_> = special.iter().map(|(_, event)| *event).collect();
        media_projection::project(snapshot, &events, media, files)?
    };
    let mut projected = special
        .iter()
        .map(|(index, _)| *index)
        .zip(projected)
        .peekable();
    out.push(b'[');
    let mut run: Option<(Slot, Slot)> = None;
    let mut first = true;
    let flush = |run: &mut Option<(Slot, Slot)>, out: &mut Vec<u8>| {
        if let Some((from, to)) = run.take() {
            let bytes = match (from, to) {
                (Slot::Inherited(a), Slot::Inherited(b)) => {
                    view.inherited_encoded.messages(a..b + 1)
                }
                (Slot::Leaf(a), Slot::Leaf(b)) => view.parsed.encoded.messages(a..b + 1),
                _ => None,
            };
            out.extend_from_slice(bytes.expect("runs cover retained contiguous slots"));
        }
    };
    for (index, item) in selected.iter().enumerate() {
        let slot = view.slot(item.index);
        let special = projected.peek().is_some_and(|(next, _)| *next == index);
        // Retained bytes are used only for the very event the position
        // maps to (`View::entry` proves identity); anything else is
        // serialized from the event itself.
        let retained = view.entry(item.index, item.event).is_some()
            && match slot {
                Slot::Inherited(local) => view.inherited_encoded.message(local).is_some(),
                Slot::Leaf(local) => view.parsed.encoded.message(local).is_some(),
                Slot::Rename => false,
            };
        let preview = tool_tails.then(|| tool_preview(item)).flatten();
        if !special && retained && preview.is_none() {
            match run {
                Some((from, Slot::Inherited(last))) if slot == Slot::Inherited(last + 1) => {
                    run = Some((from, slot));
                }
                Some((from, Slot::Leaf(last))) if slot == Slot::Leaf(last + 1) => {
                    run = Some((from, slot));
                }
                Some(_) => {
                    flush(&mut run, out);
                    out.push(b',');
                    run = Some((slot, slot));
                }
                None => {
                    if !first {
                        out.push(b',');
                    }
                    run = Some((slot, slot));
                }
            }
            first = false;
            continue;
        }
        flush(&mut run, out);
        if !first {
            out.push(b',');
        }
        first = false;
        if special || preview.is_some() {
            let mut message = preview.unwrap_or_else(|| (*item.event.message).clone());
            if special {
                let (_, images) = projected.next().expect("peeked");
                if !images.is_empty() {
                    message["media"] = json!(images);
                }
                if let Some(more) = pages::media_more(snapshot, item, Some(pages))? {
                    message["media_more"] = more;
                }
            }
            serde_json::to_writer(&mut *out, &message).map_err(serialize_error)?;
        } else {
            serde_json::to_writer(&mut *out, &item.event.message).map_err(serialize_error)?;
        }
    }
    flush(&mut run, out);
    out.push(b']');
    Ok(())
}

impl ViewSnapshot {
    fn is_codex(&self) -> bool {
        self.view.meta["uid"]
            .as_str()
            .is_some_and(|uid| uid.starts_with("codex:"))
    }

    // Re-resolve against this branch. An index alone can move after a
    // rollback or a synthetic rename. Never return an arbitrary event.
    pub(crate) fn tool_detail(&self, index: usize, end: u64) -> Result<Value, SessionError> {
        if self.is_codex()
            && let Some(event) = self.view.message_at(index)
            && event.end == end
        {
            let m = &event.message;
            let mut result =
                json!({"id":m["id"],"call_id":m["call_id"],"turn_id":m["turn_id"],"ts":m["ts"]});
            match m["role"].as_str() {
                Some("tool_result") => result["text"] = m["text"].clone(),
                Some("tool") if m["changes"].is_array() => result["changes"] = m["changes"].clone(),
                _ => return Err(SessionError::new(409, "工具记录已变化，请重新载入")),
            }
            return Ok(result);
        }
        Err(SessionError::new(409, "工具记录已变化，请重新载入"))
    }
}

fn tool_preview(item: &Selected<'_>) -> Option<Value> {
    let m = &item.event.message;
    let text = m["text"].as_str().unwrap_or_default();
    let changes = match m["role"].as_str()? {
        "tool_result" if text.len() > 4096 => None,
        "tool" => Some(m["changes"].as_array().filter(|rows| !rows.is_empty())?),
        _ => return None,
    };
    // Copy metadata only. In particular do not clone a large patch input
    // or output just to replace it with the preview.
    let mut result = Value::Object(
        m.as_object()?
            .iter()
            .filter(|(k, _)| !matches!(k.as_str(), "text" | "changes"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    );
    result["tool_detail"] = json!({"tool_index":item.index,"tool_end":item.event.end});
    if let Some(changes) = changes {
        result["changes"] = changes
            .iter()
            .map(|c| {
                json!({
                    "path":c["path"],"new_path":c["new_path"],"operation":c["operation"],
                    "before_complete":c["before_complete"],"after_complete":c["after_complete"],
                    "added":c["added"],"removed":c["removed"],
                })
            })
            .collect::<Vec<_>>()
            .into();
        result["text"] = json!("");
    } else {
        result["text"] = json!(crate::sessions::tool_tail(text));
    }
    Some(result)
}
