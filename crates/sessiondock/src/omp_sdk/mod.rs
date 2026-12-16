//! Oh My Pi (`omp`) native, persistent RPC SDK transport (`omp --mode rpc`).
//! See docs/omp-sdk.md.
//! HTTP cancellation and broadcast receiver lifetimes never own a CLI process.

mod actions;
mod hosted;
mod protocol;
mod transport;

use crate::sdk_common::hosted::{
    ControlReply, HostedLive, StderrRing, check_settings_action, discard_idle_session,
    impl_hosted_live, loaded_session_uids, publish_live, send_control, stop_session,
    subscribe_session,
};
use crate::sdk_common::{
    canonical_create_cwd, check_create_request, hosted_error_kind, pending_session_value,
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
    writer_admission: AsyncMutex<()>,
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
}

struct Session {
    uid: Mutex<String>,
    sid: String,
    cwd: PathBuf,
    path: Mutex<PathBuf>,
    observed_model: Option<String>,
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
    accepted: BTreeMap<String, Value>,
    #[serde(default)]
    actions: BTreeMap<String, Value>,
    turns: VecDeque<String>,
    #[serde(skip)]
    outbound: Option<crate::sdk_common::outbox::Sender>,
    ready: bool,
    #[serde(default)]
    rpc_ready: bool,
    native_running: bool,
    #[serde(skip)]
    runtime_stop: Option<CancellationToken>,
    #[serde(skip)]
    runtime_done: Option<watch::Receiver<bool>>,
    pid: Option<u32>,
    model: Option<String>,
    effort: Option<String>,
    settings: Value,
    usage: Value,
    context_usage: Value,
    status: Value,
    retry: Value,
    compact: Value,
    background_tasks: Vec<Value>,
    error: Option<String>,
    #[serde(default)]
    runtime_error: Option<String>,
    #[serde(default)]
    last_turn: Value,
    #[serde(default)]
    interrupt_requested: bool,
    #[serde(default)]
    session_file: Option<String>,
    #[serde(deserialize_with = "hosted_error_kind")]
    error_kind: StaticErrorKind,
    stderr: StderrRing,
    #[serde(default)]
    streaming_message: String,
    #[serde(default)]
    streaming_blocks: BTreeMap<u64, Value>,
    #[serde(skip)]
    streaming_rows: BTreeMap<u64, (usize, String)>,
    #[serde(skip, default = "live_events")]
    events: crate::sdk_frames::Frames,
}

