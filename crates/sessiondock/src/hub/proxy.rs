//! The hub's pass-through to one node (`hub.py` `HubHandler.resolve`
//! 760–809, `_remember_page_node`/`browser_audit` 917–949 and `proxy`
//! 951–1076). `resolve` finds the single machine a browser request addresses
//! (path, query and body references are unscoped on the way in), `proxy`
//! forwards it with the node headers and rewrites what comes back: JSON
//! through the wire namespace, `text/event-stream` line by line, a WebSocket
//! upgrade as a raw bidirectional copy after the 101, everything else (media,
//! files) streamed with its framing headers preserved. Attachment uploads are
//! streamed upstream in chunks up to `ATTACHMENT_MAX_BYTES`.
//!
//! Nothing here binds a listener: `api::hub` decides what is aggregated, what
//! is answered locally and what reaches `resolve`/`proxy`.

use std::{
    borrow::Cow,
    fmt,
    net::IpAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use indexmap::IndexMap;
use serde_json::{Map, Value, value::RawValue};
use tokio_util::sync::CancellationToken;

use super::{
    client::{
        Client, ClientError, JSON_LIMIT, PROXY_TIMEOUT, Request, TRANSFER_TREE_IDLE_TIMEOUT,
        Target, WATCH_TIMEOUT,
    },
    identity::is_node_id,
    namespace::{self, public_payload, qualify, split, truthy},
    registry::{Node, encode_query},
};

/// `server.py ATTACHMENT_MAX_BYTES`: the largest upload the hub forwards.
pub const ATTACHMENT_MAX_BYTES: u64 = 512 * 1024 * 1024;
/// `bug_report.BUG_REPORT_UPLOAD_UID`: an upload with no session yet names
/// its machine with `?node=` instead of a scoped uid.
pub const BUG_REPORT_UPLOAD_UID: &str = "bug-report";
/// Raw-body uploads the hub streams instead of parsing as JSON.
pub const ATTACHMENT_PATHS: [&str; 2] = [
    "/api/session/attachment",
    "/api/session/conversation/attachment",
];
/// Writes that must carry the page's build (`_build`) or answer 409.
pub const BUILD_CHECKED_PATHS: [&str; 5] = [
    "/api/session/conversation/send",
    "/api/session/conversation/check",
    "/api/session/conversation/restart",
    "/api/term/send",
    "/api/term/create",
];
/// Browser headers passed through to the node; `X-Real-IP` is added.
/// `User-Agent` only feeds the terminal ownership device label.
pub const FORWARDED_HEADERS: [&str; 6] = [
    "Content-Type",
    "X-SessionDock-Page",
    "X-SessionDock-Trace",
    "X-SessionDock-Build",
    "Range",
    "User-Agent",
];
/// Node headers a streamed (non-JSON, non-SSE) answer keeps.
pub const STREAMED_HEADERS: [&str; 7] = [
    "Content-Length",
    "Content-Disposition",
    "X-Content-Type-Options",
    "Cache-Control",
    "Content-Security-Policy",
    "Content-Range",
    "Accept-Ranges",
];
/// `_PAGE_NODES_MAX`: page ids remembered for audit routing.
pub const PAGE_NODES_MAX: usize = 512;
/// An SSE line longer than this is not a native event stream.
const SSE_LINE_LIMIT: usize = JSON_LIMIT;
/// SSE reads wait this long (`conn.sock.settimeout(45)`), whatever the path.
const SSE_IDLE: Duration = Duration::from_secs(45);
const UPLOAD_CHUNK: usize = 64 * 1024;
/// Read-only POST endpoints where retrying once after a stale idle keep-alive
/// socket closes before any response byte arrives is side-effect free.
fn is_idempotent_proxy_post(path: &str) -> bool {
    matches!(
        path,
        "/api/sessions/unread"
            | "/api/session/resolve-files"
            | "/api/native-sdk/background_tasks"
            | "/api/session/conversation/check"
            | "/api/term/check-dirs"
            | "/api/session/clone/plan"
            | "/api/session/tree/plan"
            | "/api/codex-sdk/turns"
            | "/api/codex-sdk/goal/get"
    )
}

/// Non-JSON raw file/media paths that should only request upstream gzip when
/// the browser itself advertised gzip support.
fn is_raw_non_json_path(path: &str) -> bool {
    path.starts_with("/api/media/")
        || matches!(
            path,
            "/api/session/file"
                | "/api/session/export"
                | "/api/media"
                | "/api/session/attachment"
                | "/api/session/conversation/attachment"
                | "/api/session/transfer/archive"
        )
}

/// Offload JSON/SSE `Value` decoding + namespace rewriting onto `client.work`
/// at or above this threshold (scheduling boundary only; body limits stay 64 MiB).
const WORK_OFFLOAD_BYTES: usize = 16 * 1024;
/// Count of top-level `namespace::OPAQUE_KEYS` preserved verbatim as `&RawValue`.
const OPAQUE_KEY_COUNT: usize = 8;

fn opaque_key_slot(key: &str) -> Option<usize> {
    match key {
        "data" => Some(0),
        "content" => Some(1),
        "input" => Some(2),
        "arguments" => Some(3),
        "raw" => Some(4),
        "resolved" => Some(5),
        "legacy" => Some(6),
        "legacy_delivery" => Some(7),
        _ => None,
    }
}

fn is_sse_rewrite_key(key: &str) -> bool {
    matches!(
        key,
        "uid"
            | "from_uid"
            | "to_uid"
            | "continued_in"
            | "current_uid"
            | "target_uid"
            | "parent_uid"
            | "required_uids"
            | "src"
            | "epoch"
            | "child_counts"
            | "nest_parent"
            | "sessions"
            | "results"
            | "session"
            | "meta"
    )
}

pub const ONE_MACHINE: &str = "操作必须明确指定同一台机器";
pub const FOREIGN_ATTACHMENT: &str = "附件来自另一台机器";
pub const UPSTREAM_FAILED: &str = "机器连接中断；写操作可能已执行，请核对目标机器状态";
pub const NODE_RESPONSE_TOO_LARGE: &str = "节点响应过大";

/// JSON APIs never return HTML; a node's reverse-proxy error page is 502.
fn reject_html_upstream(content_type: &str) -> Result<(), ProxyError> {
    if content_type.contains("text/html") {
        Err(ProxyError::Upstream)
    } else {
        Ok(())
    }
}

/// Query in `parse_qs` shape: values grouped per key in first-appearance
/// order, blank values kept.
pub type Query = IndexMap<String, Vec<String>>;

/// `parse_qs(raw, keep_blank_values=True)`.
pub fn parse_qs(raw: &str) -> Query {
    let mut query = Query::new();
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        query
            .entry(unquote_plus(name))
            .or_default()
            .push(unquote_plus(value));
    }
    query
}

