//! Hub aggregation (`hub.py` `HubHandler.selected/aggregate/search_aggregate/
//! bulk_delete/bulk_fork_visibility/purge_all`, 597–880): the five read
//! routes merged across the selected nodes, the NDJSON search stream, and the
//! three writes that fan out per machine. Every node answer already carries
//! the wire namespace (the registry applies `namespace::public_payload`);
//! this module only merges, sorts, signs and reports.
//!
//! Nothing here binds a listener: H4 turns `AggregateError` into a 400
//! `{"error": …}` and `search_stream` into a `application/x-ndjson` body.

use std::{
    collections::HashMap,
    fmt, io,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use futures_util::{Stream, StreamExt};
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{Semaphore, mpsc};

use super::{
    client::Client,
    namespace::{self, NamespaceError, truthy},
    nest::relocate_payload,
    registry::{
        Fetched, MergedSessions, MergedTermList, Node, Registry, SearchEvent, SessionsAggLookup,
        SessionsSlotKey, TermListAggLookup, TermListAnswerKey,
    },
};

/// Nodes queried at once (`ThreadPoolExecutor(max_workers=min(16, n))`).
pub const FAN_OUT: usize = 16;
/// A search stream emits `{"type":"heartbeat"}` after this long without a
/// node event so browsers and proxies keep the connection open.
pub const HEARTBEAT: Duration = Duration::from_secs(1);
/// Query keys the browser addresses to the hub, never forwarded to nodes.
const HUB_KEYS: [&str; 4] = ["nodes", "sig", "progress", "online_only"];
const REQUEST_FAILED: &str = "机器请求失败，请核对结果";
pub const TRASH_DIR: &str = "所选机器的本地回收站";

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
            let (Fetched { data, failure }, cache_gen) = registry
                .fetch_with_gen(client, &node, path, query, None)
                .await;
            Answer {
                node,
                data,
                failure,
                cache_gen,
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

/// Rows across nodes in the hub's order: newest `updated` first, ties by
/// uid descending (`sort(key=(updated, uid), reverse=True)`).
fn merged_rows(answers: &[Answer], key: &str) -> Vec<Value> {
    let slices: Vec<&[Value]> = answers
        .iter()
        .filter_map(|answer| {
            answer
                .data
                .get(key)
                .and_then(Value::as_array)
                .map(Vec::as_slice)
        })
        .collect();
    let total: usize = slices.iter().map(|rows| rows.len()).sum();
    let mut keyed: Vec<(&str, &str, &Value)> = Vec::with_capacity(total);
    for rows in slices {
        for row in rows {
            let updated = row.get("updated").and_then(Value::as_str).unwrap_or("");
            let uid = row.get("uid").and_then(Value::as_str).unwrap_or("");
            keyed.push((updated, uid, row));
        }
    }
    keyed.sort_by(|a, b| (b.0, b.1).cmp(&(a.0, a.1)));
    keyed.into_iter().map(|(_, _, row)| row.clone()).collect()
}

/// `sessions`/`results` plus `truncated`, `truncated_nodes`, `total_pool`.
fn merge_rows(result: &mut Map<String, Value>, answers: &[Answer], key: &str) {
    result.insert(key.into(), Value::Array(merged_rows(answers, key)));
    result.insert(
        "truncated".into(),
        Value::Bool(answers.iter().any(|answer| answer.flag("truncated"))),
    );
    result.insert(
        "truncated_nodes".into(),
        Value::Array(
            answers
                .iter()
                .filter(|answer| answer.flag("truncated"))
                .map(|answer| Value::String(answer.node.id.clone()))
                .collect(),
        ),
    );
    result.insert(
        "total_pool".into(),
        sum(answers.iter().map(|answer| answer.data.get("total_pool"))),
    );
}

/// `GET /api/sessions`: merged rows signed with `sig`; when the browser's
/// `?sig=` still matches, only `{unchanged, sig, nodes, errors}` goes back.
pub async fn sessions(
    registry: &Registry,
    client: &Client,
    query: &Params,
) -> Result<Value, AggregateError> {
    observed_sessions(registry, client, query, None).await
}

struct PreparedSessions {
    answers: Vec<Answer>,
    upstream_query: Vec<(String, String)>,
    nesting_rev: u64,
    move_records: Option<Arc<[crate::session_links::Record]>>,
    nodes: Vec<Value>,
    known: String,
}

async fn prepare_sessions(
    registry: &Registry,
    client: &Client,
    query: &Params,
    observation: Option<&Observation>,
) -> Result<PreparedSessions, AggregateError> {
    let nodes = selected(registry, query)?;
    let upstream_query = upstream(query);
    let mut answers = observed_gather(
        registry,
        client,
        nodes,
        "/api/sessions",
        &upstream_query,
        observation,
    )
    .await;
    // Older nodes can ignore the scoped parameter during a rolling upgrade.
    if let Some(project) =
        first(query, "project").and_then(crate::project_scope::ProjectScope::parse)
    {
        for answer in &mut answers {
            if let Some(filtered) = project.filtered_reply(&answer.data, &["sessions"]) {
                answer.data = Arc::new(filtered);
            }
        }
    }
    let (nesting_rev, move_records) = registry.nesting_snapshot();
    let nodes = registry.public();
    let known = first(query, "sig").unwrap_or("").to_owned();
    Ok(PreparedSessions {
        answers,
        upstream_query,
        nesting_rev,
        move_records,
        nodes,
        known,
    })
}

pub async fn observed_sessions(
    registry: &Registry,
    client: &Client,
    query: &Params,
    observation: Option<&Observation>,
) -> Result<Value, AggregateError> {
    let PreparedSessions {
        mut answers,
        upstream_query,
        nesting_rev,
        move_records,
        nodes,
        known,
    } = prepare_sessions(registry, client, query, observation).await?;

    if let Some(node_gens) = answers
        .iter()
        .map(|a| a.cache_gen)
        .collect::<Option<Vec<u64>>>()
    {
        let slot_key = SessionsSlotKey {
            node_ids: answers.iter().map(|a| a.node.id.clone()).collect(),
            upstream_query: upstream_query
                .iter()
                .filter(|(k, _)| k != "force")
                .cloned()
                .collect(),
        };
        let errors: Vec<Value> = answers
            .iter()
            .filter_map(|answer| answer.failure.clone())
            .collect();
        let reduced_nodes = reduce_nodes(&nodes);
        match registry.lookup_sessions_agg(
            &slot_key,
            &node_gens,
            nesting_rev,
            &reduced_nodes,
            &errors,
        ) {
            SessionsAggLookup::Full { merged, sig, .. } => {
                if known == sig {
                    return Ok(json!({
                        "unchanged": true, "sig": sig,
                        "nodes": nodes, "errors": errors,
                    }));
                }
                return client
                    .work(move || full_sessions_value(nodes, errors, &merged, sig))
                    .await
                    .map_err(|_| invalid("Hub 聚合任务失败"));
            }
            SessionsAggLookup::MergedOnly(merged) => {
                let reduced_for_sig = reduced_nodes.clone();
                let errors_for_cache = errors.clone();
                let (body, sig) = client
                    .work(move || {
                        let sig = sessions_signature(&reduced_for_sig, &errors, &merged);
                        let body = if known == sig {
                            json!({
                                "unchanged": true, "sig": sig,
                                "nodes": nodes, "errors": errors,
                            })
                        } else {
                            full_sessions_value(nodes, errors, &merged, sig.clone())
                        };
                        (body, sig)
                    })
                    .await
                    .map_err(|_| invalid("Hub 聚合任务失败"))?;
                registry.store_sessions_agg_sig(
                    &slot_key,
                    &node_gens,
                    nesting_rev,
                    reduced_nodes,
                    errors_for_cache,
                    sig,
                    None,
                );
                return Ok(body);
            }
            SessionsAggLookup::Miss => {
                for answer in &mut answers {
                    Registry::relocate_nesting_with_records(
                        &mut answer.data,
                        &answer.node.id,
                        move_records.as_deref(),
                    );
                }
                let reduced_for_sig = reduced_nodes.clone();
                let errors_for_cache = errors.clone();
                let (body, merged, sig) = client
                    .work(move || {
                        let merged = Arc::new(build_merged_sessions(&answers));
                        let sig = sessions_signature(&reduced_for_sig, &errors, &merged);
                        let body = if known == sig {
                            json!({
                                "unchanged": true, "sig": sig,
                                "nodes": nodes, "errors": errors,
                            })
                        } else {
                            full_sessions_value(nodes, errors, &merged, sig.clone())
                        };
                        (body, merged, sig)
                    })
                    .await
                    .map_err(|_| invalid("Hub 聚合任务失败"))?;
                registry.store_sessions_agg(
                    slot_key,
                    node_gens,
                    nesting_rev,
                    merged,
                    reduced_nodes,
                    errors_for_cache,
                    sig,
                    None,
                );
                return Ok(body);
            }
        }
    }

    for answer in &mut answers {
        Registry::relocate_nesting_with_records(
            &mut answer.data,
            &answer.node.id,
            move_records.as_deref(),
        );
    }
    client
        .work(move || sessions_body(nodes, &answers, &known))
        .await
        .map_err(|_| invalid("Hub 聚合任务失败"))
}

pub async fn observed_sessions_bytes(
    registry: &Registry,
    client: &Client,
    query: &Params,
    observation: Option<&Observation>,
) -> Result<axum::body::Bytes, AggregateError> {
    observed_sessions_prepared(registry, client, query, observation)
        .await
        .map(|(bytes, _)| bytes)
}

pub(crate) async fn observed_sessions_prepared(
    registry: &Registry,
    client: &Client,
    query: &Params,
    observation: Option<&Observation>,
) -> Result<(axum::body::Bytes, Option<crate::list_sync::PreparedList>), AggregateError> {
    let PreparedSessions {
        mut answers,
        upstream_query,
        nesting_rev,
        move_records,
        nodes,
        known,
    } = prepare_sessions(registry, client, query, observation).await?;

    if let Some(node_gens) = answers
        .iter()
        .map(|a| a.cache_gen)
        .collect::<Option<Vec<u64>>>()
    {
        let slot_key = SessionsSlotKey {
            node_ids: answers.iter().map(|a| a.node.id.clone()).collect(),
            upstream_query: upstream_query
                .iter()
                .filter(|(k, _)| k != "force")
                .cloned()
                .collect(),
        };
        let errors: Vec<Value> = answers
            .iter()
            .filter_map(|answer| answer.failure.clone())
            .collect();
        let reduced_nodes = reduce_nodes(&nodes);
        match registry.lookup_sessions_agg(
            &slot_key,
            &node_gens,
            nesting_rev,
            &reduced_nodes,
            &errors,
        ) {
            SessionsAggLookup::Full {
                merged,
                sig,
                full_bytes,
            } => {
                if known == sig {
                    return Ok((encode_unchanged_envelope(&sig, &nodes, &errors), None));
                }
                let prepared = sessions_prepared_list(&nodes, &errors, &merged, &sig);
                if let Some((cached_nodes, cached_bytes)) = full_bytes
                    && cached_nodes == nodes
                {
                    return Ok((cached_bytes, Some(prepared)));
                }
                let bytes = encode_sessions_envelope(&nodes, &errors, &merged, &sig);
                registry.store_sessions_agg_bytes(
                    &slot_key,
                    &node_gens,
                    nesting_rev,
                    &errors,
                    &sig,
                    nodes,
                    bytes.clone(),
                );
                return Ok((bytes, Some(prepared)));
            }
            SessionsAggLookup::MergedOnly(merged) => {
                let reduced_for_sig = reduced_nodes.clone();
                let errors_for_cache = errors.clone();
                let (bytes, prepared, sig, cached) = client
                    .work(move || {
                        let sig = sessions_signature(&reduced_for_sig, &errors, &merged);
                        if known == sig {
                            (
                                encode_unchanged_envelope(&sig, &nodes, &errors),
                                None,
                                sig,
                                None,
                            )
                        } else {
                            let prepared = sessions_prepared_list(&nodes, &errors, &merged, &sig);
                            let bytes = encode_sessions_envelope(&nodes, &errors, &merged, &sig);
                            let cached = Some((nodes, bytes.clone()));
                            (bytes, Some(prepared), sig, cached)
                        }
                    })
                    .await
                    .map_err(|_| invalid("Hub 聚合任务失败"))?;
                registry.store_sessions_agg_sig(
                    &slot_key,
                    &node_gens,
                    nesting_rev,
                    reduced_nodes,
                    errors_for_cache,
                    sig,
                    cached,
                );
                return Ok((bytes, prepared));
            }
            SessionsAggLookup::Miss => {
                for answer in &mut answers {
                    Registry::relocate_nesting_with_records(
                        &mut answer.data,
                        &answer.node.id,
                        move_records.as_deref(),
                    );
                }
                let reduced_for_sig = reduced_nodes.clone();
                let errors_for_cache = errors.clone();
                let (bytes, prepared, merged, sig, cached) = client
                    .work(move || {
                        let merged = Arc::new(build_merged_sessions(&answers));
                        let sig = sessions_signature(&reduced_for_sig, &errors, &merged);
                        if known == sig {
                            (
                                encode_unchanged_envelope(&sig, &nodes, &errors),
                                None,
                                merged,
                                sig,
                                None,
                            )
                        } else {
                            let prepared = sessions_prepared_list(&nodes, &errors, &merged, &sig);
                            let bytes = encode_sessions_envelope(&nodes, &errors, &merged, &sig);
                            let cached = Some((nodes, bytes.clone()));
                            (bytes, Some(prepared), merged, sig, cached)
                        }
                    })
                    .await
                    .map_err(|_| invalid("Hub 聚合任务失败"))?;
                registry.store_sessions_agg(
                    slot_key,
                    node_gens,
                    nesting_rev,
                    merged,
                    reduced_nodes,
                    errors_for_cache,
                    sig,
                    cached,
                );
                return Ok((bytes, prepared));
            }
        }
    }

    for answer in &mut answers {
        Registry::relocate_nesting_with_records(
            &mut answer.data,
            &answer.node.id,
            move_records.as_deref(),
        );
    }
    client
        .work(move || sessions_bytes_body_prepared(&nodes, &answers, &known))
        .await
        .map_err(|_| invalid("Hub 聚合任务失败"))
}

fn build_merged_sessions(answers: &[Answer]) -> MergedSessions {
    let mut rows = merged_rows(answers, "sessions");
    crate::metadata::project_rewind_parents(&mut rows);
    // Nodes omit deferred rows, but still publish counts for remote owners.
    let mut counts: HashMap<(&Value, &Value, &Value), u64> = HashMap::new();
    for count in answers
        .iter()
        .flat_map(|answer| answer.data["child_counts"].as_array().into_iter().flatten())
    {
        // Borrow the original JSON keys: missing/null and non-string fields
        // retain their previous equality semantics without cloning counts.
        *counts
            .entry((&count["node_id"], &count["source"], &count["sid"]))
            .or_default() += count["count"].as_u64().unwrap_or(0);
    }
    for row in &mut rows {
        let mut remote = counts
            .get(&(&row["node_id"], &row["source"], &row["sid"]))
            .copied()
            .unwrap_or(0);
        if row["rewind_sid"].is_null() {
            for old in row["rewind_ancestors"].as_array().into_iter().flatten() {
                remote += counts
                    .get(&(&row["node_id"], &row["source"], old))
                    .copied()
                    .unwrap_or(0);
            }
        }
        if remote > 0 {
            row["child_count"] = json!(row["child_count"].as_u64().unwrap_or(0) + remote);
        }
    }
    crate::metadata::relations::decorate(&mut rows);
    let sessions_bytes = serde_json::to_vec(&rows)
        .expect("JSON serializes")
        .into_boxed_slice();
    MergedSessions {
        rows_token: Arc::new(()),
        sessions: Arc::new(rows),
        sessions_bytes,
        truncated: answers.iter().any(|answer| answer.flag("truncated")),
        truncated_nodes: answers
            .iter()
            .filter(|answer| answer.flag("truncated"))
            .map(|answer| Value::String(answer.node.id.clone()))
            .collect(),
        total_pool: sum(answers.iter().map(|answer| answer.data.get("total_pool"))),
        built_at: now(),
    }
}

fn sessions_prepared_list(
    nodes: &[Value],
    errors: &[Value],
    merged: &MergedSessions,
    sig: &str,
) -> crate::list_sync::PreparedList {
    let mut envelope = Map::with_capacity(8);
    envelope.insert("errors".into(), Value::Array(errors.to_vec()));
    envelope.insert("partial".into(), Value::Bool(!errors.is_empty()));
    envelope.insert("nodes".into(), Value::Array(nodes.to_vec()));
    envelope.insert("truncated".into(), Value::Bool(merged.truncated));
    envelope.insert(
        "truncated_nodes".into(),
        Value::Array(merged.truncated_nodes.clone()),
    );
    envelope.insert("total_pool".into(), merged.total_pool.clone());
    envelope.insert("sig".into(), Value::String(sig.to_owned()));
    envelope.insert("built_at".into(), json!(merged.built_at));
    crate::list_sync::PreparedList {
        rows_token: merged.rows_token.clone(),
        envelope,
        collections: Some(vec![("sessions", "uid", merged.sessions.clone())]),
    }
}

fn assemble_sessions_envelope(
    nodes: Vec<Value>,
    errors: Vec<Value>,
    merged: &MergedSessions,
) -> Map<String, Value> {
    let partial = !errors.is_empty();
    let mut result = Map::new();
    result.insert("errors".into(), Value::Array(errors));
    result.insert("partial".into(), Value::Bool(partial));
    result.insert("nodes".into(), Value::Array(nodes));
    result.insert("sessions".into(), Value::Array((*merged.sessions).clone()));
    result.insert("truncated".into(), Value::Bool(merged.truncated));
    result.insert(
        "truncated_nodes".into(),
        Value::Array(merged.truncated_nodes.clone()),
    );
    result.insert("total_pool".into(), merged.total_pool.clone());
    result
}

fn full_sessions_value(
    nodes: Vec<Value>,
    errors: Vec<Value>,
    merged: &MergedSessions,
    sig: String,
) -> Value {
    let mut result = assemble_sessions_envelope(nodes, errors, merged);
    result.insert("sig".into(), Value::String(sig));
    result.insert("built_at".into(), json!(merged.built_at));
    Value::Object(result)
}

#[derive(Serialize)]
struct SessionsEnvelopeHead<'a> {
    errors: &'a [Value],
    partial: bool,
    nodes: &'a [Value],
}

#[derive(Serialize)]
struct SessionsEnvelopeTail<'a> {
    truncated: bool,
    truncated_nodes: &'a [Value],
    total_pool: &'a Value,
    sig: &'a str,
    built_at: f64,
}

