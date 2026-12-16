//! OMP SDK operations: turn, steer, interrupt, respond, models, settings, usage, rename, compact, fork, shell.
use super::*;

impl Bridge {
    pub(super) async fn list_models(&self) -> Result<Value, String> {
        let profile = self.profile.clone();
        let catalog = tokio::task::spawn_blocking(move || crate::lifecycle::models::omp(&profile))
            .await
            .map_err(|_| "omp_sdk: model catalog worker failed")?;
        let models: Vec<Value> = catalog
            .models
            .into_iter()
            .map(|m| {
                json!({
                    "id": m.id,
                    "name": m.name,
                    "efforts": m.efforts,
                    "default_effort": m.default_effort
                })
            })
            .collect();
        Ok(json!({
            "models": models,
            "default_model": catalog.default_model,
            "capabilities": capabilities()
        }))
    }

    pub(super) async fn refresh_usage(
        self: &Arc<Self>,
        session: &Arc<Session>,
    ) -> Result<Value, String> {
        self.ensure(session).await?;
        let stats = session
            .control(json!({"type": "get_session_stats"}))
            .await?;
        let mut live = lock(&session.live);
        protocol::apply_stats(&mut live, &stats);
        session.publish(&mut live);
        Ok(json!({
            "usage": live.usage,
            "context_usage": live.context_usage,
            "native": stats
        }))
    }

    pub(super) async fn apply_settings(
        self: &Arc<Self>,
        session: &Arc<Session>,
        input: &Value,
    ) -> Result<Value, String> {
        let request_id = {
            let live = lock(&session.live);
            let (id, cached) = check_settings_action("omp", &live.actions, input)?;
            if let Some(receipt) = cached {
                return Ok(receipt);
            }
            id.to_owned()
        };
        self.ensure(session).await?;
        {
            let mut live = lock(&session.live);
            live.actions
                .insert(request_id.clone(), json!({"input": input}));
            live.save_checkpoint()
                .map_err(|e| format!("omp_sdk_checkpoint: {e}"))?;
        }
        if let Some(model) = input["model"].as_str().filter(|s| !s.is_empty()) {
            let (provider, model_id) = match model.split_once('/') {
                Some((p, m)) if !p.is_empty() && !m.is_empty() => (p, m),
                _ => {
                    return Err("omp_sdk: model must use provider/model format".into());
                }
            };
            session
                .control(json!({
                    "type": "set_model",
                    "provider": provider,
                    "modelId": model_id
                }))
                .await?;
            let mut live = lock(&session.live);
            live.model = Some(model.to_owned());
            session.publish(&mut live);
        }
        if let Some(effort) = input["effort"].as_str().filter(|s| !s.is_empty()) {
            session
                .control(json!({
                    "type": "set_thinking_level",
                    "level": effort
                }))
                .await?;
            let mut live = lock(&session.live);
            live.effort = Some(effort.to_owned());
            session.publish(&mut live);
        }
        if let Some(fast) = input["fast_mode"].as_bool() {
            let res = session
                .control(json!({
                    "type": "set_fast_mode",
                    "enabled": fast
                }))
                .await?;
            let mut live = lock(&session.live);
            live.settings["fast_mode"] = res.get("enabled").cloned().unwrap_or(json!(fast));
            session.publish(&mut live);
        }
        let receipt = {
            let mut live = lock(&session.live);
            let receipt = json!({
                "configured": true,
                "request_id": request_id,
                "session_id": session.sid,
                "model": live.model,
                "effort": live.effort,
                "settings": live.settings
            });
            if let Some(entry) = live.actions.get_mut(&request_id) {
                entry["receipt"] = receipt.clone();
            }
            let _ = live.save_checkpoint();
            receipt
        };
        Ok(receipt)
    }

