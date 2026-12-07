//! Name a report or continuation through the Codex TUI before sending its first model task.
//! Native index confirmation belongs to the same managed instance. No title
//! override and no writes to CLI-owned files are involved.
use super::*;
use crate::delivery::driver;

fn status_sid(history: &str) -> Option<String> {
    static SESSION: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"Session:\s*([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})",
        )
        .unwrap()
    });
    SESSION
        .captures_iter(history)
        .last()
        .map(|c| c[1].to_owned())
}

#[derive(PartialEq, Eq)]
enum StatusTab {
    Overview,
    Configuration,
    Session(String),
}

// Codex 0.174 displays /status as a tabbed modal. Match the live panel's
// header, tabs, page fields and final key legend before authorizing a key.
fn status_tab(screen: &ScreenCapture) -> Option<StatusTab> {
    if screen.lag.is_some_and(|lag| lag > 0) {
        return None;
    }
    let plain = driver::strip_ansi(&screen.text);
    let mut lines = plain.lines().map(str::trim).filter(|line| !line.is_empty());
    lines.find(|line| {
        line.starts_with(">_ Session status")
            && line
                .strip_prefix(">_ Session status")
                .is_some_and(|v| v.trim().starts_with('v'))
    })?;
    if !lines
        .next()?
        .split_whitespace()
        .eq(["Overview", "Configuration", "Session"])
    {
        return None;
    }
    let footer = lines.next_back()?;
    if !footer.starts_with("←/→ tabs") || !footer.ends_with("esc close") {
        return None;
    }
    let fields: Vec<_> = lines.collect();
    if let Some(line) = fields.iter().find(|l| l.starts_with("Session:")) {
        return status_sid(line).map(StatusTab::Session);
    }
    if fields.iter().any(|l| l.starts_with("Model provider:"))
        && fields.iter().any(|l| l.starts_with("Directory:"))
    {
        return Some(StatusTab::Configuration);
    }
    if fields
        .iter()
        .any(|l| l.starts_with("Server:") || l.starts_with("Limits:") || l.starts_with("Credits:"))
        && fields.iter().any(|l| l.starts_with("Model:"))
    {
        return Some(StatusTab::Overview);
    }
    None
}

impl Conversations {
    /// The rename handshake already asked this exact guarded TUI for /status.
    /// A shared daemon owns its rollout, so process ancestry cannot recover
    /// that identity. Retain the CLI's answer rather than guessing by title.
    pub(crate) async fn codex_status_identity(&self, record: &Record) -> Option<String> {
        if record.spec().source() != crate::lifecycle::model::Source::Codex {
            return None;
        }
        let key = self
            .store
            .canonical(&format!("launch:{}", record.record_id()));
        let receipt = ["report-rename", "continue-rename", "cli-status"]
            .into_iter()
            .find_map(|prefix| {
                self.store
                    .request(&key, &format!("{prefix}:{}", record.record_id()))
                    .filter(|receipt| receipt.phase == "sent")
            })?;
        if let Some(sid) = receipt.result["sid"].as_str() {
            return Some(sid.to_owned());
        }
        // Upgrade recovery: old successful rename receipts omitted the SID.
        // Only read their retained status card; never inject a new command or
        // claim a browser's terminal. Missing scrollback stays pending.
        let target = self
            .lifecycle
            .target(record.record_id().to_owned())
            .await
            .ok()?;
        let lease = self.driver.conversation_launch(target);
        let history = self.driver.capture_history(&lease).await.ok()?;
        status_sid(&history)
    }

    /// Old report receipts retained neither SID nor the status card. Their
    /// server-minted report ID still correlates a completed guarded SEND with
    /// the native user task. Titles and arbitrary quoted mentions do not count.
    pub(crate) fn sent_report_identity(&self, record: &Record) -> Option<String> {
        let key = self
            .store
            .canonical(&format!("launch:{}", record.record_id()));
        let rename = self
            .store
            .request(&key, &format!("report-rename:{}", record.record_id()))?;
        if rename.phase != "sent" || rename.result["sid"].is_string() {
            return None;
        }
        let note = self
            .reports
            .as_ref()?
            .pending_decoration(record.record_id())?;
        let id = note["report_id"].as_str()?;
        let sent = self.store.request(&key, &format!("report-send:{id}"))?;
        (sent.phase == "sent").then(|| id.to_owned())
    }

