//! Read-only `/proc` scan for external CLI processes.
//!
//! Linux uses `/proc` by default; `SESSIONDOCK_PROC_ROOT` points tests at a
//! synthetic tree.
//! The scan reads `cmdline`, `stat`, `environ`, the `cwd` link and the `fd`
//! links of processes in the table, never signals, writes or follows a link
//! outside the tree. The three families leave different traces, so three
//! signals are collected:
//!
//! - Codex keeps the rollout open → `fd` links name the session file;
//! - Claude carries `--session-id`/`--resume`, tool children inherit
//!   `CLAUDE_CODE_SESSION_ID` (only counted when a live CLI ancestor exists);
//! - Grok TUI sessions are listed in an explicit active-sessions file;
//!   headless `grok -p` keeps the session directory's `events.jsonl` open.
//!
//! Rules: a session id on the command line beats an
//! inherited one in the environment, an inherited id never crosses families
//! (Grok only answers to `GROK_SESSION_ID`), an orphan helper without a live
//! CLI ancestor counts for nothing, a bare `claude` is paired with a session
//! by cwd + start time, Codex fork chains hand a shared process to the deepest
//! fork, and `tmux`/host ancestry is what `tmux_uids` means.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use indexmap::IndexMap;
use regex::Regex;
use serde::Serialize;
use serde_json::Value;

use super::process::ProcClock;
mod activity;
mod claude;
mod droid;
mod kiro;

/// Cache seconds after a scan completes; the TTL starts when the
/// scan finishes so a slow scan does not immediately expire its own result.
pub const TTL: Duration = Duration::from_secs(3);
/// Spawn-parent walks.
pub const ANCESTRY_DEPTH: usize = 16;
/// CLI-ancestor and tmux-host walk depth.
const CLI_ANCESTOR_DEPTH: usize = 12;

const KEYWORDS: [&str; 8] = [
    "claude",
    "codex",
    "grok",
    "agy",
    "kiro",
    "codebuddy",
    "droid",
    "omp",
];
const CLI_NAMES: [&str; 12] = [
    "claude",
    "codex",
    "grok",
    "agy",
    "kiro",
    "kiro-cli",
    "kiro-cli-chat",
    "codebuddy",
    "codebuddy-code",
    "cbc",
    "droid",
    "omp",
];
/// Environment identity a CLI sets for its tool children.
const ENV_FAMILY: [(&str, &str); 3] = [
    ("CLAUDE_CODE_SESSION_ID=", "claude"),
    ("CODEX_COMPANION_SESSION_ID=", "codex"),
    ("GROK_SESSION_ID=", "grok"),
];
/// Spawner identity left in a child session's environment.
/// `CODEX_THREAD_ID` is a subagent thread's own id, `CODEX_SESSION_ID` the root
/// thread; both are collected so a subagent's children land under the root.
pub const SPAWN_ENV: [(&str, &str); 5] = [
    ("CLAUDE_CODE_SESSION_ID", "claude"),
    ("CODEX_THREAD_ID", "codex"),
    ("CODEX_SESSION_ID", "codex"),
    ("GROK_SESSION_ID", "grok"),
    ("OPENCODE_SESSION_ID", "opencode"),
];
/// `SPAWN_ENV` plus `CLAUDE_PID`.
pub const SPAWN_ENV_KEYS: [&str; 6] = [
    "CLAUDE_CODE_SESSION_ID",
    "CODEX_THREAD_ID",
    "CODEX_SESSION_ID",
    "GROK_SESSION_ID",
    "OPENCODE_SESSION_ID",
    "CLAUDE_PID",
];
const SESSION_FILE_MARKERS: [&str; 6] = [
    "/.codex/sessions/",
    "/.claude/projects/",
    "/.grok/",
    "/.codebuddy/projects/",
    "/.factory/sessions/",
    "/.omp/agent/sessions/",
];

/// Where session files may live: the literal home markers plus the
/// configured read roots. On the real machine the roots are exactly those
/// homes, so the root rule only widens synthetic trees (the one deliberate
/// difference from `live.py`, see docs/liveness.md).
#[derive(Clone, Debug, Default)]
pub struct SessionRoots {
    prefixes: Vec<String>,
    agy_home: Option<PathBuf>,
    agy_dirs: Option<(PathBuf, PathBuf)>,
    grok_agent_host: Option<PathBuf>,
}

impl SessionRoots {
    /// Roots as spelled by the configuration (already canonical); a session
    /// row's `path` is built from the same spelling.
    pub fn new<'a>(roots: impl IntoIterator<Item = &'a Path>) -> Self {
        Self {
            prefixes: roots
                .into_iter()
                .map(|root| format!("{}/", root.to_string_lossy().trim_end_matches('/')))
                .filter(|prefix| prefix.len() > 1)
                .collect(),
            agy_home: None,
            agy_dirs: None,
            grok_agent_host: None,
        }
    }

    pub fn with_grok_home(mut self, home: Option<&Path>) -> Self {
        self.grok_agent_host = home.map(|home| home.join("agent-host"));
        self
    }

    fn grok_lease_sid(&self, path: &Path) -> Option<String> {
        let relative = path.strip_prefix(self.grok_agent_host.as_deref()?).ok()?;
        let holder = relative.strip_prefix("session-leases").ok()?;
        if holder.components().count() != 1 || holder.extension()? != "lock" {
            return None;
        }
        Some(holder.file_stem()?.to_str()?.to_ascii_lowercase())
    }

    /// Agy holds the native conversation SQLite file (1.2+) or presence lock
    /// file (1.5+), not its text projection.
    pub fn with_agy_home(mut self, home: Option<PathBuf>) -> Self {
        self.agy_dirs = home
            .as_ref()
            .and_then(|path| path.canonicalize().ok())
            .map(|resolved| (resolved.join("conversations"), resolved.join("presence")));
        self.agy_home = home;
        self
    }

    fn agy_dirs(&self) -> Option<(PathBuf, PathBuf)> {
        if let Some(dirs) = &self.agy_dirs {
            return Some(dirs.clone());
        }
        let home = self.agy_home.as_ref()?.canonicalize().ok()?;
        Some((home.join("conversations"), home.join("presence")))
    }

    fn agy_sid_in(conversations: &Path, presence: &Path, target: &Path) -> Option<String> {
        let parent = target.parent()?;
        let ext = target.extension()?;
        let matches =
            (parent == conversations && ext == "db") || (parent == presence && ext == "lock");
        if !matches {
            return None;
        }
        target
            .file_stem()?
            .to_str()
            .filter(|sid| !sid.is_empty())
            .map(str::to_owned)
    }

    fn holds(&self, target: &str) -> bool {
        let valid_ext = target.ends_with(".jsonl")
            || target.ends_with(".lock")
            || target.ends_with(".lock.os")
            || (target.ends_with(".json")
                && (target.ends_with("/session.json") || target.contains("/cli/")));
        valid_ext
            && (SESSION_FILE_MARKERS
                .iter()
                .any(|marker| target.contains(marker))
                || self
                    .prefixes
                    .iter()
                    .any(|prefix| target.starts_with(prefix)))
    }
}

fn cli_head(argv0: &str) -> &str {
    let trimmed = argv0.trim();
    let head = trimmed.rsplit('/').next().unwrap_or(trimmed);
    let head = head.rsplit('\\').next().unwrap_or(head);
    if head
        .as_bytes()
        .get(head.len().wrapping_sub(4)..)
        .is_some_and(|tail| tail.eq_ignore_ascii_case(b".exe"))
    {
        &head[..head.len() - 4]
    } else {
        head
    }
}

fn starts_with_ignore_ascii_case(haystack: &str, prefix: &str) -> bool {
    haystack
        .as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn contains_ignore_ascii_case(haystack: &[u8], needle: &[u8]) -> bool {
    needle.is_empty()
        || haystack
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}

/// Basename without directories or `.exe`, lowercase.
pub fn cli_name(argv0: &str) -> String {
    cli_head(argv0).to_ascii_lowercase()
}

fn is_grok_agent_host_head(head: &str) -> bool {
    starts_with_ignore_ascii_case(head, "agent-host-")
}

pub(super) fn is_grok_agent_host_stdio_cmd(cmd: &str) -> bool {
    is_grok_agent_host_head(cli_head(argv0_of(cmd)))
        && cmd.split_ascii_whitespace().any(|arg| arg == "stdio")
}

fn is_grok_agent_host_tui_cmd(cmd: &str) -> bool {
    is_grok_agent_host_head(cli_head(argv0_of(cmd)))
        && !cmd.split_ascii_whitespace().any(|arg| arg == "stdio")
}

fn is_opencode_service_cmd(cmd: &str) -> bool {
    let mut tokens = cmd.split_ascii_whitespace();
    let Some(argv0) = tokens.next() else {
        return false;
    };
    if !cli_head(argv0).eq_ignore_ascii_case("opencode") {
        return false;
    }
    tokens
        .next()
        .is_some_and(|sub| matches!(sub, "serve" | "service"))
}

/// Which CLI family a command belongs to.
pub fn cli_family(argv0: &str) -> Option<&'static str> {
    let head = cli_head(argv0);
    if head.eq_ignore_ascii_case("grok")
        || starts_with_ignore_ascii_case(head, "grok-")
        || is_grok_agent_host_head(head)
    {
        Some("grok")
    } else if head.eq_ignore_ascii_case("claude") || starts_with_ignore_ascii_case(head, "claude-")
    {
        Some("claude")
    } else if head.eq_ignore_ascii_case("codex") || starts_with_ignore_ascii_case(head, "codex-") {
        Some("codex")
    } else if head.eq_ignore_ascii_case("agy") {
        Some("agy")
    } else if head.eq_ignore_ascii_case("kiro") || starts_with_ignore_ascii_case(head, "kiro-") {
        Some("kiro")
    } else if head.eq_ignore_ascii_case("droid") {
        Some("droid")
    } else if head.eq_ignore_ascii_case("omp") {
        Some("omp")
    } else if head.eq_ignore_ascii_case("opencode") {
        Some("opencode")
    } else if head.eq_ignore_ascii_case("codebuddy")
        || head.eq_ignore_ascii_case("codebuddy-code")
        || head.eq_ignore_ascii_case("cbc")
    {
        Some("codebuddy")
    } else {
        None
    }
}

