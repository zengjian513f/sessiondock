# Environment variables

This file is produced by `tests/env_reference.py`. Regenerate:

```sh
python3 tests/env_reference.py --write
```

The first two tables extract `Config::from_env` and `HubConfig::from_env`.
The runtime section documents resource collector settings read outside those
constructors; this is not an inventory of every environment variable read by CLIs.

## Node service (`sessiondock`, `Config::from_env`)

| Variable | Field | Required | Validation | Set by tests | Docs |
| --- | --- | --- | --- | --- | --- |
| `SESSIONDOCK_RESOURCE_AGENT_MODE` | `resource_agent_enabled` | no (default) | Auto connects to a configured collector; off retains process polling only; SESSIONDOCK_RESOURCE_AGENT_MODE must be auto or off | no | [process-links.md](process-links.md), [resource-agent.md](resource-agent.md) |
| `SESSIONDOCK_BUG_REPORT_WORKER` | `bug_report_worker` | no (default) | Saving diagnostics does not implicitly authorize a CLI worker; SESSIONDOCK_BUG_REPORT_WORKER must be true or false | no | [bug-report.md](bug-report.md), [capabilities.md](capabilities.md) |
| `SESSIONDOCK_BIND` | `bind` | no (default) | invalid SESSIONDOCK_BIND | isolated_server | [hub.md](hub.md), [runbook-dev.md](runbook-dev.md) |
| `SESSIONDOCK_WEB_DIR` | `web_dir` | no (default) |  | isolated_server | [deploy-hub.md](deploy-hub.md), [hub.md](hub.md), [release.md](release.md), [runbook-dev.md](runbook-dev.md) |
| `SESSIONDOCK_CLAUDE_ROOT` | `?` | no (default) | must not be empty; must be a directory | isolated_server | [liveness.md](liveness.md), [read-model.md](read-model.md) |
| `SESSIONDOCK_CODEX_ROOT` | `?` | no (default) | must not be empty; must be a directory | isolated_server | [codex-names.md](codex-names.md), [read-model.md](read-model.md) |
| `SESSIONDOCK_GROK_ROOT` | `?` | no (default) | must not be empty; must be a directory | isolated_server | [read-model.md](read-model.md) |
| `SESSIONDOCK_OPENCODE_ROOT` | `?` | no (default) | must not be empty; must be a directory | no | [opencode.md](opencode.md) |
| `SESSIONDOCK_AGY_ROOT` | `?` | no (default) | must not be empty; must be a directory | no | [agy.md](agy.md), [read-model.md](read-model.md) |
| `SESSIONDOCK_KIRO_ROOT` | `?` | no (default) |  | no | [kiro.md](kiro.md) |
| `SESSIONDOCK_CODEBUDDY_ROOT` | `?` | no (default) |  | no | [codebuddy.md](codebuddy.md) |
| `SESSIONDOCK_DROID_ROOT` | `?` | no (default) |  | no | [droid-sdk.md](droid-sdk.md) |
| `SESSIONDOCK_OMP_ROOT` | `?` | no (default) |  | no | [omp-sdk.md](omp-sdk.md), [omp.md](omp.md) |
| `SESSIONDOCK_PTYHOST_DIR` | `ptyhost_dir` | no (Option) | Opt-in isolated terminal transport; must not be empty; must be a directory | isolated_server | [capabilities.md](capabilities.md), [lifecycle-http.md](lifecycle-http.md), [processes.md](processes.md), [runbook-dev.md](runbook-dev.md), [terminal-ownership.md](terminal-ownership.md) |
| `SESSIONDOCK_STATE_DIR` | `state_dir` | no (Option) | SessionDock-owned preferences and grants; must not be empty; must be a directory | isolated_server | [agy.md](agy.md), [capabilities.md](capabilities.md), [claude-sdk.md](claude-sdk.md), [codex-sdk.md](codex-sdk.md), [diagnostics.md](diagnostics.md), [frontend-migration-surfaces.md](frontend-migration-surfaces.md), [logging.md](logging.md), [quotas.md](quotas.md), [runbook-dev.md](runbook-dev.md) |
| `SESSIONDOCK_KIRO_PROJECTION_ROOT` | `roots` | no (default) |  | no | [kiro.md](kiro.md) |
| `SESSIONDOCK_LIFECYCLE_DIR` | `lifecycle_dir` | no (Option) | Creation receipts directory | isolated_server | [capabilities.md](capabilities.md), [lifecycle-http.md](lifecycle-http.md) |
| `SESSIONDOCK_LAUNCHER_CONFIG` | `launcher_config` | no (Option) | Server-owned adapter/launcher JSON, not browser input | isolated_server | [lifecycle-http.md](lifecycle-http.md) |
| `SESSIONDOCK_AUDIT_DIR` | `audit_dir` | no (Option) | Write budgets (jobs, bytes, chunk, expiry); production defaults | isolated_server | [capabilities.md](capabilities.md), [deploy-hub.md](deploy-hub.md), [diagnostics.md](diagnostics.md), [hub.md](hub.md), [logging.md](logging.md) |
| `SESSIONDOCK_TRASH_DIR` | `trash_dir` | no (Option) | Directory for the session recycle bin | isolated_server | [trash.md](trash.md) |
| `SESSIONDOCK_CODEX_INDEX` | `codex_index` | no (Option) | Names file; defaults beside the configured Codex sessions root | no | [codex-names.md](codex-names.md) |
| `SESSIONDOCK_CODEX_APP_SERVER` | `codex_app_server` | no (Option) | Codex app-server control socket: a socket path, or `off`; SESSIONDOCK_CODEX_APP_SERVER must be a socket path or off | isolated_server | [capabilities.md](capabilities.md), [codex-sdk.md](codex-sdk.md) |
| `SESSIONDOCK_NATIVE_SDKS` | `native_sdk_enabled` | no (default) | `SESSIONDOCK_NATIVE_SDKS=off` keeps configured CLI profiles in their ordinary terminal mode | isolated_server | [native-sdk.md](native-sdk.md) |
| `SESSIONDOCK_PROC_ROOT` | `proc_root` | no (default) | Process table to scan; `/proc` by default and a synthetic tree in tests | no | [liveness.md](liveness.md), [process-links.md](process-links.md) |
| `SESSIONDOCK_GROK_ACTIVE` | `grok_active` | no (Option) | Optional override for `~/.grok/active_sessions.json` | no | [liveness.md](liveness.md) |
| `SESSIONDOCK_OPENCODE_DB` | `opencode_db` | no (Option) | OpenCode's session database (`opencode.db`), opened read-only and mirrored into `roots.opencode` (`sessions::opencode`) | no | [opencode.md](opencode.md) |
| `SESSIONDOCK_AGY_HOME` | `agy_home` | no (Option) | Agy native data directory, read-only; paired with the private agy mirror root | no | [agy.md](agy.md), [lifecycle-http.md](lifecycle-http.md), [liveness.md](liveness.md), [read-model.md](read-model.md) |
| `SESSIONDOCK_AGY_TRANSCRIPT_HOME` | `agy_transcript_home` | no (Option) | Explicit read-only fallback for full transcripts of catalogued Agy sessions | no | [agy.md](agy.md) |
| `SESSIONDOCK_SHELL_ENV_COMMAND` | `shell_env_command` | no (Option) | Login-shell wrapper the service itself was started through (`SESSIONDOCK_SHELL_ENV_COMMAND`); enables `/api/shell-env` | no | [shell-env.md](shell-env.md) |
| `SESSIONDOCK_SHELL_ENV_WATCH` | `shell_env_watch` | no (default) | Startup files whose change triggers an immediate recheck (`SESSIONDOCK_SHELL_ENV_WATCH`, `:`-separated) | no | [shell-env.md](shell-env.md) |
| `SESSIONDOCK_NODE_BIND` | `node_bind` | no (Option) | Second listener for Hub traffic; invalid SESSIONDOCK_NODE_BIND | no | [deploy-hub.md](deploy-hub.md), [deploy-macos.md](deploy-macos.md), [hub.md](hub.md), [security-model.md](security-model.md) |
| `SESSIONDOCK_NODE_TOKEN_FILE` | `node_token_file` | no (Option) | Shared hub credential (`--node-token-file`): 32–256 chars of `[A-Za-z0-9._~+/=-]`, read once at startup, never printed | no | [hub.md](hub.md) |
| `SESSIONDOCK_NODE_ID_FILE` | `node_id_file` | no (Option) | Persistent node identity (`--node-id-file`): 32 hex, minted `O_EXCL` 0600 on first start; an existing file is only read | no | [files.md](files.md), [hub.md](hub.md), [metadata.md](metadata.md), [process-links.md](process-links.md), [resource-agent.md](resource-agent.md) |
| `SESSIONDOCK_BUG_REPORT_DIR` | `bug_report_dir` | no (Option) | Bug-report bundles: an configured bundle directory | no | [bug-report.md](bug-report.md), [capabilities.md](capabilities.md), [error-codes.md](error-codes.md) |
| `SESSIONDOCK_BUG_REPORT_REPO` | `bug_report_repo` | no (Option) | The repository a bug-report worker investigates: the worker's cwd and the parent of `sessiondock_attachments/` | no | [bug-report.md](bug-report.md) |
| `SESSIONDOCK_SEARCH_CACHE_DIR` | `search_cache_dir` | no (Option) | Persistent search-text cache (`docs/read-model.md` "搜索") | no | [architecture.md](architecture.md), [performance.md](performance.md), [read-model.md](read-model.md), [runbook-dev.md](runbook-dev.md) |
| `SESSIONDOCK_SEARCH_CACHE_BYTES` | `search_cache_bytes` | no (default) | Byte cap of the on-disk search-text cache, least recently used entries evicted first (`SESSIONDOCK_SEARCH_CACHE_BYTES`, default 1 GiB); SESSIONDOCK_SEARCH_CACHE_BYTES must be an integer | no | [read-model.md](read-model.md) |
| `SESSIONDOCK_SEARCH_FOLD_BYTES` | `search_fold_bytes` | no (default) | Byte cap of the resident case-folded copies of cached bodies that the search prefilter reads, least recently used evicted first (`SESSIONDOCK_SEARCH_FOLD_BYTES`, default 128 MiB); SESSIONDOCK_SEARCH_FOLD_BYTES must be... | no | [performance.md](performance.md), [read-model.md](read-model.md) |
| `SESSIONDOCK_SEARCH_WORKERS` | `search_workers` | no (default) | Parse slots the search-text producer may use at once, shared by all searches; independent of the read worker pool (`SESSIONDOCK_SEARCH_WORKERS`, default `clamp(cpus/2, 2, 8)`); SESSIONDOCK_SEARCH_WORKERS must be an in... | no | [architecture.md](architecture.md), [performance.md](performance.md), [read-model.md](read-model.md) |
| `SESSIONDOCK_PUBLIC_HOSTS` | `public_hosts` | no (default) | Exact public authorities an authenticating reverse proxy forwards (`Host $http_host`); the Host gate accepts them beside loopback and keys Origin on them | no | [deploy-hub.md](deploy-hub.md), [hub.md](hub.md) |
| `SESSIONDOCK_HOSTNAME` | `hostname` | no (default) | The name the page, `<title>`, `/api/meta` and `/api/nodes` show for this machine: `SESSIONDOCK_HOSTNAME` when set, else the system host name, else `SessionDock`; SESSIONDOCK_HOSTNAME must be a non-empty display name | no | [runbook-dev.md](runbook-dev.md) |
| `SESSIONDOCK_NODE_PEERS` | `node_peers` | no (default) | Source networks the node listener accepts (strict CIDR list); every other peer is 403 before the token is looked at; SESSIONDOCK_NODE_PEERS must be a comma-separated CIDR list; SESSIONDOCK_NODE_PEERS: {reason} | no | [hub.md](hub.md) |
| `SESSIONDOCK_READ_WORKERS` | `pools` | no (default) | Pool, page, runtime and cache budgets: `SESSIONDOCK_READ_WORKERS` blocking readers (default `clamp(cores/2, 8, 32)`; probes and response permits derive from it), `SESSIONDOCK_HISTORY_PAGE_EVENTS` events per history pa... | no | [architecture.md](architecture.md), [performance.md](performance.md) |
| `SESSIONDOCK_HISTORY_PAGE_EVENTS` | `pools` | no (default) | Pool, page, runtime and cache budgets: `SESSIONDOCK_READ_WORKERS` blocking readers (default `clamp(cores/2, 8, 32)`; probes and response permits derive from it), `SESSIONDOCK_HISTORY_PAGE_EVENTS` events per history pa... | no | [history-pages.md](history-pages.md) |
| `SESSIONDOCK_ASYNC_WORKERS` | `pools` | no (default) | Pool, page, runtime and cache budgets: `SESSIONDOCK_READ_WORKERS` blocking readers (default `clamp(cores/2, 8, 32)`; probes and response permits derive from it), `SESSIONDOCK_HISTORY_PAGE_EVENTS` events per history pa... | no | [performance.md](performance.md) |
| `SESSIONDOCK_CACHE_ENTRIES` | `pools` | no (default) | Pool, page, runtime and cache budgets: `SESSIONDOCK_READ_WORKERS` blocking readers (default `clamp(cores/2, 8, 32)`; probes and response permits derive from it), `SESSIONDOCK_HISTORY_PAGE_EVENTS` events per history pa... | no | [append-cache.md](append-cache.md), [performance.md](performance.md), [read-model.md](read-model.md) |
| `SESSIONDOCK_VIEW_CACHE_MB` | `pools` | no (default) | Pool, page, runtime and cache budgets: `SESSIONDOCK_READ_WORKERS` blocking readers (default `clamp(cores/2, 8, 32)`; probes and response permits derive from it), `SESSIONDOCK_HISTORY_PAGE_EVENTS` events per history pa... | no | [append-cache.md](append-cache.md), [performance.md](performance.md), [read-model.md](read-model.md) |
| `SESSIONDOCK_AST_CACHE_MB` | `pools` | no (default) | Pool, page, runtime and cache budgets: `SESSIONDOCK_READ_WORKERS` blocking readers (default `clamp(cores/2, 8, 32)`; probes and response permits derive from it), `SESSIONDOCK_HISTORY_PAGE_EVENTS` events per history pa... | no | [append-cache.md](append-cache.md), [performance.md](performance.md), [read-model.md](read-model.md) |
| `SESSIONDOCK_FILE_ROOTS` | `file_roots` | no (default) | Legacy file-root values retained for configuration compatibility; they do not authorize or confine authenticated file reads | isolated_server | [performance.md](performance.md) |
| `SESSIONDOCK_FILE_WRITE_ROOTS` | `file_write_roots` | no (default) | Legacy write-root values may enable the write service for configuration compatibility; they do not authorize or confine target paths | isolated_server | [error-codes.md](error-codes.md) |

