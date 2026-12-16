//! OpenCode session mirror.
//!
//! OpenCode 2 keeps every session in one SQLite database (`session_v2` rows
//! and ordered `session_message` rows). The session index reads files, so
//! this mirror projects each session into a SessionDock-owned directory
//! `<root>/<project id>/<session id>/`:
//!
//! - `summary.json`: the session row (and its project worktree), rewritten
//!   atomically whenever it changes;
//! - `messages.jsonl`: one line per settled message row, exactly as stored
//!   (`{"id","type","seq","time_created","time_updated","data"}`), appended
//!   in `seq` order. A streaming assistant row is written once it completes.
//!   When an exported row changes or disappears (revert, compaction) the file
//!   is rewritten atomically, which the index reads as a new file.
//!
//! The database is only ever opened read-only; the mirror never writes to
//! OpenCode's data. See `docs/opencode.md`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};

/// Mirror layout version recorded in every `summary.json`.
pub const FORMAT: &str = "sessiondock-opencode-mirror";
pub const SUMMARY_FILE: &str = "summary.json";
pub const MESSAGES_FILE: &str = "messages.jsonl";
/// How often the database is polled for changed sessions.
pub const POLL: Duration = Duration::from_secs(1);
/// Cheap missing-mirror recovery; never queries unchanged native history.
const RECOVERY_EVERY: u32 = 60;

/// OpenCode identifiers (`ses_…`, project hashes) as path components.
pub fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        && !id.starts_with('-')
}

/// A new session id in OpenCode's own shape (`ses_` + 12 hex digits of a
/// descending timestamp + 14 base62 characters), so a session SessionDock
/// creates sorts among OpenCode's own sessions.
pub fn new_session_id() -> io::Result<String> {
    const BASE62: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64);
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
    let counter = u64::from(u16::from_le_bytes([random[14], random[15]]) & 0x0fff);
    let descending = !(millis.wrapping_mul(0x1000).wrapping_add(counter)) & 0xffff_ffff_ffff;
    let tail: String = random[..14]
        .iter()
        .map(|byte| BASE62[usize::from(*byte) % BASE62.len()] as char)
        .collect();
    Ok(format!("ses_{descending:012x}{tail}"))
}

type ExportedRows = Vec<(String, i64)>;

#[derive(Default)]
struct Exported {
    /// `(message id, time_updated)` of every line in `messages.jsonl`.
    rows: ExportedRows,
    /// The file on disk was reconciled at least once by this process.
    initialized: bool,
    /// Every row seen in `session_message` on the last pass was settled and exported.
    settled_all: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct MessageDigest {
    count: i64,
    min_seq: i64,
    max_seq: i64,
    sum_low: i64,
    sum_mid: i64,
    sum_high: i64,
}

struct Mirrored {
    dir: PathBuf,
    summary: String,
    time_updated: i64,
    digest: Option<MessageDigest>,
    exported: Exported,
}

#[cfg(not(windows))]
type DatabaseIdentity = (u64, u64);
#[cfg(windows)]
type DatabaseIdentity = String;

pub struct Mirror {
    database: PathBuf,
    root: PathBuf,
    root_ready: bool,
    connection: Option<Connection>,
    database_identity: Option<DatabaseIdentity>,
    data_version: Option<i64>,
    sessions: HashMap<String, Mirrored>,
    background: HashMap<String, crate::opencode_sdk::background::MirrorStatus>,
    polls: u32,
    last_error: Option<String>,
}

impl Mirror {
    pub fn new(database: PathBuf, root: PathBuf) -> Self {
        Self {
            database,
            root,
            root_ready: false,
            connection: None,
            database_identity: None,
            data_version: None,
            sessions: HashMap::new(),
            background: HashMap::new(),
            polls: 0,
            last_error: None,
        }
    }

    /// Run [`Mirror::sync`] every [`POLL`] until `stop` is cancelled.
    pub fn spawn(mut self, stop: tokio_util::sync::CancellationToken) -> io::Result<()> {
        std::thread::Builder::new()
            .name("sessiondock-opencode-mirror".into())
            .spawn(move || {
                while !stop.is_cancelled() {
                    match self.sync() {
                        Ok(()) => self.last_error = None,
                        Err(error) => {
                            let text = error.to_string();
                            if self.last_error.as_deref() != Some(&text) {
                                crate::log::warn(
                                    "opencode.mirror_failed",
                                    serde_json::json!({"error": text}),
                                );
                                self.last_error = Some(text);
                            }
                            self.connection = None;
                        }
                    }
                    std::thread::sleep(POLL);
                }
            })
            .map(drop)
    }

