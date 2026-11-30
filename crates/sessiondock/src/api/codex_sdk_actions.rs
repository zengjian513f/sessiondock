//! Transport for native Codex conversation actions.
use std::{collections::BTreeSet, net::SocketAddr, path::Path};

use axum::{
    Extension, Json,
    extract::{ConnectInfo, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::codex_sdk::{rpc, service, thread_id};
use crate::{codex_sdk::RpcError, error::ApiError, state::AppState};

#[derive(Deserialize)]
pub struct Target {
    uid: String,
    #[serde(default)]
    agent: String,
}

#[derive(Deserialize)]
pub struct ExternalLaunches {
    thread_ids: BTreeSet<String>,
}

pub async fn record_launches(
    State(state): State<AppState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    hub: Option<Extension<super::node_auth::AuthenticatedHub>>,
    Json(body): Json<ExternalLaunches>,
) -> Result<Json<crate::runtime::sdk_spawn::ExternalLaunchReport>, ApiError> {
    let peer = peer.map(|Extension(ConnectInfo(peer))| peer);
    let Some(peer) = peer.filter(|peer| peer.ip().is_loopback() && hub.is_none()) else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "sdk_launch_local_only",
            "请从分发器直接连接本机 SessionDock",
        ));
    };
    if body.thread_ids.is_empty() || body.thread_ids.contains("") {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "sdk_launch_missing_id",
            "需要新建 Codex 会话的 thread_id",
        ));
    }
    Ok(Json(
        crate::runtime::sdk_spawn::record_external(&state, peer, body.thread_ids).await?,
    ))
}

pub async fn get_goal(
    State(state): State<AppState>,
    Json(body): Json<Target>,
) -> Result<Json<Value>, ApiError> {
    let sdk = service(&state)?;
    let id = thread_id(&state, &body.uid, &body.agent).await?;
    let raw = sdk.goal(&id, "get", Value::Null).await.map_err(rpc)?;
    Ok(Json(json!({"ok":true,"raw":raw})))
}

pub async fn clear_goal(
    State(state): State<AppState>,
    Json(body): Json<Target>,
) -> Result<Json<Value>, ApiError> {
    let sdk = service(&state)?;
    let id = thread_id(&state, &body.uid, &body.agent).await?;
    let raw = sdk.goal(&id, "clear", Value::Null).await.map_err(rpc)?;
    Ok(Json(json!({"ok":true,"raw":raw})))
}

#[derive(Deserialize)]
pub struct GoalUpdate {
    uid: String,
    #[serde(default)]
    agent: String,
    // Preserve omitted versus explicit null budget; native Codex owns validation.
    #[serde(flatten)]
    values: serde_json::Map<String, Value>,
}

pub async fn set_goal(
    State(state): State<AppState>,
    Json(body): Json<GoalUpdate>,
) -> Result<Json<Value>, ApiError> {
    let sdk = service(&state)?;
    let id = thread_id(&state, &body.uid, &body.agent).await?;
    let raw = sdk
        .goal(&id, "set", Value::Object(body.values))
        .await
        .map_err(rpc)?;
    Ok(Json(json!({"ok":true,"raw":raw})))
}

#[derive(Deserialize)]
pub struct Rename {
    uid: String,
    #[serde(default)]
    agent: String,
    name: String,
}

pub async fn rename(
    State(state): State<AppState>,
    Json(body): Json<Rename>,
) -> Result<Json<Value>, ApiError> {
    let sdk = service(&state)?;
    let id = thread_id(&state, &body.uid, &body.agent).await?;
    let raw = sdk.rename_thread(&id, &body.name).await.map_err(rpc)?;
    state.reader.store.invalidate_inventory();
    Ok(Json(json!({"ok":true,"raw":raw})))
}

#[derive(Deserialize)]
pub struct Fork {
    uid: String,
    #[serde(default)]
    agent: String,
    last_turn_id: Option<String>,
    before_turn_id: Option<String>,
}

