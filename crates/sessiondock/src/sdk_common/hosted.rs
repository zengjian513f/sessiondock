//! Ordered stdin delivery and independent output/stop handling for hosted stdio SDKs.
use super::{
    outbox::{Entry, Sender},
    redact,
};
use sdkhost_client::{Client, Status, Stream};
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    future::Future,
    io,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;

type CatchUp = Option<oneshot::Sender<Result<(), String>>>;
pub(crate) type ControlReply = oneshot::Sender<Result<Value, String>>;

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub(crate) struct StderrRing(VecDeque<String>);

impl StderrRing {
    pub fn push(&mut self, line: String) {
        self.0.push_back(line);
        if self.0.len() > 100 {
            self.0.pop_front();
        }
    }

    pub fn last(&self) -> String {
        self.0.back().cloned().unwrap_or_default()
    }
}

pub(crate) struct HostedFields<'a> {
    pub checkpoint: &'a mut Option<PathBuf>,
    pub last_checkpoint_error: &'a mut Option<String>,
    pub stdout_offset: &'a mut u64,
    pub host_key: &'a mut Option<String>,
    pub seq: &'a mut u64,
    pub items: &'a mut crate::sdk_frames::Rows,
    pub requests: &'a mut BTreeMap<String, Value>,
    pub controls: &'a mut BTreeMap<String, ControlReply>,
    pub control_requests: &'a mut BTreeMap<String, Value>,
    pub accepted: &'a mut BTreeMap<String, Value>,
    pub turns: &'a mut VecDeque<String>,
    pub outbound: &'a mut Option<Sender>,
    pub ready: &'a mut bool,
    pub native_running: &'a mut bool,
    pub runtime_stop: &'a mut Option<CancellationToken>,
    pub runtime_done: &'a mut Option<watch::Receiver<bool>>,
    pub pid: &'a mut Option<u32>,
    pub background_tasks: &'a mut Vec<Value>,
    pub error: &'a mut Option<String>,
    pub runtime_error: &'a mut Option<String>,
    pub last_turn: &'a mut Value,
    pub error_kind: &'a mut Option<&'static str>,
    pub stderr: &'a mut StderrRing,
    pub events: &'a mut crate::sdk_frames::Frames,
}

pub(crate) trait HostedLive: serde::Serialize + serde::de::DeserializeOwned {
    fn checkpoint_state(&mut self) -> (&Option<PathBuf>, &mut Option<std::time::Instant>);
    fn hosted(&self) -> (&crate::sdk_frames::Rows, &crate::sdk_frames::Frames);
    fn hosted_mut(&mut self) -> HostedFields<'_>;
    fn clear_extra_on_retire(&mut self) {}

    fn save_checkpoint(&mut self) -> io::Result<()> {
        let Some(path) = self.checkpoint_state().0.clone() else {
            return Ok(());
        };
        super::save_atomic(&path, self)?;
        *self.checkpoint_state().1 = Some(std::time::Instant::now());
        Ok(())
    }

    fn save_checkpoint_throttled(&mut self) -> io::Result<()> {
        if self
            .checkpoint_state()
            .1
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(250))
        {
            self.save_checkpoint()?;
        }
        Ok(())
    }
}

macro_rules! impl_hosted_live {
    ($ty:ty $(, |$self_ident:ident| $extra:block)?) => {
        impl crate::sdk_common::hosted::HostedLive for $ty {
            fn checkpoint_state(
                &mut self,
            ) -> (&Option<std::path::PathBuf>, &mut Option<std::time::Instant>) {
                (&self.checkpoint, &mut self.last_checkpoint)
            }

            fn hosted(&self) -> (&crate::sdk_frames::Rows, &crate::sdk_frames::Frames) {
                (&self.items, &self.events)
            }

            fn hosted_mut(&mut self) -> crate::sdk_common::hosted::HostedFields<'_> {
                crate::sdk_common::hosted::HostedFields {
                    checkpoint: &mut self.checkpoint,
                    last_checkpoint_error: &mut self.last_checkpoint_error,
                    stdout_offset: &mut self.stdout_offset,
                    host_key: &mut self.host_key,
                    seq: &mut self.seq,
                    items: &mut self.items,
                    requests: &mut self.requests,
                    controls: &mut self.controls,
                    control_requests: &mut self.control_requests,
                    accepted: &mut self.accepted,
                    turns: &mut self.turns,
                    outbound: &mut self.outbound,
                    ready: &mut self.ready,
                    native_running: &mut self.native_running,
                    runtime_stop: &mut self.runtime_stop,
                    runtime_done: &mut self.runtime_done,
                    pid: &mut self.pid,
                    background_tasks: &mut self.background_tasks,
                    error: &mut self.error,
                    runtime_error: &mut self.runtime_error,
                    last_turn: &mut self.last_turn,
                    error_kind: &mut self.error_kind,
                    stderr: &mut self.stderr,
                    events: &mut self.events,
                }
            }

            $(
                fn clear_extra_on_retire(&mut self) {
                    let $self_ident = self;
                    $extra
                }
            )?
        }
    };
}
pub(crate) use impl_hosted_live;

fn lock_live<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) enum MissingCheckpoint {
    ReturnFalse,
    ReturnError,
    SetPath,
}

pub(crate) struct HostedSessionRef<'a> {
    pub state_dir: Option<&'a Path>,
    pub source: &'static str,
    pub uid: &'a str,
    pub sid: &'a str,
}

pub(crate) fn adapter_checkpoint_path(
    state_dir: Option<&Path>,
    source: &str,
    uid: &str,
    sid: &str,
) -> Result<PathBuf, String> {
    let root = state_dir
        .ok_or_else(|| format!("{source}_sdk_host: state directory unavailable"))?
        .join("sdk-adapters")
        .join(source);
    super::blocking_io(|| super::private_dir(&root)).map_err(|e| host_error(source, e))?;
    Ok(super::checkpoint_file(&root, uid, sid))
}

