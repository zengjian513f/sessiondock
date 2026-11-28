//! Structured server log: one JSON object per line on stderr (journald keeps
//! it under the service unit). See `docs/logging.md`.
//!
//! Lines carry `ts`, `level`, `event` and the caller's fields. Callers pass
//! metadata only: never credentials, conversation text, native records or
//! request bodies. The request layer logs method, path without the query
//! string, status, duration and the page's trace/page ids.

use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering},
};
use std::time::Instant;
mod progress;
#[path = "../../runtime_log.rs"]
mod runtime;

use axum::{
    extract::Request,
    http::{HeaderMap, HeaderValue, header},
    middleware::Next,
    response::Response,
};
use serde_json::{Value, json};

/// Which requests the request layer logs (`SESSIONDOCK_LOG_REQUESTS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestLog {
    /// Every `/api` request.
    All,
    /// 5xx answers and requests slower than [`SLOW_MS`] (the default).
    Errors,
    Off,
}

/// A request at least this slow is logged in `errors` mode.
pub const SLOW_MS: u128 = 2000;

impl RequestLog {
    pub fn from_env() -> Self {
        match std::env::var("SESSIONDOCK_LOG_REQUESTS").as_deref() {
            Ok("all") => Self::All,
            Ok("off") => Self::Off,
            _ => Self::Errors,
        }
    }
}

fn request_mode() -> RequestLog {
    static MODE: OnceLock<RequestLog> = OnceLock::new();
    *MODE.get_or_init(RequestLog::from_env)
}

pub fn snapshot() -> Value {
    runtime::snapshot()
}
pub async fn shutdown() -> bool {
    emit("info", "runtime.stopping", snapshot());
    tokio::task::spawn_blocking(runtime::shutdown)
        .await
        .unwrap_or(false)
}

fn ensure_initialized() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        let directory = match std::env::var_os("SESSIONDOCK_RUNTIME_LOG_DIR") {
            Some(value) if value == "-" => None,
            Some(value) => Some(std::path::PathBuf::from(value)),
            None => std::env::var_os("SESSIONDOCK_STATE_DIR")
                .map(|p| std::path::PathBuf::from(p).join("runtime-logs")),
        };
        runtime::init(directory, "server", json!({}));
    });
}

pub fn emit(level: &str, event: &str, mut fields: Value) {
    ensure_initialized();
    if !fields.is_object() {
        fields = json!({"data": fields});
    }
    runtime::emit(level, event, fields);
}

pub fn info(event: &str, fields: Value) {
    emit("info", event, fields);
}

/// Preserve each low-frequency state transition instead of folding distinct
/// requests/states into a five-second example. Never use for token/byte streams.
pub fn transition(level: &str, event: &str, mut fields: Value) {
    fields["aggregation"] = json!("none");
    emit(level, event, fields);
}

pub fn warn(event: &str, fields: Value) {
    emit("warn", event, fields);
}

pub fn error(event: &str, fields: Value) {
    emit("error", event, fields);
}

