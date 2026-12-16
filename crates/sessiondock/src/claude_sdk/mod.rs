//! Claude's native, persistent stream-json SDK transport. See docs/claude-sdk.md.
//! HTTP cancellation and broadcast receiver lifetimes never own a CLI process.

mod actions;
mod background;
mod hosted;
mod protocol;
mod transport;
mod usage;
use crate::sdk_common::hosted::{
    ControlReply, HostedLive, StderrRing, check_settings_action, discard_idle_session,
    find_cached_models, impl_hosted_live, loaded_session_uids, probe_unattached_models,
    publish_live, respond_stream_request, send_control, stop_session, subscribe_session,
};
use crate::sdk_common::{
    canonical_create_cwd, check_create_request, hosted_error_kind, native_projects_home,
    pending_session_value, resolve_project_transcript,
};

use std::{
    collections::{BTreeMap, VecDeque},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, RwLock, broadcast, watch};
use tokio_util::sync::CancellationToken;

use crate::lifecycle::{launcher::CliProfile, model::Source};

type StaticErrorKind = Option<&'static str>;

pub struct Bridge {
    root: PathBuf,
    state_dir: Option<PathBuf>,
    profile: CliProfile,
    proc_root: PathBuf,
    shutdown: CancellationToken,
    state: Mutex<BridgeState>,
}

#[derive(Default)]
struct BridgeState {
    sessions: BTreeMap<String, Arc<Session>>,
    creates: BTreeMap<String, (Value, Value)>,
    forks: BTreeMap<String, (Value, Option<Value>)>,
}

