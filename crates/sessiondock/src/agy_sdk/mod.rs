//! Native Agy headless NDJSON bridge. No PTY, mirror writes or approval emulation.
//! See docs/agy-sdk.md for the verified protocol and coexistence boundary.
mod actions;
mod actor;
mod context;
mod control;
mod control_log;
mod echo;
mod project;
mod swarm;
mod transcript;
mod transport;

use crate::sessions::agy::TranscriptModel;
use actor::{Runtime, actor};
use project::{flush_dirty_publish, insert_before_pending_users, project, project_frame};

use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
};
pub(crate) use swarm::read_board;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use transport::{Native, ProcessConfig};

// Init, the creation receipt and the catalog URI can spell the same cwd
// differently, especially on Windows (verbatim paths vs forward slashes).
fn same_cwd(left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }
    let (left, right) = (std::path::Path::new(left), std::path::Path::new(right));
    left.is_absolute()
        && right.is_absolute()
        && matches!((left.canonicalize(), right.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

pub struct Bridge {
    process: Arc<ProcessConfig>,
    mirror: PathBuf,
    shutdown: CancellationToken,
    sessions: Mutex<Sessions>,
    creates: tokio::sync::Mutex<HashMap<String, Result<Value, String>>>,
    history_actions: tokio::sync::Mutex<HashMap<String, Value>>,
}

#[derive(Default)]
struct Sessions {
    keys: HashMap<String, Arc<Live>>,
    native: HashMap<String, Arc<Live>>,
}

struct Live {
    sid: String,
    cwd: String,
    data: Mutex<Data>,
    events: crate::sdk_frames::Frames,
    commands: mpsc::UnboundedSender<Command>,
    stop: CancellationToken,
    done: CancellationToken,
    context_read: tokio::sync::Mutex<()>,
    compact_operation: tokio::sync::Mutex<()>,
}

struct Data {
    seq: u64,
    items: crate::sdk_frames::Rows,
    receipts: HashMap<String, Value>,
    steers: Vec<Steer>,
    steer_outcomes: HashMap<String, Result<Value, String>>,
    outstanding: usize,
    active: Option<String>,
    rewound_foreground: Option<String>,
    active_launch: Option<LaunchSettings>,
    foreground_idle: bool,
    cancel_pending: bool,
    cancel_error: Option<String>,
    cancelling: bool,
    model: Option<String>,
    // The native selection can fill in a continuation's model without becoming
    // an explicit setting for future launches.
    observed_model: Option<String>,
    model_notice: Option<TranscriptModel>,
    effort: Option<String>,
    error: Option<String>,
    error_kind: Option<&'static str>,
    last_turn: Value,
    diagnostics: String,
    usage: Value,
    step_usage: Value,
    context_usage: Value,
    compact: Value,
    usage_errors: Value,
    mode: Option<String>,
    runtime: Option<Turn>,
    // Set when a started native runtime exits or is not retained. Explicit
    // open/create keeps this false until stop or a started runtime closes.
    closed: bool,
}

impl Data {
    fn can_revert_foreground(&self) -> bool {
        self.outstanding == 1
            && self.active.is_some()
            && self.foreground_idle
            && !self.cancel_pending
    }

    fn launch_change_pending(&self) -> bool {
        self.active_launch.as_ref().is_some_and(|active| {
            active.model != self.model || active.effort != self.effort || active.mode != self.mode
        })
    }

    fn foreground_request(&self) -> Option<&str> {
        self.active.as_deref().map(|active| {
            self.steers
                .iter()
                .rfind(|steer| steer.fifo || steer.after_cancel)
                .map(|steer| steer.id.as_str())
                .or(self.rewound_foreground.as_deref())
                .unwrap_or(active)
        })
    }

    fn consumed(&self, request: &str) -> bool {
        self.rewound_foreground.as_deref() == Some(request)
            || self.items.iter().any(|item| {
                item["role"] == "user"
                    && item["request_id"] == request
                    && item["native_echo"] == true
            })
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Turn {
    id: String,
    text: String,
    model: Option<String>,
    effort: Option<String>,
    mode: Option<String>,
    #[serde(default)]
    recovering: bool,
    #[serde(default)]
    persistent: bool,
    #[serde(default)]
    runtime_id: String,
    #[serde(default)]
    stdout_offset: u64,
    #[serde(default)]
    idle_checkpoint: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rewound_foreground: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    first_native_step: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    continuation_launch: Option<LaunchSettings>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Steer {
    id: String,
    text: String,
    #[serde(default)]
    received_at: Option<String>,
    #[serde(default)]
    fifo: bool,
    #[serde(default)]
    after_cancel: bool,
}

impl Steer {
    fn item(&self) -> Value {
        json!({"id":format!("agy:request:{}",self.id),"role":"user","content":self.text,
            "request_id":self.id,"steered":!self.fifo,"fifo_control":self.fifo,"status":"queued",
            "received_at":self.received_at})
    }
}

fn is_control_input(item: &Value) -> bool {
    item["steered"] == true || item["fifo_control"] == true
}

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct LaunchSettings {
    model: Option<String>,
    effort: Option<String>,
    mode: Option<String>,
}

impl LaunchSettings {
    fn active_for_turn(turn: &Turn) -> Self {
        turn.continuation_launch
            .clone()
            .unwrap_or_else(|| Self::for_turn(turn))
    }

    fn can_continue_from(&self, active: &Self) -> bool {
        self.mode == active.mode
            && self.effort == active.effort
            && (self.model == active.model || self.model.is_some())
    }

    fn for_turn(turn: &Turn) -> Self {
        Self {
            model: turn.model.clone(),
            effort: turn.effort.clone(),
            mode: turn.mode.clone(),
        }
    }

    fn requested(data: &Data, input: &Value) -> Self {
        Self {
            model: choice(input, "model").or_else(|| data.model.clone()),
            effort: choice(input, "effort").or_else(|| data.effort.clone()),
            mode: choice(input, "mode").or_else(|| data.mode.clone()),
        }
    }
}

pub(crate) const FIFO_DEFERRED: &str = "agy_sdk_fifo_deferred";
pub(crate) const STEER_DEFERRED: &str = "agy_sdk_steer_settings_pending";

pub(crate) fn fifo_ready(raw: &Value, input: &Value) -> bool {
    let launch = &raw["fifo_continuation"];
    let Ok(active) = serde_json::from_value::<LaunchSettings>(launch["active"].clone()) else {
        return false;
    };
    let selected = |field| choice(input, field).or_else(|| choice(&launch["defaults"], field));
    LaunchSettings {
        model: selected("model"),
        effort: selected("effort"),
        mode: selected("mode"),
    }
    .can_continue_from(&active)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Binding {
    sid: String,
    cwd: String,
    turn: Turn,
    #[serde(default)]
    steers: Vec<Steer>,
}

impl Binding {
    fn newer_fifo_model(&self, settings_written: std::time::SystemTime) -> Option<&str> {
        let applied = self.turn.continuation_launch.as_ref()?.model.as_deref()?;
        let delivery = self.steers.iter().rfind(|steer| steer.fifo)?;
        let received =
            chrono::DateTime::parse_from_rfc3339(delivery.received_at.as_deref()?).ok()?;
        // Older adapters checkpointed the switched model only in the binding.
        // A settings choice written after delivery still takes precedence.
        (settings_written < received.into()).then_some(applied)
    }
}

fn log_turn(level: &str, event: &str, live: &Live, turn: &Turn, mut fields: Value) {
    fields["source"] = json!("agy");
    fields["session_id"] = json!(live.sid);
    fields["delivery_id"] = json!(turn.id);
    fields["runtime_id"] = json!(if turn.runtime_id.is_empty() {
        &turn.id
    } else {
        &turn.runtime_id
    });
    fields["recovering"] = json!(turn.recovering);
    crate::log::transition(level, event, fields);
}

fn log_step(live: &Live, turn: &Turn, native: &Native, step: &Value, idle: bool) {
    // Bound volume to relevant native boundaries, never per-token output.
    let kind = step["step_type"].as_str().unwrap_or_default();
    if step["state"] == "DONE" && matches!(kind, "user_input" | "agent_response" | "error_message")
    {
        log_turn(
            "info",
            "agy.sdk.step",
            live,
            turn,
            json!({"native_pid":native.pid(),"stdout_offset":native.stdout_offset,"idle":idle,
                "step":step["step_index"].as_u64(),"kind":kind,
                "text_bytes":step["text_delta"].as_str().map(str::len).unwrap_or(0)}),
        );
    }
}

enum Command {
    Turn(TurnRequest),
    Steer(Steer, Option<Value>, oneshot::Sender<Result<Value, String>>),
    Interrupt(String, oneshot::Sender<Result<Value, String>>),
    Rename(String, oneshot::Sender<Result<Value, String>>),
    History(String, Value, oneshot::Sender<Result<Value, String>>),
}

enum TurnRequest {
    Submit(Value, oneshot::Sender<Result<Value, String>>),
    Recover(Turn),
}

pub fn new(
    config: &crate::config::Config,
    shutdown: CancellationToken,
) -> io::Result<Option<Arc<Bridge>>> {
    let (Some(mirror), Some(home), Some(launcher)) =
        (&config.roots.agy, &config.agy_home, &config.launcher_config)
    else {
        return Ok(None);
    };
    let launcher = crate::lifecycle::launcher::read_config(launcher)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "agy_sdk_launcher_config"))?;
    let Some(profile) = launcher
        .profiles
        .into_iter()
        .find(|profile| profile.source == crate::lifecycle::model::Source::Agy)
    else {
        return Ok(None);
    };
    let process = ProcessConfig::new(
        profile,
        home.clone(),
        config.proc_root.clone(),
        config.state_dir.as_ref(),
    )?;
    Ok(Some(Arc::new(Bridge {
        process: Arc::new(process),
        mirror: mirror.clone(),
        shutdown,
        sessions: Mutex::new(Sessions::default()),
        creates: tokio::sync::Mutex::new(HashMap::new()),
        history_actions: tokio::sync::Mutex::new(HashMap::new()),
    })))
}

pub(crate) fn capabilities() -> Value {
    json!({"send":true,"create":true,"resume":true,"stream":true,
        "rename":true,"interrupt":true,"steer":true,"respond":false,"approvals":false,"questions":false,
        "fork":true,"fork_before":true,"revert":true,"compact":true,
        "models":true,"model_per_turn":true,"shared_tui":false,"usage":true,"settings":true,"mode":true,"restore_active_settings":true,
        "limitations":["Agy headless 由原生策略允许或软拒绝审批；stream-json 不支持 control_request/control_response。",
        "独立 TUI 与 SDK 没有共享运行时；原生数据库被外部进程打开时拒绝恢复/发送。",
        "前台空闲时，目录中的模型及强度档位可在原进程切换；权限模式变更仍在完整回合结束后重建进程。"]})
}

fn text(value: &Value, field: &str) -> Result<String, String> {
    value[field]
        .as_str()
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| format!("agy_sdk_missing_{field}"))
}

fn choice(value: &Value, field: &str) -> Option<String> {
    value[field]
        .as_str()
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn key(target: &Value) -> Result<String, String> {
    let uid = text(target, "uid")?;
    Ok(match choice(target, "agent") {
        Some(agent) => format!("{uid}:{agent}"),
        None => uid,
    })
}

impl Bridge {
    pub(crate) async fn resource_process_owners(
        &self,
        identities: &[(String, String)],
    ) -> Vec<(String, process_links::Process)> {
        if identities.is_empty() {
            return Vec::new();
        }
        let (Some(directory), Some(adapter_dir)) =
            (&self.process.host_dir, &self.process.adapter_dir)
        else {
            return Vec::new();
        };
        let present = crate::native_sdk::resources::present_checkpoints(adapter_dir);
        if present.is_empty() {
            return Vec::new();
        }
        let mut owners = Vec::new();
        for (uid, sid) in identities {
            if !present.contains(sid.as_str()) || transport::validate_sid(sid).is_err() {
                continue;
            }
            let Ok(Some(binding)) = self.read_binding(sid) else {
                continue;
            };
            if binding.sid != *sid {
                continue;
            }
            let runtime = if binding.turn.runtime_id.is_empty() {
                &binding.turn.id
            } else {
                &binding.turn.runtime_id
            };
            if let Some(process) = crate::native_sdk::resources::hosted_process(
                &self.process.proc_root,
                directory,
                &host_key(sid, runtime),
            )
            .await
            {
                owners.push((uid.clone(), process));
            }
        }
        owners
    }

    pub async fn stop(&self, uid: &str) -> Result<bool, String> {
        let Some(live) = self.sessions.lock().unwrap().keys.get(uid).cloned() else {
            return Ok(false);
        };
        let _ = live
            .events
            .send(Arc::from(json!({"method":"bridge/stopped"}).to_string()));
        live.stop.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(10), live.done.cancelled())
            .await
            .map_err(|_| "Agy SDK 停止尚未确认")?;
        self.remove_live(uid, &live);
        if let Some(path) = self.binding_path(&live.sid) {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("agy_sdk_binding: {error}")),
            }
        }
        Ok(true)
    }

    fn remove_live(&self, key: &str, live: &Arc<Live>) {
        let mut sessions = self.sessions.lock().unwrap();
        if sessions
            .keys
            .get(key)
            .is_some_and(|current| Arc::ptr_eq(current, live))
        {
            sessions.keys.remove(key);
        }
        if sessions
            .native
            .get(&live.sid)
            .is_some_and(|current| Arc::ptr_eq(current, live))
        {
            sessions.native.remove(&live.sid);
        }
    }

    async fn evict_transient(&self, key: &str, live: &Arc<Live>) {
        let idle = {
            let data = live.data.lock().unwrap();
            data.outstanding == 0 && data.runtime.is_none() && data.receipts.is_empty()
        };
        if !idle {
            return;
        }
        live.stop.cancel();
        let _ =
            tokio::time::timeout(std::time::Duration::from_secs(5), live.done.cancelled()).await;
        self.remove_live(key, live);
    }

    pub(crate) async fn retire_closed(&self, uid: &str, sid: &str) -> Result<(), String> {
        let closed = self
            .sessions
            .lock()
            .unwrap()
            .keys
            .get(uid)
            .cloned()
            .filter(|live| {
                let data = live.data.lock().unwrap();
                data.outstanding == 0 && data.runtime.is_none() && data.closed
            });
        if let Some(live) = closed {
            live.stop.cancel();
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), live.done.cancelled())
                .await;
            self.remove_live(uid, &live);
        }
        if let Some(path) = self.binding_path(sid) {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("agy_sdk_binding: {error}")),
            }
        }
        Ok(())
    }

    pub(crate) async fn discard_released_creation(&self, uid: &str) -> Result<Value, String> {
        if self.sessions.lock().unwrap().keys.contains_key(uid) {
            return Err("agy_sdk_session_busy: SDK 运行时尚未释放，请先停止会话".into());
        }
        let mut creates = self.creates.lock().await;
        creates
            .retain(|_, result| result.as_ref().ok().and_then(|v| v["uid"].as_str()) != Some(uid));
        Ok(json!({"discarded":true,"native_history_preserved":true}))
    }

    pub fn loaded_uids(&self) -> Vec<String> {
        let entries: Vec<(String, Arc<Live>)> = self
            .sessions
            .lock()
            .unwrap()
            .keys
            .iter()
            .filter(|(key, _)| key.split(':').count() == 2)
            .map(|(key, live)| (key.clone(), live.clone()))
            .collect();
        entries
            .into_iter()
            .filter(|(_, live)| {
                let data = live.data.lock().unwrap();
                data.outstanding > 0 || data.runtime.is_some() || !data.closed
            })
            .map(|(key, _)| key)
            .collect()
    }

    /// Detached from the HTTP request lifetime: accepted native work survives page/SSE closure.
    pub async fn call(
        self: &Arc<Self>,
        method: &str,
        target: Value,
        input: Value,
    ) -> Result<Value, String> {
        let this = self.clone();
        let method = method.to_owned();
        tokio::spawn(async move { this.dispatch(&method, target, input).await })
            .await
            .map_err(|_| "agy_sdk_worker_failed".to_owned())?
    }

    async fn dispatch(
        self: &Arc<Self>,
        method: &str,
        target: Value,
        input: Value,
    ) -> Result<Value, String> {
        if self.shutdown.is_cancelled() {
            return Err("agy_sdk_shutdown".into());
        }
        match method {
            "models" => self.process.models(self.shutdown.clone()).await,
            "create" => self.create(target, input).await,
            "fork" | "revert" | "compact" => self.history_action(method, target, input).await,
            "usage" => { let live=self.open(&target).await?;context::refresh(&self.process, &live).await;let data=live.data.lock().unwrap();Ok(json!({"usage":data.usage,"step_usage":data.step_usage,"context_usage":data.context_usage,"usage_errors":data.usage_errors})) },
            "settings" => {
                let live=self.open(&target).await?;let mut data=live.data.lock().unwrap();
                let mut settings=LaunchSettings::requested(&data,&Value::Null);
                if input["restore_active_settings"] == true {
                    // Cancel only a pending launch change. If the old turn has
                    // ended, a late click must not revert the new runtime.
                    if let Some(active)=data.active_launch.as_ref() {
                        let (model,effort,mode)=(active.model.clone(),active.effort.clone(),active.mode.clone());
                        settings=LaunchSettings { model,effort,mode };
                    }
                } else {
                    if let Some(mode)=choice(&input,"mode") { settings.mode=Some(mode); }
                    if let Some(model)=choice(&input,"model") { settings.model=Some(model); }
                    if input.get("effort").is_some() { settings.effort=choice(&input,"effort"); }
                }
                write_settings(self.process.adapter_dir.as_deref(),&live.sid,&settings)?;
                data.model=settings.model;data.effort=settings.effort;data.mode=settings.mode;
                live.publish(&mut data);
                crate::log::transition("info", "agy.sdk.settings", json!({
                    "session_id":live.sid,"request_id":input["request_id"],"active_delivery_id":data.active,
                    "model":data.model,"effort":data.effort,"mode":data.mode,"pending_launch":data.launch_change_pending()
                }));
                Ok(json!({"settings":{"mode":data.mode,"model":data.model,"effort":data.effort},"applies":"next_turn"}))
            },
            "open" => {
                let live = self.open(&target).await?;
                self.process.check_available(live.sid.clone()).await?;
                let mut data = live.data.lock().unwrap();
                data.closed = false;
                Ok(json!({"session_id":live.sid,"cwd":live.cwd,"capabilities":capabilities(),"raw":live.raw(&data)}))
            }
            "observe_queue" => {
                self.open(&target).await?;
                Ok(Value::Null)
            }
            "reattach" => {
                match self.open_session(&target, true).await? {
                    Some(live) => Ok(json!({"attached":true,"session_id":live.sid})),
                    None => Ok(json!({"attached":false})),
                }
            }
            "recover" => {
                let live = self.open(&target).await?;
                let request = text(&input, "request_id")?;
                let data = live.data.lock().unwrap();
                data.receipts.get(&request).cloned().ok_or_else(|| "agy_sdk_recovery_missing: 未找到原宿主绑定，不会重发输入".into())
            }
            "turn" => {
                let live = self.open(&target).await?;
                if let Some(request)=choice(&input,"request_id")
                    && let Some(receipt)=live.data.lock().unwrap().receipts.get(&request).cloned()
                {return Ok(receipt);}
                let (sender, receiver) = oneshot::channel();
                live.commands.send(Command::Turn(TurnRequest::Submit(input, sender)))
                    .map_err(|_| "agy_sdk_shutdown")?;
                receiver.await.map_err(|_| "agy_sdk_shutdown".to_owned())?
            }
            "steer" | "fifo_turn" => {
                let live = self.open(&target).await?;
                let request = text(&input, "request_id")?;
                let fifo = method == "fifo_turn";
                {
                    let data = live.data.lock().unwrap();
                    if let Some(outcome) = data.steer_outcomes.get(&request) {
                        return outcome.clone();
                    }
                    if let Some(receipt) = data.receipts.get(&request) {
                        return Ok(receipt.clone());
                    }
                }
                self.process.check_available(live.sid.clone()).await?;
                let content = input["text"].as_str().ok_or("agy_sdk_missing_text")?.to_owned();
                if !fifo && content.trim().is_empty() {
                    return Err("agy_sdk_empty_steer: 引导内容不能为空".into());
                }
                if !fifo && live.data.lock().unwrap().outstanding == 0 {
                    return Err("agy_sdk_idle: 当前没有运行中的任务；请直接发送新回合。".into());
                }
                let steer = Steer {
                    id: request,
                    text: content,
                    received_at: Some(crate::sdk_message_time::now()),
                    fifo,
                    after_cancel: false,
                };
                let (sender, receiver) = oneshot::channel();
                live.commands
                    .send(Command::Steer(steer, fifo.then_some(input), sender))
                    .map_err(|_| "agy_sdk_shutdown")?;
                receiver.await.map_err(|_| "agy_sdk_shutdown".to_owned())?
            }
            "rename" => {
                let title = text(&input, "title")?.trim().to_owned();
                if title.is_empty() {
                    return Err("会话名称不能为空".into());
                }
                if let Some(live) = self.open_session(&target, true).await? {
                    self.process.check_available(live.sid.clone()).await?;
                    let (sender, receiver) = oneshot::channel();
                    live.commands
                        .send(Command::Rename(title, sender))
                        .map_err(|_| "agy_sdk_shutdown")?;
                    receiver.await.map_err(|_| "agy_sdk_shutdown".to_owned())?
                } else {
                    self.rename_stopped(&target, title).await
                }
            }
            "interrupt" => {
                let live = self.lookup(&key(&target)?)?;
                let (sender, receiver) = oneshot::channel();
                {
                    let data = live.data.lock().unwrap();
                    let request = data.foreground_request().or_else(|| {
                        data.items.iter().find(|item| {
                            item["role"] == "user" && item["status"] == "queued" && !is_control_input(item)
                        }).and_then(|item| item["request_id"].as_str())
                    }).ok_or("agy_sdk_idle")?;
                    live.commands.send(Command::Interrupt(request.to_owned(), sender))
                        .map_err(|_| "agy_sdk_shutdown")?;
                }
                receiver.await.map_err(|_| "agy_sdk_shutdown".to_owned())?
            }
            "respond" => Err("agy_sdk_respond_unsupported: Agy stream-json 不支持控制请求或审批/问题回答；原生 headless 按已配置策略软拒绝需要交互批准的工具。".into()),
            "discard" => {
                // A create has already obtained a native SID; never delete that database or cancel work.
                let live = self.lookup(&key(&target)?)?;
                Ok(json!({"discarded":true,"native_preserved":true,"session_id":live.sid,"capabilities":capabilities()}))
            }
            _ => Err(format!("agy_sdk_method_unsupported: {method}")),
        }
    }

    fn lookup(&self, key: &str) -> Result<Arc<Live>, String> {
        self.sessions
            .lock()
            .unwrap()
            .keys
            .get(key)
            .cloned()
            .ok_or_else(|| "agy_sdk_not_open".into())
    }

    async fn open(self: &Arc<Self>, target: &Value) -> Result<Arc<Live>, String> {
        self.open_session(target, false)
            .await?
            .ok_or_else(|| "agy_sdk_not_open".into())
    }

    async fn open_session(
        self: &Arc<Self>,
        target: &Value,
        reattach_only: bool,
    ) -> Result<Option<Arc<Live>>, String> {
        let key = key(target)?;
        let sid = text(target, "session_id")?;
        let cwd = text(target, "cwd")?;
        transport::validate_sid(&sid)?;
        if let Ok(live) = self.lookup(&key) {
            if live.sid != sid || !same_cwd(&live.cwd, &cwd) {
                return Err("agy_sdk_identity_changed".into());
            }
            return Ok(Some(live));
        }
        let binding = self.read_binding(&sid)?;
        let mut recover = false;
        if let Some(binding) = &binding {
            if binding.sid != sid || !same_cwd(&binding.cwd, &cwd) {
                return Err("agy_sdk_identity_changed".into());
            }
            if let Some(dir) = &self.process.host_dir {
                let runtime = if binding.turn.runtime_id.is_empty() {
                    &binding.turn.id
                } else {
                    &binding.turn.runtime_id
                };
                let key = host_key(&sid, runtime);
                match crate::sdk_common::host::attach_after_boot(dir, &key).await {
                    Ok(Some(host)) => {
                        let status = host
                            .status()
                            .await
                            .map_err(|e| format!("agy_sdk_recovery: {e}"))?;
                        if status.exit.is_none() {
                            self.process.adopt(status.pid);
                        }
                        recover = true;
                    }
                    Ok(None) => {
                        // Keep the original checkpoint and receipts as evidence.
                        // The next explicit turn will use a new runtime key.
                    }
                    Err(error) => {
                        return Err(format!("agy_sdk_recovery_missing: {error}"));
                    }
                }
            }
        }
        if reattach_only && !recover {
            return Ok(None);
        }
        self.process.check_available(sid.clone()).await?;
        if !self.process.native_path(&sid).is_file() {
            return Err(
                "agy_sdk_native_missing: 原生 conversation 数据库不存在，不能从只读镜像恢复。"
                    .into(),
            );
        }
        let observed_model = transcript::model(&self.process, &sid).await;
        let settings = binding
            .as_ref()
            .map(|binding| LaunchSettings::active_for_turn(&binding.turn))
            .unwrap_or(LaunchSettings {
                model: None,
                effort: None,
                mode: None,
            });
        let live = self.install(key, sid, cwd, settings, binding.as_ref())?;
        live.observe_transcript_model(observed_model);
        if let Some(mut binding) = binding.filter(|_| recover) {
            let mut data = live.data.lock().unwrap();
            // Concurrent opens share the installed actor and its receipt.
            if !data.receipts.contains_key(&binding.turn.id) {
                binding.turn.recovering = true;
                let request = binding.turn.id.clone();
                if !binding.turn.idle_checkpoint && binding.turn.rewound_foreground.is_none() {
                    data.items.push(json!({"id":format!("agy:request:{request}"),"role":"user","content":binding.turn.text,"request_id":request,"status":"running"}));
                }
                data.receipts.insert(request.clone(), json!({"accepted":true,"sdkhost":self.process.host_dir.is_some(),"request_id":request,"session_id":live.sid,"capabilities":capabilities()}));
                data.steers = binding.steers.clone();
                for steer in binding.steers {
                    let receipt = json!({"accepted":true,"queued":true,"sdkhost":self.process.host_dir.is_some(),"request_id":steer.id,"session_id":live.sid,"consumption":"unverified","capabilities":capabilities()});
                    data.items.push(steer.item());
                    data.receipts.insert(steer.id.clone(), receipt.clone());
                    data.steer_outcomes.insert(steer.id, Ok(receipt));
                }
                data.outstanding += 1;
                live.commands
                    .send(Command::Turn(TurnRequest::Recover(binding.turn)))
                    .map_err(|_| "agy_sdk_shutdown")?;
                live.publish(&mut data);
            }
        }
        Ok(Some(live))
    }

    fn binding_path(&self, sid: &str) -> Option<PathBuf> {
        self.process
            .adapter_dir
            .as_ref()
            .map(|dir| dir.join(format!("{sid}.json")))
    }

    fn read_binding(&self, sid: &str) -> Result<Option<Binding>, String> {
        let Some(path) = self.binding_path(sid) else {
            return Ok(None);
        };
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|e| format!("agy_sdk_binding: {e}")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("agy_sdk_binding: {error}")),
        }
    }

    fn load_settings(
        &self,
        sid: &str,
        mut settings: LaunchSettings,
        binding: Option<&Binding>,
    ) -> Result<LaunchSettings, String> {
        if let Some(dir) = &self.process.adapter_dir {
            let path = dir.join(format!("{sid}.settings.json"));
            match std::fs::read(&path) {
                Ok(bytes) => {
                    settings = serde_json::from_slice(&bytes)
                        .map_err(|e| format!("agy_sdk_settings: {e}"))?;
                    if let Some(binding) = binding
                        && let Ok(written) =
                            std::fs::metadata(&path).and_then(|meta| meta.modified())
                        && let Some(model) = binding.newer_fifo_model(written)
                    {
                        settings.model = Some(model.into());
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("agy_sdk_settings: {error}")),
            }
        }
        Ok(settings)
    }

    async fn rename_stopped(&self, target: &Value, title: String) -> Result<Value, String> {
        let sid = text(target, "session_id")?;
        let cwd = text(target, "cwd")?;
        transport::validate_sid(&sid)?;
        self.process.check_available(sid.clone()).await?;
        if !self.process.native_path(&sid).is_file() {
            return Err(
                "agy_sdk_native_missing: 原生 conversation 数据库不存在，不能从只读镜像恢复。"
                    .into(),
            );
        }
        let binding = self.read_binding(&sid)?;
        let default = binding
            .as_ref()
            .map(|binding| LaunchSettings::active_for_turn(&binding.turn))
            .unwrap_or(LaunchSettings {
                model: None,
                effort: None,
                mode: None,
            });
        let settings = self.load_settings(&sid, default, binding.as_ref())?;
        let mut native = Native::start(
            self.process.clone(),
            Some(&sid),
            std::path::Path::new(&cwd),
            settings.model.as_deref(),
            settings.effort.as_deref(),
            settings.mode.as_deref(),
            self.shutdown.clone(),
            None,
        )
        .await?;
        let result = native.rename(&title).await;
        let closed = native.close(self.shutdown.clone()).await;
        result?;
        closed?;
        Ok(json!({"renamed":true,"session_id":sid,"title":title}))
    }

    fn install(
        &self,
        key: String,
        sid: String,
        cwd: String,
        settings: LaunchSettings,
        binding: Option<&Binding>,
    ) -> Result<Arc<Live>, String> {
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(live) = sessions.native.get(&sid).cloned() {
            if !same_cwd(&live.cwd, &cwd) {
                return Err("agy_sdk_identity_changed".into());
            }
            sessions.keys.insert(key, live.clone());
            return Ok(live);
        }
        let settings = self.load_settings(&sid, settings, binding)?;
        let (commands, receiver) = mpsc::unbounded_channel();
        let events = crate::sdk_frames::Frames::new(256);
        let live = Arc::new(Live {
            sid: sid.clone(),
            cwd,
            commands,
            stop: CancellationToken::new(),
            done: CancellationToken::new(),
            context_read: tokio::sync::Mutex::new(()),
            compact_operation: tokio::sync::Mutex::new(()),
            events,
            data: Mutex::new(Data {
                seq: 0,
                items: Default::default(),
                receipts: HashMap::new(),
                steers: vec![],
                steer_outcomes: HashMap::new(),
                outstanding: 0,
                active: None,
                rewound_foreground: None,
                active_launch: None,
                foreground_idle: false,
                compact: Value::Null,
                cancel_pending: false,
                cancel_error: None,
                cancelling: false,
                model: settings.model,
                observed_model: None,
                model_notice: None,
                effort: settings.effort,
                error: None,
                error_kind: None,
                last_turn: Value::Null,
                diagnostics: String::new(),
                usage: Value::Null,
                step_usage: Value::Null,
                context_usage: Value::Null,
                usage_errors: json!({}),
                mode: settings.mode,
                runtime: None,
                closed: false,
            }),
        });
        sessions.native.insert(sid, live.clone());
        sessions.keys.insert(key, live.clone());
        context::watch(
            self.process.clone(),
            self.mirror
                .join("cli")
                .join(&live.sid)
                .join(crate::sessions::agy::SUMMARY_FILE),
            live.clone(),
            self.shutdown.clone(),
        );
        let process = self.process.clone();
        let running = live.clone();
        let shutdown = self.shutdown.clone();
        tokio::spawn(async move {
            actor(process, running.clone(), receiver, shutdown).await;
            running.done.cancel();
        });
        Ok(live)
    }

    async fn create(self: &Arc<Self>, target: Value, input: Value) -> Result<Value, String> {
        if target["source"]
            .as_str()
            .is_some_and(|source| source != "agy")
        {
            return Err("agy_sdk_wrong_source".into());
        }
        let request = text(&input, "request_id")?;
        let mut creates = self.creates.lock().await;
        if let Some(receipt) = creates.get(&request) {
            return receipt.clone();
        }
        let result = self.create_native(target, input).await;
        creates.insert(request, result.clone());
        result
    }

    async fn create_native(self: &Arc<Self>, target: Value, input: Value) -> Result<Value, String> {
        let cwd = text(&target, "cwd")?;
        let cwd = std::fs::canonicalize(&cwd).map_err(|error| format!("agy_sdk_cwd: {error}"))?;
        if !cwd.is_dir() {
            return Err("agy_sdk_cwd_not_directory".into());
        }
        let model = choice(&input, "model");
        let effort = choice(&input, "effort");
        // init allocates the native identity without submitting a model prompt.
        let native = Native::start(
            self.process.clone(),
            None,
            &cwd,
            model.as_deref(),
            effort.as_deref(),
            choice(&input, "mode").as_deref(),
            self.shutdown.clone(),
            None,
        )
        .await?;
        let sid = native.sid.clone();
        let native_cwd = native.cwd.clone();
        let observed_model = native.model.clone();
        let diagnostics = native.close_created(self.shutdown.clone()).await?;
        if !self.process.native_path(&sid).is_file() {
            return Err("agy_sdk_native_missing_after_create".into());
        }
        // Inventory's established Agy UID is rooted in the read-only mirror *directory*.
        // It is determined by this native SID, without creating any mirror files here.
        let path = self.mirror.join("cli").join(&sid);
        let uid = crate::sessions::uid_for("agy", &path);
        let live = self.install(
            uid.clone(),
            sid.clone(),
            native_cwd.clone(),
            LaunchSettings {
                model,
                effort,
                mode: None,
            },
            None,
        )?;
        live.observe_init_model(observed_model, false);
        live.diagnostic(diagnostics);
        let data = live.data.lock().unwrap();
        let receipt = json!({"uid":uid,"session_id":sid,"cwd":native_cwd,
            "session":{"uid":uid,"source":"agy","sid":sid,"session_id":sid,"cwd":native_cwd,
                "path":path,"native_path":self.process.native_path(&sid),"title":"Agy 会话","pending":true},
            "capabilities":capabilities(),"raw":live.raw(&data)});
        Ok(receipt)
    }

    /// The caller must open the exact selected target first. agent keys are uid:agent.
    /// Both snapshot and receiver are captured under the publication lock.
    pub fn subscribe(
        &self,
        key: &str,
    ) -> Result<(Value, broadcast::Receiver<crate::sdk_frames::Frame>), String> {
        let live = self.lookup(key)?;
        let data = live.data.lock().unwrap();
        let receiver = live.events.subscribe();
        Ok((live.snapshot(&data), receiver))
    }
}

