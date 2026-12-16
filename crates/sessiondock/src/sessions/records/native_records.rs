//! Pull-based complete-record scanning. Large strings stay private spans; the
//! index observes the physical input before any provider interpretation.
use super::*;
use crate::media::{NativeImage, NativeSpan};
use scanner::Projection;
use std::io::{self, BufRead, BufReader, Cursor, Read};

/// Complete lines up to this size are decoded from their resident bytes; it
/// must not exceed the inline string threshold, or such a line could hold a
/// string the resident decoder would inline where the pull decoder would span.
const SMALL: usize = budgets::INLINE_STRING_BYTES;
mod replay_source;

// Keep the fields used by Codex image generation. Other item data duplicates
// response items or is telemetry. The scanner still validates every byte.
const CODEX_ITEM: Projection = Projection::Fields(&[
    ("type", Projection::All),
    ("kind", Projection::All),
    ("status", Projection::All),
    ("id", Projection::All),
    ("result", Projection::Fields(&[])),
]);

const CODEX_HISTORY: Projection = Projection::Except(&[(
    "payload",
    Some(Projection::Except(&[
        ("encrypted_content", None),
        ("item", Some(CODEX_ITEM)),
        ("replacement_history", None),
        ("replacement_history_metadata", None),
        ("retained_context", None),
    ])),
)]);

// CodeBuddy `file-history-snapshot` rows store file backup maps under
// top-level `snapshot` that no view, summary or media reader consumes.
const SNAPSHOT_HISTORY: Projection = Projection::Except(&[("snapshot", None)]);

// Claude tool results and progress rows duplicate full file/stdout payloads
// under top-level `toolUseResult` and `data`; `claude::background` only reads
// these 11 scalar task/schedule keys from `toolUseResult`.
const CLAUDE_TOOL_USE_RESULT: Projection = Projection::Fields(&[
    ("backgroundOutputPath", Projection::All),
    ("backgroundTaskId", Projection::All),
    ("clampedDelaySeconds", Projection::All),
    ("durable", Projection::All),
    ("id", Projection::All),
    ("nextFireAt", Projection::All),
    ("recurring", Projection::All),
    ("scheduledFor", Projection::All),
    ("stopped", Projection::All),
    ("taskId", Projection::All),
    ("task_id", Projection::All),
]);

const CLAUDE_HISTORY: Projection = Projection::Except(&[
    ("data", None),
    ("snapshot", None),
    ("toolUseResult", Some(CLAUDE_TOOL_USE_RESULT)),
]);

/// Why a complete line produced no row: not a JSON object (skipped and
/// counted), or a media failure that still fails the
/// session (KEEP).
enum Rejected {
    Invalid,
    Hard(String),
}

struct Observed<'a, R> {
    reader: R,
    index: &'a mut super::super::native_input::RawIndexBuilder,
    failure: &'a mut Option<SessionError>,
}
impl<R: Read> Read for Observed<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if let Some(error) = self.failure.as_ref() {
            return Err(io::Error::other(error.clone()));
        }
        let count = loop {
            match self.reader.read(buffer) {
                Ok(count) => break count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    let error = io_error(error);
                    *self.failure = Some(error.clone());
                    return Err(io::Error::other(error));
                }
            }
        };
        if let Err(error) = self.index.push(&buffer[..count]) {
            *self.failure = Some(error.clone());
            return Err(io::Error::other(error));
        }
        Ok(count)
    }
}
struct Line<'a, R> {
    reader: &'a mut R,
    consumed: u64,
    complete: bool,
}
impl<R: BufRead> Read for Line<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.complete || buffer.is_empty() {
            return Ok(0);
        }
        let available = self.reader.fill_buf()?;
        // Only the bytes this call can copy are searched for the LF; scanning
        // the whole buffered window per call made long lines quadratic.
        let window = &available[..available.len().min(buffer.len())];
        let count = memchr::memchr(b'\n', window).map_or(window.len(), |at| at + 1);
        buffer[..count].copy_from_slice(&available[..count]);
        self.complete = count > 0 && buffer[count - 1] == b'\n';
        self.reader.consume(count);
        self.consumed += count as u64;
        Ok(count)
    }
}
fn io_error(error: io::Error) -> SessionError {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<SessionError>())
        .cloned()
        .unwrap_or_else(|| SessionError::new(503, "原生记录读取失败，未发布不完整快照"))
}