#[derive(Serialize)]
struct UnchangedEnvelope<'a> {
    unchanged: bool,
    sig: &'a str,
    nodes: &'a [Value],
    errors: &'a [Value],
}

fn encode_unchanged_envelope(sig: &str, nodes: &[Value], errors: &[Value]) -> axum::body::Bytes {
    axum::body::Bytes::from(
        serde_json::to_vec(&UnchangedEnvelope {
            unchanged: true,
            sig,
            nodes,
            errors,
        })
        .expect("JSON serializes"),
    )
}

fn encode_sessions_envelope(
    nodes: &[Value],
    errors: &[Value],
    merged: &MergedSessions,
    sig: &str,
) -> axum::body::Bytes {
    let mut out = Vec::with_capacity(merged.sessions_bytes.len() + 1024);
    serde_json::to_writer(
        &mut out,
        &SessionsEnvelopeHead {
            errors,
            partial: !errors.is_empty(),
            nodes,
        },
    )
    .expect("JSON serializes");
    *out.last_mut().expect("object ends with brace") = b',';
    out.extend_from_slice(b"\"sessions\":");
    out.extend_from_slice(&merged.sessions_bytes);
    let tail_start = out.len();
    serde_json::to_writer(
        &mut out,
        &SessionsEnvelopeTail {
            truncated: merged.truncated,
            truncated_nodes: &merged.truncated_nodes,
            total_pool: &merged.total_pool,
            sig,
            built_at: merged.built_at,
        },
    )
    .expect("JSON serializes");
    out[tail_start] = b',';
    axum::body::Bytes::from(out)
}

