use crate::runtime::process_links::sync;
use crate::{error::ApiError, state::AppState};
use axum::{Extension, Json, extract::State, http::StatusCode};
use axum::{
    extract::Query,
    response::{IntoResponse, Response},
};
use std::sync::Arc;

#[derive(Default, serde::Deserialize)]
pub struct SyncQuery {
    connection_sync: Option<String>,
    since: Option<String>,
    sdk_launches: Option<String>,
}

pub async fn get(
    State(state): State<AppState>,
    Extension(store): Extension<Arc<sync::Store>>,
    Query(query): Query<SyncQuery>,
) -> Result<Response, ApiError> {
    let sync = query.connection_sync.as_deref() == Some("1");
    let mut guard = if sync {
        Some(store.collector.clone().lock_owned().await)
    } else {
        None
    };
    let cursor = guard.as_ref().map(|g| g.as_deref().unwrap_or(""));
    let (mut report, revision) =
        crate::runtime::process_links::catalog_exchange(&state, true, cursor).await?;
    let unchanged = revision.is_some() && revision.as_deref() == cursor;
    tokio::task::spawn_blocking(move || {
        let pending = query.sdk_launches.as_deref() == Some("1")
            && state
                .metadata
                .as_ref()
                .is_some_and(|store| store.snapshot().add_launch_observations(&mut report));
        let mut response = if let Some(mut guard) = guard.take() {
            let result = store.update(report, query.since.as_deref(), unchanged);
            *guard = if result.is_ok() { revision } else { None };
            drop(guard);
            match result {
                Ok(update) => ([(sync::HEADER, "1")], Json(update)).into_response(),
                Err(report) => Json(report).into_response(),
            }
        } else {
            Json(report).into_response()
        };
        if pending {
            response.headers_mut().insert(
                sync::SDK_LAUNCHES,
                axum::http::HeaderValue::from_static("1"),
            );
        }
        response
    })
    .await
    .map_err(|_| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "process_report_failed",
            "进程关联报告失败",
        )
    })
}

pub async fn post(
    State(state): State<AppState>,
    hub: Option<Extension<super::node_auth::AuthenticatedHub>>,
    Json(body): Json<process_links::Published>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if hub.is_none() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "node_auth_required",
            "进程关联仅接受经过认证的 Hub",
        ));
    }
    if let (Some(metadata), Some(node)) = (&state.metadata, state.local_node_id.as_deref()) {
        let resolved = metadata.resolve_ssh_launches(node, &body)?;
        if !resolved.is_empty() {
            crate::log::transition(
                "info",
                "sdk.launch_resolved",
                serde_json::json!({"uids":resolved}),
            );
            state.ui_events.publish_sessions();
        }
    }
    let count = crate::runtime::process_links::publish(&state, body).await?;
    Ok(Json(serde_json::json!({"linked":count})))
}

pub async fn resources(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(crate::runtime::process_links::resources(&state).await)
}

#[derive(serde::Deserialize)]
pub struct CompactSessionQuery {
    session: process_links::Session,
    #[serde(default)]
    inclusive: bool,
}

pub async fn compact_session_resources(
    State(state): State<AppState>,
    Json(query): Json<CompactSessionQuery>,
) -> Json<serde_json::Value> {
    Json(
        crate::runtime::process_links::session_resource_row(
            &state,
            &query.session,
            query.inclusive,
        )
        .await,
    )
}

#[derive(serde::Deserialize)]
pub struct SessionResourcesQuery {
    uid: String,
    scope: Option<String>,
}

pub async fn session_resources(
    State(state): State<AppState>,
    axum::extract::Query(query): axum::extract::Query<SessionResourcesQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let inclusive = crate::hub::resources::inclusive(query.scope.as_deref())
        .map_err(|message| ApiError::new(StatusCode::BAD_REQUEST, "invalid_scope", message))?;
    let node_id = state
        .local_node_id
        .as_deref()
        .map(str::to_owned)
        .unwrap_or_default();
    let document = state
        .reader
        .run_wait(&state.shutdown, |store| store.list_recent())
        .await?;
    let session = crate::hub::resources::session_from_list(&document, &query.uid, &node_id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "session_not_found", "会话不存在"))?;
    let row =
        crate::runtime::process_links::session_resource_row(&state, &session, inclusive).await;
    Ok(Json(crate::hub::resources::response(vec![row])))
}

#[derive(serde::Deserialize)]
pub struct ProbeBody {
    pub enabled: bool,
    pub lease_id: Option<String>,
    pub lease_seconds: Option<u64>,
}
#[derive(serde::Deserialize)]
pub struct SessionProbeBody {
    pub uid: String,
    pub scope: Option<String>,
    pub enabled: bool,
    pub lease_id: Option<String>,
    pub lease_seconds: Option<u64>,
}

pub async fn node_probe(
    State(state): State<AppState>,
    hub: Option<Extension<super::node_auth::AuthenticatedHub>>,
    Json(body): Json<ProbeBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if hub.is_none() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "node_auth_required",
            "机器探测仅接受经过认证的 Hub",
        ));
    }
    Ok(Json(
        crate::runtime::process_links::probe(
            &state,
            body.enabled,
            body.lease_id,
            body.lease_seconds,
        )
        .await?,
    ))
}

pub async fn session_probe(
    State(state): State<AppState>,
    Json(body): Json<SessionProbeBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    crate::hub::resources::inclusive(body.scope.as_deref())
        .map_err(|message| ApiError::new(StatusCode::BAD_REQUEST, "invalid_scope", message))?;
    let node_id = state.local_node_id.as_deref().unwrap_or_default();
    let document = state
        .reader
        .run_wait(&state.shutdown, |store| store.list_recent())
        .await?;
    crate::hub::resources::session_from_list(&document, &body.uid, node_id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "session_not_found", "会话不存在"))?;
    Ok(Json(
        crate::runtime::process_links::probe(
            &state,
            body.enabled,
            body.lease_id,
            body.lease_seconds,
        )
        .await?,
    ))
}
