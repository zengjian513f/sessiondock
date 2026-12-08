use crate::{
    bandwidth,
    events::{self, Event},
    gpu, io_events, memory, persistence, usage,
};
use process_links::{
    Process, Report,
    agent::{CollectorStatus, Request, Resources, Sample},
    connections::Records,
    engine::{Engine, SaveSnapshot},
    linux::{self, Snapshot},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, BufRead, BufReader, BufWriter, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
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
struct Config {
    node_id: String,
    uid: u32,
    proc_root: PathBuf,
    socket: PathBuf,
    state: PathBuf,
    events: bool,
    io_events: bool,
    memory_bandwidth: bool,
    connection_retention_seconds: f64,
}
impl Config {
    fn load() -> io::Result<Self> {
        let mut args = std::env::args().skip(1);
        let mut options = BTreeMap::new();
        while let Some(key) = args.next() {
            if key == "--help" {
                println!(
                    "resource-agent --node-id-file PATH --uid UID [--socket PATH] [--state PATH] [--proc-root PATH] [--events auto|off] [--io-events off|on (default off)] [--memory-bandwidth off|on (default off)] [--connection-retention-seconds SECONDS (default 86400)]\nLocal JSON-line API: health, report, resources, catalog, publish, probe (60-second lease). Never signals workloads or changes allocation; memory bandwidth uses monitor-only thread groups."
                );
                std::process::exit(0);
            }
            if ![
                "--node-id-file",
                "--uid",
                "--socket",
                "--state",
                "--proc-root",
                "--events",
                "--io-events",
                "--memory-bandwidth",
                "--connection-retention-seconds",
            ]
            .contains(&key.as_str())
            {
                return Err(io::Error::other(format!("unknown option {key}")));
            }
            options.insert(
                key,
                args.next()
                    .ok_or_else(|| io::Error::other("missing option value"))?,
            );
        }
        let node_file = options
            .get("--node-id-file")
            .ok_or_else(|| io::Error::other("--node-id-file required"))?;
        let node_id = fs::read_to_string(node_file)?.trim().to_owned();
        if node_id.len() != 32
            || !node_id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(io::Error::other("invalid node identity"));
        }
        let uid = options
            .get("--uid")
            .ok_or_else(|| io::Error::other("--uid required"))?
            .parse()
            .map_err(io::Error::other)?;
        let event_mode = options
            .get("--events")
            .map(String::as_str)
            .unwrap_or("auto");
        if !["auto", "off"].contains(&event_mode) {
            return Err(io::Error::other("events must be auto or off"));
        }
        let io_mode = options
            .get("--io-events")
            .map(String::as_str)
            .unwrap_or("off");
        if !["on", "off"].contains(&io_mode) {
            return Err(io::Error::other("io-events must be on or off"));
        }
        let bandwidth_mode = options
            .get("--memory-bandwidth")
            .map(String::as_str)
            .unwrap_or("off");
        if !["on", "off"].contains(&bandwidth_mode) {
            return Err(io::Error::other("memory-bandwidth must be on or off"));
        }
        let retention: f64 = options
            .get("--connection-retention-seconds")
            .cloned()
            .or_else(|| std::env::var("RESOURCE_AGENT_CONNECTION_RETENTION_SECONDS").ok())
            .map(|v| v.parse().map_err(io::Error::other))
            .transpose()?
            .unwrap_or(process_links::connections::DEFAULT_RETENTION_SECONDS);
        if !retention.is_finite() || retention <= 0.0 {
            return Err(io::Error::other(
                "connection retention must be finite and positive",
            ));
        }
        Ok(Self {
            connection_retention_seconds: retention,
            memory_bandwidth: bandwidth_mode == "on",
            io_events: io_mode == "on",
            node_id,
            uid,
            proc_root: options
                .get("--proc-root")
                .map_or_else(|| PathBuf::from("/proc"), PathBuf::from),
            socket: options
                .get("--socket")
                .map_or_else(process_links::agent::socket_path, PathBuf::from),
            state: options.get("--state").map_or_else(
                || PathBuf::from("/var/lib/resource-agent/state.json"),
                PathBuf::from,
            ),
            events: event_mode == "auto",
        })
    }
}
struct Diagnostic {
    supported: bool,
    deadline: Option<Instant>,
    leases: BTreeMap<Option<String>, Instant>,
    state: &'static str,
    window: IoWindow,
    lost: Arc<AtomicU64>,
}
impl Diagnostic {
    fn value(&self) -> Value {
        let remaining = self
            .deadline
            .map(|d| {
                d.saturating_duration_since(Instant::now())
                    .as_secs_f64()
                    .ceil() as u64
            })
            .unwrap_or(0);
        json!({"state": if !self.supported { "unsupported" } else { self.state }, "remaining_seconds":remaining,
            "error": if self.state == "failed" { Some("探测启动失败或已异常停止，请检查采集服务日志") } else { None }})
    }
}
fn diagnostic_worker(uid: u32, control: Arc<Mutex<Diagnostic>>) {
    let mut child: Option<std::process::Child> = None;
    let mut receiver = None;
    let mut sent_deadline = None;
    loop {
        let mut d = control.lock().unwrap_or_else(|e| e.into_inner());
        d.leases.retain(|_, deadline| *deadline > Instant::now());
        d.deadline = d.leases.values().copied().max();
        let expired = d
            .deadline
            .is_some_and(|deadline| deadline <= Instant::now());
        if STOP.load(Ordering::Relaxed) || expired || d.deadline.is_none() {
            d.deadline = None;
            d.leases.clear();
            d.window = IoWindow::new(false);
            if let Some(mut running) = child.take() {
                let failed = d.state == "failed";
                d.state = "stopping";
                drop(d);
                // No pinned objects: reaping the helper closes and detaches every link.
                let _ = running.kill();
                let _ = running.wait();
                receiver = None;
                d = control.lock().unwrap_or_else(|e| e.into_inner());
                d.state = if failed { "failed" } else { "off" };
            } else if d.state == "stopping" {
                d.state = "off";
            }
            if STOP.load(Ordering::Relaxed) {
                break;
            }
        } else if child.is_none() {
            let (sender, rx) = mpsc::sync_channel(128);
            match io_events::start(uid, sender, d.lost.clone()) {
                Ok(running) => {
                    child = Some(running);
                    sent_deadline = None;
                    receiver = Some(rx);
                }
                Err(error) => {
                    crate::runtime_log::emit(
                        "error",
                        "resource.probe_start_failed",
                        json!({"error_kind":error.kind().to_string()}),
                    );
                    d.deadline = None;
                    d.leases.clear();
                    d.state = "failed";
                    d.window = IoWindow::new(false);
                }
            }
        }
        if let (Some(running), Some(deadline)) = (child.as_mut(), d.deadline)
            && sent_deadline != Some(deadline)
        {
            if io_events::renew(running, deadline.saturating_duration_since(Instant::now())).is_ok()
            {
                sent_deadline = Some(deadline);
            } else {
                d.state = "failed";
                d.deadline = None;
                d.leases.clear();
            }
        }
        if let Some(rx) = &receiver {
            for event in rx.try_iter() {
                match &event {
                    io_events::Event::Ready => d.state = "active",
                    io_events::Event::Failed => {
                        d.state = "failed";
                        d.deadline = None;
                        d.leases.clear();
                    }
                    _ => {}
                }
                let lost = d.lost.load(Ordering::Relaxed);
                d.window.observe(event, lost);
            }
        }
        if let Some(running) = child.as_mut()
            && let Ok(Some(_)) = running.try_wait()
        {
            child = None;
            receiver = None;
            if d.deadline.is_some() {
                d.state = "failed";
            }
            d.deadline = None;
            d.leases.clear();
            d.window = IoWindow::new(false);
        }
        drop(d);
        std::thread::sleep(Duration::from_millis(50));
    }
}
struct PreparedResources {
    raw: Resources,
    active_sessions: std::sync::OnceLock<Vec<Value>>,
    inactive: std::sync::OnceLock<Resources>,
}
impl PreparedResources {
    fn new(mut raw: Resources, report: &Report) -> Self {
        let processes: BTreeSet<_> = raw.samples.iter().map(|sample| &sample.process).collect();
        raw.bindings = report
            .bindings
            .iter()
            .filter(|binding| processes.contains(&binding.process))
            .cloned()
            .collect();
        raw.sessions.clear();
        Self {
            raw,
            active_sessions: std::sync::OnceLock::new(),
            inactive: std::sync::OnceLock::new(),
        }
    }
    fn rebind(self: &Arc<Self>, report: &Report) -> Arc<Self> {
        let processes: BTreeSet<_> = self
            .raw
            .samples
            .iter()
            .map(|sample| &sample.process)
            .collect();
        let bindings: Vec<_> = report
            .bindings
            .iter()
            .filter(|binding| processes.contains(&binding.process))
            .collect();
        if serde_json::to_vec(&bindings).ok() == serde_json::to_vec(&self.raw.bindings).ok() {
            return self.clone();
        }
        Arc::new(Self::new(self.raw.clone(), report))
    }
    fn raw(&self) -> &Resources {
        &self.raw
    }
    fn active_sessions(&self) -> &[Value] {
        self.active_sessions
            .get_or_init(|| process_links::resource_summary::sessions(&self.raw))
    }
    fn inactive(&self) -> &Resources {
        self.inactive.get_or_init(|| {
            let mut resources = self.raw.clone();
            let unavailable = metric(Value::Null, "unavailable", "临时探测未开启或正在启动");
            for sample in &mut resources.samples {
                for (name, _, _, _) in IO_METRICS {
                    sample.metrics.insert(name.into(), unavailable.clone());
                }
            }
            for (name, _, _, _) in IO_METRICS {
                resources
                    .metric_availability
                    .insert(name.into(), unavailable.clone());
            }
            resources.sessions = process_links::resource_summary::sessions(&resources);
            resources
        })
    }
}

