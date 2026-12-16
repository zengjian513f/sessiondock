use super::{
    STOP, State,
    config::Config,
    io_window::Diagnostic,
    now,
    sampler::{GpuObservation, PssControl, ResourceSampler, SlowObservations},
    wire::PublishedUsage,
};
use crate::{bandwidth, events::Event, gpu, memory, persistence, usage};
use process_links::{Process, engine::SaveSnapshot, linux};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

pub(super) struct SaveBatch {
    pub(super) attribution: SaveSnapshot,
    pub(super) usage: Option<usage::Snapshot>,
    pub(super) final_save: bool,
}

/// One writer owns both databases. A slow transaction leaves at most one
/// pending snapshot, since the latest includes all earlier unsaved changes.
#[derive(Default)]
pub(super) struct SaveQueue {
    next: Mutex<Option<SaveBatch>>,
    ready: Condvar,
}

impl SaveQueue {
    pub(super) fn submit(&self, batch: SaveBatch) {
        let previous = self
            .next
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(batch);
        self.ready.notify_one();
        drop(previous);
    }

    pub(super) fn run(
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

pub(super) fn spawn_pss_worker(
    proc_root: PathBuf,
    pss_state: Arc<Mutex<State>>,
    cache: Arc<Mutex<SlowObservations>>,
    control: Arc<Mutex<PssControl>>,
    budget: Option<PathBuf>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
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
            let cheap_cycle = costs.values().filter(|c| **c <= 0.015).sum::<f64>() * 5.0 + longest;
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
                    let until = Instant::now() + memory::sampling_pause(local_cpu, Duration::ZERO);
                    while Instant::now() < until && !STOP.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
            } else {
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    })
}

pub(super) fn spawn_bandwidth_worker(
    bandwidth_state: Arc<Mutex<State>>,
    cache: Arc<Mutex<SlowObservations>>,
    node: String,
    budget: Option<PathBuf>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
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
    })
}

pub(super) fn spawn_gpu_worker(
    gpu_state: Arc<Mutex<State>>,
    cache: Arc<Mutex<SlowObservations>>,
    budget: Option<PathBuf>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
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
    })
}

fn apply_event(s: &mut State, event: Event) {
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
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_sampler_worker(
    receiver: mpsc::Receiver<Event>,
    lost: Arc<AtomicU64>,
    worker_state: Arc<Mutex<State>>,
    worker_config: Arc<Config>,
    slow_cache: Arc<Mutex<SlowObservations>>,
    diagnostic: Arc<Mutex<Diagnostic>>,
    mut sampler: ResourceSampler,
    mut usage: usage::Ledger,
    sampler_saves: Arc<SaveQueue>,
    sampler_budget: Option<PathBuf>,
) -> std::thread::JoinHandle<usage::Ledger> {
    std::thread::spawn(move || {
        memory::enter_cpu_budget(sampler_budget.as_deref());
        let mut sampled = Instant::now();
        let mut saved_at = Instant::now();
        let mut batch: Vec<Event> = Vec::with_capacity(64);
        while !STOP.load(Ordering::Relaxed) {
            let first = match receiver.recv_timeout(Duration::from_millis(100)) {
                Ok(event) => Some(event),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    std::thread::sleep(Duration::from_millis(100));
                    None
                }
            };
            if let Some(first_event) = first {
                let batch_started = Instant::now();
                batch.clear();
                batch.push(first_event);
                loop {
                    while batch.len() < 64 {
                        match receiver.try_recv() {
                            Ok(ev) => batch.push(ev),
                            Err(_) => break,
                        }
                    }
                    {
                        let mut s = worker_state.lock().unwrap_or_else(|e| e.into_inner());
                        for event in batch.drain(..) {
                            apply_event(&mut s, event);
                        }
                    }
                    // A continuously nonempty event stream must not starve resource
                    // refresh or durable saves. Remaining events stay queued.
                    if batch_started.elapsed() >= Duration::from_millis(100) {
                        break;
                    }
                    match receiver.try_recv() {
                        Ok(ev) => batch.push(ev),
                        Err(_) => break,
                    }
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
    })
}
