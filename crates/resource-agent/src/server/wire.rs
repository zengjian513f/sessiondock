use super::{
    State,
    io_window::{IO_METRICS, metric},
};
use crate::usage;
use process_links::{
    Report,
    agent::{Request, Resources, Sample},
    connections::Records,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, BufRead, BufReader, BufWriter, Write},
    os::unix::net::UnixStream,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

pub(super) struct PreparedResources {
    raw: Resources,
    active_sessions: OnceLock<Vec<Value>>,
    inactive: OnceLock<Resources>,
}

impl PreparedResources {
    pub(super) fn new(mut raw: Resources, report: &Report) -> Self {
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
            active_sessions: OnceLock::new(),
            inactive: OnceLock::new(),
        }
    }

    pub(super) fn rebind(self: &Arc<Self>, report: &Report) -> Arc<Self> {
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
        if bindings.len() == self.raw.bindings.len()
            && bindings.iter().copied().eq(self.raw.bindings.iter())
        {
            return self.clone();
        }
        let mut raw = self.raw.clone();
        raw.bindings = bindings.into_iter().cloned().collect();
        raw.sessions.clear();
        Arc::new(Self {
            raw,
            active_sessions: OnceLock::new(),
            inactive: OnceLock::new(),
        })
    }

    pub(super) fn raw(&self) -> &Resources {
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
pub(super) enum Response {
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
pub(super) struct ReportSnapshot {
    pub(super) epoch: u128,
    pub(super) sequence: u64,
    pub(super) report: Arc<Report>,
    pub(super) records: Records,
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

pub(super) struct Published {
    pub(super) report: Arc<ReportSnapshot>,
    pub(super) health: Value,
}

pub(super) type PublishedReport = Arc<Mutex<Published>>;
pub(super) type PublishedUsage = Arc<Mutex<Arc<usage::Snapshot>>>;

pub(super) fn serve(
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
