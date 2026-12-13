//! Serialized message bytes of one projected file, kept next to its events
//! so a hot read splices cached JSON instead of cloning and re-serializing
//! every message (docs/read-model.md "视图字节缓存").
//!
//! The unit is one `Vec<Event>` (a parsed leaf, or the inherited prefix of a
//! view): every non-status message's exact `serde_json::to_vec` output is
//! stored back to back, comma-separated, with per-message offsets, so any
//! contiguous range of non-status positions is one `memcpy`. Status events
//! are kept separately (they never enter a `messages` array but do enter the
//! semantic digest). Events whose projection is not a pure function of the
//! event — typed images (descriptor registration is a per-request side
//! effect, and more than sixteen mint a grant) or text-discovered file
//! references (fresh file tokens) — are flagged `special` and projected per
//! request exactly as before; their message bytes are still cached for the
//! page budget and the digest.
//!
//! Bytes are optional: shared inherited-prefix accounting computes the digest
//! and weight in one streaming pass without retaining bytes. Cold search leaves
//! detail encoding entirely to a later history open.

use std::sync::Arc;

use serde_json::Value;
use sha1::{Digest, Sha1};

use super::Event;

/// One projected event as the encoder saw it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Entry {
    pub end: u64,
    /// Non-status position (index into the `messages` array of a full read),
    /// or the status slot.
    pub slot: usize,
    pub status: bool,
    /// Typed images or text-discovered references: projected per request.
    pub special: bool,
    pub counted: bool,
    /// Text-discovered image references (`media::discover`), for the page budget.
    pub discovered: usize,
    /// `serde_json::to_vec(&event.message).len()`, without any media field.
    pub message_len: usize,
}

type DigestCheckpoint = (usize, usize, usize, Sha1);

#[derive(Debug, Default)]
pub(crate) struct EncodedEvents {
    entries: Vec<Entry>,
    /// Entry index of each non-status position.
    messages: Vec<usize>,
    counted: usize,
    first_user: Option<usize>,
    last_status: Option<usize>,
    ordered: bool,
    /// Sparse states of the same semantic digest used for the committed
    /// checkpoint: `(event_idx, total_len_before, counted_before, digest_state)`.
    /// A state includes all entries before its event index.
    digest_checkpoints: Vec<DigestCheckpoint>,
    /// Non-status messages, comma-separated, when retained.
    bytes: Option<Vec<u8>>,
    /// Start of each non-status message in `bytes`, plus a sentinel of
    /// `bytes.len() + 1` so `starts[i + 1] - 1` is always the end of `i`.
    starts: Vec<usize>,
    /// Back-to-back status message bytes, when retained (digest input only).
    status_bytes: Option<Vec<u8>>,
    /// Start of each status message in `status_bytes`, plus a sentinel of
    /// `status_bytes.len()` when retained.
    status_starts: Vec<usize>,
    /// Σ `message_len`: the serialized-message accounting of the view LRU.
    total_len: usize,
    /// `projection_digest` of every event (the committed semantic digest).
    digest: String,
}

fn same_message(a: &Arc<Value>, b: &Arc<Value>) -> bool {
    Arc::ptr_eq(a, b) || same_value(a, b)
}

/// Order-sensitive structural equality: two values serialize identically iff
/// this holds (`serde_json::Value::eq` ignores object key order and folds
/// `-0.0`/`0.0`, neither of which is byte-identical output).
pub(crate) fn same_value(a: &Value, b: &Value) -> bool {
    if std::ptr::eq(a, b) {
        return true;
    }
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b.iter())
                    .all(|((ka, va), (kb, vb))| ka == kb && same_value(va, vb))
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| same_value(x, y))
        }
        (Value::Number(a), Value::Number(b)) => match (a.as_f64(), b.as_f64()) {
            (Some(x), Some(y)) if a.is_f64() || b.is_f64() => {
                a.is_f64() == b.is_f64() && x.to_bits() == y.to_bits()
            }
            _ => a == b,
        },
        _ => a == b,
    }
}

fn same_media(a: &[crate::media::NativeImage], b: &[crate::media::NativeImage]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|(x, y)| x.semantic_key() == y.semantic_key())
}

