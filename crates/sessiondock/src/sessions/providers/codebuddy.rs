//! Projection of CodeBuddy's native transcript records. The wire shape is
//! OpenAI-Responses style: `message`, `reasoning`, `function_call`,
//! `function_call_result` plus bookkeeping kinds (docs/codebuddy.md).
use super::{Parser, clip, first_nonempty, normalized, string};
use crate::sessions::index::summary::codebuddy::real_user_text;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// Native bookkeeping kinds that carry no conversation content.
const BOOKKEEPING: [&str; 6] = [
    "file-history-snapshot",
    "custom-title",
    "ai-title",
    "topic",
    "session-meta",
    "resend-fork-notice",
];

pub(super) fn metadata(
    path: &Path,
    records: &[(Value, u64)],
    fallback: &str,
    active: Option<&std::collections::HashSet<String>>,
) -> Value {
    let stem = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let mut sid = stem.clone();
    let mut sid_seen = false;
    let mut cwd = String::new();
    let mut created = Value::Null;
    let mut updated = Value::Null;
    let mut model_ref: Option<&Value> = None;
    let mut first_user = String::new();
    let mut custom = String::new();
    let mut ai = String::new();
    for (record, _) in records {
        let on_active_branch = active.is_none_or(|ids| {
            record["id"]
                .as_str()
                .is_none_or(|id| ids.contains(id))
        });
        if !on_active_branch {
            continue;
        }
        let ts = normalized(&record["timestamp"]);
        if !ts.is_null() {
            if created.is_null() {
                created = ts.clone();
            }
            updated = ts;
        }
        if !sid_seen && let Some(value) = record["sessionId"].as_str().filter(|s| !s.is_empty()) {
            sid = value.to_owned();
            sid_seen = true;
        }
        if cwd.is_empty() {
            cwd = string(&record["cwd"]);
        }
        let candidate = &record["providerData"]["model"];
        if crate::sessions::providers::valid_native_model(candidate)
            && (record["type"] != "message" || record["role"] == "assistant")
        {
            model_ref = Some(candidate);
        }
        match record["type"].as_str().unwrap_or("") {
            "custom-title" => custom = string(&record["customTitle"]),
            "ai-title" => ai = string(&record["aiTitle"]),
            "message" if first_user.is_empty() => {
                if let Ok(Some(text)) = real_user_text(record) {
                    first_user = text;
                }
            }
            _ => {}
        }
    }
    let model = model_ref.cloned().unwrap_or(Value::Null);
    if let Some(identity) = records
        .iter()
        .rev()
        .filter(|(row, _)| row["type"] == "session-meta")
        .find_map(|(row, _)| row["sessionId"].as_str().filter(|s| !s.is_empty()))
    {
        sid = identity.to_owned();
    }
    let title = [custom, ai, first_user]
        .into_iter()
        .find(|title| !title.trim().is_empty())
        .unwrap_or(stem);
    if cwd.is_empty() {
        cwd = "(未知)".to_owned();
    }
    if created.is_null() {
        created = json!(fallback);
    }
    if updated.is_null() {
        updated = created.clone();
    }
    json!({"sid":sid,"title":clip(&title),"cwd":cwd,"created":created,"updated":updated,
        "model":model,"branch":Value::Null})
}

struct CronTask {
    expires: Option<i64>,
    entry: Value,
}

type ProjectSchedule = BTreeMap<String, Vec<CronTask>>;

// Cache only projected jobs. These bounds control retention, even when a
// native project has a large schedule or many projects are being read.
const CRON_PROJECTS: usize = 16;
const CRON_CACHE_FILE_BYTES: u64 = 1024 * 1024;
type CronCacheEntry = (PathBuf, crate::files::FileVersion, Arc<ProjectSchedule>);
static CRON_CACHE: Mutex<VecDeque<CronCacheEntry>> = Mutex::new(VecDeque::new());

