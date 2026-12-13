use super::*;

impl Bridge {
    pub(super) async fn ensure(self: &Arc<Self>, session: &Arc<Session>) -> Result<(), String> {
        self.ensure_hosted(session).await
    }

    pub(super) async fn initialize_session(&self, session: &Arc<Session>) -> Result<(), String> {
        // `account` in the response carries a login token; only `models` is read.
        let initialized = session
            .control(
                json!({"subtype":"initialize","hooks":null,"systemPrompt":null,
                "appendSystemPrompt":null,"agents":null,"sdkMcpServers":null,
                "hasPrompt":false,"capabilities":{"askUserQuestion":true}}),
            )
            .await;
        let initialized = match initialized {
            Ok(initialized) => {
                let settings = lock(&session.live).settings.clone();
                async {
                    // A relaunched runtime keeps this session's confirmed
                    // permission mode; the CLI still applies its own policy.
                    if let Some(mode) = settings["permission_mode"].as_str() {
                        session
                            .control(json!({"subtype":"set_permission_mode",
                                "session_id":session.sid,"mode":mode}))
                            .await?;
                    }
                    Ok(initialized)
                }
                .await
            }
            Err(error) => Err(error),
        };
        match initialized {
            Ok(initialized) => {
                let mut live = lock(&session.live);
                if live.outbound.is_none() {
                    return Err("codebuddy_sdk: CLI exited during initialize".into());
                }
                live.models = initialized["models"].clone();
                normalize_models(&mut live.models);
                live.ready = true;
                session.publish(&mut live);
                Ok(())
            }
            Err(error) => Err(crate::sdk_common::hosted::fail_initialize(
                &session.live,
                error,
                |live| session.publish(live),
            )),
        }
    }

    pub(super) async fn check_conflict(&self, session: &Arc<Session>) -> Result<(), String> {
        let own_pids = || {
            lock(&self.state)
                .sessions
                .values()
                .filter_map(|session| lock(&session.live).pid)
                .collect::<std::collections::BTreeSet<_>>()
        };
        #[cfg(target_os = "linux")]
        crate::sdk_common::host::check_external_cli_conflict(
            "codebuddy",
            "codebuddy_sdk_session_busy: an independent CodeBuddy process owns this SID/path; stream-json cannot share that runtime (shared_tui:false). Stop it explicitly before SDK resume; no takeover was attempted.",
            self.proc_root.clone(),
            self.root.clone(),
            vec![session.sid.clone()],
            vec![session.path.to_string_lossy().into_owned()],
            own_pids(),
            |_, _| false,
        )
        .await?;
        let sid = session.sid.clone();
        let path = session.path.clone();
        crate::sdk_common::host::check_portable_writer_conflict(
            "codebuddy",
            "codebuddy_sdk_session_busy: an independent CodeBuddy process owns this SID/path; stop it explicitly before SDK resume (shared_tui:false). No takeover was attempted.",
            self.proc_root.clone(),
            path.clone(),
            own_pids(),
            move |process| {
                (process.is_cli("codebuddy")
                    || process.is_cli("codebuddy-code")
                    || process.is_cli("cbc"))
                    && process.session_matches(&sid, &path)
            },
        )
        .await
    }
}