/// The wire pairs of a `Query` (`doseq=True` order).
pub fn query_pairs(query: &Query) -> Vec<(String, String)> {
    query
        .iter()
        .flat_map(|(key, values)| values.iter().map(move |value| (key.clone(), value.clone())))
        .collect()
}

/// `urlencode(query, doseq=True)`.
pub fn encode_qs(query: &Query) -> String {
    encode_query(&query_pairs(query))
}

fn first<'a>(query: &'a Query, key: &str) -> Option<&'a str> {
    query
        .get(key)
        .and_then(|values| values.first())
        .map(String::as_str)
}

/// `urllib.parse.unquote`: percent-decoding, invalid UTF-8 replaced.
pub use crate::json_compat::unquote;

/// `parse_qs` value decoding: `+` is a space, then percent-decoding.
fn unquote_plus(value: &str) -> String {
    unquote(&value.replace('+', " "))
}

/// `urllib.parse.quote(value, safe)`: unreserved bytes and `safe` kept.
pub fn quote(value: &str, safe: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(byte, b'_' | b'.' | b'-' | b'~')
            || safe.as_bytes().contains(&byte);
        if keep {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Why a request could not be forwarded. `Invalid` is
/// `ValueError`/`TypeError`/`KeyError` (400 with the text); `Upstream` is an
/// `OSError`/`HTTPException` before the answer started (502).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProxyError {
    Invalid(String),
    Upstream,
}

impl ProxyError {
    fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }
}

impl fmt::Display for ProxyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => f.write_str(message),
            Self::Upstream => f.write_str(UPSTREAM_FAILED),
        }
    }
}

impl std::error::Error for ProxyError {}

impl From<namespace::NamespaceError> for ProxyError {
    fn from(error: namespace::NamespaceError) -> Self {
        Self::Invalid(error.message().to_string())
    }
}

/// Transport failures are 502; a node body that is
/// too large is the `ValueError("节点响应过大")` → 400.
impl From<ClientError> for ProxyError {
    fn from(error: ClientError) -> Self {
        match error {
            ClientError::Invalid(NODE_RESPONSE_TOO_LARGE) => {
                Self::Invalid(NODE_RESPONSE_TOO_LARGE.to_string())
            }
            _ => Self::Upstream,
        }
    }
}

/// What `resolve` produced: the machine plus the request as the node sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    pub nid: String,
    pub path: String,
    pub query: Query,
    pub body: Option<Map<String, Value>>,
}

/// The explicit-node route: `/api/nodes/<32 hex>(/api/...)`.
pub fn explicit_node(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("/api/nodes/")?;
    let (nid, tail) = (rest.get(..32)?, rest.get(32..)?);
    if !is_node_id(nid) || !tail.starts_with("/api/") {
        return None;
    }
    Some((nid, tail))
}

/// `/api/nodes/<32 hex>/display`.
pub fn display_route(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/api/nodes/")?;
    let nid = rest.strip_suffix("/display")?;
    is_node_id(nid).then_some(nid)
}

