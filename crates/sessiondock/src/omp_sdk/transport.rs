//! Transport initialization and external writer conflict detection for OMP SDK.
use super::*;

impl Bridge {
    pub(super) async fn ensure(self: &Arc<Self>, session: &Arc<Session>) -> Result<(), String> {
        let _admission = self.writer_admission.lock().await;
        self.ensure_hosted(session).await
    }

    pub(super) async fn initialize_session(&self, session: &Arc<Session>) -> Result<(), String> {
        // Wait briefly for `{"type":"ready"}` if the process is still starting up.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            {
                let live = lock(&session.live);
                if live.outbound.is_none() {
                    return Err("omp_sdk: CLI exited before ready".into());
                }
                if live.rpc_ready {
                    break;
                }
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let state_res = session.control(json!({"type": "get_state"})).await;
        match state_res {
            Ok(data) => {
                {
                    let mut live = lock(&session.live);
                    if live.outbound.is_none() {
                        return Err("omp_sdk: CLI exited during get_state".into());
                    }
                    protocol::apply_state(&mut live, &data);
                    live.ready = true;
                    session.publish(&mut live);
                }
                // Best-effort initial stats snapshot (tokens + contextUsage).
                if let Ok(stats) = session.control(json!({"type": "get_session_stats"})).await {
                    let mut live = lock(&session.live);
                    protocol::apply_stats(&mut live, &stats);
                    session.publish(&mut live);
                }
                Ok(())
            }
            Err(error) => Err(crate::sdk_common::hosted::fail_initialize(
                &session.live,
                error,
                |live| session.publish(live),
            )),
        }
    }

    pub(super) async fn check_conflict(&self, session: &Arc<Session>) -> Result<(), String> {
        let path = session.current_path();
        #[cfg(target_os = "linux")]
        {
            use crate::runtime::procscan::{ProcTree, SessionRoots, scan};
            let root = self.proc_root.clone();
            let native_root = self.root.clone();
            let sid = session.sid.to_ascii_lowercase();
            let path_str = path.to_string_lossy().into_owned();
            let lock_path = path
                .parent()
                .zip(path.file_name())
                .map(|(dir, name)| {
                    dir.join(format!(".{}.lock.os", name.to_string_lossy()))
                        .to_string_lossy()
                        .into_owned()
                });
            let own_pids: std::collections::BTreeSet<_> =
                lock(&session.live).pid.into_iter().collect();
            let conflict = tokio::task::spawn_blocking(move || {
                let scan = scan(
                    Arc::new(ProcTree::open(root)),
                    None,
                    &SessionRoots::new([native_root.as_path()]),
                );
                let own = |pid| crate::sdk_common::process_owned(&scan.tree, pid, &own_pids);
                let holders = scan
                    .sids
                    .get(&sid)
                    .into_iter()
                    .flatten()
                    .chain(scan.paths.get(&path_str).into_iter().flatten())
                    .chain(
                        lock_path
                            .as_deref()
                            .and_then(|p| scan.paths.get(p))
                            .into_iter()
                            .flatten(),
                    );
                holders
                    .filter_map(|pid| u32::try_from(pid.unsigned_abs()).ok())
                    .any(|pid| !own(pid))
            })
            .await
            .map_err(|_| "omp_sdk: native writer observation failed")?;
            if conflict {
                return Err(
                    "omp_sdk_session_busy: an independent OMP process owns this session (shared_tui:false). Stop it explicitly before SDK resume."
                        .into(),
                );
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = path;
        }
        Ok(())
    }
}
