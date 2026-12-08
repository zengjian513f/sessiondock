//! Pure, versioned metadata transformations. No process or native-file access.

#[path = "launches.rs"]
pub(super) mod launches;
#[path = "transfer.rs"]
mod transfer;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;

use super::{MetadataError, Predecessor};

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GroupChange {
    pub stamp: String,
    pub deleted: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GroupCatalog {
    pub groups: BTreeSet<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub changes: BTreeMap<String, GroupChange>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct GroupCatalogUpdate {
    #[serde(flatten)]
    pub catalog: GroupCatalog,
    pub create_groups: BTreeSet<String>,
    pub delete_groups: BTreeSet<String>,
}

impl GroupCatalog {
    fn is_empty(&self) -> bool {
        self.groups.is_empty() && self.changes.is_empty()
    }
    pub fn deleted(&self, name: &str) -> bool {
        self.changes.get(name).is_some_and(|change| change.deleted)
    }
    pub fn merge(&mut self, incoming: &Self) -> Result<(), MetadataError> {
        self.groups.extend(clean_names(&incoming.groups)?);
        for (name, change) in &incoming.changes {
            let name = clean_name(name)?;
            if self.changes.get(&name).is_none_or(|old| change > old) {
                self.changes.insert(name, change.clone());
            }
        }
        for (name, change) in &self.changes {
            if change.deleted {
                self.groups.remove(name);
            } else {
                self.groups.insert(name.clone());
            }
        }
        Ok(())
    }
    pub fn apply(&mut self, update: &GroupCatalogUpdate) -> Result<(), MetadataError> {
        self.merge(&update.catalog)?;
        let create = clean_names(&update.create_groups)?;
        let delete = clean_names(&update.delete_groups)?;
        if create.is_empty() && delete.is_empty() {
            return Ok(());
        }
        // Advance beyond every observed operation, even after clock rollback.
        let observed = self
            .changes
            .values()
            .filter_map(|change| change.stamp.split('-').next()?.parse::<u64>().ok())
            .max()
            .unwrap_or(0);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let clock = now.max(observed.saturating_add(1));
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce)
            .map_err(|_| MetadataError::new(503, "group_randomness", "系统随机数不可用"))?;
        let nonce: String = nonce.iter().map(|byte| format!("{byte:02x}")).collect();
        let stamp = format!("{clock:020}-{nonce}");
        for name in &create {
            self.changes.insert(
                name.clone(),
                GroupChange {
                    stamp: stamp.clone(),
                    deleted: false,
                },
            );
            self.groups.insert(name.clone());
        }
        for name in &delete {
            self.changes.insert(
                name.clone(),
                GroupChange {
                    stamp: stamp.clone(),
                    deleted: true,
                },
            );
            self.groups.remove(name);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Document {
    pub schema_version: u32,
    pub revision: u64,
    pub sessions: im::OrdMap<String, Arc<Row>>,
    #[serde(
        default,
        alias = "label_catalog",
        skip_serializing_if = "GroupCatalog::is_empty"
    )]
    pub group_catalog: GroupCatalog,
    #[serde(default, skip_serializing_if = "im::OrdMap::is_empty")]
    pub ssh_launches: im::OrdMap<String, launches::SshLaunch>,
    #[serde(default, skip_serializing_if = "im::OrdMap::is_empty")]
    pub reported_threads: im::OrdMap<String, Option<launches::Reporter>>,
}

fn no(value: &bool) -> bool {
    !value
}
fn zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct RewindOrigin {
    uid: String,
    sid: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Row {
    #[serde(skip_serializing_if = "no")]
    starred: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rewind_sid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rewind_request: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    rewind_origins: Vec<RewindOrigin>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    previous_records: BTreeSet<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_record_sid: Option<String>,
    /// Private ownership proof for compensating a clone transaction.
    #[serde(skip_serializing_if = "Option::is_none")]
    clone_operation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    starred_at: Option<f64>,
    #[serde(skip_serializing_if = "no")]
    fork_parent_visible: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    timeline: Option<TimelinePin>,
    #[serde(skip_serializing_if = "zero")]
    timeline_revision: u64,
    /// Files published by the write service and recorded for this session.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<Attachment>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    predecessors: Vec<Predecessor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    continuation_initialized: Option<bool>,
    /// Sidebar parent initialized by a launch or chosen by the user.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) nest_parent: Option<NestParent>,
    /// Private durable decision marker, including an explicit detach.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) nest_initialized: Option<bool>,
}

/// Manual display parent; an absent node keeps the historical local meaning.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NestParent {
    pub source: String,
    pub sid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<ParentBinding>,
}

/// The saved address is current at one point in the move history.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ParentBinding {
    Local,
    Hub { through: u64 },
    Move { operation: String },
}

/// Final path of an uploaded file, recorded once per path per session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub path: String,
    pub name: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    pub at: f64,
}

/// A persisted display pin: the read model shows the Claude tree as if `tip`
/// were the current leaf. It never writes native files or signals the CLI;
/// native records appended after `stale_end` retire it in the read model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TimelinePin {
    pub tip: String,
    pub stale_end: u64,
    /// The node the operator rewound to before (its parent is `tip`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_at: Option<f64>,
    /// Set when SessionDock followed a rewind the CLI made on its own screen
    /// (docs/cli-state.md), not an operator's display-only pin.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cli: bool,
}

#[derive(Clone, Debug)]
pub struct MetadataSnapshot {
    pub(super) document: Document,
    // Historic/external JSON may contain default rows; the first write cleans them.
    empty_rows: std::sync::Arc<[String]>,
}

