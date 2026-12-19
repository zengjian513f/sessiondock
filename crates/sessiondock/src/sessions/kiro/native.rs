//! Read-only V3 history observation. Identity still comes from the ACP catalog.
use super::{Catalog, FORMAT, publish_mirror};
use crate::fingerprint::{Digest, Fingerprint};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    time::{Instant, SystemTime},
};

pub(super) type Version = (Stamp, Stamp);
pub(super) type Stamp = (u64, Option<SystemTime>);

const MAX_CACHED_PROJECTIONS: usize = 8;
const VERIFY_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Clone)]
struct CachedProjection {
    native_end: u64,
    prefix_digest: Digest,
    items: Vec<Value>,
    tools: BTreeMap<String, usize>,
    mirror_stamp: Option<Stamp>,
    last_used: Instant,
}

pub(super) struct Observed {
    version: Version,
    projection: Option<CachedProjection>,
}

fn stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.len(), m.modified().ok()))
}

fn file_stamp(file: &File) -> Option<Stamp> {
    let m = file.metadata().ok()?;
    Some((m.len(), m.modified().ok()))
}

fn serialize_items(items: &[Value]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    for item in items {
        serde_json::to_writer(&mut out, &json!({"format": FORMAT, "item": item}))
            .map_err(|e| e.to_string())?;
        out.push(b'\n');
    }
    Ok(out)
}

enum MirrorUpdate {
    Unchanged,
    Append {
        expected_mirror: Stamp,
        suffix: Vec<u8>,
    },
    Rewrite(Vec<u8>),
}

