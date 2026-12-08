//! Explicit-directory development transport only; legacy CLI actions stay gated.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::{
    Extension, Json,
    extract::{
        ConnectInfo, Query, RawQuery, State,
        rejection::{JsonRejection, QueryRejection},
        ws::{WebSocketUpgrade, rejection::WebSocketUpgradeRejection},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    error::ApiError,
    hub::proxy::display_ip,
    state::AppState,
    terminal::{
        Claimant, ExpectedTarget, InputPayload, TerminalError, TerminalService, UnleasedTarget,
        device::device_label, input,
    },
};

impl From<TerminalError> for ApiError {
    fn from(error: TerminalError) -> Self {
        Self::new(
            StatusCode::from_u16(error.status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
            error.code,
            error.message,
        )
    }
}

fn enabled(state: &AppState) -> Result<&std::sync::Arc<TerminalService>, ApiError> {
    state.terminal.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "terminal_disabled",
            "终端传输未启用：必须显式配置隔离的 ptyhost 目录",
        )
    })
}

#[derive(Deserialize)]
pub struct ClaimRequest {
    #[serde(deserialize_with = "python_string")]
    name: String,
    #[serde(deserialize_with = "python_string")]
    page: String,
    #[serde(default)]
    uid: Option<String>,
    #[serde(default)]
    instance_id: Option<String>,
    #[serde(default)]
    record_id: Option<String>,
    #[serde(default)]
    launch_id: Option<String>,
    #[serde(default)]
    force: Value,
    // Legacy post() adds these diagnostics. They confer no authority and are
    // not logged, stored, or forwarded to the host.
    #[serde(default)]
    _build: Value,
    #[serde(default)]
    _trace_id: Value,
    #[serde(default)]
    _page_id: Value,
}

fn python_string<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let raw = <Box<serde_json::value::RawValue>>::deserialize(deserializer)?;
    python_id_value(raw.get(), false).map_err(serde::de::Error::custom)
}

fn python_truthy(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
        Value::Bool(true) => true,
    }
}

/// The claimant's ownership label. Only the
/// authenticated node listener trusts the hub's forwarded `X-Real-IP` /
/// `X-Forwarded-For`; on the browser listener the TCP peer is the label, so a
/// page cannot pick its own. Display only — it never enters lease identity.
fn claimant_ip(hub: bool, headers: &HeaderMap, peer: Option<IpAddr>) -> IpAddr {
    let untrusted = HeaderMap::new();
    display_ip(if hub { headers } else { &untrusted }, peer)
        .parse()
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

/// Correlate node-side claim processing with browser header/body deadlines.
/// Response-ready means the handler completed, not that the browser received it.
pub async fn claim(
    state: State<AppState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    hub: Option<Extension<super::node_auth::AuthenticatedHub>>,
    headers: HeaderMap,
    body: Result<Json<ClaimRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let started = std::time::Instant::now();
    let audit = state.audit.clone();
    let text = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    };
    let trace_id = text("x-sessiondock-trace");
    let page_id = text("x-sessiondock-page");
    let build = text("x-sessiondock-build");
    let uid = body
        .as_ref()
        .ok()
        .and_then(|body| body.uid.clone())
        .unwrap_or_default();
    let name = body
        .as_ref()
        .ok()
        .map(|body| body.name.clone())
        .unwrap_or_default();
    let record = |event, status: Option<u16>| {
        if let Some(audit) = &audit {
            audit.record(crate::audit::query::ServerEvent {
                event,
                category: "terminal",
                severity: "info",
                uid: &uid,
                trace_id: &trace_id,
                page_id: &page_id,
                build: &build,
                data: json!({"name": name, "status": status,
                    "elapsed_ms": started.elapsed().as_secs_f64() * 1000.0}),
            });
        }
    };
    record("terminal.claim.received", None);
    let result = claim_inner(state, peer, hub, headers, body).await;
    let status = match &result {
        Ok(response) => response.status(),
        Err(error) => error.status,
    };
    record("terminal.claim.response_ready", Some(status.as_u16()));
    result
}

async fn claim_inner(
    State(state): State<AppState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    hub: Option<Extension<super::node_auth::AuthenticatedHub>>,
    headers: HeaderMap,
    body: Result<Json<ClaimRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let service = enabled(&state)?;
    let Json(body) = body.map_err(|error| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            return ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "body_too_large",
                "终端预约请求体过大",
            );
        }
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_claim",
            "终端预约请求格式无效",
        )
    })?;
    let _kiro_mode = if let Some(uid) = body.uid.as_deref().filter(|uid| uid.starts_with("kiro:")) {
        Some(state.native_sdks.kiro_mode_lock(uid).lock_owned().await)
    } else {
        None
    };
    let ip = claimant_ip(
        hub.is_some(),
        &headers,
        peer.map(|Extension(ConnectInfo(address))| address.ip()),
    );
    let claimant = Claimant {
        ip,
        label: device_label(
            headers
                .get(header::USER_AGENT)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default(),
        ),
    };
    let result = tokio::select! {
        biased;
        _ = state.shutdown.cancelled() => return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "shutdown", "服务正在关闭")),
        result = async {
            match (&body.uid,&body.instance_id,&body.record_id,&body.launch_id) {
                (None,None,None,None) => service.claim(&body.name,&body.page,claimant,python_truthy(&body.force)).await.map_err(ApiError::from),
                (None,Some(instance),Some(record),Some(launch)) => {
                    let target=launch_target(&state,&body.name,record,launch,instance).await?;
                    service.claim_launch(target,&body.page,claimant,python_truthy(&body.force)).await.map_err(ApiError::from)
                }
                (Some(uid),Some(instance),None,None) => {
                    if uid.starts_with("kiro:") && state.native_sdks.loaded_uids().contains(uid) {
                        return Err(ApiError::new(
                            StatusCode::CONFLICT,
                            "sdk_session_busy",
                            "该 Kiro 会话正在 SDK 模式中运行，请先停止 SDK 会话再切换到 CLI 终端。",
                        ));
                    }
                    let observed=super::runtime::observe(&state).await?.ok_or_else(binding_unavailable)?;
                    let target=observed.hosts.iter().filter_map(|host|host.bound_target()).find(|target|
                        target.name()==body.name && target.uid()==uid && target.instance_id()==instance
                    ).ok_or_else(binding_unavailable)?;
                    authorize_native(&state,target).await?;
                    service.claim_bound(target,&body.page,claimant,python_truthy(&body.force)).await.map_err(ApiError::from)
                }
                _ => Err(binding_unavailable()),
            }
        } => result?,
    };
    let status = StatusCode::from_u16(result.status()).unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
    // A holder at the claimant's own display address is "another page", not a
    // place: the page then drops the address from its takeover prompt.
    let same_address = status == StatusCode::CONFLICT && result.owner().ip == ip;
    let mut body = result.into_api_json();
    if let (StatusCode::CONFLICT, Value::Object(fields)) = (status, &mut body) {
        fields.insert("same_address".into(), Value::Bool(same_address));
    }
    Ok((status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response())
}

