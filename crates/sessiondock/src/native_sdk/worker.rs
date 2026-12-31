use super::{NativeSdks, Provider, QueuedInput, input_queue};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use tokio::sync::broadcast;

impl NativeSdks {
    async fn reattach_bindings(&self, targets: Vec<Value>) {
        for target in targets {
            if !self.current_scope(&target) {
                continue;
            }
            let source = target["source"].as_str().unwrap_or_default().to_owned();
            // Never call open here: an absent/exited runtime must not cause a new CLI launch.
            if let Err(error) = self
                .provider_call(&source, "reattach", target, json!({}))
                .await
            {
                eprintln!("SDK {source} startup reattach: {error}");
            }
        }
    }

    pub(crate) fn begin_input(
        &self,
        target: &Value,
        operation: &str,
        draft: Value,
    ) -> Result<QueuedInput, String> {
        self.input_queue.begin(target, operation, draft)
    }

    pub(crate) fn input_receipt(input: &QueuedInput) -> Value {
        input_queue::Journal::receipt(input)
    }

    pub(crate) fn input_scope(target: &Value) -> String {
        input_queue::scope(target)
    }

    pub(crate) fn input_fallback(&self, target: &Value, error: &str) -> Value {
        json!({"seq":0,"type":"snapshot","raw":{"session_id":target["session_id"],"running":false,"items":[],"requests":[],"error":error,"input_queue":self.input_snapshot(target)}})
    }

    pub(crate) fn input_snapshot(&self, target: &Value) -> Value {
        self.input_queue.visible(&input_queue::scope(target))
    }

    pub(crate) fn input_events(&self, scope: &str) -> (u64, Value, broadcast::Receiver<Arc<str>>) {
        self.input_queue.subscribe(scope)
    }

    pub(crate) fn refresh_input_snapshot(
        &self,
        scope: &str,
        revision: &mut u64,
        cached: &mut Value,
    ) -> Value {
        if self.input_queue.revision() != *revision {
            let (next_rev, next_value) = self.input_queue.visible_with_revision(scope);
            *revision = next_rev;
            *cached = next_value;
        }
        cached.clone()
    }

    pub(crate) fn add_input_capabilities(source: &str, capabilities: &mut Value) {
        if !capabilities.is_object() {
            *capabilities = json!({});
        }
        capabilities["input_queue"] = json!(true);
        capabilities["queue_cancel"] = json!(true);
        capabilities["queue_retry"] = json!(true);
        if source != "opencode" && capabilities["steer"] == true {
            capabilities["queue_steer"] = json!(true);
        }
    }

    pub(crate) fn with_inputs(
        &self,
        target: &Value,
        mut snapshot: Value,
        initial_inputs: Option<Value>,
    ) -> Value {
        if snapshot["type"] == "snapshot" {
            let raw = &mut snapshot["raw"];
            raw["input_queue"] = initial_inputs.unwrap_or_else(|| self.input_snapshot(target));
            // Agy can subscribe to an attached runtime without calling open.
            Self::add_input_capabilities(
                target["source"].as_str().unwrap_or_default(),
                &mut raw["capabilities"],
            );
        }
        snapshot
    }

    pub(crate) fn input_preparation_failed(
        &self,
        target: &Value,
        id: &str,
        error: String,
    ) -> Result<(), String> {
        self.input_queue
            .change(&input_queue::scope(target), id, |row| {
                if row.state == "preparing" {
                    row.state = "failed".into();
                    row.error = Some(error);
                }
                Ok(())
            })?;
        Ok(())
    }

    pub(crate) fn prepare_input(
        self: &Arc<Self>,
        target: &Value,
        id: &str,
        input: Value,
    ) -> Result<Value, String> {
        let row = self
            .input_queue
            .change(&input_queue::scope(target), id, |row| {
                if row.state == "preparing" {
                    row.input = Some(input);
                    row.state = "queued".into();
                    row.error = None;
                }
                Ok(())
            })?;
        if target["source"] == "kiro"
            && let Some(Provider::Kiro(bridge)) = self.providers.get("kiro")
        {
            bridge.cancel_model_retry(target["uid"].as_str().unwrap_or_default());
        }
        if row.operation == "turn" {
            self.queue_wake.notify_one();
        }
        Ok(Self::input_receipt(&row))
    }