/// The project's durable Cron store is shared, but each row may explicitly
/// name a conversation. Dedicated-agent jobs and legacy unbound jobs have no
/// evidence that they will run in the selected conversation.
pub(crate) fn background_timers(cwd: &Path, sid: &str) -> Vec<Value> {
    if !cwd.is_absolute() || sid.is_empty() {
        return Vec::new();
    }
    let path = cwd.join(".codebuddy").join("scheduled_tasks.json");
    let Some(schedule) = project_schedule(path) else {
        return Vec::new();
    };
    let now =
        chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).timestamp_millis();
    schedule
        .get(sid)
        .into_iter()
        .flatten()
        .filter(|task| task.expires.is_none_or(|expiry| expiry > now))
        .map(|task| task.entry.clone())
        .collect()
}

fn project_schedule(path: PathBuf) -> Option<Arc<ProjectSchedule>> {
    use crate::files::{FileBody, FileService, ReadOptions};

    let files = FileService::default();
    let target = files.navigation(path.to_str()?).ok()?;
    let response = files
        .read(
            target,
            &ReadOptions {
                download: true,
                ..Default::default()
            },
        )
        .ok()?;
    let FileBody::Reader(reader) = response.body else {
        return None;
    };
    let version = reader.checked_version().ok()?;
    let cacheable = reader.remaining() <= CRON_CACHE_FILE_BYTES;
    if cacheable {
        let mut cache = CRON_CACHE.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(index) = cache
            .iter()
            .position(|(key, stamp, _)| key == &path && stamp == &version)
        {
            let entry = cache.remove(index).expect("cached project");
            let schedule = entry.2.clone();
            cache.push_back(entry);
            return Some(schedule);
        }
    }

    let raw = serde_json::from_reader::<_, Value>(std::io::BufReader::new(reader)).ok()?;
    let mut schedule = ProjectSchedule::new();
    for task in raw["tasks"].as_array().into_iter().flatten() {
        if let Some((sid, task)) = cron_task(task) {
            schedule.entry(sid.to_owned()).or_default().push(task);
        }
    }
    let schedule = Arc::new(schedule);
    if cacheable {
        let mut cache = CRON_CACHE.lock().unwrap_or_else(|p| p.into_inner());
        cache.retain(|(key, _, _)| key != &path);
        if cache.len() == CRON_PROJECTS {
            cache.pop_front();
        }
        cache.push_back((path, version, schedule.clone()));
    }
    Some(schedule)
}

fn cron_task(task: &Value) -> Option<(&str, CronTask)> {
    if !task["agentId"].is_null() || task["enabled"] == false {
        return None;
    }
    let sid = task["sessionId"].as_str()?;
    let id = task["id"].as_str().filter(|id| !id.is_empty())?;
    let prompt = task["prompt"]
        .as_str()
        .filter(|prompt| !prompt.is_empty())?;
    let cron = task["cron"].as_str().filter(|cron| !cron.is_empty())?;
    let mut entry = json!({"task":id,"prompt":prompt,"schedule":cron});
    if let Some(created) = task["createdAt"]
        .as_i64()
        .and_then(chrono::DateTime::from_timestamp_millis)
    {
        entry["created_at"] = json!(created.to_rfc3339());
    }
    Some((
        sid,
        CronTask {
            expires: task["expiresAt"].as_i64(),
            entry,
        },
    ))
}