#[derive(Deserialize)]
#[serde(default)]
pub struct AttachQuery {
    name: String,
    page: String,
    token: String,
    /// Client display/audit identifier, never an ownership connection ID.
    connection: String,
    cols: u16,
    rows: u16,
    uid: Option<String>,
    instance_id: Option<String>,
    record_id: Option<String>,
    launch_id: Option<String>,
    /// `grid` streams the server-side grid protocol instead of raw bytes.
    mode: String,
    /// Opt in to application heartbeats; older clients keep literal text input.
    heartbeat: String,
}

impl Default for AttachQuery {
    fn default() -> Self {
        Self {
            name: String::new(),
            page: String::new(),
            token: String::new(),
            connection: String::new(),
            cols: 120,
            rows: 32,
            uid: None,
            instance_id: None,
            record_id: None,
            launch_id: None,
            mode: String::new(),
            heartbeat: String::new(),
        }
    }
}

pub async fn attach(
    State(state): State<AppState>,
    query: Result<Query<AttachQuery>, QueryRejection>,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Result<Response, ApiError> {
    let service = enabled(&state)?;
    let Query(query) = query.map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_attach",
            "终端连接参数无效",
        )
    })?;
    let _kiro_mode = if let Some(uid) = query.uid.as_deref().filter(|uid| uid.starts_with("kiro:"))
    {
        Some(state.native_sdks.kiro_mode_lock(uid).lock_owned().await)
    } else {
        None
    };
    let binding_validation = match (
        &query.uid,
        &query.instance_id,
        &query.record_id,
        &query.launch_id,
    ) {
        (None, None, None, None) => Ok(()),
        (Some(uid), Some(instance), None, None) => {
            async {
                if uid.starts_with("kiro:") && state.native_sdks.loaded_uids().contains(uid) {
                    return Err(ApiError::new(
                        StatusCode::CONFLICT,
                        "sdk_session_busy",
                        "该 Kiro 会话正在 SDK 模式中运行，请先停止 SDK 会话再切换到 CLI 终端。",
                    ));
                }
                let observed = super::runtime::observe(&state)
                    .await?
                    .ok_or_else(binding_unavailable)?;
                let target = observed
                    .hosts
                    .iter()
                    .filter_map(|host| host.bound_target())
                    .find(|target| {
                        target.name() == query.name
                            && target.uid() == uid
                            && target.instance_id() == instance
                    })
                    .ok_or_else(binding_unavailable)?;
                authorize_native(&state, target).await
            }
            .await
        }
        (None, Some(instance), Some(record), Some(launch)) => {
            launch_target(&state, &query.name, record, launch, instance)
                .await
                .map(|_| ())
        }
        _ => Err(binding_unavailable()),
    };
    if let Err(error) = binding_validation {
        service.cancel_reservation(&query.name, &query.page, &query.token);
        return Err(error);
    }
    let size = match crate::terminal::terminal_size(query.cols, query.rows) {
        Ok(size) => size,
        Err(error) => {
            service.cancel_reservation(&query.name, &query.page, &query.token);
            return Err(error.into());
        }
    };
    let ws = match ws {
        Ok(ws) => ws,
        Err(_) => {
            service.cancel_reservation(&query.name, &query.page, &query.token);
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "websocket_required",
                "需要有效的 WebSocket 升级请求",
            ));
        }
    };
    if state.shutdown.is_cancelled() {
        service.cancel_reservation(&query.name, &query.page, &query.token);
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "shutdown",
            "服务正在关闭",
        ));
    }
    let prepared = match match (
        &query.uid,
        &query.instance_id,
        &query.record_id,
        &query.launch_id,
    ) {
        (None, None, None, None) => service.prepare(&query.name, &query.page, &query.token),
        (None, Some(instance), Some(_), Some(launch)) => {
            service.prepare_launch(&query.name, &query.page, &query.token, launch, instance)
        }
        (Some(uid), Some(instance), None, None) => {
            service.prepare_bound(&query.name, &query.page, &query.token, uid, instance)
        }
        _ => return Err(binding_unavailable()),
    } {
        Ok(prepared) => prepared,
        Err(error) => {
            service.cancel_reservation(&query.name, &query.page, &query.token);
            return Err(error.into());
        }
    };
    // WebSocket frames up to 8 MiB are accepted. HTTP send/paste keeps the
    // ptyhost guarded-operation 1 MiB ceiling.
    let max_input = service.limits().max_host_frame_bytes;
    let mode = if query.mode == "grid" {
        crate::terminal::AttachMode::Grid
    } else {
        crate::terminal::AttachMode::Bytes
    };
    let mut prepared = prepared
        .with_mode(mode)
        .with_heartbeat(query.heartbeat == "1");
    if let Some(audit) = state.audit.clone() {
        prepared = prepared.with_observer(io_observer(audit, &query));
    }
    Ok(ws
        .read_buffer_size(16 * 1024)
        .write_buffer_size(0)
        .max_write_buffer_size(128 * 1024)
        .max_message_size(usize::MAX)
        .max_frame_size(max_input)
        // Upgrade failures drop the callback's PreparedAttachment guard; do not
        // log the rejection, request URI, token, or peer's arbitrary text.
        .on_failed_upgrade(|_| {})
        .on_upgrade(move |socket| prepared.run(socket, size, state.shutdown)))
}

