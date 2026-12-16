//! Shared Claude/CodeBuddy stream-json message and content-block projection.
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};

pub(crate) fn stream_frame_id(frame: &Value) -> Option<String> {
    frame["uuid"]
        .as_str()
        .or_else(|| frame["request_id"].as_str())
        .or_else(|| frame["response"]["request_id"].as_str())
        .map(|id| format!("{}:{id}", frame["type"].as_str().unwrap_or("frame")))
}

pub(crate) fn rpc_frame_id(frame: &Value) -> Option<String> {
    frame["id"]
        .as_str()
        .map(|id| format!("{}:{id}", frame["type"].as_str().unwrap_or("frame")))
}

pub(crate) fn normalize_stream_models(
    models: &mut Value,
    fallback_name_to_id: bool,
    default_efforts: Option<&[&str]>,
) {
    let Some(models) = models.as_array_mut() else {
        return;
    };
    for model in models {
        for (native, normalized) in [
            ("value", "id"),
            ("displayName", "name"),
            ("supportedEffortLevels", "efforts"),
        ] {
            if model[normalized].is_null() && !model[native].is_null() {
                model[normalized] = model[native].clone();
            }
        }
        if fallback_name_to_id && model["name"].is_null() {
            model["name"] = model["id"].clone();
        }
        if let Some(efforts) = default_efforts
            && model["efforts"].is_null()
        {
            model["efforts"] = json!(efforts);
        }
    }
}

pub(crate) fn text(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        return text.into();
    }
    if let Some(blocks) = value.as_array() {
        return blocks
            .iter()
            .map(|block| {
                block["text"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| block.to_string())
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    value.to_string()
}

pub(crate) fn upsert_row(
    items: &mut crate::sdk_frames::Rows,
    message_time: &mut crate::sdk_message_time::MessageTime,
    mut row: Value,
) -> Option<usize> {
    message_time.stamp(&mut row);
    if let Some(index) = items.iter().position(|item| item["id"] == row["id"]) {
        replace_stream_row(&mut items[index], row).then_some(index)
    } else {
        let index = items.len();
        items.push(row);
        Some(index)
    }
}

pub(crate) fn can_use_tool_card(key: &str, native: &Value) -> Value {
    let question = native["tool_name"] == "AskUserQuestion";
    let name = native["tool_name"].as_str().unwrap_or("tool");
    let title = native["title"].as_str().unwrap_or(name);
    let description = native["description"]
        .as_str()
        .or_else(|| native["decision_reason"].as_str());
    let mut card = json!({
        "key": key,
        "type": if question { "question" } else { "approval" },
        "title": title,
        "description": description,
        "tool_name": name,
        "input": native["input"],
        "tool_use_id": native["tool_use_id"],
        "native": native,
    });
    if question {
        card["questions"] = native["input"]["questions"].clone();
    } else {
        card["options"] =
            json!([{"label":"允许本次","value":"allow"},{"label":"拒绝","value":"deny"}]);
    }
    card
}

pub(crate) fn observe_rate_limit(rate_limits: &mut Value, usage: &mut Value, frame: &Value) {
    let info = &frame["rate_limit_info"];
    let key = info["rateLimitType"].as_str().unwrap_or("current");
    if !rate_limits.is_object() {
        *rate_limits = json!({});
    }
    rate_limits[key] = info.clone();
    usage["rate_limit_event"] = info.clone();
}

pub(crate) struct StreamEventState<'a> {
    pub items: &'a mut crate::sdk_frames::Rows,
    pub message_time: &'a mut crate::sdk_message_time::MessageTime,
    pub model: &'a mut Option<String>,
    pub retry: &'a mut Value,
    pub native_running: &'a mut bool,
    pub state_observed: bool,
    pub error: &'a mut Option<String>,
    pub error_kind: &'a mut Option<&'static str>,
    pub streaming_message: &'a mut String,
    pub streaming_blocks: &'a mut BTreeMap<u64, Value>,
    pub streaming_rows: &'a mut BTreeMap<u64, (usize, String, &'static str)>,
}

