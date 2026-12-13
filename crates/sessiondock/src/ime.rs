//! Cross-platform HTTP and WebSocket proxy to an upstream Pinyin Jiajia Web IME
//! server (`ime-server`).
//!
//! Configured via `SESSIONDOCK_IME_URL` (e.g. `http://127.0.0.1:8792`) or an
//! optional `<prefix>/etc/ime.json` (`{"url": "http://127.0.0.1:8792"}`).
//! Keeps zero native/FFI dependencies inside `sessiondock` so Linux, macOS, and
//! Windows targets all build identically.

use std::{
    env,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use axum::{
    body::{Body, Bytes},
    extract::ws::{CloseFrame as AxumCloseFrame, Message as AxumWsMsg, WebSocket},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::{
    Message as TungMsg, client::IntoClientRequest, protocol::CloseFrame as TungCloseFrame,
};
use tokio_util::sync::CancellationToken;

use crate::{
    error::ApiError,
    voice::{MaybeTlsStream, parse_ws_endpoint},
};

pub const IME_BODY_LIMIT: usize = 2 * 1024 * 1024;
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const WS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Deserialize)]
struct ImeConfigFile {
    #[serde(default)]
    url: Option<String>,
}

pub struct ImeService {
    base_url: String,
    client: reqwest::Client,
}

fn read_env(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn is_disabled_sentinel(val: &str) -> bool {
    matches!(
        val.trim().to_ascii_lowercase().as_str(),
        "off" | "0" | "false" | "none" | "disabled"
    )
}

fn valid_http_base(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if (trimmed.starts_with("http://") || trimmed.starts_with("https://")) && trimmed.len() > 8 {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn default_prefix_ime_json() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    let bin_dir = exe.parent()?;
    let prefix_dir = bin_dir.parent()?;
    let candidate = prefix_dir.join("etc").join("ime.json");
    candidate.is_file().then_some(candidate)
}

fn load_url_from_file(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let parsed: ImeConfigFile = serde_json::from_str(&raw).ok()?;
    let url = parsed.url?;
    if is_disabled_sentinel(&url) {
        return None;
    }
    valid_http_base(&url)
}

/// Map a SessionDock `/api/ime/...` path onto the upstream `ime-server` route.
pub fn map_upstream_path(api_path: &str) -> Option<String> {
    match api_path {
        "/api/ime/status" => Some("/health".to_string()),
        "/api/ime/scheme" => Some("/api/v1/scheme".to_string()),
        "/api/ime/compose" => Some("/api/v1/compose".to_string()),
        "/api/ime/commit" => Some("/api/v1/commit".to_string()),
        "/api/ime/user-words" => Some("/api/v1/user-words".to_string()),
        "/api/ime/context" => Some("/api/v1/context".to_string()),
        _ => api_path
            .strip_prefix("/api/ime/context/")
            .filter(|rest| !rest.is_empty() && !rest.contains('/'))
            .map(|rest| format!("/api/v1/context/{rest}")),
    }
}

impl ImeService {
    pub fn from_env() -> Option<Arc<Self>> {
        let base_url = if let Some(env_val) = read_env("SESSIONDOCK_IME_URL") {
            if is_disabled_sentinel(&env_val) {
                return None;
            }
            valid_http_base(&env_val)?
        } else {
            let config_path = read_env("SESSIONDOCK_IME_CONFIG")
                .map(PathBuf::from)
                .or_else(default_prefix_ime_json)?;
            load_url_from_file(&config_path)?
        };

        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(HTTP_TIMEOUT)
            .pool_idle_timeout(Duration::from_secs(60))
            .build()
            .ok()?;

        Some(Arc::new(Self { base_url, client }))
    }

    pub async fn forward_http(
        &self,
        method: Method,
        upstream_path: &str,
        query: Option<&str>,
        body: Option<Bytes>,
        content_type: Option<&str>,
        shutdown: CancellationToken,
    ) -> Result<Response, ApiError> {
        let mut url = format!("{}{}", self.base_url, upstream_path);
        if let Some(q) = query.filter(|q| !q.is_empty()) {
            url.push('?');
            url.push_str(q);
        }

        let req_method = reqwest::Method::from_bytes(method.as_str().as_bytes()).map_err(|_| {
            ApiError::new(
                StatusCode::METHOD_NOT_ALLOWED,
                "invalid_ime_method",
                "不支持的输入法请求方法",
            )
        })?;

        let mut builder = self.client.request(req_method, &url);
        if let Some(ct) = content_type.filter(|s| !s.is_empty()) {
            builder = builder.header(header::CONTENT_TYPE, ct);
        }
        if let Some(bytes) = body.filter(|b| !b.is_empty()) {
            builder = builder.body(bytes);
        }

        let upstream = tokio::select! {
            _ = shutdown.cancelled() => {
                return Err(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "service_shutting_down",
                    "服务正在关闭",
                ));
            }
            res = builder.send() => {
                res.map_err(|err| {
                    ApiError::new(
                        StatusCode::BAD_GATEWAY,
                        "web_ime_upstream_error",
                        format!("输入法后端不可达：{err}"),
                    )
                })?
            }
        };

        let status =
            StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        let resp_ct = upstream
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/json; charset=utf-8")
            .to_string();

        let bytes = tokio::select! {
            _ = shutdown.cancelled() => {
                return Err(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "service_shutting_down",
                    "服务正在关闭",
                ));
            }
            res = upstream.bytes() => {
                res.map_err(|err| {
                    ApiError::new(
                        StatusCode::BAD_GATEWAY,
                        "web_ime_upstream_error",
                        format!("读取输入法响应失败：{err}"),
                    )
                })?
            }
        };

        let mut response = (status, Body::from(bytes)).into_response();
        if let Ok(val) = resp_ct.parse() {
            response.headers_mut().insert(header::CONTENT_TYPE, val);
        }
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
        Ok(response)
    }

    pub async fn handle_ws(self: Arc<Self>, mut client_ws: WebSocket, shutdown: CancellationToken) {
        let ws_url = if let Some(rest) = self.base_url.strip_prefix("https://") {
            format!("wss://{rest}/ws")
        } else if let Some(rest) = self.base_url.strip_prefix("http://") {
            format!("ws://{rest}/ws")
        } else {
            let _ = client_ws.close().await;
            return;
        };

        let upstream = match connect_upstream_ws(&ws_url).await {
            Ok(stream) => stream,
            Err(err) => {
                let _ = client_ws
                    .send(AxumWsMsg::Text(
                        serde_json::json!({
                            "type": "error",
                            "code": "web_ime_upstream_error",
                            "message": err,
                        })
                        .to_string()
                        .into(),
                    ))
                    .await;
                let _ = client_ws.close().await;
                return;
            }
        };

        let (mut c_tx, mut c_rx) = client_ws.split();
        let (mut u_tx, mut u_rx) = upstream.split();

        loop {
            tokio::select! {
                _ = shutdown.cancelled() => {
                    let _ = u_tx.send(TungMsg::Close(None)).await;
                    let _ = c_tx.send(AxumWsMsg::Close(None)).await;
                    break;
                }
                msg = c_rx.next() => {
                    let Some(Ok(frame)) = msg else {
                        let _ = u_tx.send(TungMsg::Close(None)).await;
                        break;
                    };
                    let mapped = match frame {
                        AxumWsMsg::Text(t) => TungMsg::Text(t.to_string().into()),
                        AxumWsMsg::Binary(b) => TungMsg::Binary(b),
                        AxumWsMsg::Ping(p) => TungMsg::Ping(p),
                        AxumWsMsg::Pong(p) => TungMsg::Pong(p),
                        AxumWsMsg::Close(cf) => {
                            let mapped_cf = cf.map(|f| TungCloseFrame {
                                code: f.code.into(),
                                reason: f.reason.to_string().into(),
                            });
                            let _ = u_tx.send(TungMsg::Close(mapped_cf)).await;
                            break;
                        }
                    };
                    if u_tx.send(mapped).await.is_err() {
                        break;
                    }
                }
                msg = u_rx.next() => {
                    let Some(Ok(frame)) = msg else {
                        let _ = c_tx.send(AxumWsMsg::Close(None)).await;
                        break;
                    };
                    let mapped = match frame {
                        TungMsg::Text(t) => AxumWsMsg::Text(t.to_string().into()),
                        TungMsg::Binary(b) => AxumWsMsg::Binary(b),
                        TungMsg::Ping(p) => AxumWsMsg::Ping(p),
                        TungMsg::Pong(p) => AxumWsMsg::Pong(p),
                        TungMsg::Close(cf) => {
                            let mapped_cf = cf.map(|f| AxumCloseFrame {
                                code: f.code.into(),
                                reason: f.reason.to_string().into(),
                            });
                            let _ = c_tx.send(AxumWsMsg::Close(mapped_cf)).await;
                            break;
                        }
                        TungMsg::Frame(_) => continue,
                    };
                    if c_tx.send(mapped).await.is_err() {
                        break;
                    }
                }
            }
        }
    }
}

