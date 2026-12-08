//! Compact sidebar projections: child counts are cheap; child rows are opt-in.
use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

type OpenSids<'a> = HashMap<&'a str, HashSet<&'a str>>;
type OpenParents<'a> = HashMap<&'a str, OpenSids<'a>>;

fn is_open(open: &OpenParents<'_>, source: &str, sid: &str, node: &str) -> bool {
    open.get(source)
        .and_then(|by_sid| by_sid.get(sid))
        .is_some_and(|nodes| nodes.contains(node))
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct ExpandedParent {
    pub source: String,
    pub sid: String,
    #[serde(default)]
    pub node_id: String,
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

pub(crate) fn project(document: &mut Value, expanded: &[ExpandedParent], node_id: &str) {
    let Some(rows) = document["sessions"].as_array_mut() else {
        return;
    };
    let mut local_counts: HashMap<String, HashMap<String, usize>> = HashMap::new();
    let mut remote_counts = BTreeMap::new();
    for row in rows.iter() {
        if crate::metadata::nest_uid(row) != text(row, "uid") {
            continue;
        }
        let parent = &row["nest_parent"];
        let (source, sid, node) = (
            text(parent, "source"),
            text(parent, "sid"),
            text(parent, "node_id"),
        );
        if !source.is_empty() && !sid.is_empty() {
            if node.is_empty() || node == node_id {
                if let Some(by_sid) = local_counts.get_mut(source) {
                    if let Some(count) = by_sid.get_mut(sid) {
                        *count += 1;
                    } else {
                        by_sid.insert(sid.to_owned(), 1);
                    }
                } else {
                    local_counts
                        .entry(source.to_owned())
                        .or_default()
                        .insert(sid.to_owned(), 1);
                }
            } else {
                *remote_counts
                    .entry((
                        node.to_owned(),
                        source.to_owned(),
                        sid.to_owned(),
                        crate::metadata::ParentBinding::deserialize(&parent["binding"]).ok(),
                    ))
                    .or_insert(0usize) += 1;
            }
        }
    }
    let mut open_parents: OpenParents<'_> = HashMap::new();
    for parent in expanded {
        let wanted_node = if parent.node_id.is_empty() {
            node_id
        } else {
            parent.node_id.as_str()
        };
        open_parents
            .entry(parent.source.as_str())
            .or_default()
            .entry(parent.sid.as_str())
            .or_default()
            .insert(wanted_node);
    }
    let local_count = |source: &str, sid: &str| -> usize {
        local_counts
            .get(source)
            .and_then(|by_sid| by_sid.get(sid))
            .copied()
            .unwrap_or(0)
    };
    rows.retain_mut(|row| {
        let parent = &row["nest_parent"];
        if !text(parent, "sid").is_empty() {
            let node = if text(parent, "node_id").is_empty() {
                node_id
            } else {
                text(parent, "node_id")
            };
            if !is_open(
                &open_parents,
                text(parent, "source"),
                text(parent, "sid"),
                node,
            ) {
                return false;
            }
        }
        if !text(row, "agent_id").is_empty() {
            return false;
        }
        let source = text(row, "source");
        let sid = text(row, "sid");
        let mut count =
            local_count(source, sid) + row["agent_items"].as_array().map_or(0, Vec::len);
        if row["rewind_sid"].is_null() {
            for old in row["rewind_ancestors"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                count += local_count(source, old);
            }
        }
        let open = is_open(&open_parents, source, sid, node_id);
        row["child_count"] = json!(count);
        if !open && let Some(row) = row.as_object_mut() {
            row.remove("agent_items");
        }
        true
    });
    // A cross-node child contributes a count to its remote owner at the hub.
    document["child_counts"] = json!(
        remote_counts
            .into_iter()
            .map(|((node_id, source, sid, binding), count)| {
                let mut row =
                    json!({"node_id": node_id, "source": source, "sid": sid, "count": count});
                if let Some(binding) = binding {
                    row["binding"] = json!(binding);
                }
                row
            })
            .collect::<Vec<_>>()
    );
}