// Capture immutable snapshots under the attribution lock. Large boot-long
// connection histories and resource aggregation must not hold up sampling.
enum Response {
    Value(Value),
    Report(Arc<ReportSnapshot>),
    Usage(Arc<usage::Snapshot>),
    Resources {
        resources: Arc<PreparedResources>,
        session: Option<(process_links::Session, bool)>,
        diagnostic: Value,
        io_active: bool,
    },
}
#[derive(serde::Serialize)]
struct Envelope<T> {
    ok: bool,
    result: T,
}
impl Response {
    fn write(
        self,
        writer: &mut impl Write,
        bindings_only: bool,
        cursor: Option<&str>,
    ) -> io::Result<()> {
        match self {
            Self::Value(value) => serde_json::to_writer(
                writer,
                &Envelope {
                    ok: true,
                    result: value,
                },
            )?,
            Self::Usage(snapshot) => serde_json::to_writer(
                writer,
                &Envelope {
                    ok: true,
                    result: &*snapshot,
                },
            )?,
            Self::Report(snapshot) if bindings_only => {
                let report = &snapshot.report;
                #[derive(serde::Serialize)]
                struct Bindings<'a> {
                    version: u32,
                    node_id: &'a str,
                    boot_id: &'a str,
                    supported: bool,
                    sampled_at: f64,
                    bindings: &'a [process_links::Binding],
                }
                serde_json::to_writer(
                    writer,
                    &Envelope {
                        ok: true,
                        result: Bindings {
                            version: report.version,
                            node_id: &report.node_id,
                            boot_id: &report.boot_id,
                            supported: report.supported,
                            sampled_at: report.sampled_at,
                            bindings: &report.bindings,
                        },
                    },
                )?;
            }
            Self::Report(snapshot) if cursor.is_some() => {
                #[derive(serde::Serialize)]
                struct Versioned<T> {
                    ok: bool,
                    connection_revision: String,
                    result: T,
                }
                let revision = format!("{}-{}", snapshot.epoch, snapshot.sequence);
                if cursor == Some(&revision) {
                    serde_json::to_writer(
                        writer,
                        &Versioned {
                            ok: true,
                            connection_revision: revision,
                            result: &*snapshot.report,
                        },
                    )?;
                } else {
                    serde_json::to_writer(
                        writer,
                        &Versioned {
                            ok: true,
                            connection_revision: revision,
                            result: &*snapshot,
                        },
                    )?;
                }
            }
            Self::Report(report) => serde_json::to_writer(
                writer,
                &Envelope {
                    ok: true,
                    result: &*report,
                },
            )?,
            Self::Resources {
                resources,
                session,
                diagnostic,
                io_active,
            } => {
                if let Some((session, inclusive)) = session {
                    let view = if io_active {
                        resources.raw()
                    } else {
                        resources.inactive()
                    };
                    let result = process_links::resource_summary::SessionProjection::new(
                        view, &session, inclusive, diagnostic,
                    );
                    serde_json::to_writer(&mut *writer, &Envelope { ok: true, result })?;
                    return Ok(());
                }
                #[derive(serde::Serialize)]
                struct ResourcesWire<'a, M: serde::Serialize> {
                    version: u32,
                    node_id: &'a str,
                    boot_id: &'a str,
                    sampled_at: f64,
                    availability: &'a str,
                    method: &'a str,
                    samples: &'a [Sample],
                    unavailable: &'a [String],
                    bindings: &'a [process_links::Binding],
                    metric_availability: &'a BTreeMap<String, Value>,
                    sessions: &'a [Value],
                    session_measurements: &'a [M],
                    diagnostic: &'a Value,
                }
                let (view, sessions) = if io_active {
                    (resources.raw(), resources.active_sessions())
                } else {
                    let inactive = resources.inactive();
                    (inactive, inactive.sessions.as_slice())
                };
                serde_json::to_writer(
                    writer,
                    &Envelope {
                        ok: true,
                        result: ResourcesWire {
                            version: view.version,
                            node_id: &view.node_id,
                            boot_id: &view.boot_id,
                            sampled_at: view.sampled_at,
                            availability: &view.availability,
                            method: &view.method,
                            samples: &view.samples,
                            unavailable: &view.unavailable,
                            bindings: &view.bindings,
                            metric_availability: &view.metric_availability,
                            sessions,
                            session_measurements: &view.session_measurements,
                            diagnostic: &diagnostic,
                        },
                    },
                )?;
            }
        }
        Ok(())
    }
}