struct Session {
    uid: String,
    sid: String,
    cwd: PathBuf,
    path: PathBuf,
    observed_model: Option<String>,
    fork: Option<(PathBuf, String)>,
    fork_metadata: Value,
    runtime: RwLock<()>,
    operations: AsyncMutex<()>,
    live: Mutex<Live>,
    stop: CancellationToken,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Live {
    #[serde(skip)]
    checkpoint: Option<PathBuf>,
    #[serde(skip)]
    last_checkpoint: Option<std::time::Instant>,
    #[serde(skip)]
    last_checkpoint_error: Option<String>,
    #[serde(default)]
    stdout_offset: u64,
    #[serde(default)]
    host_key: Option<String>,
    seq: u64,
    items: crate::sdk_frames::Rows,
    #[serde(skip)]
    message_time: crate::sdk_message_time::MessageTime,
    requests: BTreeMap<String, Value>,
    #[serde(skip)]
    controls: BTreeMap<String, ControlReply>,
    #[serde(default)]
    control_requests: BTreeMap<String, Value>,
    #[serde(default)]
    initialization_requests: Vec<Value>,
    accepted: BTreeMap<String, Value>,
    actions: BTreeMap<String, Value>,
    turns: VecDeque<String>,
    #[serde(skip)]
    outbound: Option<crate::sdk_common::outbox::Sender>,
    ready: bool,
    native_running: bool,
    state_observed: bool,
    #[serde(skip)]
    runtime_stop: Option<CancellationToken>,
    #[serde(skip)]
    runtime_done: Option<watch::Receiver<bool>>,
    pid: Option<u32>,
    model: Option<String>,
    effort: Option<String>,
    models: Value,
    settings: Value,
    usage: Value,
    message_usage: BTreeMap<String, Value>,
    model_usage: Value,
    context_usage: Value,
    rate_limits: Value,
    usage_errors: BTreeMap<String, String>,
    #[serde(skip)]
    refreshing_usage: bool,
    status: Value,
    retry: Value,
    compact: Value,
    background_tasks: Vec<Value>,
    #[serde(default)]
    background_level_seen: bool,
    #[serde(default)]
    background_starts: BTreeMap<String, Value>,
    error: Option<String>,
    #[serde(default)]
    runtime_error: Option<String>,
    #[serde(default)]
    last_turn: Value,
    #[serde(default)]
    interrupt_requested: bool,
    #[serde(deserialize_with = "hosted_error_kind")]
    error_kind: StaticErrorKind,
    // Diagnostic tail is private and redacted, never returned in snapshots.
    stderr: StderrRing,
    streaming_message: String,
    streaming_blocks: BTreeMap<u64, Value>,
    #[serde(skip)]
    streaming_rows: BTreeMap<u64, (usize, String, &'static str)>,
    #[serde(skip, default = "live_events")]
    events: crate::sdk_frames::Frames,
}

pub fn new(
    config: &crate::config::Config,
    shutdown: CancellationToken,
) -> io::Result<Option<Arc<Bridge>>> {
    let (Some(root), Some(path)) = (&config.roots.claude, &config.launcher_config) else {
        return Ok(None);
    };
    let Some(profile) =
        crate::sdk_common::host::single_profile(path, Source::Claude, "claude_sdk", "Claude")?
    else {
        return Ok(None);
    };
    Ok(Some(Arc::new(Bridge {
        root: root.clone(),
        state_dir: Some(crate::sdk_common::host::state_dir(
            config.state_dir.as_deref(),
        )),
        profile,
        proc_root: config.proc_root.clone(),
        shutdown,
        state: Mutex::default(),
    })))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn parse_json(text: &str) -> Result<Value, String> {
    crate::sdk_common::parse_json(text).map_err(|_| "claude_sdk: invalid native JSON".into())
}

fn capabilities() -> Value {
    json!({"send":true,"interrupt":true,"respond":true,"approval":true,"question":true,
        "models":true,"create":true,"resume":cfg!(any(target_os="linux",target_os="macos",windows)),"shared_tui":false,
        "subagents":false,"effort":true,"settings":true,"permission_mode":true,"fast_mode":true,
        "usage":true,"context_usage":true,"compact":true,"rename":true,
        "fork":true,"fork_before":true,"revert":true,
        "mcp_elicitation":true,"user_dialog":true,
        "limitations":["Claude stream-json owns an independent CLI runtime; an active independent TUI cannot be attached or taken over.",
            "Claude subagent transcripts cannot be resumed as independent SDK sessions."]})
}

fn uuid() -> Result<String, String> {
    crate::sdk_common::uuid_v4().map_err(|_| "claude_sdk: random identity unavailable".to_owned())
}

/// Claude 2.1.302 sanitizePath: JS UTF-16 replacement, 200 characters then
/// Math.abs(simpleHash(original)).toString(36). This is native naming, no quota.
fn project_key(cwd: &Path) -> String {
    let text = cwd.to_string_lossy();
    let units: Vec<_> = text.encode_utf16().collect();
    let mut key: String = units
        .iter()
        .map(|c| {
            if *c <= 127 && (*c as u8).is_ascii_alphanumeric() {
                *c as u8 as char
            } else {
                '-'
            }
        })
        .collect();
    if units.len() > 200 {
        key.truncate(200);
        let hash = units
            .iter()
            .fold(0i32, |h, c| h.wrapping_mul(31).wrapping_add(i32::from(*c)));
        let mut number = i64::from(hash).unsigned_abs();
        let mut suffix = Vec::new();
        loop {
            suffix.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(number % 36) as usize] as char);
            number /= 36;
            if number == 0 {
                break;
            }
        }
        key.push('-');
        key.extend(suffix.into_iter().rev());
    }
    key
}

impl Session {
    fn new(uid: String, sid: String, cwd: PathBuf, path: PathBuf, input: &Value) -> Self {
        let events = crate::sdk_frames::Frames::new(128);
        Self {
            uid,
            sid,
            cwd,
            path,
            observed_model: None,
            fork: None,
            fork_metadata: Value::Null,
            runtime: RwLock::new(()),
            operations: AsyncMutex::new(()),
            stop: CancellationToken::new(),
            live: Mutex::new(Live {
                checkpoint: None,
                last_checkpoint: None,
                last_checkpoint_error: None,
                stdout_offset: 0,
                host_key: None,
                seq: 0,
                items: Default::default(),
                message_time: Default::default(),
                requests: BTreeMap::new(),
                controls: BTreeMap::new(),
                control_requests: BTreeMap::new(),
                initialization_requests: Vec::new(),
                accepted: BTreeMap::new(),
                actions: BTreeMap::new(),
                turns: VecDeque::new(),
                outbound: None,
                ready: false,
                native_running: false,
                state_observed: false,
                runtime_stop: None,
                runtime_done: None,
                pid: None,
                model: input["model"].as_str().map(str::to_owned),
                effort: input["effort"].as_str().map(str::to_owned),
                models: Value::Null,
                settings: json!({}),
                usage: json!({}),
                message_usage: BTreeMap::new(),
                model_usage: Value::Null,
                context_usage: Value::Null,
                rate_limits: Value::Null,
                usage_errors: BTreeMap::new(),
                refreshing_usage: false,
                status: Value::Null,
                retry: Value::Null,
                compact: Value::Null,
                background_tasks: vec![],
                background_level_seen: false,
                background_starts: BTreeMap::new(),
                error: None,
                runtime_error: None,
                last_turn: Value::Null,
                interrupt_requested: false,
                error_kind: None,
                stderr: StderrRing::default(),
                streaming_message: String::new(),
                streaming_blocks: BTreeMap::new(),
                streaming_rows: BTreeMap::new(),
                events,
            }),
        }
    }

