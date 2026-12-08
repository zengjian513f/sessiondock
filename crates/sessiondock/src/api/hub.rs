//! The hub's HTTP surface (`hub.py` `HubHandler.dispatch`, 518–584), served
//! by the `sessiondock-hub` binary: the legacy page in hub mode, `/api/meta`,
//! `/api/nodes` with the settings-page display/order writes, the five
//! aggregated reads and three split writes (`hub::aggregate`), browser audit
//! fan-out, and everything else resolved to one machine and proxied
//! (`hub::proxy`). One dispatcher: an unmatched path is not a
//! 404 but a request that must name exactly one machine.
//!
//! Gate (before any handler): loopback `Host`, no hub protocol headers, no
//! cross-site or foreign-origin `/api/` request, bounded URI. JSON bodies are
//! read up to `hub::BODY_LIMIT`; uploads stream up to
//! `proxy::ATTACHMENT_MAX_BYTES`.

use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Extension, Router,
    body::Body,
    extract::{ConnectInfo, Request, State},
    http::{HeaderValue, Method, StatusCode, header, uri::Authority},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::any,
};
use futures_util::StreamExt;
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::{
    assets::{self, Assets, HUB_HOSTNAME, HUB_STORAGE_NAMESPACE, Mode},
    hub::{
        BODY_LIMIT, Client, Monitor, PROTOCOL, Registry, RegistryError,
        aggregate::{self, Params},
        namespace,
        proxy::{
            self, ATTACHMENT_PATHS, BUILD_CHECKED_PATHS, Forward, PageNodes, ProxyError, Upload,
            json_response,
        },
    },
    hub_config::HubConfig,
    json_compat::truthy,
    ui_events::{EventBus, SessionsSnapshot, Snapshot},
};

/// Routes the hub answers itself (method, path); everything else is
/// resolved to one machine. `tests/route_ledger.py` reads this table.
pub const HUB_ROUTES: &[(&str, &str)] = &[
    ("GET", "/api/meta"),
    ("GET", "/api/events"),
    ("GET", "/api/nodes"),
    ("GET", "/api/groups"),
    ("GET", "/api/session/info"),
    ("GET", "/api/sessions/relations"),
    ("POST", "/api/session/predecessor"),
    ("POST", "/api/groups"),
    ("POST", "/api/nodes/order"),
    ("POST", "/api/nodes/{nid}/display"),
    ("ANY", "/api/nodes/{nid}/api/{*path}"),
    ("GET", "/api/sessions"),
    ("GET", "/api/sessions/cleanup-counts"),
    ("POST", "/api/sessions/resolve"),
    ("GET", "/api/search"),
    ("GET", "/api/live"),
    ("GET", "/api/term/list"),
    ("GET", "/api/trash"),
    ("POST", "/api/sessions/delete"),
    ("POST", "/api/sessions/fork-visibility"),
    ("POST", "/api/trash/purge"),
    ("POST", "/api/audit/browser"),
    ("GET", "/api/session/file"),
    ("POST", "/api/session/transfer/clone"),
    ("POST", "/api/session/transfer/start"),
    ("POST", "/api/session/transfer/cancel"),
    ("POST", "/api/session/transfer/progress"),
    ("GET", "/api/session/transfers"),
    ("GET", "/api/session/frozen"),
    ("GET", "/api/session/resources"),
    ("POST", "/api/session/resources/probe"),
    ("GET", "/api/voice/models"),
    ("POST", "/api/voice/transcribe"),
    ("GET", "/api/voice/realtime"),
    ("GET", "/api/ime/status"),
    ("GET", "/api/ime/scheme"),
    ("POST", "/api/ime/compose"),
    ("POST", "/api/ime/commit"),
    ("ANY", "/api/ime/user-words"),
    ("ANY", "/api/ime/context"),
    ("DELETE", "/api/ime/context/{scope}"),
    ("GET", "/api/ime/ws"),
];
/// Reads merged across the selected machines.
const AGGREGATED: [&str; 5] = [
    "/api/sessions",
    "/api/search",
    "/api/live",
    "/api/term/list",
    "/api/trash",
];
/// Browser audit forwarding waits this long per machine (`timeout=2`).
const AUDIT_TIMEOUT: Duration = Duration::from_secs(2);
const NOT_REGISTERED: &str = "机器未注册或已移除";

/// What the hub page declares. Per-machine features (terminal, files,
/// trash, live, audit) stay undeclared so the page degrades per request;
/// session stop is declared because each stop names its machine.
/// The hub page declares nothing; the read-model pages every Rust
/// node serves are declared. `media_lazy` is left out: the page blanks a
/// `/api/nodes/<nid>/api/media/…` source before its hub check when set.
pub fn hub_capabilities() -> Value {
    json!({
        "backend": "rust", "hub": true, "cleanup_counts": true, "session_stop": true, "session_delete_tree": true, "session_clone_local_codex": true, "session_clone_remote": false, "session_move_remote": true, "transfer_confirm_mode": true, "session_link_lineage": true, "session_relations": true, "conversation_send": true, "conversation_path_completion": true, "voice_input": true, "codex_sdk": true, "native_sdks": {"grok":true,"agy":true,"opencode":true,"claude":true,"kiro":true,"codebuddy":true,"droid":true}, "storage_namespace": HUB_STORAGE_NAMESPACE,
        "history_pages": true, "unread_batch": true, "media_continuation": true, "ui_events": true, "list_delta": true,
        "history_semantics": "limited_native"
    })
}

/// Server-side records of settings-page changes:
/// one JSONL line per event under the hub's audit directory.
pub struct HubAudit {
    service: crate::audit::AuditService,
}

impl HubAudit {
    pub fn new(directory: PathBuf, shutdown: CancellationToken) -> std::io::Result<Self> {
        Ok(Self {
            service: crate::audit::AuditService::open_named(
                directory,
                crate::audit::Limits::default(),
                shutdown,
                "hub-",
            )?,
        })
    }

    /// Reuse the bounded dedicated writer, idle retention and shutdown drain.
    pub fn record(&self, event: &'static str, category: &'static str, data: Value) {
        self.service.record(crate::audit::query::ServerEvent {
            event,
            category,
            severity: "info",
            uid: data.get("uid").and_then(Value::as_str).unwrap_or_default(),
            trace_id: data
                .get("trace_id")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            page_id: data
                .get("page_id")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            build: "",
            data: data.clone(),
        });
    }

    pub async fn shutdown(&self) -> bool {
        self.service.shutdown().await
    }
}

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

#[derive(Default)]
struct ObservedReads {
    generation: u64,
    last: Option<(String, std::time::Instant, Arc<aggregate::Observation>)>,
}

