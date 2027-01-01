//! Codex SDK mode: JSON-RPC connections to provider-specific native listeners,
//! reusing the shared Codex daemon when it owns the requested thread/provider.
//! Contract: docs/codex-sdk.md.
//!
//! The daemon owns model context, turns and approvals; this module only
//! multiplexes it for browsers: it resumes a thread once per connection,
//! keeps the in-flight turn and open server requests for late joiners, fans
//! notifications out per thread and returns browser answers to the exact
//! request id it received. Persisted history stays in the native rollout and
//! is read by the ordinary history model. Transport handlers live in
//! `api::codex_sdk`; nothing here parses HTTP.

mod actions;
mod background;
mod capacity;
mod channel;
mod connection;
mod controls;
pub(crate) mod creation;
mod ledger;
mod live;
pub(crate) mod managed;
mod observation;
mod providers;
mod query;
mod queue;
mod receipts;
mod retention;
mod stopping;
mod tool_output;
pub(crate) mod usage;
pub(crate) mod websocket;

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;

use connection::Connection;
pub use connection::RpcError;
use live::LiveThread;

const MODEL_CACHE: Duration = Duration::from_secs(300);

/// Where the app-server lives and whether this node may start it.
#[derive(Clone)]
pub struct Endpoint {
    /// Unix socket, explicit WS URL, or stable Windows listener-record path.
    pub socket: PathBuf,
    /// `CODEX_HOME` for native daemon/provider startup; `None` never starts.
    pub autostart_home: Option<PathBuf>,
    /// The socket was named by `SESSIONDOCK_CODEX_APP_SERVER`.
    pub explicit: bool,
    pub provider: Option<String>,
    pub launcher: Option<crate::lifecycle::launcher::CliProfile>,
    pub host_state: PathBuf,
}

/// How a SessionDock-launched Codex TUI joins the shared daemon (`codex
/// --remote …`), so a terminal and the SDK view drive one live thread
/// instead of two runtimes fighting over the rollout's writer lock.
#[derive(Clone)]
pub struct TuiRemote {
    /// Value of `--remote`: `unix://` (the default control socket of the
    /// TUI's own `CODEX_HOME`), `unix://<path>`, or an explicit WS URL.
    /// Managed Windows records resolve their current URL immediately at launch.
    pub arg: String,
    pub socket: PathBuf,
    /// `CODEX_HOME` the daemon is started in; `None` never starts one.
    pub home: Option<PathBuf>,
    pub launcher: Option<crate::lifecycle::launcher::CliProfile>,
    pub host_state: PathBuf,
}

impl TuiRemote {
    /// Make the daemon reachable before a launch: connect, else start it once
    /// (`codex app-server daemon start`, idempotent) and wait for the socket.
    /// Blocking and bounded. Unix keeps the legacy fallback on failure;
    /// authenticated WS/managed endpoints fail the launch instead. A TUI given `--remote` does not start the daemon
    /// itself and exits with a connection error when none runs.
    pub fn ensure(&self, codex: &std::path::Path) -> bool {
        if managed::is_managed(&self.socket) {
            let provider = self
                .socket
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(|s| s.strip_suffix(".listener.json"))
                .and_then(providers::decode_provider);
            let endpoint = Endpoint {
                socket: self.socket.clone(),
                autostart_home: self.home.clone(),
                explicit: false,
                provider,
                host_state: self.host_state.clone(),
                launcher: self.launcher.clone().or_else(|| {
                    Some(crate::lifecycle::launcher::CliProfile {
                        id: "codex-listener".into(),
                        source: crate::lifecycle::model::Source::Codex,
                        executable: codex.to_owned(),
                        args: vec![],
                        new_args: vec![],
                        resume_args: vec![],
                        env: Default::default(),
                        env_remove: vec![],
                    })
                }),
            };
            return managed::ensure(&endpoint).is_ok();
        }
        if websocket::is_websocket(&self.socket) {
            return websocket::reachable(&self.arg);
        }
        #[cfg(unix)]
        {
            let endpoint = Endpoint {
                socket: self.socket.clone(),
                autostart_home: self.home.clone(),
                explicit: self.home.is_none(),
                provider: None,
                launcher: self.launcher.clone(),
                host_state: self.host_state.clone(),
            };
            let _ = codex;
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .is_ok_and(|runtime| runtime.block_on(connection::connect(&endpoint)).is_ok())
        }
        #[cfg(not(unix))]
        {
            let _ = codex;
            false
        }
    }
}

