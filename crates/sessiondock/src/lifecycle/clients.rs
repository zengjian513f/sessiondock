//! Installed agent CLI versions and manual updates for the machine settings.
//! Every configured CLI profile answers `--version`; an update runs the CLI's
//! own `update` subcommand in the background, outside every managed session,
//! so a slow download never holds a request or the lifecycle admission.
//! Claude, Codex, Grok and OpenCode all name it `update` and install without
//! asking; stdin is closed so a CLI that did ask would read end-of-file.
//! The newest published version comes from where each CLI's own updater looks
//! (Grok answers `update --check --json` itself), cached for a while.

mod history;

use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::Read,
    path::PathBuf,
    process::{Command, ExitStatus, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use super::{
    launcher::{CliProfile, DENIED_ENV, current_executable},
    model::Source,
};

/// One `--version` answer (a wrapper may first load a shell rc).
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
/// Reuse installed-version answers (including missing commands) during polling.
const VERSION_TTL: Duration = Duration::from_secs(60);
/// One whole update: download and install.
const UPDATE_TIMEOUT: Duration = Duration::from_secs(600);
/// Tail of the update's output kept for the settings page.
const OUTPUT_LIMIT: usize = 4000;
/// One lookup of the newest published version (curl's own retries included).
const LATEST_TIMEOUT: Duration = Duration::from_secs(40);
/// How long a looked-up newest version is reused; a failed lookup is retried
/// sooner and never erases the last answer that arrived.
const LATEST_TTL: Duration = Duration::from_secs(600);
const LATEST_RETRY: Duration = Duration::from_secs(60);

/// The newest-version lookup of one profile. The lookup crosses the network,
/// so it runs on its own thread and `GET /api/clients` never waits for it.
#[derive(Clone, Default)]
struct Latest {
    /// The last answer that arrived, however old.
    version: Option<String>,
    /// When the last lookup finished, successful or not.
    checked: Option<Instant>,
    /// Whether the last lookup failed.
    failed: bool,
    /// A lookup is running now.
    pending: bool,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default)]
pub struct Update {
    pub running: bool,
    pub started_at: u64,
    /// The service restarted before it could observe this installer's exit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ok: Option<bool>,
    /// Exit status; absent while running and after a timeout or spawn failure.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    pub output: String,
}

#[derive(Serialize, Debug)]
pub struct Client {
    pub id: String,
    pub source: Source,
    /// The version number from `--version`, when one could be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// First line of the `--version` answer, or a diagnostic if the probe failed.
    pub detail: String,
    /// True only for a successful probe. Never treat an error as a version.
    pub installed: bool,
    /// The newest published version on the CLI's update channel: the last
    /// answer a lookup returned, kept when a later lookup fails.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest: Option<String>,
    /// `pending` while a lookup runs, `failed` when the last one failed;
    /// absent once the current answer arrived.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_state: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update: Option<Update>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum UpdateError {
    /// No configured agent CLI profile has this ID.
    Unknown,
    /// This profile's update is still running.
    Running,
}

struct InstalledVersion {
    answer: (bool, String),
    checked: Instant,
}

type VersionSlot = Arc<Mutex<Option<InstalledVersion>>>;

/// Keep one update per profile across restarts. Version caches are process-local.
#[derive(Default)]
pub struct Updates {
    updates: Mutex<BTreeMap<String, Update>>,
    history_path: Option<PathBuf>,
    history_writer: Mutex<()>,
    versions: Mutex<BTreeMap<String, VersionSlot>>,
    latest: std::sync::Arc<Mutex<BTreeMap<String, Latest>>>,
}

impl Updates {
    /// One probe per profile at a time; unrelated profiles still run in parallel.
    /// Explicit updates refresh both before and after, regardless of cache age.
    fn version(&self, profile: &CliProfile, refresh: bool) -> (bool, String) {
        let slot = match self.versions.lock() {
            Ok(mut cache) => cache.entry(profile.id.clone()).or_default().clone(),
            Err(_) => return version(profile),
        };
        let Ok(mut cached) = slot.lock() else {
            return version(profile);
        };
        if !refresh
            && let Some(version) = cached.as_ref()
            && version.checked.elapsed() < VERSION_TTL
        {
            return version.answer.clone();
        }
        let answer = version(profile);
        *cached = Some(InstalledVersion {
            answer: answer.clone(),
            checked: Instant::now(),
        });
        answer
    }

