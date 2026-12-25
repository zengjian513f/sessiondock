# Capability flags

Defaults come from `state::capabilities()`. `lib.rs` then overwrites configured
flags after opening optional services. `assets.rs` injects the JSON as
`<meta name="sessiondock-capabilities">` (also `/api/meta`).
`allows(name)` is `config[name] !== false`, so a missing key stays allowed.

## Meta tag, `storage_namespace`, fail-closed

`web/capabilities.js` is the only parser. A page without the tag uses
the permissive fallback (`declared:false`) while retaining the SessionDock
storage namespace. A present tag must
`JSON.parse` to a non-array object; otherwise it **fails closed**:
`{read_only:true, live:false, audit:false, search:false,
files:false, configuration_error:true}` so the page does not start unsupported
background work. Only then does `#backend-notice` appear, saying
“能力配置无效，请检查服务配置。” — a healthy SessionDock page has no
standing banner.

`storage_namespace` is `"sessiondock."` on a node and `"sessiondock.hub."` on
the Hub, independent of its proxy mount path. The parser uses a configured
non-empty string and otherwise defaults to `"sessiondock."`.
`SessionDockCapabilities.namespace` prefixes `localStorage` in `nodes.js` /
`app.js` (`STORAGE_PREFIX`), `typography.js`, the theme bootstrap in
`index.html`. Independent file-manager preferences belong to FileDock. Reads and writes use
only these SessionDock keys; there is no compatibility namespace or copy-forward
path. `SessionDockCapabilities.stored(key, prefix = namespace)` is the shared
read helper for `store.get`, `nodesOff` and typography.

