//! Process table scan, session attribution, and TTL-cached single-flight scanner.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Value;

#[cfg(target_os = "linux")]
use super::tree::{commit_kthread_cache, is_mature_kthread, prepare_kthread_skip_set};
use super::{
    claude, droid, kiro,
    matchers::{
        ENV_FAMILY, SessionRoots, agy_command_sids, argv0_of, build_identity_key, cli_family,
        cli_head, command_sids, expand_user, has_cli_keyword_bytes, is_cli,
        is_grok_agent_host_tui_cmd, is_kiro_acp_cmd, is_opencode_service_cmd,
        is_scan_candidate_raw, kiro_resume_sids, omp_command_sids, parse_codex_app_server,
        parse_created, resolve_path,
    },
    tree::{PidStr, ProcTree, SharedScanMemo, lock, process_stamp, read_proc_file},
};

/// Cache seconds after a scan completes; the TTL starts when the
/// scan finishes so a slow scan does not immediately expire its own result.
pub const TTL: Duration = Duration::from_secs(3);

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
    /// Exact Codex rollout UIDs observed in ChatGPT Desktop. Display-only:
    /// the shared app-server is never a CLI PID or a signal target.
    pub desktop: BTreeSet<String>,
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
            source
                if !self.sid.is_empty()
                    && (cfg!(windows) || matches!(source, "agy" | "kiro" | "opencode")) =>
            {
                self.identity_key
                    .split_once(':')
                    .map_or(&self.identity_key, |(_, rest)| rest)
            }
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
    let alive: HashSet<u32> = if tree.shared_memo.is_some() {
        entries.iter().copied().collect()
    } else {
        HashSet::new()
    };
    if let Some(shared) = &tree.shared_memo {
        let mut memo = lock(shared);
        memo.spawn_env.retain(|pid, _| alive.contains(pid));
        #[cfg(unix)]
        memo.pid_uids.retain(|pid, _| alive.contains(pid));
    }
    #[cfg(target_os = "linux")]
    let (skip_kthreads, full_kthread_refresh) = prepare_kthread_skip_set(&tree, &alive);
    #[cfg(target_os = "linux")]
    let track_kthreads = tree.root == Path::new("/proc") && tree.shared_memo.is_some();
    #[cfg(target_os = "linux")]
    let mut newly_verified_kthreads: Vec<u32> = Vec::new();

    stats.processes = entries.len();
    let check_grok_agent_host = roots.grok_agent_host.is_some();
    let mut cmd_buf = Vec::with_capacity(512);
    let mut env_buf = Vec::with_capacity(2048);
    let mut path_buf = PathBuf::with_capacity(tree.root.as_os_str().len() + 32);
    let mut candidate_cmds: Vec<(u32, Arc<str>, bool)> = Vec::new();
    let mut vanished_pids: Vec<u32> = Vec::new();
    let mut empty_cmds: HashSet<u32> = HashSet::new();
    let mut non_cli_arena: Vec<u8> = Vec::with_capacity(16 * 1024);
    let mut non_cli_spans: HashMap<u32, (u32, u32)> = HashMap::new();

    for &pid in &entries {
        #[cfg(target_os = "linux")]
        if skip_kthreads.contains(&pid) {
            empty_cmds.insert(pid);
            continue;
        }
        let pid_str = PidStr::new(pid);
        path_buf.clear();
        path_buf.push(&tree.root);
        path_buf.push(pid_str.as_str());
        path_buf.push("cmdline");
        if read_proc_file(&path_buf, &mut cmd_buf).is_err() {
            vanished_pids.push(pid);
            continue;
        }
        if cmd_buf.is_empty() {
            empty_cmds.insert(pid);
            #[cfg(target_os = "linux")]
            if track_kthreads {
                path_buf.pop();
                path_buf.push("stat");
                if is_mature_kthread(&tree, &path_buf) {
                    newly_verified_kthreads.push(pid);
                }
            }
            continue;
        }
        if is_scan_candidate_raw(&cmd_buf, check_grok_agent_host) {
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
            candidate_cmds.push((pid, text, daemon));
        } else {
            for byte in &mut cmd_buf {
                if *byte == 0 {
                    *byte = b' ';
                }
            }
            if let Ok(start) = u32::try_from(non_cli_arena.len())
                && let Ok(end) = u32::try_from(non_cli_arena.len() + cmd_buf.len())
            {
                non_cli_arena.extend_from_slice(&cmd_buf);
                non_cli_spans.insert(pid, (start, end));
            }
        }
    }
    #[cfg(target_os = "linux")]
    if track_kthreads {
        commit_kthread_cache(&tree, &newly_verified_kthreads, full_kthread_refresh);
    }
    {
        let mut memo = lock(&tree.memo);
        memo.empty_cmds = empty_cmds;
        memo.non_cli_arena = non_cli_arena;
        memo.non_cli_spans = non_cli_spans;
        memo.cmdlines
            .reserve(candidate_cmds.len() + vanished_pids.len());
        memo.codex_app_servers
            .reserve(candidate_cmds.len() + vanished_pids.len());
        for pid in vanished_pids {
            memo.cmdlines.insert(pid, None);
            memo.codex_app_servers.insert(pid, false);
        }
        for &(pid, ref cmd, daemon) in &candidate_cmds {
            memo.cmdlines.insert(pid, Some(cmd.clone()));
            memo.codex_app_servers.insert(pid, daemon);
        }
    }

    let mut resolved_agy_dirs: Option<Option<(PathBuf, PathBuf)>> = None;
    for (pid, cmd, _) in candidate_cmds {
        let argv0 = argv0_of(&cmd);
        let pid_str = PidStr::new(pid);
        if cli_head(argv0).eq_ignore_ascii_case("opencode") && !is_opencode_service_cmd(&cmd) {
            let args: Vec<_> = cmd.split_ascii_whitespace().skip(1).collect();
            if let Some(sid) = process_links::linux::opencode_session(&args) {
                sids.entry(format!("opencode:{}", sid.to_ascii_lowercase()))
                    .or_default()
                    .insert(i64::from(pid));
            }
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
        if check_grok_agent_host
            && is_grok_agent_host_tui_cmd(&cmd)
            && (!tree.is_sdkhost_descendant(pid)
                || tree
                    .parent(pid)
                    .and_then(|parent| tree.sdk_host_cli_ancestor(parent.ppid))
                    .is_some())
        {
            path_buf.clear();
            path_buf.push(&tree.root);
            path_buf.push(pid_str.as_str());
            path_buf.push("fd");
            if let Ok(fds) = std::fs::read_dir(&path_buf) {
                for fd in fds.flatten() {
                    if let Ok(target) = std::fs::read_link(fd.path())
                        && let Some(sid) = roots.grok_lease_sid(&target)
                    {
                        sids.entry(sid).or_default().insert(i64::from(pid));
                    }
                }
            }
        }
        if !has_cli_keyword_bytes(cmd_bytes) {
            continue;
        }
        let main = is_cli(&cmd);
        let kiro_acp_cmd = is_kiro_acp_cmd(&cmd);
        if tree.is_sdkhost_descendant(pid) {
            // A CLI launched by another CLI (such as `agy -p`, `droid exec`,
            // `codex exec`, `claude -p`, `grok -p`, `kiro-cli`, `codebuddy`)
            // can own its own native session even when the parent CLI is hosted
            // by sdkhost. Direct sdkhost-hosted CLIs have no CLI ancestor below
            // sdkhost and remain owned exclusively by their SDK adapter.
            if !main && !kiro_acp_cmd {
                continue;
            }
            let Some(parent) = tree.parent(pid) else {
                continue;
            };
            let Some(owner) = tree.sdk_host_cli_ancestor(parent.ppid) else {
                continue;
            };
            // Kiro V3 delegates ACP to a Node worker. Its open log belongs
            // to the hosted adapter, not to a second, external ACP owner.
            if kiro_acp_cmd
                && owner == parent.ppid
                && cmd
                    .split_ascii_whitespace()
                    .any(|arg| arg == "acp-server.js" || arg.ends_with("/acp-server.js"))
                && tree.cmdline(owner).is_some_and(|launcher| {
                    cli_family(argv0_of(&launcher)) == Some("kiro") && is_kiro_acp_cmd(&launcher)
                })
                && tree
                    .parent(owner)
                    .and_then(|p| tree.sdk_host_cli_ancestor(p.ppid))
                    .is_none()
            {
                continue;
            }
        }
        // V3 chat (including first headless launches without --resume-id)
        // delegates native execution to an ACP child. Its own open log names
        // the session; attribute that evidence to the enclosing Kiro CLI only.
        if kiro_acp_cmd {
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
        let family = cli_family(argv0);
        if !main && family == Some("kiro") && tree.cli_ancestor(pid).is_none() {
            continue;
        }
        stats.matched += 1;
        // The id in a resume command is this process's authoritative identity:
        // an inherited `CLAUDE_CODE_SESSION_ID` from an older session must not
        // mark both sessions live.
        let kiro = main && family == Some("kiro");
        let agy = main && family == Some("agy");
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
        } else if main && family == Some("claude") {
            claude::session_id(&tree, pid)
                .map(|sid| BTreeSet::from([sid]))
                .unwrap_or_else(|| command_sids(&cmd))
        } else if agy {
            agy_command_sids(&cmd)
        } else if main && family == Some("droid") {
            droid::command_sids(&cmd)
        } else if main && family == Some("omp") {
            omp_command_sids(&cmd)
        } else {
            command_sids(&cmd)
        };
        let mut helper_ancestor: Option<Option<u32>> = None;
        for sid in &cmd_sids {
            let holder = if main {
                i64::from(pid)
            } else if let Some(owner) =
                *helper_ancestor.get_or_insert_with(|| tree.cli_ancestor(pid))
            {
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
        let head = argv0.rsplit('/').next().unwrap_or(argv0);
        if main && matches!(head, "claude" | "droid") && cmd_sids.is_empty() {
            path_buf.clear();
            path_buf.push(&tree.root);
            path_buf.push(pid_str.as_str());
            path_buf.push("cwd");
            if let Ok(target) = std::fs::read_link(&path_buf)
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
        }
        // Only read `environ` when an ENV_FAMILY variable can produce a new attribution:
        // - Main CLIs only accept their own family from ENV_FAMILY and only if `cmd_sids` is empty.
        // - Helpers only attribute env IDs when they have a live CLI ancestor.
        let need_environ = if main {
            cmd_sids.is_empty() && matches!(family, Some("claude" | "codex" | "grok") | None)
        } else {
            helper_ancestor
                .get_or_insert_with(|| tree.cli_ancestor(pid))
                .is_some()
        };
        if need_environ {
            path_buf.clear();
            path_buf.push(&tree.root);
            path_buf.push(pid_str.as_str());
            path_buf.push("environ");
            if read_proc_file(&path_buf, &mut env_buf).is_ok() {
                for entry in env_buf.split(|byte| *byte == 0) {
                    let Some((prefix, env_family)) = ENV_FAMILY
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
                    let Some(owner) =
                        env_owner(&tree, pid, main, family, &cmd_sids, env_family, &env_sid)
                    else {
                        continue;
                    };
                    sids.entry(env_sid).or_default().insert(i64::from(owner));
                }
            }
        }
        path_buf.clear();
        path_buf.push(&tree.root);
        path_buf.push(pid_str.as_str());
        path_buf.push("fd");
        let Ok(fds) = std::fs::read_dir(&path_buf) else {
            continue;
        };
        let agy_dirs = if agy {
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
        desktop: BTreeSet::new(),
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
    main_family: Option<&'static str>,
    cmd_sids: &BTreeSet<String>,
    env_family: &str,
    env_sid: &str,
) -> Option<u32> {
    if main && !cmd_sids.is_empty() && !cmd_sids.contains(env_sid) {
        return None;
    }
    let owner = if main { pid } else { tree.cli_ancestor(pid)? };
    let proc_family = if main {
        main_family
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
        self.extend_bare_session_pids(session, None, &mut found);
        found
    }

    fn extend_bare_session_pids<'a>(
        &self,
        session: &'a SessionRow,
        cwd_cache: Option<&mut HashMap<&'a str, String>>,
        found: &mut BTreeSet<i64>,
    ) {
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
        let owned;
        let canonical = match cwd_cache {
            Some(cache) => cache
                .entry(cwd)
                .or_insert_with(|| resolve_path(&expand_user(cwd)))
                .as_str(),
            None => {
                owned = resolve_path(&expand_user(cwd));
                owned.as_str()
            }
        };
        for (pid, bare) in processes {
            let delta = created - bare.started;
            if bare.cwd == canonical && (-5.0..=30.0).contains(&delta) {
                found.insert(i64::from(*pid));
            }
        }
    }

    /// Positive pids are CLI main processes, negative related helpers.
    pub fn pids_of(&self, session: &SessionRow) -> BTreeSet<i64> {
        let mut scratch = String::new();
        self.pids_of_with_scratch(session, &mut scratch, None)
    }

    fn pids_of_with_scratch<'a>(
        &self,
        session: &'a SessionRow,
        scratch: &mut String,
        cwd_cache: Option<&mut HashMap<&'a str, String>>,
    ) -> BTreeSet<i64> {
        let mut found = BTreeSet::new();
        if !self.sids.is_empty()
            && !session.sid.is_empty()
            && let Some(pids) = self.sids.get(session.identity_key())
        {
            found.extend(pids);
        }
        self.extend_session_path_pids(session, scratch, &mut found);
        self.extend_bare_session_pids(session, cwd_cache, &mut found);
        if session.source == "codex" {
            // One app-server can hold many independent threads. Its file
            // descriptors never grant permission to terminate that daemon.
            found.retain(|pid| !self.tree.is_codex_app_server(pid.unsigned_abs() as u32));
        }
        found
    }

    /// A listed Grok session id counts even without a pid.
    pub fn is_live(&self, session: &SessionRow) -> bool {
        if self.desktop.contains(&session.uid)
            || (session.source == "kiro" && self.kiro_acp.contains_key(session.sid_lower()))
        {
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
        let mut cwd_cache: HashMap<&str, String> = HashMap::new();
        for session in sessions {
            let pids = self.pids_of_with_scratch(session, &mut scratch, Some(&mut cwd_cache));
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
                if self.desktop.contains(uid) {
                    return true;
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

#[derive(Debug, PartialEq, Eq)]
pub enum ScanError {
    /// No `/proc` process table on this target; nothing is inferred.
    UnsupportedPlatform,
    /// The scan thread failed.
    Failed,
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
    pub(super) root: PathBuf,
    #[cfg(windows)]
    rows: Mutex<Arc<[SessionRow]>>,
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
            #[cfg(windows)]
            rows: Mutex::new(Arc::from([])),
            cached: Mutex::new(None),
            shared_memo: Arc::new(Mutex::new(SharedScanMemo::default())),
            refresh: tokio::sync::Mutex::new(None),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn supported() -> bool {
        cfg!(any(target_os = "linux", windows))
    }

    fn same_catalog(&self, catalog: Option<&[SessionRow]>) -> bool {
        #[cfg(windows)]
        return catalog.is_none_or(|rows| lock(&self.rows).as_ref() == rows);
        #[cfg(not(windows))]
        {
            let _ = catalog;
            true
        }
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
        #[cfg(windows)]
        if self.root == Path::new("/proc") {
            let rows = lock(&self.rows).clone();
            if let Ok(observation) = super::windows::collect(&rows, &self.roots) {
                return observation;
            }
        }
        let tree = Arc::new(ProcTree::open_with_memo(
            self.root.clone(),
            Some(self.shared_memo.clone()),
        ));
        scan(tree, self.grok_active.as_deref(), &self.roots)
    }

    // The Windows collector only looks up files in the native catalog.
    // Do not enumerate disks or use an arbitrary request path as evidence.
    pub(crate) async fn snapshot_for(
        &self,
        force: bool,
        rows: &[SessionRow],
    ) -> Result<ScanSnapshot, ScanError> {
        #[cfg(windows)]
        return self.snapshot_inner(force, Some(rows)).await;
        #[cfg(not(windows))]
        {
            let _ = rows;
            self.snapshot(force).await
        }
    }

    pub async fn snapshot(&self, force: bool) -> Result<ScanSnapshot, ScanError> {
        self.snapshot_inner(force, None).await
    }

    async fn snapshot_inner(
        &self,
        force: bool,
        catalog: Option<&[SessionRow]>,
    ) -> Result<ScanSnapshot, ScanError> {
        if !Self::supported() {
            return Err(ScanError::UnsupportedPlatform);
        }
        // Catalog-aware reads take the single-flight lock before comparing
        // the Windows catalog and its observation as a pair.
        if !force
            && catalog.is_none()
            && let Some(hit) = self.fresh()
        {
            return Ok(hit);
        }
        let requested = Instant::now();
        let mut started = self.refresh.lock().await;
        if !force
            && self.same_catalog(catalog)
            && let Some(hit) = self.fresh()
        {
            return Ok(hit);
        }
        // A forced caller queued behind another scan reuses it when that
        // scan began after this request: it is as fresh as one of its own.
        if force
            && self.same_catalog(catalog)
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
        #[cfg(windows)]
        let observed_rows = catalog
            .map(Arc::<[SessionRow]>::from)
            .unwrap_or_else(|| lock(&self.rows).clone());
        #[cfg(windows)]
        let rows = observed_rows.clone();
        let scan = tokio::task::spawn_blocking(move || {
            #[cfg(windows)]
            if root == Path::new("/proc") {
                return super::windows::collect(&rows, &roots);
            }
            let tree = Arc::new(ProcTree::open_with_memo(root, Some(shared_memo)));
            Ok(scan(tree, grok_active.as_deref(), &roots))
        })
        .await
        .map_err(|_| ScanError::Failed)??;
        let scan = Arc::new(scan);
        #[cfg(windows)]
        {
            *lock(&self.rows) = observed_rows;
        }
        *lock(&self.cached) = Some(scan.clone());
        *started = Some(begun);
        Ok(ScanSnapshot {
            scan,
            cached: false,
            age: Duration::ZERO,
        })
    }
}
