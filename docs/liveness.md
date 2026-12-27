# External CLI liveness

The process scan complements [managed host observations](processes.md).
Check both `capabilities.live` and `capabilities.live_partial` for the
session's node. Only a complete scan can establish absence.

## Windows native CLI discovery

DELTA. With the default process provider Windows reports `live:true`,
`live_partial:true` and `/api/live` returns `partial:true`. The scanner
enumerates same-user processes, checks the native executable and creation
time, and parses Windows argument boundaries. An explicit session selector
or a matching handle to a known session file can identify a CLI. Open file
evidence takes precedence over a stale resume argument after a fork. Files
come from the session index, including Grok event files and leases and Agy
presence locks and chat databases. A directory alone or a session ID in
prompt text cannot identify an owner. File-holder queries run in up to six
parallel batches, followed by the same process identity checks. An open
Codex rollout identifies its exact path even when multiple files share a SID.
A resume argument alone cannot disambiguate these files.

A same-user Codex app-server under ChatGPT Desktop (including its Skydive
launcher) holding an indexed rollout contributes that file's UID to
`uids` and `external_sdk_uids`. This is a read-only observation. The server
PID never enters CLI ownership, stop or takeover. SessionDock sdkhost
descendants and other shared servers are excluded. The Hub scopes these
UIDs and returns `observed_nodes` for successful process scans only.
A completed partial scan without a match shows “未检测到外部 CLI”. A failed
or unavailable scan shows “外部状态未知”. Neither establishes absence.

An explicit stop or confirmed takeover requires fresh evidence. A shared
owner blocks individual process termination. Before terminating any target,
the service checks all selected process handles against the observed user,
image family and creation time. It waits for exit on the same handles and
checks for an external owner again before CLI takeover proceeds. A failed
or unconfirmed stop blocks the SDK handoff. No process group is signalled.
When detection is partial, the UI warns before starting or deleting an
unobserved session. Cancelling leaves the original CLI and draft untouched.

## Linux process scan

- `SESSIONDOCK_PROC_ROOT=<dir>` (default `/proc`) is the process table to read;
  tests point it at a synthetic tree.
- When the configured Grok root ends in `sessions`, its parent supplies
  `active_sessions.json`. Other configurations default to `~/.grok/active_sessions.json`.
  `SESSIONDOCK_GROK_ACTIVE=<file>` overrides this path. Entries without a PID remain display-only hints. Entries with a recorded
  PID count only while that process exists and is not a zombie. The registry
  never supplies PIDs for stopping or taking over a session.
- On a target without native process discovery, `/api/live` reports
  `scan: {status: "unsupported_platform"}`, `capabilities.live` stays false and
  managed observations remain available. External checks return no PID evidence
  and therefore never signal a process.

The scan is read-only: it lists the table, reads `cmdline` of every process,
and `environ`, `cwd` and `fd/*` links of the processes whose command line
mentions `claude`, `codex`, `grok` or `agy` (plus the `cwd` of `opencode` processes);
`stat` lines are read lazily for ancestry walks. It never signals, writes, or elevates
privileges (another user's `environ`/`fd` are unreadable and simply skipped;
`cmdline` is world-readable).

DELTA: external Kiro ACP processes expose read-only ownership through their own
open `.kiro/logs/*/kiro.log` descriptors. Only load-completion or structured native
turn identity records timestamped after this process started count. The scan reads
these regular log files (including unlinked open logs), never ACP pipes. SID/cwd
text in a command line and native metadata status alone are insufficient.
`external_sdk_uids` is federated separately from managed `sdk_uids`; observed ACP
PIDs never enter stop/takeover ownership. The V3 `acp-server.js` worker launched
by a managed `kiro-cli acp` belongs to that SDK session; its log does not make
the ready session read-only. See [Kiro](kiro.md).