    fn get(&self, id: &str) -> Option<Update> {
        self.updates.lock().ok()?.get(id).cloned()
    }
    /// The profile's newest version as known now, starting a background
    /// lookup when the answer is older than [`LATEST_TTL`] ([`LATEST_RETRY`]
    /// after a failure) and none is running.
    fn latest(&self, profile: &CliProfile) -> Latest {
        let Ok(mut cache) = self.latest.lock() else {
            return Latest::default();
        };
        let entry = cache.entry(profile.id.clone()).or_default();
        let ttl = if entry.failed {
            LATEST_RETRY
        } else {
            LATEST_TTL
        };
        if !entry.pending && entry.checked.is_none_or(|checked| checked.elapsed() >= ttl) {
            entry.pending = true;
            let cache = self.latest.clone();
            let profile = profile.clone();
            std::thread::spawn(move || {
                let found = latest(&profile);
                if let Ok(mut cache) = cache.lock() {
                    let entry = cache.entry(profile.id.clone()).or_default();
                    entry.failed = found.is_none();
                    entry.version = found.or(entry.version.take());
                    entry.checked = Some(Instant::now());
                    entry.pending = false;
                }
            });
        }
        entry.clone()
    }
    /// Claim the profile's update slot; refused while one is running.
    pub fn begin(&self, id: &str) -> Result<(), UpdateError> {
        let mut updates = self.updates.lock().map_err(|_| UpdateError::Running)?;
        if updates.get(id).is_some_and(|update| update.running) {
            return Err(UpdateError::Running);
        }
        updates.insert(
            id.to_owned(),
            Update {
                running: true,
                started_at: now(),
                ..Update::default()
            },
        );
        Ok(())
    }
}

/// Every agent CLI profile with its current version, newest published version
/// as known now and latest update; uncached versions are probed in parallel.
/// Blocking for the uncached `--version` probes only.
pub fn list<'a>(profiles: impl Iterator<Item = &'a CliProfile>, updates: &Updates) -> Vec<Client> {
    let profiles: Vec<&CliProfile> = profiles
        .filter(|profile| profile.source != Source::Shell)
        .collect();
    std::thread::scope(|scope| {
        let probes: Vec<_> = profiles
            .iter()
            .map(|profile| {
                let probe = scope.spawn(move || {
                    let (installed, detail) = updates.version(profile, false);
                    let latest = if installed {
                        updates.latest(profile)
                    } else {
                        Default::default()
                    };
                    (installed, detail, latest)
                });
                (profile, probe)
            })
            .collect();
        probes
            .into_iter()
            .map(|(profile, probe)| {
                let (installed, detail, latest) =
                    probe
                        .join()
                        .unwrap_or((false, String::new(), Latest::default()));
                Client {
                    id: profile.id.clone(),
                    source: profile.source,
                    version: installed.then(|| version_number(&detail)).flatten(),
                    detail,
                    installed,
                    latest_state: if latest.pending {
                        Some("pending")
                    } else if latest.failed {
                        Some("failed")
                    } else {
                        None
                    },
                    latest: latest.version,
                    update: updates.get(&profile.id),
                }
            })
            .collect()
    })
}

