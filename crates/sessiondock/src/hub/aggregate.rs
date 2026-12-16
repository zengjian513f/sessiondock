//! Hub aggregation (`hub.py` `HubHandler.selected/aggregate/search_aggregate/
//! bulk_delete/bulk_fork_visibility/purge_all`, 597–880): the five read
//! routes merged across the selected nodes, the NDJSON search stream, and the
//! three writes that fan out per machine. Every node answer already carries
//! the wire namespace (the registry applies `namespace::public_payload`);
//! this module only merges, sorts, signs and reports.
//!
//! Nothing here binds a listener: H4 turns `AggregateError` into a 400
//! `{"error": …}` and `search_stream` into a `application/x-ndjson` body.

mod search;
mod sessions;
mod term_live;
mod writes;

use std::{collections::HashMap, fmt, sync::Arc};

use futures_util::StreamExt;
use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use super::{
    client::Client,
    namespace::{NamespaceError, truthy},
    registry::{Fetched, Node, Registry, SessionRows},
};

pub use search::{HEARTBEAT, search, search_bytes, search_stream};
pub(super) use sessions::canonical_sorted_json_bytes;
pub use sessions::{observed_sessions, sessions};
pub(crate) use sessions::{observed_sessions_prepared, observed_ui_sessions};
pub use term_live::{
    TRASH_DIR, live, observed_live, observed_live_bytes, observed_term_list, trash_bytes,
};
pub(crate) use term_live::{observed_term_list_prepared, sid_live};
pub use writes::{delete, fork_visibility, purge_all};

/// Nodes queried at once (`ThreadPoolExecutor(max_workers=min(16, n))`).
pub const FAN_OUT: usize = 16;
/// Query keys the browser addresses to the hub, never forwarded to nodes.
const HUB_KEYS: [&str; 4] = ["nodes", "sig", "progress", "online_only"];

/// Browser query pairs in wire order (`parse_qs(keep_blank_values=True)`).
pub type Params = [(String, String)];

/// Rejected input (400 `{"error": text}`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AggregateError(pub String);

impl AggregateError {
    pub fn message(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AggregateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AggregateError {}

impl From<NamespaceError> for AggregateError {
    fn from(error: NamespaceError) -> Self {
        Self(error.message().to_string())
    }
}

fn invalid(message: &str) -> AggregateError {
    AggregateError(message.to_string())
}

/// First value of `key` (`query.get(key, [""])[0]`).
pub fn first<'a>(query: &'a Params, key: &str) -> Option<&'a str> {
    query
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

/// `progress=1` asks for the NDJSON search stream instead of one JSON body.
pub fn progress_requested(query: &Params) -> bool {
    first(query, "progress") == Some("1")
}

/// `HubHandler.selected`: the enabled nodes, or those named by `?nodes=a,b`
/// (registry order; an empty list selects nothing). Unknown or disabled ids
/// are rejected.
pub fn selected(registry: &Registry, query: &Params) -> Result<Vec<Node>, AggregateError> {
    let nodes = registry.all();
    let online =
        |node: &Node| first(query, "online_only") != Some("1") || !registry.offline(&node.id);
    let Some(ids) = first(query, "nodes") else {
        return Ok(nodes.into_iter().filter(online).collect());
    };
    let wanted: Vec<&str> = ids.split(',').filter(|id| !id.is_empty()).collect();
    if wanted
        .iter()
        .any(|id| !nodes.iter().any(|node| node.id == *id))
    {
        return Err(invalid("筛选包含未注册的机器"));
    }
    Ok(nodes
        .into_iter()
        .filter(|node| wanted.contains(&node.id.as_str()) && online(node))
        .collect())
}

/// The query forwarded to nodes: hub keys dropped, values grouped per key in
/// first-appearance order like `urlencode(parse_qs(...), doseq=True)`.
pub fn upstream(query: &Params) -> Vec<(String, String)> {
    let mut grouped: IndexMap<&str, Vec<&str>> = IndexMap::new();
    for (key, value) in query {
        if !HUB_KEYS.contains(&key.as_str()) {
            grouped
                .entry(key.as_str())
                .or_default()
                .push(value.as_str());
        }
    }
    grouped
        .into_iter()
        .flat_map(|(key, values)| {
            values
                .into_iter()
                .map(move |value| (key.to_string(), value.to_string()))
        })
        .collect()
}

/// One node's answer to an aggregate query.
#[derive(Clone, Debug, PartialEq)]
struct Answer {
    node: Node,
    data: Arc<Value>,
    failure: Option<Value>,
    cache_gen: Option<u64>,
    session_rows: Option<SessionRows>,
}

impl Answer {
    fn ok(&self) -> bool {
        self.failure.is_none()
    }

