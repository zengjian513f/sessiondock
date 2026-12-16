//! Factory Droid 1.6 JSON-RPC projection. Native history remains read-only.
use super::*;

#[derive(Clone, Copy)]
pub(super) enum Observation {
    OffsetOnly,
    Delta,
    Milestone,
    Published,
}

pub(super) fn request(id: &str, request: &Value) -> Value {
    json!({"jsonrpc":"2.0","type":"request","factoryApiVersion":"1.0.0",
        "id":id,"method":request["method"],"params":request["params"]})
}
pub(super) fn settings(live: &mut Live, settings: &Value) {
    if let Some(model) = settings["modelId"].as_str() {
        live.model = Some(model.into());
    }
    if let Some(effort) = settings["reasoningEffort"].as_str() {
        live.effort = Some(effort.into());
    }
    for key in [
        "interactionMode",
        "autonomyLevel",
        "availableAutonomyLevels",
    ] {
        if let Some(value) = settings.get(key) {
            live.settings[key] = value.clone();
        }
    }
}

pub(super) fn working_state(live: &mut Live, state: &Value) {
    match state.as_str() {
        Some("idle") => live.native_running = false,
        Some(
            "thinking"
            | "streaming_assistant_message"
            | "executing_tool"
            | "waiting_for_tool_confirmation"
            | "compacting_conversation",
        ) => {
            if !live.native_running && live.turns.is_empty() && !live.last_turn.is_null() {
                live.last_turn = Value::Null;
                if live.error_kind == Some("turn") {
                    live.error = None;
                    live.error_kind = None;
                }
            }
            live.native_running = true;
        }
        _ => {}
    }
    live.status = state.clone();
}
fn text(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        return s.into();
    }
    if let Some(a) = v.as_array() {
        return a
            .iter()
            .map(|b| text(b.get("text").unwrap_or(b)))
            .collect::<Vec<_>>()
            .join("\n");
    }
    v.to_string()
}

fn thinking_text(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}

pub(super) fn restore_items<'de, D>(deserializer: D) -> Result<crate::sdk_frames::Rows, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let mut items: crate::sdk_frames::Rows = serde::Deserialize::deserialize(deserializer)?;
    items.retain(|row| row["role"] != "thinking" || thinking_text(&row["text"]).is_some());
    Ok(items)
}

pub(super) fn upsert(live: &mut Live, row: Value) {
    upsert_index(live, row);
}

fn upsert_index(live: &mut Live, mut row: Value) -> usize {
    live.message_time.stamp(&mut row);
    let index = row["id"]
        .as_str()
        .and_then(|id| live.streaming_rows.get(id).copied())
        .filter(|&i| live.items.get(i).is_some_and(|r| r["id"] == row["id"]))
        .or_else(|| live.items.iter().position(|r| r["id"] == row["id"]));
    if let Some(index) = index {
        let old = live.items.get_mut(index).expect("verified row index");
        crate::sdk_message_time::preserve(&mut row, old);
        for key in ["request_id", "result"] {
            if let Some(v) = old.get(key) {
                row[key] = v.clone();
            }
        }
        *old = row;
        index
    } else {
        let index = live.items.len();
        live.items.push(row);
        index
    }
}
fn stream_delta(live: &mut Live, id: &str, n: &Value, thinking: bool) {
    let part = n["textDelta"].as_str().unwrap_or("");
    let role = if thinking { "thinking" } else { "assistant" };
    let cached = live
        .streaming_rows
        .get(id)
        .copied()
        .filter(|&i| live.items.get(i).is_some_and(|r| r["id"] == id));
    let index = cached.or_else(|| live.items.iter().position(|r| r["id"] == id));
    if let Some(index) = index.filter(|i| live.items[*i]["text"].is_string() && !part.is_empty()) {
        if cached.is_none() {
            live.streaming_rows.insert(id.to_owned(), index);
        }
        let already_streaming = {
            let existing = &live.items[index];
            existing["sdk_streaming"] == true
                && existing["phase"] == "progress"
                && existing["role"] == role
                && existing["content"].is_string()
                && (!existing["received_at"].is_null() || live.message_time.received.is_none())
        };
        live.items.append_mirrored(index, part);
        if already_streaming {
            return;
        }
        let mut row = json!({"id":id,"native_id":n["messageId"],
            "role":role,"phase":"progress","sdk_streaming":true});
        live.message_time.stamp(&mut row);
        let old = live.items.edit_metadata(index);
        crate::sdk_message_time::preserve(&mut row, old);
        for key in ["text", "content", "request_id", "result"] {
            if let Some(value) = old.get_mut(key) {
                row[key] = value.take();
            }
        }
        *old = row;
    } else {
        let mut content = index
            .map(|i| text(&live.items[i]["text"]))
            .unwrap_or_default();
        content.push_str(part);
        if thinking && content.trim().is_empty() {
            return;
        }
        let mut row = json!({"id":id,"native_id":n["messageId"],
            "role":role,"phase":"progress","sdk_streaming":true});
        row["content"] = json!(content);
        row["text"] = row["content"].clone();
        let index = upsert_index(live, row);
        live.streaming_rows.insert(id.to_owned(), index);
    }
}

