//! Shared SDK dispatch and private creation receipts. Each provider owns its
//! native transport; this module never writes native session records.
#[path = "native_sdk_queue.rs"]
mod input_queue;
#[path = "native_sdk_resources.rs"]
pub(crate) mod resources;
#[path = "native_sdk_rewinds.rs"]
mod rewinds;
pub(crate) use input_queue::{Input as QueuedInput, REQUEST_CONFLICT};

use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

const MODEL_CACHE_TTL: Duration = Duration::from_secs(300);

enum Provider {
    Grok(Arc<crate::grok_sdk::Bridge>),
    Agy(Arc<crate::agy_sdk::Bridge>),
    OpenCode(Arc<crate::opencode_sdk::Bridge>),
    Claude(Arc<crate::claude_sdk::Bridge>),
    Codebuddy(Arc<crate::codebuddy_sdk::Bridge>),
    Droid(Arc<crate::droid_sdk::Bridge>),
    Kiro(Arc<crate::kiro_sdk::Bridge>),
    Omp(Arc<crate::omp_sdk::Bridge>),
}
macro_rules! dispatch {
    ($provider:expr, $bridge:ident, $body:expr) => {
        match $provider {
            Provider::Grok($bridge) => $body,
            Provider::Agy($bridge) => $body,
            Provider::OpenCode($bridge) => $body,
            Provider::Claude($bridge) => $body,
            Provider::Codebuddy($bridge) => $body,
            Provider::Droid($bridge) => $body,
            Provider::Kiro($bridge) => $body,
            Provider::Omp($bridge) => $body,
        }
    };
}

pub struct NativeSdks {
    metadata: Option<Arc<crate::metadata::MetadataStore>>,
    providers: BTreeMap<&'static str, Provider>,
    lifecycle: Option<Arc<crate::lifecycle::service::LifecycleService>>,
    kiro_catalog: Option<Arc<crate::sessions::kiro::Catalog>>,
    unavailable: BTreeMap<&'static str, String>,
    receipts: Mutex<BTreeMap<String, Value>>,
    submissions: Mutex<BTreeMap<String, std::sync::Weak<tokio::sync::Mutex<Submission>>>>,
    path: Option<PathBuf>,
    bindings: Mutex<BTreeMap<String, Value>>,
    binding_path: Option<PathBuf>,
    model_cache_dir: Option<PathBuf>,
    profiles: BTreeMap<String, crate::lifecycle::launcher::CliProfile>,
    model_catalogs: Mutex<BTreeMap<String, (String, u64, Value)>>,
    model_refresh_at: Mutex<BTreeMap<String, Instant>>,
    model_locks: Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>,
    input_queue: input_queue::Journal,
    queue_workers: Mutex<BTreeSet<String>>,
    stopped: Mutex<BTreeSet<String>>,
    queue_wake: tokio::sync::Notify,
    shutdown: CancellationToken,
}

#[derive(Default)]
pub(crate) struct Submission;

impl NativeSdks {
    pub(crate) async fn resource_process_owners(
        &self,
        rows: &[crate::runtime::procscan::SessionRow],
    ) -> Vec<(String, process_links::Process)> {
        let mut owners = Vec::new();
        for (source, provider) in &self.providers {
            let identities: Vec<_> = rows
                .iter()
                .filter(|r| r.source == *source)
                .map(|r| (r.uid.clone(), r.sid.clone()))
                .collect();
            if identities.is_empty() {
                continue;
            }
            let found = match provider {
                Provider::Kiro(bridge) => {
                    bridge
                        .process_owners(
                            &identities
                                .iter()
                                .map(|(uid, _)| uid.clone())
                                .collect::<Vec<_>>(),
                        )
                        .await
                }
                Provider::Claude(bridge) => bridge.resource_process_owners(&identities).await,
                Provider::Codebuddy(bridge) => bridge.resource_process_owners(&identities).await,
                Provider::Droid(bridge) => bridge.resource_process_owners(&identities).await,
                Provider::Omp(bridge) => bridge.resource_process_owners(&identities).await,
                Provider::Grok(bridge) => bridge.resource_process_owners(&identities).await,
                Provider::Agy(bridge) => bridge.resource_process_owners(&identities).await,
                // OpenCode's service handles multiple sessions. Its own PID
                // is not an exclusive session owner; native evidence is scanned.
                Provider::OpenCode(_) => Vec::new(),
            };
            owners.extend(found);
        }
        owners
    }

    pub(crate) fn new(
        config: &crate::config::Config,
        lifecycle: Option<Arc<crate::lifecycle::service::LifecycleService>>,
        shutdown: CancellationToken,
        kiro_catalog: Option<Arc<crate::sessions::kiro::Catalog>>,
        metadata: Option<Arc<crate::metadata::MetadataStore>>,
    ) -> io::Result<Arc<Self>> {
        let mut providers = BTreeMap::new();
        let mut unavailable = BTreeMap::new();
        // Unsupported SDK topology must not invalidate an existing node's
        // read model or ordinary CLI launcher configuration.
        macro_rules! register {
            ($source:literal, $module:ident, $variant:ident) => {
                match if config.native_sdk_enabled {
                    crate::$module::new(config, shutdown.clone())
                } else {
                    Ok(None)
                } {
                    Ok(Some(bridge)) => {
                        providers.insert($source, Provider::$variant(bridge));
                    }
                    Ok(None) => {}
                    Err(error) => {
                        unavailable.insert($source, error.to_string());
                    }
                }
            };
        }
        register!("grok", grok_sdk, Grok);
        register!("agy", agy_sdk, Agy);
        register!("opencode", opencode_sdk, OpenCode);
        register!("claude", claude_sdk, Claude);
        register!("codebuddy", codebuddy_sdk, Codebuddy);
        register!("droid", droid_sdk, Droid);
        register!("omp", omp_sdk, Omp);
        if let Some(bridge) = crate::kiro_sdk::new(config, shutdown.clone(), kiro_catalog.clone()) {
            providers.insert("kiro", Provider::Kiro(bridge));
        }
        let path = config
            .state_dir
            .as_ref()
            .map(|dir| dir.join("native-sdk-sessions.json"));
        let receipts = match path.as_ref().map(std::fs::read) {
            Some(Ok(bytes)) => serde_json::from_slice(&bytes).map_err(io::Error::other)?,
            Some(Err(error)) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => BTreeMap::new(),
        };
        let binding_path = config
            .state_dir
            .as_ref()
            .map(|dir| dir.join("native-sdk-bindings.json"));
        let bindings = match binding_path.as_ref().map(std::fs::read) {
            Some(Ok(bytes)) => serde_json::from_slice(&bytes).map_err(io::Error::other)?,
            Some(Err(error)) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => BTreeMap::new(),
        };
        let input_queue = input_queue::Journal::open(config.state_dir.as_ref())?;
        let mut profiles = config
            .launcher_config
            .as_deref()
            .and_then(|p| crate::lifecycle::launcher::read_config(p).ok())
            .map(|cfg| {
                cfg.profiles
                    .into_iter()
                    .map(|p| (p.source.as_str().to_owned(), p))
                    .collect::<BTreeMap<_, _>>()
            })
            .unwrap_or_default();
        if let Some(catalog) = &kiro_catalog {
            profiles
                .entry("kiro".to_owned())
                .or_insert_with(|| catalog.profile.clone());
        }
        let model_cache_dir = config.state_dir.as_ref().map(|dir| dir.join("models"));
        let sdks = Arc::new(Self {
            metadata,
            providers,
            lifecycle,
            kiro_catalog,
            unavailable,
            receipts: Mutex::new(receipts),
            submissions: Mutex::new(BTreeMap::new()),
            path,
            bindings: Mutex::new(bindings),
            binding_path,
            model_cache_dir,
            profiles,
            model_catalogs: Mutex::new(BTreeMap::new()),
            model_refresh_at: Mutex::new(BTreeMap::new()),
            model_locks: Mutex::new(BTreeMap::new()),
            input_queue,
            queue_workers: Mutex::new(BTreeSet::new()),
            stopped: Mutex::new(BTreeSet::new()),
            queue_wake: tokio::sync::Notify::new(),
            shutdown,
        });
        sdks.recover_rewinds().map_err(io::Error::other)?;
        tokio::spawn(sdks.clone().run_input_queue());
        Ok(sdks)
    }

    pub fn capabilities(&self) -> Value {
        json!(
            self.providers
                .keys()
                .map(|source| ((*source).to_owned(), !self.cli_missing(source)))
                .collect::<BTreeMap<_, _>>()
        )
    }