fn read_incremental(
    messages_path: &Path,
    expected_len: u64,
    previous: Option<CachedProjection>,
) -> Option<(CachedProjection, MirrorUpdate)> {
    let mut file = File::open(messages_path).ok()?;
    if let Some(mut state) = previous
        && expected_len >= state.native_end
    {
        // Verify the old prefix in 64 KiB chunks without re-parsing historical JSON.
        let mut fp = Fingerprint::new();
        let mut scratch = vec![0u8; VERIFY_CHUNK_BYTES];
        let mut remaining = state.native_end;
        let mut prefix_ok = true;
        while remaining > 0 {
            let want = (remaining as usize).min(scratch.len());
            let read = file.read(&mut scratch[..want]).ok()?;
            if read == 0 {
                prefix_ok = false;
                break;
            }
            fp.update(&scratch[..read]);
            remaining -= read as u64;
        }
        if prefix_ok && fp.finalize() == state.prefix_digest {
            let mut tail = Vec::new();
            file.read_to_end(&mut tail).ok()?;
            let tail_end = tail.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
            let records = tail[..tail_end]
                .split(|b| *b == b'\n')
                .filter(|line| !line.is_empty())
                .map(serde_json::from_slice::<Value>)
                .collect::<Result<Vec<_>, _>>()
                .ok()?;
            fp.update(&tail[..tail_end]);
            state.native_end += tail_end as u64;
            state.prefix_digest = fp.finalize();
            state.last_used = Instant::now();
            let old_len = state.items.len();
            let mutated_existing = apply_records(&mut state.items, &mut state.tools, &records);
            let update = if !mutated_existing && let Some(expected_mirror) = state.mirror_stamp {
                if state.items.len() == old_len {
                    MirrorUpdate::Unchanged
                } else {
                    let suffix = serialize_items(&state.items[old_len..]).ok()?;
                    MirrorUpdate::Append {
                        expected_mirror,
                        suffix,
                    }
                }
            } else {
                MirrorUpdate::Rewrite(serialize_items(&state.items).ok()?)
            };
            return Some((state, update));
        }
    }
    // Truncation, rewrite, or first observation: full parse and rewrite.
    let bytes = std::fs::read(messages_path).ok()?;
    let end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let records = bytes[..end]
        .split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
        .map(serde_json::from_slice::<Value>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let mut items = Vec::new();
    let mut tools = BTreeMap::new();
    apply_records(&mut items, &mut tools, &records);
    let out = serialize_items(&items).ok()?;
    let state = CachedProjection {
        native_end: end as u64,
        prefix_digest: Fingerprint::digest(&bytes[..end]),
        items,
        tools,
        mirror_stamp: None,
        last_used: Instant::now(),
    };
    Some((state, MirrorUpdate::Rewrite(out)))
}

fn try_append_mirror(path: &Path, expected: Stamp, suffix: &[u8]) -> Option<Stamp> {
    let mut file = OpenOptions::new().append(true).open(path).ok()?;
    if file_stamp(&file) != Some(expected) {
        return None;
    }
    file.write_all(suffix).ok()?;
    file.sync_data().ok()?;
    file_stamp(&file).or_else(|| stamp(path))
}

impl Catalog {
    pub(crate) fn rewind_before(
        &self,
        entry: &super::Entry,
        selected: &str,
    ) -> Result<Option<String>, String> {
        // Prefer native turn boundaries when the complete local transcript is present.
        if let Ok(buckets) = std::fs::read_dir(&self.native_root)
            && Path::new(&entry.sid).file_name() == Some(std::ffi::OsStr::new(&entry.sid))
        {
            for bucket in buckets.flatten() {
                let directory = bucket.path().join(&entry.sid);
                let Ok(summary) = std::fs::read(directory.join("session.json")) else {
                    continue;
                };
                let Ok(summary) = serde_json::from_slice::<Value>(&summary) else {
                    continue;
                };
                if summary["id"] == entry.sid
                    && summary["dataModelVersion"] == 1
                    && let Ok(file) = File::open(directory.join("messages.jsonl"))
                {
                    return rewind_boundary(file, selected, false);
                }
            }
        }
        let file = File::open(entry.path.join("messages.jsonl"))
            .map_err(|error| format!("Kiro 无法读取会话历史：{error}"))?;
        rewind_boundary(file, selected, true)
    }

    pub(super) fn observe_native(&self) -> Result<(), String> {
        // Only bucket/session level: never descend into snapshots or workspaces.
        let buckets = match std::fs::read_dir(&self.native_root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.to_string()),
        };
        let snapshot = self.manifest();
        if !snapshot
            .entries
            .values()
            .any(|e| !e.deleted && e.host_key.is_none())
        {
            return Ok(());
        }
        for bucket in buckets.flatten() {
            let Ok(dirs) = std::fs::read_dir(bucket.path()) else {
                continue;
            };
            for dir in dirs.flatten() {
                let sid = dir.file_name().to_string_lossy().into_owned();
                if !snapshot
                    .entries
                    .get(&sid)
                    .is_some_and(|e| !e.deleted && e.host_key.is_none())
                {
                    continue;
                }
                let dir_path = dir.path();
                let summary_path = dir_path.join("session.json");
                let messages_path = dir_path.join("messages.jsonl");
                let Some(version) = stamp(&summary_path).zip(stamp(&messages_path)) else {
                    continue;
                };
                let prev_projection = {
                    let observed = self.native_observed.lock().unwrap();
                    if let Some(prev) = observed.get(&messages_path) {
                        if prev.version == version {
                            continue;
                        }
                        prev.projection.clone()
                    } else {
                        None
                    }
                };
                let Ok(bytes) = std::fs::read(&summary_path) else {
                    continue;
                };
                let Ok(meta) = serde_json::from_slice::<Value>(&bytes) else {
                    continue;
                };
                if meta["id"] != sid || meta["dataModelVersion"] != 1 {
                    continue;
                }
                let Some((mut next_state, update)) =
                    read_incremental(&messages_path, version.1.0, prev_projection)
                else {
                    continue;
                };
                if stamp(&summary_path).zip(stamp(&messages_path)) != Some(version) {
                    continue;
                }
                // The writer lock also excludes SDK binding and projection publication.
                let mut writes = self.writes.lock().unwrap();
                self.sync_manifest(&mut writes)?;
                let manifest = self.manifest();
                let Some(entry) = manifest
                    .entries
                    .get(&sid)
                    .filter(|e| !e.deleted && e.host_key.is_none())
                else {
                    continue;
                };
                let mut observed = self.native_observed.lock().unwrap();
                if observed
                    .get(&messages_path)
                    .is_some_and(|prev| prev.version == version)
                {
                    continue;
                }
                self.flush_summary(&mut writes, entry)?;
                let mirror_messages = entry.path.join("messages.jsonl");
                match update {
                    MirrorUpdate::Unchanged
                        if next_state.mirror_stamp.is_some()
                            && stamp(&mirror_messages) == next_state.mirror_stamp => {}
                    MirrorUpdate::Append {
                        expected_mirror,
                        ref suffix,
                    } => {
                        if let Some(updated_stamp) =
                            try_append_mirror(&mirror_messages, expected_mirror, suffix)
                        {
                            next_state.mirror_stamp = Some(updated_stamp);
                        } else {
                            let full = serialize_items(&next_state.items)?;
                            publish_mirror(&mirror_messages, &full)?;
                            next_state.mirror_stamp = stamp(&mirror_messages);
                        }
                    }
                    MirrorUpdate::Unchanged => {
                        let full = serialize_items(&next_state.items)?;
                        publish_mirror(&mirror_messages, &full)?;
                        next_state.mirror_stamp = stamp(&mirror_messages);
                    }
                    MirrorUpdate::Rewrite(ref full) => {
                        publish_mirror(&mirror_messages, full)?;
                        next_state.mirror_stamp = stamp(&mirror_messages);
                    }
                }
                let path = entry.path.join("summary.json");
                let existing_summary_bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
                let mut summary: Value =
                    serde_json::from_slice(&existing_summary_bytes).map_err(|e| e.to_string())?;
                summary["history_synced"] = json!(true);
                summary["native_observed"] = json!(true);
                summary["native_status"] = meta["status"].clone();
                for (key, native) in [
                    ("model", "modelId"),
                    ("title", "title"),
                    ("created", "createdAt"),
                    ("updated", "lastModifiedAt"),
                ] {
                    if key == "title" {
                        if writes.renamed_during_list.contains(&sid) {
                            continue;
                        }
                        if let Some(title) = meta[native]
                            .as_str()
                            .map(str::trim)
                            .filter(|title| !title.is_empty())
                        {
                            summary["session"][key] = json!(title);
                        }
                        continue;
                    }
                    if !meta[native].is_null() {
                        summary["session"][key] = meta[native].clone();
                    }
                }
                let summary_bytes = serde_json::to_vec(&summary).map_err(|e| e.to_string())?;
                if summary_bytes != existing_summary_bytes {
                    publish_mirror(&path, &summary_bytes)?;
                }
                observed.insert(
                    messages_path,
                    Observed {
                        version,
                        projection: Some(next_state),
                    },
                );
                // Keep cached item projections bounded in memory while keeping
                // lightweight file versions for all observed sessions.
                let cached_count = observed
                    .values()
                    .filter(|entry| entry.projection.is_some())
                    .count();
                if cached_count > MAX_CACHED_PROJECTIONS
                    && let Some(oldest_key) = observed
                        .iter()
                        .filter_map(|(k, v)| {
                            v.projection.as_ref().map(|p| (k.clone(), p.last_used))
                        })
                        .min_by_key(|(_, used)| *used)
                        .map(|(k, _)| k)
                    && let Some(entry) = observed.get_mut(&oldest_key)
                {
                    entry.projection = None;
                }
            }
        }
        Ok(())
    }
}

