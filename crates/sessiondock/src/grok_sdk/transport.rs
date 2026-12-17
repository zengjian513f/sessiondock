//! ACP interpretation remains in the web service; sdkhost only owns byte pipes.
use super::{
    fresh_id,
    live::{Live, Outcome},
};
use sdkhost_client::{Client, Stream};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::{Notify, oneshot};
use tokio_util::sync::CancellationToken;
type Reply = Result<Value, String>;
#[derive(serde::Serialize, serde::Deserialize, Clone)]
struct Entry {
    id: String,
    frame: Value,
    #[serde(default)]
    accepted: Option<Value>,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct Journal<T = Entry> {
    next: u64,
    entries: Vec<T>,
}
pub(super) use crate::sdk_common::{private_dir, save_atomic as save};
pub(super) struct Connection {
    journal: Mutex<Journal>,
    journal_path: PathBuf,
    wake: Notify,
    pending: Mutex<HashMap<u64, oneshot::Sender<Reply>>>,
    live: Arc<Mutex<Live>>,
    secrets: Vec<String>,
    pub alive: Arc<AtomicBool>,
    pub stop: CancellationToken,
    pub done: CancellationToken,
    pub pid: u32,
    pub generation: u64,
    pub initialized: Mutex<Value>,
    pub resumed: bool,
}
impl Connection {
    pub async fn spawn(
        command: tokio::process::Command,
        live: Arc<Mutex<Live>>,
        shutdown: CancellationToken,
        root: &Path,
        checkpoint: PathBuf,
        secrets: Vec<String>,
    ) -> Result<Arc<Self>, String> {
        let host_dir = root.join("sdkhost");
        private_dir(&host_dir).map_err(error)?;
        let existing = live.lock().unwrap().host_key.clone();
        let resumed = existing.is_some();
        let key = existing.unwrap_or_else(|| format!("grok-{}", fresh_id()));
        {
            let mut state = live.lock().unwrap();
            state.checkpoint = Some(checkpoint.clone());
            if resumed && state.setup_pending {
                state.setup_pending = false;
                state.running = false;
                state.prompt_started = false;
                state.error=Some("grok_sdk_setup_interrupted: service stopped before prompt dispatch; input was not sent".into());
                state.error_kind = Some("turn");
            }
            if !resumed {
                state.native_tasks.clear();
                state.incomplete_tasks = false;
                state.background = Default::default();
                state.generation += 1;
                state.config = Value::Null;
                state.models = Value::Null;
                state.modes = Value::Null;
                state.usage = Value::Null;
                state.context = Value::Null;
                state.extensions.clear();
                state.initialized = Value::Null;
                state.host_key = Some(key.clone());
                state.stdout_offset = 0;
                state.completed_rpcs.clear();
            }
            state.save_checkpoint().map_err(error)?;
        }
        let client = if resumed {
            crate::sdk_common::host::attach_after_boot(&host_dir, &key)
                .await
                .map_err(error)?
                .ok_or_else(|| "grok_sdk_recovery_missing".to_owned())?
        } else {
            Client::launch_or_attach(&host_dir, &key, &command)
                .await
                .map_err(error)?
        };
        let status = client.status().await.map_err(error)?;
        let journal_path = checkpoint.with_file_name(format!("{key}-transport.json"));
        let journal = match std::fs::read(&journal_path) {
            Ok(bytes) => serde_json::from_slice::<Journal>(&bytes).map_err(error)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound && !resumed => Journal {
                next: 1,
                entries: vec![],
            },
            Err(e) => return Err(error(e)),
        };
        save(&journal_path, &journal).map_err(error)?;
        // A crash between durable enqueue and checkpoint publication can lose
        // the receipt projection, but cannot lose the accepted prompt itself.
        {
            let mut state = live.lock().unwrap();
            for entry in &journal.entries {
                if let Some(accepted) = &entry.accepted {
                    let id = accepted["receipt"]["request_id"].as_str().unwrap_or("");
                    if !state.receipts.contains_key(id) {
                        state
                            .receipts
                            .insert(id.into(), accepted["receipt"].clone());
                        let mut item = accepted["item"].clone();
                        Live::normalize_item(&mut item);
                        state.items.push(item);
                        state.turn = state.turn.max(accepted["turn"].as_u64().unwrap_or(0));
                        state.running = true;
                        state.prompt_started = true;
                        state.error = None;
                        state.error_kind = None;
                        state.setup_pending = false;
                    }
                }
            }
            state.save_checkpoint().map_err(error)?;
        }
        let (generation, initialized) = {
            let state = live.lock().unwrap();
            (state.generation, state.initialized.clone())
        };
        let connection = Arc::new(Self {
            journal: Mutex::new(journal),
            journal_path,
            wake: Notify::new(),
            pending: Mutex::new(HashMap::new()),
            live: live.clone(),
            secrets,
            alive: Arc::new(AtomicBool::new(true)),
            stop: CancellationToken::new(),
            done: CancellationToken::new(),
            pid: status.pid,
            generation,
            initialized: Mutex::new(initialized),
            resumed,
        });
        let (caught_up, wait) = oneshot::channel();
        tokio::spawn(run(connection.clone(), client, shutdown, caught_up));
        wait.await.map_err(error)??;
        Ok(connection)
    }
    pub fn send(&self, frame: Value) -> Result<(), String> {
        if !self.alive.load(Ordering::Acquire) {
            return Err("grok_sdk_disconnected".into());
        }
        let mut journal = self.journal.lock().unwrap();
        journal.entries.push(Entry {
            id: fresh_id(),
            frame,
            accepted: None,
        });
        save(&self.journal_path, &*journal).map_err(error)?;
        self.wake.notify_one();
        Ok(())
    }
    pub async fn request(&self, method: &str, params: Value) -> Reply {
        self.begin_request(method, params)?
            .await
            .map_err(|_| "grok_sdk_disconnected".to_owned())?
    }
    pub fn begin_request(
        &self,
        method: &str,
        params: Value,
    ) -> Result<oneshot::Receiver<Reply>, String> {
        self.enqueue(method, params, None)
    }
    pub fn begin_prompt(
        &self,
        params: Value,
        accepted: Value,
    ) -> Result<oneshot::Receiver<Reply>, String> {
        self.enqueue("session/prompt", params, Some(accepted))
    }
    fn enqueue(
        &self,
        method: &str,
        params: Value,
        accepted: Option<Value>,
    ) -> Result<oneshot::Receiver<Reply>, String> {
        if !self.alive.load(Ordering::Acquire) {
            return Err("grok_sdk_disconnected".into());
        }
        let method = if method.starts_with("x.ai/") {
            format!("_{method}")
        } else {
            method.into()
        };
        let mut journal = self.journal.lock().unwrap();
        let id = journal.next;
        journal.next += 1;
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        journal.entries.push(Entry {
            id: fresh_id(),
            frame: json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
            accepted,
        });
        if let Err(e) = save(&self.journal_path, &*journal) {
            self.pending.lock().unwrap().remove(&id);
            return Err(error(e));
        }
        self.wake.notify_one();
        Ok(rx)
    }
    // Only the reader advances sent and observes responses. Enqueuers can
    // append during host I/O, so the unsent suffix must survive unchanged.
    fn trim_written(&self, sent: &mut usize) {
        let state = self.live.lock().unwrap();
        if state.checkpoint.is_none() || state.last_checkpoint_error.is_some() {
            return;
        }
        let mut journal = self.journal.lock().unwrap();
        let keep = |entry: &Entry| {
            if entry.frame.get("method").is_some()
                && let Some(id) = entry.frame.get("id")
                && !id
                    .as_u64()
                    .is_some_and(|id| state.completed_rpcs.contains(&id))
            {
                return true;
            }
            entry.accepted.as_ref().is_some_and(|accepted| {
                !accepted["receipt"]["request_id"]
                    .as_str()
                    .is_some_and(|id| state.receipts.contains_key(id))
            })
        };
        let (written, unsent) = journal.entries.split_at(*sent);
        let retained: Vec<_> = written.iter().map(keep).collect();
        drop(state);
        let entries: Vec<_> = written
            .iter()
            .zip(&retained)
            .filter_map(|(entry, keep)| keep.then_some(entry))
            .chain(unsent)
            .collect();
        let removed = journal.entries.len() - entries.len();
        if removed == 0 {
            return;
        }
        // Publish the smaller journal before changing the in-memory cursor.
        // A failed compaction leaves the old, recoverable journal in place.
        let compact = Journal {
            next: journal.next,
            entries,
        };
        if let Err(err) = save(&self.journal_path, &compact) {
            eprintln!("grok_sdk: could not trim transport journal: {err}");
            return;
        }
        let mut flags = retained.into_iter();
        journal.entries.retain(|_| flags.next().unwrap_or(true));
        *sent -= removed;
    }
    fn observe(
        &self,
        message: &Value,
        next: u64,
        received: Option<String>,
    ) -> Result<Observed, String> {
        let association = message["id"].as_u64().and_then(|id| {
            self.journal
                .lock()
                .unwrap()
                .entries
                .iter()
                .find(|e| e.frame["id"].as_u64() == Some(id) && e.frame.get("method").is_some())
                .cloned()
        });
        let mut state = self.live.lock().unwrap();
        state.stdout_offset = next;
        if message.get("method").is_some() {
            let is_chunk = matches!(
                message["params"]["update"]["sessionUpdate"].as_str(),
                Some(
                    "agent_message_chunk"
                        | "agent_thought_chunk"
                        | "user_message_chunk"
                        | "tool_call_update"
                        | "monitor_event"
                )
            );
            return match state.receive_at(message, received) {
                Outcome::Chunk => Ok(Observed::Chunk),
                Outcome::Published => {
                    if let Some(err) = state.last_checkpoint_error.clone() {
                        return Err(err);
                    }
                    Ok(Observed::Published)
                }
                Outcome::OffsetOnly if is_chunk => Ok(Observed::OffsetThrottled),
                Outcome::OffsetOnly => {
                    state.save_checkpoint().map_err(error)?;
                    Ok(Observed::OffsetSaved)
                }
                Outcome::Reply(response) => {
                    self.send(response)?;
                    state.save_checkpoint().map_err(error)?;
                    Ok(Observed::OffsetSaved)
                }
            };
        }
        let Some(id) = message["id"].as_u64() else {
            state.save_checkpoint().map_err(error)?;
            return Ok(Observed::OffsetSaved);
        };
        let result = if message.get("error").is_some() {
            if message["error"]["message"] == "Authentication required" {
                Err("grok_sdk_auth_required: Grok 原生认证不可用；请先在 CLI 配置认证，本桥接不启动登录流程".into())
            } else {
                let code = &message["error"]["code"];
                let detail = message["error"]["message"]
                    .as_str()
                    .map(|m| crate::sdk_common::redact(m.to_owned(), &self.secrets))
                    .map(|m| m.trim().to_owned())
                    .filter(|m| !m.is_empty());
                match detail {
                    Some(detail) => Err(format!("grok_sdk_native_error: code {code}: {detail}")),
                    None => Err(format!("grok_sdk_native_error: code {code}")),
                }
            }
        } else {
            Ok(message["result"].clone())
        };
        let association_method_is_task_list = association
            .as_ref()
            .is_some_and(|entry| entry.frame["method"] == "_x.ai/task/list");
        if let Some(entry) = association {
            let method = entry.frame["method"].as_str().unwrap_or("");
            match method {
                "initialize" => {
                    if let Ok(result) = &result {
                        state.initialized = result.clone();
                        *self.initialized.lock().unwrap() = result.clone();
                    }
                }
                "session/load"
                | "session/new"
                | "session/set_config_option"
                | "session/set_mode" => {
                    if let Ok(result) = &result {
                        state.settings(result);
                    }
                }
                "session/prompt" => {
                    state.finish_prompt(&result);
                    state.running = false;
                    state.prompt_started = false;
                    state.requests.clear();
                    match &result {
                        Ok(result) => {
                            if let Some(usage) = result["_meta"].get("usage") {
                                state.usage["last_turn"] = super::live::scrub_usage(usage);
                            }
                        }
                        Err(error) => {
                            state.error = Some(error.clone());
                            state.error_kind = Some("turn");
                        }
                    }
                }
                // A rewind preview (`success:false`) is followed by its commit.
                "_x.ai/rewind/execute" if result.as_ref().is_ok_and(|r| r["success"] != true) => {}
                "_x.ai/compact_conversation" | "_x.ai/rewind/execute" | "_x.ai/session/fork" => {
                    state.running = false;
                    state.prompt_started = false;
                    if result.is_ok() {
                        state.context = Value::Null;
                        if method == "_x.ai/rewind/execute" {
                            state.items.clear();
                        }
                    } else {
                        state.error = result.as_ref().err().cloned();
                        state.error_kind = Some("turn");
                    }
                }
                "_x.ai/interject" => {
                    if let Some(request_id) = entry.frame["params"]["interjectionId"].as_str()
                        && let Some(receipt) = state.steers.get_mut(request_id)
                    {
                        match &result {
                            Ok(result)
                                if result.get("result").unwrap_or(result)["status"] == "queued" =>
                            {
                                receipt["accepted"] = json!(true);
                                if receipt["native_received"] != true {
                                    receipt["status"] = json!("native_queued");
                                }
                            }
                            _ => {
                                receipt["accepted"] = Value::Null;
                                receipt["status"] = json!("uncertain");
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        state.completed_rpcs.insert(id);
        let observed = if association_method_is_task_list {
            state.save_checkpoint().map_err(error)?;
            Observed::OffsetSaved
        } else {
            state.publish();
            Observed::Published
        };
        if let Some(err) = state.last_checkpoint_error.clone() {
            return Err(err);
        }
        drop(state);
        if let Some(reply) = self.pending.lock().unwrap().remove(&id) {
            let _ = reply.send(result);
        }
        Ok(observed)
    }
}
enum Observed {
    OffsetSaved,
    OffsetThrottled,
    Chunk,
    Published,
}
fn error(error: impl std::fmt::Display) -> String {
    format!("grok_sdk_host: {error}")
}
async fn run(
    connection: Arc<Connection>,
    client: Client,
    shutdown: CancellationToken,
    caught_up: oneshot::Sender<Result<(), String>>,
) {
    let mut caught_up = Some(caught_up);
    let mut sent = 0;
    let mut read_offset = connection.live.lock().unwrap().stdout_offset;
    let live_start = client
        .status()
        .await
        .map(|s| s.stdout_len)
        .unwrap_or(u64::MAX);
    let mut receipt_times = crate::sdk_message_time::ReceiptTimeCursor::new(&client);
    let mut buffer = Vec::new();
    let mut detached = false;
    let mut deliberate = false;
    let mut signal_sent = false;
    let mut pending_chunk = false;
    let mut last_publish = std::time::Instant::now();
    let outcome:Result<(),String>=async{loop{
        if shutdown.is_cancelled(){detached=true;return Ok(());}
        if connection.stop.is_cancelled() && !signal_sent {
            signal_sent = true;
            deliberate = true;
            if let Err(err) = client.signal(9).await {
                let exited = client.status().await.ok().is_some_and(|s| s.exit.is_some());
                if !exited {
                    return Err(error(err));
                }
            }
        }
        let batch = connection.journal.lock().unwrap().entries[sent..].to_vec();
        let mut trim = !batch.is_empty();
        if trim {
            // The reader cannot advance stdout while writing this batch.
            // Snapshot after admission, before the first frame reaches the host.
            connection.live.lock().unwrap().save_checkpoint().map_err(error)?;
        }
        for entry in &batch {
            let mut bytes=serde_json::to_vec(&entry.frame).map_err(error)?;bytes.push(b'\n');
            let receipt=match client.receipt(&entry.id).await.map_err(error)?{Some(receipt)=>receipt,None=>client.write(&entry.id,&bytes).await.map_err(error)?};
            if receipt.state!="written"{return Err("grok_sdk_write_uncertain".into());}
            if entry.frame.get("method").is_none()&&entry.frame.get("id").is_some(){let mut state=connection.live.lock().unwrap();state.requests.retain(|_,request|request["rpc_id"]!=entry.frame["id"]);state.save_checkpoint().map_err(error)?;}
            sent+=1;
        }
        let output=client.read(Stream::Stdout,read_offset).await.map_err(error)?;read_offset=output.next_offset;buffer.extend_from_slice(&output.bytes);
        let complete_end = if output.eof {
            buffer.len()
        } else {
            buffer
                .iter()
                .rposition(|b| *b == b'\n')
                .map_or(0, |p| p + 1)
        };
        let base_offset = read_offset - buffer.len() as u64;
        let mut consumed = 0usize;
        let mut offset_dirty = false;
        for line in buffer[..complete_end].split_inclusive(|b| *b == b'\n') {
            consumed += line.len();
            let next = base_offset + consumed as u64;
            if line.iter().all(u8::is_ascii_whitespace) {
                connection.live.lock().unwrap().stdout_offset = next;
                offset_dirty = true;
                continue;
            }
            let message: Value = serde_json::from_slice(line)
                .map_err(|_| "grok_sdk_invalid_protocol".to_owned())?;
            // observe persists RPC results and the corresponding stdout offset.
            trim |= message.get("method").is_none() && message["id"].is_u64();
            match connection.observe(
                &message,
                next,
                receipt_times.received_at(next, live_start),
            )? {
                Observed::OffsetSaved => offset_dirty = false,
                Observed::OffsetThrottled => offset_dirty = true,
                Observed::Chunk => {
                    pending_chunk = true;
                    offset_dirty = true;
                }
                Observed::Published => {
                    pending_chunk = false;
                    offset_dirty = false;
                    last_publish = std::time::Instant::now();
                }
            }
        }
        buffer.drain(..complete_end);
        if trim && sent != 0 {
            connection.trim_written(&mut sent);
        }
        let status = client.status().await.map_err(error)?;
        if pending_chunk
            && (output.eof
                || read_offset >= status.stdout_len
                || last_publish.elapsed() >= std::time::Duration::from_millis(100))
        {
            let mut state = connection.live.lock().unwrap();
            state.publish_throttled();
            if let Some(err) = state.last_checkpoint_error.clone() {
                return Err(err);
            }
            pending_chunk = false;
            last_publish = std::time::Instant::now();
        } else if offset_dirty && !output.eof {
            connection
                .live
                .lock()
                .unwrap()
                .save_checkpoint_throttled()
                .map_err(error)?;
        }
        if output.eof {
            connection
                .live
                .lock()
                .unwrap()
                .save_checkpoint()
                .map_err(error)?;
        }
        if read_offset>=status.stdout_len && let Some(reply)=caught_up.take(){connection.live.lock().unwrap().save_checkpoint().map_err(error)?;let _=reply.send(Ok(()));}
        if output.eof && status.exit.is_some(){return Err("grok_sdk_disconnected".into());}
        if read_offset<status.stdout_len{continue;}
        tokio::select!{_=shutdown.cancelled()=>{detached=true;return Ok(());},_=connection.wake.notified()=>{},_=tokio::time::sleep(std::time::Duration::from_millis(20))=>{}}
    }}.await;
    if let Some(reply) = caught_up {
        let _ = reply.send(outcome.clone());
    }
    connection.alive.store(false, Ordering::Release);
    let exited = client.status().await.ok().is_some_and(|s| s.exit.is_some());
    let reason = outcome.err().unwrap_or_else(|| "grok_sdk_shutdown".into());
    for (_, reply) in connection.pending.lock().unwrap().drain() {
        let _ = reply.send(Err(reason.clone()));
    }
    let mut state = connection.live.lock().unwrap();
    if !detached {
        if exited || deliberate {
            state.host_key = None;
            state.running = false;
            state.prompt_started = false;
            state.requests.clear();
            state.native_tasks.clear();
            state.incomplete_tasks = false;
            state.background = Default::default();
            let generation = state.generation;
            for receipt in state.steers.values_mut() {
                if receipt["generation"] == generation && receipt["status"] != "rejected" {
                    receipt["status"] = json!("connection_closed");
                    receipt["consumed"] = Value::Null;
                }
            }
        }
        {
            state.runtime_error = Some(reason.clone());
            if state.last_turn.is_null() && state.error.is_none() {
                state.last_turn = json!({"status":"incomplete","error":reason});
                state.error = Some(reason);
                state.error_kind = Some("transport");
            }
        }
        state.publish();
    } else {
        let _ = state.save_checkpoint();
    }
    connection.done.cancel();
}