async fn connect_upstream_ws(
    url: &str,
) -> Result<tokio_tungstenite::WebSocketStream<MaybeTlsStream>, String> {
    let (tls, host, port) = parse_ws_endpoint(url)?;
    let tcp = tokio::time::timeout(
        WS_HANDSHAKE_TIMEOUT,
        TcpStream::connect((host.as_str(), port)),
    )
    .await
    .map_err(|_| "连接输入法 WebSocket 服务超时".to_string())?
    .map_err(|e| format!("无法连接输入法 WebSocket 服务：{e}"))?;
    let _ = tcp.set_nodelay(true);

    let io_stream = if tls {
        let native = native_tls::TlsConnector::new().map_err(|e| format!("TLS 初始化失败：{e}"))?;
        let connector = tokio_native_tls::TlsConnector::from(native);
        let tls_stream = tokio::time::timeout(WS_HANDSHAKE_TIMEOUT, connector.connect(&host, tcp))
            .await
            .map_err(|_| "输入法 TLS 握手超时".to_string())?
            .map_err(|e| format!("输入法 TLS 握手失败：{e}"))?;
        MaybeTlsStream::Tls(Box::new(tls_stream))
    } else {
        MaybeTlsStream::Plain(tcp)
    };

    let request = url
        .into_client_request()
        .map_err(|e| format!("构造输入法 WebSocket 请求失败：{e}"))?;
    let (ws_stream, _) = tokio::time::timeout(
        WS_HANDSHAKE_TIMEOUT,
        tokio_tungstenite::client_async(request, io_stream),
    )
    .await
    .map_err(|_| "输入法 WebSocket 握手超时".to_string())?
    .map_err(|e| format!("输入法 WebSocket 握手失败：{e}"))?;
    Ok(ws_stream)
}
