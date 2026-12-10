//! Oh My Pi (`omp --mode rpc`) wire protocol translation.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Observation {
    OffsetOnly,
    Delta,
    Milestone,
    Published,
}

pub(super) fn request(id: &str, body: &Value) -> Value {
    let mut body = body.clone();
    if let Some(obj) = body.as_object_mut() {
        obj.insert("id".into(), Value::String(id.to_owned()));
    }
    body
}

pub(super) fn apply_state(live: &mut Live, data: &Value) {
    if let Some(file) = data["sessionFile"].as_str().filter(|s| !s.is_empty()) {
        live.session_file = Some(file.to_owned());
    }
    if let Some(model) = format_model(&data["model"]) {
        live.model = Some(model);
    }
    if let Some(level) = data["thinkingLevel"].as_str().filter(|s| !s.is_empty()) {
        live.effort = Some(level.to_owned());
    }
    if let Some(fast) = data["fastModeEnabled"].as_bool() {
        live.settings["fast_mode"] = json!(fast);
    }
    if let Some(streaming) = data["isStreaming"].as_bool() {
        live.native_running = streaming;
    }
    if let Some(ctx) = data.get("contextUsage").filter(|v| v.is_object()) {
        live.context_usage = ctx.clone();
    }
}

pub(super) fn apply_stats(live: &mut Live, data: &Value) {
    if let Some(tokens) = data.get("tokens").filter(|v| v.is_object()) {
        let mut usage = json!({
            "input_tokens": tokens["input"],
            "output_tokens": tokens["output"],
            "reasoning_tokens": tokens["reasoning"],
            "cache_read_input_tokens": tokens["cacheRead"],
            "cache_creation_input_tokens": tokens["cacheWrite"],
            "total_tokens": tokens["total"],
        });
        if let Some(cost) = data.get("cost").filter(|v| v.is_number()) {
            usage["cost_usd"] = cost.clone();
        }
        live.usage = usage;
    }
    if let Some(ctx) = data.get("contextUsage").filter(|v| v.is_object()) {
        live.context_usage = ctx.clone();
    }
}

