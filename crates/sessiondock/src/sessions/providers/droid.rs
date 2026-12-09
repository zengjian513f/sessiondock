//! Factory JSONL: session_start followed by messages with native block content.
use super::{Parser, normalized, string};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

pub(crate) fn internal_reminder(id: &Value, message: &Value) -> bool {
    // Native model-only reminders are absent from the user-facing SDK stream.
    // Identify the record, not tag-like text that a user can legitimately paste.
    message["visibility"] == "llm_only"
        && message["role"] == "user"
        && id
            .as_str()
            .is_some_and(|id| id.starts_with("__internal__system-reminder__"))
}

pub(crate) fn message_role(message: &Value) -> &str {
    if message["visibility"] == "llm_only" || message["systemNotice"] == true {
        "system"
    } else {
        message["role"].as_str().unwrap_or("system")
    }
}

pub(crate) fn metadata(path: &Path, records: &[(Value, u64)], fallback: &str) -> Value {
    let head = records
        .iter()
        .map(|(v, _)| v)
        .find(|v| v["type"] == "session_start");
    let empty = Value::Null;
    let head = head.unwrap_or(&empty);
    let sid = head["id"]
        .as_str()
        .or_else(|| head["sessionId"].as_str())
        .unwrap_or_else(|| path.file_stem().and_then(|s| s.to_str()).unwrap_or(""));
    let model = records
        .iter()
        .rev()
        .find_map(|(v, _)| v["message"]["modelId"].as_str())
        .map_or(Value::Null, |m| json!(m));
    let (mut created, mut updated) = super::boundary_timestamps(records);
    if created.is_null() {
        created = json!(fallback);
    }
    if updated.is_null() {
        updated = created.clone();
    }
    json!({"sid":sid,"title":head["title"].as_str().unwrap_or("新建 Droid 会话"),"cwd":head["cwd"].as_str().unwrap_or("(未知)"),"created":created,"updated":updated,"model":model,"branch":null})
}
impl Parser<'_> {
    pub(super) fn droid(&mut self, record: &Value, end: u64) -> Result<(), String> {
        // Native bookkeeping is not conversation content. In particular the
        // outcome follows the final answer; rendering it as unknown text makes
        // a spurious trailing bubble disappear when SDK replay takes over.
        if matches!(
            record["type"].as_str(),
            Some("session_start" | "todo_state" | "agent_turn_outcome")
        ) {
            return Ok(());
        }
        let first = self.events.len();
        let ts = normalized(&record["timestamp"]);
        if record["type"] == "message" {
            let message = &record["message"];
            if internal_reminder(&record["id"], message) {
                return Ok(());
            }
            let role = message_role(message);
            let raw_content = &message["content"];
            let needs_patch = raw_content.as_array().is_some_and(|blocks| {
                blocks.iter().any(|block| {
                    block["type"] == "tool_result"
                        && (block.get("toolUseId").is_some() || block.get("isError").is_some())
                })
            });
            let content = if needs_patch {
                let mut cloned = raw_content.clone();
                for block in cloned.as_array_mut().into_iter().flatten() {
                    if block["type"] == "tool_result" {
                        if let Some(id) = block.get("toolUseId").cloned() {
                            block["tool_use_id"] = id;
                        }
                        if let Some(error) = block.get("isError").cloned() {
                            block["is_error"] = error;
                        }
                    }
                }
                std::borrow::Cow::Owned(cloned)
            } else {
                std::borrow::Cow::Borrowed(raw_content)
            };
            let role = if matches!(role, "user" | "assistant" | "system") {
                role
            } else {
                "system"
            };
            self.content(
                end,
                role,
                &content,
                &ts,
                (role == "assistant").then_some(if message["openaiPhase"] == "final_answer" {
                    "final"
                } else {
                    "progress"
                }),
            )?;
            // Droid also stores tool results with message.role=user. Only a
            // projected user input starts a turn in the history window.
            let events = &mut self.events[first..];
            if role == "user" && events.iter().any(|event| event.message["role"] == "user") {
                self.turn = format!("request:{}", string(&record["id"]));
                for event in events {
                    if event.message.get("turn_id").and_then(Value::as_str)
                        != Some(self.turn.as_str())
                    {
                        Arc::make_mut(&mut event.message)["turn_id"] = json!(self.turn);
                    }
                }
            }
        } else {
            // Unknown native metadata is visible without pretending it is an assistant/tool result.
            self.emit(
                end,
                "system",
                record.to_string(),
                &ts,
                json!({"native_type":record["type"]}),
            );
        }
        for event in &mut self.events[first..] {
            if event.message.get("native_id") != Some(&record["id"])
                || event.message.get("native_type") != Some(&record["type"])
            {
                let msg = Arc::make_mut(&mut event.message);
                msg["native_id"] = record["id"].clone();
                msg["native_type"] = record["type"].clone();
            }
        }
        Ok(())
    }
}
