//! Bounded per-file row summaries.
//!
//! One native file is summarized from exactly two bounded reads — the first
//! [`HEAD_BYTES`] (at most [`CLAUDE_HEAD_LINES`] / [`CODEX_HEAD_LINES`]
//! newline-separated pieces) and the last [`TAIL_BYTES`] (complete records
//! only; a partial first line is dropped) — the same
//! head and tail regions. Every derived field follows
//! the corresponding `list_sessions` rule of the reference adapter; the
//! helpers in this module reproduce the string primitives those rules
//! depend on (`_norm_ts`, `_iso`, `_clip`, `_title_from_text`, `_is_injected`,
//! `_claude_bash_input`, `_claude_bash_output`, `_flatten_content`).
//!
//! Nothing here opens files: `summarize` is a pure function of the bytes the
//! index read, so each derivation is unit-testable without I/O.

pub(crate) mod agy;
pub(super) mod claude;
pub(crate) mod codebuddy;
pub(super) mod codex;
pub(crate) mod droid;
pub(super) mod grok;
pub mod kiro;
pub(crate) mod omp;
pub(crate) mod opencode;

use std::path::Path;
use std::sync::Arc;

use serde_json::Value;

use super::Stamp;
use crate::sessions::SessionError;
use crate::sessions::providers::Skipped;
pub(crate) use crate::sessions::scope::declared_identity as native_identity;
pub use crate::sessions::text::{
    claude_bash_input, claude_bash_output_matches, clip, flatten_text, is_codex_protocol_injection,
    is_injected, iso_seconds, norm_ts, py_str, py_strip, text_if_truthy, title_from_text, truthy,
    unquote,
};

/// `<project>/<sid>/subagents/agent-<id>.jsonl` → `<id>`.
fn sidecar_agent_id(path: &Path) -> Option<&str> {
    if path.parent()?.file_name()? != "subagents" {
        return None;
    }
    path.file_stem()?.to_str()?.strip_prefix("agent-")
}

/// The main transcript a sidecar belongs to, matched by path in the index.
pub(super) fn owner_path(path: &Path) -> Option<std::path::PathBuf> {
    sidecar_agent_id(path)?;
    let session_directory = path.parent()?.parent()?;
    let stem = session_directory.file_name()?.to_str()?;
    Some(session_directory.parent()?.join(format!("{stem}.jsonl")))
}

/// `<project>/<stem>/<agent>.jsonl` -> `<project>/<stem>.jsonl`.
pub(super) fn omp_owner_path(path: &Path) -> Option<std::path::PathBuf> {
    let session_directory = path.parent()?;
    let stem = session_directory.file_name()?.to_str()?;
    Some(session_directory.parent()?.join(format!("{stem}.jsonl")))
}

/// The metadata head read never exceeds this.
pub const HEAD_BYTES: u64 = 96 * 1024;
/// Rename/custom-title records are appended at the end.
pub const TAIL_BYTES: u64 = 512 * 1024;
/// Claude reads 40 pieces.
pub const CLAUDE_HEAD_LINES: usize = 40;
/// Codex reads 120 pieces.
pub const CODEX_HEAD_LINES: usize = 120;
/// A Claude sidecar's created time comes
/// from its first 8 pieces.
pub const CLAUDE_AGENT_CREATED_LINES: usize = 8;
/// The bytes the index read from one data file, plus the stamp of the file
/// version those bytes belong to.
#[derive(Clone, Copy)]
pub struct DataFile<'a> {
    /// First `min(size, HEAD_BYTES)` bytes.
    pub head: &'a [u8],
    /// Bytes `[tail_start, size)`; equals the whole file when it fits.
    pub tail: &'a [u8],
    pub tail_start: u64,
    pub stamp: Stamp,
}

/// A sidecar (`agent-*.meta.json`, `summary.json`) as read by the index.
pub enum SidecarBytes<'a> {
    Bytes {
        bytes: &'a [u8],
        stamp: Stamp,
    },
    /// Present but unreadable or over budget; the row says why.
    Failed {
        stamp: Option<Stamp>,
        reason: String,
    },
}