/// The error `code` of an [`crate::error::ApiError`] answer, for the request log.
#[derive(Clone, Copy)]
pub struct ErrorCode(pub &'static str);

/// Identifier headers the page already sends; at most 64 printable bytes.
pub(crate) fn id_header(headers: &HeaderMap, name: &str) -> Option<String> {
    let value = headers.get(name)?.to_str().ok()?;
    (!value.is_empty() && value.len() <= 64 && value.bytes().all(|b| b.is_ascii_graphic()))
        .then(|| value.to_owned())
}

tokio::task_local! { static REQUEST_PROGRESS: progress::Progress; }

pub(crate) fn request_progress() -> Option<progress::Progress> {
    REQUEST_PROGRESS.try_with(Clone::clone).ok()
}

pub(crate) fn phase(name: &'static str) {
    let _ = REQUEST_PROGRESS.try_with(|progress| progress.set(name, None));
}

pub(crate) fn rpc_phase(name: &'static str, method: &str) {
    let _ = REQUEST_PROGRESS.try_with(|progress| progress.set(name, Some(method)));
}

fn watched_route(path: &str) -> Option<&str> {
    match path {
        "/api/codex-sdk/events"
        | "/api/codex-sdk/open"
        | "/api/codex-sdk/limits"
        | "/api/native-sdk/events"
        | "/api/native-sdk/open" => Some(path),
        _ if path
            .strip_prefix("/api/messages/")
            .is_some_and(|uid| !uid.contains('/')) =>
        {
            Some("/api/messages/:uid")
        }
        _ => None,
    }
}

fn copy_stream_ids(request: &mut Request) {
    for (key, name) in [
        ("_trace_id=", "x-sessiondock-trace"),
        ("_page_id=", "x-sessiondock-page"),
    ] {
        let value = request
            .uri()
            .query()
            .unwrap_or_default()
            .split('&')
            .find_map(|pair| pair.strip_prefix(key))
            .filter(|value| {
                !value.is_empty()
                    && value.len() <= 64
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
            .and_then(|value| HeaderValue::from_str(value).ok());
        if let Some(value) = value {
            request.headers_mut().entry(name).or_insert(value);
        }
    }
}

/// Request layer for the `/api` routers.
pub async fn requests(request: Request, next: Next) -> Response {
    requests_for("node", request, next).await
}

pub(crate) async fn hub_requests(request: Request, next: Next) -> Response {
    requests_for("hub", request, next).await
}

async fn requests_for(component: &'static str, mut request: Request, next: Next) -> Response {
    let mode = request_mode();
    if mode == RequestLog::Off || !request.uri().path().starts_with("/api/") {
        return next.run(request).await;
    }
    let method = request.method().to_string();
    let path = request.uri().path().to_owned();
    let route = watched_route(&path);
    let stream = route.is_some() && path.ends_with("/events");
    if stream {
        copy_stream_ids(&mut request);
    }
    if route.is_some() && id_header(request.headers(), "x-sessiondock-trace").is_none() {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let trace = format!("sd-{}-{seq}", std::process::id());
        request.headers_mut().insert(
            "x-sessiondock-trace",
            HeaderValue::from_str(&trace).unwrap(),
        );
    }
    let trace = id_header(request.headers(), "x-sessiondock-trace");
    let page = id_header(request.headers(), "x-sessiondock-page");
    let started = Instant::now();
    let response = if let Some(route) = route {
        let context = json!({"component":component,"route":route,"trace":trace,"page":page});
        let mut watch = progress::Watch::new(context.clone(), "route", false);
        let response = REQUEST_PROGRESS
            .scope(watch.progress.clone(), next.run(request))
            .await;
        watch.outcome("response_headers");
        let sse = response
            .headers()
            .get(header::CONTENT_TYPE)
            .is_some_and(|kind| kind.as_bytes().starts_with(b"text/event-stream"));
        if stream && sse {
            progress::observe_stream(response, context)
        } else {
            response
        }
    } else {
        next.run(request).await
    };
    let ms = started.elapsed().as_millis();
    let status = response.status();
    let failed = status.is_server_error();
    if mode == RequestLog::Errors && !failed && ms < SLOW_MS {
        return response;
    }
    let mut fields = json!({"method": method, "path": path, "status": status.as_u16(), "ms": ms});
    if let Some(code) = response.extensions().get::<ErrorCode>() {
        fields["code"] = json!(code.0);
    }
    if let Some(trace) = trace {
        fields["trace"] = json!(trace);
    }
    if let Some(page) = page {
        fields["page"] = json!(page);
    }
    let level = if failed {
        "error"
    } else if ms >= SLOW_MS || status.is_client_error() {
        "warn"
    } else {
        "info"
    };
    emit(level, "http.request", fields);
    response
}
