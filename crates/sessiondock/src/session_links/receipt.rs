//! Project typed SessionDock receipt fields while preserving opaque provider and user data.
use crate::hub::namespace;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn scalar(k: &str) -> bool {
    matches!(
        k,
        "uid"
            | "session_uid"
            | "native_uid"
            | "source_uid"
            | "target_uid"
            | "parent_uid"
            | "child_uid"
            | "current_uid"
            | "stop_uid"
            | "from_uid"
            | "to_uid"
            | "predecessor_uid"
            | "launch_parent_uid"
            | "continuation_uid"
            | "continued_in"
    )
}
fn vector(k: &str) -> bool {
    matches!(
        k,
        "uids" | "selected_uids" | "member_uids" | "required_uids" | "members" | "updated"
    )
}
fn envelope(k: &str) -> bool {
    matches!(
        k,
        "session"
            | "sessions"
            | "parent"
            | "child"
            | "targets"
            | "receipt"
            | "target"
            | "meta"
            | "deleted"
            | "ancestors"
            | "descendants"
            | "submission"
            | "completion"
            | "entry"
            | "entries"
            | "alternatives"
            | "cascade_sessions"
            | "errors"
            | "predecessors"
            | "successors"
            | "request"
            | "operations"
            | "recent"
            | "nodes"
    )
}
pub(crate) fn route(sid: &str, node: Option<&str>, record: Option<&str>) -> String {
    if let Some(record) = record {
        let mut url = reqwest::Url::parse("http://localhost/").expect("static URL");
        let mut q = url.query_pairs_mut();
        q.append_pair("sid", sid).append_pair("record", record);
        if let Some(node) = node {
            q.append_pair("node", node);
        }
        drop(q);
        return format!("?{}", url.query().unwrap_or_default());
    }
    node.and_then(|n| namespace::qualify(n, sid, true).ok())
        .unwrap_or_else(|| sid.into())
}

pub(crate) fn reference(session: &Value) -> Option<String> {
    let sid = session["sid"].as_str()?;
    let node = namespace::split(session["uid"].as_str()?, true)
        .ok()
        .map(|(n, _)| n);
    Some(route(
        sid,
        node.as_deref(),
        session["record_required"]
            .as_bool()
            .unwrap_or(false)
            .then(|| session["record"].as_str())
            .flatten(),
    ))
}

/// The native result or trash manifest can identify a record even after it has
/// disappeared from the active inventory. Preserve selectors supplied by resolve.
pub(crate) fn scan(
    value: &Value,
    ids: &mut BTreeSet<String>,
    names: &mut BTreeMap<String, String>,
) {
    if let Some(rows) = value.as_array() {
        for row in rows {
            scan(row, ids, names);
        }
    }
    let Some(map) = value.as_object() else { return };
    if let Some(uid) = value["uid"].as_str()
        && let Some((source, _)) = uid.split_once(':')
    {
        let node = namespace::split(uid, true).ok().map(|(n, _)| n);
        if source == "tmux" {
            names.entry(uid.into()).or_insert_with(|| uid.into());
        } else if let Some(sid) = value["sid"]
            .as_str()
            .or_else(|| value["session_id"].as_str())
            .or_else(|| value["declared_sid"].as_str())
        {
            let qualified = if sid.starts_with(&format!("{source}:")) {
                sid.to_owned()
            } else {
                format!("{source}:{sid}")
            };
            let record = value["record_required"]
                .as_bool()
                .unwrap_or(value["path"].is_string())
                .then(|| value["record"].as_str().or_else(|| value["path"].as_str()))
                .flatten();
            names
                .entry(uid.into())
                .or_insert_with(|| route(&qualified, node.as_deref(), record));
        }
    }
    for (key, v) in map {
        if scalar(key) {
            if let Some(uid) = v.as_str() {
                ids.insert(uid.into());
            }
        } else if vector(key) {
            for item in v.as_array().into_iter().flatten() {
                if let Some(uid) = item.as_str() {
                    ids.insert(uid.into());
                } else {
                    scan(item, ids, names);
                }
            }
        } else if envelope(key) {
            scan(v, ids, names);
        }
    }
}
pub(crate) fn output(value: &mut Value, names: &BTreeMap<String, String>) {
    if let Some(rows) = value.as_array_mut() {
        for row in rows {
            output(row, names);
        }
    }
    let Some(map) = value.as_object_mut() else {
        return;
    };
    for key in map.keys().cloned().collect::<Vec<_>>() {
        if scalar(&key) {
            let raw = map.remove(&key).expect("existing key");
            let name = raw.as_str().and_then(|id| names.get(id));
            if key == "uid" && raw.as_str().is_some_and(|v| v.starts_with("tmux:")) {
                map.insert("launch_ref".into(), raw);
            } else {
                let dest = if key == "continued_in" {
                    "continued_in".into()
                } else {
                    key.replace("uid", "sid")
                };
                map.entry(dest).or_insert_with(|| json!(name));
            }
        } else if vector(&key) && map[&key].is_array() {
            let mut values = map.remove(&key).expect("existing key");
            for item in values.as_array_mut().expect("array") {
                if let Some(id) = item.as_str() {
                    *item = json!(names.get(id));
                } else {
                    output(item, names);
                }
            }
            map.insert(key.replace("uids", "sids"), values);
        } else if envelope(&key) {
            output(map.get_mut(&key).expect("existing key"), names);
        }
    }
}