// Report readers use the last completed sample without joining attribution or
// persistence work. Publishing only swaps an Arc under this short-held lock.
struct ReportSnapshot {
    epoch: u128,
    sequence: u64,
    report: Arc<Report>,
    records: Records,
}

impl serde::Serialize for ReportSnapshot {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(serde::Serialize)]
        struct Wire<'a> {
            // Engine builds the live report with an empty connections field.
            #[serde(flatten)]
            live: &'a Report,
            #[serde(
                skip_serializing_if = "Records::is_empty",
                serialize_with = "serialize_records"
            )]
            connections: &'a Records,
        }
        fn serialize_records<S: serde::Serializer>(
            records: &Records,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            serializer.collect_seq(records.values().map(|row| &row.record))
        }
        serde::Serialize::serialize(
            &Wire {
                live: &self.report,
                connections: &self.records,
            },
            serializer,
        )
    }
}

struct Published {
    report: Arc<ReportSnapshot>,
    health: Value,
}
type PublishedReport = Arc<Mutex<Published>>;
type PublishedUsage = Arc<Mutex<Arc<usage::Snapshot>>>;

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
fn metric(value: Value, status: &str, reason: &str) -> Value {
    json!({"value":value, "status":status, "reason":reason})
}
const IO_METRICS: [(&str, io_events::IoKind, &str, bool); 10] = [
    (
        "disk_read_bytes_per_second",
        io_events::IoKind::LocalRead,
        "Synchronous local regular-file VFS reads; excludes NFS, mmap, io_uring and splice; logical bytes, not physical disk traffic",
        false,
    ),
    (
        "disk_write_bytes_per_second",
        io_events::IoKind::LocalWrite,
        "Synchronous local regular-file VFS writes; excludes NFS, mmap, io_uring and splice; logical bytes, not physical disk traffic",
        false,
    ),
    (
        "network_receive_bytes_per_second",
        io_events::IoKind::TcpReceive,
        "Application TCP recvmsg payload; excludes UDP, splice and kernel/NFS wire traffic",
        false,
    ),
    (
        "network_send_bytes_per_second",
        io_events::IoKind::TcpSend,
        "Application TCP sendmsg payload; excludes UDP, splice and kernel/NFS wire traffic",
        false,
    ),
    (
        "nfs_read_bytes_per_second",
        io_events::IoKind::NfsRead,
        "Synchronous NFS VFS reads, including page-cache hits; excludes mmap/io_uring/splice; not RPC or network bytes",
        false,
    ),
    (
        "nfs_write_bytes_per_second",
        io_events::IoKind::NfsWrite,
        "Synchronous NFS VFS writes; excludes mmap/io_uring/splice; not RPC, retransmissions or network bytes",
        false,
    ),
    (
        "disk_read_operations_per_second",
        io_events::IoKind::LocalRead,
        "Successful synchronous disk file read operations including cache hits; excludes mmap/io_uring/splice; not physical device IOPS or NFS RPCs",
        true,
    ),
    (
        "disk_write_operations_per_second",
        io_events::IoKind::LocalWrite,
        "Successful synchronous disk file write operations including cache hits; excludes mmap/io_uring/splice; not physical device IOPS or NFS RPCs",
        true,
    ),
    (
        "nfs_read_operations_per_second",
        io_events::IoKind::NfsRead,
        "Successful synchronous nfs file read operations including cache hits; excludes mmap/io_uring/splice; not physical device IOPS or NFS RPCs",
        true,
    ),
    (
        "nfs_write_operations_per_second",
        io_events::IoKind::NfsWrite,
        "Successful synchronous nfs file write operations including cache hits; excludes mmap/io_uring/splice; not physical device IOPS or NFS RPCs",
        true,
    ),
];

#[derive(Clone, Copy, Default)]
struct IoBucket {
    present: bool,
    bytes_sum: f64,
    operations_sum: f64,
}

fn io_kind_index(kind: io_events::IoKind) -> usize {
    match kind {
        io_events::IoKind::LocalRead => 0,
        io_events::IoKind::LocalWrite => 1,
        io_events::IoKind::TcpReceive => 2,
        io_events::IoKind::TcpSend => 3,
        io_events::IoKind::NfsRead => 4,
        io_events::IoKind::NfsWrite => 5,
    }
}

#[derive(Clone)]
struct IoWindow {
    status: &'static str,
    indexed: Arc<BTreeMap<Process, [IoBucket; 6]>>,
    received: Option<Instant>,
    sampled_at: f64,
    generation: Option<u64>,
    lost_before: u64,
    interval_lost: u64,
}
impl IoWindow {
    fn new(enabled: bool) -> Self {
        Self {
            status: if enabled { "warming_up" } else { "unavailable" },
            indexed: Arc::default(),
            received: None,
            sampled_at: 0.0,
            generation: None,
            lost_before: 0,
            interval_lost: 0,
        }
    }
    fn update(&mut self, event: io_events::Event) {
        match event {
            io_events::Event::Ready => self.status = "warming_up",
            io_events::Event::Failed => {
                self.status = "unavailable";
                self.indexed = Arc::default();
            }
            io_events::Event::Batch {
                generation,
                samples,
            } => {
                let mut map: BTreeMap<Process, [IoBucket; 6]> = BTreeMap::new();
                for sample in samples {
                    let slot =
                        &mut map.entry(sample.process).or_default()[io_kind_index(sample.kind)];
                    slot.present = true;
                    slot.bytes_sum += sample.bytes as f64;
                    slot.operations_sum += sample.operations as f64;
                }
                self.indexed = Arc::new(map);
                self.status = "partial";
                self.received = Some(Instant::now());
                self.sampled_at = now();
                self.generation = Some(generation);
            }
        }
    }
    fn observe(&mut self, event: io_events::Event, total_lost: u64) {
        if matches!(&event, io_events::Event::Batch { .. }) {
            self.interval_lost = total_lost.saturating_sub(self.lost_before);
            self.lost_before = total_lost;
        }
        self.update(event);
    }
    fn metric(
        &self,
        kind: io_events::IoKind,
        reason: &str,
        process: Option<&Process>,
        started_at: f64,
        total_lost: u64,
        operations: bool,
    ) -> Value {
        let mut result =
            self.measurement(kind, reason, process, started_at, total_lost, operations);
        result["io_lost_events_total"] = json!(total_lost);
        result
    }
    fn measurement(
        &self,
        kind: io_events::IoKind,
        reason: &str,
        process: Option<&Process>,
        started_at: f64,
        total_lost: u64,
        operations: bool,
    ) -> Value {
        let lost = self.interval_lost + total_lost.saturating_sub(self.lost_before);
        if self.status != "partial" {
            return metric(
                Value::Null,
                self.status,
                "I/O kernel collector disabled, unsupported, failed or awaiting first complete interval",
            );
        }
        if self
            .received
            .is_none_or(|at| at.elapsed() > Duration::from_secs(6))
        {
            return metric(
                Value::Null,
                "unavailable",
                "I/O kernel collector stopped producing completed intervals",
            );
        }
        if started_at > self.sampled_at {
            return metric(
                Value::Null,
                "warming_up",
                "Process started after the latest I/O interval",
            );
        }
        if process.is_none() && lost > 0 {
            return metric(
                Value::Null,
                "unavailable",
                "I/O collector reported errors/loss; absence of a process measurement cannot imply zero",
            );
        }
        let value = process
            .map(|process| {
                let bucket = self
                    .indexed
                    .get(process)
                    .map(|buckets| buckets[io_kind_index(kind)])
                    .unwrap_or_default();
                if lost > 0 && !bucket.present {
                    Value::Null
                } else {
                    let sum = if operations {
                        bucket.operations_sum
                    } else {
                        bucket.bytes_sum
                    };
                    json!(sum / 2.0)
                }
            })
            .unwrap_or(Value::Null);
        let reason = if lost > 0 {
            format!("{reason}; collector reported {lost} errors/lost events; values are incomplete")
        } else {
            reason.to_owned()
        };
        let mut result = metric(value, "partial", &reason);
        result["interval_seconds"] = json!(2.0);
        result["sampled_at"] = json!(self.sampled_at);
        result["generation"] = json!(self.generation);
        result["io_lost_events_total"] = json!(total_lost);
        result
    }
}

