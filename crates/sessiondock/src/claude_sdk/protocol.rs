//! Projection of observed native messages, not persisted history or an oracle.
use super::*;

pub(super) use crate::sdk_common::hosted::StreamStep as Observation;
use crate::sdk_common::projection::{
    self, StreamEventState, TurnResultState, can_use_tool_card, normalize_stream_models,
    observe_rate_limit, observe_turn_result, text,
};

fn upsert(live: &mut Live, row: Value) -> Option<usize> {
    projection::upsert_row(&mut live.items, &mut live.message_time, row)
}

fn stream_state(live: &mut Live) -> StreamEventState<'_> {
    StreamEventState {
        items: &mut live.items,
        message_time: &mut live.message_time,
        model: &mut live.model,
        retry: &mut live.retry,
        native_running: &mut live.native_running,
        state_observed: live.state_observed,
        error: &mut live.error,
        error_kind: &mut live.error_kind,
        streaming_message: &mut live.streaming_message,
        streaming_blocks: &mut live.streaming_blocks,
        streaming_rows: &mut live.streaming_rows,
    }
}

fn observe(session: &Session, frame: Value) {
    observe_at(session, frame, None, Some(crate::sdk_message_time::now()));
}

pub(super) fn observe_at(
    session: &Session,
    frame: Value,
    offset: Option<u64>,
    received: Option<String>,
) -> Observation {
    // Native SessionStart hooks run before --resume loads its persisted SID.
    // These unprojected startup notifications carry a temporary process UUID;
    // discard their telemetry without accepting any of its content or identity.
    if frame["type"] == "system"
        && frame["hook_event"] == "SessionStart"
        && matches!(
            frame["subtype"].as_str(),
            Some("hook_started" | "hook_response")
        )
    {
        if let Some(offset) = offset {
            let mut live = lock(&session.live);
            live.stdout_offset = offset;
            if let Err(error) = live.save_checkpoint() {
                live.last_checkpoint_error = Some(format!("claude_sdk_checkpoint: {error}"));
            } else {
                live.last_checkpoint_error = None;
            }
        }
        return Observation::OffsetOnly;
    }
    let is_delta =
        frame["type"] == "stream_event" && frame["event"]["type"] == "content_block_delta";
    let mut milestone = false;
    let mut live = lock(&session.live);
    live.message_time = crate::sdk_message_time::MessageTime::new(&frame, received);
    if let Some(offset) = offset {
        live.stdout_offset = offset;
    }
    // A process is tied to one exact SID; don't let a foreign frame's content
    // or approval cross into the selected native session.
    if frame["session_id"]
        .as_str()
        .is_some_and(|sid| !sid.is_empty() && sid != session.sid)
    {
        live.error =
            Some("claude_sdk: native stream session_id differs from selected session".into());
        live.error_kind = Some("transport");
        if let Some(stop) = &live.runtime_stop {
            stop.cancel();
        }
        session.publish(&mut live);
        return Observation::Published;
    }
    if !is_delta {
        live.streaming_rows.clear();
    }
    for field in ["fast_mode_state", "fast_mode_disabled_reason"] {
        if let Some(value) = frame.get(field) {
            live.settings[field] = value.clone();
        }
    }
    match frame["type"].as_str().unwrap_or("") {
        "control_response" => {
            let response = &frame["response"];
            if let Some(request) = response["request_id"]
                .as_str()
                .and_then(|id| live.control_requests.remove(id))
                && response["subtype"] != "error"
            {
                match request["subtype"].as_str() {
                    Some("initialize") => {
                        let initialized = &response["response"];
                        live.models = initialized["models"].clone();
                        normalize_stream_models(&mut live.models, false, None);
                        for field in ["fast_mode_state", "fast_mode_disabled_reason"] {
                            if let Some(value) = initialized.get(field) {
                                live.settings[field] = value.clone();
                            }
                        }
                        for field in [
                            "pending_permission_requests",
                            "pending_user_dialog_requests",
                        ] {
                            live.initialization_requests.extend(
                                initialized[field].as_array().into_iter().flatten().cloned(),
                            );
                        }
                        live.ready = true;
                    }
                    Some("set_model") => live.model = request["model"].as_str().map(str::to_owned),
                    Some("interrupt") => {
                        live.interrupt_requested = true;
                        // A result can precede its control response. Record the
                        // explicit native acknowledgement without claiming work
                        // has stopped while native running evidence remains.
                        live.last_turn = json!({"status":"interrupted"});
                    }
                    Some("set_permission_mode") => {
                        live.settings["permission_mode"] = request["mode"].clone()
                    }
                    Some("apply_flag_settings") => {
                        if let Some(value) = request["settings"].get("fastMode") {
                            live.settings["fast_mode"] = value.clone();
                        }
                        if let Some(value) = request["settings"]["effortLevel"].as_str() {
                            live.effort = Some(value.into());
                        }
                    }
                    _ => {}
                }
            }
            let waiter = response["request_id"]
                .as_str()
                .and_then(|id| live.controls.remove(id));
            session.publish(&mut live);
            drop(live);
            restore_initial_requests(session);
            if let Some(waiter) = waiter {
                let result = if response["subtype"] == "error" {
                    Err(format!(
                        "claude_sdk_rejected: {}",
                        response["error"]
                            .as_str()
                            .unwrap_or("native control rejected")
                    ))
                } else {
                    Ok(response
                        .get("response")
                        .cloned()
                        .unwrap_or_else(|| json!({})))
                };
                let _ = waiter.send(result);
            }
            return Observation::Published;
        }
        "control_request" => {
            let Some(key) = frame["request_id"].as_str() else {
                return Observation::OffsetOnly;
            };
            milestone = true;
            let native = &frame["request"];
            if native["subtype"] == "can_use_tool" {
                live.requests
                    .insert(key.into(), can_use_tool_card(key, native));
            } else if native["subtype"] == "elicitation" {
                let card = json!({"key":key,"type":"elicitation",
                    "title":native.get("title").unwrap_or(&native["mcp_server_name"]),
                    "description":native["description"],"message":native["message"],
                    "mode":native.get("mode").cloned().unwrap_or(json!("form")),
                    "requested_schema":native["requested_schema"],"property_order":native["property_order"],
                    "url":native["url"],"elicitation_id":native["elicitation_id"],"native":native});
                live.requests.insert(key.into(), card);
            } else if native["subtype"] == "request_user_dialog" {
                if native["dialog_kind"] == "refusal_fallback_prompt" {
                    let payload = &native["payload"];
                    live.requests.insert(key.into(), json!({"key":key,"type":"user_dialog",
                        "dialog_kind":native["dialog_kind"],"title":"Claude 模型拒绝",
                        "description":payload["guidanceText"],"payload":payload,"native":native,
                        "options":[{"label":"使用备用模型重试","value":"retry_fallback"},
                            {"label":"修改输入","value":"edit_prompt"},{"label":"取消","value":"cancelled"}]}));
                } else {
                    // Exact per-kind renderer opt-in: never settle an unknown
                    // kind as a real user dismissal.
                    upsert(
                        &mut live,
                        json!({"id":format!("unsupported:{key}"),"role":"system",
                        "content":format!("Unsupported Claude dialog kind: {}",native["dialog_kind"]),
                        "text":format!("Unsupported Claude dialog kind: {}",native["dialog_kind"]),"error":true}),
                    );
                }
            } else {
                if let Some(sender) = &live.outbound {
                    let _=sender.send(json!({"type":"control_response","response":{"subtype":"error","request_id":key,
                        "error":"SessionDock does not implement this Claude native control request"}}));
                }
                upsert(
                    &mut live,
                    json!({"id":format!("unsupported:{key}"),"role":"system",
                    "content":format!("Unsupported Claude request: {}",native["subtype"]),
                    "text":format!("Unsupported Claude request: {}",native["subtype"]),"error":true}),
                );
            }
        }
        "control_cancel_request" => {
            milestone = true;
            if let Some(key) = frame["request_id"].as_str()
                && let Some(card) = live.requests.remove(key)
            {
                projection::retire_dialog(&mut live.items, &card);
            }
        }
        "assistant" => {
            let message = &frame["message"];
            let id = message["id"]
                .as_str()
                .or_else(|| frame["uuid"].as_str())
                .unwrap_or("assistant");
            usage::assistant(&mut live, id, &message["usage"]);
            if frame["context_usage"].is_object() {
                usage::context(
                    &mut live,
                    &frame["context_usage"],
                    "native /context summary",
                );
            }
            stream_state(&mut live).observe_assistant(&frame);
        }
        "user" => {
            let message = &frame["message"];
            if let Some(id) = frame["uuid"].as_str()
                && let Some(row) = live.items.find_mut(|row| {
                    row["role"] == "user" && (row["id"] == id || row["native_id"] == id)
                })
            {
                row["native_echo"] = json!(true);
            }
            if let Some(blocks) = message["content"].as_array() {
                for (index, block) in blocks.iter().enumerate() {
                    if block["type"] == "tool_result" {
                        let call = block["tool_use_id"].as_str().unwrap_or("");
                        let output = text(&block["content"]);
                        let mut result = json!({"role":"tool_result","text":output,"content":output,"call_id":call,
                            "error":block["is_error"].as_bool().unwrap_or(false),"native_block":block});
                        if let Some(tool) = live
                            .items
                            .find_mut(|row| row["role"] == "tool" && row["call_id"] == call)
                        {
                            if frame["session_id"] == session.sid
                                && frame.get("parent_tool_use_id").is_some_and(Value::is_null)
                                && tool.get("parent_tool_use_id").is_some_and(Value::is_null)
                                && block["is_error"] != true
                            {
                                let native = frame.get("tool_use_result").unwrap_or(&Value::Null);
                                let task = match tool["name"].as_str() {
                                    Some("Bash") => background::result_task(native, &output),
                                    Some("Monitor") => background::monitor_task(native, &output),
                                    _ => None,
                                };
                                if let Some(task) = task {
                                    result["background_task_id"] = json!(task);
                                }
                            }
                            tool["result"] = result;
                        } else {
                            upsert(
                                &mut live,
                                json!({"id":format!("tool-result:{call}:{index}"),"role":"tool",
                            "call_id":call,"name":"tool result","text":"","content":"","result":result}),
                            );
                        }
                    } else if block["type"] == "text" {
                        let id = frame["uuid"].as_str().unwrap_or("native-user");
                        let content = text(&block["text"]);
                        let duplicate = live.items.iter().any(|row| row["id"] == id);
                        if !duplicate {
                            upsert(
                                &mut live,
                                json!({"id":format!("{id}:{index}"),"native_id":id,"native_echo":true,"role":"user","text":content,"content":content}),
                            );
                        }
                    }
                }
            } else if let Some(content) = message["content"].as_str() {
                let id = frame["uuid"].as_str().unwrap_or("native-user");
                upsert(
                    &mut live,
                    json!({"id":id,"native_id":id,"native_echo":true,"role":"user","content":content,"text":content}),
                );
            }
        }
        "stream_event" => {
            stream_state(&mut live).observe_stream_event(&frame["event"]);
        }
        "result" => {
            milestone = true;
            usage::result(&mut live, &frame);
            let live = &mut *live;
            let fallback_id = offset.unwrap_or(live.seq);
            let state_observed = live.state_observed;
            let interrupt_requested = live.interrupt_requested;
            observe_turn_result(
                TurnResultState {
                    items: &mut live.items,
                    message_time: &mut live.message_time,
                    usage: &mut live.usage,
                    retry: &mut live.retry,
                    last_turn: &mut live.last_turn,
                    turns: &mut live.turns,
                    native_running: &mut live.native_running,
                    state_observed,
                    interrupt_requested,
                    error: &mut live.error,
                    error_kind: &mut live.error_kind,
                    fallback_id,
                },
                &frame,
            );
        }
        "system" => {
            if frame["subtype"] == "init" {
                if let Some(cwd) = frame["cwd"].as_str()
                    && Path::new(cwd) != session.cwd
                {
                    milestone = true;
                    live.error = Some(
                        "claude_sdk: native working directory differs from selected session".into(),
                    );
                    live.error_kind = Some("transport");
                    if let Some(stop) = &live.runtime_stop {
                        stop.cancel();
                    }
                }
                if let Some(model) = frame["model"].as_str() {
                    live.model = Some(model.into());
                }
                if let Some(mode) = frame.get("permissionMode") {
                    live.settings["permission_mode"] = mode.clone();
                }
            } else if frame["subtype"] == "api_retry" {
                live.retry = frame.clone();
            } else if frame["subtype"] == "status" {
                live.status = frame["status"].clone();
                if let Some(mode) = frame.get("permissionMode") {
                    live.settings["permission_mode"] = mode.clone();
                }
                if frame["status"] == "compacting" {
                    live.compact = json!({"state":"compacting"});
                }
                if let Some(result) = frame.get("compact_result") {
                    milestone = true;
                    live.compact = json!({"state":result,"error":frame["compact_error"]});
                    if result == "failed" {
                        live.error = frame["compact_error"].as_str().map(str::to_owned);
                        live.error_kind = Some("turn");
                    }
                }
            } else if frame["subtype"] == "compact_boundary" {
                milestone = true;
                live.compact = json!({"state":"success","native":frame});
                live.context_usage = Value::Null;
                live.usage.as_object_mut().unwrap().remove("context");
            } else if matches!(
                frame["subtype"].as_str(),
                Some(
                    "background_tasks_changed"
                        | "task_started"
                        | "task_updated"
                        | "task_notification"
                )
            ) {
                if frame["session_id"] == session.sid {
                    let Live {
                        background_tasks,
                        background_starts,
                        background_level_seen,
                        ..
                    } = &mut *live;
                    background::observe(
                        background_tasks,
                        background_starts,
                        background_level_seen,
                        &frame,
                    );
                }
            } else if frame["subtype"] == "session_state_changed" {
                // Stream-json can continue background work after a result. The
                // native state is observed separately from accepted input count.
                live.state_observed = true;
                live.native_running =
                    frame["state"] == "running" || frame["state"] == "requires_action";
            } else if let Some(content) = frame.get("content").or_else(|| frame.get("message")) {
                let id = frame["uuid"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("system:{}", offset.unwrap_or(live.seq)));
                let content = text(content);
                upsert(
                    &mut live,
                    json!({"id":id,"role":"system","text":content,"content":content,"native":frame}),
                );
            }
        }
        "rate_limit_event" => {
            let Live {
                rate_limits, usage, ..
            } = &mut *live;
            observe_rate_limit(rate_limits, usage, &frame);
        }
        _ => {}
    }
    if offset.is_some() {
        return if milestone {
            Observation::Milestone
        } else {
            Observation::Delta
        };
    }
    if is_delta {
        session.publish_throttled(&mut live);
    } else {
        session.publish(&mut live);
    }
    Observation::Published
}