/// Server-side receipts of one attach: when browser frames reached this node
/// and how long their host writes took, output handed to the browser socket,
/// and the close. With the page's `terminal.input`/`output_received` rows they
/// place a missing echo in the browser link, this node, or the CLI.
fn io_observer(
    audit: std::sync::Arc<crate::audit::AuditService>,
    query: &AttachQuery,
) -> crate::terminal::receipts::IoObserver {
    use crate::terminal::receipts::{IoDirection, IoReceipt};
    let (name, page, connection) = (
        query.name.clone(),
        query.page.clone(),
        query.connection.clone(),
    );
    let uid = query.uid.clone().unwrap_or_default();
    std::sync::Arc::new(move |receipt| {
        let (event, severity, data) = match receipt {
            IoReceipt::Progress(mut data) => {
                let snapshot = audit.snapshot();
                data["audit_dropped_events"] = json!(snapshot.dropped_events);
                data["audit_write_errors"] = json!(snapshot.write_errors);
                data["name"] = json!(name);
                data["connection"] = json!(connection);
                ("terminal.transport.progress", "info", data)
            }
            IoReceipt::Window {
                direction,
                frames,
                bytes,
                span_ms,
                max_write_ms,
            } => (
                match direction {
                    IoDirection::Input => "terminal.input.written",
                    IoDirection::Output => "terminal.output.sent",
                },
                if max_write_ms >= 1000.0 {
                    "warning"
                } else {
                    "info"
                },
                json!({"name": name, "connection": connection, "frames": frames,
                    "bytes": bytes, "span_ms": span_ms, "max_write_ms": max_write_ms}),
            ),
            IoReceipt::Closed { code, reason } => (
                "terminal.attach.closed",
                if code == 1000 { "info" } else { "warning" },
                json!({"name": name, "connection": connection, "code": code, "reason": reason}),
            ),
        };
        audit.record(crate::audit::query::ServerEvent {
            event,
            category: "terminal",
            severity,
            uid: &uid,
            trace_id: "",
            page_id: &page,
            build: "",
            data,
        });
    })
}

fn binding_unavailable() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "terminal_binding_unavailable",
        "无法确认会话与终端实例的唯一关联；请刷新，不会降级按名称连接。",
    )
}

/// HTTP input under the same lease as WebSocket attach, or — with an empty
/// `token` and the pinned identity — from a page holding no lease, refused
/// while any lease exists. Exactly one of `data`, `paste` or `keys` is
/// accepted. `paste` uses the host's bracketed-paste path; composers on the
/// raw path send Enter separately after its acknowledgement.
#[derive(Deserialize)]
pub struct SendRequest {
    name: String,
    page: String,
    token: String,
    #[serde(default)]
    uid: Option<String>,
    #[serde(default)]
    instance_id: Option<String>,
    #[serde(default)]
    record_id: Option<String>,
    #[serde(default)]
    launch_id: Option<String>,
    #[serde(default)]
    data: Option<String>,
    #[serde(default)]
    paste: Option<String>,
    #[serde(default)]
    keys: Option<Vec<String>>,
    #[serde(default)]
    #[serde(deserialize_with = "python_string")]
    _build: String,
    #[serde(default)]
    _trace_id: Value,
    #[serde(default)]
    _page_id: Value,
}

fn invalid_input(message: &'static str) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, "invalid_terminal_input", message)
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct GridHistoryQuery {
    name: String,
    page: String,
    token: String,
    uid: Option<String>,
    instance_id: Option<String>,
    record_id: Option<String>,
    launch_id: Option<String>,
    from: usize,
    to: usize,
}

/// `GET /api/term/grid/history`: grid-protocol scrollback rows `[from, to)`
/// (absolute history line numbers, 0 = oldest) for the page's own console
/// lease. Read-only; the host caps a page at 2000 rows.
pub async fn grid_history(
    State(state): State<AppState>,
    query: Result<Query<GridHistoryQuery>, QueryRejection>,
) -> Result<Json<Value>, ApiError> {
    let service = enabled(&state)?;
    let Query(query) = query
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "invalid_history", "历史行参数无效"))?;
    if query.to <= query.from {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_history",
            "历史行范围无效",
        ));
    }
    let _kiro_mode = if let Some(uid) = query.uid.as_deref().filter(|uid| uid.starts_with("kiro:"))
    {
        Some(state.native_sdks.kiro_mode_lock(uid).lock_owned().await)
    } else {
        None
    };
    let expected = match (
        &query.uid,
        &query.instance_id,
        &query.record_id,
        &query.launch_id,
    ) {
        (None, None, None, None) => ExpectedTarget::Raw,
        (Some(uid), Some(instance), None, None) => ExpectedTarget::Native { uid, instance },
        (None, Some(instance), Some(record), Some(launch)) => {
            if record.len() != 32 || launch.len() != 32 || instance.len() != 32 {
                return Err(binding_unavailable());
            }
            ExpectedTarget::Launch { launch, instance }
        }
        _ => return Err(binding_unavailable()),
    };
    let reply = service
        .grid_rows(
            &query.name,
            &query.page,
            &query.token,
            expected,
            query.from,
            query.to,
        )
        .await?;
    Ok(Json(json!({
        "rows": reply.rows, "from": reply.from, "to": reply.to, "total": reply.total,
    })))
}