    fn connect(&mut self) -> io::Result<bool> {
        let metadata = match fs::metadata(&self.database) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.connection = None;
                self.database_identity = None;
                self.data_version = None;
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        // Do not open/close an extra Unix fd: closing any fd for a SQLite
        // file can release that process's POSIX locks on the database.
        #[cfg(not(windows))]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            (metadata.dev(), metadata.ino())
        };
        #[cfg(windows)]
        let identity = {
            let _ = metadata;
            let file = fs::File::open(&self.database)?;
            super::file_stamp(&file)
                .map_err(|_| io::Error::other("cannot stat OpenCode database"))?
                .file_identity
        };
        if self.database_identity.as_ref() != Some(&identity) {
            self.connection = None;
        }
        if self.connection.is_none() {
            let connection = Connection::open_with_flags(
                &self.database,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(sql)?;
            connection
                .busy_timeout(Duration::from_millis(1500))
                .map_err(sql)?;
            self.connection = Some(connection);
            self.database_identity = Some(identity);
            // data_version values are comparable only on the same connection.
            // Reconcile disk bytes too: a replacement may reuse ids/timestamps.
            self.data_version = None;
            self.sessions.clear();
            self.background.clear();
        }
        Ok(true)
    }

    /// One pass: mirror new and changed sessions, remove deleted ones.
    pub fn sync(&mut self) -> io::Result<()> {
        self.polls = self.polls.wrapping_add(1);
        if !self.root_ready || self.polls.is_multiple_of(RECOVERY_EVERY) {
            fs::create_dir_all(&self.root)?;
            self.root_ready = true;
        }
        if !self.connect()? {
            return self.retain(&HashSet::new(), true);
        }
        let connection = self.connection.take().expect("connected");
        let result = self.sync_connected(&connection);
        if result.is_ok() {
            self.connection = Some(connection);
        } else {
            self.root_ready = false;
        }
        // On failure discard the connection and its version baseline; the next
        // pass reconciles any files already written before the error.
        result
    }

    fn sync_connected(&mut self, connection: &Connection) -> io::Result<()> {
        // Sample BEFORE opening the read snapshot. A concurrent commit after
        // this sample must trigger another pass, even if this snapshot missed it.
        let version: i64 = connection
            .query_row("PRAGMA data_version", [], |row| row.get(0))
            .map_err(sql)?;
        let missing = if self.polls.is_multiple_of(RECOVERY_EVERY) {
            let mut missing = false;
            for known in self.sessions.values_mut() {
                if !known.dir.join(SUMMARY_FILE).is_file()
                    || !known.dir.join(MESSAGES_FILE).is_file()
                {
                    known.summary.clear();
                    known.digest = None;
                    known.exported = Exported::default();
                    missing = true;
                }
            }
            missing
        } else {
            false
        };
        if self.data_version == Some(version) && !missing {
            return Ok(());
        }
        let transaction = connection.unchecked_transaction().map_err(sql)?;
        self.sync_snapshot(&transaction)?;
        transaction.commit().map_err(sql)?;
        self.data_version = Some(version);
        Ok(())
    }

    fn sync_snapshot(&mut self, connection: &Connection) -> io::Result<()> {
        let has_v2: bool = connection
            .prepare_cached(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session_v2'",
            )
            .and_then(|mut statement| statement.query_row([], |_| Ok(true)).optional())
            .map_err(sql)?
            .unwrap_or(false);
        if !has_v2 {
            return self.retain(&HashSet::new(), true);
        }
        let projects = read_projects(connection)?;
        let rows = read_sessions(connection)?;
        // These tables are optional and newer than the base v2 mirror.
        if let Ok(background) = crate::opencode_sdk::background::mirror_status(connection) {
            self.background = background;
        }
        let mut seen = HashSet::new();
        let mut valid = Vec::with_capacity(rows.len());
        for row in rows {
            if !safe_id(&row.id) || !safe_id(&row.project) {
                continue;
            }
            let dir = self.root.join(&row.project).join(&row.id);
            if let Some(known) = self.sessions.get_mut(&row.id)
                && known.dir != dir
            {
                // Moved to another project: the old directory is a stale copy.
                remove_session_dir(&self.root, &known.dir);
                known.dir = dir.clone();
                known.summary.clear();
                known.digest = None;
                known.exported = Exported::default();
            }
            seen.insert(row.id.clone());
            valid.push((row, dir));
        }
        let mut digests = if valid.is_empty() {
            HashMap::new()
        } else {
            scan_message_digests(connection, &seen)?
        };
        for (row, dir) in valid {
            let id = row.id.clone();
            let updated = row.time_updated;
            let summary = summary_json(&row, projects.get(&row.project), self.background.get(&id));
            let digest = digests.remove(&id);
            self.mirror_session(connection, &id, dir, summary, updated, digest)?;
        }
        self.retain(&seen, self.data_version.is_none())
    }

