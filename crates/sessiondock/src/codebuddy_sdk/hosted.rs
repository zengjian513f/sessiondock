//! Restartable stream transport. Only this adapter interprets CodeBuddy frames.
use super::*;
use crate::sdk_common::hosted::{
    HostedSessionRef, Projection, RetirePolicy, SpawnOutcome, Stdout, fail_write,
    prepare_hosted_client, reattach_session, recover_session, retire_written_stream_request,
    spawn_hosted_runtime, wait_pending_initialize,
};
use crate::sdk_common::projection::stream_frame_id;
use sdkhost_client::Client;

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
        let (checkpoint, directory, attached) =
            prepare_hosted_client(self.session_ref(session), &session.live).await?;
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
        let projection = SessionProjection {
            session: session.clone(),
            pending_projection: false,
            last_publish: std::time::Instant::now(),
        };
        let (status, stop) = match spawn_hosted_runtime(
            "codebuddy",
            client,
            &checkpoint,
            stream_frame_id,
            allow_launch,
            session,
            |s| &s.live,
            &session.stop,
            self.shutdown.clone(),
            &self.profile,
            RetirePolicy::RetiredOrDeliberate,
            |s| {
                if let Some(err) = lock(&s.live).last_checkpoint_error.clone() {
                    return Err(err);
                }
                Ok(())
            },
            projection,
            |s, live| s.publish(live),
        )
        .await?
        {
            SpawnOutcome::Attached { status, stop } => (status, stop),
            SpawnOutcome::RetryLaunch => return Box::pin(self.attach_hosted(session, true)).await,
            SpawnOutcome::Disconnected => return Ok(()),
        };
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

struct SessionProjection {
    session: Arc<Session>,
    pending_projection: bool,
    last_publish: std::time::Instant,
}

impl Projection for SessionProjection {
    const ATTACHMENT_BOUNDARY: bool = true;

    fn checkpoint(&self) -> io::Result<()> {
        lock(&self.session.live).save_checkpoint()
    }

    fn written(&self, frame: &Value) -> io::Result<()> {
        retire_written_stream_request(&self.session.live, frame)
    }

    fn write_failed(&self, error: &str) {
        fail_write(&self.session.live, error, |live| self.session.publish(live));
    }

    fn stdout(&mut self, batch: Stdout<'_>) -> Result<(), String> {
        let session = &self.session;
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
