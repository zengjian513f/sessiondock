//! Explicit creation receipts; native identities and reliable send stay separate.
use crate::{
    error::ApiError,
    lifecycle::{
        clients::UpdateError,
        launcher::{DEFAULT_COMPLETIONS, Entry},
        model::{Launch, LaunchSpec, Record, Source, State as LaunchState},
        service::{Error as ServiceError, LifecycleService},
        store::Error as StoreError,
    },
    state::AppState,
};
use axum::{
    Extension, Json,
    extract::{
        Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    path::{Component, Path, PathBuf},
};

pub(super) fn enabled(state: &AppState) -> Result<&std::sync::Arc<LifecycleService>, ApiError> {
    state
        .lifecycle
        .as_ref()
        .ok_or_else(|| ApiError::unavailable("受控会话创建与 pending 生命周期"))
}

pub(super) fn failure(error: ServiceError) -> ApiError {
    let (status, code, message) = match error {
        ServiceError::InvalidBinding => (
            StatusCode::BAD_REQUEST,
            "invalid_native_binding",
            "需要明确确认同一来源的完整原生主会话；不能用显示名称或子代理替代",
        ),
        ServiceError::BindingUnsupported => (
            StatusCode::NOT_IMPLEMENTED,
            "native_binding_unsupported",
            "该宿主或数据源尚不支持一次性原生绑定",
        ),
        ServiceError::BindingConflict => (
            StatusCode::CONFLICT,
            "native_binding_conflict",
            "此启动实例已有不同关联意图或宿主绑定；不会覆盖或自动选择其他会话",
        ),
        ServiceError::Busy => (
            StatusCode::TOO_MANY_REQUESTS,
            "lifecycle_busy",
            "创建服务繁忙，请稍后查询同一请求，不要生成新的请求 ID",
        ),
        ServiceError::NotReady => (
            StatusCode::CONFLICT,
            "launch_not_ready",
            "该创建实例尚未通过就绪验证或已取消，不能连接控制台",
        ),
        ServiceError::IdentityConflict => (
            StatusCode::CONFLICT,
            "launch_identity",
            "创建实例身份不匹配，不会操作替换进程",
        ),
        ServiceError::Store(StoreError::Missing) => {
            (StatusCode::NOT_FOUND, "launch_missing", "没有这个创建回执")
        }
        ServiceError::Store(
            StoreError::Conflict | StoreError::WrongState | StoreError::StaleAuthority,
        ) => (
            StatusCode::CONFLICT,
            "launch_conflict",
            "请求或创建状态冲突；不会重新启动不确定实例",
        ),
        ServiceError::Store(StoreError::InvalidRequest | StoreError::InvalidSpec)
        | ServiceError::Launcher(_) => (
            StatusCode::BAD_REQUEST,
            "invalid_launch",
            "启动配置、适配器或工作目录无效",
        ),
        _ => (
            StatusCode::SERVICE_UNAVAILABLE,
            "lifecycle_unavailable",
            "创建服务或持久状态不可用；操作结果可能不确定，请保留请求 ID 查询，不能盲目重试",
        ),
    };
    ApiError::new(status, code, message)
}

fn invalid() -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        "invalid_launch_request",
        "创建请求格式或身份字段无效",
    )
}
fn parse_body<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, ApiError> {
    body.map(|Json(value)| value).map_err(|error| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "body_too_large",
                "创建请求体过大",
            )
        } else {
            invalid()
        }
    })
}
pub(super) fn check_instance(record: &Record, instance: &str) -> Result<(), ApiError> {
    if record.instance_id() != instance {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "launch_identity",
            "创建回执与进程实例不匹配",
        ));
    }
    Ok(())
}

/// Deliberate browser projection. No argv/env/host token/endpoint/native fake UID.
pub(super) fn project(record: &Record) -> Value {
    let running = record.state() == LaunchState::Running && !record.cancel_requested();
    let reason = if record.cancel_requested() && record.state() != LaunchState::Exited {
        "取消意图已保存，不再授权新的输入连接；进程是否退出仍须独立确认"
    } else {
        match record.state() {
            LaunchState::Running => "",
            LaunchState::Prepared => "创建意图已保存，尚未启动；不会重复授权启动",
            LaunchState::Starting => "正在启动并校验宿主实例",
            LaunchState::Exited => "终端进程已退出；创建回执仍保留",
            LaunchState::Failed => "创建已失败或启动前被取消；创建回执仍保留",
            _ => "启动或取消结果尚不确定；不会自动重试或按名称操作其它进程",
        }
    };
    // `method` is who asserted the association: an operator `POST /api/term/bind`,
    // or the server's own process evidence; `evidence` / `bound_at` are the
    // persisted note and confirmation time of the latter.
    let binding = record.binding().map(|binding| {
        json!({"source":binding.spec().source(),
        "sid":binding.spec().sid(),"uid":binding.spec().uid(),"state":binding.state(),
        "method":binding.method(),"evidence":binding.evidence(),"bound_at":binding.bound_at()})
    });
    // A declared SID/UID is the exact command-line identity (Claude
    // `--session-id`, or `--resume`/`resume` of an inventory session). It is
    // reported as a declaration, never as confirmation or reliable delivery.
    json!({"ok":true,"record_id":record.record_id(),"request_id":record.request_id(),
        "name":record.host_name(),"source":record.spec().source(),"cwd":record.spec().cwd(),
        "launch_id":record.launch_id(),"instance_id":record.instance_id(),"state":record.state(),
        "pending":true,"waiting":true,"running":running,"stale":!running,
        "launch_kind":record.spec().launch().kind(),
        "initializes_claude":record.spec().launch().initializes_claude(),
        "declared_sid":record.declared_sid(),"declared_uid":record.declared_uid(),
        "started":record.created_at(),"finished_at":record.finished_at(),"discarded":record.discarded(),
        "discardable":record.discardable(),
        "unavailable_reason":reason,"native_binding":binding.as_ref().map(|v|v["state"].clone()).unwrap_or(json!("unbound")),"binding":binding})
}