pub(super) fn validate_uid(uid: &str) -> Result<(), MetadataError> {
    if uid.trim().is_empty() {
        return Err(MetadataError::new(
            400,
            "invalid_metadata_uid",
            "缺少会话 uid",
        ));
    }
    Ok(())
}

fn field(value: &str) -> Result<(), MetadataError> {
    if value.is_empty() {
        return Err(MetadataError::new(
            400,
            "invalid_metadata_field",
            "元数据字段为空",
        ));
    }
    Ok(())
}

fn epoch(value: f64) -> Result<(), MetadataError> {
    if !value.is_finite() || !(-62_135_596_800.0..=253_402_300_799.0).contains(&value) {
        return Err(MetadataError::new(
            400,
            "invalid_metadata_time",
            "元数据时间戳无效",
        ));
    }
    Ok(())
}

fn increment(value: u64) -> Result<u64, MetadataError> {
    value.checked_add(1).ok_or_else(|| {
        MetadataError::new(409, "metadata_revision_exhausted", "元数据版本号已达到上限")
    })
}

fn validate_attachment(attachment: &Attachment) -> Result<(), MetadataError> {
    field(&attachment.path)?;
    field(&attachment.name)?;
    epoch(attachment.at)?;
    if let Some(agent) = &attachment.agent {
        field(agent)?
    }
    Ok(())
}

impl MetadataSnapshot {
    pub(super) fn from_document(document: Document) -> Self {
        let empty_rows = document
            .sessions
            .iter()
            .filter(|(_, row)| row.as_ref() == &Row::default())
            .map(|(uid, _)| uid.clone())
            .collect();
        Self {
            document,
            empty_rows,
        }
    }
    pub fn empty() -> Self {
        Self {
            document: Document {
                schema_version: SCHEMA_VERSION,
                revision: 0,
                sessions: Default::default(),
                group_catalog: GroupCatalog::default(),
                ssh_launches: Default::default(),
                reported_threads: Default::default(),
            },
            empty_rows: Default::default(),
        }
    }

    pub fn revision(&self) -> u64 {
        self.document.revision
    }
    pub fn schema_version(&self) -> u32 {
        self.document.schema_version
    }
    pub fn len(&self) -> usize {
        self.document.sessions.len()
    }
    pub fn is_empty(&self) -> bool {
        self.document.sessions.is_empty()
    }

    /// Missing/cleared fields are absent.
    pub fn row(&self, uid: &str) -> Value {
        self.document.sessions.get(uid).map_or_else(
            || json!({}),
            |row| serde_json::to_value(row).expect("validated metadata serializes"),
        )
    }

    fn finish_change(&self, mut next: Self) -> Result<Self, MetadataError> {
        use im::ordmap::DiffItem;
        let empty = Row::default();
        let mut remove: Vec<_> = self
            .document
            .sessions
            .diff(&next.document.sessions)
            .filter_map(|change| match change {
                DiffItem::Add(uid, row)
                | DiffItem::Update {
                    new: (uid, row), ..
                } if row.as_ref() == &empty => Some(uid.clone()),
                _ => None,
            })
            .collect();
        remove.extend(
            self.empty_rows
                .iter()
                .filter(|uid| next.document.sessions.get(*uid).map(Arc::as_ref) == Some(&empty))
                .cloned(),
        );
        for uid in remove {
            next.document.sessions.remove(&uid);
        }
        next.empty_rows = Default::default();
        // Source-only evidence cannot follow a clone, move or removed identity.
        for uid in self.document.ssh_launches.keys() {
            if !next.document.sessions.contains_key(uid) {
                next.document.ssh_launches.remove(uid);
            }
        }
        if self.document.ssh_launches != next.document.ssh_launches
            || self.document.reported_threads != next.document.reported_threads
            || self.document.group_catalog != next.document.group_catalog
            || self
                .document
                .sessions
                .diff(&next.document.sessions)
                .next()
                .is_some()
        {
            next.document.revision = increment(self.revision())?;
        }
        Ok(next)
    }
    fn change(
        &self,
        update: impl FnOnce(&mut im::OrdMap<String, Arc<Row>>) -> Result<(), MetadataError>,
    ) -> Result<Self, MetadataError> {
        let mut next = self.clone();
        update(&mut next.document.sessions)?;
        self.finish_change(next)
    }

    /// Compare-and-insert/remove exact clone rows; concurrent unrelated metadata
    /// remains in the latest document. Rollback never erases a changed row.
    pub fn with_transfer_rows(
        &self,
        incoming: &BTreeMap<String, Value>,
        remove: bool,
    ) -> Result<Self, MetadataError> {
        self.change(|rows| {
            for (uid, value) in incoming {
                validate_uid(uid)?;
                let expected: Row = serde_json::from_value(value.clone()).map_err(|_| {
                    MetadataError::new(409, "move_metadata_invalid", "复制元数据无效")
                })?;
                if expected == Row::default() {
                    continue;
                }
                if remove {
                    if let Some(current) = rows.get(uid) {
                        if current.as_ref() != &expected {
                            return Err(MetadataError::new(
                                409,
                                "move_recovery_required",
                                "克隆元数据已变化，保留现场等待恢复",
                            ));
                        }
                        rows.remove(uid);
                    }
                } else {
                    if rows.contains_key(uid) {
                        return Err(MetadataError::new(
                            409,
                            "move_conflict",
                            "克隆元数据身份已存在",
                        ));
                    }
                    rows.insert(uid.clone(), Arc::new(expected));
                }
            }
            Ok(())
        })
    }

    pub fn group_catalog(&self) -> GroupCatalog {
        // Include assignments imported by clone or older metadata writers.
        let mut catalog = self.document.group_catalog.clone();
        for row in self.document.sessions.values() {
            catalog.groups.extend(row.group.iter().cloned());
        }
        catalog.groups.retain(|name| {
            !catalog
                .changes
                .get(name)
                .is_some_and(|change| change.deleted)
        });
        catalog
    }

