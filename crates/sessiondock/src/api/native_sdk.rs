//! HTTP/SSE transport shared by native SDK providers.
use crate::sdk_frames::{Encoder, Frame};

use crate::{error::ApiError, state::AppState};
use axum::{
    Extension, Json,
    extract::{ConnectInfo, Path, Query, State},
    http::StatusCode,
    response::{Response, sse::Event},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{convert::Infallible, time::Duration};
use tokio::sync::broadcast;

fn failure(message: String) -> ApiError {
    let (status, code) = if message == crate::native_sdk::REQUEST_CONFLICT {
        (StatusCode::CONFLICT, "request_conflict")
    } else if message.starts_with("agy_sdk_history_busy:") {
        (StatusCode::CONFLICT, "agy_sdk_history_busy")
    } else if message == "agy_sdk_idle" {
        (StatusCode::CONFLICT, "agy_sdk_idle")
    } else if message.contains("kiro_sdk_session_busy") {
        (StatusCode::CONFLICT, "kiro_sdk_session_busy")
    } else if message.contains("session_busy") || message.contains("独立 OpenCode") {
        (StatusCode::CONFLICT, "native_sdk_session_busy")
    } else {
        (StatusCode::BAD_GATEWAY, "native_sdk_error")
    };
    ApiError::new(status, code, message)
}

pub(super) async fn target(state: &AppState, uid: &str, agent: &str) -> Result<Value, ApiError> {
    if agent.is_empty()
        && let Some(row) = state.native_sdks.receipt(uid)
    {
        return Ok(state.native_sdks.canonical_target(&json!({
            "uid": uid,
            "session_id": row["sid"],
            "cwd": row["cwd"],
            "source": row["source"],
            "agent": "",
            "sdk_fork": row["sdk_fork"],
            "sdk_pending": row["sdk_pending"],
            "sdk_model": row["sdk_model"],
            "sdk_effort": row["sdk_effort"],
        })));
    }
    let uid = uid.to_owned();
    let agent = agent.to_owned();
    state.reader.run(move |store| {
        let snapshot = store.snapshot(&uid, &agent)?;
        let scope = snapshot.native_scope()?;
        Ok(json!({"uid":uid,"session_id":scope.session_id,"cwd":snapshot.metadata()["cwd"],"source":scope.source,"agent":agent,
            "native_uid":snapshot.view.sources.first().map(|candidate|candidate.uid.as_str()),
            "observed_model":snapshot.metadata()["model"]}))
    }).await.map(|target| state.native_sdks.canonical_target(&target))
}

pub async fn call(
    State(state): State<AppState>,
    Path(method): Path<String>,
    peer: Option<Extension<ConnectInfo<std::net::SocketAddr>>>,
    hub: Option<Extension<super::node_auth::AuthenticatedHub>>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    crate::log::phase("native_sdk_dispatch");
    tokio::spawn(async move {
        let continuation = if method == "create" {
            super::relations::sdk_continuation(
                &state,
                body["continuation_uid"].as_str().map(str::to_owned),
                serde_json::from_value(body["remote_continuation"].clone())
                    .map_err(|e| failure(e.to_string()))?,
                hub.is_some(),
            )
            .await?
        } else {
            None
        };
        let parent = if method == "create" {
            serde_json::from_value::<super::launch_parent::Selection>(body.clone())
                .map_err(|e| failure(e.to_string()))?
                .resolve(&state, hub.is_some())
                .await?
        } else {
            None
        };
        let caller = hub
            .is_none()
            .then(|| peer.map(|Extension(ConnectInfo(p))| p))
            .flatten();
        let mut result = execute(state.clone(), method, body, caller, continuation, parent).await?;
        if let (Some(metadata), Some(row)) = (&state.metadata, result.0.get_mut("session")) {
            metadata.snapshot().enrich(std::slice::from_mut(row));
        }
        Ok(result)
    })
    .await
    .map_err(|_| failure("SDK 请求执行失败".into()))?
}

async fn swarm_board(state: &AppState, body: &Value) -> Result<Json<Value>, ApiError> {
    let uid = body["uid"].as_str().unwrap_or_default();
    let agent = body["agent"].as_str().unwrap_or_default();
    let receipt = agent
        .is_empty()
        .then(|| state.native_sdks.receipt(uid))
        .flatten();
    let (source, sid) = if let Some(row) = receipt {
        (
            row["source"].as_str().unwrap_or_default().to_owned(),
            row["sid"].as_str().unwrap_or_default().to_owned(),
        )
    } else {
        let (uid, agent) = (uid.to_owned(), agent.to_owned());
        state
            .reader
            .run(move |store| {
                let scope = store.native_scope(&uid, &agent)?;
                Ok((scope.source, scope.session_id))
            })
            .await?
    };
    let home = state
        .agy_home
        .as_deref()
        .filter(|_| source == "agy")
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "agy_swarm_unavailable",
                "此会话没有 Agy Swarm 看板",
            )
        })?;
    let raw = crate::agy_sdk::read_board(home, &sid)
        .await
        .map_err(failure)?;
    Ok(Json(json!({"ok": true, "raw": raw})))
}