pub async fn send(
    State(state): State<AppState>,
    hub: Option<Extension<super::node_auth::AuthenticatedHub>>,
    body: Result<Json<SendRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let service = enabled(&state)?;
    let Json(body) = body.map_err(|error| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            return ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "terminal_input_too_large",
                "终端输入请求体过大",
            );
        }
        invalid_input("终端输入请求格式无效")
    })?;
    let payload = match (body.data, body.paste, body.keys) {
        (Some(data), None, None) => {
            // The legacy page gates text writes on the served asset build so a
            // tab that outlived a deployment cannot keep typing blindly.
            if hub.is_none() && body._build != state.assets.build {
                return Ok((
                    StatusCode::CONFLICT,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({
                        "error": "页面版本已过期，请重新加载整个网页后再输入",
                        "code": "stale_build",
                        "reload": true,
                        "build": state.assets.build,
                    })),
                )
                    .into_response());
            }
            if data.is_empty() {
                return Err(invalid_input("终端输入为空"));
            }
            if data.len() > input::MAX_INPUT_BYTES {
                return Err(ApiError::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "terminal_input_too_large",
                    "单次终端输入不能超过 1 MiB",
                ));
            }
            InputPayload::Text(data)
        }
        (None, Some(paste), None) => {
            if hub.is_none() && body._build != state.assets.build {
                return Ok((
                    StatusCode::CONFLICT,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({
                        "error": "页面版本已过期，请重新加载整个网页后再输入",
                        "code": "stale_build",
                        "reload": true,
                        "build": state.assets.build,
                    })),
                )
                    .into_response());
            }
            if paste.is_empty() {
                return Err(invalid_input("终端粘贴内容为空"));
            }
            if paste.len() > crate::terminal::MAX_PASTE_BYTES {
                return Err(ApiError::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "terminal_input_too_large",
                    "单次终端粘贴不能超过 1 MiB",
                ));
            }
            InputPayload::Paste(paste)
        }
        (None, None, Some(keys)) => {
            let (names, _) = input::map_keys(&keys).map_err(|error| match error {
                input::KeyError::Empty => invalid_input("keys 不能为空"),
                input::KeyError::TooMany => invalid_input("单次最多 256 个按键"),
                input::KeyError::TooLarge => ApiError::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "terminal_input_too_large",
                    "单次终端输入不能超过 1 MiB",
                ),
                input::KeyError::Unknown(_) => invalid_input("按键名不能为空且不能超过 256 字节"),
            })?;
            InputPayload::Keys(names)
        }
        _ => return Err(invalid_input("必须且只能提供 data、paste 或 keys 之一")),
    };
    let _kiro_mode = if let Some(uid) = body.uid.as_deref().filter(|uid| uid.starts_with("kiro:")) {
        Some(state.native_sdks.kiro_mode_lock(uid).lock_owned().await)
    } else {
        None
    };
    let expected = match (
        &body.uid,
        &body.instance_id,
        &body.record_id,
        &body.launch_id,
    ) {
        (None, None, None, None) => ExpectedTarget::Raw,
        (Some(uid), Some(instance), None, None) => {
            if uid.starts_with("kiro:") && state.native_sdks.loaded_uids().contains(uid) {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "sdk_session_busy",
                    "该 Kiro 会话正在 SDK 模式中运行，请先停止 SDK 会话再切换到 CLI 终端。",
                ));
            }
            ExpectedTarget::Native { uid, instance }
        }
        (None, Some(instance), Some(record), Some(launch)) => {
            if record.len() != 32 || launch.len() != 32 || instance.len() != 32 {
                return Err(binding_unavailable());
            }
            ExpectedTarget::Launch { launch, instance }
        }
        _ => return Err(binding_unavailable()),
    };
    let receipt = tokio::select! {
        biased;
        _ = state.shutdown.cancelled() => return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "shutdown", "服务正在关闭")),
        result = async {
            if !body.token.is_empty() {
                return service
                    .send_input(&body.name, &body.page, &body.token, expected, payload)
                    .await
                    .map_err(ApiError::from);
            }
            // An empty token is a page that holds no console lease here (the
            // conversation view's Esc, question cards and Grok text). The
            // pinned instance is resolved exactly like a claim; the service
            // then applies the ordinary-claimant rule under the per-name gate.
            match (&body.uid, &body.instance_id, &body.record_id, &body.launch_id) {
                (Some(uid), Some(instance), None, None) => {
                    let observed = super::runtime::observe(&state).await?.ok_or_else(binding_unavailable)?;
                    let target = observed.hosts.iter().filter_map(|host| host.bound_target()).find(|target|
                        target.name() == body.name && target.uid() == uid && target.instance_id() == instance
                    ).ok_or_else(binding_unavailable)?;
                    authorize_native(&state, target).await?;
                    service.send_input_unleased(UnleasedTarget::Native(target), payload).await.map_err(ApiError::from)
                }
                (None, Some(instance), Some(record), Some(launch)) => {
                    let target = launch_target(&state, &body.name, record, launch, instance).await?;
                    service.send_input_unleased(UnleasedTarget::Launch(&target), payload).await.map_err(ApiError::from)
                }
                // Without a lease there is no name-only write to a host.
                _ => Err(binding_unavailable()),
            }
        } => result?,
    };
    Ok((
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        // `acknowledged` is the host's PTY write acknowledgement. Whether the
        // CLI processed the bytes is unknown here and is not claimed.
        Json(json!({"ok":true,"bytes":receipt.bytes,"acknowledged":true,"processed":"unknown"})),
    )
        .into_response())
}