#[derive(Deserialize)]
pub struct BindRequest {
    record_id: String,
    instance_id: String,
    uid: String,
    operator_confirmed: bool,
}
pub async fn bind(
    State(state): State<AppState>,
    body: Result<Json<BindRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let service = enabled(&state)?;
    let permit = admit(&state).await?;
    let body = parse_body(body)?;
    if body.record_id.len() != 32 || body.instance_id.len() != 32 || !body.operator_confirmed {
        return Err(invalid());
    }
    let record = service.get(body.record_id).await.map_err(failure)?;
    check_instance(&record, &body.instance_id)?;
    if record.declared_sid().is_some() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "launch_identity_declared",
            "该实例启动时已在命令行声明完整原生会话 ID；由运行时目录关联，不接受另行的操作者绑定",
        ));
    }
    let uid = body.uid;
    let scope = state
        .reader
        .run_wait(&state.shutdown, move |store| {
            store.native_catalog()?.verified_scope(&uid).map_err(|_| {
                crate::sessions::SessionError {
                    status: 409,
                    message: "原生会话身份缺失、冲突或不支持；不会按显示 SID、文件名或目录猜测关联"
                        .into(),
                }
            })
        })
        .await?;
    let authority = crate::lifecycle::service::VerifiedNativeBinding::from_scope(
        &scope,
        &record,
        body.operator_confirmed,
    )
    .map_err(failure)?;
    let result = service.bind(authority).await.map_err(failure)?;
    response(project(&result), permit).await
}
/// The receipt list for the display polls (`/api/live` exit receipts,
/// `/api/term/list.pending`): one `LifecycleService::list` — every live
/// receipt probed through its host — serves both for
/// [`crate::polls::RECEIPTS_TTL`] under one lifecycle generation; concurrent
/// misses wait for one refresh and `force` refreshes regardless. Mutation
/// paths keep their own fresh lists.
pub(crate) async fn shared_records(
    state: &AppState,
    service: &LifecycleService,
    force: bool,
) -> Result<std::sync::Arc<Vec<Record>>, ApiError> {
    let generation = service.generation();
    if !force && let Some(records) = state.polls.receipts(generation) {
        return Ok(records);
    }
    let _flight = state.polls.receipts_flight.lock().await;
    let generation = service.generation();
    if !force && let Some(records) = state.polls.receipts(generation) {
        return Ok(records);
    }
    let records = std::sync::Arc::new(service.list(0, usize::MAX).await.map_err(failure)?);
    super::relations::record_continuations(state, records.clone()).await?;
    state.polls.store_receipts(generation, records.clone());
    Ok(records)
}
pub(super) async fn admit(state: &AppState) -> Result<tokio::sync::OwnedSemaphorePermit, ApiError> {
    crate::state::admit(&state.lifecycle_http, "lifecycle_response_busy").await
}
pub(super) async fn response(
    value: Value,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Result<Response, ApiError> {
    let (bytes, permit) = serialize(value, permit).await?;
    Ok(response_bytes(bytes, permit))
}
/// Encode a lifecycle answer off the reactor; the response permit travels
/// with the bytes.
pub(super) async fn serialize(
    value: impl std::borrow::Borrow<Value> + Send + 'static,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Result<(axum::body::Bytes, tokio::sync::OwnedSemaphorePermit), ApiError> {
    let (bytes, permit) =
        tokio::task::spawn_blocking(move || (serde_json::to_vec(value.borrow()), permit))
            .await
            .map_err(|_| {
                ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "lifecycle_response",
                    "创建状态序列化失败",
                )
            })?;
    let bytes = bytes.map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_lifecycle_request",
            "创建请求格式错误",
        )
    })?;
    Ok((axum::body::Bytes::from(bytes), permit))
}
/// The lifecycle response shape over already encoded bytes: the permit is
/// held until the body has been sent or dropped.
pub(super) fn response_bytes(
    mut bytes: axum::body::Bytes,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Response {
    let length = bytes.len();
    let body = axum::body::Body::from_stream(async_stream::stream! {
        let _permit=permit;
        while !bytes.is_empty(){yield Ok::<_,std::convert::Infallible>(bytes.split_to(bytes.len().min(32*1024)));}
    });
    (
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_TYPE, "application/json"),
        ],
        [(header::CONTENT_LENGTH, length.to_string())],
        body,
    )
        .into_response()
}

#[derive(Deserialize)]
pub struct CreateRequest {
    #[serde(flatten)]
    parent: super::launch_parent::Selection,
    #[serde(default)]
    continuation_uid: Option<String>,
    #[serde(default)]
    remote_continuation: Option<crate::metadata::Predecessor>,
    source: Source,
    cwd: String,
    #[serde(default)]
    request_id: Option<String>,
    #[serde(default)]
    #[serde(rename = "adapter_id")]
    _adapter_id: Option<String>,
    /// Full local UID of an inventory main session to resume. Its SID is
    /// resolved server-side from the frozen native catalog, never accepted
    /// from the client or derived from a path.
    #[serde(default)]
    resume_uid: Option<String>,
    #[serde(default)]
    create_cwd: bool,
    /// The operator requested an explicit choice. Fixed launcher entries cannot apply it.
    #[serde(default)]
    require_model_options: bool,
    /// Picker model and effort for a new session; empty is the CLI default.
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    service_tier: Option<String>,
    #[serde(default)]
    cols: Option<u16>,
    #[serde(default)]
    rows: Option<u16>,
}

/// Exactly one interactive entry must match the source; a resume additionally
/// requires resume support. Legacy `adapter_id` input is ignored because the
/// endpoint selects commands solely from its fixed source table.
fn select_entry(
    service: &LifecycleService,
    source: Source,
    resume: bool,
) -> Result<&Entry, ApiError> {
    match service.entry_for(source, resume) {
        Some(entry) => Ok(entry),
        None if resume => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "launch_adapter",
            "来源没有唯一的可续接 CLI 配置",
        )),
        None => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "launch_adapter",
            "来源没有唯一的已配置 CLI",
        )),
    }
}
fn launch_for(entry: &Entry, resume: Option<(String, String)>) -> Launch {
    match resume {
        Some((sid, uid)) => Launch::Resume {
            sid,
            uid,
            initialize: false,
        },
        None if !entry.profile || entry.source == Source::Shell => Launch::Fixed,
        None if !matches!(
            entry.source,
            Source::Codex | Source::Agy | Source::Kiro | Source::Droid
        ) =>
        {
            Launch::NewAssigned
        }
        None => Launch::NewPending,
    }
}
fn request_id(value: Option<String>, strict: bool) -> Result<String, ApiError> {
    if let Some(value) = value.filter(|value| !value.is_empty()) {
        let valid = (8..=128).contains(&value.len())
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte));
        if valid {
            return Ok(value);
        }
        if strict {
            return Err(invalid());
        }
    }
    crate::lifecycle::store::fresh_request_id()
        .map_err(|_| failure(ServiceError::Store(StoreError::RandomUnavailable)))
}

fn normalize_missing(path: &Path) -> Result<PathBuf, ApiError> {
    let absolute = std::path::absolute(path).map_err(|_| invalid())?;
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    let mut ancestor = normalized.as_path();
    let mut suffix = Vec::new();
    loop {
        match ancestor.canonicalize() {
            Ok(base) => {
                let mut target = base;
                for name in suffix.iter().rev() {
                    target.push(name);
                }
                return Ok(target);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let Some(name) = ancestor.file_name() else {
                    return Err(invalid());
                };
                suffix.push(name.to_owned());
                ancestor = ancestor.parent().ok_or_else(invalid)?;
            }
            Err(_) => return Err(invalid()),
        }
    }
}

pub(super) enum PreparedCwd {
    Ready(String),
    Missing(String),
}

