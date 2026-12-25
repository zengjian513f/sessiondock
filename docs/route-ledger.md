# HTTP route ledger

Use this table to find the [node handler](../crates/sessiondock/src/api/mod.rs)
or [Hub dispatcher](../crates/sessiondock/src/api/hub.rs). Enabled operations depend on
[capabilities](capabilities.md), the selected node and the caller's authorization.
The private transfer routes require an authenticated node connection.

Run `python3 tests/route_ledger.py --json` to compare registered paths with this table.
The frontend column comes from string literals. It also picks up URL prefixes and
[Labdesk](metadata.md) requests, so verify those matches at the call site.

| Area | Interfaces | Status |
| --- | --- | --- |
| Base | GET `/api/health`, `/api/meta`, `/api/nodes`; static pages | current |
| Sessions | GET `/api/sessions`, `/api/messages/{uid}`, `/api/messages/{uid}/page`, `/api/messages/{uid}/media-page`, `/api/session/input-history` | current |
| Retained session links | POST `/api/sessions/resolve` (node point lookup; Hub completed-transfer lineage) | current |
| Cleanup counts | GET `/api/sessions/cleanup-counts` (numeric age buckets only, node and Hub; no scan on read) | current |
| Background unread | POST `/api/sessions/unread` (read-only cursor summaries, node-scoped through Hub) | current |
| Sync and search | GET `/api/events` (lightweight UI changes), `/api/watch`, `/api/search` (including `progress=1` NDJSON) | current |
| Session resources | GET `/api/resources`, `/api/session/resources` (`uid`, `scope=direct` or `inclusive`); POST `/api/resources/compact` (node-side aggregation for Hub reads); POST `/api/session/resources/probe`, `/api/resources/probe`; GET/POST `/api/process-links` | shared collector; session view resolves opaque UI UID to native identity, Hub aggregates execution nodes; link writes require node authentication |
| Account quotas | GET `/api/quotas`; POST `/api/quotas/refresh` (node-scoped through Hub; [contract](quotas.md)) | snapshot reads and manual refresh |
| Cycle usage | GET `/api/usage`; POST `/api/usage/refresh`, `/api/usage/settings` (node-scoped through Hub; [contract](quotas.md)) | incremental native accounting and periodic refresh |
| Launch identity | GET `/api/launch/identity`, `/api/session/caller` | [parent selection](metadata.md#创建时指定父会话) |
| One-shot tasks | POST `/api/exec/create`, `/api/exec/ack` · GET `/api/exec/status`, `/api/exec/output` | [exec](session-cli.md#新建及首次派活) |
| Relationships | GET `/api/session/info`, `/api/session/relations/hints`, `/api/sessions/relations` · POST `/api/session/predecessor` | [metadata](metadata.md) |
| Runtime state | GET `/api/live`, `/api/term/list`, `/api/session/runtime`, `/api/session/submission` | capability-gated |
| Preferences and timeline | GET/POST `/api/groups`, POST `/api/session/group`, `/api/session/star`, `/api/session/nest`, `/api/sessions/fork-visibility` | capability-gated |
| Selected moves | POST `/api/session/transfer/tree`, `/api/session/clone/plan`, `/api/session/clone`, `/api/session/clone/cancel`, `/api/session/clone/progress`; Hub POST `/api/session/transfer/start`, `/api/session/transfer/clone`, `/api/session/transfer/cancel`, `/api/session/transfer/progress`; GET `/api/session/transfers`, `/api/session/frozen` | capability-gated |
| Private transfer channel | POST `/api/session/transfer/manifest`, `/api/session/transfer/check`, `/api/session/transfer/reserve`, `/api/session/transfer/export`, `/api/session/transfer/receive`, `/api/session/transfer/status`, `/api/session/transfer/release` | authenticated node listener only |
| Private move handoff | POST `/api/session/transfer/freeze`, `/api/session/transfer/abort`, `/api/session/transfer/interrupt`, `/api/session/transfer/work`, `/api/session/transfer/switch`, `/api/session/transfer/activate`, `/api/session/transfer/retire` | authenticated node listener only |
| Private SCP channel | POST `/api/session/transfer/scp/prepare`, `/api/session/transfer/scp/receive`, `/api/session/transfer/scp/settle`, `/api/session/transfer/scp/release` | [transport](session-transport.md) |
| Creation and control | POST `/api/term/check-dirs`, `/api/term/create`, `/api/term/takeover`, `/api/term/kill`, `/api/term/bind`, `/api/term/discard`, `/api/session/stop`, `/api/session/freeze`; GET `/api/term/complete-dir`, `/api/term/models` | capability-gated |
| Agent CLI versions | GET `/api/clients`; POST `/api/clients/update` (machine settings) | capability-gated |
| Shell environment | GET `/api/shell-env` (node status; Hub aggregates online nodes into `nodes`), POST `/api/shell-env/restart` | capability-gated |
| Terminal transport | POST `/api/term/claim`, `/api/term/send`, `/api/term/scroll`; WS `/api/term/attach` (`mode=grid` streams the server grid); GET `/api/term/grid/history` | capability-gated |
| Terminal final screen | GET `/api/term/final` (an exited session's last screen, read-only, no lease) | capability-gated |
| Files and media | POST `/api/session/resolve-files`, `/api/session/attachment`; GET `/api/session/file`, `/api/media/{token}` | capability-gated |
| Conversation drafts | GET/POST `/api/session/conversation` · GET `/api/session/conversation/drafts`, `/api/session/conversation/complete-path` · POST `/api/session/conversation/import` | [drafts](conversation.md) |
| Delivery | POST `/api/session/conversation/send`, `/api/session/conversation/check`, `/api/session/conversation/restart`, `/api/session/conversation/queued/dismiss` | [SEND](conversation.md) |
| Staging | GET/POST `/api/session/conversation/attachment` · GET `/api/session/conversation/attachment/status` · POST `/api/session/conversation/attachment/discard` | [files](files.md) |
| Highlighting | POST `/api/syntax/highlight` | current |
| Voice input | GET `/api/voice/models`, POST `/api/voice/transcribe`, WS `/api/voice/realtime` (OpenAI, Google AI Studio & OpenRouter live model discovery, HTTP/SSE and real-time WebSocket transcription; Hub forwards to an online `voice_input`-capable node or uses local config) | capability-gated |
| Web IME | GET `/api/ime/status`, `/api/ime/scheme`, `/api/ime/user-words`, `/api/ime/context`, POST `/api/ime/compose`, `/api/ime/commit`, PUT `/api/ime/context`, DELETE `/api/ime/user-words`, `/api/ime/context/{scope}`, WS `/api/ime/ws` (Pinyin Jiajia double-pinyin proxy to `SESSIONDOCK_IME_URL` / `<prefix>/etc/ime.json`; Hub serves local upstream or forwards to an online node) | capability-gated |
| Native SDK | POST `/api/native-sdk/{method}` · GET `/api/native-sdk/events` (SSE) | [methods, identity and events](native-sdk.md#http-与事件) |
| Codex SDK lifecycle | POST `/api/codex-sdk/create`, `/api/codex-sdk/open`, `/api/codex-sdk/record-launches`, `/api/codex-sdk/stop`, `/api/codex-sdk/discard` · GET `/api/codex-sdk/events` (SSE) | [Codex](codex-sdk.md) |
| Codex input | POST `/api/codex-sdk/turn`, `/api/codex-sdk/queue`, `/api/codex-sdk/interrupt`, `/api/codex-sdk/respond` | capability-gated |
| Codex controls | POST `/api/codex-sdk/controls/settings`, `/api/codex-sdk/controls/shell`, `/api/codex-sdk/goal/get`, `/api/codex-sdk/goal/set`, `/api/codex-sdk/goal/clear` · GET `/api/codex-sdk/models` | capability-gated |
| Codex actions | POST `/api/codex-sdk/turns`, `/api/codex-sdk/fork`, `/api/codex-sdk/rename`, `/api/codex-sdk/revert`, `/api/codex-sdk/compact`, `/api/codex-sdk/review` | capability-gated |
| Codex usage | GET `/api/codex-sdk/limits`, `/api/codex-sdk/recorded-usage` · POST `/api/codex-sdk/reset-credit` | capability-gated |
| Tree deletion | POST `/api/session/tree/plan`, `/api/session/tree/delete`, `/api/session/tree/progress` | [trash](trash.md) |
| Trash | DELETE `/api/session/{uid}`; POST `/api/sessions/delete`, `/api/trash/restore`, `/api/trash/purge`; GET `/api/trash` | capability-gated |
| Diagnostics | POST `/api/audit/browser`, `/api/bug-report`, `/api/bug-report/capture` | capability-gated |
| Hub | POST `/api/nodes/order`, `/api/nodes/{nid}/display` · ANY `/api/nodes/{nid}/api/{*path}` | [Hub](hub.md) |