pub(crate) fn ensure_checkpoint_loaded<L: HostedLive>(
    live_mutex: &Mutex<L>,
    path: &Path,
    source: &str,
    missing: MissingCheckpoint,
) -> Result<bool, String> {
    if lock_live(live_mutex).checkpoint_state().0.is_some() {
        return Ok(true);
    }
    match super::blocking_io(|| std::fs::read(path)) {
        Ok(bytes) => {
            let mut restored: L =
                serde_json::from_slice(&bytes).map_err(|e| host_error(source, e))?;
            *restored.hosted_mut().checkpoint = Some(path.to_path_buf());
            *lock_live(live_mutex) = restored;
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => match missing {
            MissingCheckpoint::ReturnFalse => Ok(false),
            MissingCheckpoint::ReturnError => Err(host_error(source, e)),
            MissingCheckpoint::SetPath => {
                *lock_live(live_mutex).hosted_mut().checkpoint = Some(path.to_path_buf());
                Ok(true)
            }
        },
        Err(e) => Err(host_error(source, e)),
    }
}

fn load_outbox_entries(
    checkpoint: &Path,
    key: &str,
    source: &str,
) -> Result<(PathBuf, Vec<Entry>), String> {
    let outbox_path = checkpoint.with_file_name(format!("{key}-outbox.json"));
    let entries = match super::blocking_io(|| std::fs::read(&outbox_path)) {
        Ok(bytes) => {
            serde_json::from_slice::<Vec<Entry>>(&bytes).map_err(|e| host_error(source, e))?
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(host_error(source, e)),
    };
    Ok((outbox_path, entries))
}

pub(crate) fn open_outbox_sender(
    checkpoint: &Path,
    key: &str,
    source: &'static str,
    identity: fn(&Value) -> Option<String>,
) -> Result<Sender, String> {
    let (path, entries) = load_outbox_entries(checkpoint, key, source)?;
    Ok(Sender {
        identity,
        source,
        entries: Arc::new(Mutex::new(entries)),
        path,
        wake: Arc::new(tokio::sync::Notify::new()),
        closed: Arc::new(AtomicBool::new(false)),
    })
}

fn retire_stale_preboot_host<L: HostedLive>(
    live_mutex: &Mutex<L>,
    host_dir: &Path,
    key: &str,
    source: &str,
) -> Result<(), String> {
    let mut live = lock_live(live_mutex);
    let _ = super::save_atomic(&host_dir.join(key).join("checkpoint-preboot.json"), &*live);
    {
        let fields = live.hosted_mut();
        *fields.host_key = None;
        *fields.stdout_offset = 0;
        *fields.ready = false;
        *fields.native_running = false;
        fields.turns.clear();
        fields.requests.clear();
        fields.background_tasks.clear();
    }
    live.clear_extra_on_retire();
    live.save_checkpoint()
        .map_err(|e| format!("{source}_sdk_checkpoint: {e}"))
}

pub(crate) async fn reattach_session<L, F, Fut>(
    ctx: HostedSessionRef<'_>,
    live_mutex: &Mutex<L>,
    attach_only: F,
) -> Result<Value, String>
where
    L: HostedLive,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    if ctx.state_dir.is_none() {
        return Ok(serde_json::json!({"attached":false}));
    }
    let path = adapter_checkpoint_path(ctx.state_dir, ctx.source, ctx.uid, ctx.sid)?;
    if !ensure_checkpoint_loaded(
        live_mutex,
        &path,
        ctx.source,
        MissingCheckpoint::ReturnFalse,
    )? {
        return Ok(serde_json::json!({"attached":false}));
    }
    let Some(key) = lock_live(live_mutex).hosted_mut().host_key.clone() else {
        return Ok(serde_json::json!({"attached":false}));
    };
    let host_dir = ctx.state_dir.unwrap().join("sdkhost");
    let Some(_) = super::host::attach_after_boot(&host_dir, &key)
        .await
        .map_err(|e| host_error(ctx.source, e))?
    else {
        // Leave the stale pre-boot host_key visible to cleanup/stop until an
        // explicit stop or reopen retires it (`droid_ownership_browser`).
        return Ok(serde_json::json!({"attached":false}));
    };
    attach_only().await?;
    Ok(serde_json::json!({"attached":lock_live(live_mutex).hosted_mut().host_key.is_some()}))
}

pub(crate) async fn recover_session<L, F, Fut>(
    ctx: HostedSessionRef<'_>,
    live_mutex: &Mutex<L>,
    input: &Value,
    matches_entry: impl Fn(&Entry, &Value) -> bool,
    publish: impl FnOnce(&mut L),
    attach_only: F,
) -> Result<Value, String>
where
    L: HostedLive,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let source = ctx.source;
    let id = input["request_id"]
        .as_str()
        .ok_or_else(|| format!("{source}_sdk_recovery: request identity missing"))?;
    let path = adapter_checkpoint_path(ctx.state_dir, source, ctx.uid, ctx.sid)?;
    ensure_checkpoint_loaded(live_mutex, &path, source, MissingCheckpoint::ReturnError)?;
    let (receipt, active, key, checkpoint) = {
        let mut live = lock_live(live_mutex);
        let fields = live.hosted_mut();
        (
            fields.accepted.get(id).cloned().ok_or_else(|| {
                format!("{source}_sdk_recovery: input association unavailable; not replayed")
            })?,
            fields.turns.iter().any(|turn| turn == id),
            fields.host_key.clone(),
            fields.checkpoint.clone().unwrap(),
        )
    };
    if let Some(key) = key {
        let (_, entries) = load_outbox_entries(&checkpoint, &key, source)?;
        let entry = entries.iter().find(|entry| matches_entry(entry, &receipt));
        if active && entry.is_none() {
            let mut live = lock_live(live_mutex);
            let err_msg = format!(
                "{source}_sdk_write_uncertain: input was not durably enqueued; not replayed"
            );
            {
                let fields = live.hosted_mut();
                fields.turns.retain(|turn| turn != id);
                *fields.error = Some(err_msg.clone());
                *fields.error_kind = Some("transport");
            }
            publish(&mut live);
            return Err(err_msg);
        }
        let host_dir = ctx.state_dir.unwrap().join("sdkhost");
        let Some(client) = super::host::attach_after_boot(&host_dir, &key)
            .await
            .map_err(|e| host_error(source, e))?
        else {
            retire_stale_preboot_host(live_mutex, &host_dir, &key, source)?;
            if active {
                return Err(format!(
                    "{source}_sdk_recovery: runtime predates system boot; not replayed"
                ));
            }
            return Ok(receipt);
        };
        attach_only().await?;
        if active && let Some(entry) = entry {
            let receipt = client
                .receipt(&entry.id)
                .await
                .map_err(|e| host_error(source, e))?;
            let state = receipt
                .as_ref()
                .map_or("missing", |receipt| receipt.state.as_str());
            if state != "written" {
                return Err(uncertain_write(source, state));
            }
        }
    } else if active {
        return Err(format!(
            "{source}_sdk_recovery: runtime unavailable; not replayed"
        ));
    }
    Ok(receipt)
}