#[derive(Clone, Copy)]
struct PriorSample {
    cpu_seconds: f64,
    read_bytes: Option<u64>,
    write_bytes: Option<u64>,
}

struct PriorSnapshot {
    boot_id: String,
    at: Instant,
    samples: BTreeMap<Process, PriorSample>,
}

#[derive(Default)]
struct ResourceSampler {
    writes: crate::thread_writes::ThreadWrites,
    previous: Option<PriorSnapshot>,
}
#[derive(Default)]
struct PssControl {
    demands: Vec<(process_links::Session, bool, Instant)>,
    reads: u64,
    cpu_seconds: f64,
    backlog: usize,
}
impl PssControl {
    fn health(&self) -> Value {
        json!({"demands":self.demands.iter().filter(|(_,_,d)| *d > Instant::now()).count(),
            "reads":self.reads,"cpu_seconds":self.cpu_seconds,"backlog":self.backlog})
    }
}
type PssCache = BTreeMap<Process, (Option<u64>, f64, u64)>;
#[derive(Clone, Default)]
struct GpuObservation {
    sampled_at: f64,
    processes: BTreeSet<Process>,
    result: Option<Result<Vec<gpu::GpuSample>, String>>,
}
#[derive(Clone, Default)]
struct SlowObservations {
    bandwidth: bandwidth::Observation,
    pss: PssCache,
    pss_active: BTreeMap<Process, u64>,
    gpu: GpuObservation,
}
impl ResourceSampler {
    fn collect(
        &mut self,
        root: &Path,
        snapshot: &Snapshot,
        node: &str,
        io: (&IoWindow, u64),
        slow_cache: &SlowObservations,
        sampled_at: f64,
    ) -> Resources {
        let (io, io_lost) = io;
        let sampled = Instant::now();
        let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(1) as u64;
        let previous = self
            .previous
            .as_ref()
            .filter(|prior| prior.boot_id == snapshot.boot_id);
        let elapsed = previous.map(|prior| sampled.duration_since(prior.at).as_secs_f64());
        let observation = &slow_cache.gpu;
        let (gpu_status, gpu_reason) = if root != Path::new("/proc") {
            (
                "unavailable",
                Some("GPU collection requires the live process filesystem".to_owned()),
            )
        } else if observation.result.is_none() {
            (
                "warming_up",
                Some("Waiting for first background GPU observation".to_owned()),
            )
        } else if sampled_at - observation.sampled_at > 30.0 {
            (
                "unavailable",
                Some("GPU observation is older than 30 seconds".to_owned()),
            )
        } else if let Some(Err(reason)) = &observation.result {
            ("unavailable", Some(reason.clone()))
        } else {
            ("partial", None)
        };
        let mut gpu_by_process: BTreeMap<Process, Vec<&gpu::GpuSample>> = BTreeMap::new();
        if let Some(Ok(samples)) = &observation.result {
            for sample in samples {
                gpu_by_process
                    .entry(sample.process.clone())
                    .or_default()
                    .push(sample);
            }
        }
        self.writes.begin(
            &snapshot.boot_id,
            sampled,
            snapshot.entries.values().map(|entry| entry.process.clone()),
        );
        let not_sampled_pss_30 = {
            let mut m = metric(
                Value::Null,
                "not_sampled",
                "未收到此会话的查看需求，PSS 未采样；旧节点需升级以发送需求",
            );
            m["refresh_interval_seconds"] = json!(30u64);
            m
        };
        let decorate_gpu = |mut m: Value| {
            if observation.result.is_some() {
                m["sampled_at"] = json!(observation.sampled_at);
            }
            m["refresh_interval_seconds"] = json!(10);
            m
        };
        let fixed_gpu_metric = gpu_reason
            .as_deref()
            .map(|reason| decorate_gpu(metric(Value::Null, gpu_status, reason)));
        let warming_gpu_metric = fixed_gpu_metric.is_none().then(|| {
            decorate_gpu(metric(
                Value::Null,
                "warming_up",
                "Process has not yet been included in a GPU observation",
            ))
        });
        let non_partial_io_metric = (io.status != "partial")
            .then(|| io.metric(io_events::IoKind::TcpSend, "", None, 0.0, io_lost, false));
        let mut samples = Vec::new();
        for entry in snapshot.entries.values() {
            let Some(mut sample) = basic_sample(root, &entry.process, ticks, page_size) else {
                self.writes.missing(&entry.process);
                continue;
            };
            sample.write_bytes = self.writes.sample(root, &entry.process);
            let prior = previous.and_then(|prior| prior.samples.get(&sample.process).copied());
            sample.metrics.insert(
                "cpu_cores".into(),
                rate(
                    Some(sample.cpu_seconds),
                    prior.map(|s| s.cpu_seconds),
                    elapsed,
                    "Logical CPU cores from process CPU-time delta / monotonic wall time",
                ),
            );
            for (name, value, old) in [
                (
                    "proc_storage_read_bytes_per_second",
                    sample.read_bytes,
                    prior.and_then(|s| s.read_bytes),
                ),
                (
                    "proc_storage_write_bytes_per_second",
                    sample.write_bytes,
                    prior.and_then(|s| s.write_bytes),
                ),
            ] {
                let mut value = rate(
                    value.map(|v| v as f64),
                    old.map(|v| v as f64),
                    elapsed,
                    if name == "proc_storage_write_bytes_per_second" {
                        "Observed /proc/PID/task/TID/io deltas by thread lifetime; excludes reaped-child history; missing/new threads only establish baselines; delayed writeback may differ"
                    } else {
                        "Linux /proc/PID/io storage-layer reads; distinct from local VFS/NFS logical I/O"
                    },
                );
                if value["status"] == "ok" {
                    value["status"] = json!("partial");
                }
                sample.metrics.insert(name.into(), value);
            }
            let pss_metric = if let Some(&active_interval) =
                slow_cache.pss_active.get(&sample.process)
            {
                let (mut result, pss_interval) = match slow_cache.pss.get(&sample.process).copied()
                {
                    Some((value, at, _)) => {
                        let interval_secs = active_interval;
                        let max_age = interval_secs.saturating_add(30);
                        let result = if sampled_at - at <= max_age as f64 {
                            let reason = if interval_secs > 30 {
                                format!(
                                    "Proportional resident memory from smaps_rollup; on-demand refresh approximately every {interval_secs} seconds for expensive page-table walks; never substitutes RSS"
                                )
                            } else {
                                "Proportional resident memory from smaps_rollup; on-demand refresh approximately every 30 seconds; never substitutes RSS".to_owned()
                            };
                            let mut result = metric(
                                json!(value),
                                if value.is_some() { "ok" } else { "unavailable" },
                                if value.is_some() {
                                    &reason
                                } else {
                                    "PSS 读取失败；进程可能已退出或读取权限不足"
                                },
                            );
                            result["sampled_at"] = json!(at);
                            result
                        } else {
                            metric(
                                Value::Null,
                                "queued",
                                &format!(
                                    "PSS queued for a fresh observation (target {interval_secs} seconds)"
                                ),
                            )
                        };
                        (result, interval_secs)
                    }
                    None => (
                        metric(Value::Null, "warming_up", "等待按需 PSS 首次观测"),
                        30,
                    ),
                };
                result["refresh_interval_seconds"] = json!(pss_interval);
                result
            } else {
                let pss_interval = slow_cache
                    .pss
                    .get(&sample.process)
                    .map_or(30, |&(_, _, interval_secs)| interval_secs);
                if pss_interval == 30 {
                    not_sampled_pss_30.clone()
                } else {
                    let mut m = not_sampled_pss_30.clone();
                    m["refresh_interval_seconds"] = json!(pss_interval);
                    m
                }
            };
            sample.metrics.insert("memory_pss_bytes".into(), pss_metric);
            if let Some(gpu_metric) = fixed_gpu_metric.as_ref() {
                sample
                    .metrics
                    .insert("gpu_devices".into(), gpu_metric.clone());
                sample
                    .metrics
                    .insert("gpu_memory_bytes".into(), gpu_metric.clone());
            } else if !observation.processes.contains(&sample.process) {
                let gpu_metric = warming_gpu_metric.as_ref().unwrap();
                sample
                    .metrics
                    .insert("gpu_devices".into(), gpu_metric.clone());
                sample
                    .metrics
                    .insert("gpu_memory_bytes".into(), gpu_metric.clone());
            } else {
                let gpu_samples = gpu_by_process.get(&sample.process);
                let devices: Vec<_> = gpu_samples
                    .into_iter()
                    .flatten()
                    .map(|s| &s.device_uuid)
                    .collect();
                let memory = gpu_samples
                    .into_iter()
                    .flatten()
                    .try_fold(0u64, |sum, s| sum.checked_add(s.memory_bytes?));
                sample.metrics.insert(
                    "gpu_devices".into(),
                    decorate_gpu(metric(
                        json!(devices),
                        "partial",
                        "NVIDIA compute-app residency by GPU UUID; excludes pure graphics; MPS may expose only its server; residency is not compute utilization",
                    )),
                );
                sample.metrics.insert(
                    "gpu_memory_bytes".into(),
                    decorate_gpu(metric(
                        json!(memory),
                        if memory.is_some() {
                            "partial"
                        } else {
                            "unavailable"
                        },
                        "NVIDIA compute-app framebuffer residency; unsupported/conflicting memory reports remain unknown",
                    )),
                );
                let utilization: BTreeMap<_, _> = gpu_samples
                    .into_iter()
                    .flatten()
                    .map(|g| (&g.device_uuid, g.utilization_percent))
                    .collect();
                let models: BTreeMap<_, _> = gpu_samples
                    .into_iter()
                    .flatten()
                    .filter_map(|g| g.device_name.as_ref().map(|name| (&g.device_uuid, name)))
                    .collect();
                sample.metrics.insert("gpu_utilization_by_device".into(), json!({"value":utilization,"sampled_at":observation.sampled_at,"status":"partial"}));
                sample.metrics.insert("gpu_models".into(), json!(models));
            }
            for (name, kind, reason, operations) in IO_METRICS {
                let value = match non_partial_io_metric.as_ref() {
                    Some(template) => template.clone(),
                    None => io.metric(
                        kind,
                        reason,
                        Some(&sample.process),
                        entry.started_at,
                        io_lost,
                        operations,
                    ),
                };
                sample.metrics.insert(name.into(), value);
            }
            // Reject exit/reuse during CPU, memory and GPU reads as one incarnation.
            // When ThreadWrites::sample succeeded above, it just verified stat start.
            if sample.write_bytes.is_some() || memory::matches(root, &sample.process) {
                samples.push(sample);
            }
        }
        let mut metric_availability = BTreeMap::new();
        metric_availability.insert(
            "cpu_cores".into(),
            metric(
                Value::Null,
                if elapsed.is_some() {
                    "ok"
                } else {
                    "warming_up"
                },
                "Logical CPU cores from process CPU-time deltas",
            ),
        );
        let pss_ok = samples
            .iter()
            .any(|s| s.metrics["memory_pss_bytes"]["status"] == "ok");
        metric_availability.insert(
            "memory_pss_bytes".into(),
            metric(
                Value::Null,
                if pss_ok { "partial" } else { "unavailable" },
                "Per-process smaps_rollup access determines availability",
            ),
        );
        for name in ["gpu_devices", "gpu_memory_bytes"] {
            metric_availability.insert(name.into(), metric(Value::Null, gpu_status, gpu_reason.as_deref().unwrap_or("NVIDIA compute-app residency only; excludes graphics; utilization unavailable")));
        }
        for name in [
            "proc_storage_read_bytes_per_second",
            "proc_storage_write_bytes_per_second",
        ] {
            let readable = samples
                .iter()
                .any(|s| s.metrics[name]["status"] != "unavailable");
            metric_availability.insert(name.into(), metric(Value::Null,
                if !readable {"unavailable"} else if elapsed.is_none() {"warming_up"} else {"partial"},
                if name == "proc_storage_write_bytes_per_second" {
                    "Observed /proc/PID/task/TID/io deltas by thread lifetime; excludes reaped-child history; missing/new threads only establish baselines; delayed writeback may differ"
                } else {
                    "Linux /proc/PID/io storage-layer reads; not VFS/NFS logical bytes"
                }));
        }
        for (name, kind, reason, operations) in IO_METRICS {
            let value = match non_partial_io_metric.as_ref() {
                Some(template) => template.clone(),
                None => io.metric(kind, reason, None, 0.0, io_lost, operations),
            };
            metric_availability.insert(name.into(), value);
        }
        let mut result = Resources {
            version: 1,
            node_id: node.into(),
            boot_id: snapshot.boot_id.clone(),
            sampled_at,
            availability: if snapshot.boot_id.is_empty() {
                "unavailable"
            } else {
                "observed"
            }
            .into(),
            method: "linux_proc_pss_nvidia_compute_apps_bpf_vfs_tcp".into(),
            samples,
            bindings: Vec::new(),
            metric_availability,
            sessions: Vec::new(),
            session_measurements: Vec::new(),
            unavailable: vec![
                "nfs_wire_rpc_accounting".into(),
                "complete_exited_process_accounting".into(),
            ],
        };
        for (metric_name, legacy_name) in [
            ("gpu_devices", "gpu"),
            ("memory_pss_bytes", "pss"),
            ("network_receive_bytes_per_second", "network_per_session"),
            ("nfs_read_bytes_per_second", "nfs_per_session"),
        ] {
            if result.metric_availability[metric_name]["status"] == "unavailable" {
                result.unavailable.push(legacy_name.into());
            }
        }
        let bandwidth = &slow_cache.bandwidth;
        let fresh = bandwidth.sampled_at > 0.0 && sampled_at - bandwidth.sampled_at <= 15.0;
        result.metric_availability.insert(
            bandwidth::METRIC.into(),
            metric(
                Value::Null,
                if fresh
                    && bandwidth.rows.iter().any(|row| {
                        row.metrics
                            .get(bandwidth::METRIC)
                            .is_some_and(|m| !m["value"].is_null())
                    })
                {
                    "partial"
                } else {
                    "unavailable"
                },
                if fresh {
                    &bandwidth.reason
                } else {
                    "内存带宽尚未启用、硬件不支持或采样已过期"
                },
            ),
        );
        if fresh {
            result.session_measurements = bandwidth.rows.clone();
        }
        let prior_samples = result
            .samples
            .iter()
            .map(|sample| {
                (
                    sample.process.clone(),
                    PriorSample {
                        cpu_seconds: sample.cpu_seconds,
                        read_bytes: sample.read_bytes,
                        write_bytes: sample.write_bytes,
                    },
                )
            })
            .collect();
        self.previous = Some(PriorSnapshot {
            boot_id: result.boot_id.clone(),
            at: sampled,
            samples: prior_samples,
        });
        result
    }
}
fn basic_sample(root: &Path, process: &Process, ticks: f64, page_size: u64) -> Option<Sample> {
    let dir = root.join(process.pid.to_string());
    let (cpu_seconds, rss_bytes, threads) = memory::with_small_text(&dir.join("stat"), |raw| {
        let mut fields = raw.get(raw.rfind(')')? + 1..)?.split_ascii_whitespace();
        let utime: u64 = fields.nth(11)?.parse().ok()?;
        let stime: u64 = fields.next()?.parse().ok()?;
        let threads: u64 = fields.nth(4)?.parse().ok()?;
        let start: u64 = fields.nth(1)?.parse().ok()?;
        let rss: u64 = fields.nth(1)?.parse().ok()?;
        if start != process.start {
            return None;
        }
        Some((
            (utime as f64 + stime as f64) / ticks,
            rss.saturating_mul(page_size),
            threads,
        ))
    })?;
    let read_bytes = memory::with_small_text(&dir.join("io"), |io| {
        io.lines()
            .find_map(|line| line.strip_prefix("read_bytes:")?.trim().parse::<u64>().ok())
    });
    Some(Sample {
        process: process.clone(),
        cpu_seconds,
        rss_bytes,
        threads,
        read_bytes,
        write_bytes: None, // Filled from continuous task-local observations by ResourceSampler.
        metrics: BTreeMap::new(),
    })
}
fn rate(current: Option<f64>, previous: Option<f64>, elapsed: Option<f64>, reason: &str) -> Value {
    let Some(current) = current else {
        return metric(Value::Null, "unavailable", reason);
    };
    let (Some(previous), Some(elapsed)) = (previous, elapsed) else {
        return metric(Value::Null, "warming_up", reason);
    };
    if elapsed <= 0.0 || current < previous {
        return metric(
            Value::Null,
            "warming_up",
            "Counter reset or invalid sampling interval",
        );
    }
    metric(json!((current - previous) / elapsed), "ok", reason)
}

