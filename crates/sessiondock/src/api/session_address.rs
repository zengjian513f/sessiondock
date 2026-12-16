//! Adapt SID requests at the public boundary. The existing operation still
//! performs its own authorization, transfer fencing and instance checks.
use super::hub::HubState;
use crate::{
    error::ApiError,
    hub::proxy,
    session_links::{Link, Request as Links, receipt},
    state::AppState,
};
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Request, State},
    http::{Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone)]
pub(crate) enum Owner {
    Node(std::sync::Arc<AppState>),
    Hub(std::sync::Arc<HubState>),
}

/// Apply the adapter before path matching, after the outer HTTP gate. Nesting
/// a middleware on an already matched Axum route would retain stale Path params.
pub(crate) fn wrap(router: Router, owner: Owner) -> Router {
    Router::new()
        .fallback_service(router)
        .layer(middleware::from_fn_with_state(owner, public))
}

impl Owner {
    async fn resolve(
        &self,
        links: Vec<Link>,
        exact: bool,
        record: Option<String>,
    ) -> Result<Value, ApiError> {
        let request = Links {
            links,
            exact,
            record,
            ..Default::default()
        };
        match self {
            Self::Node(state) => {
                super::read::resolve_links(State((**state).clone()), Json(request))
                    .await
                    .map(|j| j.0)
            }
            Self::Hub(state) => Ok(crate::hub::session_links::resolve(
                &state.registry,
                &state.client,
                &state.transfers,
                request,
            )
            .await),
        }
    }
}

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, "invalid_session_ref", message)
}
fn first<'a>(query: &'a proxy::Query, key: &str) -> Option<&'a str> {
    query.get(key)?.first().map(String::as_str)
}

fn supported(method: &Method, path: &str) -> bool {
    (method == Method::DELETE
        && path
            .strip_prefix("/api/session/")
            .is_some_and(|tail| !tail.is_empty() && !tail.contains('/')))
        || path.starts_with("/api/messages/")
        || path.starts_with("/api/native-sdk/")
        || path.starts_with("/api/codex-sdk/")
        || path.starts_with("/api/session/conversation/")
        || path.starts_with("/api/term/")
        || matches!(
            path,
            "/api/events"
                | "/api/watch"
                | "/api/term/list"
                | "/api/exec/create"
                | "/api/bug-report"
                | "/api/bug-report/capture"
                | "/api/session/submission"
                | "/api/session/info"
                | "/api/session/relations/hints"
                | "/api/sessions/relations"
                | "/api/session/file"
                | "/api/session/resolve-files"
                | "/api/session/frozen"
                | "/api/session/freeze"
                | "/api/session/tree/plan"
                | "/api/session/tree/delete"
                | "/api/session/tree/progress"
                | "/api/session/transfer/tree"
                | "/api/session/transfer/start"
                | "/api/session/transfer/cancel"
                | "/api/session/transfer/progress"
                | "/api/session/transfer/clone"
                | "/api/session/clone"
                | "/api/session/clone/plan"
                | "/api/session/clone/cancel"
                | "/api/session/clone/progress"
                | "/api/sessions/delete"
                | "/api/session/runtime"
                | "/api/session/star"
                | "/api/session/group"
                | "/api/session/nest"
                | "/api/session/predecessor"
                | "/api/session/conversation"
                | "/api/session/input-history"
                | "/api/session/stop"
                | "/api/session/resources"
                | "/api/session/resources/probe"
                | "/api/sessions/fork-visibility"
        )
}

