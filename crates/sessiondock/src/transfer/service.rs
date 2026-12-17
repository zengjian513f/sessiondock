//! Durable same-node clone transaction. Plans contain server-derived paths only;
//! clients submit an opaque operation ID. Recovery never overwrites changed data.
#[path = "compact.rs"]
mod compact;
#[path = "frozen.rs"]
mod frozen;
#[path = "journal.rs"]
mod journal;
#[path = "names.rs"]
mod names;
#[path = "phase_journal.rs"]
mod phase_journal;
#[path = "prefix.rs"]
pub(super) mod prefix;
#[path = "tool_requirements.rs"]
mod tool_requirements;
use super::{
    TransferError,
    codex::{self, ClonePlan, StagedClone},
    files, group,
    native::{self, Native},
};
use crate::{
    metadata::MetadataStore,
    sessions::{SessionRoots, SessionSnapshot, SessionStore},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Full native rows are needed only for execution/compensation. Metadata-only
/// readers use `IgnoredAny`; `save` accepts only the full operation type.
#[derive(Clone, Serialize, Deserialize)]
pub struct Operation<N = Native> {
    #[serde(default)]
    pub selection: Option<super::selection::Selection>,
    pub id: String,
    #[serde(default)]
    pub compacted: bool,
    #[serde(default)]
    pub created_ms: u64,
    pub uid: String,
    pub target_uid: Option<String>,
    pub plan: ClonePlan,
    pub native: N,
    pub rewritten: Option<N>,
    pub staged: Option<StagedClone>,
    pub metadata_before: BTreeMap<String, Value>,
    pub metadata_after: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub previous_records: BTreeMap<String, BTreeSet<String>>,
    #[serde(default)]
    pub metadata_replaced: BTreeMap<String, Value>,
    #[serde(default)]
    pub dynamic_tools: Option<BTreeSet<String>>,
    #[serde(default)]
    pub full_group: Option<group::Group>,
    #[serde(default)]
    pub file_plan: Option<files::Plan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) agy_catalog: Option<super::agy::Catalog>,
    #[serde(default)]
    pub file_publications: Vec<Publication>,
    #[serde(default)]
    pub droid_publications: Vec<Publication>,
    #[serde(default)]
    pub incoming_digest: Option<String>,
    #[serde(default)]
    pub export_lease_until: u64,
    #[serde(default)]
    pub reused_files: BTreeSet<PathBuf>,
    #[serde(default)]
    pub replaced_files: BTreeMap<PathBuf, prefix::Original>,
    #[serde(default)]
    pub native_before: Option<N>,
    #[serde(default)]
    pub codex_names: Option<names::Names>,
    #[serde(default)]
    pub moving: bool,
    #[serde(default)]
    pub storage_probes: BTreeMap<String, super::environment::StorageProbe>,
    #[serde(default)]
    pub reclaimed_by: BTreeMap<String, String>,
    // These three fields form the last serialized fragment of a publish
    // journal. phase_journal checks that fragment before reusing the prefix.
    pub phase: String,
    pub error: Option<String>,
    #[serde(default)]
    pub ownership_sequence: u64,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Publication {
    pub source: PathBuf,
    pub staging: PathBuf,
    pub target: PathBuf,
    pub sha256: String,
    pub symlink: bool,
}
impl<N> Operation<N> {
    pub fn new_ids(&self) -> bool {
        self.plan.mode == codex::Mode::Clone
    }
    pub fn group(&self) -> &group::Group {
        self.full_group.as_ref().unwrap_or(&self.plan.group)
    }
    pub fn mapped_session(&self, source: &str, id: &str) -> Option<&String> {
        if source == "codex" {
            self.plan.identities.threads.get(id)
        } else {
            self.file_plan
                .as_ref()?
                .sessions
                .get(&format!("{source}:{id}"))
        }
    }
}
pub struct TransferService {
    frozen: std::sync::Mutex<BTreeMap<String, BTreeSet<String>>>,
    inventory: SessionStore,
    pub progress: super::progress::Registry,
    progress_public: std::sync::Mutex<BTreeMap<String, Value>>,
    pub(super) references: super::references::Cache,
    relationship_refresh: std::sync::Mutex<group::Inventory>,
    journals: journal::Cache,
    link_records: std::sync::Mutex<BTreeMap<String, crate::session_links::Record>>,
    pub directory: PathBuf,
    pub roots: SessionRoots,
    pub(super) agy: Option<super::agy::Store>,
    pub home: PathBuf,
    names_path: PathBuf,
    pub locks: super::coordination::Locks,
    pub interrupts: super::coordination::Interrupts,
    pub(super) foreground: std::sync::Mutex<BTreeMap<String, std::time::Instant>>,
    pub metadata: Option<Arc<MetadataStore>>,
}
pub fn hash(path: &Path) -> Result<String, TransferError> {
    hash_contents(path, fs::symlink_metadata(path)?.is_symlink(), false)
}
pub(super) fn hash_contents(
    path: &Path,
    symlink: bool,
    legacy_link_digest: bool,
) -> Result<String, TransferError> {
    let mut digest = Sha256::new();
    if symlink {
        let link = fs::read_link(path)?;
        if legacy_link_digest {
            digest.update(link.to_string_lossy().as_bytes());
        } else {
            digest.update(link.as_os_str().as_encoded_bytes());
        }
    } else {
        use std::io::Read;
        let mut file = fs::File::open(path)?;
        let progress =
            super::progress::Task::new("校验文件", "bytes", Some(file.metadata()?.len()));
        let mut buffer = [0u8; 65536];
        loop {
            super::coordination::check()?;
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            digest.update(&buffer[..count]);
            progress.add(count as u64);
        }
    }
    Ok(format!("{:x}", digest.finalize()))
}
pub fn uid(path: &Path) -> String {
    format!(
        "codex:{}",
        &format!("{:x}", Sha1::digest(path.to_string_lossy().as_bytes()))[..16]
    )
}
pub(super) fn persist(path: &Path, value: &impl Serialize) -> Result<(), TransferError> {
    persist_record(path, value, false).map(drop)
}

fn persist_record(
    path: &Path,
    value: &impl Serialize,
    retain_readable: bool,
) -> Result<Option<fs::File>, TransferError> {
    let temp = path.with_extension("tmp");
    let label = match path.file_name().and_then(|name| name.to_str()) {
        Some("export-manifest.json") => "保存传输清单",
        Some("relationships-v1.json") => "保存关联清单",
        _ => "保存迁移记录",
    };
    let readable = retain_readable
        .then(|| {
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&temp)
                .ok()
        })
        .flatten();
    let (file, readable) = match readable {
        Some(file) => (file, true),
        None => (fs::File::create(&temp)?, false),
    };
    let counter = super::progress::Task::new(label, "bytes", None);
    let mut file = std::io::BufWriter::with_capacity(65536, super::progress::Io(file, counter));
    serde_json::to_writer(&mut file, value)?;
    file.write_all(b"\n")?;
    file.flush()?;
    file.get_ref().0.sync_all()?;
    fs::rename(temp, path)?;
    fs::File::open(path.parent().unwrap())?.sync_all()?;
    let file = file.into_inner().map_err(|error| error.into_error())?.0;
    Ok(readable.then_some(file))
}
impl TransferService {
    pub fn operation_keys<N>(&self, op: &Operation<N>) -> Vec<String> {
        let mut keys = vec![format!("operation:{}", op.id)];
        if super::droid::has_snapshots(op) {
            keys.push("droid-snapshots".into());
        }
        if op.codex_names.is_some() {
            keys.push("codex-name-index".into());
        }
        for member in &op.group().members {
            keys.push(format!("session:{}", member.uid));
            if member.source == "agy"
                && let Ok(uid) = self.agy_uid(&member.sid)
            {
                // During /check and /receive the operation still carries the
                // sender's UID. Also lock the receiver's private mirror identity.
                if uid != member.uid {
                    keys.push(format!("session:{uid}"));
                }
            } else if let Some(staged) = &op.staged
                && let Ok(uid) = self.member_target_uid(op, member, staged)
            {
                keys.push(format!("session:{uid}"));
            }
        }
        keys
    }
    pub async fn operation_guard(
        &self,
        id: &str,
    ) -> Result<Vec<tokio::sync::OwnedMutexGuard<()>>, TransferError> {
        let op = self.load(id)?;
        Ok(self.locks.acquire(self.operation_keys(&op)).await)
    }
    pub async fn session_guard(&self, uid: &str) -> Vec<tokio::sync::OwnedMutexGuard<()>> {
        let mut keys = vec![format!("session:{uid}")];
        if uid.starts_with("droid:") {
            keys.push("droid-snapshots".into());
        }
        self.locks.acquire(keys).await
    }
    pub(crate) fn open_with_names(
        directory: PathBuf,
        mut roots: SessionRoots,
        metadata: Option<Arc<MetadataStore>>,
        names_path: Option<PathBuf>,
        agy: Option<super::agy::Store>,
    ) -> Result<Self, TransferError> {
        let started = std::time::Instant::now();
        let mut journal_count = 0;
        let mut journal_bytes = 0;
        let mut recovery_count = 0;
        let home = roots
            .codex
            .as_ref()
            .map(|root| {
                if root
                    .file_name()
                    .is_some_and(|s| s == "sessions" || s == "archived_sessions")
                {
                    root.parent().unwrap().to_owned()
                } else {
                    root.clone()
                }
            })
            .unwrap_or_else(|| directory.join("unconfigured-codex"));
        if roots.codex.is_some() {
            roots.codex = Some(home.clone());
        }
        fs::create_dir_all(&directory)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
        }
        let names_path = names_path.unwrap_or_else(|| home.join("session_index.jsonl"));
        let service = Self {
            frozen: std::sync::Mutex::new(match fs::read(directory.join("frozen.json")) {
                Ok(raw) => serde_json::from_slice(&raw)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
                Err(e) => return Err(e.into()),
            }),
            inventory: SessionStore::with_metadata_and_names(
                roots.clone(),
                metadata.clone(),
                Some(names_path.clone()),
            ),
            names_path,
            references: super::references::Cache::open(directory.join("relationships-v1.json")),
            relationship_refresh: Default::default(),
            journals: Default::default(),
            progress: Default::default(),
            progress_public: Default::default(),
            link_records: Default::default(),
            directory,
            roots,
            agy,
            home,
            locks: Default::default(),
            interrupts: Default::default(),
            foreground: Default::default(),
            metadata,
        };
        // Recovery is performed before the service starts accepting launches.
        for entry in fs::read_dir(&service.directory)? {
            let path = entry?.path();
            if !path.is_dir() {
                continue;
            }
            let file = path.join("operation.json");
            if !file.exists() {
                let name = path.file_name().unwrap().to_string_lossy();
                let id = name.strip_prefix("incoming-").unwrap_or(&name);
                if id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
                    fs::remove_dir_all(path)?;
                }
                continue;
            }
            journal_count += 1;
            journal_bytes += fs::metadata(&file)?.len();
            let index = service.journal_index(&file)?;
            let operation = &index.summary;
            service.remember_index(&index);
            let recover = || {
                let mut full = service.load(&operation.id)?;
                full.created_ms = index.public["created_ms"]
                    .as_u64()
                    .unwrap_or(full.created_ms);
                Ok::<_, TransferError>(full)
            };
            if operation.phase == "aborted" {
                service.cleanup_directory(&operation.id)?;
                continue;
            }
            if operation.phase == "aborting" && !index.moving && !index.incoming {
                recovery_count += 1;
                if let Err(error) = service.abort_local(&operation.id) {
                    let mut operation = recover()?;
                    operation.error = Some(error.message);
                    service.save(&operation)?;
                }
                continue;
            }
            if operation.phase == "aborting" && index.incoming {
                // The source already durably rejected future ownership switches.
                recovery_count += 1;
                if let Err(error) = service.abort_target(&operation.id) {
                    let mut operation = recover()?;
                    operation.error = Some(error.message);
                    service.save(&operation)?;
                }
                continue;
            }
            if operation.phase == "complete" {
                service.cleanup_publications(
                    &operation.id,
                    &index.publications,
                    &index.replaced_files,
                )?;
                if index.incoming {
                    service.reclaim_active_uids(
                        &operation.id,
                        operation.ownership_sequence,
                        &index.active_uids,
                    )?;
                }
            }
            if matches!(
                operation.phase.as_str(),
                "publishing" | "verifying" | "rollback_required"
            ) {
                recovery_count += 1;
                let mut operation = recover()?;
                match service.rollback(&operation) {
                    Ok(()) => operation.phase = "failed".into(),
                    Err(e) => {
                        operation.phase = "rollback_required".into();
                        operation.error = Some(e.message);
                    }
                }
                service.save(&operation)?;
            }
        }
        let (journal_bytes_read, index_hits) = service.journals.startup_stats();
        crate::log::info(
            "transfer.startup",
            json!({"ms":started.elapsed().as_millis(),"journals":journal_count,
                "journal_bytes":journal_bytes,"journal_bytes_read":journal_bytes_read,
                "index_hits":index_hits,"recoveries":recovery_count}),
        );
        Ok(service)
    }
    pub fn load(&self, id: &str) -> Result<Operation, TransferError> {
        self.load_journal(id)
    }
    fn load_journal<N: serde::de::DeserializeOwned + Default>(
        &self,
        id: &str,
    ) -> Result<Operation<N>, TransferError> {
        if id.len() != 36 || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            return Err(TransferError::new("move_plan_stale", "迁移记录不存在"));
        }
        let _work = self.progress.enter(id);
        let path = self.directory.join(id).join("operation.json");
        let mut file = fs::File::open(path)?;
        let counter =
            super::progress::Task::new("读取迁移记录", "bytes", Some(file.metadata()?.len()));
        let mut raw = Vec::new();
        // Do not apply cancellation to journal reads: compensation also needs them.
        std::io::copy(&mut file, &mut super::progress::Io(&mut raw, counter))?;
        self.journals.record_read(raw.len() as u64);
        let _decode = super::progress::Task::new("解析迁移记录", "", None);
        Ok(serde_json::from_slice(&raw)?)
    }
    pub(super) fn save(&self, op: &Operation) -> Result<(), TransferError> {
        persist(&self.directory.join(&op.id).join("operation.json"), op)?;
        self.remember_links(op);
        self.save_journal_index(op);
        Ok(())
    }
    pub fn progress_status(&self, id: &str) -> Result<Value, TransferError> {
        let mut value = self
            .progress_public
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
            .ok_or_else(|| TransferError::new("move_plan_stale", "迁移操作不存在"))?;
        value["work"] = self.progress.snapshot(id);
        Ok(value)
    }
    pub fn store(&self) -> &SessionStore {
        &self.inventory
    }
    pub fn inventory_snapshot(&self) -> Result<SessionSnapshot, TransferError> {
        let started = std::time::Instant::now();
        let result = self
            .store()
            .search_snapshot()
            .map_err(|e| TransferError::new("move_inventory", e.message));
        crate::log::info(
            "transfer.inventory",
            serde_json::json!({"ms": started.elapsed().as_millis()}),
        );
        result
    }
    pub(crate) fn group_in(
        &self,
        selected: &str,
        snapshot: &SessionSnapshot,
    ) -> Result<group::Group, TransferError> {
        self.groups_in_mode(selected, &[], snapshot, group::DeriveMode::Move)
    }

    pub(crate) fn tree_delete_group_in(
        &self,
        selected: &str,
        snapshot: &SessionSnapshot,
    ) -> Result<group::Group, TransferError> {
        self.groups_in_mode(selected, &[], snapshot, group::DeriveMode::TreeDelete)
    }

    pub(crate) fn groups_in(
        &self,
        selected: &str,
        related: &[String],
        snapshot: &SessionSnapshot,
    ) -> Result<group::Group, TransferError> {
        self.groups_in_mode(selected, related, snapshot, group::DeriveMode::Move)
    }

    fn groups_in_mode(
        &self,
        selected: &str,
        related: &[String],
        snapshot: &SessionSnapshot,
        mode: group::DeriveMode,
    ) -> Result<group::Group, TransferError> {
        // Query the reverse index after refreshing changed native inputs.
        // The first request builds it on demand; unchanged histories are reused.
        // Only the relationship inventory is serialized; page, composer and
        // history readers use their own store and never wait on this lock.
        let mut inventory = self
            .relationship_refresh
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let started = std::time::Instant::now();
        let result = inventory.group_for(snapshot, selected, related, &self.references, mode);
        crate::log::info(
            "transfer.relationships",
            serde_json::json!({"ms": started.elapsed().as_millis()}),
        );
        result.map(|group| group.with_grok_projection(self.roots.grok_unified.as_deref()))
    }
    pub(crate) fn any_locked(
        &self,
        uids: &std::collections::BTreeSet<String>,
    ) -> Result<bool, TransferError> {
        let now = super::bundle::now();
        if self.frozen_uids().iter().any(|uid| uids.contains(uid)) {
            return Ok(true);
        }
        Ok(self.journal_summaries()?.iter().any(|op| {
            (op.phase != "exporting" || op.export_lease_until > now)
                && op.locked_uids.iter().any(|uid| uids.contains(uid))
        }))
    }
    pub fn locked(&self, uid: &str) -> Result<bool, TransferError> {
        if self.frozen_uids().contains(uid) {
            return Ok(true);
        }
        Ok(self.journal_summaries()?.iter().any(|op| {
            op.locked_uids.contains(uid)
                && (op.phase != "exporting" || op.export_lease_until > super::bundle::now())
        }))
    }
    pub fn plan_selection(
        &self,
        selected: &str,
        snapshot: &SessionSnapshot,
        selection: super::selection::Selection,
    ) -> Result<Operation, TransferError> {
        let group = self.selected_group(selected, &selection.uids, snapshot)?;
        let expanded = group
            .members
            .iter()
            .map(|member| member.uid.clone())
            .collect::<BTreeSet<_>>();
        if expanded != selection.uids {
            return Err(TransferError::new(
                "move_plan_stale",
                "原生历史依赖已变化，请重新读取迁移树",
            ));
        }
        self.plan_group(selected, false, group, Some(selection))
    }
    pub(super) fn check_projection(&self, group: &group::Group) -> Result<(), TransferError> {
        if group.members.iter().any(|m| {
            m.grok_unified
                || (m.source == "grok" && super::grok_projection_path(&self.roots, &m.path))
        }) {
            return Err(super::grok_projection_error());
        }
        Ok(())
    }

    fn plan_group(
        &self,
        selected: &str,
        new_ids: bool,
        group: group::Group,
        selection: Option<super::selection::Selection>,
    ) -> Result<Operation, TransferError> {
        self.check_projection(&group)?;
        for member in &group.members {
            if self.locked(&member.uid)? {
                return Err(TransferError::new(
                    "move_recovery_required",
                    "会话组有尚未恢复的迁移操作",
                ));
            }
        }
        if group.members.iter().any(|m| m.source == "kiro") {
            return Err(native::kiro_transfer_unsupported());
        }
        let mut codex_group = group.clone();
        codex_group.members.retain(|m| m.source == "codex");
        let mut file_group = group.clone();
        file_group.members.retain(|m| m.source != "codex");
        let file_plan = if file_group.members.is_empty() {
            None
        } else {
            Some(files::Plan::build_with_store(
                file_group,
                new_ids,
                self.agy.as_ref(),
            )?)
        };
        let mut plan = codex::plan(
            codex_group,
            if new_ids {
                codex::Mode::Clone
            } else {
                codex::Mode::Move
            },
        )?;
        if !plan.reference_issues.is_empty() {
            return Err(TransferError::new(
                "move_reference_unsupported",
                plan.reference_issues
                    .iter()
                    .map(|v| v.reason.clone())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>()
                    .join("；"),
            ));
        }
        for member in &group.members {
            if !member.cwd.is_empty() && !Path::new(&member.cwd).is_dir() {
                return Err(TransferError::new(
                    "move_cwd_missing",
                    "会话的工作目录不存在",
                ));
            }
        }
        let native = if plan.files.is_empty() {
            Native::default()
        } else {
            native::capture(&self.home, &plan)?
        };
        native::extend_identities(&native, &mut plan)?;
        let codex_names = if plan.files.is_empty() {
            None
        } else {
            Some(names::Names::capture(&self.names_path, &plan)?)
        };
        let dynamic_tools = tool_requirements::collect(&plan, &native)?;
        let agy_catalog = self.capture_agy(&group)?;
        let id = codex::uuid()?;
        let directory = self.directory.join(&id);
        fs::create_dir(&directory)?;
        let mut planning = super::cleanup::PlanningDirectory(directory.clone(), false);
        let moving = selection.is_some();
        let mut op = Operation {
            selection,
            id,
            compacted: false,
            created_ms: crate::session_links::now_ms(),
            phase: "planned".into(),
            uid: selected.into(),
            target_uid: None,
            plan,
            native,
            codex_names,
            rewritten: None,
            staged: None,
            error: None,
            metadata_before: BTreeMap::new(),
            previous_records: BTreeMap::new(),
            metadata_after: BTreeMap::new(),
            metadata_replaced: BTreeMap::new(),
            dynamic_tools: Some(dynamic_tools),
            full_group: Some(group),
            file_plan,
            agy_catalog,
            file_publications: Vec::new(),
            droid_publications: Vec::new(),
            incoming_digest: None,
            export_lease_until: 0,
            reused_files: BTreeSet::new(),
            replaced_files: BTreeMap::new(),
            native_before: None,
            moving,
            storage_probes: BTreeMap::new(),
            reclaimed_by: BTreeMap::new(),
            ownership_sequence: 0,
        };
        let selected_file = op
            .group()
            .members
            .iter()
            .find(|m| m.uid == op.group().selected)
            .unwrap();
        op.target_uid = Some(self.planned_target_uid(&op, selected_file)?);
        if let Some(metadata) = &self.metadata {
            let snapshot = metadata.snapshot();
            let records = if new_ids {
                None
            } else {
                Some(
                    metadata
                        .continued_records()
                        .map_err(|error| TransferError::new("record_index", error.message))?,
                )
            };
            let members = op.group().members.clone();
            for member in &members {
                let before = snapshot.row(&member.uid);
                op.metadata_before
                    .insert(member.uid.clone(), before.clone());
                let mut after = serde_json::Map::new();
                for key in [
                    "starred",
                    "starred_at",
                    "group",
                    "fork_parent_visible",
                    "nest_initialized",
                ] {
                    if let Some(v) = before.get(key) {
                        after.insert(key.into(), v.clone());
                    }
                }
                if !new_ids {
                    for key in ["rewind_sid", "rewind_origins"] {
                        if let Some(value) = before.get(key) {
                            after.insert(key.into(), value.clone());
                        }
                    }
                }
                if let Some(records) = &records {
                    let mut previous = records.previous(&member.uid, &member.sid);
                    if before["previous_record_sid"] == member.sid {
                        previous.extend(
                            before["previous_records"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(Value::as_str)
                                .map(str::to_owned),
                        );
                    }
                    if !previous.is_empty() {
                        after.insert("previous_record_sid".into(), json!(member.sid));
                        after.insert("previous_records".into(), json!(previous));
                        op.previous_records.insert(member.uid.clone(), previous);
                    }
                }
                if let Some(mut relation) = before.get("nest_parent").cloned() {
                    if let Some(selection) = &op.selection {
                        let parent_node = relation["node_id"]
                            .as_str()
                            .unwrap_or(&selection.source_node);
                        let moved = parent_node == selection.source_node
                            && members.iter().any(|parent| {
                                parent.source == relation["source"] && parent.sid == relation["sid"]
                            });
                        let node = if moved {
                            &selection.target_node
                        } else {
                            parent_node
                        };
                        if node == selection.target_node {
                            relation.as_object_mut().unwrap().remove("node_id");
                        } else {
                            relation["node_id"] = node.to_owned().into();
                        }
                        if moved || relation["binding"]["kind"] == "local" {
                            relation["binding"] = json!(crate::metadata::ParentBinding::Move {
                                operation: op.id.clone(),
                            });
                        }
                    }
                    if relation["node_id"].is_null()
                        && let Some(mapped) = relation["sid"].as_str().and_then(|id| {
                            op.mapped_session(relation["source"].as_str().unwrap_or(""), id)
                        })
                    {
                        relation["sid"] = mapped.clone().into();
                    }
                    after.insert("nest_parent".into(), relation);
                }
                if new_ids && !after.is_empty() {
                    after.insert("clone_operation".into(), op.id.clone().into());
                }
                op.metadata_after
                    .insert(self.planned_target_uid(&op, member)?, after.into());
            }
        }
        if op.selection.is_some() {
            for (provider, root) in self.bundle_roots(&op)? {
                op.storage_probes
                    .insert(provider, super::environment::StorageProbe::create(&root)?);
            }
        }
        self.save(&op)?;
        planning.1 = true;
        self.touch(&op.id);
        Ok(op)
    }
    /// Preparation belongs to execution, never to opening the preview dialog.
    /// Persist only complete staging; interrupted preparation is rebuilt from
    /// the same confirmed identity map on retry.
    pub(super) fn prepare(&self, op: &mut Operation) -> Result<(), TransferError> {
        self.check_projection(op.group())?;
        if op.staged.is_some() {
            return Ok(());
        }
        let directory = self.directory.join(&op.id);
        for name in ["staging", "staging-files"] {
            let path = directory.join(name);
            if path.exists() {
                fs::remove_dir_all(path)?;
            }
        }
        op.file_publications.clear();
        let staged = codex::stage(&op.plan, &directory.join("staging"))?;
        let rewritten = native::rewrite(&op.native, &op.plan, &staged, &self.home)?;
        if op.new_ids() {
            native::preflight_copy(&rewritten, false)?;
        }
        if let Some(files) = &op.file_plan {
            let staging = directory.join("staging-files");
            files.stage(&staging)?;
            for file in &files.files {
                let stage = staging.join(&file.provider).join(&file.target);
                let sha256 = hash(&stage)?;
                if file.provider == "agy" && sha256 != file.sha256 {
                    return Err(super::agy::changed());
                }
                op.file_publications.push(Publication {
                    source: file.source.clone(),
                    target: files.roots[&file.provider].join(&file.target),
                    sha256,
                    symlink: file.is_symlink(),
                    staging: stage,
                });
            }
        }
        op.rewritten = Some(rewritten);
        op.staged = Some(staged);
        self.save(op)
    }
    fn planned_target_uid(
        &self,
        op: &Operation,
        member: &group::Member,
    ) -> Result<String, TransferError> {
        if member.source == "codex" {
            let file = op
                .plan
                .files
                .iter()
                .find(|f| f.source == member.path)
                .ok_or_else(|| TransferError::new("move_identity", "缺少目标历史"))?;
            Ok(uid(&self
                .home
                .join(codex::relative(file, &op.plan.identities)?)))
        } else {
            Ok(crate::sessions::uid_for(
                &member.source,
                &op.file_plan.as_ref().unwrap().member_target(member)?,
            ))
        }
    }
    pub fn recheck(&self, op: &Operation) -> Result<(), TransferError> {
        self.recheck_in(op, &self.inventory_snapshot()?)
    }
    pub(super) fn recheck_in(
        &self,
        op: &Operation,
        snapshot: &SessionSnapshot,
    ) -> Result<(), TransferError> {
        let current = if let Some(selection) = &op.selection {
            self.selected_group(&op.uid, &selection.uids, snapshot)?
        } else {
            self.group_in(&op.uid, snapshot)?
        };
        let old: BTreeSet<_> = op
            .group()
            .members
            .iter()
            .map(|m| (&m.uid, &m.sid))
            .collect();
        let now: BTreeSet<_> = current.members.iter().map(|m| (&m.uid, &m.sid)).collect();
        if old != now || !current.blockers.is_empty() || current.edges != op.group().edges {
            return Err(TransferError::new(
                "move_plan_stale",
                "会话组关联已变化，请重新查看迁移清单",
            ));
        }
        for f in &op.plan.files {
            if !fs::symlink_metadata(&f.source)?.is_file()
                || hash_contents(&f.source, false, false)? != f.sha256
            {
                return Err(TransferError::new(
                    "move_plan_stale",
                    "会话历史已变化，请重新查看迁移清单",
                ));
            }
        }
        if let Some(metadata) = &self.metadata {
            let snapshot = metadata.snapshot();
            for (uid, row) in &op.metadata_before {
                if snapshot.row(uid) != *row {
                    return Err(TransferError::new(
                        "move_plan_stale",
                        "源会话显示设置已变化，请重新查看迁移清单",
                    ));
                }
            }
        }
        if let Some(files) = &op.file_plan {
            let now = files::Plan::build_with_store(files.group.clone(), false, self.agy.as_ref())?;
            let after = now
                .files
                .iter()
                .map(|f| (&f.source, f))
                .collect::<BTreeMap<_, _>>();
            let changed = || TransferError::new("move_plan_stale", "会话附属文件已变化");
            if files.files.len() != after.len() {
                return Err(changed());
            }
            for before in &files.files {
                let current = after.get(&before.source).ok_or_else(changed)?;
                if before.is_symlink() != current.is_symlink()
                    || (before.sha256 != current.sha256
                        && !(before.legacy_link_digest()
                            && hash_contents(&current.source, true, true)? == before.sha256))
                {
                    return Err(changed());
                }
            }
        }
        if !op.plan.files.is_empty() && native::capture(&self.home, &op.plan)? != op.native {
            return Err(TransferError::new(
                "move_plan_stale",
                "原生会话元数据已变化，请重新查看迁移清单",
            ));
        }
        if self.capture_agy(op.group())? != op.agy_catalog {
            return Err(super::agy::changed());
        }
        if let Some(names) = &op.codex_names {
            names.recheck(&self.names_path, &op.plan)?;
        }
        Ok(())
    }
    pub(crate) fn member_target_uid<N>(
        &self,
        op: &Operation<N>,
        member: &group::Member,
        staged: &StagedClone,
    ) -> Result<String, TransferError> {
        if member.source == "agy" && op.incoming_digest.is_some() {
            self.agy_uid(&member.sid)
        } else if member.source == "codex" {
            let file = staged
                .files
                .iter()
                .find(|f| f.source == member.path)
                .ok_or_else(|| TransferError::new("move_identity", "缺少目标历史"))?;
            Ok(uid(&self.home.join(&file.relative)))
        } else {
            let plan = op.file_plan.as_ref().unwrap();
            let path = plan.member_target(member)?;
            Ok(crate::sessions::uid_for(&member.source, &path))
        }
    }
    pub(super) fn publications<N>(&self, op: &Operation<N>) -> Vec<Publication> {
        let mut result = op.file_publications.clone();
        result.extend(op.droid_publications.clone());
        if let Some(staged) = &op.staged {
            result.extend(staged.files.iter().map(|f| {
                Publication {
                    source: f.source.clone(),
                    staging: self
                        .directory
                        .join(&op.id)
                        .join("staging")
                        .join(&f.relative),
                    target: self.home.join(&f.relative),
                    sha256: f.sha256.clone(),
                    symlink: false,
                }
            }));
        }
        result
    }
    fn marker(id: &str, target: &Path) -> PathBuf {
        target.with_file_name(format!(
            ".sessiondock-{id}-{}.pending",
            target.file_name().unwrap().to_string_lossy()
        ))
    }
    fn owns(id: &str, target: &Path) -> bool {
        // Ownership is the marker's device/inode identity, Unix only.
        #[cfg(not(unix))]
        let _ = (id, target);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if let (Ok(a), Ok(b)) = (
                fs::symlink_metadata(target),
                fs::symlink_metadata(Self::marker(id, target)),
            ) {
                return a.dev() == b.dev() && a.ino() == b.ino();
            }
        }
        false
    }
    /// Keep the small durable decision, remove only private transfer payloads.
    pub(super) fn cleanup_staging<N>(&self, op: &Operation<N>) -> Result<(), TransferError> {
        self.cleanup_directory(&op.id)
    }
    fn cleanup_directory(&self, id: &str) -> Result<(), TransferError> {
        let directory = self.directory.join(id);
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            if entry.file_name() == "operation.json" || entry.file_name() == journal::INDEX_FILE {
                continue;
            }
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
        fs::File::open(directory)?.sync_all()?;
        Ok(())
    }
    pub(super) fn cleanup_markers<N>(&self, op: &Operation<N>) -> Result<(), TransferError> {
        self.cleanup_publications(&op.id, &self.publications(op), &op.replaced_files)
    }
    fn cleanup_publications(
        &self,
        id: &str,
        publications: &[Publication],
        replaced_files: &BTreeMap<PathBuf, prefix::Original>,
    ) -> Result<(), TransferError> {
        for file in publications {
            let marker = Self::marker(id, &file.target);
            if let Some(old) = replaced_files.get(&file.target) {
                for (path, expected) in [
                    (marker.with_extension("publish"), &file.sha256),
                    (marker.with_extension("restore"), &old.sha256),
                ] {
                    if let Ok(metadata) = fs::symlink_metadata(&path) {
                        if !metadata.is_file() || hash(&path)? != *expected {
                            return Err(TransferError::new(
                                "move_recovery_required",
                                "目标合并临时文件已变化，保留现场",
                            ));
                        }
                        fs::remove_file(path)?;
                        fs::File::open(file.target.parent().unwrap())?.sync_all()?;
                    }
                }
            }
            if fs::symlink_metadata(&marker).is_ok() {
                fs::remove_file(marker)?;
                fs::File::open(file.target.parent().unwrap())?.sync_all()?;
            }
        }
        Ok(())
    }
    pub(super) fn rollback(&self, op: &Operation) -> Result<(), TransferError> {
        if let Some(names) = &op.codex_names {
            names.rollback(&self.names_path)?;
        }
        let files: Vec<_> = self
            .publications(op)
            .into_iter()
            .filter(|f| !op.reused_files.contains(&f.target))
            .collect();
        for file in &files {
            if let Some(old) = op.replaced_files.get(&file.target) {
                prefix::check_restore(op, file, old)?;
                continue;
            }
            if fs::symlink_metadata(&file.target).is_ok()
                && (!Self::owns(&op.id, &file.target) || hash(&file.target)? != file.sha256)
            {
                return Err(TransferError::new(
                    "move_recovery_required",
                    "克隆文件已变化或不属于本次操作，保留现场等待恢复",
                ));
            }
        }
        if let Some(metadata) = &self.metadata {
            metadata
                .transfer_prefix_rows(&op.metadata_after, &op.metadata_replaced, true)
                .map_err(|e| TransferError::new(e.code, e.message))?;
        }
        if let Some(native) = &op.rewritten {
            native::rollback(native, &op.id)?;
        }
        self.retire_agy(op, true)?;
        for file in files {
            if let Some(old) = op.replaced_files.get(&file.target) {
                prefix::restore(op, &file, old)?;
                continue;
            }
            if fs::symlink_metadata(&file.target).is_ok() {
                fs::remove_file(&file.target)?;
                fs::File::open(file.target.parent().unwrap())?.sync_all()?;
            }
        }
        self.cleanup_markers(op)
    }
    pub fn execute(
        &self,
        mut op: Operation,
        snapshot: Option<&SessionSnapshot>,
    ) -> Result<Operation, TransferError> {
        if matches!(op.phase.as_str(), "complete" | "ready") {
            return Ok(op);
        }
        let _work = self.progress.enter(&op.id);
        let _scope = super::coordination::Scope::enter(self.interrupts.flag(&op.id));
        super::coordination::check()?;
        if op.phase == "failed" && (!op.moving || op.incoming_digest.is_some()) {
            // A failed phase is written only after compensation succeeded.
            // Retry the same identity map; all preflight checks still run below.
            op.phase = "planned".into();
            op.error = None;
            self.save(&op)?;
        }
        if op.phase != "planned" {
            return Err(TransferError::new(
                "move_recovery_required",
                op.error
                    .unwrap_or_else(|| "复制操作需要恢复或重新发起".into()),
            ));
        }
        if op.incoming_digest.is_none() {
            if op.moving || !op.new_ids() {
                return Err(TransferError::new(
                    "move_conflict",
                    "保留身份复制需要另一台机器",
                ));
            }
            if let Some(snapshot) = snapshot {
                self.recheck_in(&op, snapshot)?;
            } else {
                self.recheck(&op)?;
            }
            self.prepare(&mut op)?;
        } else {
            let snapshots: Vec<super::environment::Snapshot> = serde_json::from_slice(&fs::read(
                self.directory
                    .join(&op.id)
                    .join("incoming-environment.json"),
            )?)?;
            for snapshot in snapshots {
                snapshot.recheck()?;
            }
        }
        self.prepare_agy_target(&mut op)?;
        op.droid_publications.clear();
        let mut extended_metadata = BTreeSet::new();
        if !op.new_ids() {
            let (mut extended, metadata) = prefix::prepare(self, &mut op)?;
            extended.extend(self.returning_placeholders(&op)?);
            extended_metadata = metadata;
            op.native_before = Some(native::preflight_prefix(
                op.rewritten.as_ref().unwrap(),
                &extended,
            )?);
        } else {
            native::preflight_copy(op.rewritten.as_ref().unwrap(), false)?;
        }
        super::droid::prepare_target(self, &mut op)?;
        op.reused_files.clear();
        for file in self.publications(&op) {
            if fs::symlink_metadata(&file.target).is_ok() {
                if op.replaced_files.contains_key(&file.target) {
                    continue;
                }
                if !op.new_ids()
                    && hash(&file.target)? == file.sha256
                    && fs::symlink_metadata(&file.target)?.is_symlink() == file.symlink
                {
                    #[cfg(unix)]
                    if !file.symlink {
                        use std::os::unix::fs::PermissionsExt;
                        if fs::metadata(&file.target)?.permissions().mode() & 0o111
                            != fs::metadata(&file.staging)?.permissions().mode() & 0o111
                        {
                            return Err(TransferError::new(
                                "move_conflict",
                                "目标文件执行权限不同",
                            ));
                        }
                    }
                    op.reused_files.insert(file.target);
                    continue;
                }
                return Err(TransferError::new("move_conflict", "目标文件已存在"));
            }
        }
        if !op.new_ids()
            && let Some(metadata) = &self.metadata
        {
            let current = metadata.snapshot();
            op.metadata_replaced.clear();
            let portable = [
                "starred",
                "starred_at",
                "group",
                "fork_parent_visible",
                "nest_parent",
                "nest_initialized",
                "rewind_sid",
                "rewind_origins",
                "previous_records",
                "previous_record_sid",
            ];
            for (uid, row) in &mut op.metadata_after {
                let before = current.row(uid);
                if let Some(parent) = row.get_mut("nest_parent").and_then(Value::as_object_mut)
                    && let Some(existing) = before["nest_parent"].as_object()
                    && ["source", "sid", "node_id"]
                        .iter()
                        .all(|key| parent.get(*key) == existing.get(*key))
                {
                    // Same saved address: keep the destination's binding and
                    // let the existing reuse/conflict rules compare the row.
                    if let Some(binding) = existing.get("binding") {
                        parent.insert("binding".into(), binding.clone());
                    } else {
                        parent.remove("binding");
                    }
                }
                let mut merged = before.as_object().cloned().unwrap_or_default();
                merged.remove("clone_operation");
                for key in portable {
                    merged.remove(key);
                    if let Some(value) = row.get(key) {
                        merged.insert(key.into(), value.clone());
                    }
                }
                let mut comparable = before.clone();
                comparable
                    .as_object_mut()
                    .unwrap()
                    .remove("clone_operation");
                if Value::Object(merged.clone()) == comparable {
                    *row = json!({}); // Already owned by the destination; no receipt.
                    continue;
                }
                if before != json!({}) {
                    if !extended_metadata.contains(uid) {
                        return Err(TransferError::new(
                            "move_conflict",
                            "目标会话显示设置不同且历史没有延长",
                        ));
                    }
                    if !before["nest_parent"].is_null()
                        && before["nest_parent"] != row["nest_parent"]
                    {
                        return Err(TransferError::new("move_conflict", "目标会话附属关系不同"));
                    }
                    op.metadata_replaced.insert(uid.clone(), before);
                }
                if !merged.is_empty() || op.metadata_replaced.contains_key(uid) {
                    merged.insert("clone_operation".into(), op.id.clone().into());
                }
                *row = merged.into();
            }
            op.metadata_after.retain(|_, row| row != &json!({}));
        }
        let names_before = op
            .codex_names
            .as_mut()
            .map(|names| names.prepare(&self.names_path))
            .transpose()?;
        op.phase = "publishing".into();
        let mut phase_journal = phase_journal::PhaseJournal::start(self, &op)?;
        let result = (|| {
            let publications = self.publications(&op);
            let progress =
                super::progress::Task::new("发布历史文件", "份", Some(publications.len() as u64));
            for (index, file) in publications.into_iter().enumerate() {
                progress.set(index as u64);
                if op.reused_files.contains(&file.target) {
                    if hash(&file.target)? != file.sha256 {
                        return Err(TransferError::new("move_plan_stale", "目标复用文件已变化"));
                    }
                    continue;
                }
                let target = file.target;
                let parent = target.parent().unwrap();
                fs::create_dir_all(parent)?;
                let staging = file.staging;
                if hash(&staging)? != file.sha256 {
                    return Err(TransferError::new("move_plan_stale", "迁移暂存数据已变化"));
                }
                // Copy to an unindexed sibling then link with no-replace semantics;
                // publication is atomic even when state and CLI roots differ in FS.
                let temp = Self::marker(&op.id, &target);
                if file.symlink {
                    #[cfg(unix)]
                    std::os::unix::fs::symlink(fs::read_link(&staging)?, &temp)?;
                    #[cfg(not(unix))]
                    return Err(TransferError::new(
                        "move_platform",
                        "此平台不支持迁移符号链接",
                    ));
                } else {
                    let mut out = fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&temp)?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let executable = fs::metadata(&staging)?.permissions().mode() & 0o111;
                        out.set_permissions(fs::Permissions::from_mode(0o600 | executable))?;
                    }
                    let bytes = super::progress::Task::new(
                        "写入目标历史",
                        "bytes",
                        Some(fs::metadata(&staging)?.len()),
                    );
                    super::coordination::copy(
                        &mut fs::File::open(staging)?,
                        &mut super::progress::Io(&mut out, bytes),
                    )?;
                    out.sync_all()?;
                }
                if let Some(old) = op.replaced_files.get(&target) {
                    if hash(&target)? != old.sha256 {
                        return Err(TransferError::new(
                            "move_plan_stale",
                            "目标前缀在发布前发生变化",
                        ));
                    }
                    // Keep the marker as proof of ownership for compensation.
                    let publication = temp.with_extension("publish");
                    fs::hard_link(&temp, &publication)?;
                    fs::rename(&publication, &target)?;
                } else {
                    fs::hard_link(&temp, &target)?;
                }
                fs::File::open(parent)?.sync_all()?;
            }
            drop(progress);
            if let Some(names) = &op.codex_names {
                names.publish(&self.names_path, names_before.as_ref().unwrap())?;
            }
            native::insert_with_prefix(
                op.rewritten.as_ref().unwrap(),
                &op.id,
                !op.new_ids(),
                op.native_before.as_ref(),
            )?;
            self.publish_agy(&op)?;
            if let Some(metadata) = &self.metadata {
                metadata
                    .transfer_prefix_rows(&op.metadata_after, &op.metadata_replaced, false)
                    .map_err(|e| TransferError::new(e.code, e.message))?;
            }
            op.phase = "verifying".into();
            phase_journal.save(self, &op)?;
            // Incoming source snapshots are rechecked on the source node by
            // the Hub. The receiver need not contain any original identities.
            if op.incoming_digest.is_none() {
                self.recheck(&op)?;
            }
            let target_uids = op
                .group()
                .members
                .iter()
                .map(|member| self.member_target_uid(&op, member, op.staged.as_ref().unwrap()))
                .collect::<Result<BTreeSet<_>, _>>()?;
            let snapshot = self.inventory_snapshot()?;
            let group = {
                let _guard = self
                    .relationship_refresh
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if op.selection.is_some() {
                    group::derive_selected_published(&snapshot, &self.references, &target_uids)?
                } else {
                    group::derive_published(
                        &snapshot,
                        op.target_uid.as_ref().unwrap(),
                        &self.references,
                        &target_uids,
                    )?
                }
            };
            if !group.blockers.is_empty() || group.members.len() != op.group().members.len() {
                return Err(TransferError::new(
                    "move_verify",
                    "迁移后的原生历史关系不完整",
                ));
            }
            let wanted: BTreeSet<_> = op
                .group()
                .members
                .iter()
                .filter_map(|m| {
                    op.mapped_session(&m.source, &m.sid)
                        .map(|id| (m.source.clone(), id.clone()))
                })
                .collect();
            if group
                .members
                .iter()
                .any(|m| !wanted.contains(&(m.source.clone(), m.sid.clone())))
            {
                return Err(TransferError::new("move_verify", "克隆仍引用源组身份"));
            }
            super::coordination::check()?;
            op.phase = if op.moving { "ready" } else { "complete" }.into();
            if op.phase == "complete" {
                op.ownership_sequence = self.next_ownership_sequence()?;
            }
            phase_journal.save(self, &op)?;
            Ok(())
        })();
        if let Err(error) = result {
            op.error = Some(error.message.clone());
            op.phase = "rollback_required".into();
            phase_journal.save(self, &op)?;
            // Compensation must not inherit the interrupted worker's flag.
            drop(_scope);
            if let Err(recovery) = self.rollback(&op) {
                op.error = Some(format!("{}；回滚：{}", error.message, recovery.message));
                phase_journal.save(self, &op)?;
                return Err(recovery);
            }
            op.phase = "failed".into();
            phase_journal.save(self, &op)?;
            return Err(error);
        }
        if op.phase == "complete" {
            self.cleanup_markers(&op)?;
            self.reclaim_prior_moves(&op)?;
            self.compact_after_finish(&mut op);
        }
        Ok(op)
    }
    pub fn link_map<N>(op: &Operation<N>) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        for (old, new) in &op.plan.identities.threads {
            map.insert(format!("codex:{old}"), format!("codex:{new}"));
        }
        if let Some(plan) = &op.file_plan {
            for (old, new) in &plan.sessions {
                if let Some((source, _)) = old.split_once(':') {
                    map.insert(old.clone(), format!("{source}:{new}"));
                }
            }
        }
        for member in &op.group().members {
            if let Some(target) = map
                .get(&format!("{}:{}", member.source, member.sid))
                .cloned()
            {
                if !op.new_ids() {
                    let row = op.metadata_before.get(&member.uid);
                    for uid in op.previous_records.get(&member.uid).into_iter().flatten() {
                        map.entry(uid.clone()).or_insert_with(|| target.clone());
                    }
                    for origin in row
                        .and_then(|r| r["rewind_origins"].as_array())
                        .into_iter()
                        .flatten()
                    {
                        if let (Some(uid), Some(sid)) =
                            (origin["uid"].as_str(), origin["sid"].as_str())
                        {
                            map.entry(uid.to_owned()).or_insert_with(|| target.clone());
                            map.entry(format!("{}:{sid}", member.source))
                                .or_insert_with(|| target.clone());
                        }
                    }
                }
                map.insert(member.uid.clone(), target);
            }
        }
        map
    }
    fn public_and_local_link<N>(
        op: &Operation<N>,
    ) -> (Value, Option<crate::session_links::Record>) {
        let mut public = Self::public(op);
        public["incoming"] = op.incoming_digest.is_some().into();
        // Cross-node records belong to the Hub. Local copies also remain
        // discoverable when made through a direct node page.
        let local_link =
            (!op.moving && op.incoming_digest.is_none()).then(|| crate::session_links::Record {
                id: op.id.clone(),
                created_ms: op.created_ms,
                mode: "clone".into(),
                phase: op.phase.clone(),
                mappings: Self::link_map(op),
                ..Default::default()
            });
        (public, local_link)
    }
    fn store_public_link(
        &self,
        id: String,
        public: Value,
        local_link: Option<crate::session_links::Record>,
    ) {
        self.progress_public
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, public);
        if let Some(record) = local_link {
            self.link_records
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(record.id.clone(), record);
        }
    }
    fn remember_index(&self, index: &journal::Index) {
        self.store_public_link(
            index.summary.id.clone(),
            index.public.clone(),
            index.local_link.clone(),
        );
    }
    fn remember_links<N>(&self, op: &Operation<N>) {
        let (public, local_link) = Self::public_and_local_link(op);
        self.store_public_link(op.id.clone(), public, local_link);
    }
    pub fn link_records(&self) -> Vec<crate::session_links::Record> {
        self.link_records
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|r| r.phase == "complete")
            .cloned()
            .collect()
    }
    pub fn public<N>(op: &Operation<N>) -> Value {
        json!({"selection":op.selection.is_some(),"target_node":op.selection.as_ref().map(|selection| &selection.target_node),"link_map":Self::link_map(op),"created_ms":op.created_ms,"confirm_mode":true,"reserve_manifest":true,"scp_transfer":true,"operation_id":op.id,"mode":if op.moving {"move"} else {"clone"},"new_ids":op.new_ids(),"phase":op.phase,"uid":op.uid,"target_uid":op.target_uid,
            "dynamic_tools":op.dynamic_tools,
            "sessions":op.group().members.iter().map(|m|json!({"uid":m.uid,"sid":m.sid,"title":m.title,"agent":m.agent,"source":m.source,
                "cwd":m.cwd,"file_count":op.plan.files.iter().filter(|f|f.source==m.path).count()+op.file_plan.as_ref().map_or(0,|p|p.files.iter().filter(|f|f.owner==m.uid).count()),
                "bytes":op.plan.files.iter().filter(|f|f.source==m.path).map(|f|f.bytes).sum::<u64>()+op.file_plan.as_ref().map_or(0,|p|p.files.iter().filter(|f|f.owner==m.uid).map(|f|f.bytes).sum::<u64>()),
                "relations":op.group().edges.iter().filter(|e|e.from==m.uid||e.to==m.uid).map(|e|e.kind.as_str()).collect::<BTreeSet<_>>()
            })).collect::<Vec<_>>(),
            "session_count":op.group().members.iter().map(|m|(&m.source,&m.sid)).collect::<BTreeSet<_>>().len(),"file_count":op.plan.files.len()+op.file_plan.as_ref().map_or(0,|p|p.files.len()),"bytes":op.plan.files.iter().map(|f|f.bytes).sum::<u64>()+op.file_plan.as_ref().map_or(0,|p|p.files.iter().map(|f|f.bytes).sum::<u64>()),"error":op.error,
            "warnings":if op.moving { Vec::<&str>::new() } else { vec!["原会话保留；新旧会话共用工作目录和外部工具。"] }})
    }
}
