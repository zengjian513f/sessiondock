//! Per-session CLI state that native history cannot tell (docs/cli-state.md):
//! whether the editor accepts input, its visible text, whether the managed
//! instance answers, and the sends the CLI still holds in its own queue.
//! The same shape for every agent; the frontend never branches on source.
use super::input::InputStatus;
use super::store::QueuedSend;
use crate::delivery::target::Failure;
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// A failed observation is retried after this, not on every watcher tick.
pub const FAILURE_BACKOFF: Duration = Duration::from_secs(3);
/// Queued sends of an instance that has answered nothing for this long are
/// marked `lost`: the CLI cannot deliver them any more.
pub const LOST_AFTER: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Instance {
    /// `true` after a successful screen read, `false` after a failed one,
    /// `null` before the first attempt.
    pub running: Option<bool>,
    /// The screen shows the CLI's busy indicator (spinner, "esc to
    /// interrupt", or live background terminals) on the last successful read;
    /// `null` after a failed read or for CLIs without a recognized busy
    /// indicator (Grok, OpenCode).
    pub busy: Option<bool>,
    /// Live CLI operation unavailable in native history until it completes.
    pub phase: Option<&'static str>,
}
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Editor {
    /// Visible editor text when the CLI's composer is recognized (Claude,
    /// Codex); `null` for CLIs without text extraction or an unknown screen.
    pub text: Option<String>,
}
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct CliState {
    pub observed_at: Option<f64>,
    pub instance: Instance,
    pub input: Option<InputStatus>,
    pub editor: Editor,
    pub queued: Vec<QueuedSend>,
}
impl CliState {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("CliState serializes")
    }
}
impl PartialEq for InputStatus {
    fn eq(&self, other: &Self) -> bool {
        self.state == other.state && self.code == other.code && self.message == other.message
    }
}

/// Maximum entries kept in-memory for per-session CLI state and uid->key mapping.
const MAX_CLI_STATE_ENTRIES: usize = 512;
const MAX_CLI_STATE_KEYS: usize = 1024;
const CLI_STATE_STALE_TTL: Duration = Duration::from_secs(6 * 3600);

/// The last observation of one identity key.
#[derive(Default)]
struct Entry {
    attempted: Option<Instant>,
    touched: Option<Instant>,
    observed_at: Option<f64>,
    running: Option<bool>,
    input: Option<InputStatus>,
    editor_text: Option<String>,
    busy: Option<bool>,
    phase: Option<&'static str>,
    failing_since: Option<Instant>,
    /// Text of the send the latest native echo retired, kept to recognize it
    /// when the CLI puts it back into the editor (Esc before any output).
    retired: Option<String>,
    /// Claude's visible transcript above the editor (never serialized).
    transcript: Option<String>,
}

/// One observation result: the classified input state, editor text and busy
/// indicator, or the failure that kept the screen unreadable (instance gone,
/// host error).
pub type Observation = Result<
    (
        InputStatus,
        Option<String>,
        Option<bool>,
        Option<&'static str>,
    ),
    Failure,
>;

#[derive(Default)]
pub struct Registry {
    entries: Mutex<HashMap<String, Entry>>,
    /// uid → (identity key, last remembered), so packet builders read state without resolving.
    keys: Mutex<HashMap<String, (String, Instant)>>,
}

fn prune_entries(entries: &mut HashMap<String, Entry>, keep: &str) {
    if entries.len() <= MAX_CLI_STATE_ENTRIES {
        return;
    }
    entries.retain(|k, entry| {
        k.as_str() == keep
            || entry
                .touched
                .or(entry.attempted)
                .is_none_or(|at| at.elapsed() <= CLI_STATE_STALE_TTL)
    });
    if entries.len() <= MAX_CLI_STATE_ENTRIES {
        return;
    }
    let keep_target = (MAX_CLI_STATE_ENTRIES * 3 / 4).max(1);
    let evict_count = entries.len().saturating_sub(keep_target);
    let mut oldest: Vec<(Option<Instant>, String)> = entries
        .iter()
        .filter(|(k, _)| k.as_str() != keep)
        .map(|(k, entry)| (entry.touched.or(entry.attempted), k.clone()))
        .collect();
    oldest.sort_by_key(|(at, _)| *at);
    for (_, stale) in oldest.into_iter().take(evict_count) {
        entries.remove(&stale);
    }
}