    pub(crate) async fn input_action(
        self: &Arc<Self>,
        target: &Value,
        id: &str,
        action: &str,
        confirmed: bool,
        request: &str,
    ) -> Result<(Value, Option<Value>), String> {
        let key = input_queue::scope(target);
        if request.is_empty() {
            return Err("队列操作缺少稳定 request_id".into());
        }
        let mut duplicate = false;
        let row = self.input_queue.change(&key, id, |row| {
            if row.actions.contains_key(request) {
                duplicate = true;
                return Ok(());
            }
            if row.state == "cancelled" {
                row.actions.insert(
                    request.into(),
                    json!({"action":action,"state":"cancelled","attempts":row.attempts}),
                );
                return Ok(());
            }
            if !matches!(
                row.state.as_str(),
                "queued" | "failed" | "unknown" | "preparing"
            ) {
                return Err(
                    "此输入已经交给原生运行，不能撤销或重新发送；停止任务须使用中断。".into(),
                );
            }
            if row.state == "unknown" && !confirmed {
                return Err("请先核对原生会话并明确确认未知投递的重复风险。".into());
            }
            match action {
                "cancel" => {
                    row.state = "cancelled".into();
                    row.error = None;
                }
                "retry" => {
                    if row.operation != "turn" {
                        return Err(
                            "原生引导操作不能转成普通输入重试；请核对后移除记录，再明确发起新的引导。"
                                .into(),
                        );
                    }
                    row.delivery_id = crate::conversation::random_id().map_err(|error| error.message)?;
                    row.attempts += 1;
                    row.state = if row.input.is_some() {
                        "queued"
                    } else {
                        "preparing"
                    }
                    .into();
                    row.error = None;
                    row.result = None;
                    row.consumption = "unverified".into();
                    row.stop_requested = false;
                }
                _ => return Err("未知队列操作".into()),
            }
            row.actions.insert(
                request.into(),
                json!({"action":action,"state":row.state,"attempts":row.attempts}),
            );
            Ok(())
        })?;
        self.queue_wake.notify_one();
        let draft =
            (!duplicate && action == "retry" && row.input.is_none() && row.state == "preparing")
                .then(|| row.draft.clone());
        Ok((
            json!({"input_queue":self.input_snapshot(target),"receipt":Self::input_receipt(&row),"native_preserved":true,"duplicate":duplicate}),
            draft,
        ))
    }

    /// Claim the existing FIFO entry before handing it to native steering. The
    /// original prepared prompt and delivery ID survive retries and reloads.
    pub(crate) async fn steer_queued_input(
        self: &Arc<Self>,
        target: &Value,
        id: &str,
    ) -> Result<Value, String> {
        if !matches!(
            target["source"].as_str(),
            Some("kiro" | "droid" | "agy" | "omp" | "claude" | "codebuddy" | "grok")
        ) {
            return Err("此来源不支持将排队输入转为引导".into());
        }
        let _submission = self.submission(target, id).lock_owned().await;
        let mut claimed = false;
        let row = self
            .input_queue
            .change(&input_queue::scope(target), id, |row| {
                if row.operation == "steer" {
                    return Ok(());
                }
                if row.state != "queued" || row.input.is_none() {
                    return Err("此输入已不在待发送队列，不能改为引导。".into());
                }
                if target["source"] == "kiro"
                    && row.input.as_ref().is_some_and(|input| {
                        input["attachments"]
                            .as_array()
                            .is_some_and(|items| !items.is_empty())
                    })
                {
                    return Err("Kiro 原生引导只支持文字；附件请保留普通排队发送。".into());
                }
                let uid = target["uid"].as_str().unwrap_or_default();
                let native_key = target["agent"]
                    .as_str()
                    .filter(|agent| !agent.is_empty())
                    .map_or_else(|| uid.to_owned(), |agent| format!("{uid}:{agent}"));
                let (snapshot, _) =
                    self.subscribe(target["source"].as_str().unwrap_or_default(), &native_key)?;
                if snapshot["raw"]["running"] != true
                    || snapshot["raw"]["capabilities"]["steer"] != true
                {
                    return Err("当前没有可引导的运行中任务；输入仍保留在普通队列。".into());
                }
                row.operation = "steer".into();
                claimed = true;
                Ok(())
            })?;
        if claimed {
            self.dispatch_input_control(target, id).await
        } else {
            Ok(Self::input_receipt(&row))
        }
    }

