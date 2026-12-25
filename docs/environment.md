# Environment variables

The tables summarize settings read by [the node](../crates/sessiondock/src/config.rs)
and [the Hub](../crates/sessiondock/src/hub_config.rs). See [session roots](read-model.md#读取目录与默认值)
for discovery under `HOME` and explicit opt-outs. Settings are optional individually.
The [node listener](hub.md) needs bind, token, node ID and peer networks together.
[Bug reports](bug-report.md) need both directory and repository.
The Hub needs `SESSIONDOCK_HUB_NODES` when `HOME` is unset.

Regenerate with `python3 tests/env_reference.py --write`.

## Node service (`sessiondock`, `Config::from_env`)

| Variable | Field | Configuration notes | Docs |
| --- | --- | --- | --- |
| `SESSIONDOCK_RESOURCE_AGENT_MODE` | `resource_agent_enabled` | Auto connects to a configured collector; off retains process polling only | [process-links.md](process-links.md), [resource-agent.md](resource-agent.md) |
| `SESSIONDOCK_BUG_REPORT_WORKER` | `bug_report_worker` | Saving diagnostics does not implicitly authorize a CLI worker | [bug-report.md](bug-report.md), [capabilities.md](capabilities.md) |
| `SESSIONDOCK_BIND` | `bind` | Loopback address, default `127.0.0.1:8741` | [hub.md](hub.md), [runbook-dev.md](runbook-dev.md) |
| `SESSIONDOCK_WEB_DIR` | `web_dir` | Asset directory, default `web` | [deploy-hub.md](deploy-hub.md), [hub.md](hub.md), [release.md](release.md), [runbook-dev.md](runbook-dev.md) |
| `SESSIONDOCK_CLAUDE_ROOT` | `roots.claude` | Nonempty when set, missing directory allowed | [liveness.md](liveness.md), [read-model.md](read-model.md) |
| `SESSIONDOCK_CODEX_ROOT` | `roots.codex` | Nonempty when set, missing directory allowed | [codex-names.md](codex-names.md), [read-model.md](read-model.md) |
| `SESSIONDOCK_GROK_ROOT` | `roots.grok` | Nonempty when set, missing directory allowed | [read-model.md](read-model.md) |
| `SESSIONDOCK_OPENCODE_ROOT` | `roots.opencode` | Nonempty when set, missing directory allowed | [opencode.md](opencode.md) |
| `SESSIONDOCK_AGY_ROOT` | `roots.agy` | Nonempty when set, missing directory allowed | [agy.md](agy.md), [read-model.md](read-model.md), [session-move.md](session-move.md) |
| `SESSIONDOCK_KIRO_ROOT` | `kiro_native_root` | Empty disables discovery, missing directory allowed | [kiro.md](kiro.md), [read-model.md](read-model.md) |
| `SESSIONDOCK_CODEBUDDY_ROOT` | `roots.codebuddy` | Empty disables discovery, missing directory allowed | [codebuddy.md](codebuddy.md), [read-model.md](read-model.md) |
| `SESSIONDOCK_DROID_ROOT` | `roots.droid` | Empty disables discovery, missing directory allowed | [droid-sdk.md](droid-sdk.md), [read-model.md](read-model.md) |
| `SESSIONDOCK_OMP_ROOT` | `roots.omp` | Empty disables discovery, missing directory allowed | [omp-sdk.md](omp-sdk.md), [omp.md](omp.md), [read-model.md](read-model.md) |
| `SESSIONDOCK_PTYHOST_DIR` | `ptyhost_dir` | Opt-in isolated terminal transport, must point to an existing directory | [capabilities.md](capabilities.md), [lifecycle-http.md](lifecycle-http.md), [processes.md](processes.md), [runbook-dev.md](runbook-dev.md), [terminal-ownership.md](terminal-ownership.md) |
| `SESSIONDOCK_STATE_DIR` | `state_dir` | SessionDock-owned preferences and grants, must point to an existing directory | [agy.md](agy.md), [capabilities.md](capabilities.md), [claude-sdk.md](claude-sdk.md), [codex-sdk.md](codex-sdk.md), [diagnostics.md](diagnostics.md), [logging.md](logging.md), [metadata.md](metadata.md), [quotas.md](quotas.md), [runbook-dev.md](runbook-dev.md) |
| `SESSIONDOCK_KIRO_PROJECTION_ROOT` | `roots.kiro` | Defaults to `kiro-catalog` under the private state directory | [kiro.md](kiro.md) |
| `SESSIONDOCK_LIFECYCLE_DIR` | `lifecycle_dir` | Creation receipts directory | [capabilities.md](capabilities.md), [lifecycle-http.md](lifecycle-http.md) |
| `SESSIONDOCK_LAUNCHER_CONFIG` | `launcher_config` | Server-owned adapter/launcher JSON, not browser input | [lifecycle-http.md](lifecycle-http.md) |
| `SESSIONDOCK_AUDIT_DIR` | `audit_dir` | Directory for browser diagnostics JSONL | [capabilities.md](capabilities.md), [deploy-hub.md](deploy-hub.md), [diagnostics.md](diagnostics.md), [hub.md](hub.md), [logging.md](logging.md) |
| `SESSIONDOCK_TRASH_DIR` | `trash_dir` | Directory for the session recycle bin | [trash.md](trash.md) |
| `SESSIONDOCK_CODEX_INDEX` | `codex_index` | Names file; defaults beside the configured Codex sessions root | [codex-names.md](codex-names.md) |
| `SESSIONDOCK_CODEX_APP_SERVER` | `codex_app_server` | Codex app-server control socket: a socket path, or `off` | [codex-sdk.md](codex-sdk.md) |
| `SESSIONDOCK_NATIVE_SDKS` | `native_sdk_enabled` | `SESSIONDOCK_NATIVE_SDKS=off` keeps configured CLI profiles in their ordinary terminal mode | [native-sdk.md](native-sdk.md) |
| `SESSIONDOCK_PROC_ROOT` | `proc_root` | Process table to scan; `/proc` by default and a synthetic tree in tests | [liveness.md](liveness.md), [process-links.md](process-links.md) |
| `SESSIONDOCK_GROK_ACTIVE` | `grok_active` | Optional override for `~/.grok/active_sessions.json` | [liveness.md](liveness.md) |
| `SESSIONDOCK_OPENCODE_DB` | `opencode_db` | OpenCode's session database (`opencode.db`), opened read-only and mirrored into `roots.opencode` (`sessions::opencode`) | [opencode.md](opencode.md) |
| `SESSIONDOCK_AGY_HOME` | `agy_home` | Agy native data directory, read-only; paired with the private agy mirror root | [agy.md](agy.md), [lifecycle-http.md](lifecycle-http.md), [liveness.md](liveness.md), [read-model.md](read-model.md), [session-move.md](session-move.md) |
| `SESSIONDOCK_AGY_TRANSCRIPT_HOME` | `agy_transcript_home` | Explicit read-only fallback for full transcripts of catalogued Agy sessions | [agy.md](agy.md), [session-move.md](session-move.md) |
| `SESSIONDOCK_SHELL_ENV_COMMAND` | `shell_env_command` | Login-shell wrapper the service itself was started through (`SESSIONDOCK_SHELL_ENV_COMMAND`); enables `/api/shell-env` | [shell-env.md](shell-env.md) |
| `SESSIONDOCK_SHELL_ENV_WATCH` | `shell_env_watch` | Startup files whose change triggers an immediate recheck (`SESSIONDOCK_SHELL_ENV_WATCH`, `:`-separated) | [shell-env.md](shell-env.md) |
| `SESSIONDOCK_NODE_BIND` | `node_bind` | Second listener for Hub traffic | [deploy-hub.md](deploy-hub.md), [deploy-macos.md](deploy-macos.md), [hub.md](hub.md), [security-model.md](security-model.md) |
| `SESSIONDOCK_NODE_TOKEN_FILE` | `node_token_file` | Shared hub credential (`--node-token-file`): 32–256 chars of `[A-Za-z0-9._~+/=-]`, read once at startup, never printed | [hub.md](hub.md) |
| `SESSIONDOCK_NODE_ID_FILE` | `node_id_file` | Persistent node identity (`--node-id-file`): 32 hex, minted `O_EXCL` 0600 on first start; an existing file is only read | [files.md](files.md), [hub.md](hub.md), [metadata.md](metadata.md), [process-links.md](process-links.md), [resource-agent.md](resource-agent.md) |
| `SESSIONDOCK_BUG_REPORT_DIR` | `bug_report_dir` | Directory for bug-report bundles | [bug-report.md](bug-report.md), [capabilities.md](capabilities.md) |
| `SESSIONDOCK_BUG_REPORT_REPO` | `bug_report_repo` | The repository a bug-report worker investigates: the worker's cwd and the parent of `sessiondock_attachments/` | [bug-report.md](bug-report.md) |
| `SESSIONDOCK_SEARCH_CACHE_DIR` | `search_cache_dir` | Persistent search-text cache (`docs/read-model.md` "搜索") | [architecture.md](architecture.md), [read-model.md](read-model.md), [runbook-dev.md](runbook-dev.md) |
| `SESSIONDOCK_SEARCH_CACHE_BYTES` | `search_cache_bytes` | Byte cap of the on-disk search-text cache, least recently used entries evicted first (`SESSIONDOCK_SEARCH_CACHE_BYTES`, default 1 GiB) | [read-model.md](read-model.md) |
| `SESSIONDOCK_SEARCH_FOLD_BYTES` | `search_fold_bytes` | Byte cap of the resident case-folded copies of cached bodies that the search prefilter reads, least recently used evicted first (`SESSIONDOCK_SEARCH_FOLD_BYTES`, default 128 MiB) | [read-model.md](read-model.md) |
| `SESSIONDOCK_SEARCH_WORKERS` | `search_workers` | Parse slots the search-text producer may use at once, shared by all searches; independent of the read worker pool (`SESSIONDOCK_SEARCH_WORKERS`, default `clamp(cpus/2, 2, 8)`) | [architecture.md](architecture.md), [read-model.md](read-model.md) |
| `SESSIONDOCK_PUBLIC_HOSTS` | `public_hosts` | Exact public authorities an authenticating reverse proxy forwards (`Host $http_host`); the Host gate accepts them beside loopback and keys Origin on them | [deploy-hub.md](deploy-hub.md), [hub.md](hub.md) |
| `SESSIONDOCK_HOSTNAME` | `hostname` | The name the page, `<title>`, `/api/meta` and `/api/nodes` show for this machine: `SESSIONDOCK_HOSTNAME` when set, else the system host name, else `SessionDock` | [runbook-dev.md](runbook-dev.md) |
| `SESSIONDOCK_NODE_PEERS` | `node_peers` | Source networks the node listener accepts (strict CIDR list); every other peer is 403 before the token is looked at | [hub.md](hub.md) |
| `SESSIONDOCK_READ_WORKERS` | `pools.read_workers` | Shared blocking readers for lists, messages, pages, files, media and metadata writes (`SESSIONDOCK_READ_WORKERS`, at least 1; default `clamp(available_parallelism / 2, 8, 32)`) | [architecture.md](architecture.md) |
| `SESSIONDOCK_HISTORY_PAGE_EVENTS` | `pools.history_page_events` | Events per history page (`SESSIONDOCK_HISTORY_PAGE_EVENTS`, at least 1; default 2000) | [history-pages.md](history-pages.md) |
| `SESSIONDOCK_ASYNC_WORKERS` | `pools.async_workers` | Async runtime worker threads (`SESSIONDOCK_ASYNC_WORKERS`, at least 1; default `clamp(available_parallelism / 8, 4, 16)`): the HTTP reactor is not CPU-bound, and every thread is another malloc arena | [architecture.md](architecture.md) |
| `SESSIONDOCK_CACHE_ENTRIES` | `pools.cache_entries` | Parsed-file / view LRU entries (`SESSIONDOCK_CACHE_ENTRIES`, default 16); zero disables retained entries | [append-cache.md](append-cache.md), [read-model.md](read-model.md) |
| `SESSIONDOCK_VIEW_CACHE_MB` | `pools.view_cache_mb` | Serialized message bytes plus resident embedded images the view LRU keeps (`SESSIONDOCK_VIEW_CACHE_MB`, default 128) | [append-cache.md](append-cache.md), [read-model.md](read-model.md) |
| `SESSIONDOCK_AST_CACHE_MB` | `pools.ast_cache_mb` | Estimated resident bytes of decoded ASTs kept for append reuse (`SESSIONDOCK_AST_CACHE_MB`, default 64; 0 disables reuse) | [append-cache.md](append-cache.md), [read-model.md](read-model.md) |
| `SESSIONDOCK_FILE_ROOTS` | `file_roots` | Legacy file-root values retained for configuration compatibility; they do not authorize or confine authenticated file reads | [files.md](files.md) |
| `SESSIONDOCK_FILE_WRITE_ROOTS` | `file_write_roots` | Legacy write-root values may enable the write service for configuration compatibility; they do not authorize or confine target paths | [files.md](files.md) |

## Hub (`sessiondock-hub`, `HubConfig::from_env`)

| Variable | Field | Configuration notes | Docs |
| --- | --- | --- | --- |
| `SESSIONDOCK_HUB_SNAPSHOT_INTERVAL_SECS` | `snapshot_interval` | SESSIONDOCK_HUB_SNAPSHOT_INTERVAL_SECS: maximum periodic save frequency | [hub.md](hub.md) |
| `SESSIONDOCK_HUB_BIND` | `bind` | `SESSIONDOCK_HUB_BIND`, default `127.0.0.1:8742`; loopback only | [deploy-hub.md](deploy-hub.md), [hub.md](hub.md) |
| `SESSIONDOCK_PUBLIC_HOSTS` | `public_hosts` | `SESSIONDOCK_PUBLIC_HOSTS`: authorities accepted besides loopback when the hub page sits behind the authenticated reverse proxy (same rule and parser as the node, `config::parse_public_hosts`) | [deploy-hub.md](deploy-hub.md), [hub.md](hub.md) |
| `SESSIONDOCK_HUB_NODES` | `nodes_file` | `SESSIONDOCK_HUB_NODES`: the registry file (`hub-nodes.json`) | [deploy-hub.md](deploy-hub.md), [hub.md](hub.md) |
| `SESSIONDOCK_HUB_CACHE_DIR` | `cache_dir` | `SESSIONDOCK_HUB_CACHE_DIR`: offline session snapshots; default `hub-cache` next to the registry file | [deploy-hub.md](deploy-hub.md), [hub.md](hub.md) |
| `SESSIONDOCK_HUB_NETWORKS` | `networks` | `SESSIONDOCK_HUB_NETWORKS`: CIDR list a node may be registered from | [deploy-hub.md](deploy-hub.md), [hub.md](hub.md) |
| `SESSIONDOCK_WEB_DIR` | `web_dir` | `SESSIONDOCK_WEB_DIR`, default `web`; served in hub mode | [deploy-hub.md](deploy-hub.md), [hub.md](hub.md), [release.md](release.md), [runbook-dev.md](runbook-dev.md) |
| `SESSIONDOCK_AUDIT_DIR` | `audit_dir` | `SESSIONDOCK_AUDIT_DIR`: where `hub.node.*.changed` records go; unset keeps the hub silent about display/order changes | [capabilities.md](capabilities.md), [deploy-hub.md](deploy-hub.md), [diagnostics.md](diagnostics.md), [hub.md](hub.md), [logging.md](logging.md) |
| `SESSIONDOCK_HUB_TRANSFER_CONFIG` | `transfer_policy` | SESSIONDOCK_HUB_TRANSFER_CONFIG: optional JSON data-path policy; unset uses Hub relay | [deploy-hub.md](deploy-hub.md), [session-transport.md](session-transport.md) |

## Optional browser integrations (node and Hub)

Read by `integrations.rs`; an unset or empty URL disables the integration.

| Variable | Default | Behavior |
| --- | --- | --- |
| `SESSIONDOCK_LABDESK_URL` | unset | Research panel API and deep-link base; see [metadata](metadata.md). |
| `SESSIONDOCK_FILEDOCK_URL` | unset | External directory browser base; builtin single-file reads remain available; see [files](files.md). |


## Resource collector runtime

These settings are read by `runtime/process_links.rs` and the shared
`process-links` client. They do not start or configure the collector service.

| Variable | Default / precedence | Behavior |
| --- | --- | --- |
| `SESSIONDOCK_RESOURCE_AGENT_SOCKET` | Overrides `RESOURCE_AGENT_SOCKET` | Node-specific Unix socket path; used when process discovery is configured and the path exists. |
| `RESOURCE_AGENT_SOCKET` | `/run/resource-agent/agent.sock` | Shared client socket path when no SessionDock override is set. |

With a synthetic proc root, the adapter does not contact the default
production collector unless one of these paths is explicitly configured.
An unavailable collector retains the polling attribution path; see
[process links](process-links.md#independent-linux-service).

## Cleanup counts

Read by `cleanup.rs` in both binaries; see [Hub cleanup counts](hub.md#定期清扫计数).

| Variable | Default | Behavior |
| --- | --- | --- |
| `SESSIONDOCK_CLEANUP_INTERVAL_SECS` | `10800` | Delay between numeric cleanup summaries; positive seconds, other values use the default. No candidate-list persistence. |

## Server log

Read once by `log.rs` in both binaries; see [logging](logging.md).

| Variable | Default | Behavior |
| --- | --- | --- |
| `SESSIONDOCK_LOG_REQUESTS` | `errors` | `all`: one line per `/api` request; `errors`: only 5xx answers and requests of 2 s or more; `off`: none. Any other value is `errors`. |