fn prune_keys(keys: &mut HashMap<String, (String, Instant)>, keep: &str) {
    if keys.len() <= MAX_CLI_STATE_KEYS {
        return;
    }
    let keep_target = (MAX_CLI_STATE_KEYS * 3 / 4).max(1);
    let evict_count = keys.len().saturating_sub(keep_target);
    let mut oldest: Vec<(Instant, String)> = keys
        .iter()
        .filter(|(uid, _)| uid.as_str() != keep)
        .map(|(uid, (_, at))| (*at, uid.clone()))
        .collect();
    oldest.sort_by_key(|(at, _)| *at);
    for (_, stale) in oldest.into_iter().take(evict_count) {
        keys.remove(&stale);
    }
}

pub fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

impl Registry {
    pub fn remember(&self, uid: &str, key: &str) {
        let mut keys = self.keys.lock().unwrap_or_else(|p| p.into_inner());
        keys.insert(uid.into(), (key.into(), Instant::now()));
        prune_keys(&mut keys, uid);
    }
    pub fn key_of(&self, uid: &str) -> Option<String> {
        self.keys
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(uid)
            .map(|(key, _)| key.clone())
    }
    /// The cached state when it is younger than `max_age`, or when the last
    /// attempt failed less than the backoff ago (no fresh read is due).
    pub fn fresh(&self, key: &str, max_age: Duration, queued: Vec<QueuedSend>) -> Option<CliState> {
        let entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries.get(key)?;
        let attempted = entry.attempted?;
        let age = attempted.elapsed();
        let due = if entry.running == Some(false) {
            age >= FAILURE_BACKOFF
        } else {
            age >= max_age
        };
        if due {
            return None;
        }
        Some(Self::state(entry, queued))
    }
    /// Remembers the text of a send whose native record just retired it.
    pub fn retired(&self, key: &str, text: &str) {
        let mut entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries.entry(key.into()).or_default();
        entry.touched = Some(Instant::now());
        entry.retired = Some(text.into());
        prune_entries(&mut entries, key);
    }
    /// Stores the transcript of the reading just recorded (`None` when the
    /// read failed or the CLI has no recognized editor).
    pub fn set_transcript(&self, key: &str, transcript: Option<String>) {
        let mut entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        let entry = entries.entry(key.into()).or_default();
        entry.touched = Some(Instant::now());
        entry.transcript = transcript;
        prune_entries(&mut entries, key);
    }
    pub fn transcript(&self, key: &str) -> Option<String> {
        let entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        entries.get(key)?.transcript.clone()
    }
    /// Native history holds output after the input the editor now shows (a
    /// CLI rewind or history recall): forget it as a returned send.
    pub fn answered(&self, key: &str, text: &str) {
        use crate::delivery::driver::same_text_ignoring_whitespace as same;
        let mut entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        let Some(entry) = entries.get_mut(key) else {
            return;
        };
        if entry
            .retired
            .as_deref()
            .is_some_and(|sent| same(text, sent))
        {
            entry.retired = None;
            if entry
                .input
                .is_some_and(|input| input.code == super::input::INPUT_RETURNED)
            {
                entry.input = Some(super::input::input_pending());
            }
        }
    }
    pub fn current(&self, key: &str, queued: Vec<QueuedSend>) -> CliState {
        let entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        match entries.get(key) {
            Some(entry) => Self::state(entry, queued),
            None => Self::state(&Entry::default(), queued),
        }
    }
    /// Stores one observation; returns whether the instance has been failing
    /// for `LOST_AFTER`, so the caller can mark its queued sends lost.
    pub fn record(
        &self,
        key: &str,
        source: &str,
        observation: &Observation,
        queued: Vec<QueuedSend>,
    ) -> (CliState, bool) {
        let mut entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        let (state, lost) = {
            let entry = entries.entry(key.into()).or_default();
            entry.attempted = Some(now);
            entry.touched = Some(now);
            match observation {
                Ok((input, text, busy, phase)) => {
                    entry.observed_at = Some(unix_now());
                    entry.running = Some(true);
                    entry.input = Some(if matches!(source, "claude" | "codex" | "agy") {
                        returned(*input, text.as_deref(), entry, &queued)
                    } else {
                        *input
                    });
                    entry.editor_text = text.clone();
                    entry.busy = *busy;
                    entry.phase = *phase;
                    entry.failing_since = None;
                }
                Err(_) => {
                    entry.running = Some(false);
                    entry.input = None;
                    entry.editor_text = None;
                    entry.busy = None;
                    entry.phase = None;
                    entry.failing_since.get_or_insert(now);
                }
            }
            let lost = entry
                .failing_since
                .is_some_and(|since| since.elapsed() >= LOST_AFTER);
            (Self::state(entry, queued), lost)
        };
        prune_entries(&mut entries, key);
        (state, lost)
    }
    fn state(entry: &Entry, queued: Vec<QueuedSend>) -> CliState {
        CliState {
            observed_at: entry.observed_at,
            instance: Instance {
                running: entry.running,
                busy: entry.busy,
                phase: entry.phase,
            },
            input: entry.input,
            editor: Editor {
                text: entry.editor_text.clone(),
            },
            queued,
        }
    }
}