impl ObservedReads {
    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.last = None;
    }

    fn publish(
        &mut self,
        generation: u64,
        observed: Arc<aggregate::Observation>,
    ) -> Option<String> {
        if self.generation != generation {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        let token = self.generation.to_string();
        self.last = Some((token.clone(), std::time::Instant::now(), observed));
        Some(token)
    }

    fn get(&self, token: &str) -> Option<Arc<aggregate::Observation>> {
        self.last
            .as_ref()
            .filter(|(key, at, _)| key == token && at.elapsed() < Duration::from_secs(5))
            .map(|(_, _, observation)| observation.clone())
    }
}
type CachedUiSessions = Option<(String, Arc<SessionsSnapshot>)>;

#[derive(Clone)]
pub struct HubState {
    observations: Arc<std::sync::Mutex<ObservedReads>>,
    cached_ui_sessions: Arc<std::sync::Mutex<CachedUiSessions>>,
    pub(crate) cleanup_counts: Arc<crate::cleanup::Counts>,
    pub registry: Arc<Registry>,
    pub client: Arc<Client>,
    pub assets: Arc<Assets>,
    pub capabilities: Arc<Value>,
    pub page_nodes: Arc<PageNodes>,
    pub audit: Option<Arc<HubAudit>>,
    pub shutdown: CancellationToken,
    /// `SESSIONDOCK_PUBLIC_HOSTS`: accepted besides loopback (same rule as the node).
    pub public_hosts: Arc<Vec<String>>,
    /// One metadata observer per view, shared by all connected browsers.
    pub ui_events: Arc<EventBus>,
    pub transfers: Arc<crate::hub::transfer::Transfers>,
    pub groups: Arc<crate::hub::groups::Groups>,
    pub resource_nodes: Arc<crate::hub::resources::RelatedNodes>,
    pub voice: Option<Arc<crate::voice::VoiceService>>,
    pub ime: Option<Arc<crate::ime::ImeService>>,
}

/// The hub router: one gate, one dispatcher.
pub fn hub_router(state: HubState) -> Router {
    let routes = Router::new()
        .route(
            "/api/syntax/highlight",
            axum::routing::post(super::syntax::highlight)
                .layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .fallback(any(dispatch))
        .with_state(state.clone());
    super::session_address::wrap(
        routes,
        super::session_address::Owner::Hub(std::sync::Arc::new(state.clone())),
    )
    .layer(middleware::from_fn(crate::log::hub_requests))
    .layer(middleware::from_fn_with_state(
        Arc::new(crate::list_sync::Store::default()),
        crate::list_sync::middleware,
    ))
    .layer(middleware::from_fn_with_state(state, hub_gate))
}

/// The registry as the binary's subcommands see it (no monitor, no page).
pub fn open_registry(config: &HubConfig) -> std::io::Result<Registry> {
    config.validate()?;
    Ok(Registry::open(
        &config.nodes_file,
        config.networks.clone(),
        &config.cache_dir,
    )?
    .with_snapshot_interval(config.snapshot_interval)
    .with_standard_public_payload())
}

/// Everything the `sessiondock-hub` binary serves and drives.
pub struct HubApp {
    pub router: Router,
    pub registry: Arc<Registry>,
    pub client: Arc<Client>,
    /// The health monitor; `stop()` on shutdown.
    pub monitor: Monitor,
    pub audit: Option<Arc<HubAudit>>,
}

/// Build the hub from its configuration inside a Tokio runtime: the registry
/// with the wire namespace installed, its monitor, the client with the
/// timeouts and the page snapshot in hub mode.
pub fn hub_app(config: &HubConfig, shutdown: CancellationToken) -> std::io::Result<HubApp> {
    let registry = Arc::new(open_registry(config)?);
    let client = Arc::new(Client::default());
    let voice = crate::voice::VoiceService::from_env_mode(true);
    let ime = crate::ime::ImeService::from_env();
    let mut capabilities = hub_capabilities();
    if let Some(voice) = &voice {
        capabilities["voice_providers"] = json!(voice.configured_providers());
    } else {
        capabilities["voice_providers"] = json!(["openai", "google", "openrouter"]);
    }
    capabilities["web_ime"] = json!(ime.is_some());
    config.integrations.apply(&mut capabilities);
    let capabilities = Arc::new(capabilities);
    let assets = Arc::new(Assets::load_mode(
        &config.web_dir,
        HUB_HOSTNAME,
        &capabilities,
        Mode::Hub,
    )?);
    let audit = config.audit_dir.clone().and_then(|directory| {
        match HubAudit::new(directory, shutdown.clone()) {
            Ok(audit) => Some(Arc::new(audit)),
            Err(error) => {
                crate::log::warn(
                    "hub.audit.unavailable",
                    json!({"kind": format!("{:?}", error.kind())}),
                );
                None
            }
        }
    });
    let monitor = Monitor::spawn(registry.clone(), client.clone(), shutdown.clone());
    crate::hub::process_links::spawn(registry.clone(), client.clone(), shutdown.clone());
    let groups = Arc::new(crate::hub::groups::Groups::open(
        config.cache_dir.join("groups.json"),
    )?);
    groups
        .clone()
        .spawn(registry.clone(), client.clone(), shutdown.clone());
    let state = HubState {
        observations: Default::default(),
        cached_ui_sessions: Default::default(),
        cleanup_counts: Arc::new(crate::cleanup::Counts::default()),
        resource_nodes: Arc::new(crate::hub::resources::RelatedNodes::default()),
        voice,
        ime,
        groups,
        registry: registry.clone(),
        client: client.clone(),
        assets,
        capabilities,
        page_nodes: PageNodes::new(),
        audit: audit.clone(),
        shutdown,
        public_hosts: Arc::new(config.public_hosts.clone()),
        ui_events: Arc::new(EventBus::default()),
        transfers: Arc::new(
            crate::hub::transfer::Transfers::open(
                config
                    .nodes_file
                    .parent()
                    .unwrap_or_else(|| std::path::Path::new("."))
                    .join("transfers"),
            )?
            .with_policy(config.transfer_policy.clone()),
        ),
    };
    state
        .transfers
        .clone()
        .spawn(registry.clone(), client.clone(), state.shutdown.clone());
    let counter_registry = registry.clone();
    let counter_client = client.clone();
    state.cleanup_counts.spawn(state.shutdown.clone(), move || {
        let registry = counter_registry.clone();
        let client = counter_client.clone();
        async move {
            let params = vec![
                ("force".into(), "1".into()),
                ("online_only".into(), "1".into()),
            ];
            let (sessions, live) = tokio::join!(
                aggregate::sessions(&registry, &client, &params),
                aggregate::live(&registry, &client, &params),
            );
            Ok((
                sessions.map_err(|e| e.to_string())?,
                live.map_err(|e| e.to_string())?,
            ))
        }
    });
    Ok(HubApp {
        router: hub_router(state),
        registry,
        client,
        monitor,
        audit,
    })
}

fn closing(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    response
}

fn error_json(status: StatusCode, message: &str, code: &str) -> Response {
    closing(json_response(
        status,
        &json!({"error": message, "code": code}),
    ))
}

/// `Host` header or URI authority as sent.
fn authority(request: &Request) -> Option<&str> {
    request
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .or_else(|| request.uri().authority().map(|a| a.as_str()))
}

/// Same trust boundary as the node's loopback listener (`security::local_only`)
/// plus the cross-origin write rejection, without the blanket body
/// limit: uploads are bounded per path by the dispatcher.
async fn hub_gate(State(state): State<HubState>, request: Request, next: Next) -> Response {
    let allowed = authority(&request)
        .and_then(|h| h.parse::<Authority>().ok())
        .is_some_and(|a| crate::security::host_allowed(&a, &state.public_hosts));
    if !allowed {
        return error_json(
            StatusCode::FORBIDDEN,
            "仅允许本地 loopback Host",
            "local_only",
        );
    }
    if request.headers().contains_key("x-sessiondock-protocol")
        || request.headers().contains_key("x-sessiondock-node-token")
    {
        return error_json(
            StatusCode::FORBIDDEN,
            "尚不支持旧 Hub 节点协议",
            "hub_unsupported",
        );
    }
    let api_request = request.uri().path().starts_with("/api/");
    if api_request {
        if request
            .headers()
            .get("sec-fetch-site")
            .is_some_and(|h| h == "cross-site")
        {
            return error_json(StatusCode::FORBIDDEN, "拒绝跨站 API 请求", "cross_site");
        }
        if let Some(origin) = request.headers().get(header::ORIGIN) {
            let authority = authority(&request).unwrap_or_default();
            let matches = origin.to_str().ok().is_some_and(|origin| {
                ["http", "https"]
                    .iter()
                    .any(|scheme| origin == format!("{scheme}://{authority}"))
            });
            if !matches {
                return error_json(
                    StatusCode::FORBIDDEN,
                    "cross-origin write rejected",
                    "cross_origin",
                );
            }
        }
    }
    if request.method().as_str().len() + request.uri().to_string().len() + 12 > 64 * 1024 {
        return error_json(StatusCode::URI_TOO_LONG, "请求 URI 过长", "uri_too_long");
    }
    let may_change_lists = api_request
        && request.method() != Method::GET
        && request.method() != Method::HEAD
        && !matches!(
            request.uri().path(),
            "/api/audit/browser"
                | "/api/sessions/unread"
                | "/api/session/conversation/check"
                | "/api/sessions/resolve"
                | "/api/native-sdk/background_tasks"
        );
    let mut response = next.run(request).await;
    if may_change_lists {
        state
            .observations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .invalidate();
    }
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if !headers.contains_key(header::REFERRER_POLICY) {
        headers.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("same-origin"),
        );
    }
    if api_request && !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

/// How `handle` ends early: a finished answer, a 400 or
/// the 502 of a lost upstream connection. The response is boxed so the error
/// path stays small (most of these functions return `Result<Response, Reply>`).
enum Reply {
    Response(Box<Response>),
    Invalid(String),
    Upstream,
}

impl From<ProxyError> for Reply {
    fn from(error: ProxyError) -> Self {
        match error {
            ProxyError::Invalid(message) => Self::Invalid(message),
            ProxyError::Upstream => Self::Upstream,
        }
    }
}

impl From<aggregate::AggregateError> for Reply {
    fn from(error: aggregate::AggregateError) -> Self {
        Self::Invalid(error.message().to_string())
    }
}

fn ok(value: &Value) -> Result<Response, Reply> {
    Ok(json_response(StatusCode::OK, value))
}

fn status(status: StatusCode, value: Value) -> Result<Response, Reply> {
    Ok(json_response(status, &value))
}

async fn dispatch(
    State(state): State<HubState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    request: Request,
) -> Response {
    let peer = peer.map(|Extension(ConnectInfo(address))| address);
    match handle(state, peer, request).await {
        Ok(response) => response,
        Err(Reply::Response(response)) => *response,
        Err(Reply::Invalid(message)) => closing(json_response(
            StatusCode::BAD_REQUEST,
            &json!({"error": message}),
        )),
        Err(Reply::Upstream) => closing(json_response(
            StatusCode::BAD_GATEWAY,
            &json!({"error": proxy::UPSTREAM_FAILED}),
        )),
    }
}

/// `HubHandler.read_body`: at most `BODY_LIMIT` bytes of one JSON object;
/// chunked bodies are refused; an empty body is `{}`.
async fn read_body(request: Request) -> Result<Map<String, Value>, Reply> {
    if request.headers().contains_key(header::TRANSFER_ENCODING) {
        return Err(Reply::Invalid("chunked requests are not supported".into()));
    }
    let size = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().parse::<u64>())
        .transpose()
        .map_err(|_| Reply::Invalid("request too large".into()))?
        .unwrap_or(0);
    if size > BODY_LIMIT as u64 {
        return Err(Reply::Invalid("request too large".into()));
    }
    let bytes = axum::body::to_bytes(request.into_body(), BODY_LIMIT)
        .await
        .map_err(|_| Reply::Invalid("request too large".into()))?;
    if bytes.is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(Reply::Invalid("expected JSON object".into())),
        Err(error) => Err(Reply::Invalid(error.to_string())),
    }
}

