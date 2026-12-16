//! Work that outlives a turn, including detached commands carrying a native
//! session identity. This is display evidence only, never PID control or CLI
//! liveness. Reuse the scan's identity/ancestry reads; do not inspect CPU usage.
use super::{ProcTree, SPAWN_ENV, SessionRow, argv0_of, cli_family, cli_name};
use std::collections::{BTreeSet, HashMap, HashSet};

fn infrastructure(tree: &ProcTree, pid: u32, cmd: &str) -> bool {
    let name = cli_name(argv0_of(cmd));
    if name == "ptyhost"
        || name == "codex-code-mode-host"
        || name.starts_with("mcp-server-")
        || (cli_family(argv0_of(cmd)) == Some("codex") && tree.is_codex_app_server(pid))
    {
        return true;
    }
    let mut iter = cmd.split_ascii_whitespace();
    let _first = iter.next();
    let mut prev = match iter.next() {
        Some(second) if name == "opencode" && matches!(second, "serve" | "service") => {
            return true;
        }
        Some(second) => second,
        None => return false,
    };
    for token in iter {
        if prev == "mcp" && token == "serve" {
            return true;
        }
        prev = token;
    }
    false
}

#[derive(Clone, Copy)]
enum AncestorOutcome<'a> {
    Owner(&'a str),
    Transport,
    Blocked,
}

#[cfg(unix)]
fn real_proc_nonroot_euid(root: &std::path::Path) -> Option<u32> {
    if root != std::path::Path::new("/proc") {
        return None;
    }
    // SAFETY: `geteuid` has no preconditions or memory side effects.
    let euid = unsafe { libc::geteuid() };
    (euid != 0).then_some(euid)
}

#[cfg(not(unix))]
fn real_proc_nonroot_euid(_root: &std::path::Path) -> Option<u32> {
    None
}

#[cfg(unix)]
fn stat_proc_uid(tree: &ProcTree, pid: u32) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    if tree.root == std::path::Path::new("/proc") {
        let pid_str = super::PidStr::new(pid);
        let digits = pid_str.as_str().as_bytes();
        let mut buf = [0u8; 20];
        buf[..6].copy_from_slice(b"/proc/");
        buf[6..6 + digits.len()].copy_from_slice(digits);
        let path = std::str::from_utf8(&buf[..6 + digits.len()]).ok()?;
        std::fs::metadata(path).ok().map(|meta| meta.uid())
    } else {
        std::fs::metadata(tree.pid_dir(pid))
            .ok()
            .map(|meta| meta.uid())
    }
}

#[cfg(unix)]
fn pid_matches_uid(tree: &ProcTree, pid: u32, expected_uid: u32, cmd_hash: u64) -> bool {
    let ticks = tree.start_ticks_of(pid);
    if let (Some(shared), Some(ticks)) = (&tree.shared_memo, ticks)
        && let Some(&(cached_ticks, cached_cmd_hash, cached_uid)) =
            super::lock(shared).pid_uids.get(&pid)
        && cached_ticks == ticks
        && cached_cmd_hash == cmd_hash
    {
        return cached_uid == expected_uid;
    }
    let Some(actual_uid) = stat_proc_uid(tree, pid) else {
        return false;
    };
    if let (Some(shared), Some(ticks)) = (&tree.shared_memo, ticks) {
        let mature = tree
            .started_at(pid)
            .is_some_and(|started| tree.opened_epoch - started >= 2.0);
        if actual_uid == expected_uid || mature {
            super::lock(shared)
                .pid_uids
                .insert(pid, (ticks, cmd_hash, actual_uid));
        }
    }
    actual_uid == expected_uid
}

#[cfg(not(unix))]
fn pid_matches_uid(_tree: &ProcTree, _pid: u32, _expected_uid: u32, _cmd_hash: u64) -> bool {
    true
}

impl ProcTree {
    /// Sessions on other machines with live work here: the bound process is
    /// still the same incarnation, has a command line, and is neither a
    /// persistent service nor launched by one (code-mode stays transparent).
    pub fn remote_working(
        &self,
        bindings: &[process_links::Binding],
    ) -> BTreeSet<(String, String, String)> {
        bindings
            .iter()
            .filter(|binding| {
                let pid = binding.process.pid;
                process_links::linux::identity(self.root(), pid).map(|(p, _)| p)
                    == Some(binding.process.clone())
                    && self.served_work(pid)
            })
            .map(|binding| {
                let session = &binding.session;
                (
                    session.node_id.clone(),
                    session.source.clone(),
                    session.sid.clone(),
                )
            })
            .collect()
    }

    fn served_work(&self, pid: u32) -> bool {
        let Some(cmd) = self.cmdline(pid).filter(|cmd| !cmd.trim().is_empty()) else {
            return false;
        };
        if infrastructure(self, pid, &cmd) {
            return false;
        }
        let mut current = pid;
        let mut seen = HashSet::from([pid]);
        // `parent(pid)` names `pid` itself and its parent pid.
        while let Some(info) = self.parent(current) {
            if info.name.starts_with("tmux") || info.ppid <= 1 || !seen.insert(info.ppid) {
                return true;
            }
            current = info.ppid;
            if self.cmdline(current).is_some_and(|cmd| {
                infrastructure(self, current, &cmd)
                    && cli_name(argv0_of(&cmd)) != "codex-code-mode-host"
            }) {
                return false;
            }
        }
        true
    }

