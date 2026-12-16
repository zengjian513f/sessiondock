use std::{net::SocketAddr, sync::Arc};

use axum::{
    body::Body,
    http::{HeaderMap, Method, StatusCode},
    response::Response,
};
use serde_json::{Map, Value, json};

use super::{AUDIT_TIMEOUT, HubState, NOT_REGISTERED, Reply, closing, ok, status};
use crate::hub::{
    aggregate,
    proxy::{self, BUILD_CHECKED_PATHS, Forward, Upload, json_response},
};

/// Store locally even if the node link fails, and copy metadata into the
/// node's existing audit intake so its next bug bundle includes the Hub hop.
fn terminal_observer(
    state: &HubState,
    target: crate::hub::client::Target,
    node_id: &str,
    query: &proxy::Query,
) -> Option<crate::hub::terminal_transport::Observer> {
    let audit = state.audit.clone()?;
    let field = |key: &str| {
        query
            .get(key)
            .and_then(|v| v.first())
            .cloned()
            .unwrap_or_default()
    };
    let (page, uid, connection, name) = (
        field("page"),
        field("uid"),
        field("connection"),
        field("name"),
    );
    let node_id = node_id.to_owned();
    let build = state.assets.build.clone();
    let client = state.client.clone();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Value>(16);
    let forwarding_audit = audit.clone();
    tokio::spawn(async move {
        while let Some(body) = rx.recv().await {
            let result = client
                .json(
                    &target,
                    "POST",
                    "/api/audit/browser",
                    Some(&body),
                    AUDIT_TIMEOUT,
                )
                .await;
            let failure = match result {
                Ok((status, value)) if (200..300).contains(&status) && value["dropped"] != true => {
                    None
                }
                Ok((status, _)) => Some(json!({"status": status})),
                Err(error) => Some(json!({"code": error.code()})),
            };
            if let Some(failure) = failure {
                forwarding_audit.record(
                    "hub.terminal.audit_forward_failed",
                    "terminal",
                    json!({"connection": body["events"][0]["connection_id"], "failure": failure}),
                );
            }
        }
    });
    Some(Arc::new(move |mut data| {
        let timestamp = crate::audit::query::rfc3339(std::time::SystemTime::now());
        data["connection"] = json!(connection);
        data["page_id"] = json!(page);
        data["uid"] = json!(uid);
        data["name"] = json!(name);
        data["node_id"] = json!(node_id);
        data["observer"] = json!("hub");
        data["observed_at"] = json!(timestamp);
        audit.record("hub.terminal.transport", "terminal", data.clone());
        let body = json!({"page_id": page, "uid": uid, "_build": build,
            "events": [{"event": "hub.terminal.transport", "ts": timestamp,
                "connection_id": connection, "data": data}]});
        if tx.try_send(body).is_err() {
            audit.record(
                "hub.terminal.audit_forward_dropped",
                "terminal",
                json!({"connection": connection}),
            );
        }
    }))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn forward_to_node(
    state: &HubState,
    explicit: Option<&str>,
    method: &Method,
    path: &str,
    query: proxy::Query,
    body: Option<Map<String, Value>>,
    upload: Option<Upload>,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
    upgrade: Option<hyper::upgrade::OnUpgrade>,
) -> Result<Response, Reply> {
    let registry = &state.registry;
    let client = &state.client;
    let resolved = proxy::resolve(explicit, method.as_str(), path, query, body)?;
    let Some(node) = registry.get(&resolved.nid) else {
        return status(StatusCode::NOT_FOUND, json!({"error": NOT_REGISTERED}));
    };
    if registry.offline(&node.id) && !registry.recheck(client, &node).await {
        let health = registry.state(&node.id).unwrap_or_default();
        let response = json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({
                "error": format!("{} 离线：{}", node.name,
                    health.error.as_deref().unwrap_or("中央站未能连接该机器")),
                "node_offline": true, "node_id": node.id, "offline_since": health.offline_since,
            }),
        );
        return Err(Reply::Response(Box::new(closing(response))));
    }
    if *method == Method::POST
        && BUILD_CHECKED_PATHS.contains(&resolved.path.as_str())
        && resolved
            .body
            .as_ref()
            .and_then(|map| map.get("_build"))
            .and_then(Value::as_str)
            != Some(state.assets.build.as_str())
    {
        return status(
            StatusCode::CONFLICT,
            json!({"error": "页面版本已过期，请重新加载", "reload": true,
                "build": state.assets.build}),
        );
    }
    let target = registry
        .target(&node)
        .map_err(|_| Reply::Invalid(NOT_REGISTERED.into()))?;
    let display_ip = proxy::display_ip(headers, peer.map(|address| address.ip()));
    let terminal_observer = (resolved.path == "/api/term/attach")
        .then(|| terminal_observer(state, target.clone(), &node.id, &resolved.query))
        .flatten();
    let response = proxy::proxy(
        client,
        &target,
        &node,
        state.shutdown.clone(),
        Forward {
            nest_registry: state.registry.clone(),
            method: method.as_str(),
            path: &resolved.path,
            query: &resolved.query,
            body: resolved.body.as_ref(),
            upload,
            browser: headers,
            display_ip: &display_ip,
            upgrade,
            terminal_observer,
        },
    )
    .await?;
    if *method == Method::POST
        && resolved.path == "/api/session/transfer/tree"
        && response.status().is_success()
    {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .map_err(|_| Reply::Upstream)?;
        let mut tree: Value = serde_json::from_slice(&bytes).map_err(|_| Reply::Upstream)?;
        let inventory =
            aggregate::sessions(registry, client, &[("force".into(), "1".into())]).await?;
        crate::hub::nest::complete_transfer_tree(client, &target, &node, &inventory, &mut tree)
            .await?;
        return ok(&tree);
    }
    if *method == Method::POST
        && response.status().is_success()
        && matches!(
            resolved.path.as_str(),
            "/api/session/star"
                | "/api/session/group"
                | "/api/session/nest"
                | "/api/session/predecessor"
                | "/api/sessions/fork-visibility"
                | "/api/groups"
        )
    {
        // The proxy already buffered these JSON replies. Preserve their bytes
        // and headers while checking the node's confirmed write result; the
        // Hub's independent snapshot observer can miss the same intermediate
        // metadata state as the node's observer.
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX)
            .await
            .map_err(|_| Reply::Upstream)?;
        if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
            let written = match resolved.path.as_str() {
                "/api/sessions/fork-visibility" => value["updated"]
                    .as_array()
                    .is_some_and(|rows| !rows.is_empty()),
                "/api/groups" => value["groups"].is_array(),
                _ => value["ok"] == true,
            };
            if written {
                state.ui_events.publish_sessions();
            }
        }
        return Ok(Response::from_parts(parts, Body::from(bytes)));
    }
    // Composers on other Hub pages read their draft at once; drafts written
    // directly on a node reach them through the input CHECK instead.
    if *method == Method::POST
        && response.status().is_success()
        && matches!(
            resolved.path.as_str(),
            "/api/session/conversation"
                | "/api/session/conversation/send"
                | "/api/session/conversation/import"
        )
    {
        state.ui_events.publish_drafts();
    }
    Ok(response)
}
