//! Restartable sdkhost stream transport for `omp --mode rpc`.
use super::*;
use crate::sdk_common::diagnostic_secrets;
use crate::sdk_common::hosted::{
    HostedSessionRef, MilestoneBatch, MissingCheckpoint, Projection, Runtime, RuntimeFinish,
    Stdout, StreamStep, Termination, adapter_checkpoint_path, ensure_checkpoint_loaded, fail_write,
    finish_runtime, open_outbox_sender, reattach_session, recover_session,
};
use crate::sdk_common::outbox::Sender;
use sdkhost_client::Client;

fn frame_id(frame: &Value) -> Option<String> {
    frame["id"]
        .as_str()
        .map(|id| format!("{}:{id}", frame["type"].as_str().unwrap_or("frame")))
}

fn error(error: impl std::fmt::Display) -> String {
    format!("omp_sdk_host: {error}")
}

impl Bridge {
    pub(super) fn checkpoint_path(&self, session: &Session) -> Result<PathBuf, String> {
        let uid = session.current_uid();
        adapter_checkpoint_path(self.state_dir.as_deref(), "omp", &uid, &session.sid)
    }

    pub(super) async fn reattach_hosted(
        self: &Arc<Self>,
        session: &Arc<Session>,
    ) -> Result<Value, String> {
        let uid = session.current_uid();
        reattach_session(
            HostedSessionRef {
                state_dir: self.state_dir.as_deref(),
                source: "omp",
                uid: &uid,
                sid: &session.sid,
            },
            &session.live,
            || self.attach_hosted(session, false),
        )
        .await
    }

    pub(super) async fn recover_hosted(
        self: &Arc<Self>,
        session: &Arc<Session>,
        input: &Value,
    ) -> Result<Value, String> {
        let uid = session.current_uid();
        recover_session(
            HostedSessionRef {
                state_dir: self.state_dir.as_deref(),
                source: "omp",
                uid: &uid,
                sid: &session.sid,
            },
            &session.live,
            input,
            |entry, receipt| {
                entry.frame["type"] == "prompt"
                    && entry.frame["id"].as_str() == receipt["message_id"].as_str()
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
        let checkpoint = self.checkpoint_path(session)?;
        ensure_checkpoint_loaded(
            &session.live,
            &checkpoint,
            "omp",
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
            let key = format!("omp-{}", uuid()?);
            let (initial_model, initial_effort) = {
                let mut live = lock(&session.live);
                live.host_key = Some(key.clone());
                live.stdout_offset = 0;
                live.ready = false;
                live.rpc_ready = false;
                live.status = Value::Null;
                live.native_running = false;
                live.background_tasks.clear();
                live.streaming_blocks.clear();
                live.streaming_rows.clear();
                live.control_requests.clear();
                live.save_checkpoint().map_err(error)?;
                (live.model.clone(), live.effort.clone())
            };
            let mut command = crate::sdk_common::host::command(&self.profile);
            command.args(["--mode", "rpc"]);
            let path = session.current_path();
            if path.is_file() {
                command.arg("--resume");
                command.arg(&path);
            } else {
                command.args(["--session-id", &session.sid]);
            }
            if let Some(model) = initial_model.as_deref().filter(|m| !m.is_empty()) {
                command.args(["--model", model]);
            }
            if let Some(effort) = initial_effort.as_deref().filter(|e| !e.is_empty()) {
                command.args(["--thinking", effort]);
            }
            // Point omp at the configured sessions parent when PI_CODING_AGENT_DIR is not
            // explicitly set in the profile and root is `<agent_dir>/sessions`.
            if !self.profile.env.contains_key("PI_CODING_AGENT_DIR")
                && self.root.file_name().is_some_and(|n| n == "sessions")
                && let Some(parent) = self.root.parent()
            {
                command.env("PI_CODING_AGENT_DIR", parent);
            }
            command.current_dir(&session.cwd);
            Client::launch_or_attach(&directory, &key, &command)
                .await
                .map_err(error)?
        };
        let client = Arc::new(client);
        let status = client.status().await.map_err(error)?;
        let key = lock(&session.live).host_key.clone().unwrap();
        let sender = open_outbox_sender(&checkpoint, &key, "omp", frame_id)?;
        let stop = session.stop.child_token();
        let (done, done_rx) = watch::channel(false);
        {
            let mut live = lock(&session.live);
            live.outbound = Some(sender.clone());
            live.pid = Some(status.pid);
            live.runtime_stop = Some(stop.clone());
            live.runtime_done = Some(done_rx);
        }
        let (caught_up, wait_catchup) = tokio::sync::oneshot::channel();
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
        if resumed && lock(&session.live).ready {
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
    caught_up: tokio::sync::oneshot::Sender<Result<(), String>>,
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
    let exited = client
        .status()
        .await
        .ok()
        .is_some_and(|s| s.exit.is_some() && s.stdout_eof && s.stderr_eof);
    let should_retire = !end.detached && end.retired && exited;
    finish_runtime(
        &session.live,
        RuntimeFinish {
            source: "omp",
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
        if frame["type"] == "extension_ui_response"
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
                .map_err(|_| "omp_sdk: invalid native RPC JSON output")?;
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
            .finish("omp", &batch, &session.live, |live, force| {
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
