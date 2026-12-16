//! Oh My Pi (`omp`) JSONL session projection.
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};

use super::{Parser, clip, image_content, normalized, string};
use crate::sessions::index::summary::omp::{
    explicit_title, first_user_title, model_label, stem_sid,
};
use crate::sessions::text::title_from_text;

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
    let init_task = values
        .clone()
        .find(|v| v["type"] == "session_init")
        .and_then(|v| v["task"].as_str())
        .filter(|t| !t.trim().is_empty())
        .map(title_from_text)
        .filter(|t| !t.is_empty());
    let title = explicit_title(values.clone())
        .or_else(|| first_user_title(values))
        .or(init_task)
        .unwrap_or_else(|| "新建 OMP 会话".to_owned());

    let model = records
        .iter()
        .rev()
        .find_map(|(v, _)| model_label(v))
        .map_or(Value::Null, Value::String);

    let record_ts = |row: &Value| {
        let ts = normalized(&row["timestamp"]);
        if ts.is_null() {
            normalized(&row["message"]["timestamp"])
        } else {
            ts
        }
    };
    let created = records
        .iter()
        .find_map(|(v, _)| {
            let ts = record_ts(v);
            (!ts.is_null()).then_some(ts)
        })
        .unwrap_or_else(|| json!(fallback));
    let updated = records
        .iter()
        .rev()
        .find_map(|(v, _)| {
            let ts = record_ts(v);
            (!ts.is_null()).then_some(ts)
        })
        .unwrap_or_else(|| created.clone());
    json!({
        "sid": sid,
        "title": clip(&title),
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
                            Some("toolCall") => {
                                let name_str = block["name"].as_str().unwrap_or("tool");
                                let call_id_str = block["id"].as_str().unwrap_or("");
                                if super::is_question(name_str) {
                                    let args = block.get("arguments").unwrap_or(&Value::Null);
                                    self.tool(end, name_str, call_id_str, args, &Value::Null)?;
                                } else if !call_id_str.is_empty() {
                                    self.calls
                                        .insert(call_id_str.to_owned(), name_str.to_owned());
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
            "toolResult" => {
                let call_id = message["toolCallId"].as_str().unwrap_or("");
                let explicit_name = message["toolName"].as_str().filter(|n| !n.is_empty());
                let question = explicit_name
                    .or_else(|| self.calls.get(call_id).map(String::as_str))
                    .is_some_and(super::is_question);
                if question {
                    if !call_id.is_empty()
                        && let Some(name) = explicit_name
                        && !self.calls.contains_key(call_id)
                    {
                        self.calls.insert(call_id.to_owned(), name.to_owned());
                    }
                    self.output(
                        end,
                        call_id,
                        &message["content"],
                        message["isError"] == true,
                        &Value::Null,
                    )?;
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
                        | "job_result"
                        | "todo_hud_state"
                        | "session_exit"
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
                if record["display"] == false {
                    return Ok(());
                }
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
                        let steering = message["steering"] == true;
                        if !steering || self.turn.is_empty() {
                            let id = string(&record["id"]);
                            self.turn = if id.is_empty() {
                                format!("omp:{end}")
                            } else {
                                format!("request:{id}")
                            };
                        }
                        let (text, media) = image_content::parts_with_media(
                            &message["content"],
                            self.media.as_ref(),
                            &mut self.skipped,
                        )?;
                        if !text.trim().is_empty() || !media.is_empty() {
                            let mut extra = json!({});
                            if steering {
                                extra["steering"] = json!(true);
                            }
                            if let Some(ms) = message["timestamp"].as_u64().or_else(|| {
                                message["timestamp"]
                                    .as_i64()
                                    .and_then(|v| u64::try_from(v).ok())
                            }) {
                                extra["native_ts"] = json!(format!("ts:{ms}"));
                            }
                            self.emit_media(end, "user", text, &msg_ts, extra, media)?;
                        }
                    }
                    "assistant" => {
                        let stop = message["stopReason"].as_str().unwrap_or("");
                        let phase = if matches!(stop, "toolUse" | "aborted") {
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
                                        let args = block.get("arguments").unwrap_or(&Value::Null);
                                        self.tool(end, name_str, call_id_str, args, &msg_ts)?;
                                    }
                                    _ => {
                                        let found = image_content::native_image(
                                            block,
                                            self.media.as_ref(),
                                        );
                                        if found.is_some() || image_content::image_shape(block) {
                                            let media = found.into_iter().collect();
                                            let mut extra = json!({"phase": phase});
                                            if stop == "aborted" {
                                                extra["interrupted"] = json!(true);
                                                extra["interrupt_reason"] = json!("aborted");
                                            }
                                            self.emit_media(
                                                end,
                                                "assistant",
                                                "[图片]".into(),
                                                &msg_ts,
                                                extra,
                                                media,
                                            )?;
                                        }
                                    }
                                }
                            }
                        } else if let Some(text) = message["content"].as_str()
                            && !text.is_empty()
                        {
                            emitted_text = true;
                            let mut extra = json!({"phase": phase});
                            if stop == "aborted" {
                                extra["interrupted"] = json!(true);
                                extra["interrupt_reason"] = json!("aborted");
                            }
                            self.emit(end, "assistant", text, &msg_ts, extra);
                        }
                        if stop == "aborted" {
                            if !emitted_text {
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
                        } else if stop == "error"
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
                        let call_id = message["toolCallId"].as_str().unwrap_or("");
                        let tool_name = message["toolName"].as_str().filter(|n| !n.is_empty());
                        if !call_id.is_empty()
                            && let Some(name) = tool_name
                            && !self.calls.contains_key(call_id)
                        {
                            self.calls.insert(call_id.to_owned(), name.to_owned());
                        }
                        let is_error = message["isError"] == true;
                        let before = self.events.len();
                        self.output(end, call_id, &message["content"], is_error, &msg_ts)?;
                        if let Some(name) = tool_name
                            && let Some(event) = self.events.get_mut(before)
                            && event.message["name"].is_null()
                        {
                            Arc::make_mut(&mut event.message)["name"] = json!(name);
                        }
                    }
                    "bashExecution" => {
                        let cmd = message["command"].as_str().unwrap_or("");
                        let exit_code = message["exitCode"].as_i64();
                        let cancelled = message["cancelled"] == true;
                        let is_error = cancelled || exit_code.is_some_and(|c| c != 0);
                        let call_id = format!("bash:{end}");
                        self.tool(end, "bash", &call_id, &json!({"command": cmd}), &msg_ts)?;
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
                            let mut extra = json!({
                                "name": "bash",
                                "call_id": call_id,
                                "error": is_error,
                            });
                            if let Some(code) = exit_code {
                                extra["exit_code"] = json!(code);
                            }
                            self.emit(end, "tool_result", out, &msg_ts, extra);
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
                    "custom" if message["display"] == false => {}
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
            other => {
                self.skipped.note("OMP 记录类型", other);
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
        let mut trailing_tool = false;
        for idx in 0..self.events.len() {
            let role = self.events[idx].message["role"].as_str().unwrap_or("");
            match role {
                "user" if self.events[idx].message["steering"] != true => {
                    if let Some(prev) = last_assistant_in_turn.take()
                        && !trailing_tool
                        && self.events[prev].message["interrupted"] != true
                        && self.events[prev].message["phase"] == "progress"
                    {
                        Arc::make_mut(&mut self.events[prev].message)["phase"] = json!("final");
                    }
                    trailing_tool = false;
                }
                "tool" | "tool_result" | "question" => {
                    trailing_tool = true;
                }
                "assistant" => {
                    if let Some(prev) = last_assistant_in_turn
                        && self.events[prev].message["phase"] == "final"
                    {
                        Arc::make_mut(&mut self.events[prev].message)["phase"] = json!("progress");
                    }
                    if self.events[idx].message["interrupted"] == true {
                        if self.events[idx].message["phase"] != "progress" {
                            Arc::make_mut(&mut self.events[idx].message)["phase"] =
                                json!("progress");
                        }
                        last_assistant_in_turn = None;
                    } else {
                        last_assistant_in_turn = Some(idx);
                        trailing_tool = false;
                    }
                }
                _ => {}
            }
        }
        if let Some(last) = last_assistant_in_turn
            && !trailing_tool
            && self.events[last].message["interrupted"] != true
            && self.events[last].message["phase"] != "final"
        {
            Arc::make_mut(&mut self.events[last].message)["phase"] = json!("final");
        }
    }
}