impl Endpoint {
    /// `SESSIONDOCK_CODEX_APP_SERVER` wins (`off` disables the mode, any other
    /// value is an explicit endpoint that is never auto-started); otherwise
    /// use the native Unix control socket or a managed Windows provider record.
    pub fn from_config(
        explicit: Option<&str>,
        codex_root: Option<&std::path::Path>,
        state_dir: Option<&std::path::Path>,
    ) -> Option<Self> {
        if let Some(value) = explicit.filter(|value| value.starts_with("ws://")) {
            websocket::request(value).ok()?;
            return Some(Self {
                socket: PathBuf::from(value),
                autostart_home: None,
                explicit: true,
                provider: None,
                launcher: None,
                host_state: crate::sdk_common::host::state_dir(state_dir),
            });
        }
        if cfg!(windows) && explicit.is_none() {
            let home = codex_root?.parent()?.to_path_buf();
            return Some(Self {
                socket: home.join("sd-providers").join("6f70656e6169.listener.json"),
                autostart_home: Some(home),
                explicit: false,
                provider: Some("openai".into()),
                launcher: None,
                host_state: crate::sdk_common::host::state_dir(state_dir),
            });
        }
        if !cfg!(unix) {
            return None;
        }
        match explicit {
            Some("off") => None,
            Some(value) => Some(Self {
                socket: PathBuf::from(value.strip_prefix("unix://").unwrap_or(value)),
                autostart_home: None,
                explicit: true,
                provider: None,
                launcher: None,
                host_state: crate::sdk_common::host::state_dir(state_dir),
            }),
            None => {
                let home = codex_root?.parent()?.to_path_buf();
                Some(Self {
                    socket: home
                        .join("app-server-control")
                        .join("app-server-control.sock"),
                    autostart_home: Some(home),
                    explicit: false,
                    provider: None,
                    launcher: None,
                    host_state: crate::sdk_common::host::state_dir(state_dir),
                })
            }
        }
    }
}

impl Endpoint {
    pub fn with_launcher(mut self, config: Option<&crate::lifecycle::launcher::Config>) -> Self {
        self.launcher = config
            .and_then(|config| {
                config
                    .profiles
                    .iter()
                    .find(|profile| profile.source == crate::lifecycle::model::Source::Codex)
            })
            .cloned();
        self
    }

    /// The TUI's view of this endpoint. A default endpoint applies only when
    /// it is the `CODEX_HOME` the CLI itself resolves (`$CODEX_HOME`, else
    /// `~/.codex`): `--remote unix://` finds its socket there, so a different
    /// configured sessions root (an isolated or test home) must not be joined.
    pub fn tui_remote(&self) -> Option<TuiRemote> {
        if self.explicit {
            return Some(TuiRemote {
                arg: websocket::remote_arg(&self.socket),
                socket: self.socket.clone(),
                home: None,
                launcher: self.launcher.clone(),
                host_state: self.host_state.clone(),
            });
        }
        let home = self.autostart_home.as_ref()?;
        if managed::is_managed(&self.socket) {
            return Some(TuiRemote {
                arg: String::new(),
                socket: self.socket.clone(),
                home: Some(home.clone()),
                launcher: self.launcher.clone(),
                host_state: self.host_state.clone(),
            });
        }
        let own = std::env::var_os("CODEX_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".codex")))?;
        let same = match (home.canonicalize(), own.canonicalize()) {
            (Ok(left), Ok(right)) => left == right,
            _ => home == &own,
        };
        same.then(|| TuiRemote {
            arg: "unix://".to_string(),
            socket: self.socket.clone(),
            home: Some(home.clone()),
            launcher: self.launcher.clone(),
            host_state: self.host_state.clone(),
        })
    }
}

pub struct CodexSdk {
    inner: Arc<Inner>,
}

type CreateReceipt = watch::Receiver<Option<Result<Value, RpcError>>>;
type AccountRead = Result<(Value, String), RpcError>;

pub(crate) struct Inner {
    endpoint: Endpoint,
    host_state: PathBuf,
    channels: tokio::sync::Mutex<HashMap<PathBuf, std::sync::Weak<Connection>>>,
    connection: tokio::sync::Mutex<Option<Arc<Connection>>>,
    providers: tokio::sync::Mutex<HashMap<String, Arc<Connection>>>,
    routes: Mutex<crate::sdk_common::BoundedMap<String>>,
    threads: Mutex<HashMap<String, Arc<LiveThread>>>,
    stopped: Mutex<crate::sdk_common::BoundedSet>,
    models: Mutex<HashMap<u64, (Instant, Value)>>,
    model_cache_path: Option<PathBuf>,
    model_refresh: Arc<tokio::sync::Mutex<Option<Instant>>>,
    account_read: tokio::sync::Mutex<Option<(Instant, AccountRead)>>,
    creates: Mutex<HashMap<String, CreateReceipt>>,
    receipts: receipts::Receipts,
    creations: creation::Creations,
    metadata: Option<Arc<crate::metadata::MetadataStore>>,
    retention: retention::Retention,
    observation: tokio::sync::Mutex<observation::Sample>,
    shutdown: CancellationToken,
    queue: queue::Queue,
}

/// What a page receives when it attaches to a thread.
pub struct Attached {
    pub snapshot: Value,
    pub events: broadcast::Receiver<Arc<str>>,
    pub guard: SubscriberGuard,
}

/// Counts attached pages without changing native runtime ownership.
pub struct SubscriberGuard {
    thread: Arc<LiveThread>,
}

impl Drop for SubscriberGuard {
    fn drop(&mut self) {
        self.thread.detach();
    }
}

impl CodexSdk {
    /// A live subscription proves this exact thread belongs to our shared
    /// daemon. A terminal joining the same socket adds a client, not a writer.
    pub async fn shares_thread(&self, thread_id: &str) -> bool {
        self.loaded_threads().await.iter().any(|id| id == thread_id)
    }