/// Whether `cmd` is a Kiro ACP server invocation (`kiro-cli acp` or
/// `acp-server.js`) rather than an interactive CLI session (`kiro-cli chat`).
pub fn is_kiro_acp_cmd(cmd: &str) -> bool {
    let mut tokens = cmd.split_ascii_whitespace();
    let Some(argv0) = tokens.next() else {
        return false;
    };
    if cli_family(argv0) != Some("kiro") && !contains_ignore_ascii_case(cmd.as_bytes(), b"kiro") {
        return false;
    }
    for token in tokens {
        if token == "acp"
            || token == "--acp"
            || token == "acp-server.js"
            || token.ends_with("/acp-server.js")
        {
            return true;
        }
        if token == "chat" {
            return false;
        }
    }
    false
}

/// The CLI main process itself, not a shell or ACP server it started.
pub fn is_cli(cmd: &str) -> bool {
    let head = cli_head(argv0_of(cmd));
    if head.eq_ignore_ascii_case("kiro") || starts_with_ignore_ascii_case(head, "kiro-") {
        return !is_kiro_acp_cmd(cmd);
    }
    if head.eq_ignore_ascii_case("opencode") {
        return !is_opencode_service_cmd(cmd);
    }
    if is_grok_agent_host_head(head) {
        return !cmd.split_ascii_whitespace().any(|arg| arg == "stdio");
    }
    CLI_NAMES
        .iter()
        .any(|candidate| head.eq_ignore_ascii_case(candidate))
        || starts_with_ignore_ascii_case(head, "codex-")
        || starts_with_ignore_ascii_case(head, "claude-")
}

/// The command a process runs. CodeBuddy's npm package is a Node script, so
/// `node …/bin/codebuddy args` names the CLI by its script, not by `node`.
fn argv0_of(cmd: &str) -> &str {
    let mut tokens = cmd.trim().split(' ');
    let first = tokens.next().unwrap_or("");
    let first_head = cli_head(first);
    if (first_head.eq_ignore_ascii_case("node") || first_head.eq_ignore_ascii_case("nodejs"))
        && let Some(script) = tokens.find(|token| !token.is_empty() && !token.starts_with('-'))
        && cli_family(script) == Some("codebuddy")
    {
        return script;
    }
    first
}

fn cli_comm(name: &str) -> bool {
    CLI_NAMES.contains(&name)
        || name.starts_with("codex-")
        || name.starts_with("claude-")
        || name.starts_with("kiro-")
}

fn session_regex() -> &'static Regex {
    static REGEX: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    REGEX.get_or_init(|| {
        const SID: &str = "(?:[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}|sess_[0-9a-zA-Z_-]+)";
        Regex::new(&format!(
            "--session-id[= ]({SID})|--resume-id[= ]({SID})|--resume[= ]({SID})"
        ))
        .expect("static regex")
    })
}

/// `--session-id`/`--resume-id`/`--resume` IDs, lowercased.
pub fn command_sids(cmd: &str) -> BTreeSet<String> {
    session_regex()
        .captures_iter(cmd)
        .filter_map(|capture| {
            capture
                .get(1)
                .or_else(|| capture.get(2))
                .or_else(|| capture.get(3))
        })
        .map(|found| found.as_str().to_ascii_lowercase())
        .collect()
}

fn omp_resume_path_regex() -> &'static Regex {
    static REGEX: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"(?:--resume|-r)[= ].*?([^/\\\s]+)\.jsonl(?:\s|$)").expect("static regex")
    })
}

fn omp_sid_token(value: &str) -> Option<String> {
    let stem = value
        .strip_suffix(".jsonl")
        .map(|trimmed| {
            trimmed
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(trimmed)
        })
        .unwrap_or(value);
    let candidate = if value.ends_with(".jsonl") {
        stem.rsplit_once('_')
            .map(|(_, suffix)| suffix)
            .filter(|suffix| !suffix.is_empty())
            .unwrap_or(stem)
    } else {
        if stem.contains('/') || stem.contains('\\') {
            return None;
        }
        stem
    };
    if !candidate.is_empty()
        && !candidate.starts_with('-')
        && candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        Some(candidate.to_ascii_lowercase())
    } else {
        None
    }
}

/// OMP accepts `--session-id <sid>`, `--resume <sid>`, and `--resume <path>.jsonl`.
fn omp_command_sids(cmd: &str) -> BTreeSet<String> {
    let mut result = command_sids(cmd);
    let mut args = cmd.split_ascii_whitespace();
    let _ = args.next();
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        let value = if matches!(arg, "--session-id" | "--resume" | "-r") {
            args.next()
        } else {
            arg.strip_prefix("--session-id=")
                .or_else(|| arg.strip_prefix("--resume="))
                .or_else(|| arg.strip_prefix("-r="))
        };
        if let Some(value) = value
            && let Some(sid) = omp_sid_token(value)
        {
            result.insert(sid);
        }
    }
    for capture in omp_resume_path_regex().captures_iter(cmd) {
        if let Some(stem) = capture.get(1)
            && let Some(sid) = omp_sid_token(&format!("{}.jsonl", stem.as_str()))
        {
            result.insert(sid);
        }
    }
    result
}

/// Only explicit Agy CLI resume flags before any positional prompt establish
/// native conversation identity; avoids matching UUIDs mentioned in prompt text.
fn agy_command_sids(cmd: &str) -> BTreeSet<String> {
    let mut args = cmd.split_ascii_whitespace();
    let _ = args.next(); // argv0
    let mut result = BTreeSet::new();
    while let Some(arg) = args.next() {
        if arg == "--" || !arg.starts_with('-') {
            break;
        }
        let sid = if matches!(arg, "--conversation" | "--resume" | "-r") {
            args.next()
        } else {
            arg.strip_prefix("--conversation=")
                .or_else(|| arg.strip_prefix("--resume="))
                .or_else(|| arg.strip_prefix("-r="))
        };
        if let Some(sid) = sid {
            result.extend(command_sids(&format!("--session-id={sid}")));
            continue;
        }
        if matches!(
            arg,
            "--add-dir"
                | "--agent"
                | "--csrf_token"
                | "--effort"
                | "--input-format"
                | "--json-schema"
                | "--log-file"
                | "--mode"
                | "--model"
                | "--output-format"
                | "--print-timeout"
                | "--project"
                | "--settings"
        ) {
            let _ = args.next();
        }
    }
    result
}

/// Only an explicit interactive Kiro resume argument establishes native identity.
fn kiro_resume_sids(cmd: &str) -> BTreeSet<String> {
    let mut args = cmd.split_ascii_whitespace();
    let mut result = BTreeSet::new();
    while let Some(arg) = args.next() {
        let sid = if arg == "--resume-id" {
            args.next()
        } else {
            arg.strip_prefix("--resume-id=")
        };
        if let Some(sid) = sid.filter(|sid| !sid.is_empty() && !sid.starts_with('-')) {
            result.insert(sid.to_ascii_lowercase());
        }
    }
    result
}

/// An existing
/// path is canonicalized, a missing one is kept as spelled.
pub(crate) fn resolve_path(path: &str) -> String {
    std::fs::canonicalize(path)
        .map(|resolved| resolved.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_owned())
}

/// `(comm, ppid)` from `/proc/<pid>/stat`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parent {
    pub name: Arc<str>,
    pub ppid: u32,
}

#[derive(Clone)]
struct CachedSpawnEnv {
    start_ticks: u64,
    cmd_hash: u64,
    env: Arc<BTreeMap<String, String>>,
}

#[derive(Default)]
struct SharedScanMemo {
    spawn_env: HashMap<u32, CachedSpawnEnv>,
    #[cfg(unix)]
    pid_uids: HashMap<u32, (u64, u64, u32)>,
}

