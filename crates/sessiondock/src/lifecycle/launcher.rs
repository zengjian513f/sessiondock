//! Configured adapters and one-authority process spawn. No discovery,
//! native identity binding, readiness claim, automatic retry or Drop termination.

use cap_fs_ext::{DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt, OpenOptionsSyncExt};
use cap_std::{
    ambient_authority,
    fs::{Dir, Metadata, OpenOptions},
};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    path::{Component, Path, PathBuf},
    process::Child,
    sync::Arc,
};

use super::{
    model::{self, Launch, LaunchSpec, Record, Source, State},
    store::StartAuthority,
};
use std::process::{Command, Stdio};

pub const MAX_COMPLETIONS: usize = 50;
pub const DEFAULT_COMPLETIONS: usize = 24;

/// Fixed argv placeholders. They must be a whole argument; the server never
/// splices a SID into a longer string or a shell command line.
pub const SESSION_ID_PLACEHOLDER: &str = "{session_id}";
pub const SID_PLACEHOLDER: &str = "{sid}";
/// Session-identity variables a CLI must never inherit from the Web service.
/// The launcher already clears its environment and the imported host strips
/// these again; configuration cannot add them back. The spawner clues
/// (`CODEX_THREAD_ID`, `CODEX_SESSION_ID`, `CLAUDE_PID`)
/// are refused too: a web-created session must not be
/// recorded as the child of whatever session started this service.
pub const DENIED_ENV: [&str; 14] = [
    "SESSIONDOCK_SESSION_UID",
    "CLAUDE_CODE_SESSION_ID",
    "CODEX_COMPANION_SESSION_ID",
    "GROK_SESSION_ID",
    "CODEX_THREAD_ID",
    "CODEX_SESSION_ID",
    "CLAUDE_PID",
    // Claude Code's markers for a process running inside one of its
    // sessions. Inherited, `CLAUDE_CODE_CHILD_SESSION` turns transcript
    // saving off, so the new session would leave no native record.
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
];
fn default_schema() -> u32 {
    1
}

/// Private administrator configuration; intentionally not Debug or Serialize.
/// Schema 1 carries only fixed-argv `adapters`; schema 2 additionally allows
/// per-source CLI `profiles`. A bug-report worker launches the source's one
/// configured CLI exactly like `term/create`; a
/// leftover `bug_report_profiles` table is ignored like any
/// other unknown key.
#[derive(Clone, Deserialize)]
pub struct Config {
    #[serde(default = "default_schema")]
    pub schema: u32,
    pub host_binary: PathBuf,
    pub host_dir: PathBuf,
    #[serde(default)]
    pub adapters: Vec<Adapter>,
    #[serde(default)]
    pub profiles: Vec<CliProfile>,
    /// Set by the service from its Codex app-server endpoint, never read from
    /// the file: managed Codex terminals join the shared daemon.
    #[serde(skip)]
    pub codex_remote: Option<crate::codex_sdk::TuiRemote>,
    /// Private state subdirectory (`<SESSIONDOCK_STATE_DIR>/models`) for
    /// persisted CLI model catalogs across service restarts.
    #[serde(skip)]
    pub model_cache_dir: Option<PathBuf>,
}

/// One real CLI installation. `args` is the fixed prefix. Legacy `new_args`
/// and `resume_args` may contain whole-argument `{session_id}` / `{sid}`
/// substitutions; when absent, source-specific identity arguments
/// are appended automatically.
#[derive(Clone, Deserialize)]
pub struct CliProfile {
    pub id: String,
    pub source: Source,
    pub executable: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub new_args: Vec<String>,
    #[serde(default)]
    pub resume_args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Names removed from the inherited environment, e.g. `TERM`. The
    /// lineage variables are removed separately for every CLI launch.
    #[serde(default)]
    pub env_remove: Vec<String>,
}

/// Public catalog row for HTTP selection: which configured IDs exist, their
/// source, whether they are real CLI profiles and whether they can resume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub source: Source,
    pub profile: bool,
    pub resume: bool,
}
/// Upper bound on OpenCode's pre-launch session creation, which may first
/// start its background service.
const OPENCODE_PREPARE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// `opencode api <operation…>` with the profile's executable, fixed
/// arguments and environment, in `cwd`, bounded by
/// [`OPENCODE_PREPARE_TIMEOUT`]. Returns success and output-free outcome
/// metadata for the service log.
fn opencode_api(
    profile: &CliProfile,
    cwd: &Path,
    operation: &[&str],
) -> Result<(bool, String), Error> {
    let mut command = Command::new(current_executable(&profile.executable)?);
    command.args(&profile.args).arg("api").args(operation);
    for name in &profile.env_remove {
        command.env_remove(name);
    }
    command.envs(&profile.env);
    for name in DENIED_ENV {
        command.env_remove(name);
    }
    command
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // No process group of its own: `api` may start OpenCode's shared
    // background service, which must outlive this call even on timeout.
    let mut child = command
        .spawn()
        .map_err(|error| Error::SpawnFailed(error.kind()))?;
    // Drain both pipes while waiting so a large answer cannot block the CLI
    // on a full pipe until the deadline.
    let stdout = PipeCount::start(child.stdout.take());
    let stderr = PipeCount::start(child.stderr.take());
    let deadline = std::time::Instant::now() + OPENCODE_PREPARE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Ok((false, "timed out".into()));
            }
        }
    };
    // A service the CLI started may inherit the pipes and keep them open:
    // count what arrived instead of waiting for end of file.
    let drained = std::time::Instant::now() + OPENCODE_PIPE_GRACE;
    // CLI output can include conversation text, paths or credentials. Keep
    // only process outcome metadata, even on preparation failure.
    Ok((
        status.success(),
        format!(
            "exit_code={:?} stdout_bytes={} stderr_bytes={}",
            status.code(),
            stdout.finish(drained),
            stderr.finish(drained)
        ),
    ))
}

/// How long a finished `opencode api` call's pipes may take to reach end of file.
const OPENCODE_PIPE_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// One pipe read to end of file on its own thread. Only the byte count is
/// kept: the content is never logged or stored.
struct PipeCount {
    bytes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    done: std::sync::mpsc::Receiver<()>,
}

impl PipeCount {
    fn start(stream: Option<impl std::io::Read + Send + 'static>) -> Self {
        let bytes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (sender, done) = std::sync::mpsc::channel();
        if let Some(mut stream) = stream {
            let counted = bytes.clone();
            std::thread::spawn(move || {
                let mut buffer = [0u8; 8192];
                while let Ok(read) = stream.read(&mut buffer) {
                    if read == 0 {
                        break;
                    }
                    counted.fetch_add(read, std::sync::atomic::Ordering::Relaxed);
                }
                let _ = sender.send(());
            });
        }
        Self { bytes, done }
    }

    /// Bytes read once the pipe closed, or by `deadline` if it stays open.
    fn finish(&self, deadline: std::time::Instant) -> usize {
        let _ = self
            .done
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()));
        self.bytes.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// The picker's model and effort in each CLI's own option spelling, for a
