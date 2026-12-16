//! Session recycle-bin HTTP routes, using delete protection.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use axum::{
    Json,
    extract::{Path, Query, State, rejection::JsonRejection, rejection::QueryRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    error::ApiError,
    lifecycle::model::{BindingState, State as LaunchState},
    runtime::{ExitReceipt, RuntimeSnapshot},
    state::AppState,
    trash::{
        DeleteOutcome, Deleted, LIST_DEFAULT, Liveness, Refused, RunState, TrashError,
        TrashService, manifest::RunStateNote,
    },
};

impl From<TrashError> for ApiError {
    fn from(error: TrashError) -> Self {
        Self::new(
            StatusCode::from_u16(error.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            error.code,
            error.message,
        )
    }
}

fn configured(state: &AppState, route: &str) -> Result<Arc<TrashService>, ApiError> {
    state
        .trash
        .clone()
        .ok_or_else(|| ApiError::unavailable(route))
}

fn invalid(rejection: JsonRejection) -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        "invalid_trash_request",
        format!("请求体无效: {}", rejection.body_text()),
    )
}

fn valid_uid(uid: &str) -> bool {
    !uid.trim().is_empty()
}

/// Freeze one native snapshot (rows + verified catalog), then observe the
/// managed runtime against exactly that catalog. Without a host directory the
/// liveness is unconfigured: every session is unknown.
pub(super) async fn frozen_liveness(state: &AppState) -> Result<(Vec<Value>, Liveness), ApiError> {
    let (rows, catalog) = state
        .reader
        .run_wait(&state.shutdown, |store| {
            let snapshot = store.search_snapshot()?;
            let catalog = snapshot.native_catalog();
            let rows = snapshot.list["sessions"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            Ok((rows, catalog))
        })
        .await?;
    let liveness = observe_liveness(state, &rows, &catalog).await?;
    Ok((rows, liveness))
}

/// Fresh external and managed observations share the caller's verified native
/// snapshot. Independent process/host I/O can run concurrently.
pub(super) async fn observe_liveness(
    state: &AppState,
    rows: &[Value],
    catalog: &crate::runtime::NativeCatalog,
) -> Result<Liveness, ApiError> {
    let mut check_rows = rows.to_vec();
    let mut agent_owners: HashMap<String, String> = HashMap::new();
    let mut agent_uids: HashMap<String, String> = HashMap::new();
    let mut next_agent = 0usize;
    for row in rows {
        let Some(owner_uid) = row["uid"].as_str().filter(|uid| !uid.is_empty()) else {
            continue;
        };
        let Some(source) = row["source"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        for item in row["agent_items"].as_array().into_iter().flatten() {
            let agent_id = item["id"].as_str().unwrap_or_default();
            let agent_path = item["path"].as_str().unwrap_or_default();
            if agent_id.is_empty() && agent_path.is_empty() {
                continue;
            }
            let synthetic = format!("__agent__{next_agent}");
            next_agent += 1;
            agent_owners.insert(synthetic.clone(), owner_uid.to_owned());
            if !agent_id.is_empty() {
                agent_uids.insert(format!("{owner_uid}:{agent_id}"), owner_uid.to_owned());
            }
            if !agent_path.is_empty() {
                let derived =
                    crate::sessions::uid_for(source, std::path::Path::new(agent_path));
                agent_uids.insert(derived, owner_uid.to_owned());
            }
            check_rows.push(json!({
                "uid": synthetic,
                "source": source,
                "sid": agent_id,
                "path": agent_path,
            }));
        }
    }
    let document = json!({"sessions": check_rows});
    let managed = async {
        Ok::<_, ApiError>(if let Some(runtime) = &state.runtime {
            let _permit = state
                .runtime_probes
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| {
                    ApiError::new(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "runtime_closed",
                        "进程观察服务已关闭",
                    )
                })?;
            let receipts = exit_receipts(state).await?;
            let snapshot: RuntimeSnapshot = runtime
                .observe_with(catalog, &receipts)
                .await
                .map_err(|_| {
                    ApiError::new(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "runtime_unavailable",
                        "无法读取受管进程状态",
                    )
                })?;
            Liveness::from_runtime(Some(&snapshot))
        } else {
            Liveness::default()
        })
    };
    let (external, mut liveness) = tokio::try_join!(
        super::runtime::observe_external_all(state, &document),
        managed
    )?;
    liveness.configured = true;
    let managed_subagent_owners: Vec<(String, RunState)> = agent_uids
        .iter()
        .filter_map(|(sub_uid, owner_uid)| match liveness.states.get(sub_uid) {
            Some(state @ RunState::Running(_)) => Some((owner_uid.clone(), state.clone())),
            _ => None,
        })
        .collect();
    for (owner_uid, run_state) in managed_subagent_owners {
        liveness.states.insert(owner_uid, run_state);
    }
    for (uid, running) in external {
        if running {
            let target = agent_owners.get(&uid).cloned().unwrap_or(uid);
            liveness.states.insert(
                target,
                crate::trash::RunState::Running("native_process".into()),
            );
        }
    }
    if let Some(sdk) = &state.codex_sdk {
        let loaded = sdk.writing_threads().await;
        for row in rows {
            if row["source"] == "codex"
                && (row["sid"]
                    .as_str()
                    .is_some_and(|sid| loaded.iter().any(|id| id == sid))
                    || row["agent_items"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|item| {
                            item["id"]
                                .as_str()
                                .is_some_and(|sid| loaded.iter().any(|id| id == sid))
                        }))
            {
                liveness.states.insert(
                    row["uid"].as_str().unwrap_or_default().to_owned(),
                    RunState::Running("sdk_thread".into()),
                );
            }
        }
    }
    for uid in state.native_sdks.loaded_uids() {
        if let Some(owner_uid) = agent_uids.get(&uid) {
            liveness
                .states
                .insert(owner_uid.clone(), RunState::Running("sdk_thread".into()));
        }
        liveness
            .states
            .insert(uid, RunState::Running("sdk_thread".into()));
    }
    Ok(liveness)
}

/// Same receipt rule as `/api/live`: a confirmed lifecycle exit for one exact
/// instance. Never outranks a newer reachable instance.
async fn exit_receipts(state: &AppState) -> Result<Vec<ExitReceipt>, ApiError> {
    let Some(service) = &state.lifecycle else {
        return Ok(Vec::new());
    };
    let records = service
        .list(0, usize::MAX)
        .await
        .map_err(super::lifecycle::failure)?;
    Ok(records
        .iter()
        .filter(|record| record.state() == LaunchState::Exited)
        .filter_map(|record| {
            let binding = record.binding()?;
            (binding.state() == BindingState::Confirmed).then(|| ExitReceipt {
                uid: binding.spec().uid().to_owned(),
                host: record.host_name().to_owned(),
                instance_id: record.instance_id().to_owned(),
            })
        })
        .collect())
}

async fn run_delete(
    state: &AppState,
    trash: Arc<TrashService>,
    uids: Vec<String>,
    force: bool,
) -> Result<DeleteOutcome, ApiError> {
    let (rows, liveness) = frozen_liveness(state).await?;
    let native_sdks = state.native_sdks.clone();
    let requested: HashSet<_> = uids.iter().cloned().collect();
    let rows = state
        .reader
        .run_wait(&state.shutdown, move |_| {
            let selected: Vec<_> = rows
                .iter()
                .filter(|row| {
                    row["uid"]
                        .as_str()
                        .is_some_and(|uid| requested.contains(uid))
                })
                .cloned()
                .collect();
            observe_delete_inventory(&native_sdks, &selected)?;
            Ok(rows)
        })
        .await?;
    let catalog = rows.clone();
    // Native database sessions use their CLI deletion adapters, not the file recycle bin.
    let (native, uids): (Vec<String>, Vec<String>) = uids.into_iter().partition(|uid| {
        uid.starts_with("opencode:") || uid.starts_with("agy:") || uid.starts_with("kiro:")
    });
    let removed = delete_native(state, &rows, &liveness, native).await;
    let outcome = state
        .reader
        .run_wait(&state.shutdown, move |store| {
            let mut outcome = trash.delete(&rows, &liveness, &uids, force);
            if !outcome.deleted.is_empty() || !removed.deleted.is_empty() {
                // Files moved: the published inventory must not keep listing
                // them. A transient refresh failure is retried by the next list.
                let _ = store.list(true);
            }
            outcome.deleted.extend(removed.deleted);
            outcome.skipped.extend(removed.skipped);
            outcome.failed.extend(removed.failed);
            Ok(outcome)
        })
        .await?;
    if !outcome.deleted.is_empty() {
        retire_deleted_launches(state, &outcome.deleted, &catalog).await;
        state.ui_events.publish_sessions();
    }
    Ok(outcome)
}

pub(super) fn observe_delete_inventory(
    native_sdks: &crate::native_sdk::NativeSdks,
    rows: &[Value],
) -> Result<(), crate::sessions::SessionError> {
    // The deletion inventory already proves these native sessions exist.
    // Persist that fact before the files disappear, even without a list poll.
    native_sdks
        .observe_inventory(rows)
        .map_err(|message| crate::sessions::SessionError {
            status: 503,
            message,
        })
}

/// Delete native database sessions through the configured CLI profile.
/// Refresh their mirrors only after native deletion is confirmed. A running session is refused like any
/// other; there is no recycle-bin entry (`entry_id` empty) and no undo.
async fn delete_native(
    state: &AppState,
    rows: &[Value],
    liveness: &Liveness,
    uids: Vec<String>,
) -> DeleteOutcome {
    let mut outcome = DeleteOutcome::default();
    let mut seen = HashSet::new();
    for uid in uids {
        if !seen.insert(uid.clone()) {
            continue;
        }
        let row = rows.iter().find(|row| row["uid"].as_str() == Some(&uid));
        let title = row
            .and_then(|row| row["title"].as_str())
            .unwrap_or("")
            .to_owned();
        let refused = |code, error: &str, run_state| Refused {
            uid: uid.clone(),
            title: title.clone(),
            code,
            error: error.to_owned(),
            run_state,
        };
        let Some(row) = row else {
            outcome
                .failed
                .push(refused("not_found", "会话不存在", None));
            continue;
        };
        let agy = row["source"] == "agy";
        let mut agy_lock = if agy {
            Some(
                crate::lifecycle::agy_delete::DELETE
                    .clone()
                    .lock_owned()
                    .await,
            )
        } else {
            None
        };
        // Native deletion may wait for another request. Re-observe runtime
        // after acquiring the slot, not from the pre-queue inventory snapshot.
        let latest = if agy {
            match frozen_liveness(state).await {
                Ok((_, live)) => Some(live),
                Err(_) => {
                    outcome.failed.push(refused(
                        "liveness_unavailable",
                        "无法核对会话运行状态",
                        None,
                    ));
                    continue;
                }
            }
        } else {
            None
        };
        let note = match latest.as_ref().unwrap_or(liveness).state(&uid) {
            RunState::Running(detail) => {
                outcome.skipped.push(refused(
                    "session_running",
                    "会话仍在运行，请先停止",
                    Some(RunStateNote {
                        state: "running".into(),
                        detail,
                    }),
                ));
                continue;
            }
            RunState::Exited(detail) => RunStateNote {
                state: "exited".into(),
                detail,
            },
            RunState::Unknown(detail) => RunStateNote {
                state: "unknown".into(),
                detail,
            },
        };
        if row["source"] == "kiro" {
            match state
                .native_sdks
                .discard_native(
                    "kiro",
                    json!({
                        "source":"kiro","uid":uid,"session_id":row["sid"],"cwd":row["cwd"]
                    }),
                )
                .await
            {
                Ok(_) => outcome.deleted.push(Deleted {
                    uid: uid.clone(),
                    title: title.clone(),
                    entry_id: String::new(),
                    trash: String::new(),
                    files: 0,
                    bytes: 0,
                    run_state: note,
                    forced: false,
                    deferred: false,
                }),
                Err(error) => {
                    outcome
                        .failed
                        .push(refused("kiro_remove_failed", &error, Some(note)))
                }
            }
            continue;
        }
        let (Some(lifecycle), Some(sid)) = (&state.lifecycle, row["sid"].as_str()) else {
            outcome.failed.push(refused(
                "root_unconfigured",
                "删除原生会话需要本机配置的 CLI 启动项",
                Some(note),
            ));
            continue;
        };
        let cwd = std::path::PathBuf::from(row["cwd"].as_str().unwrap_or("/"));
        let removal = if agy {
            match (&state.agy_home, &state.agy_root) {
                (Some(home), Some(root)) => {
                    lifecycle
                        .agy_remove(
                            sid.to_owned(),
                            cwd,
                            home.clone(),
                            root.clone(),
                            agy_lock.take().expect("Agy deletion slot"),
                        )
                        .await
                }
                _ => Err("未配置 Agy 原生数据目录".into()),
            }
        } else {
            lifecycle
                .opencode_remove(sid.to_owned(), cwd)
                .await
                .map_err(|_| "OpenCode 删除会话失败，请查看服务日志".to_owned())
        };
        if let Err(error) = removal {
            outcome.failed.push(refused(
                if agy {
                    "agy_remove_failed"
                } else {
                    "opencode_remove_failed"
                },
                &error,
                Some(note),
            ));
            continue;
        }
        if agy {
            // The mirror owns its files. Let it observe the native catalog commit
            // before publishing the next inventory, instead of racing its writer.
            if let Some(path) = row["path"].as_str() {
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
                while std::path::Path::new(path).exists() && tokio::time::Instant::now() < deadline
                {
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            }
        }
        if !agy && let (Some(root), Some(path)) = (&state.opencode_root, row["path"].as_str()) {
            let path = std::path::Path::new(path);
            if path.starts_with(root) && path != root.as_path() {
                let _ = std::fs::remove_dir_all(path);
            }
        }
        outcome.deleted.push(Deleted {
            uid: uid.clone(),
            title: title.clone(),
            entry_id: String::new(),
            trash: String::new(),
            files: 0,
            bytes: 0,
            run_state: note,
            forced: false,
            deferred: false,
        });
    }
    outcome
}

/// A native session that came from a SessionDock launch leaves its finished
/// receipt in `term/list.pending` until discarded. Deleting the native files
/// must drop that receipt and the conversation draft that would rebuild the
/// pending row; otherwise the operator has to 删除 then 丢弃, and 丢弃 still
/// keeps a draft aliased to the trashed UID.
pub(super) async fn retire_deleted_launches(
    state: &AppState,
    deleted: &[crate::trash::Deleted],
    rows: &[Value],
) {
    let Some(lifecycle) = &state.lifecycle else {
        return;
    };
    let deleted_uids: HashSet<String> = deleted.iter().map(|item| item.uid.clone()).collect();
    let deleted_sids: HashSet<(String, String)> = rows
        .iter()
        .filter_map(|row| {
            let uid = row["uid"].as_str()?;
            let source = row["source"].as_str()?;
            let sid = row["sid"].as_str()?;
            (deleted_uids.contains(uid) && !source.is_empty() && !sid.is_empty())
                .then(|| (source.to_owned(), sid.to_owned()))
        })
        .collect();
    let mut extra = Vec::new();
    if let Some(conversations) = &state.conversations {
        let store = conversations.store.clone();
        let uids = deleted_uids.iter().cloned().collect::<Vec<_>>();
        extra = tokio::task::spawn_blocking(move || {
            uids.into_iter()
                .flat_map(|uid| store.launch_records_for(&uid))
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
    }
    let records = match lifecycle.list(0, usize::MAX).await {
        Ok(records) => records,
        Err(_) => return,
    };
    for record in records {
        if record.discarded() || !record.discardable() {
            continue;
        }
        let source = crate::bug_report::source_name(record.spec().source());
        let linked = record
            .declared_uid()
            .is_some_and(|uid| deleted_uids.contains(uid))
            || record
                .declared_sid()
                .is_some_and(|sid| deleted_sids.contains(&(source.to_owned(), sid.to_owned())))
            || record
                .session_id()
                .is_some_and(|sid| deleted_sids.contains(&(source.to_owned(), sid.to_owned())))
            || record.binding().is_some_and(|binding| {
                binding.state() == BindingState::Confirmed
                    && deleted_uids.contains(binding.spec().uid())
            })
            || extra.iter().any(|id| id == record.record_id());
        if !linked {
            continue;
        }
        if lifecycle
            .discard(
                record.record_id().to_owned(),
                record.instance_id().to_owned(),
            )
            .await
            .is_err()
        {
            continue;
        }
        let _ = super::lifecycle::forget_discarded_launch(state, record.record_id()).await;
    }
}

/// A Grok/Claude `new_assigned` launch writes a native record before the
/// first user turn. Discarding that receipt must take the empty native
/// session with it, or the sidebar rebuilds 「新建 … 会话」 from the files.
pub(super) async fn trash_new_assigned(state: &AppState, record: &crate::lifecycle::model::Record) {
    if record.declared_uid().is_some() {
        return;
    }
    let Some(sid) = record.declared_sid() else {
        return;
    };
    let source = crate::bug_report::source_name(record.spec().source());
    if source == "opencode" {
        let Some(lifecycle) = &state.lifecycle else {
            return;
        };
        let Ok((rows, liveness)) = frozen_liveness(state).await else {
            return;
        };
        let matching: Vec<Value> = rows
            .iter()
            .filter(|row| {
                row["source"].as_str() == Some("opencode") && row["sid"].as_str() == Some(sid)
            })
            .cloned()
            .collect();
        let running = if matching.is_empty() {
            super::runtime::observe_external_all(
                state,
                &json!({"sessions": [{"uid": "opencode:check", "source": "opencode", "sid": sid}]}),
            )
            .await
            .map(|states| states.values().any(|&live| live))
            .unwrap_or(true)
        } else {
            matching.iter().any(|row| {
                matches!(
                    liveness.state(row["uid"].as_str().unwrap_or_default()),
                    RunState::Running(_)
                )
            })
        };
        if running {
            return;
        }
        let cwd = record.spec().cwd().to_path_buf();
        if lifecycle.opencode_remove(sid.to_owned(), cwd).await.is_ok() {
            if let Some(root) = &state.opencode_root {
                for row in &matching {
                    if let Some(path) = row["path"].as_str() {
                        let path = std::path::Path::new(path);
                        if path.starts_with(root) && path != root.as_path() {
                            let _ = std::fs::remove_dir_all(path);
                        }
                    }
                }
            }
            let _ = state
                .reader
                .run_wait(&state.shutdown, |store| {
                    let _ = store.list(true);
                    Ok(())
                })
                .await;
            state.ui_events.publish_sessions();
        }
        return;
    }
    let Some(trash) = state.trash.clone() else {
        return;
    };
    let Ok((rows, liveness)) = frozen_liveness(state).await else {
        return;
    };
    let uids: Vec<String> = rows
        .iter()
        .filter_map(|row| {
            (row["source"].as_str() == Some(source) && row["sid"].as_str() == Some(sid))
                .then(|| row["uid"].as_str().map(str::to_owned))
                .flatten()
        })
        .collect();
    if uids.is_empty() {
        return;
    }
    let deleted = state
        .reader
        .run_wait(&state.shutdown, move |store| {
            let outcome = trash.delete(&rows, &liveness, &uids, true);
            if !outcome.deleted.is_empty() {
                let _ = store.list(true);
            }
            Ok(!outcome.deleted.is_empty())
        })
        .await
        .unwrap_or(false);
    if deleted {
        state.ui_events.publish_sessions();
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct ForceQuery {
    force: String,
}

pub async fn delete_session(
    State(state): State<AppState>,
    Path(uid): Path<String>,
    query: Result<Query<ForceQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let trash = configured(&state, "/api/session/{uid} DELETE")?;
    let Query(query) = query
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "invalid_query", "查询参数无效"))?;
    if !matches!(query.force.as_str(), "" | "0" | "1" | "true" | "false") {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_query",
            "force 必须为 0/1",
        ));
    }
    if !valid_uid(&uid) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_uid",
            "会话 uid 无效",
        ));
    }
    let force = matches!(query.force.as_str(), "1" | "true");
    let mut outcome = run_delete(&state, trash, vec![uid], force).await?;
    if let Some(deleted) = outcome.deleted.pop() {
        let mut body = serde_json::to_value(&deleted).map_err(|_| encoding())?;
        body["ok"] = json!(true);
        return Ok((StatusCode::OK, Json(body)).into_response());
    }
    let refused = outcome
        .skipped
        .pop()
        .or_else(|| outcome.failed.pop())
        .ok_or_else(encoding)?;
    let status = match refused.code {
        "not_found" => StatusCode::NOT_FOUND,
        "agy_delete_unsupported"
        | "kiro_native_delete_required"
        | "already_trashed"
        | "session_running"
        | "changed_since_inventory"
        | "destination_exists"
        | "grok_ambiguous_native_session"
        | "grok_unified_read_only"
        | "root_unconfigured"
        | "path_missing"
        | "unknown_source" => StatusCode::CONFLICT,
        "not_regular_file" | "not_directory" => StatusCode::FORBIDDEN,
        "stat_failed" | "liveness_unavailable" | "trash_unreadable" => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    let mut body = serde_json::to_value(&refused).map_err(|_| encoding())?;
    body["ok"] = json!(false);
    Ok((status, Json(body)).into_response())
}

