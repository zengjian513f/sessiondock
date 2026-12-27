//! Bounded parallel summary reads, cut/ordinal probes, and lock-free work dispatch.

use std::cell::UnsafeCell;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use cap_std::fs::Metadata;
use serde_json::Value;

use super::graph::CutCheck;
use super::native_state;
use super::summary::{self, DataFile, HEAD_BYTES, Input, RowSummary, SidecarBytes, TAIL_BYTES};
use super::walk::{CacheKey, Discovered, directory_size};
use super::{CandidateRef, Stamp};

/// Re-reads when a file's stamp changes across a summary read.
pub const READ_ATTEMPTS: usize = 3;

pub(super) type KiroIdentity = Arc<(String, Vec<String>)>;

pub(super) struct ReadOutcome {
    pub(super) key: CacheKey,
    pub(super) summary: Arc<RowSummary>,
    pub(super) native_state: Option<native_state::Scan>,
    pub(super) kiro_identity: Option<KiroIdentity>,
    /// An I/O failure (permissions, a link or directory where a file should
    /// be): published for this snapshot but not cached, so a fix that leaves
    /// the stamp unchanged (chmod) is noticed by the next refresh.
    pub(super) transient: bool,
}

struct SyncSlot<T>(UnsafeCell<Option<T>>);

// SAFETY: `parallel_map` assigns each slot index to at most one scoped worker via
// `AtomicUsize::fetch_add`, and only reads the output slice after `std::thread::scope` joins.
unsafe impl<T: Send> Sync for SyncSlot<T> {}

impl<T> SyncSlot<T> {
    fn new(value: Option<T>) -> Self {
        Self(UnsafeCell::new(value))
    }

    /// SAFETY: caller must hold exclusive access to this slot index.
    unsafe fn take(&self) -> Option<T> {
        unsafe { (*self.0.get()).take() }
    }

    /// SAFETY: caller must hold exclusive access to this slot index.
    unsafe fn put(&self, value: T) {
        unsafe {
            *self.0.get() = Some(value);
        }
    }

    fn into_inner(self) -> Option<T> {
        self.0.into_inner()
    }
}

/// `items.map(work)` in order, on at most `workers` scoped threads (the
/// bounded pool every list-time file read shares).
pub(super) fn parallel_map<T: Send, R: Send>(
    workers: usize,
    items: Vec<T>,
    work: impl Fn(T) -> R + Sync,
) -> Vec<R> {
    let workers = workers.min(items.len());
    if workers <= 1 {
        return items.into_iter().map(work).collect();
    }
    let len = items.len();
    let inputs: Vec<SyncSlot<T>> = items
        .into_iter()
        .map(|item| SyncSlot::new(Some(item)))
        .collect();
    let outputs: Vec<SyncSlot<R>> = (0..len).map(|_| SyncSlot::new(None)).collect();
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let inputs = &inputs;
            let outputs = &outputs;
            let next = &next;
            let work = &work;
            scope.spawn(move || {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= len {
                        break;
                    }
                    // SAFETY: `index` is uniquely claimed by this worker via `fetch_add`.
                    let Some(item) = (unsafe { inputs[index].take() }) else {
                        continue;
                    };
                    let outcome = work(item);
                    // SAFETY: `index` is uniquely owned by this worker for output write.
                    unsafe {
                        outputs[index].put(outcome);
                    }
                }
            });
        }
    });
    outputs
        .into_iter()
        .map(|slot| slot.into_inner().expect("every item mapped"))
        .collect()
}

/// Open an indexed path with link-following.
/// The path itself must still have been discovered below `root`.
pub(super) fn open_indexed(root: &Path, path: &Path) -> std::io::Result<std::fs::File> {
    path.strip_prefix(root)
        .map_err(|_| std::io::Error::other("path outside root"))?;
    let file = std::fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    Ok(file)
}

enum FileRead {
    Vanished,
    Unreadable,
    Data {
        head: Option<Vec<u8>>,
        tail: Vec<u8>,
        tail_start: u64,
        stamp: Stamp,
    },
}

/// One opened file version: its stamp and bounded range reads. Real files
/// are cap-std handles; tests substitute a source whose stamp moves.
pub(super) trait StampedSource {
    fn stamp(&mut self) -> Option<Stamp>;
    fn read_range(&mut self, start: u64, length: u64) -> std::io::Result<Vec<u8>>;
}

impl StampedSource for std::fs::File {
    fn stamp(&mut self) -> Option<Stamp> {
        Metadata::from_file(self).ok().map(|meta| Stamp::of(&meta))
    }

    fn read_range(&mut self, start: u64, length: u64) -> std::io::Result<Vec<u8>> {
        read_exact_at(self, start, length)
    }
}

