use super::super::{checkpoint, transport::now_secs};
use super::{LiveState, PendingRequest, Subtask};
use serde_json::{Value, json};
use std::collections::HashSet;

impl LiveState {
    pub(in crate::kiro_sdk) fn begin_turn(
        &mut self,
        text: &str,
        request_id: Option<&str>,
        model: Option<String>,
        effort: Option<String>,
        received: Option<String>,
    ) {
        self.running = true;
        self.interrupted_turn = false;
        self.runtime_error = None;
        self.error = None;
        self.error_kind = None;
        self.retry = None;
        if let Some(m) = model.filter(|s| !s.is_empty()) {
            self.model = Some(m);
            self.model_observed = false;
        }
        if let Some(e) = effort.filter(|s| !s.is_empty() && self.effort_supported()) {
            self.effort = Some(e);
        }
        self.message_time = crate::sdk_message_time::MessageTime::new(&Value::Null, received);
        let user_id = self.alloc_item_id("user");
        let mut user_item = json!({
            "id": user_id,
            "role": "user",
            "text": text,
            "content": text,
        });
        if let Some(rid) = request_id.filter(|s| !s.is_empty()) {
            user_item["request_id"] = json!(rid);
        }
        self.push_item(user_item);
        self.current_assistant_id = None;
        self.current_thinking_id = None;
        self.progress_stream_item = None;
        self.tool_item_ids.clear();
        self.message_item_ids.clear();
        self.last_turn = Some(json!({ "status": "in_progress" }));
        self.publish();
    }

    pub(in crate::kiro_sdk) fn finish_turn(&mut self, result: &Value) {
        self.cancel_model_retry();
        self.running = false;
        let stop = result["stopReason"].as_str().unwrap_or("unknown");
        let is_interrupted = stop == "cancelled" || stop == "interrupted";
        let status = if is_interrupted {
            "interrupted"
        } else {
            match stop {
                "end_turn" => "completed",
                "max_tokens" | "max_turn_requests" | "refusal" => "incomplete",
                _ => "unknown",
            }
        };
        if status != "completed" {
            self.error = Some(format!("Kiro prompt stopped: {stop}"));
            self.error_kind = Some(
                if is_interrupted {
                    "interrupted"
                } else {
                    status
                }
                .into(),
            );
        }
        self.last_turn = Some(json!({
            "status": status,
            "stopReason": stop,
            "turn_id": self.active_prompt,
        }));
        if let Some(meta) = result.get("metadata").or_else(|| result.get("_meta")) {
            self.apply_metadata(meta);
        }
        if let Some(usage) = result.get("usage") {
            self.apply_metadata(usage);
        }
        if let Some(text) = extract_result_text(result)
            && !text.is_empty()
        {
            let has_assistant_text = self
                .items
                .iter()
                .rev()
                .take_while(|item| item["role"] != "user")
                .any(|item| {
                    item["role"] == "assistant" && !item["text"].as_str().unwrap_or("").is_empty()
                });
            if !has_assistant_text {
                self.append_chunk("assistant", &text, None);
            }
        }
        self.current_assistant_id = None;
        self.current_thinking_id = None;
        self.publish();
    }

    pub(in crate::kiro_sdk) fn fail_turn(&mut self, err: &str) {
        self.running = false;
        self.error = Some(err.to_string());
        self.error_kind = Some("turn".into());
        // Error prose can describe an interrupted upstream connection. Only a
        // native stopReason (finish_turn) establishes a cancelled prompt.
        self.last_turn = Some(json!({
            "status": "failed",
            "error": err,
            "turn_id": self.active_prompt,
        }));
        self.current_assistant_id = None;
        self.current_thinking_id = None;
        self.publish();
    }