/// Run the profile's `update` and record the outcome under its ID. The slot
/// must already be claimed with [`Updates::begin`]. Blocking for minutes;
/// run it on its own thread.
pub fn update(profile: &CliProfile, updates: &Updates) {
    let Some(mut task) = updates.get(&profile.id) else {
        return;
    };
    // All checkpoint I/O runs here on the update worker, outside admission.
    updates.record(&profile.id, task.clone());
    let (installed, before) = updates.version(profile, true);
    if installed {
        task.before = version_number(&before);
        updates.record(&profile.id, task.clone());
    }
    let outcome = run(profile, &["update"], UPDATE_TIMEOUT);
    let (installed, after) = updates.version(profile, true);
    let (ok, code, output) = match outcome {
        Ok(Outcome {
            status: Some(status),
            output,
        }) => {
            let output = if !status.success() && output.trim().is_empty() {
                format!("更新命令异常结束（{status}），没有输出。")
            } else {
                output
            };
            (status.success(), status.code(), output)
        }
        Ok(Outcome {
            status: None,
            output,
        }) => (
            false,
            None,
            format!(
                "{output}\n更新超过 {} 秒未结束，已终止。",
                UPDATE_TIMEOUT.as_secs()
            ),
        ),
        Err(error) => (false, None, format!("无法启动更新命令：{error}")),
    };
    task.running = false;
    task.finished_at = Some(now());
    task.ok = Some(ok);
    task.code = code;
    if installed {
        task.after = version_number(&after);
    }
    task.output = diagnostic(profile, output);
    updates.record(&profile.id, task);
}

fn diagnostic(profile: &CliProfile, text: String) -> String {
    // Redact before truncation: the boundary could otherwise cut a credential in two.
    let secrets = crate::sdk_common::diagnostic_secrets(profile);
    tail(crate::sdk_common::redact(text, &secrets).trim())
}

/// Only a successful probe can supply the installed version.
fn version(profile: &CliProfile) -> (bool, String) {
    match run(profile, &["--version"], VERSION_TIMEOUT) {
        Ok(Outcome {
            status: Some(status),
            output,
        }) if status.success() => {
            let line = output
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or_default();
            (true, diagnostic(profile, line.to_owned()))
        }
        Ok(Outcome {
            status: Some(status),
            output,
        }) => (
            false,
            format!("版本查询失败（{status}）\n{}", diagnostic(profile, output)),
        ),
        Ok(Outcome { status: None, .. }) => (
            false,
            format!("版本查询超过 {} 秒未结束。", VERSION_TIMEOUT.as_secs()),
        ),
        Err(error) => (false, format!("无法启动版本查询：{error}")),
    }
}

/// The first `1.2.3`-shaped word of a `--version` line: `2.1.285 (Claude
/// Code)`, `codex-cli 0.159.2`, `grok 1.0.34 (…) [stable]`, `opencode v2.0.18`.
pub fn version_number(line: &str) -> Option<String> {
    line.split(|c: char| c.is_whitespace() || c == '/')
        .find_map(|word| {
            let word = word.trim_matches(|c: char| !c.is_ascii_alphanumeric());
            let word = word.strip_prefix(['v', 'V']).unwrap_or(word);
            (word.starts_with(|c: char| c.is_ascii_digit()) && word.contains('.'))
                .then(|| word.to_owned())
        })
}