fn sessions_body(nodes: Vec<Value>, answers: &[Answer], known: &str) -> Value {
    let errors: Vec<Value> = answers
        .iter()
        .filter_map(|answer| answer.failure.clone())
        .collect();
    let reduced_nodes = reduce_nodes(&nodes);
    let merged = build_merged_sessions(answers);
    let sig = sessions_signature(&reduced_nodes, &errors, &merged);
    if known == sig {
        return json!({
            "unchanged": true, "sig": sig,
            "nodes": nodes, "errors": errors,
        });
    }
    full_sessions_value(nodes, errors, &merged, sig)
}

fn sessions_bytes_body_prepared(
    nodes: &[Value],
    answers: &[Answer],
    known: &str,
) -> (axum::body::Bytes, Option<crate::list_sync::PreparedList>) {
    let errors: Vec<Value> = answers
        .iter()
        .filter_map(|answer| answer.failure.clone())
        .collect();
    let reduced_nodes = reduce_nodes(nodes);
    let merged = build_merged_sessions(answers);
    let sig = sessions_signature(&reduced_nodes, &errors, &merged);
    if known == sig {
        return (encode_unchanged_envelope(&sig, nodes, &errors), None);
    }
    let prepared = sessions_prepared_list(nodes, &errors, &merged, &sig);
    (
        encode_sessions_envelope(nodes, &errors, &merged, &sig),
        Some(prepared),
    )
}