pub(crate) async fn wait_pending_initialize<L: HostedLive>(
    source: &str,
    live_mutex: &Mutex<L>,
    is_init_request: impl Fn(&Value) -> bool,
) -> Result<bool, String> {
    let pending = {
        let mut live = lock_live(live_mutex);
        let fields = live.hosted_mut();
        if *fields.ready {
            return Ok(true);
        }
        fields.control_requests.values().any(is_init_request)
    };
    if !pending {
        return Ok(false);
    }
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            {
                let mut live = lock_live(live_mutex);
                let fields = live.hosted_mut();
                if *fields.ready {
                    return Ok(true);
                }
                if fields.outbound.is_none() {
                    return Err(format!("{source}_sdk_disconnected"));
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .map_err(|_| format!("{source}_sdk_initialize_unknown"))?
}

pub(crate) fn publish_live<L: HostedLive>(
    source: &str,
    live: &mut L,
    force_checkpoint: bool,
    header: impl FnOnce(&L) -> Value,
) {
    *live.hosted_mut().seq += 1;
    let res = if force_checkpoint {
        live.save_checkpoint()
    } else {
        live.save_checkpoint_throttled()
    };
    let edits = {
        let fields = live.hosted_mut();
        if let Err(error) = res {
            let msg = format!("{source}_sdk_checkpoint: {error}");
            *fields.last_checkpoint_error = Some(msg.clone());
            *fields.error = Some(msg);
            *fields.error_kind = Some("transport");
        } else {
            *fields.last_checkpoint_error = None;
        }
        fields.items.take_edits()
    };
    let (items, events) = live.hosted();
    events.publish(source, edits, || {
        (header(live), items.iter().enumerate().collect())
    });
}

pub(crate) async fn send_control<L: HostedLive>(
    source: &str,
    live_mutex: &Mutex<L>,
    request: Value,
    timeout_secs: u64,
    build_frame: impl FnOnce(&str, &Value) -> Value,
) -> Result<Value, String> {
    let id = super::uuid_v4().map_err(|_| format!("{source}_sdk: random identity unavailable"))?;
    let (tx, rx) = oneshot::channel();
    {
        let mut live = lock_live(live_mutex);
        let outbound = live
            .hosted_mut()
            .outbound
            .clone()
            .ok_or_else(|| format!("{source}_sdk: native transport disconnected"))?;
        {
            let fields = live.hosted_mut();
            fields.controls.insert(id.clone(), tx);
            fields.control_requests.insert(id.clone(), request.clone());
        }
        live.save_checkpoint()
            .map_err(|e| format!("{source}_sdk_checkpoint: {e}"))?;
        if outbound.send(build_frame(&id, &request)).is_err() {
            live.hosted_mut().controls.remove(&id);
            return Err(format!("{source}_sdk: native transport disconnected"));
        }
    }
    match tokio::time::timeout(Duration::from_secs(timeout_secs), rx).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(format!(
            "{source}_sdk: native transport disconnected; request outcome unknown"
        )),
        Err(_) => {
            lock_live(live_mutex).hosted_mut().controls.remove(&id);
            Err(format!(
                "{source}_sdk: native control response timed out; request outcome unknown"
            ))
        }
    }
}

pub(crate) fn fail_initialize<L: HostedLive>(
    live_mutex: &Mutex<L>,
    error: String,
    publish: impl FnOnce(&mut L),
) -> String {
    let mut live = lock_live(live_mutex);
    {
        let fields = live.hosted_mut();
        *fields.error = Some(error.clone());
        *fields.error_kind = Some("transport");
        if let Some(stop) = fields.runtime_stop.as_ref() {
            stop.cancel();
        }
    }
    publish(&mut live);
    error
}

pub(crate) fn fail_write<L: HostedLive>(
    live_mutex: &Mutex<L>,
    error: &str,
    publish: impl FnOnce(&mut L),
) {
    let mut live = lock_live(live_mutex);
    {
        let fields = live.hosted_mut();
        *fields.runtime_error = Some(error.into());
        if fields.error.is_none() && fields.last_turn.is_null() {
            *fields.error = Some(error.into());
            *fields.error_kind = Some("transport");
        }
        for (_, reply) in std::mem::take(fields.controls) {
            let _ = reply.send(Err(error.into()));
        }
    }
    publish(&mut live);
}

pub(crate) struct RuntimeFinish<'a> {
    pub source: &'static str,
    pub sender: &'a Sender,
    pub end: &'a Termination,
    pub should_retire: bool,
    pub outcome: Result<(), String>,
    pub done: watch::Sender<bool>,
    pub caught_up: CatchUp,
}

pub(crate) fn finish_runtime<L: HostedLive>(
    live_mutex: &Mutex<L>,
    finish: RuntimeFinish<'_>,
    publish: impl FnOnce(&mut L),
) {
    finish.sender.closed.store(true, Ordering::Release);
    let mut live = lock_live(live_mutex);
    {
        let fields = live.hosted_mut();
        *fields.outbound = None;
        *fields.pid = None;
        *fields.runtime_stop = None;
        *fields.runtime_done = None;
        if finish.should_retire {
            *fields.host_key = None;
            *fields.ready = false;
            if let Err(error) = &finish.outcome {
                *fields.runtime_error = Some(error.clone());
                if fields.last_turn.is_null() && fields.error.is_none() {
                    *fields.last_turn = serde_json::json!({"status":"incomplete","error":error});
                    *fields.error = Some(error.clone());
                    *fields.error_kind = Some("transport");
                }
            } else if !finish.end.deliberate && (!fields.turns.is_empty() || *fields.native_running)
            {
                let error = format!(
                    "{}_sdk_disconnected: native CLI exited with unfinished work; accepted input is not replayed",
                    finish.source
                );
                *fields.runtime_error = Some(error.clone());
                if fields.last_turn.is_null() && fields.error.is_none() {
                    *fields.last_turn = serde_json::json!({"status":"incomplete","error":error});
                    *fields.error = Some(error);
                    *fields.error_kind = Some("transport");
                }
            }
            fields.turns.clear();
            *fields.native_running = false;
            fields.requests.clear();
            fields.background_tasks.clear();
        }
        if !finish.end.detached
            && !finish.end.retired
            && !finish.end.deliberate
            && let Err(error) = &finish.outcome
        {
            *fields.runtime_error = Some(error.clone());
            if fields.last_turn.is_null() && fields.error.is_none() {
                *fields.error = Some(error.clone());
                *fields.error_kind = Some("transport");
            }
        }
    }
    if finish.should_retire {
        live.clear_extra_on_retire();
    }
    {
        let fields = live.hosted_mut();
        let control_error = fields.error.clone().unwrap_or_else(|| {
            format!(
                "{}_sdk_disconnected: request outcome unknown",
                finish.source
            )
        });
        for (_, reply) in std::mem::take(fields.controls) {
            let _ = reply.send(Err(control_error.clone()));
        }
    }
    publish(&mut live);
    drop(live);
    let _ = finish.done.send(true);
    if let Some(reply) = finish.caught_up {
        let _ = reply.send(finish.outcome);
    }
}

