use super::*;

impl Bridge {
    pub(super) async fn ensure(self: &Arc<Self>, session: &Arc<Session>) -> Result<(), String> {
        self.ensure_hosted(session).await
    }

    pub(super) async fn initialize_session(&self, session: &Arc<Session>) -> Result<(), String> {
        let initialized = session
            .control(json!({"subtype":"initialize","hooks":null,"supportedDialogKinds":["refusal_fallback_prompt"]}))
            .await;
        let initialized = match initialized {
            Ok(mut initialized) => {
                let settings = lock(&session.live).settings.clone();
                async {
                    // An idle child is resumed into a fresh native runtime.
                    // Preserve this session's previously confirmed choices;
                    // the CLI still applies its current policy restrictions.
                    if let Some(mode) = settings["permission_mode"].as_str() {
                        session.control(json!({"subtype":"set_permission_mode","mode":mode})).await?;
                    }
                    if let Some(fast) = settings["fast_mode"].as_bool() {
                        session.control(json!({"subtype":"apply_flag_settings","settings":{"fastMode":fast}})).await?;
                        // initialize predates this update; the next native
                        // event supplies the new effective Fast state.
                        if let Some(fields) = initialized.as_object_mut() {
                            fields.remove("fast_mode_state");
                            fields.remove("fast_mode_disabled_reason");
                        }
                    }
                    Ok(initialized)
                }.await
            }
            Err(error) => Err(error),
        };
        match initialized {
            Ok(initialized) => {
                let mut live = lock(&session.live);
                if live.outbound.is_none() {
                    return Err("claude_sdk: CLI exited during initialize".into());
                }
                live.models = initialized["models"].clone();
                for field in ["fast_mode_state", "fast_mode_disabled_reason"] {
                    if let Some(value) = initialized.get(field) {
                        live.settings[field] = value.clone();
                    }
                }
                crate::sdk_common::projection::normalize_stream_models(
                    &mut live.models,
                    false,
                    None,
                );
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
        {
            let cwd = session.cwd.to_string_lossy().into_owned();
            crate::sdk_common::host::check_external_cli_conflict(
                "claude",
                "claude_sdk_session_busy: an independent Claude process owns this SID/path or has unresolved identity in this cwd; stream-json cannot share that runtime (shared_tui:false). Stop it explicitly before SDK resume; no takeover was attempted.",
                self.proc_root.clone(),
                self.root.clone(),
                vec![session.sid.clone()],
                vec![session.path.to_string_lossy().into_owned()],
                own_pids(),
                move |scan, own| {
                    scan.bare_claude
                        .iter()
                        .any(|(pid, process)| process.cwd == cwd && !own(*pid))
                },
            )
            .await?;
        }
        let sid = session.sid.clone();
        let path = session.path.clone();
        let cwd = session.cwd.clone();
        crate::sdk_common::host::check_portable_writer_conflict(
            "claude",
            "claude_sdk_session_busy: an independent Claude process owns this SID/path or has unresolved identity in this cwd; stop it explicitly before SDK resume (shared_tui:false). No takeover was attempted.",
            self.proc_root.clone(),
            path.clone(),
            own_pids(),
            move |process| {
                process.is_cli("claude")
                    && (process.session_matches(&sid, &path)
                        || (process
                            .option(&["--session-id", "--resume-id", "--resume", "-r"])
                            .is_none()
                            && process.same_cwd(&cwd)))
            },
        )
        .await
    }
}
