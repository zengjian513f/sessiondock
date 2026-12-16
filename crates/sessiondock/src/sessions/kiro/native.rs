//! Read-only V3 history observation. Identity still comes from the ACP catalog.
use super::{Catalog, FORMAT, publish, save};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, time::SystemTime};

pub(super) type Version = (Stamp, Stamp);
type Stamp = (u64, Option<SystemTime>);
fn stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.len(), m.modified().ok()))
}

impl Catalog {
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
                if self.native_observed.lock().unwrap().get(&messages_path) == Some(&version) {
                    continue;
                }
                let Ok(bytes) = std::fs::read(&summary_path) else {
                    continue;
                };
                let Ok(meta) = serde_json::from_slice::<Value>(&bytes) else {
                    continue;
                };
                if meta["id"] != sid || meta["dataModelVersion"] != 1 {
                    continue;
                }
                let Ok(bytes) = std::fs::read(&messages_path) else {
                    continue;
                };
                // An unfinished final record is retried on the next observation.
                let end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
                let records = bytes[..end]
                    .split(|b| *b == b'\n')
                    .filter(|line| !line.is_empty())
                    .map(serde_json::from_slice::<Value>)
                    .collect::<Result<Vec<_>, _>>();
                let Ok(records) = records else { continue };
                if stamp(&summary_path).zip(stamp(&messages_path)) != Some(version) {
                    continue;
                }
                let items = project(&records);
                let mut out = Vec::new();
                for item in items {
                    serde_json::to_writer(&mut out, &json!({"format":FORMAT,"item":item}))
                        .map_err(|e| e.to_string())?;
                    out.push(b'\n');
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
                if observed.get(&messages_path) == Some(&version) {
                    continue;
                }
                self.flush_summary(&mut writes, entry)?;
                publish(&entry.path.join("messages.jsonl"), &out)?;
                let path = entry.path.join("summary.json");
                let mut summary: Value =
                    serde_json::from_slice(&std::fs::read(&path).map_err(|e| e.to_string())?)
                        .map_err(|e| e.to_string())?;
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
                save(&path, &summary)?;
                observed.insert(messages_path, version);
            }
        }
        Ok(())
    }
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

fn project(records: &[Value]) -> Vec<Value> {
    let mut items: Vec<Value> = Vec::new();
    let mut tools = BTreeMap::<String, usize>::new();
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
                    if let Some(index) = tools.get(call) {
                        items[*index] = item;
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
                    && let Some(index) = tools.get(call)
                {
                    let item = &mut items[*index];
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
    items
}
