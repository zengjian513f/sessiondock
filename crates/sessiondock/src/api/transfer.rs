//! Browser-facing clone orchestration. Paths and identity maps never come from
//! the browser; the operation journal owns both between plan and confirmation.
pub mod fence;
pub mod scp;

use crate::{
    sessions::SessionSnapshot,
    state::AppState,
    transfer::{
        TransferError,
        service::{Operation, TransferService},
    },
    trash::RunState,
};
use axum::{
    Extension, Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

fn failure(error: TransferError) -> Response {
    let status = match error.code.as_str() {
        "move_io" | "move_native_database" => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::CONFLICT,
    };
    (
        status,
        Json(json!({"code":error.code,"error":error.message})),
    )
        .into_response()
}
fn service(state: &AppState) -> Result<Arc<TransferService>, Box<Response>> {
    if let Some(service) = &state.transfer {
        service.store().seed_inventory(&state.reader.store);
    }
    state.transfer.clone().ok_or_else(|| {
        Box::new(failure(TransferError::new(
            "move_group_unsupported",
            "此节点未启用会话迁移",
        )))
    })
}
/// Migration owns physical members, including agents hidden inside a sidebar
/// row. Never use the top-level list as the set of possible native writers.
fn member_rows(
    group: &crate::transfer::group::Group,
    snapshot: &SessionSnapshot,
    uid_for: impl Fn(&crate::transfer::group::Member) -> Result<String, TransferError>,
) -> Result<Vec<Value>, TransferError> {
    let mut rows = std::collections::HashMap::new();
    for row in snapshot.list["sessions"].as_array().into_iter().flatten() {
        if let Some(uid) = row["uid"].as_str() {
            rows.entry(uid).or_insert(row);
        }
    }
    let index = snapshot.index();
    let entries: std::collections::HashMap<_, _> = index
        .candidates()
        .map(|entry| (entry.uid.as_str(), entry))
        .collect();
    group
        .members
        .iter()
        .map(|member| {
            let uid = uid_for(member)?;
            if let Some(row) = rows.get(uid.as_str()).copied() {
                return Ok(row.clone());
            }
            let mut row = json!({"uid":uid,"sid":member.sid,"source":member.source,
            "path":member.path,"cwd":member.cwd,"title":member.title});
            if let Some(entry) = entries.get(uid.as_str()) {
                row["sid"] = json!(entry.summary.sid);
                row["path"] = json!(entry.path);
                row["created"] = json!(entry.summary.created);
                row["forked_from_id"] = json!(entry.summary.forked_from_id);
            }
            Ok(row)
        })
        .collect()
}

async fn stopped(
    state: &AppState,
    op: &Operation,
    snapshot: Option<SessionSnapshot>,
) -> Result<SessionSnapshot, Box<Response>> {
    let started = std::time::Instant::now();
    let service = service(state)?;
    // The transfer inventory was already used for planning/rechecks. Keep its
    // verified catalog, instead of building a second cold reader inventory.
    let snapshot = match snapshot {
        Some(snapshot) => snapshot,
        None => tokio::task::spawn_blocking(move || service.inventory_snapshot())
            .await
            .map_err(|error| Box::new(failure(TransferError::new("move_io", error.to_string()))))?
            .map_err(|error| Box::new(failure(error)))?,
    };
    let indexed = started.elapsed();
    let catalog = snapshot.native_catalog();
    let mut rows = member_rows(op.group(), &snapshot, |member| {
        if op.incoming_digest.is_some() {
            match (&state.transfer, &op.staged) {
                (Some(service), Some(staged)) => service.member_target_uid(op, member, staged),
                _ => Ok(member.uid.clone()),
            }
        } else {
            Ok(member.uid.clone())
        }
    })
    .map_err(|error| Box::new(failure(error)))?;
    if op.incoming_digest.is_some() && crate::transfer::droid::has_snapshots(op) {
        for entry in snapshot
            .index()
            .candidates()
            .filter(|entry| entry.source == "droid")
        {
            if !rows.iter().any(|row| row["uid"] == entry.uid) {
                rows.push(json!({"uid":entry.uid,"sid":entry.summary.sid,"source":"droid","path":entry.path,"cwd":entry.summary.cwd,"title":entry.summary.title}));
            }
        }
    }
    let live = super::trash::observe_liveness(state, &rows, &catalog)
        .await
        .map_err(|error| Box::new(error.into_response()))?;
    crate::log::info(
        "transfer.stopped_check",
        serde_json::json!({"inventory_ms": indexed.as_millis(),
            "runtime_ms": started.elapsed().saturating_sub(indexed).as_millis()}),
    );
    for row in &rows {
        let uid = row["uid"].as_str().unwrap_or_default();
        let title = row["title"].as_str().unwrap_or_default();
        if let RunState::Running(evidence) = live.state(uid) {
            let message = if evidence == "sdk_thread" && row["source"] == "codex" {
                format!(
                    "Codex 原生线程尚未卸载，仍可能写入历史：{title}。停止 SDK 模式只会中断当前工作并取消本连接的订阅，不代表原生线程已卸载。请等待卸载，或关闭仍连接此会话的其他客户端后重试。"
                )
            } else {
                format!("会话仍在运行：{title}")
            };
            crate::log::info(
                "transfer.blocked_by_writer",
                json!({"uid": uid, "sid": row["sid"].as_str(),
                    "evidence": evidence, "operation_id": op.id}),
            );
            return Err(Box::new(failure(TransferError::new(
                "move_session_running",
                message,
            ))));
        }
    }
    Ok(snapshot)
}
#[derive(Deserialize)]
pub struct PlanRequest {
    uid: String,
    #[serde(default)]
    selected_uids: Option<std::collections::BTreeSet<String>>,
    #[serde(default)]
    target_node: Option<String>,
    #[serde(default)]
    new_ids: Option<bool>,
    #[serde(default)]
    mode: Option<String>,
}
#[derive(Deserialize)]
pub struct TreeRequest {
    uid: String,
    #[serde(default)]
    related_uids: Option<Vec<String>>,
}

pub async fn tree(
    State(state): State<AppState>,
    hub: Option<Extension<super::node_auth::AuthenticatedHub>>,
    Json(body): Json<TreeRequest>,
) -> Response {
    let service = match service(&state) {
        Ok(service) => service,
        Err(error) => return *error,
    };
    let related = hub.and(body.related_uids);
    let (mut tree, group, snapshot) = match tokio::task::spawn_blocking(move || {
        let snapshot = service.inventory_snapshot()?;
        let group =
            service.groups_in(&body.uid, related.as_deref().unwrap_or_default(), &snapshot)?;
        let mut tree = service.selection_tree(&group, &snapshot);
        if related.is_some() {
            tree["supplemented"] = true.into();
        }
        Ok::<_, TransferError>((tree, group, snapshot))
    })
    .await
    {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => return failure(error),
        Err(error) => return failure(TransferError::new("move_io", error.to_string())),
    };
    let rows = match member_rows(&group, &snapshot, |member| Ok(member.uid.clone())) {
        Ok(rows) => rows,
        Err(error) => return failure(error),
    };
    let live = match super::trash::observe_liveness(&state, &rows, &snapshot.native_catalog()).await
    {
        Ok(live) => live,
        Err(error) => return error.into_response(),
    };
    let frozen = state
        .transfer
        .as_ref()
        .map(|s| s.frozen_uids())
        .unwrap_or_default();
    if let Some(members) = tree["sessions"].as_array_mut() {
        for member in members
            .iter_mut()
            .filter(|member| member["selectable"] == true)
        {
            if member["uid"]
                .as_str()
                .is_some_and(|uid| frozen.contains(uid))
            {
                member["selectable"] = json!(false);
                member["disabled_reason"] = json!("会话正在迁移，已冻结修改操作");
                continue;
            }
            if let RunState::Running(evidence) =
                live.state(member["uid"].as_str().unwrap_or_default())
            {
                member["selectable"] = json!(false);
                member["disabled_reason"] =
                    json!(if evidence == "sdk_thread" && member["source"] == "codex" {
                        "Codex 原生线程尚未卸载，请等待卸载后重试"
                    } else {
                        "会话正在运行，请先停止"
                    });
            }
        }
        let unavailable: std::collections::HashSet<_> = members
            .iter()
            .filter(|member| member["selectable"] == false)
            .filter_map(|member| member["uid"].as_str().map(str::to_owned))
            .collect();
        for member in members
            .iter_mut()
            .filter(|member| member["selectable"] == true)
        {
            if member["required_uids"].as_array().is_some_and(|uids| {
                uids.iter()
                    .any(|uid| uid.as_str().is_some_and(|uid| unavailable.contains(uid)))
            }) {
                member["selectable"] = json!(false);
                member["disabled_reason"] = json!("原生历史依赖当前不可迁移");
            }
        }
    }
    Json(tree).into_response()
}
#[derive(Deserialize)]
pub struct ExecuteRequest {
    uid: String,
    operation_id: String,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    new_ids: Option<bool>,
}
pub async fn plan(State(state): State<AppState>, Json(body): Json<PlanRequest>) -> Response {
    let service = match service(&state) {
        Ok(s) => s,
        Err(e) => return *e,
    };
    let _guard = service.session_guard(&body.uid).await;
    let copy = service.clone();
    let selected = body.uid;
    if body.mode.as_deref().is_some_and(|mode| mode != "move") || body.new_ids == Some(true) {
        return failure(TransferError::new(
            "move_format",
            "迁移仅支持移动并保留原生 ID",
        ));
    }
    let source_node = state
        .local_node_id
        .as_deref()
        .unwrap_or_default()
        .to_owned();
    let target_node = body.target_node.clone().unwrap_or_default();
    if !crate::hub::identity::is_node_id(&target_node) || target_node == source_node {
        return failure(TransferError::new(
            "move_node_unavailable",
            "请选择另一台目标机器",
        ));
    }
    if state.trash.is_none() {
        return failure(TransferError::new(
            "move_group_unsupported",
            "源机器未配置回收站",
        ));
    }
    let (op, snapshot) = match tokio::task::spawn_blocking(move || {
        let _work = copy.progress.enter(&format!("planning:{selected}"));
        let snapshot = copy.inventory_snapshot()?;
        let group = copy.group_in(&selected, &snapshot)?;
        let uids = body.selected_uids.unwrap_or_else(|| {
            group
                .members
                .iter()
                .filter(|member| crate::transfer::selection::supported(member))
                .map(|member| member.uid.clone())
                .collect()
        });
        let op = copy.plan_selection(
            &selected,
            &snapshot,
            crate::transfer::selection::Selection {
                uids,
                source_node,
                target_node,
            },
        )?;
        Ok((op, snapshot))
    })
    .await
    {
        Ok(Ok(op)) => op,
        Ok(Err(e)) => return failure(e),
        Err(e) => return failure(TransferError::new("move_io", e.to_string())),
    };
    if let Err(e) = stopped(&state, &op, Some(snapshot)).await {
        return *e;
    }
    Json(TransferService::public(&op)).into_response()
}

pub async fn clone_progress(
    State(state): State<AppState>,
    Json(body): Json<ExecuteRequest>,
) -> Response {
    let service = match service(&state) {
        Ok(s) => s,
        Err(e) => return *e,
    };
    if body.operation_id.is_empty() {
        return Json(json!({"phase":"planning", "work":service.progress.snapshot(&format!("planning:{}", body.uid))})).into_response();
    }
    match service.progress_status(&body.operation_id) {
        Ok(op) if op["uid"] == body.uid && op["incoming"] == false => {
            if !matches!(
                op["phase"].as_str(),
                Some("complete" | "aborted" | "exported" | "retired")
            ) {
                service.touch(&body.operation_id);
            }
            Json(op).into_response()
        }
        Ok(_) => failure(TransferError::new(
            "move_plan_stale",
            "迁移清单与所选会话不一致",
        )),
        Err(e) => failure(e),
    }
}

/// Browser cancellation for a same-node copy or an unconfirmed preview.
pub async fn cancel_clone(
    State(state): State<AppState>,
    Json(body): Json<ExecuteRequest>,
) -> Response {
    let service = match service(&state) {
        Ok(s) => s,
        Err(e) => return *e,
    };
    let op = match service.load(&body.operation_id) {
        Ok(op) if op.uid == body.uid && op.incoming_digest.is_none() => op,
        Ok(_) => {
            return failure(TransferError::new(
                "move_plan_stale",
                "迁移清单与所选会话不一致",
            ));
        }
        Err(e) => return failure(e),
    };
    service.interrupts.cancel(&op.id);
    let guard = match service.operation_guard(&op.id).await {
        Ok(v) => v,
        Err(e) => return failure(e),
    };
    let result = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        if op.moving {
            service.abort_source(&op.id, false, None)?;
            service.abort_source(&op.id, true, None)
        } else {
            service.abort_local(&op.id)
        }
    })
    .await;
    match result {
        Ok(Ok(op)) => Json(TransferService::public(&op)).into_response(),
        Ok(Err(e)) => failure(e),
        Err(e) => failure(TransferError::new("move_io", e.to_string())),
    }
}