fn serve(
    mut stream: UnixStream,
    state: &Mutex<State>,
    published: &PublishedReport,
    published_usage: &PublishedUsage,
    uid: u32,
) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    if unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut size,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    if credentials.uid != uid && credentials.uid != 0 {
        return Err(io::Error::other("peer uid denied"));
    }
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line)?;
    let started = Instant::now();
    static REQUEST_ID: AtomicU64 = AtomicU64::new(1);
    let request_id = REQUEST_ID.fetch_add(1, Ordering::Relaxed);
    #[derive(Default, serde::Deserialize)]
    struct Projection {
        connection_cursor: Option<String>,
        #[serde(default)]
        bindings_only: bool,
    }
    let projection = serde_json::from_str::<Projection>(&line).unwrap_or_default();
    let decoded = serde_json::from_str::<Request>(&line);
    let op = match &decoded {
        Ok(Request::PssDemand { .. }) => "pss_demand",
        Ok(Request::Probe { .. }) => "probe",
        Ok(Request::Catalog(_)) => "catalog",
        Ok(Request::Publish(_)) => "publish",
        Ok(Request::Health) => "health",
        Ok(Request::Usage) => "usage",
        Ok(Request::Report) => "report",
        Ok(Request::Resources) => "resources",
        Ok(Request::SessionResources { .. }) => "session_resources",
        Err(_) => "invalid",
    };
    let response = decoded
        .map_err(|_| "invalid request")
        .and_then(|request| State::handle(state, published, published_usage, request));
    if response.is_err() || op == "probe" || started.elapsed() >= Duration::from_secs(2) {
        crate::runtime_log::emit(
            if response.is_err() { "warn" } else { "info" },
            "resource.operation",
            json!({"op":op,"request_id":request_id,"ok":response.is_ok(),"duration_ms":started.elapsed().as_millis()}),
        );
    }
    let mut writer = BufWriter::new(&mut stream);
    match response {
        Ok(response) => response.write(
            &mut writer,
            projection.bindings_only,
            projection.connection_cursor.as_deref(),
        )?,
        Err(error) => serde_json::to_writer(&mut writer, &json!({"ok":false,"error":error}))?,
    }
    writer.write_all(b"\n")?;
    writer.flush()
}
struct SaveBatch {
    attribution: SaveSnapshot,
    usage: Option<usage::Snapshot>,
    final_save: bool,
}