impl StreamEventState<'_> {
    pub fn observe_assistant(&mut self, frame: &Value) {
        if !self.state_observed {
            *self.native_running = true;
        }
        let message = &frame["message"];
        let id = message["id"]
            .as_str()
            .or_else(|| frame["uuid"].as_str())
            .unwrap_or("assistant");
        if let Some(model) = message["model"].as_str() {
            *self.model = Some(model.into());
        }
        if let Some(blocks) = message["content"].as_array() {
            for (index, block) in blocks.iter().enumerate() {
                let index = if blocks.len() == 1 && id == self.streaming_message.as_str() {
                    self.streaming_blocks
                        .iter()
                        .rev()
                        .find(|(_, streamed)| streamed["type"] == block["type"])
                        .map(|(index, _)| *index)
                        .unwrap_or(index as u64)
                } else {
                    index as u64
                };
                if is_empty_thinking(block) {
                    let empty_id = format!("thinking:{id}:{index}");
                    self.items.retain(|row| row["id"] != empty_id);
                    continue;
                }
                let mut row = block_row(id, index, block, frame["uuid"].as_str());
                if let Some(parent) = frame.get("parent_tool_use_id") {
                    row["parent_tool_use_id"] = parent.clone();
                }
                upsert_row(self.items, self.message_time, row);
            }
        }
        if let Some(error) = frame.get("error").filter(|v| !v.is_null()) {
            *self.error = Some(text(error));
            *self.error_kind = Some("turn");
        }
    }

    pub fn observe_stream_event(&mut self, event: &Value) {
        if !self.state_observed {
            *self.native_running = true;
        }
        match event["type"].as_str().unwrap_or("") {
            "message_start" => {
                *self.retry = Value::Null;
                *self.streaming_message =
                    event["message"]["id"].as_str().unwrap_or("stream").into();
                self.streaming_blocks.clear();
                self.streaming_rows.clear();
                if let Some(model) = event["message"]["model"].as_str() {
                    *self.model = Some(model.into());
                }
            }
            "content_block_start" => {
                if let Some(index) = event["index"].as_u64() {
                    let block = event["content_block"].clone();
                    let defer = is_empty_thinking(&block);
                    let row = (!defer)
                        .then(|| streaming_block_row(self.streaming_message, index, &block));
                    self.streaming_blocks.insert(index, block);
                    if let Some(row) = row {
                        upsert_row(self.items, self.message_time, row);
                    }
                }
            }
            "content_block_delta" => {
                if let Some(index) = event["index"].as_u64() {
                    let delta = &event["delta"];
                    let field = match delta["type"].as_str().unwrap_or("") {
                        "text_delta" => "text",
                        "thinking_delta" => "thinking",
                        "input_json_delta" => "partial_json",
                        "signature_delta" => "signature",
                        _ => "",
                    };
                    if !field.is_empty()
                        && let Some(part) = delta[field].as_str()
                    {
                        apply_stream_delta(
                            StreamDeltaState {
                                items: self.items,
                                message_time: self.message_time,
                                streaming_message: self.streaming_message,
                                streaming_blocks: self.streaming_blocks,
                                streaming_rows: self.streaming_rows,
                            },
                            index,
                            field,
                            part,
                        );
                    }
                }
            }
            "content_block_stop" => {
                if let Some(index) = event["index"].as_u64()
                    && let Some(block) = self.streaming_blocks.get_mut(&index)
                {
                    if let Some(partial) = block["partial_json"].as_str()
                        && let Ok(input) = super::parse_json(partial)
                    {
                        block["input"] = input;
                    }
                    if is_empty_thinking(block) {
                        let empty_id = format!("thinking:{}:{index}", self.streaming_message);
                        self.items.retain(|row| row["id"] != empty_id);
                        self.streaming_rows.remove(&index);
                    } else {
                        let row = block_row(self.streaming_message, index, block, None);
                        upsert_row(self.items, self.message_time, row);
                    }
                }
            }
            _ => {}
        }
    }
}

