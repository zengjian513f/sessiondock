//! SessionDock configuration. Paths come from explicit environment variables;
//! missing optional directories leave the capability disabled.

use std::{env, io, net::SocketAddr, path::PathBuf};

use crate::sessions::SessionRoots;

/// Development-only configuration. No implicit CLI home or production state paths.
pub struct Config {
    pub bind: SocketAddr,
    pub web_dir: PathBuf,
    pub integrations: crate::integrations::Integrations,
    /// Auto connects to a configured collector; off retains process polling only.
    pub resource_agent_enabled: bool,
    /// Saving diagnostics does not implicitly authorize a CLI worker.
    pub bug_report_worker: bool,
    pub roots: SessionRoots,
    /// Names file; defaults beside the configured Codex sessions root.
    pub codex_index: Option<PathBuf>,
    /// Codex app-server control socket: a socket path, or `off`. Unset uses
    /// the shared daemon beside the Codex sessions root and may start it.
    pub codex_app_server: Option<String>,
    /// `SESSIONDOCK_NATIVE_SDKS=off` keeps configured CLI profiles in their
    /// ordinary terminal mode. Otherwise native SDK bridges are available.
    pub native_sdk_enabled: bool,
    /// Opt-in isolated terminal transport. No implicit host discovery.
    pub ptyhost_dir: Option<PathBuf>,
    /// SessionDock-owned preferences and grants.
    pub state_dir: Option<PathBuf>,
    /// Creation receipts directory.
    pub lifecycle_dir: Option<PathBuf>,
    /// Server-owned adapter/launcher JSON, not browser input.
    pub launcher_config: Option<PathBuf>,
    /// Legacy file-root values retained for configuration compatibility; they
    /// do not authorize or confine authenticated file reads.
    pub file_roots: Vec<PathBuf>,
    /// Legacy write-root values may enable the write service for configuration
    /// compatibility; they do not authorize or confine target paths.
    pub file_write_roots: Vec<PathBuf>,
    /// Write budgets (jobs, bytes, chunk, expiry); production defaults.
    /// Directory for browser diagnostics JSONL.
    /// Unset keeps the audit capability disabled and its route `501`.
    pub audit_dir: Option<PathBuf>,
    /// Audit budgets; production defaults unless tests lower them explicitly.
    pub audit_limits: crate::audit::Limits,
    /// Directory for the session recycle bin. Unset keeps the
    /// `trash` capability disabled and the delete/trash routes `501`.
    pub trash_dir: Option<PathBuf>,
    /// Process table to scan; `/proc` by default and a synthetic tree in tests.
    pub proc_root: PathBuf,
    /// Optional override for `~/.grok/active_sessions.json`.
    pub grok_active: Option<PathBuf>,
    /// OpenCode's session database (`opencode.db`), opened read-only and
    /// mirrored into `roots.opencode` (`sessions::opencode`).
    pub opencode_db: Option<PathBuf>,
    /// Agy native data directory, read-only; paired with the private agy mirror root.
    pub agy_home: Option<PathBuf>,
    /// Explicit read-only fallback for full transcripts of catalogued Agy sessions.
    pub agy_transcript_home: Option<PathBuf>,
    /// Kiro account scope only. Never scanned or rewritten by SessionDock.
    pub kiro_native_root: Option<PathBuf>,
    /// Login-shell wrapper the service itself was started through
    /// (`SESSIONDOCK_SHELL_ENV_COMMAND`); enables `/api/shell-env`.
    pub shell_env_command: Option<PathBuf>,
    /// Startup files whose change triggers an immediate recheck
    /// (`SESSIONDOCK_SHELL_ENV_WATCH`, `:`-separated).
    pub shell_env_watch: Vec<PathBuf>,
    /// Second listener for Hub traffic. Honoured only together
    /// with the token file, the id file and the peer networks. Identity alone
    /// is valid for standalone integrations and never opens this listener.
    pub node_bind: Option<SocketAddr>,
    /// Shared hub credential (`--node-token-file`): 32–256 chars of
    /// `[A-Za-z0-9._~+/=-]`, read once at startup, never printed.
    pub node_token_file: Option<PathBuf>,
    /// Persistent node identity (`--node-id-file`): 32 hex, minted `O_EXCL`
    /// 0600 on first start; an existing file is only read.
    pub node_id_file: Option<PathBuf>,
    /// Source networks the node listener accepts (strict CIDR list); every
    /// other peer is 403 before the token is looked at.
    pub node_peers: Vec<PeerNetwork>,
    /// Bug-report bundles: an
    /// configured bundle directory. Set together with the repository or not
    /// at all; unset keeps
    /// `capabilities.bug_report` false and `POST /api/bug-report` 501.
    pub bug_report_dir: Option<PathBuf>,
    /// The repository a bug-report worker investigates:
    /// the worker's cwd and the parent of
    /// `sessiondock_attachments/`.
    pub bug_report_repo: Option<PathBuf>,
    /// Exact public authorities an authenticating reverse proxy forwards
    /// (`Host $http_host`); the Host gate accepts them beside loopback and
    /// keys Origin on them. Lower-cased `host` or `host:port`; unset keeps
    /// the gate loopback-only.
    pub public_hosts: Vec<String>,
    /// The name the page, `<title>`, `/api/meta` and `/api/nodes` show for
    /// this machine: `SESSIONDOCK_HOSTNAME`
    /// when set, else the system host name, else `SessionDock`.
    pub hostname: String,
    /// Persistent search-text cache (`docs/read-model.md` "搜索"). Unset keeps
    /// the cache in memory only. Bodies are built on search requests.
    pub search_cache_dir: Option<PathBuf>,
    /// Byte cap of the on-disk search-text cache, least recently used entries
    /// evicted first (`SESSIONDOCK_SEARCH_CACHE_BYTES`, default 1 GiB).
    pub search_cache_bytes: u64,
    /// Byte cap of the resident case-folded copies of cached bodies that the
    /// search prefilter reads, least recently used evicted first
    /// (`SESSIONDOCK_SEARCH_FOLD_BYTES`, default 128 MiB).
    pub search_fold_bytes: u64,
    /// Parse slots the search-text producer may use at once, shared by all
    /// searches; independent of the read worker pool
    /// (`SESSIONDOCK_SEARCH_WORKERS`, default `clamp(cpus/2, 2, 8)`).
    pub search_workers: usize,
    /// Pool, page, runtime and cache budgets:
    /// `SESSIONDOCK_READ_WORKERS` blocking readers (default `clamp(cores/2, 8, 32)`;
    /// probes and response permits derive from it), `SESSIONDOCK_HISTORY_PAGE_EVENTS`
    /// events per history page (default 2000), `SESSIONDOCK_ASYNC_WORKERS`
    /// reactor threads (default `clamp(cores/8, 4, 16)`), `SESSIONDOCK_CACHE_ENTRIES`
    /// view/AST LRU entries (default 16), `SESSIONDOCK_VIEW_CACHE_MB` retained
    /// view bytes (default 128), `SESSIONDOCK_AST_CACHE_MB` retained decoded
    /// ASTs (default 64, 0 disables). See docs/performance.md and docs/read-model.md.
    pub pools: Pools,
}