    pub(crate) fn rewind_records(&self, uid: &str) -> Vec<String> {
        let rows = &self.document.sessions;
        let Some(saved) = rows.get(uid) else {
            return vec![uid.into()];
        };
        let leaf = if saved.rewind_sid.is_none() {
            Some((uid, saved))
        } else {
            let mut leaves = rows.iter().filter(|(_, r)| {
                r.rewind_sid.is_none() && r.rewind_origins.iter().any(|o| o.uid == uid)
            });
            let first = leaves.next();
            if leaves.next().is_some() {
                None
            } else {
                first.map(|(k, r)| (k.as_str(), r))
            }
        };
        let Some((leaf_uid, leaf)) = leaf else {
            return vec![uid.into()];
        };
        leaf.rewind_origins
            .iter()
            .map(|o| o.uid.clone())
            .chain(std::iter::once(leaf_uid.into()))
            .collect()
    }

    pub(crate) fn rewind_aliases(&self, uid: &str) -> impl Iterator<Item = &str> {
        self.document
            .sessions
            .get(uid)
            .into_iter()
            .flat_map(|r| &r.rewind_origins)
            .map(|o| o.uid.as_str())
    }

    pub(crate) fn record_aliases<'a>(
        &'a self,
        uid: &str,
        sid: &'a str,
    ) -> impl Iterator<Item = &'a str> {
        self.rewind_aliases(uid).chain(
            self.document
                .sessions
                .get(uid)
                .into_iter()
                .filter(move |r| r.previous_record_sid.as_deref() == Some(sid))
                .flat_map(|row| row.previous_records.iter().map(String::as_str)),
        )
    }

    pub(super) fn with_rewind(
        &self,
        uid: &str,
        sid: &str,
        target_uid: &str,
        target_sid: &str,
        request: &str,
    ) -> Result<Self, MetadataError> {
        self.change(|rows| {
            let source = rows.get(uid).cloned().unwrap_or_default();
            if source.rewind_sid.as_deref() == Some(target_sid)
                || rows
                    .get(target_uid)
                    .is_some_and(|target| target.rewind_request.as_deref() == Some(request))
            {
                return Ok(());
            }
            if sid == target_sid
                || uid == target_uid
                || source
                    .rewind_origins
                    .iter()
                    .any(|origin| origin.uid == target_uid)
            {
                return Err(MetadataError::new(
                    409,
                    "rewind_conflict",
                    "回退目标与已记录的会话链冲突",
                ));
            }
            // An explicit rewind can start again from a historical turn on this source.
            // Only the newest confirmed branch represents that source for navigation.
            if source.rewind_sid.is_some() {
                let old: Vec<_> = rows
                    .iter()
                    .filter_map(|(k, r)| {
                        r.rewind_origins
                            .iter()
                            .position(|origin| origin.uid == uid)
                            .map(|i| (k.clone(), i))
                    })
                    .collect();
                for (k, i) in old {
                    Arc::make_mut(rows.get_mut(&k).unwrap())
                        .rewind_origins
                        .drain(..=i);
                }
            }
            let target = Arc::make_mut(rows.entry(target_uid.to_owned()).or_default());
            target.rewind_request = Some(request.to_owned());
            target.rewind_origins = source.rewind_origins.clone();
            target.rewind_origins.push(RewindOrigin {
                uid: uid.to_owned(),
                sid: sid.to_owned(),
            });
            if target.nest_initialized != Some(true) && target.nest_parent.is_none() {
                target.nest_parent = source.nest_parent.clone();
                target.nest_initialized = source.nest_initialized;
            }
            if !target.starred {
                target.starred = source.starred;
                target.starred_at = source.starred_at;
            }
            if target.group.is_none() {
                target.group = source.group.clone();
            }
            Arc::make_mut(rows.entry(uid.to_owned()).or_default()).rewind_sid =
                Some(target_sid.to_owned());
            Ok(())
        })
    }

    pub fn with_group_catalog_update(
        &self,
        update: &GroupCatalogUpdate,
    ) -> Result<Self, MetadataError> {
        let mut next = self.clone();
        let mut catalog = self.group_catalog();
        catalog.apply(update)?;
        for (uid, row) in &self.document.sessions {
            if row
                .group
                .as_deref()
                .is_some_and(|name| catalog.deleted(name))
            {
                Arc::make_mut(next.document.sessions.get_mut(uid).unwrap()).group = None;
            }
        }
        next.document.group_catalog = catalog;
        self.finish_change(next)
    }

    pub fn with_group(
        &self,
        uid: &str,
        group: Option<Option<String>>,
    ) -> Result<Self, MetadataError> {
        validate_uid(uid)?;
        let group = group
            .map(|name| name.map(|name| clean_name(&name)).transpose())
            .transpose()?;
        let mut next = self.clone();
        if let Some(Some(name)) = &group {
            if next.document.group_catalog.deleted(name) {
                return Err(MetadataError::new(
                    409,
                    "group_deleted",
                    "分组已删除，请重新选择",
                ));
            }
            next.document.group_catalog.groups.insert(name.clone());
        }
        let row = Arc::make_mut(next.document.sessions.entry(uid.to_owned()).or_default());
        if let Some(group) = group {
            row.group = group;
        }
        self.finish_change(next)
    }

    pub fn with_starred(&self, uid: &str, starred: bool, at: f64) -> Result<Self, MetadataError> {
        validate_uid(uid)?;
        epoch(at)?;
        self.change(|rows| {
            let row = Arc::make_mut(rows.entry(uid.to_owned()).or_default());
            row.starred = starred;
            row.starred_at = if starred {
                Some(row.starred_at.unwrap_or(at))
            } else {
                None
            };
            Ok(())
        })
    }

    /// Idempotent per path: recording the same published path twice keeps one
    /// entry and the revision unchanged.
    pub fn with_attachment(
        &self,
        uid: &str,
        attachment: Attachment,
    ) -> Result<Self, MetadataError> {
        validate_uid(uid)?;
        validate_attachment(&attachment)?;
        self.change(|rows| {
            let row = Arc::make_mut(rows.entry(uid.to_owned()).or_default());
            if row
                .attachments
                .iter()
                .any(|existing| existing.path == attachment.path)
            {
                return Ok(());
            }
            row.attachments.push(attachment);
            Ok(())
        })
    }

    pub fn attachments(&self, uid: &str) -> &[Attachment] {
        self.document
            .sessions
            .get(uid)
            .map_or(&[], |row| row.attachments.as_slice())
    }

    pub fn with_initial_continuation(
        &self,
        uid: &str,
        edge: Predecessor,
    ) -> Result<Self, MetadataError> {
        validate_uid(uid)?;
        validate_uid(&edge.session_uid)?;
        self.change(|rows| {
            let row = Arc::make_mut(rows.entry(uid.to_owned()).or_default());
            if row.continuation_initialized == Some(true) {
                return Ok(());
            }
            if !row
                .predecessors
                .iter()
                .any(|old| old.session_uid == edge.session_uid && old.node_id == edge.node_id)
            {
                row.predecessors.push(edge);
            }
            row.continuation_initialized = Some(true);
            Ok(())
        })
    }

    pub fn with_predecessor(
        &self,
        uid: &str,
        edge: Predecessor,
        remove: bool,
    ) -> Result<Self, MetadataError> {
        validate_uid(uid)?;
        validate_uid(&edge.session_uid)?;
        self.change(|rows| {
            let row = Arc::make_mut(rows.entry(uid.to_owned()).or_default());
            row.predecessors
                .retain(|old| old.session_uid != edge.session_uid || old.node_id != edge.node_id);
            if !remove {
                row.predecessors.push(edge);
            }
            row.predecessors
                .sort_by(|a, b| (&a.node_id, &a.session_uid).cmp(&(&b.node_id, &b.session_uid)));
            Ok(())
        })
    }

    pub fn nest_parent(&self, uid: &str) -> Option<&NestParent> {
        self.document.sessions.get(uid)?.nest_parent.as_ref()
    }

    pub fn nest_initialized(&self, uid: &str) -> Option<bool> {
        self.document.sessions.get(uid)?.nest_initialized
    }

    pub fn has_uninitialized_local_nest_parents(&self) -> bool {
        self.document.sessions.values().any(|row| {
            row.nest_initialized == Some(false)
                && row
                    .nest_parent
                    .as_ref()
                    .is_some_and(|parent| parent.node_id.is_none())
        })
    }

    pub fn needs_initial_nest_parents(
        &self,
        found: &[(String, NestParent)],
    ) -> Result<bool, MetadataError> {
        let mut needed = false;
        for (uid, parent) in found {
            validate_uid(uid)?;
            field(&parent.source)?;
            field(&parent.sid)?;
            if self
                .document
                .sessions
                .get(uid)
                .is_none_or(|row| row.nest_initialized != Some(true) && row.nest_parent.is_none())
            {
                needed = true;
            }
        }
        Ok(needed)
    }

    /// Only legacy automatic links awaiting initialization can be repaired.
    /// A user choice is never invalidated by native creation timestamps.
    pub fn without_invalid_initial_nest_parents(
        &self,
        invalid: &[(String, NestParent)],
    ) -> Result<Self, MetadataError> {
        self.change(|rows| {
            for (uid, parent) in invalid {
                if let Some(row) = rows.get_mut(uid)
                    && row.nest_initialized == Some(false)
                    && row.nest_parent.as_ref() == Some(parent)
                {
                    let row = Arc::make_mut(row);
                    row.nest_parent = None;
                    row.nest_initialized = Some(true);
                }
            }
            Ok(())
        })
    }

    /// A successful SDK create without an initiator is independent. A later
    /// retry is not another launch and must not infer a different caller.
    pub fn with_initial_nest_decision(&self, uid: &str) -> Result<Self, MetadataError> {
        validate_uid(uid)?;
        self.change(|rows| {
            Arc::make_mut(rows.entry(uid.to_owned()).or_default()).nest_initialized = Some(true);
            Ok(())
        })
    }

    pub fn with_initial_nest_parents(
        &self,
        found: &[(String, NestParent)],
        identities: &BTreeMap<(String, String), String>,
    ) -> Result<Self, MetadataError> {
        self.change(|rows| {
            for (uid, parent) in found {
                validate_uid(uid)?;
                field(&parent.source)?;
                field(&parent.sid)?;
                // Follow current parents under the writer lock: a manual
                // attachment can otherwise turn a valid launch into a cycle.
                let mut next = Some(parent);
                let mut visited = BTreeSet::from([uid.as_str()]);
                let mut cycle = false;
                while let Some(link) = next {
                    if link.node_id.is_some() {
                        break;
                    }
                    let Some(target) = identities.get(&(link.source.clone(), link.sid.clone()))
                    else {
                        break;
                    };
                    if !visited.insert(target.as_str()) {
                        cycle = true;
                        break;
                    }
                    next = rows.get(target).and_then(|row| row.nest_parent.as_ref());
                }
                if cycle {
                    continue;
                }
                let row = Arc::make_mut(rows.entry(uid.clone()).or_default());
                if row.nest_initialized != Some(true) && row.nest_parent.is_none() {
                    row.nest_parent = Some(parent.clone());
                    row.nest_initialized = Some(true);
                }
            }
            Ok(())
        })
    }

    pub fn with_nest_display(
        &self,
        uid: &str,
        parent: Option<NestParent>,
    ) -> Result<Self, MetadataError> {
        validate_uid(uid)?;
        let parent = if let Some(parent) = parent {
            let parent = NestParent {
                node_id: parent.node_id,
                binding: parent.binding,
                source: parent.source.trim().to_owned(),
                sid: parent.sid.trim().to_owned(),
            };
            field(&parent.source)?;
            field(&parent.sid)?;
            Some(parent)
        } else {
            None
        };
        let mut next = self.clone();
        let row = Arc::make_mut(next.document.sessions.entry(uid.to_owned()).or_default());
        row.nest_parent = parent;
        row.nest_initialized = Some(true);
        next.document.ssh_launches.remove(uid);
        self.finish_change(next)
    }

    pub fn with_fork_visibility(
        &self,
        uids: &[String],
        visible: bool,
    ) -> Result<Self, MetadataError> {
        for uid in uids {
            validate_uid(uid)?
        }
        self.change(|rows| {
            for uid in uids {
                Arc::make_mut(rows.entry(uid.clone()).or_default()).fork_parent_visible = visible
            }
            Ok(())
        })
    }

    /// Replace the display pin. Re-pinning the identical tip/target/boundary
    /// is a no-op that keeps the original `pinned_at` and revision. This is a
    /// read-model preference only: no native write, no CLI signal.
    pub fn with_timeline_pin(&self, uid: &str, pin: TimelinePin) -> Result<Self, MetadataError> {
        validate_uid(uid)?;
        field(&pin.tip)?;
        if let Some(target) = &pin.target {
            field(target)?
        }
        if let Some(at) = pin.pinned_at {
            epoch(at)?
        }
        self.change(|rows| {
            let row = Arc::make_mut(rows.entry(uid.to_owned()).or_default());
            if row.timeline.as_ref().is_some_and(|current| {
                current.tip == pin.tip
                    && current.stale_end == pin.stale_end
                    && current.target == pin.target
                    && current.cli == pin.cli
            }) {
                return Ok(());
            }
            row.timeline = Some(pin);
            row.timeline_revision = increment(row.timeline_revision)?;
            Ok(())
        })
    }

    /// Only pins that follow a rewind the CLI made itself apply. Display-only
    /// pins from the removed "回到此处" action stay stored but are ignored.
    pub fn timeline(&self, uid: &str) -> Option<&TimelinePin> {
        self.document
            .sessions
            .get(uid)?
            .timeline
            .as_ref()
            .filter(|pin| pin.cli)
    }
    pub fn timeline_revision(&self, uid: &str) -> u64 {
        self.document
            .sessions
            .get(uid)
            .map_or(0, |row| row.timeline_revision)
    }

    pub fn enrich(&self, rows: &mut [Value]) {
        self.enrich_catalog(rows, |_| None);
    }

    pub fn enrich_catalog<'a>(
        &self,
        rows: &mut [Value],
        native_created: impl Fn(&str) -> Option<&'a str>,
    ) {
        let parents = fork_parent_uids(rows);
        // A validated Codex continuation names the current physical rollout.
        // Use the newest saved decision, including a deliberate empty parent.
        let mut previous_decisions = HashMap::new();
        for row in rows.iter() {
            let uid = row["uid"].as_str().unwrap_or_default();
            let current = nest_uid(row);
            if current != uid
                && let Some(saved) = self.nest_decision(uid)
                && let Some(created) = native_created(uid)
            {
                let decision = previous_decisions
                    .entry(current.to_owned())
                    .or_insert((created, saved));
                if created > decision.0 {
                    *decision = (created, saved);
                }
            }
        }
        for row in rows.iter_mut() {
            let current = nest_uid(row);
            let parent = self
                .nest_decision(current)
                .or_else(|| previous_decisions.get(current).map(|(_, saved)| *saved))
                .and_then(|saved| saved.nest_parent.as_ref());
            self.decorate(row, &parents, parent);
        }
        // A saved attachment may predate the native continued-in marker.
        // Resolving its parent to this very continuation would nest the view
        // under itself and hide it from the compact catalog. Project that edge
        // away without changing the user's saved metadata.
        let self_parents = continued_self_parents(rows);
        if !self_parents.is_empty() {
            for row in rows.iter_mut() {
                if self_parents.contains(row["uid"].as_str().unwrap_or_default()) {
                    row.as_object_mut()
                        .expect("session row")
                        .remove("nest_parent");
                }
            }
        }
        project_rewind_parents(rows);
        super::relations::decorate(rows);
    }

    /// Compute all cross-row enrichment inputs over borrowed `Arc<Value>` rows
    /// without cloning any `Value`:
    /// `(is_fork_parent, in_self_parents, raw_nest_parent, rewind_sid_override, successors)`.
    #[allow(clippy::type_complexity)]
    pub(crate) fn plan_enrich_arcs<'a>(
        &self,
        rows: &'a [Arc<Value>],
        native_created: impl Fn(&str) -> Option<&'a str>,
    ) -> Vec<(
        bool,
        bool,
        Option<NestParent>,
        Option<String>,
        Vec<Predecessor>,
    )> {
        let edges: HashSet<(&str, &str, &str)> = rows
            .iter()
            .filter(|row| row["supported"] != false && row["agent_id"].is_null())
            .filter_map(|row| {
                row["forked_from_id"]
                    .as_str()
                    .filter(|sid| !sid.is_empty())
                    .map(|sid| {
                        (
                            row["source"].as_str().unwrap_or(""),
                            row["node_id"].as_str().unwrap_or(""),
                            sid,
                        )
                    })
            })
            .collect();
        let fork_parents: HashSet<&str> = if edges.is_empty() {
            HashSet::new()
        } else {
            rows.iter()
                .filter(|row| {
                    edges.contains(&(
                        row["source"].as_str().unwrap_or(""),
                        row["node_id"].as_str().unwrap_or(""),
                        row["sid"].as_str().unwrap_or(""),
                    ))
                })
                .filter_map(|row| row["uid"].as_str().filter(|uid| !uid.is_empty()))
                .collect()
        };

        let mut previous_decisions: HashMap<&str, (&str, &Row)> = HashMap::new();
        for row in rows {
            let uid = row["uid"].as_str().unwrap_or_default();
            let current = nest_uid(row);
            if current != uid
                && let Some(saved) = self.nest_decision(uid)
                && let Some(created) = native_created(uid)
            {
                let decision = previous_decisions
                    .entry(current)
                    .or_insert((created, saved));
                if created > decision.0 {
                    *decision = (created, saved);
                }
            }
        }

        let raw_parents: Vec<Option<&NestParent>> = rows
            .iter()
            .map(|row| {
                if !row.is_object() {
                    return None;
                }
                let current = nest_uid(row);
                self.nest_decision(current)
                    .or_else(|| previous_decisions.get(current).map(|(_, saved)| *saved))
                    .and_then(|saved| saved.nest_parent.as_ref())
            })
            .collect();

        let has_nested = raw_parents.iter().any(Option::is_some);
        let has_continued = rows
            .iter()
            .any(|row| row["continued_in"].as_str().is_some());
        let self_parents: HashSet<&str> = if has_nested && has_continued {
            fn identity(row: &Value) -> (&str, &str, &str) {
                (
                    row["node_id"].as_str().unwrap_or_default(),
                    row["source"].as_str().unwrap_or_default(),
                    row["sid"].as_str().unwrap_or_default(),
                )
            }
            let by_identity: HashMap<_, &Value> = rows
                .iter()
                .map(|row| (identity(row), row.as_ref()))
                .collect();
            let by_uid: HashMap<&str, &Value> = rows
                .iter()
                .filter_map(|row| row["uid"].as_str().map(|uid| (uid, row.as_ref())))
                .collect();
            rows.iter()
                .zip(&raw_parents)
                .filter_map(|(row, parent)| {
                    let parent = (*parent)?;
                    let uid = row["uid"].as_str()?;
                    let (node, source, _) = identity(row);
                    let parent_node = parent
                        .node_id
                        .as_deref()
                        .filter(|n| !n.is_empty())
                        .unwrap_or(node);
                    let mut current = *by_identity.get(&(
                        parent_node,
                        parent.source.as_str(),
                        parent.sid.as_str(),
                    ))?;
                    let mut seen = HashSet::new();
                    while current["source"] == source
                        && current["node_id"].as_str().unwrap_or_default() == node
                    {
                        let next = current["continued_in"].as_str()?;
                        if next == uid {
                            return Some(uid);
                        }
                        if !seen.insert(next) {
                            break;
                        }
                        current = *by_uid.get(next)?;
                    }
                    None
                })
                .collect()
        } else {
            HashSet::new()
        };

        type RewindTargets<'r> = HashMap<&'r str, Option<&'r str>>;
        type SourceRewinds<'r> = HashMap<&'r str, RewindTargets<'r>>;
        let mut rewind_current: HashMap<&str, SourceRewinds<'_>> = HashMap::new();
        for row in rows
            .iter()
            .filter(|r| r.is_object() && r["agent_id"].is_null())
        {
            let uid = row["uid"].as_str().unwrap_or("");
            let Some(saved) = self.document.sessions.get(uid) else {
                continue;
            };
            if saved.rewind_sid.is_some() || saved.rewind_origins.is_empty() {
                continue;
            }
            let node = row["node_id"].as_str().unwrap_or("");
            let source = row["source"].as_str().unwrap_or("");
            let row_sid = row["sid"].as_str();
            for origin in &saved.rewind_origins {
                rewind_current
                    .entry(node)
                    .or_default()
                    .entry(source)
                    .or_default()
                    .entry(origin.sid.as_str())
                    .and_modify(|v| *v = None)
                    .or_insert(row_sid);
            }
        }

        let top_level_after = |row: &Value, has_nest_parent: bool| -> bool {
            row["pending"] != true
                && row["source"] != "shell"
                && !row["agent_id"].as_str().is_some_and(|s| !s.is_empty())
                && !has_nest_parent
        };

        let has_edges = rows.iter().enumerate().any(|(idx, row)| {
            let uid = row["uid"].as_str().unwrap_or("");
            let has_parent = raw_parents[idx].is_some() && !self_parents.contains(uid);
            row.is_object()
                && top_level_after(row, has_parent)
                && self
                    .document
                    .sessions
                    .get(uid)
                    .is_some_and(|saved| !saved.predecessors.is_empty())
        });
        let mut reverse: HashMap<String, Vec<Predecessor>> = HashMap::new();
        if has_edges {
            let known: HashMap<&str, (&Value, bool)> = rows
                .iter()
                .enumerate()
                .map(|(idx, row)| {
                    let uid = row["uid"].as_str().unwrap_or("");
                    let has_parent = raw_parents[idx].is_some() && !self_parents.contains(uid);
                    (uid, (row.as_ref(), top_level_after(row, has_parent)))
                })
                .collect();
            for (idx, owner) in rows.iter().enumerate() {
                let owner_uid = owner["uid"].as_str().unwrap_or("");
                let has_parent = raw_parents[idx].is_some() && !self_parents.contains(owner_uid);
                if !owner.is_object() || !top_level_after(owner, has_parent) {
                    continue;
                }
                let Some(saved) = self.document.sessions.get(owner_uid) else {
                    continue;
                };
                for edge in &saved.predecessors {
                    let uid = super::relations::resolve(owner, edge);
                    if let Some(&(source, true)) = known.get(uid.as_str()) {
                        let mut back = super::relations::descriptor(owner, source);
                        back.kind.clone_from(&edge.kind);
                        back.status.clone_from(&edge.status);
                        back.artifact.clone_from(&edge.artifact);
                        back.evidence.clone_from(&edge.evidence);
                        reverse.entry(uid).or_default().push(back);
                    }
                }
            }
        }

        let mut out = Vec::with_capacity(rows.len());
        for (idx, row) in rows.iter().enumerate() {
            let uid = row["uid"].as_str().unwrap_or("");
            let is_fork_parent = !fork_parents.is_empty() && fork_parents.contains(uid);
            let in_self_parents = !self_parents.is_empty() && self_parents.contains(uid);
            let raw_parent = raw_parents[idx];
            let rewind_override = raw_parent
                .filter(|_| !in_self_parents && !rewind_current.is_empty())
                .and_then(|parent| {
                    let node = parent
                        .node_id
                        .as_deref()
                        .or_else(|| row["node_id"].as_str())
                        .unwrap_or("");
                    rewind_current
                        .get(node)
                        .and_then(|by_src| by_src.get(parent.source.as_str()))
                        .and_then(|by_sid| by_sid.get(parent.sid.as_str()))
                        .and_then(|opt| *opt)
                        .map(str::to_owned)
                });
            let successors = if reverse.is_empty() {
                Vec::new()
            } else {
                reverse.remove(uid).unwrap_or_default()
            };
            out.push((
                is_fork_parent,
                in_self_parents,
                raw_parent.cloned(),
                rewind_override,
                successors,
            ));
        }
        out
    }

    #[allow(clippy::type_complexity)]
    pub(crate) fn apply_row_enrich(
        &self,
        row: &mut Value,
        plan: &(
            bool,
            bool,
            Option<NestParent>,
            Option<String>,
            Vec<Predecessor>,
        ),
    ) {
        let (is_fork_parent, in_self_parents, raw_parent, rewind_override, successors) = plan;
        self.decorate_flag(row, *is_fork_parent, raw_parent.as_ref());
        if *in_self_parents && let Some(object) = row.as_object_mut() {
            object.remove("nest_parent");
        }
        if let Some(next_sid) = rewind_override
            && row["nest_parent"].is_object()
        {
            row["nest_parent"]["sid"] = json!(next_sid);
        }
        row["successors"] = if successors.is_empty() {
            Value::Array(Vec::new())
        } else {
            json!(successors)
        };
        if !row["predecessors"].is_array() {
            row["predecessors"] = Value::Array(Vec::new());
        }
        row["relations_top_level"] = Value::Bool(super::relations::top_level(row));
    }

    fn nest_decision(&self, uid: &str) -> Option<&Row> {
        self.document
            .sessions
            .get(uid)
            .map(Arc::as_ref)
            .filter(|row| row.nest_initialized == Some(true) || row.nest_parent.is_some())
    }

    fn decorate(
        &self,
        row: &mut Value,
        parents: &BTreeSet<String>,
        nest_parent: Option<&NestParent>,
    ) {
        let is_fork_parent = {
            let uid = row["uid"].as_str().unwrap_or("");
            !parents.is_empty() && parents.contains(uid)
        };
        self.decorate_flag(row, is_fork_parent, nest_parent);
    }

    fn decorate_flag(
        &self,
        row: &mut Value,
        is_fork_parent: bool,
        nest_parent: Option<&NestParent>,
    ) {
        let saved = {
            let uid = row["uid"].as_str().unwrap_or("");
            self.document.sessions.get(uid)
        };
        let Some(object) = row.as_object_mut() else {
            return;
        };
        for key in [
            "starred",
            "starred_at",
            "labels",
            "group",
            "fork_parent",
            "fork_parent_visible",
            "spawned_by",
            "nest_parent",
            "nest_independent",
            "rewind_sid",
            "rewind_ancestors",
        ] {
            object.remove(key);
        }
        if let Some(saved) = saved {
            if let Some(sid) = &saved.rewind_sid {
                object.insert("rewind_sid".into(), json!(sid));
            }
            if !saved.rewind_origins.is_empty() {
                object.insert(
                    "rewind_ancestors".into(),
                    json!(
                        saved
                            .rewind_origins
                            .iter()
                            .map(|o| &o.sid)
                            .collect::<Vec<_>>()
                    ),
                );
            }
        }
        if let Some(saved) = saved.filter(|row| row.starred) {
            object.insert("starred".into(), json!(true));
            object.insert("starred_at".into(), json!(saved.starred_at));
        }
        if let Some(saved) = saved
            && let Some(group) = &saved.group
        {
            object.insert("group".into(), json!(group));
        }
        if let Some(parent) = nest_parent {
            object.insert("nest_parent".into(), json!(parent));
        }
        let predecessors = match saved {
            Some(row) if !row.predecessors.is_empty() => json!(&row.predecessors),
            _ => Value::Array(Vec::new()),
        };
        object.insert("predecessors".into(), predecessors);
        if is_fork_parent {
            object.insert("fork_parent".into(), json!(true));
            object.insert(
                "fork_parent_visible".into(),
                json!(saved.is_some_and(|row| row.fork_parent_visible)),
            );
        }
    }
}

