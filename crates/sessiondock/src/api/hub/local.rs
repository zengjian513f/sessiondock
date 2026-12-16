use std::sync::Arc;

use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use serde_json::{Map, Value, json};

use super::{AUDIT_TIMEOUT, HubState, NOT_REGISTERED, Reply, error_json, ok, read_body, status};
use crate::{
    assets::{self, HUB_HOSTNAME},
    hub::{
        BODY_LIMIT, PROTOCOL, RegistryError,
        aggregate::{self, Params},
        proxy::{self, ProxyError},
    },
    ui_events::Snapshot,
};

pub(super) async fn handle_local_route(
    state: &HubState,
    path: &str,
    query: &proxy::Query,
    pairs: &[(String, String)],
    request: Request,
) -> Result<Result<Response, Request>, Reply> {
    let registry = &state.registry;
    let client = &state.client;
    let method = request.method();
    if (*method == Method::GET || *method == Method::HEAD) && !path.starts_with("/api/") {
        return Ok(Ok(assets::serve_asset(
            &state.assets,
            request.uri(),
            method,
            request.headers(),
        )));
    }
    if *method == Method::GET && path == "/api/sessions/cleanup-counts" {
        return Ok(Ok(ok(&state.cleanup_counts.summary())?));
    }
    if *method == Method::GET && path == "/api/meta" {
        return Ok(Ok(ok(&json!({
            "mode": "hub",
            "protocol": PROTOCOL,
            "build": state.assets.build,
            "hostname": HUB_HOSTNAME,
            "capabilities": &*state.capabilities,
        }))?));
    }
    if *method == Method::GET && path == "/api/session/resources" {
        let uid = pairs
            .iter()
            .find(|(key, _)| key == "uid")
            .map(|(_, value)| value.as_str())
            .unwrap_or("");
        let scope = pairs
            .iter()
            .find(|(key, _)| key == "scope")
            .map(|(_, value)| value.as_str());
        let inclusive = crate::hub::resources::inclusive(scope).map_err(Reply::Invalid)?;
        let value =
            crate::hub::resources::get(&state.resource_nodes, registry, client, uid, inclusive)
                .await
                .map_err(Reply::Invalid)?;
        return Ok(Ok(ok(&value)?));
    }
    if *method == Method::POST && path == "/api/session/resources/probe" {
        let body: crate::api::process_links::SessionProbeBody =
            serde_json::from_value(Value::Object(read_body(request, BODY_LIMIT).await?))
                .map_err(|_| Reply::Invalid("需要会话、统计范围和探测开关".into()))?;
        let inclusive =
            crate::hub::resources::inclusive(body.scope.as_deref()).map_err(Reply::Invalid)?;
        return Ok(Ok(ok(&crate::hub::resources::probe(
            &state.resource_nodes,
            registry,
            client,
            &body.uid,
            inclusive,
            body.enabled,
            body.lease_id.as_deref(),
            body.lease_seconds,
        )
        .await
        .map_err(Reply::Invalid)?)?));
    }
    if *method == Method::POST && path == "/api/sessions/resolve" {
        let body = serde_json::from_value::<crate::session_links::Request>(Value::Object(
            read_body(request, BODY_LIMIT).await?,
        ))
        .map_err(|e| Reply::Invalid(e.to_string()))?;
        return Ok(Ok(ok(&crate::hub::session_links::resolve(
            registry,
            client,
            &state.transfers,
            body,
        )
        .await)?));
    }
    if *method == Method::GET && path == "/api/session/transfers" {
        if let Some(id) = query.get("operation_id").and_then(|values| values.first()) {
            return match state.transfers.task(id).await {
                Ok(task) => Ok(Ok(ok(&json!({"operation":task}))?)),
                Err(e) => Ok(Ok(error_json(StatusCode::CONFLICT, &e.message, &e.code))),
            };
        }
        return Ok(Ok(ok(&state.transfers.tasks())?));
    }
    if *method == Method::GET && path == "/api/session/frozen" {
        return Ok(Ok(ok(&state.transfers.frozen())?));
    }
    if *method == Method::GET && path == "/api/groups" {
        return Ok(Ok(ok(&state.groups.sync(registry, client, None).await)?));
    }
    if *method == Method::POST && path == "/api/groups" {
        let body = read_body(request, BODY_LIMIT).await?;
        let catalog: crate::metadata::GroupCatalogUpdate =
            serde_json::from_value(Value::Object(body))
                .map_err(|_| Reply::Invalid("需要有效的分组集合".into()))?;
        let value = state.groups.sync(registry, client, Some(catalog)).await;
        // A partial fleet write still changed metadata on confirmed nodes.
        if value["synced_nodes"]
            .as_u64()
            .is_some_and(|count| count > 0)
        {
            state.ui_events.publish_sessions();
        }
        return Ok(Ok(if value["ok"] == true {
            ok(&value)?
        } else {
            status(StatusCode::SERVICE_UNAVAILABLE, value)?
        }));
    }
    if *method == Method::GET && path == "/api/nodes" {
        return Ok(Ok(ok(
            &json!({"mode": "hub", "nodes": registry.public(), "machines": registry.machines()}),
        )?));
    }
    if *method == Method::GET && path == "/api/shell-env" {
        return Ok(Ok(ok(&aggregate_shell_env(registry, client).await)?));
    }
    if *method == Method::GET && path == "/api/events" {
        return Ok(Ok(ui_events_response(state, request.uri())));
    }
    if *method == Method::POST && path == "/api/nodes/order" {
        let headers = request.headers().clone();
        let body = read_body(request, BODY_LIMIT).await?;
        return Ok(Ok(set_order(state, &body, &headers)?));
    }
    if *method == Method::POST
        && let Some(nid) = proxy::display_route(path).map(str::to_string)
    {
        let headers = request.headers().clone();
        let body = read_body(request, BODY_LIMIT).await?;
        return Ok(Ok(set_display(state, &nid, &body, &headers)?));
    }
    Ok(Err(request))
}