pub(super) async fn prepare_cwd(raw: String, create: bool) -> Result<PreparedCwd, ApiError> {
    tokio::task::spawn_blocking(move || {
        let text = raw.trim();
        if text.is_empty() || text.contains('\0') {
            return Err(invalid());
        }
        let path = crate::lifecycle::model::expand_user(Path::new(text)).ok_or_else(invalid)?;
        if !path.is_absolute() {
            return Err(invalid());
        }
        match path.canonicalize() {
            Ok(path) if path.is_dir() => {
                Ok(PreparedCwd::Ready(path.to_string_lossy().into_owned()))
            }
            Ok(_) => Err(invalid()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let target = normalize_missing(&path)?;
                if !create {
                    return Ok(PreparedCwd::Missing(target.to_string_lossy().into_owned()));
                }
                std::fs::create_dir_all(&target).map_err(|error| {
                    ApiError::new(
                        StatusCode::BAD_REQUEST,
                        "create_cwd_failed",
                        format!("创建启动目录失败：{error}"),
                    )
                })?;
                let resolved = target.canonicalize().map_err(|_| invalid())?;
                if !resolved.is_dir() {
                    return Err(invalid());
                }
                Ok(PreparedCwd::Ready(resolved.to_string_lossy().into_owned()))
            }
            Err(_) => Err(invalid()),
        }
    })
    .await
    .map_err(|_| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "cwd_check_failed",
            "启动目录检查失败",
        )
    })?
}
/// Resolve a main-session native scope, its inventory cwd, and its verified
/// native model from one frozen snapshot. Missing sessions are 404;
/// conflicting/unsupported/subagent identities are 409. Nothing here trusts a
/// client-provided path or SID.
async fn resolve_resume(
    state: &AppState,
    uid: String,
    allow_empty_claude: bool,
) -> Result<
    (
        crate::sessions::NativeScope,
        Option<String>,
        Option<String>,
        Option<crate::runtime::procscan::SessionRow>,
    ),
    ApiError,
> {
    if let Some(service) = &state.transfer
        && service
            .locked(&uid)
            .map_err(|e| ApiError::new(StatusCode::CONFLICT, "move_recovery_required", e.message))?
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "move_session_locked",
            "会话正在复制或等待恢复",
        ));
    }
    let native_sdks = state.native_sdks.clone();
    state
        .reader
        .run_wait(&state.shutdown, move |store| {
            let snapshot = store.search_snapshot()?;
            let scope = snapshot.native_catalog().verified_scope(&uid);
            if allow_empty_claude
                && matches!(scope, Err(crate::runtime::AssociationReason::NativeMissing))
                && let Some((mut receipt, path)) = native_sdks.empty_claude_creation(&uid)
            {
                receipt["path"] = json!(path);
                if let Some(row) = crate::runtime::procscan::SessionRow::from_value(&receipt) {
                    let scope = crate::sessions::NativeScope {
                        source: row.source.clone(),
                        uid: row.uid.clone(),
                        session_id: row.sid.clone(),
                        agent_id: None,
                    };
                    return Ok((scope, row.cwd.clone(), None, Some(row)));
                }
            }
            let scope = scope.map_err(|reason| crate::sessions::SessionError {
                status: if reason == crate::runtime::AssociationReason::NativeMissing {
                    404
                } else {
                    409
                },
                message: "原生会话身份缺失、冲突或不支持续接；不会按显示 SID、文件名或目录猜测"
                    .into(),
            })?;
            let row = snapshot.list["sessions"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|row| row["uid"] == scope.uid);
            let cwd = row
                .and_then(|row| row["cwd"].as_str())
                .filter(|cwd| !cwd.is_empty())
                .map(str::to_owned);
            let model = row
                .and_then(|row| row["model"].as_str())
                .map(str::trim)
                .filter(|model| !model.is_empty())
                .map(str::to_owned);
            Ok((scope, cwd, model, None))
        })
        .await
}

struct ExternalProcesses {
    observation: Option<std::sync::Arc<crate::runtime::procscan::Scan>>,
    scanner: std::sync::Arc<crate::runtime::procscan::ProcScanner>,
    pids: Vec<i64>,
    raw: bool,
    unresolved: bool,
    hosted: bool,
    tmux: bool,
    /// A running lifecycle host whose Codex process owns this thread, even
    /// after /new or a fork. Its immutable guard stays unchanged.
    managed_fork: Option<(String, String)>,
}

fn desktop_busy() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "sdk_session_busy",
        "ChatGPT Desktop 已打开此会话，请先在原程序中关闭它。",
    )
}

#[cfg(windows)]
pub(super) async fn check_desktop(state: &AppState, uid: &str) -> Result<(), ApiError> {
    if let Some(scanner) = &state.proc_scan {
        let rows = state
            .reader
            .run(|store| {
                Ok(crate::runtime::procscan::SessionRow::from_list(
                    &store.list_recent()?,
                ))
            })
            .await?;
        let observed = scanner.snapshot_for(true, &rows).await.map_err(|_| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "process_scan_unavailable",
                "无法核对外部会话状态",
            )
        })?;
        if observed.scan.desktop.contains(uid) {
            return Err(desktop_busy());
        }
    }
    Ok(())
}

async fn external_processes(state: &AppState, uid: &str) -> Result<ExternalProcesses, ApiError> {
    external_processes_with_receipt(state, uid, None).await
}

