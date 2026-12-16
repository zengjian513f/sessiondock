//! Checked Agy transcript steps and private mirror suffixes. SQL still
//! chooses the active step revisions whenever its database or WAL changes.
use super::{Stamp, TranscriptSummary, checked_stamp, publish_version, stamp, steps};
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    io::{self, Read, Write},
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

const ENTRIES: usize = 8;
const BYTES: usize = 64 * 1024 * 1024;
type DatabaseVersion = [Option<Stamp>; 2];

pub(super) fn database_version(database: &Path) -> DatabaseVersion {
    [
        stamp(database).ok(),
        stamp(&database.with_extension("db-wal")).ok(),
    ]
}

#[derive(Default)]
struct Log {
    raw: Vec<u8>,
    at: usize,
    steps: BTreeMap<i64, Vec<Line>>,
    other: Vec<Range<usize>>,
}

struct Line {
    range: Range<usize>,
    created: Option<i64>,
    input: bool,
    tool: bool,
}

impl Log {
    fn index_tail(&mut self) {
        let bytes = &self.raw;
        for line in bytes[self.at..]
            .split_inclusive(|byte| *byte == b'\n')
            .take_while(|line| line.ends_with(b"\n"))
        {
            let start = self.at;
            self.at += line.len();
            let range = start..self.at;
            let record = serde_json::from_slice::<Value>(line).ok();
            let Some((index, record)) =
                record.and_then(|row| Some((row["step_index"].as_i64()?, row)))
            else {
                self.other.push(range);
                continue;
            };
            let kind = record["type"].as_str();
            self.steps.entry(index).or_default().push(Line {
                range,
                created: steps::record_created_second(&record),
                input: kind == Some("USER_INPUT"),
                tool: kind == Some("GENERIC")
                    || (kind == Some("PLANNER_RESPONSE")
                        && record["tool_calls"]
                            .as_array()
                            .is_some_and(|calls| !calls.is_empty())),
            });
        }
    }

    fn extend(&mut self, bytes: Vec<u8>) {
        self.raw = bytes;
        self.index_tail();
    }
}

#[derive(PartialEq, Eq)]
struct Output {
    index: Option<i64>,
    range: Range<usize>,
    annotated: Option<Arc<[u8]>>,
}

impl Output {
    fn bytes<'a>(&'a self, raw: &'a [u8]) -> &'a [u8] {
        self.annotated
            .as_deref()
            .unwrap_or(&raw[self.range.clone()])
    }
}

struct Snapshot {
    path: PathBuf,
    native: Stamp,
    mirror: Option<Stamp>,
    database: DatabaseVersion,
    current: BTreeMap<i64, Option<i64>>,
    log: Log,
    output: Vec<Output>,
    summary: TranscriptSummary,
    weight: usize,
}

impl Snapshot {
    fn bytes(&self) -> usize {
        self.log.raw.capacity().saturating_mul(2)
            + self
                .log
                .steps
                .values()
                .map(|rows| rows.capacity() * std::mem::size_of::<Line>())
                .sum::<usize>()
            + self.log.other.capacity() * std::mem::size_of::<Range<usize>>()
            + self.output.capacity() * std::mem::size_of::<Output>()
            + self
                .output
                .iter()
                .filter_map(|line| line.annotated.as_ref())
                .map(|line| line.len())
                .sum::<usize>()
    }
}

#[derive(Default)]
pub(super) struct Cache(VecDeque<(String, Snapshot)>);

pub(super) struct Request<'a> {
    pub sid: &'a str,
    pub database: &'a Path,
    pub database_stamps: DatabaseVersion,
    pub native: &'a Path,
    pub current: &'a Stamp,
    pub messages: &'a Path,
    pub session: &'a mut Value,
}

impl Cache {
    pub(super) fn remove(&mut self, sid: &str) {
        self.0.retain(|(key, _)| key != sid);
    }