pub(crate) struct TurnResultState<'a> {
    pub items: &'a mut crate::sdk_frames::Rows,
    pub message_time: &'a mut crate::sdk_message_time::MessageTime,
    pub usage: &'a mut Value,
    pub retry: &'a mut Value,
    pub last_turn: &'a mut Value,
    pub turns: &'a mut VecDeque<String>,
    pub native_running: &'a mut bool,
    pub state_observed: bool,
    pub interrupt_requested: bool,
    pub error: &'a mut Option<String>,
    pub error_kind: &'a mut Option<&'static str>,
    pub fallback_id: u64,
}

pub(crate) fn observe_turn_result(state: TurnResultState<'_>, frame: &Value) {
    if frame["usage"].is_object() {
        state.usage["last_turn"] = frame["usage"].clone();
    }
    *state.retry = Value::Null;
    let failed = frame["is_error"].as_bool() == Some(true)
        || frame["subtype"].as_str().is_some_and(|s| s != "success");
    *state.last_turn = json!({
        "status": if state.interrupt_requested {
            "interrupted"
        } else if failed {
            "failed"
        } else {
            "completed"
        },
        "id": frame["uuid"],
    });
    state.turns.pop_front();
    if !state.state_observed {
        *state.native_running = false;
    }
    if failed {
        let errors = frame["errors"]
            .as_array()
            .filter(|v| !v.is_empty())
            .map(|v| v.iter().map(text).collect::<Vec<_>>().join("\n"));
        let error = errors
            .or_else(|| frame["result"].as_str().map(str::to_owned))
            .unwrap_or_else(|| text(&frame["subtype"]));
        *state.error = Some(error.clone());
        *state.error_kind = Some(if state.interrupt_requested {
            "interrupted"
        } else {
            "turn"
        });
        let id = frame["uuid"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("result:{}", state.fallback_id));
        upsert_row(
            state.items,
            state.message_time,
            json!({"id":id,"role":"system","text":error,"content":error,"error":true}),
        );
    }
}

struct StreamDeltaState<'a> {
    items: &'a mut crate::sdk_frames::Rows,
    message_time: &'a mut crate::sdk_message_time::MessageTime,
    streaming_message: &'a str,
    streaming_blocks: &'a mut BTreeMap<u64, Value>,
    streaming_rows: &'a mut BTreeMap<u64, (usize, String, &'static str)>,
}

fn apply_stream_delta(state: StreamDeltaState<'_>, index: u64, field: &'static str, part: &str) {
    let Some(block) = state.streaming_blocks.get_mut(&index) else {
        return;
    };
    let paths: Option<&'static [&'static str]> = match (block["type"].as_str(), field) {
        (Some("text"), "text") => Some(&["native_block", "text"]),
        (Some("thinking"), "thinking") => Some(&["native_block", "thinking"]),
        (Some("tool_use"), "partial_json") => Some(&["native_block", "partial_json"]),
        _ => None,
    };
    let can_append = paths.is_some() && block[field].is_string();
    if let Some(Value::String(text)) = block.get_mut(field) {
        text.push_str(part);
    } else {
        block[field] = json!(part);
    }
    if is_empty_thinking(block) && !state.streaming_rows.contains_key(&index) {
        return;
    }
    if can_append
        && let Some(path) = paths
        && let Some((offset, id, previous_field)) = state.streaming_rows.get(&index)
        && *previous_field == field
        && state.items.get(*offset).is_some_and(|row| row["id"] == *id)
    {
        state.items.append(*offset, path, part);
        state.items.append(*offset, &["text"], part);
        state.items.append(*offset, &["content"], part);
        let row = state.items.edit_metadata(*offset);
        let mut stamp = json!({});
        state.message_time.stamp(&mut stamp);
        if let Some(ts) = stamp.get_mut("ts") {
            row["ts"] = ts.take();
        }
        if row["received_at"].is_null()
            && let Some(at) = stamp.get_mut("received_at")
        {
            row["received_at"] = at.take();
        }
        return;
    }
    let mut row = streaming_block_row(state.streaming_message, index, block);
    if field == "partial_json" {
        row["text"] = block[field].clone();
        row["content"] = block[field].clone();
    }
    state.streaming_rows.remove(&index);
    let id = row["id"].as_str().unwrap().to_owned();
    if let Some(offset) = upsert_row(state.items, state.message_time, row)
        && paths.is_some()
    {
        state.streaming_rows.insert(index, (offset, id, field));
    }
}