fn select_voice_node(
    registry: &Registry,
    explicit: Option<&str>,
    scoped_uid: Option<&str>,
    node_param: Option<&str>,
) -> Option<String> {
    let public = registry.public();
    let is_online = |id: &str| -> bool {
        public
            .iter()
            .any(|row| row["id"].as_str() == Some(id) && row["online"] == true)
    };
    if let Some(id) = explicit {
        return is_online(id).then(|| id.to_string());
    }
    // Prefer a co-located loopback node (e.g. Lyra on 127.0.0.1:8741) for zero-hop
    // streaming and native proxy environment, even when viewing a remote WAN session.
    if let Some(loopback_id) = public.iter().find_map(|row| {
        if row["online"] != true {
            return None;
        }
        let id = row["id"].as_str()?;
        let node = registry.find(id)?;
        let target = registry.target(&node).ok()?;
        target.addr.ip().is_loopback().then(|| id.to_string())
    }) {
        return Some(loopback_id);
    }
    let preferred = scoped_uid
        .filter(|uid| !uid.is_empty())
        .and_then(|uid| namespace::split(uid, true).ok().map(|(nid, _)| nid))
        .or_else(|| {
            node_param
                .map(str::trim)
                .filter(|nid| crate::hub::identity::is_node_id(nid))
                .map(str::to_string)
        });
    if let Some(id) = preferred.filter(|id| is_online(id)) {
        return Some(id);
    }
    public
        .iter()
        .find(|row| row["online"] == true)
        .and_then(|row| row["id"].as_str())
        .map(str::to_string)
}