/// The kernel's host name (Linux `/proc/sys/kernel/hostname`, other Unix
/// `gethostname(2)`, else the `HOSTNAME` variable, else Windows'
/// `COMPUTERNAME`); `SessionDock` when none is available.
pub fn system_hostname() -> String {
    let read = || {
        #[cfg(target_os = "linux")]
        if let Ok(name) = std::fs::read_to_string("/proc/sys/kernel/hostname") {
            return Some(name);
        }
        #[cfg(all(unix, not(target_os = "linux")))]
        {
            // launchd starts services without HOSTNAME; ask the kernel.
            let mut buffer = [0u8; 256];
            // SAFETY: the kernel writes at most `buffer.len()` bytes.
            let rc = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
            if rc == 0 {
                let end = buffer.iter().position(|b| *b == 0).unwrap_or(buffer.len());
                if let Ok(name) = std::str::from_utf8(&buffer[..end])
                    && !name.trim().is_empty()
                {
                    return Some(name.to_owned());
                }
            }
        }
        env::var("HOSTNAME")
            .ok()
            .or_else(|| env::var("COMPUTERNAME").ok())
    };
    read()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "SessionDock".to_owned())
}

/// Admission and cache budgets. The read pool is the only one sized directly
/// (`SESSIONDOCK_READ_WORKERS`); the derived pools keep the ratios of the
/// original fixed sizes (4 readers : 2 probes : 8 responses). Requests queue
/// until a permit is available or their task is cancelled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pools {
    /// Shared blocking readers for lists, messages, pages, files, media and
    /// metadata writes (`SESSIONDOCK_READ_WORKERS`, at least 1; default
    /// `clamp(available_parallelism / 2, 8, 32)`). Searches never take one.
    pub read_workers: usize,
    /// Events per history page (`SESSIONDOCK_HISTORY_PAGE_EVENTS`, at least 1;
    /// default 2000).
    pub history_page_events: usize,
    /// Async runtime worker threads (`SESSIONDOCK_ASYNC_WORKERS`, at least 1;
    /// default `clamp(available_parallelism / 8, 4, 16)`): the HTTP reactor
    /// is not CPU-bound, and every thread is another malloc arena.
    pub async_workers: usize,
    /// Parsed-file / view LRU entries (`SESSIONDOCK_CACHE_ENTRIES`, default
    /// 16); zero disables retained entries.
    pub cache_entries: usize,
    /// Serialized message bytes plus resident embedded images the view LRU
    /// keeps (`SESSIONDOCK_VIEW_CACHE_MB`, default 128). Resident
    /// memory is roughly 1.2–1.7× this figure (docs/read-model.md).
    pub view_cache_mb: usize,
    /// Estimated resident bytes of decoded ASTs kept for append reuse
    /// (`SESSIONDOCK_AST_CACHE_MB`, default 64; 0 disables reuse).
    pub ast_cache_mb: usize,
}

