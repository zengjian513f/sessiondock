//! Shared helpers for Claude and CodeBuddy persistent `stream-json` SDK adapters.
use super::{
    hosted::{HostedLive, send_control},
    outbox::Sender,
    projection::upsert_row,
};
use serde_json::{Value, json};
use std::sync::Mutex;

pub(crate) fn is_session_start_hook(frame: &Value) -> bool {
    frame["type"] == "system"
        && frame["hook_event"] == "SessionStart"
        && matches!(
            frame["subtype"].as_str(),
            Some("hook_started" | "hook_response")
        )
}

pub(crate) fn is_content_block_delta(frame: &Value) -> bool {
    frame["type"] == "stream_event" && frame["event"]["type"] == "content_block_delta"
}

pub(crate) fn control_response_result(sdk: &str, response: &Value) -> Result<Value, String> {
    if response["subtype"] == "error" {
        Err(format!(
            "{sdk}_rejected: {}",
            response["error"]
                .as_str()
                .unwrap_or("native control rejected")
        ))
    } else {
        Ok(response
            .get("response")
            .cloned()
            .unwrap_or_else(|| json!({})))
    }
}

pub(crate) fn reject_unsupported_control(
    outbound: Option<&Sender>,
    items: &mut crate::sdk_frames::Rows,
    message_time: &mut crate::sdk_message_time::MessageTime,
    key: &str,
    error_message: &str,
    item_text: String,
) {
    if let Some(sender) = outbound {
        let _ = sender.send(json!({
            "type": "control_response",
            "response": {
                "subtype": "error",
                "request_id": key,
                "error": error_message,
            }
        }));
    }
    upsert_row(
        items,
        message_time,
        json!({
            "id": format!("unsupported:{key}"),
            "role": "system",
            "content": item_text,
            "text": item_text,
            "error": true,
        }),
    );
}

pub(crate) fn validate_question_answers(
    sdk: &str,
    card: &Value,
    result: &Value,
) -> Result<Value, String> {
    let answers = result["answers"].as_object().ok_or_else(|| {
        format!("{sdk}: AskUserQuestion requires result.answers keyed by native question text")
    })?;
    if answers.values().any(|v| !v.is_string()) {
        return Err(format!("{sdk}: native question answers must be strings"));
    }
    let mut input = card["input"].clone();
    input["answers"] = json!(answers);
    Ok(input)
}

pub(crate) async fn send_stream_control<L: HostedLive>(
    source: &str,
    live: &Mutex<L>,
    request: Value,
) -> Result<Value, String> {
    send_control(
        source,
        live,
        request,
        60,
        |id, req| json!({"type":"control_request","request_id":id,"request":req}),
    )
    .await
}

pub(crate) struct StreamSnapshotHeader<'a> {
    pub seq: u64,
    pub sid: &'a str,
    pub running: bool,
    pub requests: Vec<&'a Value>,
    pub model: Option<&'a String>,
    pub observed_model: Option<&'a String>,
    pub effort: Option<&'a String>,
    pub settings: &'a Value,
    pub usage: &'a Value,
    pub model_usage: &'a Value,
    pub context_usage: &'a Value,
    pub rate_limits: &'a Value,
    pub usage_errors: &'a std::collections::BTreeMap<String, String>,
    pub status: &'a Value,
    pub retry: &'a Value,
    pub compact: &'a Value,
    pub background_tasks: &'a [Value],
    pub background_commands: Vec<Value>,
    pub error: Option<&'a String>,
    pub error_kind: Option<&'static str>,
    pub last_turn: &'a Value,
    pub runtime_error: Option<&'a String>,
    pub active_turn_request_id: Option<&'a String>,
    pub capabilities: Value,
}

pub(crate) fn stream_snapshot_header(h: StreamSnapshotHeader<'_>) -> Value {
    json!({
        "seq": h.seq,
        "type": "snapshot",
        "raw": {
            "session_id": h.sid,
            "running": h.running,
            "requests": h.requests,
            "model": h.model.or(h.observed_model),
            "effort": h.effort,
            "model_observed": h.model.is_none() && h.observed_model.is_some(),
            "settings": h.settings,
            "usage": h.usage,
            "model_usage": h.model_usage,
            "context_usage": h.context_usage,
            "rate_limits": h.rate_limits,
            "usage_errors": h.usage_errors,
            "status": h.status,
            "retry": h.retry,
            "compact": h.compact,
            "background_tasks": h.background_tasks,
            "background_commands": h.background_commands,
            "error": h.error,
            "error_kind": h.error_kind,
            "last_turn": h.last_turn,
            "runtime_error": h.runtime_error,
            "progress": h.active_turn_request_id.map(|id| json!({"request_id": id})),
            "capabilities": h.capabilities,
        }
    })
}

pub(crate) fn user_turn_frame(sid: &str, message_id: &str, content: Value) -> Value {
    json!({
        "type": "user",
        "session_id": sid,
        "uuid": message_id,
        "parent_tool_use_id": null,
        "message": {
            "role": "user",
            "content": content,
        }
    })
}

pub(crate) fn user_turn_item(message_id: &str, text: &str, request_id: &str) -> Value {
    json!({
        "id": message_id,
        "native_id": message_id,
        "role": "user",
        "content": text,
        "text": text,
        "request_id": request_id,
        "received_at": crate::sdk_message_time::now(),
    })
}

pub(crate) fn user_turn_receipt(
    request_id: &str,
    sid: &str,
    message_id: &str,
    sdkhost: bool,
) -> Value {
    json!({
        "accepted": true,
        "request_id": request_id,
        "session_id": sid,
        "message_id": message_id,
        "sdkhost": sdkhost,
    })
}