/// The latest verified rollout owns attachment decisions for a Codex thread.
pub(crate) fn nest_uid(row: &Value) -> &str {
    if row["source"] == "codex"
        && let Some(current) = row["continued_in"].as_str()
    {
        return current;
    }
    row["uid"].as_str().unwrap_or_default()
}

/// A saved parent identifies a logical conversation. Project only confirmed,
/// unique rewind descendants. The durable choice still belongs to its owner.
pub(crate) fn project_rewind_parents(rows: &mut [Value]) {
    type SourceRewinds = HashMap<String, HashMap<String, Option<String>>>;
    let mut current: HashMap<String, SourceRewinds> = HashMap::new();
    for row in rows
        .iter()
        .filter(|r| r["rewind_sid"].is_null() && r["agent_id"].is_null())
    {
        for origin in row["rewind_ancestors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let node = row["node_id"].as_str().unwrap_or("");
            let source = row["source"].as_str().unwrap_or("");
            current
                .entry(node.to_owned())
                .or_default()
                .entry(source.to_owned())
                .or_default()
                .entry(origin.to_owned())
                .and_modify(|v| *v = None)
                .or_insert_with(|| row["sid"].as_str().map(str::to_owned));
        }
    }
    if current.is_empty() {
        return;
    }
    for row in rows {
        let parent = &row["nest_parent"];
        if let (Some(source), Some(sid)) = (parent["source"].as_str(), parent["sid"].as_str()) {
            let node = parent["node_id"]
                .as_str()
                .or_else(|| row["node_id"].as_str())
                .unwrap_or("");
            if let Some(Some(next)) = current
                .get(node)
                .and_then(|by_src| by_src.get(source))
                .and_then(|by_sid| by_sid.get(sid))
            {
                row["nest_parent"]["sid"] = json!(next);
            }
        }
    }
}