pub(crate) async fn stop_session<L: HostedLive>(
    label: &str,
    live_mutex: &Mutex<L>,
    stop: &CancellationToken,
) -> Result<bool, String> {
    let mut done = {
        let mut live = lock_live(live_mutex);
        let fields = live.hosted_mut();
        let _ = fields.events.send(Arc::from(
            serde_json::json!({"method":"bridge/stopped"}).to_string(),
        ));
        fields.runtime_done.clone()
    };
    stop.cancel();
    if let Some(done) = done.as_mut() {
        tokio::time::timeout(Duration::from_secs(10), done.wait_for(|done| *done))
            .await
            .map_err(|_| format!("{label} SDK 停止尚未确认"))?
            .map_err(|_| format!("{label} SDK 停止确认通道已关闭"))?;
    }
    Ok(true)
}

pub(crate) trait Projection {
    const ATTACHMENT_BOUNDARY: bool = false;

    fn checkpoint(&self) -> io::Result<()>;
    fn written(&self, frame: &Value) -> io::Result<()>;
    fn write_failed(&self, error: &str);
    fn stdout(&mut self, batch: Stdout<'_>) -> Result<(), String>;
    fn stderr(&self, line: String);
    fn last_diagnostic(&self) -> String;
}

pub(crate) struct Stdout<'a> {
    receipt_times: &'a std::sync::Mutex<crate::sdk_message_time::ReceiptTimeCursor>,
    bytes: &'a [u8],
    start: u64,
    pub offset: u64,
    pub live_start: u64,
    pub live_end: u64,
    pub eof: bool,
    pub catching_up: bool,
}

enum Observation {
    OffsetOnly,
    Delta,
    Published,
}

#[derive(Clone, Copy)]
pub(crate) enum StreamStep {
    OffsetOnly,
    Delta,
    Milestone,
    Published,
}

pub(crate) struct MilestoneBatch {
    deltas: DeltaBatch,
    offset_dirty: bool,
    milestone: bool,
}

impl MilestoneBatch {
    pub fn new() -> Self {
        Self {
            deltas: DeltaBatch::new(),
            offset_dirty: false,
            milestone: false,
        }
    }

    pub fn mark_whitespace(&mut self) {
        self.offset_dirty = true;
    }

    pub fn record(&mut self, step: StreamStep) {
        match step {
            StreamStep::OffsetOnly => {
                self.offset_dirty = true;
                self.deltas.record(Observation::OffsetOnly);
            }
            StreamStep::Delta => {
                self.offset_dirty = true;
                self.deltas.record(Observation::Delta);
            }
            StreamStep::Milestone => {
                self.milestone = true;
                self.offset_dirty = true;
                self.deltas.record(Observation::Delta);
            }
            StreamStep::Published => {
                self.milestone = false;
                self.offset_dirty = false;
                self.deltas.record(Observation::Published);
            }
        }
    }

    pub fn finish<L: HostedLive>(
        &mut self,
        source: &str,
        batch: &Stdout<'_>,
        live_mutex: &Mutex<L>,
        publish: impl Fn(&mut L, bool),
    ) -> Result<(), String> {
        let milestone = std::mem::replace(&mut self.milestone, false);
        let offset_dirty = std::mem::replace(&mut self.offset_dirty, false);
        if milestone {
            let mut live = lock_live(live_mutex);
            publish(&mut live, true);
            if let Some(error) = live.hosted_mut().last_checkpoint_error.clone() {
                return Err(error);
            }
            self.deltas.record(Observation::Published);
        } else if self.deltas.due(batch) {
            let mut live = lock_live(live_mutex);
            publish(&mut live, batch.eof);
            if let Some(error) = live.hosted_mut().last_checkpoint_error.clone() {
                return Err(error);
            }
            self.deltas.record(Observation::Published);
        } else if offset_dirty {
            let mut live = lock_live(live_mutex);
            let res = if batch.eof {
                live.save_checkpoint()
            } else {
                live.save_checkpoint_throttled()
            };
            res.map_err(|e| host_error(source, e))?;
        }
        Ok(())
    }
}

pub(crate) async fn discard_idle_session<L: HostedLive>(
    source: &str,
    live_mutex: &Mutex<L>,
    stop: &CancellationToken,
    cleanup: impl FnOnce(),
) -> Result<Value, String> {
    let mut done = {
        let mut live = lock_live(live_mutex);
        let fields = live.hosted_mut();
        if !fields.turns.is_empty() || *fields.native_running {
            return Err(format!(
                "{source}_sdk: active work must be explicitly interrupted before discard"
            ));
        }
        fields.runtime_done.clone()
    };
    stop.cancel();
    if let Some(done) = done.as_mut() {
        tokio::time::timeout(Duration::from_secs(10), done.wait_for(|done| *done))
            .await
            .map_err(|_| format!("{source}_sdk: discard stop confirmation timed out"))?
            .map_err(|_| format!("{source}_sdk: discard stop channel closed"))?;
    }
    cleanup();
    Ok(serde_json::json!({"discarded":true,"native_history_preserved":true}))
}

pub(crate) fn check_settings_action<'a>(
    source: &str,
    actions: &BTreeMap<String, Value>,
    input: &'a Value,
) -> Result<(&'a str, Option<Value>), String> {
    let request_id = input["request_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{source}_sdk: settings request_id is required"))?;
    if let Some(previous) = actions.get(request_id) {
        if previous["input"] != *input {
            return Err(format!(
                "{source}_sdk: settings request_id already used with different input"
            ));
        }
        let receipt = previous.get("receipt").cloned().ok_or_else(|| {
            format!(
                "{source}_sdk: settings already attempted; native outcome may be unknown, inspect current settings before retrying"
            )
        })?;
        return Ok((request_id, Some(receipt)));
    }
    Ok((request_id, None))
}

pub(crate) fn respond_stream_request<L: HostedLive>(
    source: &str,
    live_mutex: &Mutex<L>,
    input: &Value,
    permission_result: impl FnOnce(&Value, &Value) -> Result<Value, String>,
    publish: impl FnOnce(&mut L),
) -> Result<Value, String> {
    let key = input["key"]
        .as_str()
        .ok_or_else(|| format!("{source}_sdk: response key is required"))?;
    let mut live = lock_live(live_mutex);
    let (card, sender) = {
        let fields = live.hosted_mut();
        let card = fields
            .requests
            .get(key)
            .cloned()
            .ok_or_else(|| format!("{source}_sdk_request_gone: request no longer pending"))?;
        let sender = fields
            .outbound
            .clone()
            .ok_or_else(|| format!("{source}_sdk: native transport disconnected"))?;
        (card, sender)
    };
    let result = permission_result(&card, &input["result"])?;
    sender
        .send(serde_json::json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": key, "response": result}
        }))
        .map_err(|_| format!("{source}_sdk: native transport disconnected"))?;
    {
        let fields = live.hosted_mut();
        super::projection::retire_dialog(fields.items, &card);
        fields.requests.remove(key);
    }
    publish(&mut live);
    Ok(serde_json::json!({"responded":true,"key":key}))
}

struct DeltaBatch {
    pending: bool,
    last_publish: std::time::Instant,
}

