//! Text-only Codex preview. Never manufacture an append checkpoint or a page
//! grant from a fragment. Full history still goes through the normal view.
use std::io::Read;

use serde_json::{Value, json};

use super::{
    OPEN_TTL, SessionError, SessionStore, native_input::CheckedNative, providers, restamp,
};

const BLOCK: u64 = 8 * 1024 * 1024;

impl SessionStore {
    /// Draft storage and background observation need the physical main
    /// rollout's declared identity, not its message history. Never use a
    /// display SID, ambiguous thread lookup, or a child for this shortcut.
    pub(crate) fn large_codex_main(
        &self,
        uid: &str,
    ) -> Result<Option<(super::NativeScope, Value)>, SessionError> {
        if !uid.starts_with("codex:") {
            return Ok(None);
        }
        let prepared = self.prepare_within(uid, "", false, OPEN_TTL)?;
        let request = prepared.request;
        if request.owner.source != "codex"
            || request.row["size"].as_u64().unwrap_or(0) < 256 * 1024 * 1024
        {
            return Ok(None);
        }
        let Some(entry) = prepared.published.index.candidate(&request.uid) else {
            return Ok(None);
        };
        let candidate = restamp(&request.owner)?;
        if entry.stamp.is_none() || candidate.data_stamp().is_none() {
            return Ok(None);
        }
        let session_id = entry.summary.native_id.clone()?;
        Ok(Some((
            super::NativeScope {
                source: "codex".into(),
                uid: request.uid,
                session_id,
                agent_id: None,
            },
            request.row,
        )))
    }

    pub(crate) fn codex_preview(&self, uid: &str, before: u64) -> Result<Value, SessionError> {
        self.codex_preview_window(uid, before, false)
    }

    pub(crate) fn codex_preview_window(
        &self,
        uid: &str,
        before: u64,
        batch: bool,
    ) -> Result<Value, SessionError> {
        let request = self.prepare_within(uid, "", false, OPEN_TTL)?.request;
        if request.owner.source != "codex" {
            return Err(SessionError::new(400, "仅支持 Codex 会话预览"));
        }
        let candidate = restamp(&request.owner)?;
        let stamp = candidate
            .data_stamp()
            .ok_or_else(|| SessionError::new(404, "会话文件不存在"))?;
        let end = if before == 0 { stamp.size } else { before };
        if end > stamp.size {
            return Err(SessionError::new(409, "预览内容已变化，请重新打开"));
        }
        // Walk sparse ranges locally. Each message keeps the range that
        // proves its file references, independently of the enclosing window.
        let mut messages = Vec::new();
        let mut next = end;
        let mut current = stamp.clone();
        loop {
            let limit = if batch {
                (200 - messages.len()).min(100)
            } else {
                100
            };
            // An active rollout can grow between checked ranges. Retry only
            // the interrupted range, keeping the original tail and file.
            next = match read_range(&candidate, &current, next, limit, &mut messages) {
                Err(error) if batch && error.status == 503 => {
                    let fresh = restamp(&candidate)?;
                    let Some(updated) = fresh.data_stamp() else {
                        return Err(error);
                    };
                    if updated.file_identity != current.file_identity
                        || updated.size <= current.size
                    {
                        return Err(error);
                    }
                    current = updated.clone();
                    read_range(&candidate, &current, next, limit, &mut messages)?
                }
                result => result?,
            };
            if !batch || next == 0 || messages.len() == 200 {
                break;
            }
        }
        messages.reverse();
        let mut meta = request.row;
        meta["size"] = json!(stamp.size);
        Ok(json!({"meta":meta, "messages":messages,
            "partial":{"preview":true,"before":next,"head":0}, "end":end}))
    }
}

fn read_range(
    candidate: &super::Candidate,
    stamp: &super::FileStamp,
    end: u64,
    limit: usize,
    messages: &mut Vec<Value>,
) -> Result<u64, SessionError> {
    let start = end.saturating_sub(BLOCK);
    // One preceding byte tells us whether the first line is whole.
    let offset = start.saturating_sub(1);
    let mut reader =
        CheckedNative::open_range(&candidate.root, &candidate.data, stamp, offset, end)?;
    let mut buf = Vec::with_capacity((end - offset) as usize);
    reader
        .read_to_end(&mut buf)
        .map_err(|_| SessionError::new(503, "预览读取失败"))?;
    reader.finish()?;
    let mut cursor = offset;
    let mut records = Vec::new();
    let mut user_items = std::collections::HashMap::new();
    let mut user_end = None;
    let mut next = start;
    // Ignore partial lines at either boundary. A split first record belongs
    // to the previous range, whose end is the next complete line's start.
    for newline in memchr::memchr_iter(b'\n', &buf) {
        let line = &buf[(cursor - offset) as usize..=newline];
        let pos = cursor;
        cursor += line.len() as u64;
        if pos < start {
            if cursor < end {
                next = cursor;
            }
            continue;
        }
        // The rollout message and its SDK UserMessage have different IDs.
        // Only the immediately following completion identifies this input.
        if let Some(end) = user_end.take()
            && memchr::memmem::find(line, b"UserMessage").is_some()
            && let Ok(event) = serde_json::from_slice::<Value>(line)
            && event["type"] == "event_msg"
            && event["payload"]["type"] == "item_completed"
            && let item = &event["payload"]["item"]
            && item["type"] == "UserMessage"
            && let Some(id) = item["id"].as_str().filter(|id| !id.is_empty())
        {
            user_items.insert(end, id.to_owned());
            continue;
        }
        if memchr::memmem::find(line, b"response_item").is_none()
            || (memchr::memmem::find(line, br#""message""#).is_none()
                && memchr::memmem::find(line, br"\u00").is_none())
        {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let payload = &value["payload"];
        if value["type"] == "response_item"
            && payload["type"] == "message"
            && matches!(payload["role"].as_str(), Some("user" | "assistant"))
        {
            if payload["role"] == "user" {
                user_end = Some(cursor);
            }
            records.push((value, cursor));
        }
    }
    // Use the same native envelope stripping, injection filtering and text
    // formatting as ordinary history. Never grant media from a preview.
    let (_, events, error) = providers::parse_with_media(
        "codex",
        &candidate.path,
        &records,
        None,
        "",
        &Default::default(),
    );
    if let Some(error) = error {
        return Err(SessionError::new(501, error));
    }
    let initial = messages.len();
    let mut bytes = 0;
    for event in events.into_iter().rev() {
        let text = event.message["text"].as_str().unwrap_or_default();
        if text.is_empty() {
            continue;
        }
        if messages.len() - initial >= limit || bytes >= 512 * 1024 {
            next = event.end;
            break;
        }
        bytes += text.len();
        let mut msg = event.message.as_ref().clone();
        if let Some(object) = msg.as_object_mut() {
            object.retain(|key, _| {
                matches!(key.as_str(), "role" | "text" | "ts" | "phase" | "turn_id")
            });
        }
        if let Some(id) = user_items.get(&event.end) {
            msg["sdk_user_item_id"] = json!(id);
        }
        // A hint for finding the evidence again, never a file grant.
        msg["preview_end"] = json!(end);
        messages.push(msg);
    }
    Ok(next)
}