fn message(live: &mut Live, n: &Value) {
    let m = &n["message"];
    if crate::sessions::droid_internal_reminder(&m["id"], m) {
        return;
    }
    let Some(id) = m["id"].as_str() else {
        return;
    };
    if m["content"].as_array().is_none_or(|a| a.is_empty()) {
        return;
    }
    let role = crate::sessions::droid_message_role(m);
    if role == "user"
        && !m["content"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|b| b["type"] == "tool_result")
    {
        let request = n["requestId"].as_str().map(str::to_owned).or_else(|| {
            live.accepted
                .iter()
                .find(|(_, r)| r["message_id"] == id)
                .map(|(k, _)| k.clone())
        });
        let mut row = json!({"id":id,"native_id":id,"role":"user","text":text(&m["content"]),"content":text(&m["content"]),"native_echo":true,"timestamp":m["createdAt"]});
        if let Some(request) = request {
            if let Some(receipt) = live.accepted.get_mut(&request) {
                receipt["consumed"] = json!(true);
                receipt["status"] = json!("native_received");
            }
            row["request_id"] = json!(request);
        }
        upsert(live, row);
        return;
    }
    for (index, b) in m["content"].as_array().into_iter().flatten().enumerate() {
        let kind = b["type"].as_str().unwrap_or("unknown");
        if kind == "tool_result" {
            let tool = format!(
                "tool:{}",
                b["toolUseId"]
                    .as_str()
                    .or_else(|| b["tool_use_id"].as_str())
                    .unwrap_or("")
            );
            if let Some(row) = live.items.find_mut(|r| r["id"] == tool) {
                row["result"] = json!({"text":text(&b["content"]),"error":b["isError"] == true || b["is_error"] == true});
            } else {
                upsert(
                    live,
                    json!({"id":format!("result:{id}:{index}"),"native_id":id,"role":"system","text":text(&b["content"])}),
                );
            }
            continue;
        }
        if kind == "redacted_thinking" {
            continue;
        }
        let (row_id, projected, content) = match kind {
            "text" => (format!("text:{id}:{index}"), role, text(&b["text"])),
            "thinking" => {
                let row_id = format!("thinking:{id}:{index}");
                // Droid can supply a signature without any visible thinking.
                let Some(content) = thinking_text(&b["thinking"]) else {
                    live.items.retain(|row| row["id"] != row_id);
                    live.streaming_rows.clear();
                    continue;
                };
                (row_id, "thinking", content.to_owned())
            }
            "tool_use" => (
                format!("tool:{}", b["id"].as_str().unwrap_or(id)),
                "tool",
                text(&b["input"]),
            ),
            _ => (format!("other:{id}:{index}"), "system", b.to_string()),
        };
        let mut row = json!({"id":row_id,"native_id":id,"role":projected,"text":content,"content":content,"timestamp":m["createdAt"],"native_type":kind,"phase":"progress"});
        if kind == "tool_use" {
            row["name"] = b["name"].clone();
            row["input"] = b["input"].clone();
        }
        upsert(live, row);
    }
    if let Some(model) = m["modelId"].as_str() {
        live.model = Some(model.into());
    }
}
pub(super) fn observe_at(
    session: &Session,
    frame: Value,
    offset: Option<u64>,
    received: Option<String>,
) -> Observation {
    let mut live = lock(&session.live);
    if let Some(offset) = offset {
        live.stdout_offset = offset;
    }
    live.message_time = crate::sdk_message_time::MessageTime::new(&frame, received);
    if let Some(id) = frame["id"].as_str() {
        if frame.get("method").is_none() {
            let request = live.control_requests.remove(id);
            let result = if !frame["error"].is_null() {
                Err(text(&frame["error"]["message"]))
            } else {
                Ok(frame["result"].clone())
            };
            if let (Some(request), Ok(result)) = (request, result.as_ref()) {
                match request["method"].as_str().unwrap_or("") {
                    "droid.initialize_session" | "droid.load_session" | "droid.list_models" => {
                        settings(&mut live, &result["settings"]);
                        if let Some(models) = result
                            .get("models")
                            .or_else(|| result.get("availableModels"))
                            .filter(|v| !v.is_null())
                            .cloned()
                        {
                            live.models = models;
                            normalize_models(&mut live.models);
                        } else if request["method"] != "droid.list_models" {
                            live.models = Value::Null;
                        }
                        if let Some(total) = result.get("tokenUsage").filter(|v| v.is_object()) {
                            live.usage = usage(total);
                        }
                        live.ready = true;
                    }
                    "droid.update_session_settings" => settings(&mut live, &result["settings"]),
                    _ => {}
                }
            }
            if let Some(receipt) = live.accepted.get_mut(id) {
                receipt["native_accepted"] = json!(frame["error"].is_null());
                if !frame["error"].is_null() {
                    receipt["status"] = json!("rejected");
                    receipt["error"] = frame["error"]["message"].clone();
                } else if receipt["consumed"] != true {
                    receipt["status"] = json!("native_queued");
                }
            }
            if let Some(tx) = live.controls.remove(id) {
                let _ = tx.send(result);
            }
            if live.accepted.contains_key(id) && !frame["error"].is_null() {
                live.turns.retain(|t| t != id);
                if live.accepted[id]["operation"] == "steer" {
                    let message = live.accepted[id]["message_id"].clone();
                    live.items
                        .retain(|row| row["id"] != message || row["native_echo"] == true);
                    live.streaming_rows.clear();
                } else {
                    live.native_running = false;
                    live.error = Some(text(&frame["error"]["message"]));
                    live.error_kind = Some("turn");
                    live.last_turn = json!({"status":"failed","error":live.error});
                }
            }
        } else {
            let method = frame["method"].as_str().unwrap_or("");
            let params = &frame["params"];
            let mut card = json!({"key":id,"method":method,"native":params});
            match method {
                "droid.ask_user" => {
                    card["type"] = json!("question");
                    card["questions"] = json!(params["questions"].as_array().into_iter().flatten().map(|q| json!({"header":q["topic"],"question":q["question"],"multiSelect":q["multiSelect"] == true,"options":q["options"].as_array().into_iter().flatten().map(|s|json!({"label":s,"description":""})).collect::<Vec<_>>()})).collect::<Vec<_>>());
                }
                "droid.request_permission" => {
                    card["type"] = json!("approval");
                    card["name"] = params["toolUses"][0]["toolUse"]["name"].clone();
                    card["input"] = params["toolUses"].clone();
                    card["options"] = json!(
                        params["options"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|o| matches!(
                                o["value"].as_str(),
                                Some("proceed_once" | "cancel")
                            ))
                            .cloned()
                            .collect::<Vec<_>>()
                    );
                }
                _ => {
                    card["type"] = json!("unsupported");
                }
            }
            live.requests.insert(id.into(), card);
        }
        session.publish(&mut live);
        return Observation::Published;
    }
    if frame["method"] == "droid.session_notification" {
        let mut milestone = false;
        let mut is_delta = false;
        let n = &frame["params"]["notification"];
        let activity_sid = frame["params"]["sessionId"]
            .as_str()
            .filter(|sid| !sid.is_empty());
        let view_sid = activity_sid.filter(|sid| *sid == session.sid);
        activity::observe(&mut live, n, activity_sid, view_sid.is_some());
        let resumed = match n["type"].as_str().unwrap_or("") {
            "assistant_text_delta" | "thinking_text_delta" => {
                n["textDelta"].as_str().is_some_and(|text| !text.is_empty())
            }
            "tool_call" => true,
            "create_message" => {
                n["message"]["role"] == "assistant"
                    && n["message"]["content"]
                        .as_array()
                        .is_some_and(|content| !content.is_empty())
            }
            _ => false,
        };
        if view_sid.is_some() && resumed {
            live.retry = Value::Null;
        }
        match n["type"].as_str().unwrap_or("") {
            "create_message" => message(&mut live, n),
            "tool_call" => {
                let tool = &n["toolUse"];
                upsert(
                    &mut live,
                    json!({"id":format!("tool:{}",tool["id"].as_str().unwrap_or("")),
                    "role":"tool","name":tool["name"],"input":tool["input"],"text":text(&tool["input"]),"native_type":"tool_call"}),
                );
            }
            "assistant_text_delta" | "thinking_text_delta" => {
                is_delta = true;
                let thinking = n["type"] == "thinking_text_delta";
                let id = format!(
                    "{}:{}:{}",
                    if thinking { "thinking" } else { "text" },
                    n["messageId"].as_str().unwrap_or(""),
                    n["blockIndex"].as_u64().unwrap_or(0)
                );
                stream_delta(&mut live, &id, n, thinking);
            }
            "settings_updated" => settings(&mut live, &n["settings"]),
            "permission_resolved" => {
                if let Some(id) = n["requestId"].as_str() {
                    live.requests.remove(id);
                }
            }
            "agent_turn_completed" => {
                milestone = true;
                live.streaming_rows.clear();
                if view_sid.is_some() {
                    live.retry = Value::Null;
                    live.turns.clear();
                    live.native_running = false;
                    live.status = json!("idle");
                    let reason = n["reason"].as_str().unwrap_or("unknown");
                    let status = match reason {
                        "completed" => "completed",
                        "cancelled" | "interrupted" => "interrupted",
                        "spec_handoff" => "incomplete",
                        _ => "failed",
                    };
                    live.last_turn = json!({"status":status,"reason":reason,"error":live.error});
                    if let Some(index) = live.items.iter().rposition(|r| r["role"] == "assistant") {
                        live.items[index]["phase"] = json!("final");
                    }
                    if let Some(total) = n.get("cumulativeTokenUsage").filter(|v| v.is_object()) {
                        live.usage = usage(total);
                    }
                }
            }
            "session_token_usage_changed" => live.usage = usage(&n["tokenUsage"]),
            "error" => {
                milestone = true;
                live.error = Some(text(&n["message"]));
                live.error_kind = Some("turn");
            }
            "droid_working_state_changed" if view_sid.is_some() => {
                working_state(&mut live, &n["newState"]);
            }
            "assistant_message_retracted" => {
                live.items.retain(|r| r["native_id"] != n["messageId"]);
                live.streaming_rows.clear();
            }
            "session_compacted" => {
                milestone = true;
                live.streaming_rows.clear();
                live.compact = json!({"state":"success","native":n});
                live.context_usage = Value::Null;
            }
            "tool_result" => {
                let id = format!("tool:{}", n["toolUseId"].as_str().unwrap_or(""));
                if let Some(row) = live.items.find_mut(|r| r["id"] == id) {
                    row["result"] =
                        json!({"text":text(&n["content"]),"error":n["isError"] == true});
                } else {
                    upsert(
                        &mut live,
                        json!({"id":format!("result:{}",n["messageId"].as_str().unwrap_or(&id)),
                        "native_id":n["messageId"],"role":"system","text":text(&n["content"]),"native_type":"tool_result"}),
                    );
                }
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
        return Observation::Published;
    }
    if offset.is_some() {
        return Observation::OffsetOnly;
    }
    session.publish(&mut live);
    Observation::Published
}
fn usage(v: &Value) -> Value {
    // Factory reports uncached input separately from cache reads and writes.
    // Thinking is already represented in output, so do not count it twice.
    let total = [
        "inputTokens",
        "outputTokens",
        "cacheReadTokens",
        "cacheCreationTokens",
    ]
    .into_iter()
    .map(|key| v[key].as_u64())
    .collect::<Option<Vec<_>>>()
    .map(|parts| parts.into_iter().sum::<u64>());
    json!({"basis":"原生会话累计", "credits":v["factoryCredits"],
        "tokens":{"total_tokens":total,"input":v["inputTokens"],"output":v["outputTokens"],"reasoning":v["thinkingTokens"],
        "cache":{"read":v["cacheReadTokens"],"write":v["cacheCreationTokens"]}}})
}
pub(super) fn permission_result(card: &Value, result: &Value) -> Result<Value, String> {
    if card["method"] == "droid.ask_user" {
        if result["behavior"] == "deny" {
            return Ok(json!({"cancelled":true,"answers":[]}));
        }
        let answers = card["native"]["questions"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|q| {
                let answer = &result["answers"][q["question"].as_str().unwrap_or("")];
                json!({"index":q["index"],"question":q["question"],"answer":text(answer)})
            })
            .collect::<Vec<_>>();
        return Ok(json!({"answers":answers}));
    }
    let selected = result
        .as_str()
        .or_else(|| result["selectedOption"].as_str())
        .or_else(|| result["option"].as_str())
        .or_else(|| result["value"].as_str())
        .unwrap_or_else(|| {
            if result["behavior"] == "allow" {
                "proceed_once"
            } else {
                "cancel"
            }
        });
    if !card["native"]["options"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|o| o["value"] == selected)
    {
        return Err("droid_sdk: native permission option unavailable".into());
    }
    Ok(json!({"selectedOption":selected}))
}
