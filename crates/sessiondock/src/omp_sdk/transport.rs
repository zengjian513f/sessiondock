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
        let own_pids: std::collections::BTreeSet<_> =
            lock(&session.live).pid.into_iter().collect();
        let busy_error = "omp_sdk_session_busy: an independent OMP process owns this session (shared_tui:false). Stop it explicitly before SDK resume.";
        #[cfg(target_os = "linux")]
        {
            let mut paths = vec![path.to_string_lossy().into_owned()];
            if let Some((dir, name)) = path.parent().zip(path.file_name()) {
                paths.push(
                    dir.join(format!(".{}.lock.os", name.to_string_lossy()))
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            crate::sdk_common::host::check_external_cli_conflict(
                "omp",
                busy_error,
                self.proc_root.clone(),
                self.root.clone(),
                vec![session.sid.clone()],
                paths,
                own_pids.clone(),
                |_, _| false,
            )
            .await?;
        }
        let sid = session.sid.clone();
        let check_path = path.clone();
        let lock_path = path
            .parent()
            .zip(path.file_name())
            .map(|(dir, name)| dir.join(format!(".{}.lock.os", name.to_string_lossy())));
        crate::sdk_common::host::check_portable_writer_conflict(
            "omp",
            busy_error,
            self.proc_root.clone(),
            path,
            own_pids,
            move |process| {
                process.is_cli("omp")
                    && (process.session_matches(&sid, &check_path)
                        || lock_path.as_deref().is_some_and(|p| process.holds(p)))
            },
        )
        .await?;
        Ok(())
    }
}