    pub(in crate::kiro_sdk) fn repair_prompt_error(&mut self) {
        if self.running
            || self.active_prompt.is_some()
            || !self.last_turn.as_ref().is_some_and(|turn| {
                turn["status"] == "interrupted"
                    && turn["stopReason"] == "cancelled"
                    && turn["turn_id"].is_null()
            })
        {
            return;
        }
        let Some(rpc) = self
            .journal
            .iter()
            .rev()
            .find(|rpc| rpc.frame["method"] == "session/prompt")
        else {
            return;
        };
        let Some(error) = rpc.response.as_ref().and_then(|reply| reply.get("error")) else {
            return;
        };
        if error["message"].as_str() != self.error.as_deref() {
            return;
        }
        self.error_kind = Some("turn".into());
        self.last_turn = Some(json!({
            "status": "failed", "error": self.error,
            "turn_id": rpc.id, "native_error": error,
        }));
    }

    pub(super) fn interrupt_subtasks(&mut self) {
        let mut interrupted_calls = HashSet::new();
        for task in self.subtasks.values_mut() {
            if matches!(task.status.as_str(), "pending" | "in_progress") {
                task.status = "interrupted".into();
                task.state.projection_dirty = true;
                if let Some(id) = &task.tool_call_id {
                    interrupted_calls.insert(id.clone());
                }
            }
        }
        for (index, item) in self.items.iter_mut().enumerate() {
            if item["toolCallId"]
                .as_str()
                .is_some_and(|id| interrupted_calls.contains(id))
            {
                item["status"] = json!("interrupted");
                self.history_dirty.insert(index);
                self.projection_dirty = true;
            }
        }
    }

    pub(in crate::kiro_sdk) fn mark_interrupted(&mut self) {
        // A cancellation request is an intent; only this prompt's response ends it.
        self.interrupted_turn = true;
        self.publish();
    }

    pub(in crate::kiro_sdk) fn handle_notification(&mut self, method: &str, params: &Value) {
        self.handle_notification_at(method, params, None);
    }