    /// Hand a managed terminal the exact listener selected for this identity.
    pub async fn launch_socket(&self, thread_id: Option<&str>) -> Result<PathBuf, RpcError> {
        if self.inner.endpoint.explicit {
            return Ok(self.inner.endpoint.socket.clone());
        }
        let connection = match thread_id {
            Some(id) => self.inner.thread_connection(id).await?,
            None => self.inner.provider_connection("openai", true).await?,
        };
        Ok(connection.socket.clone())
    }

    /// Threads actually loaded on this bridge's current live connection.
    /// Selecting an SDK view or a failed resume is not ownership evidence.
    pub async fn loaded_threads(&self) -> Vec<String> {
        let generations: HashSet<_> = self
            .inner
            .connected()
            .await
            .iter()
            .map(|c| c.generation())
            .collect();
        self.inner
            .threads
            .lock()
            .expect("threads")
            .iter()
            .filter(|(_, thread)| thread.loaded_on().is_some_and(|g| generations.contains(&g)))
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub fn new(
        endpoint: Endpoint,
        shutdown: CancellationToken,
        state_dir: Option<PathBuf>,
        metadata: Option<Arc<crate::metadata::MetadataStore>>,
    ) -> std::io::Result<Arc<Self>> {
        let model_cache_path = state_dir
            .as_ref()
            .map(|dir| dir.join("models/codex-sdk.json"));
        let queue = queue::Queue::open(state_dir.clone())?;
        let receipts = receipts::Receipts::open(state_dir.clone())?;
        let retention = retention::Retention::open(state_dir.clone(), &endpoint.socket)?;
        let creations = creation::Creations::open(&endpoint.host_state)?;
        let sdk = Arc::new(Self {
            inner: Arc::new(Inner {
                host_state: crate::sdk_common::host::state_dir(state_dir.as_deref()),
                endpoint,
                queue,
                channels: tokio::sync::Mutex::new(HashMap::new()),
                connection: tokio::sync::Mutex::new(None),
                providers: tokio::sync::Mutex::new(HashMap::new()),
                routes: Mutex::new(crate::sdk_common::BoundedMap::new(2048)),
                threads: Mutex::new(HashMap::new()),
                stopped: Mutex::new(crate::sdk_common::BoundedSet::new(4096)),
                models: Mutex::new(HashMap::new()),
                model_cache_path,
                model_refresh: Arc::new(tokio::sync::Mutex::new(None)),
                account_read: tokio::sync::Mutex::new(None),
                creates: Mutex::new(HashMap::new()),
                receipts,
                creations,
                metadata,
                retention,
                observation: tokio::sync::Mutex::new(observation::Sample::default()),
                shutdown,
            }),
        });
        let inner = sdk.inner.clone();
        tokio::spawn(async move { inner.restore_subscriptions().await });
        let inner = sdk.inner.clone();
        tokio::spawn(async move { inner.run_queue().await });
        let inner = sdk.inner.clone();
        tokio::spawn(async move { inner.run_capacity_retries().await });
        let inner = sdk.inner.clone();
        tokio::spawn(async move { inner.watch_background().await });
        let recovering = sdk.clone();
        tokio::spawn(async move {
            for (id, attempt) in recovering.inner.creations.pending() {
                let sdk = recovering.clone();
                tokio::spawn(async move {
                    let _ = sdk
                        .create_attributed(&id, attempt.params, attempt.context)
                        .await;
                });
            }
        });
        Ok(sdk)
    }

    pub(crate) async fn create_attributed(
        &self,
        request_id: &str,
        params: Value,
        context: Option<creation::Context>,
    ) -> Result<Value, RpcError> {
        if let Some(result) = self.inner.receipts.completed(request_id) {
            if self.inner.creations.pending().contains_key(request_id) {
                self.inner.creations.finish(request_id)?;
            }
            return Ok(result);
        }
        let mut result = {
            let mut creates = self.inner.creates.lock().expect("creates");
            creates
                .entry(request_id.to_owned())
                .or_insert_with(|| {
                    let (send, receive) = watch::channel(None);
                    let inner = self.inner.clone();
                    let request_id = request_id.to_owned();
                    tokio::spawn(async move {
                        let result = inner.start(&request_id, params, context).await;
                        send.send_replace(Some(result));
                    });
                    receive
                })
                .clone()
        };
        result
            .wait_for(Option::is_some)
            .await
            .map_err(|_| RpcError::Disconnected)?;
        let completed = result.borrow().as_ref().expect("completed create").clone();
        if matches!(
            completed,
            Err(RpcError::Unavailable(_) | RpcError::Remote { .. })
        ) {
            let mut creates = self.inner.creates.lock().expect("creates");
            if creates
                .get(request_id)
                .is_some_and(|current| current.same_channel(&result))
            {
                creates.remove(request_id);
            }
        }
        completed
    }

    /// Start receipts only, never invented native files or history. A native
    /// rollout takes over this identity as soon as the daemon writes it.
    /// Creation receipts bridge the interval between first native write and
    /// inventory discovery without dropping the running session from /live.
    pub fn live_session_uids(&self, loaded: &[String]) -> Vec<String> {
        self.inner.receipts.live_uids(loaded)
    }

    pub fn pending(&self) -> Result<Vec<Value>, RpcError> {
        self.inner.receipts.pending()
    }

    pub fn pending_thread(&self, uid: &str) -> Option<String> {
        self.inner.receipts.thread(uid)
    }

    pub fn pending_session(&self, uid: &str) -> Option<Value> {
        self.inner.receipts.session(uid)
    }

    pub async fn discard(&self, uid: &str) -> Result<(), RpcError> {
        let Some(id) = self.pending_thread(uid) else {
            return Ok(());
        };
        // An unused thread may have unloaded before a service restart. Cleanup
        // must not resolve its provider by reading a rollout that never existed.
        self.stop_thread(&id).await?;
        self.inner.receipts.discard(uid)?;
        Ok(())
    }

    /// Resume `thread_id` on the shared connection (once per connection) and
    /// return the thread metadata the daemon reported.
    pub async fn open(&self, thread_id: &str) -> Result<Value, RpcError> {
        let thread = self.inner.ensure(thread_id).await?;
        self.inner
            .stopped
            .lock()
            .expect("stopped")
            .remove(thread_id);
        self.inner.refresh_background(&thread).await;
        Ok(thread.summary())
    }

    /// Snapshot plus the event stream from the same instant: no gap, no
    /// duplicate between the two.
    pub async fn attach(&self, thread_id: &str, preview: bool) -> Result<Attached, RpcError> {
        let thread = self.inner.ensure(thread_id).await?;
        self.inner.refresh_background(&thread).await;
        Ok(Self::observe(thread, preview))
    }

    pub async fn attach_existing(
        &self,
        thread_id: &str,
        preview: bool,
    ) -> Result<Attached, RpcError> {
        let stopped = self
            .inner
            .stopped
            .lock()
            .expect("stopped")
            .contains(thread_id);
        if stopped || !self.loaded_threads().await.iter().any(|id| id == thread_id) {
            return Err(RpcError::Unavailable("原生线程当前未连接".into()));
        }
        let thread = self
            .inner
            .threads
            .lock()
            .expect("threads")
            .get(thread_id)
            .cloned()
            .ok_or_else(|| RpcError::Unavailable("原生线程当前未连接".into()))?;
        self.inner.refresh_background(&thread).await;
        Ok(Self::observe(thread, preview))
    }

    fn observe(thread: Arc<LiveThread>, preview: bool) -> Attached {
        let (snapshot, events) = thread.attach(preview);
        Attached {
            snapshot,
            events,
            guard: SubscriberGuard { thread },
        }
    }

    pub async fn interrupt(&self, thread_id: &str) -> Result<Value, RpcError> {
        let lock = self.inner.queue.lock(thread_id);
        let _dispatch = lock.lock().await;
        let thread = self.inner.ensure(thread_id).await?;
        let cancelled = thread.cancel_capacity_retry();
        let Some(turn_id) = thread.active_turn() else {
            if cancelled {
                return Ok(json!({"retry_cancelled":true}));
            }
            return Err(RpcError::NoActiveTurn);
        };
        let connection = self.inner.thread_connection(thread_id).await?;
        connection
            .request(
                "turn/interrupt",
                json!({"threadId": thread_id, "turnId": turn_id}),
            )
            .await?;
        Ok(json!({"turn_id": turn_id}))
    }

    /// Answer one open server request of this thread with the browser's
    /// result. The key must still be open on the current connection.
    pub async fn respond(&self, thread_id: &str, key: &str, result: Value) -> Result<(), RpcError> {
        let thread = self.inner.ensure(thread_id).await?;
        let connection = self.inner.thread_connection(thread_id).await?;
        let id = thread
            .request_id(key, connection.generation())
            .ok_or(RpcError::UnknownRequest)?;
        connection.reply(id, result)
    }

    /// `account/rateLimits/read`: the 5 h / weekly windows, credits and the
    /// earned reset cards. Account-wide, so it needs no thread.
    pub async fn rate_limits(&self, share_in_flight: bool) -> AccountRead {
        let requested = Instant::now();
        crate::log::phase("codex_account_lock");
        let mut cached = self.inner.account_read.lock().await;
        if let Some((completed, result)) = cached.as_ref()
            && share_in_flight
            && *completed >= requested
        {
            return result.clone();
        }
        let captured =
            chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).to_rfc3339();
        let result = async {
            crate::log::phase("codex_account_connection");
            let connection = self.inner.connection().await?;
            let value = connection
                .request("account/rateLimits/read", json!({}))
                .await?;
            Ok((value, captured))
        }
        .await;
        // All pages notified by the same account event share success or failure.
        // A later explicit read starts a new query; this is not a TTL cache.
        *cached = Some((Instant::now(), result.clone()));
        result
    }

