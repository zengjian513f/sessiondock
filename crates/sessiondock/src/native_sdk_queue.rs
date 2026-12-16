//! Private durable input admission journal. Native files and provider runtimes
//! remain provider-owned; this journal never infers consumption from an ACK.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs, io,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::broadcast;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Input {
    pub id: String,
    pub request_id: String,
    pub delivery_id: String,
    pub operation: String,
    pub target: Value,
    pub draft: Value,
    pub input: Option<Value>,
    pub state: String,
    pub error: Option<String>,
    pub result: Option<Value>,
    pub consumption: String,
    pub attempts: u64,
    #[serde(default)]
    pub actions: BTreeMap<String, Value>,
    #[serde(default)]
    pub stop_requested: bool,
    /// Execution observation is independent of the completed send receipt.
    #[serde(default)]
    pub runtime_state: String,
    #[serde(default)]
    pub runtime_error: Option<String>,
}

pub(crate) const REQUEST_CONFLICT: &str = "原请求 ID 已用于其他输入";

impl Input {
    pub(crate) fn verify_replay(&self, draft: &Value) -> Result<(), String> {
        if crate::conversation::editor_payload(&self.draft)
            != crate::conversation::editor_payload(draft)
            || ["model", "effort", "effortLevel"]
                .iter()
                .any(|key| self.draft[key] != draft[key])
        {
            return Err(REQUEST_CONFLICT.into());
        }
        Ok(())
    }
}

pub(super) struct InputHead {
    pub id: String,
    pub delivery_id: String,
    pub state: String,
    pub runtime_state: String,
    pub consumption: String,
    pub result_message_id: Option<Value>,
    pub fifo_input: Option<Value>,
}

type Document = BTreeMap<String, Vec<Input>>;
pub(super) struct Journal {
    database: Mutex<rusqlite::Connection>,
    rows: Mutex<Document>,
    revision: AtomicU64,
    pub events: broadcast::Sender<Arc<str>>,
}

pub(super) fn scope(target: &Value) -> String {
    json!([
        target["source"],
        target["uid"],
        target["agent"].as_str().unwrap_or_default()
    ])
    .to_string()
}

pub(super) fn input_id(operation: &str, request: &str) -> String {
    if operation == "turn" {
        format!("bridge:{request}")
    } else {
        format!("bridge:{operation}:{request}")
    }
}

fn terminal(input: &Input) -> bool {
    matches!(input.state.as_str(), "completed" | "cancelled")
}

// Receipts retain native verdicts and operation identities, never a second
// transcript. Draft/prepared input remain available for explicit recovery.
fn compact(input: &mut Input) {
    if let Some(raw) = input
        .result
        .as_mut()
        .and_then(|v| v.get_mut("raw"))
        .and_then(Value::as_object_mut)
    {
        raw.remove("items");
        raw.remove("subtasks");
    }
}
const UPSERT_INPUT: &str = "INSERT INTO inputs VALUES (?1,?2,?3,?4) ON CONFLICT(scope,id) DO UPDATE SET active=excluded.active,row=excluded.row";

fn blocking_io<T>(f: impl FnOnce() -> T) -> T {
    if tokio::runtime::Handle::try_current()
        .is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
    {
        tokio::task::block_in_place(f)
    } else {
        f()
    }
}

fn hot(input: &Input) -> bool {
    !terminal(input) || !input.runtime_state.is_empty()
}

fn log_transition(before: Option<&Input>, after: &Input, reason: &str) {
    if before.is_some_and(|before| {
        before.state == after.state
            && before.consumption == after.consumption
            && before.delivery_id == after.delivery_id
            && before.stop_requested == after.stop_requested
            && before.runtime_state == after.runtime_state
    }) {
        return;
    }
    crate::log::transition(
        "info",
        "native_sdk.input_transition",
        json!({"source":after.target["source"],"uid":after.target["uid"],
            "session_id":after.target["session_id"],"agent":after.target["agent"],
            "request_id":after.request_id,"delivery_id":after.delivery_id,
            "previous_delivery_id":before.map(|row|row.delivery_id.as_str()),
            "from":before.map(|row|row.state.as_str()),"to":after.state,
            "previous_consumption":before.map(|row|row.consumption.as_str()),
            "consumption":after.consumption,"attempts":after.attempts,
            "error_present":after.error.is_some(),"stop_requested":after.stop_requested,
            "runtime_state":after.runtime_state,"previous_runtime_state":before.map(|row|row.runtime_state.as_str()),
            "reason":reason}),
    );
}

