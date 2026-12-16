use super::{LiveState, events::steer_transition};
use serde_json::{Value, json};

impl LiveState {
    /// Append an item and record its id index. All pushes to `self.items` in
    /// the reducers go through here so `item_index` stays in sync, keeping
    /// later lookups O(1).
    pub(super) fn push_item(&mut self, mut item: Value) {
        self.message_time.stamp(&mut item);
        self.history_dirty.insert(self.items.len());
        self.history_len = self.items.len() + 1;
        self.projection_dirty = true;
        if let Some(id) = item["id"].as_str() {
            self.item_index.insert(id.to_owned(), self.items.len());
        }
        self.items.push(item);
    }

    pub(in crate::kiro_sdk) fn record_answer(&mut self, key: &str, text: String) {
        let id = format!("answer:{key}");
        if self.item_offset(&id).is_some() {
            return;
        }
        self.push_item(json!({
            "id": id,
            "role": "answer",
            "text": text,
            "content": text,
            "counted": false,
            "received_at": crate::sdk_message_time::now()
        }));
    }

    pub(in crate::kiro_sdk) fn update_steer(&mut self, id: &str, text: Option<&str>, status: &str) {
        if let Some(item) = self.item_mut(id) {
            if item["steered"] == true {
                let previous = item["steer_status"].as_str().unwrap_or("unconfirmed");
                item["steer_status"] = json!(steer_transition(previous, status));
            }
        } else if let Some(text) = text {
            let mut item = steer_item(id, text);
            item["steer_status"] = json!(status);
            if status == "queued" {
                item["received_at"] = json!(crate::sdk_message_time::now());
            }
            self.push_item(item);
        }
    }

    /// O(1) mutable access to the item with `id`. Rebuilds `item_index` once if
    /// it is stale (after checkpoint load, a wholesale `items` replacement, or a
    /// new-turn user push that did not go through `push_item`), then looks up.
    pub(super) fn item_mut(&mut self, id: &str) -> Option<&mut Value> {
        let index = self.item_offset(id)?;
        self.items.get_mut(index)
    }

    fn item_offset(&mut self, id: &str) -> Option<usize> {
        if self.item_index.len() != self.items.len() {
            self.item_index = self
                .items
                .iter()
                .enumerate()
                .filter_map(|(i, item)| item["id"].as_str().map(|id| (id.to_owned(), i)))
                .collect();
        }
        let idx = *self.item_index.get(id)?;
        self.history_dirty.insert(idx);
        self.projection_dirty = true;
        // Defend against any index drift: verify the row still matches.
        match self.items.get(idx) {
            Some(item) if item["id"].as_str() == Some(id) => Some(idx),
            _ => {
                let found = self
                    .items
                    .iter()
                    .position(|item| item["id"].as_str() == Some(id))?;
                self.item_index.insert(id.to_owned(), found);
                self.history_dirty.insert(found);
                Some(found)
            }
        }
    }

    pub(in crate::kiro_sdk) fn append_chunk(
        &mut self,
        role: &str,
        chunk: &str,
        message_id: Option<&str>,
    ) {
        if let Some(mid) = message_id
            && let Some(existing_id) = self.message_item_ids.get(mid).cloned()
            && let Some(index) = self.item_offset(&existing_id)
        {
            self.items.append_mirrored(index, chunk);
            if role != "user" {
                self.progress_stream_item = Some(existing_id);
            }
            return;
        }

        if role == "user" {
            self.current_assistant_id = None;
            self.current_thinking_id = None;
            self.progress_stream_item = None;
            if message_id.is_none() && !self.items.is_empty() {
                self.history_dirty.insert(self.items.len() - 1);
                self.projection_dirty = true;
            }
            let existing = if message_id.is_none() {
                self.items
                    .last()
                    .filter(|item| item["role"] == "user" && item.get("message_id").is_none())
                    .map(|_| self.items.len() - 1)
            } else {
                None
            };
            if let Some(index) = existing {
                self.items.append_mirrored(index, chunk);
            } else {
                let id = self.alloc_item_id("user");
                let mut item = json!({"id":id,"role":"user","text":chunk,"content":chunk});
                if let Some(mid) = message_id {
                    item["message_id"] = json!(mid);
                    self.message_item_ids.insert(mid.into(), id);
                }
                self.push_item(item);
            }
            return;
        }
        if message_id.is_some() {
            // An unseen native message ID starts a new item, even when text matches.
            if role == "thinking" {
                self.current_thinking_id = None;
            } else {
                self.current_assistant_id = None;
            }
        }
        let target_id = if role == "thinking" {
            if let Some(ref id) = self.current_thinking_id {
                id.clone()
            } else {
                let id = self.alloc_item_id("think");
                let mut item = json!({
                    "id": id,
                    "role": "thinking",
                    "text": "",
                    "content": "",
                });
                if let Some(mid) = message_id {
                    item["message_id"] = json!(mid);
                    self.message_item_ids.insert(mid.to_string(), id.clone());
                }
                self.push_item(item);
                self.current_thinking_id = Some(id.clone());
                self.current_assistant_id = None;
                id
            }
        } else if let Some(ref id) = self.current_assistant_id {
            id.clone()
        } else {
            let id = self.alloc_item_id("asst");
            let mut item = json!({
                "id": id,
                "role": "assistant",
                "text": "",
                "content": "",
            });
            if let Some(mid) = message_id {
                item["message_id"] = json!(mid);
                self.message_item_ids.insert(mid.to_string(), id.clone());
            }
            self.push_item(item);
            self.current_assistant_id = Some(id.clone());
            id
        };

        if let Some(index) = self.item_offset(&target_id) {
            self.items.append_mirrored(index, chunk);
            self.progress_stream_item = Some(target_id);
        }
    }