    // SDK bridges are configured lazily, independently of CLI installation.
    // Reuse the launcher's live probe, including wrappers returning 126/127,
    // so repairing a CLI restores SDK availability without a node restart.
    fn cli_missing(&self, source: &str) -> bool {
        use crate::lifecycle::model::Source;
        let Some(source) =
            Source::parse(source).filter(|s| !matches!(s, Source::Codex | Source::Shell))
        else {
            return false;
        };
        self.lifecycle
            .as_ref()
            .is_some_and(|service| service.cli_missing(source))
    }

    /// Resolve staged attachments once, including when an HTTP response is
    /// lost between publication and native admission. Provider request IDs
    /// still own native input deduplication.
    pub(crate) fn submission(
        &self,
        target: &Value,
        request: &str,
    ) -> Arc<tokio::sync::Mutex<Submission>> {
        let key = json!([target["source"], target["uid"], target["agent"], request]).to_string();
        let mut submissions = self.submissions.lock().expect("SDK submissions");
        if let Some(lock) = submissions.get(&key).and_then(std::sync::Weak::upgrade) {
            return lock;
        }
        submissions.retain(|_, v| v.strong_count() > 0);
        let lock = Arc::new(tokio::sync::Mutex::new(Submission));
        submissions.insert(key, Arc::downgrade(&lock));
        lock
    }

    pub(crate) fn canonical_target(&self, target: &Value) -> Value {
        let mut target = target.clone();
        if target["source"] == "kiro"
            && let Some(entry) = target["uid"].as_str().and_then(|uid| {
                self.kiro_catalog
                    .as_ref()
                    .and_then(|catalog| catalog.resolve_uid(uid).ok())
            })
        {
            target["uid"] = json!(entry.uid);
            target["session_id"] = json!(entry.sid);
            target["cwd"] = json!(entry.cwd);
        }
        target
    }

    /// One UID gate shared by SDK admission, CLI launch and mode stop.
    pub(crate) fn kiro_mode_lock(&self, uid: &str) -> Arc<tokio::sync::Mutex<Submission>> {
        self.mode_lock("kiro", uid)
    }

    pub(crate) fn mode_lock(&self, source: &str, uid: &str) -> Arc<tokio::sync::Mutex<Submission>> {
        self.submission(
            &self.canonical_target(&json!({"source":source,"uid":uid})),
            "native-mode",
        )
    }

    pub(crate) async fn droid_cli_available(&self, uid: &str, sid: &str) -> Result<(), String> {
        if let Some(Provider::Droid(bridge)) = self.providers.get("droid") {
            bridge.cli_available(uid, sid).await?;
        }
        Ok(())
    }

    pub(crate) fn is_stopped(&self, target: &Value) -> bool {
        let canonical = self.canonical_target(target);
        let scope = input_queue::scope(&canonical);
        self.stopped
            .lock()
            .expect("SDK stopped scopes")
            .contains(&scope)
    }

    async fn guard_managed_cli(&self, source: &str, target: &Value) -> Result<(), String> {
        use crate::lifecycle::model::{BindingState, Source, State};
        let cli_source = match source {
            "kiro" => Source::Kiro,
            "droid" => Source::Droid,
            "claude" => Source::Claude,
            "omp" => Source::Omp,
            "codebuddy" => Source::Codebuddy,
            "grok" => Source::Grok,
            "agy" => Source::Agy,
            _ => return Ok(()),
        };
        let uid = if cli_source == Source::Droid {
            target["native_uid"]
                .as_str()
                .or_else(|| target["uid"].as_str())
        } else {
            target["uid"].as_str()
        };
        let Some(uid) = uid.filter(|uid| !uid.is_empty()) else {
            return Ok(());
        };
        let Some(service) = &self.lifecycle else {
            return Ok(());
        };
        let (unavailable, uncertain, running) = if cli_source == Source::Kiro {
            (
                "kiro_sdk_session_busy: 无法核对受管 CLI 状态，请稍后重试",
                "kiro_sdk_session_busy: 受管 CLI 状态尚未确认，请先核对或停止该终端",
                "kiro_sdk_session_busy: 该 Kiro 会话正在 CLI 终端中运行，请先停止 CLI 终端再启动 SDK 模式。",
            )
        } else {
            (
                "native_sdk_session_busy: 无法核对受管 CLI 状态，请稍后重试",
                "native_sdk_session_busy: 受管 CLI 状态尚未确认，请先核对或停止该终端",
                "native_sdk_session_busy: 会话正在 CLI 终端中运行，请先停止 CLI 终端再启动 SDK 模式。",
            )
        };
        let records = service.list(0, usize::MAX).await.map_err(|_| unavailable)?;
        for record in records
            .iter()
            .filter(|record| record.spec().source() == cli_source)
        {
            let owns = record.declared_uid() == Some(uid)
                || record.binding().is_some_and(|binding| {
                    binding.state() == BindingState::Confirmed && binding.spec().uid() == uid
                });
            if owns && !matches!(record.state(), State::Exited | State::Failed) {
                return Err(if record.state() == State::Uncertain {
                    uncertain
                } else {
                    running
                }
                .into());
            }
        }
        Ok(())
    }

    pub fn loaded_uids(&self) -> Vec<String> {
        self.providers
            .values()
            .flat_map(|provider| dispatch!(provider, bridge, bridge.loaded_uids()))
            .collect()
    }

    pub async fn stop(&self, target: &Value) -> Result<bool, String> {
        let target = self.canonical_target(target);
        let target = &target;
        let source = target["source"].as_str().unwrap_or_default();
        let uid = target["uid"].as_str().ok_or("SDK 缺少 UID")?;
        let _mode = if matches!(
            source,
            "kiro" | "droid" | "claude" | "omp" | "codebuddy" | "grok" | "agy"
        ) {
            Some(
                self.mode_lock(source, target["native_uid"].as_str().unwrap_or(uid))
                    .lock_owned()
                    .await,
            )
        } else {
            None
        };
        let key = target["agent"]
            .as_str()
            .filter(|agent| !agent.is_empty())
            .map_or_else(|| uid.to_owned(), |agent| format!("{uid}:{agent}"));
        let Some(provider) = self.providers.get(source) else {
            return Ok(false);
        };
        // Cancel pending admission before releasing the runtime: queued work must
        // not reopen a session the user has explicitly stopped.
        let scope = input_queue::scope(target);
        self.stopped
            .lock()
            .expect("SDK stopped scopes")
            .insert(scope.clone());
        self.input_queue.stop(&scope)?;
        let result = match provider {
            Provider::Droid(bridge) => bridge.stop_target(target).await?,
            _ => dispatch!(provider, bridge, bridge.stop(&key).await)?,
        };
        self.remember_binding(target, false)?;
        Ok(result)
    }

    /// Management deletion remains available after an explicit SDK stop.
    /// Provider confirmation precedes removal of SessionDock's own receipts.
    pub async fn discard_native(
        self: &Arc<Self>,
        source: &str,
        target: Value,
    ) -> Result<Value, String> {
        let target = self.canonical_target(&target);
        if source != "kiro" {
            return Err("此来源没有原生删除适配器".into());
        }
        let _mode = self
            .kiro_mode_lock(target["uid"].as_str().unwrap_or_default())
            .lock_owned()
            .await;
        self.guard_managed_cli(source, &target).await?;
        let provider = self
            .providers
            .get(source)
            .ok_or("此机器未配置 Kiro SDK 模式")?;
        let result = dispatch!(
            provider,
            bridge,
            bridge.call("discard", target.clone(), json!({})).await
        )?;
        let scope = input_queue::scope(&target);
        self.stopped
            .lock()
            .expect("SDK stopped scopes")
            .insert(scope.clone());
        self.input_queue.stop(&scope)?;
        self.remember_binding(&target, false)?;
        let mut rows = self.receipts.lock().expect("SDK receipts");
        let mut next = rows.clone();
        next.remove(target["uid"].as_str().unwrap_or_default());
        self.save(&next)?;
        *rows = next;
        Ok(result)
    }

    /// Releases only the ACP instance recorded by this native creation intent.
    /// The bridge durably remembers completion, so retries cannot stop a later open.
    pub async fn release_created_for_cli(
        self: &Arc<Self>,
        source: &str,
        request_id: &str,
        uid: &str,
    ) -> Result<Value, String> {
        let Some(Provider::Kiro(bridge)) = self.providers.get(source) else {
            return Err("此机器未配置 Kiro SDK 模式".into());
        };
        let _mode = self.kiro_mode_lock(uid).lock_owned().await;
        let result = bridge.release_created(request_id, uid).await?;
        let target = json!({"source":source,"uid":uid});
        if result["released_now"].as_bool() == Some(true) {
            self.remember_binding(&target, false)?;
        }
        Ok(result)
    }