fn encoding() -> ApiError {
    ApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "trash_encoding",
        "回收站结果无法编码",
    )
}

#[derive(Deserialize)]
pub struct DeleteBody {
    uids: Vec<String>,
    #[serde(default)]
    force: bool,
}

pub async fn delete_batch(
    State(state): State<AppState>,
    body: Result<Json<DeleteBody>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let trash = configured(&state, "/api/sessions/delete")?;
    let Json(body) = body.map_err(invalid)?;
    let mut uids = Vec::new();
    for uid in body.uids {
        let uid = uid.trim().to_owned();
        if uid.is_empty() {
            continue;
        }
        if !valid_uid(&uid) {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid_uid",
                "会话 uid 无效",
            ));
        }
        if !uids.contains(&uid) {
            uids.push(uid);
        }
    }
    if uids.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "no_sessions",
            "没有选中任何会话",
        ));
    }
    let outcome = run_delete(&state, trash, uids, body.force).await?;
    let mut value = serde_json::to_value(&outcome).map_err(|_| encoding())?;
    // Legacy reads `deleted` and `errors`; the typed lists are additive.
    let errors: Vec<Value> = outcome
        .skipped
        .iter()
        .chain(outcome.failed.iter())
        .map(|refused| serde_json::to_value(refused).unwrap_or(Value::Null))
        .collect();
    value["errors"] = Value::Array(errors);
    value["ok"] = json!(true);
    value["force"] = json!(body.force);
    Ok(Json(value))
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct ListQuery {
    limit: String,
    cursor: String,
}

