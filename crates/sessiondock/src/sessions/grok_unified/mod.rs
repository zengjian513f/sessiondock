//! Read Grok Unified's committed local sessions into a SessionDock-owned
//! projection. The old Grok sessions root stays independent.
mod transcript;

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};
use tokio_util::sync::CancellationToken;

pub(crate) const FORMAT: &str = "sessiondock-grok-unified";
// SDK creation can request an immediate projection between background scans.
// Keep the snapshot read, transcript publication and summary publication ordered.
static PUBLISH: Mutex<()> = Mutex::new(());

fn component(id: &str) -> bool {
    !id.is_empty() && Path::new(id).file_name() == Some(OsStr::new(id)) && !id.contains(['/', '\\'])
}

fn real_dir(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) => Ok(m.is_dir()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Resolve a native session's owned directory without following directory
/// symlinks. Missing components are permitted when restoring a session.
pub(crate) fn session_directory(home: &Path, sid: &str) -> io::Result<PathBuf> {
    if !component(sid) {
        return Err(io::Error::other("invalid Grok session ID"));
    }
    let host = home.join("agent-host");
    let sessions = host.join("sessions");
    let dir = sessions.join(sid);
    for path in [&host, &sessions, &dir] {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Ok(_) => return Err(io::Error::other("expected a real Grok session directory")),
            Err(error) => return Err(error),
        }
    }
    Ok(dir)
}

fn open_database(path: &Path) -> io::Result<Connection> {
    // A checkpointed database has no live WAL to read. SQLite immutable mode
    // also avoids creating -shm or -wal beside a closed native database.
    let wal = path.with_extension("sqlite-wal");
    let shm = path.with_extension("sqlite-shm");
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let connection = if optional_stamp(&wal)?.is_some_and(|(len, _)| len > 0) {
        if !fs::symlink_metadata(&shm)?.is_file() {
            return Err(io::Error::other("invalid Grok SQLite WAL files"));
        }
        Connection::open_with_flags(path, flags)
    } else {
        let mut uri = reqwest::Url::from_file_path(path)
            .map_err(|_| io::Error::other("invalid Grok SQLite path"))?;
        uri.set_query(Some("immutable=1"));
        Connection::open_with_flags(uri.as_str(), flags | OpenFlags::SQLITE_OPEN_URI)
    }
    .map_err(io::Error::other)?;
    connection
        .busy_timeout(Duration::from_millis(500))
        .map_err(io::Error::other)?;
    Ok(connection)
}

fn native_item(db: &Connection, key: &str) -> io::Result<Option<Value>> {
    let value = db
        .query_row("SELECT value FROM ItemTable WHERE key=?1", [key], |r| {
            Ok(r.get_ref(0)?.as_bytes()?.to_vec())
        })
        .optional()
        .map_err(io::Error::other)?;
    value
        .map(|v| serde_json::from_slice(&v).map_err(io::Error::from))
        .transpose()
}

fn open_session(dir: &Path, sid: &str) -> io::Result<Option<(Connection, Value)>> {
    let path = dir.join("session.sqlite");
    if optional_stamp(&path)?.is_none() {
        return Ok(None);
    }
    let meta_file = dir.join("meta.json");
    if optional_stamp(&meta_file)?.is_none() {
        return Ok(None);
    }
    let meta: Value = serde_json::from_slice(&fs::read(&meta_file)?)?;
    if meta["sessionId"].as_str() != Some(sid) {
        return Err(io::Error::other(
            "Grok sidecar session ID differs from its directory",
        ));
    }
    Ok(Some((open_database(&path)?, meta)))
}

fn read_manifest(db: &Connection, sid: &str) -> io::Result<Value> {
    let manifest = native_item(db, "agentHost:sessionManifest")?
        .ok_or_else(|| io::Error::other("missing Grok session manifest"))?;
    if manifest["sessionId"].as_str() != Some(sid) {
        return Err(io::Error::other(
            "Grok manifest session ID differs from its directory",
        ));
    }
    Ok(manifest)
}