/// `HubHandler.resolve`: exactly one machine from the explicit route, the
/// path (`/api/messages/<global>`, `DELETE /api/session/<global>`), the
/// query (`uid`, `name` on terminal routes, `node`) and the body (`uid`,
/// `name`, `parent_uid`, `_node`, `terminal_name`, `id`, `media[].src`); every scoped
/// reference is replaced by its local form. Several machines, or none, is
/// `操作必须明确指定同一台机器`.
pub fn resolve(
    explicit: Option<&str>,
    method: &str,
    path: &str,
    mut query: Query,
    body: Option<Map<String, Value>>,
) -> Result<Resolved, ProxyError> {
    let mut candidates: IndexMap<String, ()> = IndexMap::new();
    if let Some(nid) = explicit {
        candidates.insert(nid.to_string(), ());
    }
    let mut path = path.to_string();
    let mut body = body;
    let mut decode = |value: &str, uid: bool| -> Result<String, ProxyError> {
        let (nid, local) = split(value, uid)?;
        candidates.insert(nid, ());
        Ok(local)
    };
    // Explicit routes carry local references; aggregate routes carry scoped ones.
    if explicit.is_none() {
        for prefix in ["/api/messages/", "/api/session/"] {
            if let Some(rest) = path.strip_prefix(prefix)
                && (prefix == "/api/messages/" || method == "DELETE")
            {
                // The Rust node has `/page` and `/media-page` under a
                // message uid; a uid never contains `/`.
                let (head, tail) = match rest.split_once('/') {
                    Some((head, tail)) => (head.to_string(), format!("/{tail}")),
                    None => (rest.to_string(), String::new()),
                };
                let local = decode(&unquote(&head), true)?;
                path = format!("{prefix}{}{tail}", quote(&local, ":"));
            }
        }
        // Window/SSE answers scope partial.resume.uid like every other UID.
        // Restore that reference too when the browser returns the descriptor;
        // otherwise a lost/expired grant compares a global UID to the local path.
        // Leave malformed descriptors to the node's fallback validation.
        if path.starts_with("/api/messages/")
            && path.ends_with("/page")
            && let Some(value) = query
                .get_mut("resume")
                .and_then(|values| values.first_mut())
            && let Ok(Value::Object(mut resume)) = serde_json::from_str(value)
            && let Some(Value::String(uid)) = resume.get("uid")
        {
            let local = decode(uid, true)?;
            resume.insert("uid".to_string(), Value::String(local));
            *value = Value::Object(resume).to_string();
        }
        for key in ["uid", "name"] {
            // Bug-report uploads have no session yet; the browser names the
            // machine with ?node= instead of a scoped uid.
            if key == "uid"
                && path == "/api/session/attachment"
                && query.get("uid").map(Vec::as_slice) == Some(&[BUG_REPORT_UPLOAD_UID.to_string()])
            {
                continue;
            }
            let present = query.get(key).is_some_and(|values| !values.is_empty());
            if present && (key == "uid" || path.starts_with("/api/term/")) {
                let value = query[key][0].clone();
                let local = decode(&value, key == "uid")?;
                query[key] = vec![local];
            }
        }
        if let Some(map) = body.as_mut().filter(|map| !map.is_empty()) {
            if path == "/api/session/clone/plan"
                && let Some(Value::Array(uids)) = map.get_mut("selected_uids")
            {
                for uid in uids {
                    *uid = Value::String(decode(&reference_text(uid), true)?);
                }
            }
            for key in ["uid", "name", "draft_uid", "parent_uid", "resume_uid"] {
                let scoped = map
                    .get(key)
                    .filter(|value| truthy(value))
                    .map(reference_text);
                if let Some(value) = scoped
                    && (key == "uid"
                        || key == "draft_uid"
                        || key == "parent_uid"
                        || key == "resume_uid"
                        || path.starts_with("/api/term/")
                        || matches!(
                            path.as_str(),
                            "/api/session/conversation/send" | "/api/session/conversation/check"
                        ))
                {
                    let local = decode(
                        &value,
                        key == "uid"
                            || key == "draft_uid"
                            || key == "parent_uid"
                            || key == "resume_uid",
                    )?;
                    map.insert(key.to_string(), Value::String(local));
                }
            }
            if matches!(
                path.as_str(),
                "/api/session/tree/delete" | "/api/trash/purge"
            ) && let Some(Value::Array(uids)) = map.get_mut("uids")
            {
                for uid in uids {
                    *uid = Value::String(decode(&reference_text(uid), true)?);
                }
            }
            if matches!(path.as_str(), "/api/bug-report" | "/api/bug-report/capture")
                && let Some(value) = map
                    .get("terminal_name")
                    .filter(|value| truthy(value))
                    .map(reference_text)
            {
                let local = decode(&value, false)?;
                map.insert("terminal_name".to_string(), Value::String(local));
            }
            if path.starts_with("/api/trash/") {
                if let Some(value) = map
                    .get("id")
                    .filter(|value| truthy(value))
                    .map(reference_text)
                {
                    let local = decode(&value, false)?;
                    map.insert("id".to_string(), Value::String(local));
                }
                if path == "/api/trash/purge"
                    && let Some(Value::Array(ids)) = map.get_mut("ids")
                {
                    for id in ids {
                        *id = Value::String(decode(&reference_text(id), false)?);
                    }
                }
            }
        }
    }
    // `(body or {}).pop("_node", None) or query.pop("node", [None])[0]`:
    // the query key is only consumed when the body names no machine.
    let from_body = body
        .as_mut()
        .filter(|map| !map.is_empty())
        .and_then(|map| map.shift_remove("_node"))
        .filter(truthy)
        .map(|value| reference_text(&value));
    let nid = match from_body {
        Some(nid) => Some(nid),
        None => query
            .shift_remove("node")
            .and_then(|values| values.into_iter().next())
            .filter(|value| !value.is_empty()),
    };
    if let Some(nid) = nid {
        candidates.insert(nid, ());
    }
    if candidates.len() != 1 {
        return Err(ProxyError::invalid(ONE_MACHINE));
    }
    let nid = candidates.keys().next().cloned().expect("one candidate");
    if let Some(map) = body.as_mut().filter(|map| !map.is_empty())
        && let Some(Value::Array(items)) = map.get("media").cloned()
    {
        let mut clean = Vec::with_capacity(items.len());
        for item in items {
            let Value::Object(mut item) = item else {
                return Err(ProxyError::invalid("附件必须是对象"));
            };
            let src = match item.get("src") {
                None => String::new(),
                Some(Value::String(src)) => src.clone(),
                Some(_) => return Err(ProxyError::invalid("附件 src 必须是字符串")),
            };
            if let Some((owner, local)) = scoped_media(&src) {
                if owner != nid {
                    return Err(ProxyError::invalid(FOREIGN_ATTACHMENT));
                }
                item.insert("src".to_string(), Value::String(local.to_string()));
            }
            clean.push(Value::Object(item));
        }
        map.insert("media".to_string(), Value::Array(clean));
    }
    query.shift_remove("nodes");
    Ok(Resolved {
        nid,
        path,
        query,
        body,
    })
}

/// `/api/nodes/<nid>/api/media/<token>` → `(nid, /api/media/<token>)`.
fn scoped_media(src: &str) -> Option<(&str, &str)> {
    let rest = src.strip_prefix("/api/nodes/")?;
    let (nid, local) = (rest.get(..32)?, rest.get(32..)?);
    let token = local.strip_prefix("/api/media/")?;
    (is_node_id(nid) && is_node_id(token)).then_some((nid, local))
}

/// `str(value)` for a reference field; real clients only send strings.
fn reference_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// `_file_navigation`: a browser navigating to `/api/session/file` is sent
/// to the reader page instead of raw bytes. Returns the `Location`.
pub fn file_navigation(
    accept: &str,
    query: &Query,
    node: Option<&str>,
) -> Result<Option<String>, ProxyError> {
    if !accept.contains("text/html")
        || first(query, "raw") == Some("1")
        || first(query, "download") == Some("1")
        || first(query, "mode").is_some_and(|mode| !mode.is_empty())
    {
        return Ok(None);
    }
    let mut query = query.clone();
    if let Some(node) = node
        && let Some(uid) = first(&query, "uid").map(str::to_string)
        && !uid.is_empty()
    {
        query.insert("uid".to_string(), vec![qualify(node, &uid, true)?]);
    }
    let up = "../".repeat(if node.is_some() { 5 } else { 2 });
    Ok(Some(format!("{up}file.html?{}", encode_qs(&query))))
}