fn ui_events_response(state: &HubState, uri: &Uri) -> Response {
    let project = uri
        .query()
        .and_then(crate::project_scope::ProjectScope::from_query);
    let registry = state.registry.clone();
    let client = state.client.clone();
    let cached_sessions = state.cached_ui_sessions.clone();
    let observations = state.observations.clone();
    let receiver =
        state.ui_events.subscribe(move || {
            let observations = observations.clone();
            let registry = registry.clone();
            let client = client.clone();
            let cached_sessions = cached_sessions.clone();
            async move {
                let generation = observations
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .generation;
                let observed = Arc::new(aggregate::Observation::collect(&registry, &client).await);
                let prev = cached_sessions
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let empty_params = Vec::new();
                // Registry::fetch returns cached state for known-offline nodes;
                // only the existing health monitor probes them for recovery.
                let (sessions, live, term) = tokio::join!(
                    aggregate::observed_ui_sessions(
                        &registry,
                        &client,
                        prev.as_ref(),
                        Some(&observed),
                    ),
                    aggregate::observed_live(&registry, &client, &empty_params, Some(&observed)),
                    aggregate::observed_term_list(
                        &registry,
                        &client,
                        &empty_params,
                        Some(&observed)
                    ),
                );
                let ((sig, sessions_snap), live, term) = (sessions.ok()?, live.ok()?, term.ok()?);
                let reused_prev = prev
                    .as_ref()
                    .is_some_and(|(_, prev_snap)| Arc::ptr_eq(prev_snap, &sessions_snap));
                let snap_for_full = sessions_snap.clone();
                let mut snapshot = client
                    .work(move || Snapshot::from_sessions(snap_for_full, live, term))
                    .await
                    .ok()?;
                if !reused_prev {
                    *cached_sessions.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some((sig, sessions_snap));
                }
                snapshot.observation = observations
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .publish(generation, observed);
                Some(snapshot)
            }
        });
    crate::ui_events::stream(
        state.ui_events.clone(),
        receiver,
        state.shutdown.clone(),
        project,
    )
}

async fn aggregate_shell_env(
    registry: &crate::hub::Registry,
    client: &crate::hub::Client,
) -> Value {
    let nodes = registry
        .all()
        .into_iter()
        .filter(|node| !registry.offline(&node.id));
    let replies = futures_util::stream::iter(nodes.map(|node| async move {
        let result = registry
            .request(
                client,
                &node,
                "/api/shell-env",
                "GET",
                None,
                std::time::Duration::from_secs(5),
            )
            .await;
        (node.id, result)
    }))
    .buffer_unordered(16)
    .collect::<Vec<_>>()
    .await;
    let mut map = Map::new();
    for (id, result) in replies {
        if let Ok((200, value)) = result
            && value.is_object()
        {
            map.insert(id, value);
        }
    }
    json!({"nodes": Value::Object(map)})
}