pub struct Input<'a> {
    pub source: &'static str,
    /// Display path: the JSONL file (Claude/Codex) or the session directory (Grok).
    pub path: &'a Path,
    /// Agent file identity provided by the discovery walk.
    pub agent_id: Option<&'a str>,
    /// Absent only for a Grok session whose `chat_history.jsonl` does not exist.
    pub data: Option<DataFile<'a>>,
    pub sidecar: Option<SidecarBytes<'a>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexMeta {
    /// The fallback title came from a real user input, rather than a filename.
    pub has_user_title: bool,
    /// Ordinal of the first native session_meta (rollout generation boundary).
    pub start_ordinal: Option<u64>,
    /// A `session_meta` header was seen (today's rows carry
    /// `forked_from_id`/`history_base` only then).
    pub has_meta: bool,
    /// `forked_from_id` as text, empty when absent.
    pub forked_from_id: String,
    /// `history_base` when it is an object, otherwise `null`.
    pub history_base: Value,
    /// Subagent rollouts only: `parent_thread_id` / spawn parent / fork parent.
    pub parent_thread_id: String,
}

/// Agent labels for Claude sidecar files and Codex subagent rollouts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentMeta {
    pub id: String,
    /// Mirrored native parent SID (Agy); other providers use their own provenance.
    pub parent_sid: Option<String>,
    pub title: String,
    pub kind: String,
    /// The agent's last turn is not closed:
    /// Claude — the last user/assistant record is not
    /// an assistant `end_turn`; Codex — the last turn-boundary `event_msg` is
    /// `task_started`/`turn_started`. Both sources also reconcile the
    /// owner's explicit stop evidence (`agent_stops`).
    pub open_turn: bool,
    /// Codex's latest turn boundary, unaffected by settings/token records.
    pub turn_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrokMeta {
    pub unified: bool,
    pub chat_exists: bool,
}

/// Everything a session-list row, the ownership graph and the native catalog
/// need from one file. A few hundred bytes; never a message object.
#[derive(Clone, Debug)]
pub struct RowSummary {
    pub sid: String,
    pub title: String,
    pub cwd: String,
    pub created: String,
    pub updated: String,
    pub size: u64,
    pub model: Value,
    pub branch: Value,
    /// Logical fork lineage for providers with self-contained histories.
    pub forked_from_id: Option<String>,
    pub codex: Option<CodexMeta>,
    pub agent: Option<AgentMeta>,
    pub grok: Option<GrokMeta>,
    /// Claude main transcripts: the last tail `continued-in` record's
    /// `continuedInSessionId`; the graph turns
    /// it into the row's `continued_in` uid when that sid is indexed.
    pub continued_in_sid: Option<String>,
    /// Native session identity from the records seen (scope rules of
    /// `sessions::scope::native_identity` applied to head + tail).
    pub native_id: Result<String, SessionError>,
    pub declared_ids: Vec<String>,
    /// A hard failure visible in the head/tail; the row is `supported:false`
    /// and `migration_warnings == [reason]`.
    pub unsupported: Option<String>,
    /// Non-fatal notes (unknown record kinds skipped, batch-33 wording).
    pub warnings: Vec<String>,
    /// Offset after the last LF of the data file when the tail showed it.
    pub committed: Option<u64>,
    /// `rs-m2-1` physical head hash of the committed prefix (the `head`
    /// field of a message cursor), when `committed` is known.
    pub cursor_head: Option<String>,
    /// Claude/Codex main transcripts: the state of the latest turn as the
    /// tail shows it (`working`/`waiting`/`idle`/`aborted`/`failed`, the
    /// conversation's status vocabulary); `None` when the tail decides
    /// nothing or the source has no rule (docs/read-model.md).
    pub turn: Option<&'static str>,
    /// Claude main transcripts: background tasks (Monitor watches and
    /// backgrounded Bash commands) the tail shows started and not yet
    /// ended; the main turn waits on them (docs/read-model.md).
    pub background: usize,
    pub(crate) background_timers: Vec<Value>,
    pub(crate) background_commands: Vec<Value>,
}

impl RowSummary {
    pub(super) fn base(
        sid: String,
        title: String,
        cwd: String,
        created: String,
        updated: String,
        data: Option<&DataFile<'_>>,
        sidecar_stamp: Option<Stamp>,
    ) -> Self {
        let committed = data.and_then(committed_end);
        Self {
            sid,
            title,
            cwd,
            created,
            updated,
            size: data.map_or(0, |d| d.stamp.size) + sidecar_stamp.map_or(0, |s| s.size),
            model: Value::Null,
            branch: Value::Null,
            forked_from_id: None,
            codex: None,
            agent: None,
            grok: None,
            continued_in_sid: None,
            native_id: Err(SessionError::new(
                501,
                "原生记录缺少明确会话 ID，不能用文件名或显示名称推断",
            )),
            declared_ids: Vec::new(),
            unsupported: None,
            warnings: Vec::new(),
            committed,
            cursor_head: committed.and_then(|end| data.and_then(|d| cursor_head(d, end))),
            background: 0,
            background_timers: Vec::new(),
            background_commands: Vec::new(),
            turn: None,
        }
    }