/// new session only (the spec admits them nowhere else). OpenCode takes its
/// model through the pre-created session instead.
fn choice_args(spec: &LaunchSpec) -> Vec<String> {
    let mut args = Vec::new();
    let (model, effort) = (spec.model(), spec.effort());
    match spec.source() {
        Source::Claude | Source::Agy | Source::Kiro | Source::Codebuddy => {
            if let Some(model) = model {
                args.extend(["--model".into(), model.into()]);
            }
            if let Some(effort) = effort {
                args.extend(["--effort".into(), effort.into()]);
            }
        }
        Source::Codex => {
            if let Some(model) = model {
                args.extend(["-m".into(), model.into()]);
            }
            if let Some(effort) = effort {
                args.extend(["-c".into(), format!("model_reasoning_effort=\"{effort}\"")]);
            }
            if let Some(tier) = spec.service_tier() {
                args.extend([
                    "-c".into(),
                    format!("service_tier={}", serde_json::json!(tier)),
                ]);
            }
        }
        Source::Grok => {
            if let Some(model) = model {
                args.extend(["-m".into(), model.into()]);
            }
            if let Some(effort) = effort {
                args.extend(["--reasoning-effort".into(), effort.into()]);
            }
        }
        Source::Omp => {
            if let Some(model) = model {
                args.extend(["--model".into(), model.into()]);
            }
            if let Some(effort) = effort {
                args.extend(["--thinking".into(), effort.into()]);
            }
        }
        Source::Droid | Source::Opencode | Source::Shell => {}
    }
    args
}

pub fn entries(config: &Config) -> Vec<Entry> {
    config
        .adapters
        .iter()
        .map(|adapter| Entry {
            id: adapter.id.clone(),
            source: adapter.source,
            profile: false,
            resume: false,
        })
        .chain(config.profiles.iter().map(|profile| Entry {
            id: profile.id.clone(),
            source: profile.source,
            profile: true,
            resume: profile.source != Source::Shell,
        }))
        .collect()
}

#[derive(Clone, Deserialize)]
pub struct Adapter {
    pub id: String,
    pub source: Source,
    pub executable: PathBuf,
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidConfig,
    UnsafePath,
    UnsafePermissions,
    Changed,
    ConfigUnavailable,
    AdapterUnavailable,
    InvalidSpec,
    EndpointOccupied,
    UnsupportedPlatform,
    SpawnFailed(std::io::ErrorKind),
    /// OpenCode could not create the assigned session before launch.
    PrepareFailed,
}
impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "lifecycle launcher: {self:?}")
    }
}
impl std::error::Error for Error {}

/// Neither result type has Debug or a Drop implementation that kills a process.
/// The coordinator must retain/reap Child and settle the authority separately.
pub struct Started {
    pub authority: StartAuthority,
    pub child: Child,
}
pub struct LaunchFailure {
    pub authority: StartAuthority,
}

/// Read the configured launcher file with ordinary path semantics.
/// Parse errors are replaced by a static
/// error code so configuration contents never leak through the API.
pub fn read_config(path: &Path) -> Result<Config, Error> {
    let bytes = std::fs::read(path).map_err(|_| Error::ConfigUnavailable)?;
    let mut config: Config = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidConfig)?;
    // Kiro's bundled Node otherwise inherits a roughly 4 GiB V8 heap limit.
    // Apply only to this source, shared by CLI, ACP and catalog subprocesses.
    for profile in &mut config.profiles {
        if profile.source != Source::Kiro {
            continue;
        }
        let options = profile.env.get("NODE_OPTIONS").cloned().unwrap_or_else(|| {
            if profile.env_remove.iter().any(|key| key == "NODE_OPTIONS") {
                String::new()
            } else {
                std::env::var("NODE_OPTIONS").unwrap_or_default()
            }
        });
        // Respect an operator's explicit heap setting, including Node's alias.
        if !options.replace('_', "-").contains("--max-old-space-size") {
            profile.env.insert(
                "NODE_OPTIONS".into(),
                format!("{options} --max-old-space-size=16384")
                    .trim()
                    .to_owned(),
            );
        }
    }
    add_shell(&mut config);
    config_bounds(&config)?;
    Ok(config)
}

/// Existing node configurations gain a fixed interactive shell without edits.
/// Explicit shell adapters/profiles take precedence over this default.
fn add_shell(config: &mut Config) {
    if entries(config)
        .iter()
        .any(|entry| entry.source == Source::Shell)
    {
        return;
    }
    #[cfg(unix)]
    let executable = std::env::var_os("SHELL")
        .map(PathBuf::from)
        .filter(|path| current_executable(path).is_ok())
        .unwrap_or_else(|| PathBuf::from("/bin/sh"));
    #[cfg(windows)]
    let executable = std::env::var_os("COMSPEC")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(
                std::env::var_os("SystemRoot").unwrap_or_else(|| OsString::from(r"C:\Windows")),
            )
            .join("System32/cmd.exe")
        });
    #[cfg(not(any(unix, windows)))]
    let executable = PathBuf::from("/bin/sh");
    let existing = entries(config);
    let mut id = "shell".to_owned();
    while existing.iter().any(|entry| entry.id == id) {
        id.push('_');
    }
    config.adapters.push(Adapter {
        id,
        source: Source::Shell,
        executable,
        #[cfg(unix)]
        args: vec!["-i".into()],
        #[cfg(not(unix))]
        args: vec![],
        env: BTreeMap::new(),
    });
}

pub struct Launcher {
    host_binary: PathBuf,
    host_directory: CheckedDirectory,
    adapters: BTreeMap<String, Adapter>,
    profiles: BTreeMap<String, CliProfile>,
    entries: Vec<Entry>,
    /// Adapter/profile IDs whose executable is unusable or whose CLI the
    /// last probe found absent. Seeded before serving the first request.
    missing: std::sync::Mutex<BTreeSet<String>>,
    /// Latest manual update of each profile's CLI (machine settings).
    updates: super::clients::Updates,
    /// Catalogs whose CLI list command is slow, warmed by each probe.
    catalogs: super::models::CatalogCache,
    codex_remote: Option<crate::codex_sdk::TuiRemote>,
}