    pub fn unavailable(&self) -> Value {
        let mut reasons = self.unavailable.clone();
        for source in self
            .providers
            .keys()
            .filter(|source| self.cli_missing(source))
        {
            reasons.insert(source, format!("此机器未安装或无法执行 {source} 客户端"));
        }
        json!(reasons)
    }

    fn current_scope(&self, row: &Value) -> bool {
        row["source"] != "kiro"
            || row["uid"].as_str().is_some_and(|uid| {
                self.kiro_catalog
                    .as_ref()
                    .is_some_and(|catalog| catalog.resolve_uid(uid).is_ok())
            })
    }

    pub fn pending(&self) -> Vec<Value> {
        self.receipts
            .lock()
            .expect("SDK receipts")
            .values()
            .filter(|row| {
                row["sdk_persisted"] != true
                    && self.current_scope(row)
                    && row["source"]
                        .as_str()
                        .is_some_and(|source| self.providers.contains_key(source))
            })
            .cloned()
            .collect()
    }

    pub fn receipt(&self, uid: &str) -> Option<Value> {
        self.receipts
            .lock()
            .expect("SDK receipts")
            .get(uid)
            .filter(|row| row["sdk_persisted"] != true && self.current_scope(row))
            .cloned()
    }

    pub(crate) fn empty_claude_creation(&self, uid: &str) -> Option<(Value, PathBuf)> {
        let row = self.receipt(uid)?;
        if row["source"] != "claude"
            || row["sdk_operation"].as_str().unwrap_or("create") != "create"
            || row["sdk_fork"].is_object()
        {
            return None;
        }
        let Provider::Claude(bridge) = self.providers.get("claude")? else {
            return None;
        };
        let sid = row["sid"].as_str()?;
        let cwd = std::path::Path::new(row["cwd"].as_str()?);
        let path = bridge.empty_creation_path(uid, sid, cwd)?;
        Some((row, path))
    }

    pub(crate) fn claude_sdk_bound(&self, uid: &str) -> bool {
        self.bindings
            .lock()
            .expect("SDK bindings")
            .values()
            .any(|target| target["source"] == "claude" && target["uid"] == uid)
    }

    /// Kiro identity belongs to the official account catalog, not its mutable
    /// history projection or a creation receipt that may predate deletion.
    pub(crate) fn kiro_identity(&self, uid: &str) -> Option<crate::sessions::kiro::Entry> {
        self.kiro_catalog.as_ref()?.resolve_uid(uid).ok()
    }

    /// Native inventory takes over once a creation appears. Keep its request
    /// receipt for idempotency, but never resurrect it after native deletion.
    pub fn observe_inventory(&self, inventory: &[Value]) -> Result<(), String> {
        let mut rows = self.receipts.lock().expect("SDK receipts");
        if !rows
            .values()
            .any(|receipt| receipt["sdk_persisted"] != true)
        {
            return Ok(());
        }
        let mut next: Option<BTreeMap<String, Value>> = None;
        {
            let pending_by_sid: Vec<(&str, &str)> = rows
                .values()
                .filter(|receipt| receipt["sdk_persisted"] != true && self.current_scope(receipt))
                .filter_map(|receipt| {
                    Some((
                        receipt["source"].as_str()?,
                        receipt["sid"].as_str().filter(|s| !s.is_empty())?,
                    ))
                })
                .collect();
            for row in inventory {
                if let Some(uid) = row["uid"].as_str()
                    && rows
                        .get(uid)
                        .is_some_and(|receipt| receipt["sdk_persisted"] != true)
                {
                    let map = next.get_or_insert_with(|| rows.clone());
                    if let Some(receipt) = map.get_mut(uid) {
                        receipt["sdk_persisted"] = json!(true);
                    }
                }
                if !pending_by_sid.is_empty()
                    && let (Some(source), Some(sid)) = (
                        row["source"].as_str(),
                        row["sid"].as_str().filter(|s| !s.is_empty()),
                    )
                    && pending_by_sid.contains(&(source, sid))
                {
                    let map = next.get_or_insert_with(|| rows.clone());
                    for receipt in map.values_mut() {
                        if receipt["sdk_persisted"] != true
                            && self.current_scope(receipt)
                            && receipt["source"].as_str() == Some(source)
                            && receipt["sid"].as_str() == Some(sid)
                        {
                            receipt["sdk_persisted"] = json!(true);
                        }
                    }
                }
            }
        }
        if let Some(next) = next {
            self.save(&next)?;
            *rows = next;
        }
        Ok(())
    }

    fn save(&self, rows: &BTreeMap<String, Value>) -> Result<(), String> {
        Self::save_rows(self.path.as_ref(), rows)
    }

    fn save_rows(path: Option<&PathBuf>, rows: &BTreeMap<String, Value>) -> Result<(), String> {
        let Some(path) = path else {
            return Ok(());
        };
        crate::sdk_common::save_atomic(path, rows)
            .map_err(|error| format!("SDK 创建回执保存失败：{error}"))
    }

    fn remember_binding(&self, target: &Value, active: bool) -> Result<(), String> {
        if !matches!(
            target["source"].as_str(),
            Some("agy" | "claude" | "codebuddy" | "droid" | "grok" | "kiro" | "omp")
        ) {
            return Ok(());
        }
        let mut rows = self.bindings.lock().expect("SDK bindings");
        let mut next = rows.clone();
        let key = input_queue::scope(target);
        if active {
            next.insert(key, target.clone());
        } else {
            next.remove(&key);
        }
        Self::save_rows(self.binding_path.as_ref(), &next)?;
        *rows = next;
        Ok(())
    }

    async fn reattach_bindings(&self, targets: Vec<Value>) {
        for target in targets {
            if !self.current_scope(&target) {
                continue;
            }
            let source = target["source"].as_str().unwrap_or_default().to_owned();
            // Never call open here: an absent/exited runtime must not cause a new CLI launch.
            if let Err(error) = self
                .provider_call(&source, "reattach", target, json!({}))
                .await
            {
                eprintln!("SDK {source} startup reattach: {error}");
            }
        }
    }

    pub async fn call(
        self: &Arc<Self>,
        source: &str,
        method: &str,
        target: Value,
        input: Value,
    ) -> Result<Value, String> {
        if matches!(method, "background_tasks" | "background_output") {
            let provider = self
                .providers
                .get(source)
                .ok_or_else(|| format!("此机器未配置 {source} SDK 模式"))?;
            return dispatch!(provider, bridge, bridge.call(method, target, input).await);
        }
        if source == "droid" {
            // HTTP timeout must not release the mode gate while startup continues.
            let bridge = self.clone();
            let source = source.to_owned();
            let method = method.to_owned();
            return tokio::spawn(async move {
                bridge.call_inner(&source, &method, target, input).await
            })
            .await
            .map_err(|_| "Droid SDK operation interrupted".to_owned())?;
        }
        self.call_inner(source, method, target, input).await
    }

