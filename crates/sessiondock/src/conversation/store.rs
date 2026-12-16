//! Session-owned drafts and one-shot submission identities. No CLI acknowledgment queue.
use crate::delivery::target::Failure;
use im::{OrdMap, ordmap::DiffItem};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

mod disk;

type Result<T> = std::result::Result<T, Failure>;
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Document {
    drafts: OrdMap<String, Draft>,
    requests: OrdMap<String, Submission>,
    uploads: OrdMap<String, Upload>,
    legacy: OrdMap<String, Value>,
    aliases: OrdMap<String, String>,
    reports: OrdMap<String, Value>,
    /// Sent text the CLI has not echoed as a native record yet, per identity
    /// key, in send order (docs/cli-state.md).
    queued: OrdMap<String, Vec<QueuedSend>>,
    /// Consumed native evidence (Claude/merged echoes and editable queue pops),
    /// surviving restarts. Keep the original on-disk field name.
    merged_echoes: OrdMap<String, HashSet<String>>,
}
impl Document {
    fn unchanged(&self, other: &Self) -> bool {
        fn same<T: Clone + PartialEq>(a: &OrdMap<String, T>, b: &OrdMap<String, T>) -> bool {
            a.ptr_eq(b) || a == b
        }
        same(&self.drafts, &other.drafts)
            && same(&self.requests, &other.requests)
            && same(&self.uploads, &other.uploads)
            && same(&self.legacy, &other.legacy)
            && same(&self.aliases, &other.aliases)
            && same(&self.reports, &other.reports)
            && same(&self.queued, &other.queued)
            && same(&self.merged_echoes, &other.merged_echoes)
    }
}
/// One SEND the terminal accepted whose native user/command record has not
/// been seen yet. `state` is `queued`, `returned`, `interrupted`, `rejected` or `lost`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QueuedSend {
    pub request_id: String,
    pub text: String,
    pub echo_hash: String,
    pub sent_at: f64,
    pub state: String,
    /// Native enqueue time (Claude), or first matched TUI queue observation
    /// time (Codex); `null` until the CLI's own queue is observed.
    #[serde(default)]
    pub cli_queued_at: Option<f64>,
    /// Count of matching Claude warnings before this SEND. Older receipts
    /// have no baseline and cannot be rejected from an undated screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_rejections_before: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Draft {
    pub revision: u64,
    pub value: Value,
}
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Submission {
    pub key: String,
    pub id: String,
    pub payload: Value,
    #[serde(default)]
    pub attachments: Vec<String>,
    pub phase: String,
    pub result: Value,
}
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Upload {
    pub key: String,
    pub id: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
    pub published: Option<Value>,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub created_at: u64,
}
pub struct Store {
    directory: PathBuf,
    state: Mutex<Document>,
    database: Mutex<rusqlite::Connection>,
    draft_listener: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}
