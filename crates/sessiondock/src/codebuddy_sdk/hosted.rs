//! Restartable stream transport. Only this adapter interprets CodeBuddy frames.
use super::*;
use crate::sdk_common::diagnostic_secrets;
use crate::sdk_common::hosted::{
    HostedSessionRef, MissingCheckpoint, Projection, Runtime, RuntimeFinish, Stdout, Termination,
    adapter_checkpoint_path, ensure_checkpoint_loaded, fail_write, finish_runtime,
    open_outbox_sender, reattach_session, recover_session, wait_pending_initialize,
};
use crate::sdk_common::outbox::Sender;
use crate::sdk_common::projection::{retire_dialog, stream_frame_id};
use sdkhost_client::Client;
use tokio::sync::oneshot;

fn error(error: impl std::fmt::Display) -> String {
    format!("codebuddy_sdk_host: {error}")
}

impl Bridge {
    fn session_ref<'a>(&'a self, session: &'a Session) -> HostedSessionRef<'a> {
        HostedSessionRef {
            state_dir: self.state_dir.as_deref(),
            source: "codebuddy",
            uid: &session.uid,
            sid: &session.sid,
        }
    }

    pub(super) async fn reattach_hosted(
        self: &Arc<Self>,
        session: &Arc<Session>,
    ) -> Result<Value, String> {
        reattach_session(self.session_ref(session), &session.live, || {
            self.attach_hosted(session, false)
        })
        .await
    }

    pub(super) async fn recover_hosted(
        self: &Arc<Self>,
        session: &Arc<Session>,
        input: &Value,
    ) -> Result<Value, String> {
        recover_session(
            self.session_ref(session),
            &session.live,
            input,
            |entry, receipt| {
                entry.frame["type"] == "user" && entry.frame["uuid"] == receipt["message_id"]
            },
            |live| session.publish(live),
            || self.attach_hosted(session, false),
        )
        .await
    }

    pub(super) async fn ensure_hosted(
        self: &Arc<Self>,
        session: &Arc<Session>,
    ) -> Result<(), String> {
        self.attach_hosted(session, true).await
    }

    async fn attach_hosted(
        self: &Arc<Self>,
        session: &Arc<Session>,
        allow_launch: bool,
    ) -> Result<(), String> {
        if lock(&session.live).outbound.is_some() {
            return Ok(());
        }
        self.native_home()?;
        let checkpoint = adapter_checkpoint_path(
            self.state_dir.as_deref(),
            "codebuddy",
            &session.uid,
            &session.sid,
        )?;
        ensure_checkpoint_loaded(
            &session.live,
            &checkpoint,
            "codebuddy",
            MissingCheckpoint::SetPath,
        )?;
        let directory = self.state_dir.as_ref().unwrap().join("sdkhost");
        let existing_key = lock(&session.live).host_key.clone();
        let attached = match &existing_key {
            Some(key) => Some(Client::attach(&directory, key).await.map_err(error)?),
            None => None,
        };
        let resumed = attached.is_some();
        let client = if let Some(client) = attached {
            client
        } else {
            if !allow_launch {
                return Ok(());
            }
            self.check_conflict(session).await?;
            let key = format!("codebuddy-{}", uuid()?);
            {
                let mut live = lock(&session.live);
                live.retire_transport_error();
                live.host_key = Some(key.clone());
                live.stdout_offset = 0;
                live.ready = false;
                live.parent_initialized = Some(false);
                live.state_observed = false;
                live.native_running = false;
                live.replaying = session.path.is_file() || session.fork_source.is_some();
                live.background_tasks.clear();
                live.streaming_blocks.clear();
                live.control_requests.clear();
                live.save_checkpoint().map_err(error)?;
            }
            let mut command = crate::sdk_common::host::command(&self.profile);
            command.args([
                "--input-format=stream-json",
                "--output-format=stream-json",
                "--verbose",
                "--include-partial-messages",
                "--replay-user-messages",
            ]);
            if session.path.is_file() {
                command.arg("--resume").arg(&session.sid);
            } else if let Some(source) = &session.fork_source {
                command
                    .arg("--resume")
                    .arg(source)
                    .arg("--fork-session")
                    .arg("--session-id")
                    .arg(&session.sid);
            } else {
                command.arg("--session-id").arg(&session.sid);
            }
            {
                let live = lock(&session.live);
                if let Some(model) = &live.model {
                    command.arg("--model").arg(model);
                }
                if let Some(effort) = &live.effort {
                    command.arg("--effort").arg(effort);
                }
            }
            command.current_dir(&session.cwd);
            Client::launch_or_attach(&directory, &key, &command)
                .await
                .map_err(error)?
        };
        let client = Arc::new(client);
        let status = client.status().await.map_err(error)?;
        let key = lock(&session.live).host_key.clone().unwrap();
        let sender = open_outbox_sender(&checkpoint, &key, "codebuddy", stream_frame_id)?;
        let stop = session.stop.child_token();
        let (done, done_rx) = watch::channel(false);
        {
            let mut live = lock(&session.live);
            live.outbound = Some(sender.clone());
            live.pid = Some(status.pid);
            live.runtime_stop = Some(stop.clone());
            live.runtime_done = Some(done_rx);
        }
        let (caught_up, wait_catchup) = oneshot::channel();
        tokio::spawn(run(
            client,
            session.clone(),
            sender,
            self.shutdown.clone(),
            stop.clone(),
            done,
            caught_up,
            diagnostic_secrets(&self.profile),
        ));
        wait_catchup.await.map_err(error)??;
        if lock(&session.live).outbound.is_none() {
            if allow_launch && lock(&session.live).host_key.is_none() {
                return Box::pin(self.attach_hosted(session, true)).await;
            }
            return Ok(());
        }
        if resumed {
            {
                let mut live = lock(&session.live);
                if live.ready {
                    if status.exit.is_none()
                        && !stop.is_cancelled()
                        && live.replaying
                        && live.turns.is_empty()
                        && !live.native_running
                        && live.error_kind == Some("transport")
                        && live.runtime_error.is_none()
                    {
                        live.retire_transport_error();
                        live.save_checkpoint().map_err(error)?;
                    }
                    return Ok(());
                }
            }
            if wait_pending_initialize("codebuddy", &session.live, |r| r["subtype"] == "initialize")
                .await?
            {
                return Ok(());
            }
        }
        self.initialize_session(session).await
    }
}