pub async fn list(
    State(state): State<AppState>,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Json<Value>, ApiError> {
    let trash = configured(&state, "/api/trash")?;
    let Query(query) = query
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "invalid_query", "查询参数无效"))?;
    let limit = query
        .limit
        .parse::<usize>()
        .ok()
        .filter(|limit| *limit > 0)
        .unwrap_or(LIST_DEFAULT);
    let cursor = query.cursor;
    let rows = state
        .reader
        .run_wait(&state.shutdown, |store| {
            Ok(store.list(true)?["sessions"]
                .as_array()
                .cloned()
                .unwrap_or_default())
        })
        .await?;
    let listing = tokio::task::spawn_blocking(move || {
        trash.list_with_dependencies(
            limit,
            (!cursor.is_empty()).then_some(cursor.as_str()),
            &rows,
        )
    })
    .await
    .map_err(|_| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "trash_failed",
            "回收站任务失败",
        )
    })??;
    let mut value = serde_json::to_value(&listing).map_err(|_| encoding())?;
    value["ok"] = json!(true);
    Ok(Json(value))
}

#[derive(Deserialize)]
pub struct RestoreBody {
    id: String,
}

pub async fn restore(
    State(state): State<AppState>,
    body: Result<Json<RestoreBody>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let trash = configured(&state, "/api/trash/restore")?;
    let Json(body) = body.map_err(invalid)?;
    let id = body.id.trim().to_owned();
    let restored = state
        .reader
        .run_wait(&state.shutdown, move |store| {
            let restored = trash.restore(&id);
            if restored.is_ok() {
                let _ = store.list(true);
            }
            Ok(restored)
        })
        .await??;
    state.ui_events.publish_sessions();
    let mut value = serde_json::to_value(&restored).map_err(|_| encoding())?;
    value["ok"] = json!(true);
    Ok(Json(value))
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct PurgeBody {
    id: Option<String>,
    ids: Option<Vec<String>>,
    all: bool,
    days: Option<u64>,
    uids: Vec<String>,
}

pub async fn purge(
    State(state): State<AppState>,
    body: Result<Json<PurgeBody>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let trash = configured(&state, "/api/trash/purge")?;
    let Json(body) = body.map_err(invalid)?;
    let single = body
        .id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let explicit_list = body.ids.is_some();
    let mut ids: Vec<String> = body.ids.clone().unwrap_or_default();
    if let Some(id) = single {
        ids.push(id.to_owned());
    }
    let days = if body.all { Some(0) } else { body.days };
    if ids.is_empty() == days.is_none() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_purge",
            "需要 id/ids，或 all:true / days:N（二者不能同时给出）",
        ));
    }
    let (rows, liveness) = frozen_liveness(&state).await?;
    let outcome = state
        .reader
        .run_wait(&state.shutdown, move |store| {
            let outcome = trash.purge_confirmed(&rows, &liveness, &ids, days, &body.uids);
            let _ = store.list(true);
            Ok(outcome)
        })
        .await??;
    if single.is_some() && !explicit_list && outcome.removed == 0 {
        // A single missing id is answered with 404; keep that for legacy.
        if let Some(first) = outcome.failed.first()
            && first["code"] == "entry_not_found"
        {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                "entry_not_found",
                "回收站条目不存在",
            ));
        }
    }
    if outcome.removed > 0 {
        state.ui_events.publish_sessions();
    }
    let mut value = serde_json::to_value(&outcome).map_err(|_| encoding())?;
    value["ok"] = json!(true);
    Ok(Json(value))
}