fn rewind_boundary(file: File, selected: &str, projected: bool) -> Result<Option<String>, String> {
    let mut previous = None;
    let mut previous_user = false;
    let mut boundary_known = true;
    for line in BufReader::new(file).lines() {
        let record: Value = serde_json::from_str(&line.map_err(|error| error.to_string())?)
            .map_err(|error| error.to_string())?;
        let (role, id, steered) = if projected {
            let item = &record["item"];
            (
                item["role"].as_str(),
                item["message_id"].as_str(),
                item["steered"] == true,
            )
        } else {
            let payload = &record["payload"];
            (
                payload["type"].as_str(),
                record["id"].as_str(),
                payload["source"] == "steer",
            )
        };
        if id == Some(selected) && role == Some("user") {
            if !boundary_known || steered && previous_user {
                return Err("Kiro 无法确认这条消息之前的原生回退位置。".into());
            }
            return Ok(previous);
        }
        if (!projected && matches!(role, Some("assistant" | "turn_end")))
            || role == Some("user") && !steered
        {
            previous = id.filter(|id| !id.is_empty()).map(str::to_owned);
            previous_user = role == Some("user");
            boundary_known = previous.is_some();
        }
    }
    Err("Kiro 历史中未找到所选消息，请刷新后重试。".into())
}

fn is_image_block(value: &Value) -> bool {
    matches!(
        value["type"].as_str(),
        Some("image" | "input_image" | "image_url")
    ) || value.get("image_url").is_some()
}

fn extract_content(value: &Value) -> (String, Vec<Value>) {
    match value {
        Value::Null => (String::new(), Vec::new()),
        Value::String(text) => (text.clone(), Vec::new()),
        Value::Array(items) => {
            let mut texts = Vec::new();
            let mut images = Vec::new();
            for item in items {
                if let Some(text) = item.as_str() {
                    if !text.is_empty() {
                        texts.push(text.to_owned());
                    }
                } else if is_image_block(item) {
                    images.push(item.clone());
                } else if let Some(text) = item["text"].as_str() {
                    if !text.is_empty() {
                        texts.push(text.to_owned());
                    }
                } else if !item.is_null() {
                    texts.push(item.to_string());
                }
            }
            (texts.join("\n"), images)
        }
        Value::Object(_) if is_image_block(value) => (String::new(), vec![value.clone()]),
        Value::Object(_) => {
            if let Some(text) = value["text"].as_str() {
                (text.to_owned(), Vec::new())
            } else {
                (value.to_string(), Vec::new())
            }
        }
        _ => (value.to_string(), Vec::new()),
    }
}

