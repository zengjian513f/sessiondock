use axum::{
    body::Bytes,
    extract::{
        OriginalUri, State,
        ws::{WebSocketUpgrade, rejection::WebSocketUpgradeRejection},
    },
    http::{HeaderMap, Method, StatusCode, header},
    response::Response,
};

use crate::{error::ApiError, ime, state::AppState};

pub const IME_BODY_LIMIT: usize = ime::IME_BODY_LIMIT;

fn require_ime(state: &AppState) -> Result<&std::sync::Arc<ime::ImeService>, ApiError> {
    state.ime.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "web_ime_unconfigured",
            "未配置拼音加加输入法服务",
        )
    })
}

pub async fn proxy_http(
    State(state): State<AppState>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let service = require_ime(&state)?;
    let upstream_path = ime::map_upstream_path(uri.path()).ok_or_else(|| {
        ApiError::new(StatusCode::NOT_FOUND, "not_found", "未知的输入法接口")
    })?;
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    let payload = if body.is_empty() { None } else { Some(body) };
    service
        .forward_http(
            method,
            &upstream_path,
            uri.query(),
            payload,
            content_type,
            state.shutdown.clone(),
        )
        .await
}

pub async fn ws(
    State(state): State<AppState>,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Result<Response, ApiError> {
    let service = require_ime(&state)?.clone();
    let upgrade = ws.map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_ime_ws",
            "输入法实时连接需使用 WebSocket 升级",
        )
    })?;
    let shutdown = state.shutdown.clone();
    Ok(upgrade.on_upgrade(move |socket| service.handle_ws(socket, shutdown)))
}