/// The newest version on the channel each CLI's own updater follows:
/// Claude's npm dist-tag named by `autoUpdatesChannel` (default `latest`),
/// Codex's npm `latest`, OpenCode's own release API, Grok's `update --check`,
/// Agy's platform manifest from its official installer/updater.
fn latest(profile: &CliProfile) -> Option<String> {
    match profile.source {
        Source::Claude => {
            let settings = super::models::cli_home(profile, "CLAUDE_CONFIG_DIR", ".claude")
                .join("settings.json");
            let channel = std::fs::read(settings)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .and_then(|value| value.get("autoUpdatesChannel")?.as_str().map(str::to_owned))
                .filter(|channel| channel.chars().all(|c| c.is_ascii_alphanumeric()))
                .unwrap_or_else(|| "latest".to_owned());
            let tags = fetch(
                profile,
                "https://registry.npmjs.org/-/package/@anthropic-ai/claude-code/dist-tags",
            )?;
            text(&tags, &channel)
        }
        Source::Codex => text(
            &fetch(profile, "https://registry.npmjs.org/@openai/codex/latest")?,
            "version",
        ),
        Source::Opencode => text(
            &fetch(profile, "https://opencode.ai/update/api/latest/cli/npm")?,
            "version",
        ),
        Source::Grok => {
            let outcome = run(profile, &["update", "--check", "--json"], LATEST_TIMEOUT).ok()?;
            if !outcome.status?.success() {
                return None;
            }
            let answer = outcome
                .output
                .lines()
                .find(|line| line.trim_start().starts_with('{'))?;
            let answer: serde_json::Value = serde_json::from_str(answer).ok()?;
            if answer["error"]
                .as_str()
                .is_some_and(|error| !error.is_empty())
            {
                return None;
            }
            text(&answer, "latestVersion")
        }
        Source::Agy => {
            let os = match std::env::consts::OS {
                "linux" | "macos" | "windows" | "android" => std::env::consts::OS,
                _ => return None,
            };
            let os = if os == "macos" { "darwin" } else { os };
            let arch = match std::env::consts::ARCH {
                "x86_64" => "amd64",
                "aarch64" => "arm64",
                _ => return None,
            };
            let suffix = if os == "linux" && cfg!(target_env = "musl") {
                "_musl"
            } else {
                ""
            };
            let url = format!(
                "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/{os}_{arch}{suffix}.json"
            );
            text(&fetch(profile, &url)?, "version")
        }
        Source::Codebuddy => text(
            &fetch(
                profile,
                "https://registry.npmjs.org/@tencent-ai/codebuddy-code/latest",
            )?,
            "version",
        ),
        Source::Droid => {
            let outcome = run(profile, &["update", "--check"], LATEST_TIMEOUT).ok()?;
            if !outcome.status.is_some_and(|status| status.success()) {
                return None;
            }
            // Native check mode does not install. Never report the installed
            // version as latest when the network check failed.
            let output = outcome.output;
            output
                .lines()
                .find(|line| {
                    line.to_ascii_lowercase().contains("new version")
                        || line.to_ascii_lowercase().contains("latest version")
                        || line.to_ascii_lowercase().contains("update available")
                })
                .and_then(|line| line.split_whitespace().rev().find_map(version_number))
                .or_else(|| {
                    output
                        .to_ascii_lowercase()
                        .contains("already up to date")
                        .then(|| {
                            output
                                .lines()
                                .find(|line| line.starts_with("Current version:"))
                                .and_then(version_number)
                        })
                        .flatten()
                })
        }
        Source::Omp => {
            let outcome = run(profile, &["update", "--check"], LATEST_TIMEOUT).ok()?;
            if !outcome.status.is_some_and(|status| status.success()) {
                return None;
            }
            let output = outcome.output;
            output
                .lines()
                .find(|line| {
                    let lower = line.to_ascii_lowercase();
                    lower.contains("available")
                        || lower.contains("latest")
                        || lower.contains("new version")
                        || lower.contains("up to date")
                        || lower.contains("up-to-date")
                })
                .and_then(|line| {
                    line.split(|c: char| c.is_whitespace() || c == '/')
                        .rev()
                        .find_map(version_number)
                })
        }
        Source::Kiro | Source::Shell => None,
    }
}

fn text(value: &serde_json::Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().and_then(version_number)
}

/// A JSON document fetched with `curl` in the profile's environment, so the
/// CLI's own proxy settings apply.
fn fetch(profile: &CliProfile, url: &str) -> Option<serde_json::Value> {
    let mut command = Command::new("curl");
    command.args([
        "-fsSL",
        "--connect-timeout",
        "4",
        "--max-time",
        "8",
        "--retry",
        "2",
        url,
    ]);
    let outcome = bounded(command, profile, LATEST_TIMEOUT).ok()?;
    if !outcome.status?.success() {
        return None;
    }
    serde_json::from_str(outcome.output.trim()).ok()
}

struct Outcome {
    /// `None` when the deadline passed and the command was killed.
    status: Option<ExitStatus>,
    /// Standard output followed by standard error, terminal escapes removed.
    output: String,
}