pub(crate) fn retire_dialog(items: &mut crate::sdk_frames::Rows, card: &Value) {
    if card["type"] == "user_dialog"
        && let Some(ids) = card["payload"]["retractedMessageUuids"].as_array()
    {
        items.retain(|row| {
            !ids.iter()
                .any(|id| id == &row["native_id"] || id == &row["id"])
        });
    }
}

fn replace_stream_row(existing: &mut Value, mut row: Value) -> bool {
    if existing["native_id"].is_string() && row["native_id"].is_null() {
        return false;
    }
    let result = existing.get_mut("result").map(Value::take);
    let request_id = existing.get_mut("request_id").map(Value::take);
    crate::sdk_message_time::preserve(&mut row, existing);
    *existing = row;
    if let Some(result) = result {
        existing["result"] = result;
    }
    if let Some(request_id) = request_id {
        existing["request_id"] = request_id;
    }
    true
}

fn is_empty_thinking(block: &Value) -> bool {
    block["type"] == "thinking"
        && block["thinking"].as_str().unwrap_or_default().trim().is_empty()
}

fn block_row(message: &str, index: u64, block: &Value, native_id: Option<&str>) -> Value {
    let kind = block["type"].as_str().unwrap_or("unknown");
    let (id, role, content) = match kind {
        "text" => (
            format!("assistant:{message}:{index}"),
            "assistant",
            block["text"].as_str().unwrap_or_default().to_owned(),
        ),
        "thinking" => (
            format!("thinking:{message}:{index}"),
            "thinking",
            block["thinking"].as_str().unwrap_or_default().to_owned(),
        ),
        "tool_use" => (
            format!("tool:{}", block["id"].as_str().unwrap_or(message)),
            "tool",
            text(&block["input"]),
        ),
        _ => (
            format!("block:{message}:{index}"),
            "system",
            block.to_string(),
        ),
    };
    let mut row = json!({"id":id,"role":role,"text":content,"content":content,"native_id":native_id,
        "message_id":message,"native_block":block});
    if kind == "tool_use" {
        row["call_id"] = block["id"].clone();
        row["name"] = block["name"].clone();
        row["input"] = block["input"].clone();
    }
    row
}

fn streaming_block_row(message: &str, index: u64, block: &Value) -> Value {
    let mut row = block_row(message, index, block, None);
    row["sdk_streaming"] = json!(true);
    row
}

pub(crate) fn mark_user_echo(items: &mut crate::sdk_frames::Rows, frame: &Value) {
    if let Some(id) = frame["uuid"].as_str()
        && let Some(row) = items
            .find_mut(|row| row["role"] == "user" && (row["id"] == id || row["native_id"] == id))
    {
        row["native_echo"] = json!(true);
    }
}

pub(crate) fn observe_user_tool_result(
    items: &mut crate::sdk_frames::Rows,
    message_time: &mut crate::sdk_message_time::MessageTime,
    index: usize,
    block: &Value,
    decorate_existing: impl FnOnce(&Value, &str, &mut Value),
) {
    let call = block["tool_use_id"].as_str().unwrap_or("");
    let output = text(&block["content"]);
    let mut result = json!({
        "role": "tool_result",
        "text": output,
        "content": output,
        "call_id": call,
        "error": block["is_error"].as_bool().unwrap_or(false),
        "native_block": block,
    });
    if let Some(tool) = items.find_mut(|row| row["role"] == "tool" && row["call_id"] == call) {
        decorate_existing(tool, &output, &mut result);
        tool["result"] = result;
    } else {
        upsert_row(
            items,
            message_time,
            json!({
                "id": format!("tool-result:{call}:{index}"),
                "role": "tool",
                "call_id": call,
                "name": "tool result",
                "text": "",
                "content": "",
                "result": result,
            }),
        );
    }
}

