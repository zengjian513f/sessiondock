# Codex SDK mode

Idle Codex sessions default to SDK mode when available. [View preferences and runtime
ownership](sdk-ui.md#查看启动与停止) determine which view opens. The SDK talks to the Codex
app-server over JSON-RPC. The ordinary read model supplies persisted history.
The app-server supplies live turns, approvals and questions.

Live items retain native timestamps when supplied. Otherwise the node records
`received_at` on the first item notification, preserving it through deltas,
completion and browser reconnect snapshots. This is backend receipt time,
not browser load time; recovered older items use their native history when available.

References: [Codex SDK](https://learn.chatgpt.com/docs/codex-sdk),
[Codex app-server](https://learn.chatgpt.com/docs/app-server). Verified
against Codex CLI 0.163.0.

## Runtime topology

```text
browser ─HTTP/SSE─▶ SessionDock adapter ─local IPC─▶ sdkhost channel ─WebSocket─▶ native app-server
                                                                            ▲
                                                        default Codex TUI ──┘
```

- DELTA (provider routing): new sessions default to `openai`. Existing sessions
  retain their native `modelProvider`; absent/empty metadata falls back to `openai`.
  Codex 0.166.0 checks provider identity at process level, so the node keeps one
  connection per native listener and routes all thread operations to its owner.
- With `SESSIONDOCK_CODEX_APP_SERVER` unset, the node discovers the ordinary
  `<CODEX_HOME>/app-server-control/app-server-control.sock` without replacing it.
  Already-loaded threads stay on their owning process. Otherwise `config/read`
  identifies whether the shared process matches the requested provider. A missing
  provider listener starts on demand with `codex -c model_provider=… app-server
  --listen unix://…`, using the same `CODEX_HOME`, native authentication and history.
  Additional sockets live under `<CODEX_HOME>/sd-providers/`, with UTF-8 provider
  IDs encoded as hexadecimal filenames (not hashes); process output lives in the
  private sdkhost directory.
  Listeners launched by SessionDock belong to sdkhost. Its separate opaque
  WebSocket channel keeps the native subscription alive during service outages.
  The adapter persists initialization, RPC numbering, output position and pending
  server requests; reconnecting to that channel does not initialize it again.
  Existing external daemons retain their original owner.
  DELTA (channel checkpoint pressure): output updates share one pending checkpoint
  per channel (including all sessions multiplexed on it). Updates within 25 ms
  merge into the latest state; obsolete full snapshots are never queued. Each
  complete batch is persisted before its notifications are dispatched. Raw
  output remains in sdkhost, including any incomplete trailing frame.
  The sender runs independently of output consumption. Confirmed `written`
  receipts retire historical outbox entries in batches; initialization and the
  highest RPC remain as small compatibility anchors for restart and rollback.
  Unconfirmed inputs and approvals retain their transport identities and are
  never coalesced with other user actions or replayed after an unknown receipt.
  A channel generation finishes its checkpoint writes before a replacement
  attaches. [Checkpoint pressure coverage](../tests/codex_sdk_checkpoint_browser.py)
  restores a large legacy ledger, streams 12,000 deltas through Chromium, checks
  actual checkpoint write counts, and verifies same-host recovery without
  repeated initialization, input or approval replies.
  DELTA (repeatable reads): loaded-thread polling, history/turn reads, model and
  configuration reads, account limits and goal reads use a separate unsubscribed
  WebSocket. It initializes as `sessiondock-query`, multiplexes pending reads and
  never resumes threads, sends input or answers approvals. Local query replies
  can carry a complete native turn in one WebSocket message. Both Unix and
  loopback transports accept it without a separate frame or message size limit.
  Preview subscriptions filter completed tools before copying the snapshot.
  A failed initial event stream shows 重连中 until a snapshot or resumed stream
  confirms the thread state. See [large turn recovery](../tests/codex_sdk_history_gap_browser.py).
  Its requests/results
  do not enter the durable channel, checkpoints, raw output or transport receipts.
  Its writer runs independently of the response reader, so a large pending
  request cannot block draining a large reply. Each pending request has its own
  deadline; overlapping successful reads do not inherit an expired timer.
  Closing or timing out that socket does not close the owning subscription; the
  next read reconnects without replaying mutations. Provider routing still checks
  native configuration; account refresh keeps its existing notification/open/turn
  semantics and concurrent-read sharing, without introducing stale TTL results.
  sdkhost write already deduplicates by transport ID, so the sender does not make
  a separate receipt lookup before every write. Streaming text appends in place;
  incomplete JSON frames resume scanning at the previous chunk boundary.
  Native close/archive/delete takes precedence over an earlier resume reply,
  including when both arrive in one batch; its suspended continuation cannot
  restore the removed subscription.
  Hosted listeners survive ordinary SessionDock restarts; observations and
  subscription recovery discover them without starting historical sessions.
  DELTA (BUG-20261203-160101-49973d): on Linux, if the control socket is
  unavailable and sdkhost's saved status predates the current system boot, the
  Codex adapter can start a fresh provider listener on demand and open a fresh
  channel. The new channel resumes the existing native thread and preserves
  the former channel checkpoint and host output. Messages and approval replies
  from that checkpoint are not sent again. A lost host from the current boot
  without a saved exit still reports the connection failure.
  DELTA (BUG-20261125-093448-6d0632): an empty loaded thread has no rollout
  for native `thread/resume`. Its surviving sdkhost channel retains acknowledged
  subscription metadata and settings; after a fresh native read confirms the
  loaded thread, recovery reuses that exact subscription without resume or input.
  Older channel checkpoints recover this metadata once from their consumed
  sdkhost output, without replaying notifications or RPCs. An unloaded thread,
  replaced channel or creation receipt alone does not authorize this reuse.
  [Creation/restart coverage](../tests/sdk_creation_retention_browser.py) checks
  current and older checkpoints, node/Hub entry, drafts, settings and one first
  SEND on the original native identity.
  A connection failure resets only that connection's threads; generations are
  unique across listeners. Model lists are cached per connection.
- An explicit socket remains operator-managed: no extra processes are started,
  and native provider mismatch errors remain visible. `off` disables SDK mode;
  Windows also accepts the authenticated loopback WebSocket transport below.
  No global provider configuration,
  credential files or existing conversation provider fields are changed.
- A configured Codex launcher whose installation probe reports missing or
  non-executable (including wrappers returning 126/127) also reports
  `codex_sdk: false` and refuses SDK requests. The node and Hub new-session
  pickers use the owning node's current capability, including after restart.
  Explicit app-server integrations without a CLI launcher retain their existing
  explicit-endpoint contract. The five-provider matrix is covered by
  [sdk_cli_availability_browser.py](../tests/sdk_cli_availability_browser.py).
- Handshake: `initialize` with `clientInfo.name = "sessiondock"` and
  `capabilities.experimentalApi = true`, then `initialized`.
- A thread is resumed (`thread/resume`, `excludeTurns: true`) at most once per
  connection; later pages reuse it. DELTA: after fresh runtime ownership confirms
  the thread is running, browser re-entry subscribes directly to its snapshot
  without an extra `open` request. Explicit Start still opens the thread.
  For [large text previews](history-pages.md#large-codex-text-preview),
  `preview=1` on the events stream omits the duplicate turn item array
  and completed tool replay from the subscriber's snapshot. Requests,
  active items and subsequent events remain live. Opening full history
  subscribes again without a preview cursor to restore completed tool cards.
  Sending, steering, queue actions and receipt lookup use the same indexed
  main thread as the stream so concurrent appends cannot invalidate a full
  history read during delivery. Child views still resolve their own native scope.
  [Loading regression](../tests/sdk_loading_browser.py) holds unrelated Hub
  inventory and verifies two pages reuse the native connection without extra
  initialization, resume, turn recovery or inference. Before resuming, `thread/read` with
  `includeTurns: false` supplies the thread's native `modelProvider`, which is
  passed explicitly to resume on the selected provider process. Native read,
  configuration and resume errors remain visible; no per-request override is
  treated as a substitute for selecting the correct process. Coverage includes
  [synthetic process routing](../tests/codex_sdk_provider_browser.py) and
  [real Codex browser routing](../tests/codex_sdk_provider_routing_browser_real.py)
  with isolated Luna/low sessions and no inference input.
  If it is already active without a local
  turn ID, the bridge reads the newest turn (`thread/turns/list`, `limit: 1`,
  descending, full items) before publishing its snapshot. This restores
  explicit steer, interrupt and all replies/tools for work started in a TUI
  before subscription. Summary items omit replies/tools and cannot replace
  the active turn's native history (BUG-20261018-091356-69d2ff). Notifications
  received during recovery keep their newer bodies in the native item order.
  A turn completed during recovery is never resurrected.
  DELTA (BUG-20261024-154228-478a04): page closure and conversation inactivity
  never unsubscribe a managed thread. The bridge retains its subscription until
  explicit stop/discard or a native thread close/archive/delete notification.
  Codex's last-subscriber inactivity grace period can unload the native runtime;
  a completed turn is not evidence that background terminals or subagents ended.
  `<state>/codex-sdk-subscriptions.json` records successfully managed thread IDs
  scoped to the configured socket. After connection loss or service restart a
  five-second worker reconnects without starting a daemon, checks
  `thread/loaded/list`, and restores only recorded, still-loaded threads. It does
  not submit input, adopt unrelated daemon threads, or restart historical sessions.
  Explicit stop removes retention and interrupts/unsubscribes the selected thread
  and its native spawned descendants, including multiple generations. Native
  `thread/list` ancestry is paginated across active and archived metadata with
  `useStateDbOnly`, so unreadable history
  cannot block stopping. Independent forks and display nesting are excluded.
  The root is interrupted first; descendant discovery repeats to include late
  spawns, then the root is unsubscribed again after child events. If the root has
  already unloaded, loaded descendants locate their existing listener without
  resuming the parent. Every discovered
  member is attempted; partial failures remain visible and retryable. Discard
  uses the same stop path and retires the creation receipt only after success.
  Already-unloaded threads accept the existing daemon's `notLoaded` response;
  stop/discard never read or resume a missing rollout or start a daemon.
  Discard removes the pending thread's retention record before its native request. Recovery is
  serialized with each member's stop/discard operation. A service outage beyond the native grace
  period cannot guarantee runtime survival. Installations without this new record
  begin retaining threads when they next successfully open/create them; old create
  receipts are not ownership evidence and are not bulk-resumed on upgrade.
  When a connection closes its attached pages get `bridge/reset` and reconnects.
  The browser reconnects a permanently closed EventSource or a stream that
  delivers no heartbeat or SDK event for 30 seconds. Closing or switching the
  view cancels the watchdog. Reconnection retains the unsent draft and restores
  the live stream from its accepted cursor or a fresh snapshot.
  A native RPC that reaches its 120-second deadline retires the whole bridge
  connection, fails its pending calls and triggers retained-subscription
  recovery. After checkpoint writes finish, the adapter terminates the timed-out
  WebSocket relay so recovery opens a fresh socket to the same native daemon. Waiting for that deadline outlives
  a cancelled HTTP request; a Hub timeout or page navigation cannot disable it.
  Uncertain input is not replayed, and a fresh snapshot replaces stale turn state.
  [Silent-socket browser coverage](../tests/codex_sdk_stalled_browser.py) interrupts
  a turn, abandons the HTTP request, recovers idle state and explicitly continues.
  A transient network/server failure during reconnect keeps retrying; a browser
  regression injects a 503 before allowing the real snapshot stream to recover.
  The browser regression closes the SDK view during a live turn, generates
  progress while detached and restores it without resume/unsubscribe/interrupt.

### Windows local listeners

DELTA (Windows SDK parity): with no explicit app-server address, Windows uses
one native `codex app-server --listen ws://127.0.0.1:<allocated-port>` per
provider. The configured Codex launcher executable, fixed arguments and
environment select the installation; `CODEX_HOME` comes from the configured
sessions root. No model, approval or sandbox defaults are invented or written.
Linux/macOS keep their native Unix daemon discovery and startup.

`<CODEX_HOME>/sd-providers/<hex-provider>.listener.json` records the loopback
address, provider, PID and kernel creation time. A sibling `.listener.token`
contains a fresh random capability token, passed to native Codex using
`--ws-auth capability-token --ws-token-file`. The directory has an inheritable
current-user-only Windows ACL before these files are written. A per-provider
OS file lock serializes startup across web-service processes and terminal
launches. Reattachment checks the recorded process incarnation and owner, then
performs an authenticated WebSocket handshake. A living but unreachable
listener is reported unavailable, never replaced. Unreadable identity or an
incomplete startup record also stays visible; neither authorizes another writer.

A listener starts only for an explicit SDK/terminal action. Read-only discovery
and retained-subscription recovery attach to existing listeners without starting
historical sessions. Detached, breakaway children survive web-service restart;
a job that forbids breakaway produces a launch error. A dead recorded process
may be replaced on the next explicit action, with a new port/token. An interrupted
or uncertain turn is never replayed. The existing thread routing, settings,
approvals, steering, input queue and reconnect snapshots use the same JSON-RPC
connection implementation on both transports. Stopping a thread uses native
interrupt/unsubscribe; it does not stop unrelated threads or its provider process.

Explicit `SESSIONDOCK_CODEX_APP_SERVER=ws://<loopback-IP>:<port>` remains
operator-managed on all supported platforms and requires
`SESSIONDOCK_CODEX_APP_SERVER_TOKEN` in the service environment. Only literal
loopback IP addresses are accepted; no wildcard listener, remote host or URL
credential is supported. The token is never placed in launcher argv or logs.
Windows auto mode does not require either environment variable.

Native capability evidence: Windows Codex 0.167.1 help and experimental JSON
schemas support WS, capability-token authentication and
`--remote-auth-token-env`; official WS transport remains experimental.
Synthetic browser coverage runs [SDK interaction](../tests/codex_sdk_browser.py)
and [creation](../tests/codex_sdk_create_browser.py) with `--transport ws`.
[WS lifecycle coverage](../tests/codex_sdk_websocket_browser.py) checks rejected
authentication, reconnect without replay, service restart and terminal arguments.
The [Windows native browser suite](../tests/codex_sdk_windows_browser_real.py)
uses temporary homes and Luna/low without inference to exercise automatic
provider listeners and restart attachment.

### Terminal coexistence

Managed terminal creation uses the same provider selection: new sessions use
`openai`, resumes select the native owner. The chosen socket is recorded in the
internal launch receipt and passed as `--remote`; a provider-specific SDK thread
therefore joins its own listener rather than the unrelated default daemon.

DELTA (SDK → PTY): when this bridge has the exact thread loaded on a live
connection, and the configured Codex CLI profile joins that same native listener,
opening 终端 starts or reuses a TUI client of the shared daemon. It does not
ask to replace an external process or signal that daemon, even if process
discovery finds it holding the rollout. An independent writer and a terminal
lease held by another browser still follow their existing confirmation flow.
DELTA (BUG-20261018-030737-e115f2, BUG-20261018-153253-e86c26): a thread loaded
on the configured shared daemon is a managed session and shows the existing blue marker
in the sidebar and header, including idle and newly created threads. Merely
selecting SDK or failing to resume does not establish ownership. Disconnect
or unsubscribe removes the bridge's subscription evidence; a read-only
`thread/loaded/list` observation still identifies threads retained by the daemon,
including before the first click and after a service restart. Observation never
starts the daemon, resumes threads or grants terminal coexistence authority;
unload or failed observation withdraws discovered evidence. Destructive migration/trash
checks freshly query native loaded threads and retain stopped-but-loaded writers;
an unsubscribe reply does not prove that delayed native writes have finished.
DELTA (BUG-20261126-030145-19ff02): stopped threads still observed in native loaded/list
are carried separately in `/api/live.retained_sdk_uids` through nodes and Hub.
The sidebar and header show a gray “已停止，等待原生卸载” marker until native
observation confirms unload. The sidebar preserves any unread count. A CLI, SDK
or native child still running on the row takes precedence over pending unload.
Explicit stop already removes bridge retention and unsubscribes; the installed
protocol offers no immediate unload request, and other clients may retain subscriptions.
DELTA (BUG-20261117-022739-f304d7): `/api/live.sdk_child_uids` identifies list
rows with loaded native spawned descendants, including an unloaded parent.
This is separate from the parent's own SDK/process ownership and never resumes
it. Single-session and mounted-tree stop remain available for those rows;
the lifecycle stop checks native ancestry even when the root has unloaded.
Stopped-but-loaded descendants contribute to the parent's retained marker until
native unload, while migration continues to check every actual writer.
An external process
alone stays green.
`/api/live.sdk_uids` carries this evidence through the Hub and live events,
separately from `tmux_uids`, which continues to mean console ownership. SDK
connection snapshots also reconcile live state, so opening/reconnecting between
global observer samples cannot leave a stale green marker. An attached main-thread
SDK snapshot is also direct display evidence, independent of delayed/partial fleet
reads; close, stream error or bridge reset withdraws that local evidence. A live
CLI observation with an exact managed terminal binding likewise stays blue when
the fleet response is missing it. These display fallbacks do not alter process
control or claim that a failed SDK open succeeded (follow-up screenshot to the
same report). Browser coverage:
[codex_sdk_status_browser.py](../tests/codex_sdk_status_browser.py),
[codex_sdk_create_browser.py](../tests/codex_sdk_create_browser.py),
[codex_sdk_terminal_browser.py](../tests/codex_sdk_terminal_browser.py).

SDK execution does not depend on a PTY attachment. The terminal browser regression now requires SDK output and an approval card
before any private PTY exists, then completes that same turn after switching
views, with no second submission.

Two clients share one live thread only when both use the same app-server, and
Codex 0.163 gives each of these a different runtime: a plain `codex` /
`codex resume` joins the shared daemon, but any `-c` override makes it run an
in-process runtime that nobody else can reach (and that holds the rollout's
writer lock, so the daemon answers `already has an active writer`).

SessionDock-launched Codex terminals therefore join the daemon: the launcher
appends `--remote unix://` (`unix://<path>` for an explicit endpoint) and
`-C <launch directory>` after its existing arguments, for new, resume and
report-worker launches ([lifecycle-launcher.md](lifecycle-launcher.md)). Verified
on 0.163.0: `-m` and `-c model_reasoning_effort` still apply under `--remote`;
without `-C` the daemon starts the thread in *its own* directory, so `-C` is
required; a TUI told to `--remote` never starts a daemon and exits with a
connection error when none runs, so before each Codex launch the launcher
connects, else runs `codex app-server daemon start` (bounded 30 s) and, if the
daemon still is not reachable, launches the old way without `--remote`.
Shared launches omit the old launcher's `--enable default_mode_request_user_input`
override and use the daemon's setting, avoiding a feature-mismatch restart prompt;
independent fallback launches retain it ([launcher contract](lifecycle-launcher.md)).

Windows managed terminals resolve the selected provider's persisted endpoint,
pass `--remote ws://127.0.0.1:<port>` and
`--remote-auth-token-env SESSIONDOCK_CODEX_APP_SERVER_TOKEN`, and receive the
private token plus the same `CODEX_HOME` in their child environment. Explicit WS
terminals use the service's token. A WS handshake failure fails the terminal
launch instead of falling back to an independent runtime. Browser and terminal
therefore share the native thread and its writer; no user CLI defaults change.

For Unix sockets, the default endpoint applies only when the configured Codex sessions root's
parent is the `CODEX_HOME` the CLI itself resolves (`$CODEX_HOME`, else
`~/.codex`); an isolated home (tests, other roots) is never joined. Only
terminals started after this change share; an already running terminal keeps
its own runtime until it is restarted, and the SDK view reports
`409 codex_sdk_thread_busy` ("正被另一个独立运行的 Codex 进程占用") if such a
process holds the thread. Consequences of a shared daemon: commands the agent
runs inherit the *daemon's* environment (the one SessionDock or the first TUI
had when it started the daemon), not each terminal's; and restarting or
updating the daemon ends every attached terminal.

An SDK view rejected with `codex_sdk_thread_busy` retries only its open request
with backoff from 1 second up to 30 seconds, so an independent writer's exit
allows the same page to connect. The error stays visible until open succeeds.
Clicking the selected SDK button or reselecting the session retries a failed
open immediately; a healthy connection is reused. Closing or switching the
view cancels pending retries and open reads. Recovery preserves history and
the unsent draft and never replays SEND. BUG-20261018-030340-bc6f60 showed a
successful host exit at `03:02:59.251Z` (code 0), an Exited lifecycle receipt
and browser `running: false`, followed by an SDK click and same-session
selection that both returned without retrying the failed open. The audit did
not capture the original SDK RPC error; the attachment shows the writer-lock
notice. [Recovery browser coverage](../tests/codex_sdk_recovery_browser.py)
exercises native lock rejection, a real private PTY stop and subsequent SDK SEND.

## Explicit provider migration maintenance

For an explicitly authorized migration between compatible backends, use
`python3 deploy/codex_provider_migrate.py --home <codex-home> --thread <sid>
--from-provider <old> --to-provider <new> --backup <new-private-directory>`.
The default is a read-only plan; `--apply` performs the single-thread change.
Native writer coordination prevents changing a loaded writer. The tool backs
up the rollout and selected database metadata, changes only the provider in
session metadata and the latest owned settings snapshot, and adjusts dependent
turn/projection byte offsets. Earlier settings remain historical records.
It does not change the global provider, submit input, or restart a daemon.
The backup contains private session data and must not be committed or shared.
The [real native browser regression](../tests/codex_provider_migrate_browser_real.py)
uses a temporary home and synthetic paginated history without inference requests.

## HTTP

Existing-session routes take the page's opaque session `uid` (query or body), so a Hub
forwards them to the owning node. Create takes `_node` on a Hub; model discovery
also accepts `node` without an existing session. Both main and subagent `codex` views resolve through `native_scope(uid, agent)`;
the optional `agent` query/body field selects an exact owned child and its own
native thread ID. Other sources answer `400 codex_sdk_unsupported`. The
mode is declared by `capabilities.codex_sdk` (node: endpoint configured; Hub:
always, per-node failures degrade per request with `501 codex_sdk_disabled`).

Codex's native revert and fork boundaries are whole turns. The SDK offers
message-bubble revert and fork before the first user input of a turn, skipping
native records that contain only hidden startup context. An input
steered into an existing turn is still shown and can be copied. It does not
offer a separate boundary, even when the first input is outside the loaded
history window. The `/revert` chooser lists exactly the turns with a revert
button in the current SDK view. Loading more history in the chooser adds the
same inputs to the conversation and the picker. `/revert <turn-id>` addresses
a native turn directly.

| Route | Effect |
| --- | --- |
| POST `/api/codex-sdk/create` `{request_id, cwd, create_cwd?, model?, effort?, service_tier?, launch_parent_uid?, no_parent?}` | Calls `thread/start` with `serviceTier` for an explicit tier. Returns `{uid, session, cwd, thread_id, raw}` or `needs_create` before startup if the directory is missing. See [parent selection](metadata.md#创建时指定父会话) for `launch_parent_sid` in SID mode. |
| POST `/api/codex-sdk/discard` `{uid}` | Unsubscribe and remove an unpersisted create receipt; native history is preserved if it appeared meanwhile |
| POST `/api/codex-sdk/open` `{uid}` | Connect/resume; returns `{thread_id, raw: summary}` |
| GET `/api/codex-sdk/events?uid=` | SSE: first a `snapshot`, then every thread event |
| POST `/api/codex-sdk/turn` `{uid, request_id?, text?, attachments?, quotes?, model?, effort?, expected_turn_id?}` | With `expected_turn_id`, direct native steer; otherwise server-owned FIFO input; starts immediately when idle, otherwise waits; repeated `request_id` returns the same submission; staged attachments are resolved once |
| POST `/api/codex-sdk/queue` `{uid, agent?, id, action}` | `cancel`, `retry`, or explicit `steer` of one queued input (`expectedTurnId`); `dismiss` acknowledges an unconsumed receipt from a terminal turn without resending or cancelling input |
| POST `/api/codex-sdk/interrupt` `{uid}` | `turn/interrupt` for the in-flight turn (`409 codex_sdk_idle` without one) |
| POST `/api/codex-sdk/respond` `{uid, key, result}` | JSON-RPC result for one open server request (`409 codex_sdk_request_gone` once resolved or from an older connection) |
| GET `/api/codex-sdk/models?uid=&refresh=` | `model/list` on the selected provider connection. The memory cache lasts 5 minutes. Without `uid`, the node can serve the saved catalog immediately from `<SESSIONDOCK_STATE_DIR>/models/codex-sdk.json`. A read of a saved catalog older than 5 minutes can query the running app-server in the background, once per node every 5 minutes even after failure. The next open uses the latest successful list. `refresh=1` bypasses both SessionDock caches and waits for `model/list`, which follows Codex's own provider cache policy. |
| GET `/api/codex-sdk/limits?uid=` | `account/rateLimits/read`: windows, credits and earned reset cards (account-wide) |
| POST `/api/codex-sdk/reset-credit` `{uid, credit_id?, idempotency_key}` | `account/rateLimitResetCredit/consume` for the chosen card, then a fresh read; returns `{outcome, limits}` |
| GET `/api/codex-sdk/tool-output?uid=&agent=&turn=&item=` | Full output field or file changes of the selected active turn item |
| POST `/api/codex-sdk/turns` `{uid, cursor?}` | `thread/turns/list`, newest first, with summary items and native pagination |
| POST `/api/codex-sdk/rename` `{uid, agent?, name}` | `thread/name/set`; native name validation and persistence, then refresh the inventory and pending creation title |
| POST `/api/codex-sdk/fork` `{uid, last_turn_id?, before_turn_id?}` | `thread/fork`; optional native child revert before a selected turn; returns the new identity and navigable session |
| POST `/api/codex-sdk/revert` `{uid, before_turn_id}` | `thread/revert`; removes the selected turn and later conversation, without reverting workspace files |
| POST `/api/codex-sdk/compact` `{uid}` | `thread/compact/start`; progress uses ordinary turn/item events |
| POST `/api/codex-sdk/review` `{uid, target}` | `review/start` with inline delivery; uncommitted changes, base branch, commit or custom instructions |
| POST `/api/codex-sdk/controls/settings` `{uid, model?, effort?, mode?, approval_policy?, sandbox_policy?, service_tier?}` | `thread/settings/update`; only explicit changes are sent, effective settings arrive through notifications |
| POST `/api/codex-sdk/controls/shell` `{uid, command}` | `thread/shellCommand`, the CLI's direct `!command` semantics; output uses command execution items |

Errors: `503 codex_sdk_unavailable` (socket unreachable / start failed),
`409 codex_sdk_thread_busy` (the rollout's writer lock is held by an independent
runtime), `502 codex_sdk_disconnected` (connection lost or 120 s timeout; the call may
have run), `502 codex_sdk_rejected` (JSON-RPC error from the app-server, its
message forwarded).

### Event stream

Each SSE `sdk` event is `{"seq", "method", "raw"}`; `raw` carries the native
app-server params with the projections below (it is an opaque key for the Hub's namespace
rewrite). The first event is `{"type": "snapshot", "raw": {summary, turn,
items, requests}}`: the turn in flight with its items as accumulated so far
(deltas applied) and the open server requests. Snapshot and subscription are
taken under one lock, so no event is missed or duplicated. `heartbeat` events
keep proxies alive; a lagging page receives `bridge/reset` and reloads.

DELTA. Completed command, function, dynamic tool and successful MCP results
larger than 4096 UTF-8 bytes use a character-aligned tail. File changes keep
paths and kinds. The node marks these items `sdk_tool_tail` and the browser
fetches the selected field on disclosure. Error objects and exit codes are
preserved. Command deltas remain live until completion. The bridge keeps
newly completed output available through the current turn because native
history can lag behind notifications. During cold recovery the native
protocol requires one full turn to recover replies. The bridge projects
completed tools before retaining the turn, and re-reads that turn only
on demand for a recovered tool. After completion the browser uses the
[history detail reader](history-pages.md#codex-tool-previews).

DELTA: `open.raw.background_commands`, `snapshot.raw.background_commands`,
and `bridge/backgroundCommands.raw.background_commands` describe running commands
of the selected native thread, including an idle thread after its foreground
turn completes. The bridge uses the paginated `thread/backgroundTerminals/list`
on the existing listener via its unsubscribed query connection. This method
requires `experimentalApi: true`. A daemon without the method leaves the list
empty. A temporary query failure leaves a connected SDK's last confirmed list
in place. Ordinary Codex conversations can use `POST /api/native-sdk/background_tasks`
with `{uid, agent?}` to refresh the exact thread on an existing listener.
An unavailable observation is represented by `raw.background_commands: null`.
An independent CLI runtime without that listener has no list.
Looking up a list does not start a daemon, resume or subscribe to a thread, or
control a terminal. Parent and child lookups use their own native IDs.

Each listed entry uses the native `itemId` as `task`. With `output_available`,
the shared `POST /api/native-sdk/background_output` route reads the selected
task's current tail for `{uid, agent?, task}`. The bridge matches only
`item/commandExecution/outputDelta` notifications for that thread and item
on the owning connection. `terminalInteraction` reports input and contributes
no output. The reply carries up to 64 KiB of observed UTF-8 output and marks a
clipped or potentially missing beginning. The native list has no output buffer,
so output before observation or during disconnection cannot be replayed. New
connection state starts with a new tail. Ended tasks disappear at the next
successful native list read and their tail is discarded. An empty live output
is distinct from an ended task. Snapshots and list updates carry no log text.
Coverage: [Codex background terminals](../tests/codex_sdk_background_terminals_browser.py).

Server requests are forwarded as their own method with
`raw = {key, params}`, where `key` is the JSON spelling of the request id.
Handled: `item/commandExecution/requestApproval`,
`item/fileChange/requestApproval`, `item/tool/requestUserInput`,
`item/permissions/requestApproval`, `mcpServer/elicitation/request`. Any
other request, or one whose thread no page has opened, is refused at once with
JSON-RPC `-32601`, so the daemon never waits on an answer nobody can give.
`serverRequest/resolved` removes the card for every page (and for any other
client of the daemon).

MCP form answers retain their entered JSON on a parse error and show the error
inside the request card; invalid JSON never becomes an accepted empty object.
Native `collabAgentToolCall` items use `agentsStates` for child results and
statuses, through the existing expandable tool cards.

DELTA (BUG-20261018-050342-5d4448): `request_user_input_async` emits an
`agentMessage` with `delivery: "async"` and `questions: [{title, options?}]`,
not a server request. SDK renders these as the existing radio/free-text cards;
continued output appears above the pending cards, preserving entered answers
and keeping the cards outside tool groups. Explicit 提交回答 sends the question
and chosen/free-text answer through the durable SDK queue, then explicitly
steers if the turn is still active; idle answers start a turn. A failed steer
leaves the saved answer visible in the queue. No JSON-RPC request result is
invented, and the composer draft is preserved. Reload recovers live questions
from the snapshot and historical async tool arguments after the latest user
message, deduplicated by native call/item ID; ordinary user replies supersede
those earlier cards. `accepted: true` is the tool acknowledgment, not an answer.
Validation: [async question browser suite](../tests/codex_sdk_questions_browser.py).

## Creation

This section describes SessionDock's SDK create API. The separate
`@openai/codex-sdk` package starts native `codex exec` processes and uses
[local process attribution](metadata.md#sidebar-parent) for sidebar attachment,
including when launched by a background dispatcher.

DELTA (BUG-20261124-132117-e392e5): Codex new-session and report workers offer
the selected model's advertised service tiers. 配置默认 omits the override.
Normal explicitly uses the native ID `default`. The browser remembers a choice
per dialog, machine and model, and restores it while the tier is available.
SDK creation sends the selected native ID in `thread/start.serviceTier`, before
any turn, and includes it in the creation replay parameters.

DELTA (SDK default and lazy creation): choosing Codex in 新建会话 uses
`thread/start` directly, without a PTY or `api/term/create`, on an SDK-enabled
node. Model discovery uses `model/list`; the selected effort rides in
`config.model_reasoning_effort`. Other sources and SDK-disabled nodes retain
their existing launcher flow. Continuation launches retain their existing
message/attachment contract during the transition.

Like the CLI, a new thread initially has no native rollout. Its private
create receipt supplies an empty SDK page and a sidebar row through
`api/term/list.sdk_sessions`, including after a browser reload. The node keeps
that thread loaded. First SEND calls `turn/start`; Codex owns the first native
write. The UID derives from the daemon's rollout path and stays identical when
the normal inventory replaces the receipt. No placeholder file, forced name
or synthetic history is written. DELTA (BUG-20261019-032629-1ba6cf): with a
configured state directory, creation receipts and completed same-`request_id`
results are saved before success in
`codex-sdk-sessions.sqlite`. A node update/restart before first SEND preserves
the UID/SID and empty page; reattachment resumes that exact thread on the
surviving daemon. Retries, including a lost HTTP response followed by a restart,
reuse the completed attempt. Without a state directory these receipts remain
memory-only. Native handoff and explicit discard durably retire the pending row,
retaining request identity so neither a restart nor a retry resurrects it.
No restart creates another thread or replays SEND. This does not restore an
empty thread lost by the daemon itself or recover old, already-lost memory-only
receipts (BUG-20261019-032629-1ba6cf).
Browser regression: [creation retention](../tests/sdk_creation_retention_browser.py).

DELTA (BUG-20261114-233657-ab4cea): before sending `thread/start`, the node saves
the request, original caller/continuation context and exact hosted channel/RPC
binding in `codex-sdk-creates.json`. A timed-out waiter does not discard a later
successful native reply: the reader saves its identity receipt and original
display parent before advancing the output checkpoint. Pending attempts recover
on node restart through the same hosted channel; retries never issue a second
native start. If that channel has been replaced, the result remains uncertain
instead of creating another thread. Existing explicit attach/detach decisions
take precedence. This cannot reconstruct provenance for requests lost before
this journal existed, and does not infer parents from message text.
Browser regression: [late creation](../tests/codex_sdk_late_create_browser.py)
also checks first SEND, native child discovery and migration-tree membership.

### Record external SDK launches

A Linux dispatcher using `@openai/codex-sdk` can record the display parent
for short-lived workers through the node's direct loopback listener. Collect
`event.thread_id` from each `thread.started` event emitted by a **new**
`startThread()`, including turns that later fail. Send those IDs in one request
from the dispatcher before it exits.

```js
const response = await fetch(new URL("/api/codex-sdk/record-launches", nodeUrl), {
  method: "POST",
  headers: { "Content-Type": "application/json" },
  body: JSON.stringify({ thread_ids: startedThreadIds }),
});
if (!response.ok) throw new Error(`SessionDock launch receipt: ${response.status}`);
const { recorded, pending, skipped } = await response.json();
```

`nodeUrl` is the local node listener, for example `http://127.0.0.1:8741`.
SessionDock derives the parent from the dispatcher's live socket and process
ancestry or inherited session identity. The child may have already exited.
`recorded` contains IDs with the expected parent. The node persists `pending` IDs with their verified local dispatcher.
Inventory publication or background discovery completes them when native history
appears, including after a restart. The dispatcher can exit after acknowledgement
and can resend the same batch after a lost response. `skipped` covers existing parent decisions and conflicting identities.
A dispatcher with no verifiable parent receives HTTP 409.

## View

Shared status, layout, conditional menus and immediate cached usage follow
[the SDK UI contract](sdk-ui.md). The details below describe Codex protocol
behavior; they do not require other sources to expose unsupported controls.

- `#a-sdk` (chat bubble with brackets) sits first in the session view
  group and is shown for Codex main sessions and subagent views when the capability is
  declared (per owning node on the Hub). Opening or reloading a Codex main
  session or subagent selects SDK by default. An explicit switch to 对话/终端 lasts for
  the current page; background refreshes do not switch it back. It opens through `SessionContentView` like 信息/资源; the header
  stays, the message list, composer and terminal pane are hidden.
- Cold entry selects SDK immediately, before the native history response. The
  SDK connects while the existing history request is pending; its loading state
  stays inside the SDK surface instead of showing the console placeholder.
  The history consumer waits for that request's cache admission, so complete
  history is not fetched twice. A manual switch away while it loads is preserved.

- History is displayed independently of app-server open and the first SSE snapshot.
  The native JSONL head/tail window already read for `(uid, agent)` is reused on
  entry, including its omitted middle. SDK entry never silently fills this gap.
  The existing “加载中间 N 条消息” control reads finite native-history pages only
  on an explicit click; a second click stops a chain. Failures, explicit reload
  and view-generation guards share the conversation view's page implementation.
  Fallback catch-up also requests a window if the native checkpoint resets.
  The snapshot reconciles live items
  against that history without a second read. Connection errors remain visible
  alongside readable history.
  `codex_sdk_browser.py` holds open and SSE independently, checks readable history
  on failure, and asserts a single history read on complete-cache entry.
- History: `fetchMessages(uid, {agent})` rendered by the same `planTurns` / `buildPlan`, so
  persisted turns look exactly like the message view. While a turn is in
  flight, history is cut at the matching native turn identity (falling back to
  the last matching user text for older records), and the turn is shown from
  SDK items instead. If recovery omits the user item after compaction, its
  persisted prompt stays visible. After
  `turn/completed` native history catches up incrementally without filling the
  middle, and SDK items that are now on disk
  are removed, so each turn appears once. Completed processes use the shared
  fold/expand cards and header toggle; prompts and final answers stay visible.
  In-flight SDK items remain visible. History refresh preserves individual
  process folds, and the global preference also applies after page reload.
  The active SDK turn is still recovered in full separately from the native
  history window; partial history does not discard current-turn progress.
  [SDK page coverage](../tests/codex_sdk_history_pages_browser.py) checks window-only
  entry, page/live races, retries, switching views, completion and explicit chains.
- DELTA (bubble types, BUG-20261018-040836-e49b26 follow-up): assistant prose,
  including streaming commentary, plans and final answers, renders in full.
  User input and reasoning retain height/length-based previews; tools and diffs
  keep their own previews. SDK history and live bubbles share the layout observer
  that exposes 展开全文/收起 for content below 4,000 characters but above 340 px.
  Streaming text updates reuse the bubble and disclosure button, preserving a
  click in progress and the user's expanded/collapsed choice across deltas.
  Live tool rerenders likewise preserve output expansion, raw-argument disclosure
  and wrapping choices across output deltas and item completion.
  The first fix installed the missing observer but missed replacement on each
  delta. Coverage: [bubble expansion](../tests/codex_sdk_bubbles_browser.py).
- Live items map to message objects for `msgNode`: user/assistant/thinking
  bubbles, command/file/MCP/web-search tool cards (in-progress cards show
  `运行中…`).
- Server requests render as question cards with the native choices
  (`availableDecisions` for commands, accept/acceptForSession/decline/cancel
  for files, grant turn/session or deny for permissions, radio/text answers for
  user input, accept/decline/cancel for MCP elicitations).
- DELTA (effective model/effort): the pickers select the thread's actual model
  and effort from `thread/start`/`thread/resume`, then follow
  `thread/settings/updated`, including changes made by another client. A current
  value absent from `model/list` is still displayed verbatim. Catalog defaults
  are not evidence of the current thread's settings. Selecting model/effort
  immediately calls `thread/settings/update`, independently of SEND. The requested
  value stays disabled until native confirmation; rejection restores the last
  confirmed value. Incoming settings from another client remain authoritative.
  Model/effort/tier changes remain available while a turn runs and use the same
  `thread/settings/update` path as the CLI. They apply to subsequent turns;
  the running turn retains its captured settings. No extra `turn/settings/update`
  is sent: that separate experiment requires `step_model_switching`, disabled
  by default, and its rejection cannot undo an already applied thread change
  (BUG-20261020-063452-cbef89). Mode and permissions also follow their native
  thread-setting boundary.
- DELTA (service tier, BUG-20261018-122932-0e7a3c): the composer toolbar also
  shows the current thread's service tier. Choices use the effective model's
  `model/list.serviceTiers` names, descriptions and native IDs (Fast may use
  `priority`; Ultrafast uses the advertised ID). Normal sends the native
  `default` value, explicitly disabling a faster catalog default. Selecting a
  tier immediately calls `thread/settings/update.serviceTier`, without sending
  a turn or clearing the draft. The control follows confirmed settings on open,
  notifications, reload and reconnect; rejected changes retain the actual value.
  A returned null tier displays Normal, an absent field stays unknown, and an
  unlisted current value is displayed verbatim. Catalog defaults never replace
  the current setting. Tier stays alongside model and effort where space permits;
  at the narrowest pane/scale it moves into the existing toolbar overflow menu.
  Coverage: [controls](../tests/codex_sdk_controls_browser.py) and
  [layout](../tests/codex_sdk_layout_browser.py).
- DELTA: During a turn, clicking or tapping 引导 or pressing Ctrl+Enter steers.
  Shift+click queues the message. Holding SEND for 500 ms on touch screens
  queues once with no second submission on release.
  When idle, these editor submission gestures use ordinary send to start a new
  turn. Rejected or uncertain submissions retain the draft. Shift+Enter and IME
  composition do not steer.
  `POST /api/codex-sdk/turn` accepts `expected_turn_id` for this explicit operation:
  it validates the live turn under the queue lock and calls native `turn/steer`,
  never admits it to FIFO or falls back to `turn/start`. A durable submission ID
  returns the original receipt on repeat requests, including lost HTTP replies.
  Failed direct inputs offer “重试引导” only while a turn is active; cancellation
  remains available. Confirmed native reception does not prove consumption.
  Coverage: [direct steer browser](../tests/codex_sdk_steer_browser.py).
- Composer: same look as the message composer. Enter sends (Shift+Enter
  newline, not on mobile). Enter during a turn queues the input. Each pending bubble has 撤销, 撤回编辑 and 立即引导
  (explicit steer); failed deliveries have 重试. 停止 interrupts the current turn. Model and effort selectors come from `model/list`;
  displaying the current setting does not send an override; only a user change applies to the
  started turn and, per app-server semantics, to later turns.
- The status line shows the last turn error, the rate-limit-reached notice and the
  waiting state. Recoverable errors (`willRetry: true`) show a temporary retry
  status, cleared by resumed item activity or turn completion. Successful
  completion clears the prior error; failed completion retains its native
  `turn.error`, including after a snapshot reload. DELTA
  (BUG-20261018-233652-c23d56): when the app-server reports only
  `systemError`, the SDK status uses the latest native `task_complete.error.message`
  so a model capacity failure shows its actual explanation after reload.
  DELTA (capacity recovery): a subscribed thread's confirmed capacity failure
  (`serverOverloaded` / native `server_overloaded`, or the exact selected-model
  capacity message) schedules a node-owned continuation after 15, 30, 60, 120,
  240, 480, then 600 seconds; subsequent failures keep the 600-second interval.
  DELTA (BUG-20261026-030436-0b8fbd): the exact message
  `This model's reasoning capability is disabled. Please choose a different model.`
  uses the same backoff, including when the upstream returns it as the complete
  final assistant reply and marks the turn `completed` without an error. Only
  the complete reply matches; quoted text and commentary do not. If the live
  reply is absent, read `last_agent_message` from that matching latest native
  `task_complete`; opening historical completed turns never arms a retry.
  Empty-input `turn/start` continues native context without replaying user input
  or changing model/effort/tier. A missing live error is recovered only from the
  matching latest native `task_complete`, never from an older turn. Native
  `willRetry:true` remains the daemon's responsibility until a failed completion.
  The existing retry status exposes the delay/time and error; Stop cancels the
  wait. Reload and closing pages preserve the timer. New input, a different
  native turn, settings changes, revert, successful/interrupted completion or
  stopping the session reset it. Unconfirmed queued inputs block continuation.
  Disconnect/service restart cancels the timer; ordinary open does not revive
  historical failed turns. A rejected or uncertain continuation RPC stays failed
  for explicit recovery, without automatic replay. Coverage:
  [capacity browser regression](../tests/codex_sdk_capacity_browser.py).
  Status, model/effort/mode selectors, action icons and usage all
  share the toolbar above the input, with status left and usage/context immediately before the model picker when space permits;
  routine labels are 就绪 / 连接中 / 重连中 / 处理中 / 待批准 / 待回答 / 用量已满 /
  系统错误. Status uses at most six characters and reserves its space before optional controls,
  including on narrow panes at 125% interface scale.
  DELTA (BUG-20261019-095333-0cd031): an idle daemon does not imply that its
  preceding turn completed successfully. The bridge retains the last observed
  terminal turn's ID/status as `summary.last_turn`, including `interrupted`,
  across page reloads; starting a turn or reverting clears it. An interrupted
  turn displays 已中断 with the existing warning color. When no live outcome
  is retained, native `aborted` history and the shared CLI observation rule in
  [CLI state](cli-state.md) provide the same fallback as the conversation view,
  including a missing native ending followed by a newer ready/idle terminal.
  CLI-only changes refresh this status even when history is unchanged.
  DELTA (BUG-20261019-160527-5d4657): when a native turn has no ending and
  the attached SDK daemon reports idle with no active turn or newer outcome,
  show 已中断 and explain that the native record ends there. This also works
  without a CLI observation; it does not fabricate missing answer text.
  New turns and explicit successful completions supersede older interruptions;
  waiting, compaction and errors retain their precedence. The label does not
  attribute an interruption to a user. Coverage:
  [interrupted SDK browser suite](../tests/codex_sdk_interrupted_browser.py).
  Otherwise it displays 就绪 when there is no active turn, waiting state or error.
  Status details, colors, animation, single-line layout and overflow follow
  [the shared UI contract](sdk-ui.md).
  DELTA (BUG-20261121-111133-589aa4): active Codex SDK turns show 思考中,
  执行工具 or 生成回复 when native items identify the current activity.
  Approval, questions, compaction and errors take precedence. An active turn
  with no identifiable phase shows 处理中. Status details show elapsed time
  from the observed turn start, active tool names and counts, or received
  response/visible summary characters as applicable. Wide footers show one
  metric inline. The node retains turn start and item lifecycle evidence in
  live snapshots so a browser reconnect can restore the display. Historical
  records and older snapshots may lack this evidence.
  Nonempty native reasoning summaries appear as one-line 思考摘要 disclosures
  in the conversation. The full summary remains searchable and copyable; live
  updates preserve the disclosure choice. Completed turns follow the existing
  本轮过程 folding rules. Raw reasoning is not displayed or counted.
  See [browser coverage](../tests/codex_sdk_bubbles_browser.py).
- Model, effort, tier, mode, approval and sandbox use native system selects.
  Policy selection applies immediately and follows server-confirmed settings,
  including another client's changes; failures retain actual values and show
  the error. No Apply button is needed. Modes are 执行模式 / 计划模式; unloaded
  selectors use hidden placeholders. Tier IDs and native names are retained,
  with 档位 as its unloaded label. The Goal icon follows compact and opens an upward settings popover.
- Input queues are owned by the node, shared in SSE snapshots and `bridge/queue`
  events, and continue after a page closes. With `SESSIONDOCK_STATE_DIR` they
  persist in private `codex-sdk-queue.sqlite`; without it they are memory-only.
  Each thread serializes submit/dispatch/cancel/steer; FIFO starts require no
  active turn or outstanding request. A completed failed turn may leave the
  daemon in `systemError`; this state also permits a new turn, as in the TUI.
  An active thread is never implicitly
  steered. Queued inputs capture published attachment paths at submission.
  The page submits model/effort through the settings route when selected; ordinary
  sends and explicit steer carry no stale picker overrides. While settings await
  native confirmation, controls and SEND stay disabled without consuming the draft.
  Already captured native inference steps retain their original settings. Covered by the
  [queued model browser regression](../tests/codex_sdk_model_queue_browser.py).
  Native rejection stays visible and blocks later queued inputs until
  explicit retry or cancellation. An uncertain/disconnected native RPC is never
  automatically replayed; an in-flight entry recovered on restart is marked for
  manual verification. Submission IDs survive draft reload and lost HTTP replies.
  A cancelled receipt never consumes the composer draft. A retry that discovers
  that state preserves text, attachments and quotes, clears only that submission
  ID, and waits for another explicit SEND with a new ID. Unchanged queue entries
  retain their controls during streamed progress, including a pointer click.
  Successful `turn/start` or `turn/steer` RPC acceptance completes delivery
  (`sent`). Native consumption, pre-input compaction, interruption and turn
  errors remain execution state; they never restore a failed-send entry or
  offer a resend of the accepted input. Reload and service restart preserve
  the completed receipt. An RPC rejected before acceptance retains its input.
  [Compaction regression](../tests/codex_sdk_compaction_browser.py) covers
  acceptance before consumption, interruption, reload and restart without replay.
- User bubbles with a native turn identity show 回退 and 分支 directly in the
  header outside the bubble, as icons beside the timestamp and raw-text copy action. 回退
  reverts before that turn; 分支 forks through that turn and reverts only the new
  child before it. Both restore the selected message text into the composer,
  preserving an existing draft by appending it, and never send it automatically.
  Fork and revert require confirmation before dispatch, including toolbar and
  slash-command entry points. The revert turn picker itself confirms that action;
  cancelling any dialog preserves history and draft without a mutation request.
  DELTA (BUG-20261025-054101-4f35bf): revert resolves a rotated rollout in the refreshed inventory before restoring
  text and focusing its destination composer. Background inventory following
  waits for this handoff, so a later poll cannot replace an editor already
  containing the restored text. Toolbar and slash-command revert use the same
  handoff; existing drafts follow the verified timeline without being sent.
  Fork preserves the source and opens the new branch. Missing native identities
  are never guessed from display text or context records.
- The model picker fits the longest available model name, capped at 160px and
  shrinking further when the toolbar is narrow. Switching between listed models
  keeps its width stable; the selected full name remains in the tooltip.
- Usage alongside the model/effort pickers, one `.sdk-bar` progress bar per
  gauge showing the **used** share (`100%` = full, red at ≥ 80 %): `5小时` and `7天`
  from the account bucket (`rateLimitsByLimitId.codex`, else `rateLimits`),
  labelled by `windowDurationMins` (300 → 5小时, 10080 → 7天; an account with a
  single window shows only that one), and `上下文` (`last.totalTokens /
  modelContextWindow`). Tooltips give used/remaining percent, reset time and
  token counts. `🪙 N` is `credits.balance` (`无限` when unlimited). The
  row is hidden while nothing is known. External/read-only views use
  `GET /api/codex-sdk/recorded-usage?uid=…&agent=…` to read the selected native
  rollout without an SDK connection or resume. It supplies context, cumulative
  tokens and recorded credits; the tooltip identifies the last persisted measurement.
  A new history checkpoint refreshes that measurement, and live SDK usage takes precedence.
  Model/effort controls remain visible but disabled while read-only; narrow views
  keep them in the existing overflow menu. Credits stay outside the scrolling gauges.
  On resume, the node reads the latest
  native `token_count.info` from the rollout returned by app-server, so context
  appears before the next message. It uses the last request's token usage,
  never cumulative session tokens, and does not reuse pre-compaction counts.
  Live usage notifications take precedence over this initial measurement.
  DELTA (BUG-20261018-094314-a4fd77): the same tail read also recovers recorded
  Codex quota windows and their timestamp. Open's summary paints context and
  these windows immediately, before the first SSE snapshot; recorded windows
  show their capture time in the tooltip. The independent account read starts
  alongside open, replaces recorded values on success and retains them on failure.
  Fresh reads/notifications are never replaced by the recorded fallback. Missing
  native fields stay unknown; compaction still invalidates earlier context counts.
  [SDK browser coverage](../tests/codex_sdk_browser.py) holds both the live read and
  SSE, verifies recorded gauges, then exercises failed refresh and recovery.
- 重置卡: shown when `rateLimitResetCredits.availableCount > 0`; a selector lists
  the available cards (title, expiry) and 兑换 asks for confirmation, then posts the
  chosen `credit_id` with an idempotency key that is reused for retries of the
  same card until it succeeds. The result (`reset`, `alreadyRedeemed`,
  `nothingToReset`, `noCredit`) is shown for a few seconds and the bars are
  replaced from the fresh read. Limits load on open, after every turn and on
  `account/rateLimits/updated`, which the node forwards to every attached page
  (that notification carries one bucket only; reset cards refresh on the reads).
  Failed reads and responses superseded by a newer quota snapshot retain the last
  known values and retry automatically with backoff from 1 second up to 30 seconds,
  without starting a model turn. The shared snapshot contains the count and nearest
  expiry, while the full account read supplies the individual cards. Only one read
  is in flight per view. Closing or switching the view cancels its read and retry.
  Rolling notifications merge available values into the current bucket; missing
  or null fields do not erase known windows, credits or account metadata. A full
  account read replaces the snapshot and can remove a window no longer present.

## Composer and conversation controls

DELTA (SDK composer): on nodes with conversation storage, SDK uses the same
server-owned draft, CAS saves, quotes, resumable uploads and attachment cards
as the transitional conversation view. Selecting, pasting or dropping files
stages them privately; only SEND publishes them into the recorded workspace.
DELTA: the app-server receives every attachment, including images, through
the same textual path references as the ordinary SessionDock composer. Native
image inputs are removed; queued inputs from older releases retain their text
references and drop image blocks before dispatch. Empty-text sends with attachments or quotes are
supported. Failed sends preserve the draft, and edits made during a successful
send are retained. Unpersisted SDK creation receipts provide identity for draft
and upload operations without creating a native rollout. Nodes without
conversation storage retain text-only SDK input.
The Hub checks the owning node's `term/list.capabilities.conversation_send`,
so a node without draft storage remains usable for text even when other nodes
support attachments. Child SDK views currently use text-only input and never
read, publish or clear their owner's draft or staged attachments.

### Automatic and manual context compaction

Codex SDK mode retains native automatic compaction: the shared app-server owns
the model context and compacts it when its native token threshold is reached,
including during a running turn. It does not require an open terminal or browser.
SessionDock does not disable or override that threshold. Codex's
[`model_auto_compact_token_limit`](https://learn.chatgpt.com/docs/config-file/config-reference)
uses the model default when unset; the displayed context percentage is usage,
not a promise that compaction starts at a particular percentage.

The menu's “压缩上下文” and `/compact` request an additional, manual compaction.
Automatic and manual compaction use the same native `contextCompaction` events
and status display below. When automatic compaction finishes inside an active
turn, the status returns to “处理中” as the turn continues. Native Codex owns
the persisted compacted context; SessionDock continues reading its history.
An accepted input has completed delivery even while waiting for native consumption during compaction,
so it no longer has a pending-send bubble or retry/cancel controls. A read-only accepted
receipt retains its text until the native `userMessage` arrives, including across page reload
and service restart. Native consumption replaces that receipt; interruption does not turn
it back into a failed send. DELTA (BUG-20261114-053237-efca19): a native terminal turn
settles an unconsumed receipt as “回合已中断/结束，未见输入记录”, collapsed by default.
The user can expand it and remove its notice; the durable receipt retains its text,
completed delivery and terminal status. DELTA (BUG-20261124-154409-fd7476):
a subsequent native turn on the same thread also retires the older notice.
On reconnect, newest-first native turn history establishes whether a recovered
receipt has been superseded. Retired notices stay cleared across restarts,
and their receipts still reconcile late native consumption.
Removing a notice only updates the receipt's display state. Live completion and
paginated recovery of older turns use the same settlement, including completion
before the acceptance RPC returns.
Accepted async answers, including dismissed receipts, suppress the corresponding
historical question card after reload; removing a notice does not reopen its question.
Refreshing must not submit it again. See the synthetic
[automatic-compaction browser regression](../tests/codex_sdk_compaction_browser.py)
for progress/reconnect, completion/continued processing, interruption without send regression and
service-restart recovery; it validates the bridge, not a real model's threshold.

DELTA (native controls): the operation menu starts fork, paginated turn
selection for revert, compaction and inline review. Native APIs own every
history mutation. Explicit SDK forks of main sessions persist the source's
`fork_parent_visible` preference, keeping both branches in the sidebar after
reload; the fork-chain menu can still hide the parent manually.
A `thread/reverted` notification clears obsolete live items
and reloads history for all attached pages. Compaction items use the native
`item/started` / `item/completed` phase, retained in reconnect snapshots:
DELTA: progress appears in the status line with a purple breathing dot.
The completion appears once at its native position in the timeline. Continued
output follows it even within the same turn. The rollout checkpoint takes over
from the live item when history catches up and stays visible after reload.
Native compaction supplies no percentage. The mode
selector changes 执行模式 /
计划模式; approval/sandbox choices apply directly from checked ⋯ submenus. The Goal icon follows compact and opens an upward settings popover. Direct shell
commands are entered in the composer only. Actual settings notifications from
another client update the controls and checked selections.
Direct shell commands follow CLI `!` behavior and run with full permissions,
outside the conversation sandbox.

DELTA (BUG-20261018-035503-dd075f): the SDK composer immediately uses the
existing tool color for `!` and `/shell` input, including restored drafts.
Tab uses the shared [conversation path completion](conversation.md#路径补全)
in ordinary text and shell input. Static command suggestions are removed.


DELTA (BUG-20261019-105205-4cfaa3): `/rename 名称` calls native
`thread/name/set`; bare `/rename` opens the shared name form. Native failure
or cancellation retains the command. Success refreshes list/detail names,
including creation receipts before the first rollout, without starting,
steering or interrupting a model turn. `thread/name/updated.threadName`
updates retained live snapshots and attached views. Covered by
[codex_sdk_rename_browser.py](../tests/codex_sdk_rename_browser.py).

DELTA (BUG-20261021-050110-ff6a79): the Goal icon stays immediately to the
right of compact. Its upward popover reads the native objective, lifecycle,
token budget and usage, and offers create/edit, resume, pause and clear.
DELTA (BUG-20261103-045123-b36072): the icon reads Goal on SDK attachment
and reconnection, and follows native updates even with the panel closed.
Active is blue, paused amber, blocked red, usage-limited purple,
budget-limited orange/brown, and complete green, using the existing theme colors.
Unset/loading uses the neutral color; read failure uses red. Tooltip and accessible
label name the state, so color is not the only indication.
Empty budget means no limit. External Goal updates refresh state and usage
without overwriting unsaved form edits; reopening reads current native state.
`/goal` and `/goal status` open this panel; `/goal resume`, `/goal pause` and
`/goal clear` use the same actions. Other Goal command forms remain unsupported.
The POST `/api/codex-sdk/goal/{get,set,clear}` routes resolve the selected UID/agent
and call native `thread/goal/{get,set,clear}`. Mutations include `origin: "user"`;
lifecycle-only changes omit objective and budget to preserve both. Native success
clears only the submitted composer draft; failures retain input and display the
native error. No model input is queued, steered or interrupted; native Goal
scheduling owns subsequent execution. Coverage:
[codex_sdk_goal_browser.py](../tests/codex_sdk_goal_browser.py).

The composer recognizes `/rename`, `/fork`, `/revert`, `/compact`, `/review`, `/plan`,
`/default`, `/permissions`, `/approval`, `/sandbox`, `/goal`, `/shell` and
`!command`; `/model`, `/effort`, `/status`, `/stop`, `/new` and `/help` use their
corresponding SDK controls. An unknown slash command stays in the draft with
an explanation when its name starts with an ASCII letter, contains only ASCII
letters, digits, underscores or hyphens, and ends at whitespace or the end of
the input. Leading paths such as `/tmp/notes.txt` and prose such as
`/tmp开头的路径请排除` are submitted as ordinary messages, including through Queue.
Use a leading space to send a literal command-shaped prefix such as `/tmp 请检查`.
CLI account/plugin management commands remain outside this view.

Validation:
SDK 实时流建连与运行期间使用增量轮询追上落盘历史，给 HTTP/1 的撤销和停止请求
留出连接。只有原生历史可读时，SDK 视图沿用当前游标的历史 watch，外部 CLI 新写入的
记录随推送显示。关闭 SDK 实时流或切回普通对话后恢复历史 watch。见
[双标签页回归](../tests/sdk_multitab_browser.py)和[历史窗口回归](../tests/codex_sdk_history_pages_browser.py)。

DELTA：按原生回合或消息身份接续实时与落盘消息。当前回合尚未落盘时保留已加载历史，
相同正文不构成同一条输入的证据。已连接快照确认没有活动回合时，较旧的历史运行状态
不再阻止末轮折叠。见[Codex 历史接续回归](../tests/codex_sdk_history_gap_browser.py)。

[codex_sdk_browser.py](../tests/codex_sdk_browser.py) with
[codex_sdk_fixtures.py](../tests/codex_sdk_fixtures.py), and
[codex_sdk_create_browser.py](../tests/codex_sdk_create_browser.py) for node/Hub
creation, lazy persistence, reload and default view selection.
Additional browser paths: [drafts and attachments](../tests/codex_sdk_compose_browser.py),
[native conversation actions](../tests/codex_sdk_actions_browser.py), and
[modes, permissions and commands](../tests/codex_sdk_controls_browser.py),
[FIFO input queues](../tests/codex_sdk_queue_browser.py), and
[user bubble actions](../tests/codex_sdk_message_actions_browser.py).
Additional recovery coverage: [cancelled submissions](../tests/codex_sdk_cancel_recovery_browser.py),
[turn errors](../tests/codex_sdk_errors_browser.py), and
[native tool, MCP form and sparse quota events](../tests/codex_sdk_protocol_browser.py).

DELTA (subagent SDK views): SDK selection, persisted history, live events, sending,
steering, interrupt and request replies follow the selected child thread. Switching
views never substitutes the owner thread. Explicit chat/terminal selection is kept
per `(uid, agent)`. Browser coverage: [codex_sdk_subagent_browser.py](../tests/codex_sdk_subagent_browser.py).
An attached child has its own `uid:agent` membership in `/api/live.sdk_uids`,
using the owner's node-scoped UID on the Hub. Opening that child in another
page observes the existing stream by exact thread. The observation endpoint
returns unavailable if its bridge attachment ended before the request.
`/api/live.sdk_child_uids` also includes the exact `uid:agent` for native loaded
children. When the child has no bridge attachment, its open turn and progress
come from its own history and selecting it does not resume it.
[Child observation](../tests/codex_sdk_child_observation_browser.py) covers
passive attachment and separation from the owner and siblings.

Quiet runtime and restart coverage: [codex_sdk_retention_browser.py](../tests/codex_sdk_retention_browser.py).

### Incremental input and identity receipts

DELTA (private ledger storage): queue and creation receipts use private SQLite
WAL databases with full synchronous commits. A transition upserts only its own
record; there is no queue of whole-map snapshots. The first open transactionally
imports the former JSON files, then removes them. Completed input IDs and native
item IDs stay indexed on disk for deduplication; only pending inputs and accepted
inputs awaiting native consumption remain in the queue's memory. Creation request
results retain their original identity across restarts. No receipt expires based
on age or a storage quota. Rollback exports the current databases to the legacy
JSON format before starting an older service.

Accepted-input recovery first reads turn summaries, loading full bodies only for
turns with unmatched receipts. Native page cursors for these turns are persisted
as hints. A later resume validates the returned turn ID before using a hint and
falls back to summary pagination when the cursor has moved or expired. A terminal
turn can still acquire a late user item, so terminal status alone never discards
or permanently stops checking an unmatched input. History pagination does not
change the live output checkpoint.

The performance audit's macOS full-sync concern was measured with private temporary
files on Vela: 30 `F_FULLFSYNC` samples per size, median 3.81 ms for 640 bytes and
5.16 ms for 3 MiB (p95 3.98/6.05 ms). These local measurements do not justify
weakening durable input/checkpoint ordering. Read separation, incremental storage
and checkpoint coalescing remove the avoidable work instead.

The browser opts into short disconnect recovery with `resume=1` and retains the
last applied SSE event ID within the mounted pane. On reconnect, `cursor` can
resume the same thread subscription and replay its missing events before a
`resumed` acknowledgement. A fresh page, stale cursor or lost baseline receives
the ordinary full snapshot. See the [shared replay contract](native-sdk.md).