async fn external_processes_with_receipt(
    state: &AppState,
    uid: &str,
    receipt: Option<&crate::runtime::procscan::SessionRow>,
) -> Result<ExternalProcesses, ApiError> {
    let document = state
        .reader
        .run_wait(&state.shutdown, |store| store.list_recent())
        .await?;
    let mut sessions = crate::runtime::procscan::SessionRow::from_list(&document);
    if let Some(receipt) = receipt
        && !sessions.iter().any(|session| session.uid == uid)
    {
        sessions.push(receipt.clone());
    }
    let target = sessions
        .iter()
        .find(|session| session.uid == uid)
        .cloned()
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "session_missing", "会话不存在"))?;
    let scanner = state.proc_scan.clone().unwrap_or_else(|| {
        std::sync::Arc::new(crate::runtime::procscan::ProcScanner::new(
            "/proc".into(),
            None,
            crate::runtime::procscan::SessionRoots::default(),
        ))
    });
    let observed = if state.runtime.is_some() {
        super::runtime::observe(state).await?
    } else {
        None
    };
    let hosted_by_runtime = observed.as_ref().is_some_and(|snapshot| {
        snapshot
            .running_uids()
            .into_iter()
            .any(|running| running == uid)
    });
    let host_roots = observed
        .as_ref()
        .map(|snapshot| snapshot.hosts.iter().map(|host| host.summary.pid).collect())
        .unwrap_or_default();
    let scan = match scanner.snapshot_for(true, &sessions).await {
        Ok(scan) => Some(scan),
        // Off `/proc`, an unavailable provider is treated as
        // an empty observation. With no exact PID evidence this path can still
        // reuse or start a managed host, but can never signal a process.
        Err(crate::runtime::procscan::ScanError::UnsupportedPlatform) => None,
        Err(error) => {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "process_scan_unavailable",
                format!("无法核对会话进程：{error}"),
            ));
        }
    };
    let Some(scan) = scan else {
        return Ok(ExternalProcesses {
            observation: None,
            scanner,
            pids: Vec::new(),
            raw: false,
            unresolved: false,
            hosted: hosted_by_runtime,
            tmux: false,
            managed_fork: None,
        });
    };
    if scan.scan.desktop.contains(uid) {
        return Err(desktop_busy());
    }
    let raw = !scan.scan.pids_of(&target).is_empty();
    let active = scan.scan.active_processes(&sessions);
    let pids = active.owned.get(uid).cloned().unwrap_or_default();
    let hosted = hosted_by_runtime || scan.scan.tree.hosted(&pids, &host_roots);
    let tmux = scan.scan.tree.in_tmux(&pids);
    let managed_fork = observed
        .as_ref()
        .and_then(|snapshot| {
            snapshot
                .codex_process_host(&scan.scan, &sessions, uid)
                .or_else(|| snapshot.fork_host(&scan.scan, &sessions, uid))
        })
        .and_then(|host| {
            let bound = host.bound_target()?;
            Some((host.summary.name.clone(), bound.instance_id().to_owned()))
        });
    let unresolved = target.source == "droid"
        && scan.scan.bare_droid.iter().any(|(pid, process)| {
            !pids.contains(&i64::from(*pid))
                && target
                    .cwd
                    .as_deref()
                    .is_some_and(|cwd| process.cwd == crate::runtime::procscan::resolve_path(cwd))
        });
    // Shared runtimes cannot be stopped on behalf of a single session.
    if cfg!(windows)
        && !hosted
        && !pids.is_empty()
        && active
            .owned
            .iter()
            .any(|(owner, others)| owner != uid && others.iter().any(|other| pids.contains(other)))
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "session_owner_unknown",
            "多个会话共用同一进程，无法单独接管或停止。",
        ));
    }
    Ok(ExternalProcesses {
        observation: Some(scan.scan),
        scanner,
        pids,
        raw,
        unresolved,
        hosted,
        tmux,
        managed_fork,
    })
}
fn source_of(scope: &crate::sessions::NativeScope) -> Option<Source> {
    Source::parse(&scope.source).filter(|&source| source != Source::Shell)
}
fn build_spec(
    entry: &Entry,
    cwd: &str,
    resume: Option<(String, String)>,
) -> Result<LaunchSpec, ApiError> {
    // The coordinator/store validates new cwd off-reactor, after idempotent
    // replay lookup; an old receipt remains readable when its cwd is gone.
    // Directory completion returns `dir/`; one trailing separator is display
    // form, not a different directory.
    let cwd = cwd
        .strip_suffix('/')
        .filter(|stripped| !stripped.is_empty())
        .unwrap_or(cwd);
    let launch = launch_for(entry, resume);
    serde_json::from_value(
        json!({"source":entry.source,"adapter_id":entry.id,"cwd":cwd,"launch":launch}),
    )
    .map_err(|_| invalid())
}
pub async fn create(
    State(state): State<AppState>,
    hub: Option<Extension<super::node_auth::AuthenticatedHub>>,
    body: Result<Json<CreateRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    if !body
        .as_ref()
        .is_ok_and(|body| body.source == Source::Droid && body.resume_uid.is_some())
    {
        return create_owned(state, hub, body).await;
    }
    // The operation owns admission through completion, even if its HTTP caller
    // times out while the lifecycle coordinator is still starting the host.
    tokio::spawn(async move { create_owned(state, hub, body).await })
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "lifecycle_operation_unknown",
                "会话操作结果未知，请核对原会话状态",
            )
        })?
}

async fn create_owned(
    state: AppState,
    hub: Option<Extension<super::node_auth::AuthenticatedHub>>,
    body: Result<Json<CreateRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let service = enabled(&state)?;
    let permit = admit(&state).await?;
    let body = parse_body(body)?;
    let _transfer_guard = match (&state.transfer, &body.resume_uid) {
        (Some(service), Some(uid)) => Some(service.session_guard(uid).await),
        _ => None,
    };
    let request_id = request_id(body.request_id, true)?;
    crate::terminal::terminal_size(body.cols.unwrap_or(120), body.rows.unwrap_or(32))?;
    let entry = select_entry(service, body.source, body.resume_uid.is_some())?.clone();
    if body.require_model_options && (!entry.profile || entry.source == Source::Shell) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "launch_model",
            "此 PTY 启动器使用固定命令，不接受 --model 或 --effort",
        ));
    }
    let mut _mode = None;
    let mut resume_model = None;
    let resume = match body.resume_uid {
        Some(uid) => {
            let (scope, _, native_model, _) = resolve_resume(&state, uid, false).await?;
            if source_of(&scope) != Some(body.source) {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "launch_source",
                    "续接会话的数据源与请求来源不一致",
                ));
            }
            if matches!(
                body.source,
                Source::Kiro
                    | Source::Droid
                    | Source::Claude
                    | Source::Omp
                    | Source::Codebuddy
                    | Source::Grok
                    | Source::Agy
            ) {
                _mode = Some(
                    state
                        .native_sdks
                        .mode_lock(&scope.source, &scope.uid)
                        .lock_owned()
                        .await,
                );
            }
            if body.source == Source::Droid {
                state
                    .native_sdks
                    .droid_cli_available(&scope.uid, &scope.session_id)
                    .await
                    .map_err(|e| ApiError::new(StatusCode::CONFLICT, "sdk_session_busy", e))?;
                let processes = external_processes(&state, &scope.uid).await?;
                if !processes.hosted && (!processes.pids.is_empty() || processes.unresolved) {
                    return Err(ApiError::new(
                        StatusCode::CONFLICT,
                        "session_busy",
                        "Droid 会话仍有外部执行者或身份未确认，请通过接管入口交接",
                    ));
                }
            }
            if body.source == Source::Kiro && state.native_sdks.loaded_uids().contains(&scope.uid) {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "sdk_session_busy",
                    "该 Kiro 会话正在 SDK 模式中运行，请先停止 SDK 会话再切换到 CLI 终端。",
                ));
            }
            if matches!(
                body.source,
                Source::Claude
                    | Source::Omp
                    | Source::Codebuddy
                    | Source::Grok
                    | Source::Agy
                    | Source::Droid
            ) && state.native_sdks.loaded_uids().contains(&scope.uid)
            {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "sdk_session_busy",
                    "此会话正在 SDK 模式运行，请先停止会话，再启动 CLI",
                ));
            }
            if body.source == Source::Kiro {
                check_external_kiro(&state, &scope.session_id).await?;
            }
            if body.source == Source::Agy {
                resume_model =
                    native_model.filter(|m| crate::lifecycle::models::valid_resume_model(m));
            }
            Some((scope.session_id, scope.uid))
        }
        None => None,
    };
    let cwd = match prepare_cwd(body.cwd, body.create_cwd).await? {
        PreparedCwd::Ready(cwd) => cwd,
        PreparedCwd::Missing(cwd) => {
            let mut reply = response(
                json!({"error":"启动目录不存在","needs_create":true,"cwd":cwd}),
                permit,
            )
            .await?;
            *reply.status_mut() = StatusCode::CONFLICT;
            return Ok(reply);
        }
    };
    let new = resume.is_none() && entry.profile && entry.source != Source::Shell;
    let spec = build_spec(&entry, &cwd, resume)?;
    let spec = if new {
        let chosen =
            |value: Option<String>| value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        let (model, effort) = (chosen(body.model), chosen(body.effort));
        let effort = effort.filter(|_| crate::lifecycle::models::supports_effort(entry.source));
        if ![&model, &effort].into_iter().all(|value| {
            value
                .as_deref()
                .is_none_or(crate::lifecycle::models::valid_choice)
        }) {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "launch_model",
                "模型或推理强度名称无效",
            ));
        }
        let service_tier = chosen(body.service_tier).filter(|_| entry.source == Source::Codex);
        spec.with_choice(model, effort, service_tier)
            .map_err(|_| invalid())?
    } else if resume_model.is_some() {
        spec.with_resume_model(resume_model)
            .map_err(|_| invalid())?
    } else {
        spec
    };
    let continuation = super::relations::sdk_continuation(
        &state,
        body.continuation_uid,
        body.remote_continuation,
        hub.is_some(),
    )
    .await?;
    let spec = if new && entry.source == Source::Kiro {
        // The native creation journal, exact-host release receipt, and lifecycle
        // request receipt form one resumable handoff. Replaying this request never
        // creates another SID or stops a later SDK instance opened by the user.
        let target = json!({"source":"kiro","cwd":cwd});
        let slot = state.native_sdks.submission(&target, &request_id);
        let _handoff = slot.lock().await;
        let native = state
            .native_sdks
            .call(
                "kiro",
                "create",
                target,
                json!({
                    "request_id":request_id,"model":spec.model(),"effort":spec.effort()
                }),
            )
            .await
            .map_err(|error| ApiError::new(StatusCode::CONFLICT, "kiro_cli_prepare", error))?;
        let uid = native["uid"]
            .as_str()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::CONFLICT,
                    "kiro_cli_identity",
                    "Kiro 未返回原生会话身份",
                )
            })?;
        let sid = native["session_id"]
            .as_str()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::CONFLICT,
                    "kiro_cli_identity",
                    "Kiro 未返回原生会话 ID",
                )
            })?;
        state
            .native_sdks
            .release_created_for_cli("kiro", &request_id, uid)
            .await
            .map_err(|error| ApiError::new(StatusCode::CONFLICT, "kiro_cli_release", error))?;
        _mode = Some(state.native_sdks.kiro_mode_lock(uid).lock_owned().await);
        if state
            .native_sdks
            .loaded_uids()
            .iter()
            .any(|loaded| loaded == uid)
        {
            // An existing CLI receipt may be replayed after the user has switched
            // back to SDK. A new launch must never interrupt that later instance.
            let replay = service
                .list(0, usize::MAX)
                .await
                .map_err(failure)?
                .iter()
                .any(|record| record.request_id() == request_id);
            if !replay {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "sdk_session_busy",
                    "该 Kiro 会话已在 SDK 模式中打开，请先停止再启动 CLI 终端",
                ));
            }
        }
        build_spec(&entry, &cwd, Some((sid.to_owned(), uid.to_owned())))?
    } else {
        spec
    };
    let parent = body.parent.resolve(&state, hub.is_some()).await?;
    let spec = spec
        .with_continuation(continuation)
        .with_launch_parent(parent);
    let spec = codex_provider_socket(&state, service, &entry, spec).await?;
    let record = service.create(request_id, spec).await.map_err(failure)?;
    response(project(&record), permit).await
}