    /// Controls such as steer have their own operation identity and never enter
    /// the ordinary turn worker or become automatic FIFO input on recovery.
    pub(crate) async fn dispatch_input_control(
        self: &Arc<Self>,
        target: &Value,
        id: &str,
    ) -> Result<Value, String> {
        let key = input_queue::scope(target);
        let row = self.input_queue.change(&key, id, |row| {
            if row.state != "queued" {
                return Err("此原生操作已经处理或结果未确认，不会自动重发。".into());
            }
            row.state = "sending".into();
            Ok(())
        })?;
        let mut input = row.input.clone().ok_or("原生操作缺少已准备输入")?;
        input["request_id"] = json!(row.delivery_id);
        let result = self
            .provider_call(
                row.target["source"].as_str().unwrap_or_default(),
                &row.operation,
                row.target.clone(),
                input,
            )
            .await;
        let saved = self.input_queue.change(&key, id, |row| {
            match result {
                Ok(result) => {
                    row.result = Some(result);
                    row.state = "completed".into();
                }
                Err(error) if error == crate::agy_sdk::STEER_DEFERRED => {
                    if row.state != "cancelled" {
                        row.operation = "turn".into();
                        row.state = "queued".into();
                    }
                }
                Err(error) => {
                    let native_reject =
                        error.contains("code -32601") || error.contains("code -32602");
                    row.state = if native_reject
                        || (!uncertain(&error) && !error.contains("grok_sdk_native_error"))
                    {
                        "failed"
                    } else {
                        "unknown"
                    }
                    .into();
                    row.error = Some(error);
                }
            }
            Ok(())
        })?;
        if saved.operation == "turn" && saved.state == "queued" {
            self.queue_wake.notify_one();
        }
        Ok(Self::input_receipt(&saved))
    }

    pub(crate) fn input_stop_requested(
        &self,
        target: &Value,
        requested: bool,
    ) -> Result<(), String> {
        let key = input_queue::scope(target);
        if let Some(current) = self.input_queue.first_head(&key)
            && (current.state == "sending" || !current.runtime_state.is_empty())
        {
            self.input_queue.change(&key, &current.id, |row| {
                row.stop_requested = requested;
                Ok(())
            })?;
        }
        Ok(())
    }

    async fn provider_call(
        &self,
        source: &str,
        method: &str,
        target: Value,
        input: Value,
    ) -> Result<Value, String> {
        let target = self.canonical_target(&target);
        let mut _mode = if matches!(source, "kiro" | "droid" | "claude" | "omp") {
            Some(
                self.mode_lock(
                    source,
                    target["native_uid"]
                        .as_str()
                        .or_else(|| target["uid"].as_str())
                        .unwrap_or_default(),
                )
                .lock_owned()
                .await,
            )
        } else {
            None
        };
        self.guard_managed_cli(source, &target).await?;
        if self
            .stopped
            .lock()
            .expect("SDK stopped scopes")
            .contains(&input_queue::scope(&target))
        {
            return Err("SDK 会话已停止".into());
        }
        let provider = self
            .providers
            .get(source)
            .ok_or_else(|| format!("此机器未配置 {source} SDK 模式"))?;
        if source == "droid" && method == "turn" {
            // Confirm the Droid session is open under `_mode`, then release
            // the mode gate before awaiting Droid's JSON-RPC admission ACK so
            // explicit `stop` can kill a stdin-blocked child immediately.
            dispatch!(
                provider,
                bridge,
                bridge.call("open", target.clone(), json!({})).await
            )?;
            _mode = None;
        }
        dispatch!(provider, bridge, bridge.call(method, target, input).await)
    }

