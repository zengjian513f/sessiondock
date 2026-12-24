# Development metadata store

This module persists SessionDock-owned preferences only. It never discovers CLI
homes, migrates predecessor state, writes native transcripts, sends terminal input,
or starts a CLI. Enabling metadata does not enable general session mutations.

## Directory and schema

The configured state directory is created when needed. Existing permissions and
symlink ancestors use ordinary OS access rules. The store updates its own files
and leaves unrelated directory entries untouched.

Files:

- `session-metadata.json`: the committed document.
- `.metadata-tmp-<random>`: one operation's same-directory temporary file.

Unrelated files, including an old `debug-runs.json`, are ignored and left untouched.

The independent Rust schema starts at version 1.

```json
{
  "schema_version": 1,
  "revision": 2,
  "sessions": {
    "claude:example": {
      "starred": true,
      "starred_at": 1789120800.0,
      "fork_parent_visible": true
    }
  }
}
```

UIDs are nonempty opaque strings. The API separately verifies that a UID exists
and that a visibility target is a valid fork parent. Metadata stores all retained
rows and attachment records. Missing, damaged or unsupported documents are read
as empty state; a later update can replace them. There is no lifetime file lock.
An in-process mutex serializes updates, which reload the current document first.

The state directory is created when needed. Existing directory permissions and
symlink/hardlink aliases follow OS access rules. Writes replace the named metadata
entry atomically and preserve unrelated files in the directory.

## Snapshot and preference semantics

`MetadataStore::snapshot()` returns an immutable `Arc<MetadataSnapshot>`.
One snapshot provides a consistent `revision()`, `row(uid)` and `enrich`
view. Missing fields are absent; callers can supply explicit `false`
values for mutation responses. Enrichment replaces stale decoration fields,
never native message data, and needs the full topology even for a search subset.

`set_starred` preserves the first timestamp while already starred. Unstarring
removes only star fields. `set_fork_visibility` updates a validated batch as one
transaction; hiding removes the explicit preference. Empty rows are removed.
No-op updates retain the revision and existing `Arc`; a changed transaction
increments the durable revision once. The pure `with_*` methods apply the same
rules without file access.

Fork-parent detection is constrained by source and optional node identity.
Unsupported topology rows cannot invent an edge that hides another session.
Parents are hidden unless their explicit visibility preference is true.
When shown, sidebar metadata identifies them as parent sessions and includes
the native fork depth (or the original root). Fork leaves also show their depth,
so inherited titles do not make distinct generations look like duplicate rows.
The fork-chain menu still opens, shows and hides each ancestor independently;
labels never change saved visibility or native transcripts.

DELTA: activity-stop and pending-rewind fields in existing metadata are ignored
and dropped by the next metadata write.

## Timeline pins

