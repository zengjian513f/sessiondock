//! Node-owned cleanup for abandoned previews and standalone foreground copies.
use super::service::TransferService;
use std::{
    fs,
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) struct PlanningDirectory(pub std::path::PathBuf, pub bool);
impl Drop for PlanningDirectory {
    fn drop(&mut self) {
        if !self.1 {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
impl TransferService {
    pub fn touch(&self, id: &str) {
        self.foreground
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.into(), Instant::now());
    }
    pub fn housekeeping(self: Arc<Self>, shutdown: tokio_util::sync::CancellationToken) {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(10));
            let mut finished = std::collections::BTreeSet::new();
            loop {
                tokio::select! { _ = shutdown.cancelled() => break, _ = interval.tick() => {} }
                let Ok(mut entries) = tokio::fs::read_dir(&self.directory).await else {
                    continue;
                };
                loop {
                    let entry = match entries.next_entry().await {
                        Ok(Some(entry)) => entry,
                        Ok(None) => break,
                        Err(_) => continue,
                    };
                    let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
                        continue;
                    };
                    if finished.contains(&id) {
                        continue;
                    }
                    let service = self.clone();
                    let load_id = id.clone();
                    let Ok(Ok(op)) = tokio::task::spawn_blocking(move || {
                        service
                            .journal_index(&service.directory.join(load_id).join("operation.json"))
                    })
                    .await
                    else {
                        continue;
                    };
                    if matches!(
                        op.summary.phase.as_str(),
                        "complete" | "aborted" | "exported" | "retired"
                    ) {
                        if !op.compacted {
                            let service = self.clone();
                            let compact_id = id.clone();
                            match tokio::task::spawn_blocking(move || {
                                service.compact_archived(&compact_id)
                            })
                            .await
                            {
                                Ok(Ok(())) => {}
                                error => {
                                    crate::log::warn(
                                        "transfer.compact.pending",
                                        serde_json::json!({"operation_id":id,"error":format!("{error:?}")}),
                                    );
                                    continue;
                                }
                            }
                        }
                        self.foreground
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&id);
                        finished.insert(id);
                        continue;
                    }
                    if self.owns_freeze(&id)
                        || op.incoming
                        || !matches!(
                            op.summary.phase.as_str(),
                            "planned" | "failed" | "publishing" | "verifying" | "rollback_required"
                        )
                    {
                        continue;
                    }
                    let foreground_age = self
                        .foreground
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&id)
                        .map(Instant::elapsed);
                    let age = match foreground_age {
                        Some(age) => Some(age),
                        None => tokio::fs::metadata(entry.path().join("operation.json"))
                            .await
                            .ok()
                            .and_then(|m| m.modified().ok())
                            .and_then(|t| t.elapsed().ok()),
                    };
                    if age.is_none_or(|age| age < Duration::from_secs(60)) {
                        continue;
                    }
                    // An idle preview has no worker to interrupt. A Hub
                    // confirmation racing this check may already own the fence.
                    if !op.moving || op.summary.phase != "planned" {
                        self.interrupts.cancel(&id);
                    }
                    let Ok(guard) = self.operation_guard(&id).await else {
                        continue;
                    };
                    let service = self.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let _guard = guard;
                        // Re-read after taking the worker's gate: export/commit may have won.
                        let op = service.load(&id)?;
                        let refreshed = service
                            .foreground
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .get(&id)
                            .is_some_and(|t| t.elapsed() < Duration::from_secs(60));
                        if service.owns_freeze(&id) || refreshed {
                            return Ok(());
                        }
                        if op.moving {
                            if op.phase != "planned" {
                                return Ok(());
                            }
                            let reason =
                                "迁移预览连续 60 秒没有活动，已被回收。请重新生成并核对迁移清单";
                            service.abort_source(&id, false, Some(reason))?;
                            service.abort_source(&id, true, None)?;
                        } else if op.phase != "exporting" && op.phase != "exported" {
                            service.abort_local(&id)?;
                        }
                        service
                            .foreground
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&id);
                        Ok::<_, super::TransferError>(())
                    })
                    .await;
                }
            }
        });
    }
}
