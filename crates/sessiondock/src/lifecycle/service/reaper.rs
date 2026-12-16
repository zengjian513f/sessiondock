use super::super::{launcher::Launcher, model::Record};
use super::types::Error;
use std::{
    path::PathBuf,
    process::Child,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ChildState {
    Alive,
    Exited,
    Unknown,
}

/// `try_wait` cadence while an owned child may still be running.
const REAP_POLL: Duration = Duration::from_millis(50);
/// Retry cadence of a child whose wait failed (state already `Unknown`).
const REAP_UNKNOWN_RETRY: Duration = Duration::from_secs(5);

struct ReapJob {
    identity: ReapIdentity,
    child: Child,
    state: watch::Sender<ChildState>,
    /// Set once `try_wait` failed: `Unknown` was sent, next retry time.
    retry: Option<std::time::Instant>,
}

pub(super) struct ReapIdentity {
    pub(super) host_dir: PathBuf,
    pub(super) record: Record,
}

pub(super) struct Reaper {
    jobs: Mutex<Vec<ReapJob>>,
    /// Wakes the worker when `adopt` adds a job.
    adopted: std::sync::Condvar,
}

static REAPER: OnceLock<Result<Arc<Reaper>, ()>> = OnceLock::new();

impl Reaper {
    pub(super) fn current() -> Option<&'static Arc<Self>> {
        REAPER.get().and_then(|result| result.as_ref().ok())
    }

    pub(super) fn global() -> Result<Arc<Self>, Error> {
        REAPER
            .get_or_init(|| {
                let reaper = Arc::new(Self {
                    jobs: Mutex::new(Vec::new()),
                    adopted: std::sync::Condvar::new(),
                });
                let worker = reaper.clone();
                std::thread::Builder::new()
                    .name("lifecycle-child-reaper".into())
                    .spawn(move || {
                        loop {
                            let mut jobs = worker
                                .jobs
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            // Nothing owned: sleep until `adopt` wakes us.
                            while jobs.is_empty() {
                                jobs = worker
                                    .adopted
                                    .wait(jobs)
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                            }
                            let now = std::time::Instant::now();
                            let mut wait = REAP_UNKNOWN_RETRY;
                            let mut index = 0;
                            while index < jobs.len() {
                                if let Some(retry) = jobs[index].retry
                                    && retry > now
                                {
                                    wait = wait.min(retry - now);
                                    index += 1;
                                    continue;
                                }
                                match jobs[index].child.try_wait() {
                                    Ok(Some(_)) => {
                                        let job = jobs.swap_remove(index);
                                        let _ = job.state.send(ChildState::Exited);
                                    }
                                    Ok(None) => {
                                        if jobs[index].retry.is_some() {
                                            jobs[index].retry = Some(now + REAP_UNKNOWN_RETRY);
                                        } else {
                                            wait = REAP_POLL;
                                        }
                                        index += 1;
                                    }
                                    Err(_) => {
                                        // Retained (observe keeps matching it) and
                                        // retried slowly; Unknown is sent once.
                                        let job = &mut jobs[index];
                                        if job.retry.is_none() {
                                            let _ = job.state.send(ChildState::Unknown);
                                        }
                                        job.retry = Some(now + REAP_UNKNOWN_RETRY);
                                        index += 1;
                                    }
                                }
                            }
                            // Releases the lock while waiting; `adopt` may wake
                            // it early so a new child is polled at once.
                            let _ = worker
                                .adopted
                                .wait_timeout(jobs, wait)
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                        }
                    })
                    .map_err(|_| ())?;
                Ok(reaper)
            })
            .as_ref()
            .cloned()
            .map_err(|_| Error::ReaperUnavailable)
    }

    pub(super) fn adopt(
        &self,
        child: Child,
        identity: ReapIdentity,
    ) -> watch::Receiver<ChildState> {
        let (state, receiver) = watch::channel(ChildState::Alive);
        self.jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(ReapJob {
                identity,
                child,
                state,
                retry: None,
            });
        self.adopted.notify_one();
        receiver
    }

    pub(super) fn observe(
        &self,
        record: &Record,
        host_dir: &std::path::Path,
    ) -> Option<watch::Receiver<ChildState>> {
        self.jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .find(|job| {
                let owned = &job.identity.record;
                job.identity.host_dir == host_dir
                    && owned.record_id() == record.record_id()
                    && owned.host_name() == record.host_name()
                    && owned.spec().source() == record.spec().source()
                    && owned.launch_id() == record.launch_id()
                    && owned.instance_id() == record.instance_id()
            })
            .map(|job| job.state.subscribe())
    }
}

/// How often the installed CLIs are probed again, so installing or removing
/// one shows up in the picker without a restart.
const CLI_PROBE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(300);

pub(super) async fn probe_clis(launcher: Arc<Launcher>, stop: CancellationToken) {
    loop {
        tokio::select! {
            _ = stop.cancelled() => return,
            _ = tokio::time::sleep(CLI_PROBE_INTERVAL) => {}
        }
        let probe = launcher.clone();
        let _ = tokio::task::spawn_blocking(move || probe.probe_clis()).await;
    }
}