/// Upper bound of one `--version` probe (a wrapper may first load a shell rc).
const CLI_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Background CLI commands must not create a transient desktop console.
pub(crate) fn background_command(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

/// Read-only Kiro probes may finish while a startup update is still downloading.
pub(crate) fn suppress_kiro_probe_updates(command: &mut Command) {
    command.env("KIRO_NO_AUTO_UPDATE", "1");
}

/// Whether the profile's command is positively absent: the executable cannot
/// be started, or it ends with a shell's "command not found" / "not
/// executable" status (127/126, e.g. a `with-zshrc grok` wrapper on a machine
/// without Grok). Any other outcome, including a timeout or a CLI that
/// rejects `--version`, counts as installed.
fn cli_absent(profile: &CliProfile) -> bool {
    let Ok(executable) = current_executable(&profile.executable) else {
        return true;
    };
    let mut command = Command::new(executable);
    for arg in &profile.args {
        if profile.source == Source::Kiro && (arg == "chat" || arg.starts_with("--agent-engine")) {
            continue;
        }
        command.arg(arg);
    }
    command.arg("--version");
    for name in &profile.env_remove {
        command.env_remove(name);
    }
    command.envs(&profile.env);
    for name in DENIED_ENV {
        command.env_remove(name);
    }
    if profile.source == Source::Kiro {
        suppress_kiro_probe_updates(&mut command);
    }
    if let Some(home) = profile
        .env
        .get("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_dir())
    {
        command.current_dir(home);
    }
    background_command(&mut command);
    let mut child = match command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return error.kind() == std::io::ErrorKind::NotFound,
    };
    let deadline = std::time::Instant::now() + CLI_PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return matches!(status.code(), Some(126 | 127)),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

impl Launcher {
    pub fn codex_remote_socket(&self, entry: &Entry) -> Option<&Path> {
        (entry.source == Source::Codex && entry.profile && self.profiles.contains_key(&entry.id))
            .then_some(self.codex_remote.as_ref()?.socket.as_path())
    }

    pub fn new(config: Config) -> Result<Self, Error> {
        config_bounds(&config)?;
        if config.host_dir.parent().is_none() {
            return Err(Error::UnsafePath);
        }
        let entries = entries(&config);
        // The host is required infrastructure. Individual CLIs may have been
        // uninstalled since configuration; their absence must not stop the node.
        current_executable(&config.host_binary)?;
        let host_directory = CheckedDirectory::open(&config.host_dir)?;
        let mut missing = BTreeSet::new();
        let mut adapters = BTreeMap::new();
        for adapter in config.adapters {
            if current_executable(&adapter.executable).is_err() {
                missing.insert(adapter.id.clone());
            }
            adapters.insert(adapter.id.clone(), adapter);
        }
        let mut profiles = BTreeMap::new();
        for profile in config.profiles {
            if current_executable(&profile.executable).is_err() {
                missing.insert(profile.id.clone());
            }
            profiles.insert(profile.id.clone(), profile);
        }
        Ok(Self {
            host_binary: config.host_binary,
            host_directory,
            adapters,
            profiles,
            entries,
            missing: std::sync::Mutex::new(missing),
            updates: super::clients::Updates::new(
                config.model_cache_dir.as_deref().and_then(Path::parent),
            ),
            catalogs: super::models::CatalogCache::new(config.model_cache_dir),
            codex_remote: config.codex_remote,
        })
    }

    /// Check every agent CLI profile once, in parallel, and remember which
    /// commands are not installed. Blocking; run it off the reactor.
    pub fn probe_clis(&self) {
        let mut absent: BTreeSet<String> = std::thread::scope(|scope| {
            let probes: Vec<_> = self
                .profiles
                .values()
                .map(|profile| {
                    (
                        profile.id.clone(),
                        scope.spawn(move || {
                            if profile.source == Source::Shell {
                                current_executable(&profile.executable).is_err()
                            } else {
                                cli_absent(profile)
                            }
                        }),
                    )
                })
                .collect();
            probes
                .into_iter()
                .filter_map(|(id, probe)| probe.join().unwrap_or(false).then_some(id))
                .collect()
        });
        absent.extend(
            self.adapters
                .values()
                .filter(|adapter| current_executable(&adapter.executable).is_err())
                .map(|adapter| adapter.id.clone()),
        );
        self.catalogs.warm(
            self.profiles
                .values()
                .filter(|profile| !absent.contains(&profile.id)),
        );
        if let Ok(mut missing) = self.missing.lock() {
            *missing = absent;
        }
    }
    /// Whether the source's configured CLI was found not installed.
    pub fn cli_missing(&self, source: Source) -> bool {
        let Ok(missing) = self.missing.lock() else {
            return false;
        };
        self.entries
            .iter()
            .any(|entry| entry.source == source && missing.contains(&entry.id))
    }

    pub fn host_dir(&self) -> &Path {
        &self.host_directory.path
    }
    /// The model catalog of the source's one CLI profile; empty when the
    /// source has no unique profile.
    pub fn models(&self, source: Source, refresh: bool) -> super::models::Catalog {
        let mut profiles = self
            .profiles
            .values()
            .filter(|profile| profile.source == source);
        match (profiles.next(), profiles.next()) {
            (Some(profile), None) => self.catalogs.get(profile, refresh),
            _ => super::models::Catalog::default(),
        }
    }
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }
    /// Every agent CLI profile with its version and latest manual update.
    /// Blocking; probes uncached versions in parallel.
    pub fn clients(&self) -> Vec<super::clients::Client> {
        super::clients::list(self.profiles.values(), &self.updates)
    }
    /// Claim the update slot of an agent CLI profile.
    pub fn begin_update(&self, id: &str) -> Result<(), super::clients::UpdateError> {
        if !self
            .profiles
            .get(id)
            .is_some_and(|profile| profile.source != Source::Shell)
        {
            return Err(super::clients::UpdateError::Unknown);
        }
        self.updates.begin(id)
    }
    /// Run a claimed update to its end. Blocking for minutes.
    pub fn run_update(&self, id: &str) {
        if let Some(profile) = self.profiles.get(id) {
            super::clients::update(profile, &self.updates);
        }
    }

    /// Synchronous filesystem checks; async callers run this in bounded blocking
    /// work. Constructor snapshots alone cannot authorize a later changed path:
    /// the executables and directories are checked as they are now.
    pub fn validate_spec(&self, spec: &LaunchSpec) -> Result<(), Error> {
        spec.validate().map_err(|_| Error::InvalidSpec)?;
        let (source, executable, kind_allowed) =
            if let Some(adapter) = self.adapters.get(spec.adapter_id()) {
                (
                    adapter.source,
                    &adapter.executable,
                    *spec.launch() == Launch::Fixed,
                )
            } else if let Some(profile) = self.profiles.get(spec.adapter_id()) {
                (
                    profile.source,
                    &profile.executable,
                    match spec.launch() {
                        Launch::Fixed => profile.source == Source::Shell,
                        Launch::NewPending | Launch::NewAssigned => true,
                        Launch::Resume { .. } => true,
                    },
                )
            } else {
                return Err(Error::AdapterUnavailable);
            };
        if source != spec.source() {
            return Err(Error::AdapterUnavailable);
        }
        if !kind_allowed {
            return Err(Error::InvalidSpec);
        }
        current_executable(&self.host_binary)?;
        self.host_directory.verify()?;
        current_executable(executable)?;
        CheckedDirectory::open(spec.cwd())?.verify()?;
        Ok(())
    }

    /// The exact child argv (executable first) for a receipt, with the only
    /// substitutions being whole-argument `{session_id}` / `{sid}` from the
    /// receipt's validated identity. No shell, quoting or joining step. The
    /// executable is the file currently behind the configured path.
    pub fn argv(&self, record: &Record, remote: bool) -> Result<Vec<OsString>, Error> {
        let spec = record.spec();
        if let Some(adapter) = self.adapters.get(spec.adapter_id()) {
            if *spec.launch() != Launch::Fixed {
                return Err(Error::InvalidSpec);
            }
            let mut argv = vec![current_executable(&adapter.executable)?.into_os_string()];
            argv.extend(adapter.args.iter().map(OsString::from));
            return Ok(argv);
        }
        let profile = self
            .profiles
            .get(spec.adapter_id())
            .ok_or(Error::AdapterUnavailable)?;
        let executable = current_executable(&profile.executable)?.into_os_string();
        if spec.source() == Source::Shell && *spec.launch() == Launch::Fixed {
            let mut argv = vec![executable];
            argv.extend(profile.args.iter().map(OsString::from));
            return Ok(argv);
        }
        let (configured, defaults, placeholder, value): (&[String], &[&str], &str, Option<&str>) =
            match spec.launch() {
                Launch::Fixed => return Err(Error::InvalidSpec),
                Launch::NewPending => {
                    let defaults: &[&str] = if spec.source() == Source::Kiro
                        && profile.new_args.is_empty()
                        && !profile.args.iter().any(|arg| arg == "chat")
                    {
                        &["chat", "--agent-engine=v3"]
                    } else {
                        &[]
                    };
                    (&profile.new_args, defaults, SESSION_ID_PLACEHOLDER, None)
                }
                Launch::NewAssigned => (
                    &profile.new_args,
                    if spec.source() == Source::Opencode {
                        &["--session", SESSION_ID_PLACEHOLDER]
                    } else {
                        &["--session-id", SESSION_ID_PLACEHOLDER]
                    },
                    SESSION_ID_PLACEHOLDER,
                    Some(record.session_id().ok_or(Error::InvalidSpec)?),
                ),
                Launch::Resume {
                    sid,
                    initialize: true,
                    ..
                } => (
                    &profile.new_args,
                    &["--session-id", SESSION_ID_PLACEHOLDER],
                    SESSION_ID_PLACEHOLDER,
                    Some(sid),
                ),
                Launch::Resume { sid, .. } => {
                    let defaults: &[&str] = match spec.source() {
                        Source::Codex => &["resume", SID_PLACEHOLDER],
                        Source::Droid
                        | Source::Claude
                        | Source::Grok
                        | Source::Codebuddy
                        | Source::Omp => &["--resume", SID_PLACEHOLDER],
                        Source::Opencode => &["--session", SID_PLACEHOLDER],
                        Source::Agy => &["--conversation", SID_PLACEHOLDER],
                        Source::Kiro => {
                            if profile
                                .args
                                .iter()
                                .chain(profile.resume_args.iter())
                                .any(|arg| arg == "chat")
                            {
                                &["--resume-id", SID_PLACEHOLDER]
                            } else {
                                &["chat", "--agent-engine=v3", "--resume-id", SID_PLACEHOLDER]
                            }
                        }
                        Source::Shell => return Err(Error::InvalidSpec),
                    };
                    (&profile.resume_args, defaults, SID_PLACEHOLDER, Some(sid))
                }
            };
        if value.is_some_and(|value| !model::native_sid(value)) {
            return Err(Error::InvalidSpec);
        }
        let mut argv = vec![executable];
        argv.extend(profile.args.iter().map(OsString::from));
        let is_placeholder = |arg: &str| {
            arg == placeholder
                || (value.is_some() && matches!(arg, SESSION_ID_PLACEHOLDER | SID_PLACEHOLDER))
        };
        let has_placeholder = configured.iter().any(|arg| is_placeholder(arg));
        for arg in configured.iter().map(String::as_str).chain(
            (!has_placeholder)
                .then_some(defaults)
                .into_iter()
                .flatten()
                .copied(),
        ) {
            if is_placeholder(arg) {
                argv.push(OsString::from(value.ok_or(Error::InvalidSpec)?));
            } else {
                argv.push(OsString::from(arg));
            }
        }
        // Managed Kiro CLI sessions default to YOLO. An explicit tool-trust
        // selection in the profile remains authoritative.
        if spec.source() == Source::Kiro
            && !argv.iter().skip(1).any(|arg| {
                let arg = arg.to_string_lossy();
                matches!(arg.as_ref(), "-a" | "--trust-all-tools" | "--trust-tools")
                    || arg.starts_with("--trust-tools=")
            })
        {
            argv.push("--trust-all-tools".into());
        }
        // An in-session update exits Codex before it creates native history,
        // abandoning new sessions and report workers. Keep updates outside
        // managed sessions; this invocation override never edits user config.
        if spec.source() == Source::Codex {
            argv.extend([
                OsString::from("-c"),
                OsString::from("check_for_update_on_startup=false"),
            ]);
            if spec.codex_socket().is_some() && matches!(spec.launch(), Launch::NewPending) {
                argv.extend([
                    OsString::from("-c"),
                    OsString::from("model_provider=\"openai\""),
                ]);
            }
            // Join the shared app-server (docs/codex-sdk.md). The thread then
            // lives in the daemon, which starts it in its own directory
            // unless told: `-C` keeps the session's launch directory.
            if let (true, Some(remote)) = (remote, &self.codex_remote) {
                argv = codex_shared_feature_args(argv);
                argv.extend([
                    OsString::from("--remote"),
                    OsString::from(
                        spec.codex_socket()
                            .map(crate::codex_sdk::websocket::remote_arg)
                            .unwrap_or_else(|| {
                                if crate::codex_sdk::managed::is_managed(&remote.socket) {
                                    crate::codex_sdk::websocket::remote_arg(&remote.socket)
                                } else {
                                    remote.arg.clone()
                                }
                            }),
                    ),
                    OsString::from("-C"),
                    spec.cwd().as_os_str().to_os_string(),
                ]);
                let endpoint = spec.codex_socket().unwrap_or(&remote.socket);
                if crate::codex_sdk::websocket::is_websocket(endpoint)
                    || crate::codex_sdk::managed::is_managed(endpoint)
                {
                    argv.extend([
                        OsString::from("--remote-auth-token-env"),
                        OsString::from(crate::codex_sdk::websocket::TOKEN_ENV),
                    ]);
                }
            }
        }
        if spec.source() == Source::Agy
            && let Some(model) = spec.resume_model()
            && !argv.iter().skip(1).any(|arg| {
                let arg = arg.to_string_lossy();
                matches!(arg.as_ref(), "--model" | "--settings")
                    || arg.starts_with("--model=")
                    || arg.starts_with("--settings=")
            })
        {
            argv.extend([
                OsString::from("--settings"),
                OsString::from(serde_json::json!({ "model": model }).to_string()),
            ]);
        }
        if spec.source() == Source::Droid && (spec.model().is_some() || spec.effort().is_some()) {
            argv.extend([
                OsString::from("--settings"),
                self.droid_settings_path(record).into_os_string(),
            ]);
        }
        argv.extend(choice_args(spec).into_iter().map(OsString::from));
        Ok(argv)
    }

    fn droid_settings_path(&self, record: &Record) -> PathBuf {
        self.host_dir()
            .join(format!("{}.droid-settings", record.host_name()))
    }

    /// Droid TUI accepts process-local settings, not exec's model flags.
    /// Preserve an explicit profile overlay, changing only the selected values.
    fn prepare_droid_settings(&self, record: &Record, argv: &[OsString]) -> Result<(), Error> {
        let spec = record.spec();
        if spec.source() != Source::Droid || (spec.model().is_none() && spec.effort().is_none()) {
            return Ok(());
        }
        let mut settings = serde_json::json!({});
        // The final --settings pair is our generated overlay. Load the last
        // original one with the same cwd resolution as the native process.
        let original = &argv[..argv.len() - 2];
        let mut path = None;
        for (index, arg) in original.iter().enumerate() {
            if arg == "--settings" {
                path = original.get(index + 1).map(PathBuf::from);
            } else if let Some(value) = arg
                .to_str()
                .and_then(|value| value.strip_prefix("--settings="))
            {
                path = Some(PathBuf::from(value));
            }
        }
        if let Some(path) = path {
            let path = if path.is_absolute() {
                path
            } else {
                spec.cwd().join(path)
            };
            settings =
                serde_json::from_slice(&std::fs::read(path).map_err(|_| Error::PrepareFailed)?)
                    .map_err(|_| Error::PrepareFailed)?;
        }
        let object = settings.as_object_mut().ok_or(Error::PrepareFailed)?;
        for (key, value) in [("model", spec.model()), ("reasoningEffort", spec.effort())] {
            if let Some(value) = value {
                object.insert(key.into(), serde_json::json!(value));
            }
        }
        let defaults = object
            .entry("sessionDefaultSettings")
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
            .ok_or(Error::PrepareFailed)?;
        for (key, value) in [("model", spec.model()), ("reasoningEffort", spec.effort())] {
            if let Some(value) = value {
                defaults.insert(key.into(), serde_json::json!(value));
            }
        }
        let mut options = OpenOptions::new();
        options
            .write(true)
            .create(true)
            .truncate(true)
            .follow(FollowSymlinks::No);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let name = format!("{}.droid-settings", record.host_name());
        let mut file = self
            .host_directory
            .directory
            .open_with(name, &options)
            .map_err(|_| Error::PrepareFailed)?;
        use std::io::Write;
        file.write_all(&serde_json::to_vec(&settings).map_err(|_| Error::PrepareFailed)?)
            .map_err(|_| Error::PrepareFailed)?;
        file.sync_all().map_err(|_| Error::PrepareFailed)
    }

    /// Immutable host metadata: the reviewed launch identity, plus the full
    /// declared native SID/UID when the command line itself names one. It is
    /// an association hint for the runtime catalog, never proof of acceptance.
    pub fn metadata(record: &Record) -> serde_json::Value {
        let mut metadata = serde_json::json!({"source":record.spec().source(),
            "launch_id":record.launch_id(),"instance_id":record.instance_id()});
        if let Some(sid) = record.declared_sid() {
            metadata["sid"] = serde_json::Value::from(sid);
        }
        if let Some(uid) = record.declared_uid() {
            metadata["uid"] = serde_json::Value::from(uid);
        }
        metadata
    }

    /// Shell-style completion for any absolute directory.
    pub fn complete_directories(&self, text: &str, limit: usize) -> Result<Vec<String>, Error> {
        if text.chars().count() > 4096 {
            return Err(Error::InvalidSpec);
        }
        let limit = limit.clamp(1, MAX_COMPLETIONS);
        let display = text.trim();
        if display.is_empty()
            || (display.starts_with('~')
                && display != "~"
                && !display[1..].starts_with(std::path::is_separator))
        {
            return Ok(Vec::new());
        }
        let Some(expanded) = model::expand_user(Path::new(display)) else {
            return Ok(Vec::new());
        };
        if display == "~" {
            return Ok(if expanded.is_dir() {
                vec!["~/".into()]
            } else {
                Vec::new()
            });
        }
        if !expanded.is_absolute() {
            return Ok(Vec::new());
        }
        // Preserve the typed parent and separator, including drive and UNC
        // prefixes. On Unix a backslash is an ordinary filename character.
        let split = display.rfind(std::path::is_separator).map_or(0, |i| i + 1);
        let display_parent = &display[..split];
        let slash = display_parent.chars().next_back().unwrap_or('/');
        let (parent, prefix) = if split == display.len() {
            (expanded.as_path(), "")
        } else {
            let Some(parent) = expanded.parent() else {
                return Ok(Vec::new());
            };
            let Some(prefix) = expanded.file_name().and_then(|name| name.to_str()) else {
                return Ok(Vec::new());
            };
            (parent, prefix)
        };
        let folded = cfg!(windows).then(|| prefix.to_lowercase());
        let mut rows = BTreeSet::new();
        let Ok(entries) = std::fs::read_dir(parent) else {
            return Ok(Vec::new());
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let matches = match &folded {
                Some(prefix) => name.to_lowercase().starts_with(prefix),
                None => name.starts_with(prefix),
            };
            if !matches || (name.starts_with('.') && !prefix.starts_with('.')) {
                continue;
            }
            if entry.path().is_dir() {
                rows.insert(format!("{display_parent}{name}{slash}"));
            }
        }
        let mut rows: Vec<String> = rows.into_iter().collect();
        rows.sort_by(|left, right| {
            left.to_lowercase()
                .cmp(&right.to_lowercase())
                .then_with(|| left.cmp(right))
        });
        rows.truncate(limit);
        Ok(rows)
    }

    /// Consumes a one-use durable Starting authority and returns it in exactly
    /// one result. Spawn success is not readiness. There is no post-spawn fallible
    /// path that could lose the owned Child or report a false no-spawn failure.
    // The error intentionally returns the original non-Clone durable authority
    // intact; preserve the coordinator's explicit ownership-handoff API.
    #[allow(clippy::result_large_err)]
    pub fn launch(&self, authority: StartAuthority) -> Result<Started, LaunchFailure> {
        let record = authority.record();
        let checked = (|| {
            if record.state() != State::Starting {
                return Err(Error::InvalidSpec);
            }
            self.validate_spec(record.spec())?;
            // The imported host can replace a socket at bind time; never
            // intentionally hand it an already occupied generated endpoint.
            for extension in ["json", "sock", "log"] {
                let name = format!("{}.{}", record.host_name(), extension);
                match self.host_directory.directory.symlink_metadata(name) {
                    Ok(_) => return Err(Error::EndpointOccupied),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                    Err(_) => return Err(Error::Changed),
                }
            }
            Ok(())
        })();
        if checked.is_err() {
            return Err(LaunchFailure { authority });
        }
        let remote = record.spec().source() == Source::Codex
            && self
                .codex_remote
                .as_ref()
                .zip(self.profiles.get(record.spec().adapter_id()))
                .is_some_and(|(remote, profile)| {
                    current_executable(&profile.executable).is_ok_and(|executable| {
                        if let Some(socket) = record.spec().codex_socket() {
                            let selected = crate::codex_sdk::TuiRemote {
                                arg: crate::codex_sdk::websocket::remote_arg(socket),
                                socket: socket.to_owned(),
                                home: None,
                                launcher: None,
                                host_state: remote.host_state.clone(),
                            };
                            selected.ensure(&executable)
                        } else {
                            remote.ensure(&executable)
                        }
                    })
                });
        // A configured authenticated TCP listener owns this thread. A failed
        // handshake must not silently start a second, independent TUI runtime.
        if !remote
            && record.spec().source() == Source::Codex
            && self.codex_remote.as_ref().is_some_and(|endpoint| {
                let endpoint = record.spec().codex_socket().unwrap_or(&endpoint.socket);
                crate::codex_sdk::websocket::is_websocket(endpoint)
                    || crate::codex_sdk::managed::is_managed(endpoint)
            })
        {
            return Err(LaunchFailure { authority });
        }
        let Ok(argv) = self.argv(record, remote) else {
            return Err(LaunchFailure { authority });
        };
        if self.prepare_droid_settings(record, &argv).is_err() {
            return Err(LaunchFailure { authority });
        }
        if record.spec().source() == Source::Opencode
            && *record.spec().launch() == Launch::NewAssigned
            && self.opencode_create(record).is_err()
        {
            return Err(LaunchFailure { authority });
        }
        let Ok(host_binary) = current_executable(&self.host_binary) else {
            return Err(LaunchFailure { authority });
        };
        let no_record = record.spec().source() != Source::Shell
            && host_accepts_no_record(&host_binary, self.host_dir());
        match spawn_detached(self.command(&host_binary, record, &argv, no_record)) {
            Ok(child) => Ok(Started { authority, child }),
            Err(_) => Err(LaunchFailure { authority }),
        }
    }

    /// OpenCode 2 only opens an existing `--session`, and creates a session
    /// only with its first prompt. Create the assigned id first through
    /// OpenCode's own API, with the profile's executable, arguments and
    /// environment in the launch directory. A session that already exists
    /// (a replayed launch) is accepted. Bounded; the CLI is killed on timeout.
    fn opencode_create(&self, record: &Record) -> Result<(), Error> {
        let profile = self
            .profiles
            .get(record.spec().adapter_id())
            .ok_or(Error::AdapterUnavailable)?;
        let sid = record.session_id().ok_or(Error::InvalidSpec)?;
        let cwd = record.spec().cwd();
        let mut body = serde_json::json!({"id": sid, "location": {"directory": cwd}});
        // OpenCode's TUI has no model option; the session carries it.
        if let Some((provider, model)) = record
            .spec()
            .model()
            .and_then(|model| model.split_once('/'))
        {
            body["model"] = serde_json::json!({"providerID": provider, "id": model});
        }
        let (created, detail) = opencode_api(
            profile,
            cwd,
            &["session.create", "--data", &body.to_string()],
        )?;
        if created {
            return Ok(());
        }
        let (exists, _) = opencode_api(
            profile,
            cwd,
            &["session.get", "--param", &format!("sessionID={sid}")],
        )?;
        if exists {
            return Ok(());
        }
        crate::log::warn(
            "lifecycle.opencode_create_failed",
            serde_json::json!({"detail": detail}),
        );
        Err(Error::PrepareFailed)
    }

    pub(super) fn agy_clean_command(
        &self,
        home: &Path,
        sid: &str,
        flag: &str,
    ) -> Result<Command, Error> {
        let mut profiles = self.profiles.values().filter(|p| p.source == Source::Agy);
        let (Some(profile), None) = (profiles.next(), profiles.next()) else {
            return Err(Error::AdapterUnavailable);
        };
        let mut command = Command::new(current_executable(&profile.executable)?);
        for name in &profile.env_remove {
            command.env_remove(name);
        }
        command.envs(&profile.env);
        for name in DENIED_ENV {
            command.env_remove(name);
        }
        // Agy resolves its conversation catalog from HOME. Compare the
        // effective profile HOME before a SID can select another store.
        let home_override = command
            .get_envs()
            .find(|(key, _)| *key == "HOME")
            .map(|(_, value)| value.map(PathBuf::from));
        let cli_home = home_override.unwrap_or_else(|| std::env::var_os("HOME").map(PathBuf::from));
        let expected =
            cli_home.and_then(|path| path.join(".gemini/antigravity-cli").canonicalize().ok());
        if expected.is_none() || expected != home.canonicalize().ok() {
            return Err(Error::InvalidSpec);
        }
        command
            .env("AGY_CLI_DISABLE_AUTO_UPDATE", "1")
            .current_dir(home)
            .stdin(Stdio::null())
            .args(&profile.args)
            .args(["conversations", "clean", flag, sid]);
        background_command(&mut command);
        Ok(command)
    }

    /// A short-lived native Agy UI, isolated from the user's managed hosts.
    pub(super) fn agy_delete_command(
        &self,
        directory: &Path,
        sid: &str,
        cwd: &Path,
    ) -> Result<Command, Error> {
        let mut profiles = self.profiles.values().filter(|p| p.source == Source::Agy);
        let (Some(profile), None) = (profiles.next(), profiles.next()) else {
            return Err(Error::AdapterUnavailable);
        };
        let mut command = Command::new(current_executable(&self.host_binary)?);
        for name in &profile.env_remove {
            command.env_remove(name);
        }
        command.envs(&profile.env);
        for name in DENIED_ENV {
            command.env_remove(name);
        }
        command
            .env("AGY_CLI_DISABLE_AUTO_UPDATE", "1")
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .arg("--dir")
            .arg(directory)
            .args([
                "run",
                "--name",
                "agy-delete",
                "--cols",
                "160",
                "--rows",
                "40",
                "--no-record",
                "--cwd",
            ])
            .arg(cwd)
            .arg("--")
            .arg(current_executable(&profile.executable)?)
            .args(&profile.args);
        for arg in &profile.resume_args {
            command.arg(if arg == SID_PLACEHOLDER { sid } else { arg });
        }
        if !profile.resume_args.iter().any(|arg| arg == SID_PLACEHOLDER) {
            command.args(["--conversation", sid]);
        }
        background_command(&mut command);
        Ok(command)
    }

    /// Delete one OpenCode session (and its child sessions) through
    /// OpenCode's own API with the configured OpenCode profile. OpenCode keeps
    /// no recycle bin, so this cannot be undone.
    pub fn opencode_remove(&self, sid: &str, cwd: &Path) -> Result<(), Error> {
        if !crate::sessions::opencode::safe_id(sid) {
            return Err(Error::InvalidSpec);
        }
        let mut profiles = self
            .profiles
            .values()
            .filter(|profile| profile.source == Source::Opencode);
        let (Some(profile), None) = (profiles.next(), profiles.next()) else {
            return Err(Error::AdapterUnavailable);
        };
        let cwd = if cwd.is_dir() { cwd } else { Path::new("/") };
        let (removed, detail) = opencode_api(
            profile,
            cwd,
            &["session.remove", "--param", &format!("sessionID={sid}")],
        )?;
        if removed {
            return Ok(());
        }
        crate::log::warn(
            "lifecycle.opencode_remove_failed",
            serde_json::json!({"detail": detail}),
        );
        Err(Error::PrepareFailed)
    }

    /// The platform-independent host command line: inherited service environment
    /// with explicit profile overrides and stale session identities removed,
    /// authorized cwd, null stdio, the host arguments, then the CLI argv.
    /// `no_record` is the launch's decision (agent source, host accepts the
    /// option). Only how the child is detached from this process differs per
    /// platform.
    fn command(
        &self,
        host_binary: &Path,
        record: &Record,
        argv: &[OsString],
        no_record: bool,
    ) -> Command {
        let metadata = Self::metadata(record);
        let mut command = Command::new(host_binary);
        if let Some(adapter) = self.adapters.get(record.spec().adapter_id()) {
            command.envs(&adapter.env);
        } else if let Some(profile) = self.profiles.get(record.spec().adapter_id()) {
            for name in &profile.env_remove {
                command.env_remove(name);
            }
            command.envs(&profile.env);
        }
        for name in DENIED_ENV {
            command.env_remove(name);
        }
        if record.spec().source() == Source::Codex {
            let endpoint = record.spec().codex_socket().or_else(|| {
                self.codex_remote
                    .as_ref()
                    .map(|remote| remote.socket.as_path())
            });
            if endpoint.is_some_and(crate::codex_sdk::websocket::is_websocket)
                && let Ok(token) = std::env::var(crate::codex_sdk::websocket::TOKEN_ENV)
            {
                command.env(crate::codex_sdk::websocket::TOKEN_ENV, token);
            }
            if let Some(endpoint) =
                endpoint.filter(|path| crate::codex_sdk::managed::is_managed(path))
                && let Ok((_, token)) = crate::codex_sdk::managed::credentials(endpoint)
            {
                command.env(crate::codex_sdk::websocket::TOKEN_ENV, token);
                if let Some(home) = self
                    .codex_remote
                    .as_ref()
                    .and_then(|remote| remote.home.as_ref())
                {
                    command.env("CODEX_HOME", home);
                }
            }
        }
        command
            .current_dir(record.spec().cwd())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .arg("--dir")
            .arg(self.host_dir())
            .args(["run", "--name", record.host_name(), "--cwd"])
            .arg(record.spec().cwd())
            .arg("--meta")
            .arg(metadata.to_string());
        // Only a shell session keeps its final screen: an agent session's
        // record is its native transcript (docs/terminal-final-screen.md).
        if no_record {
            command.arg("--no-record");
        }
        command.arg("--").args(argv);
        command
    }
}

/// Whether this host binary accepts `--no-record`. A node keeps running the
/// host binary its configuration names, which may predate the option; such a
/// host rejects the unknown option with status 2 before starting the CLI, and
/// it keeps nothing after exit anyway, so it is simply not told. The probe is `list`
/// over an empty private directory: no session file is read or removed. A
/// host that cannot be probed keeps the option; its launch fails on its own.
fn host_accepts_no_record(host_binary: &Path, host_dir: &Path) -> bool {
    type ProbeKey = (PathBuf, Option<std::time::SystemTime>, u64);
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<ProbeKey, bool>>> =
        std::sync::OnceLock::new();
    let key = std::fs::metadata(host_binary)
        .ok()
        .map(|meta| (host_binary.to_path_buf(), meta.modified().ok(), meta.len()));
    if let Some(key) = &key
        && let Some(&cached) = CACHE
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(key)
    {
        return cached;
    }
    let probe = host_dir.join(".probe");
    if std::fs::create_dir_all(&probe).is_err() {
        return true;
    }
    let mut command = Command::new(host_binary);
    background_command(&mut command);
    let accepted = match command
        .arg("--dir")
        .arg(&probe)
        .args(["--no-record", "list"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(status) => status.success(),
        Err(_) => true,
    };
    if accepted && let Some(key) = key {
        CACHE
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key, true);
    }
    accepted
}

/// Unix: a new process group, so a signal aimed at the service's group never
/// reaches the host.
#[cfg(unix)]
fn spawn_detached(mut command: Command) -> std::io::Result<Child> {
    use std::os::unix::process::CommandExt;
    command.process_group(0).spawn()
}

/// Windows: no console, own process group (console Ctrl events stay with the
/// service) and out of the service's job object, so that a job-terminated
/// service leaves the host alive. A job that
/// forbids breakaway makes `CreateProcess` refuse with access denied; the host
/// is then started inside the job rather than not at all.
#[cfg(windows)]
fn spawn_detached(mut command: Command) -> std::io::Result<Child> {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let detached = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    match command
        .creation_flags(detached | CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
    {
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            command.creation_flags(detached).spawn()
        }
        result => result,
    }
}

#[cfg(not(any(unix, windows)))]
fn spawn_detached(_command: Command) -> std::io::Result<Child> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        Error::UnsupportedPlatform,
    ))
}