/// Legacy scroll protocol. The ptyhost backend has no copy-mode or server-side
/// scroll position: `scroll` returns 0 and lets the browser xterm scroll its
/// own buffer, and `leave_copy_mode` is a no-op.
/// The host's `capture` operation is a text snapshot, not a view state, so no
/// PTY write, key translation, or host I/O happens here at all.
#[derive(Deserialize)]
pub struct ScrollRequest {
    name: String,
    #[serde(default)]
    up: Value,
    #[serde(default = "default_scroll_lines")]
    lines: Value,
    #[serde(default)]
    cancel: Value,
    #[serde(default)]
    _build: Value,
    #[serde(default)]
    _trace_id: Value,
    #[serde(default)]
    _page_id: Value,
}

fn default_scroll_lines() -> Value {
    json!(3)
}

pub async fn scroll(
    State(state): State<AppState>,
    body: Result<Json<ScrollRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let service = enabled(&state)?;
    let Json(body) = body.map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_scroll",
            "终端滚动请求格式无效",
        )
    })?;
    if !service.has_host(&body.name).await? {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "terminal_missing",
            "指定目录中没有这个终端 host",
        ));
    }
    // Direction and cancel are accepted for the legacy request shape; there is
    // no server-side position to move, so both are no-ops here.
    let _ = (body.up, body.lines, body.cancel);
    Ok((
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"pos":0,"scrollback":"browser"})),
    )
        .into_response())
}
async fn authorize_native(
    state: &AppState,
    target: &ptyhost_client::BoundTarget,
) -> Result<(), ApiError> {
    if target.source().as_str() == "kiro"
        && state
            .native_sdks
            .loaded_uids()
            .iter()
            .any(|uid| uid == target.uid())
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "sdk_session_busy",
            "该 Kiro 会话正在 SDK 模式中运行，请先停止 SDK 会话再切换到 CLI 终端。",
        ));
    }
    if target.origin_launch_id().is_some() {
        super::lifecycle::enabled(state)?
            .authorize_native(target)
            .await
            .map_err(super::lifecycle::failure)?;
    }
    Ok(())
}
pub(super) async fn launch_target(
    state: &AppState,
    name: &str,
    record: &str,
    launch: &str,
    instance: &str,
) -> Result<std::sync::Arc<ptyhost_client::LaunchTarget>, ApiError> {
    if record.len() != 32 || launch.len() != 32 || instance.len() != 32 {
        return Err(binding_unavailable());
    }
    let target = super::lifecycle::enabled(state)?
        .target(record.into())
        .await
        .map_err(super::lifecycle::failure)?;
    if target.name() != name || target.launch_id() != launch || target.instance_id() != instance {
        return Err(binding_unavailable());
    }
    Ok(target)
}
/// A resolved row is kept for 600 s; a finished
/// Rust receipt (Exited/Failed) leaves `term/list.pending` this long after
/// its terminal state was recorded. It stays queryable by record id.
pub const PENDING_ARCHIVE_AFTER: u64 = 600;

/// Whether a receipt still belongs in the sidebar's pending list: not
/// discarded by the operator and, for an agent launch, not finished for
/// longer than [`PENDING_ARCHIVE_AFTER`] (an agent session's own record is
/// its native transcript; the receipt is only the launch, and its host is
/// started with `--no-record`). A finished shell receipt is the SSH session
/// itself, so it stays listed until 删除 exactly like an agent session's
/// row: with its final screen (open = read-only last content) or without one
/// (open = "no final screen"). A finished agent receipt with no recorded time (an
/// older ledger) is archived at once.
fn pending_listed(record: &crate::lifecycle::model::Record, now: u64) -> bool {
    use crate::lifecycle::model::State;
    if record.discarded() {
        return false;
    }
    if matches!(record.state(), State::Exited | State::Failed) {
        if record.spec().source() == crate::lifecycle::model::Source::Shell {
            return true;
        }
        return record
            .finished_at()
            .is_some_and(|finished| now.saturating_sub(finished) < PENDING_ARCHIVE_AFTER);
    }
    true
}

/// `GET /api/term/list`: the managed panes with their verified session
/// identity, the pending receipts and the source table. The assembled body
/// is served for [`crate::polls::TERM_LIST_TTL`]
/// (`polls::PollCache`) and dropped at once by any lifecycle mutation
/// (create, kill, takeover, bind, stop, discard: the service generation).
/// `?force=1` bypasses it and the shared
/// managed observation. The list authorizes nothing, so it reads the
/// shared observation (`runtime::shared`, 2 s) that `/api/live` reads;
/// claim, attach, stop and process-evidence binding keep their fresh probes.
pub async fn list(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
) -> Result<Response, ApiError> {
    let force = query
        .as_deref()
        .is_some_and(|query| query.split('&').any(|pair| pair == "force=1"));
    if let Some(project) = query
        .as_deref()
        .and_then(crate::project_scope::ProjectScope::from_query)
    {
        let mut response = list_value(&state, force).await?;
        project.retain_rows(&mut response, &["sessions", "pending", "sdk_sessions"]);
        return Ok(axum::Json(response).into_response());
    }
    let permit = super::lifecycle::admit(&state).await?;
    let generation = super::runtime::lifecycle_generation(&state);
    let sdk_sessions = collect_sdk_sessions(&state)?;
    if !force && let Some(bytes) = state.polls.term_list(generation, &sdk_sessions) {
        return Ok(super::lifecycle::response_bytes(bytes, permit));
    }
    let response = std::sync::Arc::new(build_list_value(&state, force, &sdk_sessions).await?);
    let (bytes, permit) = serialize_arc(response.clone(), permit).await?;
    state
        .polls
        .store_term_list(generation, sdk_sessions, response, bytes.clone());
    Ok(super::lifecycle::response_bytes(bytes, permit))
}

