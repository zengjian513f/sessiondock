use super::{STOP, now};
use crate::io_events;
use process_links::Process;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

pub(super) fn metric(value: Value, status: &str, reason: &str) -> Value {
    json!({"value":value, "status":status, "reason":reason})
}

pub(super) const IO_METRICS: [(&str, io_events::IoKind, &str, bool); 10] = [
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
pub(super) struct IoWindow {
    pub(super) status: &'static str,
    indexed: Arc<BTreeMap<Process, [IoBucket; 6]>>,
    received: Option<Instant>,
    sampled_at: f64,
    generation: Option<u64>,
    lost_before: u64,
    interval_lost: u64,
}

impl IoWindow {
    pub(super) fn new(enabled: bool) -> Self {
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

    pub(super) fn observe(&mut self, event: io_events::Event, total_lost: u64) {
        if matches!(&event, io_events::Event::Batch { .. }) {
            self.interval_lost = total_lost.saturating_sub(self.lost_before);
            self.lost_before = total_lost;
        }
        self.update(event);
    }

    pub(super) fn metric(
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

pub(super) struct Diagnostic {
    pub(super) supported: bool,
    pub(super) deadline: Option<Instant>,
    pub(super) leases: BTreeMap<Option<String>, Instant>,
    pub(super) state: &'static str,
    pub(super) window: IoWindow,
    pub(super) lost: Arc<AtomicU64>,
}

impl Diagnostic {
    pub(super) fn value(&self) -> Value {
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

pub(super) fn diagnostic_worker(uid: u32, control: Arc<Mutex<Diagnostic>>) {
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