/// Claude writes the user record at Enter; an Esc before any output then
/// puts the prompt back into its editor while history keeps the record
/// (measured on Claude Code 2.1.284). Editor text equal to a send of this
/// session names that case instead of the generic nonempty-editor block.
fn returned(
    input: InputStatus,
    text: Option<&str>,
    entry: &Entry,
    queued: &[QueuedSend],
) -> InputStatus {
    use crate::delivery::driver::same_text_ignoring_whitespace as same;
    let Some(text) = text.filter(|_| input.code == super::input::INPUT_PENDING) else {
        return input;
    };
    let sent = entry.retired.iter().map(String::as_str);
    if sent
        .chain(queued.iter().map(|row| row.text.as_str()))
        .any(|sent| !sent.trim().is_empty() && same(text, sent))
    {
        super::input::input_returned()
    } else {
        input
    }
}

/// Visible editor text for CLIs whose composer the driver can read.
pub fn editor_text(
    source: &str,
    capture: &crate::delivery::driver::ScreenCapture,
) -> Option<String> {
    use crate::delivery::driver;
    match source {
        "claude" => driver::inspect(capture).text,
        "codex" => driver::inspect_codex(capture).text,
        "agy" | "kiro" | "codebuddy" | "droid" | "omp" => {
            super::input::native_editor(source, capture)
        }
        _ => None,
    }
}

/// Claude's transcript above its editor; other CLIs have no rewind to follow.
pub fn transcript(
    source: &str,
    capture: &crate::delivery::driver::ScreenCapture,
) -> Option<String> {
    (source == "claude")
        .then(|| crate::delivery::driver::transcript(capture))
        .flatten()
}

/// Whether the screen shows the CLI's busy indicator, for CLIs the driver
/// recognizes, including background terminals that outlive a Codex turn.
pub fn screen_busy(source: &str, capture: &crate::delivery::driver::ScreenCapture) -> Option<bool> {
    use crate::delivery::driver;
    match source {
        "claude" => Some(driver::busy_screen(&capture.text)),
        "codex" => Some(
            driver::codex_busy_screen(&capture.text)
                || driver::codex_background_running(capture)
                || driver::codex_compacting(capture),
        ),
        "agy" => super::input::agy_busy(capture),
        _ => None,
    }
}