    async fn call_inner(
        self: &Arc<Self>,
        source: &str,
        method: &str,
        target: Value,
        input: Value,
    ) -> Result<Value, String> {
        if source == "kiro" && target["agent"].as_str().is_some_and(|id| !id.is_empty()) {
            return Err("Kiro 子代理只提供历史视图，不是可独立控制的原生会话".into());
        }
        let target = self.canonical_target(&target);
        if source == "kiro" && method == "discard" {
            return self.discard_native(source, target).await;
        }
        let uid = target["uid"].as_str().unwrap_or_default();
        let mode_action = match source {
            "claude" | "droid" | "codebuddy" | "omp" | "grok" | "agy" => !matches!(
                method,
                "interrupt"
                    | "respond"
                    | "models"
                    | "steer"
                    | "usage"
                    | "billing"
                    | "rewind_points"
                    | "agents"
                    | "commands"
            ),
            "kiro" => matches!(
                method,
                "open"
                    | "turn"
                    | "settings"
                    | "compact"
                    | "fork"
                    | "rename"
                    | "stop"
                    | "close"
                    | "reattach"
            ),
            _ => false,
        };
        let mut _mode = if mode_action && !uid.is_empty() {
            Some(
                self.mode_lock(source, target["native_uid"].as_str().unwrap_or(uid))
                    .lock_owned()
                    .await,
            )
        } else {
            None
        };
        if (source == "claude" && matches!(method, "usage" | "rename"))
            || !matches!(
                method,
                "stop" | "close" | "models" | "usage" | "billing" | "rename"
            )
        {
            self.guard_managed_cli(source, &target).await?;
        }
        let scope = input_queue::scope(&target);
        // Stop releases the binding and bridge session but retains the
        // creation receipt. Discard can retire that receipt without opening it,
        // including after a restart clears the in-memory stopped set.
        let released_creation = method == "discard"
            && source != "opencode"
            && target["agent"].as_str().is_none_or(str::is_empty)
            && target["uid"].as_str().is_some_and(|uid| {
                self.receipt(uid).is_some_and(|row| {
                    row["source"] == source
                        && row["sid"] == target["session_id"]
                        && row["cwd"] == target["cwd"]
                }) && match source {
                    "claude" => !self.claude_sdk_bound(uid),
                    _ => {
                        !self
                            .bindings
                            .lock()
                            .expect("SDK bindings")
                            .contains_key(&scope)
                            && !self.loaded_uids().iter().any(|loaded| loaded == uid)
                    }
                }
            });
        let is_stopped = if method == "open" {
            self.stopped
                .lock()
                .expect("SDK stopped scopes")
                .remove(&scope);
            false
        } else {
            let stopped = self
                .stopped
                .lock()
                .expect("SDK stopped scopes")
                .contains(&scope);
            if stopped && !released_creation && method != "models" {
                return Err("SDK 会话已停止，请先启动会话".into());
            }
            stopped
        };
        if self.cli_missing(source) {
            return Err(format!("此机器未安装或无法执行 {source} 客户端"));
        }
        let bridge = self
            .providers
            .get(source)
            .ok_or_else(|| format!("此机器未配置 {source} SDK 模式"))?;
        if method == "models"
            && (target["uid"].as_str().is_none_or(str::is_empty)
                || matches!(source, "agy" | "omp")
                || is_stopped)
        {
            let mut query_target = target.clone();
            if is_stopped
                && let Some(obj) = query_target.as_object_mut()
            {
                obj.remove("uid");
            }
            return self
                .cached_models(source, bridge, &query_target, &input)
                .await;
        }
        if matches!(method, "create" | "fork") || (source == "droid" && method == "compact") {
            let rows = self.receipts.lock().expect("SDK receipts");
            if let Some(row) = rows.values().find(|row| {
                row["source"] == source
                    && self.current_scope(row)
                    && row["sdk_operation"].as_str().unwrap_or("create") == method
                    && (!matches!(method, "fork" | "compact") || row["sdk_parent"] == target["uid"])
                    && row["request_id"] == input["request_id"]
                    && row["request_id"].is_string()
            }) {
                if (matches!(source, "droid" | "agy" | "codebuddy" | "omp")
                    || source == "kiro" && method == "fork")
                    && row
                        .get("action_input")
                        .is_some_and(|previous| *previous != input)
                {
                    return Err("操作请求 ID 已用于不同的输入".into());
                }
                if source == "kiro"
                    && method == "fork"
                    && input["intent"] == "rewind"
                    && row["action_input"]["intent"] != "rewind"
                {
                    return Err("操作请求 ID 已用于不同的分支动作".into());
                }
                if row["cwd"] != target["cwd"] {
                    return Err("此创建请求已用于不同的目录".into());
                }
                if source == "kiro"
                    && ["model", "effort", "mode", "autopilot", "permission_mode"]
                        .iter()
                        .any(|key| row["creation_choices"][*key] != input[*key])
                {
                    return Err("此创建请求已用于不同的模型、推理强度或运行模式".into());
                }
                return Ok(
                    json!({"uid":row["uid"],"session_id":row["sid"],"cwd":row["cwd"],"session":row}),
                );
            }
        }
        if (source == "kiro" && matches!(method, "compact" | "settings"))
            || (source == "omp" && matches!(method, "compact" | "shell"))
            || (matches!(source, "agy" | "grok") && method == "compact")
        {
            let startup = if source == "kiro" && method == "settings" {
                input.clone()
            } else {
                json!({})
            };
            dispatch!(
                bridge,
                bridge,
                bridge.call("open", target.clone(), startup).await
            )?;
            self.remember_binding(&target, true)?;
            // The registered session now blocks CLI startup. Release the mode
            // gate before a possibly long native request so stop can kill it.
            _mode = None;
        }
        let rewind = rewinds::Intent::new(source, method, &target, &input);
        if let Some(intent) = &rewind {
            self.admit_rewind(intent)?;
        }
        let dispatched = if released_creation {
            match bridge {
                Provider::Claude(bridge) => bridge.discard_released_creation(uid),
                Provider::Codebuddy(bridge) => bridge.discard_released_creation(uid),
                Provider::Droid(bridge) => bridge.discard_released_creation(uid),
                Provider::Omp(bridge) => bridge.discard_released_creation(uid),
                Provider::Grok(bridge) => bridge.discard_released_creation(uid).await,
                Provider::Agy(bridge) => bridge.discard_released_creation(uid).await,
                Provider::Kiro(_) | Provider::OpenCode(_) => unreachable!(),
            }
        } else {
            dispatch!(
                bridge,
                bridge,
                bridge.call(method, target.clone(), input.clone()).await
            )
        };
        let result = match dispatched {
            Ok(result) => result,
            Err(error)
                if method == "open"
                    && self
                        .input_snapshot(&target)
                        .as_array()
                        .is_some_and(|rows| !rows.is_empty()) =>
            {
                return Ok(
                    json!({"uid":target["uid"],"session_id":target["session_id"],"cwd":target["cwd"],
                    "capabilities":{"send":true,"input_queue":true,"queue_cancel":true,"queue_retry":true},
                    "raw":self.input_fallback(&target,&error)["raw"]}),
                );
            }
            Err(error) => return Err(error),
        };
        if let Some(intent) = &rewind
            && self.input_queue.needs_rewind(intent)?
        {
            self.project_rewind(
                intent,
                result["uid"].as_str().ok_or("回退缺少目标记录")?,
                result["session_id"].as_str().ok_or("回退缺少目标 SID")?,
            )?;
        }
        // Native compaction/rewind and session-switching forks retire their
        // source transport. Recovery must not reopen that source as an active writer.
        if (source == "droid"
            && (matches!(method, "compact" | "rewind")
                || method == "fork" && input.get("before").is_some_and(|value| !value.is_null()))
            && result["session_id"].is_string()
            && result["session_id"] != target["session_id"])
            || (source == "omp"
                && method == "fork"
                && result["session_id"].is_string()
                && (result["session_id"] != target["session_id"]
                    || result["uid"] != target["uid"]))
        {
            self.remember_binding(&target, false)?;
        }
        if source == "droid"
            && matches!(method, "fork" | "compact" | "rewind")
            && target["agent"]
                .as_str()
                .is_some_and(|agent| !agent.is_empty())
            && result["session_id"].is_string()
            && result["session_id"] != target["session_id"]
        {
            let Provider::Droid(bridge) = bridge else {
                unreachable!()
            };
            if let Some(binding) = bridge.child_handoff(&target, &result).await? {
                self.remember_binding(&target, false)?;
                self.remember_binding(&binding, true)?;
                let mut result = result;
                result["native_uid"] = binding["native_uid"].clone();
                result["uid"] = binding["uid"].clone();
                result["agent"] = binding["agent"].clone();
                result["source_uid"] = target["uid"].clone();
                result["session"] = Value::Null;
                return Ok(result);
            }
        }
        if matches!(method, "create" | "fork")
            || (source == "droid"
                && matches!(method, "compact" | "rewind")
                && result["uid"]
                    != *target
                        .get("native_uid")
                        .filter(|uid| uid.is_string())
                        .unwrap_or(&target["uid"]))
        {
            let uid = result["uid"].as_str().ok_or("SDK 未返回原生会话身份")?;
            let mut row = result
                .get("session")
                .filter(|row| row.is_object())
                .cloned()
                .unwrap_or_else(|| json!({}));
            row["uid"] = json!(uid);
            row["source"] = json!(source);
            row["sid"] = result["session_id"].clone();
            row["cwd"] = target["cwd"].clone();
            if !row["title"].is_string() {
                row["title"] = json!("新会话");
            }
            row["sdk"] = json!(true);
            if !row["size"].is_number() {
                row["size"] = json!(0);
            }
            if !row["agent_items"].is_array() {
                row["agent_items"] = json!([]);
            }
            // Native SDK receipts have a UID/SID already. `pending` belongs
            // to a PTY launch and would route clicks to tmux:undefined.
            row.as_object_mut()
                .expect("SDK session row")
                .remove("pending");
            row["sdk_pending"] = json!(true);
            // A native identity may exist before its first history record.
            // Persist the creation time once so pending rows sort consistently
            // across list refreshes and idempotent create retries.
            let created =
                chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).to_rfc3339();
            if !row["created"].is_string() {
                row["created"] = json!(created);
            }
            if !row["updated"].is_string() {
                row["updated"] = row["created"].clone();
            }
            row["request_id"] = input["request_id"].clone();
            if source == "kiro" {
                row["creation_choices"] = json!({"model":input["model"],"effort":input["effort"],"mode":input["mode"],"autopilot":input["autopilot"],"permission_mode":input["permission_mode"]});
            }
            row["sdk_operation"] = json!(method);
            if matches!(source, "droid" | "agy" | "codebuddy" | "omp")
                || source == "kiro" && method == "fork"
            {
                row["action_input"] = input.clone();
            }
            if matches!(method, "fork" | "compact" | "rewind") {
                row["sdk_parent"] = target["uid"].clone();
            }
            row["sdk_model"] = input["model"].clone();
            row["sdk_effort"] = input["effort"].clone();
            let mut rows = self.receipts.lock().expect("SDK receipts");
            let mut next = rows.clone();
            next.insert(uid.to_owned(), row.clone());
            self.save(&next)?;
            *rows = next;
            let mut result = result;
            result["session"] = row.clone();
            let mut binding = target.clone();
            binding["uid"] = result["uid"].clone();
            binding["session_id"] = result["session_id"].clone();
            binding["source"] = json!(source);
            if source == "droid" {
                binding["agent"] = json!("");
                binding["native_uid"] = result["uid"].clone();
            }
            for field in ["sdk_fork", "sdk_pending", "sdk_model", "sdk_effort"] {
                if let Some(value) = row.get(field) {
                    binding[field] = value.clone();
                }
            }
            self.remember_binding(&binding, true)?;
            return Ok(result);
        }
        if method == "open" {
            self.remember_binding(&target, true)?;
        }
        if method == "discard" {
            let mut rows = self.receipts.lock().expect("SDK receipts");
            let mut next = rows.clone();
            next.remove(target["uid"].as_str().unwrap_or_default());
            self.save(&next)?;
            *rows = next;
        }
        let mut result = result;
        // A child is displayed under its owner's public scope. Same-session
        // actions must not navigate to a hidden direct child UID; new identities
        // have already returned above with a new independent binding.
        if source == "droid"
            && target["agent"]
                .as_str()
                .is_some_and(|agent| !agent.is_empty())
            && result["uid"] == target["native_uid"]
            && result["uid"].is_string()
        {
            result["native_uid"] = result["uid"].clone();
            result["uid"] = target["uid"].clone();
            result["agent"] = target["agent"].clone();
        }
        if method == "open" {
            Self::add_input_capabilities(source, &mut result["capabilities"]);
        }
        if method == "models" {
            self.observe_session_models(source, bridge, &target, &result);
        }
        Ok(result)
    }

    fn model_lock(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.model_locks
            .lock()
            .expect("SDK model locks")
            .entry(key.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    fn models_cache_key_and_fp(&self, source: &str, target: &Value) -> (String, String) {
        let base = self
            .profiles
            .get(source)
            .map(crate::model_cache::profile_fingerprint)
            .unwrap_or_else(|| crate::model_cache::endpoint_fingerprint(source, None));
        if source == "opencode" {
            let cwd = target["cwd"].as_str().unwrap_or_default();
            (format!("opencode:{cwd}"), format!("{base}:{cwd}"))
        } else {
            (source.to_owned(), base)
        }
    }

    fn model_cache_file(&self, key: &str, source: &str) -> Option<PathBuf> {
        let dir = self.model_cache_dir.as_ref()?;
        if source == "opencode" {
            let digest = Sha256::digest(key.as_bytes());
            let mut suffix = String::with_capacity(16);
            for byte in &digest[..8] {
                use std::fmt::Write as _;
                let _ = write!(&mut suffix, "{byte:02x}");
            }
            Some(dir.join(format!("sdk-opencode-{suffix}.json")))
        } else {
            Some(dir.join(format!("sdk-{source}.json")))
        }
    }

    fn save_model_catalog(&self, key: &str, source: &str, fp: &str, value: &Value) {
        if !crate::model_cache::has_models(value) {
            return;
        }
        let now = crate::model_cache::now_ms();
        self.model_catalogs
            .lock()
            .expect("SDK model catalogs")
            .insert(key.to_owned(), (fp.to_owned(), now, value.clone()));
        if let Some(path) = self.model_cache_file(key, source) {
            let _ = crate::model_cache::save(&path, fp, value);
        }
    }

    fn spawn_model_refresh(
        self: &Arc<Self>,
        source: &str,
        key: String,
        fp: String,
        target: Value,
    ) {
        if self.shutdown.is_cancelled() {
            return;
        }
        {
            let mut last = self.model_refresh_at.lock().expect("SDK model refresh");
            if last
                .get(&key)
                .is_some_and(|at| at.elapsed() < MODEL_CACHE_TTL)
            {
                return;
            }
            last.insert(key.clone(), Instant::now());
        }
        let sdks = self.clone();
        let source = source.to_owned();
        tokio::spawn(async move {
            if sdks.shutdown.is_cancelled() {
                return;
            }
            let lock = sdks.model_lock(&key);
            let _guard = lock.lock().await;
            let Some(bridge) = sdks.providers.get(source.as_str()) else {
                return;
            };
            if let Ok(result) = dispatch!(
                bridge,
                bridge,
                bridge.call("models", target, json!({"refresh": true})).await
            ) {
                sdks.save_model_catalog(&key, &source, &fp, &result);
            }
        });
    }

    fn agy_sdk_catalog(cat: &crate::lifecycle::models::Catalog) -> Value {
        let models: Vec<_> = cat
            .models
            .iter()
            .map(|m| {
                json!({
                    "id": m.id,
                    "model": m.id,
                    "name": m.name,
                    "displayName": m.name,
                    "efforts": m.efforts,
                })
            })
            .collect();
        json!({
            "models": models,
            "data": models,
            "capabilities": crate::agy_sdk::capabilities(),
        })
    }

    fn kiro_sdk_catalog(cat: &crate::lifecycle::models::Catalog) -> Value {
        let mut list: Vec<Value> = cat.models.iter().map(crate::kiro_sdk::model_row).collect();
        if let Some(dm) = cat
            .default_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !list
                .iter()
                .any(|item| item["id"].as_str() == Some(dm) || item["name"].as_str() == Some(dm))
        {
            list.insert(
                0,
                json!({
                    "id": dm,
                    "name": dm,
                    "displayName": dm,
                    "efforts": [],
                    "supportedReasoningEfforts": [],
                }),
            );
        }
        json!({
            "models": list,
            "default_model": cat.default_model,
            "current_model": cat.default_model,
            "model": cat.default_model,
        })
    }

    fn observe_session_models(
        &self,
        source: &str,
        bridge: &Provider,
        target: &Value,
        result: &Value,
    ) {
        let (key, fp) = self.models_cache_key_and_fp(source, target);
        match (source, bridge) {
            ("kiro", Provider::Kiro(kb)) => {
                if let Some(live_val) = kb.live_models_catalog() {
                    self.save_model_catalog(&key, source, &fp, &live_val);
                }
            }
            ("claude" | "codebuddy" | "droid" | "grok" | "omp" | "opencode", _) => {
                self.save_model_catalog(&key, source, &fp, result);
            }
            _ => {}
        }
    }

    async fn cached_models(
        self: &Arc<Self>,
        source: &str,
        bridge: &Provider,
        target: &Value,
        input: &Value,
    ) -> Result<Value, String> {
        let refresh = input["refresh"] == true;
        let (key, fp) = self.models_cache_key_and_fp(source, target);
        if !refresh
            && source == "kiro"
            && let Provider::Kiro(kb) = bridge
            && let Some(live_val) = kb.live_models_catalog()
        {
            self.save_model_catalog(&key, source, &fp, &live_val);
            return Ok(live_val);
        }
        let lock = self.model_lock(&key);
        let _guard = lock.lock().await;
        if !refresh {
            let ttl_ms = MODEL_CACHE_TTL.as_millis() as u64;
            if let Some((saved_fp, updated_at, value)) = self
                .model_catalogs
                .lock()
                .expect("SDK model catalogs")
                .get(&key)
                .cloned()
                && saved_fp == fp
                && crate::model_cache::has_models(&value)
            {
                if crate::model_cache::now_ms().saturating_sub(updated_at) >= ttl_ms {
                    drop(_guard);
                    self.spawn_model_refresh(source, key, fp, target.clone());
                }
                return Ok(value);
            }
            if let Some(path) = self.model_cache_file(&key, source)
                && let Some((updated_at, value)) = crate::model_cache::load(&path, &fp)
                && crate::model_cache::has_models(&value)
            {
                self.model_catalogs
                    .lock()
                    .expect("SDK model catalogs")
                    .insert(key.clone(), (fp.clone(), updated_at, value.clone()));
                if crate::model_cache::now_ms().saturating_sub(updated_at) >= ttl_ms {
                    drop(_guard);
                    self.spawn_model_refresh(source, key, fp, target.clone());
                }
                return Ok(value);
            }
            if source == "agy"
                && let Some(service) = &self.lifecycle
                && let Ok(cat) = service
                    .models(crate::lifecycle::model::Source::Agy, false)
                    .await
                && !cat.models.is_empty()
            {
                let value = Self::agy_sdk_catalog(&cat);
                self.save_model_catalog(&key, source, &fp, &value);
                return Ok(value);
            }
            if source == "kiro"
                && let Some(service) = &self.lifecycle
                && let Ok(cat) = service
                    .models(crate::lifecycle::model::Source::Kiro, false)
                    .await
                && !cat.models.is_empty()
            {
                let value = Self::kiro_sdk_catalog(&cat);
                self.save_model_catalog(&key, source, &fp, &value);
                return Ok(value);
            }
        }
        self.model_refresh_at
            .lock()
            .expect("SDK model refresh")
            .insert(key.clone(), Instant::now());
        let result = dispatch!(
            bridge,
            bridge,
            bridge.call("models", target.clone(), input.clone()).await
        )?;
        self.save_model_catalog(&key, source, &fp, &result);
        if refresh
            && matches!(source, "agy" | "kiro")
            && let Some(service) = self.lifecycle.clone()
        {
            let lifecycle_source = if source == "agy" {
                crate::lifecycle::model::Source::Agy
            } else {
                crate::lifecycle::model::Source::Kiro
            };
            tokio::spawn(async move {
                let _ = service.models(lifecycle_source, true).await;
            });
        }
        Ok(result)
    }

    pub(crate) fn subscribe(
        &self,
        source: &str,
        key: &str,
    ) -> Result<(Value, crate::sdk_frames::Receiver), String> {
        let canonical = self.canonical_target(&json!({"source":source,"uid":key}));
        let key = canonical["uid"].as_str().unwrap_or(key);
        let bridge = self
            .providers
            .get(source)
            .ok_or_else(|| format!("此机器未配置 {source} SDK 模式"))?;
        dispatch!(
            bridge,
            bridge,
            bridge.subscribe(key).map(|(value, rx)| (value, rx.into()))
        )
    }
}

impl NativeSdks {
    pub(crate) fn begin_input(
        &self,
        target: &Value,
        operation: &str,
        draft: Value,
    ) -> Result<QueuedInput, String> {
        self.input_queue.begin(target, operation, draft)
    }

    pub(crate) fn input_receipt(input: &QueuedInput) -> Value {
        input_queue::Journal::receipt(input)
    }

    pub(crate) fn input_scope(target: &Value) -> String {
        input_queue::scope(target)
    }

    pub(crate) fn input_fallback(&self, target: &Value, error: &str) -> Value {
        json!({"seq":0,"type":"snapshot","raw":{"session_id":target["session_id"],"running":false,"items":[],"requests":[],"error":error,"input_queue":self.input_snapshot(target)}})
    }

    pub(crate) fn input_snapshot(&self, target: &Value) -> Value {
        self.input_queue.visible(&input_queue::scope(target))
    }

    pub(crate) fn input_events(&self, scope: &str) -> (u64, Value, broadcast::Receiver<Arc<str>>) {
        self.input_queue.subscribe(scope)
    }

    pub(crate) fn refresh_input_snapshot(
        &self,
        scope: &str,
        revision: &mut u64,
        cached: &mut Value,
    ) -> Value {
        if self.input_queue.revision() != *revision {
            let (next_rev, next_value) = self.input_queue.visible_with_revision(scope);
            *revision = next_rev;
            *cached = next_value;
        }
        cached.clone()
    }

    pub(crate) fn add_input_capabilities(source: &str, capabilities: &mut Value) {
        if !capabilities.is_object() {
            *capabilities = json!({});
        }
        capabilities["input_queue"] = json!(true);
        capabilities["queue_cancel"] = json!(true);
        capabilities["queue_retry"] = json!(true);
        if matches!(source, "kiro" | "droid" | "agy" | "omp") {
            capabilities["queue_steer"] = json!(true);
        }
    }

    pub(crate) fn with_inputs(
        &self,
        target: &Value,
        mut snapshot: Value,
        initial_inputs: Option<Value>,
    ) -> Value {
        if snapshot["type"] == "snapshot" {
            let raw = &mut snapshot["raw"];
            raw["input_queue"] = initial_inputs.unwrap_or_else(|| self.input_snapshot(target));
            // Agy can subscribe to an attached runtime without calling open.
            Self::add_input_capabilities(
                target["source"].as_str().unwrap_or_default(),
                &mut raw["capabilities"],
            );
        }
        snapshot
    }

    pub(crate) fn input_preparation_failed(
        &self,
        target: &Value,
        id: &str,
        error: String,
    ) -> Result<(), String> {
        self.input_queue
            .change(&input_queue::scope(target), id, |row| {
                if row.state == "preparing" {
                    row.state = "failed".into();
                    row.error = Some(error);
                }
                Ok(())
            })?;
        Ok(())
    }

    pub(crate) fn prepare_input(
        self: &Arc<Self>,
        target: &Value,
        id: &str,
        input: Value,
    ) -> Result<Value, String> {
        let row = self
            .input_queue
            .change(&input_queue::scope(target), id, |row| {
                if row.state == "preparing" {
                    row.input = Some(input);
                    row.state = "queued".into();
                    row.error = None;
                }
                Ok(())
            })?;
        if target["source"] == "kiro"
            && let Some(Provider::Kiro(bridge)) = self.providers.get("kiro")
        {
            bridge.cancel_model_retry(target["uid"].as_str().unwrap_or_default());
        }
        if row.operation == "turn" {
            self.queue_wake.notify_one();
        }
        Ok(Self::input_receipt(&row))
    }

    pub(crate) async fn input_action(
        self: &Arc<Self>,
        target: &Value,
        id: &str,
        action: &str,
        confirmed: bool,
        request: &str,
    ) -> Result<(Value, Option<Value>), String> {
        let key = input_queue::scope(target);
        if request.is_empty() {
            return Err("队列操作缺少稳定 request_id".into());
        }
        let mut duplicate = false;
        let row=self.input_queue.change(&key,id,|row| {
            if row.actions.contains_key(request) {duplicate=true;return Ok(())}
            if row.state=="cancelled" {
                row.actions.insert(request.into(),json!({"action":action,"state":"cancelled","attempts":row.attempts}));
                return Ok(())
            }
            if !matches!(row.state.as_str(),"queued"|"failed"|"unknown"|"preparing") {return Err("此输入已经交给原生运行，不能撤销或重新发送；停止任务须使用中断。".into())}
            if row.state=="unknown"&&!confirmed {return Err("请先核对原生会话并明确确认未知投递的重复风险。".into())}
            match action {
                "cancel"=>{row.state="cancelled".into();row.error=None;},
                "retry"=>{
                    if row.operation!="turn" {return Err("原生引导操作不能转成普通输入重试；请核对后移除记录，再明确发起新的引导。".into())}
                    row.delivery_id=crate::conversation::random_id().map_err(|error|error.message)?;
                    row.attempts+=1;row.state=if row.input.is_some(){"queued"}else{"preparing"}.into();row.error=None;row.result=None;row.consumption="unverified".into();row.stop_requested=false;
                },
                _=>return Err("未知队列操作".into()),
            }
            row.actions.insert(request.into(),json!({"action":action,"state":row.state,"attempts":row.attempts}));
            Ok(())
        })?;
        self.queue_wake.notify_one();
        let draft =
            (!duplicate && action == "retry" && row.input.is_none() && row.state == "preparing")
                .then(|| row.draft.clone());
        Ok((
            json!({"input_queue":self.input_snapshot(target),"receipt":Self::input_receipt(&row),"native_preserved":true,"duplicate":duplicate}),
            draft,
        ))
    }

    /// Claim the existing FIFO entry before handing it to native steering. The
    /// original prepared prompt and delivery ID survive retries and reloads.
    pub(crate) async fn steer_queued_input(
        self: &Arc<Self>,
        target: &Value,
        id: &str,
    ) -> Result<Value, String> {
        if !matches!(
            target["source"].as_str(),
            Some("kiro" | "droid" | "agy" | "omp")
        ) {
            return Err("此来源不支持将排队输入转为引导".into());
        }
        let _submission = self.submission(target, id).lock_owned().await;
        let mut claimed = false;
        let row = self
            .input_queue
            .change(&input_queue::scope(target), id, |row| {
                if row.operation == "steer" {
                    return Ok(());
                }
                if row.state != "queued" || row.input.is_none() {
                    return Err("此输入已不在待发送队列，不能改为引导。".into());
                }
                if target["source"] == "kiro"
                    && row.input.as_ref().is_some_and(|input| {
                        input["attachments"]
                            .as_array()
                            .is_some_and(|items| !items.is_empty())
                    })
                {
                    return Err("Kiro 原生引导只支持文字；附件请保留普通排队发送。".into());
                }
                let uid = target["uid"].as_str().unwrap_or_default();
                let native_key = target["agent"]
                    .as_str()
                    .filter(|agent| !agent.is_empty())
                    .map_or_else(|| uid.to_owned(), |agent| format!("{uid}:{agent}"));
                let (snapshot, _) = self.subscribe(
                    target["source"].as_str().unwrap_or_default(),
                    &native_key,
                )?;
                if snapshot["raw"]["running"] != true {
                    return Err("当前没有可引导的运行中任务；输入仍保留在普通队列。".into());
                }
                row.operation = "steer".into();
                claimed = true;
                Ok(())
            })?;
        if claimed {
            self.dispatch_input_control(target, id).await
        } else {
            Ok(Self::input_receipt(&row))
        }
    }

    /// Controls such as steer have their own operation identity and never enter
    /// the ordinary turn worker or become automatic FIFO input on recovery.
    pub(crate) async fn dispatch_input_control(
        self: &Arc<Self>,
        target: &Value,
        id: &str,
    ) -> Result<Value, String> {
        let key = input_queue::scope(target);
        let row = self.input_queue.change(&key, id, |row| {
            if row.state != "queued" {
                return Err("此原生操作已经处理或结果未确认，不会自动重发。".into());
            }
            row.state = "sending".into();
            Ok(())
        })?;
        let mut input = row.input.clone().ok_or("原生操作缺少已准备输入")?;
        input["request_id"] = json!(row.delivery_id);
        let result = self
            .provider_call(
                row.target["source"].as_str().unwrap_or_default(),
                &row.operation,
                row.target.clone(),
                input,
            )
            .await;
        let saved = self.input_queue.change(&key, id, |row| {
            match result {
                Ok(result) => {
                    row.result = Some(result);
                    row.state = "completed".into();
                }
                Err(error) if error == crate::agy_sdk::STEER_DEFERRED => {
                    if row.state != "cancelled" {
                        row.operation = "turn".into();
                        row.state = "queued".into();
                    }
                }
                Err(error) => {
                    let native_reject =
                        error.contains("code -32601") || error.contains("code -32602");
                    row.state = if native_reject
                        || (!uncertain(&error) && !error.contains("grok_sdk_native_error"))
                    {
                        "failed"
                    } else {
                        "unknown"
                    }
                    .into();
                    row.error = Some(error);
                }
            }
            Ok(())
        })?;
        if saved.operation == "turn" && saved.state == "queued" {
            self.queue_wake.notify_one();
        }
        Ok(Self::input_receipt(&saved))
    }

    pub(crate) fn input_stop_requested(
        &self,
        target: &Value,
        requested: bool,
    ) -> Result<(), String> {
        let key = input_queue::scope(target);
        if let Some(current) = self.input_queue.first_head(&key)
            && (current.state == "sending" || !current.runtime_state.is_empty())
        {
            self.input_queue.change(&key, &current.id, |row| {
                row.stop_requested = requested;
                Ok(())
            })?;
        }
        Ok(())
    }

    async fn provider_call(
        &self,
        source: &str,
        method: &str,
        target: Value,
        input: Value,
    ) -> Result<Value, String> {
        let target = self.canonical_target(&target);
        let mut _mode = if matches!(source, "kiro" | "droid" | "claude" | "omp") {
            Some(
                self.mode_lock(
                    source,
                    target["native_uid"]
                        .as_str()
                        .or_else(|| target["uid"].as_str())
                        .unwrap_or_default(),
                )
                .lock_owned()
                .await,
            )
        } else {
            None
        };
        self.guard_managed_cli(source, &target).await?;
        if self
            .stopped
            .lock()
            .expect("SDK stopped scopes")
            .contains(&input_queue::scope(&target))
        {
            return Err("SDK 会话已停止".into());
        }
        let provider = self
            .providers
            .get(source)
            .ok_or_else(|| format!("此机器未配置 {source} SDK 模式"))?;
        if source == "droid" && method == "turn" {
            // Confirm the Droid session is open under `_mode`, then release
            // the mode gate before awaiting Droid's JSON-RPC admission ACK so
            // explicit `stop` can kill a stdin-blocked child immediately.
            dispatch!(
                provider,
                bridge,
                bridge.call("open", target.clone(), json!({})).await
            )?;
            _mode = None;
        }
        dispatch!(provider, bridge, bridge.call(method, target, input).await)
    }

    async fn run_input_queue(self: Arc<Self>) {
        // Restore each UID and its subagents before delivering its queued work.
        // A slow or missing old host must not hold up unrelated new sessions.
        let mut bindings = BTreeMap::<String, Vec<Value>>::new();
        for target in self.bindings.lock().expect("SDK bindings").values() {
            if let Some(uid) = target["uid"].as_str() {
                bindings
                    .entry(uid.to_owned())
                    .or_default()
                    .push(target.clone());
            }
        }
        let mut restoring: BTreeSet<_> = bindings.keys().cloned().collect();
        let recovery = stream::iter(bindings).then(|(uid, targets)| async {
            self.reattach_bindings(targets).await;
            uid
        });
        tokio::pin!(recovery);
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(500));
        loop {
            tokio::select! {
                _ = self.shutdown.cancelled() => return,
                Some(uid) = recovery.next(), if !restoring.is_empty() => { restoring.remove(&uid); }
                _ = tick.tick() => {}
                _ = self.queue_wake.notified() => {}
            }
            if let Some(Provider::Kiro(bridge)) = self.providers.get("kiro") {
                for uid in bridge.retry_candidates() {
                    if restoring.contains(&uid) {
                        continue;
                    }
                    let Ok(guard) = self.kiro_mode_lock(&uid).try_lock_owned() else {
                        continue;
                    };
                    let target = json!({"source":"kiro","uid":uid});
                    let scope = input_queue::scope(&target);
                    if self
                        .stopped
                        .lock()
                        .expect("SDK stopped scopes")
                        .contains(&scope)
                    {
                        bridge.cancel_model_retry(&uid);
                        continue;
                    }
                    if let Some(input) = self.input_queue.first_head(&scope) {
                        // A fast failure can precede the original send receipt.
                        // Wait for confirmation; pending new input owns the next turn.
                        if input.state == "sending" {
                            continue;
                        }
                        if input.runtime_state != "observing"
                            || self.input_queue.has_queued_turn(&scope)
                        {
                            bridge.cancel_model_retry(&uid);
                            continue;
                        }
                    }
                    let bridge = bridge.clone();
                    tokio::spawn(async move {
                        let _guard = guard;
                        bridge.retry_model(&uid).await;
                    });
                }
            }
            for (key, target) in self.input_queue.runnable() {
                if target["uid"]
                    .as_str()
                    .is_some_and(|uid| restoring.contains(uid))
                    || !self.current_scope(&target)
                {
                    continue;
                }
                if !self
                    .queue_workers
                    .lock()
                    .expect("SDK queue workers")
                    .insert(key.clone())
                {
                    continue;
                }
                let sdks = self.clone();
                tokio::spawn(async move {
                    sdks.clone().work_inputs(&key, target).await;
                    sdks.queue_workers
                        .lock()
                        .expect("SDK queue workers")
                        .remove(&key);
                });
            }
        }
    }

    async fn work_inputs(self: Arc<Self>, key: &str, target: Value) {
        let source = target["source"].as_str().unwrap_or_default();
        let native_key = if target["agent"].as_str().unwrap_or_default().is_empty() {
            target["uid"].as_str().unwrap_or_default().to_owned()
        } else {
            format!(
                "{}:{}",
                target["uid"].as_str().unwrap_or_default(),
                target["agent"].as_str().unwrap_or_default()
            )
        };
        let Some(first) = self.input_queue.first_head(key) else {
            return;
        };
        if first.runtime_state == "recovering" {
            let Some(full) = self.input_queue.first(key) else {
                return;
            };
            let mut input = full.input.unwrap_or_else(|| json!({}));
            input["request_id"] = json!(full.delivery_id);
            let recovered = self
                .provider_call(source, "recover", target.clone(), input)
                .await;
            let ready = recovered.is_ok();
            let _ = self.input_queue.change(key, &full.id, |row| {
                match recovered {
                    Ok(result) => {
                        row.state = "completed".into();
                        row.runtime_state = "observing".into();
                        row.result = Some(result);
                        row.error = None;
                    }
                    Err(error) => {
                        row.runtime_state.clear();
                        row.runtime_error = Some(format!("SDK 宿主恢复失败：{error}"));
                        if row.state != "completed" {
                            row.state = "unknown".into();
                            row.error =
                                Some(format!("SDK 投递回执恢复失败：{error}；不会自动重发输入。"));
                        }
                    }
                }
                Ok(())
            });
            if !ready {
                return;
            }
        }
        // Observe a restored receipt on its original host generation. Opening
        // a new host here would erase the terminal state of the previous one.
        let observing_host = matches!(
            source,
            "kiro" | "claude" | "codebuddy" | "droid" | "omp" | "grok"
        ) && !first.runtime_state.is_empty();
        if !observing_host {
            let method = if source == "agy" {
                "observe_queue"
            } else {
                "open"
            };
            if let Err(error) = self
                .provider_call(source, method, target.clone(), json!({}))
                .await
            {
                let _ = self.input_queue.change(key, &first.id, |row| {
                    if row.state == "queued" {
                        row.state = "failed".into();
                        row.error = Some(error);
                    }
                    Ok(())
                });
                return;
            }
        }
        // This receiver is also the provider's active-work lease. It is retained
        // while waiting behind another turn, sending and observing the result.
        let Ok((initial, mut events)) = self.subscribe(source, &native_key) else {
            return;
        };
        let mut snapshot = Arc::new(initial);
        loop {
            if self.shutdown.is_cancelled() {
                return;
            }
            let Some(row) = self.input_queue.first_head(key) else {
                return;
            };
            if row.state != "queued" && row.runtime_state != "observing" {
                return;
            }
            let raw = &snapshot["raw"];
            if row.state == "queued" {
                let agy_fifo = source == "agy"
                    && raw["running"] == true
                    && row
                        .fifo_input
                        .as_ref()
                        .is_some_and(|input| crate::agy_sdk::fifo_ready(raw, input));
                let ready = source == "opencode"
                    || agy_fifo
                    || (raw["running"] != true
                        && raw["requests"].as_array().is_none_or(Vec::is_empty));
                if ready {
                    let sending = self.input_queue.change(key, &row.id, |entry| {
                        if entry.state != "queued" || entry.operation != "turn" {
                            return Err("SDK queue changed".into());
                        }
                        entry.state = "sending".into();
                        entry.error = None;
                        Ok(())
                    });
                    let Ok(sending) = sending else { continue };
                    let Some(mut input) = sending.input else {
                        let _ = self.input_queue.change(key, &sending.id, |entry| {
                            entry.state = "failed".into();
                            entry.error = Some("输入尚未完成准备，请明确重试。".into());
                            Ok(())
                        });
                        return;
                    };
                    input["request_id"] = json!(sending.delivery_id);
                    let method = if agy_fifo { "fifo_turn" } else { "turn" };
                    let result = self
                        .provider_call(source, method, target.clone(), input)
                        .await;
                    let saved = self.input_queue.change(key, &sending.id, |entry| {
                        if entry.state == "cancelled" {
                            return Ok(());
                        }
                        match result {
                            Ok(result) => {
                                entry.result = Some(result);
                                entry.state = "completed".into();
                                entry.runtime_state = "observing".into();
                            }
                            Err(error) if agy_fifo && error == crate::agy_sdk::FIFO_DEFERRED => {
                                entry.state = "queued".into();
                            }
                            Err(error) => {
                                entry.state = if uncertain(&error) {
                                    "unknown"
                                } else {
                                    "failed"
                                }
                                .into();
                                entry.error = Some(error);
                            }
                        }
                        Ok(())
                    });
                    if saved.is_err() {
                        return;
                    }
                    match self.subscribe(source, &native_key) {
                        Ok((current, receiver)) => {
                            snapshot = Arc::new(current);
                            events = receiver;
                        }
                        Err(_) => return,
                    }
                    continue;
                }
            } else {
                let observed = row.consumption == "observed" || observed_input(source, &row, raw);
                if observed && row.consumption != "observed" {
                    let _ = self.input_queue.change(key, &row.id, |entry| {
                        entry.consumption = "observed".into();
                        Ok(())
                    });
                }
                let expected_message_id = row.result_message_id.as_ref().unwrap_or(&Value::Null);
                let native_queued = source == "opencode"
                    && !observed
                    && raw["queue"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|entry| &entry["id"] == expected_message_id);
                let native_admitted = source == "opencode"
                    && !observed
                    && row
                        .result_message_id
                        .as_ref()
                        .and_then(Value::as_str)
                        .is_some_and(|message_id| {
                            raw["items"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .rev()
                                .any(|item| {
                                    item["native_admitted"] == true
                                        && item["native_id"] == message_id
                                })
                        });
                let done = if source == "opencode" {
                    observed
                        || native_queued
                        || native_admitted
                        || (raw["running"] != true
                            && raw.get("error").is_some_and(|error| {
                                !error.is_null() && error.as_str() != Some("")
                            }))
                } else {
                    (raw["running"] != true && !(source == "kiro" && raw["retry"].is_object()))
                        || (source == "agy" && observed && raw["foreground_idle"] == true)
                };
                if done {
                    let error = raw
                        .get("error")
                        .filter(|error| !error.is_null() && error.as_str() != Some(""));
                    let _ = self.input_queue.change(key, &row.id, |entry| {
                        entry.runtime_state.clear();
                        entry.runtime_error = error.map(|error| {
                            error
                                .as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| error.to_string())
                        });
                        if !observed {
                            if native_queued {
                                entry.consumption = "native_queued".into();
                            } else if native_admitted {
                                entry.consumption = "native_accepted".into();
                            }
                        }
                        Ok(())
                    });
                    continue;
                }
            }
            tokio::select! {
                _=self.shutdown.cancelled()=>return,
                _=tokio::time::sleep(std::time::Duration::from_millis(350))=>{},
                event=events.recv()=>match event {
                    Ok(crate::sdk_frames::Frame::Snapshot(frame))=>snapshot=frame,
                    Ok(crate::sdk_frames::Frame::Update(update))=>{
                        if update.apply(Arc::make_mut(&mut snapshot)).is_none() {
                            match self.subscribe(source,&native_key){Ok((current,receiver))=>{snapshot=Arc::new(current);events=receiver;},Err(_)=>return}
                        }
                    },
                    Ok(crate::sdk_frames::Frame::Wire(event))=>{if let Ok(value)=serde_json::from_str::<Value>(&event) && value["type"]=="snapshot"{snapshot=Arc::new(value);}},
                    Err(broadcast::error::RecvError::Lagged(_))=>{match self.subscribe(source,&native_key){Ok((current,receiver))=>{snapshot=Arc::new(current);events=receiver;},Err(_)=>return}},
                    Err(broadcast::error::RecvError::Closed)=>{
                        let _=self.input_queue.change(key,&row.id,|entry|{entry.runtime_state.clear();entry.runtime_error=Some("原生事件连接结束，运行状态未确认。".into());Ok(())});return;
                    }
                }
            }
        }
    }
}

