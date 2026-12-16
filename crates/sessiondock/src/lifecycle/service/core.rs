use super::super::{
    launcher::Launcher,
    model::{BindingSpec, BindingState, Failure, Launch, LaunchSpec, Record, Source, State},
    store::{
        self, BindingEvidence, BindingObservation, LifecycleStore, Observation,
        ObservationEvidence, StartAuthority,
    },
};
use super::{
    Answer, Command, is_autobind_candidate,
    reaper::{ChildState, ReapIdentity, Reaper},
    types::{
        Error, GRACEFUL_ATTEMPTS, GRACEFUL_WAIT, ServiceLimits, StopCandidate, StopOutcome,
        StopStage, VerifiedNativeBinding,
    },
};
use crate::terminal::TerminalService;
use futures_util::{StreamExt, stream};
use ptyhost_client::{BoundTarget, ControlOp, HostClient, LaunchTarget, NativeBindingState};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// Host round trips a list refresh runs concurrently for live receipts.
const LIST_PARALLEL_PROBES: usize = 8;

/// What the host said about one receipt (see `Core::probe_remote`).
enum RemoteProbe {
    Observed(Box<ptyhost_client::HostObservation>),
    /// The host record was retired because its local process is dead.
    Retired,
    Unavailable,
}

#[derive(Clone)]
pub(super) struct Core {
    pub(super) store: Arc<Mutex<LifecycleStore>>,
    pub(super) launcher: Arc<Launcher>,
    pub(super) client: HostClient,
    pub(super) terminal: Arc<TerminalService>,
    pub(super) children: BTreeMap<String, watch::Receiver<ChildState>>,
    pub(super) targets: BTreeMap<String, Arc<LaunchTarget>>,
    pub(super) bindings: BTreeMap<String, NativeBindingState>,
    // Worker-local cache changes only; the durable store remains shared and locked.
    pub(super) touched: Option<BTreeSet<String>>,
    pub(super) limits: ServiceLimits,
    pub(super) stop: CancellationToken,
}

enum Created {
    Existing(Record),
    Started(StartAuthority, watch::Receiver<ChildState>),
    Failed(Record),
}

impl Core {
    pub(super) fn merge_stop_worker(&mut self, mut worker: Core) {
        for id in worker.touched.take().unwrap_or_default() {
            self.targets.remove(&id);
            if let Some(value) = worker.targets.remove(&id) {
                self.targets.insert(id.clone(), value);
            }
            self.bindings.remove(&id);
            if let Some(value) = worker.bindings.remove(&id) {
                self.bindings.insert(id.clone(), value);
            }
            if let Some(value) = worker.children.remove(&id) {
                self.children.insert(id, value);
            }
        }
    }

