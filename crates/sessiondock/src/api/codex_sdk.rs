//! HTTP transport for the Codex SDK mode (docs/codex-sdk.md). Handlers only
//! resolve the page's opaque session UID to a native Codex thread id and call
//! `codex_sdk::CodexSdk`; the Hub forwards every route by that `uid`.
use std::{convert::Infallible, path::Path, sync::Arc, time::Duration};

use axum::{
    Extension, Json,
    extract::{ConnectInfo, Query, State},
    http::StatusCode,
    response::{Response, sse::Event},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::{
    codex_sdk::{CodexSdk, RpcError},
    error::ApiError,
    state::AppState,
};

pub(super) fn service(state: &AppState) -> Result<Arc<CodexSdk>, ApiError> {
    state
        .codex_sdk
        .clone()
        .filter(|_| state.codex_sdk_available())
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_IMPLEMENTED,
                "codex_sdk_disabled",
                "此机器未启用 Codex SDK 模式，或配置的客户端未安装、无法执行",
            )
        })
}

pub(super) fn rpc(error: RpcError) -> ApiError {
    let message = error.to_string();
    match error {
        RpcError::Unavailable(_) => ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "codex_sdk_unavailable",
            message,
        ),
        RpcError::Storage(_) => ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "codex_sdk_storage",
            message,
        ),
        RpcError::Disconnected => {
            ApiError::new(StatusCode::BAD_GATEWAY, "codex_sdk_disconnected", message)
        }
        // The rollout's single-writer lock: another runtime (a terminal that
        // did not join the shared daemon) owns this thread.
        RpcError::Remote {
            message: ref remote,
            ..
        } if remote.contains("active writer") => ApiError::new(
            StatusCode::CONFLICT,
            "codex_sdk_thread_busy",
            "该会话正被另一个独立运行的 Codex 进程占用（不是通过共享 app-server 启动的终端）；请先退出它，或在终端里重新接管该会话。",
        ),
        RpcError::Remote { .. } => {
            ApiError::new(StatusCode::BAD_GATEWAY, "codex_sdk_rejected", message)
        }
        RpcError::NoActiveTurn => ApiError::new(StatusCode::CONFLICT, "codex_sdk_idle", message),
        RpcError::RequestConflict(_) => {
            ApiError::new(StatusCode::CONFLICT, "request_conflict", message)
        }
        RpcError::UnknownRequest => {
            ApiError::new(StatusCode::CONFLICT, "codex_sdk_request_gone", message)
        }
    }
}

// Input and receipt lookup must use the same main thread as the live stream.
// A growing large rollout can invalidate a full snapshot before it finishes.
pub(super) async fn input_thread_id(
    state: &AppState,
    uid: &str,
    agent: &str,
) -> Result<String, ApiError> {
    resolve_identity(state, uid, agent, true).await
}

/// Resolve the selected Codex view through inventory ownership and native identity.
/// A child uses its own thread; only an unpersisted main view uses a start receipt.
pub(super) async fn resolve_identity(
    state: &AppState,
    uid: &str,
    agent: &str,
    allow_preview: bool,
) -> Result<String, ApiError> {
    if agent.is_empty()
        && let Some(thread) = state
            .codex_sdk
            .as_ref()
            .and_then(|sdk| sdk.pending_thread(uid))
    {
        return Ok(thread);
    }
    let uid = uid.to_string();
    let agent = agent.to_string();
    let scope = state
        .reader
        .run(move |sessions| {
            if allow_preview
                && agent.is_empty()
                && let Some((scope, row)) = sessions.large_codex_main(&uid)?
                && row["supported"] != false
            {
                return Ok(scope);
            }
            sessions.native_scope(&uid, &agent)
        })
        .await?;
    if scope.source != "codex" || scope.session_id.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "codex_sdk_unsupported",
            "SDK 模式只支持 Codex 会话",
        ));
    }
    Ok(scope.session_id)
}

pub(super) async fn resolve_thread(
    state: &AppState,
    uid: &str,
    agent: &str,
) -> Result<(Arc<CodexSdk>, String), ApiError> {
    let sdk = service(state)?;
    let thread = resolve_identity(state, uid, agent, false).await?;
    Ok((sdk, thread))
}