async fn upgrade_local_realtime_ws(
    voice: Arc<crate::voice::VoiceService>,
    shutdown: CancellationToken,
    mut request: Request,
    upgrade: Option<hyper::upgrade::OnUpgrade>,
) -> Result<Response, Reply> {
    if let Some(up) = upgrade {
        request.extensions_mut().insert(up);
    }
    let (mut parts, _) = request.into_parts();
    match <axum::extract::ws::WebSocketUpgrade as axum::extract::FromRequestParts<()>>::from_request_parts(
        &mut parts,
        &(),
    )
    .await
    {
        Ok(ws) => Ok(ws.on_upgrade(move |socket| voice.handle_realtime_ws(socket, shutdown))),
        Err(_) => status(
            StatusCode::BAD_REQUEST,
            json!({"error": "实时语音连接需使用 WebSocket 升级", "code": "invalid_voice_ws"}),
        ),
    }
}

async fn upgrade_local_ime_ws(
    ime: Arc<crate::ime::ImeService>,
    shutdown: CancellationToken,
    mut request: Request,
    upgrade: Option<hyper::upgrade::OnUpgrade>,
) -> Result<Response, Reply> {
    if let Some(up) = upgrade {
        request.extensions_mut().insert(up);
    }
    let (mut parts, _) = request.into_parts();
    match <axum::extract::ws::WebSocketUpgrade as axum::extract::FromRequestParts<()>>::from_request_parts(
        &mut parts,
        &(),
    )
    .await
    {
        Ok(ws) => Ok(ws.on_upgrade(move |socket| ime.handle_ws(socket, shutdown))),
        Err(_) => status(
            StatusCode::BAD_REQUEST,
            json!({"error": "输入法实时连接需使用 WebSocket 升级", "code": "invalid_ime_ws"}),
        ),
    }
}

