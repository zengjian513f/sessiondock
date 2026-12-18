//! Read-only Agy catalog and complete transcript projection. The binary
//! conversation databases remain native; this mirror is never a resume copy.
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    time::Duration,
};

mod projection;
pub(crate) mod steps;

pub const FORMAT: &str = "sessiondock-agy-mirror";
pub const SUMMARY_FILE: &str = "summary.json";
pub const MESSAGES_FILE: &str = "messages.jsonl";
/// Fixed buffer for comparing an existing mirror file with the new snapshot.
/// This is not a file-size limit; comparison reads through EOF.
const COMPARE_CHUNK: usize = 8 * 1024;
pub fn transcript_warning(summary: &Value, has_history: bool) -> Option<&'static str> {
    if !has_history && summary["session"]["step_count"].as_u64() == Some(0) {
        return None;
    }
    (summary["transcript_missing"] == true).then_some(if has_history {
        "未找到 Agy 的完整正文文件；保留上次读取的历史。正文文件可读取后会自动更新。"
    } else {
        "仅找到 Agy 的会话索引，未找到完整正文文件，也没有已缓存的历史，因此暂时无法显示消息。请在 Agy 中确认该会话是否仍可打开；正文文件可读取后会自动显示。"
    })
}

/// Strip only Agy's outer user envelope, preserving the user's own text.
pub(crate) fn user_text(text: &str) -> String {
    user_envelope(text).map_or_else(|| text.to_owned(), |(body, _)| body.to_owned())
}

/// The native body and its trailing injections, never tags inside user text.
pub(super) fn user_envelope(text: &str) -> Option<(&str, &str)> {
    text.strip_prefix("<USER_REQUEST>\n")
        .and_then(|body| body.rsplit_once("\n</USER_REQUEST>"))
        .filter(|(_, tail)| {
            tail.is_empty()
                || tail.starts_with("\n<ADDITIONAL_METADATA>")
                || tail.starts_with("\n<USER_SETTINGS_CHANGE>")
        })
}

/// The CLI's model notice outside the user's request, never quoted/tool text.
fn user_model(text: &str) -> Option<String> {
    let (_, tail) = user_envelope(text)?;
    super::providers::envelopes::fields(tail)?
        .into_iter()
        .filter(|(tag, _)| *tag == "USER_SETTINGS_CHANGE")
        .filter_map(|(_, body)| {
            let change = body
                .trim()
                .strip_prefix("The user changed setting `Model Selection` from ")?;
            let (_, next) = change.split_once(" to ")?;
            let (model, _) = next.split_once(". No need to comment on this change")?;
            (!model.is_empty() && model != "None").then(|| model.to_owned())
        })
        .next_back()
}

const SYSTEM_INTRO: &str = "The following is a <SYSTEM_MESSAGE> not actually sent by the user. It is provided by the system as important information to pay attention to.\n\n";
const ACTIVITY_PROJECTION: u64 = 10;

#[derive(Clone, PartialEq, serde::Deserialize, serde::Serialize)]
pub(crate) struct TranscriptModel {
    pub id: String,
    pub created: Option<i64>,
    pub step_index: Option<u64>,
}

pub(crate) fn record_model(record: &Value) -> Option<TranscriptModel> {
    if record["status"] != "DONE" {
        return None;
    }
    let content = record["content"].as_str()?;
    let id = match record["type"].as_str()? {
        "USER_INPUT" => user_model(content)?,
        "SYSTEM_MESSAGE" if record["source"] == "SYSTEM" => {
            let message = super::providers::envelopes::whole(
                content.strip_prefix(SYSTEM_INTRO)?,
                "SYSTEM_MESSAGE",
            )?;
            let id = message
                .trim()
                .strip_prefix("You switched to the model ")?
                .strip_suffix(". Continue coordinating the swarm from where you left off.")?;
            if id.is_empty() || id.chars().any(char::is_whitespace) {
                return None;
            }
            id.to_owned()
        }
        _ => return None,
    };
    Some(TranscriptModel {
        id,
        created: steps::record_created_second(record),
        step_index: record["step_index"].as_u64(),
    })
}

/// Latest complete native model notice; a partial line is not yet evidence.
pub(crate) fn transcript_model(bytes: &[u8]) -> Option<TranscriptModel> {
    bytes
        .split_inclusive(|byte| *byte == b'\n')
        .rev()
        .filter(|line| line.ends_with(b"\n"))
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .find_map(|record| record_model(&record))
}

