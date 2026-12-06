use super::node_auth::AuthenticatedHub;
use crate::{
    error::ApiError,
    metadata::NestParent,
    runtime::sdk_spawn::{self, Initiator},
    state::AppState,
};
use axum::{
    Extension, Json,
    extract::{ConnectInfo, Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::SocketAddr;

#[derive(Deserialize)]
pub(super) struct Identity {
    uid: String,
}

pub(super) async fn identity(
    State(state): State<AppState>,
    Query(q): Query<Identity>,
) -> Result<Json<Value>, ApiError> {
    let row = if let Some(row) = state
        .native_sdks
        .receipt(&q.uid)
        .or_else(|| state.codex_sdk.as_ref()?.pending_session(&q.uid))
    {
        row
    } else {
        state
            .reader
            .run(move |s| {
                let rows = s.list(true)?;
                rows["sessions"]
                    .as_array()
                    .and_then(|rows| rows.iter().find(|r| r["uid"] == q.uid))
                    .cloned()
                    .ok_or_else(|| crate::sessions::SessionError {
                        status: 404,
                        message: "父会话不存在".into(),
                    })
            })
            .await?
    };
    let source = row["source"].as_str().filter(|s| !s.is_empty());
    let sid = row["sid"].as_str().filter(|s| !s.is_empty());
    match (source, sid) {
        (Some(source), Some(sid)) => Ok(Json(json!({"source":source,"sid":sid}))),
        _ => Err(ApiError::new(
            StatusCode::CONFLICT,
            "launch_parent_missing",
            "无法确认父会话原生身份",
        )),
    }
}

pub(super) async fn caller(
    State(state): State<AppState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    hub: Option<Extension<AuthenticatedHub>>,
) -> Result<Json<Value>, ApiError> {
    if hub.is_some() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "caller_not_local",
            "调用端身份需要在本地节点查询",
        ));
    }
    let mut result = json!({"node_id":state.local_node_id.as_deref()});
    if let Some(Initiator::Resolved { parent, identities }) =
        sdk_spawn::capture(&state, peer.map(|Extension(ConnectInfo(p))| p)).await?
    {
        if parent.node_id.is_none()
            && let Some((_, uid)) = identities
                .iter()
                .find(|((s, id), _)| s == &parent.source && id == &parent.sid)
        {
            result["uid"] = json!(uid);
        }
        result["parent"] = json!(parent);
    }
    Ok(Json(result))
}

#[derive(Default, Deserialize)]
pub(crate) struct Selection {
    launch_parent_uid: Option<String>,
    remote_launch_parent: Option<NestParent>,
    #[serde(default)]
    no_parent: bool,
}
impl Selection {
    pub(super) async fn resolve(
        self,
        state: &AppState,
        hub: bool,
    ) -> Result<Option<crate::metadata::LaunchParent>, ApiError> {
        if self.no_parent
            && (self.launch_parent_uid.is_some() || self.remote_launch_parent.is_some())
        {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "launch_parent_conflict",
                "--no-parent 与指定父会话不能同时使用",
            ));
        }
        let parent = if let Some(parent) = self.remote_launch_parent {
            if !hub {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "launch_parent_hub",
                    "跨机父身份必须由 Hub 解析",
                ));
            }
            Some(parent)
        } else if let Some(uid) = self.launch_parent_uid {
            let Json(row) = identity(State(state.clone()), Query(Identity { uid })).await?;
            Some(serde_json::from_value(row).map_err(|e| {
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "invalid_identity",
                    e.to_string(),
                )
            })?)
        } else if self.no_parent {
            None
        } else {
            return Ok(None);
        };
        Ok(Some(crate::metadata::LaunchParent { parent }))
    }
}
