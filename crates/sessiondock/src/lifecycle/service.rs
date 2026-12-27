//! Isolated lifecycle coordinator. HTTP cancellation never owns a spawn.

mod core;
mod reaper;
mod types;

pub use types::{
    Error, GRACEFUL_ATTEMPTS, GRACEFUL_WAIT, ServiceLimits, StopCandidate, StopOutcome, StopStage,
    VerifiedNativeBinding,
};

use core::Core;
use ptyhost_client::{BoundTarget, HostClient, LaunchTarget};
use reaper::probe_clis;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use super::{
    launcher::{self, Launcher},
    model::{BindingState, Launch, LaunchSpec, Record, Source, State},
    store::LifecycleStore,
};
use crate::terminal::TerminalService;

static OPEN_WORKERS: Semaphore = Semaphore::const_new(2);

enum Command {
    Create(String, Box<LaunchSpec>),
    Get(String),
    List(usize, usize),
    ListAutobindCandidates,
    Target(String),
    Cancel(String, String),
    Bind(Box<VerifiedNativeBinding>),
    AuthorizeNative(Box<BoundTarget>),
    Stop(String, StopCandidate),
    Discard(String, String),
}

impl Command {
    // Native and pending stop entry points share the physical instance key.
    fn stop_instance(&self) -> Option<&str> {
        match self {
            Self::Stop(_, StopCandidate::Instance(target)) => Some(target.instance_id()),
            Self::Cancel(_, instance) => Some(instance),
            _ => None,
        }
    }

    /// Commands that may change what a receipt list or a host observation
    /// shows (a spawn, a kill, a binding, a tombstone), so the display
    /// caches keyed on [`LifecycleService::generation`] are invalidated
    /// after them whatever their outcome — a failed cancel may still have
    /// recorded its intent.
    fn mutates(&self) -> bool {
        !matches!(
            self,
            Self::Get(_) | Self::List(..) | Self::ListAutobindCandidates | Self::Target(_)
        )
    }
}

enum Answer {
    Record(Box<Record>),
    Records(Vec<Record>),
    Target(Arc<LaunchTarget>),
    Stop(Box<StopOutcome>),
}

struct Response {
    answer: Result<Answer, Error>,
    _permit: OwnedSemaphorePermit,
}

struct Request {
    command: Command,
    reply: oneshot::Sender<Response>,
    permit: OwnedSemaphorePermit,
}

pub struct LifecycleService {
    tx: mpsc::Sender<Request>,
    store: Arc<Mutex<LifecycleStore>>,
    admission: Arc<Semaphore>,
    stop: CancellationToken,
    done: watch::Receiver<Option<Result<(), Error>>>,
    /// Shared read-only allowlist handles for completion and catalog queries;
    /// spawning still happens only inside the coordinator.
    launcher: Arc<Launcher>,
    /// Incremented by the coordinator after every mutating command
    /// (`Command::mutates`), from whichever caller (HTTP, autobind, the
    /// bug-report worker). Display caches (`/api/live`, `/api/term/list`,
    /// the shared managed observation) compare it and drop their entries.
    generation: Arc<AtomicU64>,
}