pub async fn abort_move(State(state): State<AppState>, Json(body): Json<AbortRequest>) -> Response {
    let service = match service(&state) {
        Ok(s) => s,
        Err(e) => return *e,
    };
    let guard = match service.operation_guard(&body.operation_id).await {
        Ok(guard) => guard,
        Err(e) => return failure(e),
    };
    if body.step == "target" {
        let op = match service.load(&body.operation_id) {
            Ok(op) => op,
            Err(e) => return failure(e),
        };
        if op.phase != "complete"
            && let Err(e) = stopped(&state, &op, None).await
        {
            return *e;
        }
    }
    // Compensation and its gate survive a disconnected Hub request.
    let result = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        match body.step.as_str() {
            "source" => service.abort_source(&body.operation_id, false, None),
            "target" => service.abort_target(&body.operation_id),
            "local" => service.abort_local(&body.operation_id),
            "finish" => service.abort_source(&body.operation_id, true, None),
            _ => Err(TransferError::new("move_format", "未知的撤回步骤")),
        }
    })
    .await;
    match result {
        Ok(Ok(op)) => {
            state.reader.store.invalidate_inventory();
            Json(TransferService::public(&op)).into_response()
        }
        Ok(Err(e)) => failure(e),
        Err(e) => failure(TransferError::new("move_io", e.to_string())),
    }
}
#[derive(Deserialize)]
pub struct AbortRequest {
    operation_id: String,
    step: String,
}

