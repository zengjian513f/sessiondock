//! Projection of observed native messages, not persisted history or an oracle.
use super::*;

use crate::sdk_common::projection::{
    self, StreamEventState, SystemFrameState, TurnResultState, can_use_tool_card, mark_user_echo,
    observe_rate_limit, observe_system_frame, observe_turn_result, observe_user_tool_result, text,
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

pub(super) use crate::sdk_common::hosted::StreamStep as Observation;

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
    let mut milestone = false;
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
            let waiter = response["request_id"]
                .as_str()
                .and_then(|id| live.controls.remove(id));
            session.publish(&mut live);
            drop(live);
            if let Some(waiter) = waiter {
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
            stream_state(&mut live).observe_assistant(&frame);
        }
        "user" => {
            let message = &frame["message"];
            mark_user_echo(&mut live.items, &frame);
            if let Some(blocks) = message["content"].as_array() {
                for (index, block) in blocks.iter().enumerate() {
                    if block["type"] == "tool_result" {
                        let live = &mut *live;
                        observe_user_tool_result(
                            &mut live.items,
                            &mut live.message_time,
                            index,
                            block,
                            |_, _, _| {},
                        );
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
            milestone = true;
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
            let outcome = {
                let live = &mut *live;
                let fallback_id = live.seq;
                observe_system_frame(
                    SystemFrameState {
                        sdk: "codebuddy",
                        expected_cwd: &session.cwd,
                        runtime_stop: live.runtime_stop.as_ref(),
                        items: &mut live.items,
                        message_time: &mut live.message_time,
                        model: &mut live.model,
                        settings: &mut live.settings,
                        retry: &mut live.retry,
                        status: &mut live.status,
                        compact: &mut live.compact,
                        context_usage: &mut live.context_usage,
                        usage: &mut live.usage,
                        state_observed: &mut live.state_observed,
                        native_running: &mut live.native_running,
                        error: &mut live.error,
                        error_kind: &mut live.error_kind,
                        fallback_id,
                    },
                    &frame,
                    init,
                    &["task_started", "task_updated", "task_notification"],
                )
            };
            milestone |= outcome.milestone;
            if outcome.init_ok && frame["session_id"] == session.sid {
                live.parent_initialized = Some(true);
            }
            if outcome.is_background_task && frame["session_id"] == session.sid {
                background::observe(
                    &mut live.background_tasks,
                    session.background_dir.as_deref(),
                    &frame,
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
    if milestone {
        Observation::Milestone
    } else {
        Observation::Delta
    }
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