pub(super) fn ok_raw(raw: Value) -> Result<Json<Value>, ApiError> {
    Ok(Json(json!({"ok": true, "raw": raw})))
}

#[derive(Deserialize)]
pub struct Target {
    resume: Option<String>,
    cursor: Option<String>,
    uid: String,
    #[serde(default)]
    agent: String,
    #[serde(default)]
    observe: Option<String>,
    preview: Option<String>,
}

#[derive(Deserialize)]
pub struct Create {
    #[serde(flatten)]
    parent: super::launch_parent::Selection,
    request_id: String,
    cwd: String,
    #[serde(default)]
    create_cwd: bool,
    continuation_uid: Option<String>,
    remote_continuation: Option<crate::metadata::Predecessor>,
    model: Option<String>,
    effort: Option<String>,
    service_tier: Option<String>,
}

pub async fn create(
    State(state): State<AppState>,
    peer: Option<Extension<ConnectInfo<std::net::SocketAddr>>>,
    hub: Option<Extension<super::node_auth::AuthenticatedHub>>,
    Json(body): Json<Create>,
) -> Result<Json<Value>, ApiError> {
    tokio::spawn(create_owned(State(state), peer, hub, Json(body)))
        .await
        .map_err(|_| rpc(RpcError::Disconnected))?
}

async fn create_owned(
    State(state): State<AppState>,
    peer: Option<Extension<ConnectInfo<std::net::SocketAddr>>>,
    hub: Option<Extension<super::node_auth::AuthenticatedHub>>,
    Json(body): Json<Create>,
) -> Result<Json<Value>, ApiError> {
    let sdk = service(&state)?;
    // A retry can have a faster socket lookup than the original SSH caller.
    // Admit one create per request ID before either captures its origin.
    let _admission = state
        .native_sdks
        .submission(
            &json!({"source":"codex"}),
            &format!("create:{}", body.request_id),
        )
        .lock_owned()
        .await;
    let cwd = match super::lifecycle::prepare_cwd(body.cwd, body.create_cwd).await? {
        super::lifecycle::PreparedCwd::Ready(cwd) => cwd,
        super::lifecycle::PreparedCwd::Missing(cwd) => {
            return Ok(Json(
                json!({"needs_create":true,"cwd":cwd,"error":"启动目录不存在"}),
            ));
        }
    };
    let mut params = json!({"cwd":cwd,"ephemeral":false});
    if let Some(model) = body.model.filter(|s| !s.is_empty()) {
        params["model"] = json!(model);
    }
    if let Some(effort) = body.effort.filter(|s| !s.is_empty()) {
        params["config"] = json!({"model_reasoning_effort":effort});
    }
    if let Some(tier) = body.service_tier.filter(|s| !s.is_empty()) {
        params["serviceTier"] = json!(tier);
    }
    let continuation = super::relations::sdk_continuation(
        &state,
        body.continuation_uid,
        body.remote_continuation,
        hub.is_some(),
    )
    .await?;
    let selected = body.parent.resolve(&state, hub.is_some()).await?;
    let initiator = if let Some(choice) = selected {
        choice.initiator()
    } else if continuation.is_none() && hub.is_none() {
        crate::runtime::sdk_spawn::capture(&state, peer.map(|Extension(ConnectInfo(p))| p)).await?
    } else {
        None
    };
    let result = sdk
        .create_attributed(
            &body.request_id,
            params,
            Some(crate::codex_sdk::creation::Context {
                initiator,
                continuation,
            }),
        )
        .await
        .map_err(rpc)?;
    let path = result["thread"]["path"]
        .as_str()
        .ok_or_else(|| rpc(RpcError::Disconnected))?;
    let uid = crate::sessions::uid_for("codex", Path::new(path));
    state.ui_events.publish_sessions();
    state.reader.store.invalidate_inventory();
    let mut session = sdk
        .pending()
        .map_err(rpc)?
        .into_iter()
        .find(|row| row["uid"] == uid);
    if let (Some(metadata), Some(row)) = (&state.metadata, session.as_mut()) {
        metadata.snapshot().enrich(std::slice::from_mut(row));
    }
    Ok(Json(
        json!({"ok":true,"uid":uid,"session":session,"cwd":cwd,"thread_id":result["thread"]["id"],"raw":result}),
    ))
}