impl Pools {
    pub const MIN_READ_WORKERS: usize = 1;

    /// `clamp(available_parallelism / 2, 8, 32)`.
    pub fn default_read_workers() -> usize {
        std::thread::available_parallelism()
            .map(|n| n.get() / 2)
            .unwrap_or(8)
            .clamp(8, 32)
    }
    /// `clamp(available_parallelism / 8, 4, 16)`.
    pub fn default_async_workers() -> usize {
        std::thread::available_parallelism()
            .map(|n| n.get() / 8)
            .unwrap_or(4)
            .clamp(4, 16)
    }
    /// Build the multi-thread Tokio runtime sized by `SESSIONDOCK_ASYNC_WORKERS`
    /// (invalid values fall back here and fail with `Config::from_env`'s message).
    pub fn build_runtime() -> io::Result<tokio::runtime::Runtime> {
        let workers = env::var_os("SESSIONDOCK_ASYNC_WORKERS")
            .and_then(|value| value.to_str()?.trim().parse::<usize>().ok())
            .filter(|n| *n >= 1)
            .unwrap_or_else(Self::default_async_workers);
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers)
            .enable_all()
            .build()
    }
    /// The in-process cache budgets these knobs describe.
    pub fn caches(&self) -> crate::sessions::budgets::Caches {
        crate::sessions::budgets::Caches {
            view_entries: self.cache_entries,
            view_bytes: self.view_cache_mb.saturating_mul(1024 * 1024),
            ast_entries: self.cache_entries / 2,
            ast_bytes: self.ast_cache_mb.saturating_mul(1024 * 1024),
        }
    }
    /// Concurrent managed-runtime observations (`/proc` scans): half the readers.
    pub fn runtime_probes(&self) -> usize {
        (self.read_workers / 2).max(2)
    }
    /// Response permits held through the body for history/media pages, file
    /// writes and lifecycle responses: twice the readers.
    pub fn responses(&self) -> usize {
        self.read_workers.saturating_mul(2).max(8)
    }
}

impl Default for Pools {
    fn default() -> Self {
        Self {
            read_workers: Self::default_read_workers(),
            history_page_events: 2000,
            async_workers: Self::default_async_workers(),
            cache_entries: 16,
            view_cache_mb: 128,
            ast_cache_mb: 64,
        }
    }
}

/// One entry of `SESSIONDOCK_NODE_PEERS`: the strict network plus its text as
/// configured, echoed by `--check-config`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerNetwork {
    pub text: String,
    pub network: crate::hub::Network,
}