impl DeltaBatch {
    pub fn new() -> Self {
        Self {
            pending: false,
            last_publish: std::time::Instant::now(),
        }
    }

    pub fn record(&mut self, observation: Observation) {
        match observation {
            Observation::OffsetOnly => {}
            Observation::Delta => self.pending = true,
            Observation::Published => {
                // The immediate snapshot already includes every preceding delta.
                self.pending = false;
                self.last_publish = std::time::Instant::now();
            }
        }
    }

    pub fn due(&self, batch: &Stdout<'_>) -> bool {
        self.pending
            && (batch.eof
                || (batch.catching_up && batch.offset >= batch.live_start)
                || batch.offset >= batch.live_end
                || self.last_publish.elapsed() >= Duration::from_millis(100))
    }
}

impl Stdout<'_> {
    pub fn lines(&self) -> impl Iterator<Item = (u64, &[u8])> {
        let mut end = self.start;
        self.bytes
            .split_inclusive(|byte| *byte == b'\n')
            .map(move |line| {
                end += line.len() as u64;
                (end, line)
            })
    }

    pub fn received_at(&self, end: u64) -> Option<String> {
        self.receipt_times
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .received_at(end, self.live_start)
    }
}

struct StreamBuffer {
    offset: u64,
    bytes: Vec<u8>,
}

impl StreamBuffer {
    fn new(offset: u64) -> Self {
        Self {
            offset,
            bytes: Vec::new(),
        }
    }

    async fn read(&mut self, client: &Client, stream: Stream, len: u64) -> io::Result<()> {
        // A live-edge read can long-poll for 250 ms. Each nonempty stream
        // gets a chunk per iteration without waiting on its quiet peer.
        if self.offset < len {
            let chunk = client.read(stream, self.offset).await?;
            self.offset = chunk.next_offset;
            self.bytes.extend_from_slice(&chunk.bytes);
        }
        Ok(())
    }

    fn complete(&self, eof: bool) -> &[u8] {
        let end = if eof {
            self.bytes.len()
        } else {
            self.bytes
                .iter()
                .rposition(|byte| *byte == b'\n')
                .map_or(0, |position| position + 1)
        };
        &self.bytes[..end]
    }
}

pub(crate) struct Runtime<'a> {
    pub client: &'a Client,
    pub sender: &'a Sender,
    pub shutdown: &'a CancellationToken,
    pub stop: &'a CancellationToken,
    pub secrets: &'a [String],
}

#[derive(Default)]
pub(crate) struct Termination {
    pub detached: bool,
    pub deliberate: bool,
    pub retired: bool,
}

type PendingWrite<'a> = Pin<Box<dyn Future<Output = (Entry, Result<(), String>)> + Send + 'a>>;

fn host_error(source: &str, error: impl std::fmt::Display) -> String {
    format!("{source}_sdk_host: {error}")
}

fn uncertain_write(source: &str, state: &str) -> String {
    format!("{source}_sdk_write_uncertain: {state}")
}

impl Runtime<'_> {
    async fn write(&self, entry: Entry) -> (Entry, Result<(), String>) {
        let source = self.sender.source;
        let result = async {
            let receipt = match self
                .client
                .receipt(&entry.id)
                .await
                .map_err(|e| host_error(source, e))?
            {
                Some(receipt) => receipt,
                None => {
                    let mut bytes =
                        serde_json::to_vec(&entry.frame).map_err(|e| host_error(source, e))?;
                    bytes.push(b'\n');
                    self.client
                        .write(&entry.id, &bytes)
                        .await
                        .map_err(|e| host_error(source, e))?
                }
            };
            if receipt.state != "written" {
                return Err(uncertain_write(source, &receipt.state));
            }
            Ok(())
        }
        .await;
        (entry, result)
    }

    fn close_input(&self) {
        self.sender.closed.store(true, Ordering::Release);
    }

    async fn status(&self) -> Result<(Status, bool), String> {
        self.client
            .status_with_connection()
            .await
            .map_err(|e| host_error(self.sender.source, e))
    }

    pub async fn run<P: Projection>(
        &self,
        projection: &mut P,
        stdout_offset: u64,
        caught_up: &mut CatchUp,
        end: &mut Termination,
    ) -> Result<(), String> {
        let source = self.sender.source;
        let (mut status, mut online) = self.status().await?;
        let live_start = status.stdout_len;
        let receipt_times =
            std::sync::Mutex::new(crate::sdk_message_time::ReceiptTimeCursor::new(self.client));
        let mut stdout = StreamBuffer::new(stdout_offset);
        let mut stderr = StreamBuffer::new(0);
        let initial_entries = self.sender.len();
        let mut sent = 0;
        let mut pending: Option<PendingWrite<'_>> = None;
        let mut write_error = None;

        loop {
            if self.shutdown.is_cancelled() {
                end.detached = true;
                return Ok(());
            }
            if !end.deliberate && self.stop.is_cancelled() {
                end.deliberate = true;
                self.close_input();
                // Dropping the RPC future never retries a partially written
                // frame. The host can still signal the child while its pipe
                // write waits, and retains the original durable receipt.
                pending = None;
                if online
                    && !(status.exit.is_some() && status.stdout_eof && status.stderr_eof)
                    && let Err(error) = self.client.signal(9).await
                {
                    (status, online) = self.status().await?;
                    if !status.stdout_eof || !status.stderr_eof || status.exit.is_none() {
                        return Err(host_error(source, error));
                    }
                }
            }
            if !online || status.exit.is_some() {
                self.close_input();
                pending = None;
            } else if !end.deliberate
                && write_error.is_none()
                && pending.is_none()
                && let Some(entry) = self.sender.entry(sent)
            {
                // Persist the protocol association before the host can write.
                projection.checkpoint().map_err(|e| host_error(source, e))?;
                pending = Some(Box::pin(self.write(entry)));
            }

            // Offline Status requires a recorded native exit. A missing EOF
            // cannot change once its owner is gone. Drain stored complete
            // frames, and only flush an unterminated line at a recorded EOF.
            end.retired = !online;
            stdout
                .read(self.client, Stream::Stdout, status.stdout_len)
                .await
                .map_err(|e| host_error(source, e))?;
            stderr
                .read(self.client, Stream::Stderr, status.stderr_len)
                .await
                .map_err(|e| host_error(source, e))?;
            (status, online) = self.status().await?;
            end.retired |= !online;

            let eof = status.stdout_eof && stdout.offset >= status.stdout_len;
            let lines = stdout.complete(eof);
            let consumed = lines.len();
            projection.stdout(Stdout {
                receipt_times: &receipt_times,
                bytes: lines,
                start: stdout.offset - stdout.bytes.len() as u64,
                offset: stdout.offset,
                live_start,
                live_end: status.stdout_len,
                eof,
                catching_up: caught_up.is_some(),
            })?;
            stdout.bytes.drain(..consumed);

            let lines = stderr.complete(status.stderr_eof && stderr.offset >= status.stderr_len);
            let consumed = lines.len();
            for line in lines.split_inclusive(|byte| *byte == b'\n') {
                projection.stderr(redact(
                    String::from_utf8_lossy(line).trim_end().to_owned(),
                    self.secrets,
                ));
            }
            stderr.bytes.drain(..consumed);

            let more = stdout.offset < status.stdout_len || stderr.offset < status.stderr_len;
            if !more && let Some(error) = &status.output_error {
                return Err(host_error(source, error));
            }
            if !more
                && let Some(exit) = &status.exit
                && (!online || (status.stdout_eof && status.stderr_eof))
            {
                end.retired = true;
                if !online && !(status.stdout_eof && status.stderr_eof) {
                    return Err(host_error(
                        source,
                        "sdkhost disconnected before both output streams reached EOF",
                    ));
                }
                if let Some(error) = write_error {
                    return Err(error);
                }
                if !end.deliberate && !exit.success() {
                    return Err(format!(
                        "{source}_sdk_disconnected: native CLI exit code {:?}, signal {:?}; {}",
                        exit.code,
                        exit.signal,
                        projection.last_diagnostic()
                    ));
                }
                return Ok(());
            }
            let caught_stdout = if P::ATTACHMENT_BOUNDARY {
                stdout.offset >= live_start && status.exit.is_none()
            } else {
                stdout.offset >= status.stdout_len && !(status.stdout_eof && status.exit.is_some())
            };
            if online
                && !end.deliberate
                && caught_stdout
                && (sent >= initial_entries || write_error.is_some())
                && let Some(reply) = caught_up.take()
            {
                projection.checkpoint().map_err(|e| host_error(source, e))?;
                let _ = reply.send(write_error.clone().map_or(Ok(()), Err));
            }

            tokio::select! {
                biased;
                _ = self.shutdown.cancelled() => { end.detached = true; return Ok(()); }
                _ = self.stop.cancelled(), if !end.deliberate => {}
                (entry, result) = async { pending.as_mut().unwrap().await }, if pending.is_some() => {
                    pending = None;
                    match result {
                        Ok(()) => {
                            projection.written(&entry.frame).map_err(|e| host_error(source, e))?;
                            sent += 1;
                        }
                        Err(error) => {
                            self.close_input();
                            projection.write_failed(&error);
                            write_error = Some(error);
                        }
                    }
                }
                _ = tokio::task::yield_now(), if more => {}
                _ = self.sender.wake.notified(), if pending.is_none() => {}
                _ = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
        }
    }
}