fn env_name(key: &str) -> bool {
    // These are the constraints of a process environment, not shell variable
    // syntax: names such as PSModulePath and ProgramFiles(x86) are accepted.
    !key.is_empty() && !key.contains(['=', '\0'])
}
fn allowed_profile_env(key: &str) -> bool {
    env_name(key) && !DENIED_ENV.contains(&key)
}
fn check_args(args: &[String]) -> Result<(), Error> {
    for arg in args {
        if arg.contains('\0') {
            return Err(Error::InvalidConfig);
        }
    }
    Ok(())
}
fn check_env(env: &BTreeMap<String, String>) -> Result<(), Error> {
    for (key, value) in env {
        if !env_name(key) || value.contains('\0') {
            return Err(Error::InvalidConfig);
        }
    }
    Ok(())
}

fn config_bounds(config: &Config) -> Result<(), Error> {
    if config.adapters.is_empty() && config.profiles.is_empty() {
        return Err(Error::InvalidConfig);
    }
    path_text(&config.host_binary)?;
    path_text(&config.host_dir)?;
    let mut identifiers = BTreeSet::new();
    for adapter in &config.adapters {
        if adapter.id.is_empty() || !identifiers.insert(&adapter.id) {
            return Err(Error::InvalidConfig);
        }
        path_text(&adapter.executable)?;
        check_args(&adapter.args)?;
        check_env(&adapter.env)?;
    }
    for profile in &config.profiles {
        if profile.id.is_empty() || !identifiers.insert(&profile.id) {
            return Err(Error::InvalidConfig);
        }
        path_text(&profile.executable)?;
        for args in [&profile.args, &profile.new_args, &profile.resume_args] {
            check_args(args)?;
        }
        check_env(&profile.env)?;
        if profile.env.keys().any(|key| !allowed_profile_env(key)) {
            return Err(Error::InvalidConfig);
        }
        for name in &profile.env_remove {
            if !env_name(name) {
                return Err(Error::InvalidConfig);
            }
        }
    }
    Ok(())
}