    fn blank(sid: String, title: String, cwd: String, at: String) -> Self {
        Self::base(sid, title, cwd, at.clone(), at, None, None)
    }

    pub(super) fn unreadable(stem: &str, agent: Option<AgentMeta>) -> Self {
        let prefix: String = stem.chars().take(8).collect();
        let mut row = Self::blank(
            stem.to_owned(),
            clip(&format!("(无标题) {prefix}"), 110),
            "(未知)".to_owned(),
            iso_seconds(0),
        );
        row.agent = agent;
        row.unsupported = Some("会话文件暂时不可读取".to_owned());
        row
    }

    pub fn supported(&self) -> bool {
        self.unsupported.is_none()
    }

    /// Public `migration_warnings`: the hard reason alone, or the notes.
    pub fn migration_warnings(&self) -> Vec<String> {
        match &self.unsupported {
            Some(reason) => vec![reason.clone()],
            None => self.warnings.clone(),
        }
    }
}

pub(super) fn decode_sidecar_json(
    sidecar: &Option<SidecarBytes<'_>>,
    missing_err: &str,
    invalid_json_err: &str,
    validate: impl FnOnce(&Value) -> Result<(), String>,
) -> (Value, Option<Stamp>, Option<String>) {
    match sidecar {
        Some(SidecarBytes::Bytes { bytes, stamp }) => {
            match serde_json::from_slice::<Value>(bytes) {
                Ok(value) => {
                    let err = validate(&value).err();
                    (value, Some(*stamp), err)
                }
                Err(_) => (Value::Null, Some(*stamp), Some(invalid_json_err.to_owned())),
            }
        }
        Some(SidecarBytes::Failed { stamp, reason }) => (Value::Null, *stamp, Some(reason.clone())),
        None => (Value::Null, None, Some(missing_err.to_owned())),
    }
}

pub(super) fn fallback_iso(data: Option<&DataFile<'_>>, sidecar_stamp: Option<Stamp>) -> String {
    let mtime_ns = data
        .map(|d| d.stamp.mtime_ns)
        .or(sidecar_stamp.map(|s| s.mtime_ns))
        .unwrap_or(0);
    iso_seconds(mtime_ns)
}

pub(super) fn declared_single_id(
    ok: bool,
    id: Option<&Value>,
) -> (Result<String, SessionError>, Vec<String>) {
    if ok {
        native_identity(id.into_iter())
    } else {
        native_identity(std::iter::empty::<&Value>())
    }
}

pub(super) struct MirrorSpec {
    pub source: &'static str,
    pub format: &'static str,
    pub untitled: &'static str,
    pub missing_err: &'static str,
    pub invalid_err: &'static str,
    pub format_err: &'static str,
}

pub(super) fn summarize_mirror(
    input: &Input<'_>,
    spec: &MirrorSpec,
    extra_updated: impl FnOnce(&Value) -> Option<String>,
    user_title: impl FnOnce(&Records) -> Option<String>,
) -> (RowSummary, Value, Records) {
    let directory = input
        .path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (info, summary_stamp, hard_error) = decode_sidecar_json(
        &input.sidecar,
        spec.missing_err,
        spec.invalid_err,
        |value| {
            (value["format"] == spec.format)
                .then_some(())
                .ok_or_else(|| spec.format_err.to_owned())
        },
    );
    let session = &info["session"];
    let sid = text_if_truthy(&session["id"]).unwrap_or(directory);
    let records = match &input.data {
        Some(data) => Records::parse(data, CLAUDE_HEAD_LINES),
        None => Records::empty(),
    };
    let title = text_if_truthy(&session["title"])
        .filter(|title| !title.trim().is_empty())
        .or_else(|| user_title(&records))
        .unwrap_or_else(|| spec.untitled.to_owned());
    let fallback = fallback_iso(input.data.as_ref(), summary_stamp);
    let created = norm_ts(&session["time_created"]).unwrap_or_else(|| fallback.clone());
    let updated = norm_ts(&session["time_updated"])
        .max(extra_updated(session))
        .unwrap_or(fallback);
    let warnings = if hard_error.is_some() {
        Vec::new()
    } else {
        skipped_warnings(spec.source, &records)
    };
    let (native_id, declared_ids) = declared_single_id(hard_error.is_none(), session.get("id"));
    let mut row = RowSummary::base(
        sid,
        clip(title.trim(), 110),
        text_if_truthy(&session["directory"]).unwrap_or_default(),
        created,
        updated,
        input.data.as_ref(),
        summary_stamp,
    );
    row.model = session["model"]["id"].clone();
    row.branch = session["agent"].clone();
    row.native_id = native_id;
    row.declared_ids = declared_ids;
    row.unsupported = hard_error;
    row.warnings = warnings;
    (row, info, records)
}