impl Live {
    fn observe_init_model(&self, model: Option<String>, recovering: bool) {
        if let Some(model) = model {
            let mut data = self.data.lock().unwrap();
            // A reattached process replays its original init, before any switches.
            if !(recovering && data.model_notice.is_some())
                && data.observed_model.as_ref() != Some(&model)
            {
                data.observed_model = Some(model);
                self.publish(&mut data);
            }
        }
    }

    fn observe_transcript_model(&self, notice: Option<TranscriptModel>) {
        let Some(notice) = notice else { return };
        let mut data = self.data.lock().unwrap();
        if data.model_notice.as_ref().is_some_and(|seen| {
            seen == &notice || (seen.created, seen.step_index) > (notice.created, notice.step_index)
        }) {
            return;
        }
        let changed = data.observed_model.as_ref() != Some(&notice.id);
        data.observed_model = Some(notice.id.clone());
        data.model_notice = Some(notice);
        if changed {
            self.publish(&mut data);
        }
    }

    fn items<'a>(&self, data: &'a Data) -> impl Iterator<Item = (usize, &'a Value)> {
        // Keep leading whitespace in the step accumulator for later deltas,
        // but publish a reply only once the accumulated body has text.
        data.items.iter().enumerate().filter(|(_, item)| {
            item["native_type"] != "agent_response"
                || item["content"]
                    .as_str()
                    .is_some_and(|text| !text.trim().is_empty())
        })
    }
    fn raw(&self, data: &Data) -> Value {
        let mut raw = self.raw_header(data);
        raw["items"] = json!(self.items(data).map(|(_, item)| item).collect::<Vec<_>>());
        raw
    }
    fn raw_header(&self, data: &Data) -> Value {
        let steers: Vec<Value> = if data.outstanding > 0 || data.runtime.is_some() {
            data.items
                .iter()
                .filter(|item| {
                    item["role"] == "user"
                        && item["steered"] == true
                        && item["native_id"].is_null()
                        && item["status"] != "unknown"
                })
                .filter_map(|item| {
                    let id = item["request_id"].as_str()?;
                    Some(json!({"id":id,"request_id":id,"text":item["content"],"status":"native_queued"}))
                })
                .collect()
        } else {
            Vec::new()
        };
        let continuation = data.active_launch.as_ref().filter(|_| data.foreground_idle).map(|launch| {
            json!({"active":launch,"defaults":{"model":data.model,"effort":data.effort,"mode":data.mode}})
        });
        let waiting = data.runtime.is_some()
            && !data.foreground_idle
            && data.steers.iter().any(|steer| steer.fifo);
        json!({"session_id":self.sid,"cwd":self.cwd,"running":data.outstanding>0 || waiting,
            "progress":data.active.as_ref().map(|id|json!({"request_id":id})),
            "foreground_idle":data.foreground_idle,"fifo_continuation":continuation,
            "revert_foreground":data.can_revert_foreground(),
            "pending_launch":data.active_launch.as_ref().filter(|_| data.launch_change_pending()).map(|launch|
                json!({"active_model":launch.model.as_ref().or(data.observed_model.as_ref()),
                    "waits_for_result":!LaunchSettings::requested(data,&Value::Null).can_continue_from(launch)})),
            "compact_available":data.runtime.is_some(),
            "cancel_pending":data.cancel_pending,"cancel_requested":data.cancelling && !data.foreground_idle,
            "foreground_cancelled":data.cancelling && data.foreground_idle,"cancel_error":data.cancel_error,
            "steers":steers,"requests":[],"model":data.model.as_ref().or(data.observed_model.as_ref()),"effort":data.effort,
            "error":data.error,"error_kind":data.error_kind,"last_turn":data.last_turn,"diagnostics":data.diagnostics,"capabilities":capabilities(),
            "usage":data.usage,"step_usage":data.step_usage,"context_usage":data.context_usage,"compact":data.compact,"usage_errors":data.usage_errors,"settings":{"mode":data.mode,"applies":"next_turn"},
            "modes":[{"id":"accept-edits","name":"接受编辑"},{"id":"auto","name":"自动"},{"id":"plan","name":"计划"}]})
    }
    fn snapshot(&self, data: &Data) -> Value {
        crate::presentation::native_snapshot(
            "agy",
            json!({"seq":data.seq,"type":"snapshot","raw":self.raw(data)}),
        )
    }
    fn publish(&self, data: &mut Data) {
        data.seq += 1;
        let edits = data.items.take_edits();
        self.events.publish("agy", edits, || {
            (
                json!({"seq":data.seq,"type":"snapshot","raw":self.raw_header(data)}),
                self.items(data).collect(),
            )
        });
    }
    fn diagnostic(&self, diagnostic: String) {
        if diagnostic.is_empty() {
            return;
        }
        let mut data = self.data.lock().unwrap();
        data.diagnostics.push_str(&diagnostic);
        self.publish(&mut data);
    }
}