    pub(super) fn upsert_tool(&mut self, u: &Value) {
        let tc_id = u["toolCallId"]
            .as_str()
            .or_else(|| u["id"].as_str())
            .unwrap_or("tool")
            .to_string();
        let incoming_name = u["title"]
            .as_str()
            .or_else(|| u["name"].as_str())
            .or_else(|| u["toolName"].as_str())
            .or_else(|| u["kind"].as_str());
        let status = u["status"].as_str().unwrap_or("in_progress");
        let raw_input = u
            .get("rawInput")
            .or_else(|| u.get("input"))
            .or_else(|| u.get("arguments"))
            .cloned();
        let output = extract_tool_output(u);

        let is_new = !self.tool_item_ids.contains_key(&tc_id);
        let item_id = if let Some(id) = self.tool_item_ids.get(&tc_id) {
            id.clone()
        } else {
            let id = self.alloc_item_id("tool");
            self.tool_item_ids.insert(tc_id.clone(), id.clone());
            id
        };

        if is_new {
            self.current_assistant_id = None;
            self.current_thinking_id = None;
            self.progress_stream_item = None;
        }

        if let Some(entry) = self.item_mut(&item_id) {
            if let Some(name) = incoming_name {
                entry["name"] = json!(name);
                entry["tool_name"] = json!(name);
            }
            entry["status"] = json!(status);
            if let Some(inp) = raw_input
                && !inp.is_null()
            {
                entry["input"] = inp.clone();
                entry["tool_input"] = inp;
            }
            if let Some(out) = output
                && !out.is_null()
            {
                entry["result"] = out.clone();
                entry["tool_result"] = out;
                entry["error"] = json!(status == "failed" || status == "error");
            }
            if let Some(locs) = u.get("locations") {
                entry["locations"] = locs.clone();
            }
            if let Some(kind) = u["kind"].as_str() {
                entry["kind"] = json!(kind);
            }
        } else {
            let name = incoming_name.unwrap_or("tool");
            let mut entry = json!({
                "id": item_id,
                "toolCallId": tc_id,
                "role": "tool",
                "name": name,
                "tool_name": name,
                "status": status,
            });
            if let Some(inp) = raw_input
                && !inp.is_null()
            {
                entry["input"] = inp.clone();
                entry["tool_input"] = inp;
            }
            if let Some(out) = output
                && !out.is_null()
            {
                entry["result"] = out.clone();
                entry["tool_result"] = out;
                entry["error"] = json!(status == "failed" || status == "error");
            }
            if let Some(locs) = u.get("locations") {
                entry["locations"] = locs.clone();
            }
            if let Some(kind) = u["kind"].as_str() {
                entry["kind"] = json!(kind);
            }
            self.push_item(entry);
        }
    }

    pub(super) fn upsert_plan(&mut self, u: &Value) {
        let Some(entries) = u.get("entries").and_then(|v| v.as_array()) else {
            return;
        };
        let mut lines = Vec::new();
        for e in entries {
            let content = e["content"]
                .as_str()
                .or_else(|| e["title"].as_str())
                .unwrap_or("");
            let status = e["status"].as_str().unwrap_or("pending");
            if !content.is_empty() {
                lines.push(format!("[{status}] {content}"));
            }
        }
        let text = lines.join("\n");
        if text.is_empty() {
            return;
        }
        if let Some(existing) = self.item_mut("plan-1") {
            existing["text"] = json!(text);
            existing["content"] = json!(text);
        } else {
            self.push_item(json!({
                "id": "plan-1",
                "role": "thinking",
                "text": text,
                "content": text,
            }));
        }
    }

