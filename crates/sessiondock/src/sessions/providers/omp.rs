//! Oh My Pi (`omp`) JSONL session projection.
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};

use super::{Parser, normalized, string};
use crate::sessions::index::summary::omp::{
    explicit_title, first_user_title, model_label, stem_sid,
};

pub(crate) fn metadata(path: &Path, records: &[(Value, u64)], fallback: &str) -> Value {
    let session = records
        .iter()
        .map(|(v, _)| v)
        .find(|v| v["type"] == "session");
    let empty = Value::Null;
    let session = session.unwrap_or(&empty);
    let sid = session["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| stem_sid(path));

    let values = records.iter().map(|(v, _)| v);
    let title = explicit_title(values.clone())
        .or_else(|| first_user_title(values))
        .unwrap_or_else(|| "新建 OMP 会话".to_owned());

    let model = records
        .iter()
        .rev()
        .find_map(|(v, _)| model_label(v))
        .map_or(Value::Null, Value::String);

    let (mut created, mut updated) = super::boundary_timestamps(records);
    if created.is_null() {
        created = json!(fallback);
    }
    if updated.is_null() {
        updated = created.clone();
    }
    json!({
        "sid": sid,
        "title": title,
        "cwd": session["cwd"].as_str().filter(|c| !c.is_empty()).unwrap_or("(未知)"),
        "created": created,
        "updated": updated,
        "model": model,
        "branch": null
    })
}

fn content_text(content: &Value) -> String {
    if let Some(s) = content.as_str() {
        return s.to_owned();
    }
    let Some(blocks) = content.as_array() else {
        return String::new();
    };
    let mut parts = Vec::new();
    for block in blocks {
        if let Some(s) = block.as_str() {
            if !s.is_empty() {
                parts.push(s.to_owned());
            }
            continue;
        }
        match block["type"].as_str() {
            Some("text") => {
                if let Some(t) = block["text"].as_str()
                    && !t.is_empty()
                {
                    parts.push(t.to_owned());
                }
            }
            Some("image") => {
                parts.push("[图片]".to_owned());
            }
            _ => {}
        }
    }
    parts.join("\n")
}

impl Parser<'_> {
    fn omp_unretained(&mut self, record: &Value, end: u64) -> Result<(), String> {
        if record["type"].as_str() != Some("message") {
            return Ok(());
        }
        let message = &record["message"];
        match message["role"].as_str().unwrap_or("") {
            "user" => {
                let text = content_text(&message["content"]);
                if !text.is_empty() {
                    self.emit(end, "user", text, &Value::Null, Value::Null);
                }
            }
            "assistant" => {
                if let Some(blocks) = message["content"].as_array() {
                    for block in blocks {
                        match block["type"].as_str() {
                            Some("thinking") => {
                                let thinking = block["thinking"].as_str().unwrap_or("");
                                if !thinking.trim().is_empty() {
                                    self.emit(end, "thinking", thinking, &Value::Null, Value::Null);
                                }
                            }
                            Some("text") => {
                                let text = block["text"].as_str().unwrap_or("");
                                if !text.is_empty() {
                                    self.emit(end, "assistant", text, &Value::Null, Value::Null);
                                }
                            }
                            _ => {}
                        }
                    }
                } else if let Some(text) = message["content"].as_str()
                    && !text.is_empty()
                {
                    self.emit(end, "assistant", text, &Value::Null, Value::Null);
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn omp(&mut self, record: &Value, end: u64) -> Result<(), String> {
        if self.unretained {
            return self.omp_unretained(record, end);
        }
        let kind = record["type"].as_str().unwrap_or("");
        if matches!(
            kind,
            "title"
                | "session"
                | "model_change"
                | "thinking_level_change"
                | "title_change"
                | "label"
                | "credential_pin"
                | "model_usage"
                | "session_init"
                | "tts_rule"
        ) {
            return Ok(());
        }
        let ts = normalized(&record["timestamp"]);
        let first = self.events.len();
        let expected_native_id = record.get("id").filter(|v| !v.is_null());

        match kind {
            "custom" => {
                let custom_type = record["customType"].as_str().unwrap_or("");
                if matches!(
                    custom_type,
                    "session_activation"
                        | "date-cwd-reminder"
                        | "system-prompt-digest"
                        | "tool_execution_start"
                        | "tool_execution_end"
                        | ""
                ) {
                    return Ok(());
                }
                if let Some(text) = record["data"].as_str().filter(|s| !s.trim().is_empty()) {
                    self.emit(
                        end,
                        "system",
                        text,
                        &ts,
                        json!({"native_type": format!("custom:{custom_type}")}),
                    );
                }
            }
            "compaction" => {
                self.turn.clear();
                let id = record["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| end.to_string());
                let summary = record["summary"].as_str().unwrap_or("已压缩");
                self.emit(
                    end,
                    "event",
                    if summary.trim().is_empty() {
                        "已压缩"
                    } else {
                        summary
                    },
                    &ts,
                    json!({
                        "counted": false,
                        "event_kind": "compact",
                        "event_id": format!("compact:{id}")
                    }),
                );
            }
            "branch_summary" => {
                let summary = record["summary"].as_str().unwrap_or("");
                if !summary.trim().is_empty() {
                    self.emit(
                        end,
                        "system",
                        summary,
                        &ts,
                        json!({"native_type": "branch_summary"}),
                    );
                }
            }
            "custom_message" => {
                let text = content_text(&record["content"]);
                if !text.trim().is_empty() {
                    let mut extra = json!({"counted": false, "native_type": "custom_message"});
                    if let Some(ct) = record["customType"].as_str().filter(|s| !s.is_empty()) {
                        extra["custom_type"] = json!(ct);
                    }
                    self.emit(end, "system", text, &ts, extra);
                }
            }
            "message" => {
                let message = &record["message"];
                let role = message["role"].as_str().unwrap_or("");
                let msg_ts = if ts.is_null() {
                    normalized(&message["timestamp"])
                } else {
                    ts.clone()
                };
                match role {
                    "user" => {
                        let id = string(&record["id"]);
                        self.turn = if id.is_empty() {
                            format!("omp:{end}")
                        } else {
                            format!("request:{id}")
                        };
                        let text = content_text(&message["content"]);
                        if !text.is_empty() {
                            let mut extra = json!({});
                            if message["steering"] == true {
                                extra["steering"] = json!(true);
                            }
                            if let Some(ms) = message["timestamp"].as_u64().or_else(|| {
                                message["timestamp"]
                                    .as_i64()
                                    .and_then(|v| u64::try_from(v).ok())
                            }) {
                                extra["native_ts"] = json!(format!("ts:{ms}"));
                            }
                            self.emit(end, "user", text, &msg_ts, extra);
                        }
                    }
                    "assistant" => {
                        let stop = message["stopReason"].as_str().unwrap_or("");
                        let phase = if stop == "toolUse" {
                            "progress"
                        } else {
                            "final"
                        };
                        let mut emitted_text = false;
                        if let Some(blocks) = message["content"].as_array() {
                            for block in blocks {
                                match block["type"].as_str() {
                                    Some("thinking") => {
                                        let thinking = block["thinking"].as_str().unwrap_or("");
                                        if !thinking.trim().is_empty() {
                                            self.emit(
                                                end,
                                                "thinking",
                                                thinking,
                                                &msg_ts,
                                                json!({}),
                                            );
                                        }
                                    }
                                    Some("text") => {
                                        let text = block["text"].as_str().unwrap_or("");
                                        if !text.is_empty() {
                                            emitted_text = true;
                                            let mut extra = json!({"phase": phase});
                                            if stop == "aborted" {
                                                extra["interrupted"] = json!(true);
                                                extra["interrupt_reason"] = json!("aborted");
                                            }
                                            self.emit(end, "assistant", text, &msg_ts, extra);
                                        }
                                    }
                                    Some("toolCall") => {
                                        let call_id_str = block["id"].as_str().unwrap_or("");
                                        let name_str = block["name"].as_str().unwrap_or("tool");
                                        if !call_id_str.is_empty() {
                                            self.calls.insert(
                                                call_id_str.to_owned(),
                                                name_str.to_owned(),
                                            );
                                        }
                                        if let Some(old) =
                                            self.reused_tool(end, name_str, call_id_str)
                                            && old["ts"] == msg_ts
                                            && super::same_turn(&old, &self.turn)
                                            && old.get("native_id") == expected_native_id
                                        {
                                            self.events.push(super::Event {
                                                end,
                                                message: old,
                                                media: Vec::new(),
                                            });
                                            continue;
                                        }
                                        let args =
                                            block.get("arguments").cloned().unwrap_or(Value::Null);
                                        let text = serde_json::to_string_pretty(&args)
                                            .unwrap_or_else(|_| args.to_string());
                                        self.emit(
                                            end,
                                            "tool",
                                            text,
                                            &msg_ts,
                                            json!({
                                                "name": name_str,
                                                "call_id": call_id_str,
                                                "args": args
                                            }),
                                        );
                                    }
                                    _ => {}
                                }
                            }
                        } else if let Some(text) = message["content"].as_str()
                            && !text.is_empty()
                        {
                            emitted_text = true;
                            self.emit(end, "assistant", text, &msg_ts, json!({"phase": phase}));
                        }
                        if stop == "aborted" && !emitted_text {
                            self.emit(
                                end,
                                "system",
                                "[OMP 回合已中断]",
                                &msg_ts,
                                json!({
                                    "interrupted": true,
                                    "interrupt_reason": "aborted",
                                    "native_type": "aborted"
                                }),
                            );
                        }
                        if stop == "error"
                            || message["errorMessage"]
                                .as_str()
                                .is_some_and(|e| !e.trim().is_empty())
                        {
                            let err = message["errorMessage"]
                                .as_str()
                                .filter(|e| !e.trim().is_empty())
                                .unwrap_or("请求失败");
                            self.emit(
                                end,
                                "system",
                                format!("[OMP 错误] {err}"),
                                &msg_ts,
                                json!({"error": true, "native_type": "error"}),
                            );
                        }
                    }
                    "toolResult" => {
                        let call_id = message["toolCallId"].as_str().unwrap_or("").to_owned();
                        let name = message["toolName"]
                            .as_str()
                            .filter(|n| !n.is_empty())
                            .map(str::to_owned)
                            .or_else(|| self.calls.get(&call_id).cloned())
                            .unwrap_or_else(|| "tool".to_owned());
                        let is_error = message["isError"] == true;
                        if let Some(shared) = self.reused_output(
                            end,
                            &call_id,
                            Some(&name),
                            &message["content"],
                            is_error,
                            &msg_ts,
                        ) && shared.get("native_id") == expected_native_id
                        {
                            self.events.push(super::Event {
                                end,
                                message: shared,
                                media: Vec::new(),
                            });
                        } else {
                            let text = content_text(&message["content"]);
                            self.emit(
                                end,
                                "tool_result",
                                text,
                                &msg_ts,
                                json!({
                                    "name": name,
                                    "call_id": call_id,
                                    "error": is_error
                                }),
                            );
                        }
                    }
                    "bashExecution" => {
                        let cmd = message["command"].as_str().unwrap_or("");
                        let exit_code = message["exitCode"].as_i64();
                        let cancelled = message["cancelled"] == true;
                        let is_error = cancelled || exit_code.is_some_and(|c| c != 0);
                        let call_id = format!("bash:{end}");
                        if let Some(old) = self.reused_tool(end, "bash", &call_id)
                            && old["ts"] == msg_ts
                            && super::same_turn(&old, &self.turn)
                            && old.get("native_id") == expected_native_id
                        {
                            self.events.push(super::Event {
                                end,
                                message: old,
                                media: Vec::new(),
                            });
                        } else {
                            self.emit(
                                end,
                                "tool",
                                json!({"command": cmd}).to_string(),
                                &msg_ts,
                                json!({
                                    "name": "bash",
                                    "call_id": &call_id,
                                    "args": {"command": cmd}
                                }),
                            );
                        }
                        if let Some(shared) = self.reused_output(
                            end,
                            &call_id,
                            Some("bash"),
                            &message["output"],
                            is_error,
                            &msg_ts,
                        ) && shared.get("native_id") == expected_native_id
                        {
                            self.events.push(super::Event {
                                end,
                                message: shared,
                                media: Vec::new(),
                            });
                        } else {
                            let out = message["output"].as_str().unwrap_or("");
                            self.emit(
                                end,
                                "tool_result",
                                out,
                                &msg_ts,
                                json!({
                                    "name": "bash",
                                    "call_id": call_id,
                                    "error": is_error
                                }),
                            );
                        }
                    }
                    "compactionSummary" => {
                        let summary = message["summary"].as_str().unwrap_or("已压缩");
                        self.emit(
                            end,
                            "event",
                            summary,
                            &msg_ts,
                            json!({
                                "counted": false,
                                "event_kind": "compact",
                                "event_id": format!("compact:{end}")
                            }),
                        );
                    }
                    other => {
                        let text = content_text(&message["content"]);
                        if !text.trim().is_empty() {
                            self.emit(
                                end,
                                "system",
                                text,
                                &msg_ts,
                                json!({"native_type": format!("message:{other}")}),
                            );
                        }
                    }
                }
            }
            _ => {
                self.emit(
                    end,
                    "system",
                    record.to_string(),
                    &ts,
                    json!({"native_type": record["type"]}),
                );
            }
        }

        let need_id = expected_native_id.is_some();
        for event in &mut self.events[first..] {
            let missing_id = need_id && event.message.get("native_id").is_none();
            let missing_type = event.message.get("native_type").is_none();
            if missing_id || missing_type {
                let msg = Arc::make_mut(&mut event.message);
                if missing_id {
                    msg["native_id"] = record["id"].clone();
                }
                if missing_type {
                    msg["native_type"] = record["type"].clone();
                }
            }
        }
        Ok(())
    }

    pub(super) fn omp_phases(&mut self) {
        let mut last_assistant_in_turn: Option<usize> = None;
        for idx in 0..self.events.len() {
            let role = self.events[idx].message["role"].as_str().unwrap_or("");
            if role == "user" {
                if let Some(prev) = last_assistant_in_turn.take()
                    && self.events[prev].message["phase"] == "progress"
                {
                    let msg = Arc::make_mut(&mut self.events[prev].message);
                    msg["phase"] = json!("final");
                }
            } else if role == "assistant" {
                if let Some(prev) = last_assistant_in_turn
                    && self.events[prev].message["phase"] == "final"
                {
                    let msg = Arc::make_mut(&mut self.events[prev].message);
                    msg["phase"] = json!("progress");
                }
                last_assistant_in_turn = Some(idx);
            }
        }
        if let Some(last) = last_assistant_in_turn {
            // Keep explicit progress if followed by tool call without subsequent text.
            let has_trailing_tool = self.events[last + 1..]
                .iter()
                .any(|e| matches!(e.message["role"].as_str(), Some("tool" | "tool_result")));
            if !has_trailing_tool && self.events[last].message["phase"] != "final" {
                let msg = Arc::make_mut(&mut self.events[last].message);
                msg["phase"] = json!("final");
            }
        }
    }
}
