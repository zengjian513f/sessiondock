# Session list, views and finite history pages

The read model behind `/api/sessions`, `/api/messages/{uid}` and the history
pages is the lazy index plus on-demand views of [read-model.md](read-model.md).
This file is the wire contract of the three routes as the
facade `sessions::SessionStore` now serves them: what a list row carries, how a
session is opened, which per-session codes ask the client to retry, and the
finite history pages. Nothing here is a frontend framework, a
native-span parser or a large-image promise.

## The list: index rows plus the physical cursor

`GET /api/sessions` (`?force=1` rescans; otherwise rows younger than 500 ms
are reused) is the index's rows — one bounded head/tail summary per native
file, never a full parse — with the persisted metadata applied and re-signed:

- `{sessions, sig, built_at}`; `?sig=<sig>` answers `{unchanged:true, sig}`.
  `sig` is the SHA-1 of the serialized rows **after** metadata enrichment
  (stars, fork visibility, timeline pins) and **before** any view-derived
  decoration; `built_at` and `sig` are kept while the rows are unchanged, so a
  forced rescan that finds nothing new republishes the same document.
- Row fields are the list-row fields (`uid/source/sid/title/cwd/
  created/updated/size/model/branch`, topology `agent_items/forked_from_id/
  history_base/root_sid/fork_depth`, Grok `chat_exists`, Codex
  `renamed_at/renamed_to`, Claude `continued_in`) plus `supported` as the
  head (96 KiB, ≤ 40/120 pieces) and tail (512 KiB) can tell it;
  `migration_warnings` (the fatal reason) only on an unsupported row, the
  non-fatal notes live in the detail `meta` alone.
- **Agent items.** Each `agent_items[]` entry carries `id/title/type/active/
  path/cwd/model/created/updated/size` (plus `supported`, `migration_warnings`
  when unsupported, and the cursor rule below). `active`: a Codex subagent whose
  last turn-boundary `event_msg` is `task_started`/`turn_started`; a Claude
  sidecar whose last user/assistant record is not an assistant `end_turn` and
  whose owner has no later stop notice for it (`<task-notification>` task-id
  or a foreground `Agent` tool_result; notice copies count once, at their
  first time; `async_launched` is not a stop) — the owner file is scanned
  incrementally for that, only when such a sidecar exists
  ([read-model.md](read-model.md)). `created`/`updated` are the sidecar's
  first/last record times (meta.json mtime, then `updated`, as fallbacks).
  The agent view's `meta` is the owner row with the item's fields applied;
  it keeps the owner's `agent_items`. CodeBuddy Agent views use their own
  `<sid>/subagents/agent-<id>.jsonl` and the ordinary CodeBuddy history
  projector. They are read-only and follow appends to the selected file.
- **Continuations.** A Claude main row whose tail holds a `continued-in`
  record carries `continued_in` = the uid of the listed Claude session with
  that sid (same source, this index; a self-reference or an unlisted sid
  gives no field). An older Codex rollout generation (see *Codex rollout
  rotation*) carries `continued_in` = the latest generation's uid once that
  row's chain validates, so the list shows one row per native thread.
  Codex generation lookup never applies to another source with the same sid.
  The mixed-provider clone browser regression covers this collision together
  with cross-provider `spawned_by` relationships.
- **List cursor rule.** A supported row (and each supported `agent_items`
  entry) carries `cursor: {end, head}` — the offset after the last complete
  JSONL line and the `rs-m2-1` hash of the committed prefix's first 4 KiB,
  both read by the index. The semantic `anchor` needs the whole projection,
  so it is present only when the server holds a cached view of exactly that
  file version (the session was opened in this process and has not changed
  since); it is borrowed from the view at list time and never changes `sig`.
  The legacy sidebar (`syncSidebarUpdates`) therefore compares `anchor` only
  when both its cached cursor and the row have one, keeps the anchor it
  already has otherwise, and detects growth from `end`/`head`. Consequence:
  the first growth of a session nobody opened in this process is fetched as a
  reset (no unread increment for that one event); once opened, rows carry the
  anchor. A Grok session without a chat file
  publishes `{end: 0, head: <hash of nothing>}`.