Results are cached for 3 s counted from the moment a scan completes (a slow
scan must not expire its own result), refreshes are single-flight (waiters
reuse the one in progress) and `?force=1` bypasses the TTL while still
serializing; a forced caller queued behind a scan that started after its
request reuses that scan (`cache.hit: true`) instead of scanning again, so
concurrent forced requests share one fresh scan. On this machine (256 cores, ~3000 processes,
~180 keyword matches) one debug-build scan takes 60–70 ms.

DELTA: an OpenCode CLI with an explicit `--session SID`, `--session=SID` or
`-s SID` supplies a source-qualified native identity. A shared `opencode serve`
process does not. This lets resource attribution distinguish a resumed TUI and
its descendants from the shared service; cwd alone does not establish ownership.

## Rules kept from `live.py` (commit 16cc89c)

Per matching process:

1. `--session-id`/`--resume` UUIDs on the command line are the process's
   identity (`sids[sid] += pid`).
2. A bare `claude` (main process, no id anywhere) is remembered with its
   resolved cwd and start time; it is paired later with a Claude session whose
   `cwd` resolves to the same directory and whose `created` lies within
   −5 s … +30 s of the start.
3. `CLAUDE_CODE_SESSION_ID` / `CODEX_COMPANION_SESSION_ID` / `GROK_SESSION_ID`
   in the environment count only when the process owns them: a main process
   that named an id on its command line ignores an inherited different id; a
   helper is attributed to its nearest CLI ancestor by `comm` (12 levels), and
   an orphan without one (a `setsid`/`nohup` script left after the CLI exited)
   counts for nothing; a Grok owner accepts only `GROK_SESSION_ID`; a main
   process never takes another family's id (the family check applies to
   main processes only, so a helper's inherited cross-family id still reaches a
   non-Grok owner).
4. Open `*.jsonl` files under `/.codex/sessions/`, `/.claude/projects/` or
   `/.grok/` are held by the process (`+pid` for a CLI main process, `−pid` for
   a helper). A session owns the holders of its own path and of every JSONL
   under its Grok directory (`events.jsonl` is what headless `grok -p` keeps
   open). **The one deliberate difference from `live.py`:** a `*.jsonl` whose
   link target lies under a configured read root (`SESSIONDOCK_CLAUDE_ROOT` /
   `CODEX_ROOT` / `GROK_ROOT`, prefix match on the configured spelling, the
   same one session rows use) counts as well. On the real machine the roots
   are exactly those homes, so this only widens synthetic trees.

**DELTA for Grok Unified.** The versioned `agent-host` foreground process holds
an open descriptor for `GROK_HOME/agent-host/session-leases/<sid>.lock`. This
links its PID to the indexed Grok session for liveness, automatic PTY binding,
and the SDK's external-writer check. A lease file left on disk carries no PID
evidence. The shared Node daemon can hold the session SQLite database and its
writer lock on behalf of either interface, so those files grant no ownership.

DELTA: Claude's native `sessions/<pid>.json` under the process's
`CLAUDE_CONFIG_DIR` (or `$HOME/.claude`) supplies its current `sessionId` when
the recorded PID and `procStart` match the live process. This identity takes
precedence over launch arguments and inherited environment IDs, follows native
session switches, and does not depend on when the first message was saved.
Missing or stale records retain the existing discovery rules. The scan only
reads the presence record, never its adjacent keys or messaging socket.

"CLI main process" means argv0 (`claude`/`codex`/`grok`, `.exe` stripped,
`codex-*`/`claude-*` prefixes); a
runtime such as `node …/claude/cli.js --resume <id>` is not one (its `--resume`
id still counts, its inherited env id resolves to the nearest CLI ancestor by
`comm`, and it contributes no `started_at`). A Windows runtimes list
is only the candidate pre-filter on Windows and does not change this.

