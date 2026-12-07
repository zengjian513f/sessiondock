//! SID representation of the inventory and live snapshots. A physical record is
//! selected by its native path in addition to its source, node and native SID.
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

fn fields(row: &Value, names: &[&str]) -> Map<String, Value> {
    names
        .iter()
        .filter_map(|key| Some(((*key).into(), row.get(*key)?.clone())))
        .collect()
}

fn address(row: &Value, node: &str) -> Value {
    let mut address = fields(row, &["source", "sid", "node_id"]);
    if !address.contains_key("node_id") && !node.is_empty() {
        address.insert("node_id".into(), json!(node));
    }
    if let Some(path) = row["path"].as_str() {
        address.insert("record".into(), json!(path));
    }
    Value::Object(address)
}

pub(crate) fn list(mut inventory: Value, node: &str, host: &str) -> Value {
    inventory["identity"] = json!("sid");
    if let Some(rows) = inventory.get_mut("sessions").and_then(Value::as_array_mut) {
        project_rows(rows, node, host);
    }
    inventory
}

pub(crate) fn search(value: &mut Value, node: &str, host: &str) {
    if let Some(data) = value.get_mut("data") {
        search(data, node, host);
        return;
    }
    if let Some(rows) = value.get_mut("results").and_then(Value::as_array_mut) {
        project_rows(rows, node, host);
        value["identity"] = json!("sid");
    }
    for item in value
        .get_mut("errors")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(obj) = item.as_object_mut() {
            obj.remove("uid");
        }
    }
}

fn project_rows(rows: &mut [Value], node: &str, host: &str) {
    for row in rows {
        let mut result = address(row, node);
        let data = result.as_object_mut().unwrap();
        data.extend(fields(
            row,
            &[
                "hits",
                "hits_capped",
                "snippet",
                "node_name",
                "title",
                "cwd",
                "path",
                "created",
                "updated",
                "size",
                "turn",
                "cursor",
                "record_required",
                "pending",
                "relations_top_level",
                "pending_delete",
                "stale",
                "background",
                "supported",
                "group",
                "starred",
                "starred_at",
                "agent_id",
                "model",
                "rewind_sid",
                "rewind_ancestors",
                "forked_from_id",
                "fork_parent",
                "fork_parent_visible",
                "nest_parent",
                "nest_children",
                "previous_move_refs",
                "branch",
                "renamed_to",
                "renamed_at",
            ],
        ));
        if !data.contains_key("node_name") && !host.is_empty() {
            data.insert("node_name".into(), json!(host));
        }
        if let Some(items) = row["agent_items"].as_array() {
            data.insert(
                "agent_items".into(),
                Value::Array(
                    items
                        .iter()
                        .map(|item| {
                            Value::Object(fields(
                                item,
                                &[
                                    "id",
                                    "title",
                                    "type",
                                    "active",
                                    "supported",
                                    "model",
                                    "cwd",
                                    "path",
                                    "size",
                                    "created",
                                    "turn",
                                    "updated",
                                    "hits",
                                    "hits_capped",
                                    "snippet",
                                ],
                            ))
                        })
                        .collect(),
                ),
            );
        }
        *row = result;
    }
}

const LIVE: [(&str, &str); 7] = [
    ("uids", "active"),
    ("tmux_uids", "managed"),
    ("working_uids", "working"),
    ("sdk_uids", "sdk"),
    ("sdk_child_uids", "sdk_child"),
    ("retained_sdk_uids", "retained_sdk"),
    ("external_sdk_uids", "external_sdk"),
];

pub(crate) fn live<'a>(
    live: &Value,
    rows: impl IntoIterator<Item = &'a Value>,
    node: &str,
) -> Value {
    let mut state: HashMap<&str, Map<String, Value>> = HashMap::new();
    for (key, flag) in LIVE {
        for uid in live[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            state
                .entry(uid)
                .or_default()
                .insert(flag.into(), Value::Bool(true));
        }
    }
    let mut emitted = HashSet::new();
    let sessions = rows
        .into_iter()
        .filter_map(|row| {
            let uid = row["uid"].as_str()?;
            let flags = state.get(uid)?;
            if !emitted.insert(uid) {
                return None;
            }
            let mut result = address(row, node);
            result.as_object_mut()?.extend(flags.clone());
            if let Some(stamp) = live["started_at"].get(uid) {
                result["started_at"] = stamp.clone();
            }
            Some(result)
        })
        .collect::<Vec<_>>();
    let mut result = Value::Object(fields(
        live,
        &[
            "enabled",
            "known",
            "partial",
            "nodes",
            "errors",
            "remote_working",
            "draft_epoch",
            "draft_epochs",
        ],
    ));
    result["identity"] = json!("sid");
    result["sessions"] = json!(sessions);
    result
}

pub(crate) fn resolution(value: &mut Value) {
    if let Some(obj) = value.as_object_mut() {
        obj.remove("transfers");
    }
    for row in value["results"].as_array_mut().into_iter().flatten() {
        if let Some(obj) = row.as_object_mut() {
            obj.remove("requested");
            obj.remove("sid");
        }
        fn address(session: &mut Value) {
            if let Some(reference) = super::receipt::reference(session) {
                session["ref"] = json!(reference);
            }
            if let Some(map) = session.as_object_mut() {
                map.remove("uid");
            }
        }
        if let Some(session) = row.get_mut("session") {
            address(session);
        }
        for item in row
            .get_mut("alternatives")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            address(item);
        }
    }
    value["identity"] = json!("sid");
}
