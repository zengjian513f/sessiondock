//! Projection of observed ACP messages; persisted history remains independent.
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::time::Instant;

use super::background::{self, Background};

type ErrorKind = Option<&'static str>;

pub(super) enum Outcome {
    OffsetOnly,
    Chunk,
    Published,
    Reply(Value),
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Live {
    #[serde(skip)]
    pub checkpoint: Option<std::path::PathBuf>,
    #[serde(skip)]
    pub last_checkpoint: Option<Instant>,
    #[serde(skip)]
    pub last_checkpoint_error: Option<String>,
    #[serde(default)]
    pub host_key: Option<String>,
    #[serde(default)]
    pub stdout_offset: u64,
    #[serde(default)]
    pub setup_pending: bool,
    #[serde(default)]
    pub initialized: Value,
    #[serde(default)]
    pub completed_rpcs: HashSet<u64>,
    pub sid: String,
    pub running: bool,
    pub cancel_requested: bool,
    pub prompt_started: bool,
    pub items: crate::sdk_frames::Rows,
    #[serde(skip)]
    message_time: crate::sdk_message_time::MessageTime,
    pub requests: HashMap<String, Value>,
    pub receipts: HashMap<String, Value>,
    pub error: Option<String>,
    #[serde(default)]
    pub runtime_error: Option<String>,
    #[serde(default)]
    pub last_turn: Value,
    #[serde(default)]
    pub retry: Value,
    #[serde(default)]
    pub compact: Value,
    #[serde(deserialize_with = "deserialize_error_kind")]
    pub error_kind: ErrorKind,
    pub config: Value,
    pub models: Value,
    #[serde(default)]
    pub effort: Value,
    pub modes: Value,
    pub usage: Value,
    pub billing: Value,
    pub context: Value,
    pub extensions: HashMap<String, bool>,
    pub steers: HashMap<String, Value>,
    pub native_tasks: HashSet<String>,
    pub incomplete_tasks: bool,
    #[serde(default)]
    pub background: Background,
    pub seq: u64,
    pub turn: u64,
    pub generation: u64,
    segment: u64,
    #[serde(skip, default = "events")]
    pub events: crate::sdk_frames::Frames,
}

impl Live {
    pub fn new(sid: String) -> Self {
        Self {
            checkpoint: None,
            last_checkpoint: None,
            last_checkpoint_error: None,
            host_key: None,
            stdout_offset: 0,
            setup_pending: false,
            initialized: Value::Null,
            completed_rpcs: HashSet::new(),
            sid,
            running: false,
            cancel_requested: false,
            prompt_started: false,
            items: Default::default(),
            message_time: Default::default(),
            requests: HashMap::new(),
            receipts: HashMap::new(),
            error: None,
            runtime_error: None,
            last_turn: Value::Null,
            retry: Value::Null,
            compact: Value::Null,
            error_kind: None,
            config: Value::Null,
            models: Value::Null,
            effort: Value::Null,
            modes: Value::Null,
            usage: Value::Null,
            billing: Value::Null,
            context: Value::Null,
            extensions: HashMap::new(),
            steers: HashMap::new(),
            native_tasks: HashSet::new(),
            incomplete_tasks: false,
            background: Background::default(),
            seq: 0,
            turn: 0,
            generation: 0,
            segment: 0,
            events: events(),
        }
    }
    pub fn normalize_item(item: &mut Value) {
        if item["role"] == "tool" {
            item["name"] = item["tool_name"].clone();
            item["text"] = json!(content_text(&item["tool_input"]));
            if !item["tool_result"].is_null() || !item["tool_content"].is_null() {
                item["result"] = json!({
                    "role": "tool_result",
                    "text": item["content"],
                    "error": item["error"],
                });
            } else if let Some(object) = item.as_object_mut() {
                object.remove("result");
            }
        } else {
            item["text"] = item["content"].clone();
        }
    }
    pub fn normalize_items(&mut self) {
        for item in self.items.iter_mut() {
            Self::normalize_item(item);
        }
    }
    pub fn snapshot(&self) -> Value {
        let mut snapshot = self.snapshot_header();
        snapshot["raw"]["items"] = json!(self.items);
        crate::presentation::native_snapshot("grok", snapshot)
    }
    fn snapshot_header(&self) -> Value {
        let mut requests: Vec<_> = self.requests.values().cloned().collect();
        requests.sort_by(|a, b| a["key"].as_str().cmp(&b["key"].as_str()));
        let mut steers: Vec<_> = self.steers.values().cloned().collect();
        steers.sort_by_key(|r| r["order"].as_u64());
        let mut raw = json!({"session_id":self.sid,"running":self.running,"requests":requests,
            "progress":self.prompt_started.then(||json!({})),
            "capabilities":{"steer":self.extensions.get("steer").copied().unwrap_or(true)},
            "last_turn":self.last_turn,"runtime_error":self.runtime_error,"retry":self.retry,"compact":self.compact,
            "native_tasks":self.native_tasks,"native_tasks_incomplete":self.incomplete_tasks,"steers":steers,"configOptions":self.config,"modes":self.modes,"mode":self.modes["currentModeId"],
            "background_commands":self.background.commands(true),"background_timers":self.background.timers(),
            "model":self.models["currentModelId"],"effort":self.effort,
            "usage":self.usage,"billing":self.billing,"context_usage":self.context,"extension_support":self.extensions});
        for (id, name) in [("model", "model"), ("reasoning_effort", "effort")] {
            if let Some(option) = self.config.as_array().and_then(|options| {
                options
                    .iter()
                    .find(|o| o["id"] == id && o["currentValue"].is_string())
            }) {
                raw[name] = option["currentValue"].clone();
            }
        }
        if let Some(error) = &self.error {
            raw["error"] = json!(error);
            raw["error_kind"] = json!(self.error_kind);
        }
        json!({"seq":self.seq,"type":"snapshot","raw":raw})
    }
    pub fn has_pending_steers(&self) -> bool {
        self.steers.values().any(|r| {
            r["generation"] == self.generation
                && matches!(
                    r["status"].as_str(),
                    Some("dispatching" | "native_queued" | "native_received" | "uncertain")
                )
        })
    }
    pub fn save_checkpoint(&mut self) -> std::io::Result<()> {
        if let Some(path) = &self.checkpoint {
            super::transport::save(path, self)?;
            self.last_checkpoint = Some(Instant::now());
        }
        Ok(())
    }
    pub fn save_checkpoint_throttled(&mut self) -> std::io::Result<()> {
        if self
            .last_checkpoint
            .is_none_or(|t| t.elapsed() >= std::time::Duration::from_millis(250))
        {
            self.save_checkpoint()?;
        }
        Ok(())
    }
    pub fn publish(&mut self) {
        self.publish_with(true);
    }
    pub fn publish_throttled(&mut self) {
        self.publish_with(false);
    }
    fn publish_with(&mut self, force_checkpoint: bool) {
        self.seq += 1;
        let res = if force_checkpoint {
            self.save_checkpoint()
        } else {
            self.save_checkpoint_throttled()
        };
        if let Err(error) = res {
            let msg = format!("grok_sdk_checkpoint: {error}");
            self.last_checkpoint_error = Some(msg.clone());
            self.error = Some(msg);
            self.error_kind = Some("transport");
        } else {
            self.last_checkpoint_error = None;
        }
        let edits = self.items.take_edits();
        self.events.publish("grok", edits, || {
            (
                self.snapshot_header(),
                self.items.iter().enumerate().collect(),
            )
        });
    }
    pub fn settings(&mut self, result: &Value) {
        if let Some(config) = result.get("configOptions") {
            self.config = config.clone();
        }
        if let Some(modes) = result.get("modes") {
            self.modes = modes.clone();
        }
        if let Some(models) = result.get("models") {
            self.models = models.clone();
        }
    }
    pub fn finish_prompt(&mut self, result: &Result<Value, String>) {
        self.retry = Value::Null;
        self.last_turn = match result {
            Ok(value) => json!({"status":match value["stopReason"].as_str() {
                Some("cancelled") => "interrupted",
                Some("max_tokens" | "max_turn_requests" | "refusal") => "incomplete",
                Some("end_turn") => "completed",
                _ => "unknown",
            },"stop_reason":value["stopReason"],"id":self.turn}),
            Err(error) => json!({"status":"failed","error":error,"id":self.turn}),
        };
    }
    pub fn receive_at(&mut self, message: &Value, received: Option<String>) -> Outcome {
        self.message_time =
            crate::sdk_message_time::MessageTime::new(&message["params"]["update"], received);
        let params = &message["params"];
        let sid = params["sessionId"].as_str();
        let ours = sid.is_some_and(|sid| self.sid.is_empty() || sid == self.sid);
        if ours
            && matches!(
                message["method"].as_str(),
                Some("_x.ai/session/interjection" | "x.ai/session/interjection")
            )
        {
            if params["_meta"]["isReplay"] == true {
                return Outcome::OffsetOnly;
            }
            if let Some(id) = params["interjectionId"].as_str()
                && let Some(receipt) = self.steers.get_mut(id)
            {
                receipt["native_received"] = json!(true);
                receipt["status"] = json!("native_received");
                // Actor enqueue is observable; safe-point/model consumption is not.
                receipt["consumed"] = Value::Null;
                self.publish();
                return Outcome::Published;
            }
            self.push_item(
                json!({"id":format!("grok:{}:native-steer:{}",self.sid,self.seq),
                "role":"user","content":params["text"],"delivery":"steer","native":params}),
            );
            self.publish();
            return Outcome::Published;
        }
        if message.get("id").is_none()
            && matches!(
                message["method"].as_str(),
                Some("_x.ai/models/update" | "x.ai/models/update")
            )
            && params["availableModels"]
                .as_array()
                .is_some_and(|rows| rows.len() > 1)
        {
            // Without a native models cache, initialize and session/new list
            // only the configured model; the full catalog arrives here.
            let current = self
                .models
                .get("currentModelId")
                .filter(|value| !value.is_null())
                .cloned();
            self.models = params.clone();
            if let Some(current) = current {
                self.models["currentModelId"] = current;
            }
            self.publish();
            return Outcome::Published;
        }
        if let Some(id) = message.get("id") {
            let method = message["method"].as_str().unwrap_or("");
            let method = method.strip_prefix('_').unwrap_or(method);
            if ours && matches!(method, "x.ai/ask_user_question" | "x.ai/exit_plan_mode") {
                let key = format!("{}:{}", self.generation, id);
                let mut request =
                    json!({"key":key,"native_method":method,"native":params,"rpc_id":id});
                if method == "x.ai/ask_user_question" {
                    let mut questions = params["questions"].clone();
                    if let Some(questions) = questions.as_array_mut() {
                        for question in questions {
                            question["key"] = question["question"].clone();
                            if let Some(multiple) = question.get("multi_select").cloned() {
                                question["multiSelect"] = multiple;
                            }
                        }
                    }
                    request["type"] = json!("question");
                    request["title"] = json!("Grok 需要回答");
                    request["questions"] = questions;
                    request["mode"] = params["mode"].clone();
                } else {
                    request["type"] = json!("approval");
                    request["title"] = json!("Grok 计划批准");
                    request["description"] = params["planContent"].clone();
                    request["options"] = json!([
                        {"label":"批准计划","value":{"outcome":"approved"}},
                        {"label":"要求修改","value":{"outcome":"cancelled"}},
                        {"label":"放弃计划","value":{"outcome":"abandoned"}}]);
                }
                self.requests.insert(key, request);
                self.publish();
                return Outcome::Published;
            }
            if message["method"] == "session/request_permission" && ours {
                let key = format!("{}:{}", self.generation, id);
                let options = params["options"]
                    .as_array()
                    .map(|options| {
                        options
                            .iter()
                            .map(|o| {
                                json!({
                    "label":o["name"],"value":o["optionId"],"kind":o["kind"]})
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                self.requests.insert(key.clone(), json!({"key":key,"type":"approval",
                    "title":params["toolCall"]["title"].as_str().unwrap_or("Grok 工具执行审批"),
                    "description":params["toolCall"].to_string(),"options":options,"native":params,"rpc_id":id}));
                self.publish();
                return Outcome::Published;
            }
            return Outcome::Reply(
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unsupported ACP client method"}}),
            );
        }
        let method = message["method"].as_str().unwrap_or_default();
        let method = method.strip_prefix('_').unwrap_or(method);
        let update = &params["update"];
        let tag = update["sessionUpdate"].as_str().unwrap_or_default();
        let routed = matches!(
            (method, tag),
            (
                "session/update" | "x.ai/session/update" | "x.ai/session_notification",
                _
            ) | ("x.ai/task_backgrounded", "task_backgrounded")
                | ("x.ai/task_completed", "task_completed")
                | ("x.ai/monitor_event", "monitor_event")
                | ("x.ai/scheduled_task_created", "scheduled_task_created")
                | ("x.ai/scheduled_task_fired", "scheduled_task_fired")
                | ("x.ai/scheduled_task_deleted", "scheduled_task_deleted")
        );
        if !ours || !routed {
            return Outcome::OffsetOnly;
        }
        let replay = update["_meta"]["isReplay"] == true || params["_meta"]["isReplay"] == true;
        if !self.sid.is_empty() {
            if tag == "tool_call_update" && !replay && self.background.observe_shell_output(update)
            {
                // The selected-task reader sees the new tail. Background
                // stdout need not be copied into every conversation snapshot.
                return Outcome::OffsetOnly;
            }
            if self.background.update(update, &self.sid) && replay {
                self.publish();
                return Outcome::Published;
            }
        }
        if replay {
            return Outcome::OffsetOnly;
        }
        match tag {
            "agent_message_chunk" => {
                self.retry = Value::Null;
                self.chunk("assistant", &update["content"]);
            }
            "agent_thought_chunk" => {
                self.retry = Value::Null;
                self.chunk("thinking", &update["content"]);
            }
            "user_message_chunk" => {
                // Grok may echo the accepted prompt. Keep the bridge's stable
                // request-id user row instead of showing it twice.
                if !self.running {
                    self.chunk("user", &update["content"]);
                } else {
                    return Outcome::OffsetOnly;
                }
            }
            "tool_call" | "tool_call_update" => {
                self.segment += 1;
                let Some(id) = update["toolCallId"].as_str() else {
                    return Outcome::OffsetOnly;
                };
                let item_id = format!("grok:{}:tool:{id}", self.sid);
                let index = self
                    .items
                    .iter()
                    .position(|i| i["id"] == item_id)
                    .unwrap_or_else(|| {
                        self.push_item(
                            json!({"id":item_id,"role":"tool","content":"","tool_call_id":id}),
                        );
                        self.items.len() - 1
                    });
                let item = &mut self.items[index];
                for (native, projected) in [
                    ("title", "tool_name"),
                    ("rawInput", "tool_input"),
                    ("rawOutput", "tool_result"),
                    ("status", "status"),
                    ("kind", "kind"),
                    ("content", "tool_content"),
                ] {
                    if let Some(value) = update.get(native) {
                        item[projected] = value.clone();
                    }
                }
                if let Some(content) = update.get("content") {
                    item["content"] = json!(content_text(content));
                } else if let Some(output) = update.get("rawOutput") {
                    item["content"] = json!(content_text(output));
                }
                item["error"] = json!(item["status"] == "failed");
                // Preserve extension fields, locations and complete raw input.
                let mut native = item["native"].as_object().cloned().unwrap_or_default();
                if let Some(update) = update.as_object() {
                    native.extend(update.clone());
                }
                item["native"] = json!(native);
                Self::normalize_item(item);
            }
            "task_backgrounded" => {
                if let Some(id) = background::task_id(update) {
                    if self.background.contains(&id) {
                        self.native_tasks.insert(format!("task:{id}"));
                    }
                } else {
                    self.incomplete_tasks = true;
                }
            }
            "background_tasks" => {
                let Some(tasks) = update["tasks"].as_array() else {
                    return Outcome::OffsetOnly;
                };
                if update["truncated"] != true {
                    self.native_tasks.retain(|id| !id.starts_with("task:"));
                    self.incomplete_tasks = false;
                } else {
                    self.incomplete_tasks = true;
                }
                for task in tasks {
                    if task["owner_session_id"]
                        .as_str()
                        .is_some_and(|owner| owner != self.sid)
                    {
                        continue;
                    }
                    if !background::finished(task) {
                        if let Some(id) = background::task_id(task) {
                            if !self.background.is_finished(&id) {
                                self.native_tasks.insert(format!("task:{id}"));
                            }
                        } else {
                            self.incomplete_tasks = true;
                        }
                    } else if let Some(id) = background::task_id(task) {
                        self.native_tasks.remove(&format!("task:{id}"));
                    }
                }
            }
            "subagent_spawned" | "scheduled_task_created" => {
                let key = if update["sessionUpdate"] == "subagent_spawned" {
                    "subagent_id"
                } else {
                    "task_id"
                };
                if let Some(id) = update[key].as_str() {
                    self.native_tasks.insert(format!("{key}:{id}"));
                } else {
                    self.native_tasks.insert(format!("unknown-{key}"));
                }
            }
            "subagent_finished" | "scheduled_task_deleted" => {
                let key = if update["sessionUpdate"] == "subagent_finished" {
                    "subagent_id"
                } else {
                    "task_id"
                };
                if let Some(id) = update[key].as_str() {
                    self.native_tasks.remove(&format!("{key}:{id}"));
                }
                if update["will_wake"] == true {
                    self.native_tasks.insert("native-wake".into());
                }
            }
            "task_completed" => {
                if let Some(id) = background::task_id(&update["task_snapshot"])
                    .or_else(|| background::task_id(update))
                    && !self.background.contains(&id)
                {
                    self.native_tasks.remove(&format!("task:{id}"));
                }
                // A completion can schedule a hidden native wake prompt; a
                // bridge prompt ending is not proof that wake has finished.
                if update["will_wake"] == true {
                    self.native_tasks.insert("native-wake".into());
                }
            }
            "scheduled_task_fired" => {
                if update.get("next_fire_at").is_some_and(Value::is_null)
                    && let Some(id) = background::task_id(update)
                {
                    self.native_tasks.remove(&format!("task_id:{id}"));
                }
            }
            "monitor_event" => {
                // Only the selected-task output surface changes.
                return Outcome::OffsetOnly;
            }
            "config_option_update" => self.config = update["configOptions"].clone(),
            "model_changed" => {
                if let Some(model) = update["model_id"].as_str() {
                    if !self.models.is_object() {
                        self.models = json!({});
                    }
                    self.models["currentModelId"] = json!(model);
                    self.effort = update["reasoning_effort"].clone();
                    if let Some(options) = self.config.as_array_mut() {
                        for option in options {
                            match option["id"].as_str() {
                                Some("model") => option["currentValue"] = json!(model),
                                Some("reasoning_effort") => {
                                    option["currentValue"] = self.effort.clone()
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            "current_mode_update" => self.modes["currentModeId"] = update["currentModeId"].clone(),
            "turn_completed" => {
                if !self.running {
                    self.native_tasks.remove("native-wake");
                }
                if let Some(usage) = update.get("usage").filter(|v| !v.is_null()) {
                    // Per-turn usage is distinct from the process-lifetime ledger.
                    self.usage["last_turn"] = scrub_usage(usage);
                }
            }
            "interaction_resolved" => {
                self.requests
                    .retain(|_, r| r["native"]["toolCallId"] != update["tool_call_id"]);
            }
            "auto_compact_started" => {
                self.compact = json!({"state":"compacting","native":update});
            }
            "auto_compact_completed" => {
                self.compact = json!({"state":"success","native":update});
                self.context = Value::Null;
            }
            "auto_compact_failed" => {
                self.compact = json!({"state":"failed","error":update["error"]});
            }
            "retry_state" => {
                if update["type"] == "retrying" {
                    self.retry = update.clone();
                } else if matches!(update["type"].as_str(), Some("failed" | "exhausted")) {
                    self.retry = Value::Null;
                    self.error = update["message"]
                        .as_str()
                        .or_else(|| update["reason"].as_str())
                        .map(str::to_owned);
                    self.error_kind = Some("turn");
                }
            }
            "image_dropped" | "image_compressed" => {
                self.segment += 1;
                self.push_item(
                    json!({"id":format!("grok:{}:status:{}:{}",self.sid,self.turn,self.segment),
                    "role":"system","content":content_text(update),"native":update}),
                );
            }
            "plan" => {
                self.segment += 1;
                self.push_item(
                    json!({"id":format!("grok:{}:plan:{}:{}",self.sid,self.turn,self.segment),
                "role":"system","content":content_text(&update["entries"]),"native":update}),
                );
            }
            _ => return Outcome::OffsetOnly,
        }
        if matches!(
            tag,
            "agent_message_chunk" | "agent_thought_chunk" | "user_message_chunk"
        ) {
            Outcome::Chunk
        } else {
            self.publish();
            Outcome::Published
        }
    }
    fn push_item(&mut self, mut item: Value) {
        self.message_time.stamp(&mut item);
        Self::normalize_item(&mut item);
        self.items.push(item);
    }
    fn chunk(&mut self, role: &str, content: &Value) {
        let text = content_text(content);
        if role == "thinking"
            && self.items.last().is_none_or(|item| item["role"] != role)
            && text.trim().is_empty()
        {
            return;
        }
        if self.items.last().is_none_or(|item| item["role"] != role) {
            self.segment += 1;
        }
        let id = format!("grok:{}:{}:{}:{}", self.sid, self.turn, self.segment, role);
        if let Some(index) = self
            .items
            .len()
            .checked_sub(1)
            .filter(|&i| self.items[i]["id"] == id)
        {
            self.items.append_mirrored(index, &text);
            if self.items[index]["native_content"].is_array() {
                self.items
                    .push_value(index, &["native_content"], content.clone());
            }
        } else {
            self.push_item(json!({"id":id,"role":role,"content":text,"native_content":[content]}));
        }
    }
}

fn content_text(content: &Value) -> String {
    if let Some(text) = content.as_str() {
        return text.to_owned();
    }
    if let Some(text) = content["text"].as_str() {
        return text.to_owned();
    }
    if let Some(inner) = content.get("content") {
        return content_text(inner);
    }
    if let Some(items) = content.as_array() {
        return items
            .iter()
            .map(content_text)
            .collect::<Vec<_>>()
            .join("\n");
    }
    if content.is_null() {
        String::new()
    } else {
        content.to_string()
    }
}

// Unknown/partial cost is not a zero bill. Keep token counters and diagnostics.
pub(super) fn scrub_usage(value: &Value) -> Value {
    let mut usage = value.clone();
    if usage["usageIsIncomplete"] == true || usage["costIsPartial"] == true {
        if let Some(object) = usage.as_object_mut() {
            object.remove("costUsdTicks");
        }
        if let Some(models) = usage["modelUsage"].as_object_mut() {
            for model in models.values_mut() {
                if let Some(object) = model.as_object_mut() {
                    object.remove("costUsdTicks");
                }
            }
        }
    }
    usage
}

fn events() -> crate::sdk_frames::Frames {
    crate::sdk_frames::Frames::new(256)
}
fn deserialize_error_kind<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<&'static str>, D::Error> {
    let kind: Option<String> = serde::Deserialize::deserialize(deserializer)?;
    Ok(kind
        .as_deref()
        .map(|kind| if kind == "turn" { "turn" } else { "transport" }))
}