/// The profile's executable with its fixed arguments plus `arguments`.
fn run(profile: &CliProfile, arguments: &[&str], timeout: Duration) -> std::io::Result<Outcome> {
    let executable = current_executable(&profile.executable).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "配置的可执行文件不存在或不可用",
        )
    })?;
    let mut command = Command::new(executable);
    for arg in &profile.args {
        if profile.source == Source::Kiro && (arg == "chat" || arg.starts_with("--agent-engine")) {
            continue;
        }
        command.arg(arg);
    }
    command.args(arguments);
    bounded(command, profile, timeout)
}

/// `command` in the profile's environment and home, killed with its whole
/// process group at the deadline (an installer runs `curl | sh` below the CLI).
fn bounded(
    mut command: Command,
    profile: &CliProfile,
    timeout: Duration,
) -> std::io::Result<Outcome> {
    for name in &profile.env_remove {
        command.env_remove(name);
    }
    command.envs(&profile.env);
    for name in DENIED_ENV {
        command.env_remove(name);
    }
    if profile.source == Source::Kiro && command.get_args().last() == Some("--version".as_ref()) {
        super::launcher::suppress_kiro_probe_updates(&mut command);
    }
    if let Some(home) = profile
        .env
        .get("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_dir())
    {
        command.current_dir(home);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    super::launcher::background_command(&mut command);
    let mut child = command.spawn()?;
    let stdout = Collector::start(
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    );
    let stderr = Collector::start(
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    );
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                #[cfg(unix)]
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    // A process the CLI left running (a restarted background service) may
    // keep the pipes open: take what arrived instead of waiting for it.
    let drained = Instant::now() + PIPE_GRACE;
    let mut output = String::from_utf8_lossy(&stdout.finish(drained)).into_owned();
    let errors = String::from_utf8_lossy(&stderr.finish(drained)).into_owned();
    if !errors.trim().is_empty() {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&errors);
    }
    Ok(Outcome {
        status,
        output: plain(&output),
    })
}

/// How long the output pipes may stay open after the command exits.
const PIPE_GRACE: Duration = Duration::from_secs(5);

/// A pipe read on its own thread into a shared buffer, so the bytes read so
/// far are available even when the pipe never closes.
struct Collector {
    bytes: std::sync::Arc<Mutex<Vec<u8>>>,
    done: std::sync::mpsc::Receiver<()>,
}

impl Collector {
    fn start(stream: Option<Box<dyn Read + Send>>) -> Self {
        let bytes = std::sync::Arc::new(Mutex::new(Vec::new()));
        let (sender, done) = std::sync::mpsc::channel();
        let buffer = bytes.clone();
        std::thread::spawn(move || {
            if let Some(mut stream) = stream {
                let mut chunk = [0u8; 8192];
                while let Ok(read) = stream.read(&mut chunk) {
                    if read == 0 {
                        break;
                    }
                    if let Ok(mut buffer) = buffer.lock() {
                        buffer.extend_from_slice(&chunk[..read]);
                    }
                }
            }
            let _ = sender.send(());
        });
        Self { bytes, done }
    }
    fn finish(self, deadline: Instant) -> Vec<u8> {
        let _ = self
            .done
            .recv_timeout(deadline.saturating_duration_since(Instant::now()));
        self.bytes
            .lock()
            .map(|bytes| bytes.clone())
            .unwrap_or_default()
    }
}

/// Terminal colour/cursor sequences and carriage-return progress removed.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => {
                if chars.peek() == Some(&'[') {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                } else {
                    chars.next();
                }
            }
            '\r' => {
                // `\r\n` is a line end; a bare `\r` redraws the line.
                if chars.peek() != Some(&'\n') {
                    let start = out.rfind('\n').map_or(0, |i| i + 1);
                    out.truncate(start);
                }
            }
            c if c.is_control() && c != '\n' && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

fn tail(text: &str) -> String {
    if text.len() <= OUTPUT_LIMIT {
        return text.to_owned();
    }
    let mut start = text.len() - OUTPUT_LIMIT;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &text[start..])
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}
