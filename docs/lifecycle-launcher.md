# Lifecycle launcher

`lifecycle::launcher` turns a server-configured source profile into the argv
passed to `ptyhost`. Browser requests choose `claude`, `codex`, `grok`, `opencode`, or `agy` and a
working directory; the `shell` source opens the selected node's interactive
terminal (labelled SSH in the browser). Executable, fixed arguments, and environment still come
from server configuration, so request JSON cannot become an arbitrary command.

## Configuration compatibility

The launcher JSON contains `host_binary`, `host_dir`, and either `adapters` or
`profiles`. Existing deployments may keep `schema`. Unknown JSON
members and duplicate environment-map keys are accepted by normal serde mapping.
Adapter/profile IDs use the persisted identifier alphabet and do not need a
version suffix.

Existing launcher files automatically gain a fixed `shell` adapter: Unix uses
the service's usable `SHELL`, falling back to `/bin/sh`, with `-i`; Windows uses
`COMSPEC`, falling back to the system `cmd.exe`. An explicit `shell` adapter or
profile overrides this default. Shell launches have `launch_kind: fixed`, no
native SID/UID, and no resume or native binding. They remain reopenable terminal
rows without waiting for an AI conversation record. A node with only host
configuration can offer this terminal without an AI CLI installation.
An exited shell row stays listed until 删除, showing its final screen read-only
([terminal final screen](terminal-final-screen.md)); terminal scrollback itself is
bounded and held in the host's memory, and an exited shell has no resume
operation. Shell-managed history files still follow the selected machine's
shell configuration.

The host command line is `--dir <host dir> run --name <host name> --cwd <cwd>
--meta <json> [--no-record] -- <argv>`. Only a shell session's host keeps its
final screen ([terminal final screen](terminal-final-screen.md)): every other
source gets `--no-record`, because an agent session's record is its native
transcript. A node keeps running the host binary its configuration names, which
may predate the option and rejects it with status 2 before the CLI starts;
before every launch the launcher probes the host (`--dir <host dir>/.probe
--no-record list`, an empty private directory, so no session file is read or
removed) and such a host, which keeps nothing after exit anyway, is simply not told.

DELTA (2026-10-08): unavailable configured CLIs are isolated per source instead
of preventing Web startup.
The host executable must be usable and the host directory must be usable by
`ptyhost`. Individual CLI executable paths remain configured when their files
are deleted, lose execution permission, become directories or have broken
symlinks. These profiles and fixed adapters are marked unavailable before the
first request; they do not prevent the node, history or other clients from
working. The periodic availability probe can enable them again after repair
without editing the configuration. A wrapper that returns 126/127 is likewise
unavailable after its probe. Invalid configuration structure and unusable host
infrastructure still report startup errors.

Executable symlinks are resolved. The launcher checks CLI availability when
the configuration loads and checks the executable again before every spawn,
as it is at that moment: a CLI that updated itself since
the service started (the Windows Claude installer overwrites `claude.exe` in
place; the Unix installer re-targets `~/.local/bin/claude`) launches its
current file without a service restart. Only a path that no longer names an
ordinary executable file is refused (`invalid_launch`).

For a self-updating CLI, configure the executable that its updater maintains.
On Windows, Codex's standalone installer selects the active release through
`packages\standalone\current\bin\codex.exe` under the configured Codex home.
Grok's native updater installs under `.grok\bin\grok.exe` in the user profile.
A versioned Codex release file or an older WinGet Grok package can stay on an
older version even after an update has completed.

Regression: `tests/lifecycle_unavailable_cli_browser.py` opens synthetic history
and creates a working Codex session through the local and Hub pages while four
other configured executables are unusable, then repeats after service restart.

Profiles provide fixed `args`, optional legacy `new_args` and `resume_args`,
`env`, and `env_remove`. Configured argument templates remain compatible, but
missing identity templates no longer disable a source:

- Claude new: `--session-id <generated UUID>`; resume: `--resume <sid>`.
  A stopped, empty Claude SDK creation can start its CLI with `--session-id`
  using the original UID, SID and directory from the server's creation receipt.
  The exact lifecycle launch authorizes the PTY until native history can bind
  the session. This path is limited to a verified creation receipt with no
  native file and no active SDK binding. Existing history uses ordinary resume.
- Codex new: no assigned SID; resume: `resume <sid>`.
- Agy new: no assigned SID; default resume argv: `--conversation <sid>` (plus
  session-scoped `--settings {"model":"…"}` when the native session has a
  recorded model and the profile sets neither `--model` nor `--settings`, so
  resume preserves the conversation's model instead of falling back to global
  `settings.json`).
  Its read-only native mirror and conversation DB fd evidence provide the
  pending-to-native identity path. Model choice uses `--model`; optional effort
  uses `--effort`. The real CLI browser test covers composer input, menus and
  stopped-session continuation. See [Agy](agy.md).
- Grok new: `--session-id <generated UUID>`; resume: `--resume <sid>`.
- OpenCode new: `--session <assigned ses_… id>`, after creating that session
  through `opencode api session.create` ([OpenCode](opencode.md)); resume:
  `--session <sid>`. Each `opencode api` call drains its pipes while it runs,
  logs only exit code and byte counts, and on its 20 s timeout kills only the
  direct child, never a process group: the call may start OpenCode's shared
  background service, which outlives it.

