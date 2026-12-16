use axum::{
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Map, Value, json};

use super::{HubState, Reply, error_json, local::browser_audit, ok, query_str, status};
use crate::{
    hub::{aggregate, namespace, proxy},
    json_compat::truthy,
};

/// Check fleet identities before relation preparation replaces remote UIDs
/// with descriptors that the receiving node cannot fence locally.
/// Lock-free short-circuit via `transfers.has_frozen()` avoids cloning request
/// bodies or allocating frozen JSON when no transfer is executing.
pub(super) fn check_transfer_fence(
    state: &HubState,
    method: &Method,
    path: &str,
    explicit: Option<&str>,
    body: Option<&Map<String, Value>>,
    pairs: &[(String, String)],
) -> Result<Option<Response>, Reply> {
    if *method == Method::GET
        || !state.transfers.has_frozen()
        || crate::api::transfer_fence::readonly(path)
    {
        return Ok(None);
    }
    let mut uids = std::collections::BTreeSet::new();
    crate::api::transfer_fence::path_identities(method, path, &mut uids);
    if let Some(body) = body {
        crate::api::transfer_fence::identities_map(body, &mut uids);
    }
    for (key, value) in pairs {
        crate::api::transfer_fence::identity_pair(key, value, &mut uids);
    }
    if let Some(nid) = explicit {
        let scoped: Vec<String> = uids
            .iter()
            .filter_map(|uid| {
                (!uid.contains('~'))
                    .then(|| namespace::qualify(nid, uid, true).ok())
                    .flatten()
            })
            .collect();
        uids.extend(scoped);
    }
    if state.transfers.frozen()["uids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|uid| uids.contains(uid))
    {
        return Ok(Some(status(
            StatusCode::CONFLICT,
            json!({
                "code":"move_session_locked", "error":"会话正在迁移，已冻结修改操作"
            }),
        )?));
    }
    Ok(None)
}

pub(super) async fn prepare_mutation_body(
    state: &HubState,
    method: &Method,
    path: &str,
    explicit: Option<&str>,
    query: &proxy::Query,
    body: Option<&mut Map<String, Value>>,
) -> Result<Option<tokio::sync::MutexGuard<'static, ()>>, Reply> {
    let registry = &state.registry;
    let client = &state.client;
    if matches!(
        path,
        "/api/term/create"
            | "/api/codex-sdk/create"
            | "/api/native-sdk/create"
            | "/api/exec/create"
    ) && let Some(body) = body
    {
        let query_node = query_str(query, "node");
        crate::hub::relations::prepare_launch_parent(registry, client, body, explicit, query_node)
            .await?;
        crate::hub::relations::prepare_continuation(registry, client, body, explicit, query_node)
            .await?;
        return Ok(None);
    }
    if path == "/api/session/predecessor"
        && let Some(body) = body
    {
        body.remove("remote_predecessor");
        if explicit.is_none() {
            crate::hub::relations::prepare(registry, client, body).await?;
        }
        return Ok(None);
    }
    let nest_writer = if *method == Method::POST && path == "/api/session/nest" {
        Some(crate::hub::nest::WRITER.lock().await)
    } else {
        None
    };
    if path == "/api/session/nest"
        && let Some(body) = body
    {
        body.remove("remote_parent");
        body.remove("move_fence");
        if explicit.is_none() {
            crate::hub::nest::prepare(registry, client, body).await?;
        }
        return Ok(nest_writer);
    }
    if path == "/api/session/transfer/tree"
        && let Some(body) = body
    {
        body.remove("related_uids");
    }
    Ok(nest_writer)
}

pub(super) async fn handle_hub_mutation(
    state: &HubState,
    method: &Method,
    path: &str,
    pairs: &[(String, String)],
    body: Option<Map<String, Value>>,
) -> Result<Result<Response, Option<Map<String, Value>>>, Reply> {
    let registry = &state.registry;
    let client = &state.client;
    if *method == Method::POST
        && matches!(
            path,
            "/api/session/clone"
                | "/api/session/transfer/clone"
                | "/api/session/transfer/start"
                | "/api/session/transfer/cancel"
                | "/api/session/transfer/progress"
        )
    {
        let mut transfer_body = body.unwrap_or_default();
        if path == "/api/session/clone" {
            let uid = transfer_body
                .get("uid")
                .and_then(Value::as_str)
                .unwrap_or("");
            let (source, _) =
                namespace::split(uid, true).map_err(|e| Reply::Invalid(e.to_string()))?;
            transfer_body.insert("target_node".into(), source.into());
        }
        let request =
            serde_json::from_value::<crate::hub::transfer::Request>(Value::Object(transfer_body))
                .map_err(|e| Reply::Invalid(e.to_string()))?;
        let transfers = state.transfers.clone();
        let registry = state.registry.clone();
        let client = state.client.clone();
        // Detached workers own execution and compensation even if the browser sleeps.
        let cancel = path == "/api/session/transfer/cancel";
        let progress = path == "/api/session/transfer/progress";
        let start = path == "/api/session/transfer/start";
        let result = tokio::spawn(async move {
            if start {
                transfers.start(registry, client, request).await
            } else if progress {
                transfers.progress(&registry, &client, &request).await
            } else if cancel {
                transfers.cancel(registry, client, request).await
            } else {
                transfers.execute(registry, client, request).await
            }
        })
        .await;
        return Ok(Ok(match result {
            Ok(Ok(value)) if start => (StatusCode::ACCEPTED, axum::Json(value)).into_response(),
            Ok(Ok(value)) => ok(&value)?,
            Ok(Err(e)) => error_json(StatusCode::CONFLICT, &e.message, &e.code),
            Err(e) => error_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string(), "move_io"),
        }));
    }
    if path == "/api/sessions/delete" {
        let value = Value::Object(body.unwrap_or_default());
        return Ok(Ok(ok(&aggregate::delete(registry, client, &value).await?)?));
    }
    if path == "/api/sessions/fork-visibility" {
        let value = Value::Object(body.unwrap_or_default());
        let value = aggregate::fork_visibility(registry, client, &value).await?;
        // `ok:true` also covers all-failed batches; only confirmed rows
        // justify an invalidation, including batches with some errors.
        if value["updated"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
        {
            state.ui_events.publish_sessions();
        }
        return Ok(Ok(ok(&value)?));
    }
    if path == "/api/trash/purge"
        && body
            .as_ref()
            .and_then(|map| map.get("all"))
            .is_some_and(truthy)
    {
        return Ok(Ok(ok(&aggregate::purge_all(
            registry,
            client,
            pairs,
            &Value::Object(body.unwrap()),
        )
        .await?)?));
    }
    if path == "/api/audit/browser" {
        return Ok(Ok(browser_audit(state, &body.unwrap_or_default()).await?));
    }
    Ok(Err(body))
}
