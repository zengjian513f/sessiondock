//! Per-thread live state: the daemon's view of one loaded thread as this
//! bridge has observed it since `thread/resume`. Only the in-flight turn and
//! open server requests are kept — completed turns are in the native rollout.
//! Every change is applied and broadcast under one lock, so a page that takes
//! a snapshot and subscribes in the same critical section sees each event
//! exactly once.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};

use indexmap::IndexMap;
use serde_json::{Value, json};
use tokio::sync::broadcast;

const EVENT_BUFFER: usize = 4096;

pub struct LiveThread {
    id: String,
    tx: broadcast::Sender<Arc<str>>,
    state: Mutex<State>,
    subscribers: AtomicUsize,
    pub resume_lock: tokio::sync::Mutex<()>,
    pub(super) background_poll: tokio::sync::Mutex<Option<Instant>>,
}

#[derive(Default)]
struct State {
    seq: u64,
    turn_revision: u64,
    queue: Value,
    accepted: Value,
    starting: bool,
    generation: Option<u64>,
    resume: Value,
    settings: Value,
    status: Value,
    turn: Option<Value>,
    /// Last observed terminal outcome, without retaining completed turn items.
    last_turn: Value,
    items: IndexMap<String, Value>,
    // Newly completed notifications need not have reached native history yet.
    // Only retain these bodies until the end of this turn.
    tool_bodies: IndexMap<String, Value>,
    background: super::background::Background,
    /// Open server requests keyed by the JSON spelling of their id.
    requests: IndexMap<String, Request>,
    usage: Value,
    recorded_limits: Value,
    last_error: Value,
    retry_error: Value,
    capacity: super::capacity::Retry,
}

struct Request {
    generation: u64,
    id: Value,
    method: String,
    params: Value,
}

