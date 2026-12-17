//! Persistent move handoff. A received group stays fenced until the source
//! records its irreversible ownership switch. Cleanup never releases that fence.
use super::{
    TransferError,
    environment::StorageProbe,
    files::has_type,
    service::{Operation, TransferService, hash_contents},
};
use crate::sessions::SessionSnapshot;
use crate::trash::manifest::{EntryState, FileRecord, FileRole, Manifest, RunStateNote, Stamp};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

fn trash_error(error: crate::trash::TrashError) -> TransferError {
    TransferError::new(error.code, error.message)
}
fn changed() -> TransferError {
    TransferError::new(
        "move_plan_stale",
        "源端内容或剩余引用已变化，保留文件等待清理",
    )
}

struct SourceFile<'a> {
    sha256: &'a str,
    symlink: bool,
    legacy_link_digest: bool,
}

impl SourceFile<'_> {
    fn metadata(&self, path: &Path) -> Result<Option<fs::Metadata>, TransferError> {
        match fs::symlink_metadata(path) {
            Ok(metadata) if has_type(&metadata, self.symlink) => Ok(Some(metadata)),
            Ok(_) => Err(changed()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn exists_unchanged(&self, path: &Path) -> Result<bool, TransferError> {
        if self.metadata(path)?.is_none() {
            return Ok(false);
        }
        if hash_contents(path, self.symlink, self.legacy_link_digest)? != self.sha256 {
            return Err(changed());
        }
        Ok(true)
    }
}

fn private_dir(path: &Path) -> Result<(), TransferError> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

impl TransferService {
    /// Changing clone/move with the same identity choice does not change the
    /// displayed group or its snapshot. Execution still rechecks that snapshot.
    pub fn reuse_preview(
        &self,
        uid: &str,
        id: &str,
        new_ids: bool,
        moving: bool,
    ) -> Result<Option<Operation>, TransferError> {
        let Ok(mut op) = self.load(id) else {
            return Ok(None);
        };
        if op.uid != uid
            || op.phase != "planned"
            || op.staged.is_some()
            || op.incoming_digest.is_some()
            || op.new_ids() != new_ids
        {
            return Ok(None);
        }
        if moving && !op.moving {
            for (provider, root) in self.bundle_roots(&op)? {
                op.storage_probes
                    .insert(provider, StorageProbe::create(&root)?);
            }
        } else if !moving && op.moving {
            for (provider, root) in self.bundle_roots(&op)? {
                if let Some(probe) = op.storage_probes.get(&provider) {
                    probe.remove(&root)?;
                }
            }
            op.storage_probes.clear();
        }
        op.moving = moving;
        self.save(&op)?;
        self.touch(&op.id);
        Ok(Some(op))
    }
    /// Confirm only the operation mode; identity changes still require a preview.
    /// The caller holds the operation gate through confirmation and execution.
    pub fn confirm_mode(
        &self,
        uid: &str,
        id: &str,
        new_ids: bool,
        mode: &str,
    ) -> Result<Operation, TransferError> {
        let moving = match mode {
            "clone" => false,
            "move" => true,
            _ => return Err(TransferError::new("move_format", "未知的操作类型")),
        };
        let op = self.load(id)?;
        if op.selection.is_some() && (!moving || new_ids) {
            return Err(TransferError::new(
                "move_format",
                "迁移仅支持移动并保留原生 ID",
            ));
        }
        if op.uid != uid || op.new_ids() != new_ids || op.incoming_digest.is_some() {
            return Err(TransferError::new(
                "move_plan_stale",
                "确认选项与会话清单不一致",
            ));
        }
        if op.moving == moving {
            return Ok(op);
        }
        self.reuse_preview(uid, id, new_ids, moving)?
            .ok_or_else(|| TransferError::new("move_plan_stale", "操作已开始，不能更改操作类型"))
    }
    /// Persist the decision before compensating the receiver. A concurrent or
    /// delayed switch can never succeed after this point, even after restart.
    pub fn abort_source(
        &self,
        id: &str,
        finished: bool,
        reason: Option<&str>,
    ) -> Result<Operation, TransferError> {
        let _work = self.progress.enter(id);
        let mut op = self.load(id)?;
        if op.incoming_digest.is_some()
            || !matches!(
                op.phase.as_str(),
                "planned" | "exporting" | "aborting" | "aborted"
            )
        {
            return Err(TransferError::new(
                "move_recovery_required",
                "执行归属已交接，不能撤回；请继续完成移动",
            ));
        }
        if op.phase == "aborted" {
            self.cleanup_staging(&op)?;
            return Ok(op);
        }
        if finished && op.phase != "aborting" {
            return Err(TransferError::new(
                "move_recovery_required",
                "源端尚未记录撤回决定",
            ));
        }
        op.phase = if finished { "aborted" } else { "aborting" }.into();
        if let Some(reason) = reason {
            op.error = Some(reason.to_owned());
        }
        op.export_lease_until = 0;
        self.save(&op)?;
        if finished {
            self.cleanup_staging(&op)?;
            for (provider, root) in self.bundle_roots(&op)? {
                if let Some(probe) = op.storage_probes.get(&provider) {
                    let _ = probe.remove(&root);
                }
            }
            self.compact_after_finish(&mut op);
        }
        Ok(op)
    }
    pub fn abort_target(&self, id: &str) -> Result<Operation, TransferError> {
        let _work = self.progress.enter(id);
        let op = self.load(id)?;
        if !op.moving && op.phase == "complete" {
            return Ok(op);
        }
        if op.incoming_digest.is_none()
            || !matches!(
                op.phase.as_str(),
                "planned" | "failed" | "ready" | "rollback_required" | "aborting" | "aborted"
            )
        {
            return Err(TransferError::new(
                "move_recovery_required",
                "目标已开放继续，不能撤回",
            ));
        }
        if op.phase == "aborted" {
            self.cleanup_staging(&op)?;
            return Ok(op);
        }
        let needs_rollback = matches!(
            op.phase.as_str(),
            "ready" | "rollback_required" | "aborting"
        );
        self.finish_abort(op, needs_rollback)
    }
    pub fn abort_local(&self, id: &str) -> Result<Operation, TransferError> {
        let _work = self.progress.enter(id);
        let op = self.load(id)?;
        if op.moving || op.incoming_digest.is_some() {
            return Err(TransferError::new("move_plan_stale", "此操作不是同机复制"));
        }
        if op.phase == "complete" {
            return Ok(op);
        }
        let needs_rollback = matches!(
            op.phase.as_str(),
            "publishing" | "verifying" | "rollback_required" | "aborting"
        );
        self.finish_abort(op, needs_rollback)
    }
    fn finish_abort(
        &self,
        mut op: Operation,
        needs_rollback: bool,
    ) -> Result<Operation, TransferError> {
        if needs_rollback {
            op.phase = "aborting".into();
            self.save(&op)?;
            self.rollback(&op)?;
        }
        op.phase = "aborted".into();
        self.save(&op)?;
        self.cleanup_staging(&op)?;
        self.compact_after_finish(&mut op);
        Ok(op)
    }
    pub fn switch_source(
        &self,
        id: &str,
        snapshot: &SessionSnapshot,
    ) -> Result<Operation, TransferError> {
        let _work = self.progress.enter(id);
        let mut op = self.load(id)?;
        if !op.moving || op.incoming_digest.is_some() {
            return Err(TransferError::new("move_plan_stale", "此操作不是迁移源"));
        }
        if matches!(op.phase.as_str(), "moved" | "retiring" | "retired") {
            return Ok(op);
        }
        if op.phase != "exporting" {
            return Err(TransferError::new("move_plan_stale", "迁移源尚未完成导出"));
        }
        self.recheck_in(&op, snapshot)?;
        op.phase = "moved".into();
        op.export_lease_until = 0;
        self.save(&op)?;
        Ok(op)
    }
    pub fn activate_target(&self, id: &str) -> Result<Operation, TransferError> {
        let _work = self.progress.enter(id);
        let mut op = self.load(id)?;
        if !op.moving || op.incoming_digest.is_none() {
            return Err(TransferError::new(
                "move_plan_stale",
                "此操作不是迁移接收记录",
            ));
        }
        if op.phase == "complete" {
            return Ok(op);
        }
        if op.phase != "ready" {
            return Err(TransferError::new(
                "move_recovery_required",
                "目标历史尚未验证完成",
            ));
        }
        self.relocate_selection_nest(&op, true)?;
        op.phase = "complete".into();
        op.ownership_sequence = self.next_ownership_sequence()?;
        self.save(&op)?;
        self.cleanup_markers(&op)?;
        self.reclaim_prior_moves(&op)?;
        self.compact_after_finish(&mut op);
        Ok(op)
    }

    fn relocate_selection_nest(
        &self,
        op: &Operation,
        at_target: bool,
    ) -> Result<(), TransferError> {
        if let (Some(selection), Some(metadata)) = (&op.selection, &self.metadata) {
            let identities = op
                .group()
                .members
                .iter()
                .map(|member| (member.source.clone(), member.sid.clone()))
                .collect();
            let empty = BTreeSet::new();
            let (node, moved) = if at_target {
                (&selection.target_node, &empty)
            } else {
                (&selection.source_node, &selection.uids)
            };
            metadata
                .relocate_nest_parents(
                    &selection.source_node,
                    &selection.target_node,
                    node,
                    &op.id,
                    &identities,
                    moved,
                )
                .map_err(|error| TransferError::new(error.code, error.message))?;
        }
        Ok(())
    }
    /// Recognize delayed native index writes only under an unreclaimed retirement.
    pub(super) fn returning_placeholders(
        &self,
        op: &Operation,
    ) -> Result<BTreeSet<String>, TransferError> {
        if op.incoming_digest.is_none() || op.new_ids() {
            return Ok(BTreeSet::new());
        }
        let Some(staged) = &op.staged else {
            return Ok(BTreeSet::new());
        };
        let retired: BTreeSet<_> = self
            .journal_summaries()?
            .iter()
            .filter(|old| old.retired_source)
            .flat_map(|old| old.locked_uids.iter().cloned())
            .collect();
        let mut candidates = BTreeMap::<String, BTreeSet<PathBuf>>::new();
        for member in op.group().members.iter().filter(|m| m.source == "codex") {
            let Some(file) = staged.files.iter().find(|f| f.source == member.path) else {
                continue;
            };
            let target_path = self.home.join(&file.relative);
            let target_uid = super::service::uid(&target_path);
            if retired.contains(&target_uid) && fs::symlink_metadata(&target_path).is_err() {
                candidates
                    .entry(member.sid.clone())
                    .or_default()
                    .insert(target_path);
            }
        }
        super::native::retired_placeholders(op.rewritten.as_ref().unwrap(), &candidates)
    }

    /// An explicitly completed import reclaims old source UIDs for the new operation.
    pub(super) fn reclaim_prior_moves<N>(&self, op: &Operation<N>) -> Result<(), TransferError> {
        if op.phase != "complete" || op.incoming_digest.is_none() {
            return Ok(());
        }
        let Some(staged) = &op.staged else {
            return Ok(());
        };
        let active = op
            .group()
            .members
            .iter()
            .map(|m| self.member_target_uid(op, m, staged))
            .collect::<Result<BTreeSet<_>, _>>()?;
        self.reclaim_active_uids(&op.id, op.ownership_sequence, &active)
    }
    pub(super) fn reclaim_active_uids(
        &self,
        id: &str,
        ownership_sequence: u64,
        active: &BTreeSet<String>,
    ) -> Result<(), TransferError> {
        for old in self.journal_summaries()? {
            if old.id == id || !old.retired_source || ownership_sequence <= old.ownership_sequence {
                continue;
            }
            let uids: Vec<_> = old
                .source_uids
                .intersection(active)
                .filter(|uid| old.reclaimed_by.get(*uid).is_none_or(|owner| owner != id))
                .cloned()
                .collect();
            if !uids.is_empty() {
                let mut old = self.load(&old.id)?;
                for uid in uids {
                    old.reclaimed_by.insert(uid, id.to_owned());
                }
                self.save(&old)?;
            }
        }
        Ok(())
    }
    pub(super) fn next_ownership_sequence(&self) -> Result<u64, TransferError> {
        let sequence = self
            .journal_summaries()?
            .iter()
            .map(|op| op.ownership_sequence)
            .max()
            .unwrap_or(0);
        sequence
            .checked_add(1)
            .ok_or_else(|| TransferError::new("move_recovery_required", "迁移序号已耗尽"))
    }

    /// Also works after a partial cleanup: compare explicit references against
    /// captured identities even when the referenced source file is now in trash.
    fn outside_references(
        &self,
        op: &Operation,
        snapshot: &SessionSnapshot,
    ) -> Result<(), TransferError> {
        let uids: BTreeSet<_> = op.group().members.iter().map(|m| m.uid.as_str()).collect();
        let ids: BTreeSet<_> = op
            .group()
            .members
            .iter()
            .map(|m| (m.source.as_str(), m.sid.as_str()))
            .collect();
        let references = |source: &str, id: &str| !id.is_empty() && ids.contains(&(source, id));
        // A tool call and its result can live in different rollout generations.
        // Resolve call IDs within each outside thread, never across threads.
        let mut calls_by_thread = BTreeMap::<String, BTreeMap<String, String>>::new();
        for e in snapshot
            .index()
            .candidates()
            .filter(|e| e.source == "codex" && !uids.contains(e.uid.as_str()))
        {
            calls_by_thread
                .entry(e.summary.sid.clone())
                .or_default()
                .extend(self.references.get_indexed(e)?.calls.clone());
        }
        for e in snapshot
            .index()
            .candidates()
            .filter(|e| !uids.contains(e.uid.as_str()))
        {
            if references(e.source, &e.summary.sid)
                || e.owner
                    .as_ref()
                    .is_some_and(|owner| uids.contains(owner.as_str()))
                || (op.selection.is_none()
                    && e.summary
                        .continued_in_sid
                        .as_ref()
                        .is_some_and(|id| references(e.source, id)))
            {
                return Err(changed());
            }
            if let Some(c) = &e.summary.codex
                && ((op.selection.is_none() && references("codex", &c.forked_from_id))
                    || references("codex", &c.parent_thread_id)
                    || c.history_base["thread_id"]
                        .as_str()
                        .is_some_and(|id| op.plan.identities.rollouts.contains_key(id)))
            {
                return Err(changed());
            }
            let links = self.references.get_indexed(e)?;
            if let Some((code, message)) = links.errors.first() {
                return Err(TransferError::new(code, message));
            }
            if links
                .required
                .iter()
                .map(|(id, _)| id)
                .chain(links.optional.iter())
                .any(|id| {
                    references(e.source, id)
                        || (e.source == "grok"
                            && op.file_plan.as_ref().is_some_and(|plan| {
                                plan.sessions.contains_key(&format!("grok:{id}"))
                            }))
                })
            {
                return Err(changed());
            }
            if e.source == "codex" {
                for (call, ids) in &links.outputs {
                    if calls_by_thread[&e.summary.sid]
                        .get(call)
                        .is_some_and(|name| {
                            matches!(name.as_str(), "__code_agent" | "spawn_agent" | "wait")
                        })
                        && ids.iter().any(|id| references("codex", id))
                    {
                        return Err(changed());
                    }
                }
            }
            if e.source == "claude"
                && op.selection.is_none()
                && !e.is_agent()
                && links.messages.iter().any(|id| {
                    op.file_plan
                        .as_ref()
                        .is_some_and(|plan| plan.records.contains_key(&format!("claude:{id}")))
                })
            {
                return Err(changed());
            }
        }

        // New sidebar children can appear after publication, including while
        // resuming a partially retired operation. Never leave them orphaned.
        for row in snapshot.list["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|_| op.selection.is_none())
        {
            if !uids.contains(row["uid"].as_str().unwrap_or("")) {
                let parent = &row["nest_parent"];
                if parent["node_id"].is_null()
                    && references(
                        parent["source"].as_str().unwrap_or(""),
                        parent["sid"].as_str().unwrap_or(""),
                    )
                {
                    return Err(changed());
                }
            }
        }
        Ok(())
    }
    pub fn retire_source(
        &self,
        id: &str,
        trash: &Path,
        snapshot: &SessionSnapshot,
    ) -> Result<Operation, TransferError> {
        let _work = self.progress.enter(id);
        let mut op = self.load(id)?;
        if !op.moving
            || op.incoming_digest.is_some()
            || !matches!(op.phase.as_str(), "moved" | "retiring" | "retired")
        {
            return Err(TransferError::new(
                "move_plan_stale",
                "源端执行归属尚未切换",
            ));
        }
        if op.phase == "retired" {
            return Ok(op);
        }
        if op.phase == "moved" {
            self.recheck_in(&op, snapshot)?;
        }
        self.outside_references(&op, snapshot)?;
        self.relocate_selection_nest(&op, false)?;
        self.retire_agy(&op, false)?;
        super::native::retire(&op.native, false)?;
        op.phase = "retiring".into();
        self.save(&op)?;
        let roots = self.bundle_roots(&op)?;
        let mut files = BTreeMap::<String, BTreeMap<PathBuf, SourceFile<'_>>>::new();
        for file in &op.plan.files {
            files.entry("codex".into()).or_default().insert(
                file.source.clone(),
                SourceFile {
                    sha256: &file.sha256,
                    symlink: false,
                    legacy_link_digest: false,
                },
            );
        }
        if let Some(plan) = &op.file_plan {
            for file in &plan.files {
                // The alternate transcript store is read-only, even on moves.
                if file.provider == "agy" && file.source != plan.roots["agy"].join(&file.relative) {
                    continue;
                }
                if file.provider == "droid"
                    && super::droid::shared_content(&plan.roots["droid"], &file.source)
                {
                    continue;
                }
                files.entry(file.provider.clone()).or_default().insert(
                    file.source.clone(),
                    SourceFile {
                        sha256: &file.sha256,
                        symlink: file.is_symlink(),
                        legacy_link_digest: file.legacy_link_digest(),
                    },
                );
            }
        }
        for (provider, expected) in files {
            let member = op
                .group()
                .members
                .iter()
                .find(|m| m.source == provider)
                .unwrap();
            let entry_id = format!("move-{}-{provider}", op.id);
            let directory = trash.join(&entry_id);
            private_dir(&directory)?;
            private_dir(&directory.join("files"))?;
            let manifest_path = directory.join("manifest.json");
            let mut manifest = if manifest_path.exists() {
                Manifest::read(&directory).map_err(trash_error)?
            } else {
                let now = crate::trash::manifest::now_unix();
                Manifest {
                    sessions: Vec::new(),
                    deferred: false,
                    version: 1,
                    entry_id,
                    uid: member.uid.clone(),
                    source: provider.clone(),
                    sid: member.sid.clone(),
                    title: member.title.clone(),
                    cwd: member.cwd.clone(),
                    created: String::new(),
                    updated: String::new(),
                    origin: if provider == "agy" {
                        roots[&provider].join(super::agy::database(&member.sid))
                    } else {
                        member.path.clone()
                    },
                    root: roots[&provider].clone(),
                    deleted_at: crate::trash::manifest::rfc3339(now),
                    deleted_at_unix: now,
                    state: EntryState::Moving,
                    forced: false,
                    run_state: RunStateNote {
                        state: "exited".into(),
                        detail: format!("move:{}", op.id),
                    },
                    bytes: 0,
                    files: expected
                        .iter()
                        .enumerate()
                        .map(|(i, (path, file))| {
                            let metadata = file.metadata(path)?.ok_or_else(changed)?;
                            Ok(FileRecord {
                                name: i.to_string(),
                                origin: path.clone(),
                                role: FileRole::Data,
                                stamp: Stamp::from_metadata(&metadata),
                                in_trash: false,
                            })
                        })
                        .collect::<Result<Vec<_>, TransferError>>()?,
                }
            };
            if manifest
                .files
                .iter()
                .map(|f| &f.origin)
                .collect::<BTreeSet<_>>()
                != expected.keys().collect()
                || manifest.run_state.detail != format!("move:{}", op.id)
            {
                return Err(changed());
            }
            manifest.bytes = manifest.files.iter().map(|f| f.stamp.size).sum();
            manifest.write(&directory).map_err(trash_error)?;
            let progress =
                super::progress::Task::new("清理源历史", "份", Some(manifest.files.len() as u64));
            for index in 0..manifest.files.len() {
                progress.set(index as u64);
                let file = &manifest.files[index];
                let held = directory.join("files").join(&file.name);
                let expected = &expected[&file.origin];
                let held_exists = expected.exists_unchanged(&held)?;
                if expected.exists_unchanged(&file.origin)? {
                    if Stamp::capture(&file.origin).map_err(trash_error)? != file.stamp {
                        return Err(changed());
                    }
                    // Reappearance after a recorded removal is a new source
                    // writer/restore, never another cleanup candidate.
                    if file.in_trash {
                        return Err(changed());
                    }
                    if held_exists {
                        fs::remove_file(&file.origin)?;
                    } else {
                        crate::trash::move_entry(&file.origin, &held).map_err(trash_error)?;
                    }
                    fs::File::open(file.origin.parent().unwrap())?.sync_all()?;
                } else if !held_exists {
                    return Err(changed());
                }
                manifest.files[index].in_trash = true;
                manifest.write(&directory).map_err(trash_error)?;
            }
            manifest.state = EntryState::Trashed;
            manifest.write(&directory).map_err(trash_error)?;
        }
        super::native::retire(&op.native, true)?;
        self.retire_agy(&op, true)?;
        if let Some(metadata) = &self.metadata {
            metadata
                .transfer_rows(&op.metadata_before, true)
                .map_err(|e| TransferError::new(e.code, e.message))?;
        }
        // The API drops launch receipts and drafts before marking retirement
        // complete. Every earlier failure leaves the permanent source fence.
        Ok(op)
    }
    pub fn finish_retirement(&self, mut op: Operation) -> Result<Operation, TransferError> {
        let _work = self.progress.enter(&op.id);
        if op.phase == "retired" {
            return Ok(op);
        }
        op.phase = "retired".into();
        op.ownership_sequence = self.next_ownership_sequence()?;
        self.save(&op)?;
        for (provider, root) in self.bundle_roots(&op)? {
            if let Some(probe) = op.storage_probes.get(&provider) {
                let _ = probe.remove(&root);
            }
        }
        self.compact_after_finish(&mut op);
        Ok(op)
    }
}