pub(super) async fn handle_relations_info(
    state: &HubState,
    path: &str,
    pairs: &[(String, String)],
) -> Result<Response, Reply> {
    let registry = &state.registry;
    let client = &state.client;
    let inventory = crate::hub::relations::read_inventory(registry, client).await?;
    if path == "/api/sessions/relations" {
        return ok(&crate::api::relations::top_level_catalog(inventory));
    }
    let uid = pairs
        .iter()
        .find(|(key, _)| key == "uid")
        .map(|(_, value)| value.as_str())
        .unwrap_or("");
    let mut value = crate::metadata::relations::info(&inventory, uid)
        .ok_or_else(|| ProxyError::Invalid("会话不存在".into()))?;
    if state.capabilities["research"] == true
        && let (_, Some(moves)) = registry.nesting_snapshot()
        && let Some(rows) = inventory["sessions"].as_array()
    {
        let moves = crate::hub::session_links::research_moves(rows, &moves);
        if let Some(refs) = moves.get(uid) {
            value["research_previous_refs"] = json!(refs);
            let session = &value["session"];
            let key = format!(
                "{}:{}",
                session["source"].as_str().unwrap_or(""),
                session["sid"].as_str().unwrap_or("")
            );
            value["research_previous_nodes"] = json!(refs.get(&key).cloned().unwrap_or_default());
        }
    }
    ok(&value)
}

fn json_bytes_response(status: StatusCode, bytes: axum::body::Bytes) -> Response {
    let length = bytes.len();
    let mut response = (status, Body::from(bytes)).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    headers.insert("x-sessiondock-decoded-length", HeaderValue::from(length));
    response
}

/// `HubHandler.aggregate`: the merged read, or the NDJSON search stream.
pub(super) async fn aggregated(
    state: &HubState,
    path: &str,
    query: &Params,
    observation: Option<&aggregate::Observation>,
) -> Result<Response, Reply> {
    let registry = &state.registry;
    let client = &state.client;
    let sid_output = query.iter().any(|(k, v)| k == "identity" && v == "sid");
    if path == "/api/search" && sid_output && !aggregate::progress_requested(query) {
        let legacy: Vec<_> = query
            .iter()
            .filter(|(k, _)| k != "identity")
            .cloned()
            .collect();
        let mut data = aggregate::search(registry, client, &legacy).await?;
        crate::session_links::public::search(&mut data, "", "");
        return ok(&data);
    }
    if matches!(path, "/api/sessions" | "/api/live") && sid_output {
        // Keep the Hub/node transport compatible during rolling upgrades. The
        // Hub projects node-scoped references only after merging their rows.
        let legacy: Vec<_> = query
            .iter()
            .filter(|(k, _)| k != "identity")
            .cloned()
            .collect();
        if path == "/api/sessions" {
            let mut list =
                aggregate::observed_sessions(registry, client, &legacy, observation).await?;
            if let (_, Some(moves)) = registry.nesting_snapshot()
                && let Some(rows) = list.get_mut("sessions").and_then(Value::as_array_mut)
            {
                let previous = crate::hub::session_links::research_moves(rows, &moves);
                for row in rows {
                    if let Some(nodes) = row["uid"].as_str().and_then(|uid| previous.get(uid)) {
                        row["previous_move_refs"] = json!(nodes);
                    }
                }
            }
            return ok(&crate::session_links::public::list(list, "", ""));
        }
        return ok(&aggregate::sid_live(registry, client, query).await?);
    }
    if path == "/api/sessions" {
        let (bytes, prepared) =
            aggregate::observed_sessions_prepared(registry, client, query, observation).await?;
        let mut response = json_bytes_response(StatusCode::OK, bytes);
        if let Some(prepared) = prepared {
            response.extensions_mut().insert(prepared);
        }
        return Ok(response);
    }
    if path == "/api/term/list" {
        let (bytes, prepared) =
            aggregate::observed_term_list_prepared(registry, client, query, observation).await?;
        let mut response = json_bytes_response(StatusCode::OK, bytes);
        if let Some(prepared) = prepared {
            response.extensions_mut().insert(prepared);
        }
        return Ok(response);
    }
    let bytes = match path {
        "/api/search" if aggregate::progress_requested(query) => {
            let legacy: Vec<_> = query
                .iter()
                .filter(|(k, _)| k != "identity")
                .cloned()
                .collect();
            let stream = aggregate::search_stream(registry.clone(), client.clone(), &legacy)?;
            let stream = stream.map(move |line| {
                if !sid_output {
                    return line;
                }
                let mut event: Value =
                    serde_json::from_str(&line).expect("serialized search event");
                crate::session_links::public::search(&mut event, "", "");
                format!("{event}\n")
            });
            let body = Body::from_stream(
                stream
                    .take_until(state.shutdown.clone().cancelled_owned())
                    .map(|line| Ok::<_, std::io::Error>(axum::body::Bytes::from(line))),
            );
            let mut response = (StatusCode::OK, body).into_response();
            let headers = response.headers_mut();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/x-ndjson; charset=utf-8"),
            );
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
            headers.insert(header::CONNECTION, HeaderValue::from_static("close"));
            return Ok(response);
        }
        "/api/search" => aggregate::search_bytes(registry, client, query).await?,
        "/api/live" => aggregate::observed_live_bytes(registry, client, query, observation).await?,
        _ => aggregate::trash_bytes(registry, client, query).await?,
    };
    Ok(json_bytes_response(StatusCode::OK, bytes))
}

