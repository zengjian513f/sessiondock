//! Browser display projection. Never change native records or model input.
use super::{CodexSdk, RpcError};
use serde_json::{Value, json};

fn field(item: &Value) -> Option<&'static str> {
    match item["type"].as_str()? {
        "commandExecution" => Some("aggregatedOutput"),
        "fileChange" => Some("changes"),
        "mcpToolCall" if item["error"].is_null() => Some("result"),
        "dynamicToolCall" => Some("contentItems"),
        "functionCallOutput" => Some("output"),
        _ => None,
    }
}

pub(super) fn compact_turn(turn: &mut Value) {
    for item in turn
        .get_mut("items")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if item["sdk_active"] != true && item["status"] != "inProgress" {
            compact(item);
        }
    }
}

/// Return the displaced field for notifications that have not been persisted yet.
pub(super) fn compact(item: &mut Value) -> Option<Value> {
    if item["sdk_tool_tail"] == true || item["id"].as_str().is_none_or(str::is_empty) {
        return None;
    }
    let key = field(item)?;
    let body = item.get_mut(key)?;
    let preview = if key == "changes" {
        let changes = body.as_array()?;
        if !changes
            .iter()
            .any(|c| c["diff"].as_str().is_some_and(|d| !d.is_empty()))
        {
            return None;
        }
        Value::Array(
            changes
                .iter()
                .map(|c| json!({"path":c["path"],"kind":c["kind"]}))
                .collect(),
        )
    } else {
        let formatted;
        let text = if let Some(s) = body.as_str() {
            s
        } else {
            formatted = serde_json::to_string_pretty(body).ok()?;
            &formatted
        };
        let tail = crate::sessions::tool_tail(text);
        if tail.len() == text.len() {
            return None;
        }
        json!(tail)
    };
    let full = std::mem::replace(body, preview);
    item["sdk_tool_tail"] = json!(true);
    Some(full)
}

impl CodexSdk {
    pub async fn tool_output(
        &self,
        thread_id: &str,
        turn_id: &str,
        item_id: &str,
    ) -> Result<Option<Value>, RpcError> {
        let thread = self
            .inner
            .threads
            .lock()
            .expect("threads")
            .get(thread_id)
            .cloned();
        let Some(thread) = thread else {
            return Ok(None);
        };
        if let Some(body) = thread.tool_body(turn_id, item_id) {
            return Ok(Some(body));
        }
        // Recovered output is already persisted. Only read it again on a
        // disclosure, and only return the requested field of the exact turn.
        if thread.active_turn().as_deref() != Some(turn_id) {
            return Ok(None);
        }
        let connection = self.inner.thread_connection(thread_id).await?;
        let mut page = connection
            .request(
                "thread/turns/list",
                json!({
                    "threadId":thread_id,"sortDirection":"desc","limit":1,"itemsView":"full"
                }),
            )
            .await?;
        let body = page
            .get_mut("data")
            .and_then(Value::as_array_mut)
            .and_then(|turns| turns.first_mut())
            .filter(|t| t["id"] == turn_id)
            .and_then(|t| t.get_mut("items"))
            .and_then(Value::as_array_mut)
            .and_then(|items| items.iter_mut().find(|i| i["id"] == item_id))
            .and_then(|item| {
                let key = field(item)?;
                item.get_mut(key).map(Value::take)
            });
        Ok(body)
    }
}