pub fn fingerprint(value: &Value) -> Value {
    use sha2::{Digest, Sha256};
    json!(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(value).expect("JSON value serialization"))
    ))
}
// Pending editor markers identify the original submission; the persisted
// receipt hash must verify them before removing any content, including at boot.
fn completed_editor_value(
    requests: &OrdMap<String, Submission>,
    key: &str,
    value: &Value,
) -> Option<Value> {
    let id = value["requestId"]
        .as_str()
        .or_else(|| value["sdkSubmission"]["id"].as_str())?;
    let row = requests.get(&format!("{key}\0{id}"))?;
    if row.phase != "sent" {
        return None;
    }
    let normalize = |body: &Value| {
        json!({"text":body["text"],
        "attachments":body["attachments"].as_array().into_iter().flatten().map(|a|json!({"upload_id":a["upload_id"],"number":a["number"]})).collect::<Vec<_>>(),
        "quotes":body["quotes"].as_array().cloned().unwrap_or_default()})
    };
    let mut candidates = Vec::new();
    if let Some(body) = value["requestText"]
        .as_str()
        .or_else(|| value["sdkSubmission"]["key"].as_str())
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
    {
        candidates.push(normalize(&body));
    }
    let attachments = row
        .attachments
        .iter()
        .map(|id| {
            let a = value["attachments"]
                .as_array()?
                .iter()
                .find(|a| a["uploaded"]["upload_id"] == id.as_str())?;
            Some(json!({"upload_id":id,"number":a["number"]}))
        })
        .collect::<Option<Vec<_>>>();
    if let Some(attachments) = attachments {
        candidates.push(json!({"text":value["text"],"attachments":attachments,"quotes":value["quotes"].as_array().cloned().unwrap_or_default()}));
        if id.starts_with("report-send:") && value["report_text"].is_string() {
            candidates.push(json!({"text":value["report_text"],"attachments":attachments,"quotes":value["quotes"].as_array().cloned().unwrap_or_default()}));
            candidates
                .push(json!({"text":value["report_text"],"attachments":attachments,"quotes":[]}));
        }
    }
    let submitted = candidates
        .into_iter()
        .find(|body| fingerprint(body) == row.payload)?;
    let mut next = value.clone();
    if next["sdkSubmission"]["id"] == id {
        next.as_object_mut()?.remove("sdkSubmission");
    }
    if next["text"] == submitted["text"] {
        next["text"] = json!("");
    }
    if let Some(items) = next.get_mut("attachments").and_then(Value::as_array_mut) {
        items.retain(|a| {
            !submitted["attachments"]
                .as_array()
                .unwrap()
                .iter()
                .any(|sent| {
                    a["uploaded"]["upload_id"] == sent["upload_id"] && a["number"] == sent["number"]
                })
        });
    }
    if let Some(items) = next.get_mut("quotes").and_then(Value::as_array_mut) {
        items.retain(|q| !submitted["quotes"].as_array().unwrap().contains(q));
    }
    for field in [
        "requestId",
        "requestText",
        "report_prompt",
        "report_text",
        "continuation_title",
    ] {
        next.as_object_mut()?.remove(field);
    }
    if next["text"].as_str().unwrap_or("").is_empty()
        && next["attachments"].as_array().is_none_or(Vec::is_empty)
        && next["quotes"].as_array().is_none_or(Vec::is_empty)
    {
        next["nextAttachmentNumber"] = json!(1);
    }
    Some(next)
}
fn io(error: std::io::Error) -> Failure {
    Failure::new(
        503,
        "conversation_storage",
        format!("会话保存失败：{error}"),
    )
}
impl Store {
    pub fn open(directory: &Path) -> Result<Self> {
        fs::create_dir_all(directory).map_err(io)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).map_err(io)?;
        }
        let directory = directory.canonicalize().map_err(io)?;
        let (database, state) = disk::open(&directory)?;
        let mut repaired = state.clone();
        let request_keys: Vec<String> = state
            .requests
            .iter()
            .filter(|(_, request)| request.payload.is_object())
            .map(|(key, _)| key.clone())
            .collect();
        for key in request_keys {
            if let Some(request) = repaired.requests.get_mut(&key) {
                request.attachments = request.payload["attachments"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|a| a["upload_id"].as_str().map(str::to_owned))
                    .collect();
                request.payload = fingerprint(&request.payload);
            }
        }
        let draft_repairs: Vec<(String, Value)> = repaired
            .drafts
            .iter()
            .filter_map(|(key, draft)| {
                completed_editor_value(&repaired.requests, key, &draft.value)
                    .map(|value| (key.clone(), value))
            })
            .collect();
        for (key, value) in draft_repairs {
            if let Some(draft) = repaired.drafts.get_mut(&key) {
                draft.value = value;
                draft.revision += 1;
            }
        }
        let store = Self {
            directory,
            state: Mutex::new(state),
            database: Mutex::new(database),
            draft_listener: Mutex::new(None),
        };
        store.update(|doc| {
            *doc = repaired;
            Ok(())
        })?;
        Ok(store)
    }
    pub fn directory(&self) -> &Path {
        &self.directory
    }
    /// Called after every committed write that changed a draft revision.
    pub fn on_draft_change(&self, listener: impl Fn() + Send + Sync + 'static) {
        *self
            .draft_listener
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(Box::new(listener));
    }
    fn update<T>(&self, work: impl FnOnce(&mut Document) -> Result<T>) -> Result<T> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let mut next = state.clone();
        let result = work(&mut next)?;
        if state.unchanged(&next) {
            return Ok(result);
        }
        let drafts_changed = !state.drafts.ptr_eq(&next.drafts)
            && state.drafts.diff(&next.drafts).any(|item| match item {
                DiffItem::Add(_, draft) => draft.revision != 0,
                DiffItem::Update {
                    old: (_, old),
                    new: (_, new),
                } => old.revision != new.revision,
                DiffItem::Remove(_, _) => false,
            });
        disk::persist(
            &mut self.database.lock().unwrap_or_else(|p| p.into_inner()),
            &state,
            &next,
        )?;
        *state = next;
        drop(state);
        if drafts_changed {
            self.notify_draft_change();
        }
        Ok(result)
    }
    fn notify_draft_change(&self) {
        if let Some(listener) = self
            .draft_listener
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            listener();
        }
    }
    pub fn draft(&self, key: &str) -> Draft {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drafts
            .get(key)
            .cloned()
            .unwrap_or_default()
    }
    pub fn canonical(&self, key: &str) -> String {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .aliases
            .get(key)
            .cloned()
            .unwrap_or_else(|| key.into())
    }
    pub fn link(&self, alias: &str, key: &str) -> Result<()> {
        if alias == key || self.canonical(alias) == key {
            return Ok(());
        }
        self.update(|doc| {
            if doc.aliases.get(alias).is_some_and(|old| old != key) {
                return Err(Failure::new(
                    409,
                    "session_identity",
                    "会话绑定冲突，保留原输入",
                ));
            }
            doc.aliases.insert(alias.into(), key.into());
            Ok(())
        })
    }
    pub fn save(&self, key: &str, expected: u64, value: Value) -> Result<Draft> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let completed = completed_editor_value(&state.requests, key, &value);
        let already_sent = completed.as_ref().is_some_and(|v| {
            v["text"].as_str().unwrap_or("").is_empty()
                && v["attachments"].as_array().is_none_or(Vec::is_empty)
                && v["quotes"].as_array().is_none_or(Vec::is_empty)
        });
        let saved = state.drafts.get(key);
        let default = Draft::default();
        let old = saved.unwrap_or(&default);
        let value = completed.unwrap_or(value);
        let draft = if already_sent || old.value == value {
            // A complete sent replica is no edit, even if a stale page
            // adopted the revision of a later draft.
            if saved.is_some() {
                return Ok(old.clone());
            }
            default
        } else {
            if old.revision != expected {
                return Err(Failure::new(
                    409,
                    "draft_revision",
                    "另一页面已更新草稿，当前输入保留",
                ));
            }
            let revision = old
                .revision
                .checked_add(1)
                .ok_or_else(|| Failure::new(503, "conversation_storage", "草稿版本无法更新"))?;
            Draft { revision, value }
        };
        disk::save_draft(
            &self.database.lock().unwrap_or_else(|p| p.into_inner()),
            key,
            &draft,
        )?;
        let revision_changed = draft.revision != 0;
        state.drafts.insert(key.to_owned(), draft.clone());
        drop(state);
        if revision_changed {
            self.notify_draft_change();
        }
        Ok(draft)
    }
    fn request_key(key: &str, id: &str) -> String {
        format!("{key}\0{id}")
    }
    pub fn request(&self, key: &str, id: &str) -> Option<Submission> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .requests
            .get(&Self::request_key(key, id))
            .cloned()
    }
    pub fn begin(&self, key: &str, id: &str, payload: Value) -> Result<Option<Submission>> {
        let attachments = payload["attachments"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a["upload_id"].as_str().map(str::to_owned))
            .collect();
        let payload = fingerprint(&payload);
        self.update(|doc| {
            let name = Self::request_key(key, id);
            if let Some(old) = doc.requests.get(&name) {
                if old.payload != payload {
                    return Err(Failure::new(
                        400,
                        "request_conflict",
                        "相同提交 ID 对应了不同内容",
                    ));
                }
                return Ok(Some(old.clone()));
            }
            doc.requests.insert(
                name,
                Submission {
                    key: key.into(),
                    id: id.into(),
                    payload,
                    attachments,
                    phase: "writing".into(),
                    result: Value::Null,
                },
            );
            Ok(None)
        })
    }
    pub fn finish(
        &self,
        key: &str,
        id: &str,
        phase: &str,
        result: Value,
        revision: Option<u64>,
    ) -> Result<()> {
        self.update(|doc| {
            let row = doc
                .requests
                .get_mut(&Self::request_key(key, id))
                .ok_or_else(|| Failure::new(404, "submission_missing", "提交不存在"))?;
            row.phase = phase.into();
            row.result = result;
            if phase == "sent"
                && let Some(draft) = doc.drafts.get_mut(key)
            {
                if let Some(value) = completed_editor_value(&doc.requests, key, &draft.value) {
                    draft.value = value;
                    draft.revision += 1;
                } else if revision == Some(draft.revision) {
                    draft.revision += 1;
                    let session = draft.value["session"].clone();
                    draft.value = json!({"text":"","attachments":[],"quotes":[],"session":session});
                }
            }
            Ok(())
        })
    }
    /// Queued sends of one identity key, oldest first.
    pub fn queued(&self, key: &str) -> Vec<QueuedSend> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .queued
            .get(key)
            .cloned()
            .unwrap_or_default()
    }
    /// Conservative prefilter, never ownership evidence or permission to retire
    /// a send. Exact reconciliation still checks the resolved session key,
    /// consumed echoes and the complete ordered Codex merged batch.
    pub fn has_possible_echo(&self, uid: &str, echoes: &[super::cli_state::Echo]) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .queued
            .values()
            .flatten()
            .any(|row| {
                row.state != "rejected"
                    && echoes.iter().any(|echo| {
                        echo.ts.is_none_or(|at| at >= row.sent_at - 5.0)
                            && (echo.matches(uid, row)
                                || (uid.starts_with("codex:")
                                    && !echo.enqueue
                                    && echo.ts.is_some()
                                    && echo
                                        .text
                                        .trim()
                                        .strip_prefix(row.text.trim())
                                        .is_some_and(|rest| rest.starts_with('\n'))))
                    })
            })
    }
    /// Records a SEND the terminal accepted. A replayed submission ID is kept once.
    pub fn enqueue(&self, key: &str, item: QueuedSend) -> Result<()> {
        self.update(|doc| {
            let rows = doc.queued.entry(key.into()).or_default();
            if rows.iter().any(|row| row.request_id == item.request_id) {
                return Ok(());
            }
            rows.push(item);
            Ok(())
        })
    }
    pub fn merged_echoes(&self, key: &str) -> HashSet<String> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .merged_echoes
            .get(key)
            .cloned()
            .unwrap_or_default()
    }
    /// Removes the named sends; nothing is written when none of them is queued.
    pub fn retire_queued(&self, key: &str, request_ids: &[String]) -> Result<bool> {
        self.remove_queued(key, request_ids, None)
    }
    /// Persist merged-echo consumption in the same write as queue retirement.
    pub fn retire_echoes(
        &self,
        key: &str,
        request_ids: &[String],
        merged_echoes: &[String],
    ) -> Result<bool> {
        self.remove_queued(key, request_ids, Some(merged_echoes))
    }
    fn remove_queued(
        &self,
        key: &str,
        request_ids: &[String],
        native_echoes: Option<&[String]>,
    ) -> Result<bool> {
        let present = self
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .queued
            .get(key)
            .is_some_and(|rows| rows.iter().any(|row| request_ids.contains(&row.request_id)));
        if !present {
            return Ok(false);
        }
        self.update(|doc| {
            if let Some(rows) = doc.queued.get_mut(key) {
                rows.retain(|row| !request_ids.contains(&row.request_id));
                if rows.is_empty() {
                    doc.queued.remove(key);
                }
            }
            if let Some(merged_echoes) = native_echoes {
                for id in request_ids {
                    if let Some(request) = doc.requests.get_mut(&Self::request_key(key, id))
                        && request.phase == "sent"
                    {
                        request.result["consumption"] = json!("observed");
                    }
                }
                if !merged_echoes.is_empty() {
                    doc.merged_echoes
                        .entry(key.into())
                        .or_default()
                        .extend(merged_echoes.iter().cloned());
                }
            }
            Ok(true)
        })
    }
    /// Records when the CLI put the named sends into its own input queue;
    /// sends already marked keep their first time.
    pub fn mark_cli_queued(&self, key: &str, marks: &[(String, f64)]) -> Result<bool> {
        let pending = |row: &QueuedSend| {
            row.cli_queued_at.is_none() && marks.iter().any(|(id, _)| *id == row.request_id)
        };
        let present = self
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .queued
            .get(key)
            .is_some_and(|rows| rows.iter().any(pending));
        if !present {
            return Ok(false);
        }
        self.update(|doc| {
            for row in doc.queued.get_mut(key).into_iter().flatten() {
                if row.cli_queued_at.is_none()
                    && let Some((_, at)) = marks.iter().find(|(id, _)| *id == row.request_id)
                {
                    row.cli_queued_at = Some(*at);
                }
            }
            Ok(true)
        })
    }
    /// Preserve editable queue returns and consume their native evidence in
    /// one write; dismissing a receipt must not reuse its pop for another SEND.
    pub fn mark_returned(&self, key: &str, marks: &[(String, String)]) -> Result<()> {
        self.update(|doc| {
            for (id, evidence) in marks {
                if doc
                    .merged_echoes
                    .get(key)
                    .is_some_and(|used| used.contains(evidence))
                {
                    continue;
                }
                if let Some(row) = doc.queued.get_mut(key).into_iter().flatten().find(|row| {
                    row.request_id == *id && matches!(row.state.as_str(), "queued" | "lost")
                }) {
                    row.state = "returned".into();
                    doc.merged_echoes
                        .entry(key.into())
                        .or_default()
                        .insert(evidence.clone());
                }
            }
            Ok(())
        })
    }
    /// Keeps selected sends whose processing an interrupted CLI did not confirm.
    pub fn mark_interrupted(&self, key: &str, request_ids: &[String]) -> Result<()> {
        self.update(|doc| {
            for row in doc.queued.get_mut(key).into_iter().flatten() {
                if row.state == "queued" && request_ids.contains(&row.request_id) {
                    row.state = "interrupted".into();
                }
            }
            Ok(())
        })
    }
    pub fn mark_rejected(&self, key: &str, errors: &[(String, String)]) -> Result<()> {
        self.update(|doc| {
            for row in doc.queued.get_mut(key).into_iter().flatten() {
                if row.state == "queued"
                    && let Some((_, error)) = errors.iter().find(|(id, _)| *id == row.request_id)
                {
                    row.state = "rejected".into();
                    row.error = Some(error.clone());
                }
            }
            Ok(())
        })
    }
    /// Marks every queued send of the key with `state` (e.g. `lost`).
    pub fn mark_queued(&self, key: &str, state: &str) -> Result<bool> {
        let changed = self
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .queued
            .get(key)
            .is_some_and(|rows| {
                rows.iter().any(|row| {
                    !matches!(row.state.as_str(), "rejected" | "returned") && row.state != state
                })
            });
        if !changed {
            return Ok(false);
        }
        self.update(|doc| {
            for row in doc.queued.get_mut(key).into_iter().flatten() {
                if !matches!(row.state.as_str(), "rejected" | "returned") {
                    row.state = state.into();
                }
            }
            Ok(true)
        })
    }
    pub fn upload(&self, key: &str, id: &str) -> Result<Upload> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .uploads
            .get(&Self::request_key(key, id))
            .cloned()
            .ok_or_else(|| Failure::new(404, "attachment_missing", "当前会话附件不存在"))
    }
    pub fn note_upload(&self, upload: Upload) -> Result<()> {
        self.update(|doc| {
            let key = Self::request_key(&upload.key, &upload.id);
            if let Some(old) = doc.uploads.get(&key) {
                if old.name != upload.name || old.size != upload.size || old.sha256 != upload.sha256
                {
                    return Err(Failure::new(400, "attachment_conflict", "附件上传 ID 冲突"));
                }
            } else {
                doc.uploads.insert(key, upload);
            }
            Ok(())
        })
    }
    /// Only server-published attachments are references before native consumption.
    pub fn published_attachments(&self, uid: &str) -> Vec<Value> {
        let doc = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let key = doc.aliases.get(uid).map(String::as_str).unwrap_or(uid);
        doc.uploads
            .values()
            .filter(|upload| upload.key == key)
            .filter_map(|upload| upload.published.clone())
            .collect()
    }
    pub fn published(&self, key: &str, id: &str, value: Value) -> Result<()> {
        self.update(|doc| {
            let row = doc
                .uploads
                .get_mut(&Self::request_key(key, id))
                .ok_or_else(|| Failure::new(404, "attachment_missing", "附件不存在"))?;
            row.published = Some(value);
            Ok(())
        })
    }
    pub fn import(&self, key: &str, value: Value) -> Result<()> {
        self.update(|doc| {
            let copies = doc.legacy.entry(key.into()).or_insert_with(|| json!([]));
            if !copies.is_array() {
                *copies = json!([copies.clone()]);
            }
            if let Some(items) = copies.as_array_mut()
                && !items.contains(&value)
            {
                items.push(value.clone());
            }
            // Restore only an empty server draft, never concatenate messages
            // from another page or restore the old sent-message archive.
            let old = doc.drafts.entry(key.into()).or_default();
            if old.value.is_null()
                && (!value["text"].as_str().unwrap_or("").is_empty()
                    || value["attachments"]
                        .as_array()
                        .is_some_and(|a| !a.is_empty())
                    || value["quotes"].as_array().is_some_and(|a| !a.is_empty()))
            {
                let mut active = value;
                if let Some(map) = active.as_object_mut() {
                    map.remove("saved");
                }
                old.value = active;
                old.revision += 1;
            }
            // A verified legacy File can replace the missing backing of that
            // same attachment, without merging active messages or revisions.
            let snapshot = doc
                .legacy
                .get(key)
                .and_then(Value::as_array)
                .and_then(|copies| copies.last())
                .cloned();
            if let (Some(snapshot), Some(items)) = (
                snapshot,
                old.value
                    .get_mut("attachments")
                    .and_then(Value::as_array_mut),
            ) {
                for item in items {
                    if !item["uploaded"]["upload_id"].is_string()
                        && let Some(source) =
                            snapshot["attachments"].as_array().and_then(|sources| {
                                sources.iter().find(|source| {
                                    source["id"] == item["id"]
                                        && source["file"] == item["file"]
                                        && source["uploaded"]["upload_id"].is_string()
                                })
                            })
                    {
                        item["uploaded"] = source["uploaded"].clone();
                        old.revision += 1;
                    }
                }
            }
            Ok(())
        })
    }
    /// A staged upload still named by its draft, legacy evidence or an
    /// unfinished submission must survive cleanup and explicit discards.
    fn upload_referenced(doc: &Document, upload: &Upload) -> bool {
        doc.drafts.get(&upload.key).is_some_and(|draft| {
            draft.value["attachments"].as_array().is_some_and(|items| {
                items
                    .iter()
                    .any(|a| a["uploaded"]["upload_id"] == upload.id)
            })
        }) || doc
            .legacy
            .get(&upload.key)
            .and_then(Value::as_array)
            .is_some_and(|copies| {
                copies.iter().any(|copy| {
                    let attachments = copy["attachments"].as_array().into_iter().flatten();
                    let saved = copy["saved"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .flat_map(|row| row["attachments"].as_array().into_iter().flatten());
                    attachments
                        .chain(saved)
                        .any(|item| item["uploaded"]["upload_id"] == upload.id)
                })
            })
            || doc.requests.values().any(|request| {
                request.key == upload.key
                    && request.phase != "sent"
                    && request.attachments.contains(&upload.id)
            })
    }
    pub fn retire_unreferenced_uploads(&self, cutoff: u64) -> Result<Vec<Upload>> {
        self.update(|doc| {
            let retired: Vec<_> = doc
                .uploads
                .values()
                .filter(|u| {
                    u.published.is_none()
                        && u.created_at < cutoff
                        && !Self::upload_referenced(doc, u)
                })
                .cloned()
                .collect();
            for upload in &retired {
                doc.uploads
                    .remove(&Self::request_key(&upload.key, &upload.id));
            }
            Ok(retired)
        })
    }
    /// Forget a staged upload the editor removed. Published bytes belong to
    /// the session directory, and a draft or unfinished submission that still
    /// names the upload keeps it: the caller must save the draft first.
    pub fn discard_upload(&self, key: &str, id: &str) -> Result<bool> {
        self.update(|doc| {
            let name = Self::request_key(key, id);
            let Some(upload) = doc.uploads.get(&name) else {
                return Ok(false);
            };
            if upload.published.is_some() {
                return Err(Failure::new(
                    409,
                    "attachment_published",
                    "附件已发布到会话目录，不能丢弃",
                ));
            }
            if Self::upload_referenced(doc, upload) {
                return Err(Failure::new(
                    409,
                    "attachment_referenced",
                    "草稿或未完成的发送仍引用该附件",
                ));
            }
            doc.uploads.remove(&name);
            Ok(true)
        })
    }
    pub fn legacy(&self, key: &str) -> Value {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .legacy
            .get(key)
            .cloned()
            .unwrap_or_else(|| json!([]))
    }
    pub fn uploads(&self) -> Vec<Upload> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .uploads
            .values()
            .cloned()
            .collect()
    }
    pub fn report(&self, key: &str, id: &str) -> Option<Value> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .reports
            .get(&Self::request_key(key, id))
            .cloned()
    }
    pub fn note_report(&self, key: &str, id: &str, value: Value) -> Result<()> {
        self.update(|doc| {
            doc.reports.insert(Self::request_key(key, id), value);
            Ok(())
        })
    }
    pub fn clear_report(&self, key: &str, id: &str) -> Result<()> {
        self.update(|doc| {
            doc.reports.remove(&Self::request_key(key, id));
            Ok(())
        })
    }
    pub fn refresh_report_worker(&self, key: &str, report_id: &str, worker: &Value) -> Result<()> {
        self.update(|doc| {
            let prefix = format!("{key}\0");
            let matches: Vec<String> = doc
                .reports
                .iter()
                .filter(|(id, row)| {
                    id.starts_with(&prefix) && row["result"]["report_id"] == report_id
                })
                .map(|(id, _)| id.clone())
                .collect();
            for id in matches {
                if let Some(row) = doc.reports.get_mut(&id) {
                    row["result"]["worker"] = worker.clone();
                }
            }
            Ok(())
        })
    }
    /// The logical draft key of a launch receipt and whether a native UID
    /// shares it: the receipt's own key, or the earlier receipt a restart
    /// chained it to; shared once an alias from a native UID (or the key
    /// itself) is not a `launch:` key. `live_native` is the current catalog;
    /// `None` treats every native alias as live (unit tests, catalog unread).
    fn launch_draft(
        doc: &Document,
        record_id: &str,
        live_native: Option<&HashSet<String>>,
    ) -> (String, bool) {
        let launch_key = format!("launch:{record_id}");
        let key = doc.aliases.get(&launch_key).cloned().unwrap_or(launch_key);
        let native_live = |alias: &str| {
            !alias.starts_with("launch:")
                && live_native.map(|set| set.contains(alias)).unwrap_or(true)
        };
        let shared = native_live(&key)
            || doc
                .aliases
                .iter()
                .any(|(alias, target)| *target == key && native_live(alias));
        (key, shared)
    }
    /// Remove migrated native drafts and their launch aliases. Other native
    /// sessions sharing a draft keep it; migration never drops unrelated input.
    pub fn retire_drafts(&self, uids: &HashSet<String>) -> Result<()> {
        self.retire_drafts_and_launches(uids, &HashSet::new())
    }
    pub fn retire_drafts_and_launches(
        &self,
        uids: &HashSet<String>,
        records: &HashSet<String>,
    ) -> Result<()> {
        self.update(|doc| {
            let owned: HashSet<String> = uids
                .iter()
                .cloned()
                .chain(records.iter().map(|id| format!("launch:{id}")))
                .collect();
            // Linking a receipt to a native draft can leave its earlier raw
            // draft behind. Retire both keys in the same persisted update.
            let keys: HashSet<String> = owned
                .iter()
                .cloned()
                .chain(owned.iter().filter_map(|key| doc.aliases.get(key).cloned()))
                .collect();
            for key in keys {
                let shared = !key.starts_with("launch:") && !uids.contains(&key)
                    || doc.aliases.iter().any(|(alias, target)| {
                        target == &key && !alias.starts_with("launch:") && !uids.contains(alias)
                    });
                if !shared {
                    doc.drafts.remove(&key);
                }
            }
            for alias in &owned {
                doc.aliases.remove(alias);
            }
            Ok(())
        })
    }
    /// Drop the input retained for a receipt the operator discarded, so
    /// `drafts` stops advertising the deleted session. A native alias only
    /// counts as shared while that UID is still in the catalog. After the
    /// native session is trashed, the launch draft must go or `drafts`
    /// rebuilds the pending row.
    pub fn forget_launch_unshared(
        &self,
        record_id: &str,
        live_native: Option<&HashSet<String>>,
    ) -> Result<bool> {
        {
            let doc = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let (key, shared) = Self::launch_draft(&doc, record_id, live_native);
            if shared || !doc.drafts.contains_key(&key) {
                return Ok(false);
            }
        }
        self.update(|doc| {
            let (key, shared) = Self::launch_draft(doc, record_id, live_native);
            if shared {
                return Ok(false);
            }
            Ok(doc.drafts.remove(&key).is_some())
        })
    }
    /// Launch record ids whose draft this native UID aliases, in either
    /// direction. Used when trashing the native session so the finished
    /// receipt leaves `term/list.pending`.
    pub fn launch_records_for(&self, uid: &str) -> Vec<String> {
        let doc = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let mut ids = Vec::new();
        let mut push = |value: &str| {
            if let Some(id) = value.strip_prefix("launch:") {
                ids.push(id.to_owned());
            }
        };
        push(uid);
        if let Some(target) = doc.aliases.get(uid) {
            push(target);
        }
        for (alias, target) in &doc.aliases {
            if alias == uid || target == uid {
                push(alias);
                push(target);
            }
        }
        ids.sort();
        ids.dedup();
        ids
    }
    pub fn drafts(&self) -> Vec<(String, Draft)> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drafts
            .iter()
            .filter(|(_, d)| {
                d.value["session"].is_object()
                    && (!d.value["text"].as_str().unwrap_or("").is_empty()
                        || d.value["attachments"]
                            .as_array()
                            .is_some_and(|a| !a.is_empty())
                        || d.value["quotes"].as_array().is_some_and(|a| !a.is_empty()))
            })
            .map(|(key, d)| (key.clone(), d.clone()))
            .collect()
    }
}