async fn codex_provider_socket(
    state: &AppState,
    service: &crate::lifecycle::service::LifecycleService,
    entry: &crate::lifecycle::launcher::Entry,
    spec: crate::lifecycle::model::LaunchSpec,
) -> Result<crate::lifecycle::model::LaunchSpec, ApiError> {
    if entry.source != Source::Codex || service.codex_remote_socket(entry).is_none() {
        return Ok(spec);
    }
    let Some(sdk) = state
        .codex_sdk
        .as_ref()
        .filter(|_| state.codex_sdk_available())
    else {
        return Ok(spec);
    };
    let id = match spec.launch() {
        crate::lifecycle::model::Launch::Resume { sid, .. } => Some(sid.as_str()),
        _ => None,
    };
    let socket = sdk.launch_socket(id).await.map_err(super::codex_sdk::rpc)?;
    Ok(spec.with_codex_socket(socket))
}

#[derive(Deserialize)]
pub struct TakeoverRequest {
    uid: String,
    #[serde(default)]
    #[serde(rename = "request_id")]
    _request_id: Option<String>,
    #[serde(default)]
    #[serde(rename = "adapter_id")]
    _adapter_id: Option<String>,
    #[serde(default)]
    force: bool,
    #[serde(default)]
    cols: Option<u16>,
    #[serde(default)]
    rows: Option<u16>,
}
/// Takeover: reuse a managed console, ask before replacing an external
/// CLI, then resume the exact catalog identity in its recorded cwd.
async fn check_external_kiro(state: &AppState, sid: &str) -> Result<(), ApiError> {
    if let Some(scanner) = &state.proc_scan {
        let snapshot = scanner.snapshot(true).await.map_err(|_| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "kiro_observation",
                "无法核对 Kiro 外部会话状态",
            )
        })?;
        if snapshot
            .scan
            .kiro_acp
            .contains_key(&sid.to_ascii_lowercase())
        {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "sdk_session_busy",
                "该 Kiro 会话由外部 ACP 程序运行；当前仅可查看，请先在原程序结束会话。",
            ));
        }
    }
    Ok(())
}

pub async fn takeover(
    State(state): State<AppState>,
    body: Result<Json<TakeoverRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    // The operation owns admission through completion, even if its HTTP caller
    // times out while the lifecycle coordinator is still starting the host.
    tokio::spawn(async move { takeover_owned(state, body).await })
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "lifecycle_operation_unknown",
                "会话操作结果未知，请核对原会话状态",
            )
        })?
}

