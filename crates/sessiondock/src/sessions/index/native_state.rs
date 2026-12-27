//! Scalar activity/turn and model state, independent of head/tail windows.
//! Cold reads walk backwards to the latest activity/model/turn boundary; appends
//! inspect only new complete lines. No message projection is retained.

use std::{
    borrow::Cow,
    io::{self, BufRead, Read, Seek},
};

use serde::Deserialize;
use serde_json::Value;

use super::{DataFile, Stamp, StampedSource, TAIL_BYTES};

#[derive(Clone)]
pub(super) struct Scan {
    stamp: Stamp,
    committed: u64,
    pub turn: Option<&'static str>,
    pub turn_at: Option<String>,
    pub model: Value,
    pub activity_at: Option<String>,
    pub first_user_title: Option<String>,
    title_committed: u64,
}

#[derive(Deserialize)]
struct Record {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    timestamp: Value,
    #[serde(default)]
    payload: Payload,
    #[serde(default)]
    message: Payload,
    #[serde(rename = "isSidechain", default)]
    sidechain: Value,
}

#[derive(Default, Deserialize)]
struct Payload {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    error: Value,
    #[serde(default)]
    model: Value,
    #[serde(default)]
    role: String,
}

impl Payload {
    fn from_value(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let str_or_default = |key: &str| match object.get(key) {
            None => Some(String::new()),
            Some(field) => field.as_str().map(str::to_owned),
        };
        Some(Self {
            kind: str_or_default("type")?,
            name: str_or_default("name")?,
            error: object.get("error").cloned().unwrap_or(Value::Null),
            model: object.get("model").cloned().unwrap_or(Value::Null),
            role: str_or_default("role")?,
        })
    }
}

impl Record {
    fn from_value(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let kind = object.get("type")?.as_str()?.to_owned();
        let payload = match object.get("payload") {
            None => Payload::default(),
            Some(payload) => Payload::from_value(payload)?,
        };
        let message = match object.get("message") {
            None => Payload::default(),
            Some(message) => Payload::from_value(message)?,
        };
        Some(Self {
            kind,
            timestamp: object.get("timestamp").cloned().unwrap_or(Value::Null),
            payload,
            message,
            sidechain: object.get("isSidechain").cloned().unwrap_or(Value::Null),
        })
    }

    fn codex_activity(&self) -> bool {
        match self.kind.as_str() {
            "response_item" => match self.payload.kind.as_str() {
                "message" => matches!(
                    self.payload.role.as_str(),
                    "" | "user" | "assistant" | "tool"
                ),
                "reasoning"
                | "function_call"
                | "function_call_output"
                | "custom_tool_call"
                | "custom_tool_call_output"
                | "local_shell_call"
                | "local_shell_call_output"
                | "web_search_call"
                | "tool_search_call" => true,
                _ => false,
            },
            "event_msg" => matches!(
                self.payload.kind.as_str(),
                "task_started"
                    | "turn_started"
                    | "task_complete"
                    | "turn_complete"
                    | "turn_aborted"
                    | "user_message"
                    | "agent_message"
                    | "agent_reasoning"
            ),
            "compacted" => true,
            "retained_context" => self.payload.kind == "verified_answer",
            _ => false,
        }
    }
}

fn same_or_grown_inode(file: &mut std::fs::File, stamp: Stamp) -> bool {
    file.stamp().is_some_and(|after| {
        (after.dev, after.ino) == (stamp.dev, stamp.ino) && after.size >= stamp.size
    })
}

