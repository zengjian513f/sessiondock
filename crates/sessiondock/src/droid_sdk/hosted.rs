//! Restartable stream transport. Only this adapter interprets Droid frames.
use super::*;
use crate::sdk_common::hosted::{
    HostedSessionRef, JsonLineProjection, RetirePolicy, SpawnOutcome, StreamStep,
    adapter_checkpoint_path, prepare_hosted_client, reattach_session, recover_session,
    retire_written_rpc_request, spawn_hosted_runtime, wait_pending_initialize,
};
use crate::sdk_common::projection::rpc_frame_id;
use sdkhost_client::Client;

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
        let (checkpoint, directory, attached) =
            prepare_hosted_client(self.session_ref(session), &session.live).await?;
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
        let projection = JsonLineProjection::new(
            "droid",
            "droid_sdk: invalid native JSON-RPC output",
            false,
            session.clone(),
            |s: &Session| &s.live,
            |s, frame| retire_written_rpc_request(&s.live, frame, "response"),
            |s, frame, next, at| match protocol::observe_at(s, frame, Some(next), at) {
                protocol::Observation::OffsetOnly => StreamStep::OffsetOnly,
                protocol::Observation::Delta => StreamStep::Delta,
                protocol::Observation::Milestone => StreamStep::Milestone,
                protocol::Observation::Published => StreamStep::Published,
            },
            |s, live, force| s.publish_with(live, force),
        );
        match spawn_hosted_runtime(
            "droid",
            client,
            &checkpoint,
            rpc_frame_id,
            allow_launch,
            session,
            |s| &s.live,
            &session.stop,
            self.shutdown.clone(),
            &self.profile,
            RetirePolicy::DrainedExit,
            |_| Ok(()),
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
