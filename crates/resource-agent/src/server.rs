mod config;
mod io_window;
mod sampler;
mod wire;
mod workers;

use self::{
    config::Config,
    io_window::{Diagnostic, IoWindow, diagnostic_worker},
    sampler::{PssControl, ResourceSampler, SlowObservations},
    wire::{
        PreparedResources, Published, PublishedReport, PublishedUsage, ReportSnapshot, Response,
        serve,
    },
    workers::{
        SaveBatch, SaveQueue, spawn_bandwidth_worker, spawn_gpu_worker, spawn_pss_worker,
        spawn_sampler_worker,
    },
};
use crate::{events, memory, persistence, usage};
use process_links::{
    Report,
    agent::{CollectorStatus, Request, Resources},
    engine::Engine,
    linux::{self, Snapshot},
};
use serde_json::{Value, json};
use std::{
    fs, io,
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

pub(crate) static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

pub fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

struct State {
    published_report: PublishedReport,
    engine: Engine,
    snapshot: Snapshot,
    report: Arc<Report>,
    resources: Arc<PreparedResources>,
    status: CollectorStatus,
    forks: u64,
    execs: u64,
    exits: u64,
    diagnostic: Arc<Mutex<Diagnostic>>,
    pss_control: Arc<Mutex<PssControl>>,
}

impl State {
    fn update(&mut self, snapshot: Snapshot, resources: Resources) {
        self.report = Arc::new(self.engine.update(
            &snapshot,
            resources.sampled_at,
            self.status.clone(),
        ));
        self.snapshot = snapshot;
        self.resources = Arc::new(PreparedResources::new(resources, &self.report));
        self.publish_report();
    }

    fn refresh(&mut self) {
        self.report = Arc::new(self.engine.update(
            &self.snapshot,
            self.resources.raw().sampled_at,
            self.status.clone(),
        ));
        self.resources = self.resources.rebind(&self.report);
        self.publish_report();
    }

    fn publish_report(&self) {
        let records = self.engine.connections.records();
        let health = self.health();
        let previous = {
            let mut published = self
                .published_report
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let old = &published.report;
            let sequence = old.sequence + u64::from(!old.records.ptr_eq(&records));
            let next = Published {
                report: Arc::new(ReportSnapshot {
                    epoch: old.epoch,
                    sequence,
                    report: self.report.clone(),
                    records,
                }),
                health,
            };
            std::mem::replace(&mut *published, next)
        };
        drop(previous);
    }

    fn health(&self) -> Value {
        json!({"service":"resource-agent", "version":1, "node_id":self.engine.node_id,
            "boot_id":self.engine.boot_id, "sampled_at":self.report.sampled_at,
            "collector":self.status,"processes":self.snapshot.entries.len(),
            "fork_events":self.forks,"exec_events":self.execs,"exit_events":self.exits,"pss":self.pss_control.lock().unwrap_or_else(|e| e.into_inner()).health()})
    }

    fn handle(
        state: &Mutex<Self>,
        published: &PublishedReport,
        usage: &PublishedUsage,
        request: Request,
    ) -> Result<Response, &'static str> {
        let lock_state = || state.lock().unwrap_or_else(|e| e.into_inner());
        let read_report = || {
            Response::Report(
                published
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .report
                    .clone(),
            )
        };
        match request {
            Request::Usage => Ok(Response::Usage(
                usage.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            )),
            Request::Report => Ok(read_report()),
            Request::Health => {
                let mut health = published
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .health
                    .clone();
                health["runtime_log"] = crate::runtime_log::snapshot();
                Ok(Response::Value(health))
            }
            Request::PssDemand { session, inclusive } => {
                let state = lock_state();
                let mut control = state.pss_control.lock().unwrap_or_else(|e| e.into_inner());
                control
                    .demands
                    .retain(|(_, _, deadline)| *deadline > Instant::now());
                let same = |a: &process_links::Session, b: &process_links::Session| {
                    a.node_id == b.node_id && a.source == b.source && a.sid == b.sid
                };
                if let Some((_, _, deadline)) = control
                    .demands
                    .iter_mut()
                    .find(|(s, i, _)| same(s, &session) && *i == inclusive)
                {
                    *deadline = Instant::now() + Duration::from_secs(30);
                } else {
                    control.demands.push((
                        session,
                        inclusive,
                        Instant::now() + Duration::from_secs(30),
                    ));
                }
                Ok(Response::Value(json!({"lease_seconds":30})))
            }
            Request::Probe {
                enabled,
                lease_id,
                lease_seconds,
            } => {
                let state = lock_state();
                let mut diagnostic = state.diagnostic.lock().unwrap_or_else(|e| e.into_inner());
                if !diagnostic.supported {
                    return Err("此机器不支持临时 I/O 探测");
                }
                diagnostic
                    .leases
                    .retain(|_, deadline| *deadline > Instant::now());
                let was_active = diagnostic.deadline.is_some_and(|d| d > Instant::now());
                if enabled {
                    if lease_id.is_some() || !diagnostic.leases.contains_key(&None) {
                        let seconds = if lease_id.is_some() {
                            lease_seconds.unwrap_or(60).clamp(1, 60)
                        } else {
                            60
                        };
                        diagnostic
                            .leases
                            .insert(lease_id, Instant::now() + Duration::from_secs(seconds));
                    }
                } else if lease_id.is_some() {
                    diagnostic.leases.remove(&lease_id);
                } else {
                    diagnostic.leases.clear();
                }
                diagnostic.deadline = diagnostic.leases.values().copied().max();
                if diagnostic.deadline.is_some() && !was_active {
                    diagnostic.state = "starting";
                    diagnostic.window = IoWindow::new(true);
                    diagnostic.lost.store(0, Ordering::Relaxed);
                } else if diagnostic.deadline.is_none() {
                    if matches!(diagnostic.state, "starting" | "active") {
                        diagnostic.state = "stopping";
                    }
                    diagnostic.window = IoWindow::new(false);
                }
                Ok(Response::Value(diagnostic.value()))
            }
            request @ (Request::Resources | Request::SessionResources { .. }) => {
                let session = match request {
                    Request::SessionResources { session, inclusive } => Some((session, inclusive)),
                    _ => None,
                };
                let state = lock_state();
                let diagnostic = state.diagnostic.lock().unwrap_or_else(|e| e.into_inner());
                Ok(Response::Resources {
                    resources: state.resources.clone(),
                    session,
                    diagnostic: diagnostic.value(),
                    io_active: diagnostic.state == "active"
                        && diagnostic.deadline.is_some_and(|d| d > Instant::now()),
                })
            }
            Request::Catalog(catalog) => {
                let mut state = lock_state();
                if catalog.node_id != state.engine.node_id
                    || catalog.boot_id != state.engine.boot_id
                {
                    return Err("catalog belongs to another node or boot");
                }
                if catalog != state.engine.catalog {
                    state.engine.catalog(catalog);
                    state.refresh();
                }
                Ok(read_report())
            }
            Request::Publish(published) => {
                let mut state = lock_state();
                let State {
                    engine, snapshot, ..
                } = &mut *state;
                engine.publish(published, snapshot);
                state.refresh();
                Ok(read_report())
            }
        }
    }
}

