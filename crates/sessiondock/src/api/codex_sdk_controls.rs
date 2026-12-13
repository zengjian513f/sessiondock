//! HTTP transport for explicit SDK settings and native shell commands.
use axum::{Json, extract::State};
use serde::Deserialize;
use serde_json::Value;

use super::codex_sdk::{ok_raw, resolve_thread, rpc};
use crate::{error::ApiError, state::AppState};

#[derive(Deserialize)]
pub struct Settings {
    uid: String,
    #[serde(default)]
    agent: String,
    mode: Option<String>,
    approval_policy: Option<Value>,
    sandbox_policy: Option<Value>,
    service_tier: Option<String>,
    model: Option<String>,
    effort: Option<String>,
}

pub async fn settings(
    State(state): State<AppState>,
    Json(body): Json<Settings>,
) -> Result<Json<Value>, ApiError> {
    let (sdk, thread) = resolve_thread(&state, &body.uid, &body.agent).await?;
    ok_raw(
        sdk.controls_settings(
            &thread,
            body.mode.as_deref(),
            body.approval_policy,
            body.sandbox_policy,
            body.service_tier,
            (body.model, body.effort),
        )
        .await
        .map_err(rpc)?,
    )
}

#[derive(Deserialize)]
pub struct Shell {
    uid: String,
    #[serde(default)]
    agent: String,
    command: String,
}

pub async fn shell(
    State(state): State<AppState>,
    Json(body): Json<Shell>,
) -> Result<Json<Value>, ApiError> {
    let (sdk, thread) = resolve_thread(&state, &body.uid, &body.agent).await?;
    ok_raw(
        sdk.controls_shell(&thread, &body.command)
            .await
            .map_err(rpc)?,
    )
}
