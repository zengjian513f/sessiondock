//! A submission lookup is scoped to the resolved native session. Queue, native
//! consumption and turn completion remain separate observations.
use crate::{error::ApiError, state::AppState};
use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
pub(super) struct Submission {
    uid: String,
    request_id: String,
    #[serde(default)]
    agent: String,
}

pub(super) async fn get(
    State(state): State<AppState>,
    Query(q): Query<Submission>,
) -> Result<Json<Value>, ApiError> {
    let receipt = if q.uid.starts_with("codex:") {
        let thread = super::codex_sdk::input_thread_id(&state, &q.uid, &q.agent).await?;
        let sdk = super::codex_sdk::service(&state)?;
        tokio::task::spawn_blocking(move || sdk.submission(&thread, &q.request_id))
            .await
            .map_err(|e| {
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "submission_read_failed",
                    e.to_string(),
                )
            })?
            .map_err(super::codex_sdk::rpc)?
    } else {
        let target = super::native_sdk::target(&state, &q.uid, &q.agent).await?;
        tokio::task::spawn_blocking(move || {
            state.native_sdks.submission_receipt(&target, &q.request_id)
        })
        .await
        .map_err(|e| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "submission_read_failed",
                e.to_string(),
            )
        })?
        .map_err(|e| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "submission_read_failed",
                e,
            )
        })?
    };
    receipt.map(Json).ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "submission_missing",
            "此会话没有对应的 SDK 提交回执",
        )
    })
}