    /// `account/rateLimitResetCredit/consume` for one chosen card. The caller's
    /// `idempotency_key` makes a retried redemption of the same attempt safe.
    pub async fn consume_reset(
        &self,
        credit_id: Option<&str>,
        idempotency_key: &str,
    ) -> Result<Value, RpcError> {
        let connection = self.inner.connection().await?;
        let mut params = json!({"idempotencyKey": idempotency_key});
        if let Some(id) = credit_id.filter(|id| !id.is_empty()) {
            params["creditId"] = json!(id);
        }
        connection
            .request("account/rateLimitResetCredit/consume", params)
            .await
    }

    pub async fn models(&self, thread_id: Option<&str>, refresh: bool) -> Result<Value, RpcError> {
        let bin = self
            .inner
            .endpoint
            .launcher
            .as_ref()
            .map(|p| p.executable.as_path())
            .unwrap_or(std::path::Path::new("codex"));
        let fp = crate::model_cache::endpoint_fingerprint(
            &format!(
                "{}:{}",
                self.inner.endpoint.socket.display(),
                self.inner.endpoint.explicit
            ),
            Some(bin),
        );
        if thread_id.is_none() && !refresh {
            let live_gen = self
                .inner
                .providers
                .lock()
                .await
                .get("openai")
                .map(|c| c.generation())
                .or_else(|| {
                    self.inner
                        .connection
                        .try_lock()
                        .ok()
                        .and_then(|g| g.as_ref().map(|c| c.generation()))
                });
            if let Some(generation) = live_gen
                && let Some((at, value)) = self
                    .inner
                    .models
                    .lock()
                    .expect("models")
                    .get(&generation)
                    .cloned()
                && at.elapsed() < MODEL_CACHE
            {
                return Ok(value);
            }
            if let Some(path) = &self.inner.model_cache_path
                && let Some((updated_at, value)) = crate::model_cache::load(path, &fp)
                && crate::model_cache::has_models(&value)
            {
                if Duration::from_millis(crate::model_cache::now_ms().saturating_sub(updated_at))
                    >= MODEL_CACHE
                    && let Ok(mut refresh_guard) = self.inner.model_refresh.clone().try_lock_owned()
                    && refresh_guard.is_none_or(|at| at.elapsed() >= MODEL_CACHE)
                {
                    // All dialogs share one attempt per cache window, including failures.
                    *refresh_guard = Some(Instant::now());
                    let inner = self.inner.clone();
                    tokio::spawn(async move {
                        let _guard = refresh_guard;
                        if let Ok(connection) = inner.provider_connection("openai", false).await {
                            let _ = inner.fetch_models(connection, true, Some(&fp)).await;
                        }
                    });
                }
                return Ok(value);
            }
        }
        if let Some(id) = thread_id {
            let connection = self.inner.thread_connection(id).await?;
            let is_default_provider = self
                .inner
                .providers
                .lock()
                .await
                .get("openai")
                .is_some_and(|c| c.generation() == connection.generation())
                || self
                    .inner
                    .connection
                    .try_lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|c| c.generation()))
                    == Some(connection.generation());
            let disk_fp = is_default_provider.then_some(fp.as_str());
            return self.inner.fetch_models(connection, refresh, disk_fp).await;
        }
        let mut refresh_guard = self.inner.model_refresh.lock().await;
        *refresh_guard = Some(Instant::now());
        let connection = self.inner.provider_connection("openai", true).await?;
        self.inner
            .fetch_models(connection, refresh, Some(&fp))
            .await
    }
}