impl LifecycleService {
    pub async fn open(
        directory: PathBuf,
        config: launcher::Config,
        terminal: Arc<TerminalService>,
        limits: ServiceLimits,
        shutdown: CancellationToken,
    ) -> Result<Self, Error> {
        let limits = limits.validate()?;
        if shutdown.is_cancelled() {
            return Err(Error::Closed);
        }
        let stop = shutdown.child_token();
        let opening_stop = stop.clone();
        let opening_permit = tokio::select! {
            _ = opening_stop.cancelled() => return Err(Error::Closed),
            permit = OPEN_WORKERS.acquire() => permit.map_err(|_| Error::Closed)?,
        };
        // Configuration validation and recovery fsync happen off the reactor.
        let (store, launcher, client) = tokio::task::spawn_blocking(move || {
            let _opening_permit = opening_permit;
            if opening_stop.is_cancelled() {
                return Err(Error::Closed);
            }
            let launcher = Launcher::new(config).map_err(Error::Launcher)?;
            // Publish capabilities only after wrappers have been checked too.
            // An existing wrapper does not establish that its CLI is installed.
            launcher.probe_clis();
            let client = HostClient::new(
                launcher.host_dir(),
                ptyhost_client::Limits {
                    operation_timeout: limits.probe_timeout,
                    max_line_bytes: 4 * 1024 * 1024, // ptyhost protocol::MAX_LINE; a 1 MiB send plus its guard envelope
                    ..Default::default()
                },
            )
            .map_err(|_| Error::NotReady)?;
            let store = LifecycleStore::open(&directory).map_err(Error::Store)?;
            if opening_stop.is_cancelled() {
                return Err(Error::Closed);
            }
            Ok((store, launcher, client))
        })
        .await
        .map_err(|_| Error::WorkerFailed)??;
        let (tx, rx) = mpsc::channel(limits.capacity);
        let admission = Arc::new(Semaphore::new(limits.capacity));
        let (done_tx, done) = watch::channel(None);
        let launcher = Arc::new(launcher);
        let generation = Arc::new(AtomicU64::new(1));
        let store = Arc::new(Mutex::new(store));
        let core = Core {
            store: store.clone(),
            launcher: launcher.clone(),
            client,
            terminal,
            children: BTreeMap::new(),
            targets: BTreeMap::new(),
            bindings: BTreeMap::new(),
            touched: None,
            limits,
            stop: stop.clone(),
        };
        tokio::spawn(coordinate(
            core,
            rx,
            admission.clone(),
            stop.clone(),
            done_tx,
            generation.clone(),
        ));
        tokio::spawn(probe_clis(launcher.clone(), stop.clone()));
        Ok(Self {
            tx,
            store,
            admission,
            stop,
            done,
            launcher,
            generation,
        })
    }

    /// The mutation counter (see the field): equal values mean no create,
    /// cancel, bind, authorization, stop or discard completed in between.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Delete through Agy while retaining the serialized execution slot.
    pub async fn agy_remove(
        &self,
        sid: String,
        cwd: PathBuf,
        home: PathBuf,
        root: PathBuf,
        slot: tokio::sync::OwnedMutexGuard<()>,
    ) -> Result<(), String> {
        let launcher = self.launcher.clone();
        // Disconnecting the HTTP caller must not cancel native cleanup halfway.
        tokio::spawn(async move {
            let _slot = slot;
            crate::log::info("agy.delete_started", serde_json::json!({"sid":sid}));
            let result = super::agy_delete::remove(&launcher, &sid, &cwd, &home)
                .await
                .and_then(|()| {
                    crate::sessions::agy::record_deleted(&root, &sid)
                        .map_err(|_| "原生删除已完成，但删除回执保存失败，请刷新后核对".to_owned())
                });
            match &result {
                Ok(()) => crate::log::info("agy.delete_completed", serde_json::json!({"sid":sid})),
                Err(error) => crate::log::warn(
                    "agy.delete_failed",
                    serde_json::json!({"sid":sid,"error":error}),
                ),
            }
            result
        })
        .await
        .map_err(|_| "Agy 删除任务未完成，请刷新列表核对".to_owned())?
    }

    pub async fn opencode_remove(&self, sid: String, cwd: PathBuf) -> Result<(), Error> {
        let launcher = self.launcher.clone();
        tokio::task::spawn_blocking(move || launcher.opencode_remove(&sid, &cwd))
            .await
            .map_err(|_| Error::Launcher(launcher::Error::PrepareFailed))?
            .map_err(Error::Launcher)
    }

    pub fn entries(&self) -> &[launcher::Entry] {
        self.launcher.entries()
    }

    pub fn codex_remote_socket(&self, entry: &launcher::Entry) -> Option<&std::path::Path> {
        self.launcher.codex_remote_socket(entry)
    }

    /// Whether the source's CLI is configured but not installed on this
    /// machine (last periodic probe); the picker disables such a source.
    pub fn cli_missing(&self, source: Source) -> bool {
        self.launcher.cli_missing(source)
    }