fn write_settings(
    adapter_dir: Option<&std::path::Path>,
    sid: &str,
    settings: &LaunchSettings,
) -> Result<(), String> {
    let Some(dir) = adapter_dir else {
        return Ok(());
    };
    // Separate from the runtime checkpoint: background output must not
    // overwrite the user's choices for the next launch.
    write_adapter(&dir.join(format!("{sid}.settings.json")), settings)
        .map_err(|e| format!("agy_sdk_settings: {e}"))
}

fn write_binding(
    adapter_dir: Option<&std::path::Path>,
    sid: &str,
    cwd: &str,
    turn: &Turn,
    steers: &[Steer],
) -> Result<(), String> {
    let Some(dir) = adapter_dir else {
        return Ok(());
    };
    write_adapter(
        &dir.join(format!("{sid}.json")),
        &Binding {
            sid: sid.to_owned(),
            cwd: cwd.to_owned(),
            turn: turn.clone(),
            steers: steers.to_vec(),
        },
    )
    .map_err(|e| format!("agy_sdk_binding: {e}"))
}

fn write_adapter(path: &std::path::Path, value: &impl serde::Serialize) -> io::Result<()> {
    crate::sdk_common::blocking_io(|| {
        if let Some(parent) = path.parent() {
            crate::sdk_common::private_dir(parent)?;
        }
        crate::sdk_common::save_atomic_unique(path, value)
    })
}

fn host_key(sid: &str, request: &str) -> String {
    format!("agy:{sid}:{request}")
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
