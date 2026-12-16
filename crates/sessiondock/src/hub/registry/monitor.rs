//! Background health probe and snapshot flushing monitor task.

use std::sync::Arc;

use futures_util::FutureExt;
use tokio_util::sync::CancellationToken;

use super::super::client::Client;
use super::{PROBE_INTERVAL, Registry};

/// The monitor task: `check_all` every interval or as soon as nudged.
pub struct Monitor {
    snapshots: tokio::task::JoinHandle<()>,
    task: tokio::task::JoinHandle<()>,
    shutdown: CancellationToken,
}

impl Monitor {
    pub fn spawn(
        registry: Arc<Registry>,
        client: Arc<Client>,
        shutdown: CancellationToken,
    ) -> Self {
        let shutdown = shutdown.child_token();
        // Like `start_monitor` clearing the event: a nudge from before the
        // monitor existed does not schedule a second immediate pass.
        let _ = registry.wake.notified().now_or_never();
        let stop = shutdown.clone();
        let snapshots = tokio::spawn(registry.snapshots.clone().run(shutdown.clone()));
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = registry.check_all(&client) => {}
                }
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = registry.wake.notified() => {}
                    _ = tokio::time::sleep(PROBE_INTERVAL) => {}
                }
            }
        });
        Self {
            task,
            snapshots,
            shutdown,
        }
    }

    pub async fn stop(self) {
        self.shutdown.cancel();
        let _ = self.task.await;
        let _ = self.snapshots.await;
    }
}