    fn snapshot(&self, live: &Live) -> Value {
        let mut snapshot = self.snapshot_header(live);
        snapshot["raw"]["items"] = json!(live.items);
        crate::presentation::native_snapshot("claude", snapshot)
    }

    fn snapshot_header(&self, live: &Live) -> Value {
        json!({"seq":live.seq,"type":"snapshot","raw":{
            "session_id":self.sid,"running":!live.turns.is_empty() || live.native_running,
            "requests":live.requests.values().collect::<Vec<_>>(),"model":live.model.as_ref().or(self.observed_model.as_ref()),"effort":live.effort,
            "model_observed":live.model.is_none() && self.observed_model.is_some(),
            "settings":live.settings,"usage":live.usage,"model_usage":live.model_usage,
            "context_usage":live.context_usage,"rate_limits":live.rate_limits,
            "usage_errors":live.usage_errors,"status":live.status,"retry":live.retry,"compact":live.compact,
            "background_tasks":live.background_tasks,
            "background_commands":background::commands(&live.background_tasks, &live.items),
            "error":live.error,"error_kind":live.error_kind,
            "last_turn":live.last_turn,"runtime_error":live.runtime_error,
            "progress":live.turns.front().map(|id|json!({"request_id":id})),
            "capabilities":capabilities()}})
    }

    fn publish(&self, live: &mut Live) {
        self.publish_with(live, true);
    }

    fn publish_throttled(&self, live: &mut Live) {
        self.publish_with(live, false);
    }

    fn publish_with(&self, live: &mut Live, force_checkpoint: bool) {
        publish_live("claude", live, force_checkpoint, |live| {
            self.snapshot_header(live)
        });
    }

    fn receipt(&self) -> Value {
        let live = lock(&self.live);
        json!({"uid":self.uid,"session_id":self.sid,"cwd":self.cwd,
            "capabilities":capabilities(),"raw":self.snapshot(&live)["raw"]})
    }

    async fn control(&self, request: Value) -> Result<Value, String> {
        send_control(
            "claude",
            &self.live,
            request,
            60,
            |id, req| json!({"type":"control_request","request_id":id,"request":req}),
        )
        .await
    }
}

impl Bridge {
    pub(crate) async fn resource_process_owners(
        &self,
        identities: &[(String, String)],
    ) -> Vec<(String, process_links::Process)> {
        let Some(state) = &self.state_dir else {
            return Vec::new();
        };
        crate::native_sdk::resources::checkpoint_owners(
            &self.proc_root,
            state,
            "claude",
            identities,
        )
        .await
    }

    pub async fn stop(&self, uid: &str) -> Result<bool, String> {
        let Some(session) = lock(&self.state).sessions.get(uid).cloned() else {
            return Ok(false);
        };
        stop_session("Claude", &session.live, &session.stop).await?;
        let mut state = lock(&self.state);
        if state
            .sessions
            .get(uid)
            .is_some_and(|current| Arc::ptr_eq(current, &session))
        {
            state.sessions.remove(uid);
        }
        Ok(true)
    }

    pub(crate) fn discard_released_creation(&self, uid: &str) -> Result<Value, String> {
        let mut state = lock(&self.state);
        if state.sessions.contains_key(uid) {
            return Err("claude_sdk_session_busy: SDK 运行时尚未释放，请先停止会话".into());
        }
        state
            .creates
            .retain(|_, (_, receipt)| receipt["uid"] != uid);
        Ok(json!({"discarded":true,"native_history_preserved":true}))
    }

    pub fn loaded_uids(&self) -> Vec<String> {
        loaded_session_uids(
            lock(&self.state).sessions.values(),
            |s| &s.live,
            |s| s.uid.clone(),
        )
    }

