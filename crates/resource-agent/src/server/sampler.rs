use super::io_window::{IO_METRICS, IoWindow, metric};
use crate::{bandwidth, gpu, io_events, memory};
use process_links::{
    Process,
    agent::{Resources, Sample},
    linux::Snapshot,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Instant,
};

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
pub(super) struct ResourceSampler {
    writes: crate::thread_writes::ThreadWrites,
    previous: Option<PriorSnapshot>,
}

#[derive(Default)]
pub(super) struct PssControl {
    pub(super) demands: Vec<(process_links::Session, bool, Instant)>,
    pub(super) reads: u64,
    pub(super) cpu_seconds: f64,
    pub(super) backlog: usize,
}

impl PssControl {
    pub(super) fn health(&self) -> Value {
        json!({"demands":self.demands.iter().filter(|(_,_,d)| *d > Instant::now()).count(),
            "reads":self.reads,"cpu_seconds":self.cpu_seconds,"backlog":self.backlog})
    }
}

pub(super) type PssCache = BTreeMap<Process, (Option<u64>, f64, u64)>;

#[derive(Clone, Default)]
pub(super) struct GpuObservation {
    pub(super) sampled_at: f64,
    pub(super) processes: BTreeSet<Process>,
    pub(super) result: Option<Result<Vec<gpu::GpuSample>, String>>,
}

#[derive(Clone, Default)]
pub(super) struct SlowObservations {
    pub(super) bandwidth: bandwidth::Observation,
    pub(super) pss: PssCache,
    pub(super) pss_active: BTreeMap<Process, u64>,
    pub(super) gpu: GpuObservation,
}

impl ResourceSampler {
    pub(super) fn collect(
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
            let Some(mut sample) = basic_sample(root, entry, ticks, page_size) else {
                self.writes.missing(&entry.process);
                continue;
            };
            let write_sample = self.writes.sample_checked(root, &entry.process);
            let incarnation_ok = match write_sample {
                crate::thread_writes::WriteSample::Verified(bytes) => {
                    sample.write_bytes = bytes;
                    true
                }
                crate::thread_writes::WriteSample::Mismatch => false,
                crate::thread_writes::WriteSample::Unchecked => {
                    memory::matches(root, &sample.process)
                }
            };
            if !incarnation_ok {
                continue;
            }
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
            // Incarnation was verified above right after task I/O reads (or via memory::matches).
            samples.push(sample);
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
            metric_availability.insert(
                name.into(),
                metric(
                    Value::Null,
                    gpu_status,
                    gpu_reason
                        .as_deref()
                        .unwrap_or("NVIDIA compute-app residency only; excludes graphics; utilization unavailable"),
                ),
            );
        }
        for name in [
            "proc_storage_read_bytes_per_second",
            "proc_storage_write_bytes_per_second",
        ] {
            let readable = samples
                .iter()
                .any(|s| s.metrics[name]["status"] != "unavailable");
            metric_availability.insert(
                name.into(),
                metric(
                    Value::Null,
                    if !readable {
                        "unavailable"
                    } else if elapsed.is_none() {
                        "warming_up"
                    } else {
                        "partial"
                    },
                    if name == "proc_storage_write_bytes_per_second" {
                        "Observed /proc/PID/task/TID/io deltas by thread lifetime; excludes reaped-child history; missing/new threads only establish baselines; delayed writeback may differ"
                    } else {
                        "Linux /proc/PID/io storage-layer reads; not VFS/NFS logical bytes"
                    },
                ),
            );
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

fn basic_sample(
    root: &Path,
    entry: &process_links::linux::Entry,
    ticks: f64,
    page_size: u64,
) -> Option<Sample> {
    let process = &entry.process;
    let dir = root.join(process.pid.to_string());
    let (cpu_seconds, rss_bytes, threads) = if let Some(stat) = entry.stat {
        (
            (stat.utime_ticks as f64 + stat.stime_ticks as f64) / ticks,
            stat.rss_pages.saturating_mul(page_size),
            stat.threads,
        )
    } else {
        memory::with_small_text(&dir.join("stat"), |raw| {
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
        })?
    };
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