pub async fn switch_source(
    State(state): State<AppState>,
    Json(body): Json<TransferId>,
) -> Response {
    let service = match service(&state) {
        Ok(s) => s,
        Err(e) => return *e,
    };
    let guard = match service.operation_guard(&body.operation_id).await {
        Ok(guard) => guard,
        Err(e) => return failure(e),
    };
    let op = match service.load(&body.operation_id) {
        Ok(op) => op,
        Err(e) => return failure(e),
    };
    let snapshot = match stopped(&state, &op, None).await {
        Ok(snapshot) => snapshot,
        Err(e) => return *e,
    };
    match tokio::task::spawn_blocking(move || {
        let _guard = guard;
        service.switch_source(&body.operation_id, &snapshot)
    })
    .await
    {
        Ok(Ok(op)) => Json(TransferService::public(&op)).into_response(),
        Ok(Err(e)) => failure(e),
        Err(e) => failure(TransferError::new("move_io", e.to_string())),
    }
}
pub async fn activate_target(
    State(state): State<AppState>,
    Json(body): Json<TransferId>,
) -> Response {
    let service = match service(&state) {
        Ok(s) => s,
        Err(e) => return *e,
    };
    let guard = match service.operation_guard(&body.operation_id).await {
        Ok(guard) => guard,
        Err(e) => return failure(e),
    };
    match tokio::task::spawn_blocking(move || {
        let _guard = guard;
        service.activate_target(&body.operation_id)
    })
    .await
    {
        Ok(Ok(op)) => Json(TransferService::public(&op)).into_response(),
        Ok(Err(e)) => failure(e),
        Err(e) => failure(TransferError::new("move_io", e.to_string())),
    }
}
pub async fn retire_source(
    State(state): State<AppState>,
    Json(body): Json<TransferId>,
) -> Response {
    let service = match service(&state) {
        Ok(s) => s,
        Err(e) => return *e,
    };
    let Some(trash) = state.trash.clone() else {
        return failure(TransferError::new(
            "move_group_unsupported",
            "源机器未配置回收站",
        ));
    };
    let guard = match service.operation_guard(&body.operation_id).await {
        Ok(guard) => guard,
        Err(e) => return failure(e),
    };
    let op = match service.load(&body.operation_id) {
        Ok(op) => op,
        Err(e) => return failure(e),
    };
    // A late retry must not clean receipts or drafts created after this group
    // returned to the source under a newer operation.
    if op.phase == "retired" && op.moving && op.incoming_digest.is_none() {
        return Json(TransferService::public(&op)).into_response();
    }
    let snapshot = match stopped(&state, &op, None).await {
        Ok(snapshot) => snapshot,
        Err(e) => return *e,
    };
    // Keep both the journal gate and asynchronous receipt cleanup alive if
    // the Hub disconnects while source retirement is in flight.
    let task = tokio::spawn(async move {
        let _guard = guard;
        let copy = service.clone();
        let mut op = tokio::task::spawn_blocking(move || {
            copy.retire_source(&body.operation_id, trash.directory(), &snapshot)
        })
        .await
        .map_err(|e| TransferError::new("move_io", e.to_string()))??;
        for member in op.group().members.iter().filter(|m| m.source == "agy") {
            state
                .native_sdks
                .retire_agy(&member.uid, &member.sid)
                .await
                .map_err(|e| TransferError::new("move_cleanup", e))?;
        }
        let mut retired_launches = std::collections::HashSet::new();
        if let Some(lifecycle) = &state.lifecycle {
            let aliases = if let Some(conversations) = &state.conversations {
                let store = conversations.store.clone();
                let uids: Vec<_> = op.group().members.iter().map(|m| m.uid.clone()).collect();
                tokio::task::spawn_blocking(move || {
                    uids.iter()
                        .flat_map(|uid| store.launch_records_for(uid))
                        .collect::<std::collections::HashSet<_>>()
                })
                .await
                .map_err(|e| TransferError::new("move_cleanup", e.to_string()))?
            } else {
                Default::default()
            };
            let records = lifecycle
                .list(0, usize::MAX)
                .await
                .map_err(|e| TransferError::new("move_cleanup", e.to_string()))?;
            for record in records {
                use crate::lifecycle::model::{BindingState, Source};
                let belongs = op.group().members.iter().any(|m| {
                    record.declared_uid() == Some(m.uid.as_str())
                        || (matches!(
                            (record.spec().source(), m.source.as_str()),
                            (Source::Codex, "codex")
                                | (Source::Claude, "claude")
                                | (Source::Grok, "grok")
                                | (Source::Droid, "droid")
                                | (Source::Agy, "agy")
                        ) && (record.declared_sid() == Some(m.sid.as_str())
                            || record.session_id() == Some(m.sid.as_str())))
                        || record.binding().is_some_and(|binding| {
                            binding.state() == BindingState::Confirmed
                                && binding.spec().uid() == m.uid
                        })
                }) || aliases.contains(record.record_id());
                if belongs && record.discardable() {
                    if !record.discarded() {
                        lifecycle
                            .discard(
                                record.record_id().to_owned(),
                                record.instance_id().to_owned(),
                            )
                            .await
                            .map_err(|e| TransferError::new("move_cleanup", e.to_string()))?;
                    }
                    // Discard can have succeeded before draft cleanup failed.
                    // Retry that cleanup even for an already discarded receipt.
                    retired_launches.insert(record.record_id().to_owned());
                }
            }
        }
        if let Some(conversations) = &state.conversations {
            let store = conversations.store.clone();
            let uids = op.group().members.iter().map(|m| m.uid.clone()).collect();
            tokio::task::spawn_blocking(move || {
                store.retire_drafts_and_launches(&uids, &retired_launches)
            })
            .await
            .map_err(|e| TransferError::new("move_io", e.to_string()))?
            .map_err(|e| TransferError::new("move_cleanup", e.message))?;
        } else if let Some(metadata) = &state.metadata {
            // Drafts may outlive a temporarily disabled terminal subsystem.
            let directory = metadata.directory().join("conversations");
            let uids = op.group().members.iter().map(|m| m.uid.clone()).collect();
            tokio::task::spawn_blocking(move || {
                if directory.is_dir() {
                    crate::conversation::store::Store::open(&directory)?.retire_drafts(&uids)?;
                }
                Ok::<_, crate::delivery::target::Failure>(())
            })
            .await
            .map_err(|e| TransferError::new("move_io", e.to_string()))?
            .map_err(|e| TransferError::new("move_cleanup", e.message))?;
        }
        op = service.finish_retirement(op)?;
        state.reader.store.invalidate_inventory();
        Ok::<_, TransferError>(op)
    });
    match task.await {
        Ok(Ok(op)) => Json(TransferService::public(&op)).into_response(),
        Ok(Err(e)) => failure(e),
        Err(e) => failure(TransferError::new("move_io", e.to_string())),
    }
}
async fn confirm_mode(
    state: &AppState,
    service: &Arc<TransferService>,
    id: &str,
    uid: Option<&str>,
    mode: Option<&str>,
    new_ids: Option<bool>,
) -> Result<(), Box<Response>> {
    let Some(mode) = mode else {
        return Ok(());
    };
    if mode == "move" && state.trash.is_none() {
        return Err(Box::new(failure(TransferError::new(
            "move_group_unsupported",
            "源机器未配置回收站",
        ))));
    }
    let (Some(uid), Some(new_ids)) = (uid, new_ids) else {
        return Err(Box::new(failure(TransferError::new(
            "move_format",
            "确认选项缺少会话或身份选择",
        ))));
    };
    let (service, id, uid, mode) = (
        service.clone(),
        id.to_owned(),
        uid.to_owned(),
        mode.to_owned(),
    );
    tokio::task::spawn_blocking(move || service.confirm_mode(&uid, &id, new_ids, &mode))
        .await
        .map_err(|e| Box::new(failure(TransferError::new("move_io", e.to_string()))))?
        .map_err(|e| Box::new(failure(e)))?;
    Ok(())
}