pub(crate) fn nest_row<'a>(rows: &'a [Value], original: &'a Value) -> Option<&'a Value> {
    if original["rewind_sid"].is_null() {
        return Some(original);
    }
    let mut candidates = rows.iter().filter(|r| {
        r["node_id"] == original["node_id"]
            && r["source"] == original["source"]
            && r["rewind_sid"].is_null()
            && r["rewind_ancestors"]
                .as_array()
                .is_some_and(|ids| ids.contains(&original["sid"]))
    });
    let row = candidates.next()?;
    candidates.next().is_none().then_some(row)
}

fn continued_self_parents(rows: &[Value]) -> BTreeSet<String> {
    let mut has_nested = false;
    let mut has_continued = false;
    for row in rows {
        if !has_nested && row["nest_parent"]["sid"].as_str().is_some() {
            has_nested = true;
        }
        if !has_continued && row["continued_in"].as_str().is_some() {
            has_continued = true;
        }
        if has_nested && has_continued {
            break;
        }
    }
    if !has_nested || !has_continued {
        return BTreeSet::new();
    }
    fn identity(row: &Value) -> (&str, &str, &str) {
        (
            row["node_id"].as_str().unwrap_or_default(),
            row["source"].as_str().unwrap_or_default(),
            row["sid"].as_str().unwrap_or_default(),
        )
    }
    let by_identity: HashMap<_, _> = rows.iter().map(|row| (identity(row), row)).collect();
    let by_uid: HashMap<_, _> = rows
        .iter()
        .filter_map(|row| row["uid"].as_str().map(|uid| (uid, row)))
        .collect();
    rows.iter()
        .filter_map(|row| {
            let uid = row["uid"].as_str()?;
            let (node, source, _) = identity(row);
            let parent = &row["nest_parent"];
            let parent_node = parent["node_id"]
                .as_str()
                .filter(|n| !n.is_empty())
                .unwrap_or(node);
            let mut current = *by_identity.get(&(
                parent_node,
                parent["source"].as_str()?,
                parent["sid"].as_str()?,
            ))?;
            let mut seen = HashSet::new();
            while current["source"] == source
                && current["node_id"].as_str().unwrap_or_default() == node
            {
                let next = current["continued_in"].as_str()?;
                if next == uid {
                    return Some(uid.to_owned());
                }
                if !seen.insert(next) {
                    break;
                }
                current = *by_uid.get(next)?;
            }
            None
        })
        .collect()
}