fn path_text(path: &Path) -> Result<&str, Error> {
    let text = path.to_str().ok_or(Error::UnsafePath)?;
    if !path.is_absolute()
        || text.contains('\0')
        || path
            .components()
            .any(|part| matches!(part, Component::CurDir | Component::ParentDir))
        || path.components().collect::<PathBuf>().as_os_str() != path.as_os_str()
    {
        return Err(Error::UnsafePath);
    }
    Ok(text)
}
fn identity(metadata: &Metadata) -> (u64, u64) {
    (metadata.dev(), metadata.ino())
}
/// The real file behind a configured executable path (symlinks followed).
fn resolved_executable(path: &Path) -> Result<PathBuf, Error> {
    model::plain_canonical(path).ok_or(Error::UnsafePath)
}
/// The ordinary executable file currently behind a configured path. Executables
/// may be symlinks (npm/volta shims, WinGet links, `which` results): the alias
/// is resolved first, then the no-follow checks apply to the real file. This
/// runs during availability checks and again before every spawn, so a CLI
/// that updated itself since the service started (Windows rewrites `claude.exe`
/// in place, Unix re-targets `~/.local/bin/claude`) launches its current file;
/// only a path that no longer names a usable executable is refused.
pub(crate) fn current_executable(configured: &Path) -> Result<PathBuf, Error> {
    let resolved = resolved_executable(configured)?;
    check_executable(&resolved)?;
    Ok(resolved)
}

