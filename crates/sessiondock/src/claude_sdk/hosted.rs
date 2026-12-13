//! Restartable stream transport. Only this adapter interprets Claude frames.
use super::*;
use crate::sdk_common::hosted::{
    HostedSessionRef, JsonLineProjection, RetirePolicy, SpawnOutcome, prepare_hosted_client,
    reattach_session, recover_session, retire_written_stream_request, spawn_hosted_runtime,
    wait_pending_initialize,
};
use crate::sdk_common::projection::stream_frame_id;
use sdkhost_client::Client;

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
        let projection = JsonLineProjection::new(
            "claude",
            "claude_sdk: invalid native stream-json output",
            true,
            session.clone(),
            |s: &Session| &s.live,
            |s, frame| retire_written_stream_request(&s.live, frame),
            |s, frame, next, at| {
                let refresh = frame["type"] == "result"
                    || (frame["type"] == "system" && frame["subtype"] == "compact_boundary");
                let step = protocol::observe_at(s, frame, Some(next), at);
                if refresh {
                    s.schedule_usage();
                }
                step
            },
            |s, live, force| s.publish_with(live, force),
        );
        match spawn_hosted_runtime(
            "claude",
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
                protocol::restore_initial_requests(s);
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
            SpawnOutcome::Attached { .. } => {}
            SpawnOutcome::RetryLaunch => return Box::pin(self.attach_hosted(session, true)).await,
            SpawnOutcome::Disconnected => return Ok(()),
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