pub(crate) fn retire_written_stream_request<L: HostedLive>(
    live_mutex: &Mutex<L>,
    frame: &Value,
) -> io::Result<()> {
    if frame["type"] == "control_response"
        && let Some(id) = frame["response"]["request_id"].as_str()
    {
        let mut live = lock_live(live_mutex);
        {
            let fields = live.hosted_mut();
            if let Some(card) = fields.requests.remove(id) {
                super::projection::retire_dialog(fields.items, &card);
            }
        }
        live.save_checkpoint()?;
    }
    Ok(())
}

pub(crate) fn retire_written_rpc_request<L: HostedLive>(
    live_mutex: &Mutex<L>,
    frame: &Value,
    response_type: &str,
) -> io::Result<()> {
    if frame["type"] == response_type
        && let Some(id) = frame["id"].as_str()
    {
        let mut live = lock_live(live_mutex);
        live.hosted_mut().requests.remove(id);
        live.save_checkpoint()?;
    }
    Ok(())
}

pub(crate) struct JsonLineProjection<S, L, W, O, P> {
    source: &'static str,
    parse_error: &'static str,
    check_offset_only_err: bool,
    session: Arc<S>,
    live_of: fn(&S) -> &Mutex<L>,
    on_written: W,
    observe_frame: O,
    publish_with: P,
    batch: MilestoneBatch,
}

impl<S, L, W, O, P> JsonLineProjection<S, L, W, O, P>
where
    L: HostedLive,
    W: Fn(&Arc<S>, &Value) -> io::Result<()>,
    O: FnMut(&Arc<S>, Value, u64, Option<String>) -> StreamStep,
    P: Fn(&Arc<S>, &mut L, bool),
{
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        source: &'static str,
        parse_error: &'static str,
        check_offset_only_err: bool,
        session: Arc<S>,
        live_of: fn(&S) -> &Mutex<L>,
        on_written: W,
        observe_frame: O,
        publish_with: P,
    ) -> Self {
        Self {
            source,
            parse_error,
            check_offset_only_err,
            session,
            live_of,
            on_written,
            observe_frame,
            publish_with,
            batch: MilestoneBatch::new(),
        }
    }
}

impl<S, L, W, O, P> Projection for JsonLineProjection<S, L, W, O, P>
where
    L: HostedLive,
    W: Fn(&Arc<S>, &Value) -> io::Result<()>,
    O: FnMut(&Arc<S>, Value, u64, Option<String>) -> StreamStep,
    P: Fn(&Arc<S>, &mut L, bool),
{
    fn checkpoint(&self) -> io::Result<()> {
        lock_live((self.live_of)(&self.session)).save_checkpoint()
    }

    fn written(&self, frame: &Value) -> io::Result<()> {
        (self.on_written)(&self.session, frame)
    }

    fn write_failed(&self, error: &str) {
        fail_write((self.live_of)(&self.session), error, |live| {
            (self.publish_with)(&self.session, live, true);
        });
    }

    fn stdout(&mut self, batch: Stdout<'_>) -> Result<(), String> {
        let live_mutex = (self.live_of)(&self.session);
        for (next, line) in batch.lines() {
            if line.iter().all(u8::is_ascii_whitespace) {
                *lock_live(live_mutex).hosted_mut().stdout_offset = next;
                self.batch.mark_whitespace();
                continue;
            }
            let frame: Value =
                serde_json::from_slice(line).map_err(|_| self.parse_error.to_owned())?;
            let step = (self.observe_frame)(&self.session, frame, next, batch.received_at(next));
            self.batch.record(step);
            let check_err = matches!(step, StreamStep::Published)
                || (self.check_offset_only_err && matches!(step, StreamStep::OffsetOnly));
            if check_err
                && let Some(error) = lock_live(live_mutex)
                    .hosted_mut()
                    .last_checkpoint_error
                    .clone()
            {
                return Err(error);
            }
        }
        self.batch
            .finish(self.source, &batch, live_mutex, |live, force| {
                (self.publish_with)(&self.session, live, force);
            })
    }

    fn stderr(&self, line: String) {
        lock_live((self.live_of)(&self.session))
            .hosted_mut()
            .stderr
            .push(line);
    }

    fn last_diagnostic(&self) -> String {
        lock_live((self.live_of)(&self.session))
            .hosted_mut()
            .stderr
            .last()
    }
}

