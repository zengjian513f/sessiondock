//! Server-owned FIFO inputs. Persist before acknowledgment; never replay an
//! uncertain native RPC after a disconnect or a service restart.
use super::{CodexSdk, Inner, RpcError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs, io,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Input {
    pub id: String,
    pub text: String,
    pub input: Vec<Value>,
    /// The native input is cleared after delivery. Retain the compact replay key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_payload: Option<Value>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub state: String,
    pub error: Option<String>,
    #[serde(default)]
    pub turn_id: Option<String>,
    #[serde(default)]
    pub native_item_id: Option<String>,
    #[serde(default)]
    pub direct_steer: bool,
    #[serde(default)]
    pub turn_status: Option<String>,
    #[serde(default)]
    pub receipt_dismissed: bool,
    #[serde(default)]
    pub recovery_cursor: Option<Value>,
}

fn hot(item: &Input) -> bool {
    !matches!(item.state.as_str(), "sent" | "cancelled")
        || (item.state == "sent" && !item.text.is_empty())
}

const MAX_COLD_TURNS: usize = 4096;

type Document = HashMap<String, Vec<Input>>;
pub(super) struct Queue {
    ledger: super::ledger::Ledger,
    rows: Mutex<Document>,
    /// Tracks `(thread, turn_id)` keys that have cold (`active=0`, `state='sent'`)
    /// records in SQLite, mapped to their uniform `turn_status` if all match or
    /// `None` if unset/mixed. Avoids unconditional SQLite write transactions in
    /// `settle_turn` when no unsettled cold record exists.
    cold_turns: Mutex<HashMap<(String, String), Option<String>>>,
    locks: crate::sdk_common::WeakLocks,
}

fn is_terminal_turn_status(status: Option<&str>) -> bool {
    matches!(status, Some("completed" | "interrupted" | "failed"))
}

fn prune_settled_cold_turns(cold_turns: &mut HashMap<(String, String), Option<String>>) {
    if cold_turns.len() > MAX_COLD_TURNS {
        cold_turns.retain(|_, status| !is_terminal_turn_status(status.as_deref()));
    }
}

fn note_cold_turn(
    cold_turns: &mut HashMap<(String, String), Option<String>>,
    thread: &str,
    turn_id: &str,
    turn_status: Option<&str>,
) {
    let key = (thread.to_owned(), turn_id.to_owned());
    match cold_turns.get_mut(&key) {
        None => {
            cold_turns.insert(key, turn_status.map(str::to_owned));
        }
        Some(existing) => {
            if existing.as_deref() != turn_status {
                *existing = None;
            }
        }
    }
    prune_settled_cold_turns(cold_turns);
}

fn normalize_input(mut item: Input, previous: Option<&Input>) -> Input {
    if let Some(old) = previous {
        if old.state == "sent" && item.state == "sending" && item.native_item_id.is_some() {
            item.state = old.state.clone();
        }
        if old.native_item_id.is_some() {
            item.native_item_id = old.native_item_id.clone();
            item.turn_id = old.turn_id.clone();
        }
        if item.turn_id == old.turn_id && item.turn_status.is_none() {
            item.turn_status = old.turn_status.clone();
        }
        item.receipt_dismissed |= old.receipt_dismissed;
        if item.recovery_cursor.is_none() {
            item.recovery_cursor = old.recovery_cursor.clone();
        }
    }
    if item.state == "cancelled" || (item.state == "sent" && item.native_item_id.is_some()) {
        item.text.clear();
    }
    if matches!(item.state.as_str(), "sent" | "cancelled") {
        item.input.clear();
        item.model = None;
        item.effort = None;
    }
    item
}

fn apply_hot_row(rows: &mut Document, thread: &str, item: Input) {
    let entries = rows.entry(thread.into()).or_default();
    if let Some(index) = entries.iter().position(|old| old.id == item.id) {
        if hot(&item) {
            entries[index] = item;
        } else {
            entries.remove(index);
        }
    } else if hot(&item) {
        entries.push(item);
    }
    if entries.is_empty() {
        rows.remove(thread);
    }
}

fn user_message_text(item: &Value) -> String {
    item["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|part| part["type"] == "text")
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn storage(error: io::Error) -> RpcError {
    RpcError::Storage(format!("待发送消息保存失败：{error}"))
}

impl Queue {
    pub fn open(directory: Option<PathBuf>) -> io::Result<Self> {
        let ledger = super::ledger::Ledger::open(directory.as_deref(), "codex-sdk-queue")?;
        ledger.index_turn_receipts()?;
        if let Some(path) = directory
            .as_ref()
            .map(|d| d.join("codex-sdk-queue.json"))
            .filter(|p| p.exists())
        {
            let old: Document = serde_json::from_reader(fs::File::open(&path)?)?;
            ledger.import(old.into_iter().flat_map(|(thread, inputs)| {
                inputs
                    .into_iter()
                    .map(move |input| (thread.clone(), input.id.clone(), hot(&input), input))
            }))?;
            fs::remove_file(path)?;
        }
        let mut rows: Document = HashMap::new();
        for (thread, input) in ledger.load::<Input>(true)? {
            rows.entry(thread).or_default().push(input);
        }
        for item in rows
            .values_mut()
            .flatten()
            .filter(|item| item.state == "sending")
        {
            item.state = "failed".into();
            item.error = Some("服务已重启，消息可能已发送；请核对会话后重试或撤销。".into());
        }
        let mut cold_turns = HashMap::new();
        for (thread, turn_id, status) in ledger.load_cold_sent_turns()? {
            note_cold_turn(&mut cold_turns, &thread, &turn_id, status.as_deref());
        }
        Ok(Self {
            ledger,
            rows: Mutex::new(rows),
            cold_turns: Mutex::new(cold_turns),
            locks: crate::sdk_common::WeakLocks::default(),
        })
    }

    pub(super) fn lock(&self, thread: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.locks.get(thread)
    }

    pub fn visible(&self, thread: &str) -> Value {
        json!(self.rows.lock().expect("queue").get(thread).into_iter().flatten()
            .filter(|item| !matches!(item.state.as_str(), "sent" | "cancelled"))
            .map(|item| json!({"id":item.id,"text":item.text,"state":item.state,"error":item.error,"direct_steer":item.direct_steer}))
            .collect::<Vec<_>>())
    }

    pub fn accepted(&self, thread: &str) -> Value {
        json!(
            self.rows
                .lock()
                .expect("queue")
                .get(thread)
                .into_iter()
                .flatten()
                .filter(|item| item.state == "sent" && !item.text.is_empty())
                .map(|item| json!({"id":item.id,"text":item.text,"turn_id":item.turn_id,"turn_status":item.turn_status,"receipt_dismissed":item.receipt_dismissed}))
                .collect::<Vec<_>>()
        )
    }

    pub(super) fn recovery_pages(&self, thread: &str) -> Vec<(String, Value)> {
        self.rows
            .lock()
            .expect("queue")
            .get(thread)
            .into_iter()
            .flatten()
            .filter(|row| row.state == "sent" && !row.text.is_empty())
            .filter_map(|row| Some((row.turn_id.clone()?, row.recovery_cursor.clone()?)))
            .collect()
    }

    pub(super) fn remember_page(
        &self,
        thread: &str,
        turn: &str,
        cursor: &Value,
    ) -> Result<(), RpcError> {
        let mut rows = self.rows.lock().expect("queue");
        let updates: Vec<Input> = rows
            .get(thread)
            .into_iter()
            .flatten()
            .filter(|row| {
                row.state == "sent"
                    && row.turn_id.as_deref() == Some(turn)
                    && row.recovery_cursor.as_ref() != Some(cursor)
            })
            .cloned()
            .map(|mut row| {
                row.recovery_cursor = Some(cursor.clone());
                row
            })
            .collect();
        self.commit_batch(&mut rows, thread, updates, None)
    }

    pub(super) fn settle_turn(&self, thread: &str, turn: &Value) -> Result<(), RpcError> {
        let (Some(id), Some(status)) = (turn["id"].as_str(), turn["status"].as_str()) else {
            return Ok(());
        };
        if !matches!(status, "completed" | "interrupted" | "failed") {
            return Ok(());
        }
        let mut rows = self.rows.lock().expect("queue");
        let mut working: Option<Vec<Input>> = rows.get(thread).cloned();
        let mut dirty_indices = std::collections::BTreeSet::new();
        if let Some(entries) = working.as_mut() {
            for item in turn["items"].as_array().into_iter().flatten() {
                if item["type"] != "userMessage" {
                    continue;
                }
                let Some(native_id) = item["id"].as_str() else {
                    continue;
                };
                let text = user_message_text(item);
                let trimmed = text.trim();
                let Some(idx) = entries.iter().position(|row| {
                    matches!(row.state.as_str(), "sending" | "sent")
                        && row.native_item_id.is_none()
                        && row.turn_id.as_deref().is_none_or(|value| value == id)
                        && row.text.trim() == trimmed
                }) else {
                    continue;
                };
                if self.ledger.consumed(thread, native_id).map_err(storage)? {
                    continue;
                }
                entries[idx].turn_id = Some(id.into());
                entries[idx].native_item_id = Some(native_id.into());
                entries[idx].turn_status = Some(status.into());
                dirty_indices.insert(idx);
            }
            for (idx, row) in entries.iter_mut().enumerate() {
                if matches!(row.state.as_str(), "sending" | "sent")
                    && row.turn_id.as_deref() == Some(id)
                    && row.turn_status.as_deref() != Some(status)
                {
                    row.turn_status = Some(status.into());
                    dirty_indices.insert(idx);
                }
            }
        }
        let updates: Vec<Input> = match working {
            Some(entries) if !dirty_indices.is_empty() => dirty_indices
                .into_iter()
                .map(|idx| entries[idx].clone())
                .collect(),
            _ => Vec::new(),
        };
        let needs_cold = self
            .cold_turns
            .lock()
            .expect("cold turns")
            .get(&(thread.to_owned(), id.to_owned()))
            .is_some_and(|recorded| recorded.as_deref() != Some(status));
        let settle = needs_cold.then_some((id, status));
        self.commit_batch(&mut rows, thread, updates, settle)
    }

    pub(super) fn dismiss_terminal_receipts(
        &self,
        thread: &str,
        superseded: impl Fn(&str) -> bool,
    ) -> Result<bool, RpcError> {
        let mut rows = self.rows.lock().expect("queue");
        let updates: Vec<Input> = rows
            .get(thread)
            .into_iter()
            .flatten()
            .filter(|row| {
                row.state == "sent"
                    && row.turn_status.is_some()
                    && !row.receipt_dismissed
                    && row.turn_id.as_deref().is_some_and(&superseded)
            })
            .cloned()
            .map(|mut row| {
                row.receipt_dismissed = true;
                row
            })
            .collect();
        let changed = !updates.is_empty();
        self.commit_batch(&mut rows, thread, updates, None)?;
        Ok(changed)
    }

    pub(super) fn consumed(&self, thread: &str, turn: &str, item: &Value) -> Result<(), RpcError> {
        if item["type"] != "userMessage" {
            return Ok(());
        }
        let Some(id) = item["id"].as_str() else {
            return Ok(());
        };
        let text = user_message_text(item);
        let trimmed = text.trim();
        let input = {
            let rows = self.rows.lock().expect("queue");
            let Some(entries) = rows.get(thread) else {
                return Ok(());
            };
            let Some(candidate) = entries.iter().find(|row| {
                matches!(row.state.as_str(), "sending" | "sent")
                    && row.native_item_id.is_none()
                    && row.turn_id.as_deref().is_none_or(|value| value == turn)
                    && row.text.trim() == trimmed
            }) else {
                return Ok(());
            };
            if self.ledger.consumed(thread, id).map_err(storage)? {
                return Ok(());
            }
            candidate.clone()
        };
        let mut input = input;
        input.turn_id = Some(turn.into());
        input.native_item_id = Some(id.into());
        self.update(thread, input)
    }

    fn get(&self, thread: &str, id: &str) -> Result<Option<Input>, RpcError> {
        if let Some(input) = self
            .rows
            .lock()
            .expect("queue")
            .get(thread)
            .and_then(|rows| rows.iter().find(|item| item.id == id))
            .cloned()
        {
            return Ok(Some(input));
        }
        self.ledger.get(thread, id).map_err(storage)
    }

    pub(super) fn pending_state(&self, thread: &str) -> Option<String> {
        self.first(thread).map(|item| item.state)
    }

    fn first(&self, thread: &str) -> Option<Input> {
        self.rows
            .lock()
            .expect("queue")
            .get(thread)?
            .iter()
            .find(|item| !matches!(item.state.as_str(), "sent" | "cancelled"))
            .cloned()
    }

    fn threads(&self) -> Vec<String> {
        self.rows
            .lock()
            .expect("queue")
            .iter()
            .filter(|(_, items)| items.iter().any(|item| item.state == "queued"))
            .map(|(thread, _)| thread.clone())
            .collect()
    }

    fn commit_batch(
        &self,
        rows: &mut Document,
        thread: &str,
        updates: Vec<Input>,
        settle_cold: Option<(&str, &str)>,
    ) -> Result<(), RpcError> {
        if updates.is_empty() && settle_cold.is_none() {
            return Ok(());
        }
        let normalized: Vec<Input> = updates
            .into_iter()
            .map(|item| {
                let previous = rows
                    .get(thread)
                    .and_then(|entries| entries.iter().find(|old| old.id == item.id));
                normalize_input(item, previous)
            })
            .collect();
        let batch_refs: Vec<(&str, bool, &Input)> = normalized
            .iter()
            .map(|item| (item.id.as_str(), hot(item), item))
            .collect();
        self.ledger
            .save_batch(thread, &batch_refs, settle_cold)
            .map_err(storage)?;
        let mut cold_turns = self.cold_turns.lock().expect("cold turns");
        if let Some((turn, status)) = settle_cold
            && let Some(slot) = cold_turns.get_mut(&(thread.to_owned(), turn.to_owned()))
        {
            *slot = Some(status.to_owned());
        }
        prune_settled_cold_turns(&mut cold_turns);
        for item in normalized {
            if !hot(&item)
                && item.state == "sent"
                && let Some(turn_id) = item.turn_id.as_deref()
            {
                note_cold_turn(
                    &mut cold_turns,
                    thread,
                    turn_id,
                    item.turn_status.as_deref(),
                );
            }
            apply_hot_row(rows, thread, item);
        }
        Ok(())
    }

    fn update(&self, thread: &str, item: Input) -> Result<(), RpcError> {
        let mut rows = self.rows.lock().expect("queue");
        // Native consumption can arrive before the RPC reply. Preserve that
        // evidence when the dispatch task later publishes its captured input.
        let previous = match rows
            .get(thread)
            .and_then(|entries| entries.iter().find(|old| old.id == item.id))
            .cloned()
        {
            Some(old) => Some(old),
            None => self
                .ledger
                .get::<Input>(thread, &item.id)
                .map_err(storage)?,
        };
        let item = normalize_input(item, previous.as_ref());
        let is_hot = hot(&item);
        self.ledger
            .save(thread, &item.id, is_hot, &item)
            .map_err(storage)?;
        if !is_hot
            && item.state == "sent"
            && let Some(turn_id) = item.turn_id.as_deref()
        {
            note_cold_turn(
                &mut self.cold_turns.lock().expect("cold turns"),
                thread,
                turn_id,
                item.turn_status.as_deref(),
            );
        }
        apply_hot_row(&mut rows, thread, item);
        Ok(())
    }
}

impl CodexSdk {
    pub(crate) fn submission(&self, thread: &str, id: &str) -> Result<Option<Value>, RpcError> {
        Ok(self.inner.queue.get(thread, id)?.map(|row| json!({
            "request_id":row.id, "state":row.state, "turn_id":row.turn_id, "turn_status":row.turn_status,
            "consumption":if row.native_item_id.is_some() {"observed"} else {"unverified"}, "error":row.error
        })))
    }

    pub(crate) fn input_lock(&self, thread: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.inner.queue.lock(thread)
    }

    pub(crate) fn replay_input(
        &self,
        thread: &str,
        id: &str,
        payload: &Value,
        legacy_text: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Option<Value>, RpcError> {
        let Some(item) = self.inner.queue.get(thread, id)? else {
            return Ok(None);
        };
        let matches = if let Some(original) = &item.request_payload {
            original == payload
        } else if !item.direct_steer && !item.input.is_empty() {
            legacy_text.is_some_and(|text| text == item.text)
                && model == item.model.as_deref()
                && effort == item.effort.as_deref()
        } else {
            return Err(RpcError::RequestConflict(
                "旧回执未保留原始输入，无法核对重试；请按原请求 ID 查询投递结果",
            ));
        };
        if !matches {
            return Err(RpcError::RequestConflict("原请求 ID 已用于其他输入"));
        }
        Ok(Some(if item.direct_steer {
            json!({"id":id,"state":item.state,"accepted":item.state=="sent",
                "steered":item.state=="sent","error":item.error})
        } else {
            json!({"id":id,"queued":item.state!="sent","state":item.state,"steered":false})
        }))
    }

    /// The HTTP turn admission holds the thread input lock from replay lookup
    /// through attachment publication and the first durable queue write.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn send(
        &self,
        thread: &str,
        id: String,
        text: String,
        input: Vec<Value>,
        model: Option<String>,
        effort: Option<String>,
        request_payload: Value,
        expected_turn: Option<String>,
    ) -> Result<Value, RpcError> {
        let live = self.inner.ensure(thread).await?;
        let steer = expected_turn.is_some();
        if steer && live.active_turn() != expected_turn {
            return Err(RpcError::NoActiveTurn);
        }
        let item = Input {
            id: id.clone(),
            text,
            input,
            model,
            effort,
            request_payload: Some(request_payload),
            state: if steer { "failed" } else { "queued" }.into(),
            error: steer.then(|| "引导尚未投递".into()),
            turn_id: None,
            native_item_id: None,
            direct_steer: steer,
            turn_status: None,
            receipt_dismissed: false,
            recovery_cursor: None,
        };
        self.inner.queue.update(thread, item.clone())?;
        if let Some(turn) = expected_turn {
            self.inner.deliver(&live, item, Some(turn)).await?;
            let item = self
                .inner
                .queue
                .get(thread, &id)?
                .ok_or(RpcError::UnknownRequest)?;
            Ok(
                json!({"id":id,"state":item.state,"accepted":item.state=="sent",
                "steered":item.state=="sent","error":item.error}),
            )
        } else {
            live.cancel_capacity_retry();
            self.inner.queue_event(&live);
            Ok(json!({"id":id,"queued":true,"state":"queued","steered":false}))
        }
    }

    pub async fn queue_action(
        &self,
        thread: &str,
        id: &str,
        action: &str,
    ) -> Result<Value, RpcError> {
        let lock = self.inner.queue.lock(thread);
        let _guard = lock.lock().await;
        let mut item = self
            .inner
            .queue
            .get(thread, id)?
            .ok_or(RpcError::UnknownRequest)?;
        if action == "dismiss" && item.state == "sent" && item.turn_status.is_some() {
            // Acknowledge only the notice. Keep the completed delivery and its
            // unconsumed text; dismissal must never cancel or replay native input.
            item.receipt_dismissed = true;
            self.inner.queue.update(thread, item)?;
            if let Some(live) = self.inner.threads.lock().expect("threads").get(thread) {
                self.inner.queue_event(live);
            }
            return Ok(json!({"state":"sent","receipt_dismissed":true}));
        }
        let live = self.inner.ensure(thread).await?;
        if matches!(item.state.as_str(), "sent" | "sending") {
            return Err(RpcError::UnknownRequest);
        }
        if item.state == "cancelled" {
            return Ok(json!({"state":item.state}));
        }
        match action {
            "cancel" => {
                item.state = "cancelled".into();
                self.inner.queue.update(thread, item)?;
                self.inner.queue_event(&live);
            }
            "retry" if item.direct_steer => {
                let turn = live.active_turn().ok_or(RpcError::NoActiveTurn)?;
                self.inner.deliver(&live, item, Some(turn)).await?;
            }
            "retry" => {
                item.state = "queued".into();
                item.error = None;
                self.inner.queue.update(thread, item)?;
                self.inner.queue_event(&live);
            }
            "steer" => {
                let turn = live.active_turn().ok_or(RpcError::NoActiveTurn)?;
                self.inner.deliver(&live, item, Some(turn)).await?;
            }
            _ => return Err(RpcError::UnknownRequest),
        }
        self.inner.dispatch(&live).await?;
        Ok(json!({"queue":self.inner.queue.visible(thread)}))
    }
}

impl Inner {
    pub(super) fn queue_event(&self, live: &super::LiveThread) {
        live.apply(
            "bridge/queue",
            json!({"queue":self.queue.visible(live.id()), "accepted":self.queue.accepted(live.id())}),
        );
    }

    async fn dispatch(self: &Arc<Self>, live: &Arc<super::LiveThread>) -> Result<(), RpcError> {
        if self.stopped.lock().expect("stopped").contains(live.id()) {
            return Ok(());
        }
        if !live.ready_to_start() {
            return Ok(());
        }
        if let Some(item) = self
            .queue
            .first(live.id())
            .filter(|item| item.state == "queued")
        {
            live.cancel_capacity_retry();
            self.deliver(live, item, None).await?;
        }
        Ok(())
    }

    async fn deliver(
        self: &Arc<Self>,
        live: &Arc<super::LiveThread>,
        mut item: Input,
        steer: Option<String>,
    ) -> Result<(), RpcError> {
        let connection = self.thread_connection(live.id()).await?;
        // Queued inputs from older releases retain their published path text.
        item.input.retain(|part| part["type"] == "text");
        item.state = "sending".into();
        item.error = None;
        item.turn_id = steer.clone();
        item.turn_status = None;
        self.queue.update(live.id(), item.clone())?;
        self.queue_event(live);
        let mut params = json!({"threadId":live.id(),"input":item.input});
        let method = if let Some(turn) = &steer {
            params["expectedTurnId"] = json!(turn);
            "turn/steer"
        } else {
            if let Some(model) = &item.model {
                params["model"] = json!(model);
            }
            if let Some(effort) = &item.effort {
                params["effort"] = json!(effort);
            }
            live.starting(true);
            "turn/start"
        };
        // Native acceptance completes delivery. Consumption, compaction and
        // execution outcomes belong to the live turn, never to send retries.
        let result = connection.request(method, params).await;
        match result {
            Ok(result) => {
                item.turn_id = result["turn"]["id"]
                    .as_str()
                    .or(result["turnId"].as_str())
                    .map(str::to_owned)
                    .or(steer);
                item.state = "sent".into();
            }
            Err(error) => {
                live.starting(false);
                item.state = "failed".into();
                item.error = Some(error.to_string());
            }
        }
        self.queue.update(live.id(), item)?;
        // A fast turn may finish before its acceptance RPC returns.
        self.queue
            .settle_turn(live.id(), &live.summary()["last_turn"])?;
        self.queue_event(live);
        Ok(())
    }

    pub(super) async fn run_queue(self: Arc<Self>) {
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        loop {
            tokio::select! { _ = self.shutdown.cancelled() => return, _ = tick.tick() => {} }
            for thread in self.queue.threads() {
                if self.stopped.lock().expect("stopped").contains(&thread) {
                    continue;
                }
                let lock = self.queue.lock(&thread);
                let Ok(guard) = lock.try_lock_owned() else {
                    continue;
                };
                let inner = self.clone();
                tokio::spawn(async move {
                    let _guard = guard;
                    if let Ok(live) = inner.ensure(&thread).await {
                        let _ = inner.dispatch(&live).await;
                    }
                });
            }
        }
    }
}