    pub(super) async fn run_input_queue(self: Arc<Self>) {
        // Restore each UID and its subagents before delivering its queued work.
        // A slow or missing old host must not hold up unrelated new sessions.
        let mut bindings = BTreeMap::<String, Vec<Value>>::new();
        for target in self.bindings.lock().expect("SDK bindings").values() {
            if let Some(uid) = target["uid"].as_str() {
                bindings
                    .entry(uid.to_owned())
                    .or_default()
                    .push(target.clone());
            }
        }
        let mut restoring: BTreeSet<_> = bindings.keys().cloned().collect();
        let recovery = stream::iter(bindings).then(|(uid, targets)| async {
            self.reattach_bindings(targets).await;
            uid
        });
        tokio::pin!(recovery);
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(500));
        loop {
            tokio::select! {
                _ = self.shutdown.cancelled() => return,
                Some(uid) = recovery.next(), if !restoring.is_empty() => { restoring.remove(&uid); }
                _ = tick.tick() => {}
                _ = self.queue_wake.notified() => {}
            }
            if let Some(Provider::Kiro(bridge)) = self.providers.get("kiro") {
                for uid in bridge.retry_candidates() {
                    if restoring.contains(&uid) {
                        continue;
                    }
                    let Ok(guard) = self.kiro_mode_lock(&uid).try_lock_owned() else {
                        continue;
                    };
                    let target = json!({"source":"kiro","uid":uid});
                    let scope = input_queue::scope(&target);
                    if self
                        .stopped
                        .lock()
                        .expect("SDK stopped scopes")
                        .contains(&scope)
                    {
                        bridge.cancel_model_retry(&uid);
                        continue;
                    }
                    if let Some(input) = self.input_queue.first_head(&scope) {
                        // A fast failure can precede the original send receipt.
                        // Wait for confirmation; pending new input owns the next turn.
                        if input.state == "sending" {
                            continue;
                        }
                        if input.runtime_state != "observing"
                            || self.input_queue.has_queued_turn(&scope)
                        {
                            bridge.cancel_model_retry(&uid);
                            continue;
                        }
                    }
                    let bridge = bridge.clone();
                    tokio::spawn(async move {
                        let _guard = guard;
                        bridge.retry_model(&uid).await;
                    });
                }
            }
            for (key, target) in self.input_queue.runnable() {
                if target["uid"]
                    .as_str()
                    .is_some_and(|uid| restoring.contains(uid))
                    || !self.current_scope(&target)
                {
                    continue;
                }
                if !self
                    .queue_workers
                    .lock()
                    .expect("SDK queue workers")
                    .insert(key.clone())
                {
                    continue;
                }
                let sdks = self.clone();
                tokio::spawn(async move {
                    sdks.clone().work_inputs(&key, target).await;
                    sdks.queue_workers
                        .lock()
                        .expect("SDK queue workers")
                        .remove(&key);
                });
            }
        }
    }

    async fn work_inputs(self: Arc<Self>, key: &str, target: Value) {
        let source = target["source"].as_str().unwrap_or_default();
        let native_key = if target["agent"].as_str().unwrap_or_default().is_empty() {
            target["uid"].as_str().unwrap_or_default().to_owned()
        } else {
            format!(
                "{}:{}",
                target["uid"].as_str().unwrap_or_default(),
                target["agent"].as_str().unwrap_or_default()
            )
        };
        let Some(first) = self.input_queue.first_head(key) else {
            return;
        };
        if first.runtime_state == "recovering" {
            let Some(full) = self.input_queue.first(key) else {
                return;
            };
            let mut input = full.input.unwrap_or_else(|| json!({}));
            input["request_id"] = json!(full.delivery_id);
            let recovered = self
                .provider_call(source, "recover", target.clone(), input)
                .await;
            let ready = recovered.is_ok();
            let _ = self.input_queue.change(key, &full.id, |row| {
                match recovered {
                    Ok(result) => {
                        row.state = "completed".into();
                        row.runtime_state = "observing".into();
                        row.result = Some(result);
                        row.error = None;
                    }
                    Err(error) => {
                        row.runtime_state.clear();
                        row.runtime_error = Some(format!("SDK 宿主恢复失败：{error}"));
                        if row.state != "completed" {
                            row.state = "unknown".into();
                            row.error =
                                Some(format!("SDK 投递回执恢复失败：{error}；不会自动重发输入。"));
                        }
                    }
                }
                Ok(())
            });
            if !ready {
                return;
            }
        }
        // Observe a restored receipt on its original host generation. Opening
        // a new host here would erase the terminal state of the previous one.
        let observing_host = matches!(
            source,
            "kiro" | "claude" | "codebuddy" | "droid" | "omp" | "grok"
        ) && !first.runtime_state.is_empty();
        if !observing_host {
            let method = if source == "agy" {
                "observe_queue"
            } else {
                "open"
            };
            if let Err(error) = self
                .provider_call(source, method, target.clone(), json!({}))
                .await
            {
                let _ = self.input_queue.change(key, &first.id, |row| {
                    if row.state == "queued" {
                        row.state = "failed".into();
                        row.error = Some(error);
                    }
                    Ok(())
                });
                return;
            }
        }
        // This receiver is also the provider's active-work lease. It is retained
        // while waiting behind another turn, sending and observing the result.
        let Ok((initial, mut events)) = self.subscribe(source, &native_key) else {
            return;
        };
        let mut snapshot = Arc::new(initial);
        loop {
            if self.shutdown.is_cancelled() {
                return;
            }
            let Some(row) = self.input_queue.first_head(key) else {
                return;
            };
            if row.state != "queued" && row.runtime_state != "observing" {
                return;
            }
            let raw = &snapshot["raw"];
            if row.state == "queued" {
                let agy_fifo = source == "agy"
                    && raw["running"] == true
                    && row
                        .fifo_input
                        .as_ref()
                        .is_some_and(|input| crate::agy_sdk::fifo_ready(raw, input));
                let ready = source == "opencode"
                    || agy_fifo
                    || (raw["running"] != true
                        && raw["requests"].as_array().is_none_or(Vec::is_empty));
                if ready {
                    let sending = self.input_queue.change(key, &row.id, |entry| {
                        if entry.state != "queued" || entry.operation != "turn" {
                            return Err("SDK queue changed".into());
                        }
                        entry.state = "sending".into();
                        entry.error = None;
                        Ok(())
                    });
                    let Ok(sending) = sending else { continue };
                    let Some(mut input) = sending.input else {
                        let _ = self.input_queue.change(key, &sending.id, |entry| {
                            entry.state = "failed".into();
                            entry.error = Some("输入尚未完成准备，请明确重试。".into());
                            Ok(())
                        });
                        return;
                    };
                    input["request_id"] = json!(sending.delivery_id);
                    let method = if agy_fifo { "fifo_turn" } else { "turn" };
                    let result = self
                        .provider_call(source, method, target.clone(), input)
                        .await;
                    let saved = self.input_queue.change(key, &sending.id, |entry| {
                        if entry.state == "cancelled" {
                            return Ok(());
                        }
                        match result {
                            Ok(result) => {
                                entry.result = Some(result);
                                entry.state = "completed".into();
                                entry.runtime_state = "observing".into();
                            }
                            Err(error) if agy_fifo && error == crate::agy_sdk::FIFO_DEFERRED => {
                                entry.state = "queued".into();
                            }
                            Err(error) => {
                                entry.state = if uncertain(&error) {
                                    "unknown"
                                } else {
                                    "failed"
                                }
                                .into();
                                entry.error = Some(error);
                            }
                        }
                        Ok(())
                    });
                    if saved.is_err() {
                        return;
                    }
                    match self.subscribe(source, &native_key) {
                        Ok((current, receiver)) => {
                            snapshot = Arc::new(current);
                            events = receiver;
                        }
                        Err(_) => return,
                    }
                    continue;
                }
            } else {
                let observed = row.consumption == "observed" || observed_input(source, &row, raw);
                if observed && row.consumption != "observed" {
                    let _ = self.input_queue.change(key, &row.id, |entry| {
                        entry.consumption = "observed".into();
                        Ok(())
                    });
                }
                let expected_message_id = row.result_message_id.as_ref().unwrap_or(&Value::Null);
                let native_queued = source == "opencode"
                    && !observed
                    && raw["queue"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|entry| &entry["id"] == expected_message_id);
                let native_admitted = source == "opencode"
                    && !observed
                    && row
                        .result_message_id
                        .as_ref()
                        .and_then(Value::as_str)
                        .is_some_and(|message_id| {
                            raw["items"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .rev()
                                .any(|item| {
                                    item["native_admitted"] == true
                                        && item["native_id"] == message_id
                                })
                        });
                let done = if source == "opencode" {
                    observed
                        || native_queued
                        || native_admitted
                        || (raw["running"] != true
                            && raw.get("error").is_some_and(|error| {
                                !error.is_null() && error.as_str() != Some("")
                            }))
                } else {
                    (raw["running"] != true && !(source == "kiro" && raw["retry"].is_object()))
                        || (source == "agy" && observed && raw["foreground_idle"] == true)
                };
                if done {
                    let error = raw
                        .get("error")
                        .filter(|error| !error.is_null() && error.as_str() != Some(""));
                    let _ = self.input_queue.change(key, &row.id, |entry| {
                        entry.runtime_state.clear();
                        entry.runtime_error = error.map(|error| {
                            error
                                .as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| error.to_string())
                        });
                        if !observed {
                            if native_queued {
                                entry.consumption = "native_queued".into();
                            } else if native_admitted {
                                entry.consumption = "native_accepted".into();
                            }
                        }
                        Ok(())
                    });
                    continue;
                }
            }
            tokio::select! {
                _ = self.shutdown.cancelled() => return,
                _ = tokio::time::sleep(std::time::Duration::from_millis(350)) => {},
                event = events.recv() => match event {
                    Ok(crate::sdk_frames::Frame::Snapshot(frame)) => snapshot = frame,
                    Ok(crate::sdk_frames::Frame::Update(update)) => {
                        if update.apply(Arc::make_mut(&mut snapshot)).is_none() {
                            match self.subscribe(source, &native_key) {
                                Ok((current, receiver)) => {
                                    snapshot = Arc::new(current);
                                    events = receiver;
                                }
                                Err(_) => return,
                            }
                        }
                    }
                    Ok(crate::sdk_frames::Frame::Wire(event)) => {
                        if let Ok(value) = serde_json::from_str::<Value>(&event)
                            && value["type"] == "snapshot"
                        {
                            snapshot = Arc::new(value);
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        match self.subscribe(source, &native_key) {
                            Ok((current, receiver)) => {
                                snapshot = Arc::new(current);
                                events = receiver;
                            }
                            Err(_) => return,
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        let _ = self.input_queue.change(key, &row.id, |entry| {
                            entry.runtime_state.clear();
                            entry.runtime_error =
                                Some("原生事件连接结束，运行状态未确认。".into());
                            Ok(())
                        });
                        return;
                    }
                }
            }
        }
    }
}

fn uncertain(error: &str) -> bool {
    // An Agy model catalog failure happens before the input RPC, even if the
    // catalog query itself timed out or had a transport error.
    if error.starts_with("agy_sdk_model_unavailable:") {
        return false;
    }
    let error = error.to_ascii_lowercase();
    [
        "disconnect",
        "transport",
        "timeout",
        "shutdown",
        "no_result",
        "worker",
        "broken pipe",
        "unexpected eof",
        "unknown",
    ]
    .iter()
    .any(|term| error.contains(term))
}

fn observed_input(source: &str, row: &input_queue::InputHead, raw: &Value) -> bool {
    let message_id = row.result_message_id.as_ref().and_then(Value::as_str);
    raw["items"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .any(|item| {
            if item["role"] != "user" {
                return false;
            }
            match source {
                "agy" => {
                    item["request_id"] == row.delivery_id
                        && item["native"]["step_type"] == "user_input"
                        && item["native_id"].is_string()
                }
                "claude" => {
                    item["native_echo"] == true
                        && message_id.is_some_and(|id| item["native_id"] == id)
                }
                "codebuddy" | "droid" | "omp" => {
                    item["native_echo"] == true && item["request_id"] == row.delivery_id
                }
                "opencode" => {
                    item["delivery_state"] == "consumed"
                        && message_id.is_some_and(|id| item["native_id"] == id)
                }
                _ => false,
            }
        })
}