    pub(super) async fn send_turn(
        self: &Arc<Self>,
        session: &Arc<Session>,
        input: &Value,
    ) -> Result<Value, String> {
        let request_id = input["request_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or(uuid()?);
        if let Some(receipt) = lock(&session.live).accepted.get(&request_id).cloned() {
            return Ok(receipt);
        }
        self.ensure(session).await?;
        self.check_conflict(session).await?;
        let text = input["text"]
            .as_str()
            .ok_or("omp_sdk: text must be a string")?;
        let (cur_model, cur_effort) = {
            let live = lock(&session.live);
            (live.model.clone(), live.effort.clone())
        };
        if let Some(next) = input["model"]
            .as_str()
            .filter(|next| !next.is_empty() && cur_model.as_deref() != Some(*next))
        {
            let (provider, model_id) = match next.split_once('/') {
                Some((p, m)) if !p.is_empty() && !m.is_empty() => (p, m),
                _ => {
                    return Err("omp_sdk: model must use provider/model format".into());
                }
            };
            session
                .control(json!({"type": "set_model", "provider": provider, "modelId": model_id}))
                .await?;
            lock(&session.live).model = Some(next.to_owned());
        }
        if let Some(next) = input["effort"]
            .as_str()
            .filter(|next| !next.is_empty() && cur_effort.as_deref() != Some(*next))
        {
            session
                .control(json!({"type": "set_thinking_level", "level": next}))
                .await?;
            lock(&session.live).effort = Some(next.to_owned());
        }
        let message_id = uuid()?;
        let mut live = lock(&session.live);
        let sender = live
            .outbound
            .clone()
            .ok_or("omp_sdk: native transport disconnected")?;
        let frame = json!({
            "id": message_id,
            "type": "prompt",
            "message": text
        });
        let receipt = json!({
            "accepted": true,
            "request_id": request_id,
            "session_id": session.sid,
            "message_id": message_id,
            "sdkhost": live.host_key.is_some()
        });
        live.accepted.insert(request_id.clone(), receipt.clone());
        live.turns.push_back(request_id.clone());
        live.items.push(json!({
            "id": message_id,
            "native_id": message_id,
            "role": "user",
            "content": text,
            "text": text,
            "optimistic": true,
            "request_id": request_id,
            "received_at": crate::sdk_message_time::now()
        }));
        live.compact = Value::Null;
        live.retry = Value::Null;
        live.error = None;
        live.error_kind = None;
        live.runtime_error = None;
        live.last_turn = Value::Null;
        live.interrupt_requested = false;
        session.publish(&mut live);
        if let Some(err) = live.last_checkpoint_error.clone() {
            return Err(err);
        }
        sender
            .send(frame)
            .map_err(|_| "omp_sdk: native transport disconnected")?;
        Ok(receipt)
    }

    pub(super) async fn steer(
        self: &Arc<Self>,
        session: &Arc<Session>,
        input: &Value,
    ) -> Result<Value, String> {
        let request_id = input["request_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or(uuid()?);
        let key = format!("steer:{request_id}");
        if let Some(receipt) = lock(&session.live).accepted.get(&key).cloned() {
            return Ok(receipt);
        }
        let text = input["text"]
            .as_str()
            .ok_or("omp_sdk: steer text must be a string")?;
        let idle = {
            let live = lock(&session.live);
            live.turns.is_empty() && !live.native_running
        };
        if idle {
            return Err("omp_sdk_idle: no active turn to steer".into());
        }
        let result = session
            .control(json!({"type": "steer", "message": text}))
            .await?;
        let mut live = lock(&session.live);
        let receipt = json!({
            "accepted": true,
            "steered": true,
            "operation": "steer",
            "request_id": request_id,
            "session_id": session.sid,
            "text": text,
            "consumed": false,
            "raw": result
        });
        live.accepted.insert(key, receipt.clone());
        session.publish(&mut live);
        Ok(receipt)
    }

    pub(super) async fn interrupt(&self, session: &Arc<Session>) -> Result<Value, String> {
        let idle = {
            let live = lock(&session.live);
            live.turns.is_empty() && !live.native_running
        };
        if idle {
            return Err("omp_sdk_idle: no active native turn is running".into());
        }
        lock(&session.live).interrupt_requested = true;
        let result = session.control(json!({"type": "abort"})).await?;
        Ok(json!({
            "interrupted": true,
            "session_id": session.sid,
            "raw": result
        }))
    }

    pub(super) fn respond(&self, session: &Session, input: &Value) -> Result<Value, String> {
        let key = input["key"]
            .as_str()
            .ok_or("omp_sdk: response key is required")?;
        let mut live = lock(&session.live);
        let card = live
            .requests
            .get(key)
            .cloned()
            .ok_or("omp_sdk_request_gone: request no longer pending")?;
        let sender = live
            .outbound
            .clone()
            .ok_or("omp_sdk: native transport disconnected")?;
        let frame = protocol::ui_response(&card, &input["result"])?;
        sender
            .send(frame.clone())
            .map_err(|_| "omp_sdk: native transport disconnected")?;
        live.requests.remove(key);
        if card["type"] != "approval" {
            let answer = if frame["cancelled"] == true {
                Some("已取消".to_owned())
            } else if let Some(val) = frame["value"].as_str().filter(|s| !s.trim().is_empty()) {
                Some(val.to_owned())
            } else if let Some(ok) = frame["confirmed"].as_bool() {
                Some(if ok { "确认" } else { "拒绝" }.to_owned())
            } else {
                None
            };
            if let Some(answer) = answer {
                let prompt = card["description"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| card["title"].as_str().filter(|s| !s.trim().is_empty()))
                    .unwrap_or("问题");
                let text = format!("{prompt}\n\n• {answer}");
                let mut item = json!({
                    "id": format!("answer:{key}"),
                    "role": "answer",
                    "text": text,
                    "content": text,
                    "counted": false,
                    "received_at": crate::sdk_message_time::now()
                });
                live.message_time.stamp(&mut item);
                live.items.push(item);
            }
        }
        session.publish(&mut live);
        Ok(json!({"responded": true, "key": key}))
    }

    pub(super) async fn action(
        self: &Arc<Self>,
        session: &Arc<Session>,
        method: &str,
        input: &Value,
    ) -> Result<Value, String> {
        let id = input["request_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or(uuid()?);
        let key = format!("{method}:{id}");
        if let Some(previous) = lock(&session.live).actions.get(&key).cloned() {
            if previous["input"] != *input {
                return Err("omp_sdk: action request_id already used with different input".into());
            }
            if let Some(receipt) = previous.get("receipt") {
                return Ok(receipt.clone());
            }
            return Err(previous["error"]
                .as_str()
                .unwrap_or("omp_sdk: action already attempted")
                .into());
        }
        self.ensure(session).await?;
        self.check_conflict(session).await?;
        {
            let mut live = lock(&session.live);
            live.actions.insert(key.clone(), json!({"input": input}));
            if method == "compact" {
                live.compact = json!({"state": "compacting"});
            }
            let _ = live.save_checkpoint();
            session.publish(&mut live);
        }
        let result = match method {
            "rename" => {
                let title = input["title"]
                    .as_str()
                    .ok_or("omp_sdk: title must be a string")?;
                let raw = session
                    .control(json!({"type": "set_session_name", "name": title}))
                    .await?;
                Ok(json!({
                    "uid": session.current_uid(),
                    "renamed": true,
                    "title": title,
                    "native": raw
                }))
            }
            "compact" => {
                let mut cmd = json!({"type": "compact"});
                if let Some(instr) = input["custom_instructions"]
                    .as_str()
                    .or_else(|| input["instructions"].as_str())
                    && !instr.is_empty()
                {
                    cmd["customInstructions"] = json!(instr);
                }
                let raw = session.control(cmd).await?;
                Ok(json!({
                    "uid": session.current_uid(),
                    "compacted": true,
                    "native": raw
                }))
            }
            "fork" => {
                let old_uid = session.current_uid();
                let raw = if let Some(entry_id) = input["before"].as_str().filter(|s| !s.is_empty())
                {
                    session
                        .control(json!({"type": "branch", "entryId": entry_id}))
                        .await?
                } else {
                    session.control(json!({"type": "fork"})).await?
                };
                // Re-query state to find new sessionId / sessionFile if fork switched sessions.
                let state = session.control(json!({"type": "get_state"})).await.ok();
                let new_sid = raw["sessionId"]
                    .as_str()
                    .or_else(|| state.as_ref().and_then(|s| s["sessionId"].as_str()))
                    .unwrap_or(&session.sid)
                    .to_owned();
                let new_file = raw["sessionFile"]
                    .as_str()
                    .or_else(|| state.as_ref().and_then(|s| s["sessionFile"].as_str()));
                let new_path = new_file.map(|p| {
                    let pb = PathBuf::from(p);
                    if let Some(parent) = pb.parent()
                        && let (Ok(canon_parent), Some(name)) =
                            (parent.canonicalize(), pb.file_name())
                    {
                        return canon_parent.join(name);
                    }
                    pb
                });
                let new_uid = new_path
                    .as_deref()
                    .map(|p| crate::sessions::uid_for("omp", p))
                    .unwrap_or_else(|| old_uid.clone());
                let reported_model = {
                    let live = lock(&session.live);
                    live.model
                        .as_ref()
                        .map(|m| Value::String(m.clone()))
                        .unwrap_or(Value::Null)
                };
                let mut receipt = json!({
                    "uid": new_uid,
                    "session_id": new_sid,
                    "cwd": session.cwd,
                    "source_uid": old_uid,
                    "native": raw
                });
                if new_uid != old_uid || new_sid != session.sid {
                    receipt["session"] = pending_session_value(
                        &new_uid,
                        "omp",
                        &new_sid,
                        &session.cwd,
                        &reported_model,
                    );
                }
                Ok(receipt)
            }
            "shell" => {
                let command = input["command"]
                    .as_str()
                    .ok_or("omp_sdk: command must be a string")?;
                let raw = session
                    .control(json!({"type": "bash", "command": command}))
                    .await?;
                let output = raw["output"].as_str().unwrap_or("").to_owned();
                let exit_code = raw["exitCode"].as_i64();
                let cancelled = raw["cancelled"] == true;
                let is_error = cancelled || exit_code.is_some_and(|code| code != 0);
                // The RPC bash result is not written to the native transcript, so
                // project this one command into the live rows; the `!command`
                // entry in the composer is the only UI surface for it.
                {
                    let mut live = lock(&session.live);
                    live.items.push(json!({
                        "id": format!("shell:{id}"),
                        "role": "tool",
                        "name": "shell",
                        "summary": format!("$ {command}"),
                        "input": {"command": command},
                        "text": command,
                        "status": if is_error { "error" } else { "done" },
                        "error": is_error,
                        "counted": false,
                        "result": {
                            "role": "tool_result",
                            "text": output,
                            "exit_code": exit_code,
                            "error": is_error
                        },
                        "received_at": crate::sdk_message_time::now()
                    }));
                    session.publish(&mut live);
                }
                Ok(json!({
                    "uid": session.current_uid(),
                    "output": output,
                    "cancelled": cancelled,
                    "native": raw
                }))
            }
            _ => Err("omp_sdk: unsupported action".into()),
        };
        {
            let mut live = lock(&session.live);
            match &result {
                Ok(receipt) => {
                    if let Some(entry) = live.actions.get_mut(&key) {
                        entry["receipt"] = receipt.clone();
                    }
                    if method == "compact" {
                        live.compact = json!({"state": "success", "native": receipt["native"]});
                        live.context_usage = Value::Null;
                    }
                }
                Err(error) => {
                    if let Some(entry) = live.actions.get_mut(&key) {
                        entry["error"] = json!(error);
                    }
                    if method == "compact" {
                        live.compact = json!({"state": "failed", "error": error});
                    }
                }
            }
            let _ = live.save_checkpoint();
            session.publish(&mut live);
        }
        // OMP `fork` / `branch` switches the running RPC process to the new
        // session file. Retire that switched process so the source Session does
        // not keep writing to the forked transcript or block opening the fork.
        if method == "fork"
            && let Ok(receipt) = &result
        {
            let old_uid = session.current_uid();
            let switched = receipt["uid"].as_str().is_some_and(|u| u != old_uid)
                || receipt["session_id"]
                    .as_str()
                    .is_some_and(|s| s != session.sid);
            if switched {
                let _ = stop_session("OMP", &session.live, &session.stop).await;
                let mut state = lock(&self.state);
                if state
                    .sessions
                    .get(&old_uid)
                    .is_some_and(|current| Arc::ptr_eq(current, session))
                {
                    state.sessions.remove(&old_uid);
                }
            }
        }
        result
    }
}