async fn takeover_owned(
    state: AppState,
    body: Result<Json<TakeoverRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let service = enabled(&state)?;
    let permit = admit(&state).await?;
    let body = parse_body(body)?;
    let _transfer_guard = match &state.transfer {
        Some(service) => Some(service.session_guard(&body.uid).await),
        None => None,
    };
    let request_id = crate::lifecycle::store::fresh_request_id()
        .map_err(|_| failure(ServiceError::Store(StoreError::RandomUnavailable)))?;
    crate::terminal::terminal_size(body.cols.unwrap_or(120), body.rows.unwrap_or(32))?;
    let _claude_mode = if body.uid.starts_with("claude:") {
        Some(
            state
                .native_sdks
                .mode_lock("claude", &body.uid)
                .lock_owned()
                .await,
        )
    } else {
        None
    };
    let (scope, cwd, native_model, receipt) = resolve_resume(&state, body.uid, true).await?;
    let source = source_of(&scope).ok_or_else(invalid)?;
    let _mode = if _claude_mode.is_none()
        && matches!(
            source,
            Source::Kiro
                | Source::Droid
                | Source::Claude
                | Source::Omp
                | Source::Codebuddy
                | Source::Grok
                | Source::Agy
        ) {
        Some(
            state
                .native_sdks
                .mode_lock(&scope.source, &scope.uid)
                .lock_owned()
                .await,
        )
    } else {
        None
    };
    if source == Source::Droid {
        state
            .native_sdks
            .droid_cli_available(&scope.uid, &scope.session_id)
            .await
            .map_err(|e| ApiError::new(StatusCode::CONFLICT, "sdk_session_busy", e))?;
    }
    if source == Source::Kiro {
        check_external_kiro(&state, &scope.session_id).await?;
    }
    if source == Source::Kiro && state.native_sdks.loaded_uids().contains(&scope.uid) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "sdk_session_busy",
            "该 Kiro 会话正在 SDK 模式中运行，请先停止 SDK 会话再切换到 CLI 终端。",
        ));
    }
    if matches!(
        source,
        Source::Claude
            | Source::Omp
            | Source::Grok
            | Source::Agy
            | Source::Codebuddy
            | Source::Droid
    ) && (state.native_sdks.loaded_uids().contains(&scope.uid)
        || (receipt.is_some() && state.native_sdks.claude_sdk_bound(&scope.uid)))
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "sdk_session_busy",
            "此会话正在 SDK 模式运行，请先停止会话，再启动 CLI",
        ));
    }
    let processes = external_processes_with_receipt(&state, &scope.uid, receipt.as_ref()).await?;
    if processes.unresolved && !processes.hosted {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "session_owner_unknown",
            "Droid 执行者身份尚未确认，不能启动第二个实例；请等待原生身份可核实后重试接管",
        ));
    }
    if let Some((host, instance)) = &processes.managed_fork {
        let records = shared_records(&state, service, false).await?;
        let mut matches = records.iter().filter(|record| {
            record.host_name() == host
                && record.instance_id() == instance
                && record.spec().source() == source
                && record.state() == crate::lifecycle::model::State::Running
                && !record.cancel_requested()
        });
        if let Some(record) = matches.next()
            && matches.next().is_none()
        {
            let mut value = project(record);
            value["action"] = json!("reused");
            value["reused_process"] = json!(true);
            return response(value, permit).await;
        }
    }
    if processes.raw && processes.pids.is_empty() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "takeover_superseded",
            "该回滚分支的运行实例已转移到更新的子会话，请先处理当前子会话",
        ));
    }
    let external: Vec<i64> = processes
        .pids
        .iter()
        .copied()
        .filter(|pid| *pid > 0)
        .collect();
    let entry = select_entry(service, source, true)?.clone();
    let shared_sdk = match (&state.codex_sdk, service.codex_remote_socket(&entry)) {
        (Some(sdk), Some(_)) => sdk.shares_thread(&scope.session_id).await,
        _ => false,
    };
    if !external.is_empty() && !processes.hosted && !shared_sdk && !body.force {
        return response(
            json!({"needs_confirm":true,"pids":external,
                "reason": if processes.tmux {"会话正在 tmux 中运行；当前宿主不能直接附加该 pane"}
                    else {"会话正在运行, 且不在受管终端里"}}),
            permit,
        )
        .await;
    }
    let killed = if !external.is_empty() && !processes.hosted && !shared_sdk && body.force {
        let outcome = processes
            .scanner
            .stop_observed(&external, processes.observation.as_ref())
            .await
            .map_err(|error| {
                ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "process_control_unavailable",
                    format!("无法结束外部会话进程：{error:?}"),
                )
            })?;
        if source == Source::Droid || cfg!(windows) {
            // A failed signal or a new external resume cannot count as a handoff.
            let remaining =
                external_processes_with_receipt(&state, &scope.uid, receipt.as_ref()).await?;
            if !outcome.remaining.is_empty() || !remaining.pids.is_empty() || remaining.unresolved {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "takeover_incomplete",
                    "仍检测到执行者或身份未知，接管未启动新实例",
                ));
            }
        }
        !outcome.killed.is_empty()
    } else {
        false
    };
    let cwd = cwd.ok_or_else(|| {
        ApiError::new(
            StatusCode::CONFLICT,
            "launch_cwd_unknown",
            "该会话没有记录可用的工作目录；请通过创建接口明确指定目录续接",
        )
    })?;
    let spec = if receipt.is_some() {
        LaunchSpec::with_launch(
            source,
            entry.id.clone(),
            std::path::Path::new(&cwd),
            Launch::Resume {
                sid: scope.session_id,
                uid: scope.uid,
                initialize: true,
            },
        )
        .map_err(|_| invalid())?
    } else {
        build_spec(&entry, &cwd, Some((scope.session_id, scope.uid)))?
    };
    let spec = if source == Source::Agy {
        spec.with_resume_model(
            native_model.filter(|m| crate::lifecycle::models::valid_resume_model(m)),
        )
        .map_err(|_| invalid())?
    } else {
        spec
    };
    let spec = codex_provider_socket(&state, service, &entry, spec).await?;
    let record = service
        .create(request_id.clone(), spec)
        .await
        .map_err(failure)?;
    let mut value = project(&record);
    value["action"] = json!(if killed {
        "killed"
    } else if processes.hosted || record.request_id() != request_id {
        "reused"
    } else {
        "started"
    });
    response(value, permit).await
}

#[derive(Deserialize)]
pub struct CheckDirsBody {
    paths: Vec<String>,
}

/// Read-only exact directory checks; no parent enumeration or completion limit.
pub async fn check_dirs(
    State(state): State<AppState>,
    body: Result<Json<CheckDirsBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let service = enabled(&state)?;
    let permit = admit(&state).await?;
    let body = parse_body(body)?;
    let directories = service
        .existing_directories(body.paths)
        .await
        .map_err(failure)?;
    response(json!({"directories": directories}), permit).await
}

#[derive(Deserialize)]
pub struct CompleteDirQuery {
    #[serde(default)]
    path: String,
    #[serde(default)]
    limit: Option<usize>,
}
/// Absolute-directory completion, with the typed spelling
/// preserved.
pub async fn complete_dir(
    State(state): State<AppState>,
    query: Result<Query<CompleteDirQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let service = enabled(&state)?;
    let permit = admit(&state).await?;
    let Query(query) = query.map_err(|_| invalid())?;
    let directories = service
        .complete_directories(query.path, query.limit.unwrap_or(DEFAULT_COMPLETIONS))
        .await
        .map_err(|error| match error {
            ServiceError::Launcher(_) => {
                ApiError::new(StatusCode::BAD_REQUEST, "invalid_path", "启动目录路径无效")
            }
            other => failure(other),
        })?;
    response(json!({"directories":directories}), permit).await
}

#[derive(Deserialize)]
pub struct ModelsQuery {
    source: Source,
    #[serde(default)]
    refresh: Option<String>,
}
/// The new-session picker's model and effort choices for one source's CLI.
pub async fn models(
    State(state): State<AppState>,
    query: Result<Query<ModelsQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let service = enabled(&state)?;
    let permit = admit(&state).await?;
    let Query(query) = query.map_err(|_| invalid())?;
    let refresh = query
        .refresh
        .as_deref()
        .is_some_and(|v| matches!(v, "1" | "true"));
    let catalog = service
        .models(query.source, refresh)
        .await
        .map_err(failure)?;
    response(json!(catalog), permit).await
}

/// This machine's agent CLIs with their versions and latest manual update.
pub async fn clients(State(state): State<AppState>) -> Result<Response, ApiError> {
    let service = enabled(&state)?;
    let permit = admit(&state).await?;
    let clients = service.clients().await.map_err(failure)?;
    response(json!({ "clients": clients }), permit).await
}