pub async fn execute(State(state): State<AppState>, Json(body): Json<ExecuteRequest>) -> Response {
    let service = match service(&state) {
        Ok(s) => s,
        Err(e) => return *e,
    };
    let guard = match service.operation_guard(&body.operation_id).await {
        Ok(guard) => guard,
        Err(e) => return failure(e),
    };
    if let Err(e) = confirm_mode(
        &state,
        &service,
        &body.operation_id,
        Some(&body.uid),
        body.mode.as_deref(),
        body.new_ids,
    )
    .await
    {
        return *e;
    }
    let op = match service.load(&body.operation_id) {
        Ok(op) if op.uid == body.uid => op,
        Ok(_) => {
            return failure(TransferError::new(
                "move_plan_stale",
                "迁移清单与所选会话不一致",
            ));
        }
        Err(e) => return failure(e),
    };
    let snapshot = if op.phase != "complete" {
        match stopped(&state, &op, None).await {
            Ok(snapshot) => Some(snapshot),
            Err(e) => return *e,
        }
    } else {
        None
    };
    // The transaction and gate outlive a cancelled HTTP request.
    let result = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        service.execute(op, snapshot.as_ref())
    })
    .await;
    match result {
        Ok(Ok(op)) => {
            state.reader.store.invalidate_inventory();
            Json(TransferService::public(&op)).into_response()
        }
        Ok(Err(e)) => failure(e),
        Err(e) => failure(TransferError::new("move_io", e.to_string())),
    }
}

