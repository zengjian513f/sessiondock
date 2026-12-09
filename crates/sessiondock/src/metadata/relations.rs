//! Work handoffs between top-level sessions. Native parent/fork semantics stay separate.
use std::{
    borrow::Borrow,
    collections::{BTreeSet, HashMap, VecDeque},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Predecessor {
    /// Exact local record UID, deliberately not a namespace-rewritten `uid` field.
    pub session_uid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub sid: String,
    #[serde(default = "continues")]
    pub kind: String,
    #[serde(default = "confirmed")]
    pub status: String,
    #[serde(default)]
    pub artifact: String,
    #[serde(default)]
    pub evidence: String,
}
fn continues() -> String {
    "continues".into()
}
fn confirmed() -> String {
    "confirmed".into()
}

pub fn top_level(row: &Value) -> bool {
    row["pending"] != true
        && row["source"] != "shell"
        && !row["agent_id"].as_str().is_some_and(|s| !s.is_empty())
        && !row["nest_parent"].is_object()
}

pub fn descriptor(row: &Value, owner: &Value) -> Predecessor {
    let uid = row["uid"].as_str().unwrap_or("");
    let session_uid = crate::hub::namespace::split(uid, true)
        .map(|(_, uid)| uid)
        .unwrap_or_else(|_| uid.into());
    Predecessor {
        session_uid,
        node_id: (row["node_id"] != owner["node_id"])
            .then(|| row["node_id"].as_str().unwrap_or("").to_owned()),
        title: row["title"].as_str().unwrap_or("").into(),
        source: row["source"].as_str().unwrap_or("").into(),
        sid: row["sid"].as_str().unwrap_or("").into(),
        kind: continues(),
        status: confirmed(),
        ..Default::default()
    }
}

pub fn resolve(owner: &Value, relation: &Predecessor) -> String {
    let node = relation
        .node_id
        .as_deref()
        .or_else(|| owner["node_id"].as_str())
        .unwrap_or("");
    if node.is_empty() {
        return relation.session_uid.clone();
    }
    crate::hub::namespace::qualify(node, &relation.session_uid, true).unwrap_or_default()
}

/// Reverse adjacency is derived, so an edge has exactly one durable writer.
pub fn decorate(rows: &mut [Value]) {
    let has_edges = rows.iter().any(|row| {
        top_level(row)
            && row["predecessors"]
                .as_array()
                .is_some_and(|edges| !edges.is_empty())
    });
    let mut reverse: HashMap<String, Vec<Predecessor>> = HashMap::new();
    if has_edges {
        let known: HashMap<&str, &Value> = rows
            .iter()
            .map(|r| (r["uid"].as_str().unwrap_or(""), r))
            .collect();
        for owner in rows.iter().filter(|row| top_level(row)) {
            for raw in owner["predecessors"].as_array().into_iter().flatten() {
                let Ok(edge) = Predecessor::deserialize(raw) else {
                    continue;
                };
                let uid = resolve(owner, &edge);
                if let Some(source) = known.get(uid.as_str()).filter(|row| top_level(row)) {
                    let mut back = descriptor(owner, source);
                    back.kind = edge.kind;
                    back.status = edge.status;
                    back.artifact = edge.artifact;
                    back.evidence = edge.evidence;
                    reverse.entry(uid).or_default().push(back);
                }
            }
        }
    }
    for row in rows {
        row["successors"] = if reverse.is_empty() {
            Value::Array(Vec::new())
        } else {
            reverse
                .remove(row["uid"].as_str().unwrap_or(""))
                .map_or_else(|| Value::Array(Vec::new()), |items| json!(items))
        };
        if !row["predecessors"].is_array() {
            row["predecessors"] = Value::Array(Vec::new());
        }
        row["relations_top_level"] = Value::Bool(top_level(row));
    }
}

pub fn info(inventory: &Value, uid: &str) -> Option<Value> {
    let rows = inventory["sessions"].as_array()?;
    info_rows(
        rows,
        inventory["partial"].as_bool().unwrap_or(false),
        inventory.get("errors"),
        uid,
    )
}

pub fn info_rows<'a, R>(
    rows: &'a [R],
    partial: bool,
    errors: Option<&Value>,
    uid: &str,
) -> Option<Value>
where
    R: Borrow<Value>,
{
    let known: HashMap<&'a str, &'a Value> = rows
        .iter()
        .filter_map(|item| {
            let row = item.borrow();
            Some((row["uid"].as_str()?, row))
        })
        .collect();
    let &target = known.get(uid)?;
    // Use record-qualified links only for a historical generation or an
    // independent copy. The ordinary info link should survive a later rewind.
    let key = |r: &'a Value| {
        (
            r["node_id"].as_str().unwrap_or(""),
            r["source"].as_str().unwrap_or(""),
            r["sid"].as_str().unwrap_or(""),
        )
    };
    let mut active = HashMap::<(&'a str, &'a str, &'a str), usize>::with_capacity(rows.len());
    let mut has_edges = false;
    for item in rows {
        let r = item.borrow();
        if r["continued_in"].is_null() {
            *active.entry(key(r)).or_default() += 1;
        }
        if !has_edges
            && top_level(r)
            && r["predecessors"]
                .as_array()
                .is_some_and(|edges| !edges.is_empty())
        {
            has_edges = true;
        }
    }
    let needs_record = |r: &'a Value| {
        r["continued_in"].is_string()
            || r["rewind_sid"].is_string()
            || active.get(&key(r)).is_some_and(|&n| n > 1)
    };
    let mut reverse: HashMap<String, Vec<Predecessor>> = HashMap::new();
    if has_edges {
        for item in rows {
            let owner = item.borrow();
            if !top_level(owner) {
                continue;
            }
            for raw in owner["predecessors"].as_array().into_iter().flatten() {
                let Ok(edge) = Predecessor::deserialize(raw) else {
                    continue;
                };
                let resolved = resolve(owner, &edge);
                if let Some(source) = known
                    .get(resolved.as_str())
                    .copied()
                    .filter(|row| top_level(row))
                {
                    let mut back = descriptor(owner, source);
                    back.kind = edge.kind;
                    back.status = edge.status;
                    back.artifact = edge.artifact;
                    back.evidence = edge.evidence;
                    reverse.entry(resolved).or_default().push(back);
                }
            }
        }
    }
    let make_entry = |owner: &'a Value, edge: &Predecessor, distance: usize| -> Value {
        let resolved = resolve(owner, edge);
        let found = known
            .get(resolved.as_str())
            .copied()
            .filter(|row| top_level(row));
        let mut value = json!(edge);
        value["uid"] = json!(resolved);
        value["available"] = json!(found.is_some_and(|row| row["stale"] != true));
        value["distance"] = json!(distance);
        if let Some(row) = found {
            for field in [
                "title",
                "source",
                "sid",
                "path",
                "record_required",
                "cwd",
                "node_id",
                "node_name",
                "created",
                "updated",
            ] {
                if let Some(v) = row.get(field) {
                    value[field] = v.clone();
                }
            }
            if needs_record(row) {
                value["record_required"] = json!(true);
            }
        }
        value
    };
    let walk = |forward: bool, recursive: bool| -> Vec<Value> {
        let mut seen = BTreeSet::from([uid.to_owned()]);
        let mut queue = VecDeque::from([(target, 1usize, false)]);
        let mut output = Vec::new();
        while let Some((owner, distance, uncertain)) = queue.pop_front() {
            if !top_level(owner) {
                continue;
            }
            let mut push_edge = |edge: &Predecessor| {
                let target_uid = resolve(owner, edge);
                if !seen.insert(target_uid.clone()) {
                    return;
                }
                let mut item = make_entry(owner, edge, distance);
                let next_uncertain = uncertain || edge.status == "candidate";
                item["path_status"] = json!(if next_uncertain {
                    "candidate"
                } else {
                    "confirmed"
                });
                if recursive && let Some(&next) = known.get(target_uid.as_str()) {
                    queue.push_back((next, distance + 1, next_uncertain));
                }
                output.push(item);
            };
            if forward {
                let owner_uid = owner["uid"].as_str().unwrap_or("");
                if let Some(edges) = reverse.get(owner_uid) {
                    for edge in edges {
                        push_edge(edge);
                    }
                }
            } else {
                for raw in owner["predecessors"].as_array().into_iter().flatten() {
                    if let Ok(edge) = Predecessor::deserialize(raw) {
                        push_edge(&edge);
                    }
                }
            }
        }
        output
    };
    let predecessors = walk(false, false);
    let successors = walk(true, false);
    let ancestors = walk(false, true);
    let descendants = walk(true, true);
    let mut session = target.clone();
    if needs_record(target) {
        session["record_required"] = json!(true);
    }
    session["successors"] = reverse
        .remove(uid)
        .map_or_else(|| Value::Array(Vec::new()), |items| json!(items));
    if !session["predecessors"].is_array() {
        session["predecessors"] = Value::Array(Vec::new());
    }
    session["relations_top_level"] = Value::Bool(top_level(&session));
    Some(json!({
        "session": session,
        "predecessors": predecessors,
        "successors": successors,
        "ancestors": ancestors,
        "descendants": descendants,
        "partial": partial,
        "errors": errors.cloned().unwrap_or_else(|| json!([])),
    }))
}