/// `GET /api/search` without `progress=1`: one JSON body like `sessions`
/// (unsigned).
pub async fn search(
    registry: &Registry,
    client: &Client,
    query: &Params,
) -> Result<Value, AggregateError> {
    let nodes = selected(registry, query)?;
    let (_, move_records) = registry.nesting_snapshot();
    let mut answers = gather(registry, client, nodes, "/api/search", &upstream(query)).await;
    for answer in &mut answers {
        Registry::relocate_nesting_with_records(
            &mut answer.data,
            &answer.node.id,
            move_records.as_deref(),
        );
    }
    let nodes = registry.public();
    client
        .work(move || Value::Object(search_body(nodes, &answers)))
        .await
        .map_err(|_| invalid("Hub 聚合任务失败"))
}

pub async fn search_bytes(
    registry: &Registry,
    client: &Client,
    query: &Params,
) -> Result<axum::body::Bytes, AggregateError> {
    let nodes = selected(registry, query)?;
    let (_, move_records) = registry.nesting_snapshot();
    let mut answers = gather(registry, client, nodes, "/api/search", &upstream(query)).await;
    for answer in &mut answers {
        Registry::relocate_nesting_with_records(
            &mut answer.data,
            &answer.node.id,
            move_records.as_deref(),
        );
    }
    let nodes = registry.public();
    client
        .work(move || {
            let body = Value::Object(search_body(nodes, &answers));
            axum::body::Bytes::from(serde_json::to_vec(&body).expect("JSON serializes"))
        })
        .await
        .map_err(|_| invalid("Hub 聚合任务失败"))
}

fn search_body(nodes: Vec<Value>, answers: &[Answer]) -> Map<String, Value> {
    let mut result = envelope(nodes, answers);
    merge_rows(&mut result, answers, "results");
    result
}

/// `GET /api/live`: uids and start times of the nodes that answered.
pub async fn live(
    registry: &Registry,
    client: &Client,
    query: &Params,
) -> Result<Value, AggregateError> {
    observed_live(registry, client, query, None).await
}

pub async fn observed_live(
    registry: &Registry,
    client: &Client,
    query: &Params,
    observation: Option<&Observation>,
) -> Result<Value, AggregateError> {
    let nodes = selected(registry, query)?;
    let answers = observed_gather(
        registry,
        client,
        nodes,
        "/api/live",
        &upstream(query),
        observation,
    )
    .await;
    let nodes = registry.public();
    client
        .work(move || live_body(nodes, &answers))
        .await
        .map_err(|_| invalid("Hub 聚合任务失败"))
}

/// New nodes can return SID live rows directly. Only rolling-upgrade peers
/// need an inventory join, and only while they have an active record.
pub(crate) async fn sid_live(
    registry: &Registry,
    client: &Client,
    query: &Params,
) -> Result<Value, AggregateError> {
    let nodes = selected(registry, query)?;
    let answers = gather(registry, client, nodes, "/api/live", &upstream(query)).await;
    let legacy = answers
        .iter()
        .filter(|a| {
            a.ok()
                && a.data["identity"] != "sid"
                && [
                    "uids",
                    "tmux_uids",
                    "working_uids",
                    "sdk_uids",
                    "sdk_child_uids",
                    "retained_sdk_uids",
                    "external_sdk_uids",
                ]
                .iter()
                .any(|key| a.data[*key].as_array().is_some_and(|v| !v.is_empty()))
        })
        .map(|a| a.node.clone())
        .collect();
    let old = gather(registry, client, legacy, "/api/sessions", &[]).await;
    let nodes = registry.public();
    client
        .work(move || {
            let mut result = envelope(nodes, &answers);
            let mut rows = Vec::new();
            let mut remote = Vec::new();
            let mut epochs = Map::new();
            for answer in answers.iter().filter(|a| a.ok()) {
                remote.extend(answer.rows("remote_working"));
                if let Some(epoch) = answer.data.get("draft_epoch") {
                    epochs.insert(answer.node.id.clone(), epoch.clone());
                }
                if answer.data["identity"] == "sid" {
                    for mut row in answer.rows("sessions") {
                        row["node_id"] = json!(answer.node.id);
                        rows.push(row);
                    }
                } else if let Some(inventory) = old.iter().find(|a| a.node.id == answer.node.id) {
                    if let Some(error) = &inventory.failure {
                        result.insert("partial".into(), json!(true));
                        if let Some(errors) = result.get_mut("errors").and_then(Value::as_array_mut)
                        {
                            errors.push(error.clone());
                        }
                        continue;
                    }
                    let live = crate::session_links::public::live(
                        &answer.data,
                        inventory.data["sessions"].as_array().into_iter().flatten(),
                        &answer.node.id,
                    );
                    rows.extend(live["sessions"].as_array().into_iter().flatten().cloned());
                }
            }
            result.insert("identity".into(), json!("sid"));
            result.insert("sessions".into(), json!(rows));
            result.insert("remote_working".into(), json!(remote));
            result.insert("draft_epochs".into(), Value::Object(epochs));
            Value::Object(result)
        })
        .await
        .map_err(|_| invalid("Hub 聚合任务失败"))
}