    /// Snapshot and receiver are acquired under the same lock as every update.
    /// Main sessions use uid. Subagent uid:agent is reserved but unsupported.
    pub fn subscribe(
        &self,
        key: &str,
    ) -> Result<(Value, broadcast::Receiver<crate::sdk_frames::Frame>), String> {
        subscribe_session(
            "claude",
            lock(&self.state).sessions.get(key).cloned(),
            |s| &s.live,
            |s, live| s.snapshot(live),
        )
    }

    pub(crate) fn empty_creation_path(&self, uid: &str, sid: &str, cwd: &Path) -> Option<PathBuf> {
        self.native_home().ok()?;
        if cwd.canonicalize().ok()?.as_path() != cwd {
            return None;
        }
        let path = self
            .root
            .join(project_key(cwd))
            .join(format!("{sid}.jsonl"));
        (crate::sessions::uid_for("claude", &path) == uid
            && std::fs::symlink_metadata(&path)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound))
        .then_some(path)
    }

    fn native_home(&self) -> Result<PathBuf, String> {
        native_projects_home(&self.profile, &self.root, "CLAUDE_CONFIG_DIR", "claude_sdk")
    }

    fn select(&self, target: &Value) -> Result<Arc<Session>, String> {
        if target["agent"]
            .as_str()
            .is_some_and(|agent| !agent.is_empty())
        {
            return Err("claude_sdk_unsupported: native Claude subagent transcripts cannot be independently resumed (subagents:false)".into());
        }
        let uid = target["uid"]
            .as_str()
            .ok_or("claude_sdk: uid is required")?;
        let sid = target["session_id"]
            .as_str()
            .ok_or("claude_sdk: resolved session_id is required")?;
        let cwd = PathBuf::from(
            target["cwd"]
                .as_str()
                .ok_or("claude_sdk: resolved cwd is required")?,
        );
        let mut state = lock(&self.state);
        if let Some(session) = state.sessions.get(uid) {
            if session.sid != sid || session.cwd != cwd {
                return Err("claude_sdk: native session identity changed".into());
            }
            return Ok(session.clone());
        }
        self.native_home()?;
        if target["sdk_fork"].is_object() {
            let session = self.restore_fork(target)?;
            state.sessions.insert(uid.into(), session.clone());
            return Ok(session);
        }
        let (path, seed) = if target["sdk_pending"] == true {
            let path = resolve_project_transcript(&self.root, "claude", uid, sid, None)
                .or_else(|err| self.empty_creation_path(uid, sid, &cwd).ok_or(err))?;
            let seed = if !path.is_file() {
                json!({
                    "model": target["sdk_model"],
                    "effort": target["sdk_effort"],
                })
            } else {
                Value::Null
            };
            (path, seed)
        } else {
            (
                resolve_project_transcript(&self.root, "claude", uid, sid, None)?,
                Value::Null,
            )
        };
        let mut session = Session::new(uid.into(), sid.into(), cwd, path, &seed);
        // Historical evidence is display-only until stream-json reports the
        // runtime's model. Never turn a resumed transcript into a CLI override.
        session.observed_model = target["observed_model"]
            .as_str()
            .filter(|model| !model.is_empty() && *model != "<synthetic>")
            .map(str::to_owned);
        let session = Arc::new(session);
        state.sessions.insert(uid.into(), session.clone());
        Ok(session)
    }

    fn create(&self, target: &Value, input: &Value) -> Result<Value, String> {
        self.native_home()?;
        let mut state = lock(&self.state);
        let (request, identity, cached) =
            check_create_request(&state.creates, target, input, "claude_sdk")?;
        if let Some(receipt) = cached {
            return Ok(receipt);
        }
        let cwd = canonical_create_cwd(target, "claude_sdk")?;
        let sid = uuid()?;
        let path = self
            .root
            .join(project_key(&cwd))
            .join(format!("{sid}.jsonl"));
        let uid = crate::sessions::uid_for("claude", &path);
        let session = Arc::new(Session::new(
            uid.clone(),
            sid.clone(),
            cwd.clone(),
            path,
            input,
        ));
        let mut receipt = session.receipt();
        receipt["session"] = pending_session_value(&uid, "claude", &sid, &cwd, &input["model"]);
        state.sessions.insert(uid, session);
        state
            .creates
            .insert(request.into(), (identity, receipt.clone()));
        Ok(receipt)
    }

