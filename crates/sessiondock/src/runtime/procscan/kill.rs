//! Safe PID termination guarded by `/proc/<pid>/stat` start-tick verification.

use std::{path::Path, time::Duration};

use super::{scan::ProcScanner, tree::process_stamp};

#[derive(Debug, PartialEq, Eq)]
pub enum KillError {
    UnsupportedPlatform,
    #[cfg(windows)]
    IdentityMismatch,
    UnsafeProcessRoot,
}

/// PIDs that accepted TERM, followed by the subset still present after the
/// TERM/KILL window. PID start ticks are rechecked before every signal so a
/// recycled PID is never touched.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct KillOutcome {
    pub killed: Vec<u32>,
    pub remaining: Vec<u32>,
}

#[cfg(target_os = "linux")]
fn signal_if_same(root: &Path, pid: u32, start: u64, signal: i32) -> bool {
    if !matches!(process_stamp(root, pid), Some((state, current)) if state != 'Z' && current == start)
    {
        return false;
    }
    // SAFETY: `pid` is a positive process ID proven by the frozen proc scan;
    // start ticks were re-read immediately above to prevent PID-reuse kills.
    unsafe { libc::kill(pid as i32, signal) == 0 }
}

fn still_same(root: &Path, pid: u32, start: u64) -> bool {
    matches!(process_stamp(root, pid), Some((state, current)) if state != 'Z' && current == start)
}

impl ProcScanner {
    pub async fn stop_observed(
        &self,
        pids: &[i64],
        observation: Option<&std::sync::Arc<super::Scan>>,
    ) -> Result<KillOutcome, KillError> {
        #[cfg(windows)]
        {
            if self.root != Path::new("/proc") {
                return Err(KillError::UnsafeProcessRoot);
            }
            let scan = observation.cloned().ok_or(KillError::IdentityMismatch)?;
            let pids = pids.to_vec();
            tokio::task::spawn_blocking(move || super::windows::stop(&scan, &pids))
                .await
                .map_err(|_| KillError::IdentityMismatch)?
        }
        #[cfg(not(windows))]
        {
            let _ = observation;
            self.kill_pids(pids).await
        }
    }

    /// TERM the positively owned CLI main processes,
    /// wait up to six seconds, then KILL survivors. This is available only for
    /// the real Linux `/proc`; synthetic proc trees remain read-only fixtures.
    pub async fn kill_pids(&self, pids: &[i64]) -> Result<KillOutcome, KillError> {
        if !cfg!(target_os = "linux") {
            return Err(KillError::UnsupportedPlatform);
        }
        if self.root != Path::new("/proc") {
            return Err(KillError::UnsafeProcessRoot);
        }
        let mut targets: Vec<(u32, u64)> = pids
            .iter()
            .filter(|pid| **pid > 0)
            .filter_map(|pid| {
                let pid = *pid as u32;
                let (state, start) = process_stamp(&self.root, pid)?;
                (state != 'Z').then_some((pid, start))
            })
            .collect();
        targets.sort_unstable();
        targets.dedup();
        #[cfg(target_os = "linux")]
        let killed: Vec<(u32, u64)> = targets
            .into_iter()
            .filter(|(pid, start)| signal_if_same(&self.root, *pid, *start, libc::SIGTERM))
            .collect();
        #[cfg(not(target_os = "linux"))]
        let killed: Vec<(u32, u64)> = {
            let _ = targets;
            Vec::new()
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        while tokio::time::Instant::now() < deadline
            && killed
                .iter()
                .any(|(pid, start)| still_same(&self.root, *pid, *start))
        {
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        #[cfg(target_os = "linux")]
        for (pid, start) in &killed {
            signal_if_same(&self.root, *pid, *start, libc::SIGKILL);
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        Ok(KillOutcome {
            killed: killed.iter().map(|(pid, _)| *pid).collect(),
            remaining: killed
                .iter()
                .filter(|(pid, start)| still_same(&self.root, *pid, *start))
                .map(|(pid, _)| *pid)
                .collect(),
        })
    }
}