pub async fn discard(
    State(state): State<AppState>,
    Json(body): Json<Target>,
) -> Result<Json<Value>, ApiError> {
    service(&state)?.discard(&body.uid).await.map_err(rpc)?;
    Ok(Json(json!({"ok":true})))
}

pub async fn open(
    State(state): State<AppState>,
    Json(body): Json<Target>,
) -> Result<Json<Value>, ApiError> {
    let sdk = service(&state)?;
    #[cfg(windows)]
    if body.agent.is_empty() {
        super::lifecycle::check_desktop(&state, &body.uid).await?;
    }
    crate::log::phase("sdk_thread_identity");
    let thread = resolve_identity(&state, &body.uid, &body.agent, true).await?;
    crate::log::phase("sdk_open");
    let summary = sdk.open(&thread).await.map_err(rpc)?;
    Ok(Json(
        json!({"ok": true, "thread_id": thread, "raw": summary}),
    ))
}

#[derive(Deserialize)]
pub struct ToolQuery {
    uid: String,
    #[serde(default)]
    agent: String,
    turn: String,
    item: String,
}

pub async fn tool_output(
    State(state): State<AppState>,
    Query(query): Query<ToolQuery>,
) -> Result<Json<Value>, ApiError> {
    let sdk = service(&state)?;
    let thread = resolve_identity(&state, &query.uid, &query.agent, true).await?;
    let item = sdk
        .tool_output(&thread, &query.turn, &query.item)
        .await
        .map_err(rpc)?
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "tool_unavailable",
                "工具记录已变化，请重新载入",
            )
        })?;
    ok_raw(item)
}

pub async fn events(
    State(state): State<AppState>,
    Query(query): Query<Target>,
) -> Result<Response, ApiError> {
    let sdk = service(&state)?;
    crate::log::phase("sdk_thread_identity");
    let thread = resolve_identity(&state, &query.uid, &query.agent, true).await?;
    let preview = query.preview.as_deref() == Some("1") && query.agent.is_empty();
    crate::log::phase("sdk_stream_attach");
    let scope = super::sdk_resume::Scope(
        if preview {
            "codex_sdk_preview"
        } else {
            "codex_sdk"
        },
        thread.clone(),
        query.agent.clone(),
        query.observe.as_deref() == Some("1"),
    );
    let resumable = query.resume.as_deref() == Some("1");
    if resumable && let Some(response) = state.sdk_streams.resume(&scope, query.cursor.as_deref()) {
        return Ok(response);
    }
    let attached = if query.observe.as_deref() == Some("1") {
        sdk.attach_existing(&thread, preview).await
    } else {
        sdk.attach(&thread, preview).await
    }
    .map_err(rpc)?;
    let shutdown = state.shutdown.clone();
    let stream = async_stream::stream! {
        let guard = attached.guard;
        let mut events = attached.events;
        yield Ok::<_, Infallible>(Event::default().event("sdk").data(attached.snapshot.to_string()));
        let mut heartbeat = tokio::time::interval(Duration::from_secs(10));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        heartbeat.tick().await;
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = heartbeat.tick() => {
                    yield Ok(Event::default().event("heartbeat").data("{}"));
                }
                received = events.recv() => match received {
                    Ok(text) => {
                        let reset = text.contains("\"method\":\"bridge/reset\"");
                        yield Ok(Event::default().event("sdk").data(&*text));
                        if reset { break; }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // A page that fell behind reloads instead of guessing.
                        yield Ok(Event::default().event("sdk").data(
                            json!({"seq": 0, "method": "bridge/reset", "raw": {"reason": "lagged"}}).to_string()));
                        break;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            }
        }
        drop(guard);
    };
    Ok(super::sdk_resume::sse_response(
        &state.sdk_streams,
        scope,
        resumable,
        stream,
    ))
}

#[derive(Deserialize)]
pub struct Turn {
    request_id: Option<String>,
    uid: String,
    #[serde(default)]
    agent: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    attachments: Vec<Value>,
    #[serde(default)]
    quotes: Vec<Value>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    expected_turn_id: Option<String>,
}