#[derive(Deserialize)]
pub struct TransferId {
    #[serde(default)]
    reset: bool,
    operation_id: String,
    #[serde(default)]
    completed: bool,
    #[serde(default)]
    reserve: bool,
    #[serde(default)]
    uid: Option<String>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    new_ids: Option<bool>,
}

async fn prepare_archive(
    state: &AppState,
    operation_id: String,
) -> Result<crate::transfer::transport::Archive, Box<Response>> {
    let service = match service(state) {
        Ok(s) => s,
        Err(e) => return Err(e),
    };
    let _guard = match service.operation_guard(&operation_id).await {
        Ok(guard) => guard,
        Err(e) => return Err(Box::new(failure(e))),
    };
    let copy = service.clone();
    let (op, snapshot) =
        match tokio::task::spawn_blocking(move || copy.reserve_export(&operation_id)).await {
            Ok(Ok(op)) => op,
            Ok(Err(e)) => return Err(Box::new(failure(e))),
            Err(e) => {
                return Err(Box::new(failure(TransferError::new(
                    "move_io",
                    e.to_string(),
                ))));
            }
        };
    if let Err(error) = stopped(state, &op, Some(snapshot)).await {
        let _ = service.release_export(&op.id, false);
        return Err(error);
    }
    let name = match crate::transfer::codex::uuid() {
        Ok(v) => v,
        Err(e) => return Err(Box::new(failure(e))),
    };
    let path = service
        .directory
        .join(&op.id)
        .join(format!("export-{name}.tar"));
    let copy = service.clone();
    let copy_op = op.clone();
    let copy_path = path.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _scope = crate::transfer::coordination::Scope::enter(copy.interrupts.flag(&copy_op.id));
        copy.export_bundle(&copy_op, &copy_path)
    })
    .await;
    let snapshot = match result {
        Ok(Ok((_, snapshot))) => snapshot,
        Ok(Err(e)) => {
            let _ = service.release_export(&op.id, false);
            return Err(Box::new(failure(e)));
        }
        Err(e) => {
            let _ = service.release_export(&op.id, false);
            return Err(Box::new(failure(TransferError::new(
                "move_io",
                e.to_string(),
            ))));
        }
    };
    if let Err(error) = stopped(state, &op, Some(snapshot)).await {
        let _ = service.release_export(&op.id, false);
        let _ = std::fs::remove_file(&path);
        return Err(error);
    }
    let file = match std::fs::File::open(&path) {
        Ok(v) => v,
        Err(e) => return Err(Box::new(failure(e.into()))),
    };
    let length = match file.metadata() {
        Ok(v) => v.len(),
        Err(e) => return Err(Box::new(failure(e.into()))),
    };
    Ok(crate::transfer::transport::Archive {
        operation_id: op.id,
        path: std::path::absolute(path).map_err(|e| Box::new(failure(e.into())))?,
        bytes: length,
    })
}