    /// Fixed source table: the one configured CLI of `source`
    /// (resume-capable when `resume`), `None` when the source has none or
    /// more than one. `term/create` and the bug-report worker both select
    /// through this, so a worker runs exactly what the picker would start.
    pub fn entry_for(&self, source: Source, resume: bool) -> Option<&launcher::Entry> {
        let mut candidates = self
            .entries()
            .iter()
            .filter(|entry| entry.source == source && (!resume || entry.resume));
        let first = candidates.next()?;
        candidates.next().is_none().then_some(first)
    }

    async fn run_admitted<T, F>(&self, work: F) -> Result<T, Error>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T, Error> + Send + 'static,
    {
        if self.stop.is_cancelled() {
            return Err(Error::Closed);
        }
        let permit = tokio::select! {
            _ = self.stop.cancelled() => return Err(Error::Closed),
            permit = self.admission.clone().acquire_owned() => permit.map_err(|_| Error::Closed)?,
        };
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            work()
        })
        .await
        .map_err(|_| Error::WorkerFailed)?
    }

    /// Absolute directory completion. It uses the same
    /// admission path as other requests and does not touch ledger or host state.
    pub async fn complete_directories(
        &self,
        text: String,
        limit: usize,
    ) -> Result<Vec<String>, Error> {
        let launcher = self.launcher.clone();
        self.run_admitted(move || {
            launcher
                .complete_directories(&text, limit)
                .map_err(Error::Launcher)
        })
        .await
    }

    /// Batch exact checks for recent cwd suggestions, without scanning siblings.
    pub async fn existing_directories(&self, paths: Vec<String>) -> Result<Vec<String>, Error> {
        self.run_admitted(move || {
            Ok(paths
                .into_iter()
                .filter(|text| {
                    let path = text.trim();
                    if path.is_empty()
                        || (path.starts_with('~')
                            && path != "~"
                            && !path[1..].starts_with(std::path::is_separator))
                    {
                        return false;
                    }
                    super::model::expand_user(std::path::Path::new(path))
                        .is_some_and(|path| path.is_absolute() && path.is_dir())
                })
                .collect())
        })
        .await
    }

    /// Agent CLI versions for the machine settings, probed under the same
    /// admission as the model catalog.
    pub async fn clients(&self) -> Result<Vec<super::clients::Client>, Error> {
        let launcher = self.launcher.clone();
        self.run_admitted(move || Ok(launcher.clients())).await
    }

    /// Start the profile's CLI update on its own thread and return at once.
    /// It holds no admission: a download of minutes must not delay session
    /// creation, and the CLI replaces only its own installation.
    pub fn start_client_update(&self, id: String) -> Result<(), super::clients::UpdateError> {
        self.launcher.begin_update(&id)?;
        let launcher = self.launcher.clone();
        std::thread::spawn(move || launcher.run_update(&id));
        Ok(())
    }

    /// Model catalog for the new-session picker: reads CLI caches or runs
    /// the CLI's own list command, bounded, under the same admission.
    pub async fn models(
        &self,
        source: Source,
        refresh: bool,
    ) -> Result<super::models::Catalog, Error> {
        let launcher = self.launcher.clone();
        self.run_admitted(move || Ok(launcher.models(source, refresh)))
            .await
    }

    pub async fn create(&self, request_id: String, spec: LaunchSpec) -> Result<Record, Error> {
        match self
            .ask(Command::Create(request_id, Box::new(spec)))
            .await?
        {
            Answer::Record(record) => Ok(*record),
            _ => Err(Error::WorkerFailed),
        }
    }

    pub async fn get(&self, record_id: String) -> Result<Record, Error> {
        match self.ask(Command::Get(record_id)).await? {
            Answer::Record(record) => Ok(*record),
            _ => Err(Error::WorkerFailed),
        }
    }

    pub async fn list(&self, offset: usize, limit: usize) -> Result<Vec<Record>, Error> {
        match self.ask(Command::List(offset, limit)).await? {
            Answer::Records(records) => Ok(records),
            _ => Err(Error::WorkerFailed),
        }
    }

    /// Refresh only unbound `new_pending` launch receipts that are not yet
    /// settled. Returns immediately with zero host probes when none exist.
    pub async fn pending_autobind_candidates(&self) -> Result<Vec<Record>, Error> {
        if self.stop.is_cancelled() {
            return Err(Error::Closed);
        }
        let store = self.store.clone();
        let has_candidates = tokio::task::spawn_blocking(move || {
            let mut store = store.lock().map_err(|_| Error::WorkerFailed)?;
            let records = store.list(0, usize::MAX).map_err(Error::Store)?;
            Ok(records.iter().any(is_autobind_candidate))
        })
        .await
        .map_err(|_| Error::WorkerFailed)??;
        if !has_candidates {
            return Ok(Vec::new());
        }
        match self.ask(Command::ListAutobindCandidates).await? {
            Answer::Records(records) => Ok(records),
            _ => Err(Error::WorkerFailed),
        }
    }

    /// A durable association check for draft storage. Never refresh host
    /// liveness or queue behind lifecycle commands waiting on the host.
    pub async fn has_confirmed_binding(&self, uid: String) -> Result<bool, Error> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || {
            let mut store = store.lock().map_err(|_| Error::WorkerFailed)?;
            let records = store.list(0, usize::MAX).map_err(Error::Store)?;
            Ok(records.iter().any(|record| {
                record.binding().is_some_and(|binding| {
                    binding.state() == BindingState::Confirmed && binding.spec().uid() == uid
                })
            }))
        })
        .await
        .map_err(|_| Error::WorkerFailed)?
    }

    pub async fn target(&self, record_id: String) -> Result<Arc<LaunchTarget>, Error> {
        match self.ask(Command::Target(record_id)).await? {
            Answer::Target(target) => Ok(target),
            _ => Err(Error::WorkerFailed),
        }
    }

    pub async fn bind(&self, verified: VerifiedNativeBinding) -> Result<Record, Error> {
        match self.ask(Command::Bind(Box::new(verified))).await? {
            Answer::Record(record) => Ok(*record),
            _ => Err(Error::WorkerFailed),
        }
    }

    pub async fn authorize_native(&self, target: &BoundTarget) -> Result<Record, Error> {
        match self
            .ask(Command::AuthorizeNative(Box::new(target.clone())))
            .await?
        {
            Answer::Record(record) => Ok(*record),
            _ => Err(Error::WorkerFailed),
        }
    }

    pub async fn cancel(
        &self,
        record_id: String,
        expected_instance_id: String,
    ) -> Result<Record, Error> {
        match self
            .ask(Command::Cancel(record_id, expected_instance_id))
            .await?
        {
            Answer::Record(record) => Ok(*record),
            _ => Err(Error::WorkerFailed),
        }
    }

    /// Drop a finished or durably cancelled receipt from the pending view.
    /// The receipt stays queryable; a
    /// receipt whose instance may still run is refused, never killed.
    pub async fn discard(
        &self,
        record_id: String,
        expected_instance_id: String,
    ) -> Result<Record, Error> {
        match self
            .ask(Command::Discard(record_id, expected_instance_id))
            .await?
        {
            Answer::Record(record) => Ok(*record),
            _ => Err(Error::WorkerFailed),
        }
    }

    /// Stop the managed instance the caller resolved for `uid`
    /// (host-only): EOF keys through the guarded input
    /// path, then the same guarded stop `cancel` performs for launched
    /// receipts, or the host's own `kill` for a guarded instance without a
    /// receipt.
    pub async fn stop_session(
        &self,
        uid: String,
        candidate: StopCandidate,
    ) -> Result<StopOutcome, Error> {
        match self.ask(Command::Stop(uid, candidate)).await? {
            Answer::Stop(outcome) => Ok(*outcome),
            _ => Err(Error::WorkerFailed),
        }
    }

    async fn ask(&self, command: Command) -> Result<Answer, Error> {
        let response = self.admit(command).await?;
        response.await.map_err(|_| Error::WorkerFailed)?.answer
    }

    async fn admit(&self, command: Command) -> Result<oneshot::Receiver<Response>, Error> {
        if self.stop.is_cancelled() {
            return Err(Error::Closed);
        }
        let permit = tokio::select! {
            _ = self.stop.cancelled() => return Err(Error::Closed),
            permit = self.admission.clone().acquire_owned() => permit.map_err(|_| Error::Closed)?,
        };
        let (reply, response) = oneshot::channel();
        tokio::select! {
            _ = self.stop.cancelled() => return Err(Error::Closed),
            result = self.tx.send(Request {
                command,
                reply,
                permit,
            }) => result.map_err(|_| Error::Closed)?,
        }
        Ok(response)
    }

    pub async fn shutdown(&self) -> Result<(), Error> {
        self.stop.cancel();
        self.admission.close();
        let mut done = self.done.clone();
        loop {
            if let Some(status) = done.borrow_and_update().clone() {
                return status;
            }
            done.changed().await.map_err(|_| Error::WorkerFailed)?;
        }
    }
}