/// Head/tail bytes of a data file, re-read while its stamp moves under us:
/// `stat`, read head/tail sized by that stamp, `stat` again; a moved stamp
/// re-opens up to [`READ_ATTEMPTS`] times and the last attempt is published
/// with the stamp its bytes belong to.
fn read_data(root: &Path, path: &Path) -> FileRead {
    let mut last = None;
    for _ in 0..READ_ATTEMPTS {
        let mut file = match open_indexed(root, path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return FileRead::Vanished;
            }
            Err(_) => return FileRead::Unreadable,
        };
        let Some(before) = file.stamp() else {
            return FileRead::Unreadable;
        };
        let size = before.size;
        let (head, tail, tail_start) = if size <= TAIL_BYTES {
            let Ok(whole) = file.read_range(0, size) else {
                return FileRead::Unreadable;
            };
            (None, whole, 0)
        } else {
            let Ok(head) = file.read_range(0, HEAD_BYTES) else {
                return FileRead::Unreadable;
            };
            let start = size - TAIL_BYTES;
            let Ok(tail) = file.read_range(start, TAIL_BYTES) else {
                return FileRead::Unreadable;
            };
            (Some(head), tail, start)
        };
        let Some(after) = file.stamp() else {
            return FileRead::Unreadable;
        };
        let read = FileRead::Data {
            head,
            tail,
            tail_start,
            stamp: before,
        };
        if after == before {
            return read;
        }
        last = Some(read);
    }
    last.unwrap_or(FileRead::Unreadable)
}

fn read_exact_at(
    file: &mut (impl Read + Seek),
    start: u64,
    length: u64,
) -> std::io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(start))?;
    if length == 0 {
        return Ok(Vec::new());
    }
    let mut buffer = Vec::new();
    if let Ok(capacity) = usize::try_from(length) {
        let _ = buffer.try_reserve_exact(capacity.saturating_add(1));
    }
    file.take(length).read_to_end(&mut buffer)?;
    Ok(buffer)
}

enum SidecarRead {
    Vanished,
    Bytes(Vec<u8>, Stamp),
    Failed(Option<Stamp>, String),
}

/// Whole-file read of a sidecar, bounded by its observed source length.
fn read_sidecar(root: &Path, path: &Path, label: &str) -> SidecarRead {
    let mut last = None;
    for _ in 0..READ_ATTEMPTS {
        let mut file = match open_indexed(root, path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return SidecarRead::Vanished;
            }
            Err(_) => return SidecarRead::Failed(None, format!("{label}暂时不可读取")),
        };
        let Ok(before) = Metadata::from_file(&file) else {
            return SidecarRead::Failed(None, format!("{label}暂时不可读取"));
        };
        let before = Stamp::of(&before);
        let Ok(bytes) = read_exact_at(&mut file, 0, before.size) else {
            return SidecarRead::Failed(Some(before), format!("{label}暂时不可读取"));
        };
        let Ok(after) = Metadata::from_file(&file) else {
            return SidecarRead::Failed(Some(before), format!("{label}暂时不可读取"));
        };
        let after = Stamp::of(&after);
        let read = SidecarRead::Bytes(bytes, before);
        if after == before {
            return read;
        }
        last = Some(read);
    }
    last.unwrap_or_else(|| SidecarRead::Failed(None, format!("{label}暂时不可读取")))
}

fn kiro_identity_from_bytes(bytes: &[u8]) -> Option<KiroIdentity> {
    crate::sessions::kiro::identity_from_summary_bytes(bytes).map(Arc::new)
}

/// Summarize one discovered candidate; `None` when its files vanished.
pub(super) fn read_candidate(
    candidate: &Discovered,
    previous_turn: Option<&native_state::Scan>,
) -> Option<ReadOutcome> {
    read_candidate_pass(candidate, previous_turn, 1)
}

