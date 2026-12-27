//! Memoized read-only process tree access (`/proc` or synthetic test roots).

#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use super::{
    super::process::ProcClock,
    matchers::{
        SPAWN_ENV_KEYS, argv0_of, cli_comm, cli_head, is_cli, is_grok_agent_host_head,
        is_grok_agent_host_tui_cmd, is_kiro_acp_cmd, is_opencode_service_cmd,
        parse_codex_app_server, starts_with_ignore_ascii_case,
    },
};

/// Spawn-parent walks.
pub const ANCESTRY_DEPTH: usize = 16;
/// CLI-ancestor and tmux-host walk depth.
const CLI_ANCESTOR_DEPTH: usize = 12;

#[cfg(target_os = "linux")]
const PF_KTHREAD: u64 = 0x0020_0000;
#[cfg(target_os = "linux")]
const KTHREAD_CACHE_MAX_AGE: Duration = Duration::from_secs(300);
#[cfg(target_os = "linux")]
const KTHREAD_SWEEP_MARGIN: u64 = 64;

/// `(comm, ppid)` from `/proc/<pid>/stat`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parent {
    pub name: Arc<str>,
    pub ppid: u32,
}

#[derive(Clone)]
pub(super) struct CachedSpawnEnv {
    start_ticks: u64,
    cmd_hash: u64,
    env: Arc<BTreeMap<String, String>>,
}

#[cfg(target_os = "linux")]
#[derive(Default)]
pub(super) struct KthreadCache {
    last_processes: u64,
    last_pid: u32,
    verified_at: Option<Instant>,
    pub(super) pids: HashSet<u32>,
}

#[derive(Default)]
pub(super) struct SharedScanMemo {
    pub(super) spawn_env: HashMap<u32, CachedSpawnEnv>,
    #[cfg(unix)]
    pub(super) pid_uids: HashMap<u32, (u64, u64, u32)>,
    #[cfg(target_os = "linux")]
    pub(super) kthreads: KthreadCache,
}

