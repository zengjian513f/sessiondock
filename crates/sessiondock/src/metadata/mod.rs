//! SessionDock preferences with reads and atomic publication.

mod continued;
mod disk;
mod model;
pub mod relations;
pub(crate) use model::launches::{Reporter, SshLaunch, ThreadDecision};
pub(crate) use model::{nest_row, nest_uid, project_rewind_parents};
pub use relations::Predecessor;

use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

pub use model::{
    Attachment, GroupCatalog, GroupCatalogUpdate, MetadataSnapshot, NestParent, ParentBinding,
    SCHEMA_VERSION, TimelinePin, fork_parent_uids,
};

pub const METADATA_FILENAME: &str = "session-metadata.json";

#[derive(Clone, Debug)]
pub struct MetadataError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

impl MetadataError {
    pub(super) fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    // Only Unix syncs the directory after the rename.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(super) fn uncertain() -> Self {
        Self::new(
            503,
            "metadata_commit_uncertain",
            "元数据已替换，但持久化同步未完成；重新读取可确认当前状态",
        )
    }
}

impl std::fmt::Display for MetadataError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}
impl std::error::Error for MetadataError {}

struct State {
    snapshot: Arc<MetadataSnapshot>,
    fingerprint: Option<String>,
    version: Option<crate::file_version::FileVersion>,
}

pub struct MetadataStore {
    writers: Mutex<()>,
    disk: disk::Disk,
    state: Mutex<State>,
    continued_edges: Mutex<continued::EdgeCache>,
}

impl MetadataStore {
    /// Open the configured metadata directory, creating it when needed.
    pub fn open(directory: &Path) -> Result<Self, MetadataError> {
        let disk = disk::Disk::open(directory)?;
        let version =
            crate::file_version::FileVersion::read(&disk.directory().join(METADATA_FILENAME));
        let (snapshot, fingerprint) = disk.load();
        Ok(Self {
            writers: Default::default(),
            disk,
            state: Mutex::new(State {
                snapshot: Arc::new(snapshot),
                version: fingerprint.as_ref().and(version),
                fingerprint,
            }),
            continued_edges: Default::default(),
        })
    }

    /// The canonical state directory (`SESSIONDOCK_STATE_DIR`).
    pub fn directory(&self) -> &Path {
        self.disk.directory()
    }