/// None asks the caller to reopen an obsolete tail. Never combine scalars
/// from a newer append with the row and cursor of an earlier file version.
pub(super) fn read(
    data: &DataFile<'_>,
    mut open: impl FnMut() -> io::Result<std::fs::File>,
    previous: Option<&Scan>,
    source: &str,
    sidecar: bool,
    attempt: usize,
) -> io::Result<Option<Scan>> {
    let stamp = data.stamp;
    // Same-size rewrites, truncations and inode changes must not inherit state.
    let previous = previous.filter(|scan| {
        (scan.stamp.dev, scan.stamp.ino) == (stamp.dev, stamp.ino)
            && (scan.stamp == stamp || scan.stamp.size < stamp.size)
    });
    let (first_user_title, title_committed) = if source == "codex" {
        read_title(data, &mut open, previous)?
    } else {
        (None, 0)
    };
    let floor = previous.map_or(0, |scan| scan.committed);
    let mut position = stamp.size;
    let mut committed = floor;
    let mut terminated = false;
    let mut pieces: Vec<Vec<u8>> = Vec::new();
    let mut asking = None;
    let mut boundary = None;
    let mut turn_at = None;
    let mut model = None;
    let mut activity_at = None;
    let mut opened: Option<std::fs::File> = None;
    let mut last_check = std::time::Instant::now();
    'chunks: while position > floor {
        let start = position.saturating_sub(TAIL_BYTES).max(floor);
        let bytes: Cow<'_, [u8]> = if start >= data.tail_start {
            let offset = (start - data.tail_start) as usize;
            let len = (position - start) as usize;
            let end_offset = offset.saturating_add(len);
            if end_offset > data.tail.len() {
                return Err(io::Error::other("Native state scan changed during read"));
            }
            Cow::Borrowed(&data.tail[offset..end_offset])
        } else {
            let file = match &mut opened {
                Some(file) => file,
                None => {
                    let mut file = open()?;
                    if !same_or_grown_inode(&mut file, data.stamp) {
                        return Err(io::Error::other("Native state scan changed during read"));
                    }
                    opened.insert(file)
                }
            };
            // A large import may still be writing the turn boundary while
            // we walk backwards through earlier context. Once an entire new
            // tail is available, try it before continuing a multi-GB scan
            // under the shared index lock. The last pass always completes.
            if source == "codex"
                && attempt < super::reader::READ_ATTEMPTS
                && last_check.elapsed() >= super::CHECK_TTL * (2 * attempt as u32)
            {
                last_check = std::time::Instant::now();
                if file.metadata()?.len().saturating_sub(stamp.size) >= TAIL_BYTES {
                    return Ok(None);
                }
            }
            let bytes = file.read_range(start, position - start)?;
            if bytes.len() as u64 != position - start {
                return Err(io::Error::other("Native state scan changed during read"));
            }
            Cow::Owned(bytes)
        };
        let mut end = bytes.len();
        loop {
            let lf = memchr::memrchr(b'\n', &bytes[..end]);
            let begin = lf.map_or(0, |offset| offset + 1);
            if terminated {
                if lf.is_some() || start == floor {
                    // Most records fit in this chunk: inspect those bytes in
                    // place. Join only records that cross chunk boundaries.
                    let raw = if pieces.is_empty() {
                        Cow::Borrowed(&bytes[begin..end])
                    } else {
                        pieces.push(bytes[begin..end].to_vec());
                        let raw: Vec<u8> = pieces.iter().rev().flatten().copied().collect();
                        pieces.clear();
                        Cow::Owned(raw)
                    };
                    let relevant = match source {
                        "codex" => {
                            // Walk newest first. Once a scalar is settled,
                            // older records that can only supply that scalar
                            // no longer need decoding under the index lock.
                            ((activity_at.is_none() || boundary.is_none())
                                && memchr::memmem::find(&raw, b"event_msg").is_some())
                                || ((activity_at.is_none()
                                    || (boundary.is_none() && asking.is_none()))
                                    && memchr::memmem::find(&raw, b"response_item").is_some())
                                || (model.is_none()
                                    && memchr::memmem::find(&raw, b"turn_context").is_some())
                                || (activity_at.is_none()
                                    && (memchr::memmem::find(&raw, b"compacted").is_some()
                                        || memchr::memmem::find(&raw, b"retained_context")
                                            .is_some()))
                        }
                        "claude" => {
                            (activity_at.is_none()
                                && memchr::memmem::find(&raw, b"timestamp").is_some())
                                || (model.is_none()
                                    && memchr::memmem::find(&raw, b"assistant").is_some())
                                || (boundary.is_none()
                                    && (memchr::memmem::find(&raw, b"assistant").is_some()
                                        || memchr::memmem::find(&raw, b"user").is_some()
                                        || (!sidecar
                                            && memchr::memmem::find(&raw, b"system").is_some())))
                        }
                        "omp" => {
                            (activity_at.is_none()
                                && memchr::memmem::find(&raw, b"timestamp").is_some())
                                || (boundary.is_none()
                                    && memchr::memmem::find(&raw, b"message").is_some())
                                || (model.is_none()
                                    && (memchr::memmem::find(&raw, b"model_change").is_some()
                                        || memchr::memmem::find(&raw, b"session_init").is_some()
                                        || memchr::memmem::find(&raw, b"assistant").is_some()))
                        }
                        "codebuddy" => {
                            (activity_at.is_none()
                                && memchr::memmem::find(&raw, b"timestamp").is_some())
                                || (model.is_none()
                                    && memchr::memmem::find(&raw, b"providerData").is_some())
                        }
                        "droid" => {
                            (activity_at.is_none()
                                && memchr::memmem::find(&raw, b"timestamp").is_some())
                                || (model.is_none()
                                    && memchr::memmem::find(&raw, b"modelId").is_some())
                        }
                        _ => false,
                    };
                    if relevant {
                        match source {
                            "codex" => {
                                if let Some(record) = parse_record(&raw) {
                                    // Resuming an already running thread can append settings
                                    // and telemetry without a new turn. Those writes must not
                                    // make simply opening its history change sidebar order.
                                    if activity_at.is_none() && record.codex_activity() {
                                        activity_at = super::summary::norm_ts(&record.timestamp);
                                    }
                                    if model.is_none()
                                        && record.kind == "turn_context"
                                        && crate::sessions::providers::valid_native_model(
                                            &record.payload.model,
                                        )
                                    {
                                        model = Some(record.payload.model.clone());
                                    }
                                    if boundary.is_none() && record.kind == "response_item" {
                                        asking.get_or_insert_with(|| {
                                            matches!(
                                                record.payload.kind.as_str(),
                                                "function_call" | "custom_tool_call"
                                            ) && crate::sessions::providers::question_tool(
                                                &record.payload.name,
                                            )
                                        });
                                    } else if boundary.is_none() && record.kind == "event_msg" {
                                        boundary = match record.payload.kind.as_str() {
                                            "task_started" | "turn_started" => Some("working"),
                                            "task_complete" | "turn_complete" => Some(
                                                if super::summary::truthy(&record.payload.error) {
                                                    "failed"
                                                } else {
                                                    "idle"
                                                },
                                            ),
                                            "turn_aborted" => Some("aborted"),
                                            _ => None,
                                        };
                                        if boundary.is_some() {
                                            turn_at = super::summary::norm_ts(&record.timestamp);
                                        }
                                    }
                                }
                            }
                            "claude" if boundary.is_none() => {
                                if let Ok(value) = crate::sessions::records::decode_summary_record(
                                    raw.trim_ascii(),
                                ) {
                                    if activity_at.is_none() {
                                        activity_at = super::summary::norm_ts(&value["timestamp"]);
                                    }
                                    if model.is_none()
                                        && value["type"] == "assistant"
                                        && (sidecar || !super::summary::truthy(&value["isSidechain"]))
                                        && crate::sessions::providers::valid_native_model(
                                            &value["message"]["model"],
                                        )
                                    {
                                        model = Some(value["message"]["model"].clone());
                                    }
                                    boundary = if sidecar {
                                        super::summary::claude::sidecar_turn_of(&value)
                                    } else {
                                        super::summary::claude::main_turn_of(&value)
                                    };
                                }
                            }
                            "claude" => {
                                if let Some(record) = parse_record(&raw) {
                                    if activity_at.is_none() {
                                        activity_at = super::summary::norm_ts(&record.timestamp);
                                    }
                                    if model.is_none()
                                        && record.kind == "assistant"
                                        && (sidecar || !super::summary::truthy(&record.sidechain))
                                        && crate::sessions::providers::valid_native_model(
                                            &record.message.model,
                                        )
                                    {
                                        model = Some(record.message.model.clone());
                                    }
                                }
                            }
                            "omp" => {
                                if let Ok(value) = crate::sessions::records::decode_summary_record(
                                    raw.trim_ascii(),
                                ) {
                                    if activity_at.is_none() {
                                        activity_at = super::summary::norm_ts(&value["timestamp"])
                                            .or_else(|| {
                                                super::summary::norm_ts(
                                                    &value["message"]["timestamp"],
                                                )
                                            });
                                    }
                                    if model.is_none() {
                                        model = super::summary::omp::model_label(&value)
                                            .map(Value::String);
                                    }
                                    if boundary.is_none() {
                                        boundary = super::summary::omp::turn_state_of(&value);
                                    }
                                }
                            }
                            "codebuddy" => {
                                if let Ok(value) = crate::sessions::records::decode_summary_record(
                                    raw.trim_ascii(),
                                ) {
                                    if activity_at.is_none() {
                                        activity_at = super::summary::norm_ts(&value["timestamp"]);
                                    }
                                    if model.is_none() {
                                        model = super::summary::codebuddy::model_of(&value)
                                            .cloned();
                                    }
                                }
                            }
                            "droid" => {
                                if let Ok(value) = crate::sessions::records::decode_summary_record(
                                    raw.trim_ascii(),
                                ) {
                                    if activity_at.is_none() {
                                        activity_at = super::summary::norm_ts(&value["timestamp"]);
                                    }
                                    if model.is_none() {
                                        let candidate = &value["message"]["modelId"];
                                        if crate::sessions::providers::valid_native_model(candidate)
                                        {
                                            model = Some(candidate.clone());
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                        let done = match source {
                            "codex" | "claude" | "omp" => {
                                model.is_some() && boundary.is_some() && activity_at.is_some()
                            }
                            "codebuddy" | "droid" => model.is_some() && activity_at.is_some(),
                            _ => false,
                        };
                        if done {
                            break 'chunks;
                        }
                    }
                } else {
                    pieces.push(bytes[begin..end].to_vec());
                }
            } else if let Some(lf) = lf {
                // Ignore the trailing partial line until its LF is appended.
                committed = start + lf as u64 + 1;
                terminated = true;
            }
            let Some(lf) = lf else { break };
            end = lf;
        }
        position = start;
    }
    let mut turn = boundary.or_else(|| previous.and_then(|scan| scan.turn));
    if source == "codex" && matches!(turn, Some("working" | "waiting")) {
        turn = match asking {
            Some(true) => Some("waiting"),
            Some(false) => Some("working"),
            None => turn,
        };
    }
    // As with head/tail summaries, publish complete bytes already read with
    // their starting stamp. A concurrent mtime update is not an I/O failure.
    // The next refresh sees the changed stamp; the filter above rebuilds on
    // same-size rewrites, truncation and inode changes, or scans a new suffix.
    Ok(Some(Scan {
        first_user_title,
        title_committed,
        stamp,
        committed,
        turn,
        turn_at: if boundary.is_some() {
            turn_at
        } else {
            previous.and_then(|scan| scan.turn_at.clone())
        },
        model: model
            .or_else(|| previous.map(|scan| scan.model.clone()))
            .unwrap_or(Value::Null),
        activity_at: activity_at.or_else(|| previous.and_then(|scan| scan.activity_at.clone())),
    }))
}

fn parse_record(raw: &[u8]) -> Option<Record> {
    match serde_json::from_slice::<Record>(raw) {
        Ok(record) => Some(record),
        Err(error) if error.classify() == serde_json::error::Category::Data => None,
        Err(_) => {
            let value = crate::sessions::records::decode_summary_record(raw.trim_ascii()).ok()?;
            Record::from_value(&value)
        }
    }
}

fn scan_title_slice(bytes: &[u8], base: u64, committed: &mut u64) -> Option<String> {
    let end = base.saturating_add(bytes.len() as u64);
    while *committed >= base && *committed < end {
        let rest = &bytes[(*committed - base) as usize..];
        let Some(lf) = memchr::memchr(b'\n', rest) else {
            break;
        };
        let line = &rest[..=lf];
        *committed += line.len() as u64;
        if let Ok(value) = crate::sessions::records::decode_summary_record(line.trim_ascii())
            && let Ok(Some(title)) = super::summary::codex::user_title(&value)
        {
            return Some(title);
        }
    }
    None
}

/// Scan forwards only until the first real input. Large injected preambles and
/// record counts do not hide it; appends resume at the last complete line.
/// Native explicit names (including report names) are still applied afterwards.
fn read_title(
    data: &DataFile<'_>,
    open: &mut impl FnMut() -> io::Result<std::fs::File>,
    previous: Option<&Scan>,
) -> io::Result<(Option<String>, u64)> {
    if let Some(scan) = previous.filter(|scan| scan.first_user_title.is_some()) {
        return Ok((scan.first_user_title.clone(), scan.title_committed));
    }
    let mut committed = previous.map_or(0, |scan| scan.title_committed);
    if committed == data.stamp.size {
        return Ok((None, committed));
    }
    let prefix = if data.tail_start == 0 {
        data.tail
    } else {
        data.head
    };
    if let Some(title) = scan_title_slice(prefix, 0, &mut committed) {
        return Ok((Some(title), committed));
    }
    if prefix.len() as u64 >= data.stamp.size {
        return Ok((None, committed));
    }
    if committed >= data.tail_start {
        if let Some(title) = scan_title_slice(data.tail, data.tail_start, &mut committed) {
            return Ok((Some(title), committed));
        }
        if data.tail_start.saturating_add(data.tail.len() as u64) >= data.stamp.size {
            return Ok((None, committed));
        }
    }
    let mut file = open()?;
    if !same_or_grown_inode(&mut file, data.stamp) {
        return Err(io::Error::other("Native title scan changed during read"));
    }
    file.seek(io::SeekFrom::Start(committed))?;
    let mut reader = io::BufReader::new(file.take(data.stamp.size - committed));
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 || line.last() != Some(&b'\n') {
            return Ok((None, committed));
        }
        committed += line.len() as u64;
        if let Ok(value) = crate::sessions::records::decode_summary_record(line.trim_ascii())
            && let Ok(Some(title)) = super::summary::codex::user_title(&value)
        {
            return Ok((Some(title), committed));
        }
    }
}