/// Summarize one candidate from the bytes the index read.
pub fn summarize(input: &Input<'_>) -> RowSummary {
    match input.source {
        "claude" => claude::summarize(input),
        "codex" => codex::summarize(input),
        "opencode" => opencode::summarize(input),
        "agy" => agy::summarize(input),
        "kiro" => kiro::summarize(input),
        "codebuddy" => codebuddy::summarize(input),
        "droid" => droid::summarize(input),
        "omp" => omp::summarize(input),
        _ => grok::summarize(input),
    }
}

// ---------------------------------------------------------------------------
// Head/tail record parsing (head / tail regions).
// ---------------------------------------------------------------------------

/// One complete JSON object record with its physical start offset.
pub struct Record {
    pub start: u64,
    /// Newline-separated piece index inside its region (line limits
    /// count pieces, blank ones included).
    pub line: usize,
    pub value: Arc<Value>,
}

#[derive(Default)]
pub struct Region {
    pub records: Vec<Record>,
    /// Start offsets of complete lines that are not valid JSON objects.
    pub corrupt: Vec<u64>,
}

/// The first `limit` newline-separated pieces of the
/// head blob. Blank pieces count toward the limit but produce nothing; an
/// unterminated final piece (cut at `HEAD_BYTES` or still being appended) is
/// never decoded.
pub fn parse_head(blob: &[u8], limit: usize) -> Region {
    let mut region = Region::default();
    for (index, line) in split_lines(blob, 0).enumerate() {
        if index >= limit {
            break;
        }
        decode_line(&line, index, &mut region);
    }
    region
}

/// Every complete line of the tail blob; when the tail
/// starts inside the file its first piece is a partial record and dropped.
fn parse_tail(blob: &[u8], tail_start: u64, head: &Region) -> Region {
    let mut region = Region::default();
    let mut head_record = 0usize;
    let mut head_corrupt = 0usize;
    for (index, line) in split_lines(blob, tail_start).enumerate() {
        if index == 0 && tail_start > 0 {
            continue;
        }
        if !line.terminated {
            continue;
        }
        let trimmed = line.bytes.trim_ascii();
        if trimmed.is_empty() {
            continue;
        }
        while head_record < head.records.len() && head.records[head_record].start < line.start {
            head_record += 1;
        }
        if head_record < head.records.len() && head.records[head_record].start == line.start {
            region.records.push(Record {
                start: line.start,
                line: index,
                value: Arc::clone(&head.records[head_record].value),
            });
            continue;
        }
        while head_corrupt < head.corrupt.len() && head.corrupt[head_corrupt] < line.start {
            head_corrupt += 1;
        }
        if head_corrupt < head.corrupt.len() && head.corrupt[head_corrupt] == line.start {
            region.corrupt.push(line.start);
            continue;
        }
        decode_trimmed(trimmed, line.start, index, &mut region);
    }
    region
}

struct Line<'a> {
    start: u64,
    bytes: &'a [u8],
    terminated: bool,
}

fn split_lines(blob: &[u8], base: u64) -> impl Iterator<Item = Line<'_>> {
    let mut offset = 0usize;
    let mut done = false;
    std::iter::from_fn(move || {
        if done {
            return None;
        }
        let rest = &blob[offset..];
        let start = base + offset as u64;
        match memchr::memchr(b'\n', rest) {
            Some(position) => {
                offset += position + 1;
                Some(Line {
                    start,
                    bytes: &rest[..position],
                    terminated: true,
                })
            }
            None => {
                done = true;
                Some(Line {
                    start,
                    bytes: rest,
                    terminated: false,
                })
            }
        }
    })
}

fn decode_line(line: &Line<'_>, index: usize, region: &mut Region) {
    if !line.terminated {
        return;
    }
    let trimmed = line.bytes.trim_ascii();
    if trimmed.is_empty() {
        return;
    }
    decode_trimmed(trimmed, line.start, index, region);
}