## Hub (`sessiondock-hub`, `HubConfig::from_env`)

| Variable | Field | Required | Validation | Set by tests | Docs |
| --- | --- | --- | --- | --- | --- |
| `SESSIONDOCK_HUB_SNAPSHOT_INTERVAL_SECS` | `snapshot_interval` | no (default) | SESSIONDOCK_HUB_SNAPSHOT_INTERVAL_SECS: maximum periodic save frequency; invalid SESSIONDOCK_HUB_SNAPSHOT_INTERVAL_SECS; SESSIONDOCK_HUB_SNAPSHOT_INTERVAL_SECS must be positive | no | [hub.md](hub.md) |
| `SESSIONDOCK_HUB_BIND` | `bind` | no (default) | `SESSIONDOCK_HUB_BIND`, default `127.0.0.1:8742`; loopback only; invalid SESSIONDOCK_HUB_BIND; the hub has no authentication of its own; SESSIONDOCK_HUB_BIND must be a loopback address | no | [deploy-hub.md](deploy-hub.md), [hub.md](hub.md) |
| `SESSIONDOCK_PUBLIC_HOSTS` | `public_hosts` | no (default) | `SESSIONDOCK_PUBLIC_HOSTS`: authorities accepted besides loopback when the hub page sits behind the authenticated reverse proxy (same rule and parser as the node, `config::parse_public_hosts`) | no | [deploy-hub.md](deploy-hub.md), [hub.md](hub.md) |
| `SESSIONDOCK_HUB_NODES` | `nodes_file` | no (default) | `SESSIONDOCK_HUB_NODES`: the registry file (`hub-nodes.json`) | no | [deploy-hub.md](deploy-hub.md), [hub.md](hub.md) |
| `SESSIONDOCK_HUB_CACHE_DIR` | `cache_dir` | no (default) | `SESSIONDOCK_HUB_CACHE_DIR`: offline session snapshots; default `hub-cache` next to the registry file | no | [deploy-hub.md](deploy-hub.md), [hub.md](hub.md) |
| `SESSIONDOCK_HUB_NETWORKS` | `networks` | no (default) | `SESSIONDOCK_HUB_NETWORKS`: CIDR list a node may be registered from; invalid SESSIONDOCK_HUB_NETWORKS; invalid SESSIONDOCK_HUB_NETWORKS: {error} | no | [deploy-hub.md](deploy-hub.md), [hub.md](hub.md) |
| `SESSIONDOCK_WEB_DIR` | `web_dir` | no (default) | `SESSIONDOCK_WEB_DIR`, default `web`; served in hub mode; SESSIONDOCK_WEB_DIR must be an existing directory | isolated_server | [deploy-hub.md](deploy-hub.md), [hub.md](hub.md), [release.md](release.md), [runbook-dev.md](runbook-dev.md) |
| `SESSIONDOCK_AUDIT_DIR` | `audit_dir` | no (Option) | `SESSIONDOCK_AUDIT_DIR`: where `hub.node.*.changed` records go; unset keeps the hub silent about display/order changes | isolated_server | [capabilities.md](capabilities.md), [deploy-hub.md](deploy-hub.md), [diagnostics.md](diagnostics.md), [hub.md](hub.md), [logging.md](logging.md) |
| `SESSIONDOCK_HUB_TRANSFER_CONFIG` | `transfer_policy` | no (default) | SESSIONDOCK_HUB_TRANSFER_CONFIG: optional JSON data-path policy; unset uses Hub relay | no | [deploy-hub.md](deploy-hub.md), [session-transport.md](session-transport.md) |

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
