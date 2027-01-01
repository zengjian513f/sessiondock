//! Axum transport router nested at `/api`. Handlers stay in sibling modules;
//! this file only mounts routes, `/meta`/`/nodes`, and the 404 fallback.
//! Unconfigured capabilities fail at the handler; unknown paths are
//! `not_found`. `node_router` mounts the same `/api` tree for the node
//! listener without the static page; its gate is `node_auth`.

mod agent_usage;
mod audit;
mod bug_report;
mod bug_report_sdk;
pub(crate) mod cleanup;
mod codex_sdk;
mod codex_sdk_actions;
mod codex_sdk_controls;
mod conversation;
mod events;
mod exec;
pub(crate) mod launch_parent;
mod submission;
mod files;
mod final_screen;
mod health;
pub mod hub;
mod ime;
pub(crate) mod lifecycle;
mod media;
mod metadata;
mod native_sdk;
pub(crate) mod node_auth;
mod process_links;
mod quotas;
mod read;
mod relations;
pub(crate) mod runtime;
pub(crate) mod sdk_resume;
mod search;
pub(crate) mod session_address;
mod shell_env;
mod syntax;
mod terminal;
mod transfer;
pub(crate) use transfer::fence as transfer_fence;
mod trash;
mod trash_tree;
pub(crate) mod unread;
mod voice;

use axum::{
    Json, Router,
    body::{Body, HttpBody, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::Response,
    routing::{delete, get, post},
};
use serde_json::{Value, json};
use std::io::Write;

use crate::{error::ApiError, state::AppState};

const GZIP_API_MIN_BYTES: usize = 4 * 1024;
const GZIP_BLOCKING_THRESHOLD: usize = 128 * 1024;

fn is_compressible_api_type(headers: &HeaderMap) -> bool {
    let Some(value) = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let mime = value
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        mime.as_str(),
        "application/json"
            | "application/x-ndjson"
            | "text/plain"
            | "text/html"
            | "text/css"
            | "application/javascript"
            | "text/javascript"
    )
}

fn append_vary_accept_encoding(headers: &mut HeaderMap) {
    let already = headers
        .get_all(header::VARY)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|v| {
            v.split(',')
                .any(|part| part.trim().eq_ignore_ascii_case("accept-encoding"))
        });
    if already {
        return;
    }
    if let Some(existing) = headers
        .get(header::VARY)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        && let Ok(combined) = HeaderValue::from_str(&format!("{existing}, Accept-Encoding"))
    {
        headers.insert(header::VARY, combined);
        return;
    }
    headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
}

fn compress_gzip_fast(raw: &[u8]) -> Option<Vec<u8>> {
    let mut encoder = flate2::write::GzEncoder::new(
        Vec::with_capacity(raw.len() / 2),
        flate2::Compression::fast(),
    );
    encoder.write_all(raw).ok()?;
    let compressed = encoder.finish().ok()?;
    (compressed.len() < raw.len()).then_some(compressed)
}

