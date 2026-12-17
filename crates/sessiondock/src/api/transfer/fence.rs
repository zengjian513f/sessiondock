//! Public mutation admission and private Hub-owned migration fences.
use super::*;
use axum::{body::Body, extract::Request, middleware::Next};
use std::collections::BTreeSet;

#[derive(Deserialize)]
pub struct Freeze {
    operation_id: String,
    #[serde(default)]
    uids: Option<BTreeSet<String>>,
    #[serde(default)]
    agy_sids: Vec<String>,
    #[serde(default)]
    release: bool,
    #[serde(default)]
    uid: Option<String>,
    #[serde(default)]
    target_node: Option<String>,
}

pub async fn frozen(State(state): State<AppState>) -> Json<Value> {
    Json(json!({"uids":state.transfer.as_ref().map(|s| s.frozen_uids()).unwrap_or_default()}))
}

pub async fn freeze(State(state): State<AppState>, Json(body): Json<Freeze>) -> Response {
    let service = match service(&state) {
        Ok(s) => s,
        Err(e) => return *e,
    };
    let id = &body.operation_id;
    if id.len() != 36 || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
        return failure(TransferError::new("move_plan_stale", "迁移标识无效"));
    }
    let source = body.uids.is_none() && !body.release;
    let operation = if source {
        // Serialize source admission with preview cleanup using their shared
        // operation key. The cached preview supplies the exact member set.
        service.locks.acquire(vec![format!("operation:{id}")]).await
    } else {
        Vec::new()
    };
    let preview = if source {
        match service.progress_status(id) {
            Ok(value) if matches!(value["phase"].as_str(), Some("aborted" | "aborting")) => {
                return failure(TransferError::new(
                    "move_plan_stale",
                    value["error"]
                        .as_str()
                        .unwrap_or("迁移预览已结束，请重新生成并核对清单"),
                ));
            }
            Ok(value) => Some(value),
            Err(e) => return failure(e),
        }
    } else {
        None
    };
    if let Some(preview) = &preview
        && (body.uid.as_ref().is_some_and(|uid| preview["uid"] != *uid)
            || body.target_node.as_ref().is_some_and(|node| {
                preview["selection"] == true && preview["target_node"] != *node
            }))
    {
        return failure(TransferError::new(
            "move_plan_stale",
            "操作与已确认的迁移选择不符",
        ));
    }
    let mut uids = body.uids.unwrap_or_else(|| {
        preview
            .as_ref()
            .and_then(|p| p["sessions"].as_array())
            .into_iter()
            .flatten()
            .filter_map(|s| s["uid"].as_str().map(str::to_owned))
            .collect()
    });
    if !source && !body.release && !body.agy_sids.is_empty() {
        // Agy UIDs address this node's private projection directory.
        uids.retain(|uid| !uid.starts_with("agy:"));
        for sid in &body.agy_sids {
            match service.agy_uid(sid) {
                Ok(uid) => {
                    uids.insert(uid);
                }
                Err(error) => return failure(error),
            }
        }
    }
    let guard = service.mutation_guard(&uids).await;
    let result = tokio::task::spawn_blocking(move || {
        let _guards = (operation, guard);
        service.freeze(&body.operation_id, uids, body.release)
    })
    .await;
    match result {
        Ok(Ok(())) => {
            state.ui_events.publish_sessions();
            Json(preview.unwrap_or(json!({"ok":true}))).into_response()
        }
        Ok(Err(e)) => failure(e),
        Err(e) => failure(TransferError::new("move_io", e.to_string())),
    }
}

// Reads and migration coordination must stay available while a session is
// frozen. All other JSON commands carrying session identities are mutations.
pub(crate) fn readonly(path: &str) -> bool {
    path.starts_with("/api/session/transfer/")
        || matches!(
            path,
            "/api/session/clone"
                | "/api/session/clone/progress"
                | "/api/session/clone/cancel"
                | "/api/sessions/resolve"
                | "/api/sessions/unread"
                | "/api/session/resolve-files"
                | "/api/session/conversation/check"
                | "/api/session/conversation/complete-path"
                | "/api/native-sdk/background_tasks"
                | "/api/native-sdk/background_output"
                | "/api/native-sdk/swarm_board"
                | "/api/native-sdk/models"
                | "/api/native-sdk/usage"
                | "/api/native-sdk/billing"
                | "/api/native-sdk/agents"
                | "/api/native-sdk/commands"
                | "/api/native-sdk/rewind_points"
                | "/api/codex-sdk/turns"
                | "/api/codex-sdk/goal/get"
                | "/api/resources/probe"
                | "/api/session/resources/probe"
                | "/api/resources/compact"
                | "/api/audit/browser"
                | "/api/bug-report"
                | "/api/bug-report/capture"
                | "/api/term/check-dirs"
        )
}