/// The 303 for `file_navigation`.
pub fn file_redirect(location: &str) -> Response {
    let mut response = (StatusCode::SEE_OTHER, Body::empty()).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    headers.insert(
        header::LOCATION,
        HeaderValue::from_str(location).unwrap_or(HeaderValue::from_static("file.html")),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::VARY, HeaderValue::from_static("Accept"));
    response
}

/// page_id → 最近一次成功从 uid 解析出的节点；满了淘汰最老的条目。
#[derive(Default)]
pub struct PageNodes {
    inner: Mutex<IndexMap<String, String>>,
}

impl PageNodes {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn remember(&self, page_id: &str, nid: &str) {
        if page_id.is_empty() {
            return;
        }
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.shift_remove(page_id);
        inner.insert(page_id.to_string(), nid.to_string());
        while inner.len() > PAGE_NODES_MAX {
            inner.shift_remove_index(0);
        }
    }

    pub fn get(&self, page_id: &str) -> Option<String> {
        if page_id.is_empty() {
            return None;
        }
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(page_id)
            .cloned()
    }
}

/// One node's share of a browser audit batch.
#[derive(Clone, Debug, PartialEq)]
pub struct AuditGroup {
    pub nid: String,
    pub body: Value,
}

/// `browser_audit` grouping: every event goes to the machine of its scoped
/// uid (the batch uid when the event has none); an event with a pending or
/// unscoped uid follows the page's last resolved machine, with an empty uid.
pub fn group_browser_audit(body: &Map<String, Value>, page_nodes: &PageNodes) -> Vec<AuditGroup> {
    let page_id = body
        .get("page_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let batch_uid = body.get("uid").and_then(Value::as_str).unwrap_or_default();
    let mut groups: IndexMap<String, Vec<Value>> = IndexMap::new();
    for event in body
        .get("events")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Value::Object(event) = event else {
            continue;
        };
        let scoped = event
            .get("uid")
            .and_then(Value::as_str)
            .filter(|uid| !uid.is_empty())
            .unwrap_or(batch_uid);
        let (nid, uid) = match split(scoped, true) {
            Ok((nid, uid)) => {
                page_nodes.remember(page_id, &nid);
                (nid, uid)
            }
            Err(_) => match page_nodes.get(page_id) {
                Some(nid) => (nid, String::new()),
                None => continue,
            },
        };
        let mut event = event.clone();
        event.insert("uid".to_string(), Value::String(uid));
        groups.entry(nid).or_default().push(Value::Object(event));
    }
    groups
        .into_iter()
        .map(|(nid, events)| {
            let mut forwarded = body.clone();
            forwarded.insert("uid".to_string(), events[0]["uid"].clone());
            forwarded.insert("events".to_string(), Value::Array(events));
            AuditGroup {
                nid,
                body: Value::Object(forwarded),
            }
        })
        .collect()
}

/// `_display_ip`: `X-Real-IP`, else the first `X-Forwarded-For` hop, when it
/// parses as an address; else the TCP peer. Ownership labels only.
pub fn display_ip(headers: &HeaderMap, peer: Option<IpAddr>) -> String {
    let forwarded = headers
        .get("x-real-ip")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            headers
                .get("x-forwarded-for")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.split(',').next())
                .map(str::trim)
                .filter(|value| !value.is_empty())
        });
    if let Some(candidate) = forwarded
        && let Ok(address) = candidate.parse::<IpAddr>()
    {
        return address.to_string();
    }
    match peer {
        Some(IpAddr::V6(v6)) if v6.to_ipv4_mapped().is_some() => {
            v6.to_ipv4_mapped().expect("checked").to_string()
        }
        Some(address) => address.to_string(),
        None => "127.0.0.1".to_string(),
    }
}

/// The request headers a proxied call carries besides the node headers.
pub fn upstream_headers(
    browser: &HeaderMap,
    display_ip: &str,
    websocket: bool,
) -> Vec<(String, String)> {
    let present = |name: &str| {
        browser
            .get(name)
            .and_then(|value| value.to_str().ok())
            .filter(|value| !value.is_empty())
            .map(|value| (name.to_string(), value.to_string()))
    };
    let mut headers: Vec<(String, String)> = FORWARDED_HEADERS
        .iter()
        .filter_map(|name| present(name))
        .collect();
    headers.push(("X-Real-IP".to_string(), display_ip.to_string()));
    if websocket {
        headers.extend(
            [
                "Upgrade",
                "Connection",
                "Sec-WebSocket-Key",
                "Sec-WebSocket-Version",
            ]
            .iter()
            .filter_map(|name| present(name)),
        );
    }
    headers
}

fn has_path_decoration(path: &str) -> bool {
    matches!(
        path,
        "/api/sessions"
            | "/api/search"
            | "/api/live"
            | "/api/term/list"
            | "/api/codex-sdk/create"
            | "/api/codex-sdk/fork"
            | "/api/native-sdk/create"
            | "/api/native-sdk/fork"
            | "/api/native-sdk/compact"
            | "/api/native-sdk/rewind"
            | "/api/term/create"
            | "/api/term/takeover"
            | "/api/session/conversation/restart"
            | "/api/bug-report"
            | "/api/trash"
            | "/api/watch"
    ) || path.starts_with("/api/session/conversation")
        || path.starts_with("/api/messages/")
}

struct KeyCow<'a>(Cow<'a, str>);

impl<'de> serde::Deserialize<'de> for KeyCow<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyVisitor;
        impl<'de> serde::de::Visitor<'de> for KeyVisitor {
            type Value = KeyCow<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object key")
            }
            fn visit_borrowed_str<E: serde::de::Error>(
                self,
                v: &'de str,
            ) -> Result<Self::Value, E> {
                Ok(KeyCow(Cow::Borrowed(v)))
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(KeyCow(Cow::Owned(v.to_owned())))
            }
            fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(KeyCow(Cow::Owned(v)))
            }
        }
        deserializer.deserialize_str(KeyVisitor)
    }
}