/// Whether the full delivered text can be echoed unchanged as native input.
/// Codex dispatches built-in commands separately: even /init, /review and
/// /plan with arguments submit different input or an operation, not the
/// original slash command. SEND acknowledges terminal delivery only.
/// Follow its composer parser (first-line bare commands and opted-in inline
/// arguments); leading whitespace and arguments to non-inline commands are
/// ordinary input. See docs/codex-commands.md for the source audit.
pub(super) fn expects_native_echo(source: &str, text: &str) -> bool {
    // These exact Agy 1.2.16/1.2.17 commands open native menus without writing a
    // USER_INPUT record. Other spellings, arguments and unknown commands
    // keep normal echo accounting until their native dispatch is verified.
    if source == "agy" {
        return !matches!(
            text,
            "/model" | "/permissions" | "/resume" | "/help" | "/settings"
        );
    }
    if source != "codex" {
        return true;
    }
    let Some(rest) = text.strip_prefix('/') else {
        return true;
    };
    let name = rest.split_whitespace().next().unwrap_or("");
    // A slash must immediately precede the name; paths remain user input.
    if name.is_empty() || rest.starts_with(char::is_whitespace) || name.contains('/') {
        return true;
    }
    let inline = matches!(
        name,
        "review"
            | "rename"
            | "new"
            | "clear"
            | "fork"
            | "plan"
            | "goal"
            | "voice"
            | "ide"
            | "keymap"
            | "mcp"
            | "export"
            | "raw"
            | "cd"
            | "pwd"
            | "cwd"
            | "usage"
            | "pets"
            | "pet"
            | "side"
            | "btw"
            | "resume"
    ) || name
        .strip_prefix('g')
        .and_then(|s| s.strip_suffix("al"))
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b == b'o'));
    let builtin = inline
        || matches!(
            name,
            "model"
                | "permissions"
                | "vim"
                | "setup-default-sandbox"
                | "experimental"
                | "approve"
                | "auto-review"
                | "memories"
                | "skills"
                | "import"
                | "hooks"
                | "archive"
                | "delete"
                | "worktree"
                | "app"
                | "init"
                | "compact"
                | "recap"
                | "agents"
                | "copy"
                | "tui"
                | "diff"
                | "mention"
                | "status"
                | "daemon"
                | "warnings"
                | "debug-config"
                | "title"
                | "statusline"
                | "theme"
                | "apps"
                | "plugins"
                | "logout"
                | "quit"
                | "exit"
                | "feedback"
                | "rollout"
                | "ps"
                | "stop"
                | "clean"
                | "test-approval"
                | "subagents"
                | "debug-m-drop"
                | "debug-m-update"
                | "fast"
        );
    if !builtin {
        return true;
    }
    let first_line = text.lines().next().unwrap_or("");
    let bare = first_line[1 + name.len()..].trim().is_empty();
    !(bare || inline)
}

impl super::Conversations {
    /// Claude's popAll/popOne take editable queued commands back into the
    /// editor and discard their queue entries. They are not delivered prompts.
    /// Read the native view, not only the browser's current history window, so
    /// old pending receipts recover after upgrade/restart as well.
    async fn observe_returned_queue(&self, identity: &super::Identity) -> Result<(), Failure> {
        let pending: Vec<_> = self
            .store
            .queued(&identity.key)
            .into_iter()
            .filter(|row| matches!(row.state.as_str(), "queued" | "lost"))
            .collect();
        if pending.is_empty() {
            return Ok(());
        }
        let since = pending
            .iter()
            .map(|row| row.sent_at)
            .fold(f64::INFINITY, f64::min)
            - 5.0;
        let uid = identity.uid.clone();
        let native = self
            .reader
            .run(move |sessions| {
                let snapshot = sessions.snapshot(&uid, "")?;
                let mut echoes = Vec::new();
                let mut returned = Vec::new();
                for event in snapshot.view.events() {
                    let message = &event.message;
                    let text = message["text"].as_str().unwrap_or("");
                    let ts = message["ts"]
                        .as_str()
                        .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
                        .map(|at| at.timestamp_millis() as f64 / 1000.0);
                    if ts.is_some_and(|at| at < since) {
                        continue;
                    }
                    let enqueue =
                        message["role"] == "queue_operation" && message["operation"] == "enqueue";
                    if enqueue || matches!(message["role"].as_str(), Some("user" | "command")) {
                        echoes.push(Echo {
                            hash: echo_hash(text),
                            text: text.to_owned(),
                            ts,
                            enqueue,
                        });
                    } else if message["role"] == "queue_operation"
                        && matches!(message["operation"].as_str(), Some("popAll" | "popOne"))
                        && !text.trim().is_empty()
                        && let Some(at) = ts
                    {
                        returned.push((echo_hash(text), at));
                    }
                }
                Ok((echoes, returned))
            })
            .await;
        let Ok((echoes, returned)) = native else {
            return Ok(());
        };
        // A consumed input can precede the opening history window, including
        // after an explicit rewind retains that prefix. Reconcile the complete
        // native view even when there is no editable-queue pop.
        self.retire_echoes(&identity.uid, &echoes);
        if !returned.iter().any(|(hash, at)| {
            pending
                .iter()
                .any(|row| hash == &row.echo_hash && *at >= row.sent_at)
        }) {
            return Ok(());
        }
        // A real prompt echo wins over queue metadata, including an echo in an
        // older page. Enqueue records establish which SEND the pop belongs to.
        let mut consumed = self.store.merged_echoes(&identity.key);
        let mut marks = Vec::new();
        for row in self.store.queued(&identity.key) {
            if !matches!(row.state.as_str(), "queued" | "lost") {
                continue;
            }
            let Some(enqueued_at) = row.cli_queued_at else {
                continue;
            };
            for (hash, at) in &returned {
                let evidence = format!("returned:{hash}:{at:?}");
                if hash == &row.echo_hash
                    && *at >= row.sent_at
                    && *at >= enqueued_at
                    && consumed.insert(evidence.clone())
                {
                    marks.push((row.request_id, evidence));
                    break;
                }
            }
        }
        if !marks.is_empty() {
            self.store.mark_returned(&identity.key, &marks)?;
        }
        Ok(())
    }

