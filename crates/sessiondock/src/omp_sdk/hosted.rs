//! Restartable sdkhost stream transport for `omp --mode rpc`.
use super::*;
use crate::sdk_common::hosted::{
    HostedSessionRef, JsonLineProjection, RetirePolicy, SpawnOutcome, adapter_checkpoint_path,
    prepare_hosted_client, reattach_session, recover_session, retire_written_rpc_request,
    spawn_hosted_runtime,
};
use crate::sdk_common::projection::rpc_frame_id;
use sdkhost_client::Client;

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
        let uid = session.current_uid();
        let (checkpoint, directory, attached) = prepare_hosted_client(
            HostedSessionRef {
                state_dir: self.state_dir.as_deref(),
                source: "omp",
                uid: &uid,
                sid: &session.sid,
            },
            &session.live,
        )
        .await?;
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
                live.streaming_message.clear();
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
            command.current_dir(session.current_cwd());
            Client::launch_or_attach(&directory, &key, &command)
                .await
                .map_err(error)?
        };
        let projection = JsonLineProjection::new(
            "omp",
            "omp_sdk: invalid native RPC JSON output",
            false,
            session.clone(),
            |s: &Session| &s.live,
            |s, frame| retire_written_rpc_request(&s.live, frame, "extension_ui_response"),
            |s, frame, next, at| protocol::observe_at(s, frame, Some(next), at),
            |s, live, force| s.publish_with(live, force),
        );
        match spawn_hosted_runtime(
            "omp",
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
        if resumed && lock(&session.live).ready {
            return Ok(());
        }
        self.initialize_session(session).await
    }
}