/// Agy's exact system injection envelope; ordinary user/code tags are never
/// passed here. Unrecognized or incomplete layouts stay verbatim.
pub(crate) fn system_message(text: &str) -> (String, Value) {
    let wrapped = text.strip_prefix(SYSTEM_INTRO).unwrap_or(text);
    let body = super::providers::envelopes::whole(wrapped, "SYSTEM_MESSAGE")
        .map(str::trim)
        .unwrap_or(text);
    let header = body
        .strip_prefix("[Message] timestamp=")
        .and_then(|rest| rest.split_once(" sender="))
        .and_then(|(timestamp, rest)| {
            rest.split_once(" priority=")
                .map(|(sender, rest)| (timestamp, sender, rest))
        })
        .and_then(|(timestamp, sender, rest)| {
            rest.split_once(" content=")
                .map(|(priority, content)| (timestamp, sender, priority, content))
        });
    match header {
        Some((timestamp, sender, priority, content)) => (
            content.to_owned(),
            json!({
                "native_type":"SYSTEM_MESSAGE", "counted":false, "system_timestamp":timestamp,
                "system_sender":sender, "system_priority":priority,
            }),
        ),
        None => (
            body.to_owned(),
            json!({"native_type":"SYSTEM_MESSAGE", "counted":false}),
        ),
    }
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub(crate) struct BackgroundTimer {
    #[serde(default)]
    task: String,
    delay: String,
    prompt: String,
    created_at: Option<String>,
}

fn task_header<'a>(text: &'a str, id: &str) -> Option<std::str::Lines<'a>> {
    let mut lines = text.lines();
    let header = lines.find(|line| !line.starts_with("Created At: "))?;
    (header.strip_prefix("Tool is running as a background task with task id: ") == Some(id))
        .then_some(lines)
}

fn command_log(mut lines: std::str::Lines<'_>, index: u64, transcript: &Path) -> Option<Value> {
    let description = lines.next()?.strip_prefix("Task Description: ")?;
    if description.starts_with("Timer: ") {
        return None;
    }
    let task = format!("task-{index}");
    let expected = transcript
        .parent()?
        .parent()?
        .join("tasks")
        .join(format!("{task}.log"));
    let uri = lines
        .take_while(|line| *line != "Log output:")
        .filter_map(|line| line.strip_prefix("Task logs are available at: "))
        .find(|uri| {
            uri.starts_with("file://")
                && crate::files::clean_ref(uri).is_ok_and(|path| Path::new(&path) == expected)
        })?;
    Some(json!({"task":task,"ref":uri}))
}

pub(super) fn record_command_log(record: &Value, summary: &Value) -> Option<Value> {
    if record["status"] != "RUNNING" || record["type"] != "GENERIC" {
        return None;
    }
    let index = record["step_index"].as_u64()?;
    let sid = summary["session"]["id"].as_str()?;
    let lines = task_header(record["content"].as_str()?, &format!("{sid}/task-{index}"))?;
    command_log(
        lines,
        index,
        Path::new(summary["native_transcript"].as_str()?),
    )
}

/// The catalog can be IDLE while a background command or schedule still owns
/// work. Native task steps remain RUNNING even after their completion notice;
/// reconcile by task identity, including timers whose notice is just a prompt.
fn project_transcript_summary(
    session: &mut Value,
    sid: &str,
    transcript: &Path,
    bytes: &[u8],
    refresh_model: bool,
) {
    let mut summary = TranscriptSummary::default();
    summary.extend(sid, transcript, bytes, refresh_model);
    summary.apply(session, refresh_model);
}

#[derive(Default)]
struct TranscriptSummary {
    tasks: BTreeMap<String, (Option<BackgroundTimer>, Option<Value>)>,
    cancellations: BTreeSet<String>,
    latest: Option<chrono::DateTime<chrono::FixedOffset>>,
    model: Option<TranscriptModel>,
    created: Option<Value>,
    seen_line: bool,
}

