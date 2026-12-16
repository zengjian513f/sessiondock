//! Aggregated `/api/sessions` merging, canonical row signing, and UI snapshot building.

use std::{
    collections::HashMap,
    fmt, io,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::super::{
    client::Client,
    nest::{needs_relocation, relocate_payload},
    registry::{HubSessionRow, MergedSessions, Registry, SessionsAggLookup, SessionsSlotKey},
};
use super::{
    AggregateError, Answer, Observation, Params, first, invalid, observed_gather, selected, sum,
    upstream,
};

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
    project: Option<crate::project_scope::ProjectScope>,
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
    let answers = observed_gather(
        registry,
        client,
        nodes,
        "/api/sessions",
        &upstream_query,
        observation,
    )
    .await;
    let project = first(query, "project").and_then(crate::project_scope::ProjectScope::parse);
    let (nesting_rev, move_records) = registry.nesting_snapshot();
    let nodes = registry.public();
    let known = first(query, "sig").unwrap_or("").to_owned();
    Ok(PreparedSessions {
        answers,
        upstream_query,
        project,
        nesting_rev,
        move_records,
        nodes,
        known,
    })
}

fn row_in_project(row: &HubSessionRow, project: &crate::project_scope::ProjectScope) -> bool {
    row.value["cwd"]
        .as_str()
        .is_some_and(|path| project.contains(path))
}

fn filter_and_relocate_sessions_answers(
    answers: &mut [Answer],
    project: Option<&crate::project_scope::ProjectScope>,
    move_records: Option<&[crate::session_links::Record]>,
) {
    // Older nodes can ignore the scoped parameter during a rolling upgrade,
    // and `observed_gather` reuses unscoped UI observations for `?project=`.
    if let Some(project) = project {
        for answer in answers.iter_mut() {
            if let Some(rows) = &answer.session_rows {
                if !rows.iter().all(|row| row_in_project(row, project)) {
                    let filtered: Vec<Arc<HubSessionRow>> = rows
                        .iter()
                        .filter(|row| row_in_project(row, project))
                        .cloned()
                        .collect();
                    answer.session_rows = Some(filtered.into());
                }
            } else if let Some(filtered) = project.filtered_reply(&answer.data, &["sessions"]) {
                answer.data = Arc::new(filtered);
            }
        }
    }
    let Some(records) = move_records else {
        return;
    };
    for answer in answers.iter_mut() {
        if answer.session_rows.is_some() {
            if let Some(counts) = answer.data.get("child_counts")
                && counts.as_array().is_some_and(|items| !items.is_empty())
            {
                let mut mini = Map::with_capacity(3);
                mini.insert("child_counts".into(), counts.clone());
                if let Some(v) = answer.data.get("truncated") {
                    mini.insert("truncated".into(), v.clone());
                }
                if let Some(v) = answer.data.get("total_pool") {
                    mini.insert("total_pool".into(), v.clone());
                }
                let mut mini_val = Value::Object(mini);
                if needs_relocation(&mini_val, &answer.node.id, records) {
                    relocate_payload(&mut mini_val, &answer.node.id, records);
                    answer.data = Arc::new(mini_val);
                }
            }
            if let Some(rows) = &answer.session_rows
                && rows
                    .iter()
                    .any(|row| needs_relocation(&row.value, &answer.node.id, records))
            {
                let rebuilt: Vec<Arc<HubSessionRow>> = rows
                    .iter()
                    .map(|row| {
                        if needs_relocation(&row.value, &answer.node.id, records) {
                            let mut patched = (*row.value).clone();
                            relocate_payload(&mut patched, &answer.node.id, records);
                            Arc::new(HubSessionRow::from_value(patched))
                        } else {
                            Arc::clone(row)
                        }
                    })
                    .collect();
                answer.session_rows = Some(rebuilt.into());
            }
        } else {
            Registry::relocate_nesting_with_records(
                &mut answer.data,
                &answer.node.id,
                Some(records),
            );
        }
    }
}

type CachedEnvelope = (Vec<Value>, axum::body::Bytes);
type BlockingCachedWork<R> = Box<dyn FnOnce() -> (R, CachedEnvelope) + Send>;

enum FullHit<R> {
    Immediate(R),
    Blocking(Box<dyn FnOnce() -> R + Send>),
    BlockingWithCache(BlockingCachedWork<R>),
}