    pub(in crate::kiro_sdk) fn handle_notification_at(
        &mut self,
        method: &str,
        params: &Value,
        received: Option<String>,
    ) {
        if params["sessionId"]
            .as_str()
            .is_some_and(|sid| !self.session_id.is_empty() && sid != self.session_id)
        {
            return;
        }
        match method {
            "_kiro.dev/metadata" | "_kiro/metadata" | "kiro/metadata" | "session/metadata"
            | "usage/update" => {
                self.apply_metadata(params);
                self.publish();
                return;
            }
            "_kiro.dev/commands/available" | "commands/available" => {
                if let Some(cmds) = params
                    .get("availableCommands")
                    .or_else(|| params.get("commands"))
                    .and_then(|v| v.as_array())
                {
                    self.commands = cmds.clone();
                    self.publish();
                }
                return;
            }
            _ => {}
        }

        if method != "session/update" {
            return;
        }
        let u = params.get("update").unwrap_or(params);
        // Kiro multiplexes subtask streams on the parent's native session ID.
        // Route before reducing chunks or metadata so parallel agents cannot
        // concatenate text or overwrite the parent's usage/settings.
        if let Some(id) = u["_meta"]["kiro"]["agentSubtaskId"].as_str() {
            let task = self.subtasks.entry(id.to_owned()).or_insert_with(|| {
                let mut state = LiveState::new();
                state.observing = true;
                Subtask {
                    tool_call_id: None,
                    title: String::new(),
                    kind: "subagent".into(),
                    status: "in_progress".into(),
                    state,
                }
            });
            if let Err(error) = checkpoint::hydrate(&mut task.state) {
                self.checkpoint_error = Some(error);
                return;
            }
            task.state.projection_dirty = true;
            task.state.observing = true;
            if u["_meta"]["kiro"]["kind"] == "agent-subtask" {
                if let Some(id) = u["toolCallId"].as_str() {
                    task.tool_call_id = Some(id.to_owned());
                }
                if let Some(kind) = u["rawInput"]["name"].as_str() {
                    task.kind = kind.into();
                }
                if let Some(title) = u["rawInput"]["explanation"]
                    .as_str()
                    .or_else(|| u["title"].as_str())
                    && (task.title.is_empty() || u["rawInput"]["explanation"].is_string())
                {
                    task.title = title.into();
                }
                if let Some(status) = u["status"].as_str() {
                    task.status = status.into();
                }
                // The invocation and its result belong to the parent transcript.
            } else {
                let mut routed = params.clone();
                if let Some(meta) = routed["update"]["_meta"]["kiro"].as_object_mut() {
                    meta.remove("agentSubtaskId");
                }
                task.state.handle_notification_at(method, &routed, received);
                self.publish();
                return;
            }
        }
        // Replay completion frames can omit both subtask metadata fields.
        // Correlate the exact invocation ID; nested tools never end their owner.
        if u["_meta"]["kiro"]["agentSubtaskId"].is_null()
            && let Some(id) = u["toolCallId"].as_str()
            && let Some(status) = u["status"].as_str()
            && let Some(task) = self
                .subtasks
                .values_mut()
                .find(|task| task.tool_call_id.as_deref() == Some(id))
        {
            task.status = status.to_owned();
            task.state.projection_dirty = true;
        }
        let kind = u["sessionUpdate"]
            .as_str()
            .or_else(|| u["type"].as_str())
            .unwrap_or("");
        let is_replay = self.loading || marked_replay(params, u);
        self.message_time =
            crate::sdk_message_time::MessageTime::new(u, if is_replay { None } else { received });

        let msg_id = u["messageId"]
            .as_str()
            .or_else(|| u["content"]["messageId"].as_str())
            .or_else(|| params["messageId"].as_str())
            .or_else(|| u["_meta"]["kiro"]["messageId"].as_str())
            .or_else(|| params["_meta"]["kiro"]["messageId"].as_str())
            .or_else(|| u["_meta"]["kiro"]["replayId"].as_str())
            .map(str::to_string);

        match kind {
            "user_message_chunk" => {
                if is_replay || !self.running {
                    let text = extract_chunk_text(u);
                    if !text.is_empty() {
                        self.append_chunk("user", &text, msg_id.as_deref());
                        self.publish();
                    }
                }
            }
            "agent_message_chunk" => {
                let text = extract_chunk_text(u);
                if !text.is_empty() {
                    self.append_chunk("assistant", &text, msg_id.as_deref());
                    self.publish();
                }
            }
            "agent_thought_chunk" => {
                let text = extract_chunk_text(u);
                if !text.is_empty() {
                    self.append_chunk("thinking", &text, msg_id.as_deref());
                    self.publish();
                }
            }
            "tool_call" | "tool_call_update" => {
                self.upsert_tool(u);
                self.publish();
            }
            "plan" => {
                self.upsert_plan(u);
                self.publish();
            }
            "current_mode_update" => {
                if let Some(m) = u["currentModeId"]
                    .as_str()
                    .or_else(|| u["modeId"].as_str())
                    .or_else(|| u["mode"].as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    self.mode = Some(m.to_string());
                    if self.modes.is_object() {
                        self.modes["currentModeId"] = json!(m);
                    }
                    self.update_config_option_value("mode", m);
                    self.publish();
                }
            }
            "config_option_update" | "config_options_update" => {
                self.apply_single_config_update(u);
                self.publish();
            }
            "available_commands_update" => {
                if let Some(cmds) = u
                    .get("availableCommands")
                    .or_else(|| u.get("commands"))
                    .and_then(|v| v.as_array())
                {
                    self.commands = cmds.clone();
                    self.publish();
                }
            }
            "usage_update" | "_kiro.dev/metadata" | "_kiro/metadata" | "metadata" => {
                self.apply_metadata(u);
                self.publish();
            }
            "session_info_update" => {
                if let Some(t) = u["title"].as_str().filter(|s| !s.trim().is_empty()) {
                    self.title = Some(t.to_string());
                }
                // Historical turn-end evidence closes historical unfinished tasks,
                // but cannot release or overwrite a current prompt's FIFO ownership.
                if is_replay
                    && !self.running
                    && self.active_prompt.is_none()
                    && u["_meta"]["kiro"]["kind"] == "turn_end"
                {
                    self.interrupt_subtasks();
                }
                if !is_replay {
                    if self.running
                        && self.active_prompt.is_some()
                        && let Some(id) = assigned_prompt_id(params)
                        && let Some(index) = self
                            .items
                            .iter()
                            .rposition(|item| item["role"] == "user" && item["steered"] != true)
                    {
                        // Kiro confirms its persisted ID after SessionDock has shown the prompt.
                        self.set_prompt_message_id(index, id);
                    }
                    for (id, text, status) in steering_updates(u) {
                        self.update_steer(id, text, status);
                    }
                }
                self.apply_metadata(u);
                self.publish();
            }
            // Uncorrelated notifications cannot complete a newer prompt.
            "turn_end" => {}
            _ => {
                if u.get("contextUsagePercentage").is_some()
                    || u.get("credits").is_some()
                    || u.get("creditUsage").is_some()
                    || u.get("billing").is_some()
                {
                    self.apply_metadata(u);
                    self.publish();
                }
            }
        }
    }

