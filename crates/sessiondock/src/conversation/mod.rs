//! One conversation send path: drafts are server-owned, successful SEND belongs to the CLI.
pub mod cli_state;
mod input;
pub(crate) mod paths;
pub(crate) use input::agy_editor;
mod report_name;
pub mod rewind;
pub use input::{InputStatus, transient_input_error};
pub mod store;
pub mod uploads;
use crate::{
    delivery::{
        driver::{DeliveryTarget, HostTerminalDriver, LeaseHandle, ScreenCapture, TerminalDriver},
        target::{Failure, ManagedResolver, TargetResolver},
    },
    files::WriteService,
    lifecycle::{
        model::{BindingState, Record},
        service::LifecycleService,
    },
    state::Reader,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use store::Store;
use tokio::sync::Mutex as AsyncMutex;

#[derive(Clone)]
pub struct Identity {
    pub key: String,
    pub uid: String,
    pub source: String,
    pub cwd: PathBuf,
    pub record: Option<Record>,
    // Request-local only: each host operation still verifies the pinned instance.
    resolved: Option<Result<DeliveryTarget, Failure>>,
}
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct SendInput {
    pub _build: String,
    pub uid: String,
    pub name: String,
    pub text: String,
    pub request_id: String,
    pub draft_revision: Option<u64>,
    pub attachments: Vec<Value>,
    pub quotes: Vec<Value>,
    pub lease: Option<Value>,
}
pub struct Conversations {
    pub store: Arc<Store>,
    pub reader: Reader,
    pub lifecycle: Arc<LifecycleService>,
    pub resolver: Arc<ManagedResolver>,
    pub driver: Arc<HostTerminalDriver>,
    pub writer: Arc<WriteService>,
    reports: Option<Arc<crate::bug_report::BugReportService>>,
    codex_sdk: Option<Arc<crate::codex_sdk::CodexSdk>>,
    native_sdks: Option<Arc<crate::native_sdk::NativeSdks>>,
    locks: Mutex<HashMap<String, std::sync::Weak<AsyncMutex<()>>>>,
    /// Per-session CLI state (docs/cli-state.md).
    pub cli: cli_state::Registry,
}
impl Conversations {
    #[allow(clippy::too_many_arguments)] // Inject the independently owned services once at startup.
    pub fn new(
        store: Arc<Store>,
        reader: Reader,
        lifecycle: Arc<LifecycleService>,
        resolver: Arc<ManagedResolver>,
        driver: Arc<HostTerminalDriver>,
        writer: Arc<WriteService>,
        reports: Option<Arc<crate::bug_report::BugReportService>>,
    ) -> Self {
        Self {
            store,
            reader,
            lifecycle,
            resolver,
            driver,
            writer,
            reports,
            codex_sdk: None,
            native_sdks: None,
            locks: Mutex::new(HashMap::new()),
            cli: cli_state::Registry::default(),
        }
    }
    pub fn with_codex_sdk(mut self, sdk: Option<Arc<crate::codex_sdk::CodexSdk>>) -> Self {
        self.codex_sdk = sdk;
        self
    }
    pub fn with_native_sdks(mut self, sdks: Arc<crate::native_sdk::NativeSdks>) -> Self {
        self.native_sdks = Some(sdks);
        self
    }
    /// Remembers the identity key under the requested UID and, for a launch
    /// that declared its native UID, under that UID too: packets for the
    /// native session read the state before anything resolves it there.
    fn remember_cli_identity(&self, uid: &str, identity: &Identity) {
        self.cli.remember(uid, &identity.key);
        if let Some(native) = identity.record.as_ref().and_then(|r| r.declared_uid())
            && native != uid
        {
            self.cli.remember(native, &identity.key);
        }
    }
    /// Restore a known queue key without observing any terminal. An unknown
    /// identity needs live resolution only when this batch could settle a send;
    /// an unrelated session's queue must not delay opening history.
    pub async fn ensure_cli_key(&self, uid: &str, echoes: &[cli_state::Echo]) -> Option<String> {
        if let Some(key) = self.cli.key_of(uid) {
            return Some(key);
        }
        let key = self.store.canonical(uid);
        if key != uid || !self.store.queued(&key).is_empty() {
            self.cli.remember(uid, &key);
            return Some(key);
        }
        if !self.store.has_possible_echo(uid, echoes) {
            return None;
        }
        let identity = self.identity(uid).await.ok()?;
        self.remember_cli_identity(uid, &identity);
        Some(identity.key)
    }
    /// The CLI state of a session this service has already identified
    /// (through SEND, CHECK or a watcher); `None` before that.
    pub fn cli_state(&self, uid: &str) -> Option<cli_state::CliState> {
        let key = self.cli.key_of(uid)?;
        Some(self.cli.current(&key, self.store.queued(&key)))
    }
    /// Read-only report evidence, including receipts older than the audit
    /// window. Do not observe/reconcile here: capture must preserve the fault.
    pub fn cli_diagnostics(&self, uid: &str) -> Value {
        let key = self
            .cli
            .key_of(uid)
            .unwrap_or_else(|| self.store.canonical(uid));
        let state = self.cli.current(&key, self.store.queued(&key));
        json!({
            "observed_at": state.observed_at,
            "instance": state.instance,
            "input": state.input.map(|input| json!({"state": input.state, "code": input.code})),
            "queued": state.queued.iter().map(|row| json!({
                "request_id": row.request_id, "state": row.state,
                "sent_at": row.sent_at, "cli_queued_at": row.cli_queued_at
            })).collect::<Vec<_>>()
        })
    }
    /// Reads the CLI screen unless a reading younger than `max_age` exists,
    /// classifies input readiness and editor text, and returns the state
    /// with the session's queued sends. Sends of an instance that has been
    /// unreadable for `LOST_AFTER` are marked lost.
    pub async fn observe(
        &self,
        uid: &str,
        max_age: Duration,
    ) -> Result<cli_state::CliState, Failure> {
        if let Some(key) = self.cli.key_of(uid)
            && let Some(state) = self.cli.fresh(&key, max_age, self.store.queued(&key))
        {
            return Ok(state);
        }
        let identity = self.identity(uid).await?;
        self.remember_cli_identity(uid, &identity);
        if let Some(state) =
            self.cli
                .fresh(&identity.key, max_age, self.store.queued(&identity.key))
        {
            return Ok(state);
        }
        let (_, state, _) = self.observe_screen(&identity, false).await?;
        Ok(state)
    }
    async fn observe_screen(
        &self,
        identity: &Identity,
        include_prompt: bool,
    ) -> Result<(cli_state::Observation, cli_state::CliState, Value), Failure> {
        let lock = self.lock(&identity.key);
        let (_guard, waited) = match lock.try_lock() {
            Ok(guard) => (guard, false),
            Err(_) => (lock.lock().await, true),
        };
        let mut transcript = None;
        let mut prompt = Value::Null;
        let observation: cli_state::Observation = match self.lease(identity, waited).await {
            Ok(lease) => {
                let capture = self.driver.capture(&lease).await.map_err(driver_error);
                if let Ok(frame) = &capture {
                    self.observe_interrupted_queue(identity, frame).await?;
                }
                capture.and_then(|capture| {
                    self.observe_screen_queue(&identity.key, &identity.source, &capture)?;
                    if include_prompt && capture.lag.is_none_or(|lag| lag == 0) {
                        prompt =
                            crate::bridge::menus::screen_prompt(&identity.source, &capture.text)
                                .unwrap_or(Value::Null);
                    }
                    transcript = cli_state::transcript(&identity.source, &capture);
                    Ok((
                        input::observe(&identity.source, &capture),
                        cli_state::editor_text(&identity.source, &capture),
                        cli_state::screen_busy(&identity.source, &capture),
                        cli_state::screen_phase(&identity.source, &capture),
                    ))
                })
            }
            Err(error) => Err(error),
        };
        let queued = self.store.queued(&identity.key);
        let (mut state, lost) =
            self.cli
                .record(&identity.key, &identity.source, &observation, queued);
        self.cli.set_transcript(&identity.key, transcript);
        if lost && state.queued.iter().any(|row| row.state != "lost") {
            self.store.mark_queued(&identity.key, "lost")?;
            state.queued = self.store.queued(&identity.key);
        }
        Ok((observation, state, prompt))
    }
    /// Retires queued sends whose native user/command record appeared: same
    /// digest and a record time no earlier than the send (records without a
    /// time count). A matching CLI enqueue record only marks the send as held
    /// in the CLI's own queue. Returns whether the queue changed.
    pub fn retire_echoes(&self, uid: &str, echoes: &[cli_state::Echo]) -> bool {
        let Some(key) = self.cli.key_of(uid) else {
            return false;
        };
        let queued = self.store.queued(&key);
        if queued.is_empty() {
            return false;
        }
        let consumed = self.store.merged_echoes(&key);
        let echo_ids: Vec<_> = echoes
            .iter()
            .map(|echo| format!("{}:{:?}", echo.hash, echo.ts))
            .collect();
        let mut used: Vec<_> = echo_ids.iter().map(|id| consumed.contains(id)).collect();
        let mut merged = Vec::new();
        let mut retired = Vec::new();
        let mut retired_text = None;
        let mut enqueued = Vec::new();
        for (start, row) in queued.iter().enumerate() {
            if row.state == "rejected" || retired.contains(&row.request_id) {
                continue;
            }
            let hit = echoes.iter().enumerate().find_map(|(index, echo)| {
                if used[index] || echo.enqueue || echo.ts.is_some_and(|at| at < row.sent_at - 5.0) {
                    return None;
                }
                if echo.matches(uid, row) {
                    return Some((index, start + 1));
                }
                // Codex flushes pending steers as one newline-joined user
                // message after Esc. Match the complete ordered batch, never
                // a substring, and check every send's time boundary.
                if !uid.starts_with("codex:") {
                    return None;
                }
                let at = echo.ts?;
                let mut rest = echo.text.trim();
                for (offset, candidate) in queued[start..].iter().enumerate() {
                    if retired.contains(&candidate.request_id) || at < candidate.sent_at - 5.0 {
                        break;
                    }
                    rest = rest.strip_prefix(candidate.text.trim())?;
                    if rest.is_empty() {
                        return (offset > 0).then_some((index, start + offset + 1));
                    }
                    rest = rest.strip_prefix('\n')?;
                }
                None
            });
            if let Some((index, end)) = hit {
                used[index] = true;
                retired_text = Some(echoes[index].text.as_str());
                // Full-view Claude recovery rereads old exact echoes too.
                // Persist their consumption so they cannot settle a later
                // identical SEND inside the allowed clock-skew window.
                if end > start + 1 || (uid.starts_with("claude:") && echoes[index].ts.is_some()) {
                    merged.push(echo_ids[index].clone());
                }
                retired.extend(queued[start..end].iter().map(|row| row.request_id.clone()));
                continue;
            }
            // An already marked send still consumes its enqueue record, so a
            // replayed record cannot mark a later send with the same text.
            if let Some((index, echo)) = echoes.iter().enumerate().find(|(index, echo)| {
                !used[*index]
                    && echo.enqueue
                    && echo.matches(uid, row)
                    && echo.ts.is_none_or(|at| at >= row.sent_at - 5.0)
            }) {
                used[index] = true;
                if row.cli_queued_at.is_none() {
                    enqueued.push((
                        row.request_id.clone(),
                        echo.ts.unwrap_or_else(cli_state::unix_now),
                    ));
                }
            }
        }
        let marked =
            !enqueued.is_empty() && self.store.mark_cli_queued(&key, &enqueued).unwrap_or(false);
        let removed = !retired.is_empty()
            && self
                .store
                .retire_echoes(&key, &retired, &merged)
                .unwrap_or(false);
        if removed && let Some(text) = retired_text {
            self.cli.retired(&key, text);
        }
        marked || removed
    }
    /// The visible transcript above the CLI editor from the latest reading
    /// (Claude only), for [`rewind`] to tell which native records it shows.
    pub fn cli_transcript(&self, uid: &str) -> Option<String> {
        self.cli.transcript(&self.cli.key_of(uid)?)
    }
    /// The editor holds an input the CLI already answered, so it was not
    /// returned by an Esc: stop naming it `cli_input_returned`.
    pub fn cli_input_answered(&self, uid: &str, text: &str) {
        if let Some(key) = self.cli.key_of(uid) {
            self.cli.answered(&key, text);
        }
    }
    /// Drops one queued send the user dismissed (typically a lost one).
    pub async fn dismiss_queued(&self, uid: &str, request_id: &str) -> Result<bool, Failure> {
        let key = match self.cli.key_of(uid) {
            Some(key) => key,
            None => self.identity(uid).await?.key,
        };
        self.store.retire_queued(&key, &[request_id.to_owned()])
    }
    pub fn housekeeping(self: &Arc<Self>, shutdown: tokio_util::sync::CancellationToken) {
        let service = self.clone();
        tokio::spawn(async move {
            loop {
                let work = service.clone();
                let result = tokio::task::spawn_blocking(move || work.collect_uploads()).await;
                if let Ok(Err(error)) = result {
                    crate::log::warn(
                        "conversation.staging_cleanup_failed",
                        serde_json::json!({"code": error.code}),
                    );
                }
                tokio::select! { _=shutdown.cancelled()=>break,_=tokio::time::sleep(Duration::from_secs(3600))=>{} }
            }
        });
    }
    fn collect_uploads(&self) -> Result<(), Failure> {
        let now = std::time::SystemTime::now();
        let cutoff = now
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            .saturating_sub(24 * 3600);
        for upload in self.store.retire_unreferenced_uploads(cutoff)? {
            let _ = std::fs::remove_file(self.upload_path(&upload.key, &upload.id));
        }
        let retained: std::collections::HashSet<_> = self
            .store
            .uploads()
            .iter()
            .map(|u| self.upload_path(&u.key, &u.id))
            .collect();
        let directory = self.store.directory().join("conversation-uploads");
        if let Ok(entries) = std::fs::read_dir(directory) {
            for entry in entries.flatten() {
                let path = entry.path();
                if retained.contains(&path) {
                    continue;
                }
                if entry
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| now.duration_since(t).ok())
                    .is_some_and(|age| age >= Duration::from_secs(24 * 3600))
                {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
        Ok(())
    }
    pub async fn identity(&self, uid: &str) -> Result<Identity, Failure> {
        self.resolve_identity(uid, true).await
    }
    pub async fn storage_identity(&self, uid: &str) -> Result<Identity, Failure> {
        self.resolve_identity(uid, false).await
    }
    async fn resolve_identity(&self, uid: &str, needs_terminal: bool) -> Result<Identity, Failure> {
        let mut identity = self.physical_identity(uid, needs_terminal).await?;
        if let Some(origin) = self
            .native_sdks
            .as_ref()
            .and_then(|sdks| sdks.draft_origin(&identity.uid))
        {
            // Draft revisions, attachment paths and accepted SEND receipts belong
            // to the original editor. Instance/lease verification uses identity.uid.
            let key = self.store.canonical(&origin);
            if self.store.draft(&identity.key).revision == 0 {
                identity.key = key;
            }
        }
        Ok(identity)
    }
    async fn physical_identity(
        &self,
        uid: &str,
        needs_terminal: bool,
    ) -> Result<Identity, Failure> {
        if let Some(row) = self.native_sdks.as_ref().and_then(|sdks| sdks.receipt(uid)) {
            return Ok(Identity {
                key: self.store.canonical(uid),
                uid: uid.to_owned(),
                source: row["source"].as_str().unwrap_or_default().to_owned(),
                cwd: PathBuf::from(row["cwd"].as_str().unwrap_or_default()),
                record: None,
                resolved: None,
            });
        }
        if let Some(row) = self
            .codex_sdk
            .as_ref()
            .and_then(|sdk| sdk.pending_session(uid))
        {
            return Ok(Identity {
                key: self.store.canonical(uid),
                uid: uid.to_owned(),
                source: "codex".into(),
                cwd: PathBuf::from(row["cwd"].as_str().unwrap_or_default()),
                record: None,
                resolved: None,
            });
        }
        if uid.starts_with("report:") && uid.len() > 7 {
            return Ok(Identity {
                key: self.store.canonical(uid),
                uid: uid.into(),
                source: "codex".into(),
                cwd: PathBuf::new(),
                record: None,
                resolved: None,
            });
        }
        let lifecycle_error = |_| Failure::new(503, "lifecycle_unavailable", "会话身份读取失败");
        if let Some(name) = uid.strip_prefix("tmux:") {
            let record = self
                .lifecycle
                .list(0, usize::MAX)
                .await
                .map_err(lifecycle_error)?
                .into_iter()
                .find(|r| r.host_name() == name)
                .ok_or_else(|| Failure::new(404, "session_error", "会话不存在"))?;
            let launch_key = format!("launch:{}", record.record_id());
            if let Some(native_uid) = record.declared_uid() {
                let native_key = self.store.canonical(native_uid);
                if self.store.canonical(&launch_key) == launch_key {
                    self.store.link(&launch_key, &native_key)?;
                }
            }
            return Ok(Identity {
                key: self
                    .store
                    .canonical(&format!("launch:{}", record.record_id())),
                uid: uid.into(),
                source: crate::bug_report::source_name(record.spec().source()).into(),
                cwd: record.spec().cwd().into(),
                record: Some(record),
                resolved: None,
            });
        }
        let requested = uid.to_owned();
        let (native, cwd, independent_codex) = if let Some(entry) = self
            .native_sdks
            .as_ref()
            .and_then(|sdks| sdks.kiro_identity(uid))
        {
            (
                crate::sessions::NativeScope {
                    source: "kiro".into(),
                    uid: entry.uid,
                    session_id: entry.sid,
                    agent_id: None,
                },
                PathBuf::from(entry.cwd),
                false,
            )
        } else {
            self.reader
                .run(move |s| {
                    if !needs_terminal
                        && let Some((native, row)) = s.large_codex_main(&requested)?
                    {
                        let independent = (row["forked_from_id"].is_null()
                            || row["forked_from_id"] == "")
                            && row["history_base"].is_null();
                        return Ok((
                            native,
                            PathBuf::from(row["cwd"].as_str().unwrap_or("")),
                            independent,
                        ));
                    }
                    let view = s.snapshot(&requested, "")?;
                    let native = view.native_scope()?;
                    let meta = view.metadata();
                    let independent_codex = native.source == "codex"
                        && (meta["forked_from_id"].is_null() || meta["forked_from_id"] == "")
                        && meta["history_base"].is_null();
                    Ok((
                        native,
                        PathBuf::from(meta["cwd"].as_str().unwrap_or("")),
                        independent_codex,
                    ))
                })
                .await
                .map_err(|e| Failure::new(e.status.as_u16(), e.code, e.message))?
        };
        // A non-fork Codex rollout with no confirmed launch binding can only
        // use its own draft (including a previously persisted alias). A TUI
        // currently displaying it may still be bound to an unrelated thread.
        if !needs_terminal
            && independent_codex
            && !self
                .lifecycle
                .has_confirmed_binding(native.uid.clone())
                .await
                .map_err(lifecycle_error)?
        {
            return Ok(Identity {
                key: self.store.canonical(&native.uid),
                uid: native.uid,
                source: native.source,
                cwd,
                record: None,
                resolved: None,
            });
        }
        let records = self
            .lifecycle
            .list(0, usize::MAX)
            .await
            .map_err(lifecycle_error)?;
        let resolution = self.resolver.resolve(&native.uid).await;
        let resolved = resolution.as_ref().ok();
        let bound_uid = resolved
            .as_ref()
            .map(|t| t.uid.as_str())
            .unwrap_or(&native.uid);
        let record = records
            .iter()
            .find(|r| {
                resolved
                    .as_ref()
                    .is_some_and(|target| r.instance_id() == target.instance_id)
            })
            .or_else(|| {
                records.iter().find(|r| {
                    r.binding().is_some_and(|b| {
                        b.state() == BindingState::Confirmed && b.spec().uid() == bound_uid
                    })
                })
            })
            .cloned();
        // Sharing a TUI after /new is not sharing a draft. Only the existing
        // fork relationship may carry the ancestor's conversation identity.
        let shares_draft = if bound_uid == native.uid {
            true
        } else {
            let document = self
                .reader
                .run(|s| s.list_recent())
                .await
                .map_err(|e| Failure::new(e.status.as_u16(), e.code, e.message))?;
            let rows = crate::runtime::procscan::SessionRow::from_list(&document);
            let by_sid = rows
                .iter()
                .filter(|r| r.source == "codex")
                .map(|r| (r.sid.as_str(), r))
                .collect();
            rows.iter()
                .find(|r| r.uid == native.uid)
                .is_some_and(|row| {
                    let ancestors = crate::runtime::procscan::codex_ancestor_sids(row, &by_sid);
                    rows.iter()
                        .any(|r| r.uid == bound_uid && ancestors.contains(&r.sid))
                })
        };
        let native_key = self
            .store
            .canonical(if shares_draft { bound_uid } else { &native.uid });
        let key = if !shares_draft {
            native_key
        } else if let Some(record) = &record {
            let launch_key = format!("launch:{}", record.record_id());
            let launch_canonical = self.store.canonical(&launch_key);
            if !record.spec().launch().initializes_claude()
                && native_key == bound_uid
                && launch_canonical != bound_uid
            {
                self.store.link(bound_uid, &launch_canonical)?;
                launch_canonical
            } else {
                if launch_canonical == launch_key && launch_key != native_key {
                    self.store.link(&launch_key, &native_key)?;
                }
                native_key
            }
        } else {
            native_key
        };
        Ok(Identity {
            key,
            uid: native.uid,
            source: native.source,
            cwd,
            record,
            resolved: Some(resolution),
        })
    }
    fn lock(&self, key: &str) -> Arc<AsyncMutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(lock) = locks.get(key).and_then(std::sync::Weak::upgrade) {
            return lock;
        }
        if locks.len() >= 64 {
            locks.retain(|_, v| v.strong_count() > 0);
        }
        let lock = Arc::new(AsyncMutex::new(()));
        locks.insert(key.into(), Arc::downgrade(&lock));
        lock
    }
    pub fn upload_lock(&self, key: &str, id: &str) -> Arc<AsyncMutex<()>> {
        self.lock(&format!("upload:{key}\0{id}"))
    }
    async fn lease(&self, identity: &Identity, waited: bool) -> Result<LeaseHandle, Failure> {
        if identity.uid.starts_with("tmux:") {
            let record = identity
                .record
                .as_ref()
                .ok_or_else(|| Failure::new(409, "session_error", "会话尚未启动"))?;
            let target = self
                .lifecycle
                .target(record.record_id().into())
                .await
                .map_err(|_| Failure::new(409, "terminal_unlinked", "会话未运行，输入已保留"))?;
            Ok(self.driver.conversation_launch(target))
        } else {
            // Reuse the fresh resolution that established this request's identity.
            // A request queued behind another send must resolve again after waiting.
            let target = if !waited && let Some(resolved) = &identity.resolved {
                resolved.clone()?
            } else {
                self.resolver.resolve(&identity.uid).await?
            };
            Ok(self.driver.conversation_native(&target))
        }
    }
    async fn ensure_sendable(
        &self,
        identity: &Identity,
        lease: &LeaseHandle,
    ) -> Result<(), Failure> {
        input::wait_for_composer(&identity.source, || async {
            self.driver.capture(lease).await.map_err(driver_error)
        })
        .await
    }

    pub async fn restart(&self, uid: &str, request_id: &str) -> Result<Value, Failure> {
        if request_id.is_empty() {
            return Err(Failure::new(400, "request_id", "缺少启动请求 ID"));
        }
        let identity = self.identity(uid).await?;
        let record = identity
            .record
            .as_ref()
            .filter(|_| uid.starts_with("tmux:"))
            .ok_or_else(|| Failure::new(409, "session_error", "请通过已绑定的原生会话恢复 CLI"))?;
        if !matches!(
            record.state(),
            crate::lifecycle::model::State::Exited | crate::lifecycle::model::State::Failed
        ) {
            return Err(Failure::new(409, "cli_running", "CLI 尚未退出，输入保留"));
        }
        if record
            .binding()
            .is_some_and(|b| b.state() == BindingState::Confirmed)
        {
            return Err(Failure::new(
                409,
                "native_bound",
                "请打开已绑定的原生会话继续",
            ));
        }
        let lock = self.lock(&identity.key);
        let _guard = lock.lock().await;
        let launched = self
            .lifecycle
            .create(
                format!("conversation-restart-{}", {
                    use sha2::{Digest, Sha256};
                    format!(
                        "{:x}",
                        Sha256::digest(format!("{}\0{request_id}", identity.key).as_bytes())
                    )
                }),
                record.spec().clone(),
            )
            .await
            .map_err(|e| Failure::new(503, "conversation_start", format!("CLI 启动失败：{e}")))?;
        self.store
            .link(&format!("launch:{}", launched.record_id()), &identity.key)?;
        let old = self.store.draft(&identity.key);
        let mut value = old.value.clone();
        if !value.is_object() {
            value = json!({"text":"","attachments":[],"quotes":[]});
        }
        value["session"]["source"] = json!(identity.source);
        value["session"]["cwd"] = json!(launched.spec().cwd());
        value["session"]["uid"] = json!(format!("tmux:{}", launched.host_name()));
        value["session"]["name"] = json!(launched.host_name());
        value["session"]["record_id"] = json!(launched.record_id());
        value["session"]["launch_id"] = json!(launched.launch_id());
        value["session"]["instance_id"] = json!(launched.instance_id());
        value["session"]["sid"] = json!(launched.declared_sid());
        self.store
            .save(&identity.key, old.revision, value.clone())?;
        let mut response = value["session"].clone();
        response["running"] = json!(launched.state() == crate::lifecycle::model::State::Running);
        response["state"] = json!("running");
        response["ok"] = json!(true);
        if let Some(reports) = &self.reports {
            let report_id = reports
                .conversation_restarted(record.record_id(), &response)
                .map_err(|e| {
                    Failure::new(
                        503,
                        "report_status",
                        format!("CLI 已启动，报告关联更新失败：{e}"),
                    )
                })?;
            if let Some(report_id) = report_id {
                self.store
                    .refresh_report_worker(&identity.key, &report_id, &response)?;
            }
        }
        Ok(response)
    }
    /// Confirms the CLI accepts a SEND and reports the current draft revision,
    /// so a polling page can notice edits saved from another device.
    pub async fn check(
        &self,
        uid: &str,
    ) -> Result<(u64, InputStatus, cli_state::CliState, Value), Failure> {
        let identity = self.identity(uid).await?;
        self.remember_cli_identity(uid, &identity);
        let (observation, state, prompt) = self.observe_screen(&identity, true).await?;
        // The recorded state may name a returned prompt more precisely.
        let status = state.input.unwrap_or(observation?.0);
        Ok((
            self.store.draft(&identity.key).revision,
            status,
            state,
            prompt,
        ))
    }
    /// Drops staged bytes the editor removed before SEND published them.
    pub async fn discard_upload(&self, uid: &str, id: &str) -> Result<bool, Failure> {
        let identity = self.storage_identity(uid).await?;
        let lock = self.upload_lock(&identity.key, id);
        let _guard = lock.lock().await;
        let removed = self.store.discard_upload(&identity.key, id)?;
        if removed {
            let _ = tokio::fs::remove_file(self.upload_path(&identity.key, id)).await;
        }
        for extension in ["part", "resume"] {
            let _ = tokio::fs::remove_file(
                self.upload_path(&identity.key, id)
                    .with_extension(extension),
            )
            .await;
        }
        Ok(removed)
    }
    pub fn upload_path(&self, key: &str, id: &str) -> PathBuf {
        use sha2::{Digest, Sha256};
        self.store
            .directory()
            .join("conversation-uploads")
            .join(format!(
                "{:x}",
                Sha256::digest(format!("{key}\0{id}").as_bytes())
            ))
    }
    pub async fn publish(
        &self,
        identity: &Identity,
        items: &[Value],
    ) -> Result<Vec<Value>, Failure> {
        let mut results = Vec::new();
        let mut batch = None;
        for item in items {
            let id = item["upload_id"]
                .as_str()
                .ok_or_else(|| Failure::new(400, "attachment_missing", "附件未上传"))?;
            let upload = self.store.upload(&identity.key, id)?;
            let mut document = if let Some(published) = upload.published {
                published
            } else {
                let writer = self.writer.clone();
                let cwd = identity.cwd.clone();
                let path = self.upload_path(&identity.key, id);
                let name = upload.name.clone();
                let mime = upload.mime.clone();
                let batch_id = batch.clone();
                let uid = identity.uid.clone();
                let value = tokio::task::spawn_blocking(move || {
                    writer.session_attachment_publish(
                        &crate::files::FileScope {
                            uid: &uid,
                            agent: None,
                            cwd: &cwd.to_string_lossy(),
                        },
                        batch_id.as_deref(),
                        &name,
                        &mime,
                        &path,
                    )
                })
                .await
                .map_err(|_| Failure::new(503, "attachment_publish", "附件发布任务失败"))?
                .map_err(|e| Failure::new(e.status, e.code, e.message))?;
                self.store.published(&identity.key, id, value.clone())?;
                let _ = std::fs::remove_file(self.upload_path(&identity.key, id));
                value
            };
            batch
                .get_or_insert_with(|| document["attachment_id"].as_str().unwrap_or("").to_owned());
            document["number"] = item["number"].clone();
            results.push(document);
        }
        Ok(results)
    }
    pub async fn send(&self, input: SendInput) -> Result<Value, Failure> {
        self.send_with_prompt(input, None).await
    }
    pub async fn sdk_accepted(
        &self,
        uid: &str,
        id: &str,
        draft: &Value,
        result: Value,
    ) -> Result<(), Failure> {
        let identity = self.storage_identity(uid).await?;
        self.sdk_accepted_for_draft(&identity.key, id, draft, result)
    }

    /// Settle an accepted SDK input against the draft key verified before submission.
    pub fn sdk_accepted_for_draft(
        &self,
        key: &str,
        id: &str,
        draft: &Value,
        result: Value,
    ) -> Result<(), Failure> {
        let payload = editor_payload(draft);
        self.store.begin(key, id, payload)?;
        self.store
            .finish(key, id, "sent", result, draft["draft_revision"].as_u64())
    }
    /// Find the submission in its original ledger before considering another write.
    pub(crate) fn prior_delivery(
        &self,
        records: &[String],
        id: &str,
        payload: &Value,
    ) -> Result<Option<Value>, Failure> {
        let Some(old) = self.family_request(records, id)? else {
            return Ok(None);
        };
        if old.payload != store::fingerprint(payload) {
            return Err(Failure::new(
                409,
                "request_conflict",
                "相同请求已用于其他输入",
            ));
        }
        submission_result(&old).map(Some)
    }

    pub(crate) fn family_request(
        &self,
        records: &[String],
        id: &str,
    ) -> Result<Option<store::Submission>, Failure> {
        let keys: std::collections::BTreeSet<_> = records
            .iter()
            .map(|uid| self.store.canonical(uid))
            .collect();
        let mut saved = keys.iter().filter_map(|key| self.store.request(key, id));
        let first = saved.next();
        if saved.next().is_some() {
            return Err(Failure::new(
                409,
                "request_conflict",
                "多条历史记录包含此请求，请使用原记录查询",
            ));
        }
        Ok(first)
    }
    pub async fn send_with_prompt(
        &self,
        input: SendInput,
        prompt: Option<String>,
    ) -> Result<Value, Failure> {
        if input.request_id.is_empty() {
            return Err(Failure::new(400, "request_id", "缺少稳定提交 ID"));
        }
        let identity = self.identity(&input.uid).await?;
        let sdks = self
            .native_sdks
            .as_ref()
            .filter(|_| matches!(identity.source.as_str(), "kiro" | "droid"));
        let target = json!({"source":identity.source,"uid":identity.uid,"agent":""});
        let records = sdks
            .map(|bridge| bridge.rewind_input_records(&target))
            .unwrap_or_default();
        let _family = if let (Some(bridge), Some(origin)) = (sdks, records.first()) {
            let mut root = target.clone();
            root["uid"] = json!(origin);
            Some(
                bridge
                    .submission(&root, &format!("turn:{}", input.request_id))
                    .lock_owned()
                    .await,
            )
        } else {
            None
        };
        let lock = self.lock(&identity.key);
        let (_guard, waited) = match lock.try_lock() {
            Ok(guard) => (guard, false),
            Err(_) => (lock.lock().await, true),
        };
        let payload = json!({"text":input.text,"attachments":input.attachments.iter().map(|a|json!({"upload_id":a["upload_id"],"number":a["number"]})).collect::<Vec<_>>(),"quotes":input.quotes});
        if let Some(old) = self.store.request(&identity.key, &input.request_id) {
            if old.payload != store::fingerprint(&payload) {
                return Err(Failure::new(
                    400,
                    "request_conflict",
                    "相同提交 ID 对应不同消息",
                ));
            }
            let mut response = submission_result(&old)?;
            response["draft"] = serde_json::to_value(self.store.draft(&identity.key)).unwrap();
            return Ok(response);
        }
        if records.len() > 1 {
            if let Some(result) = self.prior_delivery(&records, &input.request_id, &payload)? {
                return Ok(result);
            }
            if let Some(bridge) = sdks
                && let Some(prior) = bridge
                    .prior_turn(&target, &input.request_id, &records)
                    .map_err(|e| Failure::new(409, "request_conflict", e))?
            {
                if editor_payload(&prior.draft) != payload {
                    return Err(Failure::new(
                        409,
                        "request_conflict",
                        "原请求已用于其他 SDK 输入",
                    ));
                }
                return Ok(crate::native_sdk::NativeSdks::input_receipt(&prior));
            }
        }
        let lease = self.lease(&identity, waited).await?;
        if !input.name.is_empty() && input.name != lease.name {
            return Err(Failure::new(
                409,
                "terminal_unlinked",
                "请求终端不是该会话绑定的实例",
            ));
        }
        let result = self
            .send_held(&identity, &lease, &input, payload, prompt)
            .await;
        if !result
            .as_ref()
            .err()
            .is_some_and(|e| transient_input_error(e.code) || e.code == "cli_not_ready")
            && let (Some(reports), Some(record)) = (&self.reports, &identity.record)
            && let Err(error) = reports.conversation_status(record.record_id(), &result)
        {
            // SEND already succeeded: metadata failure cannot authorize another send.
            crate::log::warn(
                "conversation.report_status_failed",
                serde_json::json!({"error": error.to_string()}),
            );
        }
        result
    }
    /// A startup timeout/shutdown may be recorded only while the first task is still unsent.
    pub async fn report_startup_failed(&self, uid: &str, request_id: &str, message: String) {
        let Ok(identity) = self.identity(uid).await else {
            return;
        };
        let lock = self.lock(&identity.key);
        let _guard = lock.lock().await;
        if self
            .store
            .request(&identity.key, request_id)
            .is_some_and(|r| r.phase == "sent")
        {
            return;
        }
        if let (Some(reports), Some(record)) = (&self.reports, &identity.record) {
            let result = Err(Failure::new(503, "cli_starting", message));
            if let Err(error) = reports.conversation_status(record.record_id(), &result) {
                crate::log::warn(
                    "conversation.report_startup_status_failed",
                    serde_json::json!({"error": error.to_string()}),
                );
            }
        }
    }
    async fn send_held(
        &self,
        identity: &Identity,
        lease: &LeaseHandle,
        input: &SendInput,
        payload: Value,
        execution: Option<String>,
    ) -> Result<Value, Failure> {
        self.ensure_sendable(identity, lease).await?;
        let attachments = self.publish(identity, &input.attachments).await?;
        let draft = self.store.draft(&identity.key);
        let report_prompt = draft.value["report_prompt"]
            .as_str()
            .filter(|_| {
                // A failed initial report leaves this metadata in the draft.
                // Ordinary follow-ups save their own requestId/text there too;
                // only the original report submission may use its frozen task.
                input.request_id.starts_with("report-send:")
                    && draft.value["requestId"] == input.request_id
                    && draft.value["report_text"] == input.text
                    && draft.value["text"] == input.text
            })
            .map(str::to_owned);
        let prompt = execution
            .or(report_prompt)
            .unwrap_or_else(|| build_prompt(&input.text, &attachments, &input.quotes));
        if prompt.trim().is_empty() {
            return Err(Failure::new(400, "invalid_send", "请输入消息"));
        }
        self.ensure_sendable(identity, lease).await?;
        self.prepare_codex_launch(identity, lease, input).await?;
        if let Some(old) = self
            .store
            .begin(&identity.key, &input.request_id, payload)?
        {
            return submission_result(&old);
        }
        let mut command_rejections_before = None;
        let write = async {
            let before_paste = self.driver.capture(lease).await.map_err(driver_error)?;
            input::classify(&identity.source, &before_paste).result()?;
            if identity.source == "claude" {
                command_rejections_before =
                    cli_state::claude_command_rejections(&before_paste, &prompt)
                        .map(|warnings| warnings.len());
            }
            self.driver
                .paste(lease, &prompt)
                .await
                .map_err(driver_error)?;
            if matches!(
                identity.source.as_str(),
                "claude" | "codex" | "agy" | "kiro" | "codebuddy" | "droid" | "omp"
            ) {
                input::wait_for_pasted_editor(&identity.source, &prompt, &before_paste, || async {
                    self.driver.capture(lease).await.map_err(driver_error)
                })
                .await?;
            } else {
                tokio::time::sleep(Duration::from_millis(600)).await;
                self.ensure_sendable(identity, lease).await?;
            }
            self.driver
                .keys(lease, &["Enter"])
                .await
                .map_err(driver_error)
        }
        .await;
        if let Err(error) = write {
            let value = json!({"error":error.message,"code":error.code});
            self.store
                .finish(&identity.key, &input.request_id, "error", value, None)?;
            return Err(error);
        }
        // Match native history without archiving another copy of the prompt.
        let expects_echo = cli_state::expects_native_echo(&identity.source, &prompt);
        let mut result = json!({"ok":true,"request_id":input.request_id,"state":"sent",
            "delivery":"terminal","consumption":"unverified",
            "echo_hash":store::fingerprint(&json!(prompt.trim()))});
        if identity.source != "shell"
            && expects_echo
            && identity
                .record
                .as_ref()
                .is_some_and(|record| record.request_id() == input.request_id)
        {
            result["await_native_echo"] = json!(true);
        }
        self.store.finish(
            &identity.key,
            &input.request_id,
            "sent",
            result.clone(),
            input.draft_revision,
        )?;
        // Verified native menu commands do not echo the original text.
        self.remember_cli_identity(&input.uid, identity);
        if expects_echo {
            self.store.enqueue(
                &identity.key,
                store::QueuedSend {
                    request_id: input.request_id.clone(),
                    // Leading whitespace escapes Codex command dispatch.
                    // Keep it so later observations cannot reclassify input.
                    text: prompt.clone(),
                    echo_hash: cli_state::echo_hash(&prompt),
                    sent_at: cli_state::unix_now(),
                    state: "queued".into(),
                    cli_queued_at: None,
                    command_rejections_before,
                    error: None,
                },
            )?;
        }
        let mut response = result;
        response["draft"] = serde_json::to_value(self.store.draft(&identity.key)).unwrap();
        Ok(response)
    }
}
fn driver_error(e: crate::delivery::driver::DriverError) -> Failure {
    Failure::new(e.status, e.code, e.message)
}
pub(crate) fn editor_payload(draft: &Value) -> Value {
    json!({"text":draft["text"],
        "attachments":draft["attachments"].as_array().into_iter().flatten().map(|a|json!({"upload_id":a["upload_id"],"number":a["number"]})).collect::<Vec<_>>(),
        "quotes":draft["quotes"].as_array().cloned().unwrap_or_default()})
}

pub fn submission_result(row: &store::Submission) -> Result<Value, Failure> {
    if row.phase == "sent" {
        Ok(row.result.clone())
    } else if row.phase == "error" {
        Err(Failure::new(
            409,
            "send_result_unknown",
            format!(
                "发送发生异常：{}；不会自动重复发送",
                row.result["error"].as_str().unwrap_or("请检查终端")
            ),
        ))
    } else {
        Err(Failure::new(
            409,
            "send_result_unknown",
            "该提交已尝试写入；请核对终端，禁止自动重复 SEND",
        ))
    }
}
/// A choice menu is on screen: a numbered list (`❯ 1. Yes`) or, since Claude
/// Code 2.1 (workspace trust), an unnumbered list whose cursor line has an
/// indented sibling option, both closed by an `Enter to confirm/select/continue`
/// footer with nothing below it. The trust dialog defaults to "No, exit", so an
/// Enter delivered through SEND terminates the CLI (BUG-20260916-070610-b7249b).
/// The capture is styled: `strip_ansi` must give blank cells back as spaces or
/// the column checks below see `❯No,exit` (BUG-20260917-012213-bfffee).
pub fn screen_question(capture: &ScreenCapture) -> bool {
    let text = crate::delivery::driver::strip_ansi(&capture.text);
    if crate::bridge::codex::approval_prompt(&text).is_some() {
        return true;
    }
    static MENU: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"(?m)^\s*[❯›»>]?\s*[12][.)]\s+\S").unwrap());
    let lines: Vec<_> = text.lines().collect();
    let cursor = usize::from(capture.cursor.1);
    let start = cursor.saturating_sub(12);
    let end = (cursor + 8).min(lines.len());
    let active = lines.get(start..end).unwrap_or(&[]).join("\n");
    let low = active.to_lowercase();
    let footer = low
        .lines()
        .enumerate()
        .filter_map(|(index, line)| {
            (line.contains("enter")
                && (line.contains("confirm")
                    || line.contains("select")
                    || line.contains("continue")
                    || line.contains("选择")))
            .then_some(index)
        })
        .last();
    let Some(footer) = footer else {
        return false;
    };
    if !active
        .lines()
        .skip(footer + 1)
        .all(|line| line.trim().is_empty())
    {
        return false;
    }
    let selected = active.lines().any(|line| {
        let line = line.trim_start();
        matches!(line.chars().next(), Some('❯' | '›' | '»' | '>')) && MENU.is_match(line)
    });
    if selected && MENU.find_iter(&active).count() >= 2 {
        return true;
    }
    unnumbered_menu(&active.lines().take(footer).collect::<Vec<_>>())
}
/// The block of non-blank lines right above the footer holds exactly one
/// cursor line (`❯ No, exit`) and at least one option indented to the same text
/// column (`  Yes, I trust this folder`). `>` is excluded: it is the Claude
/// composer prompt.
fn unnumbered_menu(above_footer: &[&str]) -> bool {
    const GLYPHS: [char; 3] = ['❯', '›', '»'];
    let block: Vec<&str> = above_footer
        .iter()
        .rev()
        .skip_while(|line| line.trim().is_empty())
        .take_while(|line| !line.trim().is_empty())
        .copied()
        .collect();
    let indent_of = |line: &str| line.chars().take_while(|c| c.is_whitespace()).count();
    let mut cursor_column = None;
    let mut cursors = 0;
    for line in &block {
        let indent = indent_of(line);
        let mut rest = line.trim_start().chars();
        if !rest.next().is_some_and(|glyph| GLYPHS.contains(&glyph)) {
            continue;
        }
        let rest = rest.as_str();
        let label = rest.trim_start_matches(' ');
        let spaces = rest.len() - label.len();
        if spaces >= 1 && !label.is_empty() {
            cursors += 1;
            cursor_column = Some(indent + 1 + spaces);
        }
    }
    let Some(column) = cursor_column else {
        return false;
    };
    cursors == 1
        && block.iter().any(|line| {
            indent_of(line) == column && !line.trim_start().starts_with(|c| GLYPHS.contains(&c))
        })
}
pub fn build_prompt(text: &str, attachments: &[Value], quotes: &[Value]) -> String {
    let mut prompt = text.to_owned();
    let mut blocks = Vec::new();
    if !attachments.is_empty() {
        blocks.push(
            attachments
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    let relative = a["relative_path"]
                        .as_str()
                        .unwrap_or("")
                        .trim_start_matches("./")
                        .trim_start_matches(".\\");
                    let windows = a["path_style"] == "windows"
                        || a["path"].as_str().is_some_and(|p| {
                            p.as_bytes().get(1) == Some(&b':') || p.starts_with("\\\\")
                        });
                    let path = if relative.is_empty() {
                        a["path"].as_str().unwrap_or("").into()
                    } else if windows {
                        format!(".\\{}", relative.replace('/', "\\"))
                    } else {
                        format!("./{relative}")
                    };
                    format!(
                        "附件{}: {path}",
                        a["number"].as_u64().unwrap_or(i as u64 + 1)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    let quoted: Vec<_> = quotes
        .iter()
        .filter_map(|q| q["text"].as_str().or_else(|| q.as_str()))
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .collect();
    if !quoted.is_empty() {
        blocks.push(
            quoted
                .iter()
                .enumerate()
                .map(|(i, q)| format!("引用{}:\n{q}", i + 1))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    for block in blocks {
        if !prompt.is_empty() {
            let trailing = prompt.chars().rev().take_while(|c| *c == '\n').count();
            prompt.push_str(&"\n".repeat(2usize.saturating_sub(trailing)));
        }
        prompt.push_str(&block);
    }
    prompt
}

pub fn random_id() -> Result<String, Failure> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b)
        .map_err(|_| Failure::new(503, "conversation_entropy", "无法分配提交身份"))?;
    Ok(b.iter().map(|v| format!("{v:02x}")).collect())
}
