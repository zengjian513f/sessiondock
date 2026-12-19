mod config;
mod events;
mod items;

use super::checkpoint::{self, Rpc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};

use super::transport::Session;

pub(super) use items::steer_item;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct PendingRequest {
    pub(super) rpc_id: Value,
    pub(super) card: Value,
}

#[derive(Serialize, Deserialize)]
pub(super) struct LiveState {
    #[serde(default)]
    transcript_version: u8,
    #[serde(default)]
    steer_evidence: bool,
    #[serde(default)]
    prompt_id_evidence: bool,
    #[serde(default)]
    pub(super) effort_evidence: bool,
    #[serde(default)]
    pub(super) subtasks: std::collections::BTreeMap<String, Subtask>,
    #[serde(default)]
    pub(super) journal: Vec<Rpc>,
    #[serde(default)]
    pub(super) next_rpc: u64,
    #[serde(default)]
    pub(super) next_request_id: u64,
    #[serde(default)]
    pub(super) active_prompt: Option<u64>,
    #[serde(default)]
    pub(super) stdout_offset: u64,
    #[serde(default)]
    pub(super) stderr_offset: u64,
    #[serde(default)]
    pub(super) stderr_tail: Vec<String>,
    #[serde(default)]
    pub(super) initialized: bool,
    #[serde(default)]
    pub(super) error: Option<String>,
    #[serde(default)]
    pub(super) error_kind: Option<String>,
    #[serde(skip)]
    pub(super) checkpoint: Option<PathBuf>,
    #[serde(skip)]
    pub(super) checkpoint_error: Option<String>,
    #[serde(skip)]
    pub(super) observing: bool,
    pub(super) uid: String,
    pub(super) cwd: String,
    pub(super) session_id: String,
    pub(super) title: Option<String>,
    pub(super) running: bool,
    pub(super) loading: bool,
    pub(super) interrupted_turn: bool,
    #[serde(default, skip_serializing)]
    pub(super) items: crate::sdk_frames::Rows,
    #[serde(skip)]
    message_time: crate::sdk_message_time::MessageTime,
    #[serde(default)]
    pub(super) history_len: usize,
    #[serde(skip)]
    pub(super) history_store: Option<PathBuf>,
    #[serde(skip)]
    pub(super) history_key: String,
    #[serde(skip)]
    pub(super) history_loaded: bool,
    #[serde(skip)]
    pub(super) history_dirty: std::collections::BTreeSet<usize>,
    #[serde(skip)]
    pub(super) persisted_item_count: Option<usize>,
    #[serde(skip)]
    pub(super) legacy_checkpoint_removed: bool,
    #[serde(skip)]
    pub(super) projection_dirty: bool,
    #[serde(skip)]
    pub(super) checkpoint_dirty: bool,
    #[serde(skip)]
    pub(super) deferred_projection: bool,
    #[serde(skip)]
    pub(super) last_persisted: Option<std::time::Instant>,
    #[serde(skip)]
    pub(super) checkpoint_db: Option<rusqlite::Connection>,
    /// `item["id"]` -> its index in `items`, so replay/live reducers locate the
    /// row to mutate in O(1) instead of a linear scan (the scan made cold-start
    /// `session/load` replay O(n^2)). `items` is append-only between bulk
    /// replacements, so indices stay valid; the map is rebuilt lazily whenever
    /// it falls out of sync with `items` (after checkpoint load, a wholesale
    /// `items` replacement, or a new-turn user push). Not persisted.
    #[serde(skip)]
    pub(super) item_index: HashMap<String, usize>,
    pub(super) requests: HashMap<String, PendingRequest>,
    pub(super) last_turn: Option<Value>,
    pub(super) runtime_error: Option<String>,
    #[serde(skip)]
    pub(super) retry: Option<Value>,
    #[serde(skip)]
    pub(super) model_retry: super::retry::Retry,
    pub(super) compact: Option<Value>,
    pub(super) status: Option<String>,
    pub(super) config_options: Vec<Value>,
    pub(super) modes: Value,
    pub(super) mode: Option<String>,
    pub(super) models: Value,
    pub(super) model: Option<String>,
    pub(super) model_observed: bool,
    pub(super) effort: Option<String>,
    #[serde(default)]
    pub(super) catalog_effort: Option<(String, String)>,
    pub(super) permission_mode: Option<String>,
    pub(super) autopilot: Option<bool>,
    pub(super) commands: Vec<Value>,
    pub(super) usage: Value,
    pub(super) billing: Option<Value>,
    pub(super) context_usage: Option<Value>,
    pub(super) agent_capabilities: Value,
    pub(super) seq: u64,
    #[serde(skip, default = "events")]
    pub(super) events: crate::sdk_frames::Frames,
    next_item_id: u64,
    pub(super) current_assistant_id: Option<String>,
    pub(super) current_thinking_id: Option<String>,
    progress_stream_item: Option<String>,
    tool_item_ids: HashMap<String, String>,
    message_item_ids: HashMap<String, String>,
    replay_ids: HashSet<String>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Subtask {
    #[serde(default)]
    tool_call_id: Option<String>,
    pub(super) title: String,
    pub(super) kind: String,
    pub(super) status: String,
    pub(super) state: LiveState,
}

fn events() -> crate::sdk_frames::Frames {
    crate::sdk_frames::Frames::new(256)
}

impl LiveState {
    pub(super) fn new() -> Self {
        let events = crate::sdk_frames::Frames::new(256);
        Self {
            transcript_version: 2,
            steer_evidence: true,
            prompt_id_evidence: true,
            effort_evidence: true,
            subtasks: Default::default(),
            journal: Vec::new(),
            next_rpc: 1,
            next_request_id: 0,
            active_prompt: None,
            stdout_offset: 0,
            stderr_offset: 0,
            stderr_tail: Vec::new(),
            initialized: false,
            error: None,
            error_kind: None,
            checkpoint: None,
            checkpoint_error: None,
            observing: false,
            uid: String::new(),
            cwd: String::new(),
            session_id: String::new(),
            title: None,
            running: false,
            loading: false,
            interrupted_turn: false,
            items: Default::default(),
            message_time: Default::default(),
            history_len: 0,
            history_store: None,
            history_key: String::new(),
            history_loaded: true,
            history_dirty: Default::default(),
            persisted_item_count: None,
            legacy_checkpoint_removed: false,
            projection_dirty: true,
            checkpoint_dirty: false,
            deferred_projection: false,
            last_persisted: None,
            checkpoint_db: None,
            item_index: HashMap::new(),
            requests: HashMap::new(),
            last_turn: None,
            runtime_error: None,
            retry: None,
            model_retry: Default::default(),
            compact: None,
            status: None,
            config_options: Vec::new(),
            modes: Value::Null,
            mode: None,
            models: Value::Null,
            model: None,
            model_observed: false,
            effort: None,
            catalog_effort: None,
            permission_mode: None,
            autopilot: None,
            commands: Vec::new(),
            usage: Value::Null,
            billing: None,
            context_usage: None,
            agent_capabilities: Value::Null,
            seq: 0,
            events,
            next_item_id: 1,
            current_assistant_id: None,
            current_thinking_id: None,
            progress_stream_item: None,
            tool_item_ids: HashMap::new(),
            message_item_ids: HashMap::new(),
            replay_ids: HashSet::new(),
        }
    }