fn read_candidate_pass(
    candidate: &Discovered,
    previous_turn: Option<&native_state::Scan>,
    attempt: usize,
) -> Option<ReadOutcome> {
    let data = match candidate.stamp {
        Some(_) => match read_data(&candidate.root, &candidate.data) {
            FileRead::Vanished
                if matches!(candidate.source, "grok" | "opencode" | "agy" | "kiro") =>
            {
                None
            }
            FileRead::Vanished => return None,
            FileRead::Unreadable => {
                let summary = unreadable(candidate);
                let kiro_identity = (candidate.source == "kiro")
                    .then(|| crate::sessions::kiro::identity_for_projection(&candidate.path))
                    .flatten()
                    .map(Arc::new);
                return Some(ReadOutcome {
                    key: candidate.key(),
                    summary: Arc::new(summary),
                    native_state: None,
                    kiro_identity,
                    transient: true,
                });
            }
            FileRead::Data {
                head,
                tail,
                tail_start,
                stamp,
            } => Some((head, tail, tail_start, stamp)),
        },
        None => None,
    };
    let mut transient = false;
    let sidecar = match &candidate.summary_path {
        Some(path) => {
            let label = if candidate.source == "grok" {
                "Grok summary.json "
            } else if candidate.source == "opencode" {
                "OpenCode summary.json "
            } else if candidate.source == "agy" {
                "Agy summary.json "
            } else if candidate.source == "kiro" {
                "Kiro projection summary.json "
            } else {
                "子代理元数据 (meta.json) "
            };
            match read_sidecar(&candidate.root, path, label) {
                SidecarRead::Vanished
                    if matches!(candidate.source, "grok" | "opencode" | "agy" | "kiro") =>
                {
                    return None;
                }
                SidecarRead::Vanished => None,
                SidecarRead::Bytes(bytes, stamp) => Some((Some(bytes), Some(stamp), None)),
                SidecarRead::Failed(stamp, reason) => {
                    transient = reason.contains("不可读取");
                    Some((None, stamp, Some(reason)))
                }
            }
        }
        None => None,
    };
    let data_file = data
        .as_ref()
        .map(|(head, tail, tail_start, stamp)| DataFile {
            head: head
                .as_deref()
                .unwrap_or_else(|| &tail[..tail.len().min(HEAD_BYTES as usize)]),
            tail,
            tail_start: *tail_start,
            stamp: *stamp,
        });
    let sidecar_bytes = sidecar
        .as_ref()
        .map(|(bytes, stamp, reason)| match (bytes, reason) {
            (Some(bytes), _) => SidecarBytes::Bytes {
                bytes,
                stamp: stamp.expect("bytes carry their stamp"),
            },
            (None, reason) => SidecarBytes::Failed {
                stamp: *stamp,
                reason: reason.clone().unwrap_or_default(),
            },
        });
    let mut summary = summary::summarize(&Input {
        source: candidate.source,
        path: &candidate.path,
        agent_id: candidate.agent_id.as_deref(),
        data: data_file,
        sidecar: sidecar_bytes,
    });
    let mut turn_scan = None;
    if matches!(
        candidate.source,
        "codex" | "claude" | "omp" | "codebuddy" | "droid"
    ) && let Some(data_file) = &data_file
    {
        let scan = native_state::read(
            data_file,
            || open_indexed(&candidate.root, &candidate.data),
            previous_turn,
            candidate.source,
            summary.agent.is_some(),
            attempt,
        );
        match scan {
            Ok(None) => return read_candidate_pass(candidate, previous_turn, attempt + 1),
            Ok(Some(scan)) => {
                summary.model = scan.model.clone();
                match candidate.source {
                    "codex" => {
                        if let Some(title) = &scan.first_user_title {
                            summary.title = summary::clip(title, 110);
                            if let Some(codex) = &mut summary.codex {
                                codex.has_user_title = true;
                            }
                        }
                        summary.updated = scan
                            .activity_at
                            .clone()
                            .unwrap_or_else(|| summary.created.clone());
                        if let Some(agent) = &mut summary.agent {
                            agent.open_turn = matches!(scan.turn, Some("working" | "waiting"));
                            agent.turn_at = scan.turn_at.clone();
                        } else {
                            summary.turn = scan.turn;
                        }
                    }
                    "claude" => {
                        if let Some(ts) = &scan.activity_at {
                            summary.updated = ts.clone();
                        }
                        if let Some(agent) = &mut summary.agent {
                            agent.open_turn = matches!(scan.turn, Some("working" | "waiting"));
                        } else {
                            summary.turn = scan.turn;
                        }
                    }
                    "omp" => {
                        if let Some(ts) = &scan.activity_at {
                            summary.updated = ts.clone();
                        }
                        if let Some(agent) = &mut summary.agent {
                            agent.open_turn = matches!(scan.turn, Some("working"));
                        } else {
                            summary.turn = scan.turn;
                        }
                    }
                    "codebuddy" | "droid" => {
                        if let Some(ts) = &scan.activity_at {
                            summary.updated = ts.clone();
                        }
                    }
                    _ => {}
                }
                turn_scan = Some(scan);
            }
            Err(error) => {
                crate::log::warn(
                    "native_state.read_failed",
                    serde_json::json!({
                        "source": candidate.source, "error": error.to_string(),
                    }),
                );
                summary = unreadable(candidate);
                transient = true;
            }
        }
    }
    // Grok `size` is the whole session directory (updates.jsonl,
    // events, tool definitions…), refreshed with the summary/chat stamps
    // exactly as here: the cached summary carries the size read with it.
    if candidate.source == "grok"
        && let Some(size) = directory_size(&candidate.root, &candidate.path)
    {
        summary.size = size;
    }
    let mut events_stamp = candidate.key().events_stamp;
    if candidate.source == "grok" {
        match read_data(&candidate.root, &candidate.path.join("events.jsonl")) {
            FileRead::Data {
                head,
                tail,
                tail_start,
                stamp,
            } => {
                events_stamp = Some(stamp);
                let events = DataFile {
                    head: head
                        .as_deref()
                        .unwrap_or_else(|| &tail[..tail.len().min(HEAD_BYTES as usize)]),
                    tail: &tail,
                    tail_start,
                    stamp,
                };
                if let Some(updated) = summary::grok::activity_updated(&events) {
                    summary.updated = updated;
                }
            }
            FileRead::Unreadable => transient = true,
            FileRead::Vanished => events_stamp = None,
        }
    }
    let kiro_identity = if candidate.source == "kiro" {
        sidecar
            .as_ref()
            .and_then(|(bytes, _, _)| bytes.as_deref())
            .and_then(kiro_identity_from_bytes)
    } else {
        None
    };
    Some(ReadOutcome {
        key: CacheKey {
            events_stamp,
            stamp: data.as_ref().map(|(_, _, _, stamp)| *stamp),
            summary_stamp: sidecar.as_ref().and_then(|(_, stamp, _)| *stamp),
        },
        summary: Arc::new(summary),
        native_state: turn_scan,
        kiro_identity,
        transient,
    })
}

