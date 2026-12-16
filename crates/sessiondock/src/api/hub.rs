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

mod local;
mod mutations;
mod proxy_dispatch;
mod voice_ime;

use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Extension, Router,
    extract::{ConnectInfo, Request, State},
    http::{HeaderValue, Method, StatusCode, header, uri::Authority},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::any,
};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::{
    assets::{Assets, HUB_HOSTNAME, HUB_STORAGE_NAMESPACE, Mode},
    hub::{
        Client, Monitor, Registry, aggregate,
        proxy::{self, ATTACHMENT_PATHS, PageNodes, ProxyError, Upload, json_response},
    },
    hub_config::HubConfig,
    ui_events::{EventBus, SessionsSnapshot},
};

/// Routes the hub answers itself (method, path); everything else is
/// resolved to one machine. `tests/route_ledger.py` reads this table.
pub const HUB_ROUTES: &[(&str, &str)] = &[
    ("GET", "/api/meta"),
    ("GET", "/api/events"),
    ("GET", "/api/nodes"),
    ("GET", "/api/shell-env"),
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
    ("POST", "/api/syntax/highlight"),
    ("POST", "/api/session/clone"),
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
        "backend": "rust", "hub": true, "cleanup_counts": true, "session_stop": true, "session_delete_tree": true, "session_delete_tree_sources": ["claude","codex","grok","droid","codebuddy","omp"], "session_clone_local_codex": true, "session_clone_remote": false, "session_move_remote": true, "transfer_confirm_mode": true, "session_link_lineage": true, "session_relations": true, "conversation_send": true, "conversation_path_completion": true, "voice_input": true, "codex_sdk": true, "native_sdks": {"grok":true,"agy":true,"opencode":true,"claude":true,"kiro":true,"codebuddy":true,"droid":true,"omp":true}, "storage_namespace": HUB_STORAGE_NAMESPACE,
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
    .layer(middleware::from_fn(crate::api::gzip_middleware))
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
    .with_snapshot_interval(config.snapshot_interval))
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
            let params = vec![("online_only".into(), "1".into())];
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

/// `HubHandler.read_body`: at most `limit` bytes of one JSON object;
/// chunked bodies are refused; an empty body is `{}`.
async fn read_body(request: Request, limit: usize) -> Result<Map<String, Value>, Reply> {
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
    if size > limit as u64 {
        return Err(Reply::Invalid("request too large".into()));
    }
    let bytes = axum::body::to_bytes(request.into_body(), limit)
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

fn query_str<'a>(query: &'a proxy::Query, key: &str) -> Option<&'a str> {
    query.get(key).and_then(|v| v.first()).map(String::as_str)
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
    // consumed; only `/api/term/attach` (and local voice/IME WS) ever awaits it.
    let upgrade = request
        .extensions_mut()
        .remove::<hyper::upgrade::OnUpgrade>();
    let request = match local::handle_local_route(&state, &path, &query, &pairs, request).await? {
        Ok(response) => return Ok(response),
        Err(request) => request,
    };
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
    let (request, upgrade) = match voice_ime::handle_voice_or_ime(
        &state,
        &method,
        &uri,
        &path,
        &query,
        explicit.as_deref(),
        &headers,
        peer,
        request,
        upgrade,
    )
    .await?
    {
        voice_ime::VoiceImeOutcome::Handled(response) => return Ok(response),
        voice_ime::VoiceImeOutcome::Pass { request, upgrade } => (request, upgrade),
    };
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
        return local::aggregated(&state, &path, &pairs, observation.as_deref()).await;
    }
    if method == Method::GET
        && explicit.is_none()
        && matches!(
            path.as_str(),
            "/api/session/info" | "/api/sessions/relations"
        )
    {
        return local::handle_relations_info(&state, &path, &pairs).await;
    }
    let attachment = ATTACHMENT_PATHS.contains(&path.as_str());
    let (mut body, upload) = if method == Method::POST && !attachment {
        (
            Some(read_body(request, super::request_body_limit(&path)).await?),
            None,
        )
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
    if let Some(rejected) = mutations::check_transfer_fence(
        &state,
        &method,
        &path,
        explicit.as_deref(),
        body.as_ref(),
        &pairs,
    )? {
        return Ok(rejected);
    }
    let _nest_writer = mutations::prepare_mutation_body(
        &state,
        &method,
        &path,
        explicit.as_deref(),
        &query,
        body.as_mut(),
    )
    .await?;
    let body = if explicit.is_none() {
        match mutations::handle_hub_mutation(&state, &method, &path, &pairs, body).await? {
            Ok(response) => return Ok(response),
            Err(body) => body,
        }
    } else {
        body
    };
    proxy_dispatch::forward_to_node(
        &state,
        explicit.as_deref(),
        &method,
        &path,
        query,
        body,
        upload,
        &headers,
        peer,
        upgrade,
    )
    .await
}