async fn execute(
    state: AppState,
    method: String,
    mut body: Value,
    caller: Option<std::net::SocketAddr>,
    continuation: Option<crate::metadata::Predecessor>,
    parent: Option<crate::metadata::LaunchParent>,
) -> Result<Json<Value>, ApiError> {
    if !body.is_object() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "SDK 请求需要 JSON 对象",
        ));
    }
    if !matches!(
        method.as_str(),
        "open"
            | "create"
            | "turn"
            | "steer"
            | "interrupt"
            | "stop"
            | "respond"
            | "models"
            | "rename"
            | "discard"
            | "usage"
            | "billing"
            | "settings"
            | "compact"
            | "fork"
            | "rewind_points"
            | "rewind"
            | "shell"
            | "queue_cancel"
            | "queue_retry"
            | "queue_steer"
            | "queue_update"
            | "revert"
            | "unrevert"
            | "revert_commit"
            | "agents"
            | "commands"
            | "command"
            | "background_tasks"
            | "background_output"
            | "swarm_board"
    ) {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "没有这个 SDK 操作",
        ));
    }
    body.as_object_mut().unwrap().remove("images");
    body.as_object_mut().unwrap().remove("files");
    if method == "swarm_board" {
        return swarm_board(&state, &body).await;
    }
    let target = if method == "models" && body["uid"].as_str().is_none() {
        let cwd = body["cwd"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or(std::env::current_dir().map_err(|e| failure(e.to_string()))?);
        json!({"source":body["source"],"cwd":cwd})
    } else if method == "create" {
        let cwd = body["cwd"].as_str().unwrap_or_default().to_owned();
        let cwd = match super::lifecycle::prepare_cwd(cwd, body["create_cwd"] == true).await? {
            super::lifecycle::PreparedCwd::Ready(cwd) => cwd,
            super::lifecycle::PreparedCwd::Missing(cwd) => {
                return Ok(Json(
                    json!({"needs_create":true,"cwd":cwd,"error":"启动目录不存在"}),
                ));
            }
        };
        json!({"source":body["source"],"cwd":cwd})
    } else if method == "interrupt"
        && body["agent"].as_str().unwrap_or_default().is_empty()
        && let Some(entry) = body["uid"]
            .as_str()
            .and_then(|uid| state.native_sdks.kiro_identity(uid))
    {
        // Interrupt needs only the official identity. A streaming Kiro turn
        // rewrites its history projection on every batch, so reading that
        // projection here lost the race (503) and the stop click did nothing.
        json!({"uid":entry.uid,"session_id":entry.sid,"cwd":entry.cwd,"source":"kiro","agent":""})
    } else {
        let uid = body["uid"].as_str().unwrap_or_default();
        let agent = body["agent"].as_str().unwrap_or_default();
        let preview =
            if method == "background_tasks" && agent.is_empty() && uid.starts_with("codex:") {
                let uid = uid.to_owned();
                state
                    .reader
                    .run(move |store| {
                        let row = store.large_codex_main(&uid)?;
                        Ok(row.map(|(scope, _)| {
                            json!({
                                "uid": scope.uid, "source": "codex", "session_id": scope.session_id
                            })
                        }))
                    })
                    .await?
            } else {
                None
            };
        match if let Some(row) = preview {
            Ok(row)
        } else {
            target(&state, uid, agent).await
        } {
            Ok(target) => target,
            Err(_error) if matches!(method.as_str(), "stop" | "discard") && !uid.is_empty() => {
                let source = body["source"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or_else(|| uid.split_once(':').map(|(s, _)| s))
                    .unwrap_or_default();
                let sid = body["session_id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or_else(|| uid.split_once(':').map(|(_, id)| id))
                    .unwrap_or(uid);
                json!({"uid":uid,"session_id":sid,"cwd":body["cwd"],"source":source,"agent":agent})
            }
            Err(error) => return Err(error),
        }
    };
    let source = target["source"].as_str().unwrap_or_default();
    if source == "codex" && matches!(method.as_str(), "background_tasks" | "background_output") {
        let Some(sdk) = &state.codex_sdk else {
            return Ok(Json(response(Value::Null)));
        };
        let sid = target["session_id"].as_str().unwrap_or_default();
        let raw = if method == "background_tasks" {
            json!({"background_commands":sdk.background_commands(sid).await})
        } else {
            let task = body["task"].as_str().unwrap_or_default();
            sdk.background_output(sid, task)
                .await
                .unwrap_or(Value::Null)
        };
        return Ok(Json(json!({"ok":true,"raw":raw})));
    }
    if source == "grok" && method == "background_tasks" {
        let uid = body["uid"].as_str().unwrap_or_default().to_owned();
        let agent = body["agent"].as_str().unwrap_or_default().to_owned();
        let online = state.native_sdks.loaded_uids().iter().any(|id| id == &uid)
            || state.polls.latest_live().is_some_and(|live| {
                live["uids"]
                    .as_array()
                    .is_some_and(|uids| uids.iter().any(|id| id == &uid))
            });
        let raw = if online {
            state
                .reader
                .run(move |store| store.snapshot(&uid, &agent)?.grok_background_tasks())
                .await?
        } else {
            Value::Null
        };
        return Ok(Json(json!({"ok":true,"raw":raw})));
    }
    if (method == "background_tasks" && source != "droid")
        || (method == "background_output"
            && !matches!(source, "grok" | "opencode" | "droid" | "codebuddy"))
    {
        return Ok(Json(response(Value::Null)));
    }
    let _droid_transfer_guard = if source == "droid"
        && matches!(
            method.as_str(),
            "open"
                | "create"
                | "turn"
                | "steer"
                | "settings"
                | "rename"
                | "fork"
                | "compact"
                | "rewind"
                | "rewind_points"
        ) {
        if let Some(transfer) = &state.transfer {
            let uid = target["native_uid"]
                .as_str()
                .or_else(|| target["uid"].as_str())
                .unwrap_or("droid:");
            let guard = transfer.session_guard(uid).await;
            if !matches!(method.as_str(), "stop" | "interrupt")
                && transfer.locked(uid).map_err(|e| failure(e.to_string()))?
            {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "move_session_locked",
                    "会话正在迁移，请等待完成",
                ));
            }
            Some(guard)
        } else {
            None
        }
    } else {
        None
    };
    if !state.native_sdks.capabilities()[source]
        .as_bool()
        .unwrap_or_default()
    {
        return Err(ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "native_sdk_disabled",
            state.native_sdks.unavailable()[source]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("此机器未配置 {source} SDK 模式")),
        ));
    }
    if method == "usage" && matches!(source, "agy" | "claude" | "kiro" | "droid") {
        let quotas = if body["refresh"] == true {
            state.quotas.collect_source(source).await
        } else if body["refresh"] == "auto" {
            state.quotas.collect_cached(Some(source)).await
        } else {
            state.quotas.read().await
        };
        let mut result = state
            .native_sdks
            .call(source, &method, target.clone(), body.clone())
            .await
            .map_err(failure)?;
        result["quota"] = quotas["agents"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["source"] == source))
            .cloned()
            .unwrap_or(Value::Null);
        return Ok(Json(response(result)));
    }
    if method == "queue_steer" {
        let result = state
            .native_sdks
            .steer_queued_input(&target, body["id"].as_str().unwrap_or_default())
            .await
            .map_err(failure)?;
        return Ok(Json(response(result)));
    }
    if matches!(method.as_str(), "queue_cancel" | "queue_retry")
        && (body["origin"] == "bridge"
            || body["id"]
                .as_str()
                .is_some_and(|id| id.starts_with("bridge:")))
    {
        let action = if method == "queue_cancel" {
            "cancel"
        } else {
            "retry"
        };
        let (result, draft) = state
            .native_sdks
            .input_action(
                &target,
                body["id"].as_str().unwrap_or_default(),
                action,
                body["confirmed"] == true,
                body["request_id"].as_str().unwrap_or_default(),
            )
            .await
            .map_err(failure)?;
        if let Some(draft) = draft {
            return Box::pin(execute(state, "turn".into(), draft, None, None, None)).await;
        }
        return Ok(Json(response(result)));
    }
    if method == "steer"
        && target["source"] == "kiro"
        && body["attachments"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    {
        return Err(failure(
            "Kiro 原生引导只支持文字；请移除附件或使用普通排队发送。".into(),
        ));
    }
    if matches!(method.as_str(), "turn" | "steer") {
        let id = body["request_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .map(Ok)
            .unwrap_or_else(crate::conversation::random_id)
            .map_err(super::conversation::error)?;
        body["request_id"] = json!(id);
        let records = if method == "turn" {
            state.native_sdks.rewind_input_records(&target)
        } else {
            Vec::new()
        };
        let mut lock_target = target.clone();
        if let Some(origin) = records.first() {
            lock_target["uid"] = json!(origin);
        }
        let _submission = state
            .native_sdks
            .submission(&lock_target, &format!("{method}:{id}"))
            .lock_owned()
            .await;
        let prior = if records.len() > 1 {
            state
                .native_sdks
                .prior_turn(&target, &id, &records)
                .map_err(failure)?
        } else {
            None
        };
        if records.len() > 1
            && prior.is_none()
            && let Some(conversations) = &state.conversations
            && let Some(saved) = conversations
                .prior_delivery(&records, &id, &crate::conversation::editor_payload(&body))
                .map_err(super::conversation::error)?
        {
            return Ok(Json(response(saved)));
        }
        let entry = match prior {
            Some(prior) => {
                prior.verify_replay(&body).map_err(failure)?;
                prior
            }
            None => state
                .native_sdks
                .begin_input(&target, &method, body)
                .map_err(failure)?,
        };
        let target = entry.target.clone();
        if entry.state != "preparing" {
            return Ok(Json(response(
                crate::native_sdk::NativeSdks::input_receipt(&entry),
            )));
        }
        let draft = entry.draft.clone();
        let mut body = entry.draft.clone();
        let preparation = async {
            let attachments = body["attachments"].as_array().cloned().unwrap_or_default();
            let quotes = body["quotes"].as_array().cloned().unwrap_or_default();
            let published = if attachments.is_empty() {
                Vec::new()
            } else {
                let conversations = state
                    .conversations
                    .as_ref()
                    .ok_or_else(|| ApiError::unavailable("附件暂存"))?;
                let identity = conversations
                    .identity(target["uid"].as_str().unwrap_or_default())
                    .await
                    .map_err(super::conversation::error)?;
                conversations
                    .publish(&identity, &attachments)
                    .await
                    .map_err(super::conversation::error)?
            };
            body["text"] = json!(crate::conversation::build_prompt(
                body["text"].as_str().unwrap_or_default(),
                &published,
                &quotes
            ));
            body["attachments"] = json!(published);
            Ok::<Value, ApiError>(body)
        }
        .await;
        let prepared = match preparation {
            Ok(input) => input,
            Err(error) => {
                state
                    .native_sdks
                    .input_preparation_failed(&target, &entry.id, format!("{error:?}"))
                    .map_err(failure)?;
                return Err(error);
            }
        };
        let mut result = state
            .native_sdks
            .prepare_input(&target, &entry.id, prepared)
            .map_err(failure)?;
        if method == "steer" && result["accepted"] == true {
            result = state
                .native_sdks
                .dispatch_input_control(&target, &entry.id)
                .await
                .map_err(failure)?;
        }
        if result["accepted"] == true
            && target["agent"].as_str().unwrap_or_default().is_empty()
            && let Some(conversations) = &state.conversations
        {
            conversations
                .sdk_accepted(
                    target["uid"].as_str().unwrap_or_default(),
                    &id,
                    &draft,
                    result.clone(),
                )
                .await
                .map_err(super::conversation::error)?;
        }
        return Ok(Json(response(result)));
    }
    if method == "stop" {
        let stopped = state.native_sdks.stop(&target).await.map_err(failure)?;
        return Ok(Json(json!({"ok":true,"stopped":stopped})));
    }
    if method == "interrupt" {
        state
            .native_sdks
            .input_stop_requested(&target, true)
            .map_err(failure)?;
    }
    let rename_audit = json!({"source":source,"uid":target["uid"],"request_id":body["request_id"],
        "title_bytes":body["title"].as_str().map(str::len)});
    if method == "rename" {
        crate::log::transition("info", "native_sdk.rename.requested", rename_audit.clone());
    }
    if method == "create" {
        let key = state
            .native_sdks
            .create_key(source, &target["cwd"], &body["request_id"]);
        let _admission = match &key {
            Some(key) => Some(
                state
                    .native_sdks
                    .submission(&target, &format!("create:{key}"))
                    .lock_owned()
                    .await,
            ),
            None => None,
        };
        let mut origin = None;
        let mut existing = false;
        if let Some(key) = &key {
            origin = state.native_sdks.create_origin(key).map_err(failure)?;
            existing = state.native_sdks.has_create_receipt(key);
        }
        if origin.is_none() && !existing {
            let initiator = if let Some(choice) = parent {
                choice.initiator()
            } else if continuation.is_none() {
                crate::runtime::sdk_spawn::capture(&state, caller).await?
            } else {
                None
            };
            let context = crate::runtime::sdk_spawn::CreateContext {
                initiator,
                continuation,
            };
            if let Some(key) = &key {
                state
                    .native_sdks
                    .save_create_origin(key, &context)
                    .map_err(failure)?;
            }
            origin = Some(context);
        }
        let mut result = state
            .native_sdks
            .call(source, &method, target.clone(), body)
            .await
            .map_err(failure)?;
        if let Some(context) = origin {
            if crate::runtime::sdk_spawn::record_create_context(
                state.metadata.as_deref(),
                &result["session"],
                context,
            )? {
                state.ui_events.publish_sessions();
            }
            if let Some(key) = key {
                state
                    .native_sdks
                    .finish_create_origin(&key)
                    .map_err(failure)?;
            }
        }
        state.reader.store.invalidate_inventory();
        result["ok"] = json!(true);
        return Ok(Json(result));
    }
    let native_result = state
        .native_sdks
        .call(source, &method, target.clone(), body)
        .await;
    if method == "rename" {
        let mut audit = rename_audit;
        audit["success"] = json!(native_result.is_ok());
        crate::log::transition(
            if native_result.is_ok() {
                "info"
            } else {
                "warn"
            },
            "native_sdk.rename.finished",
            audit,
        );
    }
    if method == "interrupt" && native_result.is_err() {
        state
            .native_sdks
            .input_stop_requested(&target, false)
            .map_err(failure)?;
    }
    let mut result = native_result.map_err(failure)?;
    if method == "rename" || (source == "droid" && method == "compact") {
        state.reader.store.invalidate_inventory();
    }
    if method == "fork" {
        state.reader.store.invalidate_inventory();
        result["ok"] = json!(true);
        return Ok(Json(result));
    }
    if method == "open" {
        // The native-SDK open HTTP response is consumed only for
        // `capabilities`/config by the shared frontend (`NativeSdkView.start`
        // reads `data.capabilities`); the transcript is rendered from the SSE
        // snapshot and the paginated `/api/messages`. Dropping the (potentially
        // multi-MB) `items`/`subtasks` here avoids sending the whole history a
        // second time over the public link on every session switch. opencode
        // already omits `raw`, so the removes are harmless no-ops there.
        if let Some(raw) = result.get_mut("raw").and_then(Value::as_object_mut) {
            raw.remove("items");
            raw.remove("subtasks");
        }
    }
    Ok(Json(response(result)))
}

fn response(result: Value) -> Value {
    let mut response = result.clone();
    if !response.is_object() {
        response = json!({});
    }
    response["ok"] = json!(true);
    response["raw"] = result.get("raw").cloned().unwrap_or(result);
    response
}

#[derive(Deserialize)]
pub struct Selected {
    resume: Option<String>,
    cursor: Option<String>,
    observe: Option<String>,
    uid: String,
    #[serde(default)]
    agent: String,
    #[serde(default)]
    snapshot_delta: Option<String>,
}

pub async fn events(
    State(state): State<AppState>,
    Query(query): Query<Selected>,
) -> Result<Response, ApiError> {
    crate::log::phase("sdk_thread_identity");
    let target = target(&state, &query.uid, &query.agent).await?;
    crate::log::phase("sdk_stream_attach");
    let source = target["source"].as_str().unwrap_or_default();
    let mut encoder = Encoder::new(query.snapshot_delta.as_deref() == Some("1"));
    let uid = target["uid"].as_str().unwrap_or(&query.uid);
    let scope = super::sdk_resume::Scope(
        "native_sdk",
        uid.to_owned(),
        query.agent.clone(),
        query.snapshot_delta.as_deref() == Some("1"),
    );
    let resumable = query.resume.as_deref() == Some("1");
    if resumable && let Some(response) = state.sdk_streams.resume(&scope, query.cursor.as_deref()) {
        return Ok(response);
    }
    let key = if query.agent.is_empty() {
        uid.to_owned()
    } else {
        format!("{}:{}", uid, query.agent)
    };
    let native = if query.observe.as_deref() == Some("1") {
        // A remote observer can inspect pending input even after the process exits.
        // Subscribing to an existing bridge cannot race a stop and relaunch it.
        state.native_sdks.subscribe(source, &key)
    } else if state.native_sdks.is_stopped(&target) {
        // An SSE subscription is observation, including after browser reconnect.
        // Never turn it into a replacement launch for an explicitly stopped session.
        Err("SDK 会话已停止，请先启动会话".to_owned())
    } else if matches!(source, "kiro" | "agy") {
        // An SSE subscription is observation, including after process exit or
        // browser reconnection. Never turn it into a replacement native launch.
        match state.native_sdks.subscribe(source, &key) {
            Ok(native) => Ok(native),
            Err(_) => match state
                .native_sdks
                .call(source, "reattach", target.clone(), json!({}))
                .await
            {
                Ok(_) => state.native_sdks.subscribe(source, &key),
                Err(error) => Err(error),
            },
        }
    } else if source == "opencode" {
        // OpenCode is a multi-client HTTP server with no per-session CLI launch
        // or reattach endpoint; non-stopped sessions attach an observer on SSE.
        match state.native_sdks.subscribe(source, &key) {
            Ok(native) => Ok(native),
            Err(_) => {
                state
                    .native_sdks
                    .call(source, "open", target.clone(), json!({}))
                    .await
                    .map_err(failure)?;
                state.native_sdks.subscribe(source, &key)
            }
        }
    } else {
        match state.native_sdks.subscribe(source, &key) {
            Ok(native) => Ok(native),
            Err(_) => match state
                .native_sdks
                .call(source, "reattach", target.clone(), json!({}))
                .await
            {
                Ok(attached) if attached["attached"] == true => {
                    state.native_sdks.subscribe(source, &key)
                }
                Ok(_) => Err("SDK 会话尚未启动，请先启动会话".to_owned()),
                Err(error) => Err(error),
            },
        }
    };
    let (snapshot, mut events) = match native {
        Ok((snapshot, events)) => (snapshot, Some(events)),
        Err(error) => (state.native_sdks.input_fallback(&target, &error), None),
    };
    let queue_scope = crate::native_sdk::NativeSdks::input_scope(&target);
    let (mut input_rev, mut cached_inputs, mut queue_events) =
        state.native_sdks.input_events(&queue_scope);
    let snapshot = state
        .native_sdks
        .with_inputs(&target, snapshot, Some(cached_inputs.clone()));
    let sdks = state.native_sdks.clone();
    let source = source.to_owned();
    let shutdown = state.shutdown.clone();
    let stream = async_stream::stream! {
        yield Ok::<_,Infallible>(Event::default().event("sdk").data(encoder.encode(snapshot).to_string()));
        let mut heartbeat = tokio::time::interval(Duration::from_secs(10));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = heartbeat.tick() => {
                    if events.is_none() && let Ok((snapshot,receiver))=sdks.subscribe(&source,&key) {
                        events=Some(receiver);
                        let inputs = sdks.refresh_input_snapshot(&queue_scope, &mut input_rev, &mut cached_inputs);
                        yield Ok(Event::default().event("sdk").data(encoder.encode(sdks.with_inputs(&target,snapshot,Some(inputs))).to_string()));
                    }
                    yield Ok(Event::default().event("heartbeat").data("{}"));
                },
                queue_event=queue_events.recv()=>match queue_event {
                    Ok(event)=>{
                        if let Ok(mut value)=serde_json::from_str::<Value>(&event) && value["scope"]==queue_scope {
                            value.as_object_mut().unwrap().remove("scope");
                            yield Ok(Event::default().event("sdk").data(value.to_string()));
                        }
                    },
                    Err(broadcast::error::RecvError::Lagged(_))=>{
                        let inputs = sdks.refresh_input_snapshot(&queue_scope, &mut input_rev, &mut cached_inputs);
                        yield Ok(Event::default().event("sdk").data(json!({"type":"input_queue","raw":{"input_queue":inputs}}).to_string()));
                    },
                    Err(broadcast::error::RecvError::Closed)=>break,
                },
                event = async { match events.as_mut() {Some(events)=>events.recv().await,None=>std::future::pending().await} } => match event {
                    Ok(Frame::Snapshot(frame)) => {
                        let inputs = sdks.refresh_input_snapshot(&queue_scope, &mut input_rev, &mut cached_inputs);
                        yield Ok(Event::default().event("sdk").data(encoder.encode(sdks.with_inputs(&target, (*frame).clone(), Some(inputs))).to_string()));
                    }
                    Ok(Frame::Update(update)) => {
                        let inputs = sdks.refresh_input_snapshot(&queue_scope, &mut input_rev, &mut cached_inputs);
                        if let Some(packet) = encoder.update(&update, inputs) {
                            yield Ok(Event::default().event("sdk").data(packet));
                        } else {
                            yield Ok(Event::default().event("sdk").data(json!({"method":"bridge/reset","raw":{}}).to_string()));
                            break;
                        }
                    }
                    Ok(Frame::Wire(event)) => {
                        match serde_json::from_str::<Value>(&event) {
                            Ok(snapshot) => {
                                let inputs = (snapshot["type"] == "snapshot").then(|| {
                                    sdks.refresh_input_snapshot(
                                        &queue_scope,
                                        &mut input_rev,
                                        &mut cached_inputs,
                                    )
                                });
                                yield Ok(Event::default().event("sdk").data(encoder.encode(sdks.with_inputs(&target,snapshot,inputs)).to_string()));
                            }
                            Err(_)=>yield Ok(Event::default().event("sdk").data(&*event)),
                        }
                    },
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        yield Ok(Event::default().event("sdk").data(json!({"method":"bridge/reset","raw":{}}).to_string()));
                        break;
                    }
                    Err(broadcast::error::RecvError::Closed) => events=None,
                }
            }
        }
    };
    Ok(super::sdk_resume::sse_response(
        &state.sdk_streams,
        scope,
        resumable,
        stream,
    ))
}