pub(crate) async fn prepare_hosted_client<L: HostedLive>(
    session_ref: HostedSessionRef<'_>,
    live_mutex: &Mutex<L>,
) -> Result<(PathBuf, PathBuf, Option<Client>), String> {
    let checkpoint = adapter_checkpoint_path(
        session_ref.state_dir,
        session_ref.source,
        session_ref.uid,
        session_ref.sid,
    )?;
    ensure_checkpoint_loaded(
        live_mutex,
        &checkpoint,
        session_ref.source,
        MissingCheckpoint::SetPath,
    )?;
    let directory = session_ref.state_dir.unwrap().join("sdkhost");
    let existing_key = lock_live(live_mutex).hosted_mut().host_key.clone();
    let attached = match &existing_key {
        Some(key) => {
            let client = super::host::attach_after_boot(&directory, key)
                .await
                .map_err(|e| host_error(session_ref.source, e))?;
            if client.is_none() {
                retire_stale_preboot_host(live_mutex, &directory, key, session_ref.source)?;
            }
            client
        }
        None => None,
    };
    Ok((checkpoint, directory, attached))
}

pub(crate) enum RetirePolicy {
    RetiredOrDeliberate,
    DrainedExit,
}

pub(crate) enum SpawnOutcome {
    Attached {
        status: Status,
        stop: CancellationToken,
    },
    RetryLaunch,
    Disconnected,
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn spawn_hosted_runtime<S, L, P>(
    source: &'static str,
    client: Client,
    checkpoint: &Path,
    frame_id: fn(&Value) -> Option<String>,
    allow_launch: bool,
    session: &Arc<S>,
    live_of: fn(&S) -> &Mutex<L>,
    session_stop: &CancellationToken,
    shutdown: CancellationToken,
    profile: &crate::lifecycle::launcher::CliProfile,
    retire_policy: RetirePolicy,
    before_run: impl FnOnce(&Arc<S>) -> Result<(), String> + Send + 'static,
    mut projection: P,
    publish_on_finish: impl FnOnce(&Arc<S>, &mut L) + Send + 'static,
) -> Result<SpawnOutcome, String>
where
    S: Send + Sync + 'static,
    L: HostedLive + Send + 'static,
    P: Projection + Send + 'static,
{
    let client = Arc::new(client);
    let status = client.status().await.map_err(|e| host_error(source, e))?;
    let key = lock_live(live_of(session))
        .hosted_mut()
        .host_key
        .clone()
        .unwrap();
    let sender = open_outbox_sender(checkpoint, &key, source, frame_id)?;
    let stop = session_stop.child_token();
    let (done, done_rx) = watch::channel(false);
    {
        let mut live = lock_live(live_of(session));
        let fields = live.hosted_mut();
        *fields.outbound = Some(sender.clone());
        *fields.pid = Some(status.pid);
        *fields.runtime_stop = Some(stop.clone());
        *fields.runtime_done = Some(done_rx);
    }
    let (caught_up, wait_catchup) = oneshot::channel();
    let session_task = session.clone();
    let stop_task = stop.clone();
    let secrets = super::diagnostic_secrets(profile);
    tokio::spawn(async move {
        let mut caught_up = Some(caught_up);
        let mut end = Termination::default();
        let outcome = async {
            before_run(&session_task)?;
            let stdout_offset = *lock_live(live_of(&session_task)).hosted_mut().stdout_offset;
            Runtime {
                client: &client,
                sender: &sender,
                shutdown: &shutdown,
                stop: &stop_task,
                secrets: &secrets,
            }
            .run(&mut projection, stdout_offset, &mut caught_up, &mut end)
            .await
        }
        .await;
        let should_retire = match retire_policy {
            RetirePolicy::RetiredOrDeliberate => !end.detached && (end.retired || end.deliberate),
            RetirePolicy::DrainedExit => {
                let exited = client
                    .status()
                    .await
                    .ok()
                    .is_some_and(|s| s.exit.is_some() && s.stdout_eof && s.stderr_eof);
                !end.detached && end.retired && exited
            }
        };
        finish_runtime(
            live_of(&session_task),
            RuntimeFinish {
                source,
                sender: &sender,
                end: &end,
                should_retire,
                outcome,
                done,
                caught_up,
            },
            |live| publish_on_finish(&session_task, live),
        );
    });
    wait_catchup.await.map_err(|e| host_error(source, e))??;
    let (disconnected, key_cleared) = {
        let mut live = lock_live(live_of(session));
        let fields = live.hosted_mut();
        (fields.outbound.is_none(), fields.host_key.is_none())
    };
    if disconnected {
        return Ok(if allow_launch && key_cleared {
            SpawnOutcome::RetryLaunch
        } else {
            SpawnOutcome::Disconnected
        });
    }
    Ok(SpawnOutcome::Attached { status, stop })
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn probe_unattached_models<S, F, Fut>(
    sdk: &'static str,
    refresh: bool,
    target: &Value,
    profile: &crate::lifecycle::launcher::CliProfile,
    capabilities: Value,
    cached_models: impl FnOnce() -> Option<Value>,
    check_home: impl FnOnce() -> Result<(), String>,
    build_probe: impl FnOnce(String, PathBuf) -> Arc<S>,
    ensure_and_read: F,
    cancel: impl FnOnce(&S),
) -> Result<Value, String>
where
    F: FnOnce(Arc<S>) -> Fut,
    Fut: Future<Output = Result<Value, String>>,
{
    if !refresh && let Some(models) = cached_models() {
        return Ok(serde_json::json!({"models": models, "capabilities": capabilities}));
    }
    check_home()?;
    let cwd = super::probe_models_cwd(target, profile)?;
    let sid = super::uuid_v4().map_err(|_| format!("{sdk}_sdk: random identity unavailable"))?;
    let session = build_probe(sid, cwd);
    let result = ensure_and_read(session.clone())
        .await
        .map(|models| serde_json::json!({"models": models, "capabilities": capabilities}));
    cancel(&session);
    result
}

pub(crate) fn find_cached_models<'a, S: 'a>(
    sessions: impl IntoIterator<Item = &'a Arc<S>>,
    read_models: impl Fn(&S) -> Value,
) -> Option<Value> {
    sessions.into_iter().find_map(|s| {
        let models = read_models(s);
        models
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
            .then_some(models)
    })
}

pub(crate) fn loaded_session_uids<'a, S: 'a, L: HostedLive>(
    sessions: impl IntoIterator<Item = &'a Arc<S>>,
    live_of: fn(&S) -> &Mutex<L>,
    uid_of: impl Fn(&S) -> String,
) -> Vec<String> {
    sessions
        .into_iter()
        .filter(|session| {
            let mut live = lock_live(live_of(session));
            let fields = live.hosted_mut();
            *fields.ready && fields.outbound.is_some()
        })
        .map(|session| uid_of(session))
        .collect()
}

pub(crate) fn subscribe_session<S, L: HostedLive>(
    source: &str,
    session: Option<Arc<S>>,
    live_of: fn(&S) -> &Mutex<L>,
    snapshot_of: impl FnOnce(&S, &L) -> Value,
) -> Result<
    (
        Value,
        tokio::sync::broadcast::Receiver<crate::sdk_frames::Frame>,
    ),
    String,
> {
    let session = session.ok_or_else(|| format!("{source}_sdk: session not open"))?;
    let mut live = lock_live(live_of(&session));
    {
        let fields = live.hosted_mut();
        if !*fields.ready || fields.outbound.is_none() {
            return Err(format!(
                "{source}_sdk: native runtime is not ready; reopen this session"
            ));
        }
    }
    let rx = live.hosted().1.subscribe();
    Ok((snapshot_of(&session, &live), rx))
}

pub(crate) async fn checkpoint_owners_for(
    state_dir: Option<&Path>,
    proc_root: &Path,
    source: &'static str,
    identities: &[(String, String)],
) -> Vec<(String, process_links::Process)> {
    let Some(state) = state_dir else {
        return Vec::new();
    };
    crate::native_sdk::resources::checkpoint_owners(proc_root, state, source, identities).await
}

pub(crate) fn remove_session_if_same<S>(
    sessions: &mut BTreeMap<String, Arc<S>>,
    uid: &str,
    session: &Arc<S>,
) {
    if sessions
        .get(uid)
        .is_some_and(|current| Arc::ptr_eq(current, session))
    {
        sessions.remove(uid);
    }
}

pub(crate) async fn stop_registered_session<S, L: HostedLive>(
    label: &str,
    get: impl FnOnce() -> Option<Arc<S>>,
    remove: impl FnOnce(&Arc<S>),
    live_of: fn(&S) -> &Mutex<L>,
    stop_of: fn(&S) -> &CancellationToken,
) -> Result<bool, String> {
    let Some(session) = get() else {
        return Ok(false);
    };
    stop_session(label, live_of(&session), stop_of(&session)).await?;
    remove(&session);
    Ok(true)
}

pub(crate) fn discard_released_creation<S>(
    source: &str,
    sessions: &BTreeMap<String, Arc<S>>,
    creates: &mut BTreeMap<String, (Value, Value)>,
    uid: &str,
) -> Result<Value, String> {
    if sessions.contains_key(uid) {
        return Err(format!(
            "{source}_sdk_session_busy: SDK 运行时尚未释放，请先停止会话"
        ));
    }
    creates.retain(|_, (_, receipt)| receipt["uid"] != uid);
    Ok(serde_json::json!({"discarded":true,"native_history_preserved":true}))
}

pub(crate) fn empty_project_creation_path(
    root: &Path,
    source: &str,
    uid: &str,
    sid: &str,
    cwd: &Path,
    project_key: impl FnOnce(&Path) -> String,
) -> Option<PathBuf> {
    if cwd.canonicalize().ok()?.as_path() != cwd {
        return None;
    }
    let path = root.join(project_key(cwd)).join(format!("{sid}.jsonl"));
    (crate::sessions::uid_for(source, &path) == uid
        && std::fs::symlink_metadata(&path)
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound))
    .then_some(path)
}

pub(crate) fn parse_select_identity<'a>(
    sdk: &str,
    target: &'a Value,
) -> Result<(&'a str, &'a str, PathBuf), String> {
    let uid = target["uid"]
        .as_str()
        .ok_or_else(|| format!("{sdk}: uid is required"))?;
    let sid = target["session_id"]
        .as_str()
        .ok_or_else(|| format!("{sdk}: resolved session_id is required"))?;
    let cwd = PathBuf::from(
        target["cwd"]
            .as_str()
            .ok_or_else(|| format!("{sdk}: resolved cwd is required"))?,
    );
    Ok((uid, sid, cwd))
}