pub(crate) fn project_session(home: &Path, root: &Path, sid: &str) -> io::Result<Option<PathBuf>> {
    let _guard = PUBLISH.lock().unwrap();
    let dir = session_directory(home, sid)?;
    let Some((mut db, meta)) = open_session(&dir, sid)? else {
        return Ok(None);
    };
    let cwd = meta["workspacePaths"]
        .as_array()
        .and_then(|paths| paths.first())
        .and_then(Value::as_str);
    let pending = pending_rewind(&dir)?;
    let tx = db.transaction().map_err(io::Error::other)?;
    let manifest = read_manifest(&tx, sid)?;
    let history = transcript::history(&tx, &manifest, pending.as_ref())?;
    let listing = native_item(&tx, "agentHost:listingProjection")?.unwrap_or_default();
    let model = native_item(&tx, "agentHost:turnModel")?.unwrap_or_default();
    tx.commit().map_err(io::Error::other)?;
    fn nonempty_str(value: &Value) -> Option<String> {
        value
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    }
    fn present(value: Option<&Value>) -> Option<&Value> {
        value.filter(|v| !v.is_null() && v.as_str().is_none_or(|text| !text.trim().is_empty()))
    }
    let model_file = dir.join("grok-session-model");
    let model_id = match nonempty_str(&model["modelId"]) {
        Some(id) => Some(id),
        None if optional_stamp(&model_file)?.is_some() => {
            let text = fs::read_to_string(model_file)?;
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        None => None,
    };
    let updated_at = present(listing.get("updatedAtMs"))
        .or_else(|| present(meta.get("updatedAtMs")))
        .unwrap_or(&manifest["createdAtMs"]);
    let generated_title = nonempty_str(&listing["title"]).or_else(|| nonempty_str(&meta["title"]));
    let summary = json!({"format":FORMAT,"info":{"id":sid,"cwd":cwd},
        "created_at":manifest["createdAtMs"],"updated_at":updated_at,
        "generated_title":generated_title,
        "current_model_id":model_id});
    let projected = root.join("sessions").join(sid);
    fs::create_dir_all(&projected)?;
    super::agy::publish(&projected.join("chat_history.jsonl"), &history, true)?;
    super::agy::publish(
        &projected.join("summary.json"),
        &serde_json::to_vec(&summary)?,
        false,
    )?;
    Ok(Some(projected))
}

/// Grok drops a pending rewind it cannot read, so an unreadable one is ignored.
fn pending_rewind(dir: &Path) -> io::Result<Option<transcript::PendingRewind>> {
    let path = dir.join("pending_rewind.json");
    if optional_stamp(&path)?.is_none() {
        return Ok(None);
    }
    match fs::read(&path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).ok()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn native_session_for_trash(home: &Path, sid: &str) -> io::Result<PathBuf> {
    let dir = session_directory(home, sid)?;
    let (db, _) = open_session(&dir, sid)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Grok session files are missing"))?;
    read_manifest(&db, sid)?;
    Ok(dir)
}

/// Retire only mirror-owned files once the native SQLite carrier is absent.
pub(crate) fn retire_session(home: &Path, root: &Path, sid: &str) -> io::Result<()> {
    let _guard = PUBLISH.lock().unwrap();
    let dir = session_directory(home, sid)?;
    if optional_stamp(&dir.join("session.sqlite"))?.is_some() {
        return Ok(());
    }
    let projected = root.join("sessions").join(sid);
    if !real_dir(&projected)? {
        return Ok(());
    }
    for name in ["summary.json", "chat_history.jsonl"] {
        if let Err(error) = fs::remove_file(projected.join(name))
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error);
        }
    }
    match fs::remove_dir(projected) {
        Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(()),
        result => result,
    }
}

type Stamp = (u64, SystemTime);

