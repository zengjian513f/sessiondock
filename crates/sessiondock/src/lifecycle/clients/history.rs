//! Best-effort update receipts in the node's private state directory.

use super::{Update, Updates};
use std::{collections::BTreeMap, io, path::Path, sync::Mutex};

impl Updates {
    pub(crate) fn new(state_dir: Option<&Path>) -> Self {
        let Some(directory) = state_dir else {
            return Self::default();
        };
        let path = directory.join("client-updates.json");
        let mut updates: BTreeMap<String, Update> = std::fs::read(&path)
            .and_then(|bytes| serde_json::from_slice(&bytes).map_err(io::Error::other))
            .unwrap_or_else(|error| {
                if error.kind() != io::ErrorKind::NotFound {
                    warn("read", &error);
                }
                BTreeMap::new()
            });
        for update in updates.values_mut().filter(|entry| entry.running) {
            // The installer may have outlived the node. Do not retry it or
            // manufacture a completion time, exit status or version.
            update.running = false;
            update.interrupted = true;
            update.output = "节点重启，更新结果未知，请核对当前版本。".to_owned();
        }
        Self {
            updates: Mutex::new(updates),
            history_path: Some(path),
            ..Self::default()
        }
    }

    /// Serialize snapshot writes across profiles without holding the lock
    /// needed by GET and POST while the filesystem is busy. Publish the final
    /// result only after attempting the write, even if persistence failed.
    pub(super) fn record(&self, id: &str, update: Update) {
        let _writer = self
            .history_writer
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(path) = &self.history_path {
            let mut snapshot = self
                .updates
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            snapshot.insert(id.to_owned(), update.clone());
            if let Err(error) = crate::sdk_common::save_atomic_unique(path, &snapshot) {
                warn("write", &error);
            }
        }
        self.updates
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_owned(), update);
    }
}

fn warn(operation: &str, error: &io::Error) {
    crate::log::warn(
        "lifecycle.client_update_history_failed",
        serde_json::json!({"operation": operation, "error": error.kind().to_string()}),
    );
}