/// 网页只改机器的名称、配色和是否启用；接机器、下机器、地址和凭据仍是服务器端操作。
fn set_display(
    state: &HubState,
    nid: &str,
    body: &Map<String, Value>,
    headers: &HeaderMap,
) -> Result<Response, Reply> {
    let started = std::time::Instant::now();
    let registry = &state.registry;
    let Some(node) = registry.find(nid) else {
        return status(StatusCode::NOT_FOUND, json!({"error": NOT_REGISTERED}));
    };
    let before = json!({"name": node.name, "color": node.color(), "enabled": node.enabled()});
    let flag = match body.get("enabled") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(flag)) => Some(*flag),
        Some(_) => {
            return status(
                StatusCode::BAD_REQUEST,
                json!({"error": "enabled 只能是 true 或 false"}),
            );
        }
    };
    let text = |key: &str| -> Result<Option<String>, Reply> {
        match body.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) => Ok(Some(value.clone())),
            Some(_) => Err(Reply::Invalid(format!("{key} 必须是字符串"))),
        }
    };
    let name = text("name")?;
    let color = text("color")?;
    let row = match registry.update_display(nid, name.as_deref(), color.as_deref(), flag) {
        Ok(row) => row,
        Err(RegistryError::NotFound(_)) => {
            return status(StatusCode::NOT_FOUND, json!({"error": NOT_REGISTERED}));
        }
        Err(RegistryError::Invalid(message)) => {
            return status(StatusCode::BAD_REQUEST, json!({"error": message}));
        }
        Err(error) => return Err(Reply::Invalid(error.to_string())),
    };
    let after = json!({"name": row.name, "color": row.color, "enabled": row.enabled});
    if after != before
        && let Some(audit) = &state.audit
    {
        audit.record(
            "hub.node.display.changed",
            "terminal",
            json!({"node_id": nid, "from": before, "to": after,
                "page_id": crate::log::id_header(headers, "x-sessiondock-page"),
                "trace_id": crate::log::id_header(headers, "x-sessiondock-trace"),
                "duration_ms": started.elapsed().as_millis()}),
        );
    }
    ok(
        &json!({"ok": true, "node": {"id": row.id, "name": row.name, "color": row.color,
        "enabled": row.enabled}}),
    )
}

/// 设置页拖动后的机器顺序：机器筛选、新建会话下拉和设置页都按它排。
fn set_order(
    state: &HubState,
    body: &Map<String, Value>,
    headers: &HeaderMap,
) -> Result<Response, Reply> {
    let started = std::time::Instant::now();
    let registry = &state.registry;
    let before: Vec<String> = registry
        .machines()
        .iter()
        .filter_map(|row| row["id"].as_str().map(str::to_string))
        .collect();
    let after = match registry.reorder_json(body.get("ids").unwrap_or(&Value::Null)) {
        Ok(after) => after,
        Err(RegistryError::Invalid(message)) => {
            return status(StatusCode::BAD_REQUEST, json!({"error": message}));
        }
        Err(error) => return Err(Reply::Invalid(error.to_string())),
    };
    if after != before
        && let Some(audit) = &state.audit
    {
        audit.record(
            "hub.node.order.changed",
            "terminal",
            json!({"from": before, "to": after,
                "page_id": crate::log::id_header(headers, "x-sessiondock-page"),
                "trace_id": crate::log::id_header(headers, "x-sessiondock-trace"),
                "duration_ms": started.elapsed().as_millis()}),
        );
    }
    ok(&json!({"ok": true, "machines": registry.machines()}))
}

/// `HubHandler.browser_audit`: split the batch by machine and forward each
/// share with a short timeout; failures are ignored, the page never waits
/// on diagnostics.
pub(super) async fn browser_audit(
    state: &HubState,
    body: &Map<String, Value>,
) -> Result<Response, Reply> {
    let groups = proxy::group_browser_audit(body, &state.page_nodes);
    let registry = &state.registry;
    let client = &state.client;
    let forwards = groups.iter().filter_map(|group| {
        registry.get(&group.nid).map(|node| async move {
            let _ = registry
                .request(
                    client,
                    &node,
                    "/api/audit/browser",
                    "POST",
                    Some(&group.body),
                    AUDIT_TIMEOUT,
                )
                .await;
        })
    });
    futures_util::future::join_all(forwards).await;
    ok(&json!({"ok": true}))
}
