//! Aggregated `/api/live`, `/api/term/list`, and `/api/trash` read routes.

use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::super::{
    client::Client,
    namespace::truthy,
    registry::{MergedTermList, Registry, SessionsSlotKey, TermListAggLookup, TermListAnswerKey},
};
use super::{
    AggregateError, Answer, Observation, Params, envelope, first, gather, invalid, observed_gather,
    selected, sum, upstream,
};

pub const TRASH_DIR: &str = "所选机器的本地回收站";

/// `GET /api/live`: uids and start times of the nodes that answered.
pub async fn live(
    registry: &Registry,
    client: &Client,
    query: &Params,
) -> Result<Value, AggregateError> {
    observed_live(registry, client, query, None).await
}

async fn prepare_live(
    registry: &Registry,
    client: &Client,
    query: &Params,
    observation: Option<&Observation>,
) -> Result<(Vec<Value>, Vec<Answer>), AggregateError> {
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
    Ok((registry.public(), answers))
}

pub async fn observed_live(
    registry: &Registry,
    client: &Client,
    query: &Params,
    observation: Option<&Observation>,
) -> Result<Value, AggregateError> {
    let (nodes, answers) = prepare_live(registry, client, query, observation).await?;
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
    let (nodes, answers) = prepare_live(registry, client, query, observation).await?;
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
    // A partial provider can finish successfully. Keep success per node:
    // another peer's answer or a stale fallback cannot establish this.
    let observed = answers
        .iter()
        .filter(|answer| {
            answer.ok()
                && answer.data["scan"]["enabled"] == true
                && answer.data["scan"]["stats"].is_object()
                && answer.data["scan"].get("status").is_none()
        })
        .map(|answer| &answer.node.id)
        .collect::<Vec<_>>();
    result.insert("observed_nodes".into(), json!(observed));
    result.insert("draft_epochs".into(), Value::Object(epochs));
    Value::Object(result)
}

/// `GET /api/term/list`: rows of every node (stale ones included) plus a
/// per-machine `capabilities` map; `sources` is the union of the reachable
/// nodes' sources.
async fn resolve_term_list(
    registry: &Registry,
    client: &Client,
    query: &Params,
    observation: Option<&Observation>,
) -> Result<(Vec<Value>, Arc<MergedTermList>, axum::body::Bytes), AggregateError> {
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
                return Ok((nodes, merged, bytes));
            }
            TermListAggLookup::MergedOnly(merged) => {
                let body = assemble_term_list_value(nodes.clone(), &merged);
                let bytes =
                    axum::body::Bytes::from(serde_json::to_vec(&body).expect("JSON serializes"));
                registry.store_term_list_agg_bytes(
                    &slot_key,
                    &answer_keys,
                    nodes.clone(),
                    bytes.clone(),
                );
                return Ok((nodes, merged, bytes));
            }
            TermListAggLookup::Miss => {}
        }
    }
    let project = first(query, "project").and_then(crate::project_scope::ProjectScope::parse);
    let nodes_for_work = nodes.clone();
    let (bytes, merged) = client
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
            let body = assemble_term_list_value(nodes_for_work, &merged);
            let bytes =
                axum::body::Bytes::from(serde_json::to_vec(&body).expect("JSON serializes"));
            (bytes, merged)
        })
        .await
        .map_err(|_| invalid("Hub 聚合任务失败"))?;
    registry.store_term_list_agg(
        slot_key,
        answer_keys,
        merged.clone(),
        nodes.clone(),
        bytes.clone(),
    );
    Ok((nodes, merged, bytes))
}

pub async fn observed_term_list(
    registry: &Registry,
    client: &Client,
    query: &Params,
    observation: Option<&Observation>,
) -> Result<Value, AggregateError> {
    let (nodes, merged, _) = resolve_term_list(registry, client, query, observation).await?;
    client
        .work(move || assemble_term_list_value(nodes, &merged))
        .await
        .map_err(|_| invalid("Hub 聚合任务失败"))
}

pub(crate) async fn observed_term_list_prepared(
    registry: &Registry,
    client: &Client,
    query: &Params,
    observation: Option<&Observation>,
) -> Result<(axum::body::Bytes, Option<crate::list_sync::PreparedArcList>), AggregateError> {
    let (nodes, merged, bytes) = resolve_term_list(registry, client, query, observation).await?;
    Ok((bytes, Some(term_list_prepared_list(&nodes, &merged))))
}

fn build_merged_term_list(answers: &[Answer]) -> MergedTermList {
    let errors: Vec<Value> = answers
        .iter()
        .filter_map(|answer| answer.failure.clone())
        .collect();
    let enabled = answers.iter().any(|answer| answer.flag("enabled"));
    let sessions: Vec<Arc<Value>> = answers
        .iter()
        .flat_map(|answer| answer.rows("sessions"))
        .map(Arc::new)
        .collect();
    let pending: Vec<Arc<Value>> = answers
        .iter()
        .flat_map(|answer| answer.rows("pending"))
        .map(Arc::new)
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
        let mut cap = json!({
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
        });
        // Older nodes omit these fields. Only a current, explicit false
        // (or empty source list) declares a capability unavailable.
        if answer.ok() {
            for key in [
                "live",
                "live_partial",
                "codex_preview",
                "session_delete_tree",
                "session_clone_local_codex",
                "session_transfer",
            ] {
                if let Some(flag) = data.get(key).and_then(Value::as_bool) {
                    cap[key] = Value::Bool(flag);
                }
            }
            if data["session_delete_tree_sources"].is_array() {
                cap["session_delete_tree_sources"] = data["session_delete_tree_sources"].clone();
            }
        }
        capabilities.insert(answer.node.id.clone(), cap);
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
) -> crate::list_sync::PreparedArcList {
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
    crate::list_sync::PreparedArcList {
        rows_token: merged.rows_token.clone(),
        envelope,
        collections: vec![
            ("sessions", "name", merged.sessions.clone()),
            ("pending", "record_id", merged.pending.clone()),
        ],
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
    result.insert(
        "sessions".into(),
        Value::Array(merged.sessions.iter().map(|row| (**row).clone()).collect()),
    );
    result.insert(
        "pending".into(),
        Value::Array(merged.pending.iter().map(|row| (**row).clone()).collect()),
    );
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

/// `GET /api/trash`: items of every node with their sizes summed.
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