/// On-demand gzip compression for complete in-memory API responses (`>= 4 KiB`).
/// Streaming responses (SSE, NDJSON search streams, file downloads), Range/206,
/// 101 upgrades, HEAD, and already-encoded or binary media pass through untouched.
pub(crate) async fn gzip_middleware(request: Request, next: Next) -> Response {
    let wants_gzip = *request.method() != Method::HEAD
        && request.uri().path().starts_with("/api/")
        && !request.headers().contains_key(header::UPGRADE)
        && crate::assets::accepts_gzip(request.headers());
    let response = next.run(request).await;
    if !wants_gzip {
        return response;
    }
    let status = response.status();
    if status.is_informational()
        || status == StatusCode::NO_CONTENT
        || status == StatusCode::PARTIAL_CONTENT
        || status == StatusCode::NOT_MODIFIED
    {
        return response;
    }
    let headers = response.headers();
    if headers.contains_key(header::CONTENT_ENCODING)
        || headers.contains_key(header::CONTENT_RANGE)
        || !is_compressible_api_type(headers)
    {
        return response;
    }
    let Some(exact) = response.body().size_hint().exact() else {
        return response;
    };
    if exact < GZIP_API_MIN_BYTES as u64 {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(raw) = to_bytes(body, usize::MAX).await else {
        return Response::from_parts(parts, Body::empty());
    };
    let compressed = if raw.len() >= GZIP_BLOCKING_THRESHOLD {
        let input = raw.clone();
        tokio::task::spawn_blocking(move || compress_gzip_fast(&input))
            .await
            .ok()
            .flatten()
    } else {
        compress_gzip_fast(&raw)
    };
    if let Some(compressed) = compressed {
        parts
            .headers
            .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        parts
            .headers
            .insert(header::CONTENT_LENGTH, HeaderValue::from(compressed.len()));
        append_vary_accept_encoding(&mut parts.headers);
        Response::from_parts(parts, Body::from(compressed))
    } else {
        Response::from_parts(parts, Body::from(raw))
    }
}

/// Match each handler's request-body policy, including raw uploads.
pub(crate) fn request_body_limit(path: &str) -> usize {
    match path {
        "/api/session/attachment" => bug_report::ATTACHMENT_BODY_LIMIT,
        "/api/bug-report" => bug_report::REPORT_BODY_LIMIT,
        "/api/voice/transcribe" => voice::VOICE_BODY_LIMIT,
        "/api/ime/compose" | "/api/ime/commit" | "/api/ime/user-words" | "/api/ime/context" => {
            ime::IME_BODY_LIMIT
        }
        "/api/session/star"
        | "/api/session/group"
        | "/api/groups"
        | "/api/session/nest"
        | "/api/sessions/fork-visibility"
        | "/api/audit/browser"
        | "/api/bug-report/capture"
        | "/api/trash/restore"
        | "/api/trash/purge"
        | "/api/sessions/delete"
        | "/api/session/resolve-files" => 4 * 1024 * 1024,
        "/api/clients/update" => 64 * 1024,
        _ => usize::MAX,
    }
}

pub fn router() -> Router<AppState> {
    let router = Router::new()
        .route("/launch/identity", get(launch_parent::identity))
        .route("/session/caller", get(launch_parent::caller))
        .route("/exec/create", post(exec::create))
        .route("/exec/status", get(exec::status))
        .route("/exec/output", get(exec::output))
        .route("/exec/ack", post(exec::ack))
        .route("/session/submission", get(submission::get))
        .route("/health", get(health::get_health))
        .route(
            "/syntax/highlight",
            post(syntax::highlight).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route("/quotas", get(quotas::get))
        .route("/quotas/refresh", post(quotas::refresh))
        .route("/usage", get(agent_usage::get))
        .route("/usage/refresh", post(agent_usage::refresh))
        .route("/usage/settings", post(agent_usage::configure))
        .route("/sessions/cleanup-counts", get(cleanup::get))
        .route("/resources", get(process_links::resources))
        .route(
            "/resources/compact",
            post(process_links::compact_session_resources),
        )
        .route("/session/resources", get(process_links::session_resources))
        .route(
            "/session/resources/probe",
            post(process_links::session_probe),
        )
        .route("/resources/probe", post(process_links::node_probe))
        .route(
            "/process-links",
            get(process_links::get)
                .post(process_links::post)
                .layer(axum::Extension(std::sync::Arc::new(
                    crate::runtime::process_links::sync::Store::default(),
                ))),
        )
        .route("/meta", get(meta))
        .route("/nodes", get(nodes))
        .route(
            "/groups",
            get(metadata::groups).post(metadata::merge_groups),
        )
        .route("/session/group", post(metadata::session_group))
        .route("/session/info", get(relations::info))
        .route("/session/frozen", get(transfer::fence::frozen))
        .route("/session/relations/hints", get(relations::hints))
        .route("/session/predecessor", post(relations::save))
        .route("/sessions/relations", get(relations::catalog))
        .route("/sessions", get(read::list))
        .route("/events", get(events::events))
        .route("/sessions/resolve", post(read::resolve_links))
        .route(
            "/sessions/unread",
            post(unread::unread).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route("/messages/{uid}", get(read::messages))
        .route("/messages/{uid}/page", get(read::history_page))
        .route("/messages/{uid}/media-page", get(read::media_page))
        .route("/media/{token}", get(media::get))
        .route("/session/input-history", get(read::input_history))
        .route(
            "/session/conversation",
            get(conversation::get).post(conversation::save),
        )
        .route("/session/conversation/restart", post(conversation::restart))
        .route("/session/conversation/send", post(conversation::send))
        .route("/session/conversation/check", post(conversation::check))
        .route(
            "/session/conversation/complete-path",
            get(conversation::complete_path),
        )
        .route(
            "/session/conversation/queued/dismiss",
            post(conversation::dismiss_queued),
        )
        .route(
            "/session/conversation/attachment",
            post(conversation::upload)
                .get(conversation::staged)
                .layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route(
            "/session/conversation/attachment/status",
            get(conversation::upload_status),
        )
        .route(
            "/session/conversation/attachment/discard",
            post(conversation::discard),
        )
        .route("/session/conversation/import", post(conversation::import))
        .route("/session/conversation/drafts", get(conversation::drafts))
        .route("/watch", get(read::watch))
        .route("/search", get(search::get))
        .route(
            "/session/resolve-files",
            post(files::resolve).layer(axum::extract::DefaultBodyLimit::max(request_body_limit(
                "/api/session/resolve-files",
            ))),
        )
        .route("/session/file", get(files::file))
        // Raw attachments target a native session cwd or the bug-report repo.
        // Without a query uid, retain JSON upload completion.
        .route(
            "/session/attachment",
            post(bug_report::attachment).layer(axum::extract::DefaultBodyLimit::max(
                request_body_limit("/api/session/attachment"),
            )),
        )
        .route(
            "/session/star",
            post(metadata::star).layer(axum::extract::DefaultBodyLimit::max(request_body_limit(
                "/api/session/star",
            ))),
        )
        .route(
            "/sessions/fork-visibility",
            post(metadata::visibility).layer(axum::extract::DefaultBodyLimit::max(
                request_body_limit("/api/sessions/fork-visibility"),
            )),
        )
        .route(
            "/session/nest",
            post(metadata::nest).layer(axum::extract::DefaultBodyLimit::max(request_body_limit(
                "/api/session/nest",
            ))),
        )
        .route("/session/tree/plan", post(trash_tree::plan))
        .route("/session/tree/delete", post(trash_tree::delete))
        .route("/session/tree/progress", post(trash_tree::progress))
        .route("/session/clone/plan", post(transfer::plan))
        .route("/session/transfer/tree", post(transfer::tree))
        .route("/session/clone", post(transfer::execute))
        .route("/session/clone/cancel", post(transfer::cancel_clone))
        .route("/session/clone/progress", post(transfer::clone_progress))
        .route("/term/list", get(terminal::list))
        .route("/term/create", post(lifecycle::create))
        .route("/term/takeover", post(lifecycle::takeover))
        .route("/term/complete-dir", get(lifecycle::complete_dir))
        .route(
            "/term/check-dirs",
            post(lifecycle::check_dirs).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route("/term/models", get(lifecycle::models))
        // Machine settings: installed CLI versions and a manual update.
        .route("/clients", get(lifecycle::clients))
        .route(
            "/clients/update",
            post(lifecycle::client_update).layer(axum::extract::DefaultBodyLimit::max(
                request_body_limit("/api/clients/update"),
            )),
        )
        .route("/term/bind", post(lifecycle::bind))
        // Drop a finished pending receipt from the sidebar;
        // never kills or deletes anything.
        .route("/term/discard", post(lifecycle::discard))
        .route("/term/kill", post(lifecycle::cancel))
        .route("/session/freeze", post(lifecycle::freeze))
        // Stop the selected managed or precisely observed native CLI.
        .route("/session/stop", post(lifecycle::stop))
        .route("/term/claim", post(terminal::claim))
        .route("/term/attach", get(terminal::attach))
        // Grid-protocol scrollback paging under the page's own lease.
        .route("/term/grid/history", get(terminal::grid_history))
        // The final screen an exited session left (read-only, no lease).
        .route("/term/final", get(final_screen::get))
        // The host applies its decoded-input protocol limit after JSON parsing.
        .route("/term/send", post(terminal::send))
        .route("/term/scroll", post(terminal::scroll))
        // Codex SDK mode: the shared app-server daemon behind one connection.
        .route("/native-sdk/events", get(native_sdk::events))
        .route("/native-sdk/{method}", post(native_sdk::call))
        .route("/codex-sdk/create", post(codex_sdk::create))
        .route("/codex-sdk/record-launches", post(codex_sdk_actions::record_launches))
        .route("/codex-sdk/discard", post(codex_sdk::discard))
        .route("/codex-sdk/open", post(codex_sdk::open))
        .route("/codex-sdk/events", get(codex_sdk::events))
        .route("/codex-sdk/turn", post(codex_sdk::turn))
        .route("/codex-sdk/queue", post(codex_sdk::queue_action))
        .route("/codex-sdk/interrupt", post(codex_sdk::interrupt))
        .route("/codex-sdk/stop", post(codex_sdk::stop))
        .route("/codex-sdk/respond", post(codex_sdk::respond))
        .route("/codex-sdk/models", get(codex_sdk::models))
        .route("/codex-sdk/limits", get(codex_sdk::limits))
        .route("/codex-sdk/recorded-usage", get(codex_sdk::recorded_usage))
        .route("/codex-sdk/reset-credit", post(codex_sdk::reset_credit))
        .route("/codex-sdk/tool-output", get(codex_sdk::tool_output))
        .route("/codex-sdk/turns", post(codex_sdk_actions::turns))
        .route("/codex-sdk/fork", post(codex_sdk_actions::fork))
        .route("/codex-sdk/rename", post(codex_sdk_actions::rename))
        .route("/codex-sdk/goal/get", post(codex_sdk_actions::get_goal))
        .route("/codex-sdk/goal/set", post(codex_sdk_actions::set_goal))
        .route("/codex-sdk/goal/clear", post(codex_sdk_actions::clear_goal))
        .route("/codex-sdk/revert", post(codex_sdk_actions::revert))
        .route("/codex-sdk/compact", post(codex_sdk_actions::compact))
        .route("/codex-sdk/review", post(codex_sdk_actions::review))
        .route(
            "/codex-sdk/controls/settings",
            post(codex_sdk_controls::settings),
        )
        .route("/codex-sdk/controls/shell", post(codex_sdk_controls::shell))
        .route("/live", get(runtime::live))
        .route("/session/runtime", get(runtime::session_runtime))
        .route("/shell-env", get(shell_env::status))
        .route("/shell-env/restart", post(shell_env::restart))
        // Reads its own bounded body; 501 with the same code as before when unconfigured.
        .route(
            "/audit/browser",
            post(audit::browser).layer(axum::extract::DefaultBodyLimit::max(request_body_limit(
                "/api/audit/browser",
            ))),
        )
        // Recycle bin: every handler answers 501 unless SESSIONDOCK_TRASH_DIR is set.
        .route("/session/{uid}", delete(trash::delete_session))
        .route(
            "/sessions/delete",
            post(trash::delete_batch).layer(axum::extract::DefaultBodyLimit::max(
                request_body_limit("/api/sessions/delete"),
            )),
        )
        .route("/trash", get(trash::list))
        .route(
            "/trash/restore",
            post(trash::restore).layer(axum::extract::DefaultBodyLimit::max(request_body_limit(
                "/api/trash/restore",
            ))),
        )
        .route(
            "/trash/purge",
            post(trash::purge).layer(axum::extract::DefaultBodyLimit::max(request_body_limit(
                "/api/trash/purge",
            ))),
        )
        // 501 `bug_report_disabled` until the bundle directory,
        // repository, audit, terminal, lifecycle and worker profiles exist.
        .route(
            "/bug-report",
            post(bug_report::report).layer(axum::extract::DefaultBodyLimit::max(
                request_body_limit("/api/bug-report"),
            )),
        )
        // The problem machine's side of a report whose worker starts elsewhere.
        .route(
            "/bug-report/capture",
            post(bug_report::capture).layer(axum::extract::DefaultBodyLimit::max(
                request_body_limit("/api/bug-report/capture"),
            )),
        )
        .route(
            "/voice/transcribe",
            post(voice::transcribe).layer(axum::extract::DefaultBodyLimit::max(
                request_body_limit("/api/voice/transcribe"),
            )),
        )
        .route("/voice/models", get(voice::models))
        .route("/voice/realtime", get(voice::realtime))
        .route("/ime/status", get(ime::proxy_http))
        .route("/ime/scheme", get(ime::proxy_http))
        .route(
            "/ime/compose",
            post(ime::proxy_http).layer(axum::extract::DefaultBodyLimit::max(
                request_body_limit("/api/ime/compose"),
            )),
        )
        .route(
            "/ime/commit",
            post(ime::proxy_http).layer(axum::extract::DefaultBodyLimit::max(
                request_body_limit("/api/ime/commit"),
            )),
        )
        .route(
            "/ime/user-words",
            get(ime::proxy_http)
                .delete(ime::proxy_http)
                .layer(axum::extract::DefaultBodyLimit::max(request_body_limit(
                    "/api/ime/user-words",
                ))),
        )
        .route(
            "/ime/context",
            get(ime::proxy_http)
                .put(ime::proxy_http)
                .layer(axum::extract::DefaultBodyLimit::max(request_body_limit(
                    "/api/ime/context",
                ))),
        )
        .route("/ime/context/{scope}", delete(ime::proxy_http))
        .route("/ime/ws", get(ime::ws));
    router
        .fallback(not_found)
        .layer(axum::middleware::from_fn_with_state(
            std::sync::Arc::new(crate::list_sync::Store::default()),
            crate::list_sync::middleware,
        ))
}

/// The node listener's tree: `/api` only, so the hub can proxy every session,
/// message, media, file, terminal, SSE and WS route; the static page is 404.
pub fn node_router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/session/transfer/freeze",
            post(transfer::fence::freeze),
        )
        .route(
            "/api/session/transfer/scp/prepare",
            post(transfer::scp::prepare),
        )
        .route(
            "/api/session/transfer/scp/receive",
            post(transfer::scp::receive),
        )
        .route(
            "/api/session/transfer/scp/settle",
            post(transfer::scp::settle),
        )
        .route(
            "/api/session/transfer/scp/release",
            post(transfer::scp::release),
        )
        .route(
            "/api/session/transfer/export",
            post(transfer::export_bundle),
        )
        .route(
            "/api/session/transfer/receive",
            post(transfer::receive_bundle).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route(
            "/api/session/transfer/release",
            post(transfer::release_export),
        )
        .route(
            "/api/session/transfer/reserve",
            post(transfer::reserve_export),
        )
        .route("/api/session/transfer/abort", post(transfer::abort_move))
        .route("/api/session/transfer/interrupt", post(transfer::interrupt))
        .route(
            "/api/session/transfer/switch",
            post(transfer::switch_source),
        )
        .route(
            "/api/session/transfer/activate",
            post(transfer::activate_target),
        )
        .route(
            "/api/session/transfer/retire",
            post(transfer::retire_source),
        )
        .route("/api/session/transfer/work", post(transfer::transfer_work))
        .route(
            "/api/session/transfer/status",
            post(transfer::transfer_status),
        )
        .route(
            "/api/session/transfer/manifest",
            post(transfer::bundle_manifest),
        )
        .route(
            "/api/session/transfer/check",
            post(transfer::check_bundle).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .nest("/api", router())
        .fallback(node_not_found)
}

/// Node mode: `protocol: 1` and the persistent `node_id` once the
/// authenticated listener is configured. Standalone identity still reports
/// protocol 0, so a local collector does not enable Hub registration.
async fn meta(State(state): State<AppState>) -> Json<Value> {
    let (protocol, node_id) = match &state.node {
        Some(node) => (crate::hub::PROTOCOL, json!(node.node_id)),
        None => (0, json!(state.local_node_id.as_deref())),
    };
    // No `migration` disclaimer — this is the replacement
    // service, and `capabilities.stage` says so.
    Json(json!({
        "build": state.assets.build, "hostname": &*state.hostname, "mode": "local",
        "protocol": protocol, "node_id": node_id, "capabilities": &*state.capabilities,
    }))
}

async fn nodes(State(state): State<AppState>) -> Json<Value> {
    match &state.node {
        Some(node) => Json(json!({"mode": "local", "nodes": [{"id": node.node_id,
            "name": &*state.hostname, "online": true}]})),
        None => Json(
            json!({"mode": "local", "nodes": [{"id": "rs-local", "name": &*state.hostname,
            "online": true}], "federation": false}),
        ),
    }
}

async fn node_not_found() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "not_found",
        "node listener serves /api only",
    )
}

async fn not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "not_found", "API route not found")
}