struct SinglePassSse<'a> {
    passthrough: bool,
    entries: Vec<(KeyCow<'a>, &'a RawValue)>,
}

struct SinglePassSseSeed {
    check_passthrough: bool,
}

impl<'de> serde::de::DeserializeSeed<'de> for SinglePassSseSeed {
    type Value = SinglePassSse<'de>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct MapVisitor {
            check_passthrough: bool,
        }
        impl<'de> serde::de::Visitor<'de> for MapVisitor {
            type Value = SinglePassSse<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut access: A,
            ) -> Result<Self::Value, A::Error> {
                let mut passthrough = self.check_passthrough;
                let mut entries = match access.size_hint() {
                    Some(capacity) => Vec::with_capacity(capacity),
                    None => Vec::new(),
                };
                while let Some(key) = access.next_key::<KeyCow<'de>>()? {
                    let raw_val = access.next_value::<&'de RawValue>()?;
                    if passthrough {
                        let k = key.0.as_ref();
                        if opaque_key_slot(k).is_none() {
                            if is_sse_rewrite_key(k) {
                                passthrough = false;
                            } else {
                                let bytes = raw_val.get().trim_ascii_start().as_bytes();
                                if matches!(bytes.first(), Some(b'{' | b'[')) {
                                    passthrough = false;
                                }
                            }
                        }
                    }
                    entries.push((key, raw_val));
                }
                Ok(SinglePassSse {
                    passthrough,
                    entries,
                })
            }
        }
        deserializer.deserialize_map(MapVisitor {
            check_passthrough: self.check_passthrough,
        })
    }
}

fn sse_data_offset(line: &[u8]) -> Option<usize> {
    if !line.starts_with(b"data:") {
        return None;
    }
    Some(if line.get(5) == Some(&b' ') { 6 } else { 5 })
}

fn format_passthrough_sse(mut line: Vec<u8>, offset: usize, trimmed_len: usize) -> Vec<u8> {
    if offset == 6 && line.ends_with(b"\n") && trimmed_len + 7 == line.len() {
        return line;
    }
    if offset == 6 && line.ends_with(b"\r\n") && trimmed_len + 8 == line.len() {
        line.pop();
        if let Some(last) = line.last_mut() {
            *last = b'\n';
        }
        return line;
    }
    let trimmed = line[offset..].trim_ascii();
    let mut out = Vec::with_capacity(trimmed_len + 7);
    out.extend_from_slice(b"data: ");
    out.extend_from_slice(trimmed);
    out.push(b'\n');
    out
}

/// Process one SSE `data:` line in a single JSON pass: passthrough lines avoid
/// allocating a `Value` tree or re-serializing, and rewritten lines reuse the
/// already-split top-level entries while keeping opaque keys as `&RawValue`.
fn process_sse_data_line(
    line: Vec<u8>,
    offset: usize,
    node: &Node,
    path: &str,
    registry: &super::Registry,
) -> Result<Vec<u8>, ProxyError> {
    let payload = &line[offset..];
    let trimmed = payload.trim_ascii();
    if trimmed == b"{}" {
        if line == b"data: {}\n" {
            return Ok(line);
        }
        return Ok(b"data: {}\n".to_vec());
    }
    if trimmed.starts_with(b"{") {
        let mut deserializer = serde_json::Deserializer::from_slice(payload);
        let parsed = serde::de::DeserializeSeed::deserialize(
            SinglePassSseSeed {
                check_passthrough: !has_path_decoration(path),
            },
            &mut deserializer,
        )
        .map_err(|error| ProxyError::invalid(error.to_string()))?;
        deserializer
            .end()
            .map_err(|error| ProxyError::invalid(error.to_string()))?;
        if parsed.passthrough && memchr::memchr2(b'\r', b'\n', trimmed).is_none() {
            let trimmed_len = trimmed.len();
            drop(parsed);
            return Ok(format_passthrough_sse(line, offset, trimmed_len));
        }
        let mut map = Map::with_capacity(parsed.entries.len());
        let mut opaque = [None; OPAQUE_KEY_COUNT];
        for (key, raw_val) in parsed.entries {
            let k = key.0.as_ref();
            if let Some(slot) = opaque_key_slot(k) {
                if memchr::memchr2(b'\r', b'\n', raw_val.get().as_bytes()).is_some() {
                    let parsed_val: Value = serde_json::from_str(raw_val.get())
                        .map_err(|error| ProxyError::invalid(error.to_string()))?;
                    opaque[slot] = None;
                    map.insert(key.0.into_owned(), parsed_val);
                } else {
                    opaque[slot] = Some(raw_val);
                    map.insert(key.0.into_owned(), Value::Null);
                }
            } else {
                let parsed_val: Value = serde_json::from_str(raw_val.get())
                    .map_err(|error| ProxyError::invalid(error.to_string()))?;
                map.insert(key.0.into_owned(), parsed_val);
            }
        }
        let mut out = Vec::with_capacity(payload.len() + 64);
        out.extend_from_slice(b"data: ");
        let mut value = public_payload(Value::Object(map), node, path);
        registry.relocate_nesting(&mut value, &node.id);
        if let Value::Object(map) = &value {
            serde_json::to_writer(
                &mut out,
                &RewrittenTopObject {
                    map,
                    opaque: &opaque,
                },
            )
            .expect("JSON serializes");
        } else {
            serde_json::to_writer(&mut out, &value).expect("JSON serializes");
        }
        out.push(b'\n');
        return Ok(out);
    }
    rewrite_sse_payload(payload, node, path, registry)
}

struct PartialTopObject<'a> {
    map: Map<String, Value>,
    opaque: [Option<&'a RawValue>; OPAQUE_KEY_COUNT],
}

struct PartialTopSeed {
    single_line: bool,
}

