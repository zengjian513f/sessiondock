//! Projection of observed native messages, not persisted history or an oracle.
use super::*;

use crate::sdk_common::projection::{
    self, StreamEventState, TurnResultState, can_use_tool_card, observe_rate_limit,
    observe_turn_result, text,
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

pub(super) fn observe(session: &Session, frame: Value) {
    if matches!(
        observe_at(
            session,
            frame,
            None,
            || Some(crate::sdk_message_time::now())
        ),
        Observation::Projected
    ) {
        session.publish(&mut lock(&session.live));
    }
}

pub(super) enum Observation {
    OffsetOnly,
    Projected,
    Published,
}

pub(super) fn observe_at(
    session: &Session,
    frame: Value,
    offset: Option<u64>,
    received: impl FnOnce() -> Option<String>,
) -> Observation {
    let mut live = lock(&session.live);
    if let Some(offset) = offset {
        live.stdout_offset = offset;
    }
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
        return Observation::OffsetOnly;
    }
    let init = frame["type"] == "system" && frame["subtype"] == "init";
    // CodeBuddy replays the whole persisted conversation on stdout after
    // `initialize` when it resumes a session. History belongs to the read
    // model, so those frames must not enter the live projection. The replay
    // precedes the first live run, which announces itself with its own
    // `system/init` once an accepted turn is being processed.
    if live.replaying {
        let live_run = init && !live.turns.is_empty() && frame["model"] != "unknown";
        let control = matches!(
            frame["type"].as_str(),
            Some("control_response" | "control_request" | "control_cancel_request")
        );
        if !live_run && !control {
            return Observation::OffsetOnly;
        }
    }
    // Agent subprocesses can emit their own SID on the parent's stdout.
    // Once the parent is bound, filter those frames before interpreting them.
    if frame["session_id"]
        .as_str()
        .is_some_and(|sid| !sid.is_empty() && sid != session.sid)
    {
        // A legacy checkpoint can resume past the parent init. Its side
        // frames still cannot establish identity or change the projection.
        if live.parent_initialized != Some(false) {
            return Observation::OffsetOnly;
        }
        live.error =
            Some("codebuddy_sdk: native stream session_id differs from selected session".into());
        live.error_kind = Some("transport");
        if let Some(stop) = &live.runtime_stop {
            stop.cancel();
        }
        session.publish(&mut live);
        return Observation::Published;
    }
    if init {
        live.replaying = false;
    }
    let is_delta =
        frame["type"] == "stream_event" && frame["event"]["type"] == "content_block_delta";
    if !is_delta {
        live.streaming_rows.clear();
    }
    live.message_time = crate::sdk_message_time::MessageTime::new(&frame, received());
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
                        normalize_models(&mut live.models);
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
                    Some("set_config") => {
                        if let Some(value) = request["config"]["reasoningEffort"].as_str() {
                            live.effort = Some(value.into());
                        }
                    }
                    _ => {}
                }
            }
            if let Some(id) = response["request_id"].as_str()
                && let Some(waiter) = live.controls.remove(id)
            {
                let result = if response["subtype"] == "error" {
                    Err(format!(
                        "codebuddy_sdk_rejected: {}",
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
            session.publish(&mut live);
            drop(live);
            restore_initial_requests(session);
            return Observation::Published;
        }
        "control_request" => {
            let Some(key) = frame["request_id"].as_str() else {
                return Observation::OffsetOnly;
            };
            let native = &frame["request"];
            if native["subtype"] == "can_use_tool" {
                live.requests
                    .insert(key.into(), can_use_tool_card(key, native));
            } else {
                if let Some(sender) = &live.outbound {
                    let _=sender.send(json!({"type":"control_response","response":{"subtype":"error","request_id":key,
                        "error":"SessionDock does not implement this CodeBuddy native control request"}}));
                }
                upsert(
                    &mut live,
                    json!({"id":format!("unsupported:{key}"),"role":"system",
                    "content":format!("Unsupported CodeBuddy request: {}",native["subtype"]),
                    "text":format!("Unsupported CodeBuddy request: {}",native["subtype"]),"error":true}),
                );
            }
        }
        "control_cancel_request" => {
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
                        let result = json!({"role":"tool_result","text":output,"content":output,"call_id":call,
                            "error":block["is_error"].as_bool().unwrap_or(false),"native_block":block});
                        if let Some(tool) = live
                            .items
                            .find_mut(|row| row["role"] == "tool" && row["call_id"] == call)
                        {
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
                        // CodeBuddy does not keep the client's frame uuid, so the
                        // oldest accepted input with this exact text is its echo.
                        let pending = live.items.find_mut(|row| {
                            row["role"] == "user"
                                && row["native_echo"] != true
                                && row["request_id"].is_string()
                                && row["text"] == content
                        });
                        if let Some(row) = pending {
                            row["native_id"] = json!(id);
                            row["native_echo"] = json!(true);
                        } else if !live.items.iter().any(|row| row["native_id"] == id) {
                            upsert(
                                &mut live,
                                json!({"id":format!("{id}:{index}"),"native_id":id,"native_echo":true,"role":"user","text":content,"content":content}),
                            );
                        }
                    }
                }
            } else if let Some(content) = message["content"].as_str() {
                let id = frame["uuid"].as_str().unwrap_or("native-user");
                let pending = live.items.find_mut(|row| {
                    row["role"] == "user"
                        && row["native_echo"] != true
                        && row["request_id"].is_string()
                        && row["text"] == content
                });
                if let Some(row) = pending {
                    row["native_id"] = json!(id);
                    row["native_echo"] = json!(true);
                } else if !live.items.iter().any(|row| row["native_id"] == id) {
                    upsert(
                        &mut live,
                        json!({"id":id,"native_id":id,"native_echo":true,"role":"user","content":content,"text":content}),
                    );
                }
            }
        }
        "stream_event" => {
            stream_state(&mut live).observe_stream_event(&frame["event"]);
        }
        "result" => {
            usage::result(&mut live, &frame);
            let live = &mut *live;
            let fallback_id = live.seq;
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
            if init {
                if let Some(cwd) = frame["cwd"].as_str()
                    && Path::new(cwd) != session.cwd
                {
                    live.error = Some(
                        "codebuddy_sdk: native working directory differs from selected session"
                            .into(),
                    );
                    live.error_kind = Some("transport");
                    if let Some(stop) = &live.runtime_stop {
                        stop.cancel();
                    }
                } else if frame["session_id"] == session.sid {
                    live.parent_initialized = Some(true);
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
                    live.compact = json!({"state":result,"error":frame["compact_error"]});
                    if result == "failed" {
                        live.error = frame["compact_error"].as_str().map(str::to_owned);
                        live.error_kind = Some("turn");
                    }
                }
            } else if frame["subtype"] == "compact_boundary" {
                live.compact = json!({"state":"success","native":frame});
                live.context_usage = Value::Null;
                live.usage.as_object_mut().unwrap().remove("context");
            } else if matches!(
                frame["subtype"].as_str(),
                Some("task_started" | "task_updated" | "task_notification")
            ) {
                if frame["session_id"] == session.sid {
                    background::observe(
                        &mut live.background_tasks,
                        session.background_dir.as_deref(),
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
                    .unwrap_or_else(|| format!("system:{}", live.seq));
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
    Observation::Projected
}

/// The caller answers one native card. CodeBuddy's `can_use_tool` reply is
/// `{allowed,updatedInput,tool_use_id}` / `{allowed:false,reason,interrupt,tool_use_id}`
/// (not Claude's `behavior`). No blanket allow or permanent rule is created.
pub(super) fn permission_result(card: &Value, result: &Value) -> Result<Value, String> {
    let behavior = result.as_str().or_else(|| result["behavior"].as_str());
    if behavior == Some("deny") {
        return Ok(json!({"allowed":false,
            "reason":result["message"].as_str().unwrap_or("Denied by user"),
            "interrupt":result["interrupt"].as_bool().unwrap_or(false),
            "tool_use_id":card["tool_use_id"]}));
    }
    if card["type"] == "question" {
        let answers = result["answers"].as_object().ok_or(
            "codebuddy_sdk: AskUserQuestion requires result.answers keyed by native question text",
        )?;
        if answers.values().any(|v| !v.is_string()) {
            return Err("codebuddy_sdk: native question answers must be strings".into());
        }
        let mut input = card["input"].clone();
        input["answers"] = json!(answers);
        return Ok(json!({"allowed":true,"updatedInput":input,"tool_use_id":card["tool_use_id"]}));
    }
    if behavior == Some("allow") {
        return Ok(
            json!({"allowed":true,"updatedInput":card["input"],"tool_use_id":card["tool_use_id"]}),
        );
    }
    Err("codebuddy_sdk: approval requires an explicit allow or deny behavior".into())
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