/// A row for a file that exists but cannot be read (permissions, I/O).
fn unreadable(candidate: &Discovered) -> RowSummary {
    let mut summary = summary::summarize(&Input {
        source: candidate.source,
        path: &candidate.path,
        agent_id: candidate.agent_id.as_deref(),
        data: None,
        sidecar: None,
    });
    summary.size = candidate.stamp.map_or(0, |stamp| stamp.size);
    if let Some(stamp) = candidate.stamp {
        summary.created = summary::iso_seconds(stamp.mtime_ns);
        summary.updated = summary.created.clone();
    }
    summary.unsupported = Some("会话文件暂时不可读取".to_owned());
    summary.warnings.clear();
    summary
}

/// Read only the record immediately before a declared generation boundary.
/// A byte offset alone can also fit an older, larger rollout; the native
/// ordinal proves which physical prefix the continuation actually names.
pub(super) fn prefix_ordinal(entry: &CandidateRef, cut: u64) -> Option<u64> {
    let stamp = entry.stamp?;
    if cut == 0 || cut > stamp.size {
        return None;
    }
    let mut file = open_indexed(&entry.root, &entry.data).ok()?;
    if Stamp::of(&Metadata::from_file(&file).ok()?) != stamp {
        return None;
    }
    let mut size = 4096_u64.min(cut);
    loop {
        let start = cut - size;
        let bytes = read_exact_at(&mut file, start, size).ok()?;
        if bytes.last() != Some(&b'\n') {
            return None;
        }
        let line = &bytes[..bytes.len() - 1];
        let begin = memchr::memrchr(b'\n', line).map(|i| i + 1);
        if begin.is_some() || start == 0 {
            let record: Value = serde_json::from_slice(&line[begin.unwrap_or(0)..]).ok()?;
            if Stamp::of(&Metadata::from_file(&file).ok()?) != stamp {
                return None;
            }
            return record["ordinal"].as_u64()?.checked_add(1);
        }
        size = size.saturating_mul(2).min(cut);
    }
}

/// One-byte probe: is `cut` a line boundary of the parent at this stamp?
pub(super) fn check_cut(root: &Path, data: &Path, stamp: Stamp, cut: u64) -> CutCheck {
    if cut > stamp.size {
        return CutCheck::BeyondEnd;
    }
    if cut == 0 {
        return CutCheck::Boundary;
    }
    let Ok(mut file) = open_indexed(root, data) else {
        return CutCheck::Unreadable;
    };
    let Ok(meta) = Metadata::from_file(&file) else {
        return CutCheck::Unreadable;
    };
    if Stamp::of(&meta) != stamp {
        return CutCheck::Unreadable;
    }
    match read_exact_at(&mut file, cut - 1, 1) {
        Ok(byte) if byte == b"\n" => CutCheck::Boundary,
        Ok(byte) if byte.len() == 1 => CutCheck::NotBoundary,
        _ => CutCheck::Unreadable,
    }
}
