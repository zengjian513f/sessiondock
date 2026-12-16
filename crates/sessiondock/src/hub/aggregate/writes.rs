//! Bulk writes fanned out per machine (`delete`, `fork_visibility`, `purge_all`).

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use super::super::{
    client::Client,
    namespace,
    registry::{Node, Registry},
};
use super::{AggregateError, Params, invalid, selected, sum};

const REQUEST_FAILED: &str = "机器请求失败，请核对结果";

/// Scoped uids grouped by machine in first-appearance order, local uids kept.
fn group_uids(
    body: &Value,
    empty: &'static str,
) -> Result<IndexMap<String, Vec<String>>, AggregateError> {
    let mut groups: IndexMap<String, Vec<String>> = IndexMap::new();
    if let Some(uids) = body.get("uids").and_then(Value::as_array) {
        for uid in uids {
            let uid = uid
                .as_str()
                .ok_or_else(|| invalid("missing session source"))?;
            let (nid, local) = namespace::split(uid, true)?;
            groups.entry(nid).or_default().push(local);
        }
    }
    if groups.is_empty() {
        return Err(invalid(empty));
    }
    Ok(groups)
}

/// One machine's share of a bulk write: `POST path body`, 200 only, payload
/// scoped; otherwise `None`.
async fn write(
    registry: &Registry,
    client: &Client,
    node: &Node,
    path: &str,
    body: Value,
) -> Option<Value> {
    match registry.bulk_write(client, node, path, &body).await {
        Ok((200, data)) => Some(namespace::public_payload(data, node, path)),
        _ => None,
    }
}

fn extend(result: &mut Map<String, Value>, key: &str, data: &Value) {
    if let (Some(target), Some(rows)) = (
        result.get_mut(key).and_then(Value::as_array_mut),
        data.get(key).and_then(Value::as_array),
    ) {
        target.extend(rows.iter().cloned());
    }
}

fn failed(result: &mut Map<String, Value>, nid: &str, uids: &[String]) {
    if let Some(errors) = result.get_mut("errors").and_then(Value::as_array_mut) {
        for uid in uids {
            let scoped = namespace::qualify(nid, uid, true).unwrap_or_else(|_| uid.clone());
            errors.push(json!({"uid": scoped, "error": REQUEST_FAILED}));
        }
    }
}

async fn write_grouped_uids(
    registry: &Registry,
    client: &Client,
    groups: IndexMap<String, Vec<String>>,
    path: &str,
    extra: (&str, Value),
    keys: &[&str],
) -> Value {
    let mut result = Map::with_capacity(keys.len() + 1);
    result.insert("ok".to_string(), Value::Bool(true));
    for key in keys {
        result.insert((*key).to_string(), json!([]));
    }
    for (nid, uids) in &groups {
        let mut payload = json!({"uids": uids});
        payload[extra.0] = extra.1.clone();
        let answer = match registry.get(nid) {
            Some(node) => write(registry, client, &node, path, payload).await,
            None => None,
        };
        match answer {
            Some(data) => {
                for key in keys {
                    extend(&mut result, key, &data);
                }
            }
            None => failed(&mut result, nid, uids),
        }
    }
    Value::Object(result)
}

/// `POST /api/sessions/delete` `{uids}`: one request per machine, its
/// `deleted`/`errors` merged; a machine that fails or is unknown reports
/// every one of its uids as an error.
pub async fn delete(
    registry: &Registry,
    client: &Client,
    body: &Value,
) -> Result<Value, AggregateError> {
    let groups = group_uids(body, "没有选中任何会话")?;
    let force = match body.get("force") {
        None => false,
        Some(value) => value.as_bool().ok_or_else(|| invalid("需要布尔值 force"))?,
    };
    Ok(write_grouped_uids(
        registry,
        client,
        groups,
        "/api/sessions/delete",
        ("force", Value::Bool(force)),
        &["deleted", "skipped", "failed", "errors"],
    )
    .await)
}

/// `POST /api/sessions/fork-visibility` `{uids, visible}` split per machine.
pub async fn fork_visibility(
    registry: &Registry,
    client: &Client,
    body: &Value,
) -> Result<Value, AggregateError> {
    let Some(visible) = body.get("visible").and_then(Value::as_bool) else {
        return Err(invalid("需要布尔值 visible"));
    };
    let groups = group_uids(body, "没有选中任何父会话")?;
    Ok(write_grouped_uids(
        registry,
        client,
        groups,
        "/api/sessions/fork-visibility",
        ("visible", Value::Bool(visible)),
        &["updated", "errors"],
    )
    .await)
}

/// `POST /api/trash/purge` `{all:true}` on every selected machine, totals
/// summed and each machine's errors prefixed with its name.
pub async fn purge_all(
    registry: &Registry,
    client: &Client,
    query: &Params,
    body: &Value,
) -> Result<Value, AggregateError> {
    let nodes = selected(registry, query)?;
    let groups = if body["uids"].as_array().is_some_and(|uids| !uids.is_empty()) {
        group_uids(body, "没有确认的父子会话")?
    } else {
        IndexMap::new()
    };
    let mut removed = Vec::new();
    let mut freed = Vec::new();
    let mut errors = Vec::new();
    for node in &nodes {
        match write(
            registry,
            client,
            node,
            "/api/trash/purge",
            json!({"all": true,"uids":groups.get(&node.id).cloned().unwrap_or_default()}),
        )
        .await
        {
            Some(data) => {
                removed.push(data.get("removed").cloned().unwrap_or(json!(0)));
                freed.push(data.get("freed").cloned().unwrap_or(json!(0)));
                if let Some(rows) = data.get("errors").and_then(Value::as_array) {
                    for error in rows {
                        let text = match error {
                            Value::String(text) => text.clone(),
                            other => other.to_string(),
                        };
                        errors.push(Value::String(format!("{}: {text}", node.name)));
                    }
                }
            }
            None => errors.push(Value::String(format!(
                "{}: 请求失败，请核对结果",
                node.name
            ))),
        }
    }
    Ok(json!({
        "ok": true,
        "removed": sum(removed.iter().map(Some)),
        "freed": sum(freed.iter().map(Some)),
        "errors": errors,
    }))
}