/// The previous encoding of the same file, whose unchanged prefix messages
/// may be copied instead of re-serialized.
pub(crate) struct Previous<'a> {
    pub events: &'a [Event],
    pub encoded: &'a EncodedEvents,
}

impl EncodedEvents {
    /// Encode `events` (retaining the bytes when `retain`). With `previous`,
    /// a message whose event is structurally identical (same `end`, same
    /// message tree, same media semantics) to the one at the same index of the
    /// previous parse copies its cached bytes: an append re-serializes only
    /// the new tail and any earlier message the projection amended, while
    /// recovering the semantic digest from the latest unchanged checkpoint.
    pub(crate) fn build(
        events: &[Event],
        retain: bool,
        previous: Option<Previous<'_>>,
    ) -> Result<Self, serde_json::Error> {
        let previous = previous.filter(|previous| previous.encoded.bytes.is_some());
        let mut entries = Vec::with_capacity(events.len());
        let mut messages = Vec::with_capacity(events.len());
        let byte_cap = if !retain {
            0
        } else if let Some(prev) = &previous {
            prev.encoded
                .bytes
                .as_ref()
                .map_or(0, Vec::len)
                .saturating_add(4096)
        } else {
            events.len().saturating_mul(256)
        };
        let mut bytes = Vec::with_capacity(byte_cap);
        let mut starts = Vec::with_capacity(if retain { events.len() + 1 } else { 0 });
        let (status_byte_cap, status_starts_cap) = if !retain {
            (0, 0)
        } else if let Some(prev) = &previous {
            (
                prev.encoded
                    .status_bytes
                    .as_ref()
                    .map_or(0, Vec::len)
                    .saturating_add(512),
                prev.encoded.status_starts.len().saturating_add(8),
            )
        } else {
            (0, 1)
        };
        let mut status_bytes = Vec::with_capacity(status_byte_cap);
        let mut status_starts = Vec::with_capacity(status_starts_cap);
        let mut status_count = 0usize;
        let mut scratch = Vec::new();
        let mut total_len = 0usize;
        let mut digest = Sha1::new();
        let mut digest_checkpoints = Vec::new();
        let mut checkpoint_bytes = 0usize;
        let mut checkpoint_events = 0usize;
        let mut counted = 0usize;
        let mut first_user = None;
        let mut last_status = None;
        let mut previous_end = 0u64;
        let mut ordered = true;
        let mut start_index = 0usize;

        if retain
            && let Some(prev) = &previous
            && prev.encoded.ordered
            && let (Some(prev_bytes), Some(prev_status_bytes)) = (
                prev.encoded.bytes.as_ref(),
                prev.encoded.status_bytes.as_ref(),
            )
        {
            let limit = prev
                .events
                .len()
                .min(prev.encoded.entries.len())
                .min(events.len());
            let mut matched = 0usize;
            while matched < limit {
                let old = &prev.events[matched];
                let event = &events[matched];
                if old.end != event.end
                    || !same_media(&old.media, &event.media)
                    || !same_message(&old.message, &event.message)
                {
                    break;
                }
                matched += 1;
            }
            if matched > 0 {
                entries.extend_from_slice(&prev.encoded.entries[..matched]);
                let msg_count = prev.encoded.messages.partition_point(|&idx| idx < matched);
                status_count = matched - msg_count;
                messages.extend_from_slice(&prev.encoded.messages[..msg_count]);
                if msg_count > 0 {
                    starts.extend_from_slice(&prev.encoded.starts[..msg_count]);
                    let byte_len = prev.encoded.starts[msg_count] - 1;
                    bytes.extend_from_slice(&prev_bytes[..byte_len]);
                }
                if status_count > 0 {
                    status_starts.extend_from_slice(&prev.encoded.status_starts[..status_count]);
                    let status_byte_len = prev.encoded.status_starts[status_count];
                    status_bytes.extend_from_slice(&prev_status_bytes[..status_byte_len]);
                }
                first_user = prev.encoded.first_user.filter(|&slot| slot < msg_count);
                last_status = match prev.encoded.last_status {
                    None => None,
                    Some(idx) if idx < matched => Some(idx),
                    Some(_) => entries.iter().rposition(|entry| entry.status),
                };
                previous_end = entries[matched - 1].end;

                let cp_count = prev
                    .encoded
                    .digest_checkpoints
                    .partition_point(|(idx, _, _, _)| *idx <= matched);
                digest_checkpoints.extend_from_slice(&prev.encoded.digest_checkpoints[..cp_count]);
                let cp_index = if let Some((idx, len_before, counted_before, state)) =
                    digest_checkpoints.last()
                {
                    total_len = *len_before;
                    counted = *counted_before;
                    digest = state.clone();
                    *idx
                } else {
                    0
                };
                checkpoint_events = cp_index;
                checkpoint_bytes = total_len;
                for (entry, event) in entries[cp_index..matched]
                    .iter()
                    .zip(&events[cp_index..matched])
                {
                    counted += usize::from(entry.counted);
                    total_len = total_len.saturating_add(entry.message_len);
                    let encoded = if entry.status {
                        prev.encoded
                            .status(entry.slot)
                            .expect("retained prefix status")
                    } else {
                        prev.encoded
                            .message(entry.slot)
                            .expect("retained prefix message")
                    };
                    digest.update(entry.end.to_le_bytes());
                    digest.update((encoded.len() as u64).to_le_bytes());
                    digest.update(encoded);
                    for image in &event.media {
                        digest.update(image.semantic_key().as_bytes());
                    }
                }
                start_index = matched;
            }
        }

        for (index, event) in events.iter().enumerate().skip(start_index) {
            let status = event.message["role"] == "status";
            ordered &= previous_end <= event.end;
            previous_end = event.end;
            let reusable = previous.as_ref().and_then(|previous| {
                let old = previous.events.get(index)?;
                let entry = previous.encoded.entries.get(index)?;
                (entry.status == status
                    && old.end == event.end
                    && same_media(&old.media, &event.media)
                    && same_message(&old.message, &event.message))
                .then_some(())?;
                let cached = if status {
                    previous.encoded.status(entry.slot)?
                } else {
                    previous.encoded.message(entry.slot)?
                };
                Some((cached, *entry))
            });
            let (encoded, entry) = match reusable {
                Some((cached, entry)) => (cached, entry),
                None => {
                    scratch.clear();
                    serde_json::to_writer(&mut scratch, &event.message)?;
                    let discovered = if status {
                        0
                    } else {
                        crate::media::discover(&event.message).len()
                    };
                    let is_counted = !status && event.message["counted"] != false;
                    (
                        scratch.as_slice(),
                        Entry {
                            end: event.end,
                            slot: 0,
                            status,
                            special: !event.media.is_empty() || discovered > 0,
                            counted: is_counted,
                            discovered,
                            message_len: scratch.len(),
                        },
                    )
                }
            };
            let mut entry = entry;
            digest.update(event.end.to_le_bytes());
            digest.update((encoded.len() as u64).to_le_bytes());
            digest.update(encoded);
            for image in &event.media {
                digest.update(image.semantic_key().as_bytes());
            }
            total_len = total_len.saturating_add(encoded.len());
            if status {
                last_status = Some(index);
                entry.slot = status_count;
                status_count += 1;
                if retain {
                    status_starts.push(status_bytes.len());
                    status_bytes.extend_from_slice(encoded);
                }
            } else {
                entry.slot = messages.len();
                counted += usize::from(entry.counted);
                if first_user.is_none() && event.message["role"] == "user" {
                    first_user = Some(entry.slot);
                }
                messages.push(index);
                if retain {
                    if !starts.is_empty() {
                        bytes.push(b',');
                    }
                    starts.push(bytes.len());
                    bytes.extend_from_slice(encoded);
                }
            }
            entries.push(entry);
            let next = index + 1;
            if retain
                && ordered
                && (total_len - checkpoint_bytes >= 256 * 1024 || next - checkpoint_events >= 1024)
            {
                digest_checkpoints.push((next, total_len, counted, digest.clone()));
                checkpoint_bytes = total_len;
                checkpoint_events = next;
            }
        }
        if retain {
            starts.push(bytes.len() + 1);
            status_starts.push(status_bytes.len());
        }
        Ok(Self {
            entries,
            messages,
            counted,
            first_user,
            last_status,
            ordered,
            digest_checkpoints,
            bytes: retain.then_some(bytes),
            starts,
            status_bytes: retain.then_some(status_bytes),
            status_starts,
            total_len,
            digest: format!("{:x}", digest.finalize()),
        })
    }