pub fn new(
    config: &crate::config::Config,
    shutdown: CancellationToken,
) -> io::Result<Option<Arc<Bridge>>> {
    let (Some(root), Some(path)) = (&config.roots.omp, &config.launcher_config) else {
        return Ok(None);
    };
    let Some(profile) =
        crate::sdk_common::host::single_profile(path, Source::Omp, "omp_sdk", "OMP")?
    else {
        return Ok(None);
    };
    Ok(Some(Arc::new(Bridge {
        writer_admission: AsyncMutex::new(()),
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

fn capabilities() -> Value {
    json!({
        "send": true,
        "interrupt": true,
        "respond": true,
        "approval": true,
        "question": true,
        "models": true,
        "create": true,
        "resume": true,
        "shared_tui": false,
        "subagents": false,
        "effort": true,
        "settings": true,
        "fast_mode": true,
        "usage": true,
        "context_usage": true,
        "compact": true,
        "rename": true,
        "fork": true,
        "steer": true,
        "shell": true,
        "mcp_elicitation": false,
        "user_dialog": false
    })
}

fn uuid() -> Result<String, String> {
    crate::sdk_common::uuid_v4().map_err(|_| "omp_sdk: random identity unavailable".to_owned())
}

/// Encode cwd to omp's session project directory name (`-tmp`, `-home-zj-Projects-foo`).
pub(crate) fn project_key(cwd: &Path) -> String {
    let canonical = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let value = canonical.to_string_lossy();
    let trimmed = value.trim_end_matches(['/', '\\']).trim_start_matches('/');
    let mut out = String::with_capacity(trimmed.len() + 1);
    out.push('-');
    let mut prev_sep = false;
    for ch in trimmed.chars() {
        if ch == '/' || ch == '\\' {
            if !prev_sep {
                out.push('-');
                prev_sep = true;
            }
        } else {
            out.push(ch);
            prev_sep = false;
        }
    }
    out
}

impl Session {
    fn new(uid: String, sid: String, cwd: PathBuf, path: PathBuf, input: &Value) -> Self {
        let events = live_events();
        Self {
            uid: Mutex::new(uid),
            sid,
            cwd,
            path: Mutex::new(path),
            observed_model: None,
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
                accepted: BTreeMap::new(),
                actions: BTreeMap::new(),
                turns: VecDeque::new(),
                outbound: None,
                ready: false,
                rpc_ready: false,
                native_running: false,
                runtime_stop: None,
                runtime_done: None,
                pid: None,
                model: input["model"].as_str().map(str::to_owned),
                effort: input["effort"].as_str().map(str::to_owned),
                settings: json!({}),
                usage: json!({}),
                context_usage: Value::Null,
                status: Value::Null,
                retry: Value::Null,
                compact: Value::Null,
                background_tasks: Vec::new(),
                error: None,
                runtime_error: None,
                last_turn: Value::Null,
                interrupt_requested: false,
                session_file: None,
                error_kind: None,
                stderr: StderrRing::default(),
                streaming_message: String::new(),
                streaming_blocks: BTreeMap::new(),
                streaming_rows: BTreeMap::new(),
                events,
            }),
        }
    }
    fn current_uid(&self) -> String {
        lock(&self.uid).clone()
    }

    fn current_path(&self) -> PathBuf {
        lock(&self.path).clone()
    }

    fn snapshot(&self, live: &Live) -> Value {
        let mut snapshot = self.snapshot_header(live);
        snapshot["raw"]["items"] = json!(live.items);
        crate::presentation::native_snapshot("omp", snapshot)
    }

    fn snapshot_header(&self, live: &Live) -> Value {
        json!({
            "seq": live.seq,
            "type": "snapshot",
            "raw": {
                "session_id": self.sid,
                "running": !live.turns.is_empty() || live.native_running,
                "requests": live.requests.values().collect::<Vec<_>>(),
                "model": live.model.as_ref().or(self.observed_model.as_ref()),
                "effort": live.effort,
                "model_observed": live.model.is_none() && self.observed_model.is_some(),
                "settings": live.settings,
                "usage": live.usage,
                "context_usage": live.context_usage,
                "status": live.status,
                "retry": live.retry,
                "compact": live.compact,
                "steers": live.accepted.values().filter(|r| r["operation"] == "steer" && r["consumed"] != true).collect::<Vec<_>>(),
                "background_tasks": live.background_tasks,
                "error": live.error,
                "error_kind": live.error_kind,
                "last_turn": live.last_turn,
                "runtime_error": live.runtime_error,
                "progress": live.turns.front().map(|id| json!({"request_id": id})),
                "capabilities": capabilities()
            }
        })
    }

    fn publish(&self, live: &mut Live) {
        self.publish_with(live, true);
    }

    fn publish_throttled(&self, live: &mut Live) {
        self.publish_with(live, false);
    }

    fn publish_with(&self, live: &mut Live, force_checkpoint: bool) {
        publish_live("omp", live, force_checkpoint, |live| {
            self.snapshot_header(live)
        });
    }

    fn receipt(&self) -> Value {
        let live = lock(&self.live);
        json!({
            "uid": self.current_uid(),
            "session_id": self.sid,
            "cwd": self.cwd,
            "capabilities": capabilities(),
            "raw": self.snapshot(&live)["raw"]
        })
    }

    async fn control(&self, request: Value) -> Result<Value, String> {
        let timeout = if request["type"] == "compact" || request["type"] == "bash" {
            240
        } else {
            60
        };
        send_control("omp", &self.live, request, timeout, protocol::request).await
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
        crate::native_sdk::resources::checkpoint_owners(&self.proc_root, state, "omp", identities)
            .await
    }

    pub async fn stop(&self, uid: &str) -> Result<bool, String> {
        let Some(session) = lock(&self.state).sessions.get(uid).cloned() else {
            return Ok(false);
        };
        stop_session("OMP", &session.live, &session.stop).await?;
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
            return Err("omp_sdk_session_busy: SDK 运行时尚未释放，请先停止会话".into());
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
            Session::current_uid,
        )
    }

    pub fn subscribe(
        &self,
        key: &str,
    ) -> Result<(Value, broadcast::Receiver<crate::sdk_frames::Frame>), String> {
        subscribe_session(
            "omp",
            lock(&self.state).sessions.get(key).cloned(),
            |s| &s.live,
            |s, live| s.snapshot(live),
        )
    }

    /// Resolve an existing OMP transcript on disk matching `uid` or `sid`.
    fn find_transcript(&self, uid: &str, sid: &str, cwd: &Path) -> PathBuf {
        let root = self
            .root
            .canonicalize()
            .unwrap_or_else(|_| self.root.clone());
        let suffix = format!("_{sid}.jsonl");
        let exact = format!("{sid}.jsonl");
        let mut fallback = None;
        if let Ok(projects) = std::fs::read_dir(&root) {
            for project in projects.flatten() {
                if !project.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                let Ok(entries) = std::fs::read_dir(project.path()) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let Some(name) = name.to_str() else { continue };
                    if name.starts_with('.') || !name.ends_with(".jsonl") {
                        continue;
                    }
                    let path = entry.path();
                    if crate::sessions::uid_for("omp", &path) == uid {
                        return path;
                    }
                    if name == exact || name.ends_with(&suffix) {
                        fallback = Some(path);
                    }
                }
            }
        }
        fallback.unwrap_or_else(|| root.join(project_key(cwd)).join(exact))
    }

    fn select(&self, target: &Value) -> Result<Arc<Session>, String> {
        if target["agent"]
            .as_str()
            .is_some_and(|agent| !agent.is_empty())
        {
            return Err("omp_sdk_unsupported: OMP subagent transcripts are read-only history views (subagents:false)".into());
        }
        let uid = target["uid"].as_str().ok_or("omp_sdk: uid is required")?;
        let sid = target["session_id"]
            .as_str()
            .ok_or("omp_sdk: resolved session_id is required")?;
        let cwd = PathBuf::from(
            target["cwd"]
                .as_str()
                .ok_or("omp_sdk: resolved cwd is required")?,
        );
        let mut state = lock(&self.state);
        if let Some(session) = state.sessions.get(uid) {
            if session.sid != sid || session.cwd != cwd {
                return Err("omp_sdk: native session identity changed".into());
            }
            return Ok(session.clone());
        }
        let path = self.find_transcript(uid, sid, &cwd);
        let seed = if !path.is_file() {
            json!({
                "model": target["sdk_model"],
                "effort": target["sdk_effort"],
            })
        } else {
            Value::Null
        };
        let mut session = Session::new(uid.into(), sid.into(), cwd, path, &seed);
        session.observed_model = target["observed_model"]
            .as_str()
            .filter(|model| !model.is_empty() && *model != "<synthetic>")
            .map(str::to_owned);
        let session = Arc::new(session);
        state.sessions.insert(uid.into(), session.clone());
        Ok(session)
    }

    async fn create(self: &Arc<Self>, target: &Value, input: &Value) -> Result<Value, String> {
        let (request, identity, cached) = {
            let state = lock(&self.state);
            check_create_request(&state.creates, target, input, "omp_sdk")?
        };
        if let Some(receipt) = cached {
            return Ok(receipt);
        }
        let cwd = canonical_create_cwd(target, "omp_sdk")?;
        let sid = uuid()?;
        let root = self
            .root
            .canonicalize()
            .unwrap_or_else(|_| self.root.clone());
        let provisional_path = root.join(project_key(&cwd)).join(format!("{sid}.jsonl"));
        let provisional_uid = crate::sessions::uid_for("omp", &provisional_path);
        let session = Arc::new(Session::new(
            provisional_uid,
            sid.clone(),
            cwd.clone(),
            provisional_path,
            input,
        ));
        // Launch and initialize `omp --mode rpc --session-id <sid>` so omp reports its
        // exact native `sessionFile` path (which includes its timestamp prefix).
        self.ensure(&session).await?;
        let final_path = {
            let live = lock(&session.live);
            live.session_file
                .as_deref()
                .filter(|p| !p.is_empty())
                .map(|p| {
                    let pb = PathBuf::from(p);
                    if let Some(parent) = pb.parent()
                        && let (Ok(canon_parent), Some(name)) =
                            (parent.canonicalize(), pb.file_name())
                    {
                        return canon_parent.join(name);
                    }
                    pb
                })
                .unwrap_or_else(|| session.current_path())
        };
        let final_uid = crate::sessions::uid_for("omp", &final_path);
        *lock(&session.path) = final_path;
        if session.current_uid() != final_uid {
            *lock(&session.uid) = final_uid.clone();
            if let Ok(new_cp) = self.checkpoint_path(&session) {
                let mut live = lock(&session.live);
                let old_cp = live.checkpoint.replace(new_cp.clone());
                if let Some(old) = old_cp
                    && old != new_cp
                {
                    let _ = std::fs::remove_file(old);
                }
                let _ = live.save_checkpoint();
            }
        }
        let mut receipt = session.receipt();
        let reported_model = {
            let live = lock(&session.live);
            live.model
                .as_ref()
                .map(|m| Value::String(m.clone()))
                .unwrap_or_else(|| input["model"].clone())
        };
        receipt["session"] = pending_session_value(&final_uid, "omp", &sid, &cwd, &reported_model);
        let mut state = lock(&self.state);
        state.sessions.insert(final_uid, session);
        state
            .creates
            .insert(request.into(), (identity, receipt.clone()));
        Ok(receipt)
    }

    pub async fn call(
        self: &Arc<Self>,
        method: &str,
        target: Value,
        input: Value,
    ) -> Result<Value, String> {
        if self.shutdown.is_cancelled() {
            return Err("omp_sdk: node shutting down".into());
        }
        if method == "create" {
            return self.create(&target, &input).await;
        }
        if method == "models" {
            return self.list_models().await;
        }
        let session = self.select(&target)?;
        let _runtime = session.runtime.read().await;
        if method == "respond" {
            return self.respond(&session, &input);
        }
        if method == "interrupt" {
            return self.interrupt(&session).await;
        }
        if method == "steer" {
            return self.steer(&session, &input).await;
        }
        let _operation = session.operations.lock().await;
        match method {
            "open" => {
                self.ensure(&session).await?;
                Ok(session.receipt())
            }
            "reattach" => self.reattach_hosted(&session).await,
            "recover" => self.recover_hosted(&session, &input).await,
            "discard" => {
                let uid = session.current_uid();
                discard_idle_session("omp", &session.live, &session.stop, || {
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
            "usage" => self.refresh_usage(&session).await,
            "settings" => self.apply_settings(&session, &input).await,
            "turn" => self.send_turn(&session, &input).await,
            "rename" | "compact" | "fork" | "shell" => self.action(&session, method, &input).await,
            _ => Err(format!(
                "omp_sdk_unsupported: {method} (capabilities: {})",
                capabilities()
            )),
        }
    }
}

fn live_events() -> crate::sdk_frames::Frames {
    crate::sdk_frames::Frames::new(128)
}

impl_hosted_live!(Live, |s| {
    s.rpc_ready = false;
    s.streaming_message.clear();
    s.streaming_blocks.clear();
    s.streaming_rows.clear();
});
