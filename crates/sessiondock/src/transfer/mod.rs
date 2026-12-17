//! Whole-group planning and durable same-node Codex cloning.
//! Plans enumerate physical history independently from sidebar visibility.
//! The offline stager never publishes; the service owns native import and recovery.

pub(crate) mod agy;
pub mod bundle;
mod cleanup;
mod code_mode;
pub mod codex;
mod codex_ids;
mod codex_tools;
pub mod coordination;
pub mod droid;
pub mod environment;
pub mod files;
pub mod group;
mod json_bytes;
pub mod moving;
pub mod native;
pub mod progress;
pub mod selection;
pub mod service;
pub mod transport;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TransferError {
    pub code: String,
    pub message: String,
}

impl TransferError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

pub(crate) const GROK_PROJECTION_READ_ONLY: &str =
    "Grok Unified 的只读投影不支持迁移、克隆或整树删除；回收和恢复需使用原生会话目录";

/// Restore targets may no longer exist. Resolve their nearest existing parent
/// when checking for an alias into the configured projection.
pub(crate) fn grok_projection_path(
    roots: &crate::sessions::SessionRoots,
    path: &std::path::Path,
) -> bool {
    let Some(root) = roots.grok_unified.as_deref() else {
        return false;
    };
    if path.starts_with(root) {
        return true;
    }
    let Ok(root) = root.canonicalize() else {
        return false;
    };
    path.ancestors()
        .find_map(|p| p.canonicalize().ok())
        .is_some_and(|p| p.starts_with(root))
}

pub(crate) fn grok_projection_error() -> TransferError {
    TransferError::new("grok_unified_read_only", GROK_PROJECTION_READ_ONLY)
}

impl std::fmt::Display for TransferError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for TransferError {}

impl From<std::io::Error> for TransferError {
    fn from(error: std::io::Error) -> Self {
        Self::new("move_io", error.to_string())
    }
}

impl From<serde_json::Error> for TransferError {
    fn from(error: serde_json::Error) -> Self {
        Self::new("move_format", error.to_string())
    }
}

mod references;
