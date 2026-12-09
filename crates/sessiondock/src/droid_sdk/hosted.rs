//! Restartable stream transport. Only this adapter interprets Droid frames.
use super::*;
use crate::sdk_common::diagnostic_secrets;
use crate::sdk_common::hosted::{
    HostedSessionRef, MilestoneBatch, MissingCheckpoint, Projection, Runtime, RuntimeFinish,
    Stdout, StreamStep, Termination, adapter_checkpoint_path, ensure_checkpoint_loaded, fail_write,
    finish_runtime, open_outbox_sender, reattach_session, recover_session, wait_pending_initialize,
};
use crate::sdk_common::outbox::Sender;
use sdkhost_client::Client;

fn frame_id(frame: &Value) -> Option<String> {
    frame["id"]
        .as_str()
        .map(|id| format!("{}:{id}", frame["type"].as_str().unwrap_or("frame")))
}

fn error(error: impl std::fmt::Display) -> String {
    format!("droid_sdk_host: {error}")
}

impl Bridge {
    fn session_ref<'a>(&'a self, session: &'a Session) -> HostedSessionRef<'a> {
        HostedSessionRef {
            state_dir: self.state_dir.as_deref(),
            source: "droid",
            uid: &session.uid,
            sid: &session.sid,
        }
    }

    pub(super) fn checkpoint_path(&self, session: &Session) -> Result<PathBuf, String> {
        adapter_checkpoint_path(
            self.state_dir.as_deref(),
            "droid",
            &session.uid,
            &session.sid,
        )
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
        let receipt = recover_session(
            self.session_ref(session),
            &session.live,
            input,
            |entry, receipt| {
                entry.frame["method"] == "droid.add_user_message"
                    && entry.frame["params"]["messageId"] == receipt["message_id"]
            },
            |live| session.publish(live),
            || self.attach_hosted(session, false),
        )
        .await?;
        let id = input["request_id"].as_str().unwrap_or_default();
        let receipt = lock(&session.live)
            .accepted
            .get(id)
            .cloned()
            .unwrap_or(receipt);
        if receipt["native_accepted"] != true {
            return Err(
                "droid_sdk_write_uncertain: native admission not confirmed; input not replayed"
                    .into(),
            );
        }
        Ok(receipt)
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
        let checkpoint = self.checkpoint_path(session)?;
        ensure_checkpoint_loaded(
            &session.live,
            &checkpoint,
            "droid",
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
            let mut live = lock(&session.live);
            if !live.state_observed {
                // Older projections stored the last native state without using
                // it for running, and did not recognise Execute completion.
                if live.ready {
                    let status = live.status.clone();
                    protocol::working_state(&mut live, &status);
                    live.restore_background_completions(&session.sid, &session.path);
                }
                live.state_observed = true;
            }
            client
        } else {
            if !allow_launch {
                return Ok(());
            }
            self.check_conflict(session).await?;
            let key = format!("droid-{}", uuid()?);
            {
                let mut live = lock(&session.live);
                live.host_key = Some(key.clone());
                live.stdout_offset = 0;
                live.ready = false;
                live.state_observed = true;
                live.status = Value::Null;
                live.native_running = false;
                live.replaying = session.path.is_file();
                // Reopening the channel must not erase the previous turn's
                // failure. The next explicit turn clears its own error state.
                live.background_tasks.clear();
                live.streaming_blocks.clear();
                live.streaming_rows.clear();
                live.control_requests.clear();
                live.save_checkpoint().map_err(error)?;
            }
            let mut command = crate::sdk_common::host::command(&self.profile);
            command.args([
                "exec",
                "--input-format",
                "stream-jsonrpc",
                "--output-format",
                "stream-jsonrpc",
            ]);
            command.current_dir(&session.cwd);
            Client::launch_or_attach(&directory, &key, &command)
                .await
                .map_err(error)?
        };
        let client = Arc::new(client);
        let status = client.status().await.map_err(error)?;
        let key = lock(&session.live).host_key.clone().unwrap();
        let sender = open_outbox_sender(&checkpoint, &key, "droid", frame_id)?;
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
            && wait_pending_initialize("droid", &session.live, |r| {
                matches!(
                    r["method"].as_str(),
                    Some("droid.initialize_session" | "droid.load_session" | "droid.list_models")
                )
            })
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
    // Retain the local ownership fix: only release a drained, exited host.
    let exited = client
        .status()
        .await
        .ok()
        .is_some_and(|s| s.exit.is_some() && s.stdout_eof && s.stderr_eof);
    let should_retire = !end.detached && end.retired && exited;
    finish_runtime(
        &session.live,
        RuntimeFinish {
            source: "droid",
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
    batch: MilestoneBatch,
}

impl Projection for SessionProjection<'_> {
    fn checkpoint(&self) -> io::Result<()> {
        lock(&self.session.live).save_checkpoint()
    }

    fn written(&self, frame: &Value) -> io::Result<()> {
        if frame["type"] == "response"
            && let Some(id) = frame["id"].as_str()
        {
            let mut live = lock(&self.session.live);
            live.requests.remove(id);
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
                .map_err(|_| "droid_sdk: invalid native JSON-RPC output")?;
            let observation =
                protocol::observe_at(session, frame, Some(next), batch.received_at(next));
            let step = match observation {
                protocol::Observation::OffsetOnly => StreamStep::OffsetOnly,
                protocol::Observation::Delta => StreamStep::Delta,
                protocol::Observation::Milestone => StreamStep::Milestone,
                protocol::Observation::Published => StreamStep::Published,
            };
            self.batch.record(step);
            if matches!(observation, protocol::Observation::Published)
                && let Some(error) = lock(&session.live).last_checkpoint_error.clone()
            {
                return Err(error);
            }
        }
        self.batch
            .finish("droid", &batch, &session.live, |live, force| {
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