pub(super) fn hash_str(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

#[derive(Default)]
pub(super) struct Memo {
    parents: HashMap<u32, Option<Parent>>,
    start_ticks: HashMap<u32, Option<u64>>,
    spawn_env: HashMap<u32, Arc<BTreeMap<String, String>>>,
    pub(super) cmdlines: HashMap<u32, Option<Arc<str>>>,
    pub(super) codex_app_servers: HashMap<u32, bool>,
    /// Empty-cmdline PIDs (kernel threads / zombies) observed during `scan()`.
    pub(super) empty_cmds: HashSet<u32>,
    /// Contiguous UTF-8/lossy byte arena for non-CLI cmdlines scanned without
    /// per-process `Arc<str>` allocations; materialized lazily on `cmdline()`.
    pub(super) non_cli_arena: Vec<u8>,
    pub(super) non_cli_spans: HashMap<u32, (u32, u32)>,
    starts: HashMap<u32, Option<f64>>,
}

/// Read-only, memoized access to one process tree. A failed read is an absent
/// value because a process may vanish mid-walk.
pub struct ProcTree {
    pub(super) root: PathBuf,
    /// Boot clock of this tree (`<root>/stat btime`, ticks from this process's
    /// own auxv); absent when the tree has no `stat`.
    pub(super) clock: Option<ProcClock>,
    /// Total fork count parsed from `<root>/stat` (`processes`) before listing PIDs.
    #[cfg(target_os = "linux")]
    pub(super) start_processes: Option<u64>,
    /// Last allocated PID parsed from `/proc/loadavg` before listing PIDs.
    #[cfg(target_os = "linux")]
    pub(super) start_last_pid: Option<u32>,
    pub(super) opened_epoch: f64,
    pids: Mutex<Option<Vec<u32>>>,
    pub(super) shared_memo: Option<Arc<Mutex<SharedScanMemo>>>,
    pub(super) memo: Mutex<Memo>,
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(super) struct PidStr {
    buf: [u8; 10],
    start: usize,
}

impl PidStr {
    pub(super) fn new(mut pid: u32) -> Self {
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

    pub(super) fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[self.start..]).unwrap_or("0")
    }
}

pub(super) fn read_proc_file(path: &Path, out: &mut Vec<u8>) -> std::io::Result<()> {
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

#[cfg(target_os = "linux")]
fn host_pid_max() -> Option<u32> {
    static PID_MAX: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *PID_MAX.get_or_init(|| {
        std::fs::read_to_string("/proc/sys/kernel/pid_max")
            .ok()?
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|&max| max >= 32_768)
    })
}

#[cfg(target_os = "linux")]
fn parse_stat_processes(stat: &str) -> Option<u64> {
    stat.lines().find_map(|line| {
        line.strip_prefix("processes ")
            .and_then(|rest| rest.trim().parse::<u64>().ok())
    })
}

#[cfg(target_os = "linux")]
pub(super) fn read_proc_processes(root: &Path) -> Option<u64> {
    let stat = std::fs::read_to_string(root.join("stat")).ok()?;
    parse_stat_processes(&stat)
}

#[cfg(target_os = "linux")]
pub(super) fn read_loadavg_last_pid(root: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(root.join("loadavg")).ok()?;
    text.split_ascii_whitespace().nth(4)?.parse::<u32>().ok()
}

fn load_proc_stat_clock(root: &Path) -> (Option<ProcClock>, Option<u64>) {
    let Ok(stat) = std::fs::read_to_string(root.join("stat")) else {
        return (None, None);
    };
    let clock = ProcClock::parse_boot_time(&stat).map(|boot_time| ProcClock {
        boot_time,
        ticks_per_second: host_ticks_per_second(),
    });
    #[cfg(target_os = "linux")]
    let processes = parse_stat_processes(&stat);
    #[cfg(not(target_os = "linux"))]
    let processes = None;
    (clock, processes)
}

#[cfg(target_os = "linux")]
fn cyclic_in_swept_range(
    pid: u32,
    prev_last_pid: u32,
    cur_last_pid: u32,
    delta: u64,
    pid_max: u32,
) -> bool {
    let max = u64::from(pid_max);
    let pid = u64::from(pid);
    let start = u64::from(prev_last_pid);
    let end = u64::from(cur_last_pid);
    if pid >= max || start == 0 || end == 0 || start >= max || end >= max {
        return true;
    }
    let step = if end >= start {
        end - start
    } else {
        (max - start) + end
    };
    let span = step.max(delta);
    let window_len = span.saturating_add(KTHREAD_SWEEP_MARGIN * 2);
    if window_len >= max / 4 {
        return true;
    }
    let window_start = (start + max - KTHREAD_SWEEP_MARGIN) % max;
    let dist = if pid >= window_start {
        pid - window_start
    } else {
        (max - window_start) + pid
    };
    dist <= window_len
}

#[cfg(target_os = "linux")]
pub(super) fn prepare_kthread_skip_set(
    tree: &ProcTree,
    alive: &HashSet<u32>,
) -> (HashSet<u32>, bool) {
    if tree.root != Path::new("/proc") {
        return (HashSet::new(), false);
    }
    let Some(shared) = &tree.shared_memo else {
        return (HashSet::new(), false);
    };
    let Some(pid_max) = host_pid_max() else {
        return (HashSet::new(), false);
    };
    let after_processes = read_proc_processes(&tree.root);
    let after_last_pid = read_loadavg_last_pid(&tree.root);
    let mut memo = lock(shared);
    let cache = &mut memo.kthreads;
    cache.pids.retain(|pid| alive.contains(pid));
    let (Some(cur_procs), Some(cur_last_pid)) = (after_processes, after_last_pid) else {
        cache.pids.clear();
        cache.verified_at = None;
        return (HashSet::new(), true);
    };
    let fresh = cache
        .verified_at
        .is_some_and(|at| at.elapsed() < KTHREAD_CACHE_MAX_AGE);
    let valid_span = fresh
        && cur_procs >= cache.last_processes
        && cache.last_pid > 0
        && cache.last_pid < pid_max
        && cur_last_pid > 0
        && cur_last_pid < pid_max
        && {
            let delta = cur_procs - cache.last_processes;
            let max = u64::from(pid_max);
            let start = u64::from(cache.last_pid);
            let end = u64::from(cur_last_pid);
            let step = if end >= start {
                end - start
            } else {
                (max - start) + end
            };
            step.max(delta).saturating_add(KTHREAD_SWEEP_MARGIN * 2) < max / 4
        };
    if !valid_span {
        cache.pids.clear();
        cache.verified_at = None;
        return (HashSet::new(), true);
    }
    let prev_last = cache.last_pid;
    let delta = cur_procs - cache.last_processes;
    cache
        .pids
        .retain(|&pid| !cyclic_in_swept_range(pid, prev_last, cur_last_pid, delta, pid_max));
    (cache.pids.clone(), false)
}

#[cfg(target_os = "linux")]
pub(super) fn commit_kthread_cache(tree: &ProcTree, new_kthreads: &[u32], full_refresh: bool) {
    if tree.root != Path::new("/proc") {
        return;
    }
    let Some(shared) = &tree.shared_memo else {
        return;
    };
    let (Some(start_procs), Some(start_last_pid)) = (tree.start_processes, tree.start_last_pid)
    else {
        return;
    };
    let mut memo = lock(shared);
    let cache = &mut memo.kthreads;
    cache.pids.extend(new_kthreads.iter().copied());
    cache.last_processes = start_procs;
    cache.last_pid = start_last_pid;
    if full_refresh || cache.verified_at.is_none() {
        cache.verified_at = Some(Instant::now());
    }
}

#[cfg(target_os = "linux")]
pub(super) fn is_mature_kthread(tree: &ProcTree, stat_path: &Path) -> bool {
    let Some(clock) = tree.clock else {
        return false;
    };
    let mut stack = [0u8; 512];
    let Ok(mut file) = std::fs::File::open(stat_path) else {
        return false;
    };
    let Ok(n) = file.read(&mut stack) else {
        return false;
    };
    let Ok(stat) = std::str::from_utf8(&stack[..n]) else {
        return false;
    };
    let Some(close) = stat.rfind(')') else {
        return false;
    };
    let mut fields = stat[close + 1..].split_ascii_whitespace();
    let Some(state) = fields.next().and_then(|f| f.chars().next()) else {
        return false;
    };
    if state == 'Z' {
        return false;
    }
    // After `state` (field 3): ppid(4), pgrp(5), session(6), tty_nr(7), tpgid(8), flags(9).
    let Some(flags) = fields.nth(5).and_then(|f| f.parse::<u64>().ok()) else {
        return false;
    };
    if flags & PF_KTHREAD == 0 {
        return false;
    }
    // After `flags` (field 9): 12 fields until starttime (field 22).
    let Some(ticks) = fields.nth(12).and_then(|f| f.parse::<u64>().ok()) else {
        return false;
    };
    let started = clock.boot_time as f64 + ticks as f64 / clock.ticks_per_second as f64;
    tree.opened_epoch - started >= 2.0
}

impl ProcTree {
    pub fn open(root: PathBuf) -> Self {
        Self::open_with_memo(root, None)
    }

    pub(super) fn open_with_memo(
        root: PathBuf,
        shared_memo: Option<Arc<Mutex<SharedScanMemo>>>,
    ) -> Self {
        // Re-read `/proc/stat` btime per scan (throttled by Scan TTL) so NTP clock
        // steps and suspend/resume cannot drift `started_at`; `clk_tck` stays cached.
        let (clock, _processes) = load_proc_stat_clock(&root);
        #[cfg(target_os = "linux")]
        let start_last_pid = if root == Path::new("/proc") && shared_memo.is_some() {
            read_loadavg_last_pid(&root)
        } else {
            None
        };
        let opened_epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        Self {
            root,
            clock,
            #[cfg(target_os = "linux")]
            start_processes: _processes,
            #[cfg(target_os = "linux")]
            start_last_pid,
            opened_epoch,
            pids: Mutex::new(None),
            shared_memo,
            memo: Mutex::default(),
        }
    }

    #[cfg(windows)]
    pub(super) fn windows(entries: &BTreeMap<u32, (String, u32, u64)>) -> Self {
        let mut memo = Memo::default();
        for (&pid, (name, parent, ticks)) in entries {
            // A parent PID may have been recycled. Do not bridge that gap.
            let ppid = entries
                .get(parent)
                .filter(|(_, _, t)| t <= ticks)
                .map_or(0, |_| *parent);
            memo.parents.insert(
                pid,
                Some(Parent {
                    name: Arc::from(name.as_str()),
                    ppid,
                }),
            );
            memo.starts.insert(
                pid,
                Some(*ticks as f64 / ProcClock::FILETIME_PER_SECOND as f64),
            );
            memo.start_ticks.insert(pid, Some(*ticks));
            // Retain only the image name, never the user's prompt or flags.
            memo.cmdlines.insert(pid, Some(Arc::from(name.as_str())));
            memo.spawn_env.insert(pid, empty_spawn_env());
            memo.codex_app_servers.insert(pid, false);
        }
        Self {
            root: "/proc".into(),
            clock: Some(ProcClock {
                boot_time: 0,
                ticks_per_second: ProcClock::FILETIME_PER_SECOND,
            }),
            opened_epoch: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0., |d| d.as_secs_f64()),
            pids: Mutex::new(Some(entries.keys().copied().collect())),
            shared_memo: None,
            memo: Mutex::new(memo),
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

    pub(super) fn pid_dir(&self, pid: u32) -> PathBuf {
        let pid_str = PidStr::new(pid);
        let mut dir = PathBuf::with_capacity(self.root.as_os_str().len() + 24);
        dir.push(&self.root);
        dir.push(pid_str.as_str());
        dir
    }

    /// Full command line with NULs as spaces.
    pub fn cmdline(&self, pid: u32) -> Option<Arc<str>> {
        {
            let mut memo = lock(&self.memo);
            if let Some(known) = memo.cmdlines.get(&pid) {
                return known.clone();
            }
            if memo.empty_cmds.contains(&pid) {
                return Some(empty_cmdline());
            }
            if let Some(&(start, end)) = memo.non_cli_spans.get(&pid) {
                let slice = &memo.non_cli_arena[start as usize..end as usize];
                let text: Arc<str> = match std::str::from_utf8(slice) {
                    Ok(valid) => Arc::from(valid),
                    Err(_) => Arc::from(String::from_utf8_lossy(slice).as_ref()),
                };
                memo.cmdlines.insert(pid, Some(text.clone()));
                return Some(text);
            }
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
    pub(super) fn is_codex_app_server(&self, pid: u32) -> bool {
        {
            let memo = lock(&self.memo);
            if let Some(&known) = memo.codex_app_servers.get(&pid) {
                return known;
            }
            if memo.empty_cmds.contains(&pid) || memo.non_cli_spans.contains_key(&pid) {
                return false;
            }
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

    pub(super) fn start_ticks_of(&self, pid: u32) -> Option<u64> {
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

    /// Unix seconds of a start tick already recorded for a process of this tree.
    pub fn start_seconds(&self, ticks: u64) -> Option<f64> {
        self.clock
            .map(|clock| clock.boot_time as f64 + ticks as f64 / clock.ticks_per_second as f64)
    }

    /// Unix seconds the process started, the raw `btime + ticks / CLK_TCK` value without rounding.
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
    pub(super) fn sdk_host_cli_ancestor(&self, pid: u32) -> Option<u32> {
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

pub(super) fn empty_cmdline() -> Arc<str> {
    static EMPTY: std::sync::OnceLock<Arc<str>> = std::sync::OnceLock::new();
    EMPTY.get_or_init(|| Arc::from("")).clone()
}

fn empty_spawn_env() -> Arc<BTreeMap<String, String>> {
    static EMPTY: std::sync::OnceLock<Arc<BTreeMap<String, String>>> = std::sync::OnceLock::new();
    EMPTY.get_or_init(|| Arc::new(BTreeMap::new())).clone()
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

pub(super) fn process_stamp(root: &Path, pid: u32) -> Option<(char, u64)> {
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