pub(crate) fn path_identities(
    method: &axum::http::Method,
    path: &str,
    uids: &mut BTreeSet<String>,
) {
    if *method == axum::http::Method::DELETE
        && let Some(rest) = path.strip_prefix("/api/session/")
        && !rest.is_empty()
        && !rest.contains('/')
    {
        let uid = crate::json_compat::unquote(rest);
        if !uid.is_empty() {
            uids.insert(uid);
        }
    }
}

pub(crate) fn identity_pair(key: &str, value: &str, uids: &mut BTreeSet<String>) {
    if matches!(
        key,
        "uid"
            | "resume_uid"
            | "parent_uid"
            | "source_uid"
            | "target_uid"
            | "predecessor_uid"
            | "continuation_uid"
    ) {
        uids.insert(value.into());
    }
}

pub(crate) fn identities_map(object: &serde_json::Map<String, Value>, uids: &mut BTreeSet<String>) {
    for (key, value) in object {
        if matches!(
            key.as_str(),
            "uid"
                | "resume_uid"
                | "parent_uid"
                | "source_uid"
                | "target_uid"
                | "predecessor_uid"
                | "continuation_uid"
        ) {
            if let Some(uid) = value.as_str() {
                uids.insert(uid.into());
            }
        } else if matches!(key.as_str(), "uids" | "selected_uids") {
            uids.extend(
                value
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned),
            );
        } else if matches!(key.as_str(), "sessions" | "targets") {
            for item in value.as_array().into_iter().flatten() {
                identities(item, uids);
            }
        }
    }
}

pub(crate) fn identities(value: &Value, uids: &mut BTreeSet<String>) {
    if let Some(object) = value.as_object() {
        identities_map(object, uids);
    }
}

pub async fn middleware(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let Some(service) = &state.transfer else {
        return next.run(request).await;
    };
    if request.method() == axum::http::Method::GET || readonly(request.uri().path()) {
        return next.run(request).await;
    }
    let (parts, body) = request.into_parts();
    let mut uids = BTreeSet::new();
    path_identities(&parts.method, parts.uri.path(), &mut uids);
    if let Ok(axum::extract::Query(query)) =
        axum::extract::Query::<std::collections::BTreeMap<String, String>>::try_from_uri(&parts.uri)
    {
        for (key, value) in &query {
            identity_pair(key, value, &mut uids);
        }
    }
    let body = if parts
        .headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/json"))
    {
        use futures_util::StreamExt;
        let limit = super::super::request_body_limit(parts.uri.path());
        let mut stream = body.into_data_stream();
        let mut raw = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(error) => {
                    return super::super::ApiError::new(
                        StatusCode::BAD_REQUEST,
                        "invalid_body",
                        error.to_string(),
                    )
                    .into_response();
                }
            };
            if chunk.len() > limit.saturating_sub(raw.len()) {
                return super::super::ApiError::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "body_too_large",
                    "请求体超过大小限制",
                )
                .into_response();
            }
            raw.extend_from_slice(&chunk);
        }
        if let Ok(value) = serde_json::from_slice::<Value>(&raw) {
            identities(&value, &mut uids);
        }
        Body::from(raw)
    } else {
        body
    };
    // Check before and after admission: do not queue a rejected launch until
    // the migration finishes, and do not race a newly accepted freeze.
    let blocked = || !service.frozen_uids().is_disjoint(&uids);
    if blocked() {
        return failure(TransferError::new(
            "move_session_locked",
            "会话正在迁移，已冻结修改操作",
        ));
    }
    let guard = service.mutation_guard(&uids).await;
    if blocked() {
        return failure(TransferError::new(
            "move_session_locked",
            "会话正在迁移，已冻结修改操作",
        ));
    }
    // Keep admission alive even when a browser disconnects mid-mutation.
    match tokio::spawn(async move {
        let _guard = guard;
        next.run(Request::from_parts(parts, body)).await
    })
    .await
    {
        Ok(response) => response,
        Err(e) => failure(TransferError::new("move_io", e.to_string())),
    }
}