struct FullSessionsHit<'a> {
    nodes: Vec<Value>,
    errors: Vec<Value>,
    merged: Arc<MergedSessions>,
    sig: String,
    full_bytes: Option<(Vec<Value>, axum::body::Bytes)>,
    known: &'a str,
}

async fn resolve_sessions<R, OnFull, Finish>(
    registry: &Registry,
    client: &Client,
    query: &Params,
    observation: Option<&Observation>,
    on_full: OnFull,
    finish: Finish,
) -> Result<R, AggregateError>
where
    R: Send + 'static,
    OnFull: FnOnce(FullSessionsHit<'_>) -> FullHit<R>,
    Finish: FnOnce(
            Vec<Value>,
            Vec<Value>,
            &MergedSessions,
            &str,
            &str,
        ) -> (R, Option<(Vec<Value>, axum::body::Bytes)>)
        + Send
        + 'static,
{
    let PreparedSessions {
        answers,
        upstream_query,
        project,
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
                let errors_for_cache = errors.clone();
                let sig_for_cache = sig.clone();
                return match on_full(FullSessionsHit {
                    nodes,
                    errors,
                    merged,
                    sig,
                    full_bytes,
                    known: &known,
                }) {
                    FullHit::Immediate(value) => Ok(value),
                    FullHit::Blocking(work) => client
                        .work(work)
                        .await
                        .map_err(|_| invalid("Hub 聚合任务失败")),
                    FullHit::BlockingWithCache(work) => {
                        let (value, (cached_nodes, cached_bytes)) = client
                            .work(work)
                            .await
                            .map_err(|_| invalid("Hub 聚合任务失败"))?;
                        registry.store_sessions_agg_bytes(
                            &slot_key,
                            &node_gens,
                            nesting_rev,
                            &errors_for_cache,
                            &sig_for_cache,
                            cached_nodes,
                            cached_bytes,
                        );
                        Ok(value)
                    }
                };
            }
            SessionsAggLookup::MergedOnly(merged) => {
                let reduced_for_sig = reduced_nodes.clone();
                let errors_for_cache = errors.clone();
                let (out, sig, cached) = client
                    .work(move || {
                        let sig = sessions_signature(&reduced_for_sig, &errors, &merged);
                        let (out, cached) = finish(nodes, errors, &merged, &sig, &known);
                        (out, sig, cached)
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
                return Ok(out);
            }
            SessionsAggLookup::Miss => {
                let reduced_for_sig = reduced_nodes.clone();
                let errors_for_cache = errors.clone();
                let (out, merged, sig, cached) = client
                    .work(move || {
                        let mut answers = answers;
                        filter_and_relocate_sessions_answers(
                            &mut answers,
                            project.as_ref(),
                            move_records.as_deref(),
                        );
                        let merged = Arc::new(build_merged_sessions(&answers));
                        let sig = sessions_signature(&reduced_for_sig, &errors, &merged);
                        let (out, cached) = finish(nodes, errors, &merged, &sig, &known);
                        (out, merged, sig, cached)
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
                return Ok(out);
            }
        }
    }

    client
        .work(move || {
            let mut answers = answers;
            filter_and_relocate_sessions_answers(
                &mut answers,
                project.as_ref(),
                move_records.as_deref(),
            );
            let errors: Vec<Value> = answers
                .iter()
                .filter_map(|answer| answer.failure.clone())
                .collect();
            let reduced_nodes = reduce_nodes(&nodes);
            let merged = build_merged_sessions(&answers);
            let sig = sessions_signature(&reduced_nodes, &errors, &merged);
            finish(nodes, errors, &merged, &sig, &known).0
        })
        .await
        .map_err(|_| invalid("Hub 聚合任务失败"))
}

pub async fn observed_sessions(
    registry: &Registry,
    client: &Client,
    query: &Params,
    observation: Option<&Observation>,
) -> Result<Value, AggregateError> {
    resolve_sessions(
        registry,
        client,
        query,
        observation,
        |hit| {
            let FullSessionsHit {
                nodes,
                errors,
                merged,
                sig,
                known,
                ..
            } = hit;
            if known == sig {
                FullHit::Immediate(json!({
                    "unchanged": true, "sig": sig,
                    "nodes": nodes, "errors": errors,
                }))
            } else {
                FullHit::Blocking(Box::new(move || {
                    full_sessions_value(nodes, errors, &merged, sig)
                }))
            }
        },
        |nodes, errors, merged, sig, known| {
            let body = if known == sig {
                json!({
                    "unchanged": true, "sig": sig,
                    "nodes": nodes, "errors": errors,
                })
            } else {
                full_sessions_value(nodes, errors, merged, sig.to_owned())
            };
            (body, None)
        },
    )
    .await
}

pub(crate) async fn observed_sessions_prepared(
    registry: &Registry,
    client: &Client,
    query: &Params,
    observation: Option<&Observation>,
) -> Result<(axum::body::Bytes, Option<crate::list_sync::PreparedArcList>), AggregateError> {
    resolve_sessions(
        registry,
        client,
        query,
        observation,
        |hit| {
            if hit.known == hit.sig {
                return FullHit::Immediate((
                    encode_unchanged_envelope(&hit.sig, &hit.nodes, &hit.errors),
                    None,
                ));
            }
            if let Some((cached_nodes, cached_bytes)) = hit.full_bytes
                && cached_nodes == hit.nodes
            {
                let prepared =
                    sessions_prepared_list(&hit.nodes, &hit.errors, &hit.merged, &hit.sig);
                return FullHit::Immediate((cached_bytes, Some(prepared)));
            }
            let FullSessionsHit {
                nodes,
                errors,
                merged,
                sig,
                ..
            } = hit;
            FullHit::BlockingWithCache(Box::new(move || {
                let prepared = sessions_prepared_list(&nodes, &errors, &merged, &sig);
                let bytes = encode_sessions_envelope(&nodes, &errors, &merged, &sig);
                let cached = (nodes, bytes.clone());
                ((bytes, Some(prepared)), cached)
            }))
        },
        |nodes, errors, merged, sig, known| {
            if known == sig {
                (
                    (encode_unchanged_envelope(sig, &nodes, &errors), None),
                    None,
                )
            } else {
                let prepared = sessions_prepared_list(&nodes, &errors, merged, sig);
                let bytes = encode_sessions_envelope(&nodes, &errors, merged, sig);
                let cached = Some((nodes, bytes.clone()));
                ((bytes, Some(prepared)), cached)
            }
        },
    )
    .await
}

pub(crate) async fn observed_ui_sessions(
    registry: &Registry,
    client: &Client,
    prev: Option<&(String, Arc<crate::ui_events::SessionsSnapshot>)>,
    observation: Option<&Observation>,
) -> Result<(String, Arc<crate::ui_events::SessionsSnapshot>), AggregateError> {
    let prev_full = prev.cloned();
    let prev_finish = prev.cloned();
    resolve_sessions(
        registry,
        client,
        &[],
        observation,
        move |hit| {
            let FullSessionsHit {
                nodes,
                errors,
                merged,
                sig,
                ..
            } = hit;
            let nodes_val = Value::Array(nodes);
            let errors_val = Value::Array(errors);
            if let Some((prev_sig, prev_snap)) = &prev_full
                && prev_sig == &sig
            {
                let (norm_nodes, norm_errors) =
                    crate::ui_events::SessionsSnapshot::normalized_node_envelope(
                        &nodes_val,
                        &errors_val,
                    );
                if prev_snap.nodes() == &norm_nodes && prev_snap.errors() == &norm_errors {
                    return FullHit::Immediate((sig, prev_snap.clone()));
                }
            }
            FullHit::Blocking(Box::new(move || {
                let snap = Arc::new(build_ui_sessions_snapshot_from_values(
                    nodes_val, errors_val, &merged,
                ));
                (sig, snap)
            }))
        },
        move |nodes, errors, merged, sig, _| {
            let snap =
                resolve_ui_sessions_snapshot(prev_finish.as_ref(), sig, nodes, errors, merged);
            ((sig.to_owned(), snap), None)
        },
    )
    .await
}

fn resolve_ui_sessions_snapshot(
    prev: Option<&(String, Arc<crate::ui_events::SessionsSnapshot>)>,
    sig: &str,
    nodes: Vec<Value>,
    errors: Vec<Value>,
    merged: &MergedSessions,
) -> Arc<crate::ui_events::SessionsSnapshot> {
    if let Some((prev_sig, prev_snap)) = prev
        && prev_sig == sig
    {
        let nodes_val = Value::Array(nodes);
        let errors_val = Value::Array(errors);
        let (norm_nodes, norm_errors) =
            crate::ui_events::SessionsSnapshot::normalized_node_envelope(&nodes_val, &errors_val);
        if prev_snap.nodes() == &norm_nodes && prev_snap.errors() == &norm_errors {
            return prev_snap.clone();
        }
        return Arc::new(build_ui_sessions_snapshot_from_values(
            nodes_val, errors_val, merged,
        ));
    }
    Arc::new(build_ui_sessions_snapshot_from_values(
        Value::Array(nodes),
        Value::Array(errors),
        merged,
    ))
}

fn build_ui_sessions_snapshot_from_values(
    nodes: Value,
    errors: Value,
    merged: &MergedSessions,
) -> crate::ui_events::SessionsSnapshot {
    let partial = errors.as_array().is_some_and(|items| !items.is_empty());
    let mut envelope = Map::with_capacity(6);
    envelope.insert("errors".into(), errors);
    envelope.insert("partial".into(), Value::Bool(partial));
    envelope.insert("nodes".into(), nodes);
    envelope.insert("truncated".into(), Value::Bool(merged.truncated));
    envelope.insert(
        "truncated_nodes".into(),
        Value::Array(merged.truncated_nodes.clone()),
    );
    envelope.insert("total_pool".into(), merged.total_pool.clone());
    let items: Vec<crate::ui_events::NormalizedRowUi> = merged
        .rows
        .iter()
        .map(|row| row.normalized_ui().clone())
        .collect();
    crate::ui_events::SessionsSnapshot::from_envelope_and_rows(Value::Object(envelope), items)
}

enum WorkingRow {
    Shared(Arc<HubSessionRow>),
    Dirty(Value),
}

impl WorkingRow {
    fn updated(&self) -> &str {
        match self {
            Self::Shared(row) => &row.updated,
            Self::Dirty(val) => val.get("updated").and_then(Value::as_str).unwrap_or(""),
        }
    }

    fn uid(&self) -> &str {
        match self {
            Self::Shared(row) => &row.uid,
            Self::Dirty(val) => val.get("uid").and_then(Value::as_str).unwrap_or(""),
        }
    }

    fn as_value(&self) -> &Value {
        match self {
            Self::Shared(row) => &row.value,
            Self::Dirty(val) => val,
        }
    }

    fn make_mut(&mut self) -> &mut Value {
        if let Self::Shared(row) = self {
            *self = Self::Dirty((*row.value).clone());
        }
        match self {
            Self::Dirty(val) => val,
            Self::Shared(_) => unreachable!(),
        }
    }

    fn into_hub_row(self) -> Arc<HubSessionRow> {
        match self {
            Self::Shared(row) => row,
            Self::Dirty(val) => Arc::new(HubSessionRow::from_value(val)),
        }
    }
}

fn project_rewind_parents_working(working: &mut [WorkingRow]) {
    type SourceRewinds = HashMap<String, HashMap<String, Option<String>>>;
    let mut current: HashMap<String, SourceRewinds> = HashMap::new();
    for row in working
        .iter()
        .map(WorkingRow::as_value)
        .filter(|r| r["rewind_sid"].is_null() && r["agent_id"].is_null())
    {
        for origin in row["rewind_ancestors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let node = row["node_id"].as_str().unwrap_or("");
            let source = row["source"].as_str().unwrap_or("");
            current
                .entry(node.to_owned())
                .or_default()
                .entry(source.to_owned())
                .or_default()
                .entry(origin.to_owned())
                .and_modify(|v| *v = None)
                .or_insert_with(|| row["sid"].as_str().map(str::to_owned));
        }
    }
    if current.is_empty() {
        return;
    }
    for item in working {
        let next_sid = {
            let row = item.as_value();
            let parent = &row["nest_parent"];
            if let (Some(source), Some(sid)) = (parent["source"].as_str(), parent["sid"].as_str()) {
                let node = parent["node_id"]
                    .as_str()
                    .or_else(|| row["node_id"].as_str())
                    .unwrap_or("");
                current
                    .get(node)
                    .and_then(|by_src| by_src.get(source))
                    .and_then(|by_sid| by_sid.get(sid))
                    .and_then(Option::as_deref)
                    .filter(|&next| next != sid)
            } else {
                None
            }
        };
        if let Some(next) = next_sid {
            item.make_mut()["nest_parent"]["sid"] = json!(next);
        }
    }
}

fn decorate_relations_working(working: &mut [WorkingRow]) {
    use serde::Deserialize;
    let has_edges = working.iter().any(|item| {
        let row = item.as_value();
        crate::metadata::relations::top_level(row)
            && row["predecessors"]
                .as_array()
                .is_some_and(|edges| !edges.is_empty())
    });
    let mut reverse: HashMap<String, Vec<crate::metadata::Predecessor>> = HashMap::new();
    if has_edges {
        let known: HashMap<&str, &Value> = working
            .iter()
            .map(|item| {
                let r = item.as_value();
                (r["uid"].as_str().unwrap_or(""), r)
            })
            .collect();
        for owner in working
            .iter()
            .map(WorkingRow::as_value)
            .filter(|row| crate::metadata::relations::top_level(row))
        {
            for raw in owner["predecessors"].as_array().into_iter().flatten() {
                let Ok(edge) = crate::metadata::Predecessor::deserialize(raw) else {
                    continue;
                };
                let uid = crate::metadata::relations::resolve(owner, &edge);
                if let Some(&source) = known
                    .get(uid.as_str())
                    .filter(|row| crate::metadata::relations::top_level(row))
                {
                    let mut back = crate::metadata::relations::descriptor(owner, source);
                    back.kind = edge.kind;
                    back.status = edge.status;
                    back.artifact = edge.artifact;
                    back.evidence = edge.evidence;
                    reverse.entry(uid).or_default().push(back);
                }
            }
        }
    }
    for item in working {
        let expected_items = if reverse.is_empty() {
            None
        } else {
            let uid = item.as_value()["uid"].as_str().unwrap_or("");
            reverse.remove(uid)
        };
        let expected_top_level = crate::metadata::relations::top_level(item.as_value());
        let already_clean = expected_items.is_none() && {
            let r = item.as_value();
            r.is_object()
                && r.get("successors")
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty)
                && r.get("predecessors").is_some_and(Value::is_array)
                && r.get("relations_top_level") == Some(&Value::Bool(expected_top_level))
        };
        if !already_clean {
            let row = item.make_mut();
            row["successors"] =
                expected_items.map_or_else(|| Value::Array(Vec::new()), |items| json!(items));
            if !row["predecessors"].is_array() {
                row["predecessors"] = Value::Array(Vec::new());
            }
            row["relations_top_level"] = Value::Bool(expected_top_level);
        }
    }
}

fn finish_merged_sessions(answers: &[Answer], hub_rows: Vec<Arc<HubSessionRow>>) -> MergedSessions {
    let wire_cap = 2 + hub_rows
        .iter()
        .map(|row| row.wire_bytes.len() + 1)
        .sum::<usize>();
    let mut sessions_bytes = Vec::with_capacity(wire_cap);
    sessions_bytes.push(b'[');
    for (index, row) in hub_rows.iter().enumerate() {
        if index > 0 {
            sessions_bytes.push(b',');
        }
        sessions_bytes.extend_from_slice(&row.wire_bytes);
    }
    sessions_bytes.push(b']');
    let session_arcs: Vec<Arc<Value>> = hub_rows.iter().map(|row| Arc::clone(&row.value)).collect();
    MergedSessions {
        rows_token: Arc::new(()),
        rows: hub_rows.into(),
        sessions: Arc::new(session_arcs),
        sessions_bytes: sessions_bytes.into_boxed_slice(),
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

fn build_merged_sessions(answers: &[Answer]) -> MergedSessions {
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

    if answers.iter().all(|answer| answer.session_rows.is_some()) {
        let total: usize = answers
            .iter()
            .filter_map(|answer| answer.session_rows.as_ref().map(|rows| rows.len()))
            .sum();
        let mut working = Vec::with_capacity(total);
        for rows in answers
            .iter()
            .filter_map(|answer| answer.session_rows.as_ref())
        {
            for row in rows.iter() {
                working.push(WorkingRow::Shared(Arc::clone(row)));
            }
        }
        working.sort_by(|a, b| (b.updated(), b.uid()).cmp(&(a.updated(), a.uid())));
        project_rewind_parents_working(&mut working);
        if !counts.is_empty() {
            for item in &mut working {
                if let Some(total) = remote_child_count(item.as_value(), &counts) {
                    item.make_mut()["child_count"] = json!(total);
                }
            }
        }
        decorate_relations_working(&mut working);
        let hub_rows: Vec<Arc<HubSessionRow>> =
            working.into_iter().map(WorkingRow::into_hub_row).collect();
        return finish_merged_sessions(answers, hub_rows);
    }

    let mut keyed: Vec<(&str, &str, &Value)> = Vec::new();
    for answer in answers {
        if let Some(rows) = &answer.session_rows {
            for row in rows.iter() {
                keyed.push((&row.updated, &row.uid, &row.value));
            }
        } else if let Some(rows) = answer.data.get("sessions").and_then(Value::as_array) {
            for row in rows {
                let updated = row.get("updated").and_then(Value::as_str).unwrap_or("");
                let uid = row.get("uid").and_then(Value::as_str).unwrap_or("");
                keyed.push((updated, uid, row));
            }
        }
    }
    keyed.sort_by(|a, b| (b.0, b.1).cmp(&(a.0, a.1)));
    let mut rows: Vec<Value> = keyed.into_iter().map(|(_, _, row)| row.clone()).collect();
    crate::metadata::project_rewind_parents(&mut rows);
    if !counts.is_empty() {
        for row in &mut rows {
            if let Some(total) = remote_child_count(row, &counts) {
                row["child_count"] = json!(total);
            }
        }
    }
    crate::metadata::relations::decorate(&mut rows);
    let hub_rows: Vec<Arc<HubSessionRow>> = rows
        .into_iter()
        .map(|row| Arc::new(HubSessionRow::from_value(row)))
        .collect();
    finish_merged_sessions(answers, hub_rows)
}

fn remote_child_count<'a>(
    row: &'a Value,
    counts: &HashMap<(&'a Value, &'a Value, &'a Value), u64>,
) -> Option<u64> {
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
    (remote > 0).then(|| row["child_count"].as_u64().unwrap_or(0) + remote)
}

fn sessions_prepared_list(
    nodes: &[Value],
    errors: &[Value],
    merged: &MergedSessions,
    sig: &str,
) -> crate::list_sync::PreparedArcList {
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
    crate::list_sync::PreparedArcList {
        rows_token: merged.rows_token.clone(),
        envelope,
        collections: vec![("sessions", "uid", merged.sessions.clone())],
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
    result.insert(
        "sessions".into(),
        Value::Array(merged.sessions.iter().map(|row| (**row).clone()).collect()),
    );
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
        b",\"partial\":true,\"sessions\":["
    } else {
        b",\"partial\":false,\"sessions\":["
    });
    for (index, row) in merged.rows.iter().enumerate() {
        if index > 0 {
            out.push(b",");
        }
        out.push(&row.canonical_sig_bytes);
    }
    out.push(b"],\"total_pool\":");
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

pub(in crate::hub) fn canonical_sorted_json_bytes(value: &Value) -> Box<[u8]> {
    let mut out = Vec::with_capacity(512);
    let mut keys: Vec<&str> = Vec::with_capacity(32);
    sorted_json(value, &mut out, &mut keys);
    out.into_boxed_slice()
}

fn sorted_json_slice<'a>(items: &'a [Value], out: &mut impl io::Write, keys: &mut Vec<&'a str>) {
    out.write_all(b"[").expect("infallible write");
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.write_all(b",").expect("infallible write");
        }
        sorted_json(item, out, keys);
    }
    out.write_all(b"]").expect("infallible write");
}

/// `json.dumps(value, sort_keys=True)`-shaped text: object keys sorted at
/// every level, compact separators.
fn sorted_json<'a>(value: &'a Value, out: &mut impl io::Write, keys: &mut Vec<&'a str>) {
    match value {
        Value::Object(map) => {
            let base = keys.len();
            keys.extend(map.keys().map(String::as_str));
            keys[base..].sort_unstable();
            out.write_all(b"{").expect("infallible write");
            for offset in 0..(keys.len() - base) {
                if offset > 0 {
                    out.write_all(b",").expect("infallible write");
                }
                let key = keys[base + offset];
                serde_json::to_writer(&mut *out, key).expect("string serializes");
                out.write_all(b":").expect("infallible write");
                sorted_json(&map[key], out, keys);
            }
            keys.truncate(base);
            out.write_all(b"}").expect("infallible write");
        }
        Value::Array(items) => sorted_json_slice(items, out, keys),
        other => serde_json::to_writer(&mut *out, other).expect("scalar serializes"),
    }
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs_f64())
        .unwrap_or(0.0)
}
