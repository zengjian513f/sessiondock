//! OpenCode v2 native API bridge. Contract and protocol evidence:
//! docs/opencode-sdk.md. No HTTP facade or native file writer lives here.
mod actions;
pub(crate) mod background;
mod project;
mod transport;

use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use transport::{Transport, encoded};

pub struct Bridge {
    transport: Transport,
    root: PathBuf,
    database: Option<PathBuf>,
    proc_root: PathBuf,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    creates: tokio::sync::Mutex<HashMap<String, Value>>,
}

struct Session {
    uid: String,
    sid: String,
    cwd: PathBuf,
    state: Mutex<Live>,
    operation: Arc<tokio::sync::Mutex<()>>,
    wake: tokio::sync::Notify,
}

struct Live {
    seq: u64,
    raw: Value,
    records: HashMap<String, Value>,
    items: crate::sdk_frames::Rows,
    dirty_items: bool,
    requests: Vec<Value>,
    turns: HashMap<String, String>,
    sending: usize,
    catalog: Vec<Value>,
    controls: HashMap<String, Value>,
    background_checked: Option<Instant>,
    background_reading: bool,
    background_jobs: Vec<Value>,
    events: crate::sdk_frames::Frames,
}

impl Live {
    fn project_background_commands(&mut self) {
        self.raw["background_commands"] = json!(background::merge_commands(
            &self.background_jobs,
            background::message_commands(self.records.values().map(|v| (v["type"].as_str(), v))),
        ));
    }

    fn snapshot_header(&self) -> Value {
        let mut meta = self.raw.clone();
        meta["requests"] = json!(self.requests);
        json!({"seq":self.seq,"type":"snapshot","raw":meta})
    }

    fn snapshot(&self) -> Value {
        let mut snapshot = self.snapshot_header();
        snapshot["raw"]["items"] = json!(&*self.items);
        crate::presentation::native_snapshot("opencode", snapshot)
    }

    fn publish(&mut self) {
        self.dirty_items = false;
        self.seq += 1;
        let edits = self.items.take_edits();
        self.events.publish("opencode", edits, || {
            (
                self.snapshot_header(),
                self.items.iter().enumerate().collect(),
            )
        });
    }

    fn error(&mut self, error: &str) {
        self.raw["error"] = json!(error);
        self.publish();
    }
}

/// Configuration only: neither the native CLI nor an API process is started.
pub fn new(
    config: &crate::config::Config,
    shutdown: CancellationToken,
) -> io::Result<Option<Arc<Bridge>>> {
    let (Some(root), Some(path)) = (&config.roots.opencode, &config.launcher_config) else {
        return Ok(None);
    };
    let Some(profile) = crate::sdk_common::host::single_profile(
        path,
        crate::lifecycle::model::Source::Opencode,
        "opencode_sdk",
        "OpenCode",
    )?
    else {
        return Ok(None);
    };
    // The API must use the default shared service. A private CLI runtime cannot
    // be shared safely with an independently running TUI.
    if profile
        .args
        .iter()
        .any(|a| a == "--standalone" || a == "--server" || a.starts_with("--server="))
    {
        return Err(io::Error::other(
            "OpenCode SDK profile must use the shared native service",
        ));
    }
    Ok(Some(Arc::new(Bridge {
        transport: Transport::new(
            profile,
            shutdown,
            crate::sdk_common::host::state_dir(config.state_dir.as_deref()),
            root,
        )?,
        root: root.clone(),
        database: config.opencode_db.clone(),
        proc_root: config.proc_root.clone(),
        sessions: Mutex::new(HashMap::new()),
        creates: tokio::sync::Mutex::new(HashMap::new()),
    })))
}

impl Bridge {
    pub async fn stop(&self, uid: &str) -> Result<bool, String> {
        let session = self
            .sessions
            .lock()
            .map_err(|_| "OpenCode SDK state poisoned")?
            .get(uid)
            .cloned();
        let Some(session) = session else {
            return Ok(false);
        };
        self.check_runtime(&session.sid, &session.cwd).await?;
        let _guard = session.operation.lock().await;
        self.transport
            .api(
                &session.cwd,
                "POST",
                &format!(
                    "/api/session/{}/interrupt?resume=false",
                    encoded(&session.sid)
                ),
                None,
            )
            .await?;
        self.sessions
            .lock()
            .map_err(|_| "OpenCode SDK state poisoned")?
            .remove(uid);
        let mut state = session
            .state
            .lock()
            .map_err(|_| "OpenCode SDK state poisoned")?;
        state.raw["stopped"] = json!(true);
        let _ = state
            .events
            .send(Arc::from(json!({"method":"bridge/stopped"}).to_string()));
        session.wake.notify_one();
        Ok(true)
    }

