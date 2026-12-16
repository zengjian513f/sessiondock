# HTTP route ledger

This is the compact route-family inventory used by `tests/route_ledger.py`.
It describes the standalone SessionDock product, not migration
progress. Concrete behavior and capability gates live in the module contracts
linked from [the documentation index](README.md).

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
| Runtime state | GET `/api/live`, `/api/term/list` | capability-gated |
| Preferences and timeline | GET/POST `/api/groups`, POST `/api/session/group`, `/api/session/star`, `/api/session/nest`, `/api/sessions/fork-visibility` | capability-gated |
| Selected moves | POST `/api/session/transfer/tree`, `/api/session/clone/plan`, `/api/session/clone`, `/api/session/clone/cancel`, `/api/session/clone/progress`; Hub POST `/api/session/transfer/start`, `/api/session/transfer/clone`, `/api/session/transfer/cancel`, `/api/session/transfer/progress`; GET `/api/session/transfers`, `/api/session/frozen` | capability-gated |
| Private transfer channel | POST `/api/session/transfer/manifest`, `/api/session/transfer/check`, `/api/session/transfer/reserve`, `/api/session/transfer/export`, `/api/session/transfer/receive`, `/api/session/transfer/status`, `/api/session/transfer/release` | authenticated node listener only |
| Private move handoff | POST `/api/session/transfer/freeze`, `/api/session/transfer/abort`, `/api/session/transfer/switch`, `/api/session/transfer/activate`, `/api/session/transfer/retire` | authenticated node listener only |
| Creation and control | POST `/api/term/create`, `/api/term/takeover`, `/api/term/kill`, `/api/term/bind`, `/api/term/discard`, `/api/session/stop`, `/api/session/freeze`; GET `/api/term/complete-dir`, `/api/term/models` | capability-gated |
| Agent CLI versions | GET `/api/clients`; POST `/api/clients/update` (machine settings) | capability-gated |
| Shell environment | GET `/api/shell-env` (node status; Hub aggregates online nodes into `nodes`), POST `/api/shell-env/restart` | capability-gated |
| Terminal transport | POST `/api/term/claim`, `/api/term/send`, `/api/term/scroll`; WS `/api/term/attach` (`mode=grid` streams the server grid); GET `/api/term/grid/history` | capability-gated |
| Terminal final screen | GET `/api/term/final` (an exited session's last screen, read-only, no lease) | capability-gated |
| Files and media | POST `/api/session/resolve-files`, `/api/session/attachment`; GET `/api/session/file`, `/api/media/{token}` | capability-gated |
| Conversation drafts | GET/POST `/api/session/conversation`; POST `/api/session/conversation/{send,check,restart,attachment,attachment/discard,queued/dismiss,import}`; GET `/api/session/conversation/drafts` | capability-gated |
| Voice input | GET `/api/voice/models`, POST `/api/voice/transcribe`, WS `/api/voice/realtime` (OpenAI, Google AI Studio & OpenRouter live model discovery, HTTP/SSE and real-time WebSocket transcription; Hub forwards to an online `voice_input`-capable node or uses local config) | capability-gated |
| Web IME | GET `/api/ime/status`, `/api/ime/scheme`, `/api/ime/user-words`, `/api/ime/context`, POST `/api/ime/compose`, `/api/ime/commit`, PUT `/api/ime/context`, DELETE `/api/ime/user-words`, `/api/ime/context/{scope}`, WS `/api/ime/ws` (Pinyin Jiajia double-pinyin proxy to `SESSIONDOCK_IME_URL` / `<prefix>/etc/ime.json`; Hub serves local upstream or forwards to an online node) | capability-gated |
| Codex SDK mode | POST `/api/codex-sdk/open`, `/api/codex-sdk/turn`, `/api/codex-sdk/interrupt`, `/api/codex-sdk/respond`, `/api/codex-sdk/reset-credit`; GET `/api/codex-sdk/events` (SSE), `/api/codex-sdk/models`, `/api/codex-sdk/limits` ([contract](codex-sdk.md)) | capability-gated |
| Trash | DELETE `/api/session/{uid}`; POST `/api/sessions/delete`, `/api/trash/restore`, `/api/trash/purge`; GET `/api/trash` | capability-gated |
| Diagnostics | POST `/api/audit/browser`, `/api/bug-report` | capability-gated |
| Hub | node registry and display settings; authenticated node proxy; HTTP/SSE/NDJSON/WS forwarding; UID/reference namespace conversion | hub mode |