pub async fn fork(
    State(state): State<AppState>,
    Json(body): Json<Fork>,
) -> Result<Json<Value>, ApiError> {
    let sdk = service(&state)?;
    let id = thread_id(&state, &body.uid, &body.agent).await?;
    // Persist the explicit main-thread fork's display intent before native
    // files become observable. Inventory polling can otherwise follow the
    // child before the browser gets a chance to reveal its parent.
    if body.agent.is_empty()
        && let Some(metadata) = &state.metadata
    {
        metadata.set_fork_visibility(std::slice::from_ref(&body.uid), true)?;
    }
    let mut result = sdk
        .fork_thread(&id, body.last_turn_id.as_deref())
        .await
        .map_err(rpc)?;
    if let Some(before) = body.before_turn_id.as_deref() {
        let child = result["thread"]["id"]
            .as_str()
            .ok_or_else(|| rpc(RpcError::Disconnected))?;
        let reverted = sdk.revert_thread(child, before).await.map_err(rpc)?;
        // Native revert may rotate the child's rollout while retaining its
        // thread ID. Navigate and restore the draft on the resulting version.
        result["thread"] = reverted["thread"].clone();
    }
    let path = result["thread"]["path"]
        .as_str()
        .ok_or_else(|| rpc(RpcError::Disconnected))?;
    let uid = crate::sessions::uid_for("codex", Path::new(path));
    state.reader.store.invalidate_inventory();
    let mut session = sdk
        .pending()
        .map_err(rpc)?
        .into_iter()
        .find(|row| row["uid"] == uid);
    if session.is_none() {
        let lookup = uid.clone();
        session = state
            .reader
            .run(move |store| {
                let document = store.list_view(false)?;
                Ok(document["sessions"]
                    .as_array()
                    .and_then(|rows| rows.iter().find(|row| row["uid"] == lookup))
                    .cloned())
            })
            .await?;
    }
    Ok(Json(
        json!({"ok":true,"uid":uid,"session":session,"thread_id":result["thread"]["id"],"raw":result}),
    ))
}

#[derive(Deserialize)]
pub struct Turns {
    uid: String,
    #[serde(default)]
    agent: String,
    cursor: Option<String>,
}

pub async fn turns(
    State(state): State<AppState>,
    Json(body): Json<Turns>,
) -> Result<Json<Value>, ApiError> {
    let sdk = service(&state)?;
    let id = thread_id(&state, &body.uid, &body.agent).await?;
    let raw = sdk
        .list_turns(&id, body.cursor.as_deref())
        .await
        .map_err(rpc)?;
    Ok(Json(json!({"ok":true,"raw":raw})))
}

#[derive(Deserialize)]
pub struct Revert {
    uid: String,
    #[serde(default)]
    agent: String,
    before_turn_id: String,
}

pub async fn revert(
    State(state): State<AppState>,
    Json(body): Json<Revert>,
) -> Result<Json<Value>, ApiError> {
    let sdk = service(&state)?;
    let id = thread_id(&state, &body.uid, &body.agent).await?;
    let raw = sdk
        .revert_thread(&id, &body.before_turn_id)
        .await
        .map_err(rpc)?;
    state.reader.store.invalidate_inventory();
    Ok(Json(json!({"ok":true,"raw":raw})))
}

pub async fn compact(
    State(state): State<AppState>,
    Json(body): Json<Target>,
) -> Result<Json<Value>, ApiError> {
    let sdk = service(&state)?;
    let id = thread_id(&state, &body.uid, &body.agent).await?;
    let raw = sdk.compact_thread(&id).await.map_err(rpc)?;
    Ok(Json(json!({"ok":true,"raw":raw})))
}

#[derive(Deserialize)]
pub struct Review {
    uid: String,
    #[serde(default)]
    agent: String,
    target: Value,
}

pub async fn review(
    State(state): State<AppState>,
    Json(body): Json<Review>,
) -> Result<Json<Value>, ApiError> {
    let sdk = service(&state)?;
    let id = thread_id(&state, &body.uid, &body.agent).await?;
    let raw = sdk.review_thread(&id, body.target).await.map_err(rpc)?;
    Ok(Json(json!({"ok":true,"raw":raw})))
}
