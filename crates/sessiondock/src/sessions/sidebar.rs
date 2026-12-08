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

#[derive(Clone)]
struct RowNestParent {
    source: Box<str>,
    sid: Box<str>,
    node_id: Box<str>,
    binding: Option<crate::metadata::ParentBinding>,
}

#[derive(Clone)]
pub(crate) struct RowSidebar {
    source: Box<str>,
    sid: Box<str>,
    has_agent_id: bool,
    is_nest_representative: bool,
    nest_parent: Option<Box<RowNestParent>>,
    agent_items_len: usize,
    rewind_sid_is_null: bool,
    rewind_ancestors: Box<[Box<str>]>,
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

impl RowSidebar {
    pub(crate) fn from_wire_row(row: &Value) -> Self {
        let parent = &row["nest_parent"];
        let parent_sid = text(parent, "sid");
        let nest_parent = (!parent_sid.is_empty()).then(|| {
            Box::new(RowNestParent {
                source: Box::from(text(parent, "source")),
                sid: Box::from(parent_sid),
                node_id: Box::from(text(parent, "node_id")),
                binding: crate::metadata::ParentBinding::deserialize(&parent["binding"]).ok(),
            })
        });
        let rewind_ancestors = row
            .get("rewind_ancestors")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(Box::from)
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            source: Box::from(text(row, "source")),
            sid: Box::from(text(row, "sid")),
            has_agent_id: !text(row, "agent_id").is_empty(),
            is_nest_representative: crate::metadata::nest_uid(row) == text(row, "uid"),
            nest_parent,
            agent_items_len: row
                .get("agent_items")
                .and_then(Value::as_array)
                .map_or(0, Vec::len),
            rewind_sid_is_null: row.get("rewind_sid").is_none_or(Value::is_null),
            rewind_ancestors,
        }
    }
}

pub(crate) struct ProjectedRow {
    pub pos: usize,
    pub open: bool,
    pub child_count: usize,
}

pub(crate) struct SidebarPlan {
    pub retained: Vec<ProjectedRow>,
    pub child_counts: Value,
}

type RemoteCountKey<'a> = (
    &'a str,
    &'a str,
    &'a str,
    Option<&'a crate::metadata::ParentBinding>,
);

pub(crate) fn plan<'a>(
    rows: impl Clone + Iterator<Item = (usize, &'a RowSidebar)>,
    expanded: &[ExpandedParent],
    node_id: &str,
) -> SidebarPlan {
    let mut local_counts: HashMap<(&'a str, &'a str), usize> = HashMap::new();
    let mut remote_counts: BTreeMap<RemoteCountKey<'a>, usize> = BTreeMap::new();
    for (_, row) in rows.clone() {
        if !row.is_nest_representative {
            continue;
        }
        let Some(parent) = row.nest_parent.as_deref() else {
            continue;
        };
        let source = parent.source.as_ref();
        let sid = parent.sid.as_ref();
        let node = parent.node_id.as_ref();
        if !source.is_empty() && !sid.is_empty() {
            if node.is_empty() || node == node_id {
                *local_counts.entry((source, sid)).or_insert(0) += 1;
            } else {
                *remote_counts
                    .entry((node, source, sid, parent.binding.as_ref()))
                    .or_insert(0) += 1;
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
    let local_count = |source: &'a str, sid: &'a str| -> usize {
        local_counts.get(&(source, sid)).copied().unwrap_or(0)
    };
    let (_, upper) = rows.size_hint();
    let mut retained = Vec::with_capacity(upper.unwrap_or(0));
    for (pos, row) in rows {
        if let Some(parent) = row.nest_parent.as_deref() {
            let node = if parent.node_id.is_empty() {
                node_id
            } else {
                parent.node_id.as_ref()
            };
            if !is_open(&open_parents, &parent.source, &parent.sid, node) {
                continue;
            }
        }
        if row.has_agent_id {
            continue;
        }
        let source: &'a str = &row.source;
        let sid: &'a str = &row.sid;
        let mut child_count = local_count(source, sid) + row.agent_items_len;
        if row.rewind_sid_is_null {
            for old in &row.rewind_ancestors {
                child_count += local_count(source, old);
            }
        }
        let open = is_open(&open_parents, source, sid, node_id);
        retained.push(ProjectedRow {
            pos,
            open,
            child_count,
        });
    }
    // A cross-node child contributes a count to its remote owner at the hub.
    let child_counts = json!(
        remote_counts
            .into_iter()
            .map(|((remote_node, source, sid, binding), count)| {
                let mut row = json!({
                    "node_id": remote_node,
                    "source": source,
                    "sid": sid,
                    "count": count,
                });
                if let Some(binding) = binding {
                    row["binding"] = json!(binding);
                }
                row
            })
            .collect::<Vec<_>>()
    );
    SidebarPlan {
        retained,
        child_counts,
    }
}
