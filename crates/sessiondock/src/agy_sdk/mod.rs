//! Native Agy headless NDJSON bridge. No PTY, mirror writes or approval emulation.
//! See docs/agy-sdk.md for the verified protocol and coexistence boundary.
mod actions;
mod context;
mod control;
mod control_log;
mod echo;
mod swarm;
mod transcript;
mod transport;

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
        {
            let mut sessions = self.sessions.lock().unwrap();
            if sessions
                .keys
                .get(uid)
                .is_some_and(|current| Arc::ptr_eq(current, &live))
            {
                sessions.keys.remove(uid);
            }
            if sessions
                .native
                .get(&live.sid)
                .is_some_and(|current| Arc::ptr_eq(current, &live))
            {
                sessions.native.remove(&live.sid);
            }
        }
        if let Some(path) = self.binding_path(&live.sid) {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("agy_sdk_binding: {error}")),
            }
        }
        Ok(true)
    }

    pub(crate) async fn discard_released_creation(&self, uid: &str) -> Result<Value, String> {
        if self.sessions.lock().unwrap().keys.contains_key(uid) {
            return Err("agy_sdk_session_busy: SDK 运行时尚未释放，请先停止会话".into());
        }
        let mut creates = self.creates.lock().await;
        creates.retain(|_, result| result.as_ref().ok().and_then(|v| v["uid"].as_str()) != Some(uid));
        Ok(json!({"discarded":true,"native_history_preserved":true}))
    }

    pub fn loaded_uids(&self) -> Vec<String> {
        self.sessions
            .lock()
            .unwrap()
            .keys
            .keys()
            .filter(|key| key.split(':').count() == 2)
            .cloned()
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
                let data = live.data.lock().unwrap();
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
                let title = text(&input,"title")?.trim().to_owned();
                if title.is_empty() { return Err("会话名称不能为空".into()); }
                let live = self.open(&target).await?;
                self.process.check_available(live.sid.clone()).await?;
                let (sender,receiver) = oneshot::channel();
                live.commands.send(Command::Rename(title,sender)).map_err(|_| "agy_sdk_shutdown")?;
                receiver.await.map_err(|_| "agy_sdk_shutdown".to_owned())?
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
            if live.sid != sid || live.cwd != cwd {
                return Err("agy_sdk_identity_changed".into());
            }
            return Ok(Some(live));
        }
        let binding = self.read_binding(&sid)?;
        let mut recover = false;
        if let Some(binding) = &binding {
            if binding.sid != sid || binding.cwd != cwd {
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
        let live = self.install(key, sid, cwd, settings)?;
        live.observe_model(observed_model);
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

    fn install(
        &self,
        key: String,
        sid: String,
        cwd: String,
        mut settings: LaunchSettings,
    ) -> Result<Arc<Live>, String> {
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(live) = sessions.native.get(&sid).cloned() {
            if live.cwd != cwd {
                return Err("agy_sdk_identity_changed".into());
            }
            sessions.keys.insert(key, live.clone());
            return Ok(live);
        }
        if let Some(dir) = &self.process.adapter_dir {
            match std::fs::read(dir.join(format!("{sid}.settings.json"))) {
                Ok(bytes) => {
                    settings = serde_json::from_slice(&bytes)
                        .map_err(|e| format!("agy_sdk_settings: {e}"))?;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("agy_sdk_settings: {error}")),
            }
        }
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
            }),
        });
        sessions.native.insert(sid, live.clone());
        sessions.keys.insert(key, live.clone());
        context::watch(self.process.clone(), live.clone(), self.shutdown.clone());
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
        )?;
        live.observe_model(observed_model);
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
    fn observe_model(&self, model: Option<String>) {
        if let Some(model) = model {
            let mut data = self.data.lock().unwrap();
            if data.observed_model.as_ref() != Some(&model) {
                data.observed_model = Some(model);
                self.publish(&mut data);
            }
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

#[derive(Default)]
struct Runtime {
    native: Option<Native>,
    transcript: transcript::Pending,
}

async fn admit_turn(
    process: &Arc<ProcessConfig>,
    live: &Live,
    input: Value,
    shutdown: &CancellationToken,
) -> Result<(Option<Turn>, Value), String> {
    let request = {
        let data = live.data.lock().unwrap();
        let request =
            choice(&input, "request_id").unwrap_or_else(|| format!("local:{}", data.seq + 1));
        if let Some(receipt) = data.receipts.get(&request) {
            return Ok((None, receipt.clone()));
        }
        request
    };
    let content = input["text"].as_str().ok_or("agy_sdk_missing_text")?;
    // Check when the serialized actor is ready to deliver, before persisting
    // its acceptance. A queued turn may wait behind another native operation.
    tokio::select! {
        biased;
        _ = shutdown.cancelled() => return Err("agy_sdk_shutdown".into()),
        _ = live.stop.cancelled() => return Err("agy_sdk_stopped".into()),
        checked = process.check_available(live.sid.clone()) => checked?,
    }
    let mut data = live.data.lock().unwrap();
    let launch = LaunchSettings::requested(&data, &input);
    let mut turn = Turn {
        id: request.clone(),
        text: content.to_owned(),
        model: launch.model,
        effort: launch.effort,
        mode: launch.mode,
        recovering: false,
        persistent: true,
        runtime_id: request.clone(),
        stdout_offset: 0,
        idle_checkpoint: false,
        rewound_foreground: None,
        first_native_step: None,
        continuation_launch: None,
    };
    if let Some(runtime) = &data.runtime
        && runtime.model == turn.model
        && runtime.effort == turn.effort
        && runtime.mode == turn.mode
    {
        turn.runtime_id = runtime.runtime_id.clone();
        turn.stdout_offset = runtime.stdout_offset;
    }
    let carryover: Vec<Steer> = if turn.runtime_id.is_empty() {
        Vec::new()
    } else {
        data.steers
            .iter()
            .filter(|steer| {
                data.items.iter().any(|item| {
                    item["role"] == "user"
                        && item["request_id"] == steer.id
                        && item["native_id"].is_null()
                        && item["status"] != "unknown"
                })
            })
            .cloned()
            .collect()
    };
    write_settings(
        process.adapter_dir.as_deref(),
        &live.sid,
        &LaunchSettings::for_turn(&turn),
    )?;
    write_binding(
        process.adapter_dir.as_deref(),
        &live.sid,
        &live.cwd,
        &turn,
        &carryover,
    )?;
    if turn.runtime_id.is_empty() {
        for idx in 0..data.items.len() {
            let item = &data.items[idx];
            if item["role"] == "user" && is_control_input(item) && item["native_id"].is_null() {
                data.items.edit_metadata(idx)["status"] = json!("unknown");
            }
        }
    }
    let receipt = json!({"accepted":true,"sdkhost":process.host_dir.is_some(),"request_id":request,"session_id":live.sid,"capabilities":capabilities()});
    data.steers = carryover;
    data.model = turn.model.clone();
    data.effort = turn.effort.clone();
    data.mode = turn.mode.clone();
    data.items.push(json!({"id":format!("agy:request:{request}"),"role":"user","content":content,"request_id":request,"status":"queued","received_at":crate::sdk_message_time::now()}));
    data.receipts.insert(request, receipt.clone());
    data.outstanding += 1;
    data.error = None;
    data.error_kind = None;
    live.publish(&mut data);
    Ok((Some(turn), receipt))
}

async fn actor(
    process: Arc<ProcessConfig>,
    live: Arc<Live>,
    mut receiver: mpsc::UnboundedReceiver<Command>,
    shutdown: CancellationToken,
) {
    let mut pending = std::collections::VecDeque::new();
    let mut runtime = Runtime::default();
    loop {
        if shutdown.is_cancelled() || live.stop.is_cancelled() {
            break;
        }
        let command = if let Some(turn) = pending.pop_front() {
            Some(Command::Turn(turn))
        } else {
            tokio::select! {
                _=shutdown.cancelled()=>None,
                _=live.stop.cancelled()=>None,
                command=receiver.recv()=>command,
                line=async {
                    match runtime.native.as_mut() {
                        Some(native) => native.next_line().await,
                        None => std::future::pending().await,
                    }
                }=>{
                    let mut next = Some(line);
                    let mut coalesced = 0usize;
                    let mut dirty_publish = false;
                    while let Some(line) = next.take() {
                        match line {
                            Ok(Some(line))=>{
                                let turn=live.data.lock().unwrap().runtime.clone();
                                if let Some(turn)=turn && turn.rewound_foreground.is_none()
                                    && let Ok(event)=serde_json::from_str::<Value>(&line)
                                    && runtime.native.as_ref().unwrap().check_event(&event).is_ok()
                                {
                                    if event["event"]=="step_update" {
                                        let step=&event["step_update"];
                                        let will_refresh_transcript=!runtime.transcript.is_empty()
                                            || (matches!(
                                                step["step_type"].as_str(),
                                                Some("user_input"|"agent_response"|"system_message"|"error_message")
                                            ) && step["state"]=="DONE");
                                        let (received_at,has_more)={
                                            let native=runtime.native.as_ref().unwrap();
                                            log_step(&live,&turn,native,step,true);
                                            (native.received_at.clone(),native.has_buffered_line())
                                        };
                                        let defer_publish=coalesced+1<64 && !will_refresh_transcript && has_more;
                                        project_frame(&process,&live,&turn,step,received_at,!defer_publish).await;
                                        dirty_publish=defer_publish;
                                        runtime.transcript.observe(step);
                                        runtime.transcript.refresh(&process,&live,&turn).await;
                                    } else if event["event"]=="result" {
                                        flush_dirty_publish(&live,&mut dirty_publish);
                                        echo::refresh(&process,&live,&turn).await;
                                        runtime.transcript.refresh(&process,&live,&turn).await;
                                        let value=&event["result"];
                                        let status=value["status"].as_str().unwrap_or("INVALID");
                                        let evidence=transcript::conflicting_result(&process,&live,&turn.id,value).await;
                                        let conflict=evidence["conflict"]==true;
                                        let historical_error=evidence["historical_error"]==true;
                                        let retried_error=evidence["retried_error"]==true;
                                        let recovered_ok=status=="SUCCESS" || historical_error || retried_error;
                                        log_turn("warn","agy.sdk.idle_result",&live,&turn,json!({
                                            "native_pid":runtime.native.as_ref().unwrap().pid(),
                                            "stdout_offset":runtime.native.as_ref().unwrap().stdout_offset,
                                            "success":status=="SUCCESS",
                                            "conflict":conflict,
                                            "historical_error":historical_error,
                                            "retried_error":retried_error,
                                            "effective_status":if recovered_ok {"SUCCESS"} else {"ERROR"},
                                            "error_present":value["error"].is_string(),
                                            "evidence":evidence}));
                                        if historical_error {
                                            live.diagnostic(format!("\nAgy idle result.status=ERROR (prior turn; current native response completed): {}\n",process.redact(value["error"].as_str().unwrap_or_default())));
                                        } else if retried_error {
                                            live.diagnostic(format!("\nAgy idle result.status=ERROR (transient API retry recovered; current native response completed): {}\n",process.redact(value["error"].as_str().unwrap_or_default())));
                                        } else if conflict {
                                            live.diagnostic(format!("\nAgy idle result.status=ERROR: {}\n",process.redact(value["error"].as_str().unwrap_or_default())));
                                        }
                                        let mut data=live.data.lock().unwrap();
                                        if value["usage"].is_object() { data.usage=value["usage"].clone(); }
                                        if conflict {
                                            data.error=Some("agy_sdk_result_conflict: 输入已被原生读取，中断后已有完整回复，但原生最终回执仍报告旧中断；请核对会话结果，不要直接重发。".into());
                                            data.error_kind=Some("uncertain");
                                        } else if !recovered_ok {
                                            let detail=value["error"].as_str().filter(|text|!text.trim().is_empty()).unwrap_or("原生后台任务失败");
                                            data.error=Some(format!("agy_sdk_native_{status}: {}",process.redact(detail)));
                                            data.error_kind=Some("turn");
                                        }
                                        live.publish(&mut data);
                                    }
                                    let runtime_native_offset=runtime.native.as_ref().unwrap().stdout_offset;
                                    if let Some(runtime)=live.data.lock().unwrap().runtime.as_mut() {
                                        runtime.stdout_offset=runtime_native_offset;
                                    }
                                }
                                coalesced += 1;
                                if coalesced < 64
                                    && runtime.native.as_ref().is_some_and(Native::has_buffered_line)
                                {
                                    next = Some(runtime.native.as_mut().unwrap().next_line().await);
                                }
                            }
                            ended @ (Ok(None)|Err(_))=>{
                                flush_dirty_publish(&live,&mut dirty_publish);
                                let mut native=runtime.native.take().unwrap();
                                let status=match native.exit_status().await {
                                    Ok(Some(status))=>status.to_string(),
                                    Ok(None)=>"原生进程尚未退出".into(),
                                    Err(error)=>process.redact(&error),
                                };
                                let reason=match ended {
                                    Err(error)=>format!("读取原生输出失败：{}",process.redact(&error.to_string())),
                                    _=>"原生输出已结束".into(),
                                };
                                let error=format!("agy_sdk_runtime_closed: {reason}（{status}）；下次发送将启动同一会话的新运行实例。");
                                live.diagnostic(native.diagnostics().await);
                                let mut data=live.data.lock().unwrap();
                                data.runtime=None;
                                data.diagnostics.push_str(&format!("\n{error}\n"));
                                // EOF describes the runtime, not the completed turn.
                                // In particular, replaying an old exited host must
                                // retain its conflicting-result evidence and kind.
                                if data.error.is_none() {
                                    data.error=Some(error);
                                    data.error_kind=Some("transport");
                                }
                                live.publish(&mut data);
                            }
                        }
                    }
                    flush_dirty_publish(&live,&mut dirty_publish);
                    continue;
                },
                _=tokio::time::sleep(std::time::Duration::from_millis(350)), if !runtime.transcript.is_empty() || echo::pending(&live,None)=>{
                    let turn=live.data.lock().unwrap().runtime.clone();
                    if let Some(turn)=turn {
                        echo::refresh(&process,&live,&turn).await;
                        runtime.transcript.refresh(&process,&live,&turn).await;
                    }
                    continue;
                }
            }
        };
        let Some(command) = command else {
            break;
        };
        match command {
            Command::History(method, input, reply) => {
                let result = actions::execute(
                    &process,
                    &live,
                    &mut runtime,
                    &method,
                    &input,
                    shutdown.clone(),
                )
                .await;
                let _ = reply.send(result);
            }
            Command::Rename(title, reply) => {
                let result = async {
                    if let Some(native) = runtime.native.as_mut() {
                        native.rename(&title).await?;
                    } else {
                        let (model, effort, mode) = {
                            let data = live.data.lock().unwrap();
                            (data.model.clone(), data.effort.clone(), data.mode.clone())
                        };
                        let mut native = Native::start(
                            process.clone(),
                            Some(&live.sid),
                            std::path::Path::new(&live.cwd),
                            model.as_deref(),
                            effort.as_deref(),
                            mode.as_deref(),
                            shutdown.clone(),
                            None,
                        )
                        .await?;
                        let result = native.rename(&title).await;
                        let closed = native.close(shutdown.clone()).await;
                        result?;
                        live.diagnostic(closed?);
                    }
                    Ok(json!({"renamed":true,"session_id":live.sid,"title":title}))
                }
                .await;
                let _ = reply.send(result);
            }
            Command::Steer(steer, _, reply) => {
                let _ = reply.send(Err(if steer.fifo {
                    FIFO_DEFERRED.into()
                } else {
                    "agy_sdk_idle: 当前回合已结束，未发送引导；请重新发送。".into()
                }));
            }
            Command::Interrupt(_, reply) => {
                let _ = reply.send(Err("agy_sdk_idle".into()));
            }
            Command::Turn(request) => {
                let mut turn = match request {
                    TurnRequest::Submit(input, reply) => {
                        match admit_turn(&process, &live, input, &shutdown).await {
                            Ok((turn, receipt)) => {
                                let _ = reply.send(Ok(receipt));
                                let Some(turn) = turn else { continue };
                                turn
                            }
                            Err(error) => {
                                let _ = reply.send(Err(error));
                                continue;
                            }
                        }
                    }
                    TurnRequest::Recover(turn) => turn,
                };
                {
                    let mut data = live.data.lock().unwrap();
                    data.active = Some(turn.id.clone());
                    data.rewound_foreground = turn.rewound_foreground.clone();
                    data.active_launch = Some(LaunchSettings::active_for_turn(&turn));
                    data.foreground_idle = false;
                    data.cancelling = false;
                    data.error = None;
                    data.error_kind = None;
                    data.compact = Value::Null;
                    if let Some(idx) = data
                        .items
                        .iter()
                        .rposition(|item| item["request_id"] == turn.id && item["role"] == "user")
                    {
                        data.items.edit_metadata(idx)["status"] = json!("running");
                    }
                    live.publish(&mut data);
                }
                let outcome = execute(
                    &process,
                    &live,
                    &mut turn,
                    &mut receiver,
                    &mut pending,
                    &mut runtime,
                    shutdown.clone(),
                )
                .await;
                let mut data = live.data.lock().unwrap();
                let conflict = outcome
                    .as_ref()
                    .is_err_and(|error| error.starts_with("agy_sdk_result_conflict:"));
                let retained = reusable_result(&outcome) && turn.persistent;
                log_turn(
                    if outcome.is_ok() { "info" } else { "warn" },
                    "agy.sdk.turn_finished",
                    &live,
                    &turn,
                    json!({"success":outcome.is_ok(),"conflict":conflict,
                        "runtime_retained":retained && runtime.native.is_some(),
                        "stopping":live.stop.is_cancelled(),"shutdown":shutdown.is_cancelled()}),
                );
                data.runtime = if retained {
                    runtime.native.as_ref().map(|native| {
                        let mut runtime = turn.clone();
                        runtime.stdout_offset = native.stdout_offset;
                        runtime
                    })
                } else {
                    None
                };
                data.active = None;
                data.rewound_foreground = None;
                data.active_launch = None;
                if !retained || runtime.native.is_none() {
                    data.foreground_idle = false;
                }
                data.cancel_pending = false;
                data.cancel_error = None;
                data.cancelling = false;
                data.outstanding = data.outstanding.saturating_sub(1);
                if let Some(idx) = data
                    .items
                    .iter()
                    .rposition(|item| item["request_id"] == turn.id && item["role"] == "user")
                {
                    data.items.edit_metadata(idx)["status"] = json!(if outcome.is_ok() {
                        "completed"
                    } else if conflict {
                        "unknown"
                    } else {
                        "failed"
                    });
                }
                if !retained || runtime.native.is_none() {
                    for idx in 0..data.items.len() {
                        let item = &data.items[idx];
                        if item["role"] == "user"
                            && is_control_input(item)
                            && item["native_id"].is_null()
                        {
                            data.items.edit_metadata(idx)["status"] = json!("unknown");
                        }
                    }
                }
                data.last_turn = json!({"id":turn.id,"status":match &outcome {
                    Ok(()) => "completed",
                    Err(error) if error.starts_with("agy_sdk_interrupted") || error.starts_with("agy_sdk_native_INTERRUPTED") || error.starts_with("agy_sdk_native_CANCELED") => "interrupted",
                    Err(_) if conflict => "unknown",
                    Err(_) => "failed",
                }});
                if let Err(error) = outcome {
                    data.error_kind = Some(if conflict {
                        "uncertain"
                    } else if error.starts_with("agy_sdk_interrupted")
                        || error.starts_with("agy_sdk_native_INTERRUPTED")
                        || error.starts_with("agy_sdk_native_CANCELED")
                    {
                        "interrupted"
                    } else if error.starts_with("agy_sdk_native_") {
                        "turn"
                    } else {
                        "transport"
                    });
                    data.error = Some(error.clone());
                    if !conflict {
                        data.items.push(json!({"id":format!("agy:error:{}",turn.id),"role":"system","content":error,"error":true,"received_at":crate::sdk_message_time::now()}));
                    }
                }
                live.publish(&mut data);
            }
        }
        if shutdown.is_cancelled() || live.stop.is_cancelled() {
            break;
        }
    }
    if shutdown.is_cancelled() {
        return;
    }
    if let Some(mut native) = runtime.native {
        native.terminate().await;
    }
    let mut data = live.data.lock().unwrap();
    if data.outstanding > 0 {
        data.error_kind = Some("transport");
        data.error = Some("agy_sdk_shutdown: 已接受工作未完成，不会自动重放。".into());
    }
    data.outstanding = 0;
    data.active = None;
    live.publish(&mut data);
}

// A valid ERROR receipt ends a turn, not the persistent CLI. Keep its binding
// as well as its process so the next explicit input uses the same runtime.
// Native turn cancellation also retains its runtime. Protocol failures and
// unknown result statuses still take the cleanup path.
fn reusable_result(outcome: &Result<(), String>) -> bool {
    outcome.is_ok()
        || outcome.as_ref().is_err_and(|error| {
            error.starts_with("agy_sdk_result_conflict:")
                || error.starts_with("agy_sdk_native_ERROR:")
                || error.starts_with("agy_sdk_interrupted:")
                || error.starts_with("agy_sdk_native_CANCELED:")
                || error.starts_with("agy_sdk_native_INTERRUPTED:")
        })
}

async fn execute(
    process: &Arc<ProcessConfig>,
    live: &Arc<Live>,
    turn: &mut Turn,
    receiver: &mut mpsc::UnboundedReceiver<Command>,
    pending: &mut std::collections::VecDeque<TurnRequest>,
    runtime: &mut Runtime,
    shutdown: CancellationToken,
) -> Result<(), String> {
    let Runtime {
        native: slot,
        transcript,
    } = runtime;
    log_turn(
        "info",
        "agy.sdk.turn_started",
        live,
        turn,
        json!({"persistent":turn.persistent,"replay_offset":turn.stdout_offset,
            "runtime_attached":slot.is_some()}),
    );
    if turn.recovering {
        process.check_available(live.sid.clone()).await?;
    }
    let runtime = if turn.runtime_id.is_empty() {
        &turn.id
    } else {
        &turn.runtime_id
    };
    let key = host_key(&live.sid, runtime);
    if slot
        .as_ref()
        .is_some_and(|native| native.key.as_deref() != Some(&key))
    {
        let mut previous = slot.take().unwrap();
        previous.close_input().await?;
        match tokio::time::timeout(
            std::time::Duration::from_secs(5),
            previous.finish(shutdown.clone()),
        )
        .await
        {
            Ok(result) => {
                result?;
            }
            Err(_) => {
                previous.terminate().await;
                return Err("agy_sdk_settings_close_timeout".into());
            }
        }
    }
    if slot.is_none() {
        *slot = Some(
            Native::start(
                process.clone(),
                Some(&live.sid),
                std::path::Path::new(&live.cwd),
                turn.model.as_deref(),
                turn.effort.as_deref(),
                turn.mode.as_deref(),
                shutdown.clone(),
                Some((&key, turn.recovering, turn.stdout_offset)),
            )
            .await?,
        );
        live.observe_model(slot.as_ref().unwrap().model.clone());
    }
    let native = slot.as_mut().unwrap();
    if turn.recovering && turn.idle_checkpoint {
        return Ok(());
    }
    if !turn.recovering {
        turn.first_native_step = echo::first_native_step(process, live).await;
        if turn.first_native_step.is_some() {
            let data = live.data.lock().unwrap();
            // A newer admission may already own the durable binding.
            if data.outstanding == 1
                && let Err(error) = write_binding(
                    process.adapter_dir.as_deref(),
                    &live.sid,
                    &live.cwd,
                    turn,
                    &data.steers,
                )
            {
                log_turn(
                    "warn",
                    "agy.sdk.echo_binding_failed",
                    live,
                    turn,
                    json!({"error":error}),
                );
            }
        }
    }
    let mut process_finished = false;
    let mut interrupt_reply: Option<oneshot::Sender<Result<Value, String>>> = None;
    let outcome=async {
    tokio::select! {
        _=shutdown.cancelled()=>{return Err("agy_sdk_shutdown".into());},
        sent=native.send(&turn.text, if turn.persistent { &turn.id } else { "input" })=>sent?,
    }
    log_turn("info","agy.sdk.input_written",live,turn,json!({
        "native_pid":native.pid(),"stdout_offset":native.stdout_offset,"persistent":turn.persistent,
        "input_bytes":turn.text.len()}));
    // Preserve EOF completion only for bindings created before persistent runtimes.
    if !turn.persistent { native.close_input().await?; }
    let mut result = None;
    let mut foreground = live.data.lock().unwrap().foreground_request().unwrap_or(&turn.id).to_owned();
    let mut cancelled = native.cancelled_request(&turn.id, &foreground);
    if cancelled.as_deref() == Some(&foreground) {
        let mut data = live.data.lock().unwrap();
        data.cancelling = true;
        live.publish(&mut data);
    }
    let mut saw_assistant = false;
    loop {
        // A successful pipe write can precede the native invocation. Connect
        // can acknowledge CancelCascadeInvocation even in that gap.
        let deferred_ready = {
            let data = live.data.lock().unwrap();
            data.cancel_pending && data.consumed(&foreground)
        };
        if interrupt_reply.is_some() || deferred_ready {
            let answer = native.interrupt(&turn.id, &foreground).await;
            log_turn("info","agy.sdk.interrupt",live,turn,json!({
                "native_pid":native.pid(),"method":"CancelCascadeInvocation","kill_background_tasks":false,"sent":answer.is_ok(),
                "interrupt_request_id":foreground,"stdout_offset":native.stdout_offset}));
            {
                let mut data = live.data.lock().unwrap();
                data.cancel_pending = false;
                data.cancel_error = answer.as_ref().err().cloned();
                if answer.is_ok() {
                    cancelled = Some(foreground.clone());
                    data.cancelling = true;
                    data.foreground_idle = false;
                    data.diagnostics.push_str("\n原生已接受当前前台任务的取消请求。子代理和后台任务继续运行，前台空闲后可继续发送。\n");
                }
                live.publish(&mut data);
            }
            if let Some(reply) = interrupt_reply.take() {
                let _ = reply.send(answer.map(|()| json!({"interrupted":true,"session_id":live.sid})));
            }
        }
        tokio::select! {
            _=tokio::time::sleep(std::time::Duration::from_millis(350)), if !transcript.is_empty() || echo::pending(live,Some(turn))=>{
                echo::refresh(process,live,turn).await;
                saw_assistant |= transcript.refresh(process,live,turn).await;
            }
            _=shutdown.cancelled()=>{ return Err("agy_sdk_shutdown".into()); }
            _=live.stop.cancelled()=>{ native.terminate().await; return Err("agy_sdk_stopped".into()); }
            command=receiver.recv()=>match command {
                Some(Command::Turn(turn))=>pending.push_back(turn),
                Some(Command::Steer(mut steer,fifo_input,reply))=>{
                    if let Some(existing)=live.data.lock().unwrap().steer_outcomes.get(&steer.id).cloned() {
                        let _=reply.send(existing);
                        continue;
                    }
                    let mut continuation_launch = None;
                    if let Some(input)=fifo_input {
                        let ready={
                            let data=live.data.lock().unwrap();
                            data.foreground_idle && !data.cancel_pending
                                && LaunchSettings::requested(&data,&input).can_continue_from(&LaunchSettings::active_for_turn(turn))
                        };
                        if !ready {
                            let _=reply.send(Err(FIFO_DEFERRED.into()));
                            continue;
                        }
                        if !native.foreground_idle().await {
                            let mut data=live.data.lock().unwrap();
                            if data.foreground_idle {
                                data.foreground_idle=false;
                                live.publish(&mut data);
                            }
                            let _=reply.send(Err(FIFO_DEFERRED.into()));
                            continue;
                        }
                        // Settings may change while the foreground RPC is in flight.
                        let selected=LaunchSettings::requested(&live.data.lock().unwrap(),&input);
                        if !selected.can_continue_from(&LaunchSettings::active_for_turn(turn)) {
                            let _=reply.send(Err(FIFO_DEFERRED.into()));
                            continue;
                        }
                        continuation_launch=Some(selected);
                    } else {
                        let (pending,cancelling,idle,settings_pending)={
                            let data=live.data.lock().unwrap();
                            (data.cancel_pending,data.cancelling,data.foreground_idle,data.launch_change_pending())
                        };
                        if settings_pending {
                            let _=reply.send(Err(STEER_DEFERRED.into()));
                            continue;
                        }
                        if pending || (cancelling && (!idle || !native.foreground_idle().await)) {
                            let _=reply.send(Err("agy_sdk_cancelling: 当前回合正在停止，无法发送引导。".into()));
                            continue;
                        }
                        steer.after_cancel=cancelling;
                    }
                    let active_launch=LaunchSettings::active_for_turn(turn);
                    let model=continuation_launch.as_ref().and_then(|selected| selected.model.clone())
                        .or(active_launch.model)
                        .or_else(|| live.data.lock().unwrap().observed_model.clone());
                    let answer=native.steer(&steer.id,&steer.text,model.as_deref()).await;
                    log_turn(if answer.is_ok() {"info"} else {"warn"},"agy.sdk.steer",live,turn,json!({
                        "native_pid":native.pid(),"steer_id":steer.id,"method":"SendUserCascadeMessage",
                        "sent":answer.is_ok(),"fifo":steer.fifo,"stdout_offset":native.stdout_offset,"input_bytes":steer.text.len()}));
                    let outcome=match answer {
                        Ok(())=>{
                            if let Some(selected)=continuation_launch {
                                turn.continuation_launch=Some(selected);
                            }
                            let receipt=json!({"accepted":true,"queued":true,"sdkhost":process.host_dir.is_some(),
                                "request_id":steer.id,"session_id":live.sid,"consumption":"unverified","capabilities":capabilities()});
                            let steers_snapshot={
                                let mut data=live.data.lock().unwrap();
                                data.foreground_idle=false;
                                data.active_launch=Some(LaunchSettings::active_for_turn(turn));
                                if steer.fifo || steer.after_cancel {
                                    foreground=steer.id.clone();
                                    data.cancelling=false;
                                    data.cancel_error=None;
                                }
                                data.items.push(steer.item());
                                data.steers.push(steer.clone());
                                data.receipts.insert(steer.id.clone(),receipt.clone());
                                data.steer_outcomes.insert(steer.id.clone(),Ok(receipt.clone()));
                                live.publish(&mut data);
                                data.steers.clone()
                            };
                            if let Err(error)=write_binding(process.adapter_dir.as_deref(),&live.sid,&live.cwd,turn,&steers_snapshot) {
                                log_turn("warn","agy.sdk.steer_binding_failed",live,turn,json!({"steer_id":steer.id,"error":error}));
                            }
                            Ok(receipt)
                        }
                        Err(error)=>{
                            live.data.lock().unwrap().steer_outcomes.insert(steer.id.clone(),Err(error.clone()));
                            Err(error)
                        }
                    };
                    let _=reply.send(outcome);
                }
                Some(Command::History(method,input,reply))=>{
                    let result = if method == "revert" {
                        actions::revert_foreground(process,live,native,turn,transcript,&foreground,&input).await
                    } else {
                        Err(actions::history_busy(&live.data.lock().unwrap()))
                    };
                    let _=reply.send(result);
                }
                Some(Command::Rename(title,reply))=>{
                    let result=native.rename(&title).await.map(|()|json!({"renamed":true,"session_id":live.sid,"title":title}));
                    let _=reply.send(result);
                }
                Some(Command::Interrupt(request,reply))=>{
                    let mut data=live.data.lock().unwrap();
                    if request != foreground || data.foreground_idle {
                        let _=reply.send(Err("agy_sdk_idle".into()));
                    } else if cancelled.as_deref() == Some(&foreground) {
                        let _=reply.send(Ok(json!({"interrupted":true,"session_id":live.sid})));
                    } else if data.consumed(&foreground) {
                        interrupt_reply=Some(reply);
                    } else {
                        if !data.cancel_pending {
                            data.cancel_pending=true;
                            live.publish(&mut data);
                        }
                        let _=reply.send(Ok(json!({"interrupted":false,"pending":true,"session_id":live.sid})));
                    }
                }
                None=>{ native.terminate().await;return Err("agy_sdk_shutdown".into()); }
            },
            line=native.next_line()=>{
                let mut next=Some(line);
                let mut coalesced=0usize;
                let mut dirty_publish=false;
                let mut eof_closed=false;
                while let Some(line)=next.take() {
                    let line=match line { Ok(Some(line))=>line, Ok(None)=>{
                        flush_dirty_publish(live,&mut dirty_publish);
                        log_turn("info","agy.sdk.output_closed",live,turn,json!({
                            "native_pid":native.pid(),"stdout_offset":native.stdout_offset,"result_seen":result.is_some()}));
                        eof_closed=true;
                        break
                    }, Err(error)=>{
                        flush_dirty_publish(live,&mut dirty_publish);
                        log_turn("warn","agy.sdk.read_failed",live,turn,json!({
                            "native_pid":native.pid(),"stdout_offset":native.stdout_offset,"io_kind":format!("{:?}",error.kind())}));
                        native.terminate().await;return Err(format!("agy_sdk_read: {error}"));
                    } };
                    let event:Value=match serde_json::from_str(&line) {Ok(event)=>event,Err(_)=>{flush_dirty_publish(live,&mut dirty_publish);native.terminate().await;return Err("agy_sdk_invalid_ndjson".into());}};
                    if let Err(error)=native.check_event(&event) {flush_dirty_publish(live,&mut dirty_publish);native.terminate().await;return Err(error);}
                    match event["event"].as_str() {
                        Some("step_update")=>{
                            let step=&event["step_update"];
                            log_step(live,turn,native,step,false);
                            if turn.rewound_foreground.is_none() {
                                let will_refresh_transcript=!transcript.is_empty()
                                    || (matches!(
                                        step["step_type"].as_str(),
                                        Some("user_input"|"agent_response"|"system_message"|"error_message")
                                    ) && step["state"]=="DONE");
                                let defer_publish=coalesced+1<64 && !will_refresh_transcript && native.has_buffered_line();
                                saw_assistant |= project_frame(process,live,turn,step,native.received_at.clone(),!defer_publish).await;
                                dirty_publish=defer_publish;
                                transcript.observe(step);
                                saw_assistant |= transcript.refresh(process,live,turn).await;
                            } else {
                                flush_dirty_publish(live,&mut dirty_publish);
                                // The old stream can still send abandoned bodies. New
                                // input evidence and conversation text come from SQLite
                                // and the native transcript until this stream ends.
                                echo::refresh(process,live,turn).await;
                            }
                        }
                        Some("result")=>{
                            flush_dirty_publish(live,&mut dirty_publish);
                            echo::refresh(process,live,turn).await;
                            saw_assistant |= transcript.refresh(process,live,turn).await;
                            let value=&event["result"];
                            if value["usage"].is_object() { let mut data=live.data.lock().unwrap();data.usage=value["usage"].clone();live.publish(&mut data); }
                            if turn.rewound_foreground.as_deref() == Some(&foreground) {
                                return Ok(());
                            }
                            if turn.rewound_foreground.is_none() && !saw_assistant && value["response"].as_str().is_some_and(|text|!text.trim().is_empty()) {
                                let mut data=live.data.lock().unwrap();
                                insert_before_pending_users(&mut data.items,json!({"id":format!("agy:result:{}",turn.id),"role":"assistant","content":value["response"],"phase":"final","native":value,"received_at":native.received_at}));
                                live.publish(&mut data);
                            }
                            let status=value["status"].as_str().unwrap_or("INVALID");
                            let interrupted=cancelled.as_deref()==Some(&foreground);
                            // A delayed stream receipt can include output from
                            // several foreground invocations. Read its native
                            // evidence from the new input after a cancellation.
                            let result_request=if (cancelled.is_some() || turn.rewound_foreground.is_some()) && !interrupted
                                && live.data.lock().unwrap().consumed(&foreground) { &foreground } else { &turn.id };
                            let evidence=transcript::conflicting_result(process,live,result_request,value).await;
                            let conflict=!interrupted && evidence["conflict"]==true;
                            let historical_error=!interrupted && evidence["historical_error"]==true;
                            let retried_error=!interrupted && evidence["retried_error"]==true;
                            let recovered_ok=status=="SUCCESS" || historical_error || retried_error;
                            log_turn(if status=="SUCCESS" {"info"} else {"warn"},"agy.sdk.result",live,turn,json!({
                                "native_pid":native.pid(),"stdout_offset":native.stdout_offset,
                                "status":match status {"SUCCESS"|"ERROR"|"INTERRUPTED"|"CANCELED"=>status,_=>"INVALID"},
                                "error_present":value["error"].is_string(),
                                "response_bytes":value["response"].as_str().map(str::len).unwrap_or(0),
                                "interrupted":interrupted,"saw_assistant":saw_assistant,
                                "conflict":conflict,"historical_error":historical_error,"retried_error":retried_error,
                                "effective_status":if recovered_ok {"SUCCESS"} else {"ERROR"},
                                "evidence":evidence}));
                            if historical_error {
                                live.diagnostic(format!("\nAgy result.status=ERROR (prior turn; current native response completed): {}\n",process.redact(value["error"].as_str().unwrap_or_default())));
                            } else if retried_error {
                                live.diagnostic(format!("\nAgy result.status=ERROR (transient API retry recovered; current native response completed): {}\n",process.redact(value["error"].as_str().unwrap_or_default())));
                            }
                            if conflict {
                                live.diagnostic(format!("\nAgy result.status=ERROR: {}\n",process.redact(value["error"].as_str().unwrap_or_default())));
                                return Err("agy_sdk_result_conflict: 输入已被原生读取，中断后已有完整回复，但原生最终回执仍报告旧中断；请核对会话结果，不要直接重发。".into());
                            }
                            let detail=value["error"].as_str().filter(|text|!text.trim().is_empty()).unwrap_or(status);
                            result=Some(if recovered_ok {Ok(())} else {Err(format!("agy_sdk_native_{status}: {}",process.redact(detail)))});
                            if turn.persistent {
                                if interrupted { return Err("agy_sdk_interrupted: 已取消当前 Agy 回合；子代理、后台任务及运行时保留。".into()); }
                                return result.take().unwrap();
                            }
                        }
                        _=>{
                            let mut data=live.data.lock().unwrap();
                            let id=format!("agy:event:{}:{}",turn.id,data.seq);
                            data.items.push(json!({"id":id,"role":"system","content":event.to_string(),"native":event,"received_at":native.received_at}));live.publish(&mut data);
                            dirty_publish=false;
                        }
                    }
                    coalesced+=1;
                    if coalesced<64 && native.has_buffered_line() {
                        next=Some(native.next_line().await);
                    }
                }
                flush_dirty_publish(live,&mut dirty_publish);
                if eof_closed {
                    break;
                }
            }
        }
    }
    let status = native.finish(shutdown.clone()).await?;
    process_finished = true;
    if cancelled.as_deref() == Some(&foreground) {
        return Err(
            "agy_sdk_interrupted: 已通过原生接口取消当前 Agy 回合。".into(),
        );
    }
    match result {
        Some(outcome) => outcome.and_then(|()| {
            if status.success() {
                Ok(())
            } else {
                Err(format!("agy_sdk_exit: {status}"))
            }
        }),
        None => Err(format!(
            "agy_sdk_no_result: {status}; 已接受输入不会自动重发。"
        )),
    }
    }.await;
    if turn.persistent && !process_finished && reusable_result(&outcome) {
        // Hosted stderr is readable without closing the pipe. A direct child's
        // collector stays attached until exit; awaiting it here would abort it.
        if outcome.is_err() && process.host_dir.is_some() {
            live.diagnostic(native.diagnostics().await);
        }
        return outcome;
    }
    if outcome.is_err() && !process_finished && !shutdown.is_cancelled() {
        log_turn(
            "warn",
            "agy.sdk.terminate",
            live,
            turn,
            json!({
            "native_pid":native.pid(),"stdout_offset":native.stdout_offset,
            "reason":"turn_error","stopping":live.stop.is_cancelled()}),
        );
        native.terminate().await;
    }
    live.diagnostic(native.diagnostics().await);
    if !shutdown.is_cancelled() {
        *slot = None;
    }
    outcome
}

fn insert_before_pending_users(items: &mut crate::sdk_frames::Rows, item: Value) -> usize {
    let mut index = items.len();
    while index > 0
        && items[index - 1]["role"] == "user"
        && items[index - 1]["native_id"].is_null()
        && items[index - 1]["status"] == "queued"
    {
        index -= 1;
    }
    items.insert(index, item);
    index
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
    use std::io::Write;
    static TMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temporary = path.with_extension(format!("tmp-{}-{seq}", std::process::id()));
    let result = (|| -> io::Result<()> {
        let parent = path.parent().unwrap();
        crate::sdk_common::private_dir(parent)?;
        let mut options = std::fs::OpenOptions::new();
        options.create(true).truncate(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(&serde_json::to_vec(value)?)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

fn flush_dirty_publish(live: &Live, dirty_publish: &mut bool) {
    if *dirty_publish {
        let mut data = live.data.lock().unwrap();
        live.publish(&mut data);
        *dirty_publish = false;
    }
}

async fn project_frame(
    process: &ProcessConfig,
    live: &Live,
    turn: &Turn,
    step: &Value,
    received: Option<String>,
    publish_now: bool,
) -> bool {
    if step["step_type"] == "tool"
        && let Some(index) = step["step_index"].as_i64()
    {
        let id = format!("agy:{}:step:{index}", live.sid);
        let known =
            live.data.lock().unwrap().items.iter().rev().any(|item| {
                item["id"] == id && item["call_id"].is_string() && item["ts"].is_string()
            });
        if !known {
            let database = process.native_path(&live.sid);
            let tool = tokio::task::spawn_blocking(move || {
                crate::sessions::agy::steps::ToolRows::open(&database)
                    .ok()?
                    .execution(index)
            })
            .await
            .ok()
            .flatten();
            if let Some((call_id, created)) = tool {
                let mut step = step.clone();
                step["call_id"] = call_id.into();
                if step["created_at"].is_null()
                    && let Some(time) =
                        created.and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
                {
                    step["created_at"] = time.to_rfc3339().into();
                }
                return project_with_publish(live, turn, &step, received, publish_now);
            }
        }
    }
    project_with_publish(live, turn, step, received, publish_now)
}

fn project(live: &Live, turn: &Turn, step: &Value, received: Option<String>) -> bool {
    project_with_publish(live, turn, step, received, true)
}

fn project_with_publish(
    live: &Live,
    turn: &Turn,
    step: &Value,
    received: Option<String>,
    publish_now: bool,
) -> bool {
    let time = crate::sdk_message_time::MessageTime::new(step, received);
    let mut data = live.data.lock().unwrap();
    if data.active.is_some() {
        data.foreground_idle = false;
    }
    if step["usage"].is_object() {
        data.step_usage = step["usage"].clone();
    }
    let kind = step["step_type"].as_str().unwrap_or("unknown");
    let native_id = format!("agy:{}:step:{}", live.sid, step["step_index"]);
    let thinking_id = format!("{native_id}:thinking");
    let thinking = step["transcript"]["thinking"]
        .as_str()
        .filter(|text| !text.trim().is_empty());
    if let Some(index) = data
        .items
        .iter()
        .rposition(|item| item["id"] == thinking_id)
    {
        let streaming_change = step["state"]
            .as_str()
            .map(|state| state == "ACTIVE")
            .filter(|&active| data.items[index]["sdk_streaming"] != active);
        enum ThinkingEdit<'a> {
            Unchanged,
            Append(&'a str),
            Replace(&'a str),
        }
        let content_edit = match thinking {
            None => ThinkingEdit::Unchanged,
            Some(new_str) => match data.items[index]["content"].as_str() {
                Some(old_str) if old_str == new_str => ThinkingEdit::Unchanged,
                Some(old_str) if new_str.len() > old_str.len() && new_str.starts_with(old_str) => {
                    ThinkingEdit::Append(&new_str[old_str.len()..])
                }
                _ => ThinkingEdit::Replace(new_str),
            },
        };
        match content_edit {
            ThinkingEdit::Unchanged => {
                if let Some(active) = streaming_change {
                    data.items.edit_metadata(index)["sdk_streaming"] = json!(active);
                }
            }
            ThinkingEdit::Append(tail) => {
                data.items.append(index, &["content"], tail);
                if let Some(active) = streaming_change {
                    data.items.edit_metadata(index)["sdk_streaming"] = json!(active);
                }
            }
            ThinkingEdit::Replace(new_str) => {
                let item = &mut data.items[index];
                if let Some(active) = streaming_change {
                    item["sdk_streaming"] = json!(active);
                }
                item["content"] = json!(new_str);
            }
        }
    } else if let Some(thinking) = thinking {
        let mut item = json!({"id":thinking_id,"role":"thinking","content":thinking,"request_id":turn.id,
            "native_type":"PLANNER_RESPONSE","sdk_streaming":step["state"]=="ACTIVE"});
        time.stamp(&mut item);
        if let Some(pos) = data.items.iter().rposition(|item| item["id"] == native_id) {
            data.items.insert(pos, item);
        } else {
            insert_before_pending_users(&mut data.items, item);
        }
    }
    // A completed step notification need not carry any visible body. Its
    // transcript is authoritative; metadata alone is not an assistant message.
    if matches!(kind, "agent_response" | "system_message" | "error_message")
        && !step["text"].as_str().is_some_and(|text| !text.is_empty())
        && !step["text_delta"]
            .as_str()
            .is_some_and(|text| !text.is_empty())
        && !data.items.iter().rev().any(|item| item["id"] == native_id)
    {
        if publish_now {
            live.publish(&mut data);
        }
        return false;
    }
    let mut saw_assistant = false;
    if kind == "user_input" {
        echo::project_user(&mut data, turn, step, &native_id, &time);
    } else {
        let index = if let Some(index) = data.items.iter().rposition(|item| item["id"] == native_id)
        {
            index
        } else {
            let role = match kind {
                "agent_response" | "error_message" => "assistant",
                "tool" => "tool",
                _ => "system",
            };
            insert_before_pending_users(
                &mut data.items,
                json!({"id":native_id,"role":role,"content":"","native_type":kind,"request_id":turn.id}),
            )
        };
        let append = kind == "agent_response"
            && !step["text"].is_string()
            && data.items[index]["content"].is_string();
        if append && let Some(delta) = step["text_delta"].as_str() {
            data.items.append(index, &["content"], delta);
        }
        let item = if append {
            data.items.edit_metadata(index)
        } else {
            &mut data.items[index]
        };
        time.stamp(item);
        if let Some(text) = step["text"].as_str() {
            item["content"] = json!(text);
        } else if !append && let Some(delta) = step["text_delta"].as_str() {
            if let Some(Value::String(s)) = item.get_mut("content") {
                s.push_str(delta);
            } else {
                item["content"] = json!(delta);
            }
        } else if !item["content"].is_string() {
            item["content"] = json!("");
        }
        let skip_native_clone = append
            && step["state"] != "DONE"
            && item["status"] == step["state"]
            && item["native"].is_object();
        if skip_native_clone
            && let (Some(native_obj), Some(step_obj)) =
                (item["native"].as_object_mut(), step.as_object())
        {
            const STREAM_BODY_KEYS: [&str; 3] = ["transcript", "text_delta", "text"];
            native_obj
                .retain(|k, _| STREAM_BODY_KEYS.contains(&k.as_str()) || step_obj.contains_key(k));
            for (k, v) in step_obj {
                if !STREAM_BODY_KEYS.contains(&k.as_str()) && native_obj.get(k) != Some(v) {
                    native_obj.insert(k.clone(), v.clone());
                }
            }
        } else {
            item["native"] = step.clone();
        }
        if item.get("status") != Some(&step["state"]) {
            item["status"] = step["state"].clone();
        }
        if kind == "agent_response" {
            saw_assistant = item["content"]
                .as_str()
                .is_some_and(|text| !text.trim().is_empty());
            item["phase"] = json!(if step["state"] == "DONE" {
                "final"
            } else {
                "progress"
            });
        }
        if kind == "tool" {
            if let Some(call_id) = step["call_id"].as_str() {
                item["call_id"] = call_id.into();
            }
            let tool = &step["tool_info"];
            if let Some(name) = tool["name"].as_str().or_else(|| step["tool_name"].as_str()) {
                item["name"] = json!(name);
            }
            if let Some(value) = tool.get("parameters") {
                item["input"] = value.clone();
            }
            if let Some(value) = tool.get("output") {
                item["output"] = value.clone();
                item["result"] = value.clone();
            }
            if let Some(value) = tool.get("error") {
                item["tool_error"] = value.clone();
                item["error"] = json!(!value.is_null());
                if !value.is_null() && tool.get("output").is_none() {
                    item["result"] = value.clone();
                }
            }
            item["content"] = json!(serde_json::to_string_pretty(&json!({"name":item["name"],"parameters":item["input"],"output":item["output"],"error":item["tool_error"]})).unwrap_or_default());
        } else if kind == "system_message" {
            item["native_type"] = json!("SYSTEM_MESSAGE");
            if let Some(fields) = step["system_fields"].as_object() {
                item.as_object_mut().unwrap().extend(fields.clone());
            }
        } else if kind == "error_message" {
            item["native_type"] = json!("ERROR_MESSAGE");
            item["phase"] = json!("progress");
            item["error"] = json!(true);
        } else if kind != "agent_response" {
            item["content"] = json!(step.to_string());
        }
    }
    if publish_now {
        live.publish(&mut data);
    }
    saw_assistant
}

fn host_key(sid: &str, request: &str) -> String {
    format!("agy:{sid}:{request}")
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