    /// Upgrade only the read projection using already-received sdkhost frames.
    /// Delivery, prompts, permissions and stdout checkpoints remain authoritative.
    pub(super) fn upgrade_transcript(&mut self, stdout: &std::path::Path) -> Result<(), String> {
        use std::io::{BufRead, BufReader, Read};
        if self.transcript_version >= 2 {
            return Ok(());
        }
        if !self.items.iter().any(|item| {
            item["toolCallId"]
                .as_str()
                .is_some_and(|id| id.starts_with("invoke_subagent_"))
        }) {
            self.transcript_version = 2;
            return Ok(());
        }
        let file = sdkhost_client::segments::Reader::new(stdout.to_path_buf());
        let prompts: Vec<_> = self
            .journal
            .iter()
            .filter(|rpc| {
                rpc.frame["method"] == "session/prompt"
                    && rpc.delivery.as_deref() == Some("written")
            })
            .collect();
        let mut replay = Self::new();
        replay.observing = true;
        replay.session_id = self.session_id.clone();
        let mut prompt_index = 0;
        let mut started = false;
        for line in BufReader::with_capacity(512 * 1024, file.take(self.stdout_offset)).lines() {
            let line = line.map_err(|e| e.to_string())?;
            let Ok(frame) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if frame["method"] == "session/update" {
                let u = &frame["params"]["update"];
                if !started
                    && u["_meta"]["kiro"]["replay"] != true
                    && matches!(
                        u["sessionUpdate"].as_str(),
                        Some("agent_message_chunk" | "agent_thought_chunk" | "tool_call")
                    )
                    && let Some(rpc) = prompts.get(prompt_index)
                {
                    replay.replay_prompt(rpc);
                    started = true;
                }
                replay.handle_notification("session/update", &frame["params"]);
            } else if frame.get("method").is_none()
                && prompts
                    .get(prompt_index)
                    .is_some_and(|rpc| rpc.id == frame["id"].as_u64())
            {
                if !started {
                    replay.replay_prompt(prompts[prompt_index]);
                }
                if frame.get("result").is_some() {
                    replay.finish_turn(&frame["result"]);
                }
                replay.current_assistant_id = None;
                replay.current_thinking_id = None;
                replay.progress_stream_item = None;
                replay.running = false;
                prompt_index += 1;
                started = false;
            }
        }
        if !started && let Some(rpc) = prompts.get(prompt_index) {
            replay.replay_prompt(rpc);
        }
        // No native subtask evidence: retain the old projection instead of guessing.
        if !replay.subtasks.is_empty() {
            self.items = replay.items;
            self.items.invalidate_order();
            self.history_dirty = (0..self.items.len()).collect();
            self.history_len = self.items.len();
            self.projection_dirty = true;
            self.subtasks = replay.subtasks;
            self.next_item_id = replay.next_item_id;
            self.current_assistant_id = replay.current_assistant_id;
            self.current_thinking_id = replay.current_thinking_id;
            self.progress_stream_item = replay.progress_stream_item;
            self.tool_item_ids = replay.tool_item_ids;
            self.message_item_ids = replay.message_item_ids;
            self.replay_ids = replay.replay_ids;
        }
        self.transcript_version = 2;
        Ok(())
    }