When a configured template contains an exact `{session_id}` or `{sid}` argument,
the launcher substitutes it. Otherwise it appends the command above.
Fixed profile arguments stay before those identity arguments.

OpenCode is an AI CLI source like the others: native UID `opencode:<hash>`,
`new_assigned` launches whose id the launcher creates in OpenCode first,
a resume profile, and no final screen. Its sessions come from
OpenCode's SQLite store through SessionDock's mirror ([OpenCode](opencode.md)).
A node offers OpenCode only when its launcher configuration names exactly one
`opencode` profile, for example `{"id": "opencode-cli-v1", "source":
"opencode", "executable": "<absolute path>", "args": ["opencode"],
"resume_args": ["--session", "{sid}"]}`.

Managed Codex profiles append `-c check_for_update_on_startup=false` for new,
resume and report-worker launches. An interactive startup update exits Codex
before native session creation, abandoning the pending session. Update Codex
outside managed sessions instead (the machine settings below, a scheduled
`codex update`, or an external terminal); this per-invocation override leaves
user configuration and model/effort defaults untouched. When the node has a
Codex app-server endpoint ([codex-sdk.md](codex-sdk.md#terminal-coexistence)) the
same profiles also append `--remote unix://[PATH] -C <launch directory>`; the
launcher first makes the daemon reachable (`codex app-server daemon start`,
bounded) and falls back to the arguments above without `--remote` if it cannot.
Fixed-argv adapters are
unchanged. See the [official configuration reference](https://developers.openai.com/codex/config-reference).

DELTA (shared Codex feature ownership): when adding `--remote`, the launcher
omits the legacy profile's `--enable default_mode_request_user_input` request
(also the joined `--enable=…` and comma-list forms). The shared daemon owns
that setting; a terminal-only override can stop startup at Codex's incompatible
feature/restart prompt. Other features and arguments are preserved. Independent
launches, including the unreachable-daemon fallback, keep the configured flag.
No daemon settings are written and no daemon is restarted to attach a terminal.
`tests/lifecycle_cli_browser.py` exercises new and resumed shared terminals,
their input readiness, and the unchanged independent launch arguments.

DELTA (SDK terminal attachment): a live SDK subscription to the exact native
thread plus a CLI profile targeting the same app-server socket bypasses external
process replacement in `term/takeover`. The new terminal joins that daemon;
the daemon and existing clients are not killed. Independent runtimes and other
pages' terminal leases keep their confirmation behavior. See
[codex-sdk.md](codex-sdk.md#terminal-coexistence).

## Client versions and manual updates

The Machines tab queries each enabled machine for its configured AI clients.
The Hub uses the explicit `/api/nodes/<id>/api/clients…` proxy even if the
machine was previously marked offline. The matrix has one row per enabled
machine and an `↑` button beside each available client version.

**DELTA (release channels).** The arrow compares the installed version with
`latest` from the **same profile on the same machine**. Grok's `stable` and
`unified` builds, for instance, can assign different numbers to the same
public release. Only a confirmed newer version highlights the arrow. A missing
version or a pending or failed lookup leaves the comparison unknown, even
when the response includes an older cached lookup.

`GET /api/clients` runs each non-shell profile's executable with `--version`
(10 s each, in parallel, under lifecycle admission) and returns
`{clients:[{id, source, version?, detail, installed, latest?, latest_state?, update?}]}`.
On success `detail` is the first nonempty output line and `version` its first
`1.2.3`-shaped word. If the probe cannot start, times out or exits nonzero,
`installed` is false. A diagnostic in `detail` cannot supply a version.
Installed-version answers, including missing commands, are cached per profile
for 60 s after a probe finishes. Concurrent requests share one probe per
profile. An expired answer is refreshed on the next request. Version probes
and updates use the profile's fixed arguments, omitting Kiro's chat and
engine selection arguments. On Windows, background version checks (including
startup availability and model-catalog checks), latest-version lookups and
updates use `CREATE_NO_WINDOW` to avoid opening desktop consoles.

The node looks up `latest` in the profile's environment. Grok's
`update --check --json` must succeed and report no error for the node to
use `latestVersion`. Droid and OMP use `update --check`. Kiro has no latest
version lookup. The HTTP lookups use `curl` with the profile's proxy. Claude
reads the npm dist-tag named by `autoUpdatesChannel` in `settings.json`
(default `latest`), Codex and CodeBuddy use npm `latest`, and OpenCode uses
`opencode.ai/update/api/latest/cli/npm`. [Agy](agy.md) reads `version`
from the official updater's `manifests/{os}_{arch}{suffix}.json` at
`antigravity-cli-auto-updater-974169037036.us-central1.run.app`. macOS uses
`darwin`, x86_64 uses `amd64`, aarch64 uses `arm64`, and Linux musl adds `_musl`.
The read-only lookup runs in the background. The response retains the last
successful `latest` and sets `latest_state` to `pending` during a lookup or
`failed` after an error. The next lookup is due after 10 minutes on success
or 1 minute on failure. Curl has a 4 s connect timeout, an 8 s total timeout
per attempt and two retries. The page polls every 2 s while a lookup is pending.

`POST /api/clients/update {id}` claims that profile's update slot (404
`unknown_client` for an unknown or shell ID, 409 `client_update_running` while
one runs). The immediate `{started:true}` response confirms acceptance.
A background thread runs the profile's executable with `update` outside
lifecycle admission. Stdin is closed. A configured `HOME` that exists as a
directory becomes the working directory. After 600 s the node ends the child
process and, on Unix, its process group. It waits at most 5 s for pipes left
open after exit. Running sessions keep their original binary. New launches
resolve the executable again.

**DELTA (update results).** Each profile reports its latest task in `update`.
The node records `running`, `started_at`, `finished_at`, `ok`, `code`, `before`,
`after` and `output` as they become available. `ok` records whether the updater
exited successfully. A failed start, timeout or nonzero exit sets it to false.
The `--version` probes before and after the command refresh the installed
version cache even on update failure. The page reports an unchanged or unreadable
version separately and requires a successful channel lookup to say the
client is current. The node joins stdout and stderr in that order, removes
terminal escapes and progress redraws, redacts sensitive values and retains
the last 4000 bytes at a UTF-8 boundary.

With `SESSIONDOCK_STATE_DIR` set, the node saves the latest task per profile
in `client-updates.json` under that directory. Without it, results stay in
memory. A write failure logs a warning and lets the update continue. If the
service restarts with a task recorded as running, the node reports
`running:false`, `interrupted:true` and an unknown outcome, leaving `ok`,
`code` and `finished_at` unset. Check the current version before retrying.
The node does not replay the command on restart.

Clicking the arrow disables it and shows `…`. The page distinguishes a
rejected request from an unconfirmed submission. After acceptance or
`client_update_running`, the page polls every 2 s. A failed poll leaves
the result pending. When contact resumes, the page reports the result or
an unknown outcome if the record has disappeared. The Machines tab keeps
separate results for each machine and client.

The child inherits the service environment, then applies `env` and
`env_remove`. Session-lineage variables are cleared:
`CLAUDE_CODE_SESSION_ID`, `CODEX_COMPANION_SESSION_ID`,
`GROK_SESSION_ID`, `CODEX_THREAD_ID`, `CODEX_SESSION_ID`, `CLAUDE_PID`, and
Claude Code's in-session markers `CLAUDECODE`, `CLAUDE_CODE_CHILD_SESSION`,
`CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_SESSION_ATTENDED`, `CLAUDE_CODE_EXECPATH`,
`CLAUDE_CODE_MESSAGING_SOCKET` and `CLAUDE_CODE_MESSAGING_TOKEN` (an inherited
`CLAUDE_CODE_CHILD_SESSION` turns transcript saving off, so a service started
from inside a Claude Code session would launch Claude sessions with no native
record). Other `CLAUDE_CODE_*` settings pass through.
Ordinary values such as `TMUX`, custom variables, system paths, proxy settings,
and provider credentials are accepted. Operating-system NUL and environment
name rules still apply.

## Working directories

Working directories have no configured authorization roots. Creation accepts
any absolute path that user expansion and path resolution can resolve. `~user`
uses the operating-system user database on Unix and Windows' user-profile
convention. Existing directory symlinks are followed and the canonical directory
is stored. A missing path produces `needs_create`; only an explicit
`create_cwd: true` retry creates it and its parents. A file or inaccessible path
is rejected by the filesystem.

Directory completion also has no configured root gate. It accepts absolute
paths and current-user `~/`, preserves browser spelling, follows directory
symlinks, hides dot entries until `.` is typed, sorts case-insensitively and
then by original spelling, and returns at most 50 rows (default 24). The
4096-character completion-input check remains. Empty, relative, missing,
inaccessible, and `~other` completion inputs return an empty list.

**DELTA (Windows paths).** Tab completion on a Windows node accepts drive
paths such as `C:\work\` and `C:/work/`, UNC shares such as `\\server\share\`,
and `~\`. It matches the last component without regard to case, keeps the
typed parent path and appends the last separator used in the input. On Unix
a backslash remains part of the filename. The new-session picker uses
`POST /api/term/check-dirs` to check a Windows directory directly on the
selected node, including a drive root or share with no listable parent.

## Launch identity

Every launch carries a generated launch ID and instance ID in immutable host
metadata. [Launch kinds](lifecycle-http.md#launch-identity-kinds) determine
when the native identity is known. Resume resolves the SID and UID from the
native catalog. The client cannot supply arbitrary argv.

A bug-report worker launches the source's one configured CLI through the same
selection as `term/create`; there is no worker-specific profile table or model
policy (a leftover `bug_report_profiles` key is ignored).

## Validation

See [creation, replay and binding](lifecycle-http.md#acceptance-evidence) and
[terminal suites](validation-suites.md#terminal-and-lifecycle).
For argv or environment changes also run [CLI launches](../tests/lifecycle_cli_browser.py).