    async fn probe_models(
        self: &Arc<Self>,
        refresh: bool,
        target: &Value,
    ) -> Result<Value, String> {
        probe_unattached_models(
            "claude",
            refresh,
            target,
            &self.profile,
            capabilities(),
            || {
                find_cached_models(lock(&self.state).sessions.values(), |s| {
                    lock(&s.live).models.clone()
                })
            },
            || self.native_home().map(|_| ()),
            |sid, cwd| {
                let path = self
                    .root
                    .join(project_key(&cwd))
                    .join(format!("{sid}.jsonl"));
                Arc::new(Session::new(String::new(), sid, cwd, path, &Value::Null))
            },
            |session| async move {
                self.ensure(&session)
                    .await
                    .map(|_| lock(&session.live).models.clone())
            },
            |session| session.stop.cancel(),
        )
        .await
    }

    pub async fn call(
        self: &Arc<Self>,
        method: &str,
        target: Value,
        input: Value,
    ) -> Result<Value, String> {
        if self.shutdown.is_cancelled() {
            return Err("claude_sdk: node shutting down".into());
        }
        if method == "create" {
            return self.create(&target, &input);
        }
        if method == "models" && target["uid"].as_str().is_none() {
            return self.probe_models(input["refresh"] == true, &target).await;
        }
        let session = self.select(&target)?;
        let _runtime = session.runtime.read().await;
        if method == "respond" {
            return self.respond(&session, &input);
        }
        if method == "interrupt" {
            let idle = {
                let live = lock(&session.live);
                live.turns.is_empty() && !live.native_running
            };
            if idle {
                return Err("claude_sdk_idle: no accepted native turn is running".into());
            }
            // Explicit interruption uses the native control protocol, never a key or signal.
            let result = session.control(json!({"subtype":"interrupt"})).await?;
            return Ok(json!({"interrupted":true,"session_id":session.sid,"raw":result}));
        }
        let _operation = session.operations.lock().await;
        match method {
            "rename" => {
                self.ensure(&session).await?;
                let title = input["title"]
                    .as_str()
                    .ok_or("claude_sdk: title required")?;
                session.control(json!({"subtype":"rename_session","title":title,"source":"host","session_id":session.sid})).await
            }
            "fork" => self.fork_session(&session, &input).await,
            "revert" => self.revert_session(&session, &input).await,
            "discard" => {
                let uid = session.uid.clone();
                discard_idle_session("claude", &session.live, &session.stop, || {
                    let mut state = lock(&self.state);
                    if state
                        .sessions
                        .get(&uid)
                        .is_some_and(|current| Arc::ptr_eq(current, &session))
                    {
                        state.sessions.remove(&uid);
                    }
                    state
                        .creates
                        .retain(|_, (_, receipt)| receipt["uid"] != uid);
                })
                .await
            }
            "open" | "models" | "recover" | "reattach" => {
                if method == "reattach" {
                    return self.reattach_hosted(&session).await;
                }
                if method == "recover" {
                    return self.recover_hosted(&session, &input).await;
                }
                self.ensure(&session).await?;
                session.schedule_usage();
                if method == "models" {
                    return Ok(
                        json!({"models":lock(&session.live).models,"capabilities":capabilities()}),
                    );
                }
                Ok(session.receipt())
            }
            "usage" => {
                self.ensure(&session).await?;
                session.refresh_usage().await;
                Ok(session.receipt())
            }
            "settings" => {
                let request_id = {
                    let live = lock(&session.live);
                    let (id, cached) = check_settings_action("claude", &live.actions, &input)?;
                    if let Some(receipt) = cached {
                        return Ok(receipt);
                    }
                    id.to_owned()
                };
                self.ensure(&session).await?;
                lock(&session.live)
                    .actions
                    .insert(request_id.clone(), json!({"input":input}));
                if let Some(mode) = input["permission_mode"].as_str() {
                    session
                        .control(json!({"subtype":"set_permission_mode","mode":mode}))
                        .await?;
                    let mut live = lock(&session.live);
                    live.settings["permission_mode"] = json!(mode);
                    session.publish(&mut live);
                }
                if let Some(model) = input["model"].as_str() {
                    session
                        .control(json!({"subtype":"set_model","model":model}))
                        .await?;
                    let mut live = lock(&session.live);
                    live.model = Some(model.into());
                    session.publish(&mut live);
                }
                let mut flags = json!({});
                if let Some(fast) = input["fast_mode"].as_bool() {
                    flags["fastMode"] = json!(fast);
                }
                if let Some(effort) = input["effort"].as_str() {
                    flags["effortLevel"] = json!(effort);
                }
                if !flags.as_object().unwrap().is_empty() {
                    session
                        .control(json!({"subtype":"apply_flag_settings","settings":flags}))
                        .await?;
                    let mut live = lock(&session.live);
                    if let Some(fast) = input["fast_mode"].as_bool() {
                        live.settings["fast_mode"] = json!(fast);
                    }
                    if let Some(effort) = input["effort"].as_str() {
                        live.effort = Some(effort.into());
                    }
                    session.publish(&mut live);
                }
                let receipt = json!({"configured":true,"request_id":request_id,"session_id":session.sid,
                    "settings":lock(&session.live).settings});
                lock(&session.live).actions.get_mut(&request_id).unwrap()["receipt"] =
                    receipt.clone();
                Ok(receipt)
            }
            "turn" | "compact" => {
                if method == "compact" && input["request_id"].as_str().is_none_or(str::is_empty) {
                    return Err("claude_sdk: compact request_id is required".into());
                }
                let request_id = input["request_id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or(uuid()?);
                let dedup_key = if method == "compact" {
                    format!("compact:{request_id}")
                } else {
                    request_id.clone()
                };
                if let Some(receipt) = lock(&session.live).accepted.get(&dedup_key).cloned() {
                    return Ok(receipt);
                }
                self.ensure(&session).await?;
                self.check_conflict(&session).await?;
                let compact_text;
                let text = if method == "compact" {
                    let instructions = input["instructions"]
                        .as_str()
                        .or_else(|| input["custom_instructions"].as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if let Some(instr) = instructions {
                        compact_text = format!("/compact {instr}");
                        compact_text.as_str()
                    } else {
                        "/compact"
                    }
                } else {
                    input["text"]
                        .as_str()
                        .ok_or("claude_sdk: text must be a string")?
                };
                let content = json!(text);
                let (model, effort) = {
                    let live = lock(&session.live);
                    (live.model.clone(), live.effort.clone())
                };
                if let Some(next) = input["model"]
                    .as_str()
                    .filter(|next| model.as_deref() != Some(*next))
                {
                    session
                        .control(json!({"subtype":"set_model","model":next}))
                        .await?;
                    lock(&session.live).model = Some(next.into());
                }
                if let Some(next) = input["effort"]
                    .as_str()
                    .filter(|next| effort.as_deref() != Some(*next))
                {
                    session.control(json!({"subtype":"apply_flag_settings","settings":{"effortLevel":next}})).await?;
                    lock(&session.live).effort = Some(next.into());
                }
                let message_id = uuid()?;
                let mut live = lock(&session.live);
                let sender = live
                    .outbound
                    .clone()
                    .ok_or("claude_sdk: native transport disconnected")?;
                let frame = json!({"type":"user","session_id":session.sid,"uuid":message_id,
                    "parent_tool_use_id":null,"message":{"role":"user","content":content}});
                let receipt = json!({"accepted":true,"request_id":request_id,"session_id":session.sid,"message_id":message_id,"sdkhost":live.host_key.is_some()});
                live.accepted.insert(dedup_key, receipt.clone());
                live.turns.push_back(request_id.clone());
                live.items.push(json!({"id":message_id,"native_id":message_id,"role":"user","content":text,"text":text,"request_id":request_id,"received_at":crate::sdk_message_time::now()}));
                if method == "compact" {
                    live.compact = json!({"state":"requested","request_id":request_id});
                } else {
                    live.compact = Value::Null;
                }
                live.retry = Value::Null;
                live.error = None;
                live.error_kind = None;
                live.runtime_error = None;
                live.last_turn = Value::Null;
                live.interrupt_requested = false;
                session.publish(&mut live);
                if let Some(err) = live.last_checkpoint_error.clone() {
                    return Err(err);
                }
                sender
                    .send(frame)
                    .map_err(|_| "claude_sdk: native transport disconnected")?;
                Ok(receipt)
            }
            _ => Err(format!(
                "claude_sdk_unsupported: {method} (capabilities: {})",
                capabilities()
            )),
        }
    }

    fn respond(&self, session: &Session, input: &Value) -> Result<Value, String> {
        respond_stream_request(
            "claude",
            &session.live,
            input,
            protocol::permission_result,
            |live| session.publish(live),
        )
    }
}

fn live_events() -> crate::sdk_frames::Frames {
    crate::sdk_frames::Frames::new(128)
}

impl_hosted_live!(Live, |s| {
    s.background_level_seen = false;
    s.background_starts.clear();
});