    async fn work<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut LifecycleStore) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || {
            let mut store = store.lock().map_err(|_| Error::WorkerFailed)?;
            work(&mut store)
        })
        .await
        .map_err(|_| Error::WorkerFailed)?
    }

    pub(super) async fn execute(&mut self, command: Command) -> Result<Answer, Error> {
        match command {
            Command::Create(id, spec) => self
                .create(id, *spec)
                .await
                .map(|r| Answer::Record(Box::new(r))),
            Command::Get(id) => self.get(id).await.map(|r| Answer::Record(Box::new(r))),
            Command::List(offset, limit) => {
                let records = self
                    .work(move |store| store.list(offset, limit).map_err(Error::Store))
                    .await?;
                let deadline = Instant::now() + self.limits.readiness_timeout;
                self.refresh_all(records, deadline)
                    .await
                    .map(Answer::Records)
            }
            Command::ListAutobindCandidates => {
                let records = self
                    .work(|store| {
                        Ok(store
                            .list(0, usize::MAX)
                            .map_err(Error::Store)?
                            .into_iter()
                            .filter(is_autobind_candidate)
                            .collect::<Vec<_>>())
                    })
                    .await?;
                if records.is_empty() {
                    return Ok(Answer::Records(Vec::new()));
                }
                let deadline = Instant::now() + self.limits.readiness_timeout;
                let refreshed = self.refresh_all(records, deadline).await?;
                Ok(Answer::Records(
                    refreshed
                        .into_iter()
                        .filter(|record| {
                            record.state() == State::Running
                                && !record.cancel_requested()
                                && record.spec().launch() == &Launch::NewPending
                                && record.binding().is_none()
                        })
                        .collect(),
                ))
            }
            Command::Target(id) => {
                let record = self.get(id.clone()).await?;
                if record.state() != State::Running || record.cancel_requested() {
                    return Err(Error::NotReady);
                }
                self.targets
                    .get(&id)
                    .cloned()
                    .map(Answer::Target)
                    .ok_or(Error::NotReady)
            }
            Command::Cancel(id, instance) => self
                .cancel(id, instance)
                .await
                .map(|r| Answer::Record(Box::new(r))),
            Command::Bind(verified) => self
                .bind(*verified)
                .await
                .map(|r| Answer::Record(Box::new(r))),
            Command::AuthorizeNative(target) => self
                .authorize_native(&target)
                .await
                .map(|r| Answer::Record(Box::new(r))),
            Command::Stop(uid, candidate) => self
                .stop_session(uid, candidate)
                .await
                .map(|outcome| Answer::Stop(Box::new(outcome))),
            Command::Discard(id, instance) => {
                // Fresh evidence first: a receipt still Running (or one that
                // just recovered) is not discardable.
                let record = self.get(id).await?;
                if record.instance_id() != instance {
                    return Err(Error::IdentityConflict);
                }
                if !record.discardable() {
                    return Err(Error::NotReady);
                }
                let id = record.record_id().to_owned();
                self.work(move |store| store.discard(&id).map_err(Error::Store))
                    .await
                    .map(|r| Answer::Record(Box::new(r)))
            }
        }
    }

    /// At most one managed live instance per resumed native session. A fresh
    /// Running receipt for the same full SID/UID is returned instead of a
    /// second `--resume`; an unresolved Uncertain one conflicts until it is
    /// explicitly cancelled. Exited/failed/cancelled receipts do not block.
    async fn existing_resume(
        &mut self,
        id: &str,
        spec: &LaunchSpec,
    ) -> Result<Option<Record>, Error> {
        let Some(identity) = spec.launch().resume_identity() else {
            return Ok(None);
        };
        let records = self
            .work(|store| store.list(0, usize::MAX).map_err(Error::Store))
            .await?;
        let deadline = Instant::now() + self.limits.readiness_timeout;
        for record in records {
            if record.request_id() == id
                || record.spec().source() != spec.source()
                || record.spec().launch().resume_identity() != Some(identity)
                || (record.cancel_requested()
                    && spec.source() != Source::Droid
                    && !record.spec().launch().initializes_claude())
                || !matches!(
                    record.state(),
                    State::Running | State::Uncertain | State::Starting | State::CancelRequested
                )
            {
                continue;
            }
            let refreshed = self.refresh(record, deadline).await?;
            match refreshed.state() {
                State::Running if !refreshed.cancel_requested() => return Ok(Some(refreshed)),
                State::Running | State::Uncertain | State::Starting | State::CancelRequested => {
                    return Err(Error::Store(store::Error::Conflict));
                }
                _ => {}
            }
        }
        Ok(None)
    }

    async fn create(&mut self, id: String, spec: LaunchSpec) -> Result<Record, Error> {
        if let Some(existing) = self.existing_resume(&id, &spec).await? {
            return Ok(existing);
        }
        let launcher = self.launcher.clone();
        let stop = self.stop.clone();
        let created = self
            .work(move |store| {
                // HTTP specs are deserialized before this blocking worker.
                // Normalize a live cwd here.
                // Keep the original spelling when it no longer exists so an
                // exact replay can still return its durable receipt.
                let spec = LaunchSpec::with_launch(
                    spec.source(),
                    spec.adapter_id().into(),
                    spec.cwd(),
                    spec.launch().clone(),
                )
                .and_then(|normalized| {
                    normalized.with_choice(
                        spec.model().map(str::to_owned),
                        spec.effort().map(str::to_owned),
                        spec.service_tier().map(str::to_owned),
                    )
                })
                .and_then(|normalized| {
                    normalized.with_resume_model(spec.resume_model().map(str::to_owned))
                })
                .map(|normalized| {
                    let normalized = normalized
                        .with_continuation(spec.continuation().cloned())
                        .with_launch_parent(spec.launch_parent().cloned());
                    match spec.codex_socket() {
                        Some(socket) => normalized.with_codex_socket(socket.to_owned()),
                        None => normalized,
                    }
                })
                .unwrap_or(spec);
                if let Some(record) = store.lookup_request(&id, &spec).map_err(Error::Store)? {
                    return Ok(Created::Existing(record));
                }
                if stop.is_cancelled() {
                    return Err(Error::Closed);
                }
                launcher.validate_spec(&spec).map_err(Error::Launcher)?;
                let reaper = Reaper::global()?;
                let created = store.create(&id, &spec).map_err(Error::Store)?;
                let Some(prepared) = created.prepared else {
                    return Ok(Created::Existing(created.record));
                };
                if stop.is_cancelled() {
                    return store
                        .cancel_prepared(created.record.record_id())
                        .map(Created::Failed)
                        .map_err(Error::Store);
                }
                let authority = store.begin_start(prepared).map_err(Error::Store)?;
                // Never timeout this call: spawn success must transfer exact Child
                // ownership even if HTTP or service shutdown occurs concurrently.
                match launcher.launch(authority) {
                    Ok(started) => {
                        let identity = ReapIdentity {
                            host_dir: launcher.host_dir().to_path_buf(),
                            record: started.authority.record().clone(),
                        };
                        let observation = reaper.adopt(started.child, identity);
                        Ok(Created::Started(started.authority, observation))
                    }
                    Err(failed) => store
                        .mark_failed(failed.authority, Failure::LaunchRejected)
                        .map(Created::Failed)
                        .map_err(Error::Store),
                }
            })
            .await?;
        let (authority, observation) = match created {
            Created::Existing(record) => {
                return self
                    .refresh(record, Instant::now() + self.limits.readiness_timeout)
                    .await;
            }
            Created::Failed(record) => return Ok(record),
            Created::Started(authority, observation) => (authority, observation),
        };
        let record = authority.record().clone();
        self.children.insert(record.record_id().into(), observation);
        let deadline = Instant::now() + self.limits.readiness_timeout;
        loop {
            if self.child_exited(record.record_id()) {
                return self
                    .work(move |store| {
                        store
                            .mark_failed(authority, Failure::LaunchRejected)
                            .map_err(Error::Store)
                    })
                    .await;
            }
            if self.stop.is_cancelled() || Instant::now() >= deadline {
                return self
                    .work(move |store| store.mark_uncertain(authority).map_err(Error::Store))
                    .await;
            }
            match self.probe(&record, deadline).await {
                Observation::Running => {
                    return self
                        .work(move |store| store.mark_running(authority).map_err(Error::Store))
                        .await;
                }
                Observation::Exited => {
                    return self
                        .work(move |store| {
                            store
                                .mark_failed(authority, Failure::LaunchRejected)
                                .map_err(Error::Store)
                        })
                        .await;
                }
                Observation::Unavailable => {}
            }
            self.pause(deadline).await;
        }
    }

    async fn get(&mut self, id: String) -> Result<Record, Error> {
        let record = self
            .work(move |store| store.get(&id).map_err(Error::Store))
            .await?;
        self.refresh(record, Instant::now() + self.limits.readiness_timeout)
            .await
    }

    fn child_exited(&self, id: &str) -> bool {
        self.children
            .get(id)
            .is_some_and(|state| *state.borrow() == ChildState::Exited)
    }

    async fn probe(&mut self, record: &Record, deadline: Instant) -> Observation {
        if let Some(observation) = self.probe_local(record, deadline) {
            return observation;
        }
        let outcome = Self::probe_remote(self.client.clone(), record, deadline).await;
        self.apply_remote(record, outcome)
    }

    /// Evidence that needs no host round trip: the owned child's exit state and
    /// the deadline. `Some` settles the receipt; `None` means ask the host.
    fn probe_local(&mut self, record: &Record, deadline: Instant) -> Option<Observation> {
        if let Some(touched) = &mut self.touched {
            touched.insert(record.record_id().into());
        }
        self.bindings.remove(record.record_id());
        if !self.children.contains_key(record.record_id())
            && let Some(reaper) = Reaper::current()
            && let Some(state) = reaper.observe(record, self.launcher.host_dir())
        {
            self.children.insert(record.record_id().into(), state);
        }
        if self.child_exited(record.record_id()) {
            self.targets.remove(record.record_id());
            return Some(Observation::Exited);
        }
        if self.stop.is_cancelled() || Instant::now() >= deadline {
            return Some(Observation::Unavailable);
        }
        None
    }

    /// The host round trips for one receipt, without `&mut self` so a list can
    /// run several at once. Mutations happen afterwards in `apply_remote`.
    async fn probe_remote(client: HostClient, record: &Record, deadline: Instant) -> RemoteProbe {
        let source = host_source(record.spec().source());
        let observation = tokio::time::timeout_at(
            deadline,
            client.status_launch(
                record.host_name(),
                source,
                record.launch_id(),
                record.instance_id(),
            ),
        )
        .await;
        match observation {
            Ok(Ok(observation)) => RemoteProbe::Observed(Box::new(observation)),
            _ if record.state() != State::Starting => {
                match client
                    .retire_if_local_process_dead(record.host_name())
                    .await
                {
                    Ok(true) => RemoteProbe::Retired,
                    _ => RemoteProbe::Unavailable,
                }
            }
            // A freshly spawned ptyhost has not necessarily written its record
            // before the first readiness probe. The owned live child remains
            // authoritative while Starting; missing metadata is not an exit.
            _ => RemoteProbe::Unavailable,
        }
    }

    fn apply_remote(&mut self, record: &Record, outcome: RemoteProbe) -> Observation {
        let source = host_source(record.spec().source());
        match outcome {
            RemoteProbe::Observed(observation) if observation.exited => {
                self.bindings
                    .insert(record.record_id().into(), observation.native_binding);
                self.targets.remove(record.record_id());
                Observation::Exited
            }
            RemoteProbe::Observed(observation) => {
                self.bindings.insert(
                    record.record_id().into(),
                    observation.native_binding.clone(),
                );
                match LaunchTarget::from_observation(
                    &observation,
                    source,
                    record.launch_id(),
                    record.instance_id(),
                ) {
                    Ok(target) => {
                        self.targets
                            .insert(record.record_id().into(), Arc::new(target));
                        Observation::Running
                    }
                    Err(_) => Observation::Unavailable,
                }
            }
            RemoteProbe::Retired => {
                self.targets.remove(record.record_id());
                Observation::Exited
            }
            RemoteProbe::Unavailable => Observation::Unavailable,
        }
    }

    /// The list refresh. Settled receipts (Prepared, Failed, Exited) are
    /// returned as stored: nothing about them can change any more, and `exited`
    /// receipts accumulate, so probing each one made `term/list` grow linearly
    /// with ledger history (73 receipts ≈ 0.5–0.7 s). Live receipts get their
    /// host round trips in parallel, then one store pass persists every
    /// observation after a single ledger reload. Order is preserved.
    async fn refresh_all(
        &mut self,
        records: Vec<Record>,
        deadline: Instant,
    ) -> Result<Vec<Record>, Error> {
        let mut slots: Vec<Option<Record>> = Vec::with_capacity(records.len());
        let mut observed: Vec<(usize, Record, Observation)> = Vec::new();
        let mut remote: Vec<(usize, Record)> = Vec::new();
        for record in records {
            let slot = slots.len();
            if matches!(
                record.state(),
                State::Prepared | State::Failed | State::Exited
            ) {
                slots.push(Some(record));
                continue;
            }
            slots.push(None);
            match self.probe_local(&record, deadline) {
                Some(observation) => observed.push((slot, record, observation)),
                None => remote.push((slot, record)),
            }
        }
        let client = self.client.clone();
        let outcomes: Vec<(usize, Record, RemoteProbe)> = stream::iter(remote)
            .map(|(slot, record)| {
                let client = client.clone();
                async move {
                    let outcome = Self::probe_remote(client, &record, deadline).await;
                    (slot, record, outcome)
                }
            })
            .buffer_unordered(LIST_PARALLEL_PROBES)
            .collect()
            .await;
        for (slot, record, outcome) in outcomes {
            let observation = self.apply_remote(&record, outcome);
            observed.push((slot, record, observation));
        }
        if observed.is_empty() {
            return Ok(slots.into_iter().flatten().collect());
        }
        let items: Vec<(usize, ObservationEvidence, BindingObservation)> = observed
            .into_iter()
            .map(|(slot, record, observation)| {
                let binding = binding_observation(&record, self.bindings.get(record.record_id()));
                (
                    slot,
                    ObservationEvidence::new(&record, observation),
                    binding,
                )
            })
            .collect();
        let refreshed = self
            .work(move |store| store.refresh_many(items).map_err(binding_store_error))
            .await?;
        for (slot, record) in refreshed {
            slots[slot] = Some(record);
        }
        Ok(slots.into_iter().flatten().collect())
    }

    async fn refresh(&mut self, record: Record, deadline: Instant) -> Result<Record, Error> {
        if matches!(record.state(), State::Prepared | State::Failed) {
            return Ok(record);
        }
        let observation = self.probe(&record, deadline).await;
        let binding = binding_observation(&record, self.bindings.get(record.record_id()));
        let evidence = ObservationEvidence::new(&record, observation);
        self.work(move |store| {
            let record = store.observe(evidence).map_err(Error::Store)?;
            store
                .observe_binding(BindingEvidence::new(&record, binding))
                .map_err(binding_store_error)
        })
        .await
    }

    async fn authorize_native(&mut self, target: &BoundTarget) -> Result<Record, Error> {
        let launch = target.origin_launch_id().ok_or(Error::InvalidBinding)?;
        let records = self
            .work(|store| store.list(0, usize::MAX).map_err(Error::Store))
            .await?;
        let mut matching = records.into_iter().filter(|record| {
            record.host_name() == target.name()
                && record.launch_id() == launch
                && record.instance_id() == target.instance_id()
                && host_source(record.spec().source()) == target.source()
        });
        let record = matching.next().ok_or(Error::NotReady)?;
        if matching.next().is_some() {
            return Err(Error::IdentityConflict);
        }
        let record = self
            .refresh(record, Instant::now() + self.limits.readiness_timeout)
            .await?;
        if record.state() != State::Running
            || record.cancel_requested()
            || !record.binding().is_some_and(|binding| {
                binding.state() == BindingState::Confirmed
                    && binding.spec().sid() == target.sid()
                    && binding.spec().uid() == target.uid()
                    && host_source(binding.spec().source()) == target.source()
            })
        {
            return Err(Error::NotReady);
        }
        Ok(record)
    }

    async fn bind(&mut self, verified: VerifiedNativeBinding) -> Result<Record, Error> {
        let record = self.get(verified.record_id.clone()).await?;
        if record.launch_id() != verified.launch_id
            || record.instance_id() != verified.instance_id
            || record.spec().source() != verified.spec.source()
        {
            return Err(Error::IdentityConflict);
        }
        if record.state() != State::Running || record.cancel_requested() {
            return Err(Error::NotReady);
        }
        if record
            .binding()
            .is_some_and(|binding| binding.spec() != &verified.spec)
        {
            return Err(Error::BindingConflict);
        }
        let already_bound = match self.bindings.get(record.record_id()) {
            Some(NativeBindingState::Unsupported) => return Err(Error::BindingUnsupported),
            Some(NativeBindingState::Invalid) => return Err(Error::BindingConflict),
            Some(NativeBindingState::Bound(binding)) => {
                if binding.sid() != verified.spec.sid()
                    || binding.uid() != verified.spec.uid()
                    || binding.source() != host_source(verified.spec.source())
                {
                    return Err(Error::BindingConflict);
                }
                true
            }
            Some(NativeBindingState::Unbound) => false,
            None => return Err(Error::NotReady),
        };
        if already_bound
            && record
                .binding()
                .is_some_and(|binding| binding.state() == BindingState::Confirmed)
        {
            return Ok(record);
        }
        let target = self
            .targets
            .get(record.record_id())
            .cloned()
            .ok_or(Error::NotReady)?;
        let spec = verified.spec;
        let (method, evidence) = (verified.method, verified.evidence);
        let authority = self
            .work(move |store| {
                store
                    .begin_binding_with(&record, &spec, method, evidence)
                    .map_err(binding_store_error)
            })
            .await?;
        let record = authority.record().clone();
        let deadline = Instant::now() + self.limits.readiness_timeout;
        if !already_bound && !self.stop.is_cancelled() {
            let spec = record.binding().ok_or(Error::WorkerFailed)?.spec();
            let _ = tokio::time::timeout_at(
                deadline,
                self.client.bind_launch(&target, spec.sid(), spec.uid()),
            )
            .await;
        }
        // ACK alone cannot confirm a persisted association; require a current
        // same-instance guarded Info, including after a lost bind ACK.
        let observation = self.probe(&record, deadline).await;
        let binding = binding_observation(&record, self.bindings.get(record.record_id()));
        self.work(move |store| {
            let record = store
                .finish_binding(authority, binding)
                .map_err(binding_store_error)?;
            store
                .observe(ObservationEvidence::new(&record, observation))
                .map_err(Error::Store)
        })
        .await
    }

    async fn cancel(&mut self, id: String, expected_instance: String) -> Result<Record, Error> {
        let outcome = self
            .work(move |store| {
                store
                    .request_cancel(&id, &expected_instance)
                    .map_err(Error::Store)
            })
            .await?;
        let Some(authority) = outcome.authority else {
            // Local retirement is idempotent and may be retried after transient
            // gate/admission failure. A replay never regains kill authority.
            if outcome.record.cancel_requested() {
                if !self.targets.contains_key(outcome.record.record_id()) {
                    self.probe(&outcome.record, Instant::now() + self.limits.cancel_timeout)
                        .await;
                }
                if let Some(target) = self.targets.get(outcome.record.record_id()).cloned() {
                    self.terminal
                        .retire_launch(target)
                        .await
                        .map_err(|_| Error::RetirementFailed)?;
                }
            }
            return self
                .refresh(outcome.record, Instant::now() + self.limits.cancel_timeout)
                .await;
        };
        let record = authority.record().clone();
        let deadline = Instant::now() + self.limits.cancel_timeout;
        // A cached target pins identity even if the host is now unreachable, so
        // local browser ownership can still be retired before any kill attempt.
        let initial = if !self.targets.contains_key(record.record_id()) {
            self.probe(&record, deadline).await
        } else {
            Observation::Unavailable
        };
        let Some(target) = self.targets.get(record.record_id()).cloned() else {
            let observed =
                if initial == Observation::Exited || self.child_exited(record.record_id()) {
                    Observation::Exited
                } else {
                    Observation::Unavailable
                };
            return self
                .work(move |store| {
                    store
                        .finish_cancel(authority, observed)
                        .map_err(Error::Store)
                })
                .await;
        };
        if self.terminal.retire_launch(target.clone()).await.is_err() {
            self.work(move |store| {
                store
                    .finish_cancel(authority, Observation::Unavailable)
                    .map_err(Error::Store)
            })
            .await?;
            return Err(Error::RetirementFailed);
        }
        if self.stop.is_cancelled() || Instant::now() >= deadline {
            return self
                .work(move |store| {
                    store
                        .finish_cancel(authority, Observation::Unavailable)
                        .map_err(Error::Store)
                })
                .await;
        }
        // SSH/shell gets the same graceful stage a session stop gives a CLI:
        // EOF first (a shell at its prompt exits at once), the guarded stop
        // only if it is still there after [`GRACEFUL_WAIT`].
        if record.spec().source() == Source::Shell {
            let grace = (Instant::now() + GRACEFUL_WAIT).min(deadline);
            let _ = tokio::time::timeout_at(
                grace,
                self.client.request_launch(
                    &target,
                    ControlOp::Keys {
                        keys: vec!["C-d".into()],
                    },
                ),
            )
            .await;
            let exited = loop {
                if self.stop.is_cancelled() || Instant::now() >= grace {
                    break false;
                }
                match self.probe(&record, grace).await {
                    Observation::Exited => break true,
                    Observation::Unavailable | Observation::Running => self.pause(grace).await,
                }
            };
            if exited {
                return self
                    .work(move |store| {
                        store
                            .finish_cancel(authority, Observation::Exited)
                            .map_err(Error::Store)
                    })
                    .await;
            }
        }
        // Exactly one kill attempt per durable cancel intent. Even a timeout or
        // missing ACK can follow an applied kill; later requests only observe.
        let _ = tokio::time::timeout_at(
            deadline,
            self.client
                .request_launch(&target, ControlOp::Kill { force: false }),
        )
        .await;
        let observed = loop {
            if self.stop.is_cancelled() || Instant::now() >= deadline {
                break Observation::Unavailable;
            }
            match self.probe(&record, deadline).await {
                Observation::Exited => break Observation::Exited,
                Observation::Unavailable | Observation::Running => self.pause(deadline).await,
            }
        };
        self.work(move |store| {
            store
                .finish_cancel(authority, observed)
                .map_err(Error::Store)
        })
        .await
    }

    async fn pause(&self, deadline: Instant) {
        tokio::select! {
            _ = self.stop.cancelled() => {},
            _ = tokio::time::sleep_until((Instant::now() + self.limits.poll_interval).min(deadline)) => {}
        }
    }

    // ------------------------------------------------------------ session stop
    async fn stop_session(
        &mut self,
        uid: String,
        candidate: StopCandidate,
    ) -> Result<StopOutcome, Error> {
        let outcome = match candidate {
            StopCandidate::Instance(target) => self.stop_instance(&uid, *target).await?,
            StopCandidate::Exited => StopOutcome::new(&uid, StopStage::AlreadyExited),
            StopCandidate::Unknown => StopOutcome::new(&uid, StopStage::Unknown),
            StopCandidate::NoInstance => {
                // A retained receipt that declared or bound exactly this UID and
                // is durably Exited still answers "already exited" after the host
                // record was cleaned (also off Linux, where identity memory is
                // unavailable). Anything else is not evidence of any kind.
                let records = self
                    .work(|store| store.list(0, usize::MAX).map_err(Error::Store))
                    .await?;
                let exited = records.iter().find(|record| {
                    record.state() == State::Exited
                        && (record.declared_uid() == Some(uid.as_str())
                            || record
                                .binding()
                                .is_some_and(|binding| binding.spec().uid() == uid))
                });
                match exited {
                    Some(record) => StopOutcome {
                        name: Some(record.host_name().to_owned()),
                        instance_id: Some(record.instance_id().to_owned()),
                        record_id: Some(record.record_id().to_owned()),
                        ..StopOutcome::new(&uid, StopStage::AlreadyExited)
                    },
                    None => StopOutcome::new(&uid, StopStage::NoInstance),
                }
            }
        };
        Ok(outcome)
    }

    /// The receipt this Web process holds for the exact host instance, if any.
    /// Declared identities (Claude `--session-id`, resume) carry no origin
    /// launch id on the bound target, so name + instance + source identify
    /// the receipt; operator-bound targets additionally pin their launch id.
    fn receipt_for(records: Vec<Record>, target: &BoundTarget) -> Option<Record> {
        records.into_iter().find(|record| {
            record.host_name() == target.name()
                && record.instance_id() == target.instance_id()
                && host_source(record.spec().source()) == target.source()
                && target
                    .origin_launch_id()
                    .is_none_or(|launch| launch == record.launch_id())
        })
    }

    /// Exit evidence for the exact instance only. With a receipt this is the
    /// same launch-guarded status (plus the owned Child reaper) `cancel`
    /// trusts; without one, the host's own record: a cleaned record after a
    /// live guarded probe means that host finished, a replaced instance never
    /// counts as exit.
    async fn instance_exited(
        &mut self,
        record: Option<&Record>,
        target: &BoundTarget,
        deadline: Instant,
    ) -> bool {
        if let Some(record) = record {
            return self.probe(record, deadline).await == Observation::Exited;
        }
        match tokio::time::timeout_at(deadline, self.client.probe(target.name())).await {
            Ok(Ok(observation)) => {
                observation.exited
                    && observation.instance_id.as_deref() == Some(target.instance_id())
            }
            Ok(Err(ptyhost_client::Error::NotFound)) => true,
            _ => false,
        }
    }

    async fn wait_exit(
        &mut self,
        record: Option<&Record>,
        target: &BoundTarget,
        deadline: Instant,
    ) -> bool {
        loop {
            if self.instance_exited(record, target, deadline).await {
                return true;
            }
            if self.stop.is_cancelled() || Instant::now() >= deadline {
                return false;
            }
            self.pause(deadline).await;
        }
    }

    /// Record the observed exit on the receipt now instead of at the next
    /// list/get refresh. A fresh deadline: an expired one would read as
    /// Unavailable and downgrade the receipt to Uncertain.
    async fn persist_exit(&mut self, record: Option<&Record>) {
        let Some(record) = record else {
            return;
        };
        // The exact instance's exit was just observed (guarded Info
        // `exited`, or the owned Child reaped). Persist that observation
        // directly: re-probing here can race the host's own cleanup (record
        // and socket gone before the reaper tick) and would downgrade the
        // receipt to Uncertain right after a confirmed stop.
        let evidence = ObservationEvidence::new(record, Observation::Exited);
        let persisted = self
            .work(move |store| store.observe(evidence).map_err(Error::Store))
            .await;
        if persisted.is_err() {
            let _ = self
                .refresh(record.clone(), Instant::now() + self.limits.probe_timeout)
                .await;
        }
        self.targets.remove(record.record_id());
    }

    async fn stop_instance(
        &mut self,
        uid: &str,
        target: BoundTarget,
    ) -> Result<StopOutcome, Error> {
        let records = self
            .work(|store| store.list(0, usize::MAX).map_err(Error::Store))
            .await?;
        let record = Self::receipt_for(records, &target);
        let mut outcome = StopOutcome {
            name: Some(target.name().to_owned()),
            instance_id: Some(target.instance_id().to_owned()),
            record_id: record.as_ref().map(|record| record.record_id().to_owned()),
            ..StopOutcome::new(uid, StopStage::Uncertain)
        };
        let finish = |mut outcome: StopOutcome, stage: StopStage| {
            outcome.stage = stage;
            outcome.stopped = matches!(
                stage,
                StopStage::Graceful | StopStage::Stopped | StopStage::AlreadyExited
            );
            outcome
        };
        let probe = Instant::now() + self.limits.probe_timeout;
        if self.instance_exited(record.as_ref(), &target, probe).await {
            self.persist_exit(record.as_ref()).await;
            return Ok(finish(outcome, StopStage::AlreadyExited));
        }
        // Graceful stage: EOF through the guarded input path,
        // sending `C-d`, bounded per attempt. A failed send
        // is not exit evidence; only the exact instance's status is.
        for _ in 0..GRACEFUL_ATTEMPTS {
            if self.stop.is_cancelled() {
                return Ok(outcome);
            }
            outcome.graceful_attempts += 1;
            let _ = tokio::time::timeout(
                self.limits.probe_timeout,
                self.client.request_bound(
                    &target,
                    ControlOp::Keys {
                        keys: vec!["C-d".into()],
                    },
                ),
            )
            .await;
            let deadline = Instant::now() + GRACEFUL_WAIT;
            if self.wait_exit(record.as_ref(), &target, deadline).await {
                self.persist_exit(record.as_ref()).await;
                return Ok(finish(outcome, StopStage::Graceful));
            }
        }
        // Guarded stop: for a receipt this is the durable `term/kill` path
        // (persist cancel → retire leases → one host-performed HUP → exact
        // exit evidence); without one, the host's own guarded `kill`. Neither
        // signals a PID from here.
        match &record {
            Some(record) => {
                let cancelled = self
                    .cancel(record.record_id().into(), record.instance_id().into())
                    .await?;
                if cancelled.state() == State::Exited {
                    return Ok(finish(outcome, StopStage::Stopped));
                }
                Ok(outcome)
            }
            None => {
                let deadline = Instant::now() + self.limits.cancel_timeout;
                let _ = tokio::time::timeout_at(
                    deadline,
                    self.client
                        .request_bound(&target, ControlOp::Kill { force: false }),
                )
                .await;
                if self.wait_exit(None, &target, deadline).await {
                    return Ok(finish(outcome, StopStage::Stopped));
                }
                Ok(outcome)
            }
        }
    }
}