    fn resolve_ancestor<'a>(
        &self,
        start_pid: u32,
        by_pid: &HashMap<u32, &'a str>,
        memo: &mut HashMap<u32, AncestorOutcome<'a>>,
        seen: &mut HashSet<u32>,
        chain: &mut Vec<u32>,
    ) -> AncestorOutcome<'a> {
        if start_pid <= 1 {
            return AncestorOutcome::Blocked;
        }
        let Some(first_parent) = self.parent(start_pid) else {
            return AncestorOutcome::Blocked;
        };
        if first_parent.name.starts_with("tmux") || first_parent.ppid <= 1 {
            return AncestorOutcome::Blocked;
        }
        seen.clear();
        seen.insert(start_pid);
        chain.clear();
        let mut current = first_parent.ppid;
        let mut hit_cycle = false;
        let outcome = loop {
            if current <= 1 {
                break AncestorOutcome::Blocked;
            }
            if !seen.insert(current) {
                hit_cycle = true;
                break AncestorOutcome::Blocked;
            }
            if let Some(&known) = memo.get(&current) {
                break known;
            }
            chain.push(current);
            if let Some(&uid) = by_pid.get(&current) {
                break AncestorOutcome::Owner(uid);
            }
            if let Some(cmd) = self.cmdline(current) {
                let code_mode = cli_name(argv0_of(&cmd)) == "codex-code-mode-host";
                if !code_mode && infrastructure(self, current, &cmd) {
                    break AncestorOutcome::Transport;
                }
                if !code_mode && super::is_cli(&cmd) {
                    break AncestorOutcome::Blocked; // Do not cross a CLI with unknown identity.
                }
            }
            let Some(parent) = self.parent(current) else {
                break AncestorOutcome::Blocked;
            };
            if parent.name.starts_with("tmux") {
                break AncestorOutcome::Blocked;
            }
            current = parent.ppid;
        };
        if !hit_cycle {
            for &node in &*chain {
                memo.insert(node, outcome);
            }
        }
        outcome
    }

    pub fn working_uids(
        &self,
        sessions: &[SessionRow],
        owners: &indexmap::IndexMap<String, Vec<i64>>,
        live: &BTreeSet<&str>,
    ) -> Vec<String> {
        if live.is_empty() {
            return Vec::new();
        }
        let by_pid: HashMap<_, _> = owners
            .iter()
            .flat_map(|(uid, pids)| {
                pids.iter()
                    .filter(|pid| **pid > 0)
                    .map(move |pid| (*pid as u32, uid.as_str()))
            })
            .filter(|(pid, _)| {
                !self
                    .cmdline(*pid)
                    .is_some_and(|cmd| infrastructure(self, *pid, &cmd))
            })
            .collect();
        let by_sid: HashMap<(&str, &str), &str> = sessions
            .iter()
            .filter(|row| {
                live.contains(row.uid.as_str())
                    && !row.sid.is_empty()
                    && matches!(row.source.as_str(), "claude" | "codex" | "grok" | "opencode")
            })
            .map(|row| ((row.source.as_str(), row.sid_lower()), row.uid.as_str()))
            .collect();
        if by_pid.is_empty() && by_sid.is_empty() {
            return Vec::new();
        }
        let mut working: BTreeSet<&str> = BTreeSet::new();
        let mut ancestor_memo = HashMap::new();
        let mut seen = HashSet::new();
        let mut chain = Vec::new();
        let mut detached_candidates = Vec::new();
        for pid in self.pids() {
            if by_pid.contains_key(&pid) {
                continue; // CLI main processes are alive, not necessarily working.
            }
            let Some(cmd) = self.cmdline(pid).filter(|cmd| !cmd.trim().is_empty()) else {
                continue; // Includes zombies, whose command line is empty.
            };
            if infrastructure(self, pid, &cmd)
                || super::is_kiro_acp_cmd(&cmd)
                || super::is_grok_agent_host_stdio_cmd(&cmd)
            {
                continue;
            }
            // Nearest positively owned CLI wins over inherited root identity.
            // A code-mode host is transparent to commands it launches; an MCP
            // server's own descendants belong to its persistent transport.
            // A terminal host is likewise a boundary: its idle shell/CLI
            // must not keep the session that launched the host working.
            match self.resolve_ancestor(pid, &by_pid, &mut ancestor_memo, &mut seen, &mut chain) {
                AncestorOutcome::Owner(uid) => {
                    if live.contains(uid) {
                        working.insert(uid);
                        if working.len() == live.len() {
                            return working.into_iter().map(str::to_owned).collect();
                        }
                    }
                }
                AncestorOutcome::Transport => {}
                AncestorOutcome::Blocked => {
                    if !by_sid.is_empty() && !super::is_cli(&cmd) {
                        detached_candidates.push((pid, super::hash_str(&cmd)));
                    }
                }
            }
        }
        if !by_sid.is_empty()
            && !detached_candidates.is_empty()
            && !by_sid.values().all(|uid| working.contains(uid))
        {
            let filter_uid = real_proc_nonroot_euid(self.root());
            for (pid, cmd_hash) in detached_candidates {
                if let Some(expected_uid) = filter_uid
                    && !pid_matches_uid(self, pid, expected_uid, cmd_hash)
                {
                    continue;
                }
                let env = self.spawn_env(pid);
                // Thread identity precedes the Codex root; an unresolved
                // subagent may still use its known root session.
                let owner = SPAWN_ENV.iter().find_map(|(key, source)| {
                    let sid = env.get(*key)?;
                    if sid.bytes().all(|b| !b.is_ascii_uppercase()) {
                        by_sid.get(&(*source, sid.as_str())).copied()
                    } else {
                        let lower = sid.to_ascii_lowercase();
                        by_sid.get(&(*source, lower.as_str())).copied()
                    }
                });
                if let Some(uid) = owner.filter(|uid| live.contains(uid))
                    && working.insert(uid)
                    && (working.len() == live.len()
                        || by_sid.values().all(|candidate| working.contains(candidate)))
                {
                    break;
                }
            }
        }
        working.into_iter().map(str::to_owned).collect()
    }
}