pub(super) async fn list_value(state: &AppState, force: bool) -> Result<Value, ApiError> {
    let permit = super::lifecycle::admit(state).await?;
    let generation = super::runtime::lifecycle_generation(state);
    let sdk_sessions = collect_sdk_sessions(state)?;
    if !force && let Some(value) = state.polls.term_list_value(generation, &sdk_sessions) {
        return Ok(std::sync::Arc::unwrap_or_clone(value));
    }
    let response = std::sync::Arc::new(build_list_value(state, force, &sdk_sessions).await?);
    if let Ok((bytes, _)) = serialize_arc(response.clone(), permit).await {
        state
            .polls
            .store_term_list(generation, sdk_sessions, response.clone(), bytes);
    }
    Ok(std::sync::Arc::unwrap_or_clone(response))
}

async fn serialize_arc(
    value: std::sync::Arc<Value>,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Result<(axum::body::Bytes, tokio::sync::OwnedSemaphorePermit), ApiError> {
    let (bytes, permit) =
        tokio::task::spawn_blocking(move || (serde_json::to_vec(value.as_ref()), permit))
            .await
            .map_err(|_| {
                ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "lifecycle_response",
                    "创建状态序列化失败",
                )
            })?;
    let bytes = bytes.map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_lifecycle_request",
            "创建请求格式错误",
        )
    })?;
    Ok((axum::body::Bytes::from(bytes), permit))
}

pub(super) fn collect_sdk_sessions(state: &AppState) -> Result<Vec<Value>, ApiError> {
    let mut sdk_sessions = state
        .codex_sdk
        .as_ref()
        .map(|sdk| sdk.pending())
        .transpose()
        .map_err(super::codex_sdk::rpc)?
        .unwrap_or_default();
    sdk_sessions.extend(state.native_sdks.pending());
    if let Some(metadata) = &state.metadata {
        metadata.snapshot().enrich(&mut sdk_sessions);
    }
    Ok(sdk_sessions)
}