/// These routes are mounted only on the authenticated node listener.
pub async fn export_bundle(
    State(state): State<AppState>,
    Json(body): Json<TransferId>,
) -> Response {
    let archive = match prepare_archive(&state, body.operation_id).await {
        Ok(archive) => archive,
        Err(error) => return *error,
    };
    let path = archive.path;
    let length = archive.bytes;
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) => return failure(error.into()),
    };
    let (sender, mut receiver) =
        tokio::sync::mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(4);
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut file = file;
        loop {
            let mut bytes = vec![0; 65536];
            match file.read(&mut bytes) {
                Ok(0) => break,
                Ok(n) => {
                    bytes.truncate(n);
                    if sender.blocking_send(Ok(bytes.into())).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = sender.blocking_send(Err(e));
                    break;
                }
            }
        }
        let _ = std::fs::remove_file(path);
    });
    let stream = async_stream::stream! {while let Some(chunk)=receiver.recv().await {yield chunk;}};
    (
        [
            (
                axum::http::header::CONTENT_TYPE,
                "application/x-tar".to_owned(),
            ),
            (axum::http::header::CONTENT_LENGTH, length.to_string()),
        ],
        axum::body::Body::from_stream(stream),
    )
        .into_response()
}

struct ChannelReader {
    receiver: tokio::sync::mpsc::Receiver<Result<axum::body::Bytes, String>>,
    current: std::io::Cursor<axum::body::Bytes>,
}
impl std::io::Read for ChannelReader {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        loop {
            let n = std::io::Read::read(&mut self.current, output)?;
            if n != 0 {
                return Ok(n);
            }
            crate::transfer::coordination::check().map_err(std::io::Error::other)?;
            let next = tokio::runtime::Handle::current().block_on(tokio::time::timeout(
                std::time::Duration::from_millis(100),
                self.receiver.recv(),
            ));
            match next {
                Ok(Some(Ok(bytes))) => self.current = std::io::Cursor::new(bytes),
                Ok(Some(Err(e))) => return Err(std::io::Error::other(e)),
                Ok(None) => return Ok(0),
                Err(_) => continue,
            }
        }
    }
}
pub async fn receive_bundle(State(state): State<AppState>, body: axum::body::Body) -> Response {
    use futures_util::StreamExt;
    let service = match service(&state) {
        Ok(s) => s,
        Err(e) => return *e,
    };
    let (sender, receiver) = tokio::sync::mpsc::channel(4);
    let mut worker = tokio::task::spawn_blocking(move || {
        service.receive_bundle(ChannelReader {
            receiver,
            current: std::io::Cursor::new(axum::body::Bytes::new()),
        })
    });
    let mut stream = body.into_data_stream();
    let finished = loop {
        tokio::select! {
            result = &mut worker => break Some(result),
            chunk = stream.next() => match chunk {
                Some(chunk) => if sender.send(chunk.map_err(|e| e.to_string())).await.is_err() { break None; },
                None => break None,
            }
        }
    };
    drop(sender);
    let result = match finished {
        Some(result) => result,
        None => worker.await,
    };
    match result {
        Ok(Ok(op)) => Json(TransferService::public(&op)).into_response(),
        Ok(Err(e)) => failure(e),
        Err(e) => failure(TransferError::new("move_io", e.to_string())),
    }
}
pub async fn release_export(
    State(state): State<AppState>,
    Json(body): Json<TransferId>,
) -> Response {
    let service = match service(&state) {
        Ok(s) => s,
        Err(e) => return *e,
    };
    let guard = match service.operation_guard(&body.operation_id).await {
        Ok(guard) => guard,
        Err(e) => return failure(e),
    };
    let result = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        service.release_export(&body.operation_id, body.completed)
    })
    .await;
    match result {
        Ok(Ok(op)) => Json(TransferService::public(&op)).into_response(),
        Ok(Err(e)) => failure(e),
        Err(e) => failure(TransferError::new("move_io", e.to_string())),
    }
}