Settings have Appearance, Features and Machines tabs. Machines also has an AI
client matrix: machines by installed agent CLIs, each cell with its version,
whether it is the newest, and an Update button
([client versions](lifecycle-launcher.md#client-versions-and-manual-updates)). Features contains the
existing history cache budget (`cacheMb`, default 256 MB; `0` means unlimited)
and batch stop concurrency (`stopConcurrency`: 1, 2, 4, 6, 8, 12 or 16; default 6).
Both use browser-local `sessiondock.*` preferences. Cache changes trim immediately
while preserving pinned sessions; concurrency is sampled when the next batch
starts, so changing it does not alter an already-running batch. Invalid saved
concurrency values fall back to 6. The selected settings tab is also retained.

Features also stores `sleepMinutes`: 0 (off), 5, 15, 30, 60, 120 or 240 minutes,
default 60. After that interval without trusted user interaction, the page pauses
its network activity and shows “页面已休眠”. Returning to the tab does not wake
it; the user selects Resume. Sleep does not stop the backend CLI session.

Appearance settings store `interfaceScale` as an integer percentage (50–150,
step 1; default 100), adjusted with a live slider, reset button, or a two-finger
pinch on the main console. Older saved values of 30–49 apply as 50.
All screen widths use this preference and retain
viewport-based layout breakpoints. The settings dialog stays a stable size
while the slider moves. Slider and pinch gestures show the current percentage
in a translucent, fixed-size box centered on screen. It does not intercept input
and fades out after the gesture ends. A pinch saves once the fingers lift, sharing the slider's
value. Single-finger scrolling stays native. When page pinch takes over it
sends `sessiondock-pinch-start` to both touch targets, cancelling pending or
active terminal selection without copying. It owns the gesture until all fingers
lift, including a one-finger remainder; its synthetic click/context-menu tail is
suppressed. Real mouse input is identified separately and is not time-blocked.

`#app` declares `touch-action: pan-x pan-y` before gestures start; cancelable
two-touch events are handled with a non-passive listener so browser pixel zoom
and interface zoom do not both run. A widget with its own two-finger interaction
must mark its surface with `data-pinch-owner`; the page then leaves its touch
events alone. Ownership cannot be reliably inferred from other event handlers.
If browser/accessibility settings nevertheless force native zoom, viewport
updates while `visualViewport.scale` differs from 1 do not reinterpret pixel
magnification as a keyboard or resize the PTY. Chromium touch emulation tests
this routing; it does not establish mobile Edge device compatibility.

## Same-origin project view

A same-origin frame can open SessionDock with `embedded_project` set to an
absolute project path. The regular catalog, conversation, SDK and composer
components render the matching project and its subdirectories. The existing
launcher retains its machine, agent and model settings and uses the supplied
path directly. The frame keeps its navigation and layout preferences separate
and inherits appearance and launch defaults from the full page.
At 720 CSS pixels or below, the session list opens from the conversation
header as a drawer. Opening or closing it preserves the active view and draft.
Widening the frame restores the split view.
Unavailable session links keep the list accessible so users can open another project session.
An optional `embedded_prompt` (plain text, at most 4000 characters) is placed in
the composer of each SDK-mode session created from the frame, for example to
name the page item being discussed. It is never sent automatically and is
ignored outside a same-origin project view; terminal-mode sessions start empty.

## Session migration

`session_clone_local_codex` is the historical name of the node's migration capability.
The Hub advertises `session_move_remote`, sets `session_clone_remote` to false and
requires confirmation. Supported sources, selection and physical dependencies are
defined in [session moves](session-move.md). Existing receipts still use
[the legacy transaction names](session-clone.md).

## Unavailable controls

Running sessions are grey and unselected in the migration tree.
Offline machine filters and agent-type filters with no sessions in the selected
machines use the same treatment. They carry `aria-disabled=true` while remaining
focusable. Available and unavailable controls both use native `title` tooltips;
the browser controls their hover delay and position. Unavailable reasons are also
provided through `aria-description`. Passing the pointer, focusing, clicking or
touching a control does not create a custom overlay, modal or toast.
Unavailable controls do not change filters or request a migration plan, including
right-click/long-press shortcuts. Live status/filter refresh restores availability
and normal title hints automatically; the backend still rechecks liveness of selected sessions
before publishing.

## Flags

| Flag | Value | Browser behavior | Doc |
| --- | --- | --- | --- |
| `backend` | `"rust"` | identifies the server implementation | [architecture.md](architecture.md) |
| `stage` | `"replacement"` | no `config`/`allows` gate | [architecture.md](architecture.md) |
| `read_only` | `false` (`true` only in the fail-closed fallback above) | `true` never comes from the server; the fallback shows `#backend-notice` | [architecture.md](architecture.md) |
| `storage_namespace` | node `"sessiondock."`; Hub `"sessiondock.hub."` | `localStorage` prefix (above) | [architecture.md](architecture.md) |
| `cleanup_counts` | node and Hub | numeric age buckets from the latest counts | [history](history-pages.md) |
| `session_relations` | node metadata enabled, Hub supports routing | predecessor and successor relationships | [metadata](metadata.md) |
| `session_delete_tree` / `session_delete_tree_sources` | Linux node with trash, state and eligible roots | tree deletion checks the owning node's sources | [trash](trash.md) |
| `sessions` | `true` | no `config`/`allows` gate | [architecture.md](architecture.md) |
| `watch` | `true` | no `config`/`allows` gate (SSE is always on) | [architecture.md](architecture.md) |
| `search` | `true` | else title-only filter, no NDJSON `/api/search` | [architecture.md](architecture.md) |
| `list_delta` | `true` | incremental session-list snapshots (`web/list-sync.js`) | [liveness.md](liveness.md#apilive-with-the-scan) |
| `unread_batch` | `true` | batched background unread summaries | [history-pages.md](history-pages.md) |
| `ui_events` | `true` | lightweight list/preference change events (`/api/events`) | [liveness.md](liveness.md#apilive-with-the-scan) |
| `live` | `true` where native process discovery is supported | when false the page skips `/api/live` (“运行状态未知”); when true `/api/live` merges managed observations with native process discovery | [liveness.md](liveness.md), [processes.md](processes.md) |
| `terminal` | true when `SESSIONDOCK_PTYHOST_DIR` opens TerminalService | notice + 3s term-list poll if `live` is false | [terminal-ownership.md](terminal-ownership.md) |
| `terminal_transport` | same as `terminal` | no `config`/`allows` gate | [terminal-ownership.md](terminal-ownership.md) |
| `terminal_backend` | same as `terminal` | no `config`/`allows` gate | [lifecycle-http.md](lifecycle-http.md) |
| `terminal_input` | same as `terminal` | raw HTTP text/key input under the page's terminal lease | [terminal-input.md](terminal-input.md) |
| `terminal_create` | true when lifecycle opens (`SESSIONDOCK_LIFECYCLE_DIR` + launcher) | unhides `#new-session`; notice “受控创建已配置” | [lifecycle-integration.md](lifecycle-integration.md) |
| `terminal_pending` | same as `terminal_create` | no `config`/`allows` gate | [lifecycle-http.md](lifecycle-http.md) |
| `terminal_bind` | same as `terminal_create` | none — `POST /api/term/bind` is API-only; the pending page follows a confirmed binding by itself | [lifecycle-http.md](lifecycle-http.md) |
| `terminal_takeover` | same as `terminal_create` | resume via `resume_sources`, never name-guess | [lifecycle-http.md](lifecycle-http.md) |
| `terminal_complete_dir` | same as `terminal_create` | enables cwd directory suggestions | [lifecycle-http.md](lifecycle-http.md) |
| `session_stop` | node: true when `terminal_create` and `terminal` are both true; Hub: true (each stop names its machine) | stop control for listed managed instances and inline outcome/refusal notice | [lifecycle-http.md](lifecycle-http.md#stopping-a-session) |
| `session_freeze` | true on Linux when `terminal_create` and `terminal` are both true | freeze/resume button; otherwise a gray pause button with a hover reason | [lifecycle-http.md](lifecycle-http.md#freeze-a-diagnostic-scene-linux) |
| `cli_chat_sources` | node list of sources with ordinary CLI chat | controls the choice of conversation or terminal | [view selection](sdk-ui.md#查看启动与停止) |
| `exec_sources` | sources available to the node's job service | one-shot CLI tasks | [exec](session-cli.md#新建及首次派活) |
| `conversation_path_completion` | follows `conversation_send` | resolves paths while typing | [completion](conversation.md#路径补全) |
| `conversation_send` | node: metadata, terminal, lifecycle and file writes configured; Hub forwards to node | server-owned drafts, SEND and CLI echo tracking | [conversation.md](conversation.md) |
| `voice_input` / `voice_providers` | node: `voice_input` is true when `<prefix>/etc/voice.json` (`SESSIONDOCK_VOICE_CONFIG`) or provider API key env vars configure at least one of `openai`, `google`, `openrouter` (`off` disables), with `voice_providers` listing configured providers; Hub: `voice_input` is true and forwards to an online `voice_input`-capable node or uses local config | mounts the composer microphone button, enables configured provider tabs, and stores `voiceModel` under `storage_namespace` | [sdk-ui.md](sdk-ui.md#语音输入) |
| `web_ime` | node and Hub: true when `SESSIONDOCK_IME_URL` or `<prefix>/etc/ime.json` (`SESSIONDOCK_IME_CONFIG`) configures an upstream Pinyin Jiajia `ime-server` (`off` disables) | mounts the composer `拼` IME toggle across CLI, SDK, continue-session, and bug-report composers, proxies `/api/ime/*` and `/api/ime/ws`, and stores `webIme.v1` under `storage_namespace` | [route-ledger.md](route-ledger.md) |
| `codex_sdk` | a configured or derived app-server endpoint and no missing Codex CLI reported by lifecycle | Hub checks the owning node. Unix and Windows use different listener transports | [Codex](codex-sdk.md) |
| `native_sdks` / `native_sdk_unavailable` | per-source availability and configuration errors | use the owning node's current `term/list` capabilities for creation | [SDK](native-sdk.md#配置与页面) |
| `audit` | true when `SESSIONDOCK_AUDIT_DIR` is configured | queues `POST /api/audit/browser`; else no posts | [diagnostics.md](diagnostics.md) |
| `research` / `labdesk_url` | explicit `SESSIONDOCK_LABDESK_URL`, unset disables | hide the research panel and send no external requests when absent; node and Hub inject their own config | [metadata.md](metadata.md) |
| `file_browser` / `filedock_url` | explicit `SESSIONDOCK_FILEDOCK_URL`, unset disables | optional external directory manager; built-in single-file preview/download remain | [files.md](files.md) |
| `bug_report_worker` | configured bug-report service and `SESSIONDOCK_BUG_REPORT_WORKER=true`; default false | capture-only reports hide CLI controls and return no worker; Hub tracks each node | [bug-report.md](bug-report.md) |
| `bug_report` | true when `SESSIONDOCK_BUG_REPORT_DIR`/`REPO`, the audit directory, the terminal transport, the lifecycle service, the metadata store and file writes are all configured | report controls require an explicit true flag (Hub uses per-node flags); `POST /api/bug-report` and the `uid=bug-report` upload answer 501 while false | [bug-report.md](bug-report.md) |
| `metadata` | true when `SESSIONDOCK_STATE_DIR` opens MetadataStore | enables stars and display preferences | [metadata.md](metadata.md) |
| `files` | `true`; paths resolve from the selected session/cwd | opens referenced paths through the file browser | [files.md](files.md) |
| `hub` | `false` on the node, `true` on the Hub | distinguishes local mode from federation | [hub.md](hub.md) |
| `media` | `true` | no `config`/`allows` gate (local tokens still render) | [media.md](media.md) |
| `media_remote` | `true` | browser renders HTTP(S) image references directly | [media.md](media.md) |
| `media_lazy` | `true` | no eager `src`; GET on view + visible error/retry | [media.md](media.md) |
| `media_continuation` | `true` | gallery `.media-more` appends the next batch in place | [media.md](media.md) |
| `history_pages` | `true` | gap button loads `/page` instead of full history | [history-pages.md](history-pages.md) |
| `history_semantics` | `"limited_native"` | no `config`/`allows` gate | [native-input.md](native-input.md) |

## Actions with the session list hidden

When the desktop sidebar is collapsed or mobile detail is open, New session,
Settings and (in standalone App mode) Refresh page move into the session title
bar. Available space determines which icons appear inline and which remain in
its More menu. Expanding the list restores the header controls. New session
keeps its original capability gate; page refresh reloads the page and session
list. Dialog actions share the original controls and preferences.

## Optional services

Node responses keep `hub:false`; the separate Hub server provides federation.

`trash` requires a trash directory. These flags describe available
services; file roots do not restrict where a session can read or run.

HTTP(S) image references are returned with `external:true`; the browser loads
them directly. SessionDock does not fetch or proxy their bytes.
([media.md](media.md#file-references))