Per session list (`active_processes`): a process held by a Codex fork and its
ancestors belongs to the deepest fork in the list only; unrelated sessions
sharing a helper keep it; a session named by the Grok active file is live
without process-control PIDs, subject to the registry check above. `started_at[uid]` is the earliest start among the owned pids
that are CLI main processes (`btime + starttime / CLK_TCK`, unrounded).

DELTA：Droid 裸 CLI 沿用 Claude 的 cwd/start-time 匹配，并优先采用其原生日志中
存活 PID、启动后时间和当前会话 ID。详情见 [Droid 外部 CLI](droid-sdk.md#外部-cli-与接管)。
该身份同时驱动绿点、SDK 占用检查与确认后的 CLI 接管。

## `tmux_uids`: whose console a pane is

`tmux_uids` are the live sessions that own a console: a `tmux*` ancestor
(12 levels) or a managed host's session root among
the ancestors (16 levels, `term_host.hosts` / `term.process_belongs_to`), a
managed instance that is `running` (always included), or a Claude session
that inherited a pane through `continued_in` (below).

- **CLI barrier** (`live.is_cli_process`, `ProcTree::is_cli_process`): both
  walks stop when an ancestor process — not the start of the walk —
  is itself a CLI main process, including a managed host's CLI session root
  (`claude`/`codex`/`grok` argv0). A `grok -p` or `codex exec` spawned by a
  pane's Claude sits in that pane's process tree, but the console is the
  Claude's: the grandchild session is live (its own signals) and
  it is not in `tmux_uids`. The CLI root itself still owns its console;
  a non-CLI launcher root can still host its direct CLI descendant.
  BUG-20261016-130948-13f42f checked the managed root before the CLI barrier,
  falsely marking a nested `codex exec` blue and allowing takeover to launch
  a second resume without external-process confirmation. The shared ancestry
  check now applies the barrier first. Browser coverage:
  [live_console_boundary_browser.py](../tests/live_console_boundary_browser.py).
- **Continued-in inheritance** (`server._pane_for_session` /
  `_continued_origin`, `api/runtime.rs` `inherits_pane`): a Claude session
  that no pane owns by process tree inherits the pane of the first listed
  row whose `continued_in` names it, recursively up to eight hops. The
  continued JSONL's process runs under the origin TUI's daemon child, so the
  origin's Claude is a barrier between it and the pane root; the list shows
  only the continued session, so the console follows it. The origin owns a
  pane when a verified host record declares its uid (a pane named
  `sessiondock-claude-<sid[:8]>`; Rust never matches names, the launcher's
  metadata is the declaration) or one of its own CLI processes descends from
  a host's session root. Only Claude sessions look for an origin; a spawned
  grandchild is not a continuation and never inherits. Without a configured
  host directory there are no panes to inherit.
- **Codex rollback branches** (`RuntimeSnapshot::fork_host`): `Esc Esc` in
  the Codex TUI forks a new thread whose `forked_from_id` names the current
  one, while the CLI process and the pane taken over for the parent stay
  where they are; the new rollout file is what the process now holds open,
  so `active_processes` folds the process onto the branch and the parent
  owns nothing. The host's verified binding keeps the parent's uid (the
  durable host identity never moves), so the branch has no binding of its
  own. The single host bound to a `codex_ancestor_sids` ancestor of the
  branch **and** whose session root hosts the branch's owned pids is the
  branch's host: takeover reuses it (`reused_process`), stop targets it,
  `ManagedResolver` delivers through it and the Codex approval probe
  captures it. A branch whose process moved on to a deeper branch, a root
  without ancestors, and a pair of candidate hosts resolve to nothing; the
  parent keeps resolving exactly and is `takeover_superseded` /
  `stop_superseded` once its pids folded away. The page follows the same
  graph from the list: a selected session that just became a hidden fork
  parent moves to the deepest branch (live sibling first, else newest),
  carrying the composer draft and the open console (`followSelectedFork`,
  `linkedTermSession` walking `forkAncestors` under the Rust backend), while
  a parent the user opened deliberately (fork chain, "显示父会话") stays put.
- **Codex thread switches** (`RuntimeSnapshot::codex_process_host`): a TUI
  can open an unrelated thread with no `forked_from_id`. An exact open rollout
  file identifies its CLI process and unique guarded host, ahead of declared
  UID and fork fallback. A second resume waiting for that rollout's lock must
  not displace the original TUI. Nested CLI processes do not inherit the outer
  CLI's host. `/api/term/list` exposes `current_uid` when unambiguous; immutable
  binding fields still guard every operation. Unrelated threads keep separate
  drafts and selection, even when they use the same TUI.

Rust has no tmux backend, so a pane the predecessor created in its own
tmux server is only recognised through the process-tree walk, never
inherited; that is the expected `tmux_uids` difference between the two
services on one machine.

## SDK ownership

`/api/live.sdk_child_uids` lists parent rows with loaded native spawned
descendants and the exact `uid:agent` identities of those descendants. Nodes and
Hub use the parent identity for stop actions and the parent marker. The child
identity supports its own status before a bridge attachment. Stopped descendants
awaiting native unload contribute to `retained_sdk_uids`.

`/api/live.sdk_uids` lists threads already loaded on the configured shared Codex
daemon, observed with read-only `thread/loaded/list`, plus exact live bridge
subscriptions (including pending creation receipts before the first native write).
The observation connects only to an existing daemon, never starts it or resumes
threads, and is shared/cached for two seconds with a bounded read. An unsupported
or failed list falls back to exact live subscriptions; process evidence alone
does not establish SDK ownership. This is display evidence only, separate from
the exact subscription required for terminal coexistence.
They also appear in `uids`; changes to the currently loaded identities invalidate
the response cache. A bridge disconnect/unsubscribe withdraws its subscription
evidence; a thread still loaded on the daemon remains blue without opening it.
Daemon unload or loss of the observation removes discovered evidence. The Hub scopes
these UIDs and live events propagate changes. This does not add terminal ownership
to `tmux_uids` or grant process control. The sidebar/header reuse the blue managed
marker for SDK sessions (DELTA, BUG-20261018-030737-e115f2); failed SDK opens and
external processes alone remain green. BUG-20261018-153253-e86c26 exposed the
old dependency on clicking each thread after a service restart. Browser coverage:
[codex_sdk_status_browser.py](../tests/codex_sdk_status_browser.py).

For that report, all 265 bundled browser events, the manifest, browser state,
environment and attachment were read. No terminal capture or delivery directory
was present; the lifecycle ledger had no binding for the reported native thread.
Its native JSONL recorded a completed turn. Browser event 23 on the report page
already showed `live: true, sdk: true` but `aggregate_sdk: false`; event 39 later
showed aggregate SDK evidence after the view opened. The earlier list source
only enumerated bridge subscriptions, so daemon-owned threads were omitted until
an open/resume. Read-only daemon discovery confirmed loaded threads independently
of the browser. The private browser regression fails on the old binary at the
blue-before-click assertion and checks daemon discovery/unload through node and
Hub without extra resume requests.

## `/api/live` with the scan

`working_uids` lists already-live sessions with attributed command processes;
it does not add sessions to `uids` or authorize any process operation. A command
may retain `CODEX_THREAD_ID` / `CODEX_SESSION_ID`, `CLAUDE_CODE_SESSION_ID` or
`GROK_SESSION_ID` after detaching from its CLI. Known CLI ancestry takes
precedence over inherited identity. Permanent code-mode and recognized MCP
transport processes are excluded, while sleeping or I/O-bound commands count.
See [CLI state](cli-state.md) for the display precedence and exclusions.

`remote_working` lists `{node_id, source, sid}` of sessions on other machines
that own live command processes here through verified SSH attribution, with
the same exclusions; the process must still be the bound incarnation. The Hub
concatenates these entries unscoped, and the page marks a live row matching its
native node/source/SID as working. A detached remote job therefore keeps its
initiating session working after the local SSH client exits.

```json
{
  "enabled": true, "known": true, "partial": false,
  "uids": ["claude:…", "grok:…"],
  "tmux_uids": ["claude:…"],
  "started_at": {"claude:…": 1789220318.44},
  "managed": null,
  "scan": {
    "enabled": true, "root": "/proc",
    "stats": {"processes": 3077, "matched": 181, "elapsed_ms": 64},
    "cache": {"hit": false, "age_ms": 0, "ttl_ms": 3000}
  }
}
```

`uids` follow the session list order (managed-only sessions appended);
`unavailable_reason` disappears; `managed` keeps the batch-22 shape when a host
directory is configured, with `external_detection: "proc_scan"`, and managed
`running` instances are merged into `uids`/`tmux_uids`/`started_at` (their own
start time is used when the scan has none). Local launch discovery initializes
`nest_parent` during sampling and in the background. A continuation of the same
conversation is not inferred as a newly launched child. A failed scan keeps the
managed answer, `partial: true` and `scan.status: "failed"`.

The frontend reads `uids`/`tmux_uids`/`started_at` and treats an unlisted
session as stopped. With `ui_events: true`, one `/api/events` SSE connection
notifies the page when live state, terminal metadata or list metadata changes.
A healthy stream replaces the periodic `/api/live`, `/api/term/list` and
`/api/sessions` browser polls. Initial connection and reconnect reconcile the
metadata; unsupported or disconnected streams retain polling as a fallback.

The event contains invalidation flags and changed session/agent cursors, never
conversation bodies. A `drafts` flag, and every (re)connect baseline, tells an
open composer to reread its draft (see [conversation.md](conversation.md)); the
body's `draft_epoch` counts a node's draft changes so the Hub can relay them. An
invalidation that arrives during the page's first full list load reconciles
after that load instead of dropping the stream. Cursor-only growth does not invalidate the full list.
Inactive views request only unread summaries, including previously cached
views; opening one loads its detail. Only the selected conversation subscribes
to the separate `/api/watch` body stream.

The current server observer shares cached metadata reads every two seconds
per server event bus, irrespective of subscriber count, and stops when the last
subscriber leaves. This is browser push, not a claim that external CLI files
and processes already publish native lifecycle events. Changes are coalesced;
unchanged snapshots produce no application event, with a 20-second SSE
keepalive. Observation failure restores browser reconciliation until a fresh
baseline succeeds.

With `list_delta: true`, list reconciliation uses transport revisions as well:
the first response is complete, then only changed/deleted/inserted rows cross
the browser and hub-to-node connections. Unchanged terminal lists carry only
the current envelope and an empty delta. Missing revisions fall back to full
snapshots; history cursors, list ordering and offline rows retain their semantics.
The browser keeps its wire baseline separate from the sidebar signature and
the rows annotated by the UI. An empty session delta omits rows from the
browser response only when the caller's signature also matches. The browser
retains the eight most recently updated expanded-branch snapshots, and a
discarded snapshot falls back to a full read.

A page that detects a newer server build pauses background HTTP reads, UI/history
SSE and terminal attachments until reload. Draft saving remains available.
An expired login (401 or a redirect to the proxy login page) pauses requests too
and displays the existing floating notice style, preserving editor contents.
These protections take effect after a pre-existing old page loads the new frontend;
deploying cannot replace JavaScript already running in another browser tab.

Settings → Features → Auto sleep defaults to one hour without interaction.
The browser saves the selected duration (5/15/30/60/120/240 minutes or disabled)
as `sleepMinutes` under its existing SessionDock preference namespace. Keyboard,
pointer, touch and wheel input reset the deadline; server output and returning
to a tab do not. Wall-clock checks also cover suspended computers and throttled
background timers. At the deadline a full-page modal uses the session-pause
shade and a **Resume** button, including above an already open settings dialog.
HTTP polling, history/UI SSE, audit beacons and terminal attachments pause;
the underlying CLI processes and editor drafts remain intact. Only Resume
dismisses sleep and reconciles the lists/history and terminal connection.
Recorded console replay reconnects at its saved position, and a terminal claim
that finishes after sleep starts cannot reopen a socket behind the overlay.
Resuming never clears a newer-build or expired-login pause.

## Response caches

The shared observer and fallback browser polls read `/api/live` and
`/api/term/list`; their answers are pure functions of source snapshots that have
freshness windows of their own. Since 2026-09-15 both routes keep the
one assembled answer (`polls::PollCache`) and a hot request only checks
that the sources are the ones the entry was built from:

| route | key | expiry |
| --- | --- | --- |
| `/api/live` | the completed scan (`Arc` identity; 3 s TTL above), the shared managed observation (`Arc` identity; 2 s TTL, `None` without a host directory), the lifecycle generation, and the list topology — the `SessionRow` fields in list order — so a session file that only grew keeps the entry | none of its own: the sources' TTLs bound it |
| `/api/term/list` | the lifecycle generation | `TERM_LIST_TTL` = 2 s: host discovery and the receipt list carry no version |

The **lifecycle generation** (`LifecycleService::generation`, `0` without the
service) is a counter the coordinator advances after every mutating command
— create, kill/cancel, takeover, bind, native authorization, stop, discard —
from whichever caller (HTTP, the autobind task, the bug-report worker) and
whatever the outcome (a refused cancel may still have recorded its intent).
The shared managed observation is keyed on it as well
(`ManagedRuntime::observe_shared(force, generation, …)`; `invalidate()`
drops it outright), so an API mutation misses every display cache at once
while a change made behind the server's back — a host started by another
backend, a session file appended — shows up when its source refreshes,
within one poll interval. `?force=1` bypasses both caches (and the shared
observation) and re-populates them.

Only three fields of `/api/live` are per request and are filled in after the
lookup: `managed.cache` and `scan.cache` (`hit`, `age_ms`, `ttl_ms` of the
two source caches) and `scan.spawned_recorded` — a hit reports `0` (or
`null` without a state directory) because nothing was written by that call:
the entry's builder recorded this scan's spawners, and the 10 s tick
records anyway.

`/api/term/list` authorizes nothing, so it reads the shared observation
(the same one `/api/live` reads, `hosts` are identical) instead of a fresh
probe; claim, attach, unleased send, stop and process-evidence binding keep
`runtime::observe`, the fresh uncached probe. Its `sessions` and `pending`
rows are therefore at most 2 s old, the predecessor's `PANES_TTL`.

Display-only observation refreshes reuse the history reader's native index
(up to 3 s old), instead of forcing a second directory scan after opening
history (BUG-20261011-162855-0b94ac). This is a **DELTA** in discovery freshness:
new native membership can take the index window plus the 2 s observation
window to appear. `force=1` still refreshes both. Claim, attach, SEND, stop and
binding still build their fresh native catalog; a display cache never grants
authority.

Agy 1.2.16 main-process fd identity has been checked against a real CLI in a
private HOME with a loopback synthetic gateway, and Agy 1.5.24 additionally
holds `presence/<sid>.lock` persistently while running. The scan resolves the
explicit `SESSIONDOCK_AGY_HOME` and accepts direct `conversations/<sid>.db` or
`presence/<sid>.lock` fds (as well as explicit `--conversation`/`--resume`/`-r`
UUID flags before any positional prompt) for an Agy CLI main process, storing
them as `agy:<lowercase sid>` so unrelated sources do not share the key. It
does not use cwd as Agy identity or the text mirror as its native fd. Nested
CLIs launched by another CLI inside `sdkhost` (for example `agy -p`, `droid
exec`, `codex exec`, `claude -p`, `grok -p`, `kiro-cli`, `codebuddy`) are also
scanned for their own native session identity, while direct `sdkhost`-hosted
CLIs remain owned exclusively by their SDK adapters. Pending binding uses the
same host-child ancestry evidence below. This establishes identity/liveness
evidence, not Agy busy or turn semantics. A real CLI browser test also covers
stopped-session resume ([Agy](agy.md)).

## Pending launches bound by process evidence

The same scan pairs a `Running` receipt of launch kind `new_pending` with its
native record: the host's child process is the root, and an indexed session
of the receipt's source whose owned CLI main process is or descends from it
(`ProcTree::hosted`, the CLI barrier included) is the candidate; exactly one
candidate is bound through the durable lifecycle bind with method
`process` ([lifecycle-http.md](lifecycle-http.md#automatic-binding-by-process-evidence)).
The scan stays read-only and cached exactly as above; the task only runs
while such receipts exist.

## `spawned_by`

Local process scans initialize the single `nest_parent` from observed launch
ancestry during first list publication, `/api/live` assembly and a ten-second
background tick. A newly created child's owned CLI process and its inherited
identity/CLI ancestors (including verified `sdkhost` SDK process owners when a
nested CLI runs beneath an SDK-hosted CLI) supply the evidence; OpenCode instead
pairs a new top-level session with the OpenCode processes running in its
directory at birth, requiring unanimous initiator evidence. A shared directory
alone, a native OpenCode subagent, a shared tmux server and a later resume do
not supply that evidence. The first recorded parent persists after exit.
Explicit attach/detach wins across scans and restart, as described in
[metadata](metadata.md#sidebar-parent).
No `spawned_by` field is written. Verified SSH reports initialize the same
`nest_parent`, preserving explicit decisions;
native subagent relationships remain supplied by the CLI history.
Work that exits between scans without a recorded relation cannot be recovered
from timestamps or a shared working directory alone.

### SSH boundary

Linux direct SSH discovery uses the shared [process-links](process-links.md)
node reports and Hub coordinator. OpenSSH exposes `SSH_CONNECTION` on the remote side as
client address/port and server address/port ([ssh(1)](https://man.openbsd.org/ssh.1)).
That tuple is connection evidence, not a parent session identity. A direct,
unshared connection could be correlated with the launching node's SSH socket and
its process ancestry while both sides remain alive. `ControlMaster` shares one
connection across multiple sessions, so the tuple alone cannot identify a channel's
launcher; jump hosts and NAT also require additional evidence.

A per-launch parent identity could extend coverage to these ambiguous cases.
The current collector skips them. Ordinary session variables are not automatically
forwarded: `SendEnv` needs the server's `AcceptEnv`, and neither changes the
meaning of an existing CLI's own identity variables
([ssh_config(5)](https://man.openbsd.org/ssh_config.5)). Direct connections need no
forwarded marker. Node-scoped resolution, native creation-order checks and durable
process incarnations protect the recorded relationships. Complete short-lived
process coverage and non-Linux adapters remain in [TODO](../TODO.md).

The launcher refuses `CODEX_THREAD_ID`, `CODEX_SESSION_ID` and `CLAUDE_PID`
in profile environments in addition to the session ids, so a web-created
session is never recorded as the child of whatever session started the
service (the launcher `env_clear`s).

## Validation

- `python3 tests/live_browser.py` and the process-tree browser suites that use
  `tests/spawned_by_fixtures.py` (synthetic proc trees).
- Real roots, read-only: the debug binary with the real roots on a loopback
  port versus the deployed
  service's `/api/live`; the uid sets and the reasons for every difference are
  recorded in the batch ledger.

### DELTA: expired Grok active registrations

PID-bearing registrations exclude missing/zombie processes; independent
command/file evidence and legacy PID-less hints retain their existing semantics.
No native registry or session file is rewritten.
`tests/cleanup_counts_browser.py` exercises missing, live and zombie registry
PIDs through the node and Hub cleanup dialogs and counters.
