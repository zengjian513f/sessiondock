//! Agy's SQLite step metadata identifies the current use of a step index.

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};

fn varint(bytes: &mut &[u8]) -> Option<u64> {
    let mut value = 0;
    for shift in (0..70).step_by(7) {
        let (&byte, rest) = bytes.split_first()?;
        *bytes = rest;
        if shift == 63 && byte > 1 {
            return None;
        }
        value |= u64::from(byte & 127) << shift;
        if byte < 128 {
            return Some(value);
        }
    }
    None
}

pub(crate) fn bytes_field(mut bytes: &[u8], wanted: u64) -> Option<&[u8]> {
    bytes_fields(&mut bytes).find_map(|(field, value)| (field == wanted).then_some(value))
}

fn bytes_fields<'a, 's>(bytes: &'s mut &'a [u8]) -> impl Iterator<Item = (u64, &'a [u8])> + 's {
    std::iter::from_fn(move || {
        loop {
            let tag = varint(bytes)?;
            let length = match tag & 7 {
                0 => {
                    varint(bytes)?;
                    continue;
                }
                1 => 8,
                2 => usize::try_from(varint(bytes)?).ok()?,
                5 => 4,
                _ => return None,
            };
            let (value, rest) = bytes.split_at_checked(length)?;
            *bytes = rest;
            if tag & 7 == 2 {
                return Some((tag >> 3, value));
            }
        }
    })
}

fn created_second(metadata: Option<&[u8]>) -> Option<i64> {
    // Cascade step metadata field 1 is created_at (google.protobuf.Timestamp).
    // Timestamp seconds are field 1. Omitted seconds represent the epoch.
    let mut timestamp = bytes_field(metadata?, 1)?;
    while !timestamp.is_empty() {
        match varint(&mut timestamp)? {
            8 => return Some(varint(&mut timestamp)? as i64),
            16 => {
                varint(&mut timestamp)?;
            }
            _ => return None,
        }
    }
    Some(0)
}

pub(crate) fn record_created_second(record: &Value) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(record["created_at"].as_str()?)
        .ok()
        .map(|time| time.timestamp())
}

pub(crate) struct ToolRows(Connection);

impl ToolRows {
    pub(crate) fn open(path: &Path) -> rusqlite::Result<Self> {
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(std::time::Duration::ZERO)?;
        Ok(Self(db))
    }

    pub(super) fn current_steps(&self) -> rusqlite::Result<BTreeMap<i64, Option<i64>>> {
        let mut query = self
            .0
            .prepare_cached("SELECT idx, metadata FROM steps")
            .or_else(|_| self.0.prepare_cached("SELECT idx, NULL FROM steps"))?;
        query
            .query_map([], |row| {
                Ok((row.get(0)?, created_second(row.get_ref(1)?.as_blob().ok())))
            })?
            .collect()
    }

    /// CascadeStepMetadata.tool_call is field 4; its ToolCall ID is field 1.
    pub(crate) fn execution(&self, index: i64) -> Option<(String, Option<i64>)> {
        self.0
            .prepare_cached("SELECT metadata FROM steps WHERE idx = ?1")
            .ok()?
            .query_row([index], |row| {
                let metadata = row.get_ref(0)?.as_blob().ok();
                Ok(metadata.and_then(|metadata| {
                    let id = tool_call_id(bytes_field(metadata, 4)?)?;
                    Some((id.to_owned(), created_second(Some(metadata))))
                }))
            })
            .ok()
            .flatten()
    }

    pub(super) fn annotate(&self, index: i64, created: Option<i64>, record: &mut Value) -> bool {
        if record["type"] == "PLANNER_RESPONSE"
            && let Some(calls) = record["tool_calls"].as_array_mut()
            && !calls.is_empty()
        {
            let Ok(mut query) = self.0.prepare_cached(
                "SELECT step_payload, metadata FROM steps WHERE idx = ?1 AND step_type = 15 AND step_format = 0",
            ) else {
                return false;
            };
            let Ok(Some(ids)) = query.query_row([index], |row| {
                let native = created_second(row.get_ref(1)?.as_blob().ok());
                if native.is_none() || native != created {
                    return Ok(None);
                }
                Ok(row
                    .get_ref(0)?
                    .as_blob()
                    .ok()
                    .and_then(|payload| planner_call_ids(payload, calls)))
            }) else {
                return false;
            };
            for (call, id) in calls.iter_mut().zip(ids) {
                call["sessiondock_call_id"] = id.into();
            }
            true
        } else if record["type"] == "GENERIC"
            && let Some((id, Some(native))) = self.execution(index)
            && Some(native) == created
        {
            record["sessiondock_call_id"] = id.into();
            true
        } else {
            false
        }
    }
}

fn tool_call_id(call: &[u8]) -> Option<&str> {
    std::str::from_utf8(bytes_field(call, 1)?)
        .ok()
        .filter(|id| !id.is_empty())
}

fn planner_call_ids(payload: &[u8], calls: &[Value]) -> Option<Vec<String>> {
    // PlannerResponse (20) carries repeated ToolCalls (7). Match the same
    // planner's JSON name and arguments before exposing each native ID.
    let mut planner = bytes_field(payload, 20)?;
    let tools: Vec<_> = bytes_fields(&mut planner)
        .filter_map(|(field, value)| (field == 7).then_some(value))
        .collect();
    if tools.len() != calls.len() {
        return None;
    }
    tools
        .into_iter()
        .zip(calls)
        .map(|(tool, call)| {
            let name = std::str::from_utf8(bytes_field(tool, 2)?).ok()?;
            let args = serde_json::from_slice::<Value>(bytes_field(tool, 3)?).ok()?;
            (call["name"] == name && call["args"] == args)
                .then(|| tool_call_id(tool).map(str::to_owned))
                .flatten()
        })
        .collect()
}

#[derive(Default)]
pub(crate) struct InputRevisions(BTreeMap<i64, (i64, i64)>);

impl InputRevisions {
    pub(crate) fn observe(&mut self, index: i64, created: i64) {
        let (first, last) = self.0.entry(index).or_insert((created, created));
        *first = (*first).min(created);
        *last = (*last).max(created);
    }

    pub(crate) fn replacements(&self) -> impl Iterator<Item = (i64, i64)> + '_ {
        self.0
            .iter()
            .filter_map(|(&index, &(first, last))| (first < last).then_some((index, last)))
    }

    pub(crate) fn rewinds(&self, is_current: impl Fn(i64, i64) -> bool) -> BTreeMap<i64, i64> {
        let mut boundaries = BTreeMap::new();
        let mut newest = i64::MIN;
        for (index, created) in self.replacements() {
            if created > newest && is_current(index, created) {
                boundaries.insert(index, created);
                newest = created;
            }
        }
        boundaries
    }
}

pub(crate) fn created_seconds(
    path: &Path,
    indices: Vec<i64>,
) -> rusqlite::Result<BTreeMap<i64, i64>> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut query = db.prepare("SELECT metadata FROM steps WHERE idx = ?1")?;
    let mut times = BTreeMap::new();
    for index in indices {
        if let Some(Some(time)) = query
            .query_row([index], |row| {
                Ok(created_second(row.get_ref(0)?.as_blob().ok()))
            })
            .optional()?
        {
            times.insert(index, time);
        }
    }
    Ok(times)
}