#[derive(Deserialize)]
pub struct ClientUpdateRequest {
    id: String,
}
/// Start one CLI's own `update` in the background; the page polls
/// `GET /api/clients` for the outcome.
pub async fn client_update(
    State(state): State<AppState>,
    body: Result<Json<ClientUpdateRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let service = enabled(&state)?;
    let permit = admit(&state).await?;
    let body = parse_body(body)?;
    match service.start_client_update(body.id) {
        Ok(()) => response(json!({ "started": true }), permit).await,
        Err(UpdateError::Unknown) => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "unknown_client",
            "这台机器没有配置该客户端",
        )),
        Err(UpdateError::Running) => Err(ApiError::new(
            StatusCode::CONFLICT,
            "client_update_running",
            "该客户端正在更新，请等它结束",
        )),
    }
}

#[derive(Deserialize)]
pub struct CancelRequest {
    record_id: String,
    instance_id: String,
}
pub async fn cancel(
    State(state): State<AppState>,
    body: Result<Json<CancelRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let service = enabled(&state)?;
    let permit = admit(&state).await?;
    let body = parse_body(body)?;
    if body.record_id.len() != 32 || body.instance_id.len() != 32 {
        return Err(invalid());
    }
    let record = service
        .cancel(body.record_id, body.instance_id)
        .await
        .map_err(failure)?;
    response(project(&record), permit).await
}

/// Discard for the Rust receipt ledger: a finished
/// (Exited/Failed) or durably cancelled receipt leaves the sidebar's pending
/// list. A receipt whose instance may still run is 409 and must be stopped first.
/// The input the conversation service retained for the receipt goes with
/// it (`Store::forget_launch_unshared`): otherwise `conversation/drafts`
/// keeps advertising the deleted session and the sidebar rebuilds its row.
/// A native alias left by a session already moved to trash does not keep
/// that draft.
pub async fn discard(
    State(state): State<AppState>,
    body: Result<Json<CancelRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let service = enabled(&state)?;
    let permit = admit(&state).await?;
    let body = parse_body(body)?;
    if body.record_id.len() != 32 || body.instance_id.len() != 32 {
        return Err(invalid());
    }
    let record = service
        .discard(body.record_id, body.instance_id)
        .await
        .map_err(|error| match error {
            ServiceError::NotReady => ApiError::new(
                StatusCode::CONFLICT,
                "launch_not_finished",
                "该创建实例尚未退出或取消，不能丢弃；请先停止它",
            ),
            other => failure(other),
        })?;
    // An SSH session's final screen (and recordings from older hosts) belong
    // to its receipt: 删除 removes them.
    if record.spec().source() == crate::lifecycle::model::Source::Shell
        && let Some(terminal) = &state.terminal
    {
        let root = terminal.directory().to_path_buf();
        let name = record.host_name().to_owned();
        let _ = tokio::task::spawn_blocking(move || {
            crate::terminal::final_screen::remove_for_host(&root, &name)
        })
        .await;
    }
    forget_discarded_launch(&state, record.record_id()).await?;
    super::trash::trash_new_assigned(&state, &record).await;
    response(project(&record), permit).await
}

/// Session UIDs currently in the published inventory. `None` if the catalog
/// cannot be read: callers then treat every native alias as live.
pub(super) async fn live_session_uids(state: &AppState) -> Option<HashSet<String>> {
    state
        .reader
        .run_wait(&state.shutdown, |store| {
            let document = store.list_recent()?;
            Ok(document["sessions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|row| row["uid"].as_str().map(str::to_owned))
                .collect())
        })
        .await
        .ok()
}

pub(super) async fn forget_discarded_launch(
    state: &AppState,
    record_id: &str,
) -> Result<(), ApiError> {
    let Some(conversations) = &state.conversations else {
        return Ok(());
    };
    let store = conversations.store.clone();
    let record_id = record_id.to_owned();
    let live = live_session_uids(state).await;
    tokio::task::spawn_blocking(move || store.forget_launch_unshared(&record_id, live.as_ref()))
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "conversation_storage",
                "草稿清理任务失败",
            )
        })?
        .map_err(|error| {
            ApiError::new(
                StatusCode::from_u16(error.status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                error.code,
                error.message,
            )
        })?;
    Ok(())
}