struct Target<'a> {
    owner: &'a Owner,
    node: String,
    record: Option<String>,
    exact: bool,
    names: BTreeMap<String, String>,
}
impl Target<'_> {
    async fn lookup(&mut self, spec: &Value, relation: bool) -> Result<String, ApiError> {
        let sid = spec
            .as_str()
            .or_else(|| spec["sid"].as_str())
            .ok_or_else(|| invalid("会话引用缺少 SID"))?;
        let node = spec["node"]
            .as_str()
            .or_else(|| spec["node_id"].as_str())
            .unwrap_or(if relation { "" } else { &self.node });
        if !relation && !self.node.is_empty() && self.node != node {
            return Err(invalid("会话与指定节点不符"));
        }
        let record = spec["record"]
            .as_str()
            .or(if relation {
                None
            } else {
                self.record.as_deref()
            })
            .map(str::to_owned);
        let exact = !relation && self.exact;
        let address = Link::parse(sid, node, record.as_deref()).map_err(invalid)?;
        let answer = self.owner.resolve(vec![address], exact, None).await?;
        let row = &answer["results"][0];
        if row["status"] != "found" || row["session"]["copied"] == true {
            let code = match row["status"].as_str() {
                Some("missing") => StatusCode::NOT_FOUND,
                Some("unavailable") => StatusCode::SERVICE_UNAVAILABLE,
                _ => StatusCode::CONFLICT,
            };
            return Err(ApiError::new(
                code,
                "session_resolution",
                format!(
                    "无法唯一定位会话（{}）。可用 /api/sessions/resolve 查看候选记录",
                    row["status"]
                ),
            ));
        }
        let session = &row["session"];
        if session["agent"].is_string() {
            return Err(invalid("请分别指定主会话 SID 与 agent"));
        }
        let uid = session["uid"]
            .as_str()
            .ok_or_else(|| invalid("会话记录不可用"))?
            .to_owned();
        if let Some(name) = receipt::reference(session) {
            self.names.insert(uid.clone(), name);
        }
        Ok(uid)
    }
}

async fn public(State(owner): State<Owner>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let (explicit, local) = proxy::explicit_node(path).map_or((None, path), |(n, p)| (Some(n), p));
    if !supported(request.method(), local) || request.uri().query().is_none() {
        return next.run(request).await;
    }
    let query = proxy::parse_qs(request.uri().query().unwrap_or(""));
    if first(&query, "identity") != Some("sid") && first(&query, "sid").is_none() {
        return next.run(request).await;
    }
    if explicit
        .zip(first(&query, "node"))
        .is_some_and(|(a, b)| a != b)
    {
        return invalid("请求路径与所选机器不符").into_response();
    }
    let local = local.to_owned();
    let node = explicit
        .or_else(|| first(&query, "node"))
        .unwrap_or("")
        .to_owned();
    let result = adapt(&owner, &local, node, query, request, next).await;
    result.unwrap_or_else(IntoResponse::into_response)
}