async fn handle(
    state: HubState,
    peer: Option<SocketAddr>,
    mut request: Request,
) -> Result<Response, Reply> {
    let method = request.method().clone();
    let uri = request.uri().clone();
    let mut path = uri.path().to_string();
    let query = proxy::parse_qs(uri.query().unwrap_or(""));
    let pairs: Vec<(String, String)> = proxy::query_pairs(&query);
    let headers = request.headers().clone();
    // The browser connection's pending upgrade, taken before the body is
    // consumed; only `/api/term/attach` ever awaits it.
    let upgrade = request
        .extensions_mut()
        .remove::<hyper::upgrade::OnUpgrade>();
    let registry = &state.registry;
    let client = &state.client;
    if (method == Method::GET || method == Method::HEAD) && !path.starts_with("/api/") {
        return Ok(assets::serve_asset(&state.assets, &uri, &method, &headers));
    }
    if method == Method::GET && path == "/api/sessions/cleanup-counts" {
        return ok(&state.cleanup_counts.summary());
    }
    if method == Method::GET && path == "/api/meta" {
        return ok(
            &json!({"mode": "hub", "protocol": PROTOCOL, "build": state.assets.build,
            "hostname": HUB_HOSTNAME, "capabilities": &*state.capabilities}),
        );
    }
    if method == Method::GET && path == "/api/session/resources" {
        let uid = pairs
            .iter()
            .find(|(key, _)| key == "uid")
            .map(|(_, value)| value.as_str())
            .unwrap_or("");
        let scope = pairs
            .iter()
            .find(|(key, _)| key == "scope")
            .map(|(_, value)| value.as_str());
        let inclusive = crate::hub::resources::inclusive(scope).map_err(Reply::Invalid)?;
        let value =
            crate::hub::resources::get(&state.resource_nodes, registry, client, uid, inclusive)
                .await
                .map_err(Reply::Invalid)?;
        return ok(&value);
    }
    if method == Method::POST && path == "/api/session/resources/probe" {
        let body: super::process_links::SessionProbeBody =
            serde_json::from_value(Value::Object(read_body(request).await?))
                .map_err(|_| Reply::Invalid("需要会话、统计范围和探测开关".into()))?;
        let inclusive =
            crate::hub::resources::inclusive(body.scope.as_deref()).map_err(Reply::Invalid)?;
        return ok(&crate::hub::resources::probe(
            &state.resource_nodes,
            registry,
            client,
            &body.uid,
            inclusive,
            body.enabled,
            body.lease_id.as_deref(),
            body.lease_seconds,
        )
        .await
        .map_err(Reply::Invalid)?);
    }
    if method == Method::POST && path == "/api/sessions/resolve" {
        let body = serde_json::from_value::<crate::session_links::Request>(Value::Object(
            read_body(request).await?,
        ))
        .map_err(|e| Reply::Invalid(e.to_string()))?;
        return ok(
            &crate::hub::session_links::resolve(registry, client, &state.transfers, body).await,
        );
    }
    if method == Method::GET && path == "/api/session/transfers" {
        if let Some(id) = query.get("operation_id").and_then(|values| values.first()) {
            return match state.transfers.task(id).await {
                Ok(task) => ok(&json!({"operation":task})),
                Err(e) => Ok(error_json(StatusCode::CONFLICT, &e.message, &e.code)),
            };
        }
        return ok(&state.transfers.tasks());
    }
    if method == Method::GET && path == "/api/session/frozen" {
        return ok(&state.transfers.frozen());
    }
    if method == Method::GET && path == "/api/groups" {
        return ok(&state.groups.sync(registry, client, None).await);
    }
    if method == Method::POST && path == "/api/groups" {
        let body = read_body(request).await?;
        let catalog: crate::metadata::GroupCatalogUpdate =
            serde_json::from_value(Value::Object(body))
                .map_err(|_| Reply::Invalid("需要有效的分组集合".into()))?;
        let value = state.groups.sync(registry, client, Some(catalog)).await;
        // A partial fleet write still changed metadata on confirmed nodes.
        if value["synced_nodes"]
            .as_u64()
            .is_some_and(|count| count > 0)
        {
            state.ui_events.publish_sessions();
        }
        return if value["ok"] == true {
            ok(&value)
        } else {
            status(StatusCode::SERVICE_UNAVAILABLE, value)
        };
    }
    if method == Method::GET && path == "/api/nodes" {
        return ok(
            &json!({"mode": "hub", "nodes": registry.public(), "machines": registry.machines()}),
        );
    }
    if method == Method::GET && path == "/api/events" {
        let project = uri
            .query()
            .and_then(crate::project_scope::ProjectScope::from_query);
        let registry = state.registry.clone();
        let client = state.client.clone();
        let cached_sessions = state.cached_ui_sessions.clone();
        let observations = state.observations.clone();
        let receiver = state.ui_events.subscribe(move || {
            let observations = observations.clone();
            let registry = registry.clone();
            let client = client.clone();
            let cached_sessions = cached_sessions.clone();
            async move {
                let generation = observations
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .generation;
                let observed = Arc::new(aggregate::Observation::collect(&registry, &client).await);
                let prev = cached_sessions
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let sess_params: Vec<(String, String)> = match &prev {
                    Some((sig, _)) => vec![("sig".to_string(), sig.clone())],
                    None => Vec::new(),
                };
                let empty_params = Vec::new();
                // Registry::fetch returns cached state for known-offline nodes;
                // only the existing health monitor probes them for recovery.
                let (sessions, live, term) = tokio::join!(
                    aggregate::observed_sessions(&registry, &client, &sess_params, Some(&observed)),
                    aggregate::observed_live(&registry, &client, &empty_params, Some(&observed)),
                    aggregate::observed_term_list(
                        &registry,
                        &client,
                        &empty_params,
                        Some(&observed)
                    ),
                );
                let (mut sessions, live, term) = (sessions.ok()?, live.ok()?, term.ok()?);
                if sessions["unchanged"] == true {
                    if let Some((_, prev_snap)) = &prev {
                        let same_envelope = {
                            let (nodes, errors) = SessionsSnapshot::normalized_node_envelope(
                                &sessions["nodes"],
                                &sessions["errors"],
                            );
                            prev_snap.nodes() == &nodes && prev_snap.errors() == &errors
                        };
                        if same_envelope {
                            let snap = prev_snap.clone();
                            let mut snapshot = client
                                .work(move || Snapshot::from_sessions(snap, live, term))
                                .await
                                .ok()?;
                            snapshot.observation = observations
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .publish(generation, observed);
                            return Some(snapshot);
                        }
                    }
                    sessions = aggregate::observed_sessions(
                        &registry,
                        &client,
                        &empty_params,
                        Some(&observed),
                    )
                    .await
                    .ok()?;
                }
                let sig = sessions["sig"].as_str().map(str::to_owned);
                let (sessions_snap, mut snapshot) = client
                    .work(move || {
                        let snap = Arc::new(SessionsSnapshot::new(sessions));
                        let full = Snapshot::from_sessions(snap.clone(), live, term);
                        (snap, full)
                    })
                    .await
                    .ok()?;
                if let Some(sig) = sig {
                    *cached_sessions.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some((sig, sessions_snap));
                }
                snapshot.observation = observations
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .publish(generation, observed);
                Some(snapshot)
            }
        });
        return Ok(crate::ui_events::stream(
            state.ui_events.clone(),
            receiver,
            state.shutdown.clone(),
            project,
        ));
    }
    if method == Method::POST && path == "/api/nodes/order" {
        let body = read_body(request).await?;
        return set_order(&state, &body, &headers);
    }
    if method == Method::POST
        && let Some(nid) = proxy::display_route(&path).map(str::to_string)
    {
        let body = read_body(request).await?;
        return set_display(&state, &nid, &body, &headers);
    }
    let mut explicit: Option<String> = None;
    if let Some((nid, rest)) = proxy::explicit_node(&path) {
        explicit = Some(nid.to_string());
        path = rest.to_string();
    }
    if method == Method::POST && (path == "/api/process-links" || path == "/api/resources/probe") {
        return Ok((
            StatusCode::FORBIDDEN,
            axum::Json(
                json!({"code":"private_process_links_route","error":"进程关联由 Hub 后台协调"}),
            ),
        )
            .into_response());
    }
    // Move handoff is coordinated server-to-server. Do not let the generic
    // browser proxy bypass target verification or the source ownership switch.
    if path.starts_with("/api/session/transfer/")
        && !matches!(
            path.as_str(),
            "/api/session/transfer/clone"
                | "/api/session/transfer/start"
                | "/api/session/transfer/cancel"
                | "/api/session/transfer/progress"
                | "/api/session/transfer/tree"
        )
    {
        return Ok((
            StatusCode::NOT_FOUND,
            axum::Json(
                json!({"code":"private_transfer_route","error":"内部迁移接口不可通过浏览器调用"}),
            ),
        )
            .into_response());
    }
    if method == Method::GET && path == "/api/voice/models" {
        let refresh = query
            .get("refresh")
            .and_then(|v| v.first())
            .map(|s| s.trim())
            .is_some_and(|s| s == "1" || s.eq_ignore_ascii_case("true"));
        let local_override = state
            .voice
            .as_ref()
            .is_some_and(|v| v.has_explicit_url_override());
        if local_override && let Some(voice) = &state.voice {
            return match voice.list_models(refresh, state.shutdown.clone()).await {
                Ok(payload) => ok(&payload),
                Err(error) => Ok(error.into_response()),
            };
        }
        let scoped_uid = query.get("uid").and_then(|v| v.first()).map(String::as_str);
        let node_param = query
            .get("node")
            .and_then(|v| v.first())
            .map(String::as_str);
        if let Some(nid) = select_voice_node(registry, explicit.as_deref(), scoped_uid, node_param)
        {
            let mut forward_query = query.clone();
            forward_query.shift_remove("uid");
            forward_query.shift_remove("node");
            let node = registry
                .find(&nid)
                .ok_or_else(|| Reply::Invalid(NOT_REGISTERED.into()))?;
            let target = registry
                .target(&node)
                .map_err(|_| Reply::Invalid(NOT_REGISTERED.into()))?;
            let display_ip = proxy::display_ip(&headers, peer.map(|address| address.ip()));
            return Ok(proxy::proxy(
                client,
                &target,
                &node,
                state.shutdown.clone(),
                Forward {
                    nest_registry: state.registry.clone(),
                    method: method.as_str(),
                    path: "/api/voice/models",
                    query: &forward_query,
                    body: None,
                    upload: None,
                    browser: &headers,
                    display_ip: &display_ip,
                    upgrade: None,
                    terminal_observer: None,
                },
            )
            .await?);
        }
        if let Some(voice) = &state.voice {
            return match voice.list_models(refresh, state.shutdown.clone()).await {
                Ok(payload) => ok(&payload),
                Err(error) => Ok(error.into_response()),
            };
        }
        return status(
            StatusCode::NOT_IMPLEMENTED,
            json!({"error": "未配置语音输入 API Key，且当前无可用语音识别节点", "code": "voice_input_unconfigured"}),
        );
    }
    if method == Method::POST && path == "/api/voice/transcribe" {
        let mut body = read_body(request).await?;
        let local_override = state
            .voice
            .as_ref()
            .is_some_and(|v| v.has_explicit_url_override());
        if local_override && let Some(voice) = &state.voice {
            let req: crate::voice::TranscribeRequest = serde_json::from_value(Value::Object(body))
                .map_err(|_| Reply::Invalid("无效的语音识别请求".into()))?;
            return match voice.transcribe(req, state.shutdown.clone()).await {
                Ok(response) => Ok(response),
                Err(error) => Ok(error.into_response()),
            };
        }
        let scoped_uid = body.get("uid").and_then(Value::as_str);
        let node_param = query
            .get("node")
            .and_then(|v| v.first())
            .map(String::as_str);
        if let Some(nid) = select_voice_node(registry, explicit.as_deref(), scoped_uid, node_param)
        {
            body.remove("uid");
            let node = registry
                .find(&nid)
                .ok_or_else(|| Reply::Invalid(NOT_REGISTERED.into()))?;
            let target = registry
                .target(&node)
                .map_err(|_| Reply::Invalid(NOT_REGISTERED.into()))?;
            let display_ip = proxy::display_ip(&headers, peer.map(|address| address.ip()));
            return Ok(proxy::proxy(
                client,
                &target,
                &node,
                state.shutdown.clone(),
                Forward {
                    nest_registry: state.registry.clone(),
                    method: method.as_str(),
                    path: "/api/voice/transcribe",
                    query: &proxy::Query::new(),
                    body: Some(&body),
                    upload: None,
                    browser: &headers,
                    display_ip: &display_ip,
                    upgrade: None,
                    terminal_observer: None,
                },
            )
            .await?);
        }
        if let Some(voice) = &state.voice {
            let req: crate::voice::TranscribeRequest = serde_json::from_value(Value::Object(body))
                .map_err(|_| Reply::Invalid("无效的语音识别请求".into()))?;
            return match voice.transcribe(req, state.shutdown.clone()).await {
                Ok(response) => Ok(response),
                Err(error) => Ok(error.into_response()),
            };
        }
        return status(
            StatusCode::NOT_IMPLEMENTED,
            json!({"error": "未配置语音输入 API Key，且当前无可用语音识别节点", "code": "voice_input_unconfigured"}),
        );
    }
    if method == Method::GET && path == "/api/voice/realtime" {
        let local_override = state
            .voice
            .as_ref()
            .is_some_and(|v| v.has_explicit_url_override());
        if local_override && let Some(voice) = state.voice.clone() {
            return upgrade_local_realtime_ws(voice, state.shutdown.clone(), request, upgrade)
                .await;
        }
        let scoped_uid = query.get("uid").and_then(|v| v.first()).map(String::as_str);
        let node_param = query
            .get("node")
            .and_then(|v| v.first())
            .map(String::as_str);
        if let Some(nid) = select_voice_node(registry, explicit.as_deref(), scoped_uid, node_param)
        {
            let mut forward_query = query.clone();
            forward_query.shift_remove("uid");
            forward_query.shift_remove("node");
            let node = registry
                .find(&nid)
                .ok_or_else(|| Reply::Invalid(NOT_REGISTERED.into()))?;
            let target = registry
                .target(&node)
                .map_err(|_| Reply::Invalid(NOT_REGISTERED.into()))?;
            let display_ip = proxy::display_ip(&headers, peer.map(|address| address.ip()));
            return Ok(proxy::proxy(
                client,
                &target,
                &node,
                state.shutdown.clone(),
                Forward {
                    nest_registry: state.registry.clone(),
                    method: method.as_str(),
                    path: "/api/voice/realtime",
                    query: &forward_query,
                    body: None,
                    upload: None,
                    browser: &headers,
                    display_ip: &display_ip,
                    upgrade,
                    terminal_observer: None,
                },
            )
            .await?);
        }
        if let Some(voice) = state.voice.clone() {
            return upgrade_local_realtime_ws(voice, state.shutdown.clone(), request, upgrade)
                .await;
        }
        return status(
            StatusCode::NOT_IMPLEMENTED,
            json!({"error": "未配置语音输入 API Key，且当前无可用语音识别节点", "code": "voice_input_unconfigured"}),
        );
    }
    if method == Method::GET && path == "/api/ime/ws" {
        if let Some(ime) = state.ime.clone() {
            return upgrade_local_ime_ws(ime, state.shutdown.clone(), request, upgrade).await;
        }
        if let Some(nid) = select_voice_node(registry, explicit.as_deref(), None, None) {
            let node = registry
                .find(&nid)
                .ok_or_else(|| Reply::Invalid(NOT_REGISTERED.into()))?;
            let target = registry
                .target(&node)
                .map_err(|_| Reply::Invalid(NOT_REGISTERED.into()))?;
            let display_ip = proxy::display_ip(&headers, peer.map(|address| address.ip()));
            return Ok(proxy::proxy(
                client,
                &target,
                &node,
                state.shutdown.clone(),
                Forward {
                    nest_registry: state.registry.clone(),
                    method: method.as_str(),
                    path: "/api/ime/ws",
                    query: &query,
                    body: None,
                    upload: None,
                    browser: &headers,
                    display_ip: &display_ip,
                    upgrade,
                    terminal_observer: None,
                },
            )
            .await?);
        }
        return status(
            StatusCode::NOT_IMPLEMENTED,
            json!({"error": "未配置拼音加加输入法服务", "code": "web_ime_unconfigured"}),
        );
    }
    if let Some(upstream_path) = crate::ime::map_upstream_path(&path) {
        if let Some(ime) = &state.ime {
            let bytes = axum::body::to_bytes(request.into_body(), crate::ime::IME_BODY_LIMIT)
                .await
                .map_err(|_| Reply::Invalid("输入法请求体过大".into()))?;
            let payload = if bytes.is_empty() { None } else { Some(bytes) };
            let content_type = headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok());
            return match ime
                .forward_http(
                    method,
                    &upstream_path,
                    uri.query(),
                    payload,
                    content_type,
                    state.shutdown.clone(),
                )
                .await
            {
                Ok(resp) => Ok(resp),
                Err(err) => Ok(err.into_response()),
            };
        }
        if let Some(nid) = select_voice_node(registry, explicit.as_deref(), None, None) {
            let body_obj = if matches!(method, Method::POST | Method::PUT | Method::DELETE) {
                let map = read_body(request).await?;
                if map.is_empty() { None } else { Some(map) }
            } else {
                None
            };
            let node = registry
                .find(&nid)
                .ok_or_else(|| Reply::Invalid(NOT_REGISTERED.into()))?;
            let target = registry
                .target(&node)
                .map_err(|_| Reply::Invalid(NOT_REGISTERED.into()))?;
            let display_ip = proxy::display_ip(&headers, peer.map(|address| address.ip()));
            return Ok(proxy::proxy(
                client,
                &target,
                &node,
                state.shutdown.clone(),
                Forward {
                    nest_registry: state.registry.clone(),
                    method: method.as_str(),
                    path: &path,
                    query: &query,
                    body: body_obj.as_ref(),
                    upload: None,
                    browser: &headers,
                    display_ip: &display_ip,
                    upgrade: None,
                    terminal_observer: None,
                },
            )
            .await?);
        }
        return status(
            StatusCode::NOT_IMPLEMENTED,
            json!({"error": "未配置拼音加加输入法服务", "code": "web_ime_unconfigured"}),
        );
    }
    if method == Method::GET && path == "/api/session/file" {
        let accept = headers
            .get(header::ACCEPT)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        if let Some(location) = proxy::file_navigation(accept, &query, explicit.as_deref())? {
            return Ok(proxy::file_redirect(&location));
        }
    }
    if method == Method::GET && explicit.is_none() && AGGREGATED.contains(&path.as_str()) {
        let observation = headers
            .get("x-sessiondock-observation")
            .and_then(|h| h.to_str().ok())
            .and_then(|token| {
                state
                    .observations
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(token)
            });
        return aggregated(&state, &path, &pairs, observation.as_deref()).await;
    }
    if method == Method::GET
        && explicit.is_none()
        && matches!(
            path.as_str(),
            "/api/session/info" | "/api/sessions/relations"
        )
    {
        let inventory = crate::hub::relations::inventory(registry, client).await?;
        if path == "/api/sessions/relations" {
            return ok(&super::relations::top_level_catalog(inventory));
        }
        let uid = pairs
            .iter()
            .find(|(key, _)| key == "uid")
            .map(|(_, value)| value.as_str())
            .unwrap_or("");
        let mut value = crate::metadata::relations::info(&inventory, uid)
            .ok_or_else(|| ProxyError::Invalid("会话不存在".into()))?;
        if state.capabilities["research"] == true
            && let (_, Some(moves)) = registry.nesting_snapshot()
            && let Some(rows) = inventory["sessions"].as_array()
        {
            let moves = crate::hub::session_links::research_moves(rows, &moves);
            if let Some(refs) = moves.get(uid) {
                value["research_previous_refs"] = json!(refs);
                let session = &value["session"];
                let key = format!(
                    "{}:{}",
                    session["source"].as_str().unwrap_or(""),
                    session["sid"].as_str().unwrap_or("")
                );
                value["research_previous_nodes"] =
                    json!(refs.get(&key).cloned().unwrap_or_default());
            }
        }
        return ok(&value);
    }
    let attachment = ATTACHMENT_PATHS.contains(&path.as_str());
    let (mut body, upload) = if method == Method::POST && !attachment {
        (Some(read_body(request).await?), None)
    } else if method == Method::POST {
        (
            None,
            Some(Upload {
                body: request.into_body(),
            }),
        )
    } else {
        (None, None)
    };
    // Check fleet identities before relation preparation replaces remote UIDs
    // with descriptors that the receiving node cannot fence locally.
    if method != Method::GET && !super::transfer_fence::readonly(&path) {
        let mut uids = std::collections::BTreeSet::new();
        if let Some(body) = &body {
            super::transfer_fence::identities(&Value::Object(body.clone()), &mut uids);
        }
        for (key, value) in &pairs {
            super::transfer_fence::identities(&json!({key:value}), &mut uids);
        }
        if state.transfers.frozen()["uids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|uid| uids.contains(uid))
        {
            return status(
                StatusCode::CONFLICT,
                json!({
                    "code":"move_session_locked", "error":"会话正在迁移，已冻结修改操作"
                }),
            );
        }
    }
    if matches!(
        path.as_str(),
        "/api/term/create"
            | "/api/codex-sdk/create"
            | "/api/native-sdk/create"
            | "/api/exec/create"
    ) && let Some(body) = body.as_mut()
    {
        crate::hub::relations::prepare_launch_parent(registry, client, body, explicit.as_deref())
            .await?;
        crate::hub::relations::prepare_continuation(registry, client, body).await?;
    }
    if path == "/api/session/predecessor"
        && let Some(body) = body.as_mut()
    {
        body.remove("remote_predecessor");
        if explicit.is_none() {
            crate::hub::relations::prepare(registry, client, body).await?;
        }
    }
    let _nest_writer = if method == Method::POST && path == "/api/session/nest" {
        Some(crate::hub::nest::WRITER.lock().await)
    } else {
        None
    };
    if path == "/api/session/nest"
        && let Some(body) = body.as_mut()
    {
        body.remove("remote_parent");
        body.remove("move_fence");
        if explicit.is_none() {
            crate::hub::nest::prepare(registry, client, body).await?;
        }
    }
    if path == "/api/session/transfer/tree"
        && let Some(body) = body.as_mut()
    {
        body.remove("related_uids");
    }
    if explicit.is_none() {
        if method == Method::POST
            && matches!(
                path.as_str(),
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
            let request = serde_json::from_value::<crate::hub::transfer::Request>(Value::Object(
                transfer_body,
            ))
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
            return match result {
                Ok(Ok(value)) if start => {
                    Ok((StatusCode::ACCEPTED, axum::Json(value)).into_response())
                }
                Ok(Ok(value)) => ok(&value),
                Ok(Err(e)) => Ok(error_json(StatusCode::CONFLICT, &e.message, &e.code)),
                Err(e) => Ok(error_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &e.to_string(),
                    "move_io",
                )),
            };
        }
        if path == "/api/sessions/delete" {
            let value = Value::Object(body.unwrap_or_default());
            return ok(&aggregate::delete(registry, client, &value).await?);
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
            return ok(&value);
        }
        if path == "/api/trash/purge"
            && body
                .as_ref()
                .and_then(|map| map.get("all"))
                .is_some_and(truthy)
        {
            return ok(&aggregate::purge_all(
                registry,
                client,
                &pairs,
                &Value::Object(body.as_ref().unwrap().clone()),
            )
            .await?);
        }
        if path == "/api/audit/browser" {
            return browser_audit(&state, &body.unwrap_or_default()).await;
        }
    }
    let resolved = proxy::resolve(explicit.as_deref(), method.as_str(), &path, query, body)?;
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
    if method == Method::POST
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
    let display_ip = proxy::display_ip(&headers, peer.map(|address| address.ip()));
    let terminal_observer = (resolved.path == "/api/term/attach")
        .then(|| terminal_observer(&state, target.clone(), &node.id, &resolved.query))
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
            browser: &headers,
            display_ip: &display_ip,
            upgrade,
            terminal_observer,
        },
    )
    .await?;
    if method == Method::POST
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
    if method == Method::POST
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
    if method == Method::POST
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