pub(crate) struct SystemFrameState<'a> {
    pub sdk: &'static str,
    pub expected_cwd: &'a std::path::Path,
    pub runtime_stop: Option<&'a tokio_util::sync::CancellationToken>,
    pub items: &'a mut crate::sdk_frames::Rows,
    pub message_time: &'a mut crate::sdk_message_time::MessageTime,
    pub model: &'a mut Option<String>,
    pub settings: &'a mut Value,
    pub retry: &'a mut Value,
    pub status: &'a mut Value,
    pub compact: &'a mut Value,
    pub context_usage: &'a mut Value,
    pub usage: &'a mut Value,
    pub state_observed: &'a mut bool,
    pub native_running: &'a mut bool,
    pub error: &'a mut Option<String>,
    pub error_kind: &'a mut Option<&'static str>,
    pub fallback_id: u64,
}

pub(crate) struct SystemFrameOutcome {
    pub milestone: bool,
    pub init_ok: bool,
    pub is_background_task: bool,
}

pub(crate) fn observe_system_frame(
    state: SystemFrameState<'_>,
    frame: &Value,
    init: bool,
    background_subtypes: &[&str],
) -> SystemFrameOutcome {
    let mut out = SystemFrameOutcome {
        milestone: false,
        init_ok: false,
        is_background_task: false,
    };
    if init {
        if let Some(cwd) = frame["cwd"].as_str()
            && std::path::Path::new(cwd) != state.expected_cwd
        {
            out.milestone = true;
            *state.error = Some(format!(
                "{}_sdk: native working directory differs from selected session",
                state.sdk
            ));
            *state.error_kind = Some("transport");
            if let Some(stop) = state.runtime_stop {
                stop.cancel();
            }
        } else {
            out.init_ok = true;
        }
        if let Some(model) = frame["model"].as_str() {
            *state.model = Some(model.into());
        }
        if let Some(mode) = frame.get("permissionMode") {
            state.settings["permission_mode"] = mode.clone();
        }
    } else if frame["subtype"] == "api_retry" {
        *state.retry = frame.clone();
    } else if frame["subtype"] == "status" {
        *state.status = frame["status"].clone();
        if let Some(mode) = frame.get("permissionMode") {
            state.settings["permission_mode"] = mode.clone();
        }
        if frame["status"] == "compacting" {
            *state.compact = json!({"state":"compacting"});
        }
        if let Some(result) = frame.get("compact_result") {
            out.milestone = true;
            *state.compact = json!({"state":result,"error":frame["compact_error"]});
            if result == "failed" {
                *state.error = frame["compact_error"].as_str().map(str::to_owned);
                *state.error_kind = Some("turn");
            }
        }
    } else if frame["subtype"] == "compact_boundary" {
        out.milestone = true;
        *state.compact = json!({"state":"success","native":frame});
        *state.context_usage = Value::Null;
        state.usage.as_object_mut().unwrap().remove("context");
    } else if frame["subtype"]
        .as_str()
        .is_some_and(|sub| background_subtypes.contains(&sub))
    {
        out.is_background_task = true;
    } else if frame["subtype"] == "session_state_changed" {
        *state.state_observed = true;
        *state.native_running = frame["state"] == "running" || frame["state"] == "requires_action";
    } else if let Some(content) = frame.get("content").or_else(|| frame.get("message")) {
        let id = frame["uuid"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("system:{}", state.fallback_id));
        let content = text(content);
        upsert_row(
            state.items,
            state.message_time,
            json!({"id":id,"role":"system","text":content,"content":content,"native":frame}),
        );
    }
    out
}
