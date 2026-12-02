# Bug reports and their workers (M7)

`POST /api/bug-report` captures a self-contained diagnostic bundle
and optionally starts a managed CLI instance that investigates it. The Rust implementation lives in
`bug_report/mod.rs` (bundle), `bug_report/worker.rs` (launch + prompt
injection), `audit/query.rs` (server-side audit events and the time-window
query), `api/bug_report.rs` (route, validation, the `uid=bug-report` upload)
and `files/write.rs` (`bug_report_upload`). The route is `501
bug_report_disabled` and `capabilities.bug_report` is `false` until every
dependency is configured.

Worker investigation follows the problem: diagnostic files and native ledgers are
reference evidence to read when relevant, not a mandatory first step or a requirement
to read every bundle file in full. Bundle capture remains available for investigation.

## SDK / CLI launch preference

DELTA: the browser's per-agent launch preference applies to new sessions,
existing-session start and report workers. The report sends `mode: "sdk"` or
`"cli"`; omitted mode retains CLI compatibility for older clients. SDK mode
never falls back to CLI. The mode joins the durable report replay payload.
SDK workers use the ordinary provider create/open and durable turn submission
paths, link the report draft to the returned native UID, and retain the diagnostic
prompt as an editable draft on failure. Their response includes `worker.mode`,
`worker.uid` and `worker.session`; Hub qualifies both the worker and its nested
session. Opening the report joins that SDK view. The manifest records
`worker_mode: "sdk"` and SDK submission status. For Codex, durable SDK
acceptance settles the already-linked report draft even while the new rollout
is becoming readable. An idle open editor follows that settlement and preserves
new edits through the normal draft revision checks.

