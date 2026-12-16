use std::net::SocketAddr;

use axum::{
    extract::Request,
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use serde_json::{Map, Value, json};

use super::{HubState, NOT_REGISTERED, Reply, ok, query_str, read_body, status};
use crate::hub::{
    Registry, namespace,
    proxy::{self, Forward},
};

fn voice_forward_node(
    state: &HubState,
    explicit: Option<&str>,
    query: &proxy::Query,
    scoped_uid: Option<&str>,
) -> Option<String> {
    if state
        .voice
        .as_ref()
        .is_some_and(|v| v.has_explicit_url_override())
    {
        return None;
    }
    select_voice_node(
        &state.registry,
        explicit,
        scoped_uid,
        query_str(query, "node"),
    )
}

fn strip_voice_query(query: &proxy::Query) -> proxy::Query {
    let mut forward_query = query.clone();
    forward_query.shift_remove("uid");
    forward_query.shift_remove("node");
    forward_query
}

fn voice_unconfigured() -> Result<Response, Reply> {
    status(
        StatusCode::NOT_IMPLEMENTED,
        json!({"error": "未配置语音输入 API Key，且当前无可用语音识别节点", "code": "voice_input_unconfigured"}),
    )
}

fn ime_unconfigured() -> Result<Response, Reply> {
    status(
        StatusCode::NOT_IMPLEMENTED,
        json!({"error": "未配置拼音加加输入法服务", "code": "web_ime_unconfigured"}),
    )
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

fn select_ime_node(
    registry: &Registry,
    explicit: Option<&str>,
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
    let preferred = node_param
        .map(str::trim)
        .filter(|nid| crate::hub::identity::is_node_id(nid));
    let pick = |allow: &dyn Fn(&Value) -> bool| -> Option<String> {
        if let Some(loopback_id) = public.iter().find_map(|row| {
            if row["online"] != true || !allow(row) {
                return None;
            }
            let id = row["id"].as_str()?;
            let node = registry.find(id)?;
            let target = registry.target(&node).ok()?;
            target.addr.ip().is_loopback().then(|| id.to_string())
        }) {
            return Some(loopback_id);
        }
        if let Some(id) = preferred
            && public
                .iter()
                .any(|row| row["id"].as_str() == Some(id) && row["online"] == true && allow(row))
        {
            return Some(id.to_string());
        }
        public
            .iter()
            .find(|row| row["online"] == true && allow(row))
            .and_then(|row| row["id"].as_str())
            .map(str::to_string)
    };
    // Prefer nodes advertising `capabilities.web_ime == true`; fall back only to
    // online nodes whose `web_ime` capability is not yet reported.
    pick(&|row| row["capabilities"]["web_ime"] == true)
        .or_else(|| pick(&|row| row["capabilities"].get("web_ime").is_none()))
}

async fn upgrade_local_ws<F, Fut>(
    mut request: Request,
    upgrade: Option<hyper::upgrade::OnUpgrade>,
    code: &'static str,
    error: &'static str,
    on_socket: F,
) -> Result<Response, Reply>
where
    F: FnOnce(axum::extract::ws::WebSocket) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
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
        Ok(ws) => Ok(ws.on_upgrade(on_socket)),
        Err(_) => status(StatusCode::BAD_REQUEST, json!({"error": error, "code": code})),
    }
}

async fn forward_selected_node(
    state: &HubState,
    nid: &str,
    (method, path, query, body): (&Method, &str, &proxy::Query, Option<&Map<String, Value>>),
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
    upgrade: Option<hyper::upgrade::OnUpgrade>,
) -> Result<Response, Reply> {
    let node = state
        .registry
        .find(nid)
        .ok_or_else(|| Reply::Invalid(NOT_REGISTERED.into()))?;
    let target = state
        .registry
        .target(&node)
        .map_err(|_| Reply::Invalid(NOT_REGISTERED.into()))?;
    let display_ip = proxy::display_ip(headers, peer.map(|address| address.ip()));
    Ok(proxy::proxy(
        &state.client,
        &target,
        &node,
        state.shutdown.clone(),
        Forward {
            nest_registry: state.registry.clone(),
            method: method.as_str(),
            path,
            query,
            body,
            upload: None,
            browser: headers,
            display_ip: &display_ip,
            upgrade,
            terminal_observer: None,
        },
    )
    .await?)
}