    /// A confirmed Codex queue may be consumed by a steer, then interrupted
    /// before any user record is written. Absence from a screen alone cannot
    /// prove this: require a later native abort AND an idle, empty composer.
    /// Keep the text as unconfirmed rather than dropping it or resending it.
    pub(super) async fn observe_interrupted_queue(
        &self,
        identity: &super::Identity,
        capture: &crate::delivery::driver::ScreenCapture,
    ) -> Result<(), Failure> {
        use crate::delivery::driver;
        if identity.source == "claude" {
            return self.observe_returned_queue(identity).await;
        }
        let queued = self.store.queued(&identity.key);
        if identity.source != "codex"
            || !queued
                .iter()
                .any(|row| row.state == "queued" && row.cli_queued_at.is_some())
            || capture.lag.is_some_and(|lag| lag > 0)
            || super::input::classify("codex", capture).state != super::input::InputState::Ready
            // Background terminals do not hold the foreground input queue.
            || driver::codex_busy_screen(&capture.text)
            || editor_text("codex", capture).is_none_or(|text| !text.trim().is_empty())
            || !driver::codex_queued_texts(capture).is_empty()
        {
            return Ok(());
        }
        let observed_at = unix_now();
        let uid = identity.uid.clone();
        let native = self
            .reader
            .run(move |sessions| {
                let snapshot = sessions.snapshot(&uid, "")?;
                let mut echoes = Vec::new();
                let mut status = None;
                for event in snapshot.view.events() {
                    let message = &event.message;
                    let ts = message["ts"]
                        .as_str()
                        .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
                        .map(|at| at.timestamp_millis() as f64 / 1000.0);
                    if message["role"] == "status" {
                        status = Some((message["state"] == "aborted", ts));
                    } else if matches!(message["role"].as_str(), Some("user" | "command")) {
                        echoes.push(Echo {
                            hash: echo_hash(message["text"].as_str().unwrap_or("")),
                            text: message["text"].as_str().unwrap_or("").to_owned(),
                            ts,
                            enqueue: false,
                        });
                    }
                }
                Ok((echoes, status))
            })
            .await;
        // A missing/unreadable native view is not evidence of interruption.
        let Ok((echoes, Some((true, Some(aborted_at))))) = native else {
            return Ok(());
        };
        if aborted_at > observed_at {
            return Ok(());
        }
        // An echo wins, including one not in the browser's current page.
        self.retire_echoes(&identity.uid, &echoes);
        let interrupted: Vec<_> = self
            .store
            .queued(&identity.key)
            .into_iter()
            .filter(|row| {
                row.state == "queued"
                    && row.sent_at <= aborted_at
                    && row.cli_queued_at.is_some_and(|at| at <= aborted_at)
            })
            .map(|row| row.request_id)
            .collect();
        if !interrupted.is_empty() {
            self.store.mark_interrupted(&identity.key, &interrupted)?;
        }
        Ok(())
    }
    /// Claude's interactive unknown-command warnings are not native JSONL
    /// messages. Match new, exact warnings against the pre-SEND screen, not
    /// against a command allowlist or an elapsed-time assumption.
    fn observe_command_rejections(
        &self,
        key: &str,
        capture: &crate::delivery::driver::ScreenCapture,
    ) -> Result<(), Failure> {
        let mut used = HashMap::<String, usize>::new();
        let mut errors = Vec::new();
        for row in self.store.queued(key) {
            let Some(before) = row.command_rejections_before else {
                continue;
            };
            let Some(command) = claude_command(&row.text) else {
                continue;
            };
            let Some(warnings) = claude_command_rejections(capture, &row.text) else {
                continue;
            };
            let next = used.entry(command.to_owned()).or_default();
            *next = (*next).max(before);
            if let Some(error) = warnings.get(*next) {
                *next += 1;
                if row.state == "queued" {
                    errors.push((row.request_id, error.clone()));
                }
            }
        }
        if !errors.is_empty() {
            self.store.mark_rejected(key, &errors)?;
        }
        Ok(())
    }
    /// Persist positive TUI queue evidence, without retiring the send. A
    /// visible entry can match only one receipt, including already marked
    /// receipts, so repeated observations cannot confirm extra duplicates.
    pub(super) fn observe_screen_queue(
        &self,
        key: &str,
        source: &str,
        capture: &crate::delivery::driver::ScreenCapture,
    ) -> Result<(), Failure> {
        use crate::delivery::driver;
        if source == "claude" {
            return self.observe_command_rejections(key, capture);
        }
        if source != "codex" {
            return Ok(());
        }
        let queued = self.store.queued(key);
        // Older versions trimmed queue text. Prove the original submission
        // was this command using its receipt digest before retiring it;
        // an escaped command (leading space) must keep waiting for its echo.
        let local: Vec<_> = queued
            .iter()
            .filter(|row| {
                !expects_native_echo(source, &row.text)
                    && self.store.request(key, &row.request_id).is_some_and(|request| {
                        request.phase == "sent" && request.payload == super::store::fingerprint(
                            &serde_json::json!({"text":row.text,"attachments":[],"quotes":[]})
                        )
                    })
            })
            .map(|row| row.request_id.clone())
            .collect();
        if !local.is_empty() {
            self.store.retire_queued(key, &local)?;
        }
        if !queued
            .iter()
            .any(|row| row.state == "queued" && row.cli_queued_at.is_none())
        {
            return Ok(());
        }
        let mut visible = driver::codex_queued_texts(capture);
        let mut marks = Vec::new();
        for row in queued {
            if row.state != "queued" {
                continue;
            }
            if let Some(index) = visible.iter().position(|text| {
                !row.text.trim().is_empty()
                    && driver::same_text_ignoring_whitespace(text, &row.text)
            }) {
                visible.remove(index);
                if row.cli_queued_at.is_none() {
                    marks.push((row.request_id, unix_now()));
                }
            }
        }
        if !marks.is_empty() {
            self.store.mark_cli_queued(key, &marks)?;
        }
        Ok(())
    }
}

