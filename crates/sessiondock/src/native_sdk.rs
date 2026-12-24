//! Shared SDK dispatch and private creation receipts. Each provider owns its
//! native transport; this module never writes native session records.
#[path = "native_sdk_queue.rs"]
mod input_queue;
#[path = "native_sdk_resources.rs"]
pub(crate) mod resources;
#[path = "native_sdk_rewinds.rs"]
mod rewinds;
pub(crate) use input_queue::{Input as QueuedInput, REQUEST_CONFLICT};

use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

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

mod models;
mod worker;

const MAX_PERSISTED_RECEIPTS: usize = 256;
const PERSISTED_RECEIPT_RETENTION_SECS: i64 = 7 * 24 * 3600;

fn prune_persisted_receipts(rows: &mut BTreeMap<String, Value>) -> bool {
    let mut persisted: Vec<(i64, String)> = rows
        .iter()
        .filter(|(_, row)| row["sdk_persisted"] == true)
        .map(|(uid, row)| {
            let created = row["created"]
                .as_str()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map_or(i64::MAX, |dt| dt.timestamp());
            (created, uid.clone())
        })
        .collect();
    if persisted.len() <= MAX_PERSISTED_RECEIPTS {
        return false;
    }
    persisted.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let cutoff = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).timestamp()
        - PERSISTED_RECEIPT_RETENTION_SECS;
    let excess = persisted.len() - MAX_PERSISTED_RECEIPTS;
    let mut removed = false;
    for (created, uid) in persisted.into_iter().take(excess) {
        if created < cutoff {
            rows.remove(&uid);
            removed = true;
        }
    }
    removed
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
    model_locks: crate::sdk_common::WeakLocks,
    input_queue: input_queue::Journal,
    queue_workers: Mutex<BTreeSet<String>>,
    stopped: Mutex<crate::sdk_common::BoundedSet>,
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
            model_locks: crate::sdk_common::WeakLocks::default(),
            input_queue,
            queue_workers: Mutex::new(BTreeSet::new()),
            stopped: Mutex::new(crate::sdk_common::BoundedSet::new(4096)),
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

    pub(crate) async fn retire_agy(&self, uid: &str, sid: &str) -> Result<(), String> {
        let _mode = self.mode_lock("agy", uid).lock_owned().await;
        if let Some(Provider::Agy(bridge)) = self.providers.get("agy") {
            bridge.retire_closed(uid, sid).await?;
        }
        self.remember_binding(&json!({"source": "agy", "uid": uid}), false)?;
        Ok(())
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
        self.remove_receipt(target["uid"].as_str().unwrap_or_default())?;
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
        if let Some(mut next) = next {
            prune_persisted_receipts(&mut next);
            self.save(&next)?;
            *rows = next;
        }
        Ok(())
    }

    fn save(&self, rows: &BTreeMap<String, Value>) -> Result<(), String> {
        Self::save_rows(self.path.as_ref(), rows)
    }

    fn remove_receipt(&self, uid: &str) -> Result<(), String> {
        let mut rows = self.receipts.lock().expect("SDK receipts");
        if !rows.contains_key(uid) {
            return Ok(());
        }
        let mut next = rows.clone();
        next.remove(uid);
        self.save(&next)?;
        *rows = next;
        Ok(())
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
        let key = input_queue::scope(target);
        let unchanged = if active {
            rows.get(&key) == Some(target)
        } else {
            !rows.contains_key(&key)
        };
        if unchanged {
            return Ok(());
        }
        let mut next = rows.clone();
        if active {
            next.insert(key, target.clone());
        } else {
            next.remove(&key);
        }
        Self::save_rows(self.binding_path.as_ref(), &next)?;
        *rows = next;
        Ok(())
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
            if is_stopped && let Some(obj) = query_target.as_object_mut() {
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
                && (result["session_id"] != target["session_id"] || result["uid"] != target["uid"]))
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
            prune_persisted_receipts(&mut next);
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
            self.remove_receipt(target["uid"].as_str().unwrap_or_default())?;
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