async fn build_list_value(
    state: &AppState,
    force: bool,
    sdk_sessions: &[Value],
) -> Result<Value, ApiError> {
    // The frontend abbreviates cwd with it.
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(|home| home.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Which host names accept grid attachments; pending rows get it too so the
    // console picks a renderer the host understands.
    let mut grid_hosts: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    // Newest final screen per host name (shell hosts only: agent hosts run
    // with `--no-record`); an exited row carries it so its console shows the
    // last content instead of an empty pane.
    let final_screens: std::collections::BTreeMap<String, crate::terminal::final_screen::Entry> =
        match state
            .terminal
            .as_ref()
            .map(|service| (service.directory().to_path_buf(), state.polls.clone()))
        {
            Some((root, polls)) => tokio::task::spawn_blocking(move || polls.final_screens(&root))
                .await
                .unwrap_or_default(),
            None => Default::default(),
        };
    let mut frozen_instances = std::collections::BTreeMap::new();
    let final_screen_json = |name: &str| {
        final_screens.get(name).map(|entry| {
            json!({"id": entry.id, "ended_ms": entry.ended_ms, "created_ms": entry.created_ms})
        })
    };
    let mut response = json!({"enabled":false, "transport_enabled":state.terminal.is_some(),
        "unavailable_reason":"没有通过完整会话 UID 和实例校验的运行中终端；创建和 CLI 接管尚未启用。",
        "sources":{},"home":home,"sessions":[],"pending":[],"hosts":[],
        "codex_sdk": state.codex_sdk_available(),
        "native_sdks": state.native_sdks.capabilities(),
        "cli_chat_sources": state.capabilities["cli_chat_sources"],
        "conversation_send": state.conversations.is_some(),
        "conversation_path_completion": state.conversations.is_some(),
        "sdk_sessions": sdk_sessions,
        "bug_report": state.capabilities["bug_report"],
        "bug_report_worker": state.capabilities["bug_report_worker"]});
    if let Some(service) = &state.terminal {
        let observed = match &state.runtime {
            Some(runtime) => Some(super::runtime::shared(state, runtime, force).await?),
            None => None,
        };
        // Reuse summaries from a freshly discovered observation; when the
        // shared observation came from its short cache (or runtime is absent),
        // read the host records directly so a just-created host is never
        // reported as an old host for one poll.
        let hosts = match observed.as_ref().filter(|obs| !obs.cached) {
            Some(obs) => obs
                .snapshot
                .hosts
                .iter()
                .filter(|host| {
                    crate::terminal::ownership::validate_name(&host.summary.name).is_ok()
                })
                .map(|host| host.summary.clone())
                .collect(),
            None => service.hosts().await?,
        };
        grid_hosts.extend(hosts.iter().filter(|h| h.grid).map(|h| h.name.clone()));
        response["hosts"] = json!(hosts);
        if let Some(observed) = observed {
            if cfg!(target_os = "linux") && state.lifecycle.is_some() {
                for host in &observed.snapshot.hosts {
                    if let Some(instance) = &host.instance_id
                        && let crate::runtime::ProcessEvidence::Verified { child, .. } =
                            host.process
                    {
                        let is_frozen = if observed.cached {
                            match crate::runtime::process::observe_with_frozen(child.pid, false)
                                .await
                            {
                                Ok((now, frozen)) if child.verify(&now).is_ok() => frozen,
                                _ => false,
                            }
                        } else {
                            host.frozen
                        };
                        frozen_instances
                            .insert((host.summary.name.clone(), instance.clone()), is_frozen);
                    }
                }
            }
            let has_bound_host = observed
                .snapshot
                .hosts
                .iter()
                .any(|host| host.bound_target().is_some());
            let has_codex_host = observed.snapshot.hosts.iter().any(|host| {
                host.bound_target()
                    .is_some_and(|target| target.source().as_str() == "codex")
            });
            let codex_scan = if has_codex_host && let Some(scanner) = &state.proc_scan {
                scanner.snapshot(force).await.ok()
            } else {
                None
            };
            let need_codex_rows = codex_scan.is_some();
            let polls = state.polls.clone();
            let (codex_rows, catalog) = if has_bound_host {
                state
                    .reader
                    .run_wait(&state.shutdown, move |store| {
                        let catalog = store.observed_catalog(force)?;
                        let rows = if need_codex_rows {
                            let document = store.recent_document()?;
                            Some(polls.topology(&document))
                        } else {
                            None
                        };
                        Ok((rows, Some(catalog)))
                    })
                    .await?
            } else {
                (None, None)
            };
            // Display the thread currently open in a Codex TUI separately from
            // its immutable protocol binding. Never rewrite the guard identity.
            let mut current = std::collections::BTreeMap::<String, Vec<String>>::new();
            if let (Some(scan), Some(rows)) = (&codex_scan, &codex_rows) {
                for row in rows.iter().filter(|row| row.source == "codex") {
                    if let Some(host) = observed.snapshot.codex_row_host(&scan.scan, row) {
                        current
                            .entry(host.summary.name.clone())
                            .or_default()
                            .push(row.uid.clone());
                    }
                }
            }
            let sessions: Vec<Value> = observed
                .snapshot
                .hosts
                .iter()
                .filter_map(|host| {
                    let target = host.bound_target()?;
                    let mut row = json!(host.summary);
                    row["uid"] = json!(target.uid());
                    row["sid"] = json!(target.sid());
                    row["source"] = json!(target.source().as_str());
                    if let Some(frozen) = frozen_instances
                        .get(&(host.summary.name.clone(), target.instance_id().to_owned()))
                    {
                        row["frozen"] = json!(frozen);
                    }
                    row["instance_id"] = json!(target.instance_id());
                    row["origin_launch_id"] = json!(target.origin_launch_id());
                    if let Some(uids) = current.get(&host.summary.name)
                        && let [uid] = uids.as_slice()
                    {
                        row["current_uid"] = json!(uid);
                    } else if !current.contains_key(&host.summary.name)
                        && let Some(catalog) = &catalog
                        && let Ok(scope) = catalog.verified_scope(target.uid())
                        && scope.uid != target.uid()
                    {
                        // Explicit rollout generations share a native thread;
                        // keep the guard UID while routing its latest view here.
                        row["current_uid"] = json!(scope.uid);
                    }
                    Some(row)
                })
                .collect();
            response["enabled"] = json!(!sessions.is_empty());
            response["sessions"] = json!(sessions);
        }
    } else {
        response["unavailable_reason"] =
            json!("Rust 后端当前为只读开发阶段，尚未接入控制台或 CLI 进程。");
    }
    if let Some(service) = &state.lifecycle {
        // This is a complete snapshot, not a page. Historical receipts must
        // neither hide later launches nor remove their bound terminals.
        let records = super::lifecycle::shared_records(state, service, force).await?;
        // A bug-report worker's row carries the pending record
        // fields (`kind`, `title` "处理 <id>", `report_id`) so the sidebar
        // names the report instead of "新建 … 会话".
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0);
        response["pending"] = json!(
            records
                .iter()
                .filter(|record| pending_listed(record, now))
                .map(|record| {
                    let mut row = super::lifecycle::project(record);
                    row["grid"] = json!(grid_hosts.contains(record.host_name()));
                    if let Some(frozen) = frozen_instances.get(&(
                        record.host_name().to_owned(),
                        record.instance_id().to_owned(),
                    )) {
                        row["frozen"] = json!(frozen);
                    }
                    if let Some(screen) = final_screen_json(record.host_name()) {
                        row["final_screen"] = screen;
                    }
                    if let Some(extra) = state
                        .bug_report
                        .as_ref()
                        .and_then(|bug| bug.service.pending_decoration(record.record_id()))
                        && let (Some(target), Some(fields)) =
                            (row.as_object_mut(), extra.as_object())
                    {
                        for (key, value) in fields {
                            target.insert(key.clone(), value.clone());
                        }
                    }
                    row
                })
                .collect::<Vec<_>>()
        );
        let empty_claude = response["pending"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| {
                if row["initializes_claude"] != true || row["running"] != true {
                    return None;
                }
                let uid = row["declared_uid"].as_str()?;
                let mut row = row.clone();
                row["uid"] = json!(uid);
                row["sid"] = row["declared_sid"].clone();
                row["grid"] = response["hosts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|host| host["name"] == row["name"])
                    .map(|host| host["grid"].clone())
                    .unwrap_or(Value::Null);
                Some(row)
            })
            .collect::<Vec<_>>();
        if let Some(sessions) = response["sessions"].as_array_mut() {
            sessions.retain(|row| {
                row["origin_launch_id"].is_null()
                    || records.iter().any(|record| {
                        record.launch_id() == row["origin_launch_id"]
                            && record.instance_id() == row["instance_id"]
                            && record.host_name() == row["name"]
                            && record.state() == crate::lifecycle::model::State::Running
                            && !record.cancel_requested()
                            && record.binding().is_some_and(|binding| {
                                binding.state() == crate::lifecycle::model::BindingState::Confirmed
                                    && binding.spec().uid() == row["uid"]
                                    && binding.spec().sid() == row["sid"]
                            })
                    })
            });
            for row in empty_claude {
                if !sessions
                    .iter()
                    .any(|bound| bound["instance_id"] == row["instance_id"])
                {
                    sessions.push(row);
                }
            }
        }
        let sources = [
            crate::lifecycle::model::Source::Claude,
            crate::lifecycle::model::Source::Codex,
            crate::lifecycle::model::Source::Grok,
            crate::lifecycle::model::Source::Opencode,
            crate::lifecycle::model::Source::Agy,
            crate::lifecycle::model::Source::Kiro,
            crate::lifecycle::model::Source::Codebuddy,
            crate::lifecycle::model::Source::Droid,
            crate::lifecycle::model::Source::Shell,
        ];
        for source in sources {
            let key = serde_json::to_value(source).expect("source enum");
            let key = key.as_str().expect("source string");
            // A configured CLI that this machine does not have installed
            // cannot be started, created or resumed.
            let installed = !service.cli_missing(source);
            response["sources"][key] = json!(
                installed
                    && state
                        .launch_adapters
                        .iter()
                        .filter(|adapter| adapter.source == source)
                        .count()
                        == 1
            );
            // Resume/takeover needs exactly one resume-capable CLI profile.
            if source != crate::lifecycle::model::Source::Shell {
                response["resume_sources"][key] =
                    json!(installed && service.entry_for(source, true).is_some());
            }
        }
        response["enabled"] = json!(true);
        response["unavailable_reason"] = json!("");
    } else if let Some(sessions) = response["sessions"].as_array_mut() {
        sessions.retain(|row| row["origin_launch_id"].is_null());
        response["enabled"] = json!(!sessions.is_empty());
    }
    Ok(response)
}

/// Python-compatible `str(value or "")` text for a JSON id field (terminal send).
fn python_id_value(raw: &str, nested: bool) -> serde_json::Result<String> {
    let raw = raw.trim();
    Ok(match raw.as_bytes()[0] {
        b'n' => if nested { "None" } else { "" }.into(),
        b'f' => if nested { "False" } else { "" }.into(),
        b't' => "True".into(),
        b'"' => {
            let value: String = serde_json::from_str(raw)?;
            if nested {
                python_string_repr(&value)
            } else {
                value
            }
        }
        b'[' => {
            let items: Vec<Box<serde_json::value::RawValue>> = serde_json::from_str(raw)?;
            if items.is_empty() && !nested {
                String::new()
            } else {
                let items = items
                    .iter()
                    .map(|item| python_id_value(item.get(), true))
                    .collect::<serde_json::Result<Vec<_>>>()?;
                format!("[{}]", items.join(", "))
            }
        }
        b'{' => {
            struct Object;
            impl<'de> serde::de::Visitor<'de> for Object {
                type Value = Vec<(String, String)>;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a JSON object")
                }
                fn visit_map<M: serde::de::MapAccess<'de>>(
                    self,
                    mut map: M,
                ) -> Result<Self::Value, M::Error> {
                    let mut entries = Vec::new();
                    let mut positions = std::collections::HashMap::<String, usize>::new();
                    while let Some((key, value)) =
                        map.next_entry::<String, Box<serde_json::value::RawValue>>()?
                    {
                        let value =
                            python_id_value(value.get(), true).map_err(serde::de::Error::custom)?;
                        if let Some(index) = positions.get(&key) {
                            entries[*index] = (key, value);
                        } else {
                            positions.insert(key.clone(), entries.len());
                            entries.push((key, value));
                        }
                    }
                    Ok(entries)
                }
            }
            let entries = serde::Deserializer::deserialize_map(
                &mut serde_json::Deserializer::from_str(raw),
                Object,
            )?;
            if entries.is_empty() && !nested {
                String::new()
            } else {
                format!(
                    "{{{}}}",
                    entries
                        .iter()
                        .map(|(key, value)| format!("{}: {value}", python_string_repr(key)))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        }
        _ => {
            // JSON's integer spelling is already the decimal representation,
            // except -0. Floating point uses the fixed/scientific threshold.
            if !raw.contains(['.', 'e', 'E']) {
                if raw == "0" || raw == "-0" {
                    if nested { "0" } else { "" }.into()
                } else {
                    raw.into()
                }
            } else {
                let number: f64 = raw
                    .parse()
                    .map_err(<serde_json::Error as serde::de::Error>::custom)?;
                if number == 0.0 && !nested {
                    String::new()
                } else if !number.is_finite() {
                    number.to_string()
                } else {
                    let scientific = format!("{number:e}");
                    let (mantissa, exponent) =
                        scientific.split_once('e').expect("finite float exponent");
                    let exponent: i32 = exponent.parse().expect("formatted exponent");
                    if (-4..16).contains(&exponent) {
                        let mut text = number.to_string();
                        if !text.contains('.') {
                            text.push_str(".0");
                        }
                        text
                    } else {
                        format!("{mantissa}e{exponent:+03}")
                    }
                }
            }
        }
    })
}

fn python_string_repr(value: &str) -> String {
    use std::{fmt::Write, sync::OnceLock};
    static NON_PRINTABLE: OnceLock<regex::Regex> = OnceLock::new();
    let non_printable = NON_PRINTABLE.get_or_init(|| regex::Regex::new(r"[\p{C}\p{Z}]").unwrap());
    let quote = if value.contains('\'') && !value.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut result = String::new();
    result.push(quote);
    for ch in value.chars() {
        match ch {
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            ch if ch == quote => {
                result.push('\\');
                result.push(ch);
            }
            ch if ch != ' ' && non_printable.is_match(ch.encode_utf8(&mut [0; 4])) => {
                let number = ch as u32;
                if number <= 0xff {
                    write!(result, "\\x{number:02x}").unwrap();
                } else if number <= 0xffff {
                    write!(result, "\\u{number:04x}").unwrap();
                } else {
                    write!(result, "\\U{number:08x}").unwrap();
                }
            }
            ch => result.push(ch),
        }
    }
    result.push(quote);
    result
}