pub(in crate::sessions) fn scan_native_records(
    reader: impl Read,
    decoder: &mut Decoder,
    probe: Option<u64>,
    candidate: &Candidate,
) -> Result<RawIndex, SessionError> {
    let mut index = super::super::native_input::RawIndexBuilder::new(probe)?;
    let codex = candidate.source == "codex";
    let claude = candidate.source == "claude";
    let codebuddy = candidate.source == "codebuddy";
    let projection = if codex {
        CODEX_HISTORY
    } else if claude {
        CLAUDE_HISTORY
    } else if codebuddy {
        SNAPSHOT_HISTORY
    } else {
        Projection::All
    };
    let mut failure = None;
    let result = (|| -> Result<(), SessionError> {
        let mut reader = BufReader::with_capacity(
            SMALL,
            Observed {
                reader,
                index: &mut index,
                failure: &mut failure,
            },
        );
        // Skipping AST decode is not skipping the raw index/hash. A stale skip
        // boundary is never accepted until the full old-prefix probe matches.
        // Consume directly from the 64 KiB BufReader window instead of copying
        // through `io::copy`'s 8 KiB stack buffer.
        let mut remaining = decoder.skip;
        while remaining > 0 {
            let available = reader.fill_buf().map_err(io_error)?;
            if available.is_empty() {
                break;
            }
            let take = (available.len() as u64).min(remaining) as usize;
            reader.consume(take);
            remaining -= take as u64;
        }
        decoder.offset = decoder.skip - remaining;
        let mut prefix = Vec::with_capacity(SMALL);
        loop {
            if reader.fill_buf().map_err(io_error)?.is_empty() {
                break;
            }
            let start = decoder.offset;
            let mut line = Line {
                reader: &mut reader,
                consumed: 0,
                complete: false,
            };
            if decoder.error.is_some() {
                io::copy(&mut line, &mut io::sink()).map_err(io_error)?;
                decoder.offset = start + line.consumed;
                continue;
            }
            prefix.clear();
            line.by_ref()
                .take(SMALL as u64)
                .read_to_end(&mut prefix)
                .map_err(io_error)?;
            if prefix.iter().all(u8::is_ascii_whitespace) && line.complete {
                decoder.offset = start + line.consumed;
                continue;
            }
            let decoded = if line.complete {
                // The serde path is faster for ordinary small rows. These
                // literal keys only select the decoder for bulky rows. The
                // structural parser decides which fields are actually at the
                // discarded position, including escaped and duplicate keys.
                (if prefix.len() >= 1024
                    && ((codex
                        && (memchr::memmem::find(&prefix, b"\"encrypted_content\"").is_some()
                            || memchr::memmem::find(&prefix, b"\"item\"").is_some()
                            || memchr::memmem::find(&prefix, b"\"replacement_history\"")
                                .is_some()))
                        || (claude
                            && (memchr::memmem::find(&prefix, b"\"toolUseResult\"").is_some()
                                || memchr::memmem::find(&prefix, b"\"snapshot\"").is_some()
                                || memchr::memmem::find(&prefix, b"\"data\"").is_some()))
                        || (codebuddy && memchr::memmem::find(&prefix, b"\"snapshot\"").is_some()))
                {
                    scanner::scan_projected(&prefix[..], projection)
                } else {
                    decode_record(&prefix)
                })
                .map(|value| (value, Vec::new()))
                .map_err(|_| Rejected::Invalid)
            } else {
                let input = Cursor::new(&prefix[..]).chain(&mut line);
                let document = scanner::scan_selected(input, record_limits(), projection);
                // Invalid JSON must still be drained through the physical LF.
                // EOF without LF never turns a partial record into a row/error.
                io::copy(&mut line, &mut io::sink()).map_err(io_error)?;
                let end = start + line.consumed;
                match document {
                    // An uncommitted tail is neither a row nor a skipped line.
                    _ if !line.complete => Err(Rejected::Invalid),
                    Ok(document) if document.stats.span_count > 0 => {
                        // Image spans leave the record; ordinary giant text
                        // is read back from its stamped, verified source range.
                        match replay_source::prepare(candidate, start, end, document.root)? {
                            Ok(prepared) => Ok(prepared),
                            Err(reason) => Err(Rejected::Hard(reason)),
                        }
                    }
                    Ok(document) => document
                        .into_value()
                        .map(|value| (value, Vec::new()))
                        .map_err(|_| Rejected::Invalid),
                    Err(_) => Err(Rejected::Invalid),
                }
            };
            decoder.offset = start + line.consumed;
            if !line.complete {
                break;
            }
            match decoded {
                Ok((row, sidecars)) if row.is_object() => {
                    // Saturating accounting; the cache applies its budget at
                    // `retain` (budgets are per cache, not global).
                    if decoder.track_weight {
                        decoder.weight = decoder
                            .weight
                            .saturating_add(value_weight(&row))
                            .saturating_add(32);
                        for sidecar in &sidecars {
                            decoder.weight =
                                decoder.weight.saturating_add(sidecar.retained_weight());
                        }
                        if !sidecars.is_empty() {
                            decoder.weight = decoder
                                .weight
                                .saturating_add(
                                    (sidecars.capacity() - sidecars.len()).saturating_mul(
                                        std::mem::size_of::<native_images::Sidecar>(),
                                    ),
                                )
                                .saturating_add(128); // outer ordered-map slot/bookkeeping
                        }
                    }
                    if !sidecars.is_empty() {
                        decoder.sidecars.insert(decoder.offset, sidecars);
                    }
                    decoder.records.push((row, decoder.offset));
                }
                Ok(_) | Err(Rejected::Invalid) => decoder.invalid += 1,
                Err(Rejected::Hard(reason)) => decoder.error = Some(reason),
            }
        }
        Ok(())
    })();
    if let Some(error) = failure {
        return Err(error);
    }
    result?;
    index.finish()
}