impl Drop for LifecycleService {
    fn drop(&mut self) {
        self.admission.close();
        self.stop.cancel();
    }
}

async fn coordinate(
    mut core: Core,
    mut rx: mpsc::Receiver<Request>,
    admission: Arc<Semaphore>,
    stop: CancellationToken,
    done: watch::Sender<Option<Result<(), Error>>>,
    generation: Arc<AtomicU64>,
) {
    let mut pending = VecDeque::<Request>::new();
    let mut active = BTreeSet::<String>::new();
    let mut workers = tokio::task::JoinSet::new();
    let mut worker_failed = false;
    loop {
        if stop.is_cancelled() {
            break;
        }
        // Stops of independent instances may pass waiting reads. Other writes
        // remain barriers, and a second stop of the same instance must wait.
        let ready = if workers.is_empty() {
            (!pending.is_empty()).then_some(0)
        } else {
            pending
                .iter()
                .enumerate()
                .take_while(|(_, request)| {
                    request.command.stop_instance().is_some() || !request.command.mutates()
                })
                .find_map(|(slot, request)| {
                    request
                        .command
                        .stop_instance()
                        .filter(|instance| !active.contains(*instance))
                        .map(|_| slot)
                })
        };
        if let Some(slot) = ready {
            let request = pending.remove(slot).expect("ready request");
            if let Some(instance) = request.command.stop_instance().map(str::to_owned) {
                active.insert(instance.clone());
                let mut worker = core.clone();
                worker.touched = Some(BTreeSet::new());
                let generation = generation.clone();
                workers.spawn(async move {
                    let answer = worker.execute(request.command).await;
                    generation.fetch_add(1, Ordering::AcqRel);
                    let _ = request.reply.send(Response {
                        answer,
                        _permit: request.permit,
                    });
                    (instance, worker)
                });
            } else {
                let mutates = request.command.mutates();
                let answer = core.execute(request.command).await;
                if mutates {
                    generation.fetch_add(1, Ordering::AcqRel);
                }
                let _ = request.reply.send(Response {
                    answer,
                    _permit: request.permit,
                });
            }
            continue;
        }
        tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            completed = workers.join_next(), if !workers.is_empty() => {
                match completed {
                    Some(Ok((instance, worker))) => {
                        active.remove(&instance);
                        core.merge_stop_worker(worker);
                    }
                    _ => { worker_failed = true; stop.cancel(); break; }
                }
            }
            request = rx.recv() => match request {
                Some(request) => pending.push_back(request),
                None => { stop.cancel(); break; }
            }
        }
    }
    admission.close();
    rx.close();
    while let Ok(request) = rx.try_recv() {
        pending.push_back(request);
    }
    for request in pending {
        let _ = request.reply.send(Response {
            answer: Err(Error::Closed),
            _permit: request.permit,
        });
    }
    // Do not abort admitted stops on shutdown or response drop: durable cancel
    // intents and in-progress blocking writes must settle before store release.
    while let Some(completed) = workers.join_next().await {
        match completed {
            Ok((_, worker)) => core.merge_stop_worker(worker),
            Err(_) => worker_failed = true,
        }
    }
    // Core owns no Child. Reaper ownership survives coordinator/HTTP/runtime drops.
    let result = tokio::task::spawn_blocking(move || drop(core))
        .await
        .map_err(|_| Error::WorkerFailed);
    let _ = done.send(Some(if worker_failed {
        Err(Error::WorkerFailed)
    } else {
        result
    }));
}

fn is_autobind_candidate(record: &Record) -> bool {
    record.spec().launch() == &Launch::NewPending
        && !record.cancel_requested()
        && !matches!(
            record.state(),
            State::Prepared | State::Failed | State::Exited
        )
        && record.binding().is_none()
}