    fn mirror_session(
        &mut self,
        connection: &Connection,
        id: &str,
        dir: PathBuf,
        summary: String,
        time_updated: i64,
        digest: Option<MessageDigest>,
    ) -> io::Result<()> {
        let mut known = self.sessions.remove(id).unwrap_or_else(|| Mirrored {
            dir: dir.clone(),
            summary: String::new(),
            time_updated: i64::MIN,
            digest: None,
            exported: Exported::default(),
        });
        if known.dir != dir {
            // Moved to another project: the old directory is a stale copy.
            remove_session_dir(&self.root, &known.dir);
            known.dir = dir.clone();
            known.summary.clear();
            known.digest = None;
            known.exported = Exported::default();
        }
        let messages_unchanged = known.exported.initialized
            && known.exported.settled_all
            && known.digest == digest
            && known.time_updated == time_updated;
        if !messages_unchanged {
            fs::create_dir_all(&dir)?;
            if digest.is_none() {
                sync_messages_with_metas(connection, &dir, &mut known.exported, &[])?;
            } else {
                sync_messages(connection, id, &dir, &mut known.exported)?;
            }
            known.digest = digest;
            known.time_updated = time_updated;
        }
        if known.summary != summary {
            fs::create_dir_all(&dir)?;
            write_if_changed(&dir.join(SUMMARY_FILE), summary.as_bytes())?;
            known.summary = summary;
        }
        self.sessions.insert(id.to_owned(), known);
        Ok(())
    }

    /// Forget and remove mirrored sessions that no longer exist; `sweep`
    /// also removes directories left by an earlier process.
    fn retain(&mut self, live: &HashSet<String>, sweep: bool) -> io::Result<()> {
        let gone: Vec<String> = self
            .sessions
            .keys()
            .filter(|id| !live.contains(*id))
            .cloned()
            .collect();
        for id in gone {
            if let Some(known) = self.sessions.remove(&id) {
                remove_session_dir(&self.root, &known.dir);
            }
        }
        if !sweep {
            return Ok(());
        }
        let Ok(projects) = fs::read_dir(&self.root) else {
            return Ok(());
        };
        for project in projects.flatten() {
            let path = project.path();
            let Ok(entries) = fs::read_dir(&path) else {
                continue;
            };
            let mut empty = true;
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if live.contains(&name) || name.starts_with('.') {
                    empty = false;
                } else {
                    remove_session_dir(&self.root, &entry.path());
                }
            }
            if empty {
                let _ = fs::remove_dir(&path);
            }
        }
        Ok(())
    }
}

fn sql(error: rusqlite::Error) -> io::Error {
    io::Error::other(format!("OpenCode database: {error}"))
}

struct SessionRow {
    id: String,
    project: String,
    time_updated: i64,
    fields: Value,
}

fn read_projects(connection: &Connection) -> io::Result<HashMap<String, String>> {
    let mut statement = connection
        .prepare_cached("SELECT id, worktree FROM project")
        .map_err(sql)?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(sql)?;
    rows.collect::<Result<_, _>>().map_err(sql)
}