    /// The committed semantic digest (`projection_digest(events, committed)`).
    pub(crate) fn digest(&self) -> &str {
        &self.digest
    }

    /// Σ serialized message bytes (the view LRU's accounting unit).
    pub(crate) fn total_len(&self) -> usize {
        self.total_len
    }

    /// Non-status messages.
    pub(crate) fn message_count(&self) -> usize {
        self.messages.len()
    }

    pub(crate) fn counted(&self) -> usize {
        self.counted
    }

    pub(crate) fn first_user(&self) -> Option<usize> {
        self.first_user
    }

    pub(crate) fn last_status(&self) -> Option<usize> {
        self.last_status
    }

    pub(crate) fn ordered(&self) -> bool {
        self.ordered
    }

    /// Providers emit events in native record-offset order. Status filtering
    /// preserves that order and all messages from a record share its end.
    pub(crate) fn message_count_through(&self, end: u64) -> usize {
        self.messages
            .partition_point(|&index| self.entries[index].end <= end)
    }

    /// The entry of non-status position `position`.
    pub(crate) fn message_entry(&self, position: usize) -> Option<&Entry> {
        self.entries.get(*self.messages.get(position)?)
    }

    /// The index in the encoded event list of non-status position `position`.
    pub(crate) fn event_index(&self, position: usize) -> Option<usize> {
        self.messages.get(position).copied()
    }