impl std::str::FromStr for PeerNetwork {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let text = value.trim().to_string();
        let network = text.parse()?;
        Ok(Self { text, network })
    }
}

impl std::fmt::Display for PeerNetwork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1:8741".parse().expect("constant socket address"),
            web_dir: "web".into(),
            integrations: Default::default(),
            resource_agent_enabled: true,
            bug_report_worker: false,
            roots: SessionRoots {
                claude: None,
                codex: None,
                grok: None,
                grok_unified: None,
                opencode: None,
                agy: None,
                kiro: None,
                codebuddy: None,
                droid: None,
                omp: None,
            },
            codex_index: None,
            codex_app_server: None,
            native_sdk_enabled: true,
            ptyhost_dir: None,
            state_dir: None,
            lifecycle_dir: None,
            launcher_config: None,
            file_roots: Vec::new(),
            file_write_roots: Vec::new(),
            audit_dir: None,
            audit_limits: Default::default(),
            trash_dir: None,
            proc_root: "/proc".into(),
            grok_active: None,
            opencode_db: None,
            agy_home: None,
            agy_transcript_home: None,
            kiro_native_root: None,
            shell_env_command: None,
            shell_env_watch: Vec::new(),
            node_bind: None,
            node_token_file: None,
            node_id_file: None,
            node_peers: Vec::new(),
            bug_report_dir: None,
            bug_report_repo: None,
            public_hosts: Vec::new(),
            hostname: system_hostname(),
            search_cache_dir: None,
            search_cache_bytes: 1024 * 1024 * 1024,
            search_fold_bytes: crate::search::cache::FOLD_BYTES,
            search_workers: default_search_workers(),
            pools: Pools::default(),
        }
    }
}

/// `SESSIONDOCK_PUBLIC_HOSTS`: the exact `host[:port]` authorities (lower-cased)
/// a reverse proxy forwards besides loopback. Shared by the node and the hub;
/// an empty or malformed list is a startup error rather than "no public host".
pub fn parse_public_hosts(hosts: &std::ffi::OsStr) -> io::Result<Vec<String>> {
    let hosts = hosts.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "SESSIONDOCK_PUBLIC_HOSTS must be a comma-separated host[:port] list",
        )
    })?;
    let mut parsed = Vec::new();
    for host in hosts.split(',').map(str::trim).filter(|h| !h.is_empty()) {
        if host.parse::<axum::http::uri::Authority>().is_err() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("SESSIONDOCK_PUBLIC_HOSTS: invalid authority {host:?}"),
            ));
        }
        parsed.push(host.to_ascii_lowercase());
    }
    if parsed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "SESSIONDOCK_PUBLIC_HOSTS must be a comma-separated host[:port] list",
        ));
    }
    Ok(parsed)
}

/// Half the CPUs, at least 2 and at most 8: a cold search parses in
/// parallel without taking the machine from the CLIs it observes.
pub fn default_search_workers() -> usize {
    std::thread::available_parallelism()
        .map(|cpus| cpus.get() / 2)
        .unwrap_or(2)
        .clamp(2, 8)
}