pub async fn turn(
    State(state): State<AppState>,
    Json(body): Json<Turn>,
) -> Result<Json<Value>, ApiError> {
    let sdk = service(&state)?;
    if body.text.trim().is_empty() && body.attachments.is_empty() && body.quotes.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "codex_sdk_empty",
            "消息内容为空",
        ));
    }
    let thread = input_thread_id(&state, &body.uid, &body.agent).await?;
    let request_id = match body.request_id {
        Some(id) => id,
        None => crate::conversation::random_id().map_err(super::conversation::error)?,
    };
    let editor = crate::conversation::editor_payload(&json!({
        "text": body.text, "attachments":body.attachments, "quotes":body.quotes
    }));
    let payload = crate::conversation::store::fingerprint(&json!([
        editor,
        body.model,
        body.effort,
        body.expected_turn_id
    ]));
    let lock = sdk.input_lock(&thread).lock_owned().await;
    let legacy_text =
        (body.attachments.is_empty() && body.quotes.is_empty() && body.expected_turn_id.is_none())
            .then_some(body.text.as_str());
    if let Some(result) = sdk
        .replay_input(
            &thread,
            &request_id,
            &payload,
            legacy_text,
            body.model.as_deref(),
            body.effort.as_deref(),
        )
        .map_err(rpc)?
    {
        return ok_raw(result);
    }
    let attachments = if body.attachments.is_empty() {
        Vec::new()
    } else {
        let conversations = state.conversations.as_ref().ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_IMPLEMENTED,
                "conversation_disabled",
                "附件暂存未配置",
            )
        })?;
        let identity = conversations
            .storage_identity(&body.uid)
            .await
            .map_err(super::conversation::error)?;
        conversations
            .publish(&identity, &body.attachments)
            .await
            .map_err(super::conversation::error)?
    };
    let text = crate::conversation::build_prompt(&body.text, &attachments, &body.quotes);
    let mut input = Vec::new();
    if !text.is_empty() {
        input.push(json!({"type":"text","text":text,"text_elements":[]}));
    }
    // A disconnected HTTP caller must not abandon an admitted steer halfway
    // through its native write. The guard moves into the delivery task.
    let result = tokio::spawn(async move {
        let _lock = lock;
        sdk.send(
            &thread,
            request_id,
            text,
            input,
            body.model,
            body.effort,
            payload,
            body.expected_turn_id,
        )
        .await
    })
    .await
    .map_err(|_| rpc(RpcError::Disconnected))?
    .map_err(rpc)?;
    ok_raw(result)
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QueueAction {
    Dismiss,
    Cancel,
    Steer,
    Retry,
}

#[derive(Deserialize)]
pub struct QueueInput {
    uid: String,
    #[serde(default)]
    agent: String,
    id: String,
    action: QueueAction,
}

pub async fn queue_action(
    State(state): State<AppState>,
    Json(body): Json<QueueInput>,
) -> Result<Json<Value>, ApiError> {
    let sdk = service(&state)?;
    let thread = input_thread_id(&state, &body.uid, &body.agent).await?;
    let action = match body.action {
        QueueAction::Dismiss => "dismiss",
        QueueAction::Cancel => "cancel",
        QueueAction::Steer => "steer",
        QueueAction::Retry => "retry",
    };
    let raw = tokio::spawn(async move { sdk.queue_action(&thread, &body.id, action).await })
        .await
        .map_err(|_| rpc(RpcError::Disconnected))?
        .map_err(rpc)?;
    ok_raw(raw)
}

pub async fn stop(
    State(state): State<AppState>,
    Json(body): Json<Target>,
) -> Result<Json<Value>, ApiError> {
    let (sdk, thread) = resolve_thread(&state, &body.uid, &body.agent).await?;
    sdk.stop_thread(&thread).await.map_err(rpc)?;
    Ok(Json(json!({"ok":true,"stopped":true})))
}