/// Columns copied into `summary.json`; JSON-valued columns are parsed.
const SESSION_COLUMNS: &[(&str, bool)] = &[
    ("id", false),
    ("project_id", false),
    ("parent_id", false),
    ("fork_session_id", false),
    ("fork_boundary", true),
    ("slug", false),
    ("directory", false),
    ("path", false),
    ("title", false),
    ("version", false),
    ("agent", false),
    ("model", true),
    ("revert", true),
    ("metadata", true),
    ("summary_additions", false),
    ("summary_deletions", false),
    ("summary_files", false),
    ("cost", false),
    ("tokens_input", false),
    ("tokens_output", false),
    ("tokens_reasoning", false),
    ("tokens_cache_read", false),
    ("tokens_cache_write", false),
    ("time_created", false),
    ("time_updated", false),
    ("time_idle", false),
    ("time_archived", false),
    ("time_compacting", false),
    ("idle_outcome", false),
];

fn read_sessions(connection: &Connection) -> io::Result<Vec<SessionRow>> {
    let available: HashSet<String> = connection
        .prepare_cached("SELECT name FROM pragma_table_info('session_v2')")
        .map_err(sql)?
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(sql)?
        .collect::<Result<_, _>>()
        .map_err(sql)?;
    let columns: Vec<(&str, bool)> = SESSION_COLUMNS
        .iter()
        .copied()
        .filter(|(name, _)| available.contains(*name))
        .collect();
    for required in ["id", "project_id", "time_updated"] {
        if !columns.iter().any(|(name, _)| *name == required) {
            return Err(io::Error::other(format!(
                "OpenCode session_v2 has no {required} column"
            )));
        }
    }
    let list = columns
        .iter()
        .map(|(name, _)| format!("\"{name}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let mut statement = connection
        .prepare_cached(&format!("SELECT {list} FROM session_v2"))
        .map_err(sql)?;
    let rows = statement
        .query_map([], |row| {
            let mut fields = serde_json::Map::new();
            for (index, (name, json_column)) in columns.iter().enumerate() {
                let value = match row.get_ref(index)? {
                    rusqlite::types::ValueRef::Null => Value::Null,
                    rusqlite::types::ValueRef::Integer(number) => json!(number),
                    rusqlite::types::ValueRef::Real(number) => json!(number),
                    rusqlite::types::ValueRef::Text(text) => {
                        let text = String::from_utf8_lossy(text).into_owned();
                        if *json_column {
                            serde_json::from_str(&text).unwrap_or(Value::String(text))
                        } else {
                            Value::String(text)
                        }
                    }
                    rusqlite::types::ValueRef::Blob(_) => Value::Null,
                };
                fields.insert((*name).to_owned(), value);
            }
            Ok(fields)
        })
        .map_err(sql)?;
    let mut sessions = Vec::new();
    for fields in rows {
        let fields = fields.map_err(sql)?;
        let (Some(id), Some(project), Some(time_updated)) = (
            fields.get("id").and_then(Value::as_str).map(str::to_owned),
            fields
                .get("project_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            fields.get("time_updated").and_then(Value::as_i64),
        ) else {
            continue;
        };
        sessions.push(SessionRow {
            id,
            project,
            time_updated,
            fields: Value::Object(fields),
        });
    }
    Ok(sessions)
}

fn summary_json(
    row: &SessionRow,
    worktree: Option<&String>,
    background: Option<&crate::opencode_sdk::background::MirrorStatus>,
) -> String {
    let mut value = json!({
        "format": FORMAT,
        "version": 1,
        "session": row.fields,
        "project": {"id": row.project, "worktree": worktree},
    });
    if let Some(background) = background {
        value["background_commands"] = json!(background.commands);
        value["background_timers"] = json!(background.timers);
    }
    let mut text = serde_json::to_string(&value).unwrap_or_default();
    text.push('\n');
    text
}

struct MessageMeta {
    id: String,
    kind: String,
    seq: i64,
    created: i64,
    updated: i64,
}

fn column_str<'a>(row: &'a rusqlite::Row<'_>, index: usize) -> io::Result<&'a str> {
    match row.get_ref(index).map_err(sql)? {
        rusqlite::types::ValueRef::Text(bytes) => std::str::from_utf8(bytes)
            .map_err(|error| io::Error::other(format!("OpenCode database: {error}"))),
        other => Err(io::Error::other(format!(
            "OpenCode database: column {index} is {:?}",
            other.data_type()
        ))),
    }
}

/// Per-session message aggregate digest. Avoids sorting and streaming every
/// historical `session_message` row across FFI on every active 1 s commit while
/// still catching older-row updates, inserts, and deletes even when
/// `session_v2.time_updated` did not change. Splitting `time_updated` into
/// three 21/22-bit lanes prevents SQLite `SUM` integer overflow on arbitrary
/// 64-bit timestamps.
fn scan_message_digests(
    connection: &Connection,
    valid_ids: &HashSet<String>,
) -> io::Result<HashMap<String, MessageDigest>> {
    let mut statement = connection
        .prepare_cached(
            "SELECT session_id, COUNT(*), COALESCE(MIN(seq), 0), COALESCE(MAX(seq), 0), \
             COALESCE(SUM(time_updated & 2097151), 0), \
             COALESCE(SUM((time_updated >> 21) & 2097151), 0), \
             COALESCE(SUM((time_updated >> 42) & 4194303), 0) \
             FROM session_message GROUP BY session_id",
        )
        .map_err(sql)?;
    let mut rows = statement.query([]).map_err(sql)?;
    let mut digests = HashMap::new();
    while let Some(row) = rows.next().map_err(sql)? {
        let sid = column_str(row, 0)?;
        if !valid_ids.contains(sid) {
            continue;
        }
        digests.insert(
            sid.to_owned(),
            MessageDigest {
                count: row.get(1).map_err(sql)?,
                min_seq: row.get(2).map_err(sql)?,
                max_seq: row.get(3).map_err(sql)?,
                sum_low: row.get(4).map_err(sql)?,
                sum_mid: row.get(5).map_err(sql)?,
                sum_high: row.get(6).map_err(sql)?,
            },
        );
    }
    Ok(digests)
}

fn fetch_message_data_batch(
    connection: &Connection,
    chunk: &[MessageMeta],
) -> io::Result<HashMap<String, String>> {
    let mut out = HashMap::with_capacity(chunk.len());
    if chunk.len() == 1 {
        let mut stmt = connection
            .prepare_cached("SELECT data FROM session_message WHERE id = ?1")
            .map_err(sql)?;
        let data: String = stmt
            .query_row([&chunk[0].id], |row| row.get(0))
            .map_err(sql)?;
        out.insert(chunk[0].id.clone(), data);
        return Ok(out);
    }
    let placeholders = (1..=chunk.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let query = format!("SELECT id, data FROM session_message WHERE id IN ({placeholders})");
    let mut stmt = connection.prepare(&query).map_err(sql)?;
    let mut rows = stmt
        .query(rusqlite::params_from_iter(
            chunk.iter().map(|meta| meta.id.as_str()),
        ))
        .map_err(sql)?;
    while let Some(row) = rows.next().map_err(sql)? {
        out.insert(row.get(0).map_err(sql)?, row.get(1).map_err(sql)?);
    }
    Ok(out)
}

fn export_suffix(
    connection: &Connection,
    slice: &[MessageMeta],
) -> io::Result<(Vec<String>, ExportedRows)> {
    const DATA_BATCH_SIZE: usize = 64;
    let mut lines = Vec::new();
    let mut rows = Vec::new();
    if slice.is_empty() {
        return Ok((lines, rows));
    }
    for (chunk_idx, chunk) in slice.chunks(DATA_BATCH_SIZE).enumerate() {
        let batch_data = fetch_message_data_batch(connection, chunk)?;
        let base = chunk_idx * DATA_BATCH_SIZE;
        let mut stopped = false;
        for (offset, meta) in chunk.iter().enumerate() {
            let Some(data) = batch_data.get(&meta.id) else {
                stopped = true;
                break;
            };
            let parsed: Value = match serde_json::from_str(data) {
                Ok(value) => value,
                Err(_) => {
                    stopped = true;
                    break;
                }
            };
            if !settled(&meta.kind, &parsed, &slice[base + offset + 1..]) {
                stopped = true;
                break;
            }
            let mut line = json!({
                "id": meta.id,
                "type": meta.kind,
                "seq": meta.seq,
                "time_created": meta.created,
                "time_updated": meta.updated,
                "data": parsed,
            });
            if meta.kind == "user" {
                line["content"] = user_content(&mut line["data"]);
            }
            let mut text = serde_json::to_string(&line).map_err(io::Error::other)?;
            text.push('\n');
            lines.push(text);
            rows.push((meta.id.clone(), meta.updated));
        }
        if stopped {
            break;
        }
    }
    Ok((lines, rows))
}

fn sync_messages_with_metas(
    connection: &Connection,
    dir: &Path,
    exported: &mut Exported,
    metas: &[MessageMeta],
) -> io::Result<()> {
    let path = dir.join(MESSAGES_FILE);
    // A first pass over an existing file (a restart) or an exported row that
    // changed or vanished: rebuild the whole file and keep it only if it
    // differs from what is on disk.
    let prefix_intact = exported.rows.len() <= metas.len()
        && exported
            .rows
            .iter()
            .zip(metas)
            .all(|((id, updated), meta)| *id == meta.id && *updated == meta.updated);
    let rebuild = !exported.initialized || !prefix_intact || !path.is_file();
    let start = if rebuild { 0 } else { exported.rows.len() };
    let (lines, rows) = export_suffix(connection, &metas[start..])?;
    let settled_all = start + rows.len() == metas.len();
    if rebuild {
        write_if_changed(&path, lines.concat().as_bytes())?;
        exported.rows = rows;
    } else if !lines.is_empty() {
        let mut file = fs::OpenOptions::new().append(true).open(&path)?;
        file.write_all(lines.concat().as_bytes())?;
        exported.rows.extend(rows);
    }
    exported.initialized = true;
    exported.settled_all = settled_all;
    // A streaming row is reconsidered on the next database commit, including
    // a later non-assistant row that makes it settled without changing it.
    Ok(())
}

fn sync_messages(
    connection: &Connection,
    session: &str,
    dir: &Path,
    exported: &mut Exported,
) -> io::Result<()> {
    let mut statement = connection
        .prepare_cached(
            "SELECT id, type, seq, time_created, time_updated FROM session_message \
             WHERE session_id = ?1 ORDER BY seq, id",
        )
        .map_err(sql)?;
    let metas: Vec<MessageMeta> = statement
        .query_map([session], |row| {
            Ok(MessageMeta {
                id: row.get(0)?,
                kind: row.get(1)?,
                seq: row.get(2)?,
                created: row.get(3)?,
                updated: row.get(4)?,
            })
        })
        .map_err(sql)?
        .collect::<Result<_, _>>()
        .map_err(sql)?;
    sync_messages_with_metas(connection, dir, exported, &metas)
}

/// The user's words and attachments as one content array in the shape the
/// session pipeline already renders: the text, then each inline image as a
/// base64 image block. The image bytes move out of `data.files`, which keeps
/// only the attachment's name and type.
fn user_content(data: &mut Value) -> Value {
    let mut content = Vec::new();
    if let Some(text) = data["text"].as_str()
        && !text.is_empty()
    {
        content.push(json!({"type": "text", "text": text}));
    }
    if let Some(files) = data["files"].as_array_mut() {
        for file in files {
            let mime = file["mime"].as_str().unwrap_or("").to_owned();
            let inline = file["source"]["type"] == "inline" || file["source"].is_null();
            if inline
                && mime.starts_with("image/")
                && let Some(bytes) = file.get_mut("data").map(Value::take)
                && bytes.is_string()
            {
                content.push(json!({"type": "image", "source": {
                    "type": "base64", "media_type": mime, "data": bytes}}));
                if let Some(object) = file.as_object_mut() {
                    object.remove("data");
                }
            } else if let Some(name) = file["name"].as_str().filter(|name| !name.is_empty()) {
                content.push(json!({"type": "text", "text": format!("[附件] {name}")}));
            }
        }
    }
    Value::Array(content)
}

/// A row is final once written, except an assistant turn that is still
/// streaming: it has no `time.completed` and nothing after it yet.
fn settled(kind: &str, data: &Value, later: &[MessageMeta]) -> bool {
    kind != "assistant"
        || data["time"]["completed"].is_number()
        || data["finish"].is_string()
        || later.iter().any(|meta| meta.kind != "assistant")
}

/// Write through a temporary file and rename, unless the bytes are already
/// on disk (a restart re-derives identical files without touching stamps).
fn write_if_changed(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if fs::read(path).is_ok_and(|current| current == bytes) {
        return Ok(());
    }
    let temporary = path.with_extension("tmp");
    {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    fs::rename(&temporary, path)
}

fn remove_session_dir(root: &Path, dir: &Path) {
    if dir.starts_with(root) && dir != root {
        let _ = fs::remove_dir_all(dir);
        if let Some(parent) = dir.parent()
            && parent != root
        {
            let _ = fs::remove_dir(parent);
        }
    }
}