    fn rows(&self, key: &str) -> Vec<Value> {
        self.data
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }

    fn flag(&self, key: &str) -> bool {
        self.data.get(key).is_some_and(truthy)
    }
}

/// Node replies from one successful UI observation. Pages acknowledging its
/// event can reuse the same immutable replies for a matching read.
pub struct Observation {
    replies: HashMap<&'static str, Vec<Answer>>,
    offline: HashMap<String, (usize, Node, bool)>,
}

impl Observation {
    pub async fn collect(registry: &Registry, client: &Client) -> Self {
        let nodes = registry.all();
        let (sessions, live, term) = tokio::join!(
            gather(registry, client, nodes.clone(), "/api/sessions", &[]),
            gather(registry, client, nodes.clone(), "/api/live", &[]),
            gather(registry, client, nodes.clone(), "/api/term/list", &[]),
        );
        Self {
            replies: HashMap::from([
                ("/api/sessions", sessions),
                ("/api/live", live),
                ("/api/term/list", term),
            ]),
            offline: nodes
                .into_iter()
                .enumerate()
                .map(|(position, node)| {
                    let down = registry.offline(&node.id);
                    (node.id.clone(), (position, node, down))
                })
                .collect(),
        }
    }
}

async fn observed_gather(
    registry: &Registry,
    client: &Client,
    nodes: Vec<Node>,
    path: &str,
    query: &Params,
    observation: Option<&Observation>,
) -> Vec<Answer> {
    // Both endpoints apply project scope using the rows' cwd alone. The Hub
    // can project its observed full reply exactly as a node would. Other
    // upstream parameters (including force and lazy children) require a read.
    let project_only = matches!(path, "/api/sessions" | "/api/term/list")
        && matches!(query, [(key, value)] if key == "project"
            && crate::project_scope::ProjectScope::parse(value).is_some());
    if (query.is_empty() || project_only)
        && let Some(observed) = observation
        && let Some(replies) = observed.replies.get(path)
    {
        let matching: Option<Vec<_>> = nodes
            .iter()
            .map(|node| {
                let (position, known, down) = observed.offline.get(&node.id)?;
                if known != node || *down != registry.offline(&node.id) {
                    return None;
                }
                replies.get(*position).cloned()
            })
            .collect();
        if let Some(replies) = matching {
            return replies;
        }
    }
    gather(registry, client, nodes, path, query).await
}

/// Query every selected node at once, answers in selection order.
async fn gather(
    registry: &Registry,
    client: &Client,
    nodes: Vec<Node>,
    path: &str,
    query: &Params,
) -> Vec<Answer> {
    futures_util::stream::iter(nodes)
        .map(|node| async move {
            let (Fetched { data, failure }, cache_gen, session_rows) = registry
                .fetch_with_gen(client, &node, path, query, None)
                .await;
            Answer {
                node,
                data,
                failure,
                cache_gen,
                session_rows,
            }
        })
        .buffered(FAN_OUT)
        .collect()
        .await
}

/// `{"errors", "partial", "nodes"}` — the start of every aggregate body.
fn envelope(nodes: Vec<Value>, answers: &[Answer]) -> Map<String, Value> {
    let errors: Vec<Value> = answers
        .iter()
        .filter_map(|answer| answer.failure.clone())
        .collect();
    let partial = !errors.is_empty();
    let mut result = Map::new();
    result.insert("errors".into(), Value::Array(errors));
    result.insert("partial".into(), Value::Bool(partial));
    result.insert("nodes".into(), Value::Array(nodes));
    result
}

/// Sum over JSON numbers: an integer while every term is one,
/// a float otherwise; missing or non-numeric terms count as 0.
fn sum<'a>(values: impl Iterator<Item = Option<&'a Value>>) -> Value {
    let mut integer: i64 = 0;
    let mut float: f64 = 0.0;
    let mut is_float = false;
    for value in values.flatten() {
        if let Some(number) = value.as_i64() {
            integer = integer.saturating_add(number);
            float += number as f64;
        } else if let Some(number) = value.as_f64() {
            is_float = true;
            float += number;
        }
    }
    if is_float {
        json!(float)
    } else {
        json!(integer)
    }
}
