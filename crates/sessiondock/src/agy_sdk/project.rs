use super::{Live, Turn, echo, transport::ProcessConfig};
use serde_json::{Value, json};

pub(super) fn insert_before_pending_users(
    items: &mut crate::sdk_frames::Rows,
    item: Value,
) -> usize {
    let mut index = items.len();
    while index > 0
        && items[index - 1]["role"] == "user"
        && items[index - 1]["native_id"].is_null()
        && items[index - 1]["status"] == "queued"
    {
        index -= 1;
    }
    items.insert(index, item);
    index
}

pub(super) fn flush_dirty_publish(live: &Live, dirty_publish: &mut bool) {
    if *dirty_publish {
        let mut data = live.data.lock().unwrap();
        live.publish(&mut data);
        *dirty_publish = false;
    }
}

pub(super) async fn project_frame(
    process: &ProcessConfig,
    live: &Live,
    turn: &Turn,
    step: &Value,
    received: Option<String>,
    publish_now: bool,
) -> bool {
    if step["step_type"] == "tool"
        && let Some(index) = step["step_index"].as_i64()
    {
        let id = format!("agy:{}:step:{index}", live.sid);
        let known =
            live.data.lock().unwrap().items.iter().rev().any(|item| {
                item["id"] == id && item["call_id"].is_string() && item["ts"].is_string()
            });
        if !known {
            let database = process.native_path(&live.sid);
            let tool = tokio::task::spawn_blocking(move || {
                crate::sessions::agy::steps::ToolRows::open(&database)
                    .ok()?
                    .execution(index)
            })
            .await
            .ok()
            .flatten();
            if let Some((call_id, created)) = tool {
                let mut step = step.clone();
                step["call_id"] = call_id.into();
                if step["created_at"].is_null()
                    && let Some(time) =
                        created.and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
                {
                    step["created_at"] = time.to_rfc3339().into();
                }
                return project_with_publish(live, turn, &step, received, publish_now);
            }
        }
    }
    project_with_publish(live, turn, step, received, publish_now)
}

pub(super) fn project(live: &Live, turn: &Turn, step: &Value, received: Option<String>) -> bool {
    project_with_publish(live, turn, step, received, true)
}