async fn adapt(
    owner: &Owner,
    path: &str,
    node: String,
    mut query: proxy::Query,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let (mut parts, mut body) = request.into_parts();
    let history = path.strip_prefix("/api/messages/");
    let delete_session = (parts.method == Method::DELETE)
        .then(|| path.strip_prefix("/api/session/"))
        .flatten()
        .filter(|tail| !tail.is_empty() && !tail.contains('/'));
    let logical = matches!(
        path,
        "/api/session/info"
            | "/api/session/star"
            | "/api/session/group"
            | "/api/session/nest"
            | "/api/session/predecessor"
            | "/api/session/conversation/send"
            | "/api/native-sdk/turn"
            | "/api/codex-sdk/turn"
    ) || history
        .is_some_and(|tail| !tail.contains('/') && first(&query, "start").is_none());
    let mut target = Target {
        owner,
        node,
        record: first(&query, "record").map(str::to_owned),
        exact: !logical || first(&query, "exact") == Some("1"),
        names: Default::default(),
    };
    let mut pathname = parts.uri.path().to_owned();
    if let Some(tail) = history {
        let head = tail.split('/').next().unwrap_or("");
        let uid = target.lookup(&json!(proxy::unquote(head)), false).await?;
        let offset = pathname.len() - tail.len();
        pathname.replace_range(offset..offset + head.len(), &proxy::quote(&uid, ":~"));
    } else if let Some(tail) = delete_session {
        let uid = target.lookup(&json!(proxy::unquote(tail)), false).await?;
        let offset = pathname.len() - tail.len();
        pathname.replace_range(offset..pathname.len(), &proxy::quote(&uid, ":~"));
    }
    if let Some(sid) = first(&query, "sid").map(str::to_owned) {
        if history.is_some() || delete_session.is_some() || query.contains_key("uid") {
            return Err(invalid("同一目标只需一个会话引用"));
        }
        let uid = target.lookup(&json!(sid), false).await?;
        query.shift_remove("sid");
        query.insert("uid".into(), vec![uid]);
    }
    let attachment = path == "/api/session/conversation/attachment";
    let raw_download = parts.method == Method::GET && (attachment || path == "/api/session/file");
    if parts.method == Method::POST
        && !attachment
        && parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("application/json"))
    {
        if matches!(owner, Owner::Hub(_)) && parts.headers.contains_key(header::TRANSFER_ENCODING) {
            return Err(invalid("chunked requests are not supported"));
        }
        let limit = super::request_body_limit(path);
        let bytes = axum::body::to_bytes(body, limit).await.map_err(|_| {
            ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "body_too_large",
                "请求体超过大小限制",
            )
        })?;
        let mut payload: Value =
            serde_json::from_slice(&bytes).map_err(|e| invalid(e.to_string()))?;
        let map = payload
            .as_object_mut()
            .ok_or_else(|| invalid("需要 JSON 对象"))?;
        if let Some(node) = map.get("_node").and_then(Value::as_str) {
            if !target.node.is_empty() && target.node != node {
                return Err(invalid("请求节点不一致"));
            }
            target.node = node.into();
        }
        if let Some(uid) = query.shift_remove("uid").and_then(|v| v.into_iter().next()) {
            if map.contains_key("sid") || map.contains_key("uid") {
                return Err(invalid("同一目标只需一个会话引用"));
            }
            map.insert("uid".into(), json!(uid));
        }
        for (field, internal) in [
            ("sid", "uid"),
            ("resume_sid", "resume_uid"),
            ("parent_sid", "parent_uid"),
            ("launch_parent_sid", "launch_parent_uid"),
            ("continuation_sid", "continuation_uid"),
            ("predecessor_sid", "predecessor_uid"),
        ] {
            if let Some(spec) = map.remove(field) {
                if map.contains_key(internal) {
                    return Err(invalid("同一目标只需一个会话引用"));
                }
                map.insert(
                    internal.into(),
                    if spec.is_null() {
                        Value::Null
                    } else {
                        json!(target.lookup(&spec, !matches!(field, "sid" | "resume_sid")).await?)
                    },
                );
            }
        }
        for (field, internal) in [("sids", "uids"), ("selected_sids", "selected_uids")] {
            if let Some(specs) = map.remove(field) {
                if map.contains_key(internal) {
                    return Err(invalid("重复的会话集合"));
                }
                let mut ids = Vec::new();
                for spec in specs
                    .as_array()
                    .ok_or_else(|| invalid(format!("{field} 需要数组")))?
                {
                    ids.push(target.lookup(spec, false).await?);
                }
                map.insert(internal.into(), json!(ids));
            }
        }
        let bytes = serde_json::to_vec(&payload).expect("JSON body");
        parts
            .headers
            .insert(header::CONTENT_LENGTH, bytes.len().into());
        body = Body::from(bytes);
    }
    for key in ["identity", "record", "exact"] {
        query.shift_remove(key);
    }
    let args = proxy::encode_qs(&query);
    if !args.is_empty() {
        pathname.push('?');
        pathname.push_str(&args);
    }
    parts.uri = pathname.parse().map_err(|_| invalid("无效的会话 URI"))?;
    let response = next.run(Request::from_parts(parts, body)).await;
    if raw_download && response.status().is_success() {
        return Ok(response);
    }
    project(owner.clone(), target.names, path, response).await
}