    /// Returns false when the ordinary full projection should run.
    pub(super) fn refresh(&mut self, request: Request<'_>) -> io::Result<bool> {
        let Request {
            sid,
            database,
            database_stamps,
            native,
            current,
            messages,
            session,
        } = request;
        let previous = self
            .0
            .iter()
            .position(|(key, _)| key == sid)
            .and_then(|index| self.0.remove(index))
            .map(|(_, snapshot)| snapshot);
        if current.size > BYTES as u64 || database_stamps[0].is_none() {
            return Ok(false);
        }
        let mut previous = previous.filter(|snapshot| {
            snapshot.path == native && snapshot.native.identity == current.identity
        });
        if stamp(native).ok().as_ref() != Some(current) {
            return Ok(false);
        }
        let same_database = previous
            .as_ref()
            .is_some_and(|snapshot| snapshot.database == database_stamps);
        let (current_steps, prev_steps, opened_tools) = if same_database {
            let steps =
                std::mem::take(&mut previous.as_mut().expect("database version matched").current);
            (steps, None, None)
        } else {
            let Ok(tools) = steps::ToolRows::open(database) else {
                return Ok(false);
            };
            let Ok(rows) = tools.current_steps() else {
                return Ok(false);
            };
            let prev = previous
                .as_mut()
                .map(|snapshot| std::mem::take(&mut snapshot.current));
            (rows, prev, Some(tools))
        };
        let same_log = previous
            .as_ref()
            .is_some_and(|snapshot| &snapshot.native == current);
        // Verify the old prefix in 64 KiB chunks and append only the new tail
        // directly into `snapshot.log.raw` so active sessions avoid a second
        // full-file allocation. A rewrite or truncation drops old state.
        let (log, old_output, old_summary, old_mirror, prev_steps) = if same_log {
            let snapshot = previous.expect("same_log requires previous");
            (
                snapshot.log,
                snapshot.output,
                snapshot.summary,
                snapshot.mirror,
                prev_steps,
            )
        } else if let Some(mut snapshot) = previous
            && current.size >= snapshot.log.raw.len() as u64
        {
            match read_append_or_replace(native, &mut snapshot.log.raw)? {
                LogUpdate::Appended => {
                    snapshot.log.index_tail();
                    (
                        snapshot.log,
                        snapshot.output,
                        snapshot.summary,
                        snapshot.mirror,
                        prev_steps,
                    )
                }
                LogUpdate::Replaced(bytes) => {
                    let mut log = Log::default();
                    log.extend(bytes);
                    (log, Vec::new(), TranscriptSummary::default(), None, None)
                }
            }
        } else {
            let mut log = Log::default();
            log.extend(fs::read(native)?);
            (log, Vec::new(), TranscriptSummary::default(), None, None)
        };
        let output = if current_steps.is_empty() {
            Vec::new()
        } else {
            select(
                &log,
                &current_steps,
                prev_steps.as_ref(),
                database,
                opened_tools.as_ref(),
                same_database,
                &old_output,
            )
        };
        if stamp(native).ok().as_ref() != Some(current)
            || database_version(database) != database_stamps
        {
            return Ok(false);
        }

        // Reuse the summary only for an unchanged projected prefix. The
        // private mirror must also still be the file that carried that prefix.
        let prefix = output.starts_with(&old_output);
        let first = if prefix { old_output.len() } else { 0 };
        let mut summary = if prefix {
            old_summary
        } else {
            TranscriptSummary::default()
        };
        let append = prefix
            && old_mirror
                .as_ref()
                .is_some_and(|expected| stamp(messages).ok().as_ref() == Some(expected));

        let mirror = if let Some(expected) = old_mirror.filter(|_| append) {
            if first == output.len() {
                // The native catalog or WAL did not alter a visible step.
                Some(expected)
            } else if let Ok(mut file) = fs::OpenOptions::new().append(true).open(messages)
                && file.metadata().ok().as_ref().map(Stamp::of).as_ref() == Some(&expected)
            {
                let suffix = assemble(&output[first..], &log.raw);
                file.write_all(&suffix)?;
                summary.extend(sid, native, &suffix, true);
                checked_stamp(messages, &file, expected.size + suffix.len() as u64)
            } else {
                None
            }
        } else {
            None
        };
        let mirror = match mirror {
            Some(mirror) => Some(mirror),
            None => {
                let bytes = assemble(&output, &log.raw);
                let mirror = publish_version(messages, &bytes, true)?;
                summary = TranscriptSummary::default();
                summary.extend(sid, native, &bytes, true);
                mirror
            }
        };
        if stamp(native).ok().as_ref() != Some(current) {
            // The ordinary path discovers the replacement before acknowledging it.
            return Ok(false);
        }
        summary.apply(session, true);
        let mut snapshot = Snapshot {
            path: native.to_owned(),
            native: current.clone(),
            mirror,
            database: database_stamps,
            current: current_steps,
            log,
            output,
            summary,
            weight: 0,
        };
        let bytes = snapshot.bytes();
        snapshot.weight = bytes;
        if bytes <= BYTES {
            while self.0.len() >= ENTRIES || self.cached_bytes() + bytes > BYTES {
                self.0.pop_front();
            }
            self.0.push_back((sid.to_owned(), snapshot));
        }
        Ok(true)
    }