    fn replay_prompt(&mut self, rpc: &Rpc) {
        let text = rpc.frame["params"]["prompt"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let request_id = rpc
            .key
            .strip_prefix("prompt:")
            .or(rpc.request_key.as_deref());
        self.begin_turn(&text, request_id, None, None, None);
    }

    /// Recover assigned IDs from the original prompt receipts on reattachment.
    pub(super) fn upgrade_prompt_ids(&mut self, stdout: &std::path::Path) {
        use std::io::{BufRead, BufReader, Read};
        if self.prompt_id_evidence {
            return;
        }
        let missing: HashMap<_, _> = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| item["role"] == "user" && item["message_id"].is_null())
            .filter_map(|(index, item)| Some((item["request_id"].as_str()?, index)))
            .collect();
        if missing.is_empty() {
            self.prompt_id_evidence = true;
            return;
        }
        let opened = self.journal.iter().find_map(|rpc| {
            if matches!(
                rpc.frame["method"].as_str(),
                Some("session/load" | "session/new")
            ) && rpc.response.as_ref()?.get("result").is_some()
            {
                rpc.id
            } else {
                None
            }
        });
        let Some(opened) = opened else { return };
        let mut prompts = self
            .journal
            .iter()
            .filter(|rpc| {
                rpc.frame["method"] == "session/prompt"
                    && rpc.frame["params"]["sessionId"] == self.session_id
            })
            .filter_map(|rpc| {
                let id = rpc.id?;
                let target = rpc
                    .key
                    .strip_prefix("prompt:")
                    .and_then(|key| missing.get(key))
                    .copied();
                Some((id, target))
            })
            .peekable();
        let reader = sdkhost_client::segments::Reader::new(stdout.to_path_buf());
        let mut consumed = reader.take(self.stdout_offset);
        let mut started = false;
        let mut candidates = HashSet::new();
        let mut restored = Vec::new();
        for line in BufReader::new(&mut consumed).lines() {
            let Ok(line) = line else { return };
            let Ok(frame) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let reply = frame["id"]
                .as_u64()
                .filter(|_| frame.get("method").is_none());
            if !started {
                started = reply == Some(opened);
                continue;
            }
            let Some(&(rpc, target)) = prompts.peek() else {
                break;
            };
            if reply == Some(rpc) {
                if let Some(index) = target
                    && candidates.len() == 1
                {
                    restored.push((index, candidates.drain().next().unwrap()));
                }
                candidates.clear();
                prompts.next();
            } else if target.is_some()
                && frame["method"] == "session/update"
                && frame["params"]["sessionId"] == self.session_id
                && let Some(id) = events::assigned_prompt_id(&frame["params"])
            {
                candidates.insert(id.to_owned());
            }
        }
        // Only the last, checkpointed active prompt may lack a reply.
        if consumed.limit() == 0
            && let Some((rpc, Some(index))) = prompts.next()
            && Some(rpc) == self.active_prompt
            && prompts.next().is_none()
            && candidates.len() == 1
        {
            restored.push((index, candidates.drain().next().unwrap()));
        }
        for (index, id) in restored {
            self.set_prompt_message_id(index, &id);
        }
        self.prompt_id_evidence = true;
    }

    fn set_prompt_message_id(&mut self, index: usize, id: &str) {
        if self.items[index]["message_id"].is_null() {
            self.items.edit_metadata(index)["message_id"] = json!(id);
            self.history_dirty.insert(index);
            self.projection_dirty = true;
        }
    }