fn decode_trimmed(trimmed: &[u8], start: u64, index: usize, region: &mut Region) {
    match crate::sessions::records::decode_summary_record(trimmed) {
        Ok(value) if value.is_object() => region.records.push(Record {
            start,
            line: index,
            value: Arc::new(value),
        }),
        _ => region.corrupt.push(start),
    }
}

fn count_unique_sorted(left: &[u64], right: &[u64]) -> usize {
    let (mut i, mut j, mut count) = (0, 0, 0);
    while i < left.len() && j < right.len() {
        match left[i].cmp(&right[j]) {
            std::cmp::Ordering::Less => {
                i += 1;
                count += 1;
            }
            std::cmp::Ordering::Greater => {
                j += 1;
                count += 1;
            }
            std::cmp::Ordering::Equal => {
                i += 1;
                j += 1;
                count += 1;
            }
        }
    }
    count + (left.len() - i) + (right.len() - j)
}

/// Both regions of one file, iterated in file order without duplicates
/// (a small file's tail repeats its head).
pub struct Records {
    pub head: Region,
    pub tail: Region,
    tail_unique_start: usize,
    corrupt_count: usize,
}

impl Records {
    pub fn parse(data: &DataFile<'_>, head_limit: usize) -> Self {
        let head = parse_head(data.head, head_limit);
        let tail = parse_tail(data.tail, data.tail_start, &head);
        let tail_unique_start = match head.records.last() {
            Some(last) => tail
                .records
                .partition_point(|record| record.start <= last.start),
            None => 0,
        };
        let corrupt_count = count_unique_sorted(&head.corrupt, &tail.corrupt);
        Self {
            head,
            tail,
            tail_unique_start,
            corrupt_count,
        }
    }

    pub fn empty() -> Self {
        Self {
            head: Region::default(),
            tail: Region::default(),
            tail_unique_start: 0,
            corrupt_count: 0,
        }
    }

    /// Every record seen, in file order, each physical line once.
    pub fn all(&self) -> impl DoubleEndedIterator<Item = &Record> + Clone {
        self.head
            .records
            .iter()
            .chain(&self.tail.records[self.tail_unique_start..])
    }

    /// Complete lines seen that are not JSON objects. Skipped by the
    /// head/tail line readers; `skipped_warnings` reports the count.
    pub fn corrupt_lines(&self) -> usize {
        self.corrupt_count
    }
}

/// Offset after the last LF when the tail shows one (or the file is empty).
pub fn committed_end(data: &DataFile<'_>) -> Option<u64> {
    if data.stamp.size == 0 {
        return Some(0);
    }
    memchr::memrchr(b'\n', data.tail).map(|position| data.tail_start + position as u64 + 1)
}

const CURSOR_SCHEMA: &str = "rs-m2-1";

/// Same value as the message cursor's `head` for a view committed at `end`.
pub fn cursor_head(data: &DataFile<'_>, end: u64) -> Option<String> {
    let take = usize::try_from(end.min(4096)).ok()?;
    let bytes = data.head.get(..take)?;
    Some(format!(
        "{CURSOR_SCHEMA}:{}",
        &crate::sessions::hash(bytes)[..16]
    ))
}

/// First and last normalized `timestamp` across `records`, falling back to `mtime_ns`.
pub(super) fn record_time_bounds(records: &Records, mtime_ns: u128) -> (String, String) {
    let fallback = iso_seconds(mtime_ns);
    let ts_of = |record: &Record| {
        norm_ts(&record.value["timestamp"])
            .or_else(|| norm_ts(&record.value["message"]["timestamp"]))
    };
    let Some(created) = records.all().find_map(ts_of) else {
        return (fallback.clone(), fallback);
    };
    let updated = records
        .all()
        .rev()
        .find_map(ts_of)
        .unwrap_or_else(|| created.clone());
    (created, updated)
}

/// Last record (file order) whose timestamp normalizes, tail first, then the
/// head as the bounded stand-in for the backward whole-file scan.
pub fn latest_timestamp(records: &Records) -> Option<String> {
    records
        .tail
        .records
        .iter()
        .rev()
        .chain(records.head.records.iter().rev())
        .find_map(|record| norm_ts(&record.value["timestamp"]))
}