impl Inner {
    async fn fetch_models(
        &self,
        connection: Arc<Connection>,
        refresh: bool,
        fingerprint: Option<&str>,
    ) -> Result<Value, RpcError> {
        if !refresh
            && let Some((at, value)) = self
                .models
                .lock()
                .expect("models")
                .get(&connection.generation())
                .cloned()
            && at.elapsed() < MODEL_CACHE
        {
            return Ok(value);
        }
        let value = connection.request("model/list", json!({})).await?;
        if !crate::model_cache::has_models(&value) {
            return Ok(value);
        }
        let mut cache = self.models.lock().expect("models");
        cache.retain(|_, (at, _)| at.elapsed() < MODEL_CACHE);
        cache.insert(connection.generation(), (Instant::now(), value.clone()));
        drop(cache);
        if let (Some(path), Some(fingerprint)) = (&self.model_cache_path, fingerprint) {
            let _ = crate::model_cache::save(path, fingerprint, &value);
        }
        Ok(value)
    }

    async fn start(
        self: &Arc<Self>,
        request_id: &str,
        mut params: Value,
        context: Option<creation::Context>,
    ) -> Result<Value, RpcError> {
        let attempt = self.creations.begin(request_id, params, context)?;
        params = attempt.params;
        let provider = params["modelProvider"]
            .as_str()
            .filter(|p| !p.is_empty())
            .unwrap_or("openai")
            .to_owned();
        params["modelProvider"] = json!(provider);
        let connection = match self.provider_connection(&provider, true).await {
            Ok(connection) => connection,
            Err(error) => {
                if attempt.binding.is_none() {
                    self.creations.finish(request_id)?;
                }
                return Err(error);
            }
        };
        if let Some(result) = self.receipts.completed(request_id) {
            self.creations.finish(request_id)?;
            return Ok(result);
        }
        let result = connection.start_request(self, request_id, params).await;
        if matches!(result, Err(RpcError::Disconnected)) && !self.shutdown.is_cancelled() {
            // Resume the hosted reader, never replay thread/start on a new channel.
            let _ = self.provider_connection(&provider, true).await;
        }
        self.receipts
            .completed(request_id)
            .map(Ok)
            .unwrap_or(result)
    }