fn hash_str(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

#[derive(Default)]
struct Memo {
    parents: HashMap<u32, Option<Parent>>,
    start_ticks: HashMap<u32, Option<u64>>,
    spawn_env: HashMap<u32, Arc<BTreeMap<String, String>>>,
    cmdlines: HashMap<u32, Option<Arc<str>>>,
    codex_app_servers: HashMap<u32, bool>,
    starts: HashMap<u32, Option<f64>>,
}

/// Read-only, memoized access to one process tree. A failed read is an absent
/// value because a process may vanish mid-walk.
pub struct ProcTree {
    root: PathBuf,
    /// Boot clock of this tree (`<root>/stat btime`, ticks from this process's
    /// own auxv); absent when the tree has no `stat`.
    clock: Option<ProcClock>,
    opened_epoch: f64,
    pids: Mutex<Option<Vec<u32>>>,
    shared_memo: Option<Arc<Mutex<SharedScanMemo>>>,
    memo: Mutex<Memo>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct PidStr {
    buf: [u8; 10],
    start: usize,
}

impl PidStr {
    fn new(mut pid: u32) -> Self {
        let mut buf = [0u8; 10];
        let mut pos = buf.len();
        loop {
            pos -= 1;
            buf[pos] = b'0' + (pid % 10) as u8;
            pid /= 10;
            if pid == 0 {
                break;
            }
        }
        Self { buf, start: pos }
    }

    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[self.start..]).unwrap_or("0")
    }
}