pub async fn observed_live_bytes(
    registry: &Registry,
    client: &Client,
    query: &Params,
    observation: Option<&Observation>,
) -> Result<axum::body::Bytes, AggregateError> {
    let nodes = selected(registry, query)?;
    let answers = observed_gather(
        registry,
        client,
        nodes,
        "/api/live",
        &upstream(query),
        observation,
    )
    .await;
    let nodes = registry.public();
    client
        .work(move || {
            let body = live_body(nodes, &answers);
            axum::body::Bytes::from(serde_json::to_vec(&body).expect("JSON serializes"))
        })
        .await
        .map_err(|_| invalid("Hub 聚合任务失败"))
}

fn live_body(nodes: Vec<Value>, answers: &[Answer]) -> Value {
    let mut result = envelope(nodes, answers);
    // `remote_working` names sessions by native node/source/sid, unscoped.
    for key in [
        "uids",
        "tmux_uids",
        "sdk_uids",
        "sdk_child_uids",
        "retained_sdk_uids",
        "external_sdk_uids",
        "working_uids",
        "remote_working",
    ] {
        let rows: Vec<Value> = answers
            .iter()
            .filter(|answer| answer.ok())
            .flat_map(|answer| answer.rows(key))
            .collect();
        result.insert(key.into(), Value::Array(rows));
    }
    let mut started = Map::new();
    for answer in answers.iter().filter(|answer| answer.ok()) {
        if let Some(entries) = answer.data.get("started_at").and_then(Value::as_object) {
            for (uid, value) in entries {
                started.insert(uid.clone(), value.clone());
            }
        }
    }
    result.insert("started_at".into(), Value::Object(started));
    // Per node, so the Hub's event observer can relay a node's draft change.
    let epochs: Map<String, Value> = answers
        .iter()
        .filter(|answer| answer.ok())
        .filter_map(|answer| {
            Some((
                answer.node.id.clone(),
                answer.data.get("draft_epoch")?.clone(),
            ))
        })
        .collect();
    result.insert("draft_epochs".into(), Value::Object(epochs));
    Value::Object(result)
}

/// `GET /api/term/list`: rows of every node (stale ones included) plus a
/// per-machine `capabilities` map; `sources` is the union of the reachable
/// nodes' sources.
pub async fn term_list(
    registry: &Registry,
    client: &Client,
    query: &Params,
) -> Result<Value, AggregateError> {
    observed_term_list(registry, client, query, None).await
}

pub async fn observed_term_list(
    registry: &Registry,
    client: &Client,
    query: &Params,
    observation: Option<&Observation>,
) -> Result<Value, AggregateError> {
    let nodes = selected(registry, query)?;
    let answers = observed_gather(
        registry,
        client,
        nodes,
        "/api/term/list",
        &upstream(query),
        observation,
    )
    .await;
    let nodes = registry.public();
    let project = first(query, "project").and_then(crate::project_scope::ProjectScope::parse);
    client
        .work(move || {
            let mut answers = answers;
            if let Some(project) = project {
                for answer in &mut answers {
                    if let Some(filtered) = project
                        .filtered_reply(&answer.data, &["sessions", "pending", "sdk_sessions"])
                    {
                        answer.data = Arc::new(filtered);
                    }
                }
            }
            term_list_body(nodes, &answers)
        })
        .await
        .map_err(|_| invalid("Hub 聚合任务失败"))
}

pub async fn observed_term_list_bytes(
    registry: &Registry,
    client: &Client,
    query: &Params,
    observation: Option<&Observation>,
) -> Result<axum::body::Bytes, AggregateError> {
    observed_term_list_prepared(registry, client, query, observation)
        .await
        .map(|(bytes, _)| bytes)
}

pub(crate) async fn observed_term_list_prepared(
    registry: &Registry,
    client: &Client,
    query: &Params,
    observation: Option<&Observation>,
) -> Result<(axum::body::Bytes, Option<crate::list_sync::PreparedList>), AggregateError> {
    let selected_nodes = selected(registry, query)?;
    let node_ids: Vec<String> = selected_nodes.iter().map(|node| node.id.clone()).collect();
    let upstream_query = upstream(query);
    let answers = observed_gather(
        registry,
        client,
        selected_nodes,
        "/api/term/list",
        &upstream_query,
        observation,
    )
    .await;
    let slot_key = SessionsSlotKey {
        node_ids,
        upstream_query,
    };
    let nodes = registry.public();
    let force = first(query, "force") == Some("1");
    let answer_keys: Vec<TermListAnswerKey> = answers
        .iter()
        .map(|answer| {
            (
                answer.node.id.clone(),
                answer.data.clone(),
                answer.failure.clone(),
            )
        })
        .collect();
    if !force {
        match registry.lookup_term_list_agg(&slot_key, &answer_keys, &nodes) {
            TermListAggLookup::Full { merged, bytes } => {
                let prepared = term_list_prepared_list(&nodes, &merged);
                return Ok((bytes, Some(prepared)));
            }
            TermListAggLookup::MergedOnly(merged) => {
                let prepared = term_list_prepared_list(&nodes, &merged);
                let body = assemble_term_list_value(nodes.clone(), &merged);
                let bytes =
                    axum::body::Bytes::from(serde_json::to_vec(&body).expect("JSON serializes"));
                registry.store_term_list_agg_bytes(&slot_key, &answer_keys, nodes, bytes.clone());
                return Ok((bytes, Some(prepared)));
            }
            TermListAggLookup::Miss => {}
        }
    }
    let project = first(query, "project").and_then(crate::project_scope::ProjectScope::parse);
    let nodes_for_cache = nodes.clone();
    let (bytes, merged, prepared) = client
        .work(move || {
            let mut answers = answers;
            if let Some(project) = project {
                for answer in &mut answers {
                    if let Some(filtered) = project
                        .filtered_reply(&answer.data, &["sessions", "pending", "sdk_sessions"])
                    {
                        answer.data = Arc::new(filtered);
                    }
                }
            }
            let merged = Arc::new(build_merged_term_list(&answers));
            let prepared = term_list_prepared_list(&nodes, &merged);
            let body = assemble_term_list_value(nodes, &merged);
            let bytes =
                axum::body::Bytes::from(serde_json::to_vec(&body).expect("JSON serializes"));
            (bytes, merged, prepared)
        })
        .await
        .map_err(|_| invalid("Hub 聚合任务失败"))?;
    registry.store_term_list_agg(
        slot_key,
        answer_keys,
        merged,
        nodes_for_cache,
        bytes.clone(),
    );
    Ok((bytes, Some(prepared)))
}