    pub(super) async fn prepare_codex_launch(
        &self,
        identity: &Identity,
        lease: &LeaseHandle,
        input: &SendInput,
    ) -> Result<(), Failure> {
        if identity.source != "codex" {
            return Ok(());
        }
        let Some(record) = identity.record.as_ref() else {
            return Ok(());
        };
        let draft = self.store.draft(&identity.key);
        let continuation = draft.value["continuation_title"].as_str().filter(|_| {
            draft.value["requestId"] == input.request_id && draft.value["text"] == input.text
        });
        let note = self
            .reports
            .as_ref()
            .and_then(|reports| reports.pending_decoration(record.record_id()));
        let (title, request) = if let Some(title) = continuation {
            (
                Some(title),
                format!("continue-rename:{}", record.record_id()),
            )
        } else if let Some(note) = note.as_ref().filter(|note| {
            input.request_id == format!("report-send:{}", note["report_id"].as_str().unwrap_or(""))
        }) {
            (
                Some(note["title"].as_str().unwrap_or("BUG:")),
                format!("report-rename:{}", record.record_id()),
            )
        } else if record.spec().codex_socket().is_some()
            && matches!(
                record.spec().launch(),
                crate::lifecycle::model::Launch::NewPending
            )
            && record.binding().is_none()
        {
            // The remote app-server owns the rollout outside the TUI process tree.
            // Ask this exact guarded terminal for its SID before its first user input.
            (None, format!("cli-status:{}", record.record_id()))
        } else {
            return Ok(());
        };
        let previous = self.store.request(&identity.key, &request);
        if previous.as_ref().is_some_and(|old| old.phase == "sent") {
            return Ok(());
        }
        let result = async {
            // A previous unconfirmed rename may already have succeeded. Never
            // replay it: query this exact launch and reconcile its native name.
            if previous.is_none() {
                if let Some(old) =
                    self.store
                        .begin(&identity.key, &request, json!({"title":title}))?
                {
                    submission_result(&old)?;
                    return Ok(old.result["sid"].as_str().map(str::to_owned));
                }
                if let Some(title) = title {
                    self.report_local_command(identity, lease, &format!("/rename {title}"))
                        .await?;
                }
            }
            let sid = self
                .report_local_command(identity, lease, "/status")
                .await?
                .ok_or_else(|| {
                    Failure::new(409, "cli_session_unconfirmed", "未确认 Codex 原生会话身份")
                })?;
            let Some(title) = title else {
                return Ok(Some(sid));
            };
            let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
            loop {
                let native_sid = sid.clone();
                let name = self
                    .reader
                    .run(move |store| store.codex_name(&native_sid))
                    .await
                    .map_err(|e| Failure::new(e.status.as_u16(), e.code, e.message))?;
                if name.as_deref() == Some(title) {
                    self.ensure_sendable(identity, lease).await?;
                    return Ok(Some(sid));
                }
                if tokio::time::Instant::now() >= deadline {
                    return Err(Failure::new(
                        409,
                        if continuation.is_some() {
                            "continue_rename_unconfirmed"
                        } else {
                            "report_rename_unconfirmed"
                        },
                        "未确认 Codex 原生会话身份或命名，任务尚未发送，请检查终端",
                    ));
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
        .await;
        match result {
            Ok(sid) => {
                self.store.finish(
                    &identity.key,
                    &request,
                    "sent",
                    json!({"ok":true,"state":"sent","sid":sid}),
                    None,
                )?;
                Ok(())
            }
            Err(error) => {
                self.store.finish(
                    &identity.key,
                    &request,
                    "error",
                    json!({"error":error.message,"code":error.code}),
                    None,
                )?;
                Err(error)
            }
        }
    }
    async fn report_local_command(
        &self,
        identity: &Identity,
        lease: &LeaseHandle,
        command: &str,
    ) -> Result<Option<String>, Failure> {
        self.ensure_sendable(identity, lease).await?;
        let before = self.driver.capture(lease).await.map_err(driver_error)?;
        input::classify("codex", &before).result()?;
        self.driver
            .paste(lease, command)
            .await
            .map_err(driver_error)?;
        input::wait_for_pasted_editor("codex", command, &before, || async {
            self.driver.capture(lease).await.map_err(driver_error)
        })
        .await?;
        self.driver
            .keys(lease, &["Enter"])
            .await
            .map_err(driver_error)?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        let mut previous_tab = None;
        let mut modal_sid = None;
        loop {
            let screen = self.driver.capture(lease).await.map_err(driver_error)?;
            let status = input::classify("codex", &screen);
            if tokio::time::Instant::now() >= deadline {
                return Err(Failure::new(
                    409,
                    "codex_command_unconfirmed",
                    "未确认 Codex 本地命令已结束，任务尚未发送，请检查终端",
                ));
            }
            if command == "/status"
                && let Some(tab) = status_tab(&screen)
            {
                if previous_tab.as_ref() != Some(&tab) && modal_sid.is_none() {
                    let key = match &tab {
                        StatusTab::Overview | StatusTab::Configuration => "Right",
                        StatusTab::Session(sid) => {
                            modal_sid = Some(sid.clone());
                            "Escape"
                        }
                    };
                    self.driver
                        .keys(lease, &[key])
                        .await
                        .map_err(driver_error)?;
                    previous_tab = Some(tab);
                }
            } else if status.ready() {
                // Older versions print the card above the composer. A frame
                // immediately after Enter may precede either kind of card.
                if command != "/status" || modal_sid.is_some() {
                    return Ok(modal_sid);
                }
                if let Some(sid) = status_sid(
                    &self
                        .driver
                        .capture_history(lease)
                        .await
                        .map_err(driver_error)?,
                ) {
                    return Ok(Some(sid));
                }
            } else if status.code != input::INPUT_PENDING
                && status.state != input::InputState::Starting
            {
                status.result()?;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}