    pub(in crate::kiro_sdk) fn apply_metadata(&mut self, u: &Value) {
        if let Some(meta) = u.pointer("/_meta/kiro").or_else(|| u.get("kiro")) {
            self.apply_metadata(meta);
        }
        if let Some(m) = u["modelId"]
            .as_str()
            .or_else(|| u["currentModelId"].as_str())
            .filter(|s| !s.trim().is_empty())
        {
            if self.model.as_deref() != Some(m) {
                self.catalog_effort = None;
            }
            self.model = Some(m.to_string());
            self.model_observed = false;
        }
        if let Some(e) = u["effortLevel"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && self.effort_supported())
        {
            self.catalog_effort = None;
            self.effort = Some(e.to_string());
            if let Some(option) = self
                .config_options
                .iter_mut()
                .find(|option| super::super::effort::is_effort_option(option))
            {
                option["currentValue"] = json!(e);
            }
        }
        if let Some(mode) = u["currentModeId"]
            .as_str()
            .or_else(|| u["mode"].as_str())
            .filter(|s| !s.trim().is_empty())
        {
            self.mode = Some(mode.to_string());
        }

        let ctx_obj = u
            .get("contextUsage")
            .or_else(|| u.get("context_usage"))
            .or_else(|| u.get("context"))
            .unwrap_or(u);

        let used_tokens = ctx_obj["usedTokens"]
            .as_u64()
            .or_else(|| ctx_obj["used_tokens"].as_u64())
            .or_else(|| ctx_obj["contextTokens"].as_u64())
            .or_else(|| ctx_obj["tokens"].as_u64())
            .or_else(|| u["usedTokens"].as_u64())
            .or_else(|| u["used_tokens"].as_u64())
            .or_else(|| u["usage"]["total_tokens"].as_u64())
            .or_else(|| u["usage"]["input_tokens"].as_u64());

        let max_tokens = ctx_obj["maxTokens"]
            .as_u64()
            .or_else(|| ctx_obj["max_tokens"].as_u64())
            .or_else(|| ctx_obj["contextWindow"].as_u64())
            .or_else(|| ctx_obj["contextLimit"].as_u64())
            .or_else(|| ctx_obj["limit"].as_u64())
            .or_else(|| u["maxTokens"].as_u64())
            .or_else(|| u["max_tokens"].as_u64())
            .or_else(|| u["contextWindow"].as_u64());

        let raw_ctx_pct = u["contextUsagePercentage"]
            .as_f64()
            .or_else(|| ctx_obj["contextUsagePercentage"].as_f64())
            .or_else(|| ctx_obj["usagePercentage"].as_f64())
            .or_else(|| ctx_obj["percentage"].as_f64())
            .or_else(|| ctx_obj["percent"].as_f64())
            .or_else(|| {
                if let (Some(used), Some(max)) = (used_tokens, max_tokens)
                    && max > 0
                {
                    Some((used as f64 / max as f64) * 100.0)
                } else {
                    None
                }
            });

        let context_evidence = u.get("contextUsage").is_some()
            || u.get("context_usage").is_some()
            || u.get("context").is_some()
            || u.get("contextUsagePercentage").is_some()
            || u["kind"] == "context_usage"
            || used_tokens.is_some()
            || max_tokens.is_some();
        if let Some(pct) = raw_ctx_pct.filter(|_| context_evidence) {
            let mut ctx = json!({
                "percent": (pct * 10.0).round() / 10.0,
                "percentage": pct,
                "contextUsagePercentage": pct,
                "basis": "Context Window",
            });
            if let Some(used) = used_tokens {
                ctx["used_tokens"] = json!(used);
                ctx["tokens"] = json!(used);
            }
            if let Some(max) = max_tokens {
                ctx["max_tokens"] = json!(max);
                ctx["limit"] = json!(max);
            }
            self.context_usage = Some(ctx);
        }

        let cred_obj = u
            .get("credits")
            .or_else(|| u.get("creditUsage"))
            .or_else(|| u.get("billing"))
            .or_else(|| u.get("usage").and_then(|v| v.get("credits")))
            .unwrap_or(u);

        let cred_used = cred_obj["used"]
            .as_f64()
            .or_else(|| cred_obj["creditsUsed"].as_f64())
            .or_else(|| cred_obj["creditUsed"].as_f64());
        let cred_limit = cred_obj["limit"]
            .as_f64()
            .or_else(|| cred_obj["creditsLimit"].as_f64())
            .or_else(|| cred_obj["creditLimit"].as_f64())
            .or_else(|| cred_obj["total"].as_f64());
        let cred_pct = cred_obj["percentage"]
            .as_f64()
            .or_else(|| cred_obj["creditUsagePercent"].as_f64())
            .or_else(|| cred_obj["percent"].as_f64())
            .or_else(|| u["creditUsagePercent"].as_f64())
            .or_else(|| u["creditUsagePercentage"].as_f64())
            .or_else(|| {
                if let (Some(used), Some(limit)) = (cred_used, cred_limit)
                    && limit > 0.0
                {
                    Some((used / limit) * 100.0)
                } else {
                    None
                }
            });

        let raw_reset = cred_obj
            .get("billingCycleReset")
            .or_else(|| cred_obj.get("resetsAt"))
            .or_else(|| cred_obj.get("resetAt"))
            .or_else(|| cred_obj.get("nextReset"))
            .or_else(|| cred_obj.get("currentPeriod").and_then(|p| p.get("end")))
            .or_else(|| u.get("billingCycleReset"))
            .or_else(|| u.get("resetsAt"));

        let normalized_reset = normalize_reset_value(raw_reset);
        let reset_remaining = format_reset_remaining(raw_reset);

        let billing_evidence = u.get("credits").is_some()
            || u.get("creditUsage").is_some()
            || u.get("billing").is_some()
            || u.pointer("/usage/credits").is_some()
            || u.get("creditUsagePercent").is_some()
            || u.get("creditUsagePercentage").is_some()
            || u.get("creditsUsed").is_some()
            || u.get("creditsLimit").is_some();
        if billing_evidence && (cred_pct.is_some() || cred_used.is_some() || cred_limit.is_some()) {
            let pct = cred_pct.unwrap_or(0.0);
            let mut billing = json!({
                "creditUsagePercent": (pct * 10.0).round() / 10.0,
                "percentage": pct,
            });
            if let Some(used) = cred_used {
                billing["used"] = json!(used);
            }
            if let Some(limit) = cred_limit {
                billing["limit"] = json!(limit);
            }
            if let Some(ref end_val) = normalized_reset {
                billing["billingCycleReset"] = end_val.clone();
                billing["currentPeriod"] = json!({ "end": end_val });
            }
            if let Some(ref rem) = reset_remaining {
                billing["resetRemaining"] = json!(rem);
            }
            self.billing = Some(billing);
        }

        let mut usage_obj = if self.usage.is_object() {
            self.usage.clone()
        } else {
            json!({})
        };
        if let Some(ref ctx) = self.context_usage {
            usage_obj["context"] = ctx.clone();
            usage_obj["context_usage"] = ctx.clone();
            if let Some(pct) = ctx.get("contextUsagePercentage") {
                usage_obj["contextUsagePercentage"] = pct.clone();
            }
        }
        if let Some(ref bill) = self.billing {
            usage_obj["billing"] = bill.clone();
            usage_obj["credits"] = bill.clone();
        }
        self.usage = usage_obj;
    }