/// The record-kind skip notes today's projection would produce for these
/// records (content-block notes need the projection and are not derived),
/// then the count of complete lines that were not JSON objects.
pub fn skipped_warnings(source: &str, records: &Records) -> Vec<String> {
    let mut skipped = Skipped::default();
    for record in records.all() {
        let value = &record.value;
        let kind = value["type"].as_str().unwrap_or("");
        match source {
            "claude" => match kind {
                "user"
                | "assistant"
                | "system"
                | "queue-operation"
                | "custom-title"
                | "last-prompt"
                | "ai-title"
                | "file-history-snapshot"
                | "progress"
                | "summary" => {}
                "attachment" => {
                    let attachment = value["attachment"]["type"].as_str().unwrap_or("");
                    if ![
                        "queued_command",
                        "compact_file_reference",
                        "total_tokens_reminder",
                        "session_cron_carry",
                    ]
                    .contains(&attachment)
                    {
                        skipped.note("Claude attachment 类型", attachment);
                    }
                }
                other => skipped.note("Claude 记录类型", other),
            },
            "codex" => match kind {
                "session_meta" | "turn_context" | "compacted" => {}
                "retained_context" if value["payload"]["type"] == "verified_answer" => {}
                "event_msg" => match value["payload"]["type"].as_str().unwrap_or("") {
                    "task_started" | "task_complete" | "turn_aborted" | "user_message"
                    | "agent_message" | "agent_reasoning" | "token_count" => {}
                    "item_completed"
                        if value["payload"]["item"]["type"] == "Extension"
                            && value["payload"]["item"]["kind"] == "image_gen.generation" => {}
                    other => skipped.note("Codex event_msg", other),
                },
                "response_item" => match value["payload"]["type"].as_str().unwrap_or("") {
                    "message"
                    | "reasoning"
                    | "function_call"
                    | "custom_tool_call"
                    | "local_shell_call"
                    | "function_call_output"
                    | "custom_tool_call_output"
                    | "local_shell_call_output"
                    | "web_search_call"
                    | "tool_search_call" => {}
                    other => skipped.note("Codex response_item", other),
                },
                other => skipped.note("Codex 记录类型", other),
            },
            "agy" => match kind {
                "USER_INPUT" | "PLANNER_RESPONSE" | "ERROR_MESSAGE" | "SYSTEM_MESSAGE"
                | "CHECKPOINT" => {}
                _ if value["content"]
                    .as_str()
                    .is_some_and(|text| !text.is_empty())
                    || value["error"]
                        .as_str()
                        .is_some_and(|text| !text.trim().is_empty())
                    || value["media"]
                        .as_array()
                        .is_some_and(|media| !media.is_empty()) => {}
                other => skipped.note("Agy 记录类型", other),
            },
            "opencode" => match kind {
                "user" | "assistant" | "synthetic" | "idle" | "model-switched"
                | "agent-switched" | "location-switched" | "compaction" => {}
                other => skipped.note("OpenCode 记录类型", other),
            },
            "codebuddy" => match kind {
                "message"
                | "reasoning"
                | "function_call"
                | "function_call_result"
                | "file-history-snapshot"
                | "custom-title"
                | "ai-title"
                | "topic"
                | "session-meta"
                | "resend-fork-notice" => {}
                other => skipped.note("CodeBuddy 记录类型", other),
            },
            "omp" => match kind {
                "title"
                | "session"
                | "model_change"
                | "thinking_level_change"
                | "title_change"
                | "label"
                | "branch_summary"
                | "compaction"
                | "custom"
                | "custom_message"
                | "credential_pin"
                | "model_usage"
                | "session_init"
                | "message"
                | "tts_rule" => {}
                other => skipped.note("OMP 记录类型", other),
            },
            "kiro" => {
                let kiro_kind = value
                    .get("kind")
                    .or_else(|| value.get("message").and_then(|m| m.get("kind")))
                    .or_else(|| value.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                match kiro_kind {
                    "user" | "assistant" | "tool_call" | "tool_result" | "session_start"
                    | "error" | "tombstone" | "system" | "checkpoint" | "Prompt"
                    | "AssistantMessage" | "ToolResults" | "System" | "Metadata" | "" => {}
                    other => skipped.note("Kiro 记录类型", other),
                }
            }
            _ => match kind {
                "reasoning" | "tool_result" | "user" | "assistant" | "system" => {}
                other => skipped.note("Grok 记录类型", other),
            },
        }
    }
    let mut warnings = skipped.warnings();
    warnings.extend(crate::sessions::records::invalid_lines_warning(
        records.corrupt_lines(),
    ));
    warnings
}