fn claude_command(text: &str) -> Option<&str> {
    let command = text.split_whitespace().next()?;
    let name = command.strip_prefix('/')?;
    (!name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_:-".contains(&b)))
    .then_some(command)
}

pub(super) fn claude_command_rejections(
    capture: &crate::delivery::driver::ScreenCapture,
    text: &str,
) -> Option<Vec<String>> {
    if capture.lag.is_some_and(|lag| lag > 0) {
        return None;
    }
    let command = claude_command(text)?;
    let transcript = crate::delivery::driver::transcript(capture)?;
    let prefix = format!("Unknown command: {command}");
    Some(
        transcript
            .lines()
            .filter_map(|line| {
                // Quoted/tool-output lines and the editor itself are not CLI warnings.
                let line = line.trim();
                let suffix = line.strip_prefix(&prefix)?;
                (suffix.is_empty()
                    || (suffix.starts_with(". Did you mean /") && suffix.ends_with('?')))
                .then(|| line.to_owned())
            })
            .collect(),
    )
}

/// A native record that answers a queued send: a user/command message
/// (`enqueue == false`) or the CLI's own enqueue entry for the same text.
#[derive(Clone, Debug, PartialEq)]
pub struct Echo {
    pub hash: String,
    pub text: String,
    pub ts: Option<f64>,
    pub enqueue: bool,
}

impl Echo {
    pub fn matches(&self, uid: &str, row: &QueuedSend) -> bool {
        self.hash == row.echo_hash
            || (uid.starts_with("claude:")
                && self.ts.is_some()
                && row.text.contains('\t')
                && echo_hash(&row.text) == row.echo_hash
                && self.text.trim() == row.text.replace('\t', "    ").trim())
    }
}

/// SHA-256 of the JSON string of the trimmed text: the frontend and the
/// SEND receipt (`echo_hash`) use the same digest.
pub fn echo_hash(text: &str) -> String {
    super::store::fingerprint(&serde_json::json!(text.trim()))
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// Only a current, recognized CLI screen can supply an in-progress phase.
pub fn screen_phase(
    source: &str,
    capture: &crate::delivery::driver::ScreenCapture,
) -> Option<&'static str> {
    (source == "codex" && crate::delivery::driver::codex_compacting(capture))
        .then_some("compacting")
}