    pub(in crate::kiro_sdk) fn handle_incoming_request(
        &mut self,
        id: Value,
        method: &str,
        params: &Value,
    ) -> Option<Value> {
        let id_str = match &id {
            Value::Number(n) => n.to_string(),
            Value::String(s) => format!("s-{s}"),
            _ => "0".to_string(),
        };
        // The native peer may reuse a JSON-RPC id after its previous request
        // finishes. UI answers belong to this particular request occurrence.
        if self.requests.values().any(|pending| pending.rpc_id == id) {
            return None;
        }
        self.next_request_id += 1;
        let scoped_id = format!(
            "{}-{}-{id_str}",
            self.active_prompt.unwrap_or(0),
            self.next_request_id
        );
        match method {
            "session/request_permission" => {
                let key = format!("perm-{scoped_id}");
                let title = params["toolCall"]["title"]
                    .as_str()
                    .or_else(|| params["toolCall"]["name"].as_str())
                    .or_else(|| params["title"].as_str())
                    .unwrap_or("工具权限请求");
                let desc = params["description"]
                    .as_str()
                    .or_else(|| params["message"].as_str());
                let input = params["toolCall"]
                    .get("rawInput")
                    .or_else(|| params["toolCall"].get("input"))
                    .or_else(|| params.get("input"))
                    .cloned();
                let options: Vec<Value> = params["options"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|o| {
                                let oid = o["optionId"]
                                    .as_str()
                                    .or_else(|| o["id"].as_str())
                                    .or_else(|| o["value"].as_str())?;
                                let label = o["name"]
                                    .as_str()
                                    .or_else(|| o["label"].as_str())
                                    .unwrap_or(oid);
                                let kind = o["kind"].as_str().unwrap_or("");
                                Some(json!({
                                    "_meta": o["_meta"],
                                    "id": oid,
                                    "optionId": oid,
                                    "label": label,
                                    "name": label,
                                    "value": oid,
                                    "kind": kind,
                                }))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let mut card = json!({
                    "key": key,
                    "type": "approval",
                    "title": title,
                    "options": options,
                    "_meta": params["_meta"],
                });
                if let Some(d) = desc {
                    card["description"] = json!(d);
                }
                if let Some(inp) = input
                    && !inp.is_null()
                {
                    card["input"] = inp;
                }
                if let Some(tc) = params.get("toolCall") {
                    card["toolCall"] = tc.clone();
                }
                self.requests
                    .insert(key, PendingRequest { rpc_id: id, card });
                self.publish();
                None
            }
            "_kiro/userInput" | "_kiro.dev/userInput" | "kiro/userInput" | "elicitation/create" => {
                let key = format!("user-{scoped_id}");
                let title = params["title"]
                    .as_str()
                    .or_else(|| params["question"].as_str())
                    .or_else(|| params["prompt"].as_str())
                    .or_else(|| params["message"].as_str())
                    .unwrap_or("需要输入");
                let desc = params["description"].as_str().or_else(|| {
                    if params.get("title").is_some() {
                        params["message"]
                            .as_str()
                            .or_else(|| params["prompt"].as_str())
                    } else {
                        None
                    }
                });
                let schema = params
                    .get("requestedSchema")
                    .or_else(|| params.get("schema"))
                    .cloned();

                let normalized_options = extract_question_options(params);
                let questions = if let Some(arr) = params["questions"].as_array() {
                    arr.iter()
                        .enumerate()
                        .map(|(idx, q)| {
                            let q_key = q["id"]
                                .as_str()
                                .or_else(|| q["key"].as_str())
                                .or_else(|| q["question"].as_str())
                                .map(str::to_string)
                                .unwrap_or_else(|| format!("q_{idx}"));
                            let q_title = q["question"]
                                .as_str()
                                .or_else(|| q["prompt"].as_str())
                                .or_else(|| q["title"].as_str())
                                .or_else(|| q["message"].as_str())
                                .unwrap_or(title);
                            let q_opts = extract_question_options(q);
                            let multi = q["multiSelect"]
                                .as_bool()
                                .or_else(|| q["multiple"].as_bool())
                                .unwrap_or(false);
                            json!({
                                "id": q_key,
                                "key": q_key,
                                "question": q_title,
                                "title": q_title,
                                "options": q_opts,
                                "multiSelect": multi,
                            })
                        })
                        .collect::<Vec<Value>>()
                } else if schema.is_none() {
                    let q_key = params["id"]
                        .as_str()
                        .or_else(|| params["key"].as_str())
                        .unwrap_or("answer");
                    let multi = params["multiSelect"]
                        .as_bool()
                        .or_else(|| params["multiple"].as_bool())
                        .unwrap_or(false);
                    vec![json!({
                        "id": q_key,
                        "key": q_key,
                        "question": title,
                        "title": title,
                        "options": normalized_options,
                        "multiSelect": multi,
                    })]
                } else {
                    Vec::new()
                };

                let req_type = if schema.is_some() && questions.is_empty() {
                    "elicitation"
                } else {
                    "question"
                };
                let mut card = json!({
                    "key": key,
                    "type": req_type,
                    "title": title,
                });
                if let Some(d) = desc {
                    card["description"] = json!(d);
                }
                if !questions.is_empty() {
                    card["questions"] = json!(questions);
                }
                if !normalized_options.is_empty() {
                    card["options"] = json!(normalized_options);
                }
                if let Some(s) = schema {
                    card["requestedSchema"] = s;
                }
                self.requests
                    .insert(key, PendingRequest { rpc_id: id, card });
                self.publish();
                None
            }
            _ => Some(json!(null)),
        }
    }
}

fn extract_question_options(obj: &Value) -> Vec<Value> {
    let Some(arr) = obj
        .get("options")
        .or_else(|| obj.get("choices"))
        .and_then(|v| v.as_array())
    else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            if let Some(s) = item.as_str() {
                Some(json!({
                    "id": s,
                    "label": s,
                    "value": s,
                }))
            } else if item.is_object() {
                let val = item["value"]
                    .as_str()
                    .or_else(|| item["id"].as_str())
                    .or_else(|| item["optionId"].as_str())
                    .or_else(|| item["label"].as_str())
                    .or_else(|| item["name"].as_str())?;
                let label = item["label"]
                    .as_str()
                    .or_else(|| item["name"].as_str())
                    .or_else(|| item["title"].as_str())
                    .unwrap_or(val);
                let mut row = json!({
                    "id": val,
                    "label": label,
                    "value": val,
                });
                if let Some(desc) = item["description"].as_str() {
                    row["description"] = json!(desc);
                }
                Some(row)
            } else {
                None
            }
        })
        .collect()
}