pub(super) enum VoiceImeOutcome {
    Handled(Response),
    Pass {
        request: Request,
        upgrade: Option<hyper::upgrade::OnUpgrade>,
    },
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_voice_or_ime(
    state: &HubState,
    method: &Method,
    uri: &Uri,
    path: &str,
    query: &proxy::Query,
    explicit: Option<&str>,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
    request: Request,
    upgrade: Option<hyper::upgrade::OnUpgrade>,
) -> Result<VoiceImeOutcome, Reply> {
    let registry = &state.registry;
    if *method == Method::GET && path == "/api/voice/models" {
        let refresh = query_str(query, "refresh")
            .map(str::trim)
            .is_some_and(|s| s == "1" || s.eq_ignore_ascii_case("true"));
        if let Some(nid) = voice_forward_node(state, explicit, query, query_str(query, "uid")) {
            let forward_query = strip_voice_query(query);
            return Ok(VoiceImeOutcome::Handled(
                forward_selected_node(
                    state,
                    &nid,
                    (method, "/api/voice/models", &forward_query, None),
                    headers,
                    peer,
                    None,
                )
                .await?,
            ));
        }
        if let Some(voice) = &state.voice {
            return Ok(VoiceImeOutcome::Handled(
                match voice.list_models(refresh, state.shutdown.clone()).await {
                    Ok(payload) => ok(&payload)?,
                    Err(error) => error.into_response(),
                },
            ));
        }
        return Ok(VoiceImeOutcome::Handled(voice_unconfigured()?));
    }
    if *method == Method::POST && path == "/api/voice/transcribe" {
        let mut body = read_body(request, crate::api::request_body_limit(path)).await?;
        let scoped_uid = body.get("uid").and_then(Value::as_str);
        if let Some(nid) = voice_forward_node(state, explicit, query, scoped_uid) {
            body.remove("uid");
            return Ok(VoiceImeOutcome::Handled(
                forward_selected_node(
                    state,
                    &nid,
                    (
                        method,
                        "/api/voice/transcribe",
                        &proxy::Query::new(),
                        Some(&body),
                    ),
                    headers,
                    peer,
                    None,
                )
                .await?,
            ));
        }
        if let Some(voice) = &state.voice {
            let req: crate::voice::TranscribeRequest = serde_json::from_value(Value::Object(body))
                .map_err(|_| Reply::Invalid("无效的语音识别请求".into()))?;
            return Ok(VoiceImeOutcome::Handled(
                match voice.transcribe(req, state.shutdown.clone()).await {
                    Ok(response) => response,
                    Err(error) => error.into_response(),
                },
            ));
        }
        return Ok(VoiceImeOutcome::Handled(voice_unconfigured()?));
    }
    if *method == Method::GET && path == "/api/voice/realtime" {
        if let Some(nid) = voice_forward_node(state, explicit, query, query_str(query, "uid")) {
            let forward_query = strip_voice_query(query);
            return Ok(VoiceImeOutcome::Handled(
                forward_selected_node(
                    state,
                    &nid,
                    (method, "/api/voice/realtime", &forward_query, None),
                    headers,
                    peer,
                    upgrade,
                )
                .await?,
            ));
        }
        if let Some(voice) = state.voice.clone() {
            let shutdown = state.shutdown.clone();
            return Ok(VoiceImeOutcome::Handled(
                upgrade_local_ws(
                    request,
                    upgrade,
                    "invalid_voice_ws",
                    "实时语音连接需使用 WebSocket 升级",
                    move |socket| voice.handle_realtime_ws(socket, shutdown),
                )
                .await?,
            ));
        }
        return Ok(VoiceImeOutcome::Handled(voice_unconfigured()?));
    }
    if *method == Method::GET && path == "/api/ime/ws" {
        if explicit.is_none()
            && let Some(ime) = state.ime.clone()
        {
            let shutdown = state.shutdown.clone();
            return Ok(VoiceImeOutcome::Handled(
                upgrade_local_ws(
                    request,
                    upgrade,
                    "invalid_ime_ws",
                    "输入法实时连接需使用 WebSocket 升级",
                    move |socket| ime.handle_ws(socket, shutdown),
                )
                .await?,
            ));
        }
        if let Some(nid) = select_ime_node(registry, explicit, query_str(query, "node")) {
            return Ok(VoiceImeOutcome::Handled(
                forward_selected_node(
                    state,
                    &nid,
                    (method, "/api/ime/ws", query, None),
                    headers,
                    peer,
                    upgrade,
                )
                .await?,
            ));
        }
        return Ok(VoiceImeOutcome::Handled(ime_unconfigured()?));
    }
    if let Some(upstream_path) = crate::ime::map_upstream_path(path) {
        if explicit.is_none()
            && let Some(ime) = &state.ime
        {
            let bytes = axum::body::to_bytes(request.into_body(), crate::ime::IME_BODY_LIMIT)
                .await
                .map_err(|_| Reply::Invalid("输入法请求体过大".into()))?;
            let payload = if bytes.is_empty() { None } else { Some(bytes) };
            let content_type = headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok());
            return Ok(VoiceImeOutcome::Handled(
                match ime
                    .forward_http(
                        method.clone(),
                        &upstream_path,
                        uri.query(),
                        payload,
                        content_type,
                        state.shutdown.clone(),
                    )
                    .await
                {
                    Ok(resp) => resp,
                    Err(err) => err.into_response(),
                },
            ));
        }
        if let Some(nid) = select_ime_node(registry, explicit, query_str(query, "node")) {
            let body_obj = if matches!(*method, Method::POST | Method::PUT | Method::DELETE) {
                let map = read_body(request, crate::ime::IME_BODY_LIMIT).await?;
                if map.is_empty() { None } else { Some(map) }
            } else {
                None
            };
            return Ok(VoiceImeOutcome::Handled(
                forward_selected_node(
                    state,
                    &nid,
                    (method, path, query, body_obj.as_ref()),
                    headers,
                    peer,
                    None,
                )
                .await?,
            ));
        }
        return Ok(VoiceImeOutcome::Handled(ime_unconfigured()?));
    }
    Ok(VoiceImeOutcome::Pass { request, upgrade })
}