- **Timeline pins.** A Claude main session with an active CLI-followed pin publishes
  `timeline_pin: {target, tip, stale_end, pinned_at, native_rewind:false}`;
  `retired:false` is added while the file has not grown past `stale_end`
  (physical fact), and the full `retired`/`retired_reason`/`retired_message`
  comes from the cached view when one is current. `/api/messages` `meta`
  always carries the projected pin state.

What a summary cannot know (deltas from the old full parse, all documented
in [read-model.md](read-model.md)): Claude lineage
notes (missing ancestor, cycle, missing declared leaf — non-fatal,
the timeline is the reachable part) and content-block notes surface in the
detail `meta.migration_warnings` when the session is opened; the row lists
carry none;
unknown-kind warning counts on files larger than 512 KiB come from the head
and tail only. There is no fixed file/record/checkpoint/event count quota on
open, nor a session count, total-byte or directory-entry cap on the list.

## Background unread summaries

`POST /api/sessions/unread` accepts `{views:[{uid,agent,start,head,anchor}]}`
and returns `{results:[{reset,start,end,version:{head},anchor,incoming}]}` in
input order. This is a read-only batch. Each entry uses the same validated
append-only selection as `/api/messages?append=1`: invalid checkpoints reset
with zero incoming messages. `incoming` counts non-`counted:false` assistant,
assistant·subagent, thinking, tool, tool_result and question events. Individual
view failures return `{error,status}` without discarding the other entries.
No message bodies, media grants or prompt probes are produced.

Unread batches run separately from interactive readers. Concurrent requests
for the same local UID, agent and checkpoint share one read. Browsers send
`defer: true` so the whole batch can return after two seconds with slow entries
marked `{pending:true,resume}`. Only those entries are requested again, with
the original checkpoint and the returned `resume` value. A null value means the
entry has not started. The node retains a deferred reply for 30 seconds after
the last deferral. An expired or mismatched receipt starts or joins a fresh
read. A pending reply never advances the cursor or changes the badge. Callers
omitting `defer` still receive synchronous results.

The `unread_batch` capability enables this for all background views, including
previously opened views whose history remains cached. Background updates advance
an independent unread checkpoint for each `(uid, agent)`; cached message bodies
stay unchanged until the user selects that view, when the normal incremental
history read catches up. DELTA (BUG-20261124-120928-e93d2d): the count is stored and
shown on that view's own sidebar row. Opening a view clears only its own count.
Hub browsers group by node and POST local UIDs to
`/api/nodes/{nid}/api/sessions/unread`; the existing explicit-node
authentication/proxy rules apply. Old nodes returning 404/405/501 show an unread
indicator instead of downloading history in the background; exact counts are
unavailable until those nodes support summaries. Folding does not stop unread
accounting. Selecting a view or advancing its checkpoint while a summary is in
flight makes that newer state authoritative, so the summary cannot rewind its
checkpoint or reintroduce an unread badge. Cursor changes arriving during an
in-flight summary retain the latest checkpoint and reconcile it after that
request finishes, without requiring another event.

## Codex tool previews

