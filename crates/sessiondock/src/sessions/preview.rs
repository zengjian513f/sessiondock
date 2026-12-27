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
        let mut next = start;
        // Ignore partial lines at either boundary. A split first record belongs
        // to the previous range, whose end is the next complete line's start.
        for line in buf.split_inclusive(|b| *b == b'\n') {
            let pos = cursor;
            cursor += line.len() as u64;
            if !line.ends_with(b"\n") {
                break;
            }
            if pos < start {
                if cursor < end {
                    next = cursor;
                }
                continue;
            }
            if memchr::memmem::find(line, b"response_item").is_none() {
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
        let mut messages = Vec::new();
        let mut bytes = 0;
        for event in events.into_iter().rev() {
            let text = event.message["text"].as_str().unwrap_or_default();
            if text.is_empty() {
                continue;
            }
            if messages.len() >= 100 || bytes >= 512 * 1024 {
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
            // A hint for finding the evidence again, never a file grant.
            msg["preview_end"] = json!(end);
            messages.push(msg);
        }
        messages.reverse();
        let mut meta = request.row;
        meta["size"] = json!(stamp.size);
        Ok(json!({"meta":meta, "messages":messages,
            "partial":{"preview":true,"before":next,"head":0}, "end":end}))
    }
}