fn json_bytes_response(status: StatusCode, bytes: axum::body::Bytes) -> Response {
    let length = bytes.len();
    let mut response = (status, Body::from(bytes)).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    headers.insert("x-sessiondock-decoded-length", HeaderValue::from(length));
    response
}

/// `HubHandler.aggregate`: the merged read, or the NDJSON search stream.
async fn aggregated(
    state: &HubState,
    path: &str,
    query: &Params,
    observation: Option<&aggregate::Observation>,
) -> Result<Response, Reply> {
    let registry = &state.registry;
    let client = &state.client;
    let sid_output = query.iter().any(|(k, v)| k == "identity" && v == "sid");
    if path == "/api/search" && sid_output && !aggregate::progress_requested(query) {
        let legacy: Vec<_> = query
            .iter()
            .filter(|(k, _)| k != "identity")
            .cloned()
            .collect();
        let mut data = aggregate::search(registry, client, &legacy).await?;
        crate::session_links::public::search(&mut data, "", "");
        return ok(&data);
    }
    if matches!(path, "/api/sessions" | "/api/live") && sid_output {
        // Keep the Hub/node transport compatible during rolling upgrades. The
        // Hub projects node-scoped references only after merging their rows.
        let legacy: Vec<_> = query
            .iter()
            .filter(|(k, _)| k != "identity")
            .cloned()
            .collect();
        if path == "/api/sessions" {
            let mut list =
                aggregate::observed_sessions(registry, client, &legacy, observation).await?;
            if let (_, Some(moves)) = registry.nesting_snapshot()
                && let Some(rows) = list.get_mut("sessions").and_then(Value::as_array_mut)
            {
                let previous = crate::hub::session_links::research_moves(rows, &moves);
                for row in rows {
                    if let Some(nodes) = row["uid"].as_str().and_then(|uid| previous.get(uid)) {
                        row["previous_move_refs"] = json!(nodes);
                    }
                }
            }
            return ok(&crate::session_links::public::list(list, "", ""));
        }
        return ok(&aggregate::sid_live(registry, client, query).await?);
    }
    if path == "/api/sessions" {
        let (bytes, prepared) =
            aggregate::observed_sessions_prepared(registry, client, query, observation).await?;
        let mut response = json_bytes_response(StatusCode::OK, bytes);
        if let Some(prepared) = prepared {
            response.extensions_mut().insert(prepared);
        }
        return Ok(response);
    }
    if path == "/api/term/list" {
        let (bytes, prepared) =
            aggregate::observed_term_list_prepared(registry, client, query, observation).await?;
        let mut response = json_bytes_response(StatusCode::OK, bytes);
        if let Some(prepared) = prepared {
            response.extensions_mut().insert(prepared);
        }
        return Ok(response);
    }
    let bytes = match path {
        "/api/search" if aggregate::progress_requested(query) => {
            let legacy: Vec<_> = query
                .iter()
                .filter(|(k, _)| k != "identity")
                .cloned()
                .collect();
            let stream = aggregate::search_stream(registry.clone(), client.clone(), &legacy)?;
            let stream = stream.map(move |line| {
                if !sid_output {
                    return line;
                }
                let mut event: Value =
                    serde_json::from_str(&line).expect("serialized search event");
                crate::session_links::public::search(&mut event, "", "");
                format!("{event}\n")
            });
            let body = Body::from_stream(
                stream
                    .take_until(state.shutdown.clone().cancelled_owned())
                    .map(|line| Ok::<_, std::io::Error>(axum::body::Bytes::from(line))),
            );
            let mut response = (StatusCode::OK, body).into_response();
            let headers = response.headers_mut();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/x-ndjson; charset=utf-8"),
            );
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
            headers.insert(header::CONNECTION, HeaderValue::from_static("close"));
            return Ok(response);
        }
        "/api/search" => aggregate::search_bytes(registry, client, query).await?,
        "/api/live" => aggregate::observed_live_bytes(registry, client, query, observation).await?,
        _ => aggregate::trash_bytes(registry, client, query).await?,
    };
    Ok(json_bytes_response(StatusCode::OK, bytes))
}