pub async fn reserve_export(
    State(state): State<AppState>,
    Json(body): Json<TransferId>,
) -> Response {
    let service = match service(&state) {
        Ok(s) => s,
        Err(e) => return *e,
    };
    let _guard = match service.operation_guard(&body.operation_id).await {
        Ok(guard) => guard,
        Err(e) => return failure(e),
    };
    let copy = service.clone();
    let result = tokio::task::spawn_blocking(move || copy.reserve_export(&body.operation_id)).await;
    match result {
        Ok(Ok((op, snapshot))) => {
            if let Err(error) = stopped(&state, &op, Some(snapshot)).await {
                let _ = service.release_export(&op.id, false);
                return *error;
            }
            Json(TransferService::public(&op)).into_response()
        }
        Ok(Err(e)) => failure(e),
        Err(e) => failure(TransferError::new("move_io", e.to_string())),
    }
}
/// Private foreground telemetry also works before the incoming journal exists.
pub async fn transfer_work(
    State(state): State<AppState>,
    Json(body): Json<TransferId>,
) -> Response {
    let service = match service(&state) {
        Ok(s) => s,
        Err(e) => return *e,
    };
    let mut value = service
        .progress_status(&body.operation_id)
        .unwrap_or_else(|_| json!({}));
    value["work"] = service.progress.snapshot(&body.operation_id);
    Json(value).into_response()
}
pub async fn transfer_status(
    State(state): State<AppState>,
    Json(body): Json<TransferId>,
) -> Response {
    let service = match service(&state) {
        Ok(s) => s,
        Err(e) => return *e,
    };
    match service.load(&body.operation_id) {
        Ok(op) => {
            let mut public = TransferService::public(&op);
            public["incoming"] = op.incoming_digest.is_some().into();
            Json(public).into_response()
        }
        Err(e) if e.code == "move_io" => (
            StatusCode::NOT_FOUND,
            Json(json!({"code":"move_plan_stale","error":"迁移操作不存在"})),
        )
            .into_response(),
        Err(e) => failure(e),
    }
}

