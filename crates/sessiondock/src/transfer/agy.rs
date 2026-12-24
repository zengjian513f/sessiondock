//! Agy's inventory is a private projection. Move only the selected native
//! conversations, their brain files, title annotations and their rows in the
//! shared catalog.
mod catalog;
pub(super) use catalog::Catalog;

use super::{
    TransferError, files,
    group::{Group, Member},
    service::{Operation, TransferService},
};
use crate::sessions::agy::MirrorHandle;
use rusqlite::{Connection, OpenFlags};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, Path, PathBuf},
};

pub(crate) struct Store {
    pub home: PathBuf,
    pub root: PathBuf,
    pub transcript_home: Option<PathBuf>,
    pub mirror: MirrorHandle,
}

const MISSING: &str = "缺少 Agy 原生会话数据库，不能仅迁移历史镜像";
const NO_TEXT: &str = "缺少 Agy 完整原生正文，迁移会丢失历史";
const CATALOG: &str = "conversation_summaries.db";

pub(super) fn unconfigured() -> TransferError {
    TransferError::new("move_group_unsupported", "未配置 Agy 原生迁移目录")
}

pub(super) fn changed() -> TransferError {
    TransferError::new(
        "move_plan_stale",
        "Agy 原生会话或子代理关系已变化，请重新读取迁移树",
    )
}

fn invalid() -> TransferError {
    TransferError::new("move_format", "Agy 原生迁移清单与所选会话不符")
}

fn conflict() -> TransferError {
    TransferError::new("move_conflict", "目标已有不同的 Agy 原生会话或关联记录")
}

fn valid_id(id: &str) -> bool {
    matches!(Path::new(id).components().next(), Some(Component::Normal(s)) if s == id)
}

pub(super) fn database(sid: &str) -> PathBuf {
    Path::new("conversations").join(format!("{sid}.db"))
}

fn brain(sid: &str) -> PathBuf {
    Path::new("brain").join(sid)
}

fn presence_lock(sid: &str) -> PathBuf {
    Path::new("presence").join(format!("{sid}.lock"))
}

// Agy keeps user renames in this per-conversation file and rewrites the
// catalog title from it whenever the conversation is opened again.
fn annotation(sid: &str) -> PathBuf {
    Path::new("annotations").join(format!("{sid}.pbtxt"))
}