impl<'de> serde::de::DeserializeSeed<'de> for PartialTopSeed {
    type Value = PartialTopObject<'de>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        struct MapVisitor {
            single_line: bool,
        }
        impl<'de> serde::de::Visitor<'de> for MapVisitor {
            type Value = PartialTopObject<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut access: A,
            ) -> Result<Self::Value, A::Error> {
                let mut map = match access.size_hint() {
                    Some(capacity) => Map::with_capacity(capacity),
                    None => Map::new(),
                };
                let mut opaque = [None; OPAQUE_KEY_COUNT];
                while let Some(key) = access.next_key::<KeyCow<'de>>()? {
                    let k = key.0.as_ref();
                    if let Some(slot) = opaque_key_slot(k) {
                        let raw_val = access.next_value::<&'de RawValue>()?;
                        if self.single_line
                            && memchr::memchr2(b'\r', b'\n', raw_val.get().as_bytes()).is_some()
                        {
                            let parsed: Value = serde_json::from_str(raw_val.get())
                                .map_err(serde::de::Error::custom)?;
                            opaque[slot] = None;
                            map.insert(key.0.into_owned(), parsed);
                        } else {
                            opaque[slot] = Some(raw_val);
                            map.insert(key.0.into_owned(), Value::Null);
                        }
                    } else {
                        let val = access.next_value::<Value>()?;
                        map.insert(key.0.into_owned(), val);
                    }
                }
                Ok(PartialTopObject { map, opaque })
            }
        }
        deserializer.deserialize_map(MapVisitor {
            single_line: self.single_line,
        })
    }
}

struct RewrittenTopObject<'a> {
    map: &'a Map<String, Value>,
    opaque: &'a [Option<&'a RawValue>; OPAQUE_KEY_COUNT],
}

impl serde::Serialize for RewrittenTopObject<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut out = serializer.serialize_map(Some(self.map.len()))?;
        for (key, value) in self.map {
            if let Some(raw_val) = opaque_key_slot(key.as_str()).and_then(|slot| self.opaque[slot])
            {
                out.serialize_entry(key, raw_val)?;
            } else {
                out.serialize_entry(key, value)?;
            }
        }
        out.end()
    }
}

fn rewrite_payload_into(
    out: &mut Vec<u8>,
    payload: &[u8],
    node: &Node,
    path: &str,
    registry: &super::Registry,
    single_line: bool,
) -> Result<(), ProxyError> {
    if payload.trim_ascii_start().first() == Some(&b'{') {
        let mut deserializer = serde_json::Deserializer::from_slice(payload);
        let partial = serde::de::DeserializeSeed::deserialize(
            PartialTopSeed { single_line },
            &mut deserializer,
        )
        .map_err(|error| ProxyError::invalid(error.to_string()))?;
        deserializer
            .end()
            .map_err(|error| ProxyError::invalid(error.to_string()))?;
        let mut value = public_payload(Value::Object(partial.map), node, path);
        registry.relocate_nesting(&mut value, &node.id);
        if let Value::Object(map) = &value {
            serde_json::to_writer(
                out,
                &RewrittenTopObject {
                    map,
                    opaque: &partial.opaque,
                },
            )
            .expect("JSON serializes");
        } else {
            serde_json::to_writer(out, &value).expect("JSON serializes");
        }
        return Ok(());
    }
    let value: Value =
        serde_json::from_slice(payload).map_err(|error| ProxyError::invalid(error.to_string()))?;
    let mut value = public_payload(value, node, path);
    registry.relocate_nesting(&mut value, &node.id);
    serde_json::to_writer(out, &value).expect("JSON serializes");
    Ok(())
}

fn rewrite_json_payload(
    payload: &[u8],
    node: &Node,
    path: &str,
    registry: &super::Registry,
) -> Result<Vec<u8>, ProxyError> {
    let mut out = Vec::with_capacity(payload.len() + 64);
    rewrite_payload_into(&mut out, payload, node, path, registry, false)?;
    Ok(out)
}

fn rewrite_sse_payload(
    payload: &[u8],
    node: &Node,
    path: &str,
    registry: &super::Registry,
) -> Result<Vec<u8>, ProxyError> {
    let mut out = Vec::with_capacity(payload.len() + 64);
    out.extend_from_slice(b"data: ");
    rewrite_payload_into(&mut out, payload, node, path, registry, true)?;
    out.push(b'\n');
    Ok(out)
}

fn json_bytes_response(status: StatusCode, bytes: Vec<u8>) -> Response {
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

/// A JSON answer with the decoded length the page's progress bar reads.
pub fn json_response(status: StatusCode, value: &Value) -> Response {
    json_bytes_response(status, serde_json::to_vec(value).expect("JSON serializes"))
}

/// A raw-body upload the hub streams to the node.
pub struct Upload {
    pub body: Body,
}

/// Everything `proxy` needs about the browser request.
pub struct Forward<'a> {
    pub nest_registry: std::sync::Arc<super::Registry>,
    pub method: &'a str,
    pub path: &'a str,
    pub query: &'a Query,
    pub body: Option<&'a Map<String, Value>>,
    pub upload: Option<Upload>,
    pub browser: &'a HeaderMap,
    pub display_ip: &'a str,
    /// The browser connection's pending upgrade (`hyper::upgrade::on`), for
    /// `/api/term/attach`; `None` outside a hyper connection.
    pub upgrade: Option<hyper::upgrade::OnUpgrade>,
    pub terminal_observer: Option<super::terminal_transport::Observer>,
}