    /// The exact serialized message at non-status position `position`
    /// (`None` when bytes are not retained).
    pub(crate) fn message(&self, position: usize) -> Option<&[u8]> {
        let bytes = self.bytes.as_ref()?;
        let start = *self.starts.get(position)?;
        let end = self.starts[position + 1] - 1;
        Some(&bytes[start..end])
    }

    /// The comma-joined messages of non-status positions `range`
    /// (`None` when bytes are not retained or the range is empty).
    pub(crate) fn messages(&self, range: std::ops::Range<usize>) -> Option<&[u8]> {
        if range.is_empty() || range.end > self.messages.len() {
            return None;
        }
        let bytes = self.bytes.as_ref()?;
        Some(&bytes[self.starts[range.start]..self.starts[range.end] - 1])
    }

    fn status(&self, slot: usize) -> Option<&[u8]> {
        let bytes = self.status_bytes.as_ref()?;
        let start = *self.status_starts.get(slot)?;
        let end = *self.status_starts.get(slot + 1)?;
        Some(&bytes[start..end])
    }

    /// `projection_digest(events, end)` from the cached bytes (`None` when
    /// bytes are not retained; the caller re-serializes then).
    pub(crate) fn digest_upto(&self, events: &[Event], end: u64) -> Option<String> {
        self.status_bytes.as_ref()?;
        self.bytes.as_ref()?;
        let (start, stop, mut digest) = if self.ordered {
            let stop = self.entries.partition_point(|entry| entry.end <= end);
            let checkpoint = self
                .digest_checkpoints
                .partition_point(|(index, _, _, _)| *index <= stop);
            let (start, digest) = self.digest_checkpoints[..checkpoint].last().map_or_else(
                || (0, Sha1::new()),
                |(index, _, _, state)| (*index, state.clone()),
            );
            (start, stop, digest)
        } else {
            (0, self.entries.len(), Sha1::new())
        };
        for (entry, event) in self.entries[start..stop].iter().zip(&events[start..stop]) {
            if entry.end > end {
                continue;
            }
            digest.update(entry.end.to_le_bytes());
            digest.update((entry.message_len as u64).to_le_bytes());
            if entry.status {
                digest.update(self.status(entry.slot)?);
            } else {
                digest.update(self.message(entry.slot)?);
            }
            for image in &event.media {
                digest.update(image.semantic_key().as_bytes());
            }
        }
        Some(format!("{:x}", digest.finalize()))
    }
}