pub async fn interrupt(
    State(state): State<AppState>,
    Json(body): Json<Target>,
) -> Result<Json<Value>, ApiError> {
    // Interrupt the same indexed main thread used by the events stream.
    // Opening a full snapshot here can outlast the request on large rollouts.
    let sdk = service(&state)?;
    let thread = resolve_identity(&state, &body.uid, &body.agent, true).await?;
    ok_raw(sdk.interrupt(&thread).await.map_err(rpc)?)
}

#[derive(Deserialize)]
pub struct Answer {
    uid: String,
    #[serde(default)]
    agent: String,
    key: String,
    result: Value,
}

pub async fn respond(
    State(state): State<AppState>,
    Json(body): Json<Answer>,
) -> Result<Json<Value>, ApiError> {
    let (sdk, thread) = resolve_thread(&state, &body.uid, &body.agent).await?;
    sdk.respond(&thread, &body.key, body.result)
        .await
        .map_err(rpc)?;
    Ok(Json(json!({"ok": true})))
}

/// Read the selected native rollout without connecting or resuming a CLI.
pub async fn recorded_usage(
    State(state): State<AppState>,
    Query(query): Query<Target>,
) -> Result<Json<Value>, ApiError> {
    let (source, path, model) = state
        .reader
        .run(move |sessions| {
            let view = sessions.snapshot(&query.uid, &query.agent)?;
            Ok((
                view.native_scope()?.source,
                view.metadata()["path"]
                    .as_str()
                    .map(std::path::PathBuf::from),
                view.metadata()["model"].clone(),
            ))
        })
        .await?;
    if source != "codex" {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "codex_sdk_unsupported",
            "只支持 Codex 会话",
        ));
    }
    let snapshot = tokio::task::spawn_blocking(move || {
        path.and_then(|path| crate::codex_sdk::usage::latest(&path))
            .unwrap_or_default()
    })
    .await
    .map_err(|error| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "usage_read_failed",
            error.to_string(),
        )
    })?;
    Ok(Json(
        json!({"ok":true,"usage":snapshot.usage,"captured_at":snapshot.captured_at,
        "recorded_limits":snapshot.limits,"model":model}),
    ))
}

pub async fn limits(
    State(state): State<AppState>,
    Query(query): Query<Target>,
) -> Result<Json<Value>, ApiError> {
    let sdk = service(&state)?;
    let _ = &query.uid;
    let (value, captured_at) = sdk.rate_limits(true).await.map_err(rpc)?;
    crate::log::phase("codex_quota_persist");
    let quota = state.quotas.record_codex(&value, &captured_at).await;
    Ok(Json(
        json!({"ok": true, "raw": value, "captured_at": captured_at, "quota": quota}),
    ))
}

#[derive(Deserialize)]
pub struct Redeem {
    uid: String,
    #[serde(default)]
    credit_id: Option<String>,
    idempotency_key: String,
}

pub async fn reset_credit(
    State(state): State<AppState>,
    Json(body): Json<Redeem>,
) -> Result<Json<Value>, ApiError> {
    let sdk = service(&state)?;
    let _ = &body.uid;
    if body.idempotency_key.trim().is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "codex_sdk_empty",
            "缺少兑换幂等键",
        ));
    }
    let outcome = sdk
        .consume_reset(body.credit_id.as_deref(), &body.idempotency_key)
        .await
        .map_err(rpc)?;
    // The daemon says to read the windows again instead of inferring them.
    let (limits, captured_at) = sdk.rate_limits(false).await.map_err(rpc)?;
    let quota = state.quotas.record_codex(&limits, &captured_at).await;
    Ok(Json(
        json!({"ok": true, "raw": {"outcome": outcome, "limits": limits}, "captured_at": captured_at, "quota": quota}),
    ))
}

pub async fn models(
    State(state): State<AppState>,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let sdk = service(&state)?;
    // Models are per daemon. The Hub accepts either uid or an explicit node.
    let thread = if let Some(uid) = query.get("uid").filter(|s| !s.is_empty()) {
        Some(
            resolve_identity(
                &state,
                uid,
                query.get("agent").map(String::as_str).unwrap_or(""),
                true,
            )
            .await?,
        )
    } else {
        None
    };
    let refresh = matches!(query.get("refresh").map(String::as_str), Some("1" | "true"));
    ok_raw(sdk.models(thread.as_deref(), refresh).await.map_err(rpc)?)
}