/// `HubHandler.proxy`: forward one request to `target` and translate the
/// answer. Errors before the response starts are the caller's 400/502; once
/// bytes flow, a failure ends the stream.
pub async fn proxy(
    client: &Client,
    target: &Target,
    node: &Node,
    shutdown: CancellationToken,
    forward: Forward<'_>,
) -> Result<Response, ProxyError> {
    let websocket = matches!(
        forward.path,
        "/api/term/attach" | "/api/voice/realtime" | "/api/ime/ws"
    );
    let transfer_tree = forward.method == "POST" && forward.path == "/api/session/transfer/tree";
    // Delivery and interruption can wait for a 120 s Codex RPC. Keep the normal connection deadline.
    let codex_turn_action = forward.method == "POST"
        && matches!(
            forward.path,
            "/api/codex-sdk/turn" | "/api/codex-sdk/queue" | "/api/codex-sdk/interrupt"
        );
    let idle = if transfer_tree {
        TRANSFER_TREE_IDLE_TIMEOUT
    } else if forward.path.starts_with("/api/messages/")
        && first(forward.query, "window") == Some("1")
        && first(forward.query, "from_preview") == Some("1")
    {
        // Only the explicit transition from the bounded text preview pays
        // for full indexing. Keep ordinary reads on the normal deadline.
        Duration::from_secs(120)
    } else if forward.path == "/api/watch" {
        WATCH_TIMEOUT
    } else if matches!(
        forward.path,
        "/api/native-sdk/compact" | "/api/native-sdk/shell" | "/api/codex-sdk/controls/shell"
    ) {
        // OMP/Droid compact and native/Codex direct `!command` shell actions can
        // take up to 240s on the node.
        Duration::from_secs(250)
    } else if codex_turn_action || forward.path == "/api/codex-sdk/compact" {
        Duration::from_secs(135)
    } else if forward.path.starts_with("/api/session/clone")
        || matches!(
            forward.path,
            "/api/native-sdk/open"
                | "/api/native-sdk/create"
                | "/api/native-sdk/models"
                | "/api/native-sdk/fork"
                | "/api/native-sdk/revert"
                | "/api/native-sdk/rewind"
                | "/api/native-sdk/stop"
                | "/api/native-sdk/turn"
                | "/api/native-sdk/settings"
                | "/api/native-sdk/rename"
                | "/api/native-sdk/discard"
                | "/api/codex-sdk/open"
                | "/api/codex-sdk/create"
                | "/api/codex-sdk/models"
                | "/api/codex-sdk/fork"
                | "/api/codex-sdk/revert"
                | "/api/codex-sdk/review"
                | "/api/codex-sdk/stop"
                | "/api/term/models"
                | "/api/quotas/refresh"
                | "/api/usage/refresh"
                // Reports create and name a native SDK session before replying.
                | "/api/bug-report"
                | "/api/voice/models"
                | "/api/voice/transcribe"
        )
    {
        super::client::BULK_WRITE_TIMEOUT
    } else {
        PROXY_TIMEOUT
    };
    let mut headers = upstream_headers(forward.browser, forward.display_ip, websocket);
    let encoded = encode_qs(forward.query);
    let request_target = if encoded.is_empty() {
        forward.path.to_string()
    } else {
        format!("{}?{encoded}", forward.path)
    };
    let browser_accepts_gzip = crate::assets::accepts_gzip(forward.browser);
    let response = match forward.upload {
        Some(upload) => {
            let size = forward
                .browser
                .get(header::CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<u64>().ok());
            let size = match size {
                Some(size)
                    if !forward.browser.contains_key(header::TRANSFER_ENCODING)
                        && size <= ATTACHMENT_MAX_BYTES =>
                {
                    size
                }
                _ => return Err(ProxyError::invalid("invalid attachment size")),
            };
            headers.push(("Content-Length".to_string(), size.to_string()));
            let borrowed: Vec<(&str, &str)> = headers
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str()))
                .collect();
            let request = Request {
                method: forward.method,
                target: &request_target,
                headers: &borrowed,
                body: None,
                connect: idle,
                idle,
            };
            let mut pending = client.connect(target, &request).await?;
            let mut remaining = size;
            let mut stream = upload.body.into_data_stream();
            while remaining > 0 {
                let chunk = match stream.next().await {
                    Some(Ok(chunk)) => chunk,
                    // Interrupted upload → 502.
                    Some(Err(_)) | None => return Err(ProxyError::Upstream),
                };
                if chunk.is_empty() {
                    continue;
                }
                let take = (chunk.len() as u64).min(remaining) as usize;
                for piece in chunk[..take].chunks(UPLOAD_CHUNK) {
                    pending.send(piece).await?;
                }
                remaining -= take as u64;
            }
            pending.response().await?
        }
        None => {
            let payload = forward
                .body
                .map(|body| serde_json::to_vec(body).expect("JSON serializes"));
            let borrowed: Vec<(&str, &str)> = headers
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str()))
                .collect();
            let is_sse_path = matches!(
                forward.path,
                "/api/watch" | "/api/events" | "/api/native-sdk/events" | "/api/codex-sdk/events"
            );
            let use_pooled = !websocket && !is_sse_path;
            let idempotent = forward.method.eq_ignore_ascii_case("GET")
                || forward.method.eq_ignore_ascii_case("HEAD")
                || (forward.method.eq_ignore_ascii_case("POST")
                    && is_idempotent_proxy_post(forward.path));
            let accept_gzip = use_pooled
                && !forward.method.eq_ignore_ascii_case("HEAD")
                && !forward.browser.contains_key(header::RANGE)
                && (browser_accepts_gzip || !is_raw_non_json_path(forward.path));
            let req = Request {
                method: forward.method,
                target: &request_target,
                headers: &borrowed,
                body: payload.as_deref(),
                connect: if transfer_tree || codex_turn_action {
                    PROXY_TIMEOUT
                } else {
                    idle
                },
                idle,
            };
            if use_pooled {
                client
                    .open_pooled_with(target, req, idempotent, accept_gzip)
                    .await?
            } else {
                client.open(target, req).await?
            }
        }
    };
    let status = StatusCode::from_u16(response.status).map_err(|_| ProxyError::Upstream)?;
    let content_type = response
        .header("Content-Type")
        .unwrap_or("application/octet-stream")
        .to_string();
    let gzipped = response.is_gzip();
    if response.status == 101 && websocket {
        let mut reply = (StatusCode::SWITCHING_PROTOCOLS, Body::empty()).into_response();
        for name in [
            "Upgrade",
            "Connection",
            "Sec-WebSocket-Accept",
            "Sec-WebSocket-Protocol",
        ] {
            if let Some(value) = response.header(name)
                && let Ok(value) = HeaderValue::from_str(value)
            {
                reply.headers_mut().insert(
                    HeaderName::from_bytes(name.as_bytes()).expect("static header name"),
                    value,
                );
            }
        }
        let (upstream, prefetched) = response.into_body().into_raw();
        if let Some(upgrade) = forward.upgrade {
            // After the 101 no frame has been consumed: hand both sockets to a
            // raw copy, prefetched bytes first, until either side closes.
            tokio::spawn(super::terminal_transport::run(
                upgrade,
                upstream,
                prefetched,
                shutdown,
                forward.terminal_observer,
            ));
        }
        return Ok(reply);
    }
    if content_type.contains("application/json") {
        crate::log::phase("upstream_response_body");
        let raw = response.into_body().read_to_end(JSON_LIMIT).await?;
        crate::log::phase("rewrite_response");
        let offload = raw.len() >= WORK_OFFLOAD_BYTES || (gzipped && raw.len() >= 4 * 1024);
        if offload {
            let node = node.clone();
            let path = forward.path.to_owned();
            let nest_registry = forward.nest_registry;
            let bytes = client
                .work(move || {
                    let decoded = if gzipped && !raw.is_empty() {
                        super::client::decode_gzip_bounded(&raw, JSON_LIMIT)?
                    } else {
                        raw
                    };
                    rewrite_json_payload(&decoded, &node, &path, &nest_registry)
                })
                .await??;
            return Ok(json_bytes_response(status, bytes));
        }
        let decoded = if gzipped && !raw.is_empty() {
            super::client::decode_gzip_bounded(&raw, JSON_LIMIT)?
        } else {
            raw
        };
        let bytes = rewrite_json_payload(&decoded, node, forward.path, &forward.nest_registry)?;
        return Ok(json_bytes_response(status, bytes));
    }
    // A node bouncing behind nginx answers HTML 502. Streaming that to the
    // browser made `response.json()` throw `Unexpected token '<'`.
    reject_html_upstream(&content_type)?;
    let mut reply_headers = HeaderMap::new();
    if let Ok(value) = HeaderValue::from_str(&content_type) {
        reply_headers.insert(header::CONTENT_TYPE, value);
    }
    if content_type.contains("text/event-stream") {
        // Preserve stream ordering and native cursors; only rewrite wire references.
        reply_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        reply_headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
        reply_headers.insert(header::CONNECTION, HeaderValue::from_static("close"));
        let mut body = response.into_body();
        body.detach_pool();
        body.set_idle(SSE_IDLE);
        let node = node.clone();
        let path = forward.path.to_string();
        let sse_client = client.clone();
        let nest_registry = forward.nest_registry;
        let stream = async_stream::stream! {
            // A read error or an unrewritable data line ends the stream; the
            // loop condition handles Ok(None)/Err, the body handles the rewrite.
            loop {
                let line = tokio::select! {
                    _ = shutdown.cancelled() => break,
                    line = body.read_line(SSE_LINE_LIMIT) => line,
                };
                let Ok(Some(line)) = line else { break };
                let Some(offset) = sse_data_offset(&line) else {
                    yield Ok::<Bytes, std::io::Error>(Bytes::from(line));
                    continue;
                };
                // Fast-path empty heartbeat frames without waking worker pool.
                if line[offset..].trim_ascii() == b"{}" {
                    let out = if line == b"data: {}\n" {
                        line
                    } else {
                        b"data: {}\n".to_vec()
                    };
                    yield Ok::<Bytes, std::io::Error>(Bytes::from(out));
                    continue;
                }
                let processed = if line.len() >= WORK_OFFLOAD_BYTES {
                    let node = node.clone();
                    let path = path.clone();
                    let nest_registry = nest_registry.clone();
                    match sse_client
                        .work(move || {
                            process_sse_data_line(line, offset, &node, &path, &nest_registry)
                        })
                        .await
                    {
                        Ok(result) => result,
                        Err(_) => break,
                    }
                } else {
                    process_sse_data_line(line, offset, &node, &path, &nest_registry)
                };
                match processed {
                    Ok(out) => yield Ok::<Bytes, std::io::Error>(Bytes::from(out)),
                    Err(_) => break,
                }
            }
        };
        let mut reply = (status, Body::from_stream(stream)).into_response();
        reply.headers_mut().extend(reply_headers);
        return Ok(reply);
    }
    if gzipped && !browser_accepts_gzip {
        for name in STREAMED_HEADERS {
            if name.eq_ignore_ascii_case("Content-Length") {
                continue;
            }
            if let Some(value) = response.header(name)
                && let Ok(value) = HeaderValue::from_str(value)
            {
                reply_headers.insert(
                    HeaderName::from_bytes(name.as_bytes()).expect("static header name"),
                    value,
                );
            }
        }
        let raw = response.into_body().read_to_end(JSON_LIMIT).await?;
        let decoded = if raw.is_empty() {
            raw
        } else if raw.len() >= super::client::GZIP_DECODE_WORK_THRESHOLD {
            client
                .work(move || super::client::decode_gzip_bounded(&raw, JSON_LIMIT))
                .await??
        } else {
            super::client::decode_gzip_bounded(&raw, JSON_LIMIT)?
        };
        let mut reply = (status, decoded).into_response();
        reply.headers_mut().extend(reply_headers);
        return Ok(reply);
    }
    for name in STREAMED_HEADERS {
        if let Some(value) = response.header(name)
            && let Ok(value) = HeaderValue::from_str(value)
        {
            reply_headers.insert(
                HeaderName::from_bytes(name.as_bytes()).expect("static header name"),
                value,
            );
        }
    }
    if gzipped {
        reply_headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        reply_headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    let mut body = response.into_body();
    let stream = async_stream::stream! {
        loop {
            let chunk = tokio::select! {
                _ = shutdown.cancelled() => break,
                chunk = body.read() => chunk,
            };
            let Ok(Some(chunk)) = chunk else { break };
            yield Ok::<Bytes, std::io::Error>(Bytes::from(chunk));
        }
    };
    let mut reply = (status, Body::from_stream(stream)).into_response();
    reply.headers_mut().extend(reply_headers);
    Ok(reply)
}