impl LiveThread {
    pub fn new(id: &str) -> Arc<Self> {
        let (tx, _) = broadcast::channel(EVENT_BUFFER);
        Arc::new(Self {
            id: id.to_string(),
            tx,
            state: Mutex::new(State::default()),
            subscribers: AtomicUsize::new(0),
            resume_lock: tokio::sync::Mutex::new(()),
            background_poll: tokio::sync::Mutex::new(None),
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn loaded_on(&self) -> Option<u64> {
        self.state.lock().expect("live").generation
    }

    pub fn seed_usage(&self, snapshot: super::usage::Snapshot) {
        let mut state = self.state.lock().expect("live");
        // A live notification arriving during disk recovery is newer.
        if state.usage.is_null() {
            state.usage = snapshot.usage;
        }
        state.recorded_limits = snapshot.limits;
    }

    pub fn loaded(&self, generation: u64, mut resume: Value) {
        if let Some(thread) = resume.get_mut("thread").and_then(Value::as_object_mut) {
            thread.remove("turns");
        }
        let mut state = self.state.lock().expect("live");
        state.generation = Some(generation);
        state.status = resume["thread"]["status"].clone();
        state.settings = resume.clone();
        state
            .settings
            .as_object_mut()
            .expect("resume object")
            .remove("thread");
        state.settings["effort"] = resume["reasoningEffort"].clone();
        state.resume = resume;
        let raw = json!({"summary": summary(&state)});
        let event = state.event("thread/resumed", raw);
        let _ = self.tx.send(event);
    }

    pub fn summary(&self) -> Value {
        summary(&self.state.lock().expect("live"))
    }

    pub(super) fn watching_background(&self) -> bool {
        self.subscribers.load(Ordering::Relaxed) != 0
            || self.state.lock().expect("live").background.is_running()
    }

    pub(super) fn observe_background(&self, generation: u64, method: &str, params: &Value) {
        let mut state = self.state.lock().expect("live");
        if state.generation == Some(generation) && params["threadId"] == self.id {
            let selected = self.subscribers.load(Ordering::Relaxed) != 0;
            state.background.observe(method, params, selected);
        }
    }

    pub(super) fn set_background(
        &self,
        generation: u64,
        commands: Vec<super::background::Command>,
    ) {
        let mut state = self.state.lock().expect("live");
        if state.generation == Some(generation) && state.background.replace(commands) {
            let rows = state.background.rows();
            let event = state.event(
                "bridge/backgroundCommands",
                json!({"background_commands": rows}),
            );
            let _ = self.tx.send(event);
        }
    }

    pub(super) fn background_rows(&self, generation: u64) -> Option<Vec<Value>> {
        let state = self.state.lock().expect("live");
        (state.generation == Some(generation) && state.background.known)
            .then(|| state.background.rows())
    }

    pub(super) fn background_output(&self, generation: u64, task: &str) -> Option<Value> {
        let state = self.state.lock().expect("live");
        (state.generation == Some(generation))
            .then(|| state.background.output(task))
            .flatten()
    }

    pub fn active_turn(&self) -> Option<String> {
        let state = self.state.lock().expect("live");
        state
            .turn
            .as_ref()
            .and_then(|turn| turn["id"].as_str())
            .map(str::to_string)
    }

    pub(super) fn tool_body(&self, turn: &str, id: &str) -> Option<Value> {
        let state = self.state.lock().expect("live");
        if state.turn.as_ref()?["id"] != turn {
            return None;
        }
        state.tool_bodies.get(id).cloned()
    }

    pub(super) fn missing_active_turn(&self) -> Option<u64> {
        let state = self.state.lock().expect("live");
        (state.turn.is_none() && state.status["type"] == "active").then_some(state.turn_revision)
    }

    /// A turn that began before subscription has no turn/started event here.
    /// Its paginated snapshot must not resurrect a turn completed meanwhile.
    pub(super) fn recover_active_turn(&self, revision: u64, turn: &Value) {
        let mut state = self.state.lock().expect("live");
        if state.turn_revision != revision
            || state.turn.is_some()
            || state.status["type"] != "active"
            || turn["status"] != "inProgress"
            || turn["id"].as_str().is_none_or(str::is_empty)
        {
            return;
        }
        state.turn = Some(turn.clone());
        state.starting = false;
        let mut recovered = IndexMap::new();
        for item in turn["items"].as_array().into_iter().flatten() {
            if let Some(id) = item["id"].as_str() {
                recovered.insert(id.to_owned(), item.clone());
            }
        }
        // Keep native order while giving notifications received during the
        // read precedence over the older recovered bodies.
        recovered.extend(std::mem::take(&mut state.items));
        state.items = recovered;
        // Cold recovery precedes the first subscription. Avoid serializing
        // the entire turn into a notification with no receivers.
        if self.tx.receiver_count() != 0 {
            let event = state.event("turn/started", json!({"threadId":self.id,"turn":turn}));
            let _ = self.tx.send(event);
        }
    }

    pub(super) fn capacity_check(&self) -> Option<(String, String)> {
        let mut state = self.state.lock().expect("live");
        if !matches!(
            state.last_turn["status"].as_str(),
            Some("failed" | "completed")
        ) || state.capacity.checked
        {
            return None;
        }
        if !state.last_error.is_null() || state.resume["thread"]["path"].as_str().is_none() {
            state.capacity.checked = true;
            return None;
        }
        Some((
            state.last_turn["id"].as_str()?.to_owned(),
            state.resume["thread"]["path"].as_str()?.to_owned(),
        ))
    }

    pub(super) fn capacity_error(&self, turn: &str, error: Value) {
        let mut state = self.state.lock().expect("live");
        if state.last_turn["id"] != turn
            || !matches!(
                state.last_turn["status"].as_str(),
                Some("failed" | "completed")
            )
        {
            return;
        }
        if state.capacity.checked {
            return;
        }
        state.capacity.checked = true;
        if state.capacity.schedule(&error) {
            state.last_error = error;
            let retry = state.capacity.summary();
            let event = state.event("bridge/capacityRetry", retry);
            let _ = self.tx.send(event);
        } else if state.last_turn["status"] == "completed" {
            state.capacity.cancel();
        }
    }

    pub(super) fn take_capacity_retry(&self) -> bool {
        let mut state = self.state.lock().expect("live");
        if state.starting
            || state.turn.is_some()
            || !state.requests.is_empty()
            || !matches!(state.status["type"].as_str(), Some("idle" | "systemError"))
            || !state.capacity.due()
        {
            return false;
        }
        state.capacity.deadline = None;
        state.capacity.starting = true;
        state.starting = true;
        let event = state.event("bridge/capacityRetry", Value::Null);
        let _ = self.tx.send(event);
        true
    }

    pub(super) fn cancel_capacity_retry(&self) -> bool {
        let mut state = self.state.lock().expect("live");
        let pending = state.capacity.deadline.is_some();
        state.capacity.cancel();
        if pending {
            let event = state.event("bridge/capacityRetry", Value::Null);
            let _ = self.tx.send(event);
        }
        pending
    }

    pub fn ready_to_start(&self) -> bool {
        let state = self.state.lock().expect("live");
        !state.starting
            && state.turn.is_none()
            && state.requests.is_empty()
            && matches!(state.status["type"].as_str(), Some("idle" | "systemError"))
    }

    pub fn starting(&self, value: bool) {
        self.state.lock().expect("live").starting = value;
    }

    pub fn attach(&self, preview: bool) -> (Value, broadcast::Receiver<Arc<str>>) {
        let state = self.state.lock().expect("live");
        self.subscribers.fetch_add(1, Ordering::SeqCst);
        // Project before cloning: the original turn and the reconciled item
        // map can each contain hundreds of MiB of completed tool output.
        let mut turn = state.turn.as_ref();
        let projected;
        if preview && let Some(fields) = turn.and_then(Value::as_object) {
            projected = Value::Object(
                fields
                    .iter()
                    .filter(|(key, _)| key.as_str() != "items")
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect(),
            );
            turn = Some(&projected);
        }
        let items = state.items.values().filter(|item| {
            !preview
                || item["sdk_active"]
                    .as_bool()
                    .unwrap_or(item["status"] == "inProgress")
                || matches!(
                    item["type"].as_str(),
                    Some("userMessage" | "agentMessage" | "reasoning")
                )
                || item.get("questions").is_some()
        });
        let snapshot = json!({
            "seq": state.seq, "type": "snapshot",
            "raw": {
                "summary": summary(&state),
                "background_commands": state.background.rows(),
                "turn": turn,
                "items": items.collect::<Vec<_>>(),
                "requests": state.requests.iter().map(|(key, request)| json!({
                    "key": key, "method": request.method, "params": request.params,
                })).collect::<Vec<_>>(),
            },
        });
        (snapshot, self.tx.subscribe())
    }

    pub fn detach(&self) {
        self.subscribers.fetch_sub(1, Ordering::SeqCst);
    }

    pub fn request_id(&self, key: &str, generation: u64) -> Option<Value> {
        let state = self.state.lock().expect("live");
        state
            .requests
            .get(key)
            .filter(|request| request.generation == generation)
            .map(|request| request.id.clone())
    }

    pub fn request(&self, generation: u64, id: Value, method: &str, params: Value) {
        let key = id.to_string();
        let mut state = self.state.lock().expect("live");
        state.requests.insert(
            key.clone(),
            Request {
                generation,
                id,
                method: method.to_string(),
                params: params.clone(),
            },
        );
        let event = state.event(method, json!({"key": key, "params": params}));
        let _ = self.tx.send(event);
    }

    pub fn apply(&self, method: &str, mut params: Value) {
        let received = crate::sdk_message_time::now();
        let mut state = self.state.lock().expect("live");
        if method == "turn/started" && params["turn"].is_object() {
            let turn = &mut params["turn"];
            let time = crate::sdk_message_time::MessageTime::new(turn, Some(received));
            time.stamp(turn);
        } else if matches!(method, "item/started" | "item/completed") && params["item"].is_object()
        {
            let turn_id = params["turnId"].clone();
            let item = &mut params["item"];
            if let Some(previous) = item["id"].as_str().and_then(|id| state.items.get(id)) {
                crate::sdk_message_time::preserve(item, previous);
            }
            crate::sdk_message_time::MessageTime::new(item, Some(received)).stamp(item);
            item["sdk_active"] = json!(method == "item/started");
            if turn_id.is_string() {
                item["sdk_turn_id"] = turn_id;
            }
        }
        if matches!(
            method,
            "turn/started" | "turn/completed" | "thread/reverted"
        ) {
            state.tool_bodies.clear();
            if let Some(turn) = params.get_mut("turn") {
                super::tool_output::compact_turn(turn);
            }
        } else if matches!(method, "item/started" | "item/completed")
            && let Some(id) = params["item"]["id"].as_str().map(str::to_owned)
        {
            state.tool_bodies.shift_remove(&id);
            if method == "item/completed"
                && let Some(full) = super::tool_output::compact(&mut params["item"])
            {
                state.tool_bodies.insert(id, full);
            }
        }
        let previous = state.capacity.summary();
        state.reduce(method, &params);
        let retry = state.capacity.summary();
        let event = state.event(method, params);
        let _ = self.tx.send(event);
        if previous != retry {
            let event = state.event("bridge/capacityRetry", retry);
            let _ = self.tx.send(event);
        }
    }

    /// Tell attached pages to reload; the sender drops with this thread.
    pub fn reset(&self, reason: &str) {
        let mut state = self.state.lock().expect("live");
        state.generation = None;
        state.background = super::background::Background::default();
        let event = state.event("bridge/reset", json!({"reason": reason}));
        let _ = self.tx.send(event);
    }
}

fn summary(state: &State) -> Value {
    json!({
        "resume": state.resume, "settings": state.settings, "status": state.status,
        "usage": state.usage, "last_error": state.last_error, "retry_error": state.retry_error,
        "last_turn": state.last_turn, "capacity_retry": state.capacity.summary(),
        "queue":state.queue, "accepted":state.accepted,
        "recorded_limits": state.recorded_limits,
        "background_commands": state.background.rows(),
    })
}

impl State {
    fn event(&mut self, method: &str, raw: Value) -> Arc<str> {
        self.seq += 1;
        // `raw` is an opaque key on the Hub's namespace rewrite, so native
        // payloads cross the proxy byte-for-byte.
        Arc::from(json!({"seq": self.seq, "method": method, "raw": raw}).to_string())
    }

    fn reduce(&mut self, method: &str, params: &Value) {
        if matches!(
            method,
            "turn/started" | "turn/completed" | "thread/reverted"
        ) {
            self.turn_revision += 1;
        }
        let item_id = params["itemId"].as_str().unwrap_or_default().to_string();
        let delta = params["delta"].as_str().unwrap_or_default();
        // Native item activity means a recoverable error's retry resumed.
        // Keep final failures until a new turn or a successful completion.
        if matches!(
            method,
            "item/started"
                | "item/completed"
                | "item/agentMessage/delta"
                | "item/plan/delta"
                | "item/commandExecution/outputDelta"
                | "item/reasoning/summaryTextDelta"
                | "item/reasoning/textDelta"
        ) {
            self.retry_error = Value::Null;
        }
        match method {
            "bridge/queue" => {
                self.queue = params["queue"].clone();
                self.accepted = params["accepted"].clone();
            }
            "turn/started" => {
                if !self.capacity.starting {
                    self.capacity.cancel();
                }
                self.capacity.starting = false;
                self.capacity.checked = false;
                self.starting = false;
                self.turn = Some(params["turn"].clone());
                self.last_turn = Value::Null;
                self.items.clear();
                self.last_error = Value::Null;
                self.retry_error = Value::Null;
            }
            "turn/completed" => {
                self.capacity.starting = false;
                self.capacity.checked = false;
                self.starting = false;
                self.turn = None;
                self.last_turn = json!({
                    "id": params["turn"]["id"], "status": params["turn"]["status"],
                });
                // The upstream reasoning-disabled response can be a successful
                // final assistant message, with no native error at all. Match
                // only the complete final reply, never quotes or commentary.
                let reply_error = params["turn"]["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .rev()
                    .chain(self.items.values().rev())
                    .find(|item| item["type"] == "agentMessage")
                    .filter(|item| item["phase"] == "final_answer")
                    .and_then(|item| item["text"].as_str())
                    .and_then(super::capacity::reasoning_disabled);
                self.items.clear();
                self.retry_error = Value::Null;
                if params["turn"]["status"] == "completed" {
                    self.last_error = reply_error.unwrap_or(Value::Null);
                } else if params["turn"]["status"] == "failed" && !params["turn"]["error"].is_null()
                {
                    self.last_error = params["turn"]["error"].clone();
                }
                if matches!(
                    params["turn"]["status"].as_str(),
                    Some("failed" | "completed")
                ) {
                    if !self.capacity.schedule(&self.last_error) && !self.last_error.is_null() {
                        self.capacity.cancel();
                    }
                } else {
                    self.capacity.cancel();
                }
            }
            "thread/reverted" => {
                self.capacity.cancel();
                self.turn = None;
                self.last_turn = Value::Null;
                self.items.clear();
                self.requests.clear();
                self.usage = Value::Null;
                self.last_error = Value::Null;
                self.retry_error = Value::Null;
            }
            "item/started" | "item/completed" => {
                if let Some(id) = params["item"]["id"].as_str() {
                    let mut item = params["item"].clone();
                    // Native compaction items have no status; retain their event
                    // phase so reconnect snapshots do not report completion early.
                    if item["type"] == "contextCompaction" {
                        item["status"] = json!(if method == "item/started" {
                            "inProgress"
                        } else {
                            "completed"
                        });
                    }
                    self.items.insert(id.to_string(), item);
                }
            }
            "item/agentMessage/delta" | "item/plan/delta" => {
                append(&mut self.items, &item_id, "text", delta)
            }
            "item/commandExecution/outputDelta" => {
                append(&mut self.items, &item_id, "aggregatedOutput", delta)
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                let (field, index) = if method.ends_with("summaryTextDelta") {
                    ("summary", params["summaryIndex"].as_u64())
                } else {
                    ("content", params["contentIndex"].as_u64())
                };
                if let Some(item) = self.items.get_mut(&item_id) {
                    let index = index.unwrap_or(0) as usize;
                    if !item[field].is_array() {
                        item[field] = json!([]);
                    }
                    let parts = item[field].as_array_mut().expect("array");
                    while parts.len() <= index {
                        parts.push(json!(""));
                    }
                    match &mut parts[index] {
                        Value::String(text) => text.push_str(delta),
                        value => *value = Value::String(delta.to_owned()),
                    }
                }
            }
            "serverRequest/resolved" => {
                self.requests.shift_remove(&params["requestId"].to_string());
            }
            "thread/status/changed" => self.status = params["status"].clone(),
            "thread/settings/updated" => {
                if self.settings != params["threadSettings"] {
                    self.capacity.cancel();
                }
                self.settings = params["threadSettings"].clone();
            }
            "thread/tokenUsage/updated" => self.usage = params["tokenUsage"].clone(),
            "thread/name/updated" => {
                if self.resume["thread"].is_object() {
                    self.resume["thread"]["name"] = params["threadName"].clone();
                }
            }
            "error" => {
                if params["willRetry"] == true {
                    self.retry_error = params["error"].clone();
                    self.last_error = Value::Null;
                } else {
                    self.last_error = params["error"].clone();
                    self.retry_error = Value::Null;
                }
            }
            _ => {}
        }
    }
}

fn append(items: &mut IndexMap<String, Value>, id: &str, field: &str, delta: &str) {
    if let Some(item) = items.get_mut(id) {
        match &mut item[field] {
            Value::String(text) => text.push_str(delta),
            value => *value = Value::String(delta.to_owned()),
        }
    }
}