    /// Live items carried in a wire snapshot. Earlier history is served by the
    /// paginated `/api/messages` endpoint, which stitches in front of these live
    /// items at the first live user turn. Sending the whole transcript in every
    /// SSE frame was the bulk of the payload; cap it to a recent window like the
    /// terminal view.
    ///
    /// The window is counted in USER TURNS (not raw items) and begins on a user
    /// boundary, because the client dedups history against the first live user
    /// turn by identity. `MAX_TURNS` stays well under the history window's tail
    /// (`pages::WINDOW_TAIL_EVENTS` = 200 events, i.e. far more than this many
    /// turns) so that first live user turn is always present in `/api/messages`
    /// and the seam never gaps.
    ///
    /// Older turns are also dropped once the window passes `WIRE_BYTES`. A
    /// loaded tool-heavy session can hold megabytes in a few turns, and every
    /// frame carried all of them: the turn-end frame then queued behind stale
    /// frames on the Hub link and the stop button stayed up. The newest user
    /// turn is always sent whole; this bounds transfer, never content.
    pub(super) fn window_start(&self) -> usize {
        const MAX_TURNS: usize = 40;
        const WIRE_BYTES: usize = 256 * 1024;
        // Walk backward counting user-turn starts; stop once we've included
        // MAX_TURNS of them, the byte budget is spent, or reach the beginning.
        let mut turns = 0usize;
        let mut bytes = 0usize;
        let mut start = self.items.len();
        for (i, item) in self.items.iter().enumerate().rev() {
            if bytes <= WIRE_BYTES {
                // One unescaped string is already a lower bound on its JSON size.
                let remaining = WIRE_BYTES - bytes;
                if ["text", "content", "output"]
                    .iter()
                    .any(|key| item[*key].as_str().is_some_and(|s| s.len() > remaining))
                {
                    bytes = WIRE_BYTES + 1;
                } else {
                    bytes += self.items.serialized_len(i);
                }
            }
            if item["role"].as_str() == Some("user") {
                if turns > 0 && bytes > WIRE_BYTES {
                    break;
                }
                turns += 1;
                start = i;
                if turns >= MAX_TURNS {
                    break;
                }
            }
        }
        // No user turn at all (or fewer than the cap): send everything.
        if start == self.items.len() { 0 } else { start }
    }

    /// `wire` selects the payload shape:
    /// - `false` (projection): the COMPLETE transcript. SessionDock's durable
    ///   message store and subagent projections are written from this, and
    ///   `/api/messages` serves history from that store, so it must be full.
    /// - `true` (SSE broadcast / open response): a recent windowed `items` tail
    ///   and subtask metadata only, so the public link does not carry the whole
    ///   (multi-MB) transcript on every frame. Earlier history is fetched by the
    ///   client from `/api/messages`.
    pub(in crate::kiro_sdk) fn snapshot(&self, uid: &str, cwd: &str, wire: bool) -> Value {
        let mut value = self.snapshot_header(uid, cwd, wire);
        if wire {
            value["raw"]["items"] = json!(self.items[self.window_start()..]);
            crate::presentation::native_snapshot("kiro", value)
        } else {
            value["raw"]["items"] = if self.projection_dirty {
                json!(self.items)
            } else {
                Value::Null
            };
            value
        }
    }