fn optional_stamp(path: &Path) -> io::Result<Option<Stamp>> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(Some((m.len(), m.modified()?))),
        Ok(_) => Err(io::Error::other("expected a regular Grok file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[derive(PartialEq, Eq)]
struct NativeVersion {
    database: Stamp,
    wal: Option<Stamp>,
    meta: Option<Stamp>,
    model: Option<Stamp>,
    rewind: Option<Stamp>,
}

impl NativeVersion {
    fn read(dir: &Path) -> io::Result<Option<Self>> {
        let Some(database) = optional_stamp(&dir.join("session.sqlite"))? else {
            return Ok(None);
        };
        Ok(Some(Self {
            database,
            wal: optional_stamp(&dir.join("session.sqlite-wal"))?,
            meta: optional_stamp(&dir.join("meta.json"))?,
            model: optional_stamp(&dir.join("grok-session-model"))?,
            rewind: optional_stamp(&dir.join("pending_rewind.json"))?,
        }))
    }
}

const GROK_ALWAYS_FULL_LIMIT: usize = 32;
const GROK_COLD_POLL_STRIDE: usize = 30;
const GROK_RECOVERY_STRIDE: u64 = 60;
const GROK_HOT_WINDOW: Duration = Duration::from_secs(60);

pub(crate) struct Mirror {
    home: PathBuf,
    root: PathBuf,
    versions: HashMap<String, NativeVersion>,
    empty_dirs: HashSet<String>,
    last_seen: Option<HashSet<String>>,
    hot_until: HashMap<String, Instant>,
    polls: u64,
}
impl Mirror {
    pub(crate) fn new(home: PathBuf, root: PathBuf) -> Self {
        Self {
            home,
            root,
            versions: HashMap::new(),
            empty_dirs: HashSet::new(),
            last_seen: None,
            hot_until: HashMap::new(),
            polls: 0,
        }
    }
    pub(crate) fn spawn(mut self, stop: CancellationToken) -> io::Result<()> {
        crate::sdk_common::private_dir(&self.root)?;
        std::thread::Builder::new()
            .name("sessiondock-grok-mirror".into())
            .spawn(move || {
                let mut last_error = None;
                while !stop.is_cancelled() {
                    let error = self.sync().err().map(|e| e.to_string());
                    if error != last_error
                        && let Some(reason) = &error
                    {
                        crate::log::warn("grok_unified.mirror_failed", json!({"error":reason}));
                    }
                    last_error = error;
                    std::thread::sleep(Duration::from_secs(1));
                }
            })?;
        Ok(())
    }
    fn sync(&mut self) -> io::Result<()> {
        self.polls = self.polls.wrapping_add(1);
        let now = Instant::now();
        self.hot_until.retain(|_, until| *until > now);
        let recovery_tick = self.polls.is_multiple_of(GROK_RECOVERY_STRIDE);
        let cold_bucket = (self.polls as usize) % GROK_COLD_POLL_STRIDE;

        let host = self.home.join("agent-host");
        let sessions = host.join("sessions");
        let group = self.root.join("sessions");
        let mut seen = HashSet::new();
        let mut all_dirs = HashSet::new();
        let mut first_error = None;
        if real_dir(&host)? && real_dir(&sessions)? {
            let mut dirs = Vec::new();
            for entry in fs::read_dir(&sessions)? {
                let entry = entry?;
                if !entry.file_type()?.is_dir() {
                    continue;
                }
                let Ok(id) = entry.file_name().into_string() else {
                    continue;
                };
                dirs.push((id, entry.path()));
            }
            let check_all = dirs.len() <= GROK_ALWAYS_FULL_LIMIT || recovery_tick;
            for (slot, (id, session)) in dirs.into_iter().enumerate() {
                all_dirs.insert(id.clone());
                let known_version = self.versions.contains_key(&id);
                let known_empty = self.empty_dirs.contains(&id);
                let known = known_version || known_empty;
                let should_check = check_all
                    || !known
                    || self.hot_until.contains_key(&id)
                    || (slot % GROK_COLD_POLL_STRIDE == cold_bucket);
                if !should_check {
                    if !known_empty {
                        seen.insert(id);
                    }
                    continue;
                }
                let result = (|| -> io::Result<()> {
                    let Some(versions) = NativeVersion::read(&session)? else {
                        self.empty_dirs.insert(id.clone());
                        return Ok(());
                    };
                    self.empty_dirs.remove(&id);
                    seen.insert(id.clone());
                    let version_changed = self.versions.get(&id) != Some(&versions);
                    let missing_mirror = (!known_version || recovery_tick)
                        && !group.join(&id).join("summary.json").is_file();
                    if (version_changed || missing_mirror)
                        && project_session(&self.home, &self.root, &id)?.is_some()
                    {
                        self.versions.insert(id.clone(), versions);
                        self.hot_until.insert(id.clone(), now + GROK_HOT_WINDOW);
                    }
                    Ok(())
                })();
                if let Err(error) = result {
                    // An inaccessible or incomplete database is not evidence of deletion.
                    seen.insert(id);
                    first_error.get_or_insert(error);
                }
            }
        }
        self.versions.retain(|sid, _| seen.contains(sid));
        self.empty_dirs.retain(|sid| all_dirs.contains(sid));
        self.hot_until.retain(|sid, _| seen.contains(sid));
        // Only scan the mirror directory for orphan retirement on startup, when
        // the discovered session set changed, or on periodic 60 s recovery.
        let need_group_scan = recovery_tick || self.last_seen.as_ref() != Some(&seen);
        if need_group_scan && real_dir(&group)? {
            for entry in fs::read_dir(&group)? {
                let entry = entry?;
                let Ok(id) = entry.file_name().into_string() else {
                    continue;
                };
                if !entry.file_type()?.is_dir() || seen.contains(&id) {
                    continue;
                }
                retire_session(&self.home, &self.root, &id)?;
            }
        }
        if first_error.is_none() {
            self.last_seen = Some(seen);
        }
        first_error.map_or(Ok(()), Err)
    }
}