pub async fn bundle_manifest(
    State(state): State<AppState>,
    Json(body): Json<TransferId>,
) -> Response {
    let service = match service(&state) {
        Ok(s) => s,
        Err(e) => return *e,
    };
    let guard = match service.operation_guard(&body.operation_id).await {
        Ok(guard) => guard,
        Err(e) => return failure(e),
    };
    let reserved = if body.reserve {
        let copy = service.clone();
        let id = body.operation_id.clone();
        match tokio::task::spawn_blocking(move || copy.reserve_export(&id)).await {
            Ok(Ok((op, snapshot))) => {
                if let Err(e) = stopped(&state, &op, Some(snapshot)).await {
                    let _ = service.release_export(&op.id, false);
                    return *e;
                }
                Some(op)
            }
            Ok(Err(e)) => return failure(e),
            Err(e) => return failure(TransferError::new("move_io", e.to_string())),
        }
    } else {
        None
    };
    let result = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        let _work = service.progress.enter(&body.operation_id);
        let _scope = crate::transfer::coordination::Scope::enter(
            service.interrupts.flag(&body.operation_id),
        );
        crate::transfer::coordination::check()?;
        if let Some(op) = reserved {
            service.build_manifest(&op, false)
        } else {
            service.bundle_manifest(&service.load(&body.operation_id)?)
        }
    })
    .await;
    match result {
        Ok(Ok(manifest)) => Json(manifest).into_response(),
        Ok(Err(e)) => failure(e),
        Err(e) => failure(TransferError::new("move_io", e.to_string())),
    }
}
pub async fn check_bundle(
    State(state): State<AppState>,
    Json(manifest): Json<crate::transfer::bundle::Manifest>,
) -> Response {
    let service = match service(&state) {
        Ok(s) => s,
        Err(e) => return *e,
    };
    let guard = service
        .locks
        .acquire(service.operation_keys(&manifest.operation))
        .await;
    if crate::transfer::droid::has_snapshots(&manifest.operation)
        || manifest
            .operation
            .group()
            .members
            .iter()
            .any(|m| m.source == "agy")
    {
        let mut incoming = manifest.operation.clone();
        incoming.incoming_digest = Some(String::new());
        if let Err(error) = stopped(&state, &incoming, None).await {
            return *error;
        }
    }
    let result = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        let _work = service.progress.enter(&manifest.operation.id);
        let _scope = crate::transfer::coordination::Scope::enter(
            service.interrupts.flag(&manifest.operation.id),
        );
        crate::transfer::coordination::check()?;
        service.validate_bundle(&manifest)?;
        service.verify_environment(&manifest)?;
        // Preserved identities require the incoming history bytes to prove
        // a prefix; execute performs that proof before publishing any file.
        if manifest.operation.new_ids() {
            crate::transfer::native::preflight_copy(
                manifest.operation.rewritten.as_ref().unwrap(),
                false,
            )?;
        }
        Ok::<_, TransferError>(())
    })
    .await;
    match result {
        Ok(Ok(())) => {
            Json(json!({"ready":true,"move_handoff":true,"scp_transfer":true,"selected_move":true}))
                .into_response()
        }
        Ok(Err(e)) => failure(e),
        Err(e) => failure(TransferError::new("move_io", e.to_string())),
    }
}

/// Signal a preparatory worker without waiting for its session locks.
pub async fn interrupt(State(state): State<AppState>, Json(body): Json<TransferId>) -> Response {
    let service = match service(&state) {
        Ok(s) => s,
        Err(e) => return *e,
    };
    if body.reset && body.mode.is_some() {
        let _guard = match service.operation_guard(&body.operation_id).await {
            Ok(guard) => guard,
            Err(e) => return failure(e),
        };
        if let Err(e) = confirm_mode(
            &state,
            &service,
            &body.operation_id,
            body.uid.as_deref(),
            body.mode.as_deref(),
            body.new_ids,
        )
        .await
        {
            return *e;
        }
    }
    if body.reset {
        service.interrupts.reset(&body.operation_id);
    } else {
        service.interrupts.cancel(&body.operation_id);
        // SCP must stop and remove its partial archive before compensation.
        let _guard = service
            .locks
            .acquire(vec![scp::lock_key(&body.operation_id)])
            .await;
    }
    Json(json!({"cancel_requested":true})).into_response()
}