async fn document(
    owner: &Owner,
    names: &mut BTreeMap<String, String>,
    path: &str,
    value: &mut Value,
) {
    let mut ids = BTreeSet::new();
    receipt::scan(value, &mut ids, names);
    // The invalidation bus owns cursor entries. Other events may carry arbitrary
    // provider messages or tool payloads with the very same field names.
    if path == "/api/events" {
        receipt::scan(&value["cursors"], &mut ids, names);
    }
    let missing: Vec<_> = ids
        .into_iter()
        .filter(|id| !id.is_empty() && !names.contains_key(id))
        .collect();
    if !missing.is_empty() {
        let links = missing
            .iter()
            .map(|sid| Link {
                sid: sid.clone(),
                ..Default::default()
            })
            .collect();
        if let Ok(answer) = owner.resolve(links, true, None).await {
            for (uid, row) in missing
                .into_iter()
                .zip(answer["results"].as_array().into_iter().flatten())
            {
                if let Some(name) = receipt::reference(&row["session"]) {
                    names.insert(uid, name);
                }
            }
        }
    }
    if path == "/api/events"
        && let Some(cursors) = value.get_mut("cursors")
    {
        receipt::output(cursors, names);
    }
    if (path.starts_with("/api/native-sdk/") || path.starts_with("/api/codex-sdk/"))
        && value["uid"].is_string()
        && value["raw"]["uid"] == value["uid"]
    {
        // response() can place a second copy of SessionDock's receipt in raw.
        if let Some(raw) = value.get_mut("raw") {
            receipt::output(raw, names);
        }
    }
    receipt::output(value, names);
}

async fn project(
    owner: Owner,
    mut names: BTreeMap<String, String>,
    path: &str,
    response: Response,
) -> Result<Response, ApiError> {
    let mime = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let stream = mime.starts_with("text/event-stream");
    if !stream && !mime.starts_with("application/json") {
        return Ok(response);
    }
    let (mut parts, body) = response.into_parts();
    parts.headers.remove("x-sessiondock-decoded-length");
    parts.headers.remove(header::CONTENT_LENGTH);
    if stream {
        let path = path.to_owned();
        let output = async_stream::try_stream! {
            let mut chunks=body.into_data_stream();
            let mut line=Vec::new();
            while let Some(chunk)=chunks.next().await {
                let chunk:Bytes=chunk?;
                for part in chunk.split_inclusive(|b|*b==b'\n') {
                    line.extend_from_slice(part);
                    if !part.ends_with(b"\n") {continue;}
                    if let Some(data)=line.strip_prefix(b"data:") && let Ok(mut value)=serde_json::from_slice(data) {
                        document(&owner,&mut names,&path,&mut value).await;
                        yield Bytes::from(format!("data: {value}\n"));
                        line.clear();
                    } else {yield Bytes::from(std::mem::take(&mut line));}
                }
            }
            if !line.is_empty(){yield Bytes::from(line);}
        };
        let output = output.map(|item: Result<Bytes, axum::Error>| item);
        return Ok(Response::from_parts(parts, Body::from_stream(output)));
    }
    let bytes = axum::body::to_bytes(body, usize::MAX).await.map_err(|e| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "response_read",
            e.to_string(),
        )
    })?;
    let Ok(mut value) = serde_json::from_slice(&bytes) else {
        return Ok(Response::from_parts(parts, Body::from(bytes)));
    };
    document(&owner, &mut names, path, &mut value).await;
    let bytes = serde_json::to_vec(&value).expect("JSON reply");
    parts
        .headers
        .insert(header::CONTENT_LENGTH, bytes.len().into());
    Ok(Response::from_parts(parts, Body::from(bytes)))
}