    /// Reconcile legacy user echoes with the native events already consumed
    /// by this checkpoint. Never advance the live cursor while doing so.
    pub(super) fn upgrade_steer_evidence(&mut self, stdout: &std::path::Path) {
        use std::io::{BufRead, BufReader, Read};
        if self.steer_evidence {
            return;
        }
        self.steer_evidence = true;
        let mut statuses: HashMap<_, _> = self
            .items
            .iter()
            .filter(|item| item["steered"] == true)
            .filter_map(|item| Some((item["id"].as_str()?.to_owned(), "unconfirmed")))
            .collect();
        if statuses.is_empty() {
            return;
        }
        let reader = sdkhost_client::segments::Reader::new(stdout.to_path_buf());
        for line in BufReader::new(reader.take(self.stdout_offset))
            .lines()
            .map_while(Result::ok)
        {
            let Ok(frame) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let params = &frame["params"];
            if frame["method"] != "session/update" || params["sessionId"] != self.session_id {
                continue;
            }
            for (id, _, status) in events::steering_updates(&params["update"]) {
                if let Some(previous) = statuses.get_mut(id) {
                    *previous = events::steer_transition(previous, status);
                }
            }
        }
        for (id, status) in statuses {
            if let Some(item) = self.item_mut(&id) {
                item["steer_status"] = json!(status);
            }
        }
    }

    pub(super) fn alloc_item_id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}-{}", self.next_item_id);
        self.next_item_id += 1;
        id
    }

    pub(super) fn persist(&mut self) -> Result<(), String> {
        if let Some(error) = self.checkpoint_error.clone() {
            return Err(error);
        }
        if let Some(path) = self.checkpoint.clone()
            && let Err(error) = checkpoint::save(&path, self)
        {
            self.checkpoint_error = Some(error.clone());
            self.runtime_error = Some(error.clone());
            return Err(error);
        }
        self.checkpoint_error = None;
        self.checkpoint_dirty = false;
        self.last_persisted = Some(std::time::Instant::now());
        Ok(())
    }

    pub(super) fn publish(&mut self) {
        self.seq += 1;
        if self.observing {
            return;
        }
        if self.persist().is_err() {
            return;
        }
        self.broadcast();
    }

    pub(super) fn broadcast(&mut self) {
        // Public SSE frame: windowed items, no subtask transcripts.
        let edits = self.items.take_edits();
        self.events.publish("kiro", edits, || {
            let start = self.window_start();
            (
                self.snapshot_header(&self.uid, &self.cwd, true),
                self.items[start..]
                    .iter()
                    .enumerate()
                    .map(|(index, row)| (start + index, row))
                    .collect(),
            )
        });
    }

    pub(super) fn supports_method(&self, method: &str) -> bool {
        if let Some(name) = method.strip_prefix("session/")
            && matches!(name, "list" | "fork" | "delete" | "rename")
        {
            return self.agent_capabilities["sessionCapabilities"][name].is_object();
        }
        self.agent_capabilities
            .pointer("/_meta/kiro/extensionMethods")
            .and_then(Value::as_array)
            .is_some_and(|methods| methods.iter().any(|entry| entry.as_str() == Some(method)))
    }

    pub(super) fn apply_initialize_result(&mut self, res: &Value) {
        self.initialized = true;
        if let Some(caps) = res.get("agentCapabilities") {
            self.agent_capabilities = caps.clone();
        }
    }

    pub(super) fn apply_open_result(&mut self, sid: &str, res: &Value) {
        self.session_id = sid.to_string();
        if self.uid.is_empty() {
            self.uid = format!("kiro:{sid}");
        }
        if let Some(modes) = res.get("modes")
            && !modes.is_null()
        {
            self.modes = modes.clone();
            if let Some(cur) = modes["currentModeId"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
            {
                self.mode = Some(cur.to_string());
            }
        }
        if let Some(models) = res.get("models")
            && !models.is_null()
        {
            self.models = models.clone();
            if let Some(cur) = models["currentModelId"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
            {
                self.model = Some(cur.to_string());
                self.model_observed = false;
            }
        }
        if let Some(arr) = res
            .get("configOptions")
            .or_else(|| res.get("options"))
            .and_then(|v| v.as_array())
        {
            self.apply_config_options(arr);
        }
        if let Some(meta) = res.get("metadata").or_else(|| res.get("_meta")) {
            self.apply_metadata(meta);
        }
        self.publish();
    }
}

pub(super) fn mark_exit(session: &Arc<Session>, reason: &str) {
    let mut st = session.state.lock().unwrap();
    st.cancel_model_retry();
    if st.running {
        st.fail_turn(reason);
        st.error_kind = Some("kiro_sdk_process_exited".into());
        st.active_prompt = None;
    }
    st.interrupt_subtasks();
    st.requests.clear();
    st.runtime_error = Some(reason.to_string());
    session.project(&mut st);
    st.publish();
}