/// Project `records` into `items`/`tools`, returning `true` if any item that
/// already existed before this call (`index < prior_len`) was mutated in place.
fn apply_records(
    items: &mut Vec<Value>,
    tools: &mut BTreeMap<String, usize>,
    records: &[Value],
) -> bool {
    let prior_len = items.len();
    let mut mutated_existing = false;
    for record in records {
        let p = &record["payload"];
        let id = record["id"].clone();
        let timestamp = record["timestamp"].clone();
        match p["type"].as_str().unwrap_or_default() {
            "user" | "assistant" => {
                let role = if p["operationType"] == "Reasoning" {
                    "thinking"
                } else {
                    p["type"].as_str().unwrap()
                };
                let (text, images) = extract_content(&p["content"]);
                let mut item = json!({
                    "id": id,
                    "message_id": id,
                    "role": role,
                    "text": text,
                    "timestamp": timestamp,
                });
                if !images.is_empty() {
                    item["content"] = Value::Array(images);
                }
                items.push(item);
            }
            "tool_call" => {
                let call = p["toolCallId"].as_str().unwrap_or_default();
                let item = json!({"id":id,"role":"tool","toolCallId":call,"tool_name":p["toolName"],"name":p["toolName"],
                    "tool_input":p["args"],"input":p["args"],"status":p["status"],"kind":p["kind"],"timestamp":timestamp});
                if !call.is_empty() {
                    if let Some(&index) = tools.get(call) {
                        items[index] = item;
                        if index < prior_len {
                            mutated_existing = true;
                        }
                    } else {
                        tools.insert(call.to_owned(), items.len());
                        items.push(item);
                    }
                } else {
                    items.push(item);
                }
            }
            "tool_result" => {
                let call = p["toolCallId"].as_str().unwrap_or_default();
                let (text, images) = extract_content(&p["content"]);
                let result_text = if text.is_empty() && !images.is_empty() {
                    "[图片]".to_owned()
                } else {
                    text
                };
                if !call.is_empty()
                    && let Some(&index) = tools.get(call)
                {
                    let item = &mut items[index];
                    item["tool_result"] = json!(result_text);
                    item["result"] = item["tool_result"].clone();
                    item["error"] = json!(p["success"] == false);
                    item["status"] = json!(if p["success"] == false {
                        "failed"
                    } else {
                        "completed"
                    });
                    if !images.is_empty() {
                        item["content"] = Value::Array(images);
                    }
                    if index < prior_len {
                        mutated_existing = true;
                    }
                } else {
                    let mut item = json!({
                        "id": id,
                        "role": "tool_result",
                        "toolCallId": call,
                        "call_id": call,
                        "text": result_text,
                        "error": p["success"] == false,
                        "timestamp": timestamp,
                    });
                    if !images.is_empty() {
                        item["content"] = Value::Array(images);
                    }
                    items.push(item);
                }
            }
            "error" => {
                let (text, _) = extract_content(
                    p.get("message")
                        .or_else(|| p.get("error"))
                        .unwrap_or(&p["content"]),
                );
                if !text.trim().is_empty() {
                    items.push(json!({
                        "id": id,
                        "role": "system",
                        "text": text,
                        "error": true,
                        "native_type": "error",
                        "timestamp": timestamp,
                    }));
                }
            }
            "system" => {
                let (text, images) = extract_content(&p["content"]);
                if !text.trim().is_empty() || !images.is_empty() {
                    let mut item = json!({
                        "id": id,
                        "role": "system",
                        "text": text,
                        "native_type": "system",
                        "timestamp": timestamp,
                    });
                    if !images.is_empty() {
                        item["content"] = Value::Array(images);
                    }
                    items.push(item);
                }
            }
            "checkpoint" => {
                let (text, _) = extract_content(p.get("summary").unwrap_or(&p["content"]));
                items.push(json!({
                    "id": id,
                    "role": "event",
                    "event_kind": "checkpoint",
                    "counted": false,
                    "text": if text.trim().is_empty() { "检查点".to_owned() } else { text },
                    "timestamp": timestamp,
                }));
            }
            _ => {}
        }
    }
    mutated_existing
}
