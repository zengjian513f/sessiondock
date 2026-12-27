//! Command-line, path, and session-identity matchers for `/proc` scanning.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use regex::Regex;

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
pub(super) const ENV_FAMILY: [(&str, &str); 3] = [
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
    pub(super) grok_agent_host: Option<PathBuf>,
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

    pub(super) fn grok_lease_sid(&self, path: &Path) -> Option<String> {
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

    pub(super) fn agy_dirs(&self) -> Option<(PathBuf, PathBuf)> {
        if let Some(dirs) = &self.agy_dirs {
            return Some(dirs.clone());
        }
        let home = self.agy_home.as_ref()?.canonicalize().ok()?;
        Some((home.join("conversations"), home.join("presence")))
    }

    pub(super) fn agy_sid_in(
        conversations: &Path,
        presence: &Path,
        target: &Path,
    ) -> Option<String> {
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

    pub(super) fn holds(&self, target: &str) -> bool {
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

pub(super) fn cli_head(argv0: &str) -> &str {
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

fn cli_head_bytes(argv0: &[u8]) -> &[u8] {
    let mut start = 0;
    let mut end = argv0.len();
    while start < end && argv0[start].is_ascii_whitespace() {
        start += 1;
    }
    while end > start && argv0[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    let trimmed = &argv0[start..end];
    let head = match trimmed.iter().rposition(|&b| b == b'/' || b == b'\\') {
        Some(pos) => &trimmed[pos + 1..],
        None => trimmed,
    };
    if head.len() >= 4 && head[head.len() - 4..].eq_ignore_ascii_case(b".exe") {
        &head[..head.len() - 4]
    } else {
        head
    }
}

pub(super) fn starts_with_ignore_ascii_case(haystack: &str, prefix: &str) -> bool {
    haystack
        .as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn starts_with_bytes_ci(haystack: &[u8], prefix: &[u8]) -> bool {
    haystack
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn contains_ignore_ascii_case(haystack: &[u8], needle: &[u8]) -> bool {
    needle.is_empty()
        || haystack
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}

#[inline]
fn has_alpha_boundary(bytes: &[u8], start: usize, len: usize) -> bool {
    let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphabetic();
    let end = start + len;
    let right_ok = end >= bytes.len() || !bytes[end].is_ascii_alphabetic();
    left_ok && right_ok
}

/// Single-pass ASCII case-insensitive keyword check over raw or space-delimited
/// cmdline bytes. Short / collision-prone keywords (`omp`, `agy`, `droid`,
/// `grok`) require ASCII non-alphabetic word boundaries so unrelated flags and
/// daemons (such as `gnome-keyring-daemon --components=...`, `android`, or
/// `ngrok`) are never misclassified as CLI candidates.
pub(super) fn has_cli_keyword_bytes(bytes: &[u8]) -> bool {
    let len = bytes.len();
    for i in 0..len {
        let rest = &bytes[i..];
        let hit = match bytes[i].to_ascii_lowercase() {
            b'c' => {
                starts_with_bytes_ci(rest, b"claude")
                    || starts_with_bytes_ci(rest, b"codex")
                    || starts_with_bytes_ci(rest, b"codebuddy")
            }
            b'g' => starts_with_bytes_ci(rest, b"grok") && has_alpha_boundary(bytes, i, 4),
            b'a' => starts_with_bytes_ci(rest, b"agy") && has_alpha_boundary(bytes, i, 3),
            b'k' => starts_with_bytes_ci(rest, b"kiro"),
            b'd' => starts_with_bytes_ci(rest, b"droid") && has_alpha_boundary(bytes, i, 5),
            b'o' => starts_with_bytes_ci(rest, b"omp") && has_alpha_boundary(bytes, i, 3),
            _ => false,
        };
        if hit {
            return true;
        }
    }
    false
}

/// Host infrastructure processes (`sdkhost`, `ptyhost`, `sessiondock`) are
/// never external CLIs or CLI helpers; skipping them before `environ`/`fd`
/// inspection avoids scanning host arguments that happen to name a source.
pub(super) fn is_host_infra_head_bytes(head: &[u8]) -> bool {
    head.eq_ignore_ascii_case(b"sdkhost")
        || starts_with_bytes_ci(head, b"sdkhost-")
        || head.eq_ignore_ascii_case(b"ptyhost")
        || starts_with_bytes_ci(head, b"ptyhost-")
        || head.eq_ignore_ascii_case(b"sessiondock")
        || starts_with_bytes_ci(head, b"sessiondock-")
}

/// Fast single-pass prefilter on raw `/proc/<pid>/cmdline` bytes (NUL-delimited)
/// before allocating an `Arc<str>`.
pub(super) fn is_scan_candidate_raw(raw: &[u8], check_grok_agent_host: bool) -> bool {
    let first_start = raw
        .iter()
        .position(|&b| b != 0 && !b.is_ascii_whitespace())
        .unwrap_or(raw.len());
    if first_start == raw.len() {
        return false;
    }
    let first_end = raw[first_start..]
        .iter()
        .position(|&b| b == 0 || b == b' ')
        .map_or(raw.len(), |offset| first_start + offset);
    let head = cli_head_bytes(&raw[first_start..first_end]);
    if is_host_infra_head_bytes(head) {
        return false;
    }
    if head.eq_ignore_ascii_case(b"opencode") {
        return true;
    }
    if check_grok_agent_host && starts_with_bytes_ci(head, b"agent-host-") {
        return true;
    }
    has_cli_keyword_bytes(raw)
}

/// Basename without directories or `.exe`, lowercase.
pub fn cli_name(argv0: &str) -> String {
    cli_head(argv0).to_ascii_lowercase()
}

pub(super) fn is_grok_agent_host_head(head: &str) -> bool {
    starts_with_ignore_ascii_case(head, "agent-host-")
}

pub(super) fn is_grok_agent_host_stdio_cmd(cmd: &str) -> bool {
    is_grok_agent_host_head(cli_head(argv0_of(cmd)))
        && cmd.split_ascii_whitespace().any(|arg| arg == "stdio")
}

pub(super) fn is_grok_agent_host_tui_cmd(cmd: &str) -> bool {
    is_grok_agent_host_head(cli_head(argv0_of(cmd)))
        && !cmd.split_ascii_whitespace().any(|arg| arg == "stdio")
}

pub(super) fn is_opencode_service_cmd(cmd: &str) -> bool {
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
pub(super) fn argv0_of(cmd: &str) -> &str {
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

pub(super) fn cli_comm(name: &str) -> bool {
    CLI_NAMES.contains(&name)
        || name.starts_with("codex-")
        || name.starts_with("claude-")
        || name.starts_with("kiro-")
}

pub(super) fn parse_codex_app_server(bytes: &[u8]) -> bool {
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
        .map(|trimmed| trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed))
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
pub(super) fn omp_command_sids(cmd: &str) -> BTreeSet<String> {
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
pub(super) fn agy_command_sids(cmd: &str) -> BTreeSet<String> {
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
pub(super) fn kiro_resume_sids(cmd: &str) -> BTreeSet<String> {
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

/// An existing path is canonicalized, a missing one is kept as spelled.
pub(crate) fn resolve_path(path: &str) -> String {
    std::fs::canonicalize(path)
        .map(|resolved| resolved.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_owned())
}

/// Expand the `~`/`~/` forms rows can carry.
pub(super) fn expand_user(path: &str) -> String {
    if (path == "~" || path.starts_with("~/"))
        && let Some(home) = std::env::var_os("HOME")
    {
        return format!("{}{}", home.to_string_lossy(), &path[1..]);
    }
    path.to_owned()
}

pub(super) fn build_identity_key(source: &str, sid: &str) -> Box<str> {
    if sid.is_empty() {
        return Box::from("");
    }
    let sid_lower = sid.to_ascii_lowercase();
    if cfg!(windows) || matches!(source, "agy" | "kiro" | "opencode") {
        let mut out = String::with_capacity(source.len() + 1 + sid_lower.len());
        out.push_str(source);
        out.push(':');
        out.push_str(&sid_lower);
        out.into_boxed_str()
    } else {
        sid_lower.into_boxed_str()
    }
}

/// Parse `created` (replace `Z` with `+00:00`) as a Unix timestamp.
/// Index rows always carry a zone (`…Z`); a naive stamp is read as UTC here.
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