    pub(super) fn snapshot_header(&self, uid: &str, cwd: &str, wire: bool) -> Value {
        let mut requests: Vec<Value> = self.requests.values().map(|r| r.card.clone()).collect();
        requests.sort_by(|a, b| a["key"].as_str().cmp(&b["key"].as_str()));
        let capabilities = json!({
            "send": true,
            "models": !self.config_options.is_empty() || !self.models.is_null(),
            "settings": !self.config_options.is_empty() || !self.modes.is_null(),
            "effort": self.effort_supported(),
            "usage": self.supports_method("_kiro/session/context") || !self.usage.is_null(),
            "billing": self.billing.is_some(),
            "interrupt": true,
            "steer": true, // Official Kiro extension is not advertised by initialize.
            "compact": self.supports_method("_kiro/session/compact"),
            "fork": self.supports_method("session/fork"),
            "fork_at_message": self.agent_capabilities["sessionCapabilities"]["fork"]["_meta"]["kiro"]["messageId"] == true,
            "rename": true,
            "history": self.supports_method("_kiro/session/history"),
            "export": self.supports_method("_kiro/session/export"),
            "revert": false,
            "rewind": false,
            "permissions": true,
            "approval": true,
            "elicitation": true,
            "question": true,
            "Question": true,
        });
        let mut raw = json!({
            "uid": uid,
            "session_id": self.session_id,
            "cwd": cwd,
            "running": self.running,
            "progress":self.running.then(||json!({"stream_item":self.progress_stream_item})),
            "loading": self.loading,
            // The projection needs each subtask's full `state.items` to write the
            // per-subagent message store that `/api/messages` serves. The wire
            // never renders subtask items from the snapshot (subagent views read
            // their own projected history), so the public frame carries only
            // lightweight subtask metadata.
            "subtasks": self.subtasks.iter().filter(|(_, task)| wire || task.state.projection_dirty).map(|(id, task)| {
                if wire {
                    json!({"id": id, "title": task.title, "type": task.kind, "status": task.status})
                } else {
                    // The invocation result stays in the parent transcript, but
                    // its failure must also be readable from the child view.
                    // Derive it from the exact call ID so existing checkpoints
                    // recover the same evidence without replaying a prompt.
                    let failure = (task.status == "failed").then(|| {
                        task.tool_call_id.as_deref().and_then(|call_id| {
                            self.items.iter().find(|item| item["toolCallId"] == call_id)
                                .and_then(extract_tool_output)
                        })
                    }).flatten();
                    json!({"id": id, "title": task.title, "type": task.kind,
                        "status": task.status, "items": if task.state.history_loaded { json!(task.state.items) } else { Value::Null }, "failure": failure})
                }
            }).collect::<Vec<_>>(),
            "requests": requests,
            "last_turn": self.last_turn,
            "runtime_error": self.runtime_error,
            "error": self.error,
            "error_kind": self.error_kind,
            "cancel_requested": self.interrupted_turn,
            "retry": self.retry,
            "compact": self.compact,
            "configOptions": self.config_options,
            "modes": self.modes,
            "mode": self.mode,
            "model": self.model,
            "model_observed": self.model_observed,
            "effort": self.reported_effort(),
            "permission_mode": self.permission_mode,
            "autopilot": self.autopilot,
            "settings": {
                "model": self.model,
                "effort": self.reported_effort(),
                "mode": self.mode,
                "permission_mode": self.permission_mode,
                "autopilot": self.autopilot,
            },
            "commands": self.commands,
            "usage": self.usage,
            "billing": self.billing,
            "context_usage": self.context_usage,
            "agentCapabilities": self.agent_capabilities,
            "capabilities": capabilities,
        });
        if let Some(ref status) = self.status {
            raw["status"] = json!(status);
        }
        if let Some(ref title) = self.title {
            raw["title"] = json!(title);
        }
        json!({
            "seq": self.seq,
            "type": "snapshot",
            "uid": uid,
            "session_id": self.session_id,
            "cwd": cwd,
            "capabilities": capabilities,
            "raw": raw,
        })
    }
}

pub(in crate::kiro_sdk) fn steer_item(id: &str, text: &str) -> Value {
    json!({"id":id,"role":"user","text":text,"content":text,"steered":true})
}

fn extract_tool_output(u: &Value) -> Option<Value> {
    if let Some(raw) = u.get("rawOutput")
        && !raw.is_null()
    {
        return Some(raw.clone());
    }
    if let Some(out) = u.get("output")
        && !out.is_null()
    {
        return Some(out.clone());
    }
    if let Some(res) = u.get("result")
        && !res.is_null()
    {
        return Some(res.clone());
    }
    if let Some(content) = u.get("content")
        && !content.is_null()
    {
        if let Some(s) = content.as_str() {
            return Some(Value::String(s.to_string()));
        }
        if let Some(arr) = content.as_array() {
            let mut parts = Vec::new();
            for item in arr {
                if let Some(t) = item["content"]["text"]
                    .as_str()
                    .or_else(|| item["text"].as_str())
                {
                    parts.push(t.to_string());
                } else if item["type"].as_str() == Some("diff") {
                    let path = item["path"].as_str().unwrap_or("");
                    let new_text = item["newText"].as_str().unwrap_or("");
                    if !path.is_empty() || !new_text.is_empty() {
                        parts.push(format!("{path}\n{new_text}").trim().to_string());
                    }
                }
            }
            if !parts.is_empty() {
                return Some(Value::String(parts.join("\n")));
            }
            if !arr.is_empty() {
                return Some(content.clone());
            }
        }
    }
    None
}