pub(crate) fn observed_model_from_target(target: &Value) -> Option<String> {
    target["observed_model"]
        .as_str()
        .filter(|model| !model.is_empty() && *model != "<synthetic>")
        .map(str::to_owned)
}

pub(crate) fn resolve_select_transcript(
    root: &Path,
    source: &str,
    target: &Value,
    uid: &str,
    sid: &str,
    legacy: Option<PathBuf>,
    empty_creation: impl FnOnce() -> Option<PathBuf>,
) -> Result<(PathBuf, Value), String> {
    if target["sdk_pending"] == true {
        let path = super::resolve_project_transcript(root, source, uid, sid, legacy)
            .or_else(|err| empty_creation().ok_or(err))?;
        let seed = if !path.is_file() {
            serde_json::json!({
                "model": target["sdk_model"],
                "effort": target["sdk_effort"],
            })
        } else {
            Value::Null
        };
        Ok((path, seed))
    } else {
        Ok((
            super::resolve_project_transcript(root, source, uid, sid, legacy)?,
            Value::Null,
        ))
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn register_created_session<S>(
    source: &str,
    sdk: &str,
    root: &Path,
    sessions: &mut BTreeMap<String, Arc<S>>,
    creates: &mut BTreeMap<String, (Value, Value)>,
    target: &Value,
    input: &Value,
    project_key: impl FnOnce(&Path) -> String,
    build_session: impl FnOnce(String, String, PathBuf, PathBuf) -> Arc<S>,
    receipt_of: impl FnOnce(&S) -> Value,
) -> Result<Value, String> {
    let (request, identity, cached) = super::check_create_request(creates, target, input, sdk)?;
    if let Some(receipt) = cached {
        return Ok(receipt);
    }
    let cwd = super::canonical_create_cwd(target, sdk)?;
    let sid = super::uuid_v4().map_err(|_| format!("{sdk}: random identity unavailable"))?;
    let path = root.join(project_key(&cwd)).join(format!("{sid}.jsonl"));
    let uid = crate::sessions::uid_for(source, &path);
    let session = build_session(uid.clone(), sid.clone(), cwd.clone(), path);
    let mut receipt = receipt_of(&session);
    receipt["session"] = super::pending_session_value(&uid, source, &sid, &cwd, &input["model"]);
    sessions.insert(uid, session);
    creates.insert(request.into(), (identity, receipt.clone()));
    Ok(receipt)
}

pub(crate) fn own_session_pids<'a, S: 'a, L: HostedLive>(
    sessions: impl IntoIterator<Item = &'a Arc<S>>,
    live_of: fn(&S) -> &Mutex<L>,
) -> std::collections::BTreeSet<u32> {
    sessions
        .into_iter()
        .filter_map(|session| *lock_live(live_of(session)).hosted_mut().pid)
        .collect()
}