/// Source and optional node identity both constrain SID relationships. Invalid
/// unsupported rows cannot assert a reliable fork edge that hides another row.
pub fn fork_parent_uids(rows: &[Value]) -> BTreeSet<String> {
    let edges: HashSet<_> = rows
        .iter()
        .filter(|row| row["supported"] != false && row["agent_id"].is_null())
        .filter_map(|row| {
            row["forked_from_id"]
                .as_str()
                .filter(|sid| !sid.is_empty())
                .map(|sid| {
                    (
                        row["source"].as_str().unwrap_or(""),
                        row["node_id"].as_str().unwrap_or(""),
                        sid,
                    )
                })
        })
        .collect();
    if edges.is_empty() {
        return BTreeSet::new();
    }
    rows.iter()
        .filter(|row| {
            edges.contains(&(
                row["source"].as_str().unwrap_or(""),
                row["node_id"].as_str().unwrap_or(""),
                row["sid"].as_str().unwrap_or(""),
            ))
        })
        .filter_map(|row| {
            row["uid"]
                .as_str()
                .filter(|uid| !uid.is_empty())
                .map(str::to_owned)
        })
        .collect()
}

fn clean_name(name: &str) -> Result<String, MetadataError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(MetadataError::new(
            400,
            "group_name_empty",
            "分组名称不能为空",
        ));
    }
    Ok(name.to_owned())
}
fn clean_names(names: &BTreeSet<String>) -> Result<BTreeSet<String>, MetadataError> {
    names.iter().map(|name| clean_name(name)).collect()
}