fn format_model(model: &Value) -> Option<String> {
    if let Some(s) = model.as_str().filter(|s| !s.is_empty()) {
        return Some(s.to_owned());
    }
    let id = model["id"].as_str().filter(|s| !s.is_empty())?;
    let provider = model["provider"].as_str().filter(|s| !s.is_empty());
    Some(match provider {
        Some(p) if !id.contains('/') => format!("{p}/{id}"),
        _ => id.to_owned(),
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
        if let Some(t) = block["text"].as_str()
            && !t.is_empty()
        {
            parts.push(t.to_owned());
        }
    }
    parts.join("\n")
}

fn upsert_item(live: &mut Live, mut item: Value) {
    live.message_time.stamp(&mut item);
    let id = item["id"].as_str().unwrap_or("");
    if !id.is_empty()
        && let Some(pos) = live.items.iter().position(|row| row["id"] == id)
    {
        crate::sdk_message_time::preserve(&mut item, &live.items[pos]);
        if let Some(slot) = live.items.get_mut(pos) {
            *slot = item;
        }
        return;
    }
    live.items.push(item);
}

fn apply_message_usage(live: &mut Live, message: &Value) {
    let Some(u) = message.get("usage").filter(|v| v.is_object()) else {
        return;
    };
    let input = u["input"].as_u64().unwrap_or(0);
    let output = u["output"].as_u64().unwrap_or(0);
    let cache_read = u["cacheRead"].as_u64().unwrap_or(0);
    let cache_write = u["cacheWrite"].as_u64().unwrap_or(0);
    let total = u["totalTokens"].as_u64().unwrap_or(input + output + cache_read + cache_write);
    let prev_in = live.usage["input_tokens"].as_u64().unwrap_or(0);
    let prev_out = live.usage["output_tokens"].as_u64().unwrap_or(0);
    let prev_cr = live.usage["cache_read_input_tokens"].as_u64().unwrap_or(0);
    let prev_cw = live.usage["cache_creation_input_tokens"].as_u64().unwrap_or(0);
    live.usage["input_tokens"] = json!(prev_in + input);
    live.usage["output_tokens"] = json!(prev_out + output);
    live.usage["cache_read_input_tokens"] = json!(prev_cr + cache_read);
    live.usage["cache_creation_input_tokens"] = json!(prev_cw + cache_write);
    live.usage["total_tokens"] = json!(prev_in + prev_out + prev_cr + prev_cw + total);
    if let Some(cost_total) = u["cost"]["total"].as_f64() {
        let prev_cost = live.usage["cost_usd"].as_f64().unwrap_or(0.0);
        live.usage["cost_usd"] = json!(prev_cost + cost_total);
    }
}

pub(super) fn observe_at(
    session: &Session,
    frame: Value,
    offset: Option<u64>,
    received_at: Option<String>,
) -> Observation {
    let mut live = lock(&session.live);
    if let Some(next) = offset {
        live.stdout_offset = next;
    }
    live.message_time = crate::sdk_message_time::MessageTime::new(&frame, received_at.clone());
    let kind = frame["type"].as_str().unwrap_or("");
    let mut milestone = false;
    let mut is_delta = false;

    match kind {
        "ready" => {
            live.rpc_ready = true;
            milestone = true;
        }
        "response" => {
            milestone = true;
            if let Some(id) = frame["id"].as_str() {
                live.control_requests.remove(id);
                let result = if frame["success"] == true {
                    Ok(frame.get("data").cloned().unwrap_or(Value::Null))
                } else {
                    Err(frame["error"]
                        .as_str()
                        .unwrap_or("omp_sdk: RPC command failed")
                        .to_owned())
                };
                if let Some(reply) = live.controls.remove(id) {
                    let _ = reply.send(result);
                } else if frame["command"] == "prompt" && frame["success"] == false {
                    let err = frame["error"]
                        .as_str()
                        .unwrap_or("omp_sdk: prompt rejected")
                        .to_owned();
                    live.error = Some(err.clone());
                    live.error_kind = Some("turn");
                    live.native_running = false;
                    live.turns.pop_front();
                    live.last_turn = json!({"status": "error", "error": err});
                }
            }
        }
        "agent_start" => {
            milestone = true;
            live.native_running = true;
            live.error = None;
            live.error_kind = None;
            live.last_turn = Value::Null;
            live.status = json!("running");
        }
        "turn_start" => {
            milestone = true;
            live.native_running = true;
            live.streaming_message.clear();
            live.streaming_blocks.clear();
            live.streaming_rows.clear();
        }
        "message_start" => {
            let message = &frame["message"];
            let role = message["role"].as_str().unwrap_or("");
            let msg_id = frame["messageId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("msg-{}", offset.unwrap_or(live.seq)));
            match role {
                "user" => {
                    milestone = true;
                    let text = content_text(&message["content"]);
                    let native_ts = message["timestamp"]
                        .as_u64()
                        .or_else(|| message["timestamp"].as_i64().and_then(|v| u64::try_from(v).ok()))
                        .map(|ms| format!("ts:{ms}"));
                    if message["steering"] == true {
                        for receipt in live.accepted.values_mut() {
                            if receipt["operation"] == "steer" && receipt["consumed"] != true {
                                receipt["consumed"] = json!(true);
                                break;
                            }
                        }
                    }
                    let mut matched_optimistic = false;
                    for i in (0..live.items.len()).rev() {
                        if live.items[i]["role"] == "user"
                            && live.items[i]["optimistic"] == true
                            && live.items[i]["text"].as_str() == Some(text.as_str())
                        {
                            if let Some(item) = live.items.get_mut(i) {
                                item["native_id"] = json!(msg_id);
                                if let Some(ts_key) = &native_ts {
                                    item["native_ts"] = json!(ts_key);
                                }
                                item["optimistic"] = json!(false);
                                item["native_echo"] = json!(true);
                            }
                            matched_optimistic = true;
                            break;
                        }
                    }
                    if !matched_optimistic && !text.is_empty() {
                        let mut item = json!({
                            "id": msg_id,
                            "native_id": msg_id,
                            "role": "user",
                            "text": text,
                            "content": text,
                            "steering": message["steering"] == true,
                            "received_at": received_at
                        });
                        if let Some(ts_key) = native_ts {
                            item["native_ts"] = json!(ts_key);
                        }
                        upsert_item(&mut live, item);
                    }
                }
                "assistant" => {
                    is_delta = true;
                    live.streaming_message = msg_id;
                    live.streaming_blocks.clear();
                    live.streaming_rows.clear();
                    if let Some(model) = format_model(message) {
                        live.model = Some(model);
                    }
                }
                "toolResult" => {
                    milestone = true;
                    observe_tool_result(&mut live, message, received_at.as_deref());
                }
                _ => return Observation::OffsetOnly,
            }
        }
        "message_update" => {
            is_delta = true;
            let ev = &frame["assistantMessageEvent"];
            let ev_type = ev["type"].as_str().unwrap_or("");
            let idx = ev["contentIndex"].as_u64().unwrap_or(0);
            let msg_id = if live.streaming_message.is_empty() {
                format!("assistant-{}", live.seq)
            } else {
                live.streaming_message.clone()
            };
            match ev_type {
                "thinking_start" | "thinking_delta" | "thinking_end" => {
                    let row_id = format!("{msg_id}:thinking:{idx}");
                    let prev = live
                        .streaming_blocks
                        .get(&idx)
                        .and_then(|v| v["text"].as_str())
                        .unwrap_or("")
                        .to_owned();
                    let next_text = if ev_type == "thinking_end" {
                        ev["content"]
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or(prev)
                    } else if let Some(delta) = ev["delta"].as_str() {
                        format!("{prev}{delta}")
                    } else {
                        prev
                    };
                    live.streaming_blocks
                        .insert(idx, json!({"type": "thinking", "text": next_text}));
                    if !next_text.is_empty() {
                        upsert_item(
                            &mut live,
                            json!({
                                "id": row_id,
                                "role": "thinking",
                                "text": next_text,
                                "content": next_text,
                                "streaming": ev_type != "thinking_end",
                                "received_at": received_at
                            }),
                        );
                    }
                }
                "text_start" | "text_delta" | "text_end" => {
                    let row_id = format!("{msg_id}:text:{idx}");
                    let prev = live
                        .streaming_blocks
                        .get(&idx)
                        .and_then(|v| v["text"].as_str())
                        .unwrap_or("")
                        .to_owned();
                    let next_text = if ev_type == "text_end" {
                        ev["content"]
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or(prev)
                    } else if let Some(delta) = ev["delta"].as_str() {
                        format!("{prev}{delta}")
                    } else {
                        prev
                    };
                    live.streaming_blocks
                        .insert(idx, json!({"type": "text", "text": next_text}));
                    if !next_text.is_empty() {
                        upsert_item(
                            &mut live,
                            json!({
                                "id": row_id,
                                "role": "assistant",
                                "text": next_text,
                                "content": next_text,
                                "phase": if ev_type == "text_end" { "final" } else { "progress" },
                                "streaming": ev_type != "text_end",
                                "received_at": received_at
                            }),
                        );
                    }
                }
                "toolcall_end" => {
                    milestone = true;
                    let tc = &ev["toolCall"];
                    let call_id = tc["id"].as_str().unwrap_or("").to_owned();
                    let name = tc["name"].as_str().unwrap_or("tool").to_owned();
                    let args = tc.get("arguments").cloned().unwrap_or(Value::Null);
                    if !call_id.is_empty() {
                        let text = serde_json::to_string_pretty(&args)
                            .unwrap_or_else(|_| args.to_string());
                        upsert_item(
                            &mut live,
                            json!({
                                "id": format!("tool:{call_id}"),
                                "call_id": call_id,
                                "role": "tool",
                                "name": name,
                                "input": args,
                                "args": args,
                                "text": text,
                                "status": "running",
                                "received_at": received_at
                            }),
                        );
                    }
                }
                _ => return Observation::OffsetOnly,
            }
        }
        "message_end" => {
            milestone = true;
            let message = &frame["message"];
            let role = message["role"].as_str().unwrap_or("");
            if role == "assistant" {
                let msg_id = if !live.streaming_message.is_empty() {
                    live.streaming_message.clone()
                } else {
                    frame["messageId"]
                        .as_str()
                        .unwrap_or("assistant")
                        .to_owned()
                };
                if let Some(model) = format_model(message) {
                    live.model = Some(model);
                }
                let stop = message["stopReason"].as_str().unwrap_or("");
                let phase = if stop == "toolUse" {
                    "progress"
                } else {
                    "final"
                };
                if let Some(blocks) = message["content"].as_array() {
                    for (i, block) in blocks.iter().enumerate() {
                        match block["type"].as_str() {
                            Some("thinking") => {
                                let t = block["thinking"].as_str().unwrap_or("");
                                if !t.is_empty() {
                                    upsert_item(
                                        &mut live,
                                        json!({
                                            "id": format!("{msg_id}:thinking:{i}"),
                                            "role": "thinking",
                                            "text": t,
                                            "content": t,
                                            "streaming": false,
                                            "received_at": received_at
                                        }),
                                    );
                                }
                            }
                            Some("text") => {
                                let t = block["text"].as_str().unwrap_or("");
                                if !t.is_empty() {
                                    upsert_item(
                                        &mut live,
                                        json!({
                                            "id": format!("{msg_id}:text:{i}"),
                                            "role": "assistant",
                                            "text": t,
                                            "content": t,
                                            "phase": phase,
                                            "streaming": false,
                                            "received_at": received_at
                                        }),
                                    );
                                }
                            }
                            Some("toolCall") => {
                                let call_id = block["id"].as_str().unwrap_or("").to_owned();
                                let name = block["name"].as_str().unwrap_or("tool").to_owned();
                                let args = block.get("arguments").cloned().unwrap_or(Value::Null);
                                if !call_id.is_empty() {
                                    let text = serde_json::to_string_pretty(&args)
                                        .unwrap_or_else(|_| args.to_string());
                                    upsert_item(
                                        &mut live,
                                        json!({
                                            "id": format!("tool:{call_id}"),
                                            "call_id": call_id,
                                            "role": "tool",
                                            "name": name,
                                            "input": args,
                                            "args": args,
                                            "text": text,
                                            "status": "running",
                                            "received_at": received_at
                                        }),
                                    );
                                }
                            }
                            _ => {}
                        }
                    }
                }
                apply_message_usage(&mut live, message);
                if stop == "error"
                    || message["errorMessage"]
                        .as_str()
                        .is_some_and(|e| !e.trim().is_empty())
                {
                    let err = message["errorMessage"]
                        .as_str()
                        .filter(|e| !e.trim().is_empty())
                        .unwrap_or("OMP 请求失败")
                        .to_owned();
                    live.error = Some(err.clone());
                    live.error_kind = Some("turn");
                    live.last_turn = json!({"status": "error", "error": err});
                } else if stop == "aborted" {
                    live.error_kind = Some("interrupted");
                    live.last_turn = json!({"status": "interrupted", "reason": "aborted"});
                }
            } else if role == "toolResult" {
                observe_tool_result(&mut live, message, received_at.as_deref());
            }
        }
        "tool_execution_start" => {
            milestone = true;
            let call_id = frame["toolCallId"].as_str().unwrap_or("").to_owned();
            let name = frame["toolName"].as_str().unwrap_or("tool").to_owned();
            let args = frame.get("args").cloned().unwrap_or(Value::Null);
            if !call_id.is_empty() {
                let text = serde_json::to_string_pretty(&args)
                    .unwrap_or_else(|_| args.to_string());
                upsert_item(
                    &mut live,
                    json!({
                        "id": format!("tool:{call_id}"),
                        "call_id": call_id,
                        "role": "tool",
                        "name": name,
                        "input": args,
                        "args": args,
                        "text": text,
                        "status": "running",
                        "received_at": received_at
                    }),
                );
            }
        }
        "tool_execution_update" => {
            is_delta = true;
            let call_id = frame["toolCallId"].as_str().unwrap_or("");
            if !call_id.is_empty() {
                let id = format!("tool:{call_id}");
                let partial = content_text(&frame["partialResult"]["content"]);
                if let Some(pos) = live.items.iter().position(|row| row["id"] == id)
                    && let Some(item) = live.items.get_mut(pos)
                {
                    item["output"] = json!(partial);
                    item["result"] = json!(partial);
                }
            }
        }
        "tool_execution_end" => {
            milestone = true;
            let call_id = frame["toolCallId"].as_str().unwrap_or("");
            let name = frame["toolName"].as_str().unwrap_or("tool");
            let is_error = frame["isError"] == true;
            let out = content_text(&frame["result"]["content"]);
            if !call_id.is_empty() {
                let id = format!("tool:{call_id}");
                if let Some(pos) = live.items.iter().position(|row| row["id"] == id)
                    && let Some(item) = live.items.get_mut(pos)
                {
                    item["status"] = json!(if is_error { "error" } else { "done" });
                    item["output"] = json!(out);
                    item["result"] = json!(out);
                    item["error"] = json!(is_error);
                } else {
                    upsert_item(
                        &mut live,
                        json!({
                            "id": id,
                            "call_id": call_id,
                            "role": "tool",
                            "name": name,
                            "output": out,
                            "result": out,
                            "error": is_error,
                            "status": if is_error { "error" } else { "done" },
                            "received_at": received_at
                        }),
                    );
                }
            }
        }
        "turn_end" => {
            milestone = true;
            let msg = &frame["message"];
            if msg["stopReason"] == "aborted" {
                live.last_turn = json!({"status": "interrupted", "reason": "aborted"});
                live.error_kind = Some("interrupted");
            } else if msg["stopReason"] == "error" {
                let err = msg["errorMessage"].as_str().unwrap_or("OMP 回合失败");
                live.error = Some(err.to_owned());
                live.error_kind = Some("turn");
                live.last_turn = json!({"status": "error", "error": err});
            }
        }
        "agent_end" => {
            milestone = true;
            live.native_running = false;
            live.turns.pop_front();
            live.status = json!("idle");
            live.retry = Value::Null;
            if live.last_turn.is_null() {
                if live.interrupt_requested {
                    live.last_turn = json!({"status": "interrupted", "reason": "aborted"});
                } else {
                    live.last_turn = json!({"status": "completed"});
                }
            }
            live.interrupt_requested = false;
        }
        "model_changed" => {
            milestone = true;
            if let Some(model) = format_model(&frame["model"]) {
                live.model = Some(model);
            }
        }
        "thinking_level_changed" => {
            milestone = true;
            if let Some(level) = frame["thinkingLevel"].as_str().filter(|s| !s.is_empty()) {
                live.effort = Some(level.to_owned());
            }
        }
        "manual_compaction_start" | "auto_compaction_start" => {
            milestone = true;
            live.compact = json!({"state": "compacting"});
        }
        "manual_compaction_end" | "auto_compaction_end" => {
            milestone = true;
            if frame["aborted"] == true {
                live.compact = json!({"state": "aborted"});
            } else if frame["skipped"] == true {
                live.compact = json!({"state": "skipped", "error": frame["errorMessage"]});
            } else if frame["errorMessage"]
                .as_str()
                .is_some_and(|e| !e.is_empty())
            {
                live.compact = json!({"state": "failed", "error": frame["errorMessage"]});
            } else {
                live.compact = json!({"state": "success"});
                live.context_usage = Value::Null;
            }
        }
        "auto_retry_start" => {
            milestone = true;
            live.retry = frame.clone();
        }
        "auto_retry_end" => {
            milestone = true;
            live.retry = Value::Null;
        }
        "extension_ui_request" => {
            let method = frame["method"].as_str().unwrap_or("");
            // Only interactive dialog methods expect an extension_ui_response.
            if matches!(method, "select" | "confirm" | "input" | "editor")
                && let Some(id) = frame["id"].as_str().filter(|s| !s.is_empty())
            {
                milestone = true;
                let title = frame["title"].as_str().unwrap_or("OMP 请求确认");
                let message = frame["message"].as_str().unwrap_or("");
                let is_approval = method == "confirm"
                    || (method == "select"
                        && (title.starts_with("Allow tool:")
                            || frame["options"].as_array().is_some_and(|opts| {
                                opts.iter().any(|o| {
                                    o.as_str().is_some_and(|s| {
                                        s.eq_ignore_ascii_case("approve")
                                            || s.eq_ignore_ascii_case("deny")
                                    })
                                })
                            })));
                let options: Vec<Value> = match method {
                    "select" => frame["options"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|o| {
                            o.as_str()
                                .map(|s| json!({"label": s, "value": s}))
                        })
                        .collect(),
                    "confirm" => vec![
                        json!({"label": "允许", "value": true}),
                        json!({"label": "拒绝", "value": false}),
                    ],
                    _ => Vec::new(),
                };
                live.requests.insert(
                    id.to_owned(),
                    json!({
                        "key": id,
                        "type": if is_approval { "approval" } else { "question" },
                        "method": method,
                        "title": title,
                        "description": if message.is_empty() { Value::Null } else { json!(message) },
                        "options": options,
                        "native": frame
                    }),
                );
            } else {
                return Observation::OffsetOnly;
            }
        }
        "notice" => {
            if frame["level"] == "error"
                && let Some(msg) = frame["message"].as_str().filter(|s| !s.trim().is_empty())
            {
                milestone = true;
                let id = format!("notice:{}", offset.unwrap_or(live.seq));
                upsert_item(
                    &mut live,
                    json!({
                        "id": id,
                        "role": "system",
                        "text": msg,
                        "content": msg,
                        "error": true,
                        "received_at": received_at
                    }),
                );
            } else {
                return Observation::OffsetOnly;
            }
        }
        _ => return Observation::OffsetOnly,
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

fn observe_tool_result(live: &mut Live, message: &Value, received_at: Option<&str>) {
    let call_id = message["toolCallId"].as_str().unwrap_or("");
    if call_id.is_empty() {
        return;
    }
    let id = format!("tool:{call_id}");
    let out = content_text(&message["content"]);
    let is_error = message["isError"] == true;
    if let Some(pos) = live.items.iter().position(|row| row["id"] == id)
        && let Some(item) = live.items.get_mut(pos)
    {
        item["status"] = json!(if is_error { "error" } else { "done" });
        item["output"] = json!(out);
        item["result"] = json!(out);
        item["error"] = json!(is_error);
    } else {
        upsert_item(
            live,
            json!({
                "id": id,
                "call_id": call_id,
                "role": "tool",
                "name": message["toolName"].as_str().unwrap_or("tool"),
                "output": out,
                "result": out,
                "error": is_error,
                "status": if is_error { "error" } else { "done" },
                "received_at": received_at
            }),
        );
    }
}

/// Convert a SessionDock `/api/native-sdk/respond` payload into `extension_ui_response`.
pub(super) fn ui_response(card: &Value, result: &Value) -> Result<Value, String> {
    let id = card["key"]
        .as_str()
        .ok_or("omp_sdk: request key missing")?;
    let method = card["method"].as_str().unwrap_or("select");
    if result == "cancelled" || result["behavior"] == "cancelled" {
        return Ok(json!({
            "type": "extension_ui_response",
            "id": id,
            "cancelled": true
        }));
    }
    match method {
        "confirm" => {
            let confirmed = result.as_bool().unwrap_or_else(|| {
                result
                    .as_str()
                    .or_else(|| result["behavior"].as_str())
                    .is_some_and(|s| matches!(s, "allow" | "approve" | "true" | "yes"))
            });
            Ok(json!({
                "type": "extension_ui_response",
                "id": id,
                "confirmed": confirmed
            }))
        }
        "select" | "input" | "editor" => {
            let value = if let Some(s) = result.as_str() {
                s.to_owned()
            } else if let Some(s) = result["value"].as_str() {
                s.to_owned()
            } else if result["behavior"] == "deny" {
                "Deny".to_owned()
            } else if result["behavior"] == "allow" {
                "Approve".to_owned()
            } else {
                result.to_string()
            };
            Ok(json!({
                "type": "extension_ui_response",
                "id": id,
                "value": value
            }))
        }
        _ => Err(format!("omp_sdk: unsupported UI request method {method}")),
    }
}