fn read_proc_file(path: &Path, out: &mut Vec<u8>) -> std::io::Result<()> {
    out.clear();
    let mut file = std::fs::File::open(path)?;
    let mut chunk = [0u8; 4096];
    loop {
        match file.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(n) => out.extend_from_slice(&chunk[..n]),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
}

fn host_ticks_per_second() -> u64 {
    #[cfg(target_os = "linux")]
    {
        static TICKS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        *TICKS.get_or_init(|| {
            std::fs::read("/proc/self/auxv")
                .map(|bytes| ProcClock::parse_auxv(&bytes))
                .unwrap_or(ProcClock::DEFAULT_TICKS)
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        ProcClock::DEFAULT_TICKS
    }
}

fn load_proc_clock(root: &Path) -> Option<ProcClock> {
    let boot_time = std::fs::read_to_string(root.join("stat"))
        .ok()
        .and_then(|stat| ProcClock::parse_boot_time(&stat))?;
    Some(ProcClock {
        boot_time,
        ticks_per_second: host_ticks_per_second(),
    })
}

fn proc_clock_for(root: &Path) -> Option<ProcClock> {
    // Re-read `/proc/stat` btime per scan (throttled by Scan TTL) so NTP clock
    // steps and suspend/resume cannot drift `started_at`; `clk_tck` stays cached.
    load_proc_clock(root)
}

impl ProcTree {
    pub fn open(root: PathBuf) -> Self {
        Self::open_with_memo(root, None)
    }

    fn open_with_memo(root: PathBuf, shared_memo: Option<Arc<Mutex<SharedScanMemo>>>) -> Self {
        let clock = proc_clock_for(&root);
        let opened_epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        Self {
            root,
            clock,
            opened_epoch,
            pids: Mutex::new(None),
            shared_memo,
            memo: Mutex::default(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn pids(&self) -> Vec<u32> {
        if let Some(known) = lock(&self.pids).as_ref() {
            return known.clone();
        }
        let entries: Vec<u32> = std::fs::read_dir(&self.root)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
            .collect();
        *lock(&self.pids) = Some(entries.clone());
        entries
    }

    fn pid_dir(&self, pid: u32) -> PathBuf {
        let pid_str = PidStr::new(pid);
        let mut dir = PathBuf::with_capacity(self.root.as_os_str().len() + 24);
        dir.push(&self.root);
        dir.push(pid_str.as_str());
        dir
    }

    /// Full command line with NULs as spaces.
    pub fn cmdline(&self, pid: u32) -> Option<Arc<str>> {
        if let Some(known) = lock(&self.memo).cmdlines.get(&pid) {
            return known.clone();
        }
        let mut scratch = Vec::new();
        self.cmdline_with_buf(pid, &mut scratch)
    }

    fn cmdline_with_buf(&self, pid: u32, scratch: &mut Vec<u8>) -> Option<Arc<str>> {
        if let Some(known) = lock(&self.memo).cmdlines.get(&pid) {
            return known.clone();
        }
        let (value, daemon) = match read_proc_file(&self.pid_dir(pid).join("cmdline"), scratch) {
            Ok(()) if scratch.is_empty() => (Some(empty_cmdline()), false),
            Ok(()) => {
                let daemon = parse_codex_app_server(scratch);
                for byte in scratch.iter_mut() {
                    if *byte == 0 {
                        *byte = b' ';
                    }
                }
                let text = match std::str::from_utf8(scratch) {
                    Ok(valid) => Arc::from(valid),
                    Err(_) => Arc::from(String::from_utf8_lossy(scratch).as_ref()),
                };
                (Some(text), daemon)
            }
            Err(_) => (None, false),
        };
        let mut memo = lock(&self.memo);
        memo.cmdlines.insert(pid, value.clone());
        memo.codex_app_servers.insert(pid, daemon);
        value
    }

    /// A shared daemon is not an independently stoppable CLI. Preserve argv
    /// boundaries: config values and ordinary TUI prompts can contain spaces
    /// or the literal `app-server` without naming that subcommand.
    fn is_codex_app_server(&self, pid: u32) -> bool {
        if let Some(known) = lock(&self.memo).codex_app_servers.get(&pid) {
            return *known;
        }
        let mut scratch = Vec::new();
        let _ = self.cmdline_with_buf(pid, &mut scratch);
        lock(&self.memo)
            .codex_app_servers
            .get(&pid)
            .copied()
            .unwrap_or(false)
    }

    fn load_stat(&self, pid: u32) -> (Option<Parent>, Option<f64>, Option<u64>) {
        let mut stack = [0u8; 512];
        let mut heap = String::new();
        let stat_str: Option<&str> = match std::fs::File::open(self.pid_dir(pid).join("stat")) {
            Ok(mut file) => match file.read(&mut stack) {
                Ok(n) if n < stack.len() => std::str::from_utf8(&stack[..n]).ok(),
                Ok(n) => {
                    heap.push_str(&String::from_utf8_lossy(&stack[..n]));
                    let _ = file.read_to_string(&mut heap);
                    Some(heap.as_str())
                }
                Err(_) => None,
            },
            Err(_) => None,
        };
        let parent = stat_str.and_then(parse_parent);
        let ticks = stat_str.and_then(parse_start_ticks);
        let started = self.clock.and_then(|clock| {
            let t = ticks?;
            Some(clock.boot_time as f64 + t as f64 / clock.ticks_per_second as f64)
        });
        let mut memo = lock(&self.memo);
        memo.parents.insert(pid, parent.clone());
        memo.start_ticks.insert(pid, ticks);
        memo.starts.insert(pid, started);
        (parent, started, ticks)
    }

    fn start_ticks_of(&self, pid: u32) -> Option<u64> {
        if let Some(known) = lock(&self.memo).start_ticks.get(&pid) {
            return *known;
        }
        self.load_stat(pid).2
    }

    /// `(comm, ppid)`; `None` when the stat line is unreadable or malformed.
    pub fn parent(&self, pid: u32) -> Option<Parent> {
        if let Some(known) = lock(&self.memo).parents.get(&pid) {
            return known.clone();
        }
        self.load_stat(pid).0
    }

    /// Unix seconds the process started, the
    /// raw `btime + ticks / CLK_TCK` value without rounding.
    /// Unix seconds of a start tick already recorded for a process of this tree.
    pub fn start_seconds(&self, ticks: u64) -> Option<f64> {
        self.clock
            .map(|clock| clock.boot_time as f64 + ticks as f64 / clock.ticks_per_second as f64)
    }

    pub fn started_at(&self, pid: u32) -> Option<f64> {
        if let Some(known) = lock(&self.memo).starts.get(&pid) {
            return *known;
        }
        if self.clock.is_none() {
            lock(&self.memo).starts.insert(pid, None);
            return None;
        }
        self.load_stat(pid).1
    }

    /// The `SPAWN_ENV_KEYS` present in the process environment with non-empty
    /// values.
    pub fn spawn_env(&self, pid: u32) -> Arc<BTreeMap<String, String>> {
        if let Some(known) = lock(&self.memo).spawn_env.get(&pid) {
            return known.clone();
        }
        let shared_key = self.shared_memo.as_ref().and_then(|shared| {
            let ticks = self.start_ticks_of(pid)?;
            let cmd = self.cmdline(pid)?;
            let cmd_hash = hash_str(&cmd);
            if let Some(hit) = lock(shared).spawn_env.get(&pid)
                && hit.start_ticks == ticks
                && hit.cmd_hash == cmd_hash
            {
                return Some(Ok(hit.env.clone()));
            }
            Some(Err((ticks, cmd_hash)))
        });
        if let Some(Ok(cached)) = shared_key {
            lock(&self.memo).spawn_env.insert(pid, cached.clone());
            return cached;
        }
        let mut found = BTreeMap::new();
        let mut permission_denied = false;
        let mut bytes = Vec::new();
        match read_proc_file(&self.pid_dir(pid).join("environ"), &mut bytes) {
            Ok(()) => {
                for entry in bytes.split(|byte| *byte == 0) {
                    let Some(eq) = entry.iter().position(|byte| *byte == b'=') else {
                        continue;
                    };
                    let Ok(key) = std::str::from_utf8(&entry[..eq]) else {
                        continue;
                    };
                    if SPAWN_ENV_KEYS.contains(&key) {
                        let value = String::from_utf8_lossy(&entry[eq + 1..]);
                        let trimmed = value.trim();
                        if !trimmed.is_empty() {
                            found.insert(key.to_owned(), trimmed.to_owned());
                        }
                    }
                }
            }
            Err(err) => {
                permission_denied = err.kind() == std::io::ErrorKind::PermissionDenied;
            }
        }
        let value = if found.is_empty() {
            empty_spawn_env()
        } else {
            Arc::new(found)
        };
        if let (Some(shared), Some(Err((start_ticks, cmd_hash)))) = (&self.shared_memo, shared_key)
        {
            let mature = self
                .started_at(pid)
                .is_some_and(|started| self.opened_epoch - started >= 2.0);
            if permission_denied || mature {
                lock(shared).spawn_env.insert(
                    pid,
                    CachedSpawnEnv {
                        start_ticks,
                        cmd_hash,
                        env: value.clone(),
                    },
                );
            }
        }
        lock(&self.memo).spawn_env.insert(pid, value.clone());
        value
    }

    /// The CLI main process a helper belongs to, by
    /// `comm` up the tree; `None` when the chain ends without one.
    pub fn cli_ancestor(&self, pid: u32) -> Option<u32> {
        self.find_cli_ancestor(pid, false)
    }

    /// Valid parent CLI or SDK-hosted adapter boundary below `sdkhost`
    /// (including `kiro-cli acp` and `agent-host-*`) for nested CLI detection.
    fn sdk_host_cli_ancestor(&self, pid: u32) -> Option<u32> {
        self.find_cli_ancestor(pid, true)
    }

    fn find_cli_ancestor(&self, pid: u32, include_sdk_hosts: bool) -> Option<u32> {
        let mut current = pid;
        for _ in 0..CLI_ANCESTOR_DEPTH {
            let parent = self.parent(current)?;
            if parent.name.eq_ignore_ascii_case("sdkhost")
                || starts_with_ignore_ascii_case(&parent.name, "sdkhost-")
                || parent.name.eq_ignore_ascii_case("ptyhost")
                || starts_with_ignore_ascii_case(&parent.name, "ptyhost-")
                || parent.name.eq_ignore_ascii_case("sessiondock")
                || starts_with_ignore_ascii_case(&parent.name, "sessiondock-")
            {
                return None;
            }
            let is_main = if parent.name.eq_ignore_ascii_case("kiro")
                || starts_with_ignore_ascii_case(&parent.name, "kiro-")
            {
                include_sdk_hosts
                    || self
                        .cmdline(current)
                        .is_none_or(|cmd| !is_kiro_acp_cmd(&cmd))
            } else if parent.name.eq_ignore_ascii_case("opencode") {
                self.cmdline(current)
                    .is_none_or(|cmd| !is_opencode_service_cmd(&cmd))
            } else if is_grok_agent_host_head(&parent.name) {
                include_sdk_hosts
                    || self
                        .cmdline(current)
                        .is_none_or(|cmd| is_grok_agent_host_tui_cmd(&cmd))
            } else {
                cli_comm(&parent.name)
                    || self.cmdline(current).is_some_and(|cmd| {
                        is_cli(&cmd)
                            || (include_sdk_hosts
                                && (is_kiro_acp_cmd(&cmd)
                                    || is_grok_agent_host_head(cli_head(argv0_of(&cmd)))))
                    })
            };
            if is_main {
                return Some(current);
            }
            if parent.ppid <= 1 || parent.ppid == current {
                return None;
            }
            current = parent.ppid;
        }
        None
    }

    /// Whether `pid` or one of its ancestors within `ANCESTRY_DEPTH` is
    /// `sdkhost` (which hosts Native SDK processes such as `kiro-cli acp`),
    /// stopping at an enclosing `ptyhost` or `sessiondock` host boundary.
    pub fn is_sdkhost_descendant(&self, pid: u32) -> bool {
        let mut current = pid;
        for _ in 0..ANCESTRY_DEPTH {
            if let Some(cmd) = self.cmdline(current) {
                let argv0 = cli_head(argv0_of(&cmd));
                if argv0.eq_ignore_ascii_case("sdkhost")
                    || starts_with_ignore_ascii_case(argv0, "sdkhost-")
                {
                    return true;
                }
                if argv0.eq_ignore_ascii_case("ptyhost")
                    || starts_with_ignore_ascii_case(argv0, "ptyhost-")
                    || argv0.eq_ignore_ascii_case("sessiondock")
                    || starts_with_ignore_ascii_case(argv0, "sessiondock-")
                {
                    return false;
                }
            }
            let Some(parent) = self.parent(current) else {
                break;
            };
            if parent.name.eq_ignore_ascii_case("sdkhost")
                || starts_with_ignore_ascii_case(&parent.name, "sdkhost-")
            {
                return true;
            }
            if parent.name.eq_ignore_ascii_case("ptyhost")
                || starts_with_ignore_ascii_case(&parent.name, "ptyhost-")
                || parent.name.eq_ignore_ascii_case("sessiondock")
                || starts_with_ignore_ascii_case(&parent.name, "sessiondock-")
            {
                return false;
            }
            if parent.ppid <= 1 || parent.ppid == current {
                break;
            }
            current = parent.ppid;
        }
        false
    }

    /// This pid is a session's CLI main process
    /// (`claude`/`codex`/`grok`/`kiro-cli chat` itself). The pane-ownership walks stop at one
    /// above their starting process, even at a host root: a `grok -p` or `codex
    /// exec` a pane's Claude spawned sits in that pane's process tree, but
    /// the console is the parent CLI's, not the grandchild session's.
    pub fn is_cli_process(&self, pid: u32) -> bool {
        self.cmdline(pid).is_some_and(|cmd| is_cli(&cmd))
    }

    /// Some process runs under a tmux server with no
    /// other CLI main process between them.
    pub fn in_tmux(&self, pids: &[i64]) -> bool {
        pids.iter().any(|pid| {
            let mut current = pid.unsigned_abs() as u32;
            for step in 0..CLI_ANCESTOR_DEPTH {
                let Some(parent) = self.parent(current) else {
                    break;
                };
                if parent.name.starts_with("tmux") {
                    return true;
                }
                if step > 0 && self.is_cli_process(current) {
                    break;
                }
                if parent.ppid <= 1 {
                    break;
                }
                current = parent.ppid;
            }
            false
        })
    }

    /// Some CLI main
    /// process is, or descends from, a managed host's session root with no
    /// other CLI main process between them (`procs.ancestor_matches` /
    /// `descendant_of` with the `is_cli_process` barrier).
    pub fn hosted(&self, pids: &[i64], roots: &BTreeSet<u32>) -> bool {
        if roots.is_empty() {
            return false;
        }
        pids.iter().filter(|pid| **pid > 0).any(|pid| {
            let mut current = pid.unsigned_abs() as u32;
            for step in 0..ANCESTRY_DEPTH {
                // The host root may be the parent CLI itself. Its descendants
                // cannot borrow that console merely by reaching the root.
                if step > 0 && self.is_cli_process(current) {
                    break;
                }
                if roots.contains(&current) {
                    return true;
                }
                match self.parent(current) {
                    Some(parent) if parent.ppid > 1 => current = parent.ppid,
                    _ => break,
                }
            }
            false
        })
    }
}

fn empty_cmdline() -> Arc<str> {
    static EMPTY: std::sync::OnceLock<Arc<str>> = std::sync::OnceLock::new();
    EMPTY.get_or_init(|| Arc::from("")).clone()
}

fn empty_spawn_env() -> Arc<BTreeMap<String, String>> {
    static EMPTY: std::sync::OnceLock<Arc<BTreeMap<String, String>>> = std::sync::OnceLock::new();
    EMPTY.get_or_init(|| Arc::new(BTreeMap::new())).clone()
}

fn parse_codex_app_server(bytes: &[u8]) -> bool {
    let mut args = bytes.split(|byte| *byte == 0);
    let Some(exe) = args.next() else {
        return false;
    };
    let is_codex = match std::str::from_utf8(exe) {
        Ok(text) => cli_family(text) == Some("codex"),
        Err(_) => cli_family(&String::from_utf8_lossy(exe)) == Some("codex"),
    };
    if !is_codex {
        return false;
    }
    while let Some(arg) = args.next() {
        match arg {
            b"-c" | b"--config" | b"--enable" | b"--disable" => {
                if args.next().is_none() {
                    return false;
                }
            }
            _ if arg.starts_with(b"--config=")
                || arg.starts_with(b"--enable=")
                || arg.starts_with(b"--disable=")
                || (arg.starts_with(b"-c") && arg.len() > 2) => {}
            _ => return arg == b"app-server",
        }
    }
    false
}

/// `pid (comm) state ppid …` → `(comm, ppid)`; comm may hold spaces/parens.
pub fn parse_parent(stat: &str) -> Option<Parent> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    if close < open {
        return None;
    }
    let ppid = stat[close + 1..]
        .split_ascii_whitespace()
        .nth(1)?
        .parse()
        .ok()?;
    Some(Parent {
        name: Arc::from(&stat[open + 1..close]),
        ppid,
    })
}

/// Field 22 (start ticks) located after the last `)`.
fn parse_start_ticks(stat: &str) -> Option<u64> {
    let close = stat.rfind(')')?;
    stat[close + 1..]
        .split_ascii_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

/// A bare `claude` (no session id anywhere): paired later by cwd + start time.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BareClaude {
    pub cwd: String,
    pub started: f64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ScanStats {
    pub processes: usize,
    pub matched: usize,
    pub elapsed_ms: u64,
}

/// One completed scan. Positive pids are CLI main processes,
/// negative ones related helpers.
pub struct Scan {
    /// External ACP observations, never stoppable/takeover process PIDs.
    pub kiro_acp: BTreeMap<String, BTreeSet<u32>>,
    /// Lowercase session id → owning pids.
    pub sids: BTreeMap<String, BTreeSet<i64>>,
    /// Open session file → holders (`pid` main, `-pid` helper).
    pub paths: BTreeMap<String, BTreeSet<i64>>,
    pub bare_claude: BTreeMap<u32, BareClaude>,
    /// Bare Droid uses the same cwd/start-time rule as Claude.
    pub bare_droid: BTreeMap<u32, BareClaude>,
    /// OpenCode processes (cwd + start). OpenCode keeps no per-session file
    /// or id a process exposes, so only spawner discovery pairs them, by cwd
    /// and birth order.
    pub opencode: BTreeMap<u32, BareClaude>,
    pub stats: ScanStats,
    pub completed: Instant,
    pub tree: Arc<ProcTree>,
}

fn build_identity_key(source: &str, sid: &str) -> Box<str> {
    if sid.is_empty() {
        return Box::from("");
    }
    let sid_lower = sid.to_ascii_lowercase();
    if matches!(source, "agy" | "kiro" | "opencode") {
        let mut out = String::with_capacity(source.len() + 1 + sid_lower.len());
        out.push_str(source);
        out.push(':');
        out.push_str(&sid_lower);
        out.into_boxed_str()
    } else {
        sid_lower.into_boxed_str()
    }
}

/// The list-row fields the scan pairs processes with.
#[derive(Clone, Debug)]
pub struct SessionRow {
    pub uid: String,
    pub source: String,
    pub sid: String,
    /// Native spawned descendants represented inside this session's list row.
    pub agent_ids: Vec<String>,
    pub path: String,
    pub cwd: Option<String>,
    pub created: String,
    pub forked_from_id: String,
    /// Claude row whose JSONL this session continued into (the row's
    /// `continued_in` uid); the continued session inherits this row's pane.
    pub continued_in: Option<String>,
    identity_key: Box<str>,
    created_ts: Option<f64>,
}

impl PartialEq for SessionRow {
    fn eq(&self, other: &Self) -> bool {
        self.uid == other.uid
            && self.source == other.source
            && self.sid == other.sid
            && self.agent_ids == other.agent_ids
            && self.path == other.path
            && self.cwd == other.cwd
            && self.created == other.created
            && self.forked_from_id == other.forked_from_id
            && self.continued_in == other.continued_in
    }
}

impl Eq for SessionRow {}

impl SessionRow {
    pub fn from_value(row: &Value) -> Option<Self> {
        let text = |key: &str| row[key].as_str().unwrap_or("").to_owned();
        let uid = row["uid"].as_str()?;
        if uid.is_empty() {
            return None;
        }
        let source = text("source");
        let sid = row["sid"]
            .as_str()
            .filter(|sid| !sid.is_empty())
            .or_else(|| row["session_id"].as_str())
            .unwrap_or("")
            .to_owned();
        let created = text("created");
        let identity_key = build_identity_key(&source, &sid);
        let created_ts = parse_created(&created);
        Some(Self {
            uid: uid.to_owned(),
            source,
            sid,
            path: text("path"),
            agent_ids: row["agent_items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|agent| agent["id"].as_str().map(str::to_owned))
                .collect(),
            cwd: row["cwd"]
                .as_str()
                .filter(|cwd| !cwd.is_empty())
                .map(str::to_owned),
            created,
            forked_from_id: text("forked_from_id"),
            continued_in: row["continued_in"]
                .as_str()
                .filter(|target| !target.is_empty())
                .map(str::to_owned),
            identity_key,
            created_ts,
        })
    }

    pub fn from_list(document: &Value) -> Vec<Self> {
        document["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Self::from_value)
            .collect()
    }

    pub(crate) fn identity_key(&self) -> &str {
        &self.identity_key
    }

    pub(crate) fn sid_lower(&self) -> &str {
        match self.source.as_str() {
            "agy" | "kiro" | "opencode" if !self.sid.is_empty() => self
                .identity_key
                .split_once(':')
                .map_or(&self.identity_key, |(_, rest)| rest),
            _ => &self.identity_key,
        }
    }

    pub(crate) fn created_ts(&self) -> Option<f64> {
        self.created_ts
    }
}

/// Scan over one process tree.
pub fn scan(tree: Arc<ProcTree>, grok_active: Option<&Path>, roots: &SessionRoots) -> Scan {
    let started = Instant::now();
    let mut sids: BTreeMap<String, BTreeSet<i64>> = BTreeMap::new();
    let mut paths: BTreeMap<String, BTreeSet<i64>> = BTreeMap::new();
    let mut bare_claude = BTreeMap::new();
    let mut bare_droid = BTreeMap::new();
    let mut kiro_acp: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    let mut opencode = BTreeMap::new();
    let mut stats = ScanStats::default();
    let entries = tree.pids();
    if let Some(shared) = &tree.shared_memo {
        let alive: std::collections::HashSet<u32> = entries.iter().copied().collect();
        let mut memo = lock(shared);
        memo.spawn_env.retain(|pid, _| alive.contains(pid));
        #[cfg(unix)]
        memo.pid_uids.retain(|pid, _| alive.contains(pid));
    }
    stats.processes = entries.len();
    let mut cmd_buf = Vec::with_capacity(512);
    let mut path_buf = PathBuf::with_capacity(tree.root.as_os_str().len() + 32);
    let mut scanned_cmds: Vec<(u32, Option<Arc<str>>, bool)> = Vec::with_capacity(entries.len());
    for &pid in &entries {
        let pid_str = PidStr::new(pid);
        path_buf.clear();
        path_buf.push(&tree.root);
        path_buf.push(pid_str.as_str());
        path_buf.push("cmdline");
        if read_proc_file(&path_buf, &mut cmd_buf).is_err() {
            scanned_cmds.push((pid, None, false));
            continue;
        }
        if cmd_buf.is_empty() {
            scanned_cmds.push((pid, Some(empty_cmdline()), false));
        } else {
            let daemon = parse_codex_app_server(&cmd_buf);
            for byte in &mut cmd_buf {
                if *byte == 0 {
                    *byte = b' ';
                }
            }
            let text = match std::str::from_utf8(&cmd_buf) {
                Ok(valid) => Arc::from(valid),
                Err(_) => Arc::from(String::from_utf8_lossy(&cmd_buf).as_ref()),
            };
            scanned_cmds.push((pid, Some(text), daemon));
        }
    }
    {
        let mut memo = lock(&tree.memo);
        memo.cmdlines.reserve(scanned_cmds.len());
        memo.codex_app_servers.reserve(scanned_cmds.len());
        for &(pid, ref cmd, daemon) in &scanned_cmds {
            memo.cmdlines.insert(pid, cmd.clone());
            memo.codex_app_servers.insert(pid, daemon);
        }
    }
    let mut resolved_agy_dirs: Option<Option<(PathBuf, PathBuf)>> = None;
    for (pid, cmd, _) in scanned_cmds {
        let Some(cmd) = cmd else {
            continue;
        };
        if cmd.is_empty() {
            continue;
        }
        let argv0 = argv0_of(&cmd);
        if cli_head(argv0).eq_ignore_ascii_case("opencode") && !is_opencode_service_cmd(&cmd) {
            let args: Vec<_> = cmd.split_ascii_whitespace().skip(1).collect();
            if let Some(sid) = process_links::linux::opencode_session(&args) {
                sids.entry(format!("opencode:{}", sid.to_ascii_lowercase()))
                    .or_default()
                    .insert(i64::from(pid));
            }
            let pid_str = PidStr::new(pid);
            path_buf.clear();
            path_buf.push(&tree.root);
            path_buf.push(pid_str.as_str());
            path_buf.push("cwd");
            if let Ok(target) = std::fs::read_link(&path_buf)
                && let Some(started) = tree.started_at(pid)
            {
                opencode.insert(
                    pid,
                    BareClaude {
                        cwd: resolve_path(&target.to_string_lossy()),
                        started,
                    },
                );
            }
        }
        let cmd_bytes = cmd.as_bytes();
        // Current Grok TUIs exec a versioned agent-host binary. Its foreground
        // process holds the per-session lease; the shared Node daemon holds
        // session.sqlite and writer locks even when it represents an SDK.
        if roots.grok_agent_host.is_some()
            && is_grok_agent_host_tui_cmd(&cmd)
            && (!tree.is_sdkhost_descendant(pid)
                || tree
                    .parent(pid)
                    .and_then(|parent| tree.sdk_host_cli_ancestor(parent.ppid))
                    .is_some())
            && let Ok(fds) = std::fs::read_dir(tree.pid_dir(pid).join("fd"))
        {
            for fd in fds.flatten() {
                if let Ok(target) = std::fs::read_link(fd.path())
                    && let Some(sid) = roots.grok_lease_sid(&target)
                {
                    sids.entry(sid).or_default().insert(i64::from(pid));
                }
            }
        }
        if !KEYWORDS
            .iter()
            .any(|keyword| contains_ignore_ascii_case(cmd_bytes, keyword.as_bytes()))
        {
            continue;
        }
        let main = is_cli(&cmd);
        if tree.is_sdkhost_descendant(pid) {
            // A CLI launched by another CLI (such as `agy -p`, `droid exec`,
            // `codex exec`, `claude -p`, `grok -p`, `kiro-cli`, `codebuddy`)
            // can own its own native session even when the parent CLI is hosted
            // by sdkhost. Direct sdkhost-hosted CLIs have no CLI ancestor below
            // sdkhost and remain owned exclusively by their SDK adapter.
            let nested_cli = (main || is_kiro_acp_cmd(&cmd))
                && tree
                    .parent(pid)
                    .and_then(|parent| tree.sdk_host_cli_ancestor(parent.ppid))
                    .is_some();
            if !nested_cli {
                continue;
            }
        }
        // V3 chat (including first headless launches without --resume-id)
        // delegates native execution to an ACP child. Its own open log names
        // the session; attribute that evidence to the enclosing Kiro CLI only.
        if is_kiro_acp_cmd(&cmd) {
            let observed = kiro::sessions(&tree, pid);
            let cli = tree.cli_ancestor(pid).filter(|owner| {
                tree.cmdline(*owner)
                    .is_some_and(|cmd| cli_family(argv0_of(&cmd)) == Some("kiro"))
            });
            if let Some(owner) = cli {
                let explicit = tree
                    .cmdline(owner)
                    .map(|cmd| kiro_resume_sids(&cmd))
                    .unwrap_or_default();
                let identities = if explicit.is_empty() {
                    observed
                } else {
                    explicit
                };
                if identities.len() == 1 {
                    for sid in identities {
                        sids.entry(format!("kiro:{sid}"))
                            .or_default()
                            .insert(i64::from(owner));
                    }
                }
            } else {
                for sid in observed {
                    kiro_acp.entry(sid).or_default().insert(pid);
                }
            }
            continue;
        }
        if !main && cli_family(argv0) == Some("kiro") && tree.cli_ancestor(pid).is_none() {
            continue;
        }
        stats.matched += 1;
        // The id in a resume command is this process's authoritative identity:
        // an inherited `CLAUDE_CODE_SESSION_ID` from an older session must not
        // mark both sessions live.
        let kiro = main && cli_family(argv0) == Some("kiro");
        let agy = main && cli_family(argv0) == Some("agy");
        let cmd_sids = if kiro {
            let explicit = kiro_resume_sids(&cmd);
            if explicit.is_empty() {
                let observed = kiro::sessions(&tree, pid);
                if observed.len() == 1 {
                    observed
                } else {
                    BTreeSet::new()
                }
            } else {
                explicit
            }
        } else if main && cli_family(argv0) == Some("claude") {
            claude::session_id(&tree, pid)
                .map(|sid| BTreeSet::from([sid]))
                .unwrap_or_else(|| command_sids(&cmd))
        } else if agy {
            agy_command_sids(&cmd)
        } else if main && cli_family(argv0) == Some("droid") {
            droid::command_sids(&cmd)
        } else if main && cli_family(argv0) == Some("omp") {
            omp_command_sids(&cmd)
        } else {
            command_sids(&cmd)
        };
        for sid in &cmd_sids {
            let holder = if main {
                i64::from(pid)
            } else if let Some(owner) = tree.cli_ancestor(pid) {
                i64::from(owner)
            } else {
                i64::from(pid)
            };
            let key = if kiro {
                format!("kiro:{sid}")
            } else if agy {
                format!("agy:{sid}")
            } else {
                sid.clone()
            };
            sids.entry(key).or_default().insert(holder);
        }
        let directory = tree.pid_dir(pid);
        let head = argv0.rsplit('/').next().unwrap_or(argv0);
        if main
            && matches!(head, "claude" | "droid")
            && cmd_sids.is_empty()
            && let Ok(target) = std::fs::read_link(directory.join("cwd"))
            && let Some(started) = tree.started_at(pid)
        {
            let bare = if head == "droid" {
                &mut bare_droid
            } else {
                &mut bare_claude
            };
            bare.insert(
                pid,
                BareClaude {
                    cwd: resolve_path(&target.to_string_lossy()),
                    started,
                },
            );
        }
        if let Ok(bytes) = std::fs::read(directory.join("environ")) {
            for entry in bytes.split(|byte| *byte == 0) {
                let Some((prefix, family)) = ENV_FAMILY
                    .iter()
                    .find(|(prefix, _)| entry.starts_with(prefix.as_bytes()))
                else {
                    continue;
                };
                let env_sid = String::from_utf8_lossy(&entry[prefix.len()..])
                    .trim()
                    .to_ascii_lowercase();
                // An inherited id only counts when a live CLI owns it: orphan
                // helpers left by setsid/nohup after the CLI exited, and a
                // `grok -p` carrying its parent Claude's id, count for nothing.
                let Some(owner) = env_owner(&tree, pid, main, argv0, &cmd_sids, family, &env_sid)
                else {
                    continue;
                };
                sids.entry(env_sid).or_default().insert(i64::from(owner));
            }
        }
        let Ok(fds) = std::fs::read_dir(directory.join("fd")) else {
            continue;
        };
        let agy_dirs = if main && cli_family(argv0) == Some("agy") {
            resolved_agy_dirs
                .get_or_insert_with(|| roots.agy_dirs())
                .as_ref()
        } else {
            None
        };
        for entry in fds.flatten() {
            let Ok(target) = std::fs::read_link(entry.path()) else {
                continue;
            };
            if let Some((conversations, presence)) = agy_dirs
                && let Some(sid) = SessionRoots::agy_sid_in(conversations, presence, &target)
            {
                sids.entry(format!("agy:{}", sid.to_ascii_lowercase()))
                    .or_default()
                    .insert(i64::from(pid));
            }
            let target = target.to_string_lossy();
            if roots.holds(&target) {
                let holder = if main {
                    i64::from(pid)
                } else {
                    -i64::from(pid)
                };
                let holders = paths.entry(target.into_owned()).or_default();
                holders.insert(holder);
            }
        }
    }
    for (pid, sid) in droid::identities(&tree, &bare_droid) {
        sids.entry(sid).or_default().insert(i64::from(pid));
        bare_droid.remove(&pid);
    }
    if let Some(file) = grok_active {
        note_grok_sessions(&mut sids, file, &tree);
    }
    stats.elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    Scan {
        kiro_acp,
        sids,
        paths,
        bare_claude,
        bare_droid,
        opencode,
        stats,
        completed: Instant::now(),
        tree,
    }
}

/// Whether an environment session id is this CLI's own.
fn env_owner(
    tree: &ProcTree,
    pid: u32,
    main: bool,
    argv0: &str,
    cmd_sids: &BTreeSet<String>,
    env_family: &str,
    env_sid: &str,
) -> Option<u32> {
    if main && !cmd_sids.is_empty() && !cmd_sids.contains(env_sid) {
        return None;
    }
    let owner = if main { pid } else { tree.cli_ancestor(pid)? };
    let proc_family = if main {
        cli_family(argv0)
    } else {
        tree.cmdline(owner)
            .and_then(|cmd| cli_family(argv0_of(&cmd)))
    };
    if proc_family == Some("grok") && env_family != "grok" {
        return None;
    }
    if main && proc_family.is_some_and(|family| family != env_family) {
        return None;
    }
    Some(owner)
}

/// Grok's active list supplies display hints, never process-control PIDs.
fn note_grok_sessions(sids: &mut BTreeMap<String, BTreeSet<i64>>, file: &Path, tree: &ProcTree) {
    let Some(data) = std::fs::read(file)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    else {
        return;
    };
    let entries = match &data {
        Value::Array(entries) => entries.clone(),
        Value::Object(_) => data["sessions"].as_array().cloned().unwrap_or_default(),
        _ => Vec::new(),
    };
    for entry in entries {
        // Grok can leave registrations behind after exit. A recorded PID
        // that is gone or a zombie cannot keep an otherwise stopped session
        // live. Keep legacy PID-less hints and never turn this file into
        // process-control authority.
        if let Some(pid) = entry.get("pid").and_then(Value::as_u64)
            && let Ok(pid) = u32::try_from(pid)
            && !process_stamp(tree.root(), pid).is_some_and(|(state, _)| state != 'Z')
        {
            continue;
        }
        let sid = match &entry {
            Value::Object(_) => entry["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .or_else(|| entry["session_id"].as_str())
                .map(str::to_owned),
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        };
        if let Some(sid) = sid.filter(|sid| !sid.is_empty()) {
            sids.entry(sid.to_ascii_lowercase()).or_default();
        }
    }
}

/// Live uids in list order and the pids each
/// one owns after Codex fork-chain folding.
pub struct ActiveProcesses {
    pub uids: Vec<String>,
    pub owned: IndexMap<String, Vec<i64>>,
}

impl Scan {
    /// Accounting/launch evidence includes independently observed ACP owners.
    /// Keep these out of pids_of: observation never grants CLI control rights.
    pub fn attribution_processes(&self, sessions: &[SessionRow]) -> IndexMap<String, Vec<i64>> {
        let active = self.active_processes(sessions);
        self.attribution_from_active(sessions, &active)
    }

    pub fn attribution_from_active(
        &self,
        sessions: &[SessionRow],
        active: &ActiveProcesses,
    ) -> IndexMap<String, Vec<i64>> {
        let mut owned = active.owned.clone();
        if self.kiro_acp.is_empty() {
            return owned;
        }
        let mut identities: BTreeMap<u32, BTreeSet<&str>> = BTreeMap::new();
        for (sid, pids) in &self.kiro_acp {
            for pid in pids {
                identities.entry(*pid).or_default().insert(sid);
            }
        }
        for session in sessions.iter().filter(|row| row.source == "kiro") {
            if let Some(pids) = self.kiro_acp.get(session.sid_lower()) {
                owned.entry(session.uid.clone()).or_default().extend(
                    pids.iter()
                        .filter(|pid| identities[pid].len() == 1)
                        .map(|pid| i64::from(*pid)),
                );
            }
        }
        owned
    }

    /// Holders of the session file and of any
    /// JSONL under a Grok session directory (`events.jsonl` for `grok -p`).
    pub(crate) fn session_path_pids(&self, session: &SessionRow) -> BTreeSet<i64> {
        let mut scratch = String::new();
        let mut found = BTreeSet::new();
        self.extend_session_path_pids(session, &mut scratch, &mut found);
        found
    }

    fn extend_session_path_pids(
        &self,
        session: &SessionRow,
        scratch: &mut String,
        found: &mut BTreeSet<i64>,
    ) {
        if self.paths.is_empty() || session.source == "kiro" || session.path.is_empty() {
            return;
        }
        if let Some(pids) = self.paths.get(&session.path) {
            found.extend(pids);
        }
        let trimmed = session.path.trim_end_matches('/');
        scratch.clear();
        scratch.push_str(trimmed);
        scratch.push('/');
        for (held, pids) in self.paths.range::<str, _>((
            std::ops::Bound::Included(scratch.as_str()),
            std::ops::Bound::Unbounded,
        )) {
            if !held.starts_with(scratch.as_str()) {
                break;
            }
            found.extend(pids);
        }
        if session.source == "omp" {
            let path = Path::new(trimmed);
            if let (Some(parent), Some(name)) = (
                path.parent().and_then(|p| p.to_str()),
                path.file_name().and_then(|n| n.to_str()),
            ) {
                scratch.clear();
                scratch.push_str(parent);
                if !parent.ends_with('/') {
                    scratch.push('/');
                }
                scratch.push('.');
                scratch.push_str(name);
                scratch.push_str(".lock.os");
                if let Some(pids) = self.paths.get(scratch.as_str()) {
                    found.extend(pids);
                }
                scratch.clear();
                scratch.push_str(trimmed);
                scratch.push_str(".lock.os");
                if let Some(pids) = self.paths.get(scratch.as_str()) {
                    found.extend(pids);
                }
            }
            if let Some(stem) = trimmed.strip_suffix(".jsonl") {
                scratch.clear();
                scratch.push_str(stem);
                scratch.push('/');
                for (held, pids) in self.paths.range::<str, _>((
                    std::ops::Bound::Included(scratch.as_str()),
                    std::ops::Bound::Unbounded,
                )) {
                    if !held.starts_with(scratch.as_str()) {
                        break;
                    }
                    found.extend(pids);
                }
            }
        }
    }

    /// A bare Claude or Droid in the same-source session's cwd that
    /// started within 5 s before to 30 s after the session was created.
    fn bare_session_pids(&self, session: &SessionRow) -> BTreeSet<i64> {
        let mut found = BTreeSet::new();
        self.extend_bare_session_pids(session, &mut found);
        found
    }

    fn extend_bare_session_pids(&self, session: &SessionRow, found: &mut BTreeSet<i64>) {
        let processes = match session.source.as_str() {
            "claude" => &self.bare_claude,
            "droid" => &self.bare_droid,
            _ => return,
        };
        if processes.is_empty() {
            return;
        }
        let Some(cwd) = session.cwd.as_deref() else {
            return;
        };
        let Some(created) = session.created_ts() else {
            return;
        };
        if !processes
            .values()
            .any(|bare| (-5.0..=30.0).contains(&(created - bare.started)))
        {
            return;
        }
        let cwd = resolve_path(&expand_user(cwd));
        for (pid, bare) in processes {
            let delta = created - bare.started;
            if bare.cwd == cwd && (-5.0..=30.0).contains(&delta) {
                found.insert(i64::from(*pid));
            }
        }
    }

    /// Positive pids are CLI main processes, negative related helpers.
    pub fn pids_of(&self, session: &SessionRow) -> BTreeSet<i64> {
        let mut scratch = String::new();
        self.pids_of_with_scratch(session, &mut scratch)
    }

    fn pids_of_with_scratch(&self, session: &SessionRow, scratch: &mut String) -> BTreeSet<i64> {
        let mut found = BTreeSet::new();
        if !self.sids.is_empty()
            && !session.sid.is_empty()
            && let Some(pids) = self.sids.get(session.identity_key())
        {
            found.extend(pids);
        }
        self.extend_session_path_pids(session, scratch, &mut found);
        self.extend_bare_session_pids(session, &mut found);
        if session.source == "codex" {
            // One app-server can hold many independent threads. Its file
            // descriptors never grant permission to terminate that daemon.
            found.retain(|pid| !self.tree.is_codex_app_server(pid.unsigned_abs() as u32));
        }
        found
    }

    /// A listed Grok session id counts even without a pid.
    pub fn is_live(&self, session: &SessionRow) -> bool {
        if session.source == "kiro" && self.kiro_acp.contains_key(session.sid_lower()) {
            return true;
        }
        if matches!(session.source.as_str(), "codex" | "kiro") {
            return !self.pids_of(session).is_empty();
        }
        let sid = session.identity_key();
        (!sid.is_empty() && self.sids.contains_key(sid))
            || !self.session_path_pids(session).is_empty()
            || !self.bare_session_pids(session).is_empty()
    }

    /// The earliest CLI main process start among `pids`.
    pub fn started_at(&self, pids: &[i64]) -> Option<f64> {
        pids.iter()
            .filter(|pid| **pid > 0)
            .map(|pid| pid.unsigned_abs() as u32)
            .filter(|pid| self.tree.cmdline(*pid).is_some_and(|cmd| is_cli(&cmd)))
            .filter_map(|pid| self.tree.started_at(pid))
            .reduce(f64::min)
    }

    /// A process held by a Codex fork and its
    /// ancestors belongs to the deepest fork only; unrelated sessions sharing
    /// a helper signal keep it.
    pub fn active_processes(&self, sessions: &[SessionRow]) -> ActiveProcesses {
        let mut raw: HashMap<&str, BTreeSet<i64>> = HashMap::new();
        let mut candidates: IndexMap<i64, IndexMap<&str, ()>> = IndexMap::new();
        let mut scratch = String::new();
        for session in sessions {
            let pids = self.pids_of_with_scratch(session, &mut scratch);
            if !pids.is_empty() {
                for &pid in &pids {
                    candidates
                        .entry(pid)
                        .or_default()
                        .insert(session.uid.as_str(), ());
                }
                raw.insert(session.uid.as_str(), pids);
            }
        }
        let mut owned: IndexMap<String, Vec<i64>> = IndexMap::new();
        if !candidates.is_empty() {
            let has_shared_pid = candidates.values().any(|uids| uids.len() > 1);
            if has_shared_pid {
                let rows: HashMap<&str, &SessionRow> = sessions
                    .iter()
                    .map(|session| (session.uid.as_str(), session))
                    .collect();
                let by_sid: HashMap<&str, &SessionRow> = sessions
                    .iter()
                    .filter(|session| session.source == "codex" && !session.sid.is_empty())
                    .map(|session| (session.sid.as_str(), session))
                    .collect();
                let ancestors: HashMap<&str, BTreeSet<String>> = candidates
                    .values()
                    .filter(|uids| uids.len() > 1)
                    .flat_map(|uids| uids.keys().copied())
                    .filter_map(|uid| Some((uid, codex_ancestor_sids(rows.get(uid)?, &by_sid))))
                    .collect();
                for (pid, uids) in &candidates {
                    for uid in uids.keys() {
                        let superseded = uids.len() > 1
                            && uids.keys().any(|other| {
                                uid != other
                                    && ancestors
                                        .get(other)
                                        .is_some_and(|chain| chain.contains(rows[uid].sid.as_str()))
                            });
                        if !superseded {
                            owned.entry((*uid).to_owned()).or_default().push(*pid);
                        }
                    }
                }
            } else {
                for (pid, uids) in &candidates {
                    for uid in uids.keys() {
                        owned.entry((*uid).to_owned()).or_default().push(*pid);
                    }
                }
            }
            for pids in owned.values_mut() {
                pids.sort_unstable();
                pids.dedup();
            }
        }
        let uids = sessions
            .iter()
            .filter(|session| {
                let uid = session.uid.as_str();
                if owned.get(uid).is_some_and(|pids| !pids.is_empty()) {
                    return true;
                }
                if raw.contains_key(uid) {
                    return false;
                }
                if session.source == "kiro" {
                    return self.kiro_acp.contains_key(session.sid_lower());
                }
                if session.source == "codex" || self.sids.is_empty() || session.sid.is_empty() {
                    return false;
                }
                self.sids.contains_key(session.identity_key())
            })
            .map(|session| session.uid.clone())
            .collect();
        ActiveProcesses { uids, owned }
    }
}

/// The fork chain a Codex rollback branch can
/// confirm within the current list.
pub(crate) fn codex_ancestor_sids(
    session: &SessionRow,
    by_sid: &HashMap<&str, &SessionRow>,
) -> BTreeSet<String> {
    let mut ancestors = BTreeSet::new();
    if session.source != "codex" {
        return ancestors;
    }
    let mut parent = session.forked_from_id.clone();
    while !parent.is_empty() && !ancestors.contains(&parent) {
        ancestors.insert(parent.clone());
        let Some(row) = by_sid.get(parent.as_str()) else {
            break;
        };
        parent = row.forked_from_id.clone();
    }
    ancestors
}

/// Expand the `~`/`~/` forms rows can carry.
fn expand_user(path: &str) -> String {
    if (path == "~" || path.starts_with("~/"))
        && let Some(home) = std::env::var_os("HOME")
    {
        return format!("{}{}", home.to_string_lossy(), &path[1..]);
    }
    path.to_owned()
}

/// Parse `created` (replace `Z` with `+00:00`) as a Unix timestamp.
/// Index rows always carry a zone (`…Z`); a naive
/// stamp is read as UTC here.
pub(crate) fn parse_created(created: &str) -> Option<f64> {
    if created.is_empty() {
        return None;
    }
    if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(created) {
        return Some(parsed.timestamp_micros() as f64 / 1e6);
    }
    let replaced;
    let text = if created.contains('Z') {
        replaced = created.replace('Z', "+00:00");
        if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(&replaced) {
            return Some(parsed.timestamp_micros() as f64 / 1e6);
        }
        replaced.as_str()
    } else {
        created
    };
    let naive = chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S"))
        .ok()?;
    Some(naive.and_utc().timestamp_micros() as f64 / 1e6)
}

#[derive(Debug, PartialEq, Eq)]
pub enum ScanError {
    /// No `/proc` process table on this target; nothing is inferred.
    UnsupportedPlatform,
    /// The scan thread failed.
    Failed,
}

#[derive(Debug, PartialEq, Eq)]
pub enum KillError {
    UnsupportedPlatform,
    UnsafeProcessRoot,
}

/// PIDs that accepted TERM, followed by the subset still present after the
/// TERM/KILL window. PID start ticks are rechecked before every signal so a
/// recycled PID is never touched.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct KillOutcome {
    pub killed: Vec<u32>,
    pub remaining: Vec<u32>,
}

fn process_stamp(root: &Path, pid: u32) -> Option<(char, u64)> {
    let stat = std::fs::read_to_string(root.join(pid.to_string()).join("stat")).ok()?;
    let close = stat.rfind(')')?;
    let mut fields = stat[close + 1..].split_ascii_whitespace();
    let state = fields.next()?.chars().next()?;
    let start = stat[close + 1..]
        .split_ascii_whitespace()
        .nth(19)?
        .parse()
        .ok()?;
    Some((state, start))
}

#[cfg(target_os = "linux")]
fn signal_if_same(root: &Path, pid: u32, start: u64, signal: i32) -> bool {
    if !matches!(process_stamp(root, pid), Some((state, current)) if state != 'Z' && current == start)
    {
        return false;
    }
    // SAFETY: `pid` is a positive process ID proven by the frozen proc scan;
    // start ticks were re-read immediately above to prevent PID-reuse kills.
    unsafe { libc::kill(pid as i32, signal) == 0 }
}

fn still_same(root: &Path, pid: u32, start: u64) -> bool {
    matches!(process_stamp(root, pid), Some((state, current)) if state != 'Z' && current == start)
}

impl std::fmt::Display for ScanError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::UnsupportedPlatform => "process table scan is unsupported on this platform",
            Self::Failed => "process table scan failed",
        })
    }
}

/// The shared scan for display: fresh or reused within the TTL.
pub struct ScanSnapshot {
    pub scan: Arc<Scan>,
    pub cached: bool,
    pub age: Duration,
}

/// TTL-cached, single-flight scanner: concurrent callers
/// wait for one scan and reuse it; `force` bypasses the TTL and coalesces:
/// a forced caller reuses a scan that started after its own request.
pub struct ProcScanner {
    root: PathBuf,
    grok_active: Option<PathBuf>,
    roots: SessionRoots,
    ttl: Duration,
    cached: Mutex<Option<Arc<Scan>>>,
    shared_memo: Arc<Mutex<SharedScanMemo>>,
    /// Held across one scan; holds the start time of the cached scan
    /// (`Scan::completed` is its completion time).
    refresh: tokio::sync::Mutex<Option<Instant>>,
}

impl ProcScanner {
    pub fn new(root: PathBuf, grok_active: Option<PathBuf>, roots: SessionRoots) -> Self {
        Self {
            root,
            grok_active,
            roots,
            ttl: TTL,
            cached: Mutex::new(None),
            shared_memo: Arc::new(Mutex::new(SharedScanMemo::default())),
            refresh: tokio::sync::Mutex::new(None),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn supported() -> bool {
        cfg!(target_os = "linux")
    }

    fn fresh(&self) -> Option<ScanSnapshot> {
        let cached = lock(&self.cached);
        let scan = cached.as_ref()?;
        let age = scan.completed.elapsed();
        (age <= self.ttl).then(|| ScanSnapshot {
            scan: scan.clone(),
            cached: true,
            age,
        })
    }

    /// The last completed scan whatever its age; `None` before the first one.
    pub fn last(&self) -> Option<Arc<Scan>> {
        lock(&self.cached).clone()
    }

    /// One synchronous scan of the tree (tests and the blocking worker).
    pub fn scan_blocking(&self) -> Scan {
        let tree = Arc::new(ProcTree::open_with_memo(
            self.root.clone(),
            Some(self.shared_memo.clone()),
        ));
        scan(tree, self.grok_active.as_deref(), &self.roots)
    }

    pub async fn snapshot(&self, force: bool) -> Result<ScanSnapshot, ScanError> {
        if !Self::supported() {
            return Err(ScanError::UnsupportedPlatform);
        }
        if !force && let Some(hit) = self.fresh() {
            return Ok(hit);
        }
        let requested = Instant::now();
        let mut started = self.refresh.lock().await;
        if !force && let Some(hit) = self.fresh() {
            return Ok(hit);
        }
        // A forced caller queued behind another scan reuses it when that
        // scan began after this request: it is as fresh as one of its own.
        if force
            && started.is_some_and(|at| at >= requested)
            && let Some(scan) = self.last()
        {
            let age = scan.completed.elapsed();
            return Ok(ScanSnapshot {
                scan,
                cached: true,
                age,
            });
        }
        let begun = Instant::now();
        let root = self.root.clone();
        let grok_active = self.grok_active.clone();
        let roots = self.roots.clone();
        let shared_memo = self.shared_memo.clone();
        let scan = tokio::task::spawn_blocking(move || {
            let tree = Arc::new(ProcTree::open_with_memo(root, Some(shared_memo)));
            scan(tree, grok_active.as_deref(), &roots)
        })
        .await
        .map_err(|_| ScanError::Failed)?;
        let scan = Arc::new(scan);
        *lock(&self.cached) = Some(scan.clone());
        *started = Some(begun);
        Ok(ScanSnapshot {
            scan,
            cached: false,
            age: Duration::ZERO,
        })
    }

    /// TERM the positively owned CLI main processes,
    /// wait up to six seconds, then KILL survivors. This is available only for
    /// the real Linux `/proc`; synthetic proc trees remain read-only fixtures.
    pub async fn kill_pids(&self, pids: &[i64]) -> Result<KillOutcome, KillError> {
        if !cfg!(target_os = "linux") {
            return Err(KillError::UnsupportedPlatform);
        }
        if self.root != Path::new("/proc") {
            return Err(KillError::UnsafeProcessRoot);
        }
        let mut targets: Vec<(u32, u64)> = pids
            .iter()
            .filter(|pid| **pid > 0)
            .filter_map(|pid| {
                let pid = *pid as u32;
                let (state, start) = process_stamp(&self.root, pid)?;
                (state != 'Z').then_some((pid, start))
            })
            .collect();
        targets.sort_unstable();
        targets.dedup();
        #[cfg(target_os = "linux")]
        let killed: Vec<(u32, u64)> = targets
            .into_iter()
            .filter(|(pid, start)| signal_if_same(&self.root, *pid, *start, libc::SIGTERM))
            .collect();
        #[cfg(not(target_os = "linux"))]
        let killed: Vec<(u32, u64)> = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        while tokio::time::Instant::now() < deadline
            && killed
                .iter()
                .any(|(pid, start)| still_same(&self.root, *pid, *start))
        {
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        #[cfg(target_os = "linux")]
        for (pid, start) in &killed {
            signal_if_same(&self.root, *pid, *start, libc::SIGKILL);
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        Ok(KillOutcome {
            killed: killed.iter().map(|(pid, _)| *pid).collect(),
            remaining: killed
                .iter()
                .filter(|(pid, start)| still_same(&self.root, *pid, *start))
                .map(|(pid, _)| *pid)
                .collect(),
        })
    }
}