Before the first task, SDK workers rename the native session to the
report title through their ordinary rename API (Codex `thread/name/set`, or the
provider's native rename operation). The title is not a model prompt or a local
display alias. Naming failure retains the diagnostic draft and marks the report
failed without submitting a turn. Successful naming emits
`bug_report.worker_named` before submission. Node and Hub coverage, including
title persistence after reload, lives in `tests/feature_report_browser.py`.

DELTA（BUG-20261031-145343-8da58e）：Hub 报告提交沿用原生 SDK 创建接口的
50 秒等待窗口，覆盖创建、原生改名和提交；不再使用普通代理的 10 秒窗口，
避免节点已经创建会话而页面收到 502。上述浏览器套件通过延迟 Agy 原生创建
超过 10 秒，验证真实 Hub 转发、成功回执、打开会话及单次提交。

## Configuration

| Setting | Meaning |
| --- | --- |
| `SESSIONDOCK_BUG_REPORT_DIR` | Bundle root. Created as needed and chmodded to `0700` on Unix. |
| `SESSIONDOCK_BUG_REPORT_WORKER` | Default `false`: save diagnostics only. Set `true` to start the configured CLI after saving. |
| `SESSIONDOCK_BUG_REPORT_REPO` | The repository the worker investigates: the worker's cwd and the parent of `sessiondock_attachments/`. Ordinary filesystem paths are accepted. |

The two variables are all-or-nothing (`--check-config` prints
`bug_report_dir=` / `bug_report_repo=`). The route additionally needs the
audit directory (`events.jsonl` is the core of a bundle), the terminal
transport and the lifecycle service (initialized ledger + launcher);
otherwise the capability stays `false` and the route `501`.

### Which CLI the worker runs

The report dialog shares the new-session client's choices for Codex, Kiro,
CodeBuddy, Droid, Agy, Grok, Claude and OpenCode. Availability follows the
chosen machine and the client's SDK or CLI preference. Droid supports both
modes. CodeBuddy reports require CLI mode because its SDK lacks native rename.

Agy is accepted by the current backend and legacy report-source picker. It
reuses ordinary model selection, `new_pending`, native binding and composer
SEND. The real CLI browser test verifies the complete report prompt and native
reply using a private HOME and loopback synthetic gateway ([Agy](agy.md)).

The worker is the source's one
configured CLI, selected exactly as `POST /api/term/create` selects it
(`LifecycleService::entry_for`). The dialog has the new-session picker's
model, effort, and model-refresh (`#bug-report-model-refresh`) controls, listing the worker machine's cached/persisted catalog
(`POST /api/native-sdk/models`, `GET /api/codex-sdk/models`, or `GET /api/term/models`, with explicit refresh via `{refresh:true}` / `?refresh=1`); an optional `model`/`effort` in the body is passed
to the worker CLI exactly like a new session's
([lifecycle-http.md](lifecycle-http.md#model-and-effort)), absent means the
CLI's own default. Codex workers also accept an optional `service_tier` for
the selected model in both launch modes ([Codex SDK](codex-sdk.md),
[CLI](lifecycle-http.md#model-and-effort)). A chosen value joins the replay payload, so the same
request ID with a different choice is refused. The model list opens as a
popover above the dialog rather than inside the form's scroll box, which is
shorter than the list (`BUG-20260928-123931-9cc8ae`). The description box
takes Enter like the composer: Enter submits, Shift+Enter is a newline, and on
a phone Enter is always a newline. There is no worker-specific
profile and no model policy: the worker is the same session the user would
start from the picker, launched with the repository as cwd. A source without a unique configured CLI answers
`503 本机找不到 <source> 命令`. A leftover `bug_report_profiles` key in `launcher.json` is ignored; test-only
model defaults never configure production report workers.

## Route contract (`POST /api/bug-report`)

The dialog starts with a report-type selector: 功能需求 first, 缺陷报告 selected by default.
DELTA: `report_type: "feature"` creates a `功能需求: …` worker title and task from
only the description and attachments. It skips local and remote diagnostic capture,
browser snapshots, audit-window queries, terminal reads and Git environment collection,
even if an older caller sends diagnostic fields. Its private submission directory keeps
`description.md`, `worker-prompt.md`, `manifest.json` and any attachment copies;
diagnostic file references are empty and the event count/window are zero. The task does
not ask the worker to locate diagnostics or request them from the user. Capture-only
nodes show “保存需求” and “需求已保存” for this type. Drafts, attachment publication,
replay and SDK/CLI handoff use the common submission path.

The type is preserved in the manifest, replay payload and response. Missing/other
values retain the bug-report behavior. Internal report IDs and storage paths keep the
existing `BUG-…` format for both types; this identifier does not imply diagnostic capture.

Body: `{report_type, description (required, ≤ 50000 chars), uid, page_id|_page_id,
_trace_id, _build, source ∈ codex|kiro|codebuddy|droid|agy|grok|claude|opencode (default codex), model, effort, service_tier, terminal_name,
snapshot (object), attachments: [{path, number, name, kind, mime, size,
attachment_id}], cols (40–300), rows (12–120), origin ({node_id, node_name,
uid}, optional), captured (object, optional)}`; unknown fields are ignored,
non-numeric `cols`/`rows` are `400`. The body limit is 16 MiB (a `captured`
object carries another machine's audit window and terminal frame).

`origin` names the machine the problem was seen on, as the page names it:
the Hub node id and registered name, or nothing standalone (the local host
then). It reaches the manifest as `origin` and the prompt as `问题机器：<node
name>（主机 <hostname>）`; `origin.uid` is the session reference as the
reporter saw it (Hub-scoped in Hub mode) and is what the prompt's `相关会话`
shows when the body `uid` is empty.

### A worker on another machine (`POST /api/bug-report/capture`)

The report dialog offers the same machine picker as the new-session dialog,
so a problem seen on Lyra can be handled by a worker on Cygnus. The Hub
proxy insists that `uid`/`terminal_name` and `_node` name one machine, so the
page does it in two requests:

1. `POST /api/bug-report/capture` to the problem's machine (`_node` = origin,
   `uid`/`terminal_name` scoped to it): the same server-side context
   `create` would have gathered there — `{ok, hostname, captured_at, uid,
   terminal_name, session (list row), terminal_capture
   (8000 rows, managed instance only), events (the 900 s audit window matching
   `uid`/`page_id`/`_trace_id`, newest 20 000 rows)}`. Gated like the report
   route (`403 terminal_disabled`, `501 bug_report_disabled`).
2. `POST /api/bug-report` to the worker's machine with `uid: ""`,
   `terminal_name: ""`, `origin` and `captured` = the answer of step 1. The
   worker's machine then skips its own session/terminal capture, writes
   `captured.session`/`terminal_capture` into the bundle and puts
   `captured.events` in front of its own audit window in `events.jsonl`
   (`event_count` counts both). `captured.hostname` becomes
   `origin.hostname`; a `captured` object without it is `400` unless it carries
   `captured.error`.

When the problem's machine is offline or the capture fails, the page sends
`captured: {error}` instead: the report is still saved, `origin.capture_error`
records why, and the prompt says the bundle only has the browser snapshot and
the worker machine's audit rows. Attachments are uploaded to the worker's
machine (they live in its repository). Bug-report prompts explicitly name the worker host as the location of the saved
bundle and direct the worker to read that local absolute path. The problem host is
separately named as the location for additional native JSONL/ledger inspection;
those ledgers are not claimed to be copied into the bundle. Feature requests skip
both capture steps, including when the selected session belongs to another node.

| Status | When |
| --- | --- |
| `403 terminal_disabled` | terminal transport off |
| `501 bug_report_disabled` | any dependency above missing |
| `400` `不支持的处理会话类型: …` | unknown `source` |
| `503` `本机找不到 <source> 命令` | the source has no unique configured CLI |
| `400` `模型或推理强度名称无效` (`launch_model`) | a `model`/`effort` that is empty after trim is ignored; one longer than 200 bytes, with whitespace or control characters, or starting with `-` is refused |
| `400` (`请描述遇到的问题`, `问题描述不能超过 50000 字`, attachment messages) | validation before the directory exists |
| `500 bug_report_capture_failed {error, report_id, path}` | a bundle file could not be written after the directory was created |
| `500 bug_report_worker_failed {error, report_id, path}` | capture succeeded, the worker launch failed (manifest `status: failed`, audit `bug_report.worker_launch_failed`) |
| `202 {ok, report_id, path, worker: {name, source, sid, cwd, token, title, kind: "bug-report", report_id, record_id, launch_id, instance_id, profile, cols, rows}}` | worker started; the prompt injection continues in the background |

`worker.sid` is the declared session id of a Claude, Grok or OpenCode worker
(OpenCode's is pre-created with the repository as its directory; `null` for
Codex and Agy, whose identities stay pending like any other launch); `token` is that sid or the
launch id. The extra identity fields let the legacy page
open the pending console exactly as after `term/create`.

Bug-report worker titles use `BUG: <first nonempty line of the user description>` (trimmed).
Before the first Codex CLI report task, the server submits `/rename <title>` as a
separate local CLI command, queries `/status` on that guarded terminal to obtain
its native session ID, and confirms that ID's title directly in the native name
index before submitting the task. This works before a rollout JSONL exists:
Codex creates that file only after the first task, so native-history discovery
or process-to-rollout binding cannot be a prerequisite for this first SEND. This prevents Codex's
first-turn automatic naming from replacing it. Both operations use the same
conversation lock and separate durable request IDs. An unconfirmed rename stops
the task and retains the draft; it is never blindly resent. Retrying a retained
draft queries the existing name again and can reconcile an earlier unconfirmed
rename without repeating the rename or an attempted task. A restarted worker
gets its own rename operation. The worker prompt also starts with that title. Report IDs remain in the task body and bundle
metadata. Pending titles are recovered from `description.md` after a restart;
explicit user renames are unchanged.

## Server input preservation

Reports and ordinary messages use the same [conversation service](conversation.md).
Codex can display its editable composer while the startup banner still says
`model: loading`. This is `starting` / `cli_starting`, even when a paste already
appears in that editor: the CLI can ignore Enter during initialization. The
worker waits for this header to clear before the ordinary one-shot SEND;
it does not repair an unconfirmed write by pressing Enter again. The regression
suite clicks the report dialog against a fake CLI that accepts paste but ignores
Enter during startup. The operator-only
[real browser suite](../tests/send_codex_startup_browser_real.py) verifies a
cold-start SEND against native user text, model/effort and an assistant reply.

A newline-terminated report can leave Codex's cursor on the blank row after
the final paragraph while its status footer remains visible. Composer detection
includes that final input row; trimming blank footer padding must not reject the
editor and suppress Enter (`BUG-20260921-131130-09bec4`). The fake-CLI browser
regression covers both this expanded report layout and collapsed long reports,
requiring exactly one complete submission for each.

A report can also exceed the initial PTY height and scroll its `›` row out of
the editor viewport (`BUG-20260926-061847-4c829b`). The Codex inspector then
uses the continuous editor background containing the cursor and the following
status footer to locate the visible continuation. SEND still requires the
prompt suffix and a stable editor before its single Enter. The browser suite
renders an actually clipped marker and checks the complete submitted task;
it must not invent a new `›` before the visible tail.

There is one revisioned editing draft per logical session in the private state
directory. Browser storage holds preferences and draft identifiers only. A report
uses a provisional `report:<id>` identity until its processing launch is bound to
that same draft; the server owns the first SEND. No browser submission archive or
native-confirmation outbox is created.

Selecting/pasting a file saves metadata and streams the bytes into private
server staging right away, on the machine chosen in the dialog; choosing another
machine at Send re-uploads there. The draft is per machine because its staged
bytes are, but the machine picker only chooses where the worker runs, not which
report is being written: switching it moves the description, the quotes and every
attachment this page still holds to the chosen machine's draft, empties the
previous machine's draft and releases the bytes staged there. An attachment
restored from the server after a refresh has no local bytes to re-upload; it
stays in the previous machine's draft and the dialog says so. The page writes
one report at a time: while a draft still holds text, quotes or attachments,
browser storage remembers its machine and the dialog reopens there instead of
switching to the open session's machine and a different, empty draft
(`BUG-20260930-110656-a65368`). The problem machine still comes from the open
session. Emptying or sending the draft forgets it; if that machine is offline
the dialog opens on the default machine and says where the unsent draft is.
A failed staging keeps the File on its card
with a retry, and Send retries it too. Only a file whose staging never finished
needs reselection after refresh; leaving with such bytes or an unfinished save
warns. Removing a staged file discards its private bytes once the draft is
saved. Upload/SEND errors retain the current draft. Concurrent edits use CAS
with rebase on conflict; a successful SEND clears only the submitted revision.

An attachment network failure or HTTP 502/503/504 retries staging once with the
same draft, upload ID and bytes. This also recovers a lost reply after the node
saved the file. A second failure keeps the card and its manual retry; cancellation
and other HTTP errors do not automatically retry. This recovery applies only to
idempotent attachment staging, never to worker creation or CLI SEND.

The report body adds `{draft_uid, draft_revision, request_id}` and attachment
`{upload_id, number}` references. A stable report request ID freezes diagnostics
once; a lost response returns the stored result, without another bundle or launch.
A crash with an incomplete capture returns `report_result_unknown` and retains
input for inspection.

Graceful restart first stops HTTP admission and observers, then drains accepted
report submissions (including tasks whose browser disconnected), and only then
closes lifecycle admission. A report already capturing diagnostics can therefore
finish its worker launch and durable result instead of failing with
`lifecycle service: Closed` (BUG-20261008-133559-294506). If shutdown interrupts
the subsequent background SEND, the worker retains its ordinary draft and
diagnostic prompt for manual continuation; no SEND is automatically replayed.
The [shutdown browser suite](../tests/bug_report_shutdown_browser.py) submits
through the dialog, signals the private node during capture, and opens the
retained worker after restart, checking one bundle/launch and identical replay.

Draft GETs have a 12-second deadline covering headers and body. A timeout keeps
the editor's input, explains that recovery retries automatically, and records
the request trace, phase, HTTP status (if received), timing and connectivity in
browser audit. Draft contents are not copied into those audit events. Recovery
reads/saves the draft; it never creates a worker or triggers SEND.

## The bundle

`<dir>/BUG-YYYYMMDD-HHMMSS-hex6/` (`0700`, files `0600`, every write is a
private temp file renamed into place):

| File | Content |
| --- | --- |
| `description.md` | the trimmed description plus newline |
| `browser-state.json` | the request's `snapshot` object, redacted |
| `events.jsonl` | audit rows of the last 900 s whose `uid`, `page_id` or `trace_id` match the report, or whose `data.report_id` is the report — always including the report's own `bug_report.created` row; a remote `captured.events` window comes first |
| `environment.json` | `repository`, Rust `build`, `git rev-parse HEAD` / `status --short` / `diff --stat` run with cwd = repository (10 s bound, stdout tail 200 000 / stderr tail 40 000 chars) |
| `terminal.txt` | only when `terminal_name` is a managed instance: 8000 scrollback rows (screen as fallback) read through the instance's guard envelope |
| `attachments/NN-<name>` | hard link or copy of each validated upload |
| `worker-prompt.md` | the prompt (below) |
| `manifest.json` | `{schema: 1, report_id, created_at, status, description_file, events_file, event_count, event_window_seconds, uid, page_id, trace_id, build, hostname (the worker's machine), client_ip, origin: {node_id, node_name, hostname, uid, remote, capture_error}, session (list row of `uid`), terminal_file, attachments[+bundle_file], browser_state_file, worker_prompt_file, repository}` plus, after launch, `worker`, `worker_source`, `tmux`, `launched_at`, `injection`, `submitted_at`, `confirmed_from`, `composer_cleared`, `error` |

Redaction follows `audit.sanitize`: keys
(authorization, cookie, api-key, password, secret, access/refresh token …)
become `<redacted>` at every level; paths are kept.

### Attachments

`resolve_attachments` takes at most 12 items, each `path` resolving
to an existing regular file below `<repo>/sessiondock_attachments/` (a symlink is
accepted when its resolved target remains below that root), `number` from the
item or the position, `mime` ≤ 100 chars,
`kind` ∈ image/video/audio else `file`, `name` ≤ 200 chars, `relative_path`
relative to the repository. The prompt lists them as `附件N: ./<relative_path>`.

The browser uses `POST /api/session/conversation/attachment` to stream private
uploads scoped by draft/session identity and upload ID. Identical retries reuse
metadata; different bytes under that ID return conflict and never overwrite. The
same route reads those bytes back with `GET` under the same identity, so a
report form reopened on another page still previews its image cards.
Explicit report submission publishes the files to
`<repo>/sessiondock_attachments/<batch>/<name>` through the existing checked file
writer, then freezes diagnostic attachment copies. Ordinary conversation sends
publish to their own verified cwd. The old direct attachment endpoint remains
available to legacy callers; it is not the new browser upload path.

## The worker (`bug_report/worker.rs`)

1. Create the source's ordinary configured CLI with repository cwd and any
   selected model, effort and Codex service tier. The new frontend view is conversation mode; the PTY
   starts in the backend and can be opened manually.
2. Bind the processing launch to the report's server draft, retaining original
   text, uploaded references and the diagnostic task prompt.
3. Call the common conversation sender. A blank startup screen may be retried
   before any write. A choice menu/approval refuses SEND and retains the draft;
   the user answers in the terminal. No Enter resend or native-confirmation
   polling takes place.
4. Successful guarded paste + Enter is `submitted`, with `injection.basis: SEND`.
   Failure records `failed` and `draft_retained`. Native JSONL is read later for
   history rendering independently. An exited unbound CLI can be restarted from
   the retained conversation draft; both launches share that draft identity.

After a trust/menu refusal, reopening or refreshing the processing conversation
restores attachment references under the session identity used to read the server
draft. Stored upload metadata may still name the provisional report identity;
that older browser UID does not require re-uploading the file. The server keeps
resolving the verified aliases and reuses its published attachment record on SEND.
The Codex attachment browser suite answers a startup trust menu through the PTY,
reloads the retained image report, and sends it once without another upload or
published copy (`BUG-20260929-162939-2fafba`).

### Prompt

`worker_prompt` is rewritten for this repository: select relevant evidence, locate the
first event that diverges across layers, keep the user's working-tree changes,
make the minimal complete fix, run only the validation proportionate to the
change, then commit only the fix's own files (other sessions' uncommitted
changes stay untouched, no `git add -A`). Publication follows the current
repository workflow and user authorization; the diagnostic report grants no
additional publication permission. Apply the scope rules in
[AGENTS.md](../AGENTS.md#scope-and-boundaries): frontend-only releases use
`--web-only` and affected frontend targets; rules/docs-only fixes are not
deployed. Preserve production sessions, state and rollback backups. Failed
pushes and individual deployment targets must be reported explicitly.
The header names the machine the problem was seen
on (`问题机器：Lyra（主机 lyra）`); a worker on another machine is told that
the bundle's session row, ledger, terminal frame and audit rows were fetched
from that machine and that the session's native files are not local, and a
failed capture is spelled out with its reason.

## Audit events (`audit/query.rs`)

Server-side events share the browser intake's JSONL segments and queue
(`AuditService::record`, `try_send`, dropped and counted when full): same
fields as a browser row with `client: "server"`, `client_ts: null` and a
`category`. `bug_report.created` carries `uid`/`page_id`/`trace_id` of the
report and `data.report_id`; the worker events carry `trace_id = report_id`.
`query(directory, since, until, filter, limit)` reads the segments of the
window's dates line by line (≤ 100 000 rows).

## Bundle details

- Audit rows carry structured metadata only; there is no `content` blob, so
  `events.jsonl` has no message text/composer content.
- The report id stamp is UTC.
- `terminal.txt` exists only for a managed instance.
- `submitted` means the common guarded SEND completed; missing native history
  does not introduce an unconfirmed state. Old manifests remain readable.
- Report attachments: ≤ 512 MiB per upload; no media preview token in the
  upload response (`media: null`).
- `cols`/`rows` are recorded in the manifest only; the PTY size follows the
  console that attaches.

## Validation

`python3 tests/bug_report_identity_browser.py` checks shared-daemon report
identity with two identical report titles and an unrelated same-title history,
delayed native publication, current/old rename receipts, restart, history and
terminal clicks in Chromium. Both workers bind their own complete native SID
without another task SEND or `/status` command.

- `python3 tests/bug_report_upload_browser.py`: real Hub and authenticated Rust
  node, 831 KiB image, lost upload replies after durable staging, bounded retries
  and manual recovery, followed by one report with the exact published bytes.
- `python3 tests/bug_report_node_browser.py` (hub page over three fake nodes:
  the dialog's machine picker defaults to the problem's machine, a worker on
  another machine goes through `/api/bug-report/capture` and hands `captured`
  over, a failed capture becomes `captured: {error}`, the chosen machine's
  missing CLIs are greyed out, the open model list leaves the form's size and
  scroll untouched at desktop, phone and 0.8 interface scale, Shift+Enter adds
  a line and Enter submits).
- `python3 tests/bug_report_codex_browser_real.py --binary target/release/sessiondock`
  (operator-only): clicks the report dialog with a real Codex in a temporary
  home and repository, confirms the exact native task and assistant reply,
  native name after the first response, actual Luna low, and unchanged everyday
  configuration. The synthetic repository instructs the model to reply only OK.

## Optional worker and portable instructions

DELTA: a configured report service saves a diagnostic bundle by default, returning
`201 {ok, report_id, path, worker: null}` with manifest status `captured`. It does
not require an installed CLI for the chosen source and does not start a process.
The current report composer still uses the configured conversation, attachment,
audit and lifecycle services listed above; capture-only does not remove those
storage/service prerequisites. With `SESSIONDOCK_BUG_REPORT_WORKER=true`, the
existing launch flow and `202` worker response remain. Report buttons are hidden
when the report capability is absent; the source/model controls are hidden when
only capture is configured. Hub uses each node’s report capability for the picker and
submission. Both the report and new-session pickers use registry health for the offline
label. They distinguish a failed or missing capability observation from a disabled feature.
The report picker retries an online node’s failed inventory before choosing the draft’s machine.

Worker prompts follow the target repository's AGENTS.md and user authorization.
They contain no built-in fleet deploy command or implicit publishing permission.
Validation: [optional_report_browser.py](../tests/optional_report_browser.py)
checks disabled controls and capture-only submissions in desktop/mobile layouts;
[send_codex_attachments_browser.py](../tests/send_codex_attachments_browser.py)
checks explicit worker launch, complete prompt injection and attachments.
