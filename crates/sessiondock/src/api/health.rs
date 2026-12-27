//! Local liveness JSON: version, `api_version` 1, and `stage: "read_only"`.
//! Configured metadata is snapshotted off the reactor; an uncertain commit is
//! 503 and is never retried here. Audit counters stay zero with `enabled:false`
//! when intake is unconfigured. This is not old Hub node-protocol compatibility.
use crate::{error::ApiError, state::AppState};
use axum::{Json, extract::State};
use serde::Serialize;

#[derive(Serialize)]
pub struct HealthResponse {
    status: &'static str,
    service: &'static str,
    version: &'static str,
    api_version: u32,
    stage: &'static str,
    /// Browser diagnostics intake counters; `enabled:false` when unconfigured.
    audit: crate::audit::Snapshot,
    runtime_log: serde_json::Value,
}

pub async fn get_health(State(state): State<AppState>) -> Result<Json<HealthResponse>, ApiError> {
    if let Some(metadata) = state.metadata {
        // snapshot() can wait on an admitted fsync transaction's mutex. Keep
        // that wait off the reactor.
        // Health depends on the metadata transaction, not on a session reader
        // being free. Long Windows directory refreshes must not queue it.
        tokio::task::spawn_blocking(move || {
            metadata.snapshot();
        })
        .await
        .map_err(|_| {
            ApiError::new(
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "metadata_unavailable",
                "元数据健康检查未完成",
            )
        })?;
    }
    Ok(Json(HealthResponse {
        status: "ok",
        runtime_log: crate::log::snapshot(),
        service: "sessiondock",
        version: env!("CARGO_PKG_VERSION"),
        api_version: 1,
        stage: "read_only",
        audit: state
            .audit
            .as_ref()
            .map(|service| service.snapshot())
            .unwrap_or_default(),
    }))
}