fn ordinary(metadata: &Metadata, directory: bool) -> Result<(), Error> {
    #[cfg(windows)]
    let reparse = cap_std::fs::MetadataExt::file_attributes(metadata) & 0x400 != 0;
    #[cfg(not(windows))]
    let reparse = false;
    if metadata.is_symlink()
        || reparse
        || (directory && !metadata.is_dir())
        || (!directory && !metadata.is_file())
    {
        return Err(Error::UnsafePath);
    }
    Ok(())
}

struct Edge {
    parent: Arc<Dir>,
    name: OsString,
    identity: (u64, u64),
}
struct CheckedDirectory {
    path: PathBuf,
    directory: Arc<Dir>,
    edges: Vec<Edge>,
}
impl CheckedDirectory {
    fn open(path: &Path) -> Result<Self, Error> {
        path_text(path)?;
        let mut base = PathBuf::new();
        let mut names = Vec::new();
        for part in path.components() {
            match part {
                Component::Prefix(_) | Component::RootDir => base.push(part.as_os_str()),
                Component::Normal(name) => names.push(name.to_owned()),
                _ => return Err(Error::UnsafePath),
            }
        }
        let mut directory = Arc::new(
            Dir::open_ambient_dir(base, ambient_authority()).map_err(|_| Error::UnsafePath)?,
        );
        let mut edges = Vec::new();
        for name in names {
            let before = directory
                .symlink_metadata(&name)
                .map_err(|_| Error::UnsafePath)?;
            ordinary(&before, true)?;
            let child = Arc::new(
                directory
                    .open_dir_nofollow(&name)
                    .map_err(|_| Error::UnsafePath)?,
            );
            let after = child.dir_metadata().map_err(|_| Error::UnsafePath)?;
            ordinary(&after, true)?;
            if identity(&before) != identity(&after) {
                return Err(Error::Changed);
            }
            edges.push(Edge {
                parent: directory,
                name,
                identity: identity(&after),
            });
            directory = child;
        }
        let result = Self {
            path: path.to_owned(),
            directory,
            edges,
        };
        result.verify()?;
        Ok(result)
    }
    fn verify(&self) -> Result<(), Error> {
        for edge in &self.edges {
            let metadata = edge
                .parent
                .symlink_metadata(&edge.name)
                .map_err(|_| Error::Changed)?;
            ordinary(&metadata, true)?;
            if identity(&metadata) != edge.identity {
                return Err(Error::Changed);
            }
        }
        let metadata = self.directory.dir_metadata().map_err(|_| Error::Changed)?;
        ordinary(&metadata, true)?;
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
struct Stamp {
    identity: (u64, u64),
    len: u64,
    modified: Option<cap_std::time::SystemTime>,
    #[cfg(unix)]
    changed: (i64, i64),
}
fn stamp(metadata: &Metadata) -> Stamp {
    Stamp {
        identity: identity(metadata),
        len: metadata.len(),
        modified: metadata.modified().ok(),
        #[cfg(unix)]
        changed: (
            cap_std::fs::MetadataExt::ctime(metadata),
            cap_std::fs::MetadataExt::ctime_nsec(metadata),
        ),
    }
}
/// The resolved executable must be an ordinary executable file reached through
/// ordinary directories: the directory entry and the file opened without
/// following a final symlink must be the same file.
fn check_executable(path: &Path) -> Result<(), Error> {
    path_text(path)?;
    let name = path.file_name().ok_or(Error::UnsafePath)?;
    let parent = CheckedDirectory::open(path.parent().ok_or(Error::UnsafePath)?)?;
    let before = parent
        .directory
        .symlink_metadata(name)
        .map_err(|_| Error::UnsafePath)?;
    executable_metadata(&before)?;
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No).nonblock(true);
    let file = parent
        .directory
        .open_with(name, &options)
        .map_err(|_| Error::UnsafePath)?;
    let after = file.metadata().map_err(|_| Error::UnsafePath)?;
    executable_metadata(&after)?;
    if stamp(&before) != stamp(&after) {
        return Err(Error::Changed);
    }
    Ok(())
}
/// Old launcher profiles enabled synchronous questions in default mode. A
/// shared daemon owns that feature setting; requesting it just for its TUI can
/// stop attachment at Codex's daemon-restart prompt (BUG-20261030-181617-102553).
/// Leave independent launches and every other configured feature untouched.
fn codex_shared_feature_args(argv: Vec<OsString>) -> Vec<OsString> {
    const LEGACY_FEATURE: &str = "default_mode_request_user_input";
    let mut args = argv.into_iter();
    let mut result = Vec::new();
    // The executable is never an option.
    result.extend(args.next());
    while let Some(arg) = args.next() {
        let joined = arg.to_str().and_then(|arg| arg.strip_prefix("--enable="));
        if arg == "--enable" || joined.is_some() {
            let value = if let Some(joined) = joined {
                OsString::from(joined)
            } else if let Some(value) = args.next() {
                value
            } else {
                result.push(arg);
                break;
            };
            if let Some(value_text) = value.to_str()
                && value_text.split(',').any(|name| name == LEGACY_FEATURE)
            {
                let kept = value_text
                    .split(',')
                    .filter(|name| *name != LEGACY_FEATURE)
                    .collect::<Vec<_>>()
                    .join(",");
                if !kept.is_empty() {
                    if joined.is_some() {
                        result.push(format!("--enable={kept}").into());
                    } else {
                        result.extend([arg, kept.into()]);
                    }
                }
            } else if joined.is_some() {
                result.push(arg);
            } else {
                result.extend([arg, value]);
            }
        } else {
            result.push(arg);
        }
    }
    result
}

fn executable_metadata(metadata: &Metadata) -> Result<(), Error> {
    ordinary(metadata, false)?;
    #[cfg(unix)]
    {
        let mode = cap_std::fs::MetadataExt::mode(metadata);
        if mode & 0o111 == 0 {
            return Err(Error::UnsafePermissions);
        }
    }
    Ok(())
}