impl Parser<'_> {
    pub(super) fn codebuddy(&mut self, record: &Value, end: u64) -> Result<(), String> {
        let first = self.events.len();
        let result = self.codebuddy_record(record, end);
        // The record id is the identity a live SDK echo reports, so the SDK
        // view can cut the history exactly where the live projection begins.
        if let Some(id) = record["id"].as_str().filter(|id| !id.is_empty()) {
            for event in &mut self.events[first..] {
                if event.message.get("native_id").and_then(Value::as_str) != Some(id) {
                    Arc::make_mut(&mut event.message)["native_id"] = json!(id);
                }
            }
        }
        result
    }

    fn codebuddy_record(&mut self, record: &Value, end: u64) -> Result<(), String> {
        let kind = record["type"].as_str().unwrap_or("");
        let ts = normalized(&record["timestamp"]);
        match kind {
            "message" => {
                let role = match record["role"].as_str().unwrap_or("") {
                    "user" => "user",
                    "assistant" => "assistant",
                    "system" | "developer" => "system",
                    other => {
                        self.skipped.note("CodeBuddy 消息角色", other);
                        return Ok(());
                    }
                };
                if role == "user" {
                    let provider = &record["providerData"];
                    if provider["isMeta"] == true
                        || provider["skipRun"] == true
                        || provider["isCompactInternal"] == true
                        || provider["isCompacted"] == true
                        || provider["isSummary"] == true
                    {
                        return Ok(());
                    }
                    let flat = super::visible_text(&record["content"]);
                    if flat.trim_start().starts_with("<turn_aborted>") {
                        self.interrupt_last_assistant("本轮在最终答复前被中断");
                        self.status(end, "aborted", &ts, json!({"reason":"用户中断"}));
                        return Ok(());
                    }
                    let req_id = string(&provider["conversationRequestId"]);
                    self.turn = if req_id.is_empty() {
                        format!("offset:{end}")
                    } else {
                        format!("request:{req_id}")
                    };
                }
                let phase = (role == "assistant").then_some("progress");
                self.content(end, role, &record["content"], &ts, phase)?;
            }
            "reasoning" => {
                let raw = record["rawContent"].as_array().into_iter().flatten();
                let text = raw
                    .filter_map(|block| block["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                let text = if text.trim().is_empty() {
                    super::visible_text(&record["content"])
                } else {
                    text
                };
                if !text.trim().is_empty() {
                    self.emit(end, "thinking", text, &ts, json!({}));
                }
            }
            "function_call" => {
                let name = first_nonempty([&record["name"]], "tool");
                self.tool(
                    end,
                    &name,
                    &string(&record["callId"]),
                    &record["arguments"],
                    &ts,
                )?;
            }
            "function_call_result" => {
                let failed = record["status"].as_str().is_some_and(|s| s != "completed")
                    || record["output"]["isError"] == true;
                self.output(
                    end,
                    &string(&record["callId"]),
                    &record["output"],
                    failed,
                    &ts,
                )?;
            }
            kind if BOOKKEEPING.contains(&kind) => {}
            other => self.skipped.note("CodeBuddy 记录类型", other),
        }
        Ok(())
    }

    /// The last assistant text of a turn with no tool call after it is the
    /// answer; every earlier assistant text is progress narration.
    pub(super) fn codebuddy_phases(&mut self) {
        let mut later_tool = false;
        let mut final_seen = false;
        for event in self.events.iter_mut().rev() {
            match event.message["role"].as_str().unwrap_or("") {
                "user" => {
                    later_tool = false;
                    final_seen = false;
                }
                "tool" | "question" => later_tool = true,
                "assistant" => {
                    if event.message["interrupted"] == true {
                        if event.message["phase"].as_str() != Some("progress") {
                            Arc::make_mut(&mut event.message)["phase"] = json!("progress");
                        }
                        final_seen = true;
                        continue;
                    }
                    let last = !later_tool && !final_seen;
                    let phase = if last { "final" } else { "progress" };
                    if event.message["phase"].as_str() != Some(phase) {
                        Arc::make_mut(&mut event.message)["phase"] = json!(phase);
                    }
                    final_seen |= last;
                }
                _ => {}
            }
        }
    }
}

/// A native rewind appends a branch notice; later turns descend from its parent.
/// Files without that native signal retain their existing flat-log interpretation.
pub(crate) fn active_ids(records: &[(Value, u64)]) -> Option<std::collections::HashSet<String>> {
    if !records
        .iter()
        .any(|(row, _)| row["type"] == "resend-fork-notice")
    {
        return None;
    }
    let mut nodes = std::collections::HashMap::new();
    let mut tip = None;
    for (row, _) in records {
        let kind = row["type"].as_str().unwrap_or_default();
        if kind == "resend-fork-notice" {
            tip = row["parentId"].as_str();
            continue;
        }
        if BOOKKEEPING.contains(&kind) {
            continue;
        }
        if let Some(id) = row["id"].as_str() {
            nodes.insert(
                id,
                row["parentId"]
                    .as_str()
                    .or_else(|| row["logicalParentId"].as_str()),
            );
            tip = Some(id);
        }
    }
    let mut active = std::collections::HashSet::new();
    while let Some(id) = tip {
        if !active.insert(id.to_owned()) {
            break;
        }
        tip = nodes.get(id).copied().flatten();
    }
    Some(active)
}