/// 网页只改机器的名称、配色和是否启用；接机器、下机器、地址和凭据仍是服务器端操作。
fn set_display(
    state: &HubState,
    nid: &str,
    body: &Map<String, Value>,
    headers: &axum::http::HeaderMap,
) -> Result<Response, Reply> {
    let started = std::time::Instant::now();
    let registry = &state.registry;
    let Some(node) = registry.find(nid) else {
        return status(StatusCode::NOT_FOUND, json!({"error": NOT_REGISTERED}));
    };
    let before = json!({"name": node.name, "color": node.color(), "enabled": node.enabled()});
    let flag = match body.get("enabled") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(flag)) => Some(*flag),
        Some(_) => {
            return status(
                StatusCode::BAD_REQUEST,
                json!({"error": "enabled 只能是 true 或 false"}),
            );
        }
    };
    let text = |key: &str| -> Result<Option<String>, Reply> {
        match body.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) => Ok(Some(value.clone())),
            Some(_) => Err(Reply::Invalid(format!("{key} 必须是字符串"))),
        }
    };
    let name = text("name")?;
    let color = text("color")?;
    let row = match registry.update_display(nid, name.as_deref(), color.as_deref(), flag) {
        Ok(row) => row,
        Err(RegistryError::NotFound(_)) => {
            return status(StatusCode::NOT_FOUND, json!({"error": NOT_REGISTERED}));
        }
        Err(RegistryError::Invalid(message)) => {
            return status(StatusCode::BAD_REQUEST, json!({"error": message}));
        }
        Err(error) => return Err(Reply::Invalid(error.to_string())),
    };
    let after = json!({"name": row.name, "color": row.color, "enabled": row.enabled});
    if after != before
        && let Some(audit) = &state.audit
    {
        audit.record(
            "hub.node.display.changed",
            "terminal",
            json!({"node_id": nid, "from": before, "to": after,
                "page_id": crate::log::id_header(headers, "x-sessiondock-page"),
                "trace_id": crate::log::id_header(headers, "x-sessiondock-trace"),
                "duration_ms": started.elapsed().as_millis()}),
        );
    }
    ok(
        &json!({"ok": true, "node": {"id": row.id, "name": row.name, "color": row.color,
        "enabled": row.enabled}}),
    )
}