DELTA. The browser requests `tools=tail` for Codex history, gap pages and
watch updates. Each tool result carries at most the last 4096 UTF-8 bytes
starting at a character boundary. Status, timing and exit code remain visible.
File change cards initially contain paths, operations and line counts.
`tool_detail` supplies `tool_index` and `tool_end` for a read of that individual
record via `GET /api/messages/{uid}` with the same agent. The browser checks
the returned message identity before displaying output or diffs. A failed
read can be retried without losing the preview or changing the live cursor.
Ordinary API reads without this option, native records, search and page
selection retain full content and original positions. See also
[active SDK tools](codex-sdk.md#event-stream).

## Large Codex text preview

DELTA. On a node advertising `codex_preview`, the web CLI and SDK views
initially use `GET /api/messages/{uid}?window=preview` for Codex main
rollouts of at least 256 MiB. This is a display choice. Normal history
queries remain available at every size.

The preview reads an 8 MiB range of the indexed native file, projecting
complete user and assistant text records with the normal Codex filters.
It targets 100 messages or 512 KiB of text. Tool events, attachments,
inherited history and records larger than the range require normal history.
`partial.preview` distinguishes these fragments. A positive `partial.before`
can be used as `start` with the same preview query to read earlier text.
The web view requests `preview_batch=1` so the node walks the ranges
locally and returns the latest 200 user and assistant texts or reaches
the file start in one request. Each earlier-page click adds up to 200
more texts. Empty ranges do not end a batch. Older nodes ignore the
parameter and the browser fills the batch from their individual ranges. Preview
commentary stays expanded because these fragments omit turn boundaries.
A failed read leaves the displayed history available for retry.
In SDK preview mode the text ranges own history. Only active items from the
current turn snapshot render alongside them. When a user message is
immediately followed in the range by its native UserMessage completion,
the preview carries its `sdk_user_item_id`. The SDK shows that input once
across preview and live events, preserving distinct submissions of identical
text. Incoming starts and streaming deltas remain live across backfills. Full history restores the normal native-item join.
A preview never establishes an append checkpoint, media capability, SSE
subscription or ordinary page cursor. Each message carries its page's
`preview_end` for [file link resolution](files.md). Draft identity and
read-only background task discovery use the indexed main rollout's declared
ID for large Codex files. SDK open, event subscription, model listing,
turn interruption and Goal display use the same indexed identity for supported main rollouts. The visible tail refreshes on list
changes while following the bottom. “读取完整历史” requests the regular
indexed opening window and its normal gap controls. Only this explicit
transition (`window=1&from_preview=1`) has a 120 second Hub idle deadline.
The preview stays visible if the indexed open fails.

## Opening a session: on-demand views

`GET /api/messages/{uid}?agent=&start=&head=&anchor=&append=&window=` opens
the view of `(uid, agent)`: the index answers the owner's file, the agent's
own file (an `agent_items` id, never a client path) and the persisted pin;
`Views` re-`stat`s those files, extends from the last committed offset on an
append (full old-prefix digest verification, reused ASTs) and rebuilds on a
rewrite, truncation or pin change. The response keeps the batch-2 shape:
`meta` (the published row, `agent` views),
`version{size,mtime,head}`, `reset/start/end/anchor`, `messages`,
`message_total`, `partial`, `activity_changed/activity`; `meta.cursor` is the
view's `{end, head, anchor}`.

**Claude timeline rules** (`sessions/providers/claude.rs`):
the transcript is an append-only tree, and
the view is the chain from the current tip (the last graph record, or the
`last-prompt` leaf, or a persisted pin) to its root — a completed old branch
left behind by a double-Esc rewind is hidden. Three kinds of off-chain
records still render, so the page matches what tmux showed: (1) an
**unanswered sibling** of the current input (a fast Esc committed the row,
the next input went beside it); (2) the input whose turn an **Esc cut
short** after the assistant already wrote text/tools/thinking — found by
walking up from the native interrupt record (`interruptedMessageId`, or a
text that is exactly `[Request interrupted by user]` / `…for tool use]`) to
the first input beside the current chain — together with everything below
it (its tool calls and results, the interrupt record); (3) unanswered inputs
typed below such a branch (any depth). Each such input carries
`interrupted: true`, `interrupt_reason: "输入已中断，未进入当前 Claude 分支"`,
starts its own `turn_id` and emits no `working`; the branch's other records
keep that turn id without the flag. Its `aborted` status follows the input
directly when nothing native sits below it, otherwise it is the interrupt
record's own `aborted`, in file order after the branch. Inputs at or
before a confirmed rewind boundary (`abandoned_after`) stay hidden. A native
interrupt record never starts a turn. **Queued prompts** (Claude 2.1.283,
`promptSource: "queued"`): a prompt submitted while a tool runs is written
beside the tool result its submit rejected, yet the records that answer it
carry its `promptId`. An off-chain input whose parent is on the chain and
whose `promptId` an on-chain input carries is part of the timeline — a normal
input with `working`, no `interrupted` flag — and the interrupt record below
that rejected result emits no `aborted`, since the prompt's turn goes on. This
is an intentional extension beyond the frozen Python oracle, whose lineage
reads no `promptId` and treats such an input as an unanswered sibling. The batch-35 lineage notes (missing
ancestor, cycle, missing declared leaf) are unchanged and non-fatal.

**Explicit Claude rewinds (DELTA, BUG-20261017-072946-4cbf80).** Claude 2.1.302
writes `last-prompt` with `explicit: true` when persisting a rewind. This is a
confirmed native boundary: off-chain interrupted inputs at or before it, and
their tools/results, no longer belong to the conversation. The marker can be
flushed after a replacement input and followed by an ordinary `last-prompt`
selecting that input; the boundary survives that later leaf selection. Inputs
on the active chain remain visible, as do ordinary interrupted siblings written
after the boundary. An explicit all-zero UUID leaf means an empty conversation,
not a missing ancestor. Routine `last-prompt` records retain the existing rules.
The incident's first rewind-specific divergence was the 07:28:54 UTC native
append: the replacement input branched from the startup hook and an explicit
empty-leaf marker was present, yet the view retained the old interrupted turn.
Browser SSE application succeeded; lifecycle receipts confirmed the original
instance was later stopped and resumed, and no delivery directory existed.
No native files or production ledgers were changed during diagnosis.
[claude_explicit_rewind_browser.py](../tests/claude_explicit_rewind_browser.py)
covers live resets, reload, search, first/later-input rewinds, delayed markers,
empty history and later ordinary interruptions using synthetic native records.

**Live Claude continuations (DELTA, BUG-20261018-011458-26720b).** When a
`continued-in` marker selects another native session, the selected main view
follows that session on catalog refresh, preserving its PTY connection and
composer draft. Old-SID links also follow it on reload. A saved `nest_parent`
whose same-source, same-node continuation chain reaches the child itself is
omitted from the published display metadata before compact child filtering;
the stored attachment remains unchanged. Other attachments and agent views
keep their existing behavior. The incident's first observable divergence was
the 00:48:34 UTC native continuation: the old JSONL stopped at 6,847,209 bytes,
while its successor received later terminal inputs. The successor's saved
attachment to the origin hid it from the compact catalog, and live navigation
only followed fork transitions. All 621 captured SSE packets were applied;
they kept the old checkpoint. The lifecycle receipt still named the same
running origin PTY, and no delivery directory existed. Diagnosis changed no
native records or production ledgers.
[claude_continuation_browser.py](../tests/claude_continuation_browser.py)
covers native continuation over an existing hidden attachment, live switching,
the same terminal socket/instance, input, old links and reload on node/Hub at
desktop/mobile widths in both themes.

**Codex rollout rotation.** Codex 0.156.1 can keep a native thread ID while
starting a new physical rollout whose `history_base.thread_id` is that same
ID. The new header's ordinal equals `end_ordinal_exclusive`. These explicit
generations are ordered by native header timestamps. With legacy filenames,
the inherited prefix is resolved among older indexed files using the
declared byte offset and the ordinal of the record immediately before it,
excluding the requesting file. A genuinely
ambiguous prefix still reports 409. The old tail beyond the cutoff is excluded.
Codex 0.159.0 gives rotated files a separate immutable rollout UUID:
`rollout-<timestamp>-<threadUUID>_<rolloutUUID>.jsonl` (initial rollout UUID =
thread UUID). When the filename's thread UUID agrees with `session_meta.id`,
`history_base.thread_id` resolves that **physical rollout UUID**, including
files indexed from the archive; it does not select the thread's latest version.
Later generations may inherit a previous rollout UUID, and a fork of a reverted
thread may therefore reference a UUID that is not any visible session's ID.
DELTA (BUG-20261017-000948-cf9aee): Codex 0.163.0 also resets the same thread
before its first prompt: a new unique
physical rollout UUID has ordinal zero and absent/null `history_base`. This is
a generation with empty history, not a duplicate SID or an inherited prefix
(BUG-20261017-000948-cf9aee). Its native filename/header identity must agree;
unnamed duplicate files, reused rollout UUIDs and nonzero resets remain ambiguous.
The independently read prefix checks the same filename/header identity.
DELTA (BUG-20261019-074243-f51db5): rewinding inside inherited history can
create a new immutable rollout of the same thread whose `history_base` names
the same ancestor with a shorter ordinal/byte cut. These files are generations
of one thread. The SDK message-fork endpoint returns the child path from the
completed revert, so navigation and the restored draft use its current version.
The old file remains readable. Regression: `tests/history_browser.py` and
`tests/codex_sdk_message_actions_browser.py` cover the shorter prefix, one
visible branch, source preservation, node/Hub navigation and draft reload.
Missing or ambiguous physical dependencies surface the existing 501/409 errors.
Both physical rows remain readable by uid, but older generations carry
`continued_in` naming the latest one, so the list shows a single row (the
frontend's continuation hiding); agent ownership, point title lookup and
runtime resume identity use the latest generation. Existing UID bindings remain
aliases for that same native session once all generation chains validate.
DELTA. If the initial native rollout is absent, rotated files can still prove their
thread identity through matching filename/header IDs and explicit generation
links. The list folds unavailable older versions into the latest unavailable
version, and native subagents remain attached to that thread. History explains
which dependency is missing. Attached Codex subagents can open their own
history while their owner's initial rollout is missing. Their views offer no
native operations until the owner becomes readable. Runtime bindings and
durable replacement links still require validated history.
This is an intentional extension beyond the frozen Python oracle for a newer
native format. Regression: `tests/history_browser.py` and
`tests/lifecycle_cli_browser.py` use synthetic rollouts and fake CLIs.
`tests/codex_empty_rewind_browser.py` uses real double-Esc/Enter keys in a
synthetic TUI, checks empty history and repeat resets, and reconnects/input-tests
the same guarded host through both node and Hub at desktop/mobile widths.

Per-session codes (they concern this one session; the list is unaffected):

| Code | Meaning | Client action |
| --- | --- | --- |
| 404 | uid unknown, agent not an `agent_items` entry, or an agent uid opened directly (`子代理必须通过所属主会话访问`) | refresh the list |
| 409 | ambiguous native id among indexed files (`父线程 ID 在已配置索引中存在歧义`, duplicate Codex agent id), Claude sidecar `sessionId` ≠ owner's | show the reason; it clears when the duplicate goes away |
| 501 `unsupported_history` | the projection failed closed: corrupt line, scalar `content`, missing Claude ancestor/cycle, Codex parent unindexed / subagent file / bad `history_base` | show the reason |
| 503 | the file (or a parent prefix) changed while it was being read (`会话在读取期间变化，请重试`) | retry; the next open extends from the new stamp |
| 413 | one decoded image exceeds the 32 MiB media limit | inspect that image; ordinary history has no fixed file/record/page-size rejection |

An open within the index TTL that fails with 404/409/501/503 triggers one
forced rescan and retry, so SSE-only clients discover new parent/agent files
without polling the list. The watch stream (`/api/watch`) polls the view every
500 ms per logical view: a `stat` per file, an incremental extension only when
the file grew, and one event per changed view revision (row metadata changes
count as a revision, so an append can produce a message event followed by a
metadata-only event once the list row catches up).

History capacity follows the actual stamped input, without service file,
record, index or projected-message byte quotas. The default view LRU uses
16 entries / 128 MiB accounting and the AST cache uses 64 MiB; these affect
retention, not whether history can be read. See [read-model.md](read-model.md).

## Finite history pages

The Rust-only `history_pages: true` capability is declared. The legacy UI uses
it to fill its middle-history gap incrementally.
No frontend framework is introduced.

### Wire contract

`GET /api/messages/{uid}?window=1&agent=...` keeps the existing live checkpoint
fields. When history is omitted, `partial` contains `head`, `tail`, `omitted`,
an opaque `cursor` and `batch` (the opening window's default, currently 200).
Initial windows target 200 latest visible events, extend
backward to the start of the boundary turn when it has a `turn_id`, then target
5 earliest visible events. Droid can extend the head through its first user
input. Both segments share a 2 MiB estimated JSON target
(including the 64 KiB metadata reserve). Large text or media can reduce either
segment. The latest event is always included intact, even above that soft target;
all omitted events remain available through history pages. This intentionally
uses a smaller opening window than the frozen Python 100/500-event window.
SSE resets also use a bounded window; ordinary append semantics remain unchanged.

The [operator CLI](session-cli.md) can start at the earliest event with `history SID --limit N`.
It requests `GET /api/messages/{uid}/page?cursor=first&limit=N`. The node takes
a checkpoint of the selected session and agent, returns up to N events in
chronological order, and issues the same opaque continuation grants used by
window paging. An empty view returns an empty page with a null continuation.
Appending history after the initial request preserves the original page range.

`GET /api/messages/{uid}/page?cursor=...&agent=...` returns:

```json
{
  "messages": [],
  "page": {
    "cursor": "opaque-request-token",
    "next": null,
    "start": 100,
    "end": 300,
    "stop": 300,
    "remaining": 0
  }
}
```

The example omits actual message contents: a successful page is nonempty and
`messages.length == end - start`. Indices count all non-status display events,
including `counted:false`, rather than native byte offsets or `message_total`.
Several events may share an offset; inherited events may have offset zero.
`next` is null exactly when the initial omitted range has been filled.

DELTA (BUG-20261114-062522-37e9af): SDK and ordinary conversation gaps stack
three borderless text controls vertically: **↓ 载入N条**, **载入全部X条**,
and **↑ 载入N条**. Thin horizontal rules flank the middle control, whose X tracks
the remaining omitted events. N is `partial.batch` (200 on older nodes).
Tooltips explain that earlier messages adjoin the content
above the gap, and more recent messages adjoin the content below it.
The directional buttons request one batch with `limit=N` and
`direction=forward|backward`. Forward reads the oldest end of the gap; backward
reads its newest end, still returning messages in chronological order. Byte and
media grouping can yield fewer events; a larger individual event remains readable.
Without these options, the existing configured page size and forward order apply.
The all button chains finite pages and can cancel, retaining completed pages.

For backward reads `page.end == page.stop`, `page.start` is the first returned
index, and `remaining` counts the gap preceding that page. Its continuation grant
binds the remaining `[old head, page.start)` range. The UI increases `partial.tail`,
keeps `partial.head` and shrinks `partial.resume.stop` to `page.start`; forward
reads increase `partial.head`. Alternating directions, retrying and recovering
evicted grants must preserve order without duplicates. Both insert at the current
head/tail boundary in the loaded array, preserving the gap's scroll position.
Coverage: [SDK and conversation pages](../tests/codex_sdk_history_pages_browser.py)
and [lost-grant recovery](../tests/history_pages_resume_browser.py), through node
and Hub browser entry points.
[Shared gap labels](../tests/history_gap_labels_browser.py) covers all eight
providers' SDK and supported ordinary conversation entries, chronological actions,
remaining counts and completion at desktop/mobile widths in both themes.

A page has no live `end`, `head`, `anchor`, `version` or session metadata fields.
Its messages are inserted before the existing tail. Loading a page must never
advance or roll back the live append checkpoint or interrupt the watch stream.

### Checkpoints, lifetime and errors

Each 128-bit random token binds canonical owner UID, exact agent, the original
byte/semantic checkpoint and an event range. Grants retain no native snapshot
or message payload. Ordinary append can preserve an old grant; prefix rewrite,
rewind, branch or inherited-prefix changes must pass the existing complete
checkpoint validation or fail with 409. The initial event count is also checked.
History and media continuations resolve validated positions through the view's
existing message index. After an append, the original native offset still
bounds the leaf messages available to the grant.

The in-memory store admits 1024 grants, evicts oldest grants and expires grants
after ten minutes. Reads do not consume or refresh a grant. Retrying a page
preserves its range/content, but a newly issued continuation token may differ.
Malformed tokens return 400, a wrong UID/agent 403, unknown/evicted tokens 404,
and an expired token still present in the store 410. Expired tokens already
purged return 404. Restart loses all grants.

Opening windows also include `partial.resume`, a read-only descriptor carrying
the canonical UID, exact agent, original `start/head/anchor`, `stop` and event
`total`. The UI retains it across page loads and appends, and supplies it as JSON
in the page request's `resume` query with `next=partial.head`. Only a missing or
expired grant uses this fallback. The current selected view still validates the
complete original checkpoint and event count/range before returning a bounded
page. Wrong scope remains 403 and a changed timeline remains 409. This descriptor
grants no additional read, file or terminal authority; normal route authentication
and session selection apply. Cache eviction, expiration and Web restart therefore
do not prevent filling an unchanged history gap, including a partially loaded
gap with a newer live tail. Older clients without the descriptor retain the
explicit reload behavior. Page requests also emit browser HTTP audit events.

Through the Hub, `partial.resume.uid` is scoped to the owning node on window
and watch responses, then restored to its local UID together with the page URL
when the descriptor is returned. A descriptor naming another node fails the
existing single-machine routing check; a different session or agent on the same
node still fails the node's 403 scope check. The resume browser suite covers
both direct reads and real Hub forwarding after a grant is lost.

The UI keeps its current history on failure and offers retry or an explicit
bounded reload. It does not silently clear history or request unbounded history
after a stale, evicted or expired grant. Responses from an old view/reset are
discarded. Explicit reload must also avoid overwriting concurrent live updates.

### Window selection DELTA

Opening windows count visible events rather than silent native queue records,
then complete the turn crossing the visible-event target using existing turn
identity and JSON/media budgets. Large turns can still span an explicit gap;
older history remains pageable. The [browser regression](../tests/history_pages_browser.py)
opens queue-heavy and long-turn histories, expands tools, fills gaps and checks
exact reconstruction without advancing the live checkpoint.

DELTA (BUG-20261120-103452-af158e). Droid opening windows include the first user
input after its initial context blocks when the existing budget permits. Droid
tool results retain the preceding user input's turn identity. Native
`systemNotice: true` messages display as system messages in history and SDK
replay, so they do not split turns or offer rewind actions. The
[Droid rewind regression](../tests/droid_rewind_browser.py) follows the new
branch, opens its retained process and fills the gap on a node and through the Hub.

### Page grouping targets

- The node accepts a positive `SESSIONDOCK_HISTORY_PAGE_EVENTS` (default 2000).
  The page store caps the effective count at 10,000. Other grouping targets include 128 typed native image
  references and 24 MiB estimated embedded compressed-image bytes — so a
  page normally groups as much as fits in 8 MiB, and the 51 MB / 7,426-message real
  Claude session fills its gap in a handful of pages. Initial head/tail
  windows use the same media budgets, a separate 2 MiB JSON target and a
  205-visible-event target, extended to complete the tail's boundary turn.
  Silent protocol events, including Claude queue
  operations, remain in the selected contiguous ranges for CLI echo
  reconciliation and still consume the byte budget, but do not consume the
  visible-event count. Thus background queue traffic cannot crowd recent user
  inputs and replies out of the opening tail (`BUG-20261006-040019-6f5686`).
  Page indices and omitted counts still include these events, preserving exact
  reconstruction and checkpoints. Explicit pages retain their larger grouping targets.
- The legacy gap button chains pages: one click keeps requesting the next
  grant until the gap is filled (progress on the button, a second click
  aborts and keeps the pages already read), then renders once. Every page
  still passes the same validation and the same view/cursor checks; the
  chain stops on any failure and reports it on the fresh gap. Browser tests
  set `HISTORY_PAGE_CHAIN=false` to drive one page per click.
- 8 MiB JSON is a soft page target. Selection reserves 64 KiB for metadata
  and a conservative per-image descriptor allowance. A later oversized event
  ends the current page without discarding progress; a page starting with it
  returns that one event even above the JSON or image-byte target. The next
  cursor advances normally, so large messages cannot strand the history gap.
  Final response serialization validates structure without restoring a size cap.
- Page requests/responses share an independent permit pool (`Pools::responses`,
  2× the read workers; queued within the bounded admission wait, then 503
  `history_page_busy`). A cancelled request keeps its permit until its
  blocking reader finishes; an unconsumed response or retained byte frame
  holds its permit until release. This is in addition to the existing shared
  blocking-reader admission.
- Complete current-view file-reference authority remains independent of the
  selected display page. Existing media authorization and blob-cache eviction
  apply.

Lazy media materialization applies to the selected page; see [media.md](media.md).
The same grant store serves per-message media continuation
(`media_more` / `GET /api/messages/{uid}/media-page`): a message initially
displays at most 16 typed images and continuation exposes the rest. Page byte,
image and event targets only group transport responses; they do not reject a
valid record or cap a message's underlying media. An explicit non-windowed
messages request retains the existing view behavior; the capability-gated
legacy gap button no longer uses it. See
[remaining media design](media-pagination-design.md).

## Fixture checks

Additional provider-specific tag envelopes and their intentional display DELTAs
are documented in [native-tags.md](native-tags.md).

Claude paste envelopes (`<pasted_content id="…">` with the same id on the
closing tag, observed in Claude Code 2.1.278) are unwrapped by the native
projection for user text, before history and search serialization. One framing
newline at each end is removed; body indentation, surrounding text, unknown
tags and incomplete/mismatched envelopes remain literal. Pasted protocol-looking
text remains user content. Assistant/tool text and native files are unchanged.
The list's fallback title uses the same unwrapping. This is an intentional
display DELTA from the frozen Python adapter's verbatim paste envelope, matching
the native terminal. `history_browser.py` covers wire output, title, live append
and actual page interaction using synthetic records.

```sh
cargo build -p sessiondock --locked
python3 tests/history_pages_browser.py
python3 tests/sidebar_scale_browser.py
```

Fixtures cover multi-page reconstruction, shared offsets, inherited end-zero
events, 257 images, checkpoint changes, token scope/lifetime/eviction, byte
budgets and retained response ownership. Browser checks use temporary synthetic
histories and the actual legacy renderer, not a production session or model CLI.
The browser pause hook is tied to the actual renderer's Promise/timer
call and additionally checks unpublished DOM plus the render generation. A loose
whole-stack match could pause a nested helper instead; earlier passing results
alone did not establish that the renderer was genuinely suspended. Page insertion
and explicit-reset SSE races must pass the calibrated scenario.