impl Journal {
    pub fn open(directory: Option<&PathBuf>) -> io::Result<Self> {
        use rusqlite::params;
        if let Some(directory) = directory {
            fs::create_dir_all(directory)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
            }
        }
        let mut database = match directory {
            Some(dir) => rusqlite::Connection::open(dir.join("native-sdk-inputs.sqlite")),
            None => rusqlite::Connection::open_in_memory(),
        }
        .map_err(io::Error::other)?;
        #[cfg_attr(not(unix), allow(unused_variables))]
        if let Some(directory) = directory {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(
                    directory.join("native-sdk-inputs.sqlite"),
                    fs::Permissions::from_mode(0o600),
                )?;
            }
        }
        database
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
            CREATE TABLE IF NOT EXISTS inputs(scope TEXT NOT NULL, id TEXT NOT NULL,
            active INTEGER NOT NULL, row TEXT NOT NULL, PRIMARY KEY(scope,id));
            CREATE INDEX IF NOT EXISTS active_inputs ON inputs(active);
            CREATE TABLE IF NOT EXISTS create_origins(key TEXT PRIMARY KEY, context TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS rewinds(intent TEXT PRIMARY KEY, projected INTEGER NOT NULL);",
            )
            .map_err(io::Error::other)?;
        // One-time import. Commit before unlinking; INSERT OR IGNORE makes a
        // crash between commit and unlink safe without replaying old verdicts.
        if let Some(legacy) = directory
            .map(|dir| dir.join("native-sdk-inputs.json"))
            .filter(|p| p.exists())
        {
            let old: Document =
                serde_json::from_reader(io::BufReader::new(fs::File::open(&legacy)?))
                    .map_err(io::Error::other)?;
            let tx = database.transaction().map_err(io::Error::other)?;
            for (key, entries) in old {
                for mut row in entries {
                    compact(&mut row);
                    tx.execute(
                        "INSERT OR IGNORE INTO inputs VALUES (?1,?2,?3,?4)",
                        params![key, row.id, hot(&row), serde_json::to_string(&row)?],
                    )
                    .map_err(io::Error::other)?;
                }
            }
            tx.commit().map_err(io::Error::other)?;
            fs::remove_file(&legacy)?;
        }
        let mut rows: Document = BTreeMap::new();
        {
            let mut query = database
                .prepare("SELECT scope,row FROM inputs WHERE active=1 ORDER BY rowid")
                .map_err(io::Error::other)?;
            let entries = query
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(io::Error::other)?;
            for entry in entries {
                let (key, value) = entry.map_err(io::Error::other)?;
                rows.entry(key)
                    .or_default()
                    .push(serde_json::from_str(&value).map_err(io::Error::other)?);
            }
        }
        let mut recovered = Vec::new();
        for input in rows.values_mut().flatten() {
            let before = input.clone();
            // Upgrade legacy execution verdicts without reopening delivery.
            if input.operation == "turn"
                && (input.result.is_some() || input.consumption == "observed")
                && matches!(
                    input.state.as_str(),
                    "accepted" | "recovering" | "failed" | "unknown"
                )
            {
                if matches!(input.state.as_str(), "accepted" | "recovering") {
                    input.runtime_state = "observing".into();
                }
                input.state = "completed".into();
                input.runtime_error = input.error.take();
            }
            if !input.runtime_state.is_empty()
                || matches!(input.state.as_str(), "sending" | "recovering")
            {
                if directory.is_some()
                    && input.operation == "turn"
                    && matches!(
                        input.target["source"].as_str(),
                        Some("agy" | "claude" | "codebuddy" | "droid" | "grok" | "kiro" | "omp")
                    )
                {
                    input.runtime_state = "recovering".into();
                } else {
                    input.runtime_state.clear();
                    input.runtime_error = Some("服务已重启，原生运行状态未确认。".into());
                }
                if input.result.is_none() && input.consumption != "observed" {
                    if input.runtime_state == "recovering" {
                        // Fence retry actions while consulting the original
                        // host receipt for a send interrupted before its ACK.
                        input.state = "sending".into();
                        input.error = None;
                    } else {
                        input.state = "unknown".into();
                        input.error = Some("服务已重启，原生投递结果未确认；不会自动重发。".into());
                    }
                }
            } else if input.state == "preparing"
                || (input.operation != "turn" && input.state == "queued")
            {
                input.state = "failed".into();
                input.error =
                    Some("准备输入时服务重启，尚未调用原生发送；请明确重试或撤销。".into());
            }
            if before.state != input.state || before.runtime_state != input.runtime_state {
                recovered.push((before, input.clone()));
            }
        }
        let (events, _) = broadcast::channel(128);
        let journal = Self {
            database: Mutex::new(database),
            rows: Mutex::new(rows),
            revision: AtomicU64::new(1),
            events,
        };
        {
            let rows_guard = journal.rows.lock().expect("SDK input journal");
            if !rows_guard.is_empty() {
                let mut db = journal.database.lock().expect("SDK input database");
                let tx = db.transaction().map_err(io::Error::other)?;
                {
                    let mut stmt = tx.prepare_cached(UPSERT_INPUT).map_err(io::Error::other)?;
                    for (key, entries) in rows_guard.iter() {
                        for row in entries {
                            let encoded = serde_json::to_string(row)?;
                            stmt.execute(params![key, row.id, hot(row), encoded])
                                .map_err(io::Error::other)?;
                        }
                    }
                }
                tx.commit().map_err(io::Error::other)?;
            }
        }
        journal
            .rows
            .lock()
            .expect("SDK input journal")
            .retain(|_, entries| {
                entries.retain(hot);
                !entries.is_empty()
            });
        for (before, after) in recovered {
            log_transition(Some(&before), &after, "service_recovery");
        }
        Ok(journal)
    }

    fn save(&self, key: &str, row: &Input) -> Result<(), String> {
        let encoded = serde_json::to_string(row).map_err(|e| e.to_string())?;
        let active = hot(row);
        blocking_io(|| {
            let db = self
                .database
                .lock()
                .map_err(|_| "SDK input database poisoned")?;
            let mut stmt = db
                .prepare_cached(UPSERT_INPUT)
                .map_err(|e| format!("SDK 输入队列保存失败：{e}"))?;
            stmt.execute(rusqlite::params![key, row.id, active, encoded])
                .map(|_| ())
                .map_err(|e| format!("SDK 输入队列保存失败：{e}"))
        })
    }

    fn save_batch<'a>(
        &self,
        key: &str,
        rows: impl IntoIterator<Item = &'a Input>,
    ) -> Result<(), String> {
        let encoded: Vec<(&str, bool, String)> = rows
            .into_iter()
            .map(|row| {
                Ok((
                    row.id.as_str(),
                    hot(row),
                    serde_json::to_string(row).map_err(|e| e.to_string())?,
                ))
            })
            .collect::<Result<_, String>>()?;
        if encoded.is_empty() {
            return Ok(());
        }
        blocking_io(|| {
            let mut db = self
                .database
                .lock()
                .map_err(|_| "SDK input database poisoned")?;
            let tx = db
                .transaction()
                .map_err(|e| format!("SDK 输入队列保存失败：{e}"))?;
            {
                let mut stmt = tx
                    .prepare_cached(UPSERT_INPUT)
                    .map_err(|e| format!("SDK 输入队列保存失败：{e}"))?;
                for (id, active, json_row) in &encoded {
                    stmt.execute(rusqlite::params![key, *id, *active, json_row])
                        .map_err(|e| format!("SDK 输入队列保存失败：{e}"))?;
                }
            }
            tx.commit()
                .map_err(|e| format!("SDK 输入队列保存失败：{e}"))
        })
    }

    fn stored(&self, key: &str, id: &str) -> Result<Option<Input>, String> {
        use rusqlite::OptionalExtension;
        let value: Option<String> = blocking_io(|| {
            let db = self
                .database
                .lock()
                .map_err(|_| "SDK input database poisoned")?;
            let mut stmt = db
                .prepare_cached("SELECT row FROM inputs WHERE scope=?1 AND id=?2")
                .map_err(|e| e.to_string())?;
            stmt.query_row([key, id], |row| row.get(0))
                .optional()
                .map_err(|e| e.to_string())
        })?;
        value
            .map(|value| serde_json::from_str(&value).map_err(|e| e.to_string()))
            .transpose()
    }

    fn install(&self, rows: &mut Document, key: &str, row: Input) {
        let entries = rows.entry(key.to_owned()).or_default();
        if let Some(index) = entries.iter().position(|entry| entry.id == row.id) {
            if hot(&row) {
                entries[index] = row;
            } else {
                entries.remove(index);
            }
        } else if hot(&row) {
            entries.push(row);
        }
        if entries.is_empty() {
            rows.remove(key);
        }
        self.revision.fetch_add(1, Ordering::AcqRel);
    }

    fn publish(&self, key: &str, rows: &Document) {
        let _=self.events.send(Arc::from(json!({"scope":key,"type":"input_queue","raw":{"input_queue":Self::visible_rows(rows,key)}}).to_string()));
    }

    pub(super) fn track_rewind(
        &self,
        intent: &super::rewinds::Intent,
        projected: bool,
    ) -> Result<(), String> {
        let key = serde_json::to_string(intent).map_err(|e| e.to_string())?;
        let sql = if projected {
            "UPDATE rewinds SET projected=1 WHERE intent=?1"
        } else {
            "INSERT OR IGNORE INTO rewinds(intent,projected) VALUES (?1,0)"
        };
        blocking_io(|| {
            let db = self.database.lock().expect("SDK journal");
            let mut stmt = db.prepare_cached(sql).map_err(|e| e.to_string())?;
            stmt.execute([key]).map(|_| ()).map_err(|e| e.to_string())
        })
    }

    pub(super) fn pending_rewinds(&self) -> Result<Vec<super::rewinds::Intent>, String> {
        let raw: Vec<String> = blocking_io(|| {
            let db = self.database.lock().expect("SDK journal");
            let mut query = db
                .prepare_cached("SELECT intent FROM rewinds WHERE projected=0 ORDER BY rowid")
                .map_err(|e| e.to_string())?;
            query
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| e.to_string())?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|e| e.to_string())
        })?;
        raw.iter()
            .map(|row| serde_json::from_str(row).map_err(|e| e.to_string()))
            .collect()
    }

    pub(super) fn needs_rewind(&self, intent: &super::rewinds::Intent) -> Result<bool, String> {
        let key = serde_json::to_string(intent).map_err(|e| e.to_string())?;
        blocking_io(|| {
            let db = self.database.lock().expect("SDK journal");
            let mut stmt = db
                .prepare_cached("SELECT projected=0 FROM rewinds WHERE intent=?1")
                .map_err(|e| e.to_string())?;
            stmt.query_row([key], |r| r.get(0))
                .map_err(|e| e.to_string())
        })
    }

    pub fn stop(&self, key: &str) -> Result<(), String> {
        let mut rows = self.rows.lock().map_err(|_| "SDK input journal poisoned")?;
        let current = rows.get(key).cloned().unwrap_or_default();
        if !current.is_empty() {
            let mut updated = Vec::with_capacity(current.len());
            for mut row in current {
                let before = row.clone();
                row.runtime_state.clear();
                if !terminal(&row) {
                    row.state = "cancelled".into();
                    row.stop_requested = true;
                }
                compact(&mut row);
                updated.push((before, row));
            }
            self.save_batch(key, updated.iter().map(|(_, row)| row))?;
            for (before, row) in updated {
                log_transition(Some(&before), &row, "stop");
                self.install(&mut rows, key, row);
            }
        }
        self.publish(key, &rows);
        Ok(())
    }

    pub fn begin(&self, target: &Value, operation: &str, draft: Value) -> Result<Input, String> {
        let request = draft["request_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("SDK 输入缺少 request_id")?;
        let key = scope(target);
        let id = input_id(operation, request);
        let mut rows = self.rows.lock().map_err(|_| "SDK input journal poisoned")?;
        if let Some(input) = self.stored(&key, &id)? {
            input.verify_replay(&draft)?;
            return Ok(input);
        }
        let other = if operation == "steer" {
            "turn"
        } else {
            "steer"
        };
        if self.stored(&key, &input_id(other, request))?.is_some() {
            return Err(REQUEST_CONFLICT.into());
        }
        let input = Input {
            id,
            request_id: request.into(),
            delivery_id: request.into(),
            operation: operation.into(),
            target: target.clone(),
            draft,
            input: None,
            state: "preparing".into(),
            error: None,
            result: None,
            consumption: "unverified".into(),
            attempts: 0,
            actions: BTreeMap::new(),
            stop_requested: false,
            runtime_state: String::new(),
            runtime_error: None,
        };
        self.save(&key, &input)?;
        log_transition(None, &input, "admission");
        self.install(&mut rows, &key, input.clone());
        self.publish(&key, &rows);
        Ok(input)
    }

    pub fn change(
        &self,
        key: &str,
        id: &str,
        mutate: impl FnOnce(&mut Input) -> Result<(), String>,
    ) -> Result<Input, String> {
        let mut rows = self.rows.lock().map_err(|_| "SDK input journal poisoned")?;
        let mut input = rows
            .get(key)
            .and_then(|entries| entries.iter().find(|row| row.id == id))
            .cloned();
        if input.is_none() {
            input = self.stored(key, id)?;
        }
        let mut input = input.ok_or("SDK 队列项目不存在")?;
        let before = input.clone();
        mutate(&mut input)?;
        compact(&mut input);
        self.save(key, &input)?;
        log_transition(Some(&before), &input, "update");
        self.install(&mut rows, key, input.clone());
        self.publish(key, &rows);
        Ok(input)
    }

    pub fn first(&self, key: &str) -> Option<Input> {
        self.rows
            .lock()
            .ok()?
            .get(key)?
            .iter()
            .find(|row| {
                row.operation == "turn" && (!terminal(row) || !row.runtime_state.is_empty())
            })
            .cloned()
    }

    pub fn first_head(&self, key: &str) -> Option<InputHead> {
        let rows = self.rows.lock().ok()?;
        let row = rows.get(key)?.iter().find(|row| {
            row.operation == "turn" && (!terminal(row) || !row.runtime_state.is_empty())
        })?;
        let fifo_input = if row.state == "queued" && row.target["source"] == "agy" {
            row.input.as_ref().map(|input| {
                json!({
                    "model": input["model"],
                    "effort": input["effort"],
                    "mode": input["mode"],
                })
            })
        } else {
            None
        };
        Some(InputHead {
            id: row.id.clone(),
            delivery_id: row.delivery_id.clone(),
            state: row.state.clone(),
            runtime_state: row.runtime_state.clone(),
            consumption: row.consumption.clone(),
            result_message_id: row.result.as_ref().map(|r| r["message_id"].clone()),
            fifo_input,
        })
    }

    pub fn has_queued_turn(&self, key: &str) -> bool {
        self.rows
            .lock()
            .expect("SDK input journal")
            .get(key)
            .into_iter()
            .flatten()
            .any(|row| {
                row.operation == "turn" && matches!(row.state.as_str(), "preparing" | "queued")
            })
    }

    pub fn runnable(&self) -> Vec<(String, Value)> {
        self.rows
            .lock()
            .expect("SDK input journal")
            .iter()
            .filter_map(|(key, rows)| {
                let row = rows.iter().find(|row| {
                    row.operation == "turn" && (!terminal(row) || !row.runtime_state.is_empty())
                })?;
                (row.state == "queued" || !row.runtime_state.is_empty())
                    .then(|| (key.clone(), row.target.clone()))
            })
            .collect()
    }

    fn visible_rows(rows: &Document, key: &str) -> Value {
        json!(rows.get(key).into_iter().flatten().filter(|row|!terminal(row)).map(|row|json!({
            "id":row.id,"origin":"bridge","operation":row.operation,"request_id":row.request_id,"delivery_id":row.delivery_id,
            "state":if row.state=="recovering"{"accepted"}else{&row.state},"text":row.draft["text"],"error":row.error,"consumption":row.consumption,
            "edit_text":row.input.as_ref().map(|input|input["text"].clone()).unwrap_or_else(||row.draft["text"].clone()),
            "observed_consumed":row.consumption=="observed","attempts":row.attempts,
            "owner":if row.target["source"]=="opencode"{"native"}else{"bridge"},
            "attachments":row.input.as_ref().map(|input|input["attachments"].clone()).unwrap_or_else(||row.draft["attachments"].clone())
        })).collect::<Vec<_>>())
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub fn visible(&self, key: &str) -> Value {
        Self::visible_rows(&self.rows.lock().expect("SDK input journal"), key)
    }

    pub fn visible_with_revision(&self, key: &str) -> (u64, Value) {
        let rows = self.rows.lock().expect("SDK input journal");
        (
            self.revision.load(Ordering::Acquire),
            Self::visible_rows(&rows, key),
        )
    }

    pub fn subscribe(&self, key: &str) -> (u64, Value, broadcast::Receiver<Arc<str>>) {
        let rows = self.rows.lock().expect("SDK input journal");
        (
            self.revision.load(Ordering::Acquire),
            Self::visible_rows(&rows, key),
            self.events.subscribe(),
        )
    }

    pub fn receipt(input: &Input) -> Value {
        let mut result = input
            .result
            .clone()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        result["request_id"] = json!(input.request_id);
        result["queue_id"] = json!(input.id);
        result["accepted"] = json!(matches!(
            input.state.as_str(),
            "queued" | "sending" | "accepted" | "recovering" | "completed"
        ));
        result["queued"] = json!(matches!(
            input.state.as_str(),
            "queued" | "sending" | "accepted" | "recovering"
        ));
        result["state"] = json!(if input.state == "recovering" {
            "accepted"
        } else {
            &input.state
        });
        result["consumption"] = json!(input.consumption);
        result["observed_consumed"] = json!(input.consumption == "observed");
        result["cancelled"] = json!(input.state == "cancelled");
        result["error"] = json!(input.error);
        result
    }
}

impl super::NativeSdks {
    pub(crate) fn create_key(&self, source: &str, cwd: &Value, request: &Value) -> Option<String> {
        let scope = (source == "kiro")
            .then(|| self.kiro_catalog.as_ref().map(|c| &c.scope))
            .flatten();
        Some(json!([source, scope, cwd, request.as_str()?]).to_string())
    }

    fn create_receipt_key(&self, row: &Value) -> Option<String> {
        if row["sdk_operation"].as_str().unwrap_or("create") != "create" || !self.current_scope(row)
        {
            return None;
        }
        self.create_key(row["source"].as_str()?, &row["cwd"], &row["request_id"])
    }

    pub(crate) fn has_create_receipt(&self, key: &str) -> bool {
        self.receipts
            .lock()
            .expect("SDK receipts")
            .values()
            .any(|row| self.create_receipt_key(row).as_deref() == Some(key))
    }

    pub(crate) fn create_origin(
        &self,
        key: &str,
    ) -> Result<Option<crate::runtime::sdk_spawn::CreateContext>, String> {
        use rusqlite::OptionalExtension;
        let value: Option<String> = blocking_io(|| {
            let db = self.input_queue.database.lock().expect("SDK journal");
            let mut stmt = db
                .prepare_cached("SELECT context FROM create_origins WHERE key=?1")
                .map_err(|e| e.to_string())?;
            stmt.query_row([key], |row| row.get(0))
                .optional()
                .map_err(|e| e.to_string())
        })?;
        value
            .map(|v| serde_json::from_str(&v))
            .transpose()
            .map_err(|e| e.to_string())
    }

    pub(crate) fn save_create_origin(
        &self,
        key: &str,
        context: &crate::runtime::sdk_spawn::CreateContext,
    ) -> Result<(), String> {
        let encoded = serde_json::to_string(context).map_err(|e| e.to_string())?;
        blocking_io(|| {
            let db = self.input_queue.database.lock().expect("SDK journal");
            let mut stmt = db
                .prepare_cached("INSERT INTO create_origins(key,context) VALUES (?1,?2)")
                .map_err(|e| e.to_string())?;
            stmt.execute(rusqlite::params![key, encoded])
                .map(|_| ())
                .map_err(|e| e.to_string())
        })
    }

    pub(crate) fn finish_create_origin(&self, key: &str) -> Result<(), String> {
        blocking_io(|| {
            let db = self.input_queue.database.lock().expect("SDK journal");
            let mut stmt = db
                .prepare_cached("DELETE FROM create_origins WHERE key=?1")
                .map_err(|e| e.to_string())?;
            stmt.execute([key]).map(|_| ()).map_err(|e| e.to_string())
        })
    }

    // Only join an interrupted metadata write to the provider's durable receipt.
    // Background recovery never starts a provider or submits a native operation.
    pub(crate) fn recover_create_origins(
        &self,
        store: &crate::metadata::MetadataStore,
    ) -> Result<(), String> {
        let pending: BTreeMap<String, String> = {
            let db = self.input_queue.database.lock().expect("SDK journal");
            let mut stmt = db
                .prepare("SELECT key, context FROM create_origins")
                .map_err(|e| e.to_string())?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .and_then(Iterator::collect)
                .map_err(|e| e.to_string())?
        };
        if pending.is_empty() {
            return Ok(());
        }
        let receipts = self.receipts.lock().expect("SDK receipts");
        for row in receipts.values() {
            let Some(key) = self.create_receipt_key(row) else {
                continue;
            };
            let Some(raw) = pending.get(&key) else {
                continue;
            };
            let context = serde_json::from_str(raw).map_err(|e| e.to_string())?;
            crate::runtime::sdk_spawn::record_create_context(Some(store), row, context)
                .map_err(|e| e.message)?;
            self.finish_create_origin(&key)?;
        }
        Ok(())
    }
}

impl super::NativeSdks {
    pub(crate) fn draft_origin(&self, uid: &str) -> Option<String> {
        if !uid.starts_with("kiro:") && !uid.starts_with("droid:") {
            return None;
        }
        self.metadata
            .as_ref()?
            .snapshot()
            .rewind_aliases(uid)
            .next()
            .map(str::to_owned)
    }
    pub(crate) fn rewind_input_records(&self, target: &Value) -> Vec<String> {
        let uid = target["uid"].as_str().unwrap_or_default();
        if !matches!(target["source"].as_str(), Some("kiro" | "droid"))
            || target["agent"].as_str().is_some_and(|s| !s.is_empty())
        {
            return vec![uid.into()];
        }
        self.metadata
            .as_ref()
            .map_or_else(|| vec![uid.into()], |m| m.snapshot().rewind_records(uid))
    }

    pub(crate) fn prior_turn(
        &self,
        target: &Value,
        request: &str,
        records: &[String],
    ) -> Result<Option<Input>, String> {
        let mut saved = None;
        if let Some(row) = self
            .input_queue
            .stored(&scope(target), &input_id("turn", request))?
        {
            return Ok(Some(row));
        }
        for uid in records
            .iter()
            .filter(|uid| target["uid"].as_str() != Some(uid.as_str()))
        {
            let key = scope(&json!({"source":target["source"],"uid":uid,"agent":target["agent"]}));
            if let Some(row) = self.input_queue.stored(&key, &input_id("turn", request))? {
                if saved.is_some() {
                    return Err("多条历史记录包含此请求，请使用精确记录查询".into());
                }
                saved = Some(row);
            }
        }
        Ok(saved)
    }
    pub(crate) fn submission_receipt(
        &self,
        target: &Value,
        request: &str,
    ) -> Result<Option<Value>, String> {
        let key = scope(target);
        for method in ["turn", "steer"] {
            if let Some(row) = self.input_queue.stored(&key, &input_id(method, request))? {
                return Ok(Some(json!({
                    "request_id":row.request_id, "state":row.state, "consumption":row.consumption,
                    "error":row.error, "runtime_state":row.runtime_state, "runtime_error":row.runtime_error
                })));
            }
        }
        let records = self.rewind_input_records(target);
        if records.len() > 1
            && let Some(row) = self.prior_turn(target, request, &records)?
        {
            return Ok(Some(
                json!({"request_id":row.request_id,"state":row.state,"consumption":row.consumption,
                "error":row.error,"runtime_state":row.runtime_state,"runtime_error":row.runtime_error}),
            ));
        }
        Ok(None)
    }
}