A timeline pin follows a rewind Claude made on its own screen
([CLI state](cli-state.md)): the watcher validates the target against the
freshly opened main view (`target` is the record node whose *preceding* state
is shown; the pin's `tip` is its parent, matching Claude's own "resume before
this input" selector) and stores it with `cli: true` through
`with_timeline_pin` (a repeated identical pin is a no-op that keeps
`pinned_at` and revision). There is no HTTP route that sets or clears a pin.
DELTA: only pins with `cli: true` affect the read model; other stored pins remain
in the metadata file without changing the displayed history.

The read model applies a pin purely as parser options — `declared_tip = tip`,
`abandoned_after = stale_end` (the committed byte length frozen at pin time) —
so history, pages, SSE and search views equal the pure-option result already
covered by tests, and `meta.timeline_pin` is published on the session row.
The semantic anchor carries the pin stamp, so pinning, unpinning and
retirement produce a reset rather than a diff. A pin retires as soon as any
lineage signal appears after `stale_end` (a graph node or `last-prompt`, the
same rule the effective-tip computation uses): the native records become
authoritative again and the row reports `timeline_pin.retired: true` with
`retired_reason` ∈ `native_confirmed` (the signal is the tip itself),
`native_continued` (the first new node's parent is the tip — the CLI really
rewound), `native_advanced` (the CLI went past the pin — "CLI 未回滚"),
`native_diverged` (a new leaf that does not contain the tip), `tip_missing`.
Pins never write native files and never signal the CLI; the published pin says
`native_rewind: false`. Subagent views drop `timeline_pin`.

Legacy shows a notice that the terminal rewind was followed while the pin is
active; it offers no unpin and disappears once the pin retires.
Validation: `python3 tests/rewind_cli_browser.py`.

## Sidebar parent

`POST /api/session/nest` stores one display-only parent, `nest_parent: {source, sid, node_id?, binding?}`.
Absent `node_id` means the child's own node. The optional binding records the local decision,
the Hub's last completed move when it resolved the parent, or the move that rewrote
the address. `{uid, parent_uid}` attaches to a listed session. `{uid, parent_uid: null}`
clears the relation. There is no independent flag,
startup-source fallback or restore action. Native subagent relationships remain in the CLI history.
选择迁移保留原生 ID 和已有显示父关系。父子只迁移一端时把本机父描述转换为明确的
跨机描述；一起迁移时仍为本机关系。源端留下的子会话（包括不支持迁移的来源）指向目标父会话。
Hub 按持久化的已完成移动记录解析第三节点的父位置；离线回归、详情和实时元数据使用同一规则。

Local process evidence initializes `nest_parent` once for a newly created CLI
session: its owned process identifies the child, and inherited session identity
or an owning CLI ancestor identifies the parent. A detached dispatcher retains
this evidence if its environment carries the originating session identity.
On Linux, `@openai/codex-sdk` launches native `codex exec` processes, so these
sessions use the same process discovery. A transient user service started with
`systemd-run --user` gets its process environment from the user manager. When
launching one from Codex, pass `--setenv=CODEX_THREAD_ID="$CODEX_THREAD_ID"`
on that invocation so the dispatcher retains the parent identity. Process
sampling can miss workers that exit quickly or during a node restart.
Dispatchers can [report the exact SDK start events](codex-sdk.md#record-external-sdk-launches)
to initialize the same relation after the workers have exited. Existing sessions
with independently verified launch evidence can be attached through `/api/session/nest`.
For OpenCode, which exposes no per-session file handle, a new
top-level row is paired with the OpenCode processes already running in its
directory at birth; every matching process must identify the same initiator.
DELTA (BUG-20261205-055254-85a645): this pairing checks the verified SDK owner
in the process ancestry even when the OpenCode launch has no SID on its command
line. Matching launches can be attached while those processes are still observable.
An ambiguous directory, a native OpenCode subagent or a session older than
the process is not inferred this way. Resuming a session created before the
process does not attach it.
Before `/api/sessions` first publishes a new native identity, it performs local
process discovery against that exact inventory, bypassing the older live-scan
cache, then enriches and signs the rows with the recorded parent. A partial first
JSONL record does not consume preparation for its completed birth: the same UID/SID
is checked again when its native creation time or working directory becomes known.
Internal list reads do not consume this gate. Unchanged birth evidence keeps the
ordinary list byte cache; background discovery still records evidence that arrives
later.

DELTA (BUG-20261016-222238-05a031): complete detail snapshots and accepted deltas
also reconcile the sidebar row. If the detail cache already knows the parent but
the list still has an older row, changing the list row refreshes the tree even
when the detail header is unchanged. This does not change flat/nested preferences
or reopen folded branches. `tests/nest_tree_browser.py` covers full reads without
SSE, a delayed catalog followed by an unchanged detail delta, and explicit detach
on desktop/mobile in both themes.

DELTA (BUG-20261106-021317-6b1897): on Linux, direct loopback SDK create requests capture
an initiating session from the live client socket's process incarnation and its
inherited native identity or owning CLI ancestor. For callers under sdkhost,
the ancestor can also be a dedicated SDK process verified through its native
binding and live host status. Shared daemons are not callers.
Codex and native SDK creation persist the original caller decision before replying; create receipts and
pending SDK list rows carry the same metadata as native rows; pending identities
can also use the node attachment/detachment endpoint. A predecessor alone does
not establish a parent. Retries do not replace an initialized or explicitly detached parent.
Without an [explicit parent](#创建时指定父会话), ordinary browser creation, Hub
requests and requests without process evidence remain independent. A successful
create records that initial decision so another caller retrying its request ID
cannot attach it later. No directory or prompt-text matching is used.
SSH-launched loopback SDK callers also use the coordinator's verified process
binding, preserving the remote parent node ID. The observed user process chain
is kept when it ends at the privileged SSH monitor. When the caller's ancestry exposes
an SSH connection but no local parent, creation waits up to five seconds for that
binding while the client is alive. The socket owner, ancestor process incarnations
and boot ID must still match. If the coordinator has yet to identify the source,
the node keeps the original socket owner's node, boot, PID, start time and SSH tuple
with the exact child UID. Later coordinator polls can match this observation after
the caller exits, including against an exclusive source connection recorded before
it closed. A verified match commits the parent and consumes the observation together.
Manual attachment or detach cancels it. Missing or ambiguous source evidence leaves
the child at the top level. A native create retry uses the origin saved under the
original provider, account scope, directory and request ID. Local
owning sessions take precedence over a more distant SSH initiator.
Coverage: [SDK caller browser regression](../tests/sdk_spawn_browser.py) and
[SSH SDK caller regression](../tests/sdk_ssh_spawn_browser.py).

Verified SSH initiators also initialize the same parent, with the remote node ID.
The originating SSH socket must have been observed while it existed. A detached
remote command can retain its connection tuple after SSH exits, but that tuple
alone cannot reconstruct the originating session. Explicit attachment through
`/api/session/nest` remains available when the caller knows both identities.
A private `nest_initialized` decision marker preserves automatic initialization
and explicit attach/detach across scans, exits and restarts; it is not a second
relationship or a public row field. Existing manual parents always win. Legacy
`nest_independent: true` migrates to a decided empty parent. Absent decision markers do not establish a prior user attach/detach choice.

### 创建时指定父会话

`POST /api/native-sdk/create`、`/api/codex-sdk/create`、`/api/term/create` 和
`/api/exec/create` 共用以下 JSON 字段。通过 [CLI](session-cli.md#父子关系) 调用时用 `--parent`。

| 请求方式 | 父会话字段 | 取值 |
| --- | --- | --- |
| 默认 UID 接口 | `launch_parent_uid` | 父会话的 `uid`，通过 Hub 创建时用 Hub 返回的完整 UID |
| URL 加 `?identity=sid` | `launch_parent_sid` | 同节点直连用 `agy:<原生SID>`，跨节点用 `agy:<父节点ID>~<原生SID>` |

默认 UID 接口会忽略 `launch_parent_sid`，即使创建成功也无法据此确认归属。
SID 模式的 SDK 创建回执用 `sid` 替代 `uid`。两种父会话字段只选一个。
`no_parent: true` 显式关闭自动关联，与指定父会话互斥。

跨节点显式挂载时，将请求发给 Hub。例如，在另一节点创建 Codex 子会话时，
向 `POST /api/codex-sdk/create?identity=sid` 提交以下正文，`_node` 选择子节点。

```json
{
  "_node": "<子节点ID>",
  "request_id": "review-sdk-01",
  "cwd": "/work/demo",
  "launch_parent_sid": "agy:<父节点ID>~<原生SID>"
}
```

Hub 向父节点核实身份，再向子节点转发内部字段 `remote_launch_parent`。Hub 会移除客户端
传入的同名字段，直连节点自行提交该描述会收到 403。SDK 创建后可在回执的
`session.nest_parent` 中核对父级的 `source`、`sid` 和跨节点时的 `node_id`。

### `spawned_by`

Older metadata is read with a one-way migration: keep an existing manual parent;
otherwise move a previously displayed `spawned_by` into `nest_parent`. A legacy
`nest_independent: true` clears the relation. Legacy startup and independent fields
are absent from API responses and from the next metadata write. Legacy inferred
parents carry `nest_initialized: false` for native validation: a parent newer than the child
or the child’s own continuation is removed during sampling. Explicit parents are
never rejected on creation time. Import, clone and move preserve a decided empty
parent, including the private marker. Clearing the parent
cannot be undone by process scans, polling or restart.

The handler rejects attaching to self (`400 nest_parent_self`), a missing target
(`404 nest_parent_missing`) or a descendant (`409 nest_parent_cycle`). Without a state
directory the route is `501 metadata_disabled`.

The Hub also accepts a parent on another registered machine. It resolves both
scoped UIDs against the fleet list, checks the complete displayed parent chain,
and forwards a trusted `remote_parent: {node_id, source, sid}` descriptor to the
child's node together with the completed-move position. The position orders decisions
and completions without comparing machine clocks. The child's metadata owns the
durable relation across Hub restart and browser reload. The descriptor is accepted only on the authenticated
node listener, never from a local browser. Browser-supplied descriptors are removed
by the Hub before resolution. Hub nest writes are serialized through validation
and forwarding; a cyclic fleet edge returns HTTP 400. Direct node writes can only
validate their local inventory. Missing/filtered/offline parent rows do not retarget
the relation to a same-SID session on a different machine.

The legacy sidebar offers these from the session context menu: 解除附属 and 附属到… (click the parent, with 取消).

When rewind or continuation hides a recorded parent, the sidebar resolves its
children under the visible successor on the same node and source. Fork selection
uses the existing live-first, then newest-created order, and follows hidden
intermediate parents. Showing the original parent restores its own subtree.
This applies to the stored `nest_parent` relation.
Missing or filtered parents without a visible successor leave their children as
roots. These display decisions never rewrite the stored relationship.

For verified physical rollouts of one Codex thread, the catalog uses the newest
saved attachment decision, including an explicit detach, across the thread's
UIDs. Attach and detach through an older UID apply to the current rollout.
A separate fork or an ambiguous duplicate SID keeps its own metadata.

Validation: `python3 tests/nest_tree_browser.py`, `python3 tests/codex_exec_nest_browser.py`,
`python3 tests/hub_nest_browser.py`
(two actual nodes and Hub, cross-machine click attach, same-SID isolation, cycle
checks, node/Hub restart, detach and explicit local reattachment).

## Writer exclusion and durable publication

An in-process mutex serializes metadata updates. Each read and update reloads
external edits, retaining the current immutable snapshot when the file is unchanged.
Filesystem attributes (including Unix inode/change time) avoid reading and hashing
unchanged bytes. Changed versions still use the existing content hash; missing or
unreadable files are retried, and successful writes invalidate the cached version.
Malformed or unsupported documents follow empty-read behavior.

Writes use a unique temporary file in the same directory, flush it, and replace
the metadata entry atomically. Failure before replacement preserves the previous
file. A post-replacement synchronization failure is reported for that operation;
the next read reloads the file and later requests can proceed without a restart.
Captured snapshots remain immutable.

## Platform acceptance limits

Rust's [`rename` documentation](https://doc.rust-lang.org/std/fs/fn.rename.html)
describes its Unix and Windows replacement behavior. This implementation uses
the standard-library replacement operation on both; it never removes the old
file to accommodate a Windows sharing/ACL failure. File contents are flushed
before replacement. Unix directory synchronization is implemented; Rust does
not provide the same portable directory-fsync guarantee on Windows here.

The regression suite covers persistence, restart, sequential writer handles,
external edits, concurrent callers and injected pre/post-replacement failures.
Platform execution and deployment results are recorded in the batch ledger.

## Node-owned session groups

`group_catalog: {groups: [name, ...]}` is optional in `session-metadata.json`.
Each session has at most one `group`. Names are trimmed, nonempty and
case-sensitive; identical names identify the same entry across nodes. Catalogs
retain unused entries and support creation, assignment and deletion.

- `GET /api/groups` reads the catalog, including imported session assignments.
- `POST /api/groups {create_groups?, delete_groups?}` creates or deletes names.
  Deletion clears that group's session assignments atomically on each node.
  It deletes only the organization preference, never sessions or native history.
- `POST /api/groups {groups?, changes?}` merges a catalog from synchronization.
- `POST /api/session/group {uid, set_group?, group?}` changes a listed session.
  Omitted or false `set_group` preserves its group; true with null clears it.
  Group, catalog additions and revision commit together. Other preferences and
  native CLI records remain intact. Without metadata these routes return
  `501 metadata_disabled`.

The Hub merges all registered enabled nodes' catalogs and distributes the result
back to reachable nodes every ten seconds, independent of browser filters.
`hub-cache/groups.json` is a rebuildable cache; nodes own the durable catalogs.
Unchanged catalogs do not rewrite the cache, including after restart; a missing
cache is recreated on the next successful save.
Hub creation requires at least one node to confirm the write. Responses expose
`synced_nodes` and `sync_errors`; offline nodes catch up after rejoining.
Node reads run without holding the Hub catalog; merge (last writer wins per
group), distribution and the off-runtime cache write are serialized, and a
slow pass delays the next periodic sync instead of queueing catch-up passes.
A node remains independently usable after restarting without a Hub.

The Group view shows named groups, including empty ones, with a delete button
on each heading; ungrouped sessions are omitted from this view. The final row is
New group. Clicking it edits the name inline; Enter or Create commits it, and
Escape cancels. Existing session tree/time views still show ungrouped sessions.

The session right-click/hold menu has a second-level group menu. Its first item
is Ungrouped, followed by named groups, and a click assigns immediately. The final
New group item opens an inline name input; Enter creates the trimmed name and
assigns the current session or multi-selection to it. Escape cancels editing and
returns focus to New group; closing the menu discards the draft. Empty input
stays in the editor, and a failed creation preserves the name for retry. Desktop
hover and ArrowRight open the submenu; ArrowLeft or Escape returns to the parent.
Multi-select uses the same immediate assignment menu. Groups are browsed through
the top-right Group view; there is no group filter dropdown. Previous browser
group-filter preferences do not restrict any view or the catalog. Clone preserves
the group and catalog reads include imported names.

Catalog `changes` records the latest create/delete operation for each name,
including deletion markers. Stamps advance beyond observed operations and include
a random tie breaker. Merges keep the later operation, so offline catalogs and
cached session rows cannot resurrect a deleted group. Rejoining nodes remove
its assignments, while a later explicit creation can reuse the name. Deletion
markers persist even when all groups are deleted. Simultaneous independent
operations converge by stamp; they do not establish a global causal order until
nodes communicate.

Session tags are not exposed in the UI, API or metadata model. Legacy
`label_catalog` documents are read only to preserve their groups; obsolete tag
fields are ignored and disappear on the next metadata write. The Hub likewise
reads the groups from its previous `labels.json` cache if the new cache is absent.
Tags are never converted into groups. Tag API routes are not served.

Validation: `python3 tests/groups_browser.py --binary target/release/sessiondock` exercises two independent nodes
and a real Hub, sidebar and menu inline creation/cancellation, Enter creation and
assignment for single sessions, cross-node batches and touch menus, creation
failure/retry, draft focus, immediate assignment and batches,
empty groups, removal without a dialog, hover/keyboard/mobile submenus, offline
deletion/rejoin, same-name recreation, restarts, and unchanged native records.

## Top-level work relationships

DELTA: SessionDock adds explicit work handoffs, independent of native forks,
subagents, sidebar nesting and clone/move lineage. Only top-level sessions can
receive new edges: pending launches, shell sessions, native subagents and rows
with a `nest_parent` are excluded. Existing historical edges are retained if an
endpoint later disappears or becomes a child; they do not authorize native actions.

Each receiving session owns a `predecessors` adjacency list in its metadata row.
An entry records the exact local `session_uid`, optional remote `node_id`, source,
native SID and title, `kind` (`continues`, `branches`, `references`), `status`
(`confirmed`, `candidate`), `artifact` and plain-text `evidence`. Node plus record
UID is the identity; matching UUIDs on different nodes never merge. One pair has
one entry; changing its type or evidence replaces that entry atomically and keeps
unrelated incoming edges. No native files are rewritten. Clone metadata's existing
allowlist does not copy these work relationships or invent a handoff to a clone.

`successors` is the reverse adjacency, generated from receiving rows. It is not a
second durable copy requiring a distributed write. Local lists expose local reverse
edges; the Hub rebuilds the reverse index across the fetched fleet inventory.
Unavailable endpoints retain their saved descriptors. Node errors make the Hub
response `partial`; missing successors on an offline node are not proof of absence.

- `POST /api/session/predecessor` takes `{uid, predecessor_uid, kind?, status?,
  artifact?, evidence?, remove?}`. The default is a confirmed continuation. Remove
  is idempotent and can remove a saved unavailable predecessor. Self-edges are not
  valid. User-asserted cycles are retained; recursive reads use a visited set.
- The Hub resolves exact scoped identities and validates both top-level endpoints,
  then forwards a trusted `remote_predecessor` to the receiving node. Local callers
  cannot supply this descriptor; the Hub strips browser-supplied descriptors. No
  cross-node double write occurs. Failed writes remain visible and retryable.
- `GET /api/session/info?uid=…` returns the session (including adjacency fields),
  resolved direct `predecessors`/`successors`, and recursive `ancestors`/`descendants`
  with `distance`, evidence and availability. Traversal deduplicates nodes; a path
  containing a candidate edge remains marked as unverified, including indirect nodes.
- `GET /api/sessions/relations` provides the discovery catalog: top-level rows
  only, without embedded `agent_items`. It reads summaries, not every transcript.
- `GET /api/session/relations/hints?uid=…` explicitly opens one top-level view and
  returns the first five user messages after excluding injected rule/environment
  envelopes, plus Markdown-path and UUID matches. A cold read can parse that
  session's native history. Matching a path or UUID is a clue, not a saved edge.

The row menu and session action menu open `session-info.html?uid=…`.
DELTA (2026-10-15): the four-part session view switch embeds that page inside
the conversation content area, retaining the sidebar and session header.
Embedded relationship links remain in that area; conversation links open the main app.
The page shows
identity, all recorded predecessors and successors, distinguishes direct and indirect
neighbors, and links to each information page and conversation. It supports adding
both directions, confirming candidates, removing direct edges, inspecting evidence
and lazily reading opening clues. Errors retain the editor. HTML escaping applies
to titles, paths and evidence. The page reuses existing theme and typography. Sidebar rows and relationship
cards share `web/session-card.css`; titles, icons, secondary information,
snippets and interaction states follow the sidebar. Relationship cards initially show only the title and one metadata line, like
sidebar rows. A trailing details control reveals UUID, handoff document, evidence
and management actions; these fields never enlarge a collapsed row. Labdesk consumes a vendored copy of the same
stylesheet and `session-card.js` brand marks, with time and contribution fields;
update both copies together without introducing a runtime dependency between apps.

### Research associations (DELTA)

The information page shows an independent read-only research panel below the session
summary, before handoff clues and session relationships. It queries the same-origin
Labdesk `GET <SESSIONDOCK_LABDESK_URL>/api/session-research?session_uid=SOURCE:SID&node=NODE_ID`.
The URL is opt-in on the server rendering the page (node or Hub); an unset URL
hides the research section and sends no research requests. `research` and
`labdesk_url` in the capability declaration describe this integration.
Standalone nodes can use `SESSIONDOCK_NODE_ID_FILE` without a Hub listener.
The native identity comes from the resolved session row, never the record UID or a
title/path match; node mode obtains its persistent node ID from `/api/meta`.
Labdesk checks its node-to-host mapping against the ledger host before returning links.
An unregistered session, missing node mapping and conflicting host have distinct messages.
If Labdesk cannot match the current node, the information page checks previous nodes
proven by completed, identity-preserving move receipts, newest first. The Hub can
follow several moves. A standalone node can verify the most recent import recorded
locally. The query keeps the same native identity and Labdesk still checks the
registration host. The original registration and its links stay in the ledger.

Explicit experiment links and experiments containing explicitly linked steps are shown
together, with the latter labeled as step-derived. Steps are nested under their experiment;
only exact membership of the native session in the current step's `body.session_uids`
counts. The query also covers steps missing from the session's experiment list.
Direct reports are deduplicated separately from experiment-context reports, which appear
in a closed disclosure and do not count as directly linked reports. No ancestor,
descendant or cloned session automatically inherits research links. Missing target records
retain their IDs and an unavailable label rather than disappearing.

Titles open Labdesk experiment, step or report deep links in a new tab. Groups initially
show five entries with an explicit disclosure for the remainder; counts always cover all
results. The panel reuses existing themes, typography and compact row styles. It loads
independently; an unavailable Labdesk never blocks ordinary session information or
relationships. Refresh errors retain the previous result and display a retry action;
first-load failures never masquerade as zero associations. No native or ledger writes occur.

Validation: [session_research_browser.py](../tests/session_research_browser.py) covers
node and Hub identities, nested steps, direct/context reports, missing records, overflow,
deep links, light/dark wide/mobile rendering and load/retry states. Its optional
`--labdesk-dir CHECKOUT` uses Labdesk's private SQLite fixture and actual authenticated
API to verify the complete query path without connecting to production data.

Validation: [session_relations_browser.py](../tests/session_relations_browser.py)
uses Chromium, two private nodes and a Hub for cross-node edits, native/subordinate
exclusion, same-SID isolation, restart persistence, offline references, finite
cycles, failure/retry, hints, navigation and unchanged native bytes. Desktop/mobile
light/dark screenshots accompany actual interaction checks.

## 换 SID 的回退

DELTA。Kiro 的显式消息回退，以及 Droid 已确认且改变原生 SID 的回退或压缩，在私有元数据中登记原记录和结果。节点先保存调用意图，收到原生成功结果后保存映射。服务重启可以从原动作回执补齐映射；恢复过程只读原生结果。旧 SID 和已知旧 UID 都能打开当前会话，精确历史仍能选择旧文件。普通分支独立，不参与回退寻址。

接续会话继承原会话的侧栏父级、明确解除的决定、星标和分组。父会话回退时，列表按确认的关系投影子会话的父 SID。可以继续手动改挂或解绑。已有原生文件无需批量迁移。

Codex 在同一原生 SID 下轮换日志时，节点把已核实的前后记录记入私有 `continued-records.sqlite`。读列表不会因此改动用户偏好。旧文件从索引消失后，普通书签仍可打开接续记录；指定旧文件的精确查询返回缺失。