    pub fn loaded_uids(&self) -> Vec<String> {
        self.sessions
            .lock()
            .map(|sessions| {
                sessions
                    .iter()
                    .filter(|(key, session)| {
                        key.split(':').count() == 2
                            && session
                                .state
                                .lock()
                                .map(|state| state.raw["error"].is_null())
                                .unwrap_or(false)
                    })
                    .map(|(_, session)| session.uid.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn subscribe(
        &self,
        key: &str,
    ) -> Result<(Value, broadcast::Receiver<crate::sdk_frames::Frame>), String> {
        let session = self
            .sessions
            .lock()
            .map_err(|_| "OpenCode SDK state poisoned")?
            .get(key)
            .cloned()
            .ok_or("请先打开此 OpenCode SDK 会话")?;
        let state = session
            .state
            .lock()
            .map_err(|_| "OpenCode SDK state poisoned")?;
        // One lock covers both operations: an update cannot land between them.
        session.wake.notify_one();
        Ok((state.snapshot(), state.events.subscribe()))
    }

    pub async fn call(
        self: &Arc<Self>,
        method: &str,
        target: Value,
        input: Value,
    ) -> Result<Value, String> {
        // Accepted operations run independently of the HTTP request/SSE lifetime.
        let bridge = self.clone();
        let method = method.to_owned();
        tokio::spawn(async move { bridge.dispatch(&method, target, input).await })
            .await
            .map_err(|e| format!("OpenCode SDK worker: {e}"))?
    }

    async fn dispatch(
        self: &Arc<Self>,
        method: &str,
        target: Value,
        input: Value,
    ) -> Result<Value, String> {
        match method {
            "models" if target["uid"].as_str().is_none() => {
                self.models(std::path::Path::new(string(&target, "cwd")?))
                    .await
            }
            "create" => self.create(&target, &input).await,
            "background_output" => self.background_output(&target, &input).await,
            "open" => {
                let (session, key) = self.open(&target).await?;
                Ok(
                    json!({"uid":session.uid,"session_id":session.sid,"cwd":session.cwd,"key":key,"capabilities":capabilities()}),
                )
            }
            "turn" | "steer" | "interrupt" | "respond" | "models" | "discard" | "queue_cancel"
            | "queue_update" | "fork" | "revert" | "unrevert" | "revert_commit" | "compact"
            | "shell" | "command" | "settings" | "agents" | "commands" | "usage" | "rename" => {
                let (session, _) = self.open(&target).await?;
                match method {
                    "turn" => self.turn(session, input).await,
                    "steer" => {
                        let request = string(&input, "request_id")?;
                        let text = string(&input, "text")?;
                        self.check_runtime(&session.sid, &session.cwd).await?;
                        let _guard = session.operation.lock().await;
                        if session.state.lock().map_err(|_| "OpenCode SDK state poisoned")?.raw["progress"].is_null() {
                            return Err("OpenCode 当前没有可引导的任务".into());
                        }
                        let id = random_id("msg_")?;
                        self.transport.api(&session.cwd,"POST",
                            &format!("/api/session/{}/prompt",encoded(&session.sid)),
                            Some(json!({"id":id,"text":text,"delivery":"steer"}))).await?;
                        session.wake.notify_one();
                        Ok(json!({"accepted":true,"request_id":request,"message_id":id}))
                    }
                    "interrupt" => {
                        self.check_runtime(&session.sid, &session.cwd).await?;
                        let _guard = session.operation.lock().await;
                        self.transport.api(&session.cwd,"POST",&format!("/api/session/{}/interrupt?resume=false",encoded(&session.sid)),None).await
                    }
                    "respond" => self.respond(&session, input).await,
                    "models" => {
                        let result = self.models(&session.cwd).await?;
                        if let Some(models) = result["models"]
                            .as_array()
                            .filter(|rows| !rows.is_empty())
                            && let Ok(mut state) = session.state.lock()
                        {
                            state.catalog = models.clone();
                        }
                        Ok(result)
                    }
                    // Native remove is irreversible. Discard only releases the
                    // browser draft; ordinary delete owns native destruction.
                    "discard" => Err("OpenCode 原生会话没有可撤销 discard；请使用已确认的原生删除操作 (capability discard=false)".into()),
                    _ => self.action(&session, method, input).await,
                }
            }
            _ => Err(format!("OpenCode SDK 不支持 {method}")),
        }
    }

    async fn create(self: &Arc<Self>, target: &Value, input: &Value) -> Result<Value, String> {
        let request = string(input, "request_id")?;
        let cwd = PathBuf::from(string(target, "cwd")?);
        let cwd = cwd.canonicalize().map_err(|e| e.to_string())?;
        if !cwd.is_dir() {
            return Err("OpenCode cwd 不是目录".into());
        }
        self.check_runtime("", &cwd).await?;
        let mut creates = self.creates.lock().await;
        if let Some(value) = creates.get(request) {
            if value["cwd"] != json!(cwd) {
                return Err("request_id 已用于另一个目录".into());
            }
            if value.get("session").is_some() {
                return Ok(value.clone());
            }
        }
        let native_id = match creates.get(request).and_then(|v| v["session_id"].as_str()) {
            Some(sid) => sid.to_owned(),
            None => random_id("ses_")?,
        };
        creates.insert(request.into(), json!({"cwd":cwd,"session_id":native_id}));
        let mut body = json!({"id":native_id,"location":{"directory":cwd}});
        if let Some(model) = model(input, None)? {
            body["model"] = model;
        }
        // Retry an ambiguous HTTP result against the same native identity.
        let response = match self
            .transport
            .api(
                &cwd,
                "GET",
                &format!("/api/session/{}", encoded(&native_id)),
                None,
            )
            .await
        {
            Ok(existing) => existing,
            Err(_) => {
                self.transport
                    .api(&cwd, "POST", "/api/session", Some(body))
                    .await?
            }
        };
        let info = &response["data"];
        let target = self.identity(info)?;
        let (session, key) = self.install(&target, info).await?;
        let value = json!({"uid":session.uid,"session_id":session.sid,"cwd":session.cwd,"key":key,
            "session":{"uid":session.uid,"source":"opencode","session_id":session.sid,"sid":session.sid,
                "cwd":session.cwd,"title":info["title"],"model":info["model"]},"capabilities":capabilities()});
        creates.insert(request.into(), value.clone());
        Ok(value)
    }

    fn identity(&self, info: &Value) -> Result<Value, String> {
        let sid = string(info, "id")?;
        let project = string(info, "projectID")?;
        if !crate::sessions::opencode::safe_id(sid) || !crate::sessions::opencode::safe_id(project)
        {
            return Err("OpenCode 原生路径身份无效".into());
        }
        let path = self.root.join(project).join(sid);
        Ok(
            json!({"uid":crate::sessions::uid_for("opencode",&path),"session_id":sid,
            "cwd":info["location"]["directory"]}),
        )
    }

    async fn open(self: &Arc<Self>, target: &Value) -> Result<(Arc<Session>, String), String> {
        let uid = string(target, "uid")?;
        let agent = target["agent"].as_str().unwrap_or_default();
        let key = if agent.is_empty() {
            uid.to_owned()
        } else {
            format!("{uid}:{agent}")
        };
        let existing = self
            .sessions
            .lock()
            .map_err(|_| "OpenCode SDK state poisoned")?
            .get(&key)
            .cloned();
        if let Some(session) = existing {
            if session.sid != string(target, "session_id")?
                || session.cwd != Path::new(string(target, "cwd")?)
            {
                return Err("OpenCode SDK target 与已打开的原生身份不一致".into());
            }
            return Ok((session, key));
        }
        let sid = string(target, "session_id")?;
        let cwd = Path::new(string(target, "cwd")?);
        self.check_runtime(sid, cwd).await?;
        let info = self
            .transport
            .api(cwd, "GET", &format!("/api/session/{}", encoded(sid)), None)
            .await?;
        let identity = self.identity(&info["data"])?;
        if identity["uid"] != background::native_uid(target)?
            || identity["session_id"] != target["session_id"]
            || identity["cwd"] != target["cwd"]
        {
            return Err("OpenCode SDK 原生 session/cwd/uid 与 inventory 不一致".into());
        }
        self.install(target, &info["data"]).await
    }

    async fn install(
        self: &Arc<Self>,
        target: &Value,
        info: &Value,
    ) -> Result<(Arc<Session>, String), String> {
        let uid = string(target, "uid")?.to_owned();
        let sid = string(target, "session_id")?.to_owned();
        let cwd = PathBuf::from(string(target, "cwd")?);
        let agent = target["agent"].as_str().unwrap_or_default();
        let key = if agent.is_empty() {
            uid.clone()
        } else {
            format!("{uid}:{agent}")
        };
        let records = self.read_messages(&sid, &cwd, None).await?;
        let initial_items: Vec<Value> = records
            .iter()
            .filter(|record| {
                record["type"] == "assistant"
                    && record["time"]["completed"].is_null()
                    && record["finish"].is_null()
            })
            .flat_map(project::messages)
            .collect();
        let dirty_items = !initial_items.is_empty();
        let mut items = crate::sdk_frames::Rows::default();
        items.replace(initial_items);
        let _ = items.take_edits();
        // Model catalog is credential-free and supplies the native context limit.
        // A failed catalog request must not make an otherwise usable session fail.
        let catalog = self
            .models(&cwd)
            .await
            .ok()
            .and_then(|v| v["models"].as_array().cloned())
            .unwrap_or_default();
        let mut live = Live {
            seq: 0,
            raw: json!({"session_id":sid,"running":false,"model":info["model"],
            "effort":info["model"]["variant"],"background_commands":[],"background_timers":[]}),
            records: records
                .into_iter()
                .filter_map(|v| Some((v["id"].as_str()?.to_owned(), v)))
                .collect(),
            items,
            dirty_items,
            requests: Vec::new(),
            turns: HashMap::new(),
            sending: 0,
            catalog,
            controls: HashMap::new(),
            background_checked: None,
            background_reading: false,
            background_jobs: Vec::new(),
            events: crate::sdk_frames::Frames::new(128),
        };
        live.project_background_commands();
        let session = Arc::new(Session {
            uid,
            sid,
            cwd,
            state: Mutex::new(live),
            operation: Arc::new(tokio::sync::Mutex::new(())),
            wake: tokio::sync::Notify::new(),
        });
        {
            let mut sessions = self
                .sessions
                .lock()
                .map_err(|_| "OpenCode SDK state poisoned")?;
            if let Some(existing) = sessions.get(&key) {
                return Ok((existing.clone(), key));
            }
            // Aliases for agent views use the same selected native SID/state,
            // rather than creating competing workers for that session.
            if let Some(existing) = sessions
                .values()
                .find(|s| s.uid == session.uid && s.sid == session.sid)
                .cloned()
            {
                sessions.insert(key.clone(), existing.clone());
                return Ok((existing, key));
            }
            sessions.insert(key.clone(), session.clone());
        }
        let bridge = self.clone();
        let worker = session.clone();
        // Hydrate native activity and outstanding requests before returning the
        // first subscribable snapshot. Failure remains visible and recoverable.
        if let Err(error) = self.refresh(&session).await
            && let Ok(mut state) = session.state.lock()
        {
            state.error(&error);
        }
        tokio::spawn(async move {
            bridge.observe(worker).await;
        });
        Ok((session, key))
    }

    async fn turn(self: &Arc<Self>, session: Arc<Session>, input: Value) -> Result<Value, String> {
        let request = string(&input, "request_id")?.to_owned();
        let text = input["text"]
            .as_str()
            .ok_or("OpenCode SDK 缺少 text 字符串")?
            .to_owned();
        let delivery = actions::delivery(&input, "queue")?;
        self.check_runtime(&session.sid, &session.cwd).await?;
        // Reserve native operation order before acknowledging. An interrupt
        // following an accepted turn cannot overtake its prompt admission.
        let operation = session.operation.clone().lock_owned().await;
        let native_id;
        {
            let mut state = session
                .state
                .lock()
                .map_err(|_| "OpenCode SDK state poisoned")?;
            if let Some(id) = state.turns.get(&request) {
                return Ok(
                    json!({"accepted":true,"duplicate":true,"request_id":request,"message_id":id}),
                );
            }
            // Validate an override before accepting the request.
            model(&input, Some(&state.raw["model"]))?;
            native_id = random_id("msg_")?;
            state.turns.insert(request.clone(), native_id.clone());
            state.sending += 1;
            state.raw["running"] = json!(true);
            state.raw["error"] = Value::Null;
            state.items.push(json!({"id":native_id,"native_id":native_id,"role":"user","content":text,"text":text,"request_id":request,"delivery_state":"admitting","received_at":crate::sdk_message_time::now()}));
            state.dirty_items = true;
            state.publish();
        }
        session.wake.notify_one();
        let bridge = self.clone();
        let task_session = session.clone();
        let task_id = native_id.clone();
        tokio::spawn(async move {
            let _operation = operation;
            let result = async {
                let current = task_session
                    .state
                    .lock()
                    .map_err(|_| "OpenCode SDK state poisoned")?
                    .raw["model"]
                    .clone();
                if let Some(model) = model(&input, Some(&current))? {
                    bridge
                        .transport
                        .api(
                            &task_session.cwd,
                            "POST",
                            &format!("/api/session/{}/model", encoded(&task_session.sid)),
                            Some(json!({"model":model})),
                        )
                        .await?;
                }
                bridge
                    .transport
                    .api(
                        &task_session.cwd,
                        "POST",
                        &format!("/api/session/{}/prompt", encoded(&task_session.sid)),
                        Some(json!({"id":task_id,"text":text,"delivery":delivery})),
                    )
                    .await
            }
            .await;
            if let Ok(mut state) = task_session.state.lock() {
                state.sending = state.sending.saturating_sub(1);
                match result {
                    Ok(_) => {
                        // This is the native POST response, distinct from the
                        // local asynchronous admission returned by turn(). A
                        // concurrent poll can still contain pre-submit history.
                        if let Some(idx) = state
                            .items
                            .iter()
                            .position(|item| item["native_id"] == task_id)
                            && state.items[idx]["native_admitted"] != true
                        {
                            state.items.edit_metadata(idx)["native_admitted"] = json!(true);
                            state.dirty_items = true;
                        }
                        state.publish();
                    }
                    Err(error) => state.error(&error),
                }
            }
        });
        Ok(json!({"accepted":true,"request_id":request,"message_id":native_id}))
    }

    async fn respond(&self, session: &Session, input: Value) -> Result<Value, String> {
        self.check_runtime(&session.sid, &session.cwd).await?;
        let key = string(&input, "key")?;
        let request = {
            session
                .state
                .lock()
                .map_err(|_| "OpenCode SDK state poisoned")?
                .requests
                .iter()
                .find(|r| r["key"] == key)
                .cloned()
                .ok_or("OpenCode 请求已结束或不属于此会话")?
        };
        let result = &input["result"];
        let (path, body) = if let Some(id) = key.strip_prefix("permission:") {
            let decision = result
                .as_str()
                .or_else(|| result["decision"].as_str())
                .ok_or("审批回答需要 once/always/reject")?;
            if !["once", "always", "reject"].contains(&decision) {
                return Err("原生审批回答需要 once/always/reject".into());
            }
            (
                format!("permission/{}/reply", encoded(id)),
                json!({"decision":decision}),
            )
        } else if let Some(id) = key.strip_prefix("form:") {
            let mut answer = result
                .get("answer")
                .cloned()
                .unwrap_or_else(|| result.clone());
            if !answer.is_object() {
                let fields = request["fields"]
                    .as_array()
                    .ok_or("原生 form 缺少 fields")?;
                if fields.len() != 1 {
                    return Err("多字段 OpenCode 问题需要按原生字段 key 提交对象".into());
                }
                let field = string(&fields[0], "key")?;
                answer = json!({(field):answer});
            }
            (
                format!("form/{}/reply", encoded(id)),
                json!({"answer":answer}),
            )
        } else {
            return Err("未知 OpenCode 原生请求".into());
        };
        let _guard = session.operation.lock().await;
        self.transport
            .api(
                &session.cwd,
                "POST",
                &format!("/api/session/{}/{path}", encoded(&session.sid)),
                Some(body),
            )
            .await?;
        if let Ok(mut state) = session.state.lock() {
            state.requests.retain(|r| r["key"] != key);
            state.publish();
        }
        Ok(json!({"ok":true}))
    }

    async fn models(&self, cwd: &Path) -> Result<Value, String> {
        let response = self
            .transport
            .api(
                cwd,
                "GET",
                &format!(
                    "/api/model?location%5Bdirectory%5D={}",
                    encoded(&cwd.to_string_lossy())
                ),
                None,
            )
            .await?;
        let models:Vec<_>=response["data"].as_array().ok_or("OpenCode model.list 返回格式未知")?.iter().map(|m|json!({
            "id":format!("{}/{}",m["providerID"].as_str().unwrap_or_default(),m["id"].as_str().unwrap_or_default()),
            "model":m["id"],"providerID":m["providerID"],"name":m["name"],"variants":m["variants"],"enabled":m["enabled"],
            "limit":m["limit"],"capabilities":m["capabilities"]})).collect();
        Ok(json!({"models":models,"capabilities":capabilities()}))
    }

    async fn read_messages(
        &self,
        sid: &str,
        cwd: &Path,
        known: Option<HashSet<String>>,
    ) -> Result<Vec<Value>, String> {
        let mut path = format!("/api/session/{}/message?order=desc&limit=100", encoded(sid));
        let mut records = Vec::new();
        loop {
            let response = self.transport.api(cwd, "GET", &path, None).await?;
            records.extend(
                response["data"]
                    .as_array()
                    .ok_or("OpenCode message.list 返回格式未知")?
                    .iter()
                    .cloned(),
            );
            // Recover the current native turn, then stop at the known tail.
            // Ordinary history pagination owns earlier persisted messages.
            let reached = records.iter().any(|record| {
                known.as_ref().map_or_else(
                    || record["type"] == "user",
                    |known| record["id"].as_str().is_some_and(|id| known.contains(id)),
                )
            });
            if reached {
                break;
            }
            if let Some(cursor) = response["cursor"]["next"].as_str() {
                path = format!(
                    "/api/session/{}/message?cursor={}",
                    encoded(sid),
                    encoded(cursor)
                );
            } else {
                break;
            }
        }
        records.reverse();
        Ok(records)
    }

    async fn observe(self: Arc<Self>, session: Arc<Session>) {
        loop {
            if self.transport.shutdown.is_cancelled()
                || session
                    .state
                    .lock()
                    .map(|s| s.raw["stopped"] == true)
                    .unwrap_or(true)
            {
                break;
            }
            let active = session
                .state
                .lock()
                .map(|s| s.raw["running"] == true || s.events.receiver_count() > 0)
                .unwrap_or(false);
            if !active {
                tokio::select! { _ = self.transport.shutdown.cancelled()=>break, _ = session.wake.notified()=>{} }
                continue;
            }
            self.observe_background(&session);
            let result = self.refresh(&session).await;
            if let Err(error) = result
                && let Ok(mut state) = session.state.lock()
                && state.raw["error"] != error
            {
                state.error(&error);
            }
            let active = session
                .state
                .lock()
                .map(|s| s.raw["running"] == true || s.events.receiver_count() > 0)
                .unwrap_or(false);
            tokio::select! {_ = self.transport.shutdown.cancelled()=>break,
            _ = tokio::time::sleep(Duration::from_millis(if active {350}else{2000}))=>{}}
        }
    }

    fn observe_background(self: &Arc<Self>, session: &Arc<Session>) {
        let Ok(mut state) = session.state.lock() else {
            return;
        };
        if state.background_reading
            || state
                .background_checked
                .is_some_and(|checked| checked.elapsed() < Duration::from_secs(2))
        {
            return;
        }
        state.background_reading = true;
        drop(state);
        let bridge = self.clone();
        let session = session.clone();
        tokio::spawn(async move {
            let (jobs, timers) = bridge.background_status(&session.sid, &session.cwd).await;
            let Ok(mut state) = session.state.lock() else {
                return;
            };
            state.background_reading = false;
            state.background_checked = Some(Instant::now());
            if state.raw["stopped"] == true {
                return;
            }
            let mut changed = false;
            if let Some(jobs) = jobs
                && jobs != state.background_jobs
            {
                let before = state.raw["background_commands"].clone();
                state.background_jobs = jobs;
                state.project_background_commands();
                changed = state.raw["background_commands"] != before;
            }
            if let Some(timers) = timers {
                let timers = json!(timers);
                changed |= state.raw["background_timers"] != timers;
                state.raw["background_timers"] = timers;
            }
            if changed {
                state.publish();
            }
        });
    }

    async fn refresh(&self, session: &Session) -> Result<(), String> {
        let sid = encoded(&session.sid);
        let known = session
            .state
            .lock()
            .map_err(|_| "OpenCode SDK state poisoned")?
            .records
            .keys()
            .cloned()
            .collect();
        let messages = self
            .read_messages(&session.sid, &session.cwd, Some(known))
            .await?;
        let permissions = self
            .transport
            .api(
                &session.cwd,
                "GET",
                &format!("/api/session/{sid}/permission"),
                None,
            )
            .await?;
        let forms = self
            .transport
            .api(
                &session.cwd,
                "GET",
                &format!("/api/session/{sid}/form"),
                None,
            )
            .await?;
        let active = self
            .transport
            .api(&session.cwd, "GET", "/api/session/active", None)
            .await?;
        let inbox = self
            .transport
            .api(
                &session.cwd,
                "GET",
                &format!("/api/session/{sid}/inbox"),
                None,
            )
            .await?;
        let info = self
            .transport
            .api(&session.cwd, "GET", &format!("/api/session/{sid}"), None)
            .await?;
        let mut state = session
            .state
            .lock()
            .map_err(|_| "OpenCode SDK state poisoned")?;
        let before = state.raw.clone();
        let mut records_changed = false;
        for record in messages {
            let Some(id) = record["id"].as_str() else {
                continue;
            };
            if state.records.get(id) == Some(&record) {
                continue;
            };
            records_changed = true;
            let projected = project::messages(&record);
            for mut item in projected {
                if let Some(idx) = state.items.iter().position(|m| m["id"] == item["id"]) {
                    let streamed =
                        if matches!(item["role"].as_str(), Some("assistant" | "thinking"))
                            && state.items[idx]["role"] == item["role"]
                        {
                            match (
                                state.items[idx]["text"].as_str(),
                                state.items[idx]["content"].as_str(),
                                item["text"].as_str(),
                            ) {
                                (Some(old_text), Some(old_content), Some(new_text))
                                    if old_content == old_text =>
                                {
                                    new_text.strip_prefix(old_text).map(str::to_owned)
                                }
                                _ => None,
                            }
                        } else {
                            None
                        };
                    if let Some(tail) = streamed {
                        if !tail.is_empty() {
                            state.items.append_mirrored(idx, &tail);
                            state.dirty_items = true;
                        }
                        if state.items[idx]["received_at"].is_null() {
                            state.items.edit_metadata(idx)["received_at"] =
                                Value::String(crate::sdk_message_time::now());
                            state.dirty_items = true;
                        }
                        for key in ["timestamp", "ts"] {
                            if !item[key].is_null() && state.items[idx][key] != item[key] {
                                state.items.edit_metadata(idx)[key] = item[key].take();
                                state.dirty_items = true;
                            }
                        }
                        for key in ["phase", "sdk_streaming", "interrupted"] {
                            if state.items[idx][key] != item[key] {
                                state.items.edit_metadata(idx)[key] = item[key].take();
                                state.dirty_items = true;
                            }
                        }
                    } else {
                        crate::sdk_message_time::MessageTime::new(
                            &Value::Null,
                            Some(crate::sdk_message_time::now()),
                        )
                        .stamp(&mut item);
                        let existing = &state.items[idx];
                        let native_admitted = existing["native_admitted"] == true;
                        crate::sdk_message_time::preserve(&mut item, existing);
                        if native_admitted {
                            item["native_admitted"] = json!(true);
                        }
                        if state.items[idx] != item {
                            *state.items.get_mut(idx).expect("existing item") = item;
                            state.dirty_items = true;
                        }
                    }
                } else {
                    crate::sdk_message_time::MessageTime::new(
                        &Value::Null,
                        Some(crate::sdk_message_time::now()),
                    )
                    .stamp(&mut item);
                    state.items.push(item);
                    state.dirty_items = true;
                }
            }
            if record["type"] == "assistant" && !record["model"].is_null() {
                state.raw["model"] = record["model"].clone();
                state.raw["effort"] = record["model"]["variant"].clone();
            }
            state.records.insert(id.to_owned(), record);
        }
        let next_requests = project::requests(&permissions, &forms);
        let requests_changed = state.requests != next_requests;
        state.requests = next_requests;
        state.raw["queue"] = project::queue(&inbox);
        if records_changed {
            state.project_background_commands();
        }
        for entry in inbox["data"].as_array().into_iter().flatten() {
            if let Some(idx) = state
                .items
                .iter()
                .position(|item| item["native_id"] == entry["id"])
                && (state.items[idx]["delivery_state"] != "queued"
                    || state.items[idx]["delivery"] != entry["delivery"])
            {
                let slot = state.items.edit_metadata(idx);
                slot["delivery_state"] = json!("queued");
                slot["delivery"] = entry["delivery"].clone();
                state.dirty_items = true;
            }
        }
        if info["data"]["model"].is_object() {
            state.raw["model"] = info["data"]["model"].clone();
            state.raw["effort"] = info["data"]["model"]["variant"].clone();
        }
        state.raw["agent"] = info["data"]["agent"].clone();
        state.raw["permissions"] = info["data"]["permissions"].clone();
        state.raw["revert"] = info["data"]["revert"].clone();
        state.raw["usage"] = project::usage(&info["data"], &state.records, &state.catalog);
        state.raw["running"] = json!(
            state.sending > 0
                || active["data"].get(&session.sid).is_some()
                || inbox["data"].as_array().is_some_and(|v| !v.is_empty())
                || !state.requests.is_empty()
        );
        state.raw["progress"] = if active["data"].get(&session.sid).is_some() {
            json!({})
        } else {
            Value::Null
        };
        let running = state.raw["running"] == true;
        let (retry, compact) = {
            let latest = state.records.values().max_by(|a, b| {
                a["time"]["created"]
                    .as_f64()
                    .unwrap_or_default()
                    .total_cmp(&b["time"]["created"].as_f64().unwrap_or_default())
                    .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
            });
            let retry = latest
                .filter(|record| {
                    record["type"] == "assistant"
                        && record["time"]["completed"].is_null()
                        && running
                })
                .map(|record| record["retry"].clone())
                .unwrap_or(Value::Null);
            let compact = latest
                .filter(|record| record["type"] == "compaction")
                .map(|record| {
                    json!({"state":match record["status"].as_str() {
                    Some("running") => "compacting",
                    Some("completed") => "success",
                    _ => "failed",
                },"error":record["error"],"id":record["id"]})
                })
                .unwrap_or(Value::Null);
            (retry, compact)
        };
        state.raw["retry"] = retry;
        state.raw["compact"] = compact;
        state.raw["last_turn"] = match info["data"]["outcome"].as_str() {
            Some(outcome) => json!({"status":match outcome {
                "succeeded" => "completed",
                "interrupted" => "interrupted",
                "failed" => "failed",
                _ => "unknown",
            },"at":info["data"]["time"]["idle"]}),
            None => Value::Null,
        };
        if state.dirty_items || requests_changed || state.raw != before {
            state.publish();
        }
        Ok(())
    }

    /// A default TUI joins the shared service. Private runtimes cannot be
    /// interrupted/controlled through it. Never kill or take over those writers.
    async fn check_runtime(&self, sid: &str, cwd: &Path) -> Result<(), String> {
        let proc_root = self.proc_root.clone();
        let sid = sid.to_owned();
        let cwd = cwd.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let snapshot = crate::sdk_common::writers::snapshot(&proc_root, &[])?;
            for process in &snapshot.processes {
                if !process.is_cli("opencode") { continue; }
                let independent = process.args.iter().any(|arg|
                    arg == "--standalone" || arg == "--server" || arg.starts_with("--server="));
                if !independent { continue; }
                let same_sid = !sid.is_empty()
                    && process.option(&["--session", "-s"]) == Some(sid.as_str());
                if same_sid || process.same_cwd(&cwd) {
                    return Err("此 OpenCode 会话可能由独立 --standalone/--server runtime 写入；SDK 仅共享默认原生服务，不接管或终止独立 TUI".into());
                }
            }
            Ok(())
        }).await.map_err(|e| format!("无法核实 OpenCode 原生 writer: {e}"))?
    }
}

fn capabilities() -> Value {
    json!({"send":true,"steer":true,"interrupt":true,"respond":true,"models":true,"create":true,
    "discard":false,"queue_cancel":true,"queue_update":true,"fork":true,
    "revert":true,"unrevert":true,"revert_commit":true,"compact":true,"shell":true,
    "command":true,"settings":true,"agents":true,"commands":true,"usage":true,"rename":true,
    "effort":true,"effort_kind":"native model variant","stream":"native API projection polling",
        "terminal_coexistence":"default shared native service only","autostart":false})
}

fn string<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    value[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("OpenCode SDK 缺少 {key}"))
}

fn model(input: &Value, current: Option<&Value>) -> Result<Option<Value>, String> {
    if input.get("model").is_none_or(Value::is_null)
        && input.get("effort").is_none_or(Value::is_null)
    {
        return Ok(None);
    }
    let mut model = match &input["model"] {
        Value::Object(_) => input["model"].clone(),
        Value::String(s) => {
            let (provider, id) = s
                .split_once('/')
                .ok_or("OpenCode model 需要 provider/model 或 {providerID,id}")?;
            json!({"providerID":provider,"id":id})
        }
        Value::Null => current
            .cloned()
            .filter(|v| v.is_object())
            .ok_or("设置 OpenCode variant 需要原生 model")?,
        _ => return Err("OpenCode model 格式错误".into()),
    };
    string(&model, "providerID")?;
    string(&model, "id")?;
    if let Some(effort) = input.get("effort").filter(|v| !v.is_null()) {
        model["variant"] = json!(
            effort
                .as_str()
                .ok_or("OpenCode effort 必须是原生 variant 名称")?
        );
    }
    Ok(Some(model))
}

fn random_id(prefix: &str) -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    Ok(format!(
        "{prefix}{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ))
}