fn host_source(source: Source) -> ptyhost_client::Source {
    match source {
        Source::Claude => ptyhost_client::Source::Claude,
        Source::Codex => ptyhost_client::Source::Codex,
        Source::Grok => ptyhost_client::Source::Grok,
        Source::Opencode => ptyhost_client::Source::Opencode,
        Source::Agy => ptyhost_client::Source::Agy,
        Source::Kiro => ptyhost_client::Source::Kiro,
        Source::Codebuddy => ptyhost_client::Source::Codebuddy,
        Source::Droid => ptyhost_client::Source::Droid,
        Source::Omp => ptyhost_client::Source::Omp,
        Source::Shell => ptyhost_client::Source::Shell,
    }
}

fn binding_observation(
    record: &Record,
    binding: Option<&NativeBindingState>,
) -> BindingObservation {
    match binding {
        Some(NativeBindingState::Bound(binding))
            if binding.source() == host_source(record.spec().source())
                && binding.launch_id() == record.launch_id()
                && binding.instance_id() == record.instance_id() =>
        {
            match BindingSpec::new(
                record.spec().source(),
                binding.sid().into(),
                binding.uid().into(),
            ) {
                Ok(spec) => BindingObservation::Confirmed(spec),
                Err(_) => BindingObservation::Conflict,
            }
        }
        Some(NativeBindingState::Bound(_) | NativeBindingState::Invalid) => {
            BindingObservation::Conflict
        }
        _ => BindingObservation::Unavailable,
    }
}

fn binding_store_error(error: store::Error) -> Error {
    if error == store::Error::Conflict {
        Error::BindingConflict
    } else {
        Error::Store(error)
    }
}