    fn adopt_result(
        &self,
        generation: u64,
        result: Value,
        request_id: Option<&str>,
    ) -> Result<Value, RpcError> {
        let id = result["thread"]["id"]
            .as_str()
            .ok_or(RpcError::Disconnected)?;
        let thread = {
            let mut threads = self.threads.lock().expect("threads");
            threads
                .entry(id.to_owned())
                .or_insert_with(|| LiveThread::new(id))
                .clone()
        };
        self.retention.set(id, true)?;
        thread.loaded(generation, result.clone());
        if let Some(path) = result["thread"]["path"].as_str() {
            let uid = crate::sessions::uid_for("codex", std::path::Path::new(path));
            let created = chrono::DateTime::from_timestamp(
                result["thread"]["createdAt"].as_i64().unwrap_or(0),
                0,
            )
            .unwrap_or_default()
            .to_rfc3339();
            let row = json!({"uid":uid,"source":"codex","sid":id,"title":"新建 Codex 会话",
                "cwd":result["thread"]["cwd"],"path":path,"created":created,"updated":created,
                "model":result["model"],"size":0,"agent_items":[],"sdk_pending":true});
            self.receipts.insert(request_id, result.clone(), row)?;
        }
        Ok(result)
    }

    async fn connection(self: &Arc<Self>) -> Result<Arc<Connection>, RpcError> {
        self.provider_connection("openai", true).await
    }

    async fn connection_mode(
        self: &Arc<Self>,
        autostart: bool,
    ) -> Result<Arc<Connection>, RpcError> {
        let mut slot = self.connection.lock().await;
        if let Some(connection) = slot.as_ref()
            && !connection.is_closed()
        {
            return Ok(connection.clone());
        }
        let generation = providers::next_generation();
        let mut endpoint = self.endpoint.clone();
        if !autostart {
            endpoint.autostart_home = None;
        }
        let connection = Connection::open(self.clone(), &endpoint, generation).await?;
        *slot = Some(connection.clone());
        Ok(connection)
    }

    async fn ensure(self: &Arc<Self>, thread_id: &str) -> Result<Arc<LiveThread>, RpcError> {
        let connection = self.thread_connection(thread_id).await?;
        self.ensure_on(&connection, thread_id).await
    }

    async fn ensure_on(
        self: &Arc<Self>,
        connection: &Arc<Connection>,
        thread_id: &str,
    ) -> Result<Arc<LiveThread>, RpcError> {
        let thread = {
            let mut threads = self.threads.lock().expect("threads");
            threads
                .entry(thread_id.to_string())
                .or_insert_with(|| LiveThread::new(thread_id))
                .clone()
        };
        let lock = thread.clone();
        let _resume = lock.resume_lock.lock().await;
        let already_loaded = {
            let threads = self.threads.lock().expect("threads");
            if !threads
                .get(thread_id)
                .is_some_and(|current| Arc::ptr_eq(current, &thread))
            {
                return Err(RpcError::Unavailable("原生线程在恢复期间已关闭".into()));
            }
            let loaded = thread.loaded_on() == Some(connection.generation());
            if loaded {
                self.retention.set(thread_id, true)?;
            }
            loaded
        };
        if already_loaded {
            self.recover_active_turn(connection, &thread).await?;
            return Ok(thread);
        }
        // The daemon's current defaults can differ from the settings saved
        // with this thread, especially for exec history moved to another node.
        let result = async {
            let native = connection
                .request(
                    "thread/read",
                    json!({"threadId": thread_id, "includeTurns": false}),
                )
                .await?;
            // A hosted socket survives the web service. An empty native thread
            // is readable but cannot resume from a rollout that does not exist.
            // Reuse only this exact channel's acknowledged subscription, with
            // retained intent and fresh native loaded status; never infer it
            // from a creation receipt or loaded/list membership alone.
            if self.retention.ids().contains(thread_id)
                && native["thread"]["id"] == thread_id
                && matches!(
                    native["thread"]["status"]["type"].as_str(),
                    Some("idle" | "active" | "systemError")
                )
                && native["thread"]["path"]
                    .as_str()
                    .is_some_and(|path| !std::path::Path::new(path).is_file())
                && let Some(mut retained) = connection.subscription(thread_id)
            {
                for field in ["model", "modelProvider", "reasoningEffort", "cwd"] {
                    if let Some(value) = native["thread"].get(field) {
                        retained[field] = value.clone();
                    }
                }
                retained["thread"] = native["thread"].clone();
                return Ok(retained);
            }
            let mut params = json!({"threadId": thread_id, "excludeTurns": true});
            if let Some(provider) = native["thread"]["modelProvider"]
                .as_str()
                .filter(|provider| !provider.is_empty())
            {
                params["modelProvider"] = json!(provider);
            }
            if let Some(model) = native["thread"]["model"].as_str().filter(|s| !s.is_empty()) {
                params["model"] = json!(model);
            }
            if let Some(effort) = native["thread"]["reasoningEffort"]
                .as_str()
                .filter(|s| !s.is_empty())
            {
                params["config"] = json!({"model_reasoning_effort":effort});
            }
            connection.request("thread/resume", params).await
        }
        .await;
        match result {
            Ok(result) => {
                if let Some(path) = result["thread"]["path"].as_str() {
                    let path = PathBuf::from(path);
                    if let Ok(Some(usage)) =
                        tokio::task::spawn_blocking(move || usage::latest(&path)).await
                    {
                        thread.seed_usage(usage);
                    }
                }
                {
                    // A close notification can follow the resume reply in the
                    // same output batch, while usage loading is still pending.
                    // Never let that older continuation retain a removed thread.
                    let threads = self.threads.lock().expect("threads");
                    if !threads
                        .get(thread_id)
                        .is_some_and(|current| Arc::ptr_eq(current, &thread))
                    {
                        return Err(RpcError::Unavailable("原生线程在恢复期间已关闭".into()));
                    }
                    self.retention.set(thread_id, true)?;
                    thread.loaded(connection.generation(), result);
                }
                self.recover_active_turn(connection, &thread).await?;
                self.recover_receipts(connection, &thread).await?;
                self.queue_event(&thread);
                connection.restore_requests(self, thread_id);
                Ok(thread)
            }
            Err(error) => {
                let mut threads = self.threads.lock().expect("threads");
                if threads
                    .get(thread_id)
                    .is_some_and(|current| Arc::ptr_eq(current, &thread))
                    && thread.loaded_on().is_none()
                {
                    threads.remove(thread_id);
                }
                Err(error)
            }
        }
    }