/// The caller answers one native card. Permission suggestions are displayed
/// as data; no blanket allow, permanent rule update or guessed RPC response.
pub(super) fn permission_result(card: &Value, result: &Value) -> Result<Value, String> {
    if card["type"] == "user_dialog" {
        if result["behavior"] == "cancelled" {
            return Ok(json!({"behavior":"cancelled"}));
        }
        let choice = result["result"]
            .as_str()
            .ok_or("claude_sdk: dialog requires explicit result")?;
        if result["behavior"] != "completed"
            || !["retry_fallback", "edit_prompt", "cancelled"].contains(&choice)
        {
            return Err("claude_sdk: invalid refusal fallback dialog choice".into());
        }
        return Ok(json!({"behavior":"completed","result":choice}));
    }
    if card["type"] == "elicitation" {
        let action = result["action"]
            .as_str()
            .ok_or("claude_sdk: elicitation requires explicit action")?;
        if !["accept", "decline", "cancel"].contains(&action) {
            return Err("claude_sdk: invalid elicitation action".into());
        }
        let mut response = json!({"action":action});
        if action == "accept" && card["mode"] != "url" {
            if !result["content"].is_object() {
                return Err("claude_sdk: accepted form requires content object".into());
            }
            response["content"] = result["content"].clone();
        }
        return Ok(response);
    }
    let behavior = result.as_str().or_else(|| result["behavior"].as_str());
    if behavior == Some("deny") {
        return Ok(
            json!({"behavior":"deny","message":result["message"].as_str().unwrap_or("Denied by user"),"toolUseID":card["tool_use_id"]}),
        );
    }
    if card["type"] == "question" {
        let answers = result["answers"].as_object().ok_or(
            "claude_sdk: AskUserQuestion requires result.answers keyed by native question text",
        )?;
        if answers.values().any(|v| !v.is_string()) {
            return Err("claude_sdk: native question answers must be strings".into());
        }
        let mut input = card["input"].clone();
        input["answers"] = json!(answers);
        return Ok(
            json!({"behavior":"allow","updatedInput":input,"toolUseID":card["tool_use_id"]}),
        );
    }
    if behavior == Some("allow") {
        return Ok(
            json!({"behavior":"allow","updatedInput":card["input"],"toolUseID":card["tool_use_id"]}),
        );
    }
    Err("claude_sdk: approval requires an explicit allow or deny behavior".into())
}

// The initialize response and its pending requests share a durable checkpoint;
// interruption during projection leaves the remaining raw frames recoverable.
pub(super) fn restore_initial_requests(session: &Session) {
    loop {
        let frame = lock(&session.live).initialization_requests.first().cloned();
        let Some(frame) = frame else {
            return;
        };
        observe(session, frame);
        let mut live = lock(&session.live);
        if !live.initialization_requests.is_empty() {
            live.initialization_requests.remove(0);
        }
        session.publish(&mut live);
    }
}