fn project_with_publish(
    live: &Live,
    turn: &Turn,
    step: &Value,
    received: Option<String>,
    publish_now: bool,
) -> bool {
    let time = crate::sdk_message_time::MessageTime::new(step, received);
    let mut data = live.data.lock().unwrap();
    if data.active.is_some() {
        data.foreground_idle = false;
    }
    if step["usage"].is_object() {
        data.step_usage = step["usage"].clone();
    }
    let kind = step["step_type"].as_str().unwrap_or("unknown");
    let native_id = format!("agy:{}:step:{}", live.sid, step["step_index"]);
    let thinking_id = format!("{native_id}:thinking");
    let thinking = step["transcript"]["thinking"]
        .as_str()
        .filter(|text| !text.trim().is_empty());
    if let Some(index) = data
        .items
        .iter()
        .rposition(|item| item["id"] == thinking_id)
    {
        let streaming_change = step["state"]
            .as_str()
            .map(|state| state == "ACTIVE")
            .filter(|&active| data.items[index]["sdk_streaming"] != active);
        enum ThinkingEdit<'a> {
            Unchanged,
            Append(&'a str),
            Replace(&'a str),
        }
        let content_edit = match thinking {
            None => ThinkingEdit::Unchanged,
            Some(new_str) => match data.items[index]["content"].as_str() {
                Some(old_str) if old_str == new_str => ThinkingEdit::Unchanged,
                Some(old_str) if new_str.len() > old_str.len() && new_str.starts_with(old_str) => {
                    ThinkingEdit::Append(&new_str[old_str.len()..])
                }
                _ => ThinkingEdit::Replace(new_str),
            },
        };
        match content_edit {
            ThinkingEdit::Unchanged => {
                if let Some(active) = streaming_change {
                    data.items.edit_metadata(index)["sdk_streaming"] = json!(active);
                }
            }
            ThinkingEdit::Append(tail) => {
                data.items.append(index, &["content"], tail);
                if let Some(active) = streaming_change {
                    data.items.edit_metadata(index)["sdk_streaming"] = json!(active);
                }
            }
            ThinkingEdit::Replace(new_str) => {
                let item = &mut data.items[index];
                if let Some(active) = streaming_change {
                    item["sdk_streaming"] = json!(active);
                }
                item["content"] = json!(new_str);
            }
        }
    } else if let Some(thinking) = thinking {
        let mut item = json!({"id":thinking_id,"role":"thinking","content":thinking,"request_id":turn.id,
            "native_type":"PLANNER_RESPONSE","sdk_streaming":step["state"]=="ACTIVE"});
        time.stamp(&mut item);
        if let Some(pos) = data.items.iter().rposition(|item| item["id"] == native_id) {
            data.items.insert(pos, item);
        } else {
            insert_before_pending_users(&mut data.items, item);
        }
    }
    // A completed step notification need not carry any visible body. Its
    // transcript is authoritative; metadata alone is not an assistant message.
    if matches!(kind, "agent_response" | "system_message" | "error_message")
        && !step["text"].as_str().is_some_and(|text| !text.is_empty())
        && !step["text_delta"]
            .as_str()
            .is_some_and(|text| !text.is_empty())
        && !data.items.iter().rev().any(|item| item["id"] == native_id)
    {
        if publish_now {
            live.publish(&mut data);
        }
        return false;
    }
    let mut saw_assistant = false;
    if kind == "user_input" {
        echo::project_user(&mut data, turn, step, &native_id, &time);
    } else {
        let index = if let Some(index) = data.items.iter().rposition(|item| item["id"] == native_id)
        {
            index
        } else {
            let role = match kind {
                "agent_response" | "error_message" => "assistant",
                "tool" => "tool",
                _ => "system",
            };
            insert_before_pending_users(
                &mut data.items,
                json!({"id":native_id,"role":role,"content":"","native_type":kind,"request_id":turn.id}),
            )
        };
        let append = kind == "agent_response"
            && !step["text"].is_string()
            && data.items[index]["content"].is_string();
        if append && let Some(delta) = step["text_delta"].as_str() {
            data.items.append(index, &["content"], delta);
        }
        let item = if append {
            data.items.edit_metadata(index)
        } else {
            &mut data.items[index]
        };
        time.stamp(item);
        if let Some(text) = step["text"].as_str() {
            item["content"] = json!(text);
        } else if !append && let Some(delta) = step["text_delta"].as_str() {
            if let Some(Value::String(s)) = item.get_mut("content") {
                s.push_str(delta);
            } else {
                item["content"] = json!(delta);
            }
        } else if !item["content"].is_string() {
            item["content"] = json!("");
        }
        let skip_native_clone = append
            && step["state"] != "DONE"
            && item["status"] == step["state"]
            && item["native"].is_object();
        if skip_native_clone
            && let (Some(native_obj), Some(step_obj)) =
                (item["native"].as_object_mut(), step.as_object())
        {
            const STREAM_BODY_KEYS: [&str; 3] = ["transcript", "text_delta", "text"];
            native_obj
                .retain(|k, _| STREAM_BODY_KEYS.contains(&k.as_str()) || step_obj.contains_key(k));
            for (k, v) in step_obj {
                if !STREAM_BODY_KEYS.contains(&k.as_str()) && native_obj.get(k) != Some(v) {
                    native_obj.insert(k.clone(), v.clone());
                }
            }
        } else {
            item["native"] = step.clone();
        }
        if item.get("status") != Some(&step["state"]) {
            item["status"] = step["state"].clone();
        }
        if kind == "agent_response" {
            saw_assistant = item["content"]
                .as_str()
                .is_some_and(|text| !text.trim().is_empty());
            item["phase"] = json!(if step["state"] == "DONE" {
                "final"
            } else {
                "progress"
            });
        }
        if kind == "tool" {
            if let Some(call_id) = step["call_id"].as_str() {
                item["call_id"] = call_id.into();
            }
            let tool = &step["tool_info"];
            if let Some(name) = tool["name"].as_str().or_else(|| step["tool_name"].as_str()) {
                item["name"] = json!(name);
            }
            if let Some(value) = tool.get("parameters") {
                item["input"] = value.clone();
            }
            if let Some(value) = tool.get("output") {
                item["output"] = value.clone();
                item["result"] = value.clone();
            }
            if let Some(value) = tool.get("error") {
                item["tool_error"] = value.clone();
                item["error"] = json!(!value.is_null());
                if !value.is_null() && tool.get("output").is_none() {
                    item["result"] = value.clone();
                }
            }
            item["content"] = json!(serde_json::to_string_pretty(&json!({"name":item["name"],"parameters":item["input"],"output":item["output"],"error":item["tool_error"]})).unwrap_or_default());
        } else if kind == "system_message" {
            item["native_type"] = json!("SYSTEM_MESSAGE");
            if let Some(fields) = step["system_fields"].as_object() {
                item.as_object_mut().unwrap().extend(fields.clone());
            }
        } else if kind == "error_message" {
            item["native_type"] = json!("ERROR_MESSAGE");
            item["phase"] = json!("progress");
            item["error"] = json!(true);
        } else if kind != "agent_response" {
            item["content"] = json!(step.to_string());
        }
    }
    if publish_now {
        live.publish(&mut data);
    }
    saw_assistant
}