fn remove_orphan_sidecars(db: &Path) -> Result<(), TransferError> {
    let mut removed = false;
    for (ext, require_empty) in [("db-shm", false), ("db-wal", true)] {
        let path = db.with_extension(ext);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() && (!require_empty || meta.len() == 0) => {
                fs::remove_file(&path)?;
                removed = true;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => {}
            Err(e) => return Err(e.into()),
        }
    }
    if removed && let Some(parent) = db.parent() {
        fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

fn remove_orphan_presence_lock(home: &Path, sid: &str) -> Result<(), TransferError> {
    let lock_rel = presence_lock(sid);
    if check_parents(home, &lock_rel).is_err() {
        return Ok(());
    }
    let lock = home.join(lock_rel);
    match fs::symlink_metadata(&lock) {
        Ok(meta) if meta.is_file() => {
            fs::remove_file(&lock)?;
            if let Some(parent) = lock.parent() {
                fs::File::open(parent)?.sync_all()?;
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Ok(_) => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

fn prune_empty_dirs(path: &Path) -> std::io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if !meta.is_dir() {
        return Ok(());
    }
    let mut empty = true;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let child = entry.path();
        if fs::symlink_metadata(&child)?.is_dir() {
            prune_empty_dirs(&child)?;
            if fs::symlink_metadata(&child).is_ok() {
                empty = false;
            }
        } else {
            empty = false;
        }
    }
    if empty {
        match fs::remove_dir(path) {
            Ok(()) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
                ) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub(super) fn transcript(sid: &str) -> PathBuf {
    brain(sid).join(".system_generated/logs/transcript_full.jsonl")
}

fn regular(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

// Never follow a session directory link into another conversation or out of
// the configured native home. Links *within* a brain are preserved as links.
fn check_parents(home: &Path, relative: &Path) -> Result<(), TransferError> {
    let mut path = home.to_owned();
    for dir in relative.parent().ok_or_else(invalid)? {
        path.push(dir);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            _ => return Err(TransferError::new("move_path", "Agy 会话目录不是普通目录")),
        }
    }
    Ok(())
}

pub(super) fn allowed(member: &Member, file: &files::File) -> bool {
    if member.uid != file.owner
        || file.target != file.relative
        || !valid_id(&member.sid)
        || !matches!(file.format.as_str(), "symlink" | "raw")
    {
        return false;
    }
    let sid = &member.sid;
    let path = &file.relative;
    if path == &database(sid)
        || path == &database(sid).with_extension("db-wal")
        || path == &annotation(sid)
    {
        return !file.is_symlink();
    }
    let dir = brain(sid);
    path.starts_with(&dir) && *path != dir && (*path != transcript(sid) || !file.is_symlink())
}

impl Store {
    pub(crate) fn uid(&self, sid: &str) -> String {
        crate::sessions::uid_for("agy", &self.root.join("cli").join(sid))
    }

    fn fallback(&self, sid: &str) -> Option<PathBuf> {
        let path = self.transcript_home.as_ref()?.join(transcript(sid));
        regular(&path).then_some(path)
    }

    fn unavailable(&self, member: &Member) -> Option<&'static str> {
        let sid = &member.sid;
        if !valid_id(sid) || self.uid(sid) != member.uid || !regular(&self.home.join(database(sid)))
        {
            return Some(MISSING);
        }
        if !regular(&self.home.join(CATALOG)) {
            return Some("缺少 Agy 原生会话索引");
        }
        if !regular(&self.home.join(transcript(sid))) && self.fallback(sid).is_none() {
            let empty = fs::read(member.path.with_file_name("summary.json"))
                .ok()
                .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
                .is_some_and(|summary| summary["session"]["step_count"] == 0);
            if !empty || fs::metadata(&member.path).is_ok_and(|meta| meta.len() != 0) {
                return Some(NO_TEXT);
            }
        }
        None
    }

    pub(super) fn owned(&self, member: &Member) -> Result<Vec<PathBuf>, TransferError> {
        if let Some(reason) = self.unavailable(member) {
            return Err(TransferError::new("move_group_incomplete", reason));
        }
        let sid = &member.sid;
        let db = database(sid);
        check_parents(&self.home, &db)?;
        check_parents(&self.home, &transcript(sid))?;
        check_sidecars(&self.home.join(&db))?;
        let mut paths = vec![self.home.join(&db)];
        // A stopped SQLite writer may have committed pages only in the WAL.
        // The shared-memory index is host-local and rebuilt by SQLite.
        let wal = self.home.join(db.with_extension("db-wal"));
        if wal.try_exists()? && fs::metadata(&wal)?.len() > 0 {
            paths.push(wal);
        }
        let dir = self.home.join(brain(sid));
        if dir.try_exists()? {
            files::walk(&dir, &mut paths)?;
        }
        check_parents(&self.home, &annotation(sid))?;
        let title = self.home.join(annotation(sid));
        match fs::symlink_metadata(&title) {
            Ok(meta) if meta.is_file() => paths.push(title),
            Ok(_) => {
                return Err(TransferError::new(
                    "move_path",
                    "Agy 会话标题注记不是普通文件",
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        if !self.home.join(transcript(sid)).try_exists()?
            && let Some(fallback) = self.fallback(sid)
        {
            check_parents(self.transcript_home.as_ref().unwrap(), &transcript(sid))?;
            paths.push(fallback);
        }
        Ok(paths)
    }

    pub(super) fn relative(&self, path: &Path, sid: &str) -> Result<PathBuf, TransferError> {
        let full = transcript(sid);
        if self
            .transcript_home
            .as_ref()
            .is_some_and(|root| path == root.join(&full))
        {
            return Ok(full);
        }
        path.strip_prefix(&self.home)
            .map(Path::to_owned)
            .map_err(|_| invalid())
    }
}

fn check_sidecars(db: &Path) -> Result<(), TransferError> {
    for ext in ["db-wal", "db-shm", "db-journal"] {
        match fs::symlink_metadata(db.with_extension(ext)) {
            Ok(meta) if !meta.is_file() || (ext == "db-journal" && meta.len() > 0) => {
                return Err(TransferError::new(
                    "move_group_incomplete",
                    "Agy 数据库有未处理的日志或异常的侧文件，请先用 Agy 打开并关闭该会话",
                ));
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => (),
        }
    }
    Ok(())
}

impl TransferService {
    pub(super) fn agy_unavailable(&self, member: &Member) -> Option<&'static str> {
        match &self.agy {
            Some(store) => store.unavailable(member),
            None => Some("未配置 Agy 原生迁移目录"),
        }
    }

    pub(super) fn capture_agy(&self, group: &Group) -> Result<Option<Catalog>, TransferError> {
        let ids = selected(group);
        if ids.is_empty() {
            return Ok(None);
        }
        let store = self.agy.as_ref().ok_or_else(unconfigured)?;
        let catalog = store.read_catalog(&ids)?;
        catalog.validate(group)?;
        for sid in ids {
            if catalog.has_history(&sid)
                && !regular(&store.home.join(transcript(&sid)))
                && store.fallback(&sid).is_none()
            {
                return Err(TransferError::new("move_group_incomplete", NO_TEXT));
            }
        }
        Ok(Some(catalog))
    }
}

fn selected(group: &Group) -> BTreeSet<String> {
    group
        .members
        .iter()
        .filter(|m| m.source == "agy")
        .map(|m| m.sid.clone())
        .collect()
}

impl TransferService {
    /// The CLI paths must agree across machines. The private projection may
    /// live elsewhere, so its local UID must be derived by the receiver.
    pub(crate) fn agy_uid(&self, sid: &str) -> Result<String, TransferError> {
        if !valid_id(sid) {
            return Err(invalid());
        }
        Ok(self.agy.as_ref().ok_or_else(unconfigured)?.uid(sid))
    }

    pub(super) fn localize_agy(&self, op: &mut Operation) -> Result<(), TransferError> {
        let uids = op
            .group()
            .members
            .iter()
            .filter(|m| m.source == "agy")
            .map(|m| Ok((m.uid.clone(), self.agy_uid(&m.sid)?)))
            .collect::<Result<BTreeMap<_, _>, TransferError>>()?;
        if let Some(uid) = op.target_uid.as_mut()
            && let Some(local) = uids.get(uid)
        {
            *uid = local.clone();
        }
        for (source, local) in uids {
            if source != local
                && let Some(row) = op.metadata_after.remove(&source)
            {
                op.metadata_after.insert(local, row);
            }
        }
        Ok(())
    }

    pub(super) fn validate_agy_bundle(&self, op: &Operation) -> Result<(), TransferError> {
        let ids = selected(op.group());
        let Some(catalog) = &op.agy_catalog else {
            return if ids.is_empty() {
                Ok(())
            } else {
                Err(invalid())
            };
        };
        if ids.is_empty() || op.selection.is_none() || op.new_ids() || !op.moving {
            return Err(invalid());
        }
        let store = self.agy.as_ref().ok_or_else(unconfigured)?;
        catalog.validate(op.group())?;
        let plan = op.file_plan.as_ref().ok_or_else(invalid)?;
        if plan.new_ids
            || plan.roots.get("agy") != Some(&store.home)
            || selected(&plan.group) != ids
            || plan
                .sessions
                .keys()
                .filter(|key| key.starts_with("agy:"))
                .count()
                != ids.len()
        {
            return Err(invalid());
        }
        let mut paths = BTreeSet::new();
        for (file, publication) in plan
            .files
            .iter()
            .zip(&op.file_publications)
            .filter(|(f, _)| f.provider == "agy")
        {
            if file.is_symlink() != publication.symlink || file.sha256 != publication.sha256 {
                return Err(invalid());
            }
            check_parents(&store.home, &file.target)?;
            paths.insert(file.target.clone());
        }
        for m in op.group().members.iter().filter(|m| m.source == "agy") {
            let sid = &m.sid;
            if op.mapped_session("agy", sid) != Some(sid)
                || crate::sessions::uid_for("agy", &m.root.join("cli").join(sid)) != m.uid
                || !paths.contains(&database(sid))
                || (catalog.has_history(sid) && !paths.contains(&transcript(sid)))
            {
                return Err(invalid());
            }
        }
        // No file in the received tree can also be a parent of another one.
        if paths
            .iter()
            .any(|p| p.ancestors().skip(1).any(|dir| paths.contains(dir)))
        {
            return Err(invalid());
        }
        // Reject an incompatible destination before sending the files.
        catalog.check_target(&store.read_catalog(&ids)?)?;
        Ok(())
    }

    pub(super) fn prepare_agy_target(&self, op: &mut Operation) -> Result<(), TransferError> {
        let ids = selected(op.group());
        let Some(catalog) = &mut op.agy_catalog else {
            return Ok(());
        };
        let store = self.agy.as_ref().ok_or_else(unconfigured)?;
        catalog.preflight(store)?;
        let plan = op.file_plan.as_ref().ok_or_else(invalid)?;
        let paths: BTreeSet<_> = plan
            .files
            .iter()
            .filter(|f| f.provider == "agy")
            .map(|f| f.target.as_path())
            .collect();
        let staging = self.directory.join(&op.id).join("staging-files/agy");
        for path in &paths {
            check_parents(&store.home, path)?;
        }
        for sid in &ids {
            let db = database(sid);
            validate_database(&staging.join(&db), sid, catalog.has_history(sid))?;
            check_sidecars(&store.home.join(&db))?;
            let wal = db.with_extension("db-wal");
            let existing_wal = store.home.join(&wal);
            if existing_wal.try_exists()?
                && fs::symlink_metadata(&existing_wal)?.len() > 0
                && !paths.contains(wal.as_path())
            {
                return Err(conflict());
            }
            let dir = store.home.join(brain(sid));
            if dir.try_exists()? {
                let mut current = Vec::new();
                files::walk(&dir, &mut current)?;
                if current
                    .iter()
                    .any(|p| !paths.contains(p.strip_prefix(&store.home).unwrap()))
                {
                    return Err(conflict());
                }
            }
        }
        for sid in &ids {
            let db_path = store.home.join(database(sid));
            if !catalog.is_reused(sid) && !db_path.try_exists()? {
                remove_orphan_sidecars(&db_path)?;
            }
        }
        Ok(())
    }

    pub(super) fn publish_agy(&self, op: &Operation) -> Result<(), TransferError> {
        if let Some(catalog) = &op.agy_catalog {
            let store = self.agy.as_ref().ok_or_else(unconfigured)?;
            // Database and WAL were opened together in private staging. The
            // normal publication checks guarantee the same bytes here without
            // SQLite creating a host-local -shm or empty -wal in the CLI home.
            catalog.publish(store)?;
            store.mirror.sync()?;
        }
        Ok(())
    }

    pub(super) fn retire_agy(&self, op: &Operation, apply: bool) -> Result<(), TransferError> {
        if let Some(catalog) = &op.agy_catalog {
            let store = self.agy.as_ref().ok_or_else(unconfigured)?;
            catalog.remove(store, apply)?;
            if apply {
                for sid in selected(op.group()) {
                    let db = database(&sid);
                    let db_path = store.home.join(&db);
                    if !catalog.is_reused(&sid) && !db_path.try_exists()? {
                        if check_parents(&store.home, &db).is_ok() {
                            remove_orphan_sidecars(&db_path)?;
                        }
                        remove_orphan_presence_lock(&store.home, &sid)?;
                        let brain_rel = brain(&sid);
                        if check_parents(&store.home, &brain_rel).is_ok() {
                            prune_empty_dirs(&store.home.join(brain_rel))?;
                        }
                    }
                }
                store.mirror.sync()?;
            }
        }
        Ok(())
    }
}

fn validate_database(path: &Path, sid: &str, history: bool) -> Result<(), TransferError> {
    if !regular(path) {
        return Err(invalid());
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let has_steps: bool = db.query_row("SELECT EXISTS(SELECT idx FROM steps)", [], |r| r.get(0))?;
    if history && !has_steps {
        return Err(TransferError::new(
            "move_group_incomplete",
            "Agy 原生数据库缺少历史步骤",
        ));
    }
    if db.table_exists(None, "trajectory_meta")? {
        let matches: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM trajectory_meta WHERE cascade_id=?1)",
            [sid],
            |r| r.get(0),
        )?;
        if !matches {
            return Err(TransferError::new(
                "move_identity",
                "Agy 数据库中的会话 ID 与所选会话不符",
            ));
        }
    }
    Ok(())
}