impl TranscriptSummary {
    fn extend(&mut self, sid: &str, transcript: &Path, bytes: &[u8], refresh_model: bool) {
        for line in bytes
            .split_inclusive(|byte| *byte == b'\n')
            .filter(|line| line.ends_with(b"\n"))
        {
            let first = !std::mem::replace(&mut self.seen_line, true);
            let Ok(record) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            if refresh_model {
                if first {
                    self.created = record.get("created_at").cloned();
                }
                if let Some(name) = record_model(&record) {
                    self.model = Some(name);
                }
            }
            if record["step_index"].is_i64() && !zero_time(&record["created_at"]) {
                let created = record["created_at"]
                    .as_str()
                    .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok());
                self.latest = self.latest.max(created);
            }
            let text = record["content"].as_str().unwrap_or_default();
            if matches!(
                record["type"].as_str(),
                Some("PLANNER_RESPONSE" | "USER_INPUT")
            ) {
                self.cancellations.clear();
                if record["type"] == "PLANNER_RESPONSE" {
                    for call in record["tool_calls"].as_array().into_iter().flatten() {
                        if call["name"] == "manage_task"
                            && call["args"]["Action"] == "kill"
                            && let Some(id) = call["args"]["TaskId"].as_str()
                        {
                            self.cancellations.insert(id.to_owned());
                        }
                    }
                }
            }
            if record["type"] == "GENERIC" {
                // manage_task returns a separate DONE step, not a task-sender notice
                // or an update to the original RUNNING step. Require its native
                // result and matching kill request, never quoted output or intent alone.
                if record["status"] == "DONE" {
                    let body = text
                        .lines()
                        .skip_while(|line| {
                            line.starts_with("Created At: ") || line.starts_with("Completed At: ")
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    if let Some(id) = body
                        .strip_prefix("Task \"")
                        .and_then(|v| v.strip_suffix("\" cancelled."))
                        && self.cancellations.remove(id)
                    {
                        self.tasks.remove(id);
                    }
                }
                let Some(index) = record["step_index"].as_u64() else {
                    continue;
                };
                let id = format!("{sid}/task-{index}");
                // Only the native task header, before arbitrary command/log text.
                if record["status"] == "RUNNING" {
                    let Some(mut lines) = task_header(text, &id) else {
                        continue;
                    };
                    let log = command_log(lines.clone(), index, transcript);
                    let task = format!("task-{index}");
                    let description = lines
                        .next()
                        .and_then(|line| line.strip_prefix("Task Description: "))
                        .map(|first| {
                            std::iter::once(first)
                                .chain(lines.take_while(|line| {
                                    *line != "Log output:"
                                        && !line.starts_with("Task logs are available at:")
                                }))
                                .collect::<Vec<_>>()
                                .join("\n")
                        });
                    let timer = description
                        .as_deref()
                        .and_then(|text| text.strip_prefix("Timer: "))
                        .and_then(|text| text.split_once(", Prompt: "))
                        .map(|(delay, prompt)| BackgroundTimer {
                            task: task.clone(),
                            delay: delay.to_owned(),
                            prompt: prompt.trim().to_owned(),
                            created_at: record["created_at"].as_str().map(str::to_owned),
                        });
                    let command = timer.is_none().then(|| {
                    json!({
                        "task": task, "command": description, "ref": log.as_ref().map(|v| &v["ref"])
                    })
                });
                    self.tasks.insert(id, (timer, command));
                } else if matches!(record["status"].as_str(), Some("DONE" | "ERROR")) {
                    self.tasks.remove(&id);
                }
            } else if record["type"] == "SYSTEM_MESSAGE" && record["status"] == "DONE" {
                let (body, meta) = system_message(text);
                if let Some(sender) = meta["system_sender"].as_str() {
                    // A command also sends periodic progress notices with the same sender.
                    // Only its own completion header closes it. Timer wakeups carry the prompt.
                    let outcome = body
                        .lines()
                        .next()
                        .and_then(|line| line.strip_prefix("Task id \"")?.split_once("\" "));
                    if outcome.is_some_and(|(id, status)| {
                        id == sender
                            && matches!(
                                status,
                                "finished with result:" | "was canceled with result:"
                            )
                    }) || self
                        .tasks
                        .get(sender)
                        .is_some_and(|(timer, _)| timer.is_some())
                    {
                        self.tasks.remove(sender);
                    }
                    if sender == "system"
                        && body
                            == "[Notice] Native runtime restarted; background tasks have stopped."
                    {
                        self.tasks.clear();
                    }
                }
            }
        }
    }

    fn apply(&self, session: &mut Value, refresh_model: bool) {
        if refresh_model {
            if let Some(created) = &self.created {
                session["time_created"] = created.clone();
            }
            session["model"] = json!(self.model);
        }
        session["transcript_updated"] = json!(self.latest.map(|value| value.to_rfc3339()));
        session["background_tasks"] = json!(self.tasks.len());
        let timers: Vec<_> = self
            .tasks
            .values()
            .filter_map(|(timer, _)| timer.as_ref())
            .collect();
        let commands: Vec<_> = self
            .tasks
            .values()
            .filter_map(|(_, command)| command.as_ref())
            .collect();
        session["background_timers"] = json!(timers);
        session["background_logs"] = json!(
            commands
                .iter()
                .filter(|c| c["ref"].is_string())
                .map(|c| json!({"task": c["task"], "ref": c["ref"]}))
                .collect::<Vec<_>>()
        );
        session["background_commands"] = json!(commands);
    }
}

#[cfg(unix)]
type FileIdentity = (u64, u64);
#[cfg(not(unix))]
type FileIdentity = String;

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Stamp {
    size: u64,
    modified: Option<std::time::SystemTime>,
    identity: FileIdentity,
    #[cfg(unix)]
    #[serde(default)]
    changed: (i64, i64),
}

impl Stamp {
    fn of(metadata: &fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(unix)]
        let identity = (metadata.dev(), metadata.ino());
        #[cfg(not(unix))]
        let identity = format!("{:?}", metadata.created().ok());
        Self {
            size: metadata.len(),
            modified: metadata.modified().ok(),
            identity,
            #[cfg(unix)]
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }
}

fn stamp(path: &Path) -> io::Result<Stamp> {
    Ok(Stamp::of(&fs::metadata(path)?))
}

/// A successful native deletion remains authoritative when a stale native
/// summary reappears. These receipts never change native storage.
pub(crate) fn record_deleted(root: &Path, sid: &str) -> io::Result<()> {
    let directory = root.join("deleted");
    super::kiro::private_dir(&directory)?;
    publish(&directory.join(sid), sid.as_bytes(), false)
}

fn deleted_receipt(home: &Path, root: &Path, sid: &str) -> io::Result<bool> {
    let receipt = root.join("deleted").join(sid);
    match fs::read(&receipt) {
        Ok(bytes) if bytes == sid.as_bytes() => (),
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    }
    // A genuinely restored native session takes precedence over an old receipt.
    if home
        .join("conversations")
        .join(format!("{sid}.db"))
        .try_exists()?
        || home
            .join("brain")
            .join(sid)
            .join(".system_generated/logs/transcript_full.jsonl")
            .try_exists()?
        || home
            .join("brain")
            .join(sid)
            .join(".system_generated/logs/transcript.jsonl")
            .try_exists()?
    {
        fs::remove_file(receipt)?;
        return Ok(false);
    }
    Ok(true)
}

type Exports = BTreeMap<String, (Value, Option<Stamp>, PathBuf)>;

#[derive(Default)]
struct DeletedReceipts {
    cached: Option<(Option<Stamp>, BTreeSet<String>)>,
}

impl DeletedReceipts {
    fn refresh(&mut self, root: &Path) -> io::Result<()> {
        let directory = root.join("deleted");
        let current = match stamp(&directory) {
            Ok(stamp) => Some(stamp),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let recent = current
            .as_ref()
            .and_then(|s| s.modified)
            .is_some_and(
                |modified| match std::time::SystemTime::now().duration_since(modified) {
                    Ok(age) => age < Duration::from_millis(50),
                    Err(_) => true,
                },
            );
        if !recent
            && self
                .cached
                .as_ref()
                .is_some_and(|(saved, _)| *saved == current)
        {
            return Ok(());
        }
        let mut sids = BTreeSet::new();
        if current.is_some() {
            match fs::read_dir(&directory) {
                Ok(entries) => {
                    for entry in entries {
                        let entry = entry?;
                        if let Some(name) = entry.file_name().to_str() {
                            sids.insert(name.to_owned());
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
        }
        self.cached = Some((current, sids));
        Ok(())
    }

    fn contains(&mut self, home: &Path, root: &Path, sid: &str) -> io::Result<bool> {
        let listed = self
            .cached
            .as_ref()
            .is_some_and(|(_, sids)| sids.contains(sid));
        if !listed {
            return Ok(false);
        }
        let active = deleted_receipt(home, root, sid)?;
        if !active {
            self.cached = None;
        }
        Ok(active)
    }
}

fn catalog_session_matches(
    last_session: &Value,
    session: &Value,
    database_version: &Value,
) -> bool {
    let (Some(last_map), Some(cur_map)) = (last_session.as_object(), session.as_object()) else {
        return false;
    };
    let activity_projection = Value::from(ACTIVITY_PROJECTION);
    if last_map.get("native_database_version") != Some(database_version)
        || last_map.get("activity_projection") != Some(&activity_projection)
    {
        return false;
    }
    let expected_len = cur_map.len()
        + usize::from(!cur_map.contains_key("native_database_version"))
        + usize::from(!cur_map.contains_key("activity_projection"));
    last_map.len() == expected_len
        && cur_map
            .iter()
            .filter(|(key, _)| {
                key.as_str() != "native_database_version" && key.as_str() != "activity_projection"
            })
            .all(|(key, value)| last_map.get(key) == Some(value))
}

/// Tiered mirror polling cadence for cold historical sessions and mirror file
/// existence recovery. Hot/active/recent sessions continue polling every 1 s.
const AGY_COLD_POLL_STRIDE: usize = 30;
const AGY_HOT_RECENT_TOP: usize = 16;
const AGY_ALWAYS_FULL_LIMIT: usize = 32;
const AGY_HOT_WINDOW: Duration = Duration::from_secs(60);

fn is_active_status(session: &Value) -> bool {
    let status = session["status"].as_str().unwrap_or("");
    !status.is_empty()
        && !status.eq_ignore_ascii_case("IDLE")
        && !status.eq_ignore_ascii_case("DONE")
        && !status.eq_ignore_ascii_case("COMPLETED")
        && !status.eq_ignore_ascii_case("CONVERSATION_STATUS_IDLE")
        && !status.eq_ignore_ascii_case("CONVERSATION_STATUS_COMPLETED")
}

/// The background poller and confirmed transfers share a single projection
/// writer. A transfer must see the committed catalog before verifying its UIDs.
pub struct MirrorHandle(std::sync::Arc<std::sync::Mutex<Mirror>>);

impl MirrorHandle {
    pub fn sync(&self) -> io::Result<()> {
        let mut mirror = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let result = mirror.sync();
        if result.is_err() {
            mirror.connection = None;
            mirror.version = None;
        }
        result
    }
}

pub struct Mirror {
    home: PathBuf,
    transcript_home: Option<PathBuf>,
    root: PathBuf,
    connection: Option<Connection>,
    identity: Option<FileIdentity>,
    version: Option<i64>,
    sessions: BTreeMap<String, Value>,
    exported: Exports,
    projections: projection::Cache,
    deleted: DeletedReceipts,
    polls: u64,
    hot_until: BTreeMap<String, std::time::Instant>,
}

impl Mirror {
    pub fn new(home: PathBuf, root: PathBuf) -> Self {
        Self {
            home,
            transcript_home: None,
            root,
            connection: None,
            identity: None,
            version: None,
            sessions: BTreeMap::new(),
            exported: BTreeMap::new(),
            projections: projection::Cache::default(),
            deleted: DeletedReceipts::default(),
            polls: 0,
            hot_until: BTreeMap::new(),
        }
    }

    pub fn with_transcript_home(mut self, home: Option<PathBuf>) -> Self {
        self.transcript_home = home;
        self
    }

    pub fn spawn(self, stop: tokio_util::sync::CancellationToken) -> io::Result<MirrorHandle> {
        let shared = std::sync::Arc::new(std::sync::Mutex::new(self));
        let worker = MirrorHandle(shared.clone());
        std::thread::Builder::new()
            .name("sessiondock-agy-mirror".into())
            .spawn(move || {
                let mut last_error = None;
                while !stop.is_cancelled() {
                    match worker.sync() {
                        Ok(()) => last_error = None,
                        Err(error) => {
                            let message = error.to_string();
                            if last_error.as_ref() != Some(&message) {
                                crate::log::warn(
                                    "agy.mirror_failed",
                                    serde_json::json!({"error": message}),
                                );
                            }
                            last_error = Some(message);
                        }
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            })
            .map(|_| MirrorHandle(shared))
    }

    pub fn sync(&mut self) -> io::Result<()> {
        let database = self.home.join("conversation_summaries.db");
        let current = match stamp(&database) {
            Ok(current) => current,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.connection = None;
                self.version = None;
                self.identity = None;
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        if self.identity.as_ref() != Some(&current.identity) || self.connection.is_none() {
            self.connection = Some(
                Connection::open_with_flags(
                    &database,
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                )
                .map_err(db_error)?,
            );
            self.connection
                .as_ref()
                .unwrap()
                .busy_timeout(Duration::from_secs(1))
                .map_err(db_error)?;
            self.identity = Some(current.identity);
            self.version = None;
            self.exported.clear();
            self.projections = projection::Cache::default();
        }
        let connection = self.connection.as_mut().unwrap();
        // Sample before the snapshot, acknowledge only after every projection succeeds.
        let version: i64 = connection
            .query_row("PRAGMA data_version", [], |row| row.get(0))
            .map_err(db_error)?;
        let changed = self.version != Some(version);
        let fresh = if changed {
            let transaction = connection.transaction().map_err(db_error)?;
            let mut statement = transaction.prepare("SELECT conversation_id, title, last_modified_time, workspace_uris, parent_conversation_id, status, step_count, agent_name FROM conversation_summaries").map_err(db_error)?;
            let rows = statement
                .query_map([], |row| {
                    let id: String = row.get(0)?;
                    let workspaces: String = row.get(3)?;
                    let cwd = workspace_dir(&workspaces);
                    let updated: String = row.get(2)?;
                    Ok((
                        id.clone(),
                        json!({"id":id, "title":row.get::<_,String>(1)?,
                    "directory":cwd, "time_updated": timestamp(&updated),
                    "parent_id":row.get::<_,String>(4)?, "status":row.get::<_,String>(5)?,
                    "step_count":row.get::<_,i64>(6)?, "agent":row.get::<_,String>(7)?}),
                    ))
                })
                .map_err(db_error)?;
            let mut found = BTreeMap::new();
            for row in rows {
                let (id, value) = row.map_err(db_error)?;
                // Catalog IDs become one path component, never a native path supplied by a row.
                let mut components = Path::new(&id).components();
                if matches!(components.next(), Some(Component::Normal(_)))
                    && components.next().is_none()
                {
                    found.insert(id, value);
                }
            }
            drop(statement);
            transaction.commit().map_err(db_error)?;
            Some(found)
        } else {
            None
        };
        self.polls = self.polls.wrapping_add(1);
        let now_instant = std::time::Instant::now();
        self.hot_until.retain(|_, until| *until > now_instant);
        self.deleted.refresh(&self.root)?;
        let sessions = fresh.as_ref().unwrap_or(&self.sessions);
        // For small session sets (<= 32) or on catalog changes, check all
        // changed/active/recent sessions immediately; for large idle histories
        // check hot/active/top-16-recent sessions every 1 s and spread cold
        // historical sessions across a 30 s rotating window.
        let check_all = sessions.len() <= AGY_ALWAYS_FULL_LIMIT;
        let recovery_tick = self.polls.is_multiple_of(AGY_COLD_POLL_STRIDE as u64);
        let recent_top: BTreeSet<&str> = if check_all {
            BTreeSet::new()
        } else {
            let mut ranked: Vec<(&str, &str)> = sessions
                .iter()
                .map(|(sid, s)| (s["time_updated"].as_str().unwrap_or(""), sid.as_str()))
                .collect();
            ranked.sort_unstable_by(|a, b| b.cmp(a));
            ranked
                .into_iter()
                .take(AGY_HOT_RECENT_TOP)
                .map(|(_, sid)| sid)
                .collect()
        };
        let cold_bucket = (self.polls as usize) % AGY_COLD_POLL_STRIDE;
        let mut known = BTreeSet::new();
        for (slot, (sid, session)) in sessions.iter().enumerate() {
            if !self.deleted.contains(&self.home, &self.root, sid)? {
                let catalog_changed = changed && self.sessions.get(sid) != Some(session);
                let is_hot = check_all
                    || catalog_changed
                    || !self.exported.contains_key(sid)
                    || self.hot_until.contains_key(sid)
                    || is_active_status(session)
                    || recent_top.contains(sid.as_str())
                    || (slot % AGY_COLD_POLL_STRIDE == cold_bucket);
                if is_hot {
                    let verify_mirror_files =
                        recovery_tick || catalog_changed || !self.exported.contains_key(sid);
                    let updated = Self::export(
                        &self.home,
                        self.transcript_home.as_deref(),
                        &self.root,
                        &mut self.exported,
                        &mut self.projections,
                        sid,
                        session,
                        verify_mirror_files,
                    )?;
                    if updated || catalog_changed {
                        self.hot_until
                            .insert(sid.clone(), now_instant + AGY_HOT_WINDOW);
                    }
                }
                known.insert(sid.clone());
            }
        }
        if changed || known.len() != sessions.len() {
            // Only remove private projections marked as ours, including stale entries after restart.
            let folder = self.root.join("cli");
            if folder.is_dir() {
                for entry in fs::read_dir(&folder)? {
                    let entry = entry?;
                    if !entry.file_type()?.is_dir() {
                        continue;
                    }
                    let sid = entry.file_name().to_string_lossy().into_owned();
                    if !known.contains(&sid) {
                        let marker = fs::read(entry.path().join(SUMMARY_FILE))
                            .ok()
                            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
                        if marker
                            .as_ref()
                            .is_some_and(|value| value["format"] == FORMAT)
                        {
                            fs::remove_dir_all(entry.path())?;
                            self.exported.remove(&sid);
                            self.projections.remove(&sid);
                        }
                    }
                }
            }
            if let Some(fresh) = fresh {
                self.sessions = fresh;
            }
            self.version = Some(version);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn export(
        home: &Path,
        transcript_home: Option<&Path>,
        root: &Path,
        exported: &mut Exports,
        projections: &mut projection::Cache,
        sid: &str,
        session: &Value,
        verify_mirror_files: bool,
    ) -> io::Result<bool> {
        let database = home.join("conversations").join(format!("{sid}.db"));
        let database_stamps = projection::database_version(&database);
        let database_version = json!(database_stamps);
        let directory = root.join("cli").join(sid);
        let mut native = home
            .join("brain")
            .join(sid)
            .join(".system_generated/logs/transcript_full.jsonl");
        let mut current = match stamp(&native) {
            Ok(stamp) => Some(stamp),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        // Imported CLI catalog rows may keep their complete text in a separately
        // configured native store. Only read that SID's transcript; database and
        // lifecycle ownership remain under the CLI home.
        if current.is_none()
            && let Some(fallback) = transcript_home
        {
            let candidate = fallback
                .join("brain")
                .join(sid)
                .join(".system_generated/logs/transcript_full.jsonl");
            match stamp(&candidate) {
                Ok(version) => {
                    native = candidate;
                    current = Some(version);
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
        }
        let messages = directory.join(MESSAGES_FILE);
        let summary = directory.join(SUMMARY_FILE);
        let version_path = directory.join("mirror-version.json");
        // Restart reads only the small version, never unchanged bodies.
        if !exported.contains_key(sid)
            && let Ok(bytes) = fs::read(&version_path)
            && let Ok(saved) = serde_json::from_slice::<Value>(&bytes)
        {
            let version = saved
                .get("native_version")
                .cloned()
                .and_then(|value| serde_json::from_value::<Option<Stamp>>(value).ok());
            let mirror_version = saved
                .get("mirror_version")
                .cloned()
                .and_then(|value| serde_json::from_value::<Stamp>(value).ok());
            if saved["format"] == FORMAT
                && mirror_version == stamp(&messages).ok()
                && saved["native_path"] == json!(native)
                && let Some(version) = version
            {
                exported.insert(
                    sid.to_owned(),
                    (saved["catalog_session"].clone(), version, native.clone()),
                );
            }
        }
        let cached = exported.get(sid);
        if cached.is_some_and(|(last_session, last_stamp, last_path)| {
            catalog_session_matches(last_session, session, &database_version)
                && *last_stamp == current
                && *last_path == native
        }) && (!verify_mirror_files || (messages.is_file() && summary.is_file()))
        {
            return Ok(false);
        }
        super::kiro::private_dir(&directory)?;
        let mut cache_session = session.clone();
        cache_session["native_database_version"] = database_version.clone();
        // Recompute existing mirrors when the transcript projection changes.
        cache_session["activity_projection"] = json!(ACTIVITY_PROJECTION);
        let mut value = session.clone();
        let transcript_missing = current.is_none();
        let previous_bytes = fs::read(&summary).ok();
        let previous = previous_bytes
            .as_deref()
            .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok());
        // Agy init writes Go's zero time until the first input. It is not
        // conversation activity. Keep a stable native-file time in the private
        // projection until the catalog supplies a real activity timestamp.
        if zero_time(&value["time_updated"]) {
            if let Some(updated) = previous
                .as_ref()
                .map(|v| &v["session"]["time_updated"])
                .filter(|v| v.is_string() && !zero_time(v))
            {
                value["time_updated"] = updated.clone();
            } else if let Ok(modified) =
                fs::metadata(home.join("conversations").join(format!("{sid}.db")))
                    .and_then(|meta| meta.modified())
            {
                value["time_updated"] = chrono::DateTime::<chrono::Utc>::from(modified)
                    .to_rfc3339()
                    .into();
            }
        }
        value["time_created"] = previous
            .as_ref()
            .map(|v| v["session"]["time_created"].clone())
            .unwrap_or(Value::Null);
        value["model"] = previous
            .as_ref()
            .map(|v| v["session"]["model"].clone())
            .unwrap_or(Value::Null);
        for field in [
            "transcript_updated",
            "background_tasks",
            "background_timers",
            "background_logs",
            "background_commands",
        ] {
            value[field] = previous
                .as_ref()
                .map(|v| v["session"][field].clone())
                .unwrap_or(Value::Null);
        }
        let projection_changed = cached.is_none_or(|(last_session, _, _)| {
            last_session["activity_projection"] != cache_session["activity_projection"]
        });
        let transcript_changed = projection_changed
            || cached.is_none_or(|(last_session, last_stamp, last_path)| {
                last_session["native_database_version"] != database_version
                    || *last_stamp != current
                    || *last_path != native
            });
        if (current.is_some() && transcript_changed) || !messages.is_file() {
            let reused = if let Some(current) = current.as_ref() {
                projections.refresh(projection::Request {
                    sid,
                    database: &database,
                    database_stamps,
                    native: &native,
                    current,
                    messages: &messages,
                    session: &mut value,
                })?
            } else {
                projections.remove(sid);
                false
            };
            if !reused {
                let bytes = if current.is_some() {
                    project_transcript(&database, &fs::read(&native)?, true)
                } else {
                    Vec::new()
                };
                // Never acknowledge a concurrently replaced or appended transcript as this version.
                if current.is_some() && stamp(&native).ok() != current {
                    return Ok(false);
                }
                // created_at comes only from the first complete line. Empty, invalid
                // and later lines do not supply it. The exported prefix stops at the
                // last LF, so a trailing partial line stays out of the mirror.
                let complete = bytes
                    .iter()
                    .rposition(|byte| *byte == b'\n')
                    .map_or(0, |end| end + 1);
                project_transcript_summary(&mut value, sid, &native, &bytes[..complete], true);
                publish(&messages, &bytes[..complete], true)?;
            }
        }
        if (current.is_none() && projection_changed)
            || [
                "background_tasks",
                "background_timers",
                "background_logs",
                "background_commands",
            ]
            .iter()
            .any(|field| value[field].is_null())
        {
            let recorded_path = previous
                .as_ref()
                .and_then(|v| v["native_transcript"].as_str())
                .map(Path::new);
            project_transcript_summary(
                &mut value,
                sid,
                recorded_path.unwrap_or(&native),
                &fs::read(&messages)?,
                false,
            );
        }
        if value["time_created"].is_null() || zero_time(&value["time_created"]) {
            value["time_created"] = value["time_updated"].clone();
        }
        let bytes = serde_json::to_vec(&json!({"format":FORMAT,"session":value,
            "transcript_missing":transcript_missing,
            "native_database":home.join("conversations").join(format!("{sid}.db")),
            "native_transcript":native}))
        .map_err(io::Error::other)?;
        if previous_bytes.as_deref() != Some(bytes.as_slice()) || !summary.is_file() {
            write_atomic(&summary, &bytes)?;
        }
        write_atomic(
            &version_path,
            &serde_json::to_vec(&json!({
                "format":FORMAT,"catalog_session":cache_session,"native_version":current,"native_path":native,
                "mirror_version":stamp(&messages).ok()
            }))
            .map_err(io::Error::other)?,
        )?;
        exported.insert(sid.to_owned(), (cache_session, current, native));
        Ok(true)
    }
}

/// Native rewind truncates `steps` but leaves the diagnostic transcript append-only.
/// Keep the latest complete record belonging to each current native step.
/// A reused index can exist in SQLite before its replacement JSONL line.
pub(crate) fn active_transcript(database: &Path, bytes: &[u8]) -> Vec<u8> {
    project_transcript(database, bytes, false)
}

fn project_transcript(database: &Path, bytes: &[u8], annotate_tools: bool) -> Vec<u8> {
    let Ok(tools_conn) = steps::ToolRows::open(database) else {
        return bytes.to_vec();
    };
    let Ok(current) = tools_conn.current_steps() else {
        return bytes.to_vec();
    };
    if current.is_empty() {
        return Vec::new();
    }
    let mut steps = BTreeMap::new();
    let mut other = Vec::new();
    let mut inputs = steps::InputRevisions::default();
    let tools = annotate_tools.then_some(&tools_conn);
    for line in bytes
        .split_inclusive(|byte| *byte == b'\n')
        .filter(|line| line.ends_with(b"\n"))
    {
        let Ok(mut record) = serde_json::from_slice::<Value>(line) else {
            other.push(line);
            continue;
        };
        let Some(index) = record["step_index"].as_i64() else {
            other.push(line);
            continue;
        };
        let Some(&native) = current.get(&index) else {
            continue;
        };
        let logged = steps::record_created_second(&record);
        if record["type"] == "USER_INPUT"
            && let Some(logged) = logged
        {
            inputs.observe(index, logged);
        }
        if native
            .zip(logged)
            .is_none_or(|(native, logged)| native == logged)
        {
            let mut line = Cow::Borrowed(line);
            if let Some(tools) = &tools
                && tools.annotate(index, logged, &mut record)
            {
                let mut annotated = serde_json::to_vec(&record).expect("JSON value");
                annotated.push(b'\n');
                line = Cow::Owned(annotated);
            }
            steps.insert(index, (line, logged));
        }
    }
    // Replacing a user step establishes a new turn even when SQLite still
    // contains old later rows. Their timestamps belong to the abandoned turn.
    let rewinds = inputs.rewinds(|index, created| current.get(&index) == Some(&Some(created)));
    let mut active = Vec::new();
    for (index, (line, created)) in steps {
        let boundary = rewinds.range(..=index).next_back().map(|(_, &time)| time);
        if created
            .zip(boundary)
            .is_none_or(|(created, boundary)| created >= boundary)
        {
            active.extend_from_slice(&line);
        }
    }
    active.extend(other.into_iter().flatten());
    active
}

fn db_error(error: rusqlite::Error) -> io::Error {
    io::Error::other(error)
}
fn zero_time(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|time| time.starts_with("0001-01-01T00:00:00"))
}
fn timestamp(text: &str) -> String {
    chrono::DateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f%:z")
        .map(|time| time.to_rfc3339())
        .unwrap_or_else(|_| text.to_owned())
}
struct Existing {
    /// Matched byte count. This is the whole previous file only when `prefix` is set.
    length: usize,
    /// Every byte of the previous file occurs at the start of `bytes`.
    prefix: bool,
    version: Option<Stamp>,
}

/// Read `path` through a fixed buffer and compare it with `bytes` one chunk at a time.
/// The previous file is not retained. A read continues to EOF so a late IO error
/// still fails the publish. A missing file is not handled here.
fn compare_existing(path: &Path, bytes: &[u8]) -> io::Result<Existing> {
    let mut file = fs::File::open(path)?;
    let before = file.metadata().ok().as_ref().map(Stamp::of);
    let mut buffer = [0u8; COMPARE_CHUNK];
    let mut length = 0usize;
    let mut prefix = true;
    loop {
        let read = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if !prefix {
            continue;
        }
        if bytes[length..].starts_with(&buffer[..read]) {
            length += read;
        } else {
            prefix = false;
        }
    }
    let version =
        before.filter(|before| checked_stamp(path, &file, length as u64).as_ref() == Some(before));
    Ok(Existing {
        length,
        prefix,
        version,
    })
}

pub(super) fn publish(path: &Path, bytes: &[u8], append: bool) -> io::Result<()> {
    publish_version(path, bytes, append).map(drop)
}

fn checked_stamp(path: &Path, file: &fs::File, len: u64) -> Option<Stamp> {
    let version = Stamp::of(&file.metadata().ok()?);
    (version.size == len && stamp(path).ok().as_ref() == Some(&version)).then_some(version)
}

fn publish_version(path: &Path, bytes: &[u8], append: bool) -> io::Result<Option<Stamp>> {
    // Identical bytes keep the inode and mtime. Append mode writes only the
    // suffix when the old file is a byte-for-byte prefix. Same-length edits,
    // rollbacks and a missing file replace the path atomically.
    let existing = match compare_existing(path, bytes) {
        Ok(existing) => existing,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Existing {
            length: 0,
            prefix: true,
            version: None,
        },
        Err(error) => return Err(error),
    };
    if existing.prefix && existing.length == bytes.len() && path.is_file() {
        return Ok(existing.version);
    }
    if append && path.is_file() && existing.prefix {
        let mut file = fs::OpenOptions::new().append(true).open(path)?;
        let opened = file.metadata().ok().as_ref().map(Stamp::of);
        file.write_all(&bytes[existing.length..])?;
        return Ok(existing.version.and_then(|version| {
            (opened.as_ref() == Some(&version))
                .then(|| checked_stamp(path, &file, bytes.len() as u64))
                .flatten()
        }));
    }
    write_atomic_version(path, bytes)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic_version(path, bytes).map(drop)
}

fn write_atomic_version(path: &Path, bytes: &[u8]) -> io::Result<Option<Stamp>> {
    let temporary = path.with_extension("tmp");
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary)?;
    file.write_all(bytes)?;
    fs::rename(&temporary, path)?;
    Ok(checked_stamp(path, &file, bytes.len() as u64))
}

pub(crate) fn workspace_dir(workspaces: &str) -> String {
    serde_json::from_str::<Value>(workspaces)
        .unwrap_or(Value::Null)
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find_map(file_uri)
        .unwrap_or_default()
}

pub(crate) fn file_uri(uri: &str) -> Option<String> {
    let path = uri
        .strip_prefix("file://localhost/")
        .map(|path| format!("/{path}"))
        .or_else(|| uri.strip_prefix("file:///").map(|path| format!("/{path}")))?;
    let path = super::index::summary::unquote(&path);
    #[cfg(windows)]
    let path = if path.as_bytes().get(2) == Some(&b':') {
        path[1..].to_owned()
    } else {
        path
    };
    Some(path)
}