fn uncertain(error: &str) -> bool {
    // An Agy model catalog failure happens before the input RPC, even if the
    // catalog query itself timed out or had a transport error.
    if error.starts_with("agy_sdk_model_unavailable:") {
        return false;
    }
    let error = error.to_ascii_lowercase();
    [
        "disconnect",
        "transport",
        "timeout",
        "shutdown",
        "no_result",
        "worker",
        "broken pipe",
        "unexpected eof",
        "unknown",
    ]
    .iter()
    .any(|term| error.contains(term))
}

fn observed_input(source: &str, row: &input_queue::InputHead, raw: &Value) -> bool {
    let message_id = row.result_message_id.as_ref().and_then(Value::as_str);
    raw["items"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .any(|item| {
            if item["role"] != "user" {
                return false;
            }
            match source {
                "agy" => {
                    item["request_id"] == row.delivery_id
                        && item["native"]["step_type"] == "user_input"
                        && item["native_id"].is_string()
                }
                "claude" => {
                    item["native_echo"] == true
                        && message_id.is_some_and(|id| item["native_id"] == id)
                }
                "codebuddy" | "droid" | "omp" => {
                    item["native_echo"] == true && item["request_id"] == row.delivery_id
                }
                "opencode" => {
                    item["delivery_state"] == "consumed"
                        && message_id.is_some_and(|id| item["native_id"] == id)
                }
                _ => false,
            }
        })
}