/// 设置页拖动后的机器顺序：机器筛选、新建会话下拉和设置页都按它排。
fn set_order(
    state: &HubState,
    body: &Map<String, Value>,
    headers: &axum::http::HeaderMap,
) -> Result<Response, Reply> {
    let started = std::time::Instant::now();
    let registry = &state.registry;
    let before: Vec<String> = registry
        .machines()
        .iter()
        .filter_map(|row| row["id"].as_str().map(str::to_string))
        .collect();
    let after = match registry.reorder_json(body.get("ids").unwrap_or(&Value::Null)) {
        Ok(after) => after,
        Err(RegistryError::Invalid(message)) => {
            return status(StatusCode::BAD_REQUEST, json!({"error": message}));
        }
        Err(error) => return Err(Reply::Invalid(error.to_string())),
    };
    if after != before
        && let Some(audit) = &state.audit
    {
        audit.record(
            "hub.node.order.changed",
            "terminal",
            json!({"from": before, "to": after,
                "page_id": crate::log::id_header(headers, "x-sessiondock-page"),
                "trace_id": crate::log::id_header(headers, "x-sessiondock-trace"),
                "duration_ms": started.elapsed().as_millis()}),
        );
    }
    ok(&json!({"ok": true, "machines": registry.machines()}))
}

/// `HubHandler.browser_audit`: split the batch by machine and forward each
/// share with a short timeout; failures are ignored, the page never waits
/// on diagnostics.
async fn browser_audit(state: &HubState, body: &Map<String, Value>) -> Result<Response, Reply> {
    let groups = proxy::group_browser_audit(body, &state.page_nodes);
    let registry = &state.registry;
    let client = &state.client;
    let forwards = groups.iter().filter_map(|group| {
        registry.get(&group.nid).map(|node| async move {
            let _ = registry
                .request(
                    client,
                    &node,
                    "/api/audit/browser",
                    "POST",
                    Some(&group.body),
                    AUDIT_TIMEOUT,
                )
                .await;
        })
    });
    futures_util::future::join_all(forwards).await;
    ok(&json!({"ok": true}))
}