// ------------------------------------------------------------------ session stop
#[derive(Deserialize)]
pub struct StopRequest {
    #[serde(default)]
    uid: String,
    #[serde(default)]
    mode: Option<String>,
}
fn invalid_stop() -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        "invalid_stop_request",
        "停止请求格式或会话 UID 无效",
    )
}
/// Use guarded host control for a managed instance and
/// the same native SID/file/process-tree evidence for an external CLI.
pub async fn stop(
    State(state): State<AppState>,
    body: Result<Json<StopRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let service = enabled(&state)?;
    if state.terminal.is_none() || state.runtime.is_none() {
        return Err(ApiError::unavailable("受管实例停止"));
    }
    let permit = admit(&state).await?;
    let body = body.map(|Json(value)| value).map_err(|error| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "body_too_large",
                "停止请求体过大",
            )
        } else {
            invalid_stop()
        }
    })?;
    let uid = body.uid;
    let _mode = match uid.split_once(':') {
        Some((src, _))
            if matches!(
                src,
                "kiro" | "droid" | "claude" | "omp" | "codebuddy" | "grok" | "agy"
            ) =>
        {
            Some(state.native_sdks.mode_lock(src, &uid).lock_owned().await)
        }
        _ => None,
    };
    // Index catalog: an unknown UID is 404 ("会话不存在").
    // Subagent/unsupported/ambiguous rows proceed to the runtime lookup, which
    // can only ever match a verified main-session scope.
    let known = {
        let uid = uid.clone();
        state
            .reader
            .run_wait(&state.shutdown, move |store| {
                Ok(!matches!(
                    store.native_catalog()?.verified_scope(&uid),
                    Err(crate::runtime::AssociationReason::NativeMissing)
                ))
            })
            .await?
    };
    if !known {
        if uid.starts_with("claude:") && body.mode.as_deref() == Some("cli") {
            let records = shared_records(&state, service, true).await?;
            let mut matches = records.iter().filter(|record| {
                record.declared_uid() == Some(uid.as_str())
                    && record.spec().launch().initializes_claude()
                    && !matches!(record.state(), LaunchState::Exited | LaunchState::Failed)
            });
            if let Some(record) = matches.next()
                && matches.next().is_none()
            {
                let stopped = service
                    .cancel(record.record_id().into(), record.instance_id().into())
                    .await
                    .map_err(failure)?;
                let exited = stopped.state() == LaunchState::Exited;
                return response(
                    json!({"ok":true,"stopped":exited,
                    "stage":if exited { "stopped" } else { "uncertain" }}),
                    permit,
                )
                .await;
            }
        }
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "session_missing",
            "会话不存在",
        ));
    }
    let external = external_processes(&state, &uid).await?;
    let observed = super::runtime::observe(&state)
        .await?
        .ok_or_else(|| ApiError::unavailable("受管实例停止"))?;
    let targets: Vec<&ptyhost_client::BoundTarget> = observed
        .hosts
        .iter()
        .filter_map(|host| host.bound_target())
        .filter(|target| {
            external.managed_fork.as_ref().map_or_else(
                || target.uid() == uid,
                |(name, instance)| target.name() == name && target.instance_id() == instance,
            )
        })
        .collect();
    if targets.is_empty() && external.raw && external.pids.is_empty() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "stop_superseded",
            "该回滚分支已不是当前运行分支，未停止共享的子会话",
        ));
    }
    let sdk_stopped = if body.mode.as_deref() != Some("cli")
        && let Some(sdk) = &state.codex_sdk
    {
        let selected = uid.clone();
        let scope = state
            .reader
            .run(move |store| store.native_scope(&selected, ""))
            .await;
        if let Ok(scope) = scope
            && scope.source == "codex"
            && sdk
                .has_live_tree(&scope.session_id)
                .await
                .map_err(super::codex_sdk::rpc)?
        {
            sdk.stop_thread(&scope.session_id)
                .await
                .map_err(super::codex_sdk::rpc)?;
            true
        } else {
            false
        }
    } else {
        false
    };
    if targets.is_empty() {
        let pids: Vec<i64> = external.pids.into_iter().filter(|pid| *pid > 0).collect();
        if pids.is_empty() {
            return response(
                json!({"ok":true,"stopped":sdk_stopped,"tmux":external.tmux,
                    "external_detection":"proc_scan"}),
                permit,
            )
            .await;
        }
        let killed = external
            .scanner
            .stop_observed(&pids, external.observation.as_ref())
            .await
            .map_err(|error| {
                ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "process_control_unavailable",
                    format!("无法结束外部会话进程：{error:?}"),
                )
            })?;
        if cfg!(windows) && (!killed.remaining.is_empty() || killed.killed.is_empty()) {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "stop_incomplete",
                "无法确认外部 CLI 已退出，未切换会话。",
            ));
        }
        return response(
            json!({"ok":true,"stopped":sdk_stopped || !killed.killed.is_empty(),"tmux":external.tmux,
                "external_detection":"proc_scan"}),
            permit,
        )
        .await;
    }
    // A stopped tree cannot consume EOF/HUP; resume it before the ordinary
    // guarded shutdown so paused descendants are not left orphaned.
    if let [target] = targets.as_slice()
        && let Some(host) = observed.hosts.iter().find(|host| {
            host.instance_id.as_deref() == Some(target.instance_id())
                && host.summary.name == target.name()
        })
        && let crate::runtime::ProcessEvidence::Verified { child, .. } = host.process
        && crate::runtime::freeze::frozen(child)
    {
        crate::runtime::freeze::set(child, false)
            .await
            .map_err(|error| {
                ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "freeze_resume_failed",
                    format!("停止前无法恢复冻结进程：{error}；请先恢复运行后重试"),
                )
            })?;
    }
    let session = observed.sessions.get(&uid);
    let candidate = match targets.as_slice() {
        [target] => crate::lifecycle::service::StopCandidate::Instance(Box::new((*target).clone())),
        [_, _, ..] => crate::lifecycle::service::StopCandidate::Unknown,
        [] => match session.map(|session| session.state) {
            Some(crate::runtime::RunState::Exited) => {
                crate::lifecycle::service::StopCandidate::Exited
            }
            Some(crate::runtime::RunState::Unknown | crate::runtime::RunState::Running) => {
                crate::lifecycle::service::StopCandidate::Unknown
            }
            None => crate::lifecycle::service::StopCandidate::NoInstance,
        },
    };
    let outcome = service
        .stop_session(uid, candidate)
        .await
        .map_err(failure)?;
    use crate::lifecycle::service::StopStage;
    match outcome.stage {
        StopStage::NoInstance => {
            response(
                json!({"ok":true,"stopped":false,"tmux":false,"external_detection":"proc_scan"}),
                permit,
            )
            .await
        }
        StopStage::Unknown => {
            let reason = session
                .and_then(|session| session.reason)
                .and_then(|reason| serde_json::to_value(reason).ok())
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_else(|| "duplicate_host".into());
            Err(ApiError::new(
                StatusCode::CONFLICT,
                "run_state_unknown",
                format!(
                    "该会话的受管实例运行状态未知（{reason}），未发送任何停止指令；未知不等于已退出，请稍后重试或检查宿主"
                ),
            ))
        }
        stage => {
            let explanation = match stage {
                StopStage::Graceful => "CLI 已在收到 Ctrl-D 后自行退出",
                StopStage::Stopped => "CLI 未响应 Ctrl-D，已由宿主执行受保护停止并确认退出",
                StopStage::AlreadyExited => "该受管实例此前已退出；未发送任何停止指令",
                _ => {
                    "已发送 Ctrl-D 与宿主受保护停止，但在限时内未观察到退出；结果不确定，不会自动重试，也不会按 PID 强杀"
                }
            };
            let mut value = serde_json::to_value(&outcome).map_err(|_| invalid_stop())?;
            value["ok"] = json!(true);
            value["tmux"] = json!(false);
            value["external_detection"] = json!("proc_scan");
            value["explanation"] = json!(explanation);
            response(value, permit).await
        }
    }
}

#[derive(Deserialize)]
pub struct FreezeRequest {
    uid: String,
    record_id: Option<String>,
    launch_id: Option<String>,
    instance_id: String,
    frozen: bool,
    #[serde(default)]
    _page_id: String,
    #[serde(default)]
    _trace_id: String,
    #[serde(default)]
    _build: String,
}

/// Pin the current managed instance and its verified OS incarnation. No host
/// protocol change is needed, so existing sessions remain available.
pub async fn freeze(
    State(state): State<AppState>,
    body: Result<Json<FreezeRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    enabled(&state)?;
    let permit = admit(&state).await?;
    let body = parse_body(body)?;
    let launch = match (
        body.uid.strip_prefix("tmux:"),
        &body.record_id,
        &body.launch_id,
    ) {
        (Some(name), Some(record), Some(launch)) => Some(
            super::terminal::launch_target(&state, name, record, launch, &body.instance_id).await?,
        ),
        (None, None, None) => None,
        _ => return Err(invalid()),
    };
    let observed = super::runtime::observe(&state)
        .await?
        .ok_or_else(|| ApiError::unavailable("会话冻结"))?;
    let targets: Vec<_> = observed
        .hosts
        .iter()
        .filter(|host| {
            host.instance_id.as_deref() == Some(body.instance_id.as_str())
                && match &launch {
                    Some(target) => host.summary.name == target.name(),
                    None => host
                        .bound_target()
                        .is_some_and(|target| target.uid() == body.uid),
                }
        })
        .collect();
    let [host] = targets.as_slice() else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "freeze_instance_changed",
            "运行实例已变化或不可确认，请刷新后重试",
        ));
    };
    let crate::runtime::ProcessEvidence::Verified { child, .. } = host.process else {
        return Err(ApiError::unavailable("进程身份验证"));
    };
    let count = crate::runtime::freeze::set(child, body.frozen)
        .await
        .map_err(|error| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "freeze_failed",
                format!("无法冻结或恢复会话进程：{error}"),
            )
        })?;
    if let Some(audit) = &state.audit {
        audit.record(crate::audit::query::ServerEvent {
            event: "session.freeze", category: "terminal", severity: "info",
            uid: &body.uid, trace_id: &body._trace_id, page_id: &body._page_id,
            build: &body._build,
            data: json!({"frozen":body.frozen,"instance_id":body.instance_id,"process_count":count}),
        });
    }
    response(
        json!({"ok":true,"frozen":body.frozen,"instance_id":body.instance_id,
        "process_count":count}),
        permit,
    )
    .await
}