impl Live {
    fn retire_transport_error(&mut self) {
        let runtime_error = self.runtime_error.take();
        let error = if self.error_kind == Some("transport") {
            self.error_kind = None;
            self.error.take()
        } else {
            None
        };
        if self.last_turn.is_null()
            && !self.accepted.is_empty()
            && let Some(error) = error.or(runtime_error)
        {
            self.last_turn = json!({"status":"incomplete","error":error});
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run(
    client: Arc<Client>,
    session: Arc<Session>,
    sender: Sender,
    shutdown: CancellationToken,
    stop: CancellationToken,
    done: watch::Sender<bool>,
    caught_up: oneshot::Sender<Result<(), String>>,
    secrets: Vec<String>,
) {
    let mut caught_up = Some(caught_up);
    let mut end = Termination::default();
    let outcome = async {
        protocol::restore_initial_requests(&session);
        if let Some(error) = lock(&session.live).last_checkpoint_error.clone() {
            return Err(error);
        }
        let stdout_offset = lock(&session.live).stdout_offset;
        Runtime {
            client: &client,
            sender: &sender,
            shutdown: &shutdown,
            stop: &stop,
            secrets: &secrets,
        }
        .run(
            &mut SessionProjection {
                session: &session,
                pending_projection: false,
                last_publish: std::time::Instant::now(),
            },
            stdout_offset,
            &mut caught_up,
            &mut end,
        )
        .await
    }
    .await;
    let should_retire = !end.detached && (end.retired || end.deliberate);
    finish_runtime(
        &session.live,
        RuntimeFinish {
            source: "codebuddy",
            sender: &sender,
            end: &end,
            should_retire,
            outcome,
            done,
            caught_up,
        },
        |live| session.publish(live),
    );
}

struct SessionProjection<'a> {
    session: &'a Session,
    pending_projection: bool,
    last_publish: std::time::Instant,
}

impl Projection for SessionProjection<'_> {
    const ATTACHMENT_BOUNDARY: bool = true;

    fn checkpoint(&self) -> io::Result<()> {
        lock(&self.session.live).save_checkpoint()
    }

    fn written(&self, frame: &Value) -> io::Result<()> {
        if frame["type"] == "control_response"
            && let Some(id) = frame["response"]["request_id"].as_str()
        {
            let mut live = lock(&self.session.live);
            if let Some(card) = live.requests.remove(id) {
                retire_dialog(&mut live.items, &card);
            }
            live.save_checkpoint()?;
        }
        Ok(())
    }

    fn write_failed(&self, error: &str) {
        fail_write(&self.session.live, error, |live| self.session.publish(live));
    }

    fn stdout(&mut self, batch: Stdout<'_>) -> Result<(), String> {
        let session = self.session;
        let mut offset_dirty = false;
        for (next, line) in batch.lines() {
            if line.iter().all(u8::is_ascii_whitespace) {
                lock(&session.live).stdout_offset = next;
                offset_dirty = true;
                continue;
            }
            let frame: Value = serde_json::from_slice(line)
                .map_err(|_| "codebuddy_sdk: invalid native stream-json output")?;
            match protocol::observe_at(session, frame, Some(next), || batch.received_at(next)) {
                protocol::Observation::OffsetOnly => offset_dirty = true,
                protocol::Observation::Projected => {
                    offset_dirty = true;
                    self.pending_projection = true;
                }
                protocol::Observation::Published => {
                    offset_dirty = false;
                    self.pending_projection = false;
                    self.last_publish = std::time::Instant::now();
                }
            }
            if let Some(error) = lock(&session.live).last_checkpoint_error.clone() {
                return Err(error);
            }
        }
        if self.pending_projection
            && batch.offset >= batch.live_start
            && (batch.catching_up
                || batch.offset >= batch.live_end
                || self.last_publish.elapsed() >= Duration::from_millis(100))
        {
            let mut live = lock(&session.live);
            session.publish_throttled(&mut live);
            if let Some(error) = &live.last_checkpoint_error {
                return Err(error.clone());
            }
            self.pending_projection = false;
            self.last_publish = std::time::Instant::now();
        } else if offset_dirty {
            lock(&session.live)
                .save_checkpoint_throttled()
                .map_err(error)?;
        }
        Ok(())
    }

    fn stderr(&self, line: String) {
        lock(&self.session.live).stderr.push(line);
    }

    fn last_diagnostic(&self) -> String {
        lock(&self.session.live).stderr.last()
    }
}
