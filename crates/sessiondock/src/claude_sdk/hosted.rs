//! Restartable stream transport. Only this adapter interprets Claude frames.
use super::*;
use crate::sdk_common::diagnostic_secrets;
use crate::sdk_common::hosted::{
    HostedSessionRef, MilestoneBatch, MissingCheckpoint, Projection, Runtime, RuntimeFinish,
    Stdout, StreamStep, Termination, adapter_checkpoint_path, ensure_checkpoint_loaded, fail_write,
    finish_runtime, open_outbox_sender, reattach_session, recover_session, wait_pending_initialize,
};
use crate::sdk_common::outbox::Sender;
use crate::sdk_common::projection::{retire_dialog, stream_frame_id};
use sdkhost_client::Client;
use tokio::sync::oneshot;

fn error(error: impl std::fmt::Display) -> String {
    format!("claude_sdk_host: {error}")
}

impl Bridge {
    fn session_ref<'a>(&'a self, session: &'a Session) -> HostedSessionRef<'a> {
        HostedSessionRef {
            state_dir: self.state_dir.as_deref(),
            source: "claude",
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
            "claude",
            &session.uid,
            &session.sid,
        )?;
        ensure_checkpoint_loaded(
            &session.live,
            &checkpoint,
            "claude",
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
            let key = format!("claude-{}", uuid()?);
            {
                let mut live = lock(&session.live);
                live.host_key = Some(key.clone());
                live.stdout_offset = 0;
                live.ready = false;
                live.state_observed = false;
                live.native_running = false;
                // Reopening the channel must not erase the previous turn's
                // failure. The next explicit turn clears its own error state.
                live.background_tasks.clear();
                live.background_level_seen = false;
                live.background_starts.clear();
                live.streaming_blocks.clear();
                live.streaming_rows.clear();
                live.control_requests.clear();
                live.save_checkpoint().map_err(error)?;
            }
            let mut command = crate::sdk_common::host::command(&self.profile);
            command.args([
                "--print",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
                "--replay-user-messages",
                "--permission-prompt-tool=stdio",
            ]);
            if session.path.is_file() {
                command.arg(format!("--resume={}", session.path.display()));
            } else if let Some((source, at)) = &session.fork {
                command
                    .arg(format!("--resume={}", source.display()))
                    .arg("--fork-session")
                    .arg(format!("--session-id={}", session.sid))
                    .arg(format!("--resume-session-at={at}"));
            } else {
                command.arg(format!("--session-id={}", session.sid));
            }
            {
                let live = lock(&session.live);
                if let Some(model) = &live.model {
                    command.arg(format!("--model={model}"));
                }
                if let Some(effort) = &live.effort {
                    command.arg(format!("--effort={effort}"));
                }
            }
            command
                .env("CLAUDE_CONFIG_DIR", self.native_home()?)
                .env("CLAUDE_CODE_SDK_READS_SESSION_STATE", "1")
                .current_dir(&session.cwd);
            Client::launch_or_attach(&directory, &key, &command)
                .await
                .map_err(error)?
        };
        let client = Arc::new(client);
        let status = client.status().await.map_err(error)?;
        let key = lock(&session.live).host_key.clone().unwrap();
        let sender = open_outbox_sender(&checkpoint, &key, "claude", stream_frame_id)?;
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
            stop,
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
        if resumed
            && wait_pending_initialize("claude", &session.live, |r| r["subtype"] == "initialize")
                .await?
        {
            return Ok(());
        }
        self.initialize_session(session).await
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
                batch: MilestoneBatch::new(),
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
            source: "claude",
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
    session: &'a Arc<Session>,
    batch: MilestoneBatch,
}

impl Projection for SessionProjection<'_> {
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
        for (next, line) in batch.lines() {
            if line.iter().all(u8::is_ascii_whitespace) {
                lock(&session.live).stdout_offset = next;
                self.batch.mark_whitespace();
                continue;
            }
            let frame: Value = serde_json::from_slice(line)
                .map_err(|_| "claude_sdk: invalid native stream-json output")?;
            let refresh = frame["type"] == "result"
                || (frame["type"] == "system" && frame["subtype"] == "compact_boundary");
            let step = protocol::observe_at(session, frame, Some(next), batch.received_at(next));
            self.batch.record(step);
            if refresh {
                session.schedule_usage();
            }
            if matches!(step, StreamStep::OffsetOnly | StreamStep::Published)
                && let Some(error) = lock(&session.live).last_checkpoint_error.clone()
            {
                return Err(error);
            }
        }
        self.batch
            .finish("claude", &batch, &session.live, |live, force| {
                session.publish_with(live, force);
            })
    }

    fn stderr(&self, line: String) {
        lock(&self.session.live).stderr.push(line);
    }

    fn last_diagnostic(&self) -> String {
        lock(&self.session.live).stderr.last()
    }
}
