//! Node-owned noninteractive agent jobs. Only configured native profiles run.
use crate::{
    error::ApiError,
    exec_jobs::{Jobs, Launch},
    state::AppState,
};
use axum::{
    Extension, Json,
    extract::{Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;

fn jobs(state: &AppState) -> Result<Arc<Jobs>, ApiError> {
    state.exec_jobs.clone().ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "exec_disabled",
            "此节点没有启用 exec 的 CLI profile 和私有状态目录",
        )
    })
}

pub(super) async fn create(
    State(state): State<AppState>,
    hub: Option<Extension<super::node_auth::AuthenticatedHub>>,
    Json(mut launch): Json<Launch>,
) -> Result<Json<Value>, ApiError> {
    let jobs = jobs(&state)?;
    // Finish admission even if the Hub disconnects before receiving the receipt.
    tokio::spawn(async move {
        if let Some(receipt) = jobs.previous(&launch.request_id).await? {
            return Ok(Json(receipt));
        }
        match super::lifecycle::prepare_cwd(launch.cwd, false).await? {
            super::lifecycle::PreparedCwd::Ready(cwd) => launch.cwd = cwd,
            super::lifecycle::PreparedCwd::Missing(_) => {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "cwd_missing",
                    "启动目录不存在",
                ));
            }
        }
        let parent = std::mem::take(&mut launch.parent)
            .resolve(&state, hub.is_some())
            .await?;
        jobs.start(launch, parent).await.map(Json)
    })
    .await
    .map_err(crate::exec_jobs::failure)?
}

#[derive(Deserialize)]
pub(super) struct Job {
    job_id: String,
}

pub(super) async fn status(
    State(state): State<AppState>,
    Query(q): Query<Job>,
) -> Result<Json<Value>, ApiError> {
    jobs(&state)?.read(q.job_id, false).await.map(Json)
}
pub(super) async fn output(
    State(state): State<AppState>,
    Query(q): Query<Job>,
) -> Result<Json<Value>, ApiError> {
    jobs(&state)?.read(q.job_id, true).await.map(Json)
}
pub(super) async fn ack(
    State(state): State<AppState>,
    Json(q): Json<Job>,
) -> Result<Json<Value>, ApiError> {
    jobs(&state)?.ack(q.job_id).await.map(Json)
}