pub fn run() -> io::Result<()> {
    let config = Arc::new(Config::load()?);
    crate::runtime_log::init(
        Some(config.state.with_extension("runtime-logs")),
        "resource-agent",
        json!({"node_id":config.node_id}),
    );
    crate::runtime_log::emit(
        "info",
        "resource.started",
        json!({"events":config.events,"io_events":config.io_events}),
    );
    fs::create_dir_all(
        config
            .state
            .parent()
            .ok_or_else(|| io::Error::other("state parent required"))?,
    )?;
    fs::create_dir_all(
        config
            .socket
            .parent()
            .ok_or_else(|| io::Error::other("socket parent required"))?,
    )?;
    // One writer per state directory. A second instance must never unlink a live socket.
    use std::os::fd::AsRawFd;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(config.state.with_extension("lock"))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::other("resource-agent state is already in use"));
    }
    if UnixStream::connect(&config.socket).is_ok() {
        return Err(io::Error::other("socket is already in use"));
    }
    if let Err(e) = fs::remove_file(&config.socket)
        && e.kind() != io::ErrorKind::NotFound
    {
        return Err(e);
    }
    let listener = UnixListener::bind(&config.socket)?;
    fs::set_permissions(&config.socket, fs::Permissions::from_mode(0o600))?;
    if unsafe { libc::geteuid() } == 0 {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(config.socket.as_os_str().as_bytes())?;
        if unsafe { libc::chown(path.as_ptr(), config.uid, u32::MAX) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    listener.set_nonblocking(true)?;
    let snapshot = linux::collect_uid(&config.proc_root, config.uid);
    if snapshot.boot_id.is_empty() {
        return Err(io::Error::other("cannot read Linux boot identity"));
    }
    let (store, saved) = persistence::Store::open(
        &config.state,
        &config.node_id,
        &snapshot.boot_id,
        &snapshot,
        now(),
        config.connection_retention_seconds,
    )?;
    let mut engine = Engine::new(config.node_id.clone(), snapshot.boot_id.clone(), saved);
    engine.connections.retention_seconds = config.connection_retention_seconds;
    let status = CollectorStatus {
        service: "resource-agent".into(),
        events: if config.events {
            "starting"
        } else {
            "disabled"
        }
        .into(),
        lost_events: 0,
        ssh_connections: false,
    };
    let io_enabled = config.events && config.io_events && config.proc_root == Path::new("/proc");
    let diagnostic = Arc::new(Mutex::new(Diagnostic {
        supported: config.events && config.proc_root == Path::new("/proc"),
        deadline: io_enabled.then(|| Instant::now() + Duration::from_secs(60)),
        leases: io_enabled
            .then(|| (None, Instant::now() + Duration::from_secs(60)))
            .into_iter()
            .collect(),
        state: if io_enabled { "starting" } else { "off" },
        window: IoWindow::new(io_enabled),
        lost: Arc::new(AtomicU64::new(0)),
    }));
    let io_window = IoWindow::new(false);
    let mut sampler = ResourceSampler::default();
    let pss_control = Arc::new(Mutex::new(PssControl::default()));
    let slow_cache = Arc::new(Mutex::new(SlowObservations::default()));
    let data = sampler.collect(
        &config.proc_root,
        &snapshot,
        &config.node_id,
        (&io_window, 0),
        &SlowObservations::default(),
        now(),
    );
    let report = Arc::new(engine.update(&snapshot, data.sampled_at, status.clone()));
    let published_report = Arc::new(Mutex::new(Published {
        report: Arc::new(ReportSnapshot {
            epoch: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            sequence: 0,
            report: report.clone(),
            records: engine.connections.records(),
        }),
        health: Value::Null,
    }));
    let (usage, usage_store) = usage::Ledger::open(
        &config.state.with_extension("usage.json"),
        &config.node_id,
        now(),
    )?;
    let published_usage = Arc::new(Mutex::new(Arc::new(usage.snapshot())));
    let state = Arc::new(Mutex::new(State {
        published_report: published_report.clone(),
        engine,
        snapshot,
        resources: Arc::new(PreparedResources::new(data, &report)),
        report,
        status,
        forks: 0,
        execs: 0,
        exits: 0,
        diagnostic: diagnostic.clone(),
        pss_control: pss_control.clone(),
    }));
    state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .publish_report();
    let (sender, receiver) = mpsc::sync_channel(8192);
    let lost = Arc::new(AtomicU64::new(0));
    let mut tracer = if config.events {
        match events::start(config.uid, sender, lost.clone()) {
            Ok(child) => Some(child),
            Err(error) => {
                crate::runtime_log::emit(
                    "error",
                    "resource.collector_unavailable",
                    json!({"error_kind":error.kind().to_string()}),
                );
                state.lock().unwrap().status.events = "unavailable".into();
                None
            }
        }
    } else {
        None
    };
    let io_control = diagnostic.clone();
    let io_uid = config.uid;
    let io_worker = std::thread::spawn(move || diagnostic_worker(io_uid, io_control));
    unsafe {
        libc::signal(libc::SIGTERM, stop as *const () as usize);
        libc::signal(libc::SIGINT, stop as *const () as usize);
    }
    let slow_budget = match memory::slow_cpu_budget() {
        Ok(path) => path,
        Err(error) => {
            crate::runtime_log::emit(
                "warn",
                "resource.slow_cpu_budget_failed",
                json!({"error":error.to_string()}),
            );
            None
        }
    };
    // Demand expires independently of browser disconnects. No demand means no walks.
    let pss_worker = Some(spawn_pss_worker(
        config.proc_root.clone(),
        state.clone(),
        slow_cache.clone(),
        pss_control.clone(),
        slow_budget.clone(),
    ));
    let bandwidth_worker = (config.memory_bandwidth && config.proc_root == Path::new("/proc"))
        .then(|| {
            spawn_bandwidth_worker(
                state.clone(),
                slow_cache.clone(),
                config.node_id.clone(),
                slow_budget.clone(),
            )
        });
    let gpu_worker = (config.proc_root == Path::new("/proc"))
        .then(|| spawn_gpu_worker(state.clone(), slow_cache.clone(), slow_budget.clone()));
    let saves = Arc::new(SaveQueue::default());
    saves.submit(SaveBatch {
        attribution: state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .engine
            .saved(),
        usage: None,
        final_save: false,
    });
    let pending_saves = saves.clone();
    let worker_usage = published_usage.clone();
    let save_worker = std::thread::Builder::new()
        .name("resource-persistence".into())
        .spawn(move || pending_saves.run(store, usage_store, &worker_usage))?;
    let sampler_budget = slow_budget
        .as_ref()
        .and_then(|path| path.parent())
        .map(|path| path.join("fast-sampler"));
    let worker = spawn_sampler_worker(
        receiver,
        lost,
        state.clone(),
        config.clone(),
        slow_cache,
        diagnostic,
        sampler,
        usage,
        saves.clone(),
        sampler_budget,
    );
    // Reuse a fixed set of request threads and their allocator arenas. Blocking
    // enqueue applies backpressure without rejecting otherwise valid requests.
    let (requests, pending) = mpsc::sync_channel::<UnixStream>(32);
    let pending = Arc::new(Mutex::new(pending));
    let mut request_workers = Vec::new();
    for index in 0..4 {
        let pending = pending.clone();
        let state = state.clone();
        let published = published_report.clone();
        let published_usage = published_usage.clone();
        let uid = config.uid;
        let worker = std::thread::Builder::new()
            .name(format!("resource-request-{index}"))
            .spawn(move || {
                loop {
                    let stream = pending.lock().unwrap_or_else(|e| e.into_inner()).recv();
                    let Ok(stream) = stream else { break };
                    let started = Instant::now();
                    let result = serve(stream, &state, &published, &published_usage, uid);
                    if result.is_err() || started.elapsed() >= Duration::from_secs(2) {
                        crate::runtime_log::emit(
                            "warn",
                            "resource.request",
                            json!({"duration_ms":started.elapsed().as_millis(),
                            "error_kind":result.err().map(|e|e.kind().to_string())}),
                        );
                    }
                }
            })?;
        request_workers.push(worker);
    }
    let mut pfd = libc::pollfd {
        fd: listener.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    while !STOP.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                if requests.send(stream).is_err() {
                    break;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                pfd.revents = 0;
                let rc = unsafe { libc::poll(&mut pfd, 1, 200) };
                if rc < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() != io::ErrorKind::Interrupted {
                        crate::runtime_log::emit(
                            "error",
                            "resource.accept_failed",
                            json!({"error_kind": err.kind().to_string()}),
                        );
                        STOP.store(true, Ordering::Relaxed);
                    }
                }
            }
            Err(error) => {
                crate::runtime_log::emit(
                    "error",
                    "resource.accept_failed",
                    json!({"error_kind":error.kind().to_string()}),
                );
                STOP.store(true, Ordering::Relaxed);
            }
        }
    }
    drop(requests);
    for worker in request_workers {
        let _ = worker.join();
    }
    let tracer_result = (|| {
        if let Some(child) = tracer.as_mut() {
            unsafe {
                libc::kill(child.id() as i32, libc::SIGINT);
            }
            let until = Instant::now() + Duration::from_secs(2);
            while child.try_wait()?.is_none() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(20));
            }
            if child.try_wait()?.is_none() {
                child.kill()?;
            }
            child.wait()?;
        }
        Ok(())
    })();
    let _ = io_worker.join();
    let usage = worker
        .join()
        .map_err(|_| io::Error::other("resource sampler stopped unexpectedly"));
    saves.submit(SaveBatch {
        attribution: state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .engine
            .saved(),
        usage: usage.as_ref().ok().map(usage::Ledger::snapshot),
        final_save: true,
    });
    if let Some(worker) = pss_worker {
        let _ = worker.join();
    }
    if let Some(worker) = bandwidth_worker {
        let _ = worker.join();
    }
    if let Some(worker) = gpu_worker {
        let _ = worker.join();
    }
    let saved = save_worker
        .join()
        .map_err(|_| io::Error::other("resource persistence stopped unexpectedly"))
        .and_then(|result| result);
    let removed = fs::remove_file(&config.socket);
    tracer_result.and(saved).and(usage.map(|_| ())).and(removed)
}