impl Config {
    pub fn from_env() -> io::Result<Self> {
        let mut config = Self {
            integrations: crate::integrations::Integrations::from_env()?,
            ..Self::default()
        };
        config.resource_agent_enabled = match env::var("SESSIONDOCK_RESOURCE_AGENT_MODE").as_deref()
        {
            Ok("auto") | Err(env::VarError::NotPresent) => true,
            Ok("off") => false,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "SESSIONDOCK_RESOURCE_AGENT_MODE must be auto or off",
                ));
            }
        };
        config.bug_report_worker = match env::var("SESSIONDOCK_BUG_REPORT_WORKER").as_deref() {
            Ok("1" | "true") => true,
            Ok("0" | "false") | Err(env::VarError::NotPresent) => false,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "SESSIONDOCK_BUG_REPORT_WORKER must be true or false",
                ));
            }
        };
        if let Some(bind) = env::var_os("SESSIONDOCK_BIND") {
            config.bind = bind.to_str().and_then(|s| s.parse().ok()).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "invalid SESSIONDOCK_BIND")
            })?;
        }
        if let Some(path) = env::var_os("SESSIONDOCK_WEB_DIR") {
            config.web_dir = path.into();
        }
        fn root(name: &str, allow_missing: bool) -> io::Result<Option<PathBuf>> {
            match env::var_os(name) {
                None => Ok(None),
                Some(value) if value.is_empty() => Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{name} must not be empty"),
                )),
                Some(value) => {
                    let configured = PathBuf::from(value);
                    let path = match configured.canonicalize() {
                        Ok(path) => path,
                        Err(error) if allow_missing && error.kind() == io::ErrorKind::NotFound => {
                            return Ok(Some(std::path::absolute(configured)?));
                        }
                        Err(error) => return Err(error),
                    };
                    if !path.is_dir() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("{name} must be a directory"),
                        ));
                    }
                    Ok(Some(path))
                }
            }
        }
        let claude = root("SESSIONDOCK_CLAUDE_ROOT", true)?;
        let codex = root("SESSIONDOCK_CODEX_ROOT", true)?;
        let grok = root("SESSIONDOCK_GROK_ROOT", true)?;
        let opencode = root("SESSIONDOCK_OPENCODE_ROOT", true)?;
        let agy = root("SESSIONDOCK_AGY_ROOT", true)?;
        let kiro = match env::var_os("SESSIONDOCK_KIRO_ROOT") {
            Some(value) if value.is_empty() => None,
            Some(_) => root("SESSIONDOCK_KIRO_ROOT", true)?,
            None => env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|home| {
                    let configured = [&claude, &codex, &grok, &opencode, &agy];
                    let any_set = configured.iter().any(|r| r.is_some());
                    !any_set
                        || configured
                            .iter()
                            .filter_map(|r| r.as_deref())
                            .any(|p| p.starts_with(home))
                })
                .and_then(|home| {
                    let configured = home.join(".kiro/sessions");
                    match configured.canonicalize() {
                        Ok(path) if path.is_dir() => Some(path),
                        Ok(_) => None,
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {
                            std::path::absolute(configured).ok()
                        }
                        Err(_) => None,
                    }
                }),
        };
        // CodeBuddy keeps `<cwd slug>/<sid>.jsonl` under ~/.codebuddy/projects.
        // Empty disables it; otherwise the default follows the Kiro rule: only
        // when the other configured roots live under this HOME.
        let codebuddy = match env::var_os("SESSIONDOCK_CODEBUDDY_ROOT") {
            Some(value) if value.is_empty() => None,
            Some(_) => root("SESSIONDOCK_CODEBUDDY_ROOT", true)?,
            None => env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|home| {
                    let configured = [&claude, &codex, &grok, &opencode, &agy];
                    let any_set = configured.iter().any(|r| r.is_some());
                    !any_set
                        || configured
                            .iter()
                            .filter_map(|r| r.as_deref())
                            .any(|p| p.starts_with(home))
                })
                .and_then(|home| {
                    let configured = home.join(".codebuddy/projects");
                    match configured.canonicalize() {
                        Ok(path) if path.is_dir() => Some(path),
                        Ok(_) => None,
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {
                            std::path::absolute(configured).ok()
                        }
                        Err(_) => None,
                    }
                }),
        };
        let droid = match env::var_os("SESSIONDOCK_DROID_ROOT") {
            Some(value) if value.is_empty() => None,
            Some(_) => root("SESSIONDOCK_DROID_ROOT", true)?,
            None => env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|home| {
                    let configured = [&claude, &codex, &grok, &opencode, &agy];
                    let any_set = configured.iter().any(|r| r.is_some());
                    !any_set
                        || configured
                            .iter()
                            .filter_map(|r| r.as_deref())
                            .any(|p| p.starts_with(home))
                })
                .and_then(|home| {
                    let configured = home.join(".factory/sessions");
                    match configured.canonicalize() {
                        Ok(path) if path.is_dir() => Some(path),
                        Ok(_) => None,
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {
                            std::path::absolute(configured).ok()
                        }
                        Err(_) => None,
                    }
                }),
        };
        let omp = match env::var_os("SESSIONDOCK_OMP_ROOT") {
            Some(value) if value.is_empty() => None,
            Some(_) => root("SESSIONDOCK_OMP_ROOT", true)?,
            None => env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|home| {
                    let configured = [&claude, &codex, &grok, &opencode, &agy];
                    let any_set = configured.iter().any(|r| r.is_some());
                    !any_set
                        || configured
                            .iter()
                            .filter_map(|r| r.as_deref())
                            .any(|p| p.starts_with(home))
                })
                .and_then(|home| {
                    let configured = home.join(".omp/agent/sessions");
                    match configured.canonicalize() {
                        Ok(path) if path.is_dir() => Some(path),
                        Ok(_) => None,
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {
                            std::path::absolute(configured).ok()
                        }
                        Err(_) => None,
                    }
                }),
        };
        config.roots = SessionRoots {
            claude,
            codex,
            grok,
            grok_unified: None,
            opencode,
            agy,
            kiro,
            codebuddy,
            droid,
            omp,
        };
        config.ptyhost_dir = root("SESSIONDOCK_PTYHOST_DIR", false)?;
        config.state_dir = root("SESSIONDOCK_STATE_DIR", false)?;
        if config.roots.grok_home().is_some() {
            config.roots.grok_unified = config
                .state_dir
                .as_ref()
                .map(|dir| dir.join("grok-unified"));
        }
        config.kiro_native_root = config.roots.kiro.take();
        if config.kiro_native_root.is_some() {
            config.roots.kiro = env::var_os("SESSIONDOCK_KIRO_PROJECTION_ROOT")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .or_else(|| {
                    config
                        .state_dir
                        .as_ref()
                        .map(|dir| dir.join("kiro-catalog"))
                });
        }
        // Keep the original spelling for the store's no-follow checks. Unlike
        // the legacy root helper, this must not canonicalize and store an alias.
        config.lifecycle_dir = env::var_os("SESSIONDOCK_LIFECYCLE_DIR").map(PathBuf::from);
        config.launcher_config = env::var_os("SESSIONDOCK_LAUNCHER_CONFIG").map(PathBuf::from);
        config.audit_dir = env::var_os("SESSIONDOCK_AUDIT_DIR").map(PathBuf::from);
        config.trash_dir = env::var_os("SESSIONDOCK_TRASH_DIR").map(PathBuf::from);
        config.codex_index = env::var_os("SESSIONDOCK_CODEX_INDEX")
            .map(PathBuf::from)
            .or_else(|| {
                config
                    .roots
                    .codex
                    .as_deref()
                    .and_then(|root| root.parent())
                    .map(|home| home.join("session_index.jsonl"))
            });
        config.codex_app_server = match env::var("SESSIONDOCK_CODEX_APP_SERVER") {
            Ok(value) if !value.trim().is_empty() => Some(value.trim().to_string()),
            Ok(_) | Err(env::VarError::NotPresent) => None,
            Err(env::VarError::NotUnicode(_)) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "SESSIONDOCK_CODEX_APP_SERVER must be a socket path or off",
                ));
            }
        };
        config.native_sdk_enabled = env::var("SESSIONDOCK_NATIVE_SDKS").as_deref() != Ok("off");
        if let Some(path) = env::var_os("SESSIONDOCK_PROC_ROOT") {
            config.proc_root = PathBuf::from(path);
        }
        config.grok_active = env::var_os("SESSIONDOCK_GROK_ACTIVE").map(PathBuf::from);
        config.opencode_db = env::var_os("SESSIONDOCK_OPENCODE_DB").map(PathBuf::from);
        config.agy_home = env::var_os("SESSIONDOCK_AGY_HOME").map(PathBuf::from);
        config.agy_transcript_home =
            env::var_os("SESSIONDOCK_AGY_TRANSCRIPT_HOME").map(PathBuf::from);
        if config.agy_home.is_some() != config.roots.agy.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "SESSIONDOCK_AGY_HOME and SESSIONDOCK_AGY_ROOT are set together",
            ));
        }
        if config.opencode_db.is_some() != config.roots.opencode.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "SESSIONDOCK_OPENCODE_DB and SESSIONDOCK_OPENCODE_ROOT are set together",
            ));
        }
        config.shell_env_command = env::var_os("SESSIONDOCK_SHELL_ENV_COMMAND")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        config.shell_env_watch = env::var_os("SESSIONDOCK_SHELL_ENV_WATCH")
            .map(|value| {
                env::split_paths(&value)
                    .filter(|path| !path.as_os_str().is_empty())
                    .collect()
            })
            .unwrap_or_default();
        if let Some(bind) = env::var_os("SESSIONDOCK_NODE_BIND") {
            config.node_bind =
                Some(bind.to_str().and_then(|s| s.parse().ok()).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "invalid SESSIONDOCK_NODE_BIND")
                })?);
        }
        config.node_token_file = env::var_os("SESSIONDOCK_NODE_TOKEN_FILE").map(PathBuf::from);
        config.node_id_file = env::var_os("SESSIONDOCK_NODE_ID_FILE").map(PathBuf::from);
        config.bug_report_dir = env::var_os("SESSIONDOCK_BUG_REPORT_DIR").map(PathBuf::from);
        config.bug_report_repo = env::var_os("SESSIONDOCK_BUG_REPORT_REPO").map(PathBuf::from);
        config.search_cache_dir = env::var_os("SESSIONDOCK_SEARCH_CACHE_DIR").map(PathBuf::from);
        if let Some(bytes) = env::var_os("SESSIONDOCK_SEARCH_CACHE_BYTES") {
            config.search_cache_bytes = bytes
                .to_str()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "SESSIONDOCK_SEARCH_CACHE_BYTES must be an integer",
                    )
                })?;
        }
        if let Some(bytes) = env::var_os("SESSIONDOCK_SEARCH_FOLD_BYTES") {
            config.search_fold_bytes = bytes
                .to_str()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "SESSIONDOCK_SEARCH_FOLD_BYTES must be an integer",
                    )
                })?;
        }
        if let Some(workers) = env::var_os("SESSIONDOCK_SEARCH_WORKERS") {
            config.search_workers = workers
                .to_str()
                .and_then(|s| s.parse::<usize>().ok())
                .map(|workers| workers.max(1))
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "SESSIONDOCK_SEARCH_WORKERS must be an integer",
                    )
                })?;
        }
        if let Some(hosts) = env::var_os("SESSIONDOCK_PUBLIC_HOSTS") {
            config.public_hosts = parse_public_hosts(&hosts)?;
        }
        if let Some(name) = env::var_os("SESSIONDOCK_HOSTNAME") {
            let name = name
                .to_str()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "SESSIONDOCK_HOSTNAME must be a non-empty display name",
                    )
                })?;
            config.hostname = name.to_owned();
        }
        if let Some(peers) = env::var_os("SESSIONDOCK_NODE_PEERS") {
            let peers = peers.to_str().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "SESSIONDOCK_NODE_PEERS must be a comma-separated CIDR list",
                )
            })?;
            for network in peers.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                config.node_peers.push(network.parse().map_err(|reason| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("SESSIONDOCK_NODE_PEERS: {reason}"),
                    )
                })?);
            }
            if config.node_peers.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "SESSIONDOCK_NODE_PEERS must be a comma-separated CIDR list",
                ));
            }
        }
        fn at_least(name: &str, value: &std::ffi::OsStr, low: usize) -> io::Result<usize> {
            value
                .to_str()
                .and_then(|text| text.trim().parse::<usize>().ok())
                .filter(|number| *number >= low)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("{name} must be an integer of at least {low}"),
                    )
                })
        }
        // Pool budgets; the derived pools follow `Pools`.
        if let Some(value) = env::var_os("SESSIONDOCK_READ_WORKERS") {
            config.pools.read_workers =
                at_least("SESSIONDOCK_READ_WORKERS", &value, Pools::MIN_READ_WORKERS)?;
        }
        if let Some(value) = env::var_os("SESSIONDOCK_HISTORY_PAGE_EVENTS") {
            config.pools.history_page_events =
                at_least("SESSIONDOCK_HISTORY_PAGE_EVENTS", &value, 1)?;
        }
        if let Some(value) = env::var_os("SESSIONDOCK_ASYNC_WORKERS") {
            config.pools.async_workers = at_least("SESSIONDOCK_ASYNC_WORKERS", &value, 1)?;
        }
        if let Some(value) = env::var_os("SESSIONDOCK_CACHE_ENTRIES") {
            config.pools.cache_entries = at_least("SESSIONDOCK_CACHE_ENTRIES", &value, 0)?;
        }
        if let Some(value) = env::var_os("SESSIONDOCK_VIEW_CACHE_MB") {
            config.pools.view_cache_mb = at_least("SESSIONDOCK_VIEW_CACHE_MB", &value, 0)?;
        }
        if let Some(value) = env::var_os("SESSIONDOCK_AST_CACHE_MB") {
            config.pools.ast_cache_mb = at_least("SESSIONDOCK_AST_CACHE_MB", &value, 0)?;
        }
        if let Some(paths) = env::var_os("SESSIONDOCK_FILE_ROOTS") {
            for path in env::split_paths(&paths) {
                if !path.as_os_str().is_empty() {
                    config.file_roots.push(path);
                }
            }
        }
        if let Some(paths) = env::var_os("SESSIONDOCK_FILE_WRITE_ROOTS") {
            for path in env::split_paths(&paths) {
                if !path.as_os_str().is_empty() {
                    config.file_write_roots.push(path);
                }
            }
        }
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> io::Result<()> {
        if let Some(audit) = &self.audit_dir {
            crate::audit::validate_directory(audit)?;
        }
        if let Some(trash) = &self.trash_dir {
            crate::trash::validate_directory(trash)?;
        }
        self.validate_node()?;
        self.validate_bug_report()?;
        Ok(())
    }

    /// The node listener is all-or-nothing: bind, token file, id file and peer
    /// networks together, else fail closed. Files are checked read-only here
    /// (`--check-config` runs this too and must not mint an id); startup mints
    /// a missing id through `hub::identity::node_id`.
    fn validate_node(&self) -> io::Result<()> {
        let listener = self.node_bind.is_some()
            || self.node_token_file.is_some()
            || !self.node_peers.is_empty();
        if listener {
            let (Some(bind), Some(token), Some(_)) = (
                self.node_bind,
                self.node_token_file.as_ref(),
                self.node_id_file.as_ref(),
            ) else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "SESSIONDOCK_NODE_BIND, SESSIONDOCK_NODE_TOKEN_FILE, SESSIONDOCK_NODE_ID_FILE and SESSIONDOCK_NODE_PEERS must be set together (the node listener fails closed)",
                ));
            };
            if self.node_peers.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "SESSIONDOCK_NODE_PEERS is required for the node listener",
                ));
            }
            if bind == self.bind && bind.port() != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "SESSIONDOCK_NODE_BIND must differ from SESSIONDOCK_BIND",
                ));
            }
            crate::hub::NodeToken::load(token).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("SESSIONDOCK_NODE_TOKEN_FILE: {error}"),
                )
            })?;
        }
        // A local collector or external integration needs stable identity without
        // opening the authenticated Hub listener. --check-config never mints it.
        let Some(id) = self.node_id_file.as_ref() else {
            return Ok(());
        };
        match std::fs::read_to_string(id) {
            Ok(value) => {
                if !crate::hub::identity::is_node_id(value.trim()) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "SESSIONDOCK_NODE_ID_FILE holds an invalid node identity",
                    ));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        Ok(())
    }

    /// Bug-report configuration is all-or-nothing: the bundle directory and
    /// repository are configured together.
    fn validate_bug_report(&self) -> io::Result<()> {
        let (dir, _repo) = match (&self.bug_report_dir, &self.bug_report_repo) {
            (None, None) => return Ok(()),
            (Some(dir), Some(repo)) => (dir, repo),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "SESSIONDOCK_BUG_REPORT_DIR and SESSIONDOCK_BUG_REPORT_REPO must be set together (bug reports fail closed)",
                ));
            }
        };
        crate::bug_report::validate_directory(dir)?;
        Ok(())
    }

    pub fn validate_launcher(
        &self,
        launcher: &crate::lifecycle::launcher::Config,
    ) -> io::Result<()> {
        let invalid = || {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "launcher host directory must match the configured ptyhost directory",
            )
        };
        let expected = self
            .ptyhost_dir
            .as_ref()
            .ok_or_else(invalid)?
            .canonicalize()
            .map_err(|_| invalid())?;
        if launcher.host_dir.canonicalize().map_err(|_| invalid())? != expected {
            return Err(invalid());
        }
        Ok(())
    }
}