    async fn recover_receipts(
        &self,
        connection: &Arc<Connection>,
        thread: &LiveThread,
    ) -> Result<(), RpcError> {
        // The native process can consume an input while this service is down,
        // including in a turn that has already finished by the time we resume.
        let accepted = self.queue.accepted(thread.id());
        let mut turns: std::collections::HashSet<&str> = accepted
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| row["turn_id"].as_str())
            .collect();
        let visible_turns: std::collections::HashSet<&str> = accepted
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| row["receipt_dismissed"] != true)
            .filter_map(|row| row["turn_id"].as_str())
            .collect();
        // Opaque page hints survive restart. Validate the native turn ID before
        // using a hint: newest-page cursors can move and native cursors can expire.
        // Start at the newest page for visible receipts to establish turn order.
        for (id, cursor) in self.queue.recovery_pages(thread.id()) {
            if !turns.contains(id.as_str()) || visible_turns.contains(id.as_str()) {
                continue;
            }
            let summary = connection
                .request(
                    "thread/turns/list",
                    json!({
                        "threadId":thread.id(),"sortDirection":"desc","limit":1,
                        "itemsView":"summary","cursor":cursor,
                    }),
                )
                .await;
            match summary {
                Ok(page)
                    if page["data"]
                        .as_array()
                        .is_some_and(|rows| rows.iter().any(|r| r["id"] == id)) =>
                {
                    if self
                        .recover_receipt_at(connection, thread, &cursor, &id, false)
                        .await?
                    {
                        turns.remove(id.as_str());
                    }
                }
                Ok(_) | Err(RpcError::Remote { .. }) => {}
                Err(error) => return Err(error),
            }
        }
        let mut cursor = Value::Null;
        let mut newest_turn: Option<String> = None;
        while !turns.is_empty() {
            let page = connection
                .request(
                    "thread/turns/list",
                    json!({
                        "threadId":thread.id(), "sortDirection":"desc", "limit":1,
                        "itemsView":"summary", "cursor":cursor,
                    }),
                )
                .await?;
            for turn in page["data"].as_array().into_iter().flatten() {
                let Some(id) = turn["id"].as_str().filter(|id| !id.is_empty()) else {
                    continue;
                };
                let superseded = newest_turn.as_deref().is_some_and(|newest| newest != id);
                if turns.contains(id)
                    && self
                        .recover_receipt_at(connection, thread, &cursor, id, superseded)
                        .await?
                {
                    turns.remove(id);
                }
                newest_turn.get_or_insert_with(|| id.to_owned());
            }
            cursor = page["nextCursor"].clone();
            if cursor.is_null() {
                break;
            }
        }
        Ok(())
    }

    async fn recover_receipt_at(
        &self,
        connection: &Arc<Connection>,
        thread: &LiveThread,
        cursor: &Value,
        id: &str,
        superseded: bool,
    ) -> Result<bool, RpcError> {
        // Intermediate turns need no tool bodies. Only materialize the exact
        // accepted turn, including possible late consumption after interruption.
        let page = connection
            .request(
                "thread/turns/list",
                json!({
                    "threadId":thread.id(),"sortDirection":"desc","limit":1,
                    "itemsView":"full","cursor":cursor,
                }),
            )
            .await?;
        if let Some(turn) = page["data"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|turn| turn["id"] == id)
        {
            self.queue.settle_turn(thread.id(), turn)?;
            for item in turn["items"].as_array().into_iter().flatten() {
                self.queue.consumed(thread.id(), id, item)?;
            }
            if superseded {
                self.queue
                    .dismiss_terminal_receipts(thread.id(), |turn| turn == id)?;
            }
            self.queue.remember_page(thread.id(), id, cursor)?;
            return Ok(true);
        }
        Ok(false)
    }

    async fn recover_active_turn(
        &self,
        connection: &Arc<Connection>,
        thread: &LiveThread,
    ) -> Result<(), RpcError> {
        if let Some(revision) = thread.missing_active_turn() {
            // Resume deliberately excludes history. Read only the newest turn
            // to recover both its expectedTurnId and the items written before
            // this bridge attached. The browser replaces that native turn's
            // history with these items; summary view omits its replies/tools.
            let mut turns = connection
                .request(
                    "thread/turns/list",
                    json!({
                        "threadId":thread.id(), "sortDirection":"desc", "limit":1,
                        "itemsView":"full",
                    }),
                )
                .await?;
            if let Some(turn) = turns
                .get_mut("data")
                .and_then(Value::as_array_mut)
                .and_then(|turns| turns.first_mut())
            {
                // Summary lacks replies. Drop completed tool bodies as soon as
                // the full native reply arrives, before cloning for replay.
                tool_output::compact_turn(turn);
                thread.recover_active_turn(revision, turn);
                for item in turn["items"].as_array().into_iter().flatten() {
                    self.queue.consumed(
                        thread.id(),
                        turn["id"].as_str().unwrap_or_default(),
                        item,
                    )?;
                }
                self.queue_event(thread);
            }
        }
        Ok(())
    }

    /// A notification from the daemon: route by `threadId`, apply to the
    /// live state and fan out under the same lock.
    pub(crate) fn notify(&self, generation: u64, method: &str, params: Value) {
        let Some(thread_id) = thread_of(&params) else {
            // Account-wide limit changes reach every attached page.
            if method == "account/rateLimits/updated" {
                let threads: Vec<_> = self
                    .threads
                    .lock()
                    .expect("threads")
                    .values()
                    .cloned()
                    .collect();
                for thread in threads {
                    thread.apply(method, params.clone());
                }
            }
            return;
        };
        if self
            .threads
            .lock()
            .expect("threads")
            .get(&thread_id)
            .and_then(|t| t.loaded_on())
            .is_some_and(|g| g != generation)
        {
            return;
        }
        if matches!(
            method,
            "thread/closed" | "thread/archived" | "thread/deleted"
        ) {
            // Serialize native close with the final resume/retention commit.
            let mut threads = self.threads.lock().expect("threads");
            if let Err(error) = self.retention.set(&thread_id, false) {
                eprintln!("Codex subscription persistence: {error}");
            }
            let removed = threads.remove(&thread_id);
            drop(threads);
            if let Some(thread) = removed {
                thread.reset(method);
            }
            return;
        }
        let thread = self
            .threads
            .lock()
            .expect("threads")
            .get(&thread_id)
            .cloned();
        if let Some(thread) = thread {
            if matches!(method, "item/started" | "item/commandExecution/outputDelta") {
                thread.observe_background(generation, method, &params);
            }
            thread.apply(method, params.clone());
            if method == "turn/started"
                && let Some(id) = params["turn"]["id"].as_str().filter(|id| !id.is_empty())
            {
                match self
                    .queue
                    .dismiss_terminal_receipts(&thread_id, |turn| turn != id)
                {
                    Ok(true) => self.queue_event(&thread),
                    Ok(false) => {}
                    Err(error) => eprintln!("Codex receipt persistence: {error}"),
                }
            }
            if method == "turn/completed" {
                if let Err(error) = self.queue.settle_turn(&thread_id, &params["turn"]) {
                    eprintln!("Codex receipt persistence: {error}");
                } else {
                    self.queue_event(&thread);
                }
            }
            if matches!(method, "item/started" | "item/completed")
                && params["item"]["type"] == "userMessage"
                && self
                    .queue
                    .consumed(
                        &thread_id,
                        params["turnId"].as_str().unwrap_or_default(),
                        &params["item"],
                    )
                    .is_ok()
            {
                self.queue_event(&thread);
            }
        }
    }

    /// A server-initiated request. Unroutable ones are refused at once so
    /// the daemon never waits for an answer no page can give.
    pub(crate) fn server_request(
        &self,
        connection: &Arc<Connection>,
        id: Value,
        method: &str,
        params: Value,
    ) {
        let thread = thread_of(&params).and_then(|thread_id| {
            self.threads
                .lock()
                .expect("threads")
                .get(&thread_id)
                .cloned()
        });
        let supported = matches!(
            method,
            "item/commandExecution/requestApproval"
                | "item/fileChange/requestApproval"
                | "item/tool/requestUserInput"
                | "item/permissions/requestApproval"
                | "mcpServer/elicitation/request"
        );
        match thread {
            Some(thread) if supported => {
                thread.request(connection.generation(), id, method, params)
            }
            None if supported => {} // Retained in the channel until its thread is restored.
            _ => connection.refuse(id, method),
        }
    }

    /// The connection ended: every attached page gets `reset` and every
    /// thread is dropped, so the next attach resumes on a new connection.
    pub(crate) fn disconnected(&self, generation: u64, reason: &str) {
        let threads: Vec<_> = {
            let mut threads = self.threads.lock().expect("threads");
            let gone: Vec<String> = threads
                .iter()
                .filter(|(_, thread)| thread.loaded_on() == Some(generation))
                .map(|(id, _)| id.clone())
                .collect();
            gone.into_iter()
                .filter_map(|id| threads.remove(&id))
                .collect()
        };
        for thread in threads {
            thread.reset(reason);
        }
    }
}

fn thread_of(params: &Value) -> Option<String> {
    params["threadId"]
        .as_str()
        .or_else(|| params["thread"]["id"].as_str())
        .map(str::to_string)
}