fn build_merged_term_list(answers: &[Answer]) -> MergedTermList {
    let errors: Vec<Value> = answers
        .iter()
        .filter_map(|answer| answer.failure.clone())
        .collect();
    let enabled = answers.iter().any(|answer| answer.flag("enabled"));
    let sessions: Vec<Value> = answers
        .iter()
        .flat_map(|answer| answer.rows("sessions"))
        .collect();
    let pending: Vec<Value> = answers
        .iter()
        .flat_map(|answer| answer.rows("pending"))
        .collect();
    let sdk_sessions: Vec<Value> = answers
        .iter()
        .flat_map(|answer| answer.rows("sdk_sessions"))
        .collect();
    let mut sources = Map::new();
    let mut capabilities = Map::new();
    for answer in answers {
        let data = &answer.data;
        let get = |key: &str, default: Value| data.get(key).cloned().unwrap_or(default);
        let reason = match &answer.failure {
            Some(failure) => failure["error"].clone(),
            None => get("unavailable_reason", json!("")),
        };
        capabilities.insert(
            answer.node.id.clone(),
            json!({
                "enabled": answer.flag("enabled") && answer.ok(),
                "unavailable_reason": reason,
                "sources": get("sources", json!({})),
                "codex_sdk": answer.ok() && get("codex_sdk", json!(false)) == true,
                "native_sdks": if answer.ok() { get("native_sdks", json!({})) } else { json!({}) },
                "cli_chat_sources": get("cli_chat_sources", Value::Null),
                "conversation_send": answer.ok() && get("conversation_send", json!(false)) == true,
                "conversation_path_completion": answer.ok() && get("conversation_path_completion", json!(false)) == true,
                "bug_report": answer.ok() && get("bug_report", json!(false)) == true,
                "bug_report_worker": answer.ok() && get("bug_report_worker", json!(false)) == true,
                "resume_sources": if answer.ok() { get("resume_sources", json!({})) } else { json!({}) },
                "home": get("home", json!("")),
            }),
        );
        if answer.ok()
            && let Some(entries) = data.get("sources").and_then(Value::as_object)
        {
            for (source, available) in entries {
                // Use `available` unless this source is already truthy.
                if !sources.get(source).is_some_and(truthy) {
                    sources.insert(source.clone(), available.clone());
                }
            }
        }
    }
    MergedTermList {
        rows_token: Arc::new(()),
        errors,
        enabled,
        sources,
        sessions: Arc::new(sessions),
        pending: Arc::new(pending),
        sdk_sessions,
        capabilities,
    }
}

fn term_list_prepared_list(
    nodes: &[Value],
    merged: &MergedTermList,
) -> crate::list_sync::PreparedList {
    let mut envelope = Map::with_capacity(8);
    envelope.insert("errors".into(), Value::Array(merged.errors.clone()));
    envelope.insert("partial".into(), Value::Bool(!merged.errors.is_empty()));
    envelope.insert("nodes".into(), Value::Array(nodes.to_vec()));
    envelope.insert("enabled".into(), Value::Bool(merged.enabled));
    envelope.insert("home".into(), Value::String(String::new()));
    envelope.insert("sources".into(), Value::Object(merged.sources.clone()));
    envelope.insert(
        "sdk_sessions".into(),
        Value::Array(merged.sdk_sessions.clone()),
    );
    envelope.insert(
        "capabilities".into(),
        Value::Object(merged.capabilities.clone()),
    );
    crate::list_sync::PreparedList {
        rows_token: merged.rows_token.clone(),
        envelope,
        collections: Some(vec![
            ("sessions", "name", merged.sessions.clone()),
            ("pending", "record_id", merged.pending.clone()),
        ]),
    }
}

fn assemble_term_list_value(nodes: Vec<Value>, merged: &MergedTermList) -> Value {
    let mut result = Map::with_capacity(10);
    result.insert("errors".into(), Value::Array(merged.errors.clone()));
    result.insert("partial".into(), Value::Bool(!merged.errors.is_empty()));
    result.insert("nodes".into(), Value::Array(nodes));
    result.insert("enabled".into(), Value::Bool(merged.enabled));
    result.insert("home".into(), Value::String(String::new()));
    result.insert("sources".into(), Value::Object(merged.sources.clone()));
    result.insert("sessions".into(), Value::Array((*merged.sessions).clone()));
    result.insert("pending".into(), Value::Array((*merged.pending).clone()));
    result.insert(
        "sdk_sessions".into(),
        Value::Array(merged.sdk_sessions.clone()),
    );
    result.insert(
        "capabilities".into(),
        Value::Object(merged.capabilities.clone()),
    );
    Value::Object(result)
}

fn term_list_body(nodes: Vec<Value>, answers: &[Answer]) -> Value {
    let merged = build_merged_term_list(answers);
    assemble_term_list_value(nodes, &merged)
}

/// `GET /api/trash`: items of every node with their sizes summed.
pub async fn trash(
    registry: &Registry,
    client: &Client,
    query: &Params,
) -> Result<Value, AggregateError> {
    let nodes = selected(registry, query)?;
    let answers = gather(registry, client, nodes, "/api/trash", &upstream(query)).await;
    let nodes = registry.public();
    client
        .work(move || trash_body(nodes, &answers))
        .await
        .map_err(|_| invalid("Hub 聚合任务失败"))
}

pub async fn trash_bytes(
    registry: &Registry,
    client: &Client,
    query: &Params,
) -> Result<axum::body::Bytes, AggregateError> {
    let nodes = selected(registry, query)?;
    let answers = gather(registry, client, nodes, "/api/trash", &upstream(query)).await;
    let nodes = registry.public();
    client
        .work(move || {
            let body = trash_body(nodes, &answers);
            axum::body::Bytes::from(serde_json::to_vec(&body).expect("JSON serializes"))
        })
        .await
        .map_err(|_| invalid("Hub 聚合任务失败"))
}