/// One writer owns both databases. A slow transaction leaves at most one
/// pending snapshot, since the latest includes all earlier unsaved changes.
#[derive(Default)]
struct SaveQueue {
    next: Mutex<Option<SaveBatch>>,
    ready: Condvar,
}

impl SaveQueue {
    fn submit(&self, batch: SaveBatch) {
        let previous = self
            .next
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(batch);
        self.ready.notify_one();
        drop(previous);
    }

    fn run(
        &self,
        mut attribution_store: persistence::Store,
        mut usage_store: usage::Store,
        published: &PublishedUsage,
    ) -> io::Result<()> {
        loop {
            let batch = {
                let mut pending = self
                    .ready
                    .wait_while(
                        self.next.lock().unwrap_or_else(|e| e.into_inner()),
                        |pending| pending.is_none(),
                    )
                    .unwrap_or_else(|e| e.into_inner());
                pending.take().unwrap()
            };
            let final_save = batch.final_save;
            let attribution = if final_save {
                attribution_store.prepare_final_save()
            } else {
                Ok(())
            }
            .and_then(|()| attribution_store.save(batch.attribution, final_save));
            if let Err(error) = &attribution {
                crate::runtime_log::emit(
                    "error",
                    "resource.attribution_save_failed",
                    json!({"error_kind":error.kind().to_string(), "final":final_save}),
                );
            }
            let usage = if let Some(mut snapshot) = batch.usage {
                let result = if final_save {
                    usage_store.prepare_final_save()
                } else {
                    Ok(())
                }
                .and_then(|()| usage_store.save(&snapshot));
                if let Err(error) = &result {
                    crate::runtime_log::emit(
                        "error",
                        if final_save {
                            "resource.final_usage_save_failed"
                        } else {
                            "resource.usage_save_failed"
                        },
                        json!({"error_kind":error.kind().to_string()}),
                    );
                    snapshot.set_persistence_error(error);
                }
                if !final_save {
                    let previous = {
                        let mut published = published.lock().unwrap_or_else(|e| e.into_inner());
                        std::mem::replace(&mut *published, Arc::new(snapshot))
                    };
                    drop(previous);
                }
                result
            } else {
                Ok(())
            };
            if final_save {
                return attribution.and(usage);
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
    let (mut usage, usage_store) = usage::Ledger::open(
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
    let pss_worker = {
        let proc_root = config.proc_root.clone();
        let pss_state = state.clone();
        let cache = slow_cache.clone();
        let control = pss_control.clone();
        let budget = slow_budget.clone();
        Some(std::thread::spawn(move || {
            let remote = std::env::var_os("RESOURCE_AGENT_PSS_SOCKET").is_some();
            if !remote {
                memory::enter_cpu_budget(budget.as_deref());
            }
            // last observation start, measured CPU seconds, RSS at read
            let mut schedule: BTreeMap<Process, (Instant, f64, u64)> = BTreeMap::new();
            let mut heavy_ready = Instant::now();
            while !STOP.load(Ordering::Relaxed) {
                let idle = {
                    let mut c = control.lock().unwrap_or_else(|e| e.into_inner());
                    c.demands
                        .retain(|(_, _, deadline)| *deadline > Instant::now());
                    if c.demands.is_empty() {
                        c.backlog = 0;
                        true
                    } else {
                        false
                    }
                };
                if idle {
                    cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .pss_active
                        .clear();
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                }
                let (bindings, rss): (Vec<_>, BTreeMap<_, _>) = {
                    let guard = pss_state.lock().unwrap_or_else(|e| e.into_inner());
                    (
                        guard.report.bindings.clone(),
                        guard
                            .resources
                            .raw()
                            .samples
                            .iter()
                            .map(|s| (s.process.clone(), s.rss_bytes))
                            .collect(),
                    )
                };
                let demands = {
                    let mut c = control.lock().unwrap_or_else(|e| e.into_inner());
                    c.demands
                        .retain(|(_, _, deadline)| *deadline > Instant::now());
                    c.demands.clone()
                };
                let same = |a: &process_links::Session, b: &process_links::Session| {
                    a.node_id == b.node_id && a.source == b.source && a.sid == b.sid
                };
                let selected: BTreeSet<_> = bindings
                    .iter()
                    .filter(|b| {
                        demands.iter().any(|(s, inclusive, _)| {
                            same(&b.session, s)
                                || (*inclusive
                                    && (b.initiator.as_ref().is_some_and(|a| same(a, s))
                                        || b.launch_chain.iter().any(|a| same(&a.session, s))))
                        })
                    })
                    .filter(|b| rss.contains_key(&b.process))
                    .map(|b| b.process.clone())
                    .collect();
                schedule.retain(|p, _| rss.contains_key(p));
                // Conservative first-pass estimates are replaced by measurements.
                let costs: BTreeMap<_, _> = selected
                    .iter()
                    .map(|p| {
                        (
                            p.clone(),
                            schedule.get(p).map_or(
                                (rss[p] as f64 / (1u64 << 30) as f64 * 0.05).max(0.001),
                                |(_, cpu, _)| *cpu,
                            ),
                        )
                    })
                    .collect();
                let heavy_cycle = (costs.values().sum::<f64>() * 29.0 + 30.0).ceil().max(30.0);
                let longest = costs.values().copied().fold(0.0, f64::max) * 5.0;
                let cheap_cycle =
                    costs.values().filter(|c| **c <= 0.015).sum::<f64>() * 5.0 + longest;
                let intervals: BTreeMap<_, _> = costs
                    .iter()
                    .map(|(p, c)| {
                        (
                            p.clone(),
                            if *c <= 0.015 {
                                cheap_cycle.max(30.0).ceil() as u64
                            } else {
                                heavy_cycle as u64
                            },
                        )
                    })
                    .collect();
                let now = Instant::now();
                let mut due: Vec<_> = selected
                    .iter()
                    .filter(|p| {
                        schedule.get(*p).is_none_or(|(at, _, old_rss)| {
                            at.elapsed().as_secs_f64() >= intervals[*p] as f64
                                || (*old_rss >= 512 * 1024 * 1024 && rss[*p] < *old_rss / 2)
                        })
                    })
                    .cloned()
                    .collect();
                control.lock().unwrap_or_else(|e| e.into_inner()).backlog = due.len();
                {
                    let mut c = cache.lock().unwrap_or_else(|e| e.into_inner());
                    c.pss_active = intervals.clone();
                    c.pss.retain(|p, _| rss.contains_key(p));
                }
                // Cheap due reads can run during heavy cooldown. Oldest first prevents starvation.
                due.sort_by_key(|p| (costs[p] > 0.015, schedule.get(p).map(|(at, _, _)| *at)));
                let next = due
                    .into_iter()
                    .find(|p| costs[p] <= 0.015 || now >= heavy_ready);
                if let Some(process) = next {
                    let started = Instant::now();
                    let local_start = memory::thread_cpu_time();
                    let observation = memory::observation(&proc_root, &process);
                    let local_cpu = memory::thread_cpu_time().saturating_sub(local_start);
                    let cpu = (observation.cpu_ms / 1000.0).max(local_cpu.as_secs_f64());
                    schedule.insert(process.clone(), (started, cpu, rss[&process]));
                    if cpu > 0.015 {
                        heavy_ready = Instant::now() + Duration::from_secs_f64(cpu * 24.0);
                    }
                    {
                        let mut c = control.lock().unwrap_or_else(|e| e.into_inner());
                        c.reads += 1;
                        c.cpu_seconds += cpu;
                    }
                    cache.lock().unwrap_or_else(|e| e.into_inner()).pss.insert(
                        process.clone(),
                        (
                            observation.value,
                            observation.sampled_at,
                            intervals[&process],
                        ),
                    );
                    if !remote {
                        let until =
                            Instant::now() + memory::sampling_pause(local_cpu, Duration::ZERO);
                        while Instant::now() < until && !STOP.load(Ordering::Relaxed) {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
        }))
    };
    let bandwidth_worker = if config.memory_bandwidth && config.proc_root == Path::new("/proc") {
        let bandwidth_state = state.clone();
        let cache = slow_cache.clone();
        let node = config.node_id.clone();
        let budget = slow_budget.clone();
        Some(std::thread::spawn(move || {
            memory::enter_cpu_budget(budget.as_deref());
            let mut collector = None;
            while !STOP.load(Ordering::Relaxed) {
                let started = Instant::now();
                if collector.is_none() {
                    match bandwidth::Collector::open(
                        Path::new("/sys/fs/resctrl"),
                        &node,
                        Path::new("/run/resource-agent/mbm.lock"),
                    ) {
                        Ok(value) => collector = Some(value),
                        Err(error) => {
                            cache.lock().unwrap_or_else(|e| e.into_inner()).bandwidth =
                                bandwidth::Observation {
                                    rows: Vec::new(),
                                    sampled_at: now(),
                                    reason: format!("内存带宽不可用：{error}"),
                                };
                        }
                    }
                }
                if let Some(collector) = collector.as_mut() {
                    let bindings = bandwidth_state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .report
                        .bindings
                        .clone();
                    let observation = collector.collect(&bindings, Path::new("/proc"), now());
                    cache.lock().unwrap_or_else(|e| e.into_inner()).bandwidth = observation;
                }
                while started.elapsed() < Duration::from_secs(5) && !STOP.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            // Drop removes only this agent's monitor groups; processes keep running.
        }))
    } else {
        None
    };
    let gpu_worker = if config.proc_root == Path::new("/proc") {
        let gpu_state = state.clone();
        let cache = slow_cache.clone();
        let budget = slow_budget.clone();
        Some(std::thread::spawn(move || {
            memory::enter_cpu_budget(budget.as_deref());
            while !STOP.load(Ordering::Relaxed) {
                let started = Instant::now();
                let processes: Vec<_> = gpu_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .snapshot
                    .entries
                    .values()
                    .map(|entry| entry.process.clone())
                    .collect();
                let result = gpu::collect(Path::new("/proc"), &processes, Duration::from_secs(3))
                    .map_err(|e| e.to_string());
                cache.lock().unwrap_or_else(|e| e.into_inner()).gpu = GpuObservation {
                    sampled_at: now(),
                    processes: processes.into_iter().collect(),
                    result: Some(result),
                };
                while started.elapsed() < Duration::from_secs(10) && !STOP.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }))
    } else {
        None
    };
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
    let sampler_saves = saves.clone();
    let worker_state = state.clone();
    let worker_config = config.clone();
    let sampler_budget = slow_budget
        .as_ref()
        .and_then(|path| path.parent())
        .map(|path| path.join("fast-sampler"));
    let worker = std::thread::spawn(move || {
        memory::enter_cpu_budget(sampler_budget.as_deref());
        let mut sampled = Instant::now();
        let mut saved_at = Instant::now();
        while !STOP.load(Ordering::Relaxed) {
            let first = match receiver.recv_timeout(Duration::from_millis(100)) {
                Ok(event) => Some(event),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    std::thread::sleep(Duration::from_millis(100));
                    None
                }
            };
            let batch_started = Instant::now();
            for event in first.into_iter().chain(receiver.try_iter()) {
                let mut s = worker_state.lock().unwrap_or_else(|e| e.into_inner());
                match event {
                    Event::Ready => {
                        crate::runtime_log::emit("info", "resource.collector_ready", json!({}));
                        s.status.events = "bpf".into();
                        s.status.ssh_connections = true;
                    }
                    Event::Failed => {
                        crate::runtime_log::emit("warn", "resource.collector_failed", json!({}));
                        s.status.events = "unavailable".into();
                        s.status.ssh_connections = false;
                        s.engine.connections.gap();
                    }
                    Event::Fork(parent, child) => {
                        s.engine.fork(&parent, child, now());
                        s.forks += 1;
                    }
                    Event::Exec(process) => {
                        let _ = process;
                        s.execs += 1;
                    }
                    Event::Exit(process, at) => {
                        s.engine.exit(&process, at);
                        s.exits += 1;
                    }
                    Event::Opened(process, connection, at, ssh) => {
                        s.engine.connections.opened(process, connection, at, ssh);
                    }
                    Event::Closed(process, connection, at) => {
                        s.engine.connections.closed(&process, &connection, at);
                    }
                    Event::Received(process, connection, at) => {
                        s.engine.connections.received(process, connection, at);
                    }
                    Event::Shared(process) => s.engine.connections.shared(&process),
                }
                // A continuously nonempty event stream must not starve resource
                // refresh or durable saves. Remaining events stay queued.
                if batch_started.elapsed() >= Duration::from_millis(100) {
                    break;
                }
            }
            if sampled.elapsed() >= Duration::from_secs(2) {
                sampled = Instant::now();
                let sampled_at = now();
                let snapshot = linux::collect_uid(&worker_config.proc_root, worker_config.uid);
                let slow = slow_cache.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let (io_window, io_lost) = {
                    let diagnostic = diagnostic.lock().unwrap_or_else(|e| e.into_inner());
                    (
                        diagnostic.window.clone(),
                        diagnostic.lost.load(Ordering::Relaxed),
                    )
                };
                let data = sampler.collect(
                    &worker_config.proc_root,
                    &snapshot,
                    &worker_config.node_id,
                    (&io_window, io_lost),
                    &slow,
                    sampled_at,
                );
                let mut s = worker_state.lock().unwrap_or_else(|e| e.into_inner());
                let lost_events = lost.load(Ordering::Relaxed);
                let new_loss = lost_events != s.status.lost_events;
                if new_loss {
                    s.engine.connections.gap();
                }
                // The counter is cumulative. Invalidate evidence once per new
                // gap, not every later sample and every future SSH launch.
                // Previously ambiguous records stay ambiguous in the tracker.
                s.status.lost_events = lost_events;
                s.status.ssh_connections = s.status.events == "bpf" && !new_loss;
                s.update(snapshot, data);
                let resources = s.resources.clone();
                let report = s.report.clone();
                drop(s);
                usage.observe(resources.raw(), &report);
            }
            if saved_at.elapsed() >= Duration::from_secs(30) {
                let attribution = worker_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .engine
                    .saved();
                sampler_saves.submit(SaveBatch {
                    attribution,
                    usage: Some(usage.snapshot()),
                    final_save: false,
                });
                saved_at = Instant::now();
            }
        }
        usage
    });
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
    while !STOP.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                if requests.send(stream).is_err() {
                    break;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20))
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