    pub fn snapshot(&self) -> Arc<MetadataSnapshot> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.reload(&mut state);
        state.snapshot.clone()
    }

    /// Stat first; only changed files need a read and the existing content hash.
    /// Decoding runs only after that hash differs. Missing and unreadable files
    /// still replace a fingerprinted snapshot with an empty one and clear the
    /// fingerprint; a repeated miss keeps the empty `Arc`.
    fn reload(&self, state: &mut State) {
        let version =
            crate::file_version::FileVersion::read(&self.disk.directory().join(METADATA_FILENAME));
        if version.is_some() && state.version == version {
            return;
        }
        state.version = None;
        match self.disk.read() {
            None => {
                if state.fingerprint.is_some() {
                    state.snapshot = Arc::new(MetadataSnapshot::empty());
                    state.fingerprint = None;
                }
            }
            Some(file) => {
                state.version = version;
                if state.fingerprint.as_deref() != Some(file.fingerprint.as_str()) {
                    state.snapshot = Arc::new(disk::Disk::decode(&file.bytes));
                    state.fingerprint = Some(file.fingerprint);
                }
            }
        }
    }

    fn update(
        &self,
        transform: impl Fn(&MetadataSnapshot) -> Result<MetadataSnapshot, MetadataError>,
    ) -> Result<Arc<MetadataSnapshot>, MetadataError> {
        let _writer = self.writers.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let base = self.snapshot();
            let next = transform(&base)?;
            if next.revision() == base.revision() {
                return Ok(base);
            }
            let staged = self.disk.stage(&next)?;
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            // Staging may take long enough for an independent metadata editor
            // to publish. Reapply our requested row change to its latest data.
            self.reload(&mut state);
            if !Arc::ptr_eq(&base, &state.snapshot) {
                continue;
            }
            let (fingerprint, version) = self.disk.publish(staged)?;
            state.snapshot = Arc::new(next);
            state.fingerprint = Some(fingerprint);
            state.version = version;
            return Ok(state.snapshot.clone());
        }
    }

    /// The Codex index sets continued_in only after checking the native
    /// generation chain. Remember the retired record before it leaves the index.
    pub(crate) fn observe_continued_records(
        &self,
        rows: &[serde_json::Value],
    ) -> Result<(), MetadataError> {
        continued::observe(self.directory(), rows, &self.continued_edges)
            .map_err(|e| MetadataError::new(503, "record_index", e.to_string()))
    }

    pub(crate) fn continued_records(&self) -> Result<continued::Records, MetadataError> {
        continued::Records::read(self.directory())
            .map_err(|e| MetadataError::new(503, "record_index", e.to_string()))
    }

    pub(crate) fn record_rewind(
        &self,
        uid: &str,
        sid: &str,
        target_uid: &str,
        target_sid: &str,
        request: &str,
    ) -> Result<(), MetadataError> {
        self.update(|snapshot| snapshot.with_rewind(uid, sid, target_uid, target_sid, request))?;
        Ok(())
    }

    pub fn transfer_rows(
        &self,
        rows: &std::collections::BTreeMap<String, serde_json::Value>,
        remove: bool,
    ) -> Result<Arc<MetadataSnapshot>, MetadataError> {
        self.update(|snapshot| snapshot.with_transfer_rows(rows, remove))
    }

    pub fn merge_group_catalog(
        &self,
        update: &GroupCatalogUpdate,
    ) -> Result<Arc<MetadataSnapshot>, MetadataError> {
        self.update(|snapshot| snapshot.with_group_catalog_update(update))
    }

    pub fn set_group(
        &self,
        uid: &str,
        group: Option<Option<String>>,
    ) -> Result<Arc<MetadataSnapshot>, MetadataError> {
        self.update(|snapshot| snapshot.with_group(uid, group.clone()))
    }

    pub fn set_starred(
        &self,
        uid: &str,
        starred: bool,
    ) -> Result<Arc<MetadataSnapshot>, MetadataError> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| {
                MetadataError::new(
                    503,
                    "metadata_clock_invalid",
                    "系统时钟无效，不能记录收藏时间",
                )
            })?
            .as_secs_f64();
        self.update(|snapshot| snapshot.with_starred(uid, starred, now))
    }

    /// Records a published upload path for a session; idempotent per path.
    pub fn record_attachment(
        &self,
        uid: &str,
        attachment: Attachment,
    ) -> Result<Arc<MetadataSnapshot>, MetadataError> {
        self.update(|snapshot| snapshot.with_attachment(uid, attachment.clone()))
    }

    pub fn set_fork_visibility(
        &self,
        uids: &[String],
        visible: bool,
    ) -> Result<Arc<MetadataSnapshot>, MetadataError> {
        self.update(|snapshot| snapshot.with_fork_visibility(uids, visible))
    }

    pub fn discard_invalid_initial_nest_parents(
        &self,
        invalid: &[(String, NestParent)],
    ) -> Result<Arc<MetadataSnapshot>, MetadataError> {
        self.update(|snapshot| snapshot.without_invalid_initial_nest_parents(invalid))
    }

    pub fn initialize_nest_decision(
        &self,
        uid: &str,
    ) -> Result<Arc<MetadataSnapshot>, MetadataError> {
        self.update(|snapshot| snapshot.with_initial_nest_decision(uid))
    }

    pub fn initialize_nest_parents(
        &self,
        found: &[(String, NestParent)],
        identities: &std::collections::BTreeMap<(String, String), String>,
    ) -> Result<Arc<MetadataSnapshot>, MetadataError> {
        let current = self.snapshot();
        if !current.needs_initial_nest_parents(found)? {
            return Ok(current);
        }
        self.update(|snapshot| snapshot.with_initial_nest_parents(found, identities))
    }

    pub fn initialize_continuation(
        &self,
        uid: &str,
        edge: Predecessor,
    ) -> Result<Arc<MetadataSnapshot>, MetadataError> {
        self.update(|snapshot| snapshot.with_initial_continuation(uid, edge.clone()))
    }

    pub fn set_predecessor(
        &self,
        uid: &str,
        edge: Predecessor,
        remove: bool,
    ) -> Result<Arc<MetadataSnapshot>, MetadataError> {
        self.update(|snapshot| snapshot.with_predecessor(uid, edge.clone(), remove))
    }

    pub fn set_nest_display(
        &self,
        uid: &str,
        parent: Option<NestParent>,
    ) -> Result<Arc<MetadataSnapshot>, MetadataError> {
        self.update(|snapshot| snapshot.with_nest_display(uid, parent.clone()))
    }

    /// Persist a pin that follows a rewind the CLI made on its own screen. The
    /// caller must have verified the target against the frozen native
    /// inventory; this writes no native file.
    pub fn set_timeline_pin(
        &self,
        uid: &str,
        pin: TimelinePin,
    ) -> Result<Arc<MetadataSnapshot>, MetadataError> {
        self.update(|snapshot| snapshot.with_timeline_pin(uid, pin.clone()))
    }
}

/// None in a persisted launch decision means deliberately independent.
#[derive(Clone, Debug, Eq, serde::Serialize, serde::Deserialize)]
pub struct LaunchParent {
    pub parent: Option<NestParent>,
}
// A retried create may arrive after an unrelated fleet move. The original
// fence stays in the receipt, while the same parent remains the same intent.
impl PartialEq for LaunchParent {
    fn eq(&self, other: &Self) -> bool {
        match (&self.parent, &other.parent) {
            (Some(a), Some(b)) => {
                (a.source.as_str(), a.sid.as_str(), &a.node_id)
                    == (b.source.as_str(), b.sid.as_str(), &b.node_id)
            }
            (None, None) => true,
            _ => false,
        }
    }
}
impl LaunchParent {
    pub(crate) fn initiator(self) -> Option<crate::runtime::sdk_spawn::Initiator> {
        self.parent
            .map(|parent| crate::runtime::sdk_spawn::Initiator::Resolved {
                parent,
                identities: Vec::new(),
            })
    }

    pub(crate) fn apply(
        &self,
        store: &MetadataStore,
        uid: &str,
    ) -> Result<Arc<MetadataSnapshot>, MetadataError> {
        if store.snapshot().nest_initialized(uid) == Some(true) {
            return Ok(store.snapshot());
        }
        match &self.parent {
            Some(parent) => store
                .initialize_nest_parents(&[(uid.to_owned(), parent.clone())], &Default::default()),
            None => store.initialize_nest_decision(uid),
        }
    }
}