fn trash_body(nodes: Vec<Value>, answers: &[Answer]) -> Value {
    let mut result = envelope(nodes, answers);
    let mut items: Vec<Value> = answers
        .iter()
        .flat_map(|answer| answer.rows("items"))
        .collect();
    // Node trash lists are newest first, but concatenating nodes groups their
    // entries by machine. Keep the Hub list newest first across all machines.
    items.sort_by(|left, right| {
        right["deleted_ts"]
            .as_u64()
            .unwrap_or(0)
            .cmp(&left["deleted_ts"].as_u64().unwrap_or(0))
            .then_with(|| {
                right["id"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(left["id"].as_str().unwrap_or(""))
            })
    });
    result.insert("items".into(), Value::Array(items));
    result.insert(
        "size".into(),
        sum(answers.iter().map(|answer| answer.data.get("size"))),
    );
    result.insert("dir".into(), Value::String(TRASH_DIR.into()));
    Value::Object(result)
}

// ---- search stream ------------------------------------------------------------

/// What a node scan reports into the shared queue.
enum Event {
    Progress { done: u64, total: u64 },
    Matches(Vec<Value>),
    Result(Fetched),
}

/// One row of the `progress` event's `nodes`.
struct Scan {
    node: Node,
    done: Value,
    total: Value,
    state: &'static str,
}

impl Scan {
    fn row(&self) -> Value {
        json!({
            "id": self.node.id, "name": self.node.name,
            "done": self.done, "total": self.total, "state": self.state,
        })
    }
}

fn progress_line(scans: &IndexMap<String, Scan>) -> String {
    let rows: Vec<Value> = scans.values().map(Scan::row).collect();
    line(&json!({
        "type": "progress",
        "done": sum(scans.values().map(|scan| Some(&scan.done))),
        "total": sum(scans.values().map(|scan| truthy(&scan.total).then_some(&scan.total))),
        "total_known": scans.values().all(|scan| !scan.total.is_null()),
        "nodes": rows,
    }))
}

/// One NDJSON line (`json.dumps(event, ensure_ascii=False) + "\n"`).
fn line(event: &Value) -> String {
    let mut text = serde_json::to_string(event).expect("JSON value serializes");
    text.push('\n');
    text
}

/// Aborts the node scans when the browser goes away mid-stream.
struct AbortOnDrop(Vec<tokio::task::JoinHandle<()>>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

/// `GET /api/search?progress=1`: the NDJSON stream — an initial `progress`
/// line, then `progress` (per node scan step), `matches`, `heartbeat`
/// (after `HEARTBEAT` without events) and one final `result` line whose
/// `data` is the JSON `search` body. Selection errors surface before the
/// stream exists so the caller can still answer 400.
pub fn search_stream(
    registry: Arc<Registry>,
    client: Arc<Client>,
    query: &Params,
) -> Result<impl Stream<Item = String> + Send + 'static, AggregateError> {
    let nodes = selected(&registry, query)?;
    // All events in this search describe nesting at the same point in time.
    let (_, move_records) = registry.nesting_snapshot();
    let upstream: Arc<Vec<(String, String)>> = Arc::new(upstream(query));
    Ok(async_stream::stream! {
        let (tx, mut rx) = mpsc::channel::<(String, Event)>(64);
        let pool = Arc::new(Semaphore::new(FAN_OUT));
        let mut scans: IndexMap<String, Scan> = IndexMap::new();
        let mut tasks = Vec::new();
        for node in &nodes {
            let offline = registry.offline(&node.id);
            scans.insert(node.id.clone(), Scan {
                node: node.clone(),
                done: json!(0),
                total: if offline { json!(0) } else { Value::Null },
                state: if offline { "offline" } else { "preparing" },
            });
            tasks.push(tokio::spawn(scan(
                registry.clone(), client.clone(), node.clone(), upstream.clone(),
                pool.clone(), tx.clone(),
            )));
        }
        drop(tx);
        let _guard = AbortOnDrop(tasks);
        yield progress_line(&scans);
        let mut answers: Vec<Answer> = Vec::new();
        while answers.len() < nodes.len() {
            let (nid, event) = match tokio::time::timeout(HEARTBEAT, rx.recv()).await {
                Err(_) => {
                    // Keep the browser/proxy alive while a node parses a large file.
                    yield line(&json!({"type": "heartbeat"}));
                    continue;
                }
                Ok(None) => break,
                Ok(Some(event)) => event,
            };
            let Some(scan) = scans.get_mut(&nid) else { continue };
            match event {
                Event::Progress { done, total } => {
                    scan.done = json!(done);
                    scan.total = json!(total);
                    scan.state = "scanning";
                    yield progress_line(&scans);
                }
                Event::Matches(rows) => {
                    let mut results = Value::Array(rows);
                    if let Some(records) = move_records.as_deref() {
                        relocate_payload(&mut results, &nid, records);
                    }
                    yield line(&json!({"type": "matches", "results": results}));
                }
                Event::Result(Fetched { mut data, failure }) => {
                    Registry::relocate_nesting_with_records(&mut data, &nid, move_records.as_deref());
                    let node = scan.node.clone();
                    if failure.is_some() {
                        scan.state = if registry.offline(&nid) { "offline" } else { "error" };
                        if scan.state == "offline" && scan.total.is_null() {
                            scan.total = json!(0);
                        }
                    } else {
                        let total = if scan.total.is_null() {
                            data.get("total_pool").cloned().unwrap_or(json!(0))
                        } else {
                            scan.total.clone()
                        };
                        let truncated = data.get("truncated").is_some_and(truthy);
                        scan.done = match data.get("scanned") {
                            Some(scanned) => scanned.clone(),
                            None if truncated => scan.done.clone(),
                            None => total.clone(),
                        };
                        scan.total = total;
                        scan.state = if truncated { "limited" } else { "done" };
                    }
                    yield progress_line(&scans);
                    if let Some(rows) = data.get("results").filter(|rows| truthy(rows)) {
                        yield line(&json!({"type": "matches", "results": rows}));
                    }
                    answers.push(Answer {
                        node,
                        data,
                        failure,
                        cache_gen: None,
                    });
                }
            }
        }
        yield line(&json!({"type": "result", "data": search_body(registry.public(), &answers)}));
    })
}

/// One node's scan: forward its progress/matches, then its final answer,
/// strictly in that order.
async fn scan(
    registry: Arc<Registry>,
    client: Arc<Client>,
    node: Node,
    upstream: Arc<Vec<(String, String)>>,
    pool: Arc<Semaphore>,
    tx: mpsc::Sender<(String, Event)>,
) {
    let Ok(_permit) = pool.acquire().await else {
        return;
    };
    let (events, mut received) = mpsc::channel::<SearchEvent>(64);
    let forward = {
        let tx = tx.clone();
        let nid = node.id.clone();
        tokio::spawn(async move {
            while let Some(event) = received.recv().await {
                let event = match event {
                    SearchEvent::Progress { done, total } => Event::Progress { done, total },
                    SearchEvent::Matches(rows) => Event::Matches(rows),
                };
                if tx.send((nid.clone(), event)).await.is_err() {
                    break;
                }
            }
        })
    };
    let fetched = registry
        .fetch(&client, &node, "/api/search", &upstream, Some(&events))
        .await;
    drop(events);
    let _ = forward.await;
    let _ = tx.send((node.id, Event::Result(fetched))).await;
}

// ---- writes split per machine ---------------------------------------------------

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
    let mut result = Map::from_iter([
        ("ok".to_string(), Value::Bool(true)),
        ("deleted".to_string(), json!([])),
        ("skipped".to_string(), json!([])),
        ("failed".to_string(), json!([])),
        ("errors".to_string(), json!([])),
    ]);
    for (nid, uids) in &groups {
        let answer = match registry.get(nid) {
            Some(node) => {
                write(
                    registry,
                    client,
                    &node,
                    "/api/sessions/delete",
                    json!({"uids": uids, "force": force}),
                )
                .await
            }
            None => None,
        };
        match answer {
            Some(data) => {
                extend(&mut result, "deleted", &data);
                extend(&mut result, "skipped", &data);
                extend(&mut result, "failed", &data);
                extend(&mut result, "errors", &data);
            }
            None => failed(&mut result, nid, uids),
        }
    }
    Ok(Value::Object(result))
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
    let mut result = Map::from_iter([
        ("ok".to_string(), Value::Bool(true)),
        ("updated".to_string(), json!([])),
        ("errors".to_string(), json!([])),
    ]);
    for (nid, uids) in &groups {
        let answer = match registry.get(nid) {
            Some(node) => {
                write(
                    registry,
                    client,
                    &node,
                    "/api/sessions/fork-visibility",
                    json!({"uids": uids, "visible": visible}),
                )
                .await
            }
            None => None,
        };
        match answer {
            Some(data) => {
                extend(&mut result, "updated", &data);
                extend(&mut result, "errors", &data);
            }
            None => failed(&mut result, nid, uids),
        }
    }
    Ok(Value::Object(result))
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

// ---- helpers ------------------------------------------------------------------

fn reduce_nodes(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .map(|row| {
            let pick = |key: &str| row.get(key).cloned().unwrap_or(Value::Null);
            json!({"id": pick("id"), "name": pick("name"), "online": pick("online")})
        })
        .collect()
}

struct HashWriter {
    digest: Sha256,
    buf: [u8; 4096],
    len: usize,
}

impl HashWriter {
    fn new() -> Self {
        Self {
            digest: Sha256::new(),
            buf: [0; 4096],
            len: 0,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        if bytes.len() >= self.buf.len() - self.len {
            if self.len > 0 {
                self.digest.update(&self.buf[..self.len]);
                self.len = 0;
            }
            if bytes.len() >= self.buf.len() {
                self.digest.update(bytes);
                return;
            }
        }
        self.buf[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
    }

    fn finish(mut self) -> String {
        if self.len > 0 {
            self.digest.update(&self.buf[..self.len]);
        }
        let digest = self.digest.finalize();
        let mut hex = String::with_capacity(24);
        for byte in &digest[..12] {
            let _ = fmt::Write::write_fmt(&mut hex, format_args!("{byte:02x}"));
        }
        hex
    }
}

impl io::Write for HashWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.push(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.len > 0 {
            self.digest.update(&self.buf[..self.len]);
            self.len = 0;
        }
        Ok(())
    }
}

/// The list signature: sha256 of the sorted-key JSON of the body with the
/// node rows reduced to `{id, name, online}`, first 24 hex digits. Only ever
/// compared with a value this hub produced.
fn sessions_signature(
    reduced_nodes: &[Value],
    errors: &[Value],
    merged: &MergedSessions,
) -> String {
    let mut out = HashWriter::new();
    let mut keys: Vec<&str> = Vec::with_capacity(64);
    out.push(b"{\"errors\":");
    sorted_json_slice(errors, &mut out, &mut keys);
    out.push(b",\"nodes\":");
    sorted_json_slice(reduced_nodes, &mut out, &mut keys);
    out.push(if !errors.is_empty() {
        b",\"partial\":true,\"sessions\":"
    } else {
        b",\"partial\":false,\"sessions\":"
    });
    sorted_json_slice(&merged.sessions, &mut out, &mut keys);
    out.push(b",\"total_pool\":");
    sorted_json(&merged.total_pool, &mut out, &mut keys);
    out.push(if merged.truncated {
        b",\"truncated\":true,\"truncated_nodes\":"
    } else {
        b",\"truncated\":false,\"truncated_nodes\":"
    });
    sorted_json_slice(&merged.truncated_nodes, &mut out, &mut keys);
    out.push(b"}");
    out.finish()
}

fn sorted_json_slice<'a>(items: &'a [Value], out: &mut HashWriter, keys: &mut Vec<&'a str>) {
    out.push(b"[");
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push(b",");
        }
        sorted_json(item, out, keys);
    }
    out.push(b"]");
}

/// `json.dumps(value, sort_keys=True)`-shaped text: object keys sorted at
/// every level, compact separators.
fn sorted_json<'a>(value: &'a Value, out: &mut HashWriter, keys: &mut Vec<&'a str>) {
    match value {
        Value::Object(map) => {
            let base = keys.len();
            keys.extend(map.keys().map(String::as_str));
            keys[base..].sort_unstable();
            out.push(b"{");
            for offset in 0..(keys.len() - base) {
                if offset > 0 {
                    out.push(b",");
                }
                let key = keys[base + offset];
                serde_json::to_writer(&mut *out, key).expect("string serializes");
                out.push(b":");
                sorted_json(&map[key], out, keys);
            }
            keys.truncate(base);
            out.push(b"}");
        }
        Value::Array(items) => sorted_json_slice(items, out, keys),
        other => serde_json::to_writer(&mut *out, other).expect("scalar serializes"),
    }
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

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs_f64())
        .unwrap_or(0.0)
}
