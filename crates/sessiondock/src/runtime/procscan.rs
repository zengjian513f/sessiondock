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

mod activity;
mod claude;
mod droid;
mod kill;
mod kiro;
mod matchers;
mod scan;
mod tree;
#[cfg(windows)]
mod windows;

pub use matchers::{
    SPAWN_ENV, SessionRoots, cli_family, cli_name, command_sids, is_cli, is_kiro_acp_cmd,
};
pub(crate) use matchers::{parse_created, resolve_path};
pub(crate) use scan::codex_ancestor_sids;
pub use scan::{
    ActiveProcesses, BareClaude, ProcScanner, Scan, ScanError, ScanSnapshot, SessionRow, TTL, scan,
};
pub use tree::{ANCESTRY_DEPTH, ProcTree};

// Sibling helpers (`activity`, `claude`, `droid`, `kiro`) import these from `super`.
use matchers::{argv0_of, is_grok_agent_host_stdio_cmd};
#[cfg(unix)]
use tree::{PidStr, lock};
use tree::{hash_str, process_stamp};