    fn cached_bytes(&self) -> usize {
        self.0.iter().map(|(_, snapshot)| snapshot.weight).sum()
    }
}

enum LogUpdate {
    Appended,
    Replaced(Vec<u8>),
}

fn read_append_or_replace(native: &Path, raw: &mut Vec<u8>) -> io::Result<LogUpdate> {
    let mut file = fs::File::open(native)?;
    let old_len = raw.len();
    let mut scratch = vec![0u8; 64 * 1024];
    let mut offset = 0usize;
    while offset < old_len {
        let want = (old_len - offset).min(scratch.len());
        let read = file.read(&mut scratch[..want])?;
        if read == 0 {
            // File shrank concurrently: return the verified shorter prefix plus any remainder.
            let mut replaced = raw[..offset].to_vec();
            file.read_to_end(&mut replaced)?;
            return Ok(LogUpdate::Replaced(replaced));
        }
        if scratch[..read] != raw[offset..offset + read] {
            let mut replaced = Vec::with_capacity(old_len.max(offset + read));
            replaced.extend_from_slice(&raw[..offset]);
            replaced.extend_from_slice(&scratch[..read]);
            file.read_to_end(&mut replaced)?;
            return Ok(LogUpdate::Replaced(replaced));
        }
        offset += read;
    }
    file.read_to_end(raw)?;
    Ok(LogUpdate::Appended)
}

fn assemble(lines: &[Output], raw: &[u8]) -> Vec<u8> {
    let length = lines.iter().map(|line| line.bytes(raw).len()).sum();
    let mut output = Vec::with_capacity(length);
    for line in lines {
        output.extend_from_slice(line.bytes(raw));
    }
    output
}

fn select(
    log: &Log,
    current: &BTreeMap<i64, Option<i64>>,
    prev_steps: Option<&BTreeMap<i64, Option<i64>>>,
    database: &Path,
    opened_tools: Option<&steps::ToolRows>,
    same_database: bool,
    previous: &[Output],
) -> Vec<Output> {
    let mut inputs = steps::InputRevisions::default();
    let mut selected = Vec::new();
    for (&index, &native) in current {
        let Some(lines) = log.steps.get(&index) else {
            continue;
        };
        for line in lines.iter().filter(|line| line.input) {
            if let Some(created) = line.created {
                inputs.observe(index, created);
            }
        }
        if let Some(line) = lines.iter().rev().find(|line| {
            native
                .zip(line.created)
                .is_none_or(|(native, logged)| native == logged)
        }) {
            selected.push((index, native, line));
        }
    }
    let rewinds = inputs.rewinds(|index, created| current.get(&index) == Some(&Some(created)));
    let lazy_tools = std::cell::LazyCell::new(|| steps::ToolRows::open(database).ok());
    let mut prior = previous.iter().peekable();
    let mut output = Vec::with_capacity(selected.len() + log.other.len());
    for (index, current_created, line) in selected {
        let boundary = rewinds.range(..=index).next_back().map(|(_, &time)| time);
        if line
            .created
            .zip(boundary)
            .is_some_and(|(created, boundary)| created < boundary)
        {
            continue;
        }
        while prior
            .peek()
            .is_some_and(|entry| entry.index.is_some_and(|old| old < index))
        {
            prior.next();
        }
        let step_unchanged = same_database
            || prev_steps
                .and_then(|prev| prev.get(&index))
                .is_some_and(|prev_created| {
                    prev_created.is_some() && *prev_created == current_created
                });
        let reused = step_unchanged
            .then(|| prior.peek())
            .flatten()
            .filter(|entry| {
                entry.index == Some(index)
                    && entry.range == line.range
                    && (!line.tool || entry.annotated.is_some())
            });
        let annotated = if let Some(entry) = reused {
            entry.annotated.clone()
        } else if line.tool {
            let mut record: Value =
                serde_json::from_slice(&log.raw[line.range.clone()]).expect("indexed valid line");
            let tools = opened_tools.or_else(|| lazy_tools.as_ref());
            tools
                .filter(|tools| tools.annotate(index, line.created, &mut record))
                .map(|_| {
                    let mut bytes = serde_json::to_vec(&record).expect("JSON value");
                    bytes.push(b'\n');
                    bytes.into()
                })
        } else {
            None
        };
        output.push(Output {
            index: Some(index),
            range: line.range.clone(),
            annotated,
        });
    }
    output.extend(log.other.iter().cloned().map(|range| Output {
        index: None,
        range,
        annotated: None,
    }));
    output
}