fn marked_replay(params: &Value, update: &Value) -> bool {
    [params, update].iter().any(|value| {
        value["_meta"]["kiro"]["replay"] == true
            || value["_meta"]["isReplay"] == true
            || value["isReplay"] == true
    })
}

pub(super) fn assigned_prompt_id(params: &Value) -> Option<&str> {
    let update = params.get("update").unwrap_or(params);
    let meta = &update["_meta"]["kiro"];
    if update["sessionUpdate"] == "session_info_update"
        && meta["kind"] == "user_message_id_assigned"
        && meta["agentSubtaskId"].is_null()
        && !marked_replay(params, update)
    {
        return meta["userMessageId"].as_str().filter(|id| !id.is_empty());
    }
    None
}

pub(super) fn steering_updates(update: &Value) -> Vec<(&str, Option<&str>, &'static str)> {
    let meta = &update["_meta"]["kiro"];
    match meta["kind"].as_str() {
        Some(kind @ ("steering_queued" | "steering_injected")) => meta["messageId"]
            .as_str()
            .map(|id| {
                let status = if kind == "steering_queued" {
                    "queued"
                } else {
                    "injected"
                };
                (id, meta["content"].as_str(), status)
            })
            .into_iter()
            .collect(),
        Some("steering_cleared") => meta["messageIds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| Some((id.as_str()?, None, "cleared")))
            .collect(),
        _ => Vec::new(),
    }
}

pub(super) fn steer_transition<'a>(previous: &'a str, status: &'a str) -> &'a str {
    match (previous, status) {
        ("injected", _) | ("cleared", "queued") => previous,
        _ => status,
    }
}

fn normalize_reset_value(raw: Option<&Value>) -> Option<Value> {
    let val = raw?;
    if let Some(n) = val.as_f64() {
        if n > 0.0 && n < 10_000_000_000.0 {
            return Some(json!((n * 1000.0) as i64));
        }
        return Some(val.clone());
    }
    if let Some(s) = val.as_str()
        && !s.trim().is_empty()
    {
        return Some(Value::String(s.trim().to_string()));
    }
    None
}

fn format_reset_remaining(raw: Option<&Value>) -> Option<String> {
    let val = raw?;
    let target_secs = if let Some(n) = val.as_f64() {
        if n > 10_000_000_000.0 {
            (n / 1000.0) as i64
        } else {
            n as i64
        }
    } else {
        chrono::DateTime::parse_from_rfc3339(val.as_str()?.trim())
            .ok()
            .map(|dt| dt.timestamp())?
    };
    let now = now_secs() as i64;
    let rem = target_secs - now;
    if rem <= 0 {
        return Some("已到期".to_string());
    }
    let mins = rem / 60;
    let days = mins / 1440;
    let hours = (mins / 60) % 24;
    let rem_mins = mins % 60;
    if days > 0 {
        Some(format!("{days}d {hours:02}:{rem_mins:02}"))
    } else {
        Some(format!("{hours:02}:{rem_mins:02}"))
    }
}

fn extract_chunk_text(u: &Value) -> String {
    if let Some(s) = u["content"]["text"].as_str() {
        return s.to_string();
    }
    if let Some(s) = u["text"].as_str() {
        return s.to_string();
    }
    if let Some(s) = u["content"].as_str() {
        return s.to_string();
    }
    if let Some(arr) = u["content"].as_array() {
        let mut out = String::new();
        for item in arr {
            if let Some(t) = item["text"]
                .as_str()
                .or_else(|| item["content"]["text"].as_str())
            {
                out.push_str(t);
            }
        }
        return out;
    }
    String::new()
}

fn extract_result_text(result: &Value) -> Option<String> {
    if let Some(s) = result["text"].as_str() {
        return Some(s.to_string());
    }
    if let Some(arr) = result["content"].as_array() {
        let mut out = String::new();
        for c in arr {
            if let Some(t) = c["text"].as_str() {
                out.push_str(t);
            }
        }
        if !out.is_empty() {
            return Some(out);
        }
    }
    None
}
