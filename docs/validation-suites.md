# Validation suite directory

For scope, setup and execution see [validation](validation.md). For runner suites, use the script name without
`.py` with `--only`. Run `python3 tests/run_validation.py --list` for default commands
and add `--real-only` to see the opt-in CLI set. For direct runs, check the script's `--help` for required
arguments and use a private output directory for `--screenshots`.
Coverage descriptions record intent. Verify actual results for the revision under review.

[Workspace checks](#workspace-checks) · [Operator-only real CLI](#operator-only-real-cli) · [Direct SSH peer runs](#direct-ssh-peer-runs) · [SDK and native adapters](#sdk-and-native-adapters) · [Codex](#codex) · [Other providers](#other-providers) · [Input and delivery](#input-and-delivery) · [History, search and content](#history-search-and-content) · [Sessions and migration](#sessions-and-migration) · [Terminal and lifecycle](#terminal-and-lifecycle) · [Hub, processes and diagnostics](#hub-processes-and-diagnostics) · [Browser and service integration](#browser-and-service-integration)

[Cross-view cases](#cross-view-and-provider-scenarios) · [Diagnostics](#diagnostics-and-interaction-cases) · [UI operations](#remaining-ui-operation-scenarios) · [Runtime and input](#runtime-and-input-checks) · [Provider cases](#source-specific-checks)

## Suites by area

### Workspace checks

| Suite | Covers | Prerequisites and direct options |
| --- | --- | --- |
| `cargo_build` | Release build of the node and Hub binaries | cargo |
| `cargo_check_windows` | Linux/macOS cross-compile to MSVC with bundled C dependencies; native Windows uses `cargo check`; not a Windows run | cargo, cargo-xwin, LLVM, cached/downloadable CRT/SDK |
| `cargo_clippy` | Workspace lint with all targets and warnings denied | cargo |
| `cargo_fmt` | Format the workspace | cargo |

### Operator-only real CLI

Check [real CLI requirements](validation.md#real-cli) before invoking these scripts.

| Suite | Covers | Prerequisites and direct options |
| --- | --- | --- |
| [agy_cancel_real_browser.py](../tests/agy_cancel_real_browser.py) | Private HOME and loopback synthetic gateway: browser cancellation preserves real Agy PID, live subagent and heartbeat worker beyond the former kill deadline; after tasks finish, same-runtime next turn. Does not prove immediate next-turn readiness while background work remains. | real agy, sdkhost, Chromium |
| [agy_context_real_browser.py](../tests/agy_context_real_browser.py) | Native context estimate, footer, slash refresh without a model turn, same PID/SID and reload; private HOME and loopback synthetic model | binary, Chromium, installed Agy |
| [agy_delete_real_browser.py](../tests/agy_delete_real_browser.py) | Agy native permanent deletion in private HOME with loopback synthetic model; running protection, cancel, four viewport/theme confirmations, no model call during deletion, other SID resumes. | real agy, ptyhost, Chromium |
| [agy_interactions_real_browser.py](../tests/agy_interactions_real_browser.py) | Real Agy private HOME and loopback model: command once/deny/cancel/amend, session/persistent grants and subsequent commands, create file, single/multiple/write-in questions, page navigation; five native slash menus without phantom echo queues. | real agy, ptyhost, Chromium |
| [agy_real_browser.py](../tests/agy_real_browser.py) | Agy with private HOME/XDG and loopback synthetic gateway; checks models/argv, composer, native binding/history, menu guards and stopped-session `--conversation` continuation. No paid model or credentials. The separate title generator may use the second synthetic catalog model. Includes complete report-worker prompt submission and native reply. See [Agy](agy.md) for evidence boundaries. | real agy binary, ptyhost, Chromium |
| [agy_rename_real_browser.py](../tests/agy_rename_real_browser.py) | Explicit real CLI: idle/busy rename with isolated HOME and synthetic loopback model, native title persistence, same runtime | binary, Chromium, installed Agy |
| [agy_steer_real_browser.py](../tests/agy_steer_real_browser.py) | Private HOME and loopback synthetic gateway: mid-turn `Ctrl+Enter` steer and queued `queue_steer` continue inside the same real Agy turn, PID/SID, and explicit `--model` selection, reconciling cleanly with `/api/messages` on reload. | real agy, sdkhost, Chromium |
| [agy_tools_real_browser.py](../tests/agy_tools_real_browser.py) | Real CLI executes two read-only `view_file` calls against temporary text/PNG fixtures through a loopback synthetic gateway. Chromium opens the native history, expands tools and loads the native image; asserts the actual mapped wire model. | real agy binary, Chromium |
| [bug_report_codex_browser_real.py](../tests/bug_report_codex_browser_real.py) | Operator-only real Codex report dialog, native rename and first task confirmation; isolated home, Luna low, unchanged everyday defaults. | Codex CLI, ptyhost, Chromium |
| [codex_provider_migrate_browser_real.py](../tests/codex_provider_migrate_browser_real.py) | Operator-only real native provider refusal, authorized migration, browser resume/reload and pagination offsets; temporary home, Luna low, no inference input | Codex CLI, binary, Chromium · `--codex /path/to/codex` |
| [codex_sdk_provider_routing_browser_real.py](../tests/codex_sdk_provider_routing_browser_real.py) | Two real provider processes, default openai creation, reload and service restart without duplicate processes; private Luna/low sessions, no inference input | Codex CLI, binary, Chromium · `--codex /path/to/codex` |
| [codex_sdk_windows_browser_real.py](../tests/codex_sdk_windows_browser_real.py) | Native Windows provider listeners, two-provider resume, same incarnation after service restart, private token ACL, explicit restart after death, Luna/low create and actual shared TUI arguments; no inference | native Windows binary/CLI, private fixture, SSH forward, Chromium · private Windows worker |
| [grok_unified_sdk_browser_real.py](../tests/grok_unified_sdk_browser_real.py) | With an isolated subscription login, create a Unified SDK session, verify the native model and reply in SQLite and Chromium, then stop, resume the same UID and send again. | Chromium, ptyhost, sdkhost, Grok Unified login |
| [kiro_sdk_real_browser.py](../tests/kiro_sdk_real_browser.py) | Native Kiro model selection, SDK interaction and optional permission checks | [Direct invocation with isolated login](validation.md#real-cli) |
| [native_history_actions_real_browser.py](../tests/native_history_actions_real_browser.py) | Agy/CodeBuddy/Claude native message fork/revert through node/Hub Chromium, cancel/drafts, native boundaries, retries, reload, first-user empty state and preserved workspace; wide/narrow light/dark, private homes, synthetic Agy gateway, no paid calls | binary, Hub binary, Chromium, installed CLIs; explicit real-suite invocation |
| [prompt_claude_real.py](../tests/prompt_claude_real.py) | Real Claude question card, cheapest configuration (`claude-haiku-5-5`, effort low, `--settings` bridge, `--tools AskUserQuestion`): hook file, `prompt` field, SSE `prompt_only`, answer by clicking the card on the real page, cleared once the native answer lands; skips when the Claude CLI or its login is absent. | claude CLI, ptyhost, Chromium · `--browser` |
| [send_codex_startup_browser_real.py](../tests/send_codex_startup_browser_real.py) | Operator-only (`--include-real`): cold-start SEND with real Codex at Luna low, checking native user text and the turn's model/effort. | codex CLI, Chromium |
| [send_grok_browser_real.py](../tests/send_grok_browser_real.py) | Real Grok Unified CLI in a private `GROK_HOME` (copied login, no native `agent-host/models_cache.json`): the new-session picker lists the catalog Grok announces after initialize, `grok-4.7` and low effort are chosen there, one composer SEND, exactly one user message in Chromium, and the native SQLite turn's recorded model/effort and reply; the everyday config is unchanged. Spends real credits. | Chromium, ptyhost, Grok login |

### Direct SSH peer runs

Use [private peer storage](validation.md#ssh-peer-migration). Some scripts also have a local mode.

| Suite | Covers | Prerequisites and direct options |
| --- | --- | --- |
| [session_background_browser.py](../tests/session_background_browser.py) | Durable background moves, close without cancellation, no-browser Hub recovery, source/target mutation fences and explicit cancellation | binary, Hub binary, SSH peer, Chromium · `--peer <SSH-alias>` |
| [session_mixed_bundle_browser.py](../tests/session_mixed_bundle_browser.py) | Opt-in mixed native family moved across private hosts, preserving IDs, goals/realtime/attachments/names, Claude subagents/results, Grok dependencies and nesting; malformed bundle rejection and node/Hub restart. | binaries, Chromium, SSH peer · `--peer <SSH_ALIAS>` |
| [session_receipt_chunks_browser.py](../tests/session_receipt_chunks_browser.py) | Chromium move publication with bounded native receipts and restart recovery | binary, Hub binary, SSH peer, Chromium · `--peer <SSH-alias>` |
| [session_selected_move_browser.py](../tests/session_selected_move_browser.py) | Chromium selected moves across private hosts: default/partial/gray tree selection, native dependency units, fixed IDs, source cleanup, cross-node nesting, same-SID isolation, move-back and restart. | binaries, Chromium, SSH peer · `--peer <SSH_ALIAS>` |
| [session_bundle_browser.py](../tests/session_bundle_browser.py) | Codex, Claude and Grok handoff, retry, retirement and return migration. `--dependencies` adds external file checks. The Codex return checks that a name or target-only tool protects the index row and that an empty row can be replaced. `--multi-rollout-placeholder` repeats these checks for a thread with two rollout generations. | SSH peer · `--peer <SSH_ALIAS>` |
| [session_prefix_browser.py](../tests/session_prefix_browser.py) | Divergent and prefix histories, receiver recovery after concurrent changes, and source retirement. | SSH peer · `--peer <SSH_ALIAS>` |
| [session_large_manifest_browser.py](../tests/session_large_manifest_browser.py) | A manifest with over 64 MiB of native snapshots, target history and native payload. `--progress` also checks rendered progress against work counters. | SSH peer · `--peer <SSH_ALIAS>` |
| [session_transfer_isolation_browser.py](../tests/session_transfer_isolation_browser.py) | Independent transfers during a stall, cancellation, streaming, browser closure and Hub restart. | SSH peer · `--peer <SSH_ALIAS>` |
| [session_transfer_environment_browser.py](../tests/session_transfer_environment_browser.py) | CLI advice and dynamic tool names, stale and unavailable replies, selected-plan reuse and target navigation. | SSH peer · `--peer <SSH_ALIAS>` |

### SDK and native adapters

| Suite | Covers | Prerequisites and direct options |
| --- | --- | --- |
| [native_sdk_footer_browser.py](../tests/native_sdk_footer_browser.py) | Grok/Agy/OpenCode/Claude footer controls with synthetic native responses: model/effort uniqueness and catalog fallback, in-flight selections, shared settings/action overflow, retry details, exact gauges, full usage and drafts; 320/390/1440/1912px light/dark | binary, ptyhost fixture, Chromium |
| [native_sdk_hub_browser.py](../tests/native_sdk_hub_browser.py) | Hub capability/UID routing, create, first SEND, drafts/reload and real approval/question controls; wide/narrow light/dark, no PTY | binary, Hub binary, Chromium |
| [native_sdk_permissions_browser.py](../tests/native_sdk_permissions_browser.py) | Kiro/OpenCode permission-control isolation and native rule save, node/Hub, desktop/mobile and light/dark | binary, Hub binary, sdkhost, Chromium |
| [native_sdk_queue_browser.py](../tests/native_sdk_queue_browser.py) | Durable queue, shared views, cancellation/retry receipts, draft preservation, stop, uncertain delivery and node restart | binary, Chromium |
| [native_sdk_recovery_browser.py](../tests/native_sdk_recovery_browser.py) | Four native SDKs: usage/billing retry/backoff, retained values, close/abort/late read isolation and pending queue controls across new snapshots; wide light/mobile dark | binary, ptyhost fixture, Chromium |
| [native_sdk_rename_browser.py](../tests/native_sdk_rename_browser.py) | Five native SDK rename, dialog/cancel/errors, title persistence/reload, busy runtime, draft race and audit; node/Hub | binary, Chromium |
| [native_sdk_resources_browser.py](../tests/native_sdk_resources_browser.py) | Claude/Grok/Agy external CLI and dedicated SDK owners, descendant PSS through the resources UI, restart before SDK open, exited host/PID reuse. Omit `--with-agent` for polling. | binary, sdkhost, resource-agent, Chromium · `--with-agent` |
| [sdk_attachment_display_browser.py](../tests/sdk_attachment_display_browser.py) | Four native SDKs: actual upload/SEND, image and document links, reload/chat and downloads; wide/narrow light/dark. Codex node/Hub live/history previews are covered by codex_sdk_compose_browser | binary, ptyhost, Chromium |
| [sdk_cli_availability_browser.py](../tests/sdk_cli_availability_browser.py) | Configured SDK fixtures: absent files, wrapper exits 126/127, repaired installations, disabled picker and direct create refusal; history and shell remain usable on node/Hub after restart, desktop/mobile light/dark | server, Hub, ptyhost, Chromium |
| [sdk_create_list_browser.py](../tests/sdk_create_list_browser.py) | Seven providers on node/Hub: empty create, sidebar visibility, reload, first send; Agy zero-time sorting and empty-history warning; CodeBuddy and Droid links and saved selection before native history, desktop/light and mobile/dark. | binary, Chromium |
| [sdk_creation_retention_browser.py](../tests/sdk_creation_retention_browser.py) | New Codex identity, draft and same-request result across node restart before first SEND; native handoff/deletion and durable discard | binary, Chromium |
| [sdk_follow_jump_browser.py](../tests/sdk_follow_jump_browser.py) | Streaming Kiro SDK turn with tool and text bubbles: following page never moves down as tail tools fold, scrolled-up reader stays still, follow space released at turn end | binary, sdkhost, Chromium |
| [sdk_footer_start_browser.py](../tests/sdk_footer_start_browser.py) | Kiro/CodeBuddy explicit SDK start, editor clicks do not start, opposite CLI preference, node/Hub wide/light and narrow/dark. | binary, Hub binary, ptyhost, Chromium |
| [sdk_generalization_browser.py](../tests/sdk_generalization_browser.py) | Native retry/compaction/model notifications, interrupted reopen, result-before-exit, rename/new through private protocol peers | binary, Chromium |
| [sdk_generalization_ui_browser.py](../tests/sdk_generalization_ui_browser.py) | Five-source repeated-text identity, history fork/revert draft restoration, native pre-create model routing, Codex Token details | binary, Chromium |
| [sdk_hosted_recovery_browser.py](../tests/sdk_hosted_recovery_browser.py) | Claude、CodeBuddy、Droid 输入阻塞时读取输出并显式停止，CodeBuddy 重启后处理不确定写入和缺失 EOF 的退出记录 | Linux, binary, sdkhost, Chromium |
| [sdk_loading_browser.py](../tests/sdk_loading_browser.py) | Node/Hub retained Codex: owning-node response releases loading while fleet inventory remains held; two pages and warm switch add no open, initialize, resume, turn recovery or input; desktop/light and mobile/dark. | binary, Hub binary, sdkhost, Chromium |
| [sdk_message_times_browser.py](../tests/sdk_message_times_browser.py) | Seven-source real backend send/stream, sdkhost receipt index, native time preference, late Hub attach/reload and output produced while node offline | binary, Hub binary, sdkhost, Chromium |
| [sdk_mode_browser.py](../tests/sdk_mode_browser.py) | Five-source node/Hub view compatibility with current SDK/CLI ownership; cached selection, reload, unavailable reads and private managed console | binary, Hub, ptyhost, Chromium |
| [sdk_multitab_browser.py](../tests/sdk_multitab_browser.py) | Codex two-tab HTTP/1 cancellation, running-turn preservation, chat watch restoration/stop; replaced Codex/Grok history reads do not publish stale abort errors | binary, Chromium |
| [sdk_overflow_browser.py](../tests/sdk_overflow_browser.py) | SDK overflow hides when empty; controls-only, message-only, reset-only and populated groups; live reset updates, policy clicks, resize, draft retention, light/dark and 100/125% scale | binary, Chromium |
| [sdk_platform_browser.py](../tests/sdk_platform_browser.py) | Production SDK page against private target-native service: resume, sends once, same PID across idle/active restarts, pending permission recovery, interrupt and explicit stop | binary, sdkhost, platform_fixture example, Chromium; optional SSH loopback forward · `--source claude` (repeat for agy/codebuddy/droid/grok/kiro) |
| [sdk_shared_ui_browser.py](../tests/sdk_shared_ui_browser.py) | Shared SDK history/tool expansion, parameters and wrapping survive updates, desktop/mobile Enter rules, SEND focus, edits during admission, queued Markdown, keyboard status details and resize cleanup; 1440px light/390px dark | binary, ptyhost fixture, Chromium |
| [sdk_spawn_browser.py](../tests/sdk_spawn_browser.py) | Direct local SDK caller attribution, create retry/reload, explicit detach, independent browser creation, and an Agy tool dispatching through the operator CLI and Hub with persisted cross-node nesting | binary, sessiondock-hub, ptyhost, Chromium |
| [sdk_ssh_spawn_browser.py](../tests/sdk_ssh_spawn_browser.py) | Cold SSH dispatcher creates Codex/native SDK sessions through two private nodes and Hub; scoped parent in receipt/list, same-SID isolation, dispatcher exit, retries and explicit detach | binary, hub, resource-agent (optional), ptyhost, Chromium · `--with-agent` |
| [sdk_start_stop_browser.py](../tests/sdk_start_stop_browser.py) | Five providers exercise start/stop on node and Hub. All eight SDK sources exercise the operator CLI with private native-protocol peers and Chromium, including submission, queues, approvals, history, and explicit capability refusals. Use `--cli-matrix` to run the CLI paths alone and `--sources` to select providers. | binary, Chromium |
| [sdk_status_disclosure_browser.py](../tests/sdk_status_disclosure_browser.py) | Five SDKs and conversation footers: short statuses cannot open duplicate details; errors/retry reasons retain mouse and keyboard access, live transitions close stale details; 320–1912px light/dark | binary, ptyhost fixture, Chromium |
| [sdk_switch_browser.py](../tests/sdk_switch_browser.py) | Four active Codex/Agy sessions with long histories: rapid clicks during continuous SSE text/new items, retained history DOM/highlighting/formulas, no hidden composer measurements, preview/editor/focus/draft, late ownership replies, shared fleet refresh, ordinary input resizing; desktop/light and mobile/dark. | binary, Hub binary, sdkhost, Chromium |
| [sdk_turns_browser.py](../tests/sdk_turns_browser.py) | Eight SDKs: global/per-turn process folding, retained history nodes through snapshots/completion, streaming tool state and reload; node/Hub, wide/light and narrow/dark | binary, Hub, Chromium |
| [sdk_view_availability_browser.py](../tests/sdk_view_availability_browser.py) | Seven SDK view entries survive failed Hub capability reads; explicit disable and recovery, switching/reselecting with drafts, no runtime writes, desktop/light and mobile/dark | server, Hub, Chromium |
| [sdk_writers_browser.py](../tests/sdk_writers_browser.py) | Portable SDK resume admission, own descendants, reused parent PID, exact file holders, unrelated SID and bare Claude cwd; optional private native snapshot replay | binary, sdkhost, Chromium |
| [sdkhost_harness_browser.py](../tests/sdkhost_harness_browser.py) | Codex hosted listener/WebSocket, offline output and approval recovery without reinitialization/replay; OpenCode in-flight API result and native approval across service restart; six stdio sources hosted without configured state | binary, sdkhost, fake SDKs, Chromium |
| [sdkhost_platform_browser.py](../tests/sdkhost_platform_browser.py) | Native Linux/macOS/Windows host/client: detached lifetime, same PID attach, three streams, receipts, EOF, offsets, long private paths, Unicode/environment, descendant stop, active compression, cross-segment seeks and offline byte identity | sdkhost, platform_fixture example, Chromium; optional SSH driver |

### Codex

| Suite | Covers | Prerequisites and direct options |
| --- | --- | --- |
| [codex_activity_browser.py](../tests/codex_activity_browser.py) | Node/Hub Chromium opens an older running thread whose resume writes settings; checks unchanged order, child activity, genuine replies, partial lines, rewrites, replacement, truncation, search/detail and cold restart beyond metadata windows. | binary, Chromium |
| [codex_empty_rewind_browser.py](../tests/codex_empty_rewind_browser.py) | Synthetic TUI double Esc/Enter before the first prompt: zero-ordinal rollouts with absent/null history_base, empty history, repeated reset, same socket/guard, reload and input; node/Hub, desktop/mobile, light/dark screenshots. | binary, hub, ptyhost, Chromium |
| [codex_exec_nest_browser.py](../tests/codex_exec_nest_browser.py) | Six detached Codex exec children; background discovery, browser open/detach/attach, resume isolation and restart/exit persistence | binary, Chromium |
| [codex_names_browser.py](../tests/codex_names_browser.py) | Codex names: file-order/unicode, fork/agent titles, search, desktop/mobile Chromium SSE | binary, Chromium |
| [codex_network_stall_browser.py](../tests/codex_network_stall_browser.py) | Node/wide/light and Hub/narrow/dark: 30 s offline, 2 s latency at 16 KiB/s, 30 s real TCP response pause then 120 tools/2400 deltas, five connection resets; actual clicks/typing, timer/long-frame metrics, complete output and no duplicate SEND | binary, Hub binary, Chromium; serial |
| [codex_sdk_actions_browser.py](../tests/codex_sdk_actions_browser.py) | Native fork/revert/compact/review, turn pagination, slash commands and errors, desktop/mobile light/dark | binary, Chromium |
| [codex_sdk_background_browser.py](../tests/codex_sdk_background_browser.py) | Codex ready/background status, local and remote work, completion, draft editing and details across node/Hub and desktop/mobile themes | binary, Hub binary, Chromium |
| [codex_sdk_browser.py](../tests/codex_sdk_browser.py) | Codex SDK view through a scripted app-server: history bubbles, model/effort override, streaming, approval across reload, user-input answer, steer, interrupt ([contract](codex-sdk.md)) | binary, Chromium |
| [codex_sdk_bubbles_browser.py](../tests/codex_sdk_bubbles_browser.py) | Type-based previews, full assistant prose, disclosure clicks during streaming and state across deltas; wide/narrow, light/dark | binary, Chromium |
| [codex_sdk_cancel_recovery_browser.py](../tests/codex_sdk_cancel_recovery_browser.py) | Lost submit/cancel replies, cancelled receipt recovery, retained draft text/files/quotes, reload and explicit resend; wide/narrow light/dark | binary, Chromium |
| [codex_sdk_capacity_browser.py](../tests/codex_sdk_capacity_browser.py) | Capacity failure continuation, real 15/30/60-second backoff, native-only error, reload/closed pages, stop and new input; node/Hub, desktop/mobile light/dark. | binary, hub, Chromium |
| [codex_sdk_checkpoint_browser.py](../tests/codex_sdk_checkpoint_browser.py) | Legacy channel ledger recovery, 500 reads with no durable writes/output, 12,000 streamed deltas, 10 MiB split frame, concurrent large requests/replies, query reconnect isolation, active compression, stable host/RPC identities; optional `--sdkhost` tests an older host and `--sustained` covers overlapping queries beyond 120 seconds | binary, sdkhost, Chromium, Linux inotify |
| [codex_sdk_child_observation_browser.py](../tests/codex_sdk_child_observation_browser.py) | Node/Hub show native child history progress and a second page observes an attached child's tool progress. Observation leaves the owner and idle siblings unopened. | binary, hub, sdkhost, Chromium |
| [codex_sdk_compaction_browser.py](../tests/codex_sdk_compaction_browser.py) | Pre-input compaction, native consumption confirmation, interrupt/retry, reload and node restart preserve unconfirmed input; desktop/mobile light/dark | binary, Chromium |
| [codex_sdk_compose_browser.py](../tests/codex_sdk_compose_browser.py) | SDK draft and staged image/file recovery through node/Hub, paste/drop/select, remove and failed SEND retention | binary, Hub binary, Chromium |
| [codex_sdk_controls_browser.py](../tests/codex_sdk_controls_browser.py) | Flat action menu, native mode/permissions, separate goal controls, shell output, failure retention and reconnect, desktop/mobile light/dark | binary, Chromium |
| [codex_sdk_create_browser.py](../tests/codex_sdk_create_browser.py) | Node/Hub SDK default, Create retry, browser reload before native persistence, first SEND and approval; desktop/mobile light/dark | binary, Hub binary, Chromium |
| [codex_sdk_errors_browser.py](../tests/codex_sdk_errors_browser.py) | Recoverable retry, resumed progress, successful completion, terminal errors and snapshot recovery; wide/narrow light/dark | binary, Chromium |
| [codex_sdk_goal_browser.py](../tests/codex_sdk_goal_browser.py) | Goal panel and commands: create/edit/pause/resume/clear, budgets, errors, busy turns, draft races, external updates, node/Hub and desktop/mobile light/dark | binary, Chromium |
| [codex_sdk_history_gap_browser.py](../tests/codex_sdk_history_gap_browser.py) | Full active replay crossing a real history gap: native item identity, repeated text, live updates, paging/checkpoint and reload on node/Hub, wide/dark and narrow/light | binary, Hub, Chromium |
| [codex_sdk_history_pages_browser.py](../tests/codex_sdk_history_pages_browser.py) | SDK/conversation head/tail entry, front/all/back controls, ordered 200-event batches, anchor preservation, SSE races, direction-specific retry, detach guards and completion; node/Hub desktop/mobile light/dark | binary, Chromium |
| [codex_sdk_history_recovery_browser.py](../tests/codex_sdk_history_recovery_browser.py) | Full active-turn replies after cold attach, detached work and bridge reconnect; native turn boundary after compaction, duplicate prompts, passive short status; desktop/mobile light/dark | binary, Chromium |
| [codex_sdk_interrupted_browser.py](../tests/codex_sdk_interrupted_browser.py) | Interrupted native RPC and snapshot reload, new/completed turns, native abort and missing-ending CLI fallback; node/Hub wide/narrow light/dark | binary, Hub binary, Chromium · `--screenshots target/sdk-interrupted` |
| [codex_sdk_late_create_browser.py](../tests/codex_sdk_late_create_browser.py) | Late create reply after RPC timeout and node restart, original caller nesting, same-request identity, first SEND, native dependency migration tree and explicit detach | binary, Chromium, C compiler |
| [codex_sdk_layout_browser.py](../tests/codex_sdk_layout_browser.py) | Single-row priority overflow at 14 widths from 320–1440px, 100/125% scale, light/dark; expanded actions/permissions, actual selector values, long labels, drafts and sidebar resizing | binary, Chromium |
| [codex_sdk_message_actions_browser.py](../tests/codex_sdk_message_actions_browser.py) | Message header dates/raw copy, direct revert/cancel and fork before selected native turn, source preservation, restored drafts/reload; node/Hub desktop/mobile light/dark | binary, Hub binary, Chromium |
| [codex_sdk_protocol_browser.py](../tests/codex_sdk_protocol_browser.py) | Native child-tool results, MCP invalid/valid JSON submission and sparse quota updates; wide/narrow light/dark | binary, Chromium |
| [codex_sdk_provider_browser.py](../tests/codex_sdk_provider_browser.py) | Native provider process routing despite changed daemon default; node/Hub open, send and reload without replay; explicit endpoints remain operator-managed | binary, Chromium |
| [codex_sdk_questions_browser.py](../tests/codex_sdk_questions_browser.py) | Async questions: live/native history, reload, radio/free text, failed-submit retry, active steer/idle start and draft preservation; wide/narrow light/dark | binary, Chromium |
| [codex_sdk_queue_browser.py](../tests/codex_sdk_queue_browser.py) | Default FIFO, cancel/explicit steer/retry, already-running TUI turn recovery, lost HTTP acknowledgment, draft reload, daemon/node restart; node/Hub desktop/mobile light/dark | binary, Hub binary, Chromium |
| [codex_sdk_recovery_browser.py](../tests/codex_sdk_recovery_browser.py) | Writer-lock rejection, private CLI stop, automatic SDK reopen, selected-button retry, retained history/draft and explicit SEND; desktop/mobile light/dark | binary, ptyhost, Chromium |
| [codex_sdk_rename_browser.py](../tests/codex_sdk_rename_browser.py) | Native SDK rename, dialog/cancellation/errors, busy turn, draft race, titles/reload and pending threads, node/Hub and desktop/mobile light/dark | binary, Chromium |
| [codex_sdk_retention_browser.py](../tests/codex_sdk_retention_browser.py) | Quiet page-close retention, detached reconnect and service restart without replay, explicit stop and loaded-only recovery | binary, Chromium, C compiler |
| [codex_sdk_stalled_browser.py](../tests/codex_sdk_stalled_browser.py) | Silent open socket, cancelled interrupt request, deadline reconnect, fresh idle snapshot, draft retention and explicit continuation without replay | binary, Chromium, C compiler |
| [codex_sdk_status_browser.py](../tests/codex_sdk_status_browser.py) | Node/Hub SDK blue markers, external CLI green, reload and disconnect/reconnect; desktop/mobile light/dark | binary, Hub binary, Chromium |
| [codex_sdk_stop_browser.py](../tests/codex_sdk_stop_browser.py) | Middle-message fork excludes later turns; parent PTY and exact SDK thread stop independently of its branch on a shared daemon; node/Hub desktop/mobile | binary, Hub binary, ptyhost, Chromium |
| [codex_sdk_streaming_browser.py](../tests/codex_sdk_streaming_browser.py) | Dense hidden reasoning and visible text/plan/summary/tool SSE bursts; typing and saving drafts while native history advances over a 300-tool live turn, stable tool nodes, completion ordering and stop; wide/light and narrow/dark | binary, Chromium |
| [codex_sdk_subagent_browser.py](../tests/codex_sdk_subagent_browser.py) | SDK child and nested views through node/Hub: history, live message/tool output, approval/question replies, send/steer/stop, exact selected-thread isolation, root/child view preferences, reload/reconnect; desktop/mobile, light/dark | binary, hub, Chromium |
| [codex_sdk_terminal_browser.py](../tests/codex_sdk_terminal_browser.py) | SDK → PTY attaches to the same daemon without replacement; SDK remains usable, independent CLI still asks for confirmation | binary, ptyhost, Chromium |
| [codex_sdk_websocket_browser.py](../tests/codex_sdk_websocket_browser.py) | Authenticated loopback WebSocket, auth failure/recovery, bridge reconnect, service restart without replay, and TUI sharing the same endpoint/token | binary, ptyhost, Chromium |

### Other providers

| Suite | Covers | Prerequisites and direct options |
| --- | --- | --- |
| [agy_browser.py](../tests/agy_browser.py) | Legacy Agy pending launch, effort argv, terminal typing, reconnect, discard, unavailable CLI, 390 px and themes; fake CLI only, not native resume evidence. | binary, ptyhost, Chromium |
| [agy_clients_browser.py](../tests/agy_clients_browser.py) | Private fake CLI and manifest: local/Hub model TSV, default and explicit effort argv, version/update success and failure, closed stdin, missing CLI and offline-node gates. | binary, hub, ptyhost, Chromium |
| [agy_delete_browser.py](../tests/agy_delete_browser.py) | Node and Hub native-delete adapter with synthetic CLI: cancel, single/batch, duplicate, same-title identity, wrong selected SID, native failure and worker cleanup. | binary, hub, ptyhost, Chromium |
| [agy_effort_browser.py](../tests/agy_effort_browser.py) | Agy grouped model/effort choices, exact native variant IDs, base/default and plain flags, legacy conflicts, active-turn settings and reload; wide/narrow light/dark | binary, ptyhost fixture, Chromium |
| [agy_historical_error_browser.py](../tests/agy_historical_error_browser.py) | Historical error receipt evidence, genuine current errors, persistent runtime and restart replay without resend | binary, Chromium |
| [agy_history_browser.py](../tests/agy_history_browser.py) | Native-schema synthetic catalog/transcript seeds: Chromium list, search, pagination, append, old-row rewrite, rewind, atomic DB replacement, restart, missing/restored transcript with retained history notice, catalog-row removal, image/raw-tool/error rendering, and delete-confirm cancellation/missing-launcher and mixed-group transfer refusal; native bytes/mtime preserved. Append continuation also covers empty-input turns, skipped-line/kind counts, tool order, same-inode rewrite plus append, and media URI replacement. `--ast-cache-mb 0` or `--view-cache-mb 0` exercises full-parse fallback. Schema fixtures do not establish real CLI media/tool output. | binary, Chromium |
| [agy_message_presentation_browser.py](../tests/agy_message_presentation_browser.py) | Agy summaries/read ranges, compact model notices, raw parameters/headers, height-clipped text and file diffs, compaction details, command exit headers versus ordinary output, error-only records, live append and 1280/675/390 px light/dark screenshots; synthetic records only. | binary, Chromium |
| [agy_model_browser.py](../tests/agy_model_browser.py) | Native model evidence in Agy header/list/footer, init/default, live updates, reload/service recovery, catalog failure and explicit selection; wide/narrow light/dark | binary, ptyhost fixture, Chromium |
| [agy_sdk_browser.py](../tests/agy_sdk_browser.py) | Native headless create/resume, FIFO, stream/tool/error, dedup, stop, drafts/reload and external writer refusal; wide/narrow light/dark | binary, Chromium |
| [agy_transcript_home_browser.py](../tests/agy_transcript_home_browser.py) | Explicit alternate full-transcript directory: history/search, live append/rewrite, CLI priority, missing/restored bodies, restart/source switch; native database identity remains in CLI home. Synthetic stores only. | binary, Chromium |
| [agy_usage_browser.py](../tests/agy_usage_browser.py) | Agy inline tokens/quota/context; native context polling, compaction, missing/error/identity states, /context, reload and Hub busy updates; 1280/390/320px light/dark | binary, ptyhost fixture, Chromium |
| [claude_continuation_browser.py](../tests/claude_continuation_browser.py) | Native continued-in with a saved attachment to the origin: compact hidden-child catalog, live selected-view follow, same PTY socket/instance, terminal input, old-SID links and reload; node/Hub, desktop/mobile, light/dark screenshots. | binary, hub, ptyhost, Chromium |
| [claude_explicit_rewind_browser.py](../tests/claude_explicit_rewind_browser.py) | Explicit native rewind boundaries retract interrupted branches over SSE, reload and search; delayed markers, empty/nonempty leaves and later ordinary Esc siblings. Optional `--screenshots DIR` captures wide/narrow light/dark states. | binary, Chromium |
| [claude_sdk_browser.py](../tests/claude_sdk_browser.py) | Native stream-json send/stop, tools/errors, approvals/questions, reconnect, idempotency, lazy create and independent writer refusal; wide/narrow light/dark | binary, Chromium |
| [codebuddy_cli_browser.py](../tests/codebuddy_cli_browser.py) | CodeBuddy CLI terminal without a chat view, native `--resume`/`--session-id` argv, picker model catalog from `--help`, effort, CLI start mode and the 390 px source picker | binary, ptyhost, Chromium |
| [codebuddy_sdk_browser.py](../tests/codebuddy_sdk_browser.py) | CodeBuddy read-model listing and history, resume replay suppression, immediate model/effort/permission settings, send/dedupe/history-live alignment, stop, approval allow/deny and question answers, account token never leaves the node, create naming, unsupported controls, same-SID writer conflict, restart re-attach | binary, sdkhost, Chromium |
| [grok_metadata_browser.py](../tests/grok_metadata_browser.py) | Grok summary/UID/title/cwd/model, cursor, corruption/recovery over HTTP, desktop/mobile Chromium SSE | binary, Chromium |
| [grok_sdk_browser.py](../tests/grok_sdk_browser.py) | Native ACP create/resume, streamed tools, exact approvals, dedup, serial input, interrupt, reconnect and external writer refusal | binary, Chromium |
| [grok_sdk_lifecycle_browser.py](../tests/grok_sdk_lifecycle_browser.py) | Explicit interjection receipts, quiet-runtime retention, active/approval/background survival and same-instance reopen | binary, Chromium, C compiler (Linux clock fixture) |
| [grok_send_echo_browser.py](../tests/grok_send_echo_browser.py) | Grok composer SEND on a 390 px page: the queued bubble survives a reload (server CLI state), a timestamp-less `chat_history.jsonl` user line retires it, and an older identical line does not (BUG-20260927-211850-1fa082). | Chromium, ptyhost |
| [kiro_autopilot_browser.py](../tests/kiro_autopilot_browser.py) | Node and Hub SDK/CLI default YOLO, explicit opt-out, manual settings across refresh/restart, stop/start reset and native refusal or missing capability | binary, Hub binary, ptyhost, sdkhost, Chromium |
| [kiro_catalog_browser.py](../tests/kiro_catalog_browser.py) | Same SID isolated by account, legacy UID and node-qualified aliases, scoped create receipts, deletion tombstones across restart | binary, Hub binary, sdkhost, Chromium |
| [kiro_cli_browser.py](../tests/kiro_cli_browser.py) | CLI PTY new/resume, shared SID, managed mode exclusion, stop-to-switch and old create retry preserving a later SDK instance | binary, ptyhost, sdkhost, Chromium |
| [kiro_delta_browser.py](../tests/kiro_delta_browser.py) | Node/Hub actual SSE bytes with a >1 MB current-turn tool result; Unicode append/correction, window removal, lost-frame recovery, reload and old/new client compatibility without replaying input | binary, sdkhost, Chromium |
| [kiro_effort_browser.py](../tests/kiro_effort_browser.py) | Native effort capability; missing choices and hasEffort:false, stale draft after model switch, valid supported choices and refreshed view | binary, sdkhost, Chromium |
| [kiro_effort_meta_browser.py](../tests/kiro_effort_meta_browser.py) | Per-model effort schema (`_meta.kiro.effortLevels`, no standalone option); live footer and new-session picker surface effort, hasEffort:false stays empty, new-session picker reuses live configOptions | binary, sdkhost, Chromium |
| [kiro_external_browser.py](../tests/kiro_external_browser.py) | External V3 native history and tools, live ACP ownership without control, node/Hub read-only UI, appended history, exit and PID reuse | binary, Hub binary, Chromium |
| [kiro_fork_browser.py](../tests/kiro_fork_browser.py) | Node/Hub user-message menus in projected history/live snapshots, native message ID and inclusive-turn fork, automatic load, preserved source, retry identity, reload, capability gating and native invalid-position errors; wide/narrow light/dark | binary, Hub binary, sdkhost, Chromium |
| [kiro_hub_browser.py](../tests/kiro_hub_browser.py) | Kiro SDK/CLI controls through a real private node and Hub; mode switching and per-node capability gating | binary, Hub binary, ptyhost, sdkhost, Chromium |
| [kiro_idle_browser.py](../tests/kiro_idle_browser.py) | Accelerated quiet time with an open or closed page, completed prompt with a live background worker, same-instance reopen without replay, explicit stop | binary, sdkhost, Chromium, C compiler |
| [kiro_model_retry_browser.py](../tests/kiro_model_retry_browser.py) | Kiro InvalidModelError and native TRANSIENT connection errors, 15/30/60-second backoff, continuation without original input replay, reload/closed pages, stop and late error, new input and settings; node/Hub, wide/mobile light/dark. | binary, hub, Chromium · `--hub-binary target/debug/sessiondock-hub`; repeat with `--transient` |
| [kiro_prompt_error_browser.py](../tests/kiro_prompt_error_browser.py) | Native upstream connection error remains failed with original RPC data; partial work, draft, refresh and legacy checkpoint recovery without replay; node/Hub, wide/narrow light/dark | binary, Hub binary, sdkhost, Chromium |
| [kiro_recovery_browser.py](../tests/kiro_recovery_browser.py) | Hosted ACP restart, original PID/RPC/input/approval identity, delayed cancel FIFO, stale replies, empty permissions and final response at EOF | binary, sdkhost, Chromium |
| [kiro_replay_browser.py](../tests/kiro_replay_browser.py) | Large 94-child ACP replay through Hub, complete durable projection and refresh without repeated load | binary, Hub binary, sdkhost, Chromium |
| [kiro_resources_browser.py](../tests/kiro_resources_browser.py) | Kiro SDK owner and descendants, resource view/PSS, existing host recovery after service restart without opening SDK, and exited PID reuse. Omit `--with-agent` for polling attribution. | binary, sdkhost, resource-agent, Chromium · `--with-agent` |
| [kiro_sdk_browser.py](../tests/kiro_sdk_browser.py) | Official ACP catalog, cached history and explicit load, stream/approval/question, advertised settings/actions, fork, cancel, permanent-delete confirmation | binary, sdkhost, Chromium |
| [kiro_session_runtime_browser.py](../tests/kiro_session_runtime_browser.py) | GET /api/session/runtime returns per-uid run-status (sdk/tmux/running/external) without a fleet scan; session switch decides mode from it, not a forced /api/live + /api/term/list | binary, sdkhost, Chromium |
| [kiro_snapshot_window_browser.py](../tests/kiro_snapshot_window_browser.py) | Open response carries no items/subtasks; SSE snapshot windows items to recent user-turn tail while history fills from /api/messages; live/history seam stays gap-free | binary, sdkhost, Chromium |
| [kiro_spawn_browser.py](../tests/kiro_spawn_browser.py) | First headless/internal ACP and independent ACP ownership across two nodes/Hub; sidebar navigation, old-session resume, stale/ambiguous logs, explicit detach and restart persistence | binary, Hub binary, ptyhost, optional resource-agent, Chromium · `--with-agent` |
| [kiro_startup_browser.py](../tests/kiro_startup_browser.py) | Large replay completeness and latency, durable reopen, slow native open and fresh catalog through Hub, responsive SDK during model lookup | binary, Hub binary, sdkhost, Chromium |
| [kiro_subagents_browser.py](../tests/kiro_subagents_browser.py) | Parallel subtask identity, isolated history and list state, restart and legacy projection upgrade without native resend | binary, sdkhost, Chromium |
| [opencode_browser.py](../tests/opencode_browser.py) | Fake OpenCode CLI and SQLite store through list, search, create, send, stop, resume, report and delete in Chromium. | binary, Chromium |
| [opencode_mirror_browser.py](../tests/opencode_mirror_browser.py) | Chromium: idle database queries skipped, WAL updates, streaming settlement, replacement, restart and deletion. | binary, Chromium |
| [opencode_sdk_browser.py](../tests/opencode_sdk_browser.py) | Native v2 API, tail-page streaming/tools/errors, approvals/questions, create/model, dedup, stop/reconnect and standalone refusal | binary, ptyhost, Chromium |
| [opencode_spawn_browser.py](../tests/opencode_spawn_browser.py) | An `opencode run` started from a Claude tool shell nests under that Claude; subagent child, older session and an ambiguous directory stay roots; synthetic process tree and OpenCode database. | binary, Chromium |

### Input and delivery

| Suite | Covers | Prerequisites and direct options |
| --- | --- | --- |
| [attachment_resume_browser.py](../tests/attachment_resume_browser.py) | Node and Hub file selection: lost chunk ACK, truncated request, durable restart, stalled reply, cancel/manual resume, exact final file and SEND publication | binary, hub, Chromium |
| [composer_editor_browser.py](../tests/composer_editor_browser.py) | Desktop and narrow composer: typing, Shift+Enter/mobile Enter, simulated IME key guard, native input-history selection and dismissal, attachment chooser/reference replacing a selection, and textarea growth/cap/shrink. | Chromium, fake CLI, ptyhost |
| [composer_takeover_browser.py](../tests/composer_takeover_browser.py) | Node/Hub, SDK/CLI takeover confirmation and cancellation, failed/uncertain stop, real private process termination, unrelated SID survival and draft retention. | binary, Hub binary, ptyhost, Linux, Chromium |
| [conversation_composer_visibility_browser.py](../tests/conversation_composer_visibility_browser.py) | Composer/footer visibility, chat/terminal switching and retained drafts; desktop/mobile light/dark | binary, Chromium |
| [conversation_performance_browser.py](../tests/conversation_performance_browser.py) | Header fold/expand preserves process nodes; lazy 180-tool group, live append and yielding regex search. | binary, Chromium |
| [conversation_scroll_browser.py](../tests/conversation_scroll_browser.py) | Six SDK sources and supported CLI conversation views: initial bottom, reading during updates, resumed follow, resize and reload; node/Hub, wide/light and narrow/dark | binary, Chromium |
| [conversation_status_browser.py](../tests/conversation_status_browser.py) | Conversation footer status and cached usage through page interactions; desktop/mobile light/dark | binary, Chromium |
| [draft_rotation_browser.py](../tests/draft_rotation_browser.py) | Codex native rollout rotation through the same terminal: populated and empty drafts recover from a lower server revision, save and SEND once with native echo; direct node and Hub, wide/light and narrow/dark screenshots. | Chromium, ptyhost, Hub, fake Codex |
| [draft_sync_browser.py](../tests/draft_sync_browser.py) | Two pages on one draft: a second page opens the saved text with the server revision and no error, a refused save rebases and the editing page wins (no revision dead end), an idle page follows both ways, including from the pushed `drafts` event with its input CHECK blocked, an attachment staged on one page is sent from the other, that SEND empties the first page, an image staged on one page previews on the other from the staged bytes, and a console command sent from the composer clears the server draft. | Chromium, ptyhost |
| [question_browser.py](../tests/question_browser.py) | Claude question cards answered from a 390 px page against the fake Claude menu (Claude Code 2.1.283 navigation: Up wraps, Down stops on "Chat about this", the text row eats digits and Left/Right): a two-question form from the default and from parked cursors and a single question from the text row each select exactly the clicked options; a fork's `agent_id` PreToolUse shows no card; cards written by the real `claude-hook`. | Chromium, ptyhost |
| [send_browser.py](../tests/send_browser.py) | Claude reliable send through the real legacy composer against the fake Claude CLI (desktop + 390 px); busy sends show as queued bubbles from the server CLI state (`check` returns `cli.queued`) until their native echo; a second page's send and composer Esc refused with the owner while the console is held, the 390 px Esc written with no console open; attachments staged on selection, surviving a reload, failed staging with retry, discard of removed staging, publication on SEND; a six-file paste confirm dismissed then accepted, five files unasked. | Chromium, ptyhost |
| [send_claude_returned_browser.py](../tests/send_claude_returned_browser.py) | Fake Claude SEND → enqueue → popAll/popOne; returned state, dismiss/reload, native echo, old receipts beyond history window, wide/narrow light/dark screenshots | Chromium, ptyhost |
| [send_claude_tabs_browser.py](../tests/send_claude_tabs_browser.py) | Claude tab-to-four-space native echo, repeated SEND, whitespace/time/role/session boundaries and old receipt recovery after restart beyond the history window | Chromium, ptyhost |
| [send_codex_attachments_browser.py](../tests/send_codex_attachments_browser.py) | Codex composer sends text plus two PNG attachments while an unrelated transfer stalls, then text plus a `.txt`, against the fake Codex CLI; each batch is published to the session cwd and submitted with Enter. | Chromium, ptyhost |
| [send_native_codex_browser.py](../tests/send_native_codex_browser.py) | Conversation SEND against a resumed native Codex session with a private fake CLI. | binary, Chromium |
| [ime_browser.py](../tests/ime_browser.py) | Web IME composition, candidates, cursor context and hotwords on node and Hub, with a local fake upstream | binary, Chromium, ptyhost |
| [send_echo_browser.py](../tests/send_echo_browser.py) | Native echo during an in-flight CLI observation settles SEND and updates history | binary, Chromium, ptyhost |
| [send_readiness_browser.py](../tests/send_readiness_browser.py) | Grok login/unknown SEND refusal, recovery, post-paste recheck, and no auto-retry of an unknown write (fake CLI, desktop + 390 px). | Chromium, ptyhost |
| [send_suggestion_browser.py](../tests/send_suggestion_browser.py) | Claude dim suggestion matching the submitted text settles without the three-second timeout; unchanged ghost text cannot confirm a delayed paste. | Chromium, ptyhost |

### History, search and content

| Suite | Covers | Prerequisites and direct options |
| --- | --- | --- |
| [files_browser.py](../tests/files_browser.py) | Conversation references and the title bar directory open FileDock with the exact node/path (the directory is plain text without FileDock); missing-reference errors and direct directory entry, desktop/mobile. | binary, Chromium |
| [history_browser.py](../tests/history_browser.py) | Advanced native history in legacy UI: branches, agents, parent-chain, SSE reset | binary, Chromium |
| [history_collector_browser.py](../tests/history_collector_browser.py) | Chromium cold history clicks while three liveness reads consume a synthetic 100,000-connection collector report; latency and peak RSS budgets, complete coordinator evidence retained. `--agent-binary target/release/resource-agent` loads 350,000 expired SQLite records, checks bounded recovery, live/recent and supersession retention, durable cleanup/restart, request thread failure and health latency. `--report-only` records the old baseline. | binary, Chromium, Linux /proc |
| [history_gap_labels_browser.py](../tests/history_gap_labels_browser.py) | Eight providers' SDK/chat vertical borderless arrow controls, total remaining count, both directions/all clicks and completion; node/Hub, desktop/mobile, light/dark | binary, Chromium |
| [history_loading_browser.py](../tests/history_loading_browser.py) | Delayed opening, inline failure/retry, cached reopen and paged rendering without global progress; explicit full-history progress retained; desktop/report/phone widths, light/dark | binary, Chromium |
| [history_pages_browser.py](../tests/history_pages_browser.py) | Bounded pages, oversized single-event backward page, SSE/render races, cancelled preparation preserves selected view/DOM, explicit 404/409/410 recovery | binary, Chromium |
| [history_pages_resume_browser.py](../tests/history_pages_resume_browser.py) | Lost grants across real server processes; alternating forward/backward batches, final short page, live appends, exact subagent scope and changed-checkpoint rejection | binary, Chromium |
| [presentation_browser.py](../tests/presentation_browser.py) | History presentation spans and resume through node and Hub using a private CLI | binary, Chromium |
| [history_queue_browser.py](../tests/history_queue_browser.py) | Chromium history selection with persisted queues: unrelated opens avoid terminal probes; native/alias queues recover, pending sends survive, unknown echo candidates still resolve identity; native bytes preserved. | binary, Chromium |
| [media_browser.py](../tests/media_browser.py) | Embedded PNG/JPEG HTTP + Chromium decode; tool images; no remote fetch | binary, Chromium |
| [media_continuation_browser.py](../tests/media_continuation_browser.py) | Multi-image continuation preserves raw message/descriptor and existing DOM identity; live cursor untouched; 409 after rewrite | binary, Chromium |
| [media_files_browser.py](../tests/media_files_browser.py) | Disk images with configured or default path handling; replacement 409; native bytes unchanged | binary, Chromium |
| [media_formats_browser.py](../tests/media_formats_browser.py) | GIF/WebP/AVIF/BMP Chromium decode across providers and tool results | binary, Chromium |
| [media_lazy_browser.py](../tests/media_lazy_browser.py) | Offscreen zero GET; scroll decode; visible diagnostics; concurrent GET completion; inline fold/unfold cleanup and actual retry; 404/409 reload | binary, Chromium |
| [message_headers_browser.py](../tests/message_headers_browser.py) | Seven sources, SDK/conversation/history/live, external icon headers, history/replay timestamp retention, complete Markdown copy and clipboard failure/retry; node/Hub wide/narrow light/dark | binary, Hub binary, Chromium |
| [message_input_performance_browser.py](../tests/message_input_performance_browser.py) | Seven SDKs, node/Hub and wide/light/narrow/dark views with 4000 loaded messages: real typing, quote editing/removal, persisted drafts and history folding. Chromium style-recalculation element counts catch history-wide invalidation without timing thresholds. | node + Hub binaries, Chromium |
| [native_envelopes.py](../tests/native_envelopes.py) | Stringified Codex tool images and nested replay; HTTP + Chromium | binary, Chromium · `--browser` |
| [native_model_browser.py](../tests/native_model_browser.py) | Claude historical/live/unknown model, Grok currentModelId/config, Codex settings and OpenCode provider/model; header/list/footer, catalog failure, reconnect, no implicit override; wide/narrow light/dark | binary, Chromium |
| [native_spans.py](../tests/native_spans.py) | Native image spans, MIME/data-URL aliases and first-match field aliases | binary, Chromium · `--browser` |
| [native_tags_browser.py](../tests/native_tags_browser.py) | Audited native tag families in Chromium; each positive case has a literal or malformed control, and image delimiters are not file-read authority | binary, Chromium |
| [rich_tools_browser.py](../tests/rich_tools_browser.py) | Rich tool cards/split view in Chromium; oversize warning; recorded commands never executed | binary, Chromium |
| [search_browser.py](../tests/search_browser.py) | NDJSON search, flags, regex errors and recovery, and opening results at an older match across bounded history pages on node/Hub. `--screenshots DIR` captures wide/light and narrow/dark. | node and Hub binaries, Chromium |
| [search_cold_browser.py](../tests/search_cold_browser.py) | Tool-heavy synthetic native history: cold/hot semantic search equality, tool output excluded, append freshness, subsequent history open/checkpoint and native bytes preserved; reports timings. | binary, Chromium |
| [search_highlight_browser.py](../tests/search_highlight_browser.py) | Eight SDKs and supported ordinary chat views: opening results at a folded match, history/live keyword marks, literal/regex options, active-pane navigation, disclosures, expansion budget and query clearing; wide/light and narrow/dark | binary, Chromium; Hub with `--hub` · `--hub` |
| [search_no_fold_browser.py](../tests/search_no_fold_browser.py) | Desktop/mobile search starts expanded, supports independent date/project and child folds, preserves them on refresh, resets them for new queries/runs, and restores saved list folds on exit. | binary, Chromium |
| [search_scope_browser.py](../tests/search_scope_browser.py) | Node and Hub: search from live-only scope returns all 165 historical hits; open the last hit on desktop/mobile; coalesced progress and request trace. | binary, Chromium |
| [search_uuid_browser.py](../tests/search_uuid_browser.py) | Desktop/mobile full and partial native UUID/UID filtering, Enter search with cold/hot cache, sidecar isolation, unreadable history and actual navigation. | binary, Chromium |
| [tool_group_fold_browser.py](../tests/tool_group_fold_browser.py) | Real clicks and native fixture appends: streaming/final/idle sealing, user-opened group identity, result pairing once, refold and lazy result media. | binary, Chromium |
| [tool_progress_browser.py](../tests/tool_progress_browser.py) | Six SDKs and five ordinary conversation sources: grouped summaries, message-stream tail, singleton ×1 disclosure, completion before turn end, folding on subsequent messages, manual inspection/state preservation and next call; node/Hub, wide/light and narrow/dark | binary, Hub, Chromium |
| [toolbar_options_browser.py](../tests/toolbar_options_browser.py) | Desktop/mobile toolbar defaults, checkbox pinning independent of selection/filtering, ellipsis submenus, reload persistence, keyboard navigation and viewport bounds | binary, Chromium |

### Sessions and migration

| Suite | Covers | Prerequisites and direct options |
| --- | --- | --- |
| [groups_browser.py](../tests/groups_browser.py) | Inline create/cancel/delete, empty groups, immediate second-level menus with hover/keyboard/touch, cross-node batches, offline deletion/rejoin, same-name recreation and restart persistence. | binary, Chromium |
| [nest_tree_browser.py](../tests/nest_tree_browser.py) | Sidebar nesting (Python `nest_tree_e2e` port) on the backend's own fields: legacy `spawned_by` migrated to `nest_parent` in `session-metadata.json`, `active` from the sidecar's open turn, `continued_in` from the tail record; flat list with subagent rows hanging under their owner (caret folds only the agents), tree/ordering/carets aligned with the group caret, `.agent-mark`, active-only filter refuses without a scan, hidden continued-in parent with its continuation listed and followed on open, in-place refresh after on-disk edits; right-click detach/attach-to with cancel; desktop + 390 px | binary, Chromium |
| [parent_trash_browser.py](../tests/parent_trash_browser.py) | Deferred parent hide/restore/restart, inherited history, last-dependent collection, descendant warning/cancel/scope/liveness and Hub clear-all; immutable rollout generations and unrelated sessions preserved | binaries, Chromium |
| [session_cleanup_browser.py](../tests/session_cleanup_browser.py) | Hub Chromium clicks verify active machine/Agent counts, configurable cleanup days and reload persistence, full-catalog cleanup despite filters/lazy children, cancel, fresh timestamp recheck, incremental rows, stable row heights with right-aligned status on desktop/mobile, offline snapshot exclusion, node routing, partial failures, false/contradictory stop replies, unavailable live refresh and mobile empty state. Synthetic nodes only; `session_stop_browser` also cleans up a real private fake-CLI host. | binary, hub, Chromium |
| [session_cli_browser.py](../tests/session_cli_browser.py) | Eight sources on private nodes and a Hub. Chromium checks history, PTY control, metadata and archive effects. The operator executable exercises all commands’ option grammar and all 96 exec source, persistence, detach and prompt-input combinations. Use `--options-report FILE.csv` for the rejection log. | server, sessiondock-hub, ptyhost, Chromium |
| [session_clone_browser.py](../tests/session_clone_browser.py) | Move controls and legacy transfer receipt recovery | binary, Chromium |
| [session_continue_browser.py](../tests/session_continue_browser.py) | Continue from an indexed conversation: report-style dialog, prefixed first SEND and fake-CLI reply, cancellation, create retry, refused SEND with draft recovery across reload, and ordinary-create reset; desktop/phone, light/dark. | Chromium, ptyhost |
| [session_deep_link_browser.py](../tests/session_deep_link_browser.py) | `?sid=` opens the root and a nested subagent from synthetic history, without starting a CLI; flat and hierarchical sidebar modes both reveal the agent row (past the owner's fold) without flipping the user's mode preference. | binary, Chromium |
| [session_files_browser.py](../tests/session_files_browser.py) | Synthetic Claude sibling branches, sidecar agents, tool results and file-history; Grok parent branches and full directories. Chromium opens byte-preserved and new-ID staging; source remains unchanged. Not native publication acceptance. | sessiondock binaries, Chromium |
| [session_freeze_browser.py](../tests/session_freeze_browser.py) | Freeze/resume a verified Linux CLI tree, reload recovery, report snapshot and authenticated Hub/mobile controls. | Chromium, ptyhost |
| [session_global_actions_browser.py](../tests/session_global_actions_browser.py) | Global actions follow the hidden session list with synthetic capabilities; real term-list refresh toggles create availability while docked and keeps the conversation node. | binary, Chromium |
| [session_identity_browser.py](../tests/session_identity_browser.py) | Session identity copying through real menus and clipboard with private fixtures. | binary, Chromium |
| [session_link_reveal_browser.py](../tests/session_link_reveal_browser.py) | Private node and Hub: explicit child/agent links reveal collapsed ancestors and selected rows in all three child modes; compact polling, manual folds, reload, Back, desktop/mobile and dark/light themes. | binary, hub, Chromium |
| [session_menu_refresh_browser.py](../tests/session_menu_refresh_browser.py) | Hub task HTTP refresh preserves an open session menu and focus; real menu navigation, Escape, outside click and resize at 675/390/1280 px in light/dark themes. | hub binary, fake node, Chromium |
| [session_mode_controls_browser.py](../tests/session_mode_controls_browser.py) | Node/Hub mode-specific menus and header, exclusive switching confirmation/cancel, independent CLI/SDK stops with private processes. | binary, ptyhost, Chromium |
| [session_model_browser.py](../tests/session_model_browser.py) | Chromium opens Claude/Codex titles and verifies latest native models beyond metadata windows, list-only title refresh, automatic observation, partial lines, rewrites, inode replacement and subagent isolation. | binary, Chromium |
| [session_relations_browser.py](../tests/session_relations_browser.py) | Top-level work adjacency, information page, cross-node handoffs, hints, persistence and offline references. | binary, Chromium |
| [session_research_browser.py](../tests/session_research_browser.py) | Session detail research: node/Hub identity, experiments and nested steps, direct/context reports, disclosures, deep links, failures/retry and light/dark wide/mobile layouts. Optional `--labdesk-dir CHECKOUT` uses the actual Labdesk API with a private SQLite ledger. | binary, hub, Chromium; optional Labdesk dependencies |
| [session_resources_browser.py](../tests/session_resources_browser.py) | Resource drawer clicks, scope, refresh, unavailable machines, PSS coverage/unsampled/queued states, mobile layout and errors using private fixtures | binary, Chromium |
| [session_start_menu_browser.py](../tests/session_start_menu_browser.py) | Five providers: explicit CLI context-menu start, group submenu hover, real private CLI launch, terminal selection and stop on node/Hub, desktop/mobile. | binary, ptyhost, Chromium |
| [session_start_preference_browser.py](../tests/session_start_preference_browser.py) | Five providers on node/Hub: per-agent settings, SDK creation and first SEND, continuation, report SDK handoff and lost-response recovery. | binary, Chromium |
| [session_start_sdk_browser.py](../tests/session_start_sdk_browser.py) | Saved Claude session starts from SDK view through row/header controls, connects the private PTY, accepts typed input and retains the terminal after discovery; node/Hub, desktop/mobile, light/dark | binary, Hub binary, ptyhost, Chromium |
| [session_status_browser.py](../tests/session_status_browser.py) | Sidebar icon palette, pulse, inactive hiding, reduced motion and conversation clicks across desktop/mobile themes using synthetic live responses. | Chromium |
| [session_stop_browser.py](../tests/session_stop_browser.py) | First-position start/stop controls with independent delete; exact-session resume from desktop and mobile sidebar, live transitions, graceful/concurrent stop, duplicate request serialization and retained pending shell receipts. Fake CLIs and private hosts. | Chromium, ptyhost |
| [session_switch_browser.py](../tests/session_switch_browser.py) | Six node sources and five Hub SDK sources: cold and cached switches with delayed ownership responses; old title/content removal, mobile return, superseded selection; desktop/light and phone/dark | binary, Hub, ptyhost, Chromium |
| [session_transfer_browser.py](../tests/session_transfer_browser.py) | Rust offline environment/group/plan/stage entry: cwd existence without scanning project content, explicit dependency contents and stale-source checks; nonce probes distinguish shared storage; synthetic multi-generation Codex files and archived sibling; byte-exact move, clone identities/boundaries, unchanged source, retries/conflicts/stale inputs; Chromium clicks staged histories and remapped subagent menus. Staging stays non-publishable. | sessiondock-transfer binary, Chromium |
| [session_transfer_sources_browser.py](../tests/session_transfer_sources_browser.py) | Seven sources on node/Hub; desktop light and mobile dark header, overflow, right-click/long-press menus; unsupported sources are gray in the selection tree; no copy or new-ID controls. Synthetic private fixtures. | sessiondock binaries, Chromium |
| [session_tree_delete_browser.py](../tests/session_tree_delete_browser.py) | Chromium/Hub desktop and mobile: same connected members as copy, preview cancellation, changed-member refusal, hidden ancestors, physical generations, agents, running hidden-agent refusal, mixed Claude/Codex/Grok ownership, one trash entry, monotonic progress, lost-response recovery, cross-filesystem exact restoration of bytes/titles/stars and durable retry after restore/restart. Private synthetic fixtures. | sessiondock binaries, Chromium |
| [session_tree_stop_browser.py](../tests/session_tree_stop_browser.py) | Chromium desktop light and 390 px dark: row-menu 停止会话树 shows only for sessions with mounted children, is unavailable when nothing runs, stops the running root and grandchild over private hosts while an unrelated session keeps running, and in 按需展开 stops an unloaded descendant from the complete catalog. Synthetic private fixtures. | sessiondock binaries, ptyhost, Chromium |
| [sessions_visibility_browser.py](../tests/sessions_visibility_browser.py) | Chromium node/Hub list, open, search and SSE with obsolete registry/URL parameters; all data temporary. | binary, hub binary, Playwright |
| [sidebar_closed_groups_browser.py](../tests/sidebar_closed_groups_browser.py) | 5,000 synthetic sessions with 49 of 50 groups closed: hidden updates skip row generation, opening reveals current order, nested counts and closed-group selection stay correct, and date changes move sessions between groups | binary, Chromium |
| [sidebar_directory_colors_browser.py](../tests/sidebar_directory_colors_browser.py) | Timeline directory colors in light/dark and wide/narrow Chromium: distinct colors on screen, only the final directory tinted plus ancestors needed for same-name directories, colors kept while wheel-scrolling, restored after returning to the top and reloading; clicking a directory toggles the persisted tinted-only display without opening the session or moving the row; the session header shows the whole path with the sidebar's color even in that mode; a tall screen uses the second sixteen colors only after all primaries. Optional `--screenshots DIR`. | binary, Chromium |
| [sidebar_flat_scroll_browser.py](../tests/sidebar_flat_scroll_browser.py) | 6400 flat timeline sessions with long paths and titles at three viewport widths: obsolete resource preference enabled and wheel down/up across date groups; sample the viewport to reject visible spacer gaps far from the list end. | binary, Chromium |
| [sidebar_path_performance_browser.py](../tests/sidebar_path_performance_browser.py) | Same-basename directory plans, metadata-only updates, repeated branch/group/filter clicks and cache invalidation. | binary, Chromium |
| [sidebar_scale_browser.py](../tests/sidebar_scale_browser.py) | ~4000 synthetic sessions over 40 open groups with nested children and subagents: prints initial/rerender/live-paint timings, scroll long tasks and DOM size, asserts the visible window stays bounded (≤240 rows, rerender ≤250 ms), then by real input: jump to the bottom and click the last row, deep link to a row far below the window, 多选 drag range auto-scrolled across unrendered rows, group checkbox over unrendered rows, search filter, group and branch fold, date view, text selection kept while scrolling, scroll position across a list update. `--report-only` prints timings only. | binary, Chromium |
| [sidebar_select_scroll_browser.py](../tests/sidebar_select_scroll_browser.py) | Scroll the date/nest sidebar to the last row and click it: the clicked session opens, membership is unchanged, `#side.scrollTop` and the last row's viewport Y stay put, and `renderSide` is not called | binary, Chromium |
| [sidebar_title_browser.py](../tests/sidebar_title_browser.py) | Uniform normal title weight for eight sources and subagents across live updates, source/scope filters, directory/timeline views and reload; runtime markers remain visible; wide/narrow light/dark Chromium. Optional `--screenshots DIR`. | binary, Chromium |
| [sidebar_toggle_browser.py](../tests/sidebar_toggle_browser.py) | Large sidebar (1200 open rows, windowed): obsolete resource preference ignored, row reuse when nesting changes under CPU throttling, and scroll hydration of the last logical row. | binary, Chromium |
| [sidebar_unread_browser.py](../tests/sidebar_unread_browser.py) | Twenty folded background views use one summary request on a node and through Hub; reset/error isolation and normal history opening. | binary, hub, Chromium |
| [sidebar_zoom_browser.py](../tests/sidebar_zoom_browser.py) | 1286 mixed-source sessions with nested children and subagents: wheel through project/date/directory/custom groups at 50–150% interface scale in wide/narrow, light/dark views; reject visible spacer gaps and verify native deep links reveal distant rows. Optional `--screenshots DIR` saves full-page viewport evidence. | binary, Chromium |
| [startup_claude_browser.py](../tests/startup_claude_browser.py) | Fake Claude workspace-trust question before hooks/history, answered through the shared composer cards. | sessiondock binaries, ptyhost, Chromium |
| [startup_question_browser.py](../tests/startup_question_browser.py) | Fake Codex folder-trust startup question answered through the composer before a rollout exists. | sessiondock binaries, ptyhost, Chromium |
| [transfer_fence_browser.py](../tests/transfer_fence_browser.py) | Chromium on Hub + two private loopback nodes while a transfer freeze is active: `DELETE /api/session/{uid}` returns `409 move_session_locked` on Node public/auth routes, Hub default route, and Hub explicit `/api/nodes/<nid>/api/session/{uid}`, while all nine read-only SDK POST routes pass the fence; canceling releases the fence and restores `DELETE`. Synthetic private fixtures. | sessiondock binaries, Chromium |
| [trash_browser.py](../tests/trash_browser.py) | Real legacy page against the Rust session recycle bin. | binary, Chromium |

### Terminal and lifecycle

| Suite | Covers | Prerequisites and direct options |
| --- | --- | --- |
| [autobind_browser.py](../tests/autobind_browser.py) | Process-evidence autobind of a pending Codex pane: an older rollout the pane holds open (Python `before` set) never binds; the pane's own fresh rollout binds and the page follows it | debug server, ptyhost, proc scan, Chromium |
| [private_hosts_browser.py](../tests/private_hosts_browser.py) | Teardown across success, failure and SIGTERM with a browser-created fake CLI | binary, Chromium, ptyhost |
| [lifecycle_browser.py](../tests/lifecycle_browser.py) | CLI and bare SSH terminal creation, idempotency, pending input, Web restart, mobile cancel | debug server, ptyhost, Chromium |
| [lifecycle_browser.py](../tests/lifecycle_browser.py) (`lifecycle_browser_native_binding`) | API-only operator binding followed by the page, pending/native leases, durable cancel across Web restart | debug server, ptyhost, Chromium · `--native-binding` |
| [lifecycle_cli_browser.py](../tests/lifecycle_cli_browser.py) | Fake-CLI argv/session-id on create; resume takeover echoes `resume <sid>`; a configured CLI executable rewritten in place after service start still launches (its new contents); a host binary that predates `--no-record` still creates agent sessions | debug server, ptyhost, Chromium |
| [lifecycle_unavailable_cli_browser.py](../tests/lifecycle_unavailable_cli_browser.py) | Missing CLI executable, dangling symlink, non-executable file and directory in profiles/fixed adapters: node and Hub keep serving history, disable only unavailable sources, create and interact with Codex, and preserve running hosts across restart with unchanged configuration | server, sessiondock-hub, ptyhost, Chromium |
| [managed_terminal_browser.py](../tests/managed_terminal_browser.py) | Console routed by UID/instance; live Codex rollout rotations and chat/terminal switching on node/Hub without new claims; no new CLI; force/revoke; Web restart | debug server, hub, ptyhost, Chromium |
| [pending_create_discard_browser.py](../tests/pending_create_discard_browser.py) | Headless create-and-discard for Claude, Codex, Grok and SSH: unsent composer input, sidebar menu (unused AI discard; SSH stop then delete), header 删除, reload and a second page must not rebuild the row (Grok writes empty `summary.json` on start). | binary, ptyhost, Chromium |
| [pending_session_link_browser.py](../tests/pending_session_link_browser.py) | Pending launch links survive refresh, sharing and browser navigation on node and Hub. | binary, hub binary, ptyhost, Chromium |
| [shell_env_browser.py](../tests/shell_env_browser.py) | Real Hub and two nodes behind a synthetic shell wrapper: an rc edit reports changed variable names (no values), the hub and node notices at 390px, ignore, 全部重启 and a single restart exit 75 after graceful shutdown, a fresh start clears each row; removal/reappearance changes card identity, a later build notice follows the shell card, and row/bulk restart failures recover the same buttons without duplicate pending POSTs. | binary, Chromium |
| [terminal_alt_browser.py](../tests/terminal_alt_browser.py) | Mobile Alt emits physical-key PTY bytes through the grid console. | debug server, ptyhost, Chromium |
| [terminal_browser.py](../tests/terminal_browser.py) | Temporary POSIX shell: bytes, resize, takeover, and PTY survival across Web restart. | debug server, ptyhost, Chromium |
| [terminal_claim_browser.py](../tests/terminal_claim_browser.py) | Real console clicks and shell input/output after a 6 s request/response delay; desktop and mobile grid, full claim timeout without automatic retry, and explicit recovery. | debug server, ptyhost, Chromium |
| [terminal_diagnostics_browser.py](../tests/terminal_diagnostics_browser.py) | Claim, header, body, and first grid-paint receipts on an isolated shell with delayed HTTP. | Chromium, ptyhost |
| [terminal_exit_browser.py](../tests/terminal_exit_browser.py) | Xterm and grid: complete vs incomplete exit, retained tail and visible reason, no automatic reclaim, gray button, manual replacement | debug server, ptyhost, Chromium |
| [terminal_final_screen_browser.py](../tests/terminal_final_screen_browser.py) | An ended SSH session keeps its final screen: the watching page switches in place (history, last line, exit code, read-only, no timeline or socket), the exited row lists `final_screen` with `screens/` on disk and no `records/`, and a fresh page opens it on node and through the Hub, fitted to a narrow window. | binary, hub, ptyhost, Chromium |
| [terminal_grid_browser.py](../tests/terminal_grid_browser.py) | Main-console grid: the console button claims and attaches `mode=grid`, typing, `stty size` equals the grid view before and after a viewport resize, Ctrl+V clipboard text paste, takeover by a second page after confirmation with the first page notified, no page errors | debug server, ptyhost, Chromium |
| [terminal_grid_render_browser.py](../tests/terminal_grid_render_browser.py) | Grid renderer pixels in Chromium without a server: a row of tall glyphs leaves nothing in the neighbouring rows, cell height on whole device pixels at dpr 1/1.25/1.5, no seam in a multi-row background; `--base` checks a deployed instance's assets | Chromium · `--base URL` |
| [terminal_grid_theme_browser.py](../tests/terminal_grid_theme_browser.py) | Main console theme switching with real PTY colors; OSC color queries stay dark-only. | Chromium, ptyhost |
| [terminal_heartbeat_browser.py](../tests/terminal_heartbeat_browser.py) | Stalled terminal sockets recover without replaying ambiguous input. | binary, Chromium |
| [terminal_history_paging_browser.py](../tests/terminal_history_paging_browser.py) | Main console pages host scrollback older than the 2000-row snapshot through `GET /api/term/grid/history`: scrollbar drag, wheel and Home reach row 1 of 5000 with contiguous seams and a stable viewport; live input after paging, no idle requests, reload, width change, no requests in final screen; a `--history 60` host streams 600 rows live past its full history without a reconnect and keeps them through a shorter then taller window. | binary, Chromium |
| [terminal_input_browser.py](../tests/terminal_input_browser.py) | Legacy console raw HTTP input under the Rust `terminal_input` capability; console file paste off (hint) and on from 设置 › 功能 (clipboard image and two-file batch published to `sessiondock_attachments`, paths typed; six-file / 51 MB confirm dismissed then accepted). | Chromium, ptyhost |
| [terminal_keyboard_browser.py](../tests/terminal_keyboard_browser.py) | Keyboard inset keeps prompts and bottom editors visible without SIGWINCH. | debug server, ptyhost, Chromium |
| [terminal_reflow_browser.py](../tests/terminal_reflow_browser.py) | ~9000 fully paged history rows with wrapped lines: five width changes measured (synchronous `term.resize` and longest main-thread task, budgets 60/120 ms), rows contiguous, a held selection keeps its text and copies it on release, the top logical line stays on top; rows the host moves between history and screen on wider/narrower/shorter/taller windows appear exactly once, also with the history-tail request failing. | binary, Chromium |
| [terminal_rtt_browser.py](../tests/terminal_rtt_browser.py) | Real node and authenticated Hub console clicks and sequence-numbered raw-shell echoes: individual/grouped keyboard input, exact delivery and grid drawing, no page errors or native fixture changes; reports browser-side round-trip phases without timing thresholds. Private remote-browser fixtures are documented in [diagnostics](diagnostics.md#reproducible-keyboard-round-trips). | Chromium, ptyhost, hub |
| [terminal_scrollback_browser.py](../tests/terminal_scrollback_browser.py) | Real wheel input scrolls PTY history locally in both console renderers. | binary, Chromium |
| [terminal_selection_browser.py](../tests/terminal_selection_browser.py) | Main-console grid mouse selection and copy with and without CLI mouse capture, in isolated PTYs. | Chromium, ptyhost |
| [terminal_shift_browser.py](../tests/terminal_shift_browser.py) | Touch Shift+Left opens a fake CLI question; exact PTY bytes for arrows, pages, Tab and Ctrl/Alt combinations, with latch reset. | debug server, ptyhost, Chromium |

### Hub, processes and diagnostics

| Suite | Covers | Prerequisites and direct options |
| --- | --- | --- |
| [agent_menu_browser.py](../tests/agent_menu_browser.py) | Subagent title-bar menu (Python `agent_menu_e2e` port): end-time order and no running dot while the owner is not live, running-first with dot / open span from the backend's `agent_items[].active` (sidecar open turn), finish/resume as transcript edits reaching the next open; row geometry under a sticky turn toolbar at desktop + 390 px | binary, Chromium |
| [agent_order_browser.py](../tests/agent_order_browser.py) | Node/Hub desktop/mobile agent ordering across filters, create/report, settings, client matrix and quota entrances; default Codex SDK creation and saved preference reload. | binary, Chromium |
| [audit_browser.py](../tests/audit_browser.py) | Bounded browser-audit intake: receipts when configured, 501 and no posts without | binary, Chromium |
| [bug_report_defaults_browser.py](../tests/bug_report_defaults_browser.py) | List/session report entry resets to bug before feature on every opening, retains drafts and submits the explicitly selected type; wide/narrow, light/dark Chromium with fake nodes. | hub binary, Chromium |
| [bug_report_identity_browser.py](../tests/bug_report_identity_browser.py) | Identical report titles, shared-daemon writer, delayed native history, current and old receipts with lost status cards, restart and terminal/history clicks; no duplicate SEND | binary, ptyhost, Chromium |
| [bug_report_node_browser.py](../tests/bug_report_node_browser.py) | Hub report dialog machine selection, named source buttons, two-up attachments on a 390px phone, disabled CLI choices and cross-machine capture/submit bodies against fake nodes; no CLI or real histories | hub binary, Chromium |
| [bug_report_upload_browser.py](../tests/bug_report_upload_browser.py) | Real Hub/node report staging recovers a lost reply without duplicate uploads or launches. | binary, Chromium |
| [hub_browser.py](../tests/hub_browser.py) | The `sessiondock-hub` page over three `hub_fake_node.py` nodes — machine filter chips, per-machine nesting (same native id never cross-nests), NDJSON search progress + one-machine failure, a session opened through the proxy with media/SSE, settings untick/tick/drag/keyboard reorder/rename, `sessiondock.hub.` prefix; `sessiondock-hub` taken from the `--binary` directory | binary, Chromium |
| [hub_bulk_browser.py](../tests/hub_bulk_browser.py) | Real Hub and node with a slow fake OpenCode remove: pick-bar 附属到… nests several rows under one clicked parent; a bulk delete that takes longer than 5 s removes every row without errors; desktop + 390px. | binary, Chromium, ptyhost |
| [hub_cache_browser.py](../tests/hub_cache_browser.py) | Repeated real page reloads over changing padded node lists: bounded Hub RSS, configurable snapshot write interval, unchanged refresh without disk rewrite, offline and graceful-exit flushes, and offline cache after restart. | hub binary, Chromium, Linux procfs |
| [hub_composer_startup_browser.py](../tests/hub_composer_startup_browser.py) | Deep-link startup with a slow peer: early composer typing, full inventory completion, retained terminal layouts and cross-machine navigation in desktop/mobile and both themes. | debug hub binary, Chromium |
| [hub_draft_recovery_browser.py](../tests/hub_draft_recovery_browser.py) | Six-node draft discovery with stalled/503 peers: successful peers stay cached, per-node retry/backoff, offline recovery, real session opening and newly registered nodes. | binary, hub, Chromium |
| [hub_nest_browser.py](../tests/hub_nest_browser.py) | Two real isolated nodes and Hub: cross-machine manual attach via context menu, same native SID isolation, cycle/auth checks, persistence across node/Hub restart, detach/restore and local reattach. | binary, Chromium |
| [hub_pending_state_browser.py](../tests/hub_pending_state_browser.py) | New-session receipts remain visible during partial hub lists; recovery and terminal exit update the page. | binary, Chromium |
| [hub_scale_browser.py](../tests/hub_scale_browser.py) | Three isolated nodes and real Hub: 4,800 synthetic native sessions, 2,400 parent counts, cross-node summation and same-SID node/provider isolation; Chromium folds, reloads 40 times, checks RSS growth after cache warmup, filters, expands and opens a remote child. Reports list timings and Hub RSS/HWM; `--parents` and `--samples` scale the workload. | binary, hub, Chromium |
| [hub_send_browser.py](../tests/hub_send_browser.py) | Real hub → authenticated Rust node → fake Claude; different builds, desktop/390 px sends, refresh, real hub asset upgrade with draft preservation and stale-page refusal, raw-input/retry/local-spoof auth gates, hub metadata, and a second hub page following draft edits from the pushed `drafts` event, including one written directly on the node | debug binaries, Chromium |
| [process_activity_browser.py](../tests/process_activity_browser.py) | Node and Hub Chromium paths: completed turns with attached, code-mode-launched, detached and sleeping command processes; helper/MCP/zombie/unrelated isolation; namespace, reload and completion repaint both dots without native history changes. | binary, Chromium |
| [process_links_browser.py](../tests/process_links_browser.py) | Two isolated nodes, Hub and Chromium: direct SSH attribution, automatic remote nesting, Chromium detach/reattach retained across scans, resumed session ownership, mux rejection, restart persistence and PID reuse | binary, Chromium |
| [process_links_sync_browser.py](../tests/process_links_sync_browser.py) | Chromium navigation with real Hub/node and 140,000 retained connections (over 64 MiB): delta bytes, updates/removals, bounded tombstone cursor reset, reused-tuple correlation, collector outages, old nodes, invalid baselines, service/boot restart recovery | binary, Chromium |
| [resource_probe_browser.py](../tests/resource_probe_browser.py) | Retired sidebar endpoints and preference, normal wide/narrow layout, real Hub/node drawer scopes, compact transport and diagnostic controls with private fake collectors and Chromium | binary, Chromium |

### Browser and service integration

| Suite | Covers | Prerequisites and direct options |
| --- | --- | --- |
| [brand_names_check.py](../tests/brand_names_check.py) | Scans every tracked non-Markdown text file—source, tests, configuration, static assets and frozen reference—with no compatibility whitelist; also verifies the SessionDock manifest, install metadata, that no service worker is registered (and the retired shell caches are cleared), page/runtime titles and `<namespace>files-*` preference keys. | git checkout |
| [child_modes_browser.py](../tests/child_modes_browser.py) | Desktop/mobile three-mode clicks, lazy child counts and arrows, one-level expansion, collapse/release, stale-response race, reload reset, polling, flat/tree restoration and open child detail. | binary, Chromium |
| [cleanup_counts_browser.py](../tests/cleanup_counts_browser.py) | Chromium on a real node and Hub with synthetic native files/proc: background updates with pages closed, numeric-only summaries, 30/31/100/101 colors, fresh dialog, obsolete summary and failure state. | binary, hub, Chromium |
| [cli_menus_browser.py](../tests/cli_menus_browser.py) | Native CLI menu fixtures exercised through Chromium and private fake-CLI PTYs; validates key bytes and semantic outcomes without model requests. | sessiondock binaries, ptyhost, Chromium |
| [client_update_browser.py](../tests/client_update_browser.py) | AI client matrix on a real node and Hub with fake CLIs and `curl`: installed/missing version probes reused across concurrent reads, lookup/update polling, settings reopen and reload; 60 s expiry detects external version changes with one shared refresh; successful and failed updates refresh the cache immediately; installed-only columns, outdated/current/empty cells, fixed args, closed stdin, stripped escapes; unknown ID 404, concurrent update 409; 390px without page overflow | server, sessiondock-hub, ptyhost, Chromium |
| [code_diagram_browser.py](../tests/code_diagram_browser.py) | Fenced diagrams preserve terminal column alignment with a CJK browser fixed font. | binary, Chromium |
| [concurrent_views_browser.py](../tests/concurrent_views_browser.py) | Concurrent real page opens with small shared cache budgets: different owners, duplicate owner, inherited prefixes, gap clicks and stable live cursors, append, rewrite, deletion and recreation. Route barriers align browser requests; they do not prove backend timing or a measured speedup. | binary, Chromium |
| [content_scroll_browser.py](../tests/content_scroll_browser.py) | Information/resource real wheel scrolling, fixed header, overflow, themes/zoom, retry and persisted visibility/scroll/modal diagnostics | binary, Chromium |
| [feature_report_browser.py](../tests/feature_report_browser.py) | Feature-only storage, legacy diagnostic-field suppression, attachment publication, request replay and first SDK SEND across five sources on node/Hub; bug-worker regression. | binary, hub, sdkhost, fake SDKs, Chromium |
| [frontend_cutover_browser.py](../tests/frontend_cutover_browser.py) | Retired worker/cache cleanup, prefixed search/history/settings, HTML metadata injection and script availability for the frontend. | binary, Chromium |
| [frontend_entry_browser.py](../tests/frontend_entry_browser.py) | Real desktop/phone operation under a loopback `/sessiondock/` proxy: initial loading, late read isolation after a real session switch, manual 503 retry, session selection, theme/font/cache controls, restart of the private Rust fixture, restored conversation and preferences, browser history, and prefix-relative asset/API requests. Runs with either frontend via `SESSIONDOCK_TEST_WEB_DIR`. | binary, Chromium |
| [frontend_framework_browser.py](../tests/frontend_framework_browser.py) | Desktop and phone settings operated through Chromium: appearance/features controls, close/reopen, reload persistence, Escape and continued access to Machines. | binary, Chromium |
| [frontend_responsiveness_browser.py](../tests/frontend_responsiveness_browser.py) | Large sidebar with 2002 synthetic sessions (windowed; logical rows checked via `group._rows`): clicks and cached navigation update only the selected rows, live paints retain history, search filters and restores the list; decoded catalog updates reuse unchanged rows and agents while changed parent/child titles reach the UI. Reports opening times without machine-specific thresholds. | binary, Chromium |
| [header_fold_browser.py](../tests/header_fold_browser.py) | Header and title-bar fold order over 123 widths (1698 down to 320) plus divider drag (Python `fold_sweep_e2e` port, local mode): chrome labels → hostname → machine-chip abbreviations (no counts) → right-side buttons; suffix/prefix priorities (no branch item), no squeeze, one header height across tiers, monotonic within a tier | binary, Chromium |
| [idle_requests_browser.py](../tests/idle_requests_browser.py) | Real node and Hub with a selected synthetic session: a 15 s idle window stays within a per-path request budget (no `api/groups` or fast transfer-task polling); a group created by another client arrives through the UI event channel; a private fake Grok composer backs off unchanged input CHECKs (at most 5 per window) and returns to fast checks on typing and screen change. `--report-only` prints counts without asserting. | binary, hub, ptyhost, Chromium |
| [index_append_browser.py](../tests/index_append_browser.py) | Chromium reloads during metadata-only touches and continuous append; native identity/model/turn remain readable, while same-size rewrites, truncation and inode replacement still refresh list and detail. | binary, Chromium |
| [legacy_browser.py](../tests/legacy_browser.py) | Ordinary CLI conversations with SDKs disabled, synthetic records, SSE, errors, console and mobile reload | debug server, Chromium |
| [list_delta_browser.py](../tests/list_delta_browser.py) | Node and Hub with 1,200 synthetic sessions and 200 subagents: cleanup preview and sidebar reconciliation, caller-signature compaction, expanded-scope eviction, field/child deltas, deletion/order, unchanged terminal responses, revision/debug-view isolation, upstream deltas, restart recovery, and stale-build/login polling shutdown while preserving draft saves. | binary, hub, Chromium |
| [live_browser.py](../tests/live_browser.py) | Three-state `/api/live`: managed running then exited; unrelated stay unknown; obsolete registry/URL cannot hide live or terminal rows | debug server, ptyhost, Chromium |
| [live_console_boundary_browser.py](../tests/live_console_boundary_browser.py) | Nested Codex exec stays live without borrowing the parent CLI console; browser takeover requires confirmation, cancel preserves the parent and its terminal still attaches | debug server, ptyhost, Chromium |
| [loopback_status_browser.py](../tests/loopback_status_browser.py) | Browser reload and live reads with a refused loopback host, a delayed healthy peer and same-record recovery; latency budget, unknown state and unchanged records. Run on Windows to exercise SYN retry tuning; `--report-only` records baseline. | binary, Chromium |
| [machine_controls_browser.py](../tests/machine_controls_browser.py) | Hub machine palette, Escape/outside close, unsaved name/caret preservation through polling, stable rows, pending name/enabled requests, failed control rollback and no renderer field; actual controls with synthetic nodes and temporary display failures. | binary, sessiondock-hub, Chromium |
| [mermaid_browser.py](../tests/mermaid_browser.py) | Long-label and deep Agy flowcharts, readable sizing, text bounds, expanded viewer, source/search and scroll stability on node and Hub. | node and Hub binaries, Chromium |
| [metadata_browser.py](../tests/metadata_browser.py) | Preferences: cross-tab SSE star/unstar, parent visibility, writer restart | binary, Chromium |
| [missing_roots_browser.py](../tests/missing_roots_browser.py) | Missing native roots at startup, removal and recovery of each source; refresh and open surviving sessions in the real UI. | binary, Chromium |
| [network_recovery_browser.py](../tests/network_recovery_browser.py) | Real Chromium stalls before headers and inside bodies, silent OPEN SSE, offline notice, failed preparation save with request ID, and lost SEND reply recovered by receipt with exactly one SEND | binary, Chromium |
| [new_session_follow_browser.py](../tests/new_session_follow_browser.py) | A new Claude session whose startup notice (SessionStart hook message) creates the native history before any input: the launch page switches to the native session while the user types — no loading interstitial, the composer never hides and keeps focus and draft, no extra browser history entry (fake CLI, desktop + 390 px). | Chromium, ptyhost |
| [new_session_model_browser.py](../tests/new_session_model_browser.py) | Headless new-session model and effort picker with a free fake CLI for Claude, Codex, Grok and OpenCode: each CLI's own catalog (Codex/Grok caches with hidden models skipped, Codex config default, OpenCode `models` with a search box above ten), remembered choice per source, a row that never moves while switching sources, the choice in the launched argv or OpenCode's pre-created session, SSH disabled, phone wrap. | binary, ptyhost, Chromium |
| [optional_report_browser.py](../tests/optional_report_browser.py) | Disabled report controls and capture-only submissions, wide/light and mobile/dark; no CLI launch. | binary, Chromium |
| [overlay_layout_browser.py](../tests/overlay_layout_browser.py) | Phone, landscape, report viewport and desktop at 50–150% scale, both themes: environment notices, restart failure/progress, stacked update cards, settings/new/report/trash/cleanup dialogs and model menus; actual input, button reachability and screenshots. | binary, Chromium |
| [page_sleep_browser.py](../tests/page_sleep_browser.py) | Real browser clock and private fake CLI: default one-hour inactivity, user activity resets, Features duration persistence/disable, full-page pause shade above dialogs, quiet HTTP/SSE/WebSocket, explicit Resume with draft/host preservation and fresh lists, suspended-clock expiry, and stale-build pause retained. | binary, ptyhost, Chromium |
| [page_watchdog_browser.py](../tests/page_watchdog_browser.py) | Node and Hub watchdog receipts during a blocked click handler, recovery and independent animation-frame stalls | binary, Hub, Chromium |
| [periodic_reads_browser.py](../tests/periodic_reads_browser.py) | Private Chromium list/SDK refreshes: large unchanged metadata and host checkpoint I/O bounds, external inode/mtime-preserving edit, corrupt/missing recovery, visible star state, and incremental Agy management log discovery across append/truncate/replace. | binary, Chromium, Linux procfs |
| [pick_drag_browser.py](../tests/pick_drag_browser.py) | 多选 mode: dragging with the left mouse button from an unpicked row picks the run, from a picked row unpicks it; dragging back restores rows that left the run, the release does not re-toggle the pressed row, no text is selected, holding at the bottom edge auto-scrolls and extends the run; a plain click still toggles one row, a double click selects no text; entering/leaving 多选 keeps the existing row nodes (checkboxes patched in place). | binary, Chromium |
| [popup_browser.py](../tests/popup_browser.py) | No native alert/confirm: a delete asks in a centered `.app-popup` with the dialog look (取消/Esc keep, 确定 deletes); the stale-build card sits in the centered float stack and 稍后 retains its hidden identity; an HTTP login redirect and actual login button open the local app with no opener; desktop + 390px. Other browser suites answer popups through `tests/popups.py` `on_popup`. | binary, Chromium |
| [prefs_migration_browser.py](../tests/prefs_migration_browser.py) | Seeds theme/font/layout/filter/cache/unread/selection and file-manager preferences under `sessiondock.*`; verifies they apply, changes persist across reload, `files.html` uses `sessiondock.files-*`, a fresh browser keeps defaults, and PWA identity is SessionDock. | binary, Chromium |
| [project_view_browser.py](../tests/project_view_browser.py) | Embedded project view with native session creation, `embedded_prompt` composer prefill (not sent), SDK composer and scoped service worker cleanup. | node and Hub binaries, Chromium |
| [release_version_browser.py](../tests/release_version_browser.py) | Private Linux release staging, Chromium session navigation and asset caching, date versions, rollback, repeated releases and development mtimes. | binary, Chromium, rsync |
| [render_assets_browser.py](../tests/render_assets_browser.py) | Markdown lists, lazy KaTeX and syntax highlighting through the page. | binary, Chromium |
| [renderer_fd_browser.py](../tests/renderer_fd_browser.py) | The real page flushes ~75 audit batches in 30 s while the renderer's fd count is read from /proc (Chromium without sandbox, Linux only); growth must stay under 0.1 fd per batch — an unread fetch response pins a 2 MiB shared-memory pipe until GC and the 1024-fd renderer limit froze the tab in GPU code | binary, Chromium, /proc |
| [rewind_cli_browser.py](../tests/rewind_cli_browser.py) | A rewind made in Claude's own TUI (fake CLI, no native write) followed as a `cli` pin: rewound input and answer leave the view with the one-line notice, no Esc-return claim, reload keeps it, the next input settles it natively; recalling an answered input still on screen neither pins nor claims an Esc return. | debug binaries, Chromium, ptyhost |
| [server_log_browser.py](../tests/server_log_browser.py) | Structured server log on a node and the Hub: with `SESSIONDOCK_LOG_REQUESTS=all` the page's requests are one JSON line each (method, path, status, ms), an ApiError keeps its code at level error, the trace id is kept, secret markers in query strings and bodies never reach the log, and the default mode logs only 5xx and slow requests. | binary, hub, Chromium |
| [shared_sdk_resources_browser.py](../tests/shared_sdk_resources_browser.py) | Codex/OpenCode workers in independent sessions, explicit OpenCode CLI identity, stale inherited launcher variables, shared service exclusion, restart and PID reuse. Omit `--with-agent` for polling. PSS demand starts from drawer clicks; hidden/closed readers expire independently, idle counters stop and unviewed sessions remain unsampled. | binary, resource-agent, Chromium · `--with-agent` |
| [side_drag_browser.py](../tests/side_drag_browser.py) | Sidebar divider under real CDP touch drag/cancel at 814x380 and mouse drag/dblclick at desktop; desktop row text selection survives the synthetic click and defers list refresh until selection clears; width stored under `sessiondock.` (Python `side_drag_e2e` port) | binary, Chromium |
| [spawn_chronology_browser.py](../tests/spawn_chronology_browser.py) | Legacy inferred parents newer than their Grok child are repaired; valid children, explicit user parents and native activity remain correct across Chromium/SSE and restart. | binary, Chromium |
| [ssh_events_browser.py](../tests/ssh_events_browser.py) | Durable SSH connect/close evidence, late descendants, destination ownership after source expiry/restart, PID/tuple reuse and ambiguity through Hub and Chromium; optional privileged `--kernel --ssh-user USER` uses private loopback OpenSSH and real BPF for IPv4/IPv6 and ControlMaster exclusion | binary, Chromium; kernel mode also root, bpftrace, sshd and a non-root fixture user |
| [summary_projection_browser.py](../tests/summary_projection_browser.py) | List and selected-history/search flows with large unused JSON subtrees, discarded-field syntax/UTF-8/number validation, duplicate keys, deep nesting, agent ownership, equal-size rewrite and partial-line commits. | binary, Chromium |
| [turn_state_browser.py](../tests/turn_state_browser.py) | Sidebar/header turn dots for resumed Claude and Codex sessions (fake CLI): native working/waiting/idle, live TUI state, background terminals and detached owned commands over a quiet screen; permanent helper isolation, reload and completion. | Chromium, ptyhost |
| [ui_events_browser.py](../tests/ui_events_browser.py) | Node and Hub, desktop/light and mobile/dark: continuous Codex working-turn and Claude appends update activity, size and order before selection; nested agent and search rows stay current; inactive bodies remain lazy, idle list/live/terminal polling stays absent, and membership/read-failure/reconnect recovery works. | binary, hub, Chromium |

## Cross-view and provider scenarios

[session_view_preference_browser.py](../tests/session_view_preference_browser.py)
covers seven sources on node/Hub, wide/light and narrow/dark: offline and external
CLI session clicks follow SDK/CLI settings despite prior views, including reload,
without starting or taking over a runtime.

[quota_sync_browser.py](../tests/quota_sync_browser.py) covers quota updates across open SDK views, dialogs and tabs on node/Hub.

[agy_sdk_append_browser.py](../tests/agy_sdk_append_browser.py) exercises Unicode appends, same-length replacements and process identity through the native event stream.

[agy_sdk_history_join_browser.py](../tests/agy_sdk_history_join_browser.py) covers delayed connection, sparse replay behind persisted answers, native step identity, pagination, history catchup, reload and actual fake-CLI transport on node/Hub.

[agy_task_notice_browser.py](../tests/agy_task_notice_browser.py) covers compact background-command completion notices in Agy history and live SDK views on node/Hub, success/failure, full output disclosure, literal fallbacks, subsequent turns, wide/narrow and light/dark layouts.

[agy_task_output_browser.py](../tests/agy_task_output_browser.py) opens running command logs from the Agy conversation and SDK footers on node and Hub, checks parent and subagent lists and access during a foreground turn, follows new output, and recovers from missing, empty and replaced logs.

[codex_sdk_background_terminals_browser.py](../tests/codex_sdk_background_terminals_browser.py) opens native background commands and follows scoped output on node and Hub, including parent/child separation and failed native list pagination.

[opencode_background_browser.py](../tests/opencode_background_browser.py) covers native shell output and timers in ordinary and SDK views, child session ownership and completion.

[sdk_progress_browser.py](../tests/sdk_progress_browser.py) covers node/Hub phase transitions, counts, approvals, refresh and thinking disclosures with synthetic providers in wide/light and narrow/dark views.

[readonly_quota_browser.py](../tests/readonly_quota_browser.py) covers missing/unknown/known model quota groups, compact labels, delayed history, warm re-entry and narrow scrolling for Droid/Agy/Codex on node/Hub.

[external_quota_browser.py](../tests/external_quota_browser.py) covers external Codex account refresh and shared snapshots on node/Hub.

[codex_quota_order_browser.py](../tests/codex_quota_order_browser.py) covers concurrent Codex quota notification order, shared tabs, confirming reads, failure recovery and legitimate decreases/resets on node/Hub.

[codex_reset_picker_browser.py](../tests/codex_reset_picker_browser.py) opens the native Codex reset-card picker during live context and quota updates, then checks card changes and redemption on node/Hub in wide, narrow, light and dark views.

[quotas_browser.py](../tests/quotas_browser.py) covers the account quota page,
Codex/Agy collectors, Claude statusLine snapshots, Hub proxying and failure recovery.

[quota_tabs_browser.py](../tests/quota_tabs_browser.py) covers Agent tab navigation, page/dialog layouts,
and vertical/horizontal scroll and focus retention during periodic, delayed and broadcast updates on node/Hub.

[agent_usage_browser.py](../tests/agent_usage_browser.py) exercises native usage collection,
cycle API-equivalent cost divided by official used percentage, incremental/deduplicated reads,
settings and periodic updates on node/Hub, with eight source shapes and responsive light/dark views.

[droid_external_browser.py](../tests/droid_external_browser.py) verifies external Droid green status, native log identity, SDK conflict, takeover cancellation and confirmed process termination/resume on node and Hub.

[droid_ownership_browser.py](../tests/droid_ownership_browser.py) exercises short-option exec ownership, lost-open responses, concurrent takeover reuse, surviving broken transports, unknown stop results, restart recovery and confirmed SDK-to-CLI handoff on node and Hub.

[droid_usage_browser.py](../tests/droid_usage_browser.py) covers native context, account quotas, removal of cumulative footer figures and encrypted account quota collection with Chromium.

[droid_sdk_browser.py](../tests/droid_sdk_browser.py) covers Droid JSON-RPC, native history, settings, approvals/questions, errors, interruption, node restart and Hub access with an isolated synthetic peer.

[omp_browser.py](../tests/omp_browser.py) covers OMP read-model, native RPC SDK (`omp --mode rpc`: models, settings, streaming thinking/tool/text, approvals, steer, interrupt, rename, compact, usage, create, sdkhost restart) and interactive CLI PTY launch/composer readiness with an isolated synthetic peer.

[droid_history_browser.py](../tests/droid_history_browser.py) covers bookkeeping-free history before/after SDK connection, cached re-open, metadata-only append and search on Node/Hub in wide/light and narrow/dark views.

[voice_input_browser.py](../tests/voice_input_browser.py) covers the reusable composer microphone control across node/Hub, all four composer surfaces, 3-provider (`openai`, `google`, `openrouter`) model tabs, live WebSocket streaming dictation while holding (`gpt-live-transcribe`, `gemini-3.5-transcribe-live`) with dedicated live HUD and cancel rollback, HTTP/SSE WAV transcription, and tool/process context exclusion.

[tool_output_browser.py](../tests/tool_output_browser.py) covers Droid tool arguments and outputs on node/Hub: default wrapping, scrollable tail previews, wheel access, full expansion and collapse in wide/light and narrow/dark views.

[codex_sdk_model_queue_browser.py](../tests/codex_sdk_model_queue_browser.py) covers immediate Codex
model/effort/mode/tier/permission changes without SEND, delayed native confirmation,
rejection and queue/steer without stale overrides on node/Hub, desktop/mobile.

[native_sdk_selection_browser.py](../tests/native_sdk_selection_browser.py) covers Grok/Agy/OpenCode/Claude
immediate model/effort/mode/permission/Fast/agent changes and delayed confirmation,
including rejection, preserved drafts and no stale send overrides, desktop/mobile.
Both use private synthetic peers; `--screenshots DIR` records full pages.

[native_sdk_receipt_browser.py](../tests/native_sdk_receipt_browser.py) covers four native SDKs sending
input, compact accepted receipts without duplicate text, failure recovery and
cancellation, on desktop/mobile in dark/light themes. `--screenshots DIR` records full pages.

[bug_report_shutdown_browser.py](../tests/bug_report_shutdown_browser.py) uses Chromium and a private fake
Claude worker. It submits through the report dialog, sends SIGTERM while the
node captures diagnostics, then opens the retained worker after restart and
checks the preserved prompt, idempotent report replay and one bundle/launch.

[claude_ownership_browser.py](../tests/claude_ownership_browser.py) uses native presence records and private SDK
creation receipts in node/Hub Chromium: bare-CLI identity and session switches,
stale/reused/dead PIDs, and CLI startup after stopping an empty SDK session.
`--screenshots DIR` captures desktop/light and mobile/dark states.

[sdkhost_install_browser.py](../tests/sdkhost_install_browser.py) 用私有部署目录和假 Claude CLI，验证 Unix
节点缺少 sdkhost 时发布在上传前失败，以及仅补装宿主后本机/Hub 新建模型目录
可重试、选择模型与强度。覆盖宽屏明色、窄屏暗色；不创建原生模型回合。
`--sdkhost PATH` 指定待验证的宿主产物，`--screenshots DIR` 保存完整页面。

[frontend_search_state_browser.py](../tests/frontend_search_state_browser.py) 使用合成会话和隔离服务，通过桌面及手机实际输入、
点击和重载验证搜索的单一状态：本地筛选/全文结果切换、各选项请求与持久化、Esc
取消后迟到 NDJSON 响应不恢复结果，以及桌面已展开正文的 DOM 和滚动身份保持。

Frontend performance regressions also run as ordinary browser suites:

- [cold_history_browser.py](../tests/cold_history_browser.py): six sources on node/Hub, cold window rendering while
  runtime discovery is held, read-only actions, discovery failure and CPU profiles.
- `conversation_performance_browser`: click to expand a lazy tool group,
  append synthetic native history, cancel a backtracking regex and search again.
- `render_assets_browser` opens ordinary, formula and code sessions, checks mixed
  language results, expands 16,000 lines while the server highlighting request is
  held and verifies the complete highlighted source after the response and collapse.
- `sidebar_select_scroll_browser` additionally checks unchanged DOM identity,
  incremental membership, collapsed groups and overlapping list polls.
- `terminal_selection_browser` additionally checks a 5,000-line synthetic PTY
  history, cancellable lookup, bounded derived cell caching, resizing without
  losing the oldest history, and recovery from an optional renderer load failure.

## Diagnostics and interaction cases

[audit_delivery_browser.py](../tests/audit_delivery_browser.py) drives navigation during HTTP, network,
timeout and beacon refusal faults, then checks persisted cumulative receipts.

[runtime_log_fault_browser.py](../tests/runtime_log_fault_browser.py) drives navigation under normal, failing
and blocked runtime sinks and verifies shutdown and flush independently.

[audit_shutdown_browser.py](../tests/audit_shutdown_browser.py) types into a private shell, blocks only its
audit file sink, stops the node within a deadline, reconnects through the real
console after restart and independently checks both commands in the shell ledger.

[startup_actions_browser.py](../tests/startup_actions_browser.py) holds the later terminal script, clicks a
native session and checks the fixture answer before releasing that script; a
second session click verifies normal initialization without missing helpers.

[sidebar_input_browser.py](../tests/sidebar_input_browser.py) reaches first/last sidebar rows with wheel
input, drags the divider by mouse and touch, checks reload persistence, cancels
a touch drag, scrolls by touch and expands the sidebar with Tab/Enter.

[trash_interactions_browser.py](../tests/trash_interactions_browser.py)
uses real pointer and keyboard confirmation controls for delete, restore,
conflict retry, purge and cancellation. Private native files and recycle-bin
manifests independently verify the outcomes, including wide/narrow dismissal.

[terminal_log_volume_browser.py](../tests/terminal_log_volume_browser.py)
types through a real isolated console, verifies private shell receipts and
pagehide summary persistence, and records on/off latency and event/byte totals.

[cli_diagnostics_browser.py](../tests/cli_diagnostics_browser.py)
submits a private fake OpenCode session through the new-session dialog, verifies
failed CLI output is absent from runtime diagnostics, then retries successfully.

[regex_worker_browser.py](../tests/regex_worker_browser.py)
drives regex input, injected Worker failure, visible error, Enter retry and
Escape at wide and narrow widths, checking persisted metadata-only diagnostics.

[hub_diagnostics_browser.py](../tests/hub_diagnostics_browser.py)
uses two private nodes and a Hub, real machine settings controls, persisted
registry assertions and legacy/current log retention checks.

[diagnostic_retention_browser.py](../tests/diagnostic_retention_browser.py)
drives actual page navigation and session selection against a private server.
It checks mixed-age/numbered segments, 24-hour boundaries, idle cleanup, restart,
cleanup and sink failure, protected evidence, and records enabled/disabled audit
navigation timings. Artifacts are under `target/diagnostic-retention/`. These
timings are observations, not a claim of equivalent performance.

### Remaining UI operation scenarios

The `remaining_ui_*_browser.py` suites are discovered automatically. Each uses
private fixtures and writes a failure-safe `result.json` with explicit operation
IDs and observed results; an ID does not imply untested state combinations.

- [Composer](../tests/remaining_ui_composer_browser.py),
  [composer state](../tests/remaining_ui_composer_state_browser.py),
  [restart](../tests/remaining_ui_restart_browser.py) and
  [model pickers](../tests/remaining_ui_models_browser.py): native clipboard/file
  chooser/drop, durable drafts, quotes, unsaved refresh, fake CLI questions,
  failed-launch restart and local report receipts.
- [Sidebar](../tests/remaining_ui_sidebar_browser.py),
  [shell](../tests/remaining_ui_shell_browser.py),
  [relations](../tests/remaining_ui_relations_browser.py) and
  [lifecycle](../tests/remaining_ui_lifecycle_browser.py): keyboard/touch menus,
  settings, node scopes, parent visibility, ambiguous links and deletion.
- [Conversation](../tests/remaining_ui_conversation_browser.py),
  [history recovery](../tests/remaining_ui_history_browser.py) and
  [media](../tests/remaining_ui_media_browser.py): real scroll endpoints,
  tool/diff/search controls, cancellation before the first history page returns,
  stale cursors, offline recovery, media continuation and download retry.
- [Terminal inputs](../tests/remaining_ui_terminal_browser.py),
  [terminal state](../tests/remaining_ui_terminal_state_browser.py) and
  [exit/cleanup](../tests/remaining_ui_exit_browser.py): independent fake CLI byte
  receipts, native paste, selection, wheel protocols, lease refusal/acceptance,
  persistent split layout, final-screen scrolling and exact private process stop.
- [Pending tasks](../tests/remaining_ui_tasks_browser.py) covers task recovery and withdrawal.
  See [SSH peer migration](validation.md#ssh-peer-migration) for cross-machine validation.

Injected HTTP errors establish frontend failure handling only. OS IME candidate
windows, native application destinations and browser installation prompts are
not claimed as automated coverage. The unknown-input notice currently contains
text only; its terminal fallback is the existing title-bar action, not a separate
notice button. These suites do not replace runtime retention/performance suites.

## Runtime and input checks

Related independently maintained suites are [content input](../tests/content_input_browser.py)
for embedded-view native touch/keyboard/scrollbars, and

[runtime layers](../tests/runtime_layers_browser.py) for browser-driven private
CLI survival, runtime retention and sink faults.

[Runtime maintenance](../tests/runtime_final_review_browser.py) covers private
multi-host maintenance, abandoned scratch recovery and independent process
lifetimes, including service restart and cleanup after a host exits.

[Retained log writes](../tests/runtime_retained_browser.py) uses Linux inotify
while opening real history in Chromium, verifying that two cold maintenance
starts create no scratch copy for retained-only logs.
Draft sync additionally imports 2,000 old draft records, observes per-record
SQLite updates, and checks that same-value saves do not write the WAL.

[HTTP contexts](../tests/http_context_browser.py) uses a private hostname mapped
to loopback to exercise a genuinely insecure HTTP origin, alongside secure
loopback. It creates a session and deletes/restores a private session tree at
wide and narrow widths, checking durable receipts and browser/server log
correlation. The insecure case asserts that `crypto.randomUUID` is unavailable;
ordinary localhost tests alone do not cover that environment.

[气泡间距](../tests/bubble_spacing_browser.py) 覆盖节点／Hub 的普通对话与 SDK 历史，在宽窄屏、明暗主题中展开／收起长消息、工具输出、文件差异和事件详情，验证内部滚动后的上下留白。

[Input hit regression](../tests/input_hit_browser.py) checks named peer controls,
real pointer hits before editing, wheel reachability of long error states,
wide/narrow viewports and interface scaling. Relation saves are checked against
private metadata and reload; failed launches retry into a private fake CLI;
settings and filtering retain their business results. The long-error case also
regresses the new-session dialog missing from scale-aware sizing.
Explicit helpers in
[input hit fixtures](../tests/input_hit_fixtures.py) also guard existing group,
relation, model, continuation, question, search and settings inputs without
patching Playwright APIs or treating native selectors/popovers as peer overlap.

## Source-specific checks

Agy 原生子代理归属：[agy_nesting_browser.py](../tests/agy_nesting_browser.py)，
私有原生目录与 Chromium 验证父子链、历史增量、父关系变更、刷新重启及宽窄明暗画面。

[Agy 原生附件](../tests/agy_media_browser.py) 在节点与 Hub 的普通历史、SDK 历史中
点击 JSON／音频附件，验证预览、播放、下载、混合图片、增量、失效引用及宽窄明暗画面。

Kiro 原生引导：[kiro_steer_browser.py](../tests/kiro_steer_browser.py) 覆盖节点与 Hub 的普通排队、Ctrl+Enter／点击引导及失败草稿保留。

Kiro 停止：[kiro_stop_browser.py](../tests/kiro_stop_browser.py) 在约 1 MB/s 限速下，对载入 3 MB 历史的会话流式输出时点击停止，节点与 Hub 均须 5 秒内收起停止键并显示已中断，实时帧小于 1 MB，历史回合各显示一次。

Codex 直接引导：[codex_sdk_steer_browser.py](../tests/codex_sdk_steer_browser.py) 覆盖节点／Hub、键盘／点击入口、原生拒绝、回合结束竞争、草稿与丢回执去重。

[Droid 高级操作](../tests/droid_actions_browser.py) covers rename, settings, fork and compact through Node/Hub Chromium.

[Droid 引导](../tests/droid_steer_browser.py) covers Node/Hub running-turn steering, queue conversion, attachments, drafts and uncertain delivery without replay.

[Agy 引导](../tests/agy_steer_browser.py) covers Node/Hub running-turn steering, `queue_steer` promotion, attachment paths, draft preservation, node restart recovery, and uncertain delivery without replay.

[Droid 子代理历史](../tests/droid_children_browser.py) covers native parent identity, history navigation and fork separation.

[Droid 文件回退](../tests/droid_rewind_browser.py) covers Node/Hub selective native file restore/delete, cancellation, preserved source history and idempotent receipts.

[Droid 活动通知](../tests/droid_activity_browser.py) covers native child navigation, hooks, MCP, mission and detached background activity in Node/Hub Chromium.

[Droid CLI 设置与版本](../tests/droid_clients_browser.py) covers model/effort selection, process-local settings and native update checks in Node/Hub Chromium.

[Droid 跨平台写者](../tests/droid_writers_browser.py) covers explicit resume identities, native log timestamps, unresolved cwd and conflicting writers through browser recovery.

[SDK 发送队列故障](../tests/sdk_outbox_browser.py)使用私有假 CLI，通过审批按钮验证
Claude、CodeBuddy、Droid 的 outbox 落盘失败不会发送原生回答，审批保持待处理；
恢复写入后重试只发送一次，重载保持回执。
