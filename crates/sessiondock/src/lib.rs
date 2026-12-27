//! Loopback development HTTP crate: config, router, and optional isolated services.
//! `prepare_app` opens existing private ledgers before publishing routes. Caller
//! owns shutdown of lifecycle and audit. No home discovery, CLI launch, or ledger init.
//! With a node identity configured the same state also backs a
//! second router for the node listener (`node_auth` gate, no static page).
//! The hub binary has its own configuration and router:
//! `hub_config::HubConfig` + `hub_api::hub_app`.

pub(crate) mod agent_usage;
pub(crate) mod agy_sdk;
mod api;
mod assets;
pub(crate) mod audit;
pub mod bridge;
pub(crate) mod bug_report;
pub(crate) mod claude_sdk;
mod cleanup;
pub(crate) mod codebuddy_sdk;
pub(crate) mod codex_sdk;
pub mod config;
pub(crate) mod conversation;
pub(crate) mod delivery;
pub(crate) mod droid_sdk;
mod error;
mod exec_jobs;
pub(crate) mod files;
pub(crate) mod fingerprint;
pub(crate) mod grok_sdk;
pub mod hub;
pub mod hub_config;
pub(crate) mod ime;
pub(crate) mod integrations;
pub(crate) mod json_compat;
pub(crate) mod kiro_sdk;
pub mod lifecycle;
pub(crate) mod list_sync;
pub mod log;
pub(crate) mod media;
pub(crate) mod metadata;
pub(crate) mod model_cache;
mod native_replay;
pub(crate) mod native_sdk;
mod observe;
pub(crate) mod omp_sdk;
pub(crate) mod opencode_sdk;
pub mod operator_cli;
pub(crate) mod polls;
pub(crate) mod presentation;
mod project_scope;
pub mod quota_statusline;
pub(crate) mod quotas;
pub(crate) mod runtime;
mod sdk_common;
mod sdk_frames;
mod sdk_message_time;
pub(crate) mod search;
mod security;
pub mod sessions;
pub mod shell_env;
mod state;
mod storage_maintenance;
mod syntax;
pub(crate) mod terminal;
pub mod transfer;
pub(crate) mod trash;
pub(crate) mod ui_events;
pub(crate) mod voice;

use std::{io, sync::Arc};

use axum::{Router, extract::DefaultBodyLimit, middleware};
use tokio::sync::Semaphore;

use config::Config;
use state::{AppState, Reader};

/// The hub's HTTP surface and constructors (`sessiondock-hub` binary).
pub use api::hub as hub_api;

/// Wait for `SIGINT` or (on Unix) `SIGTERM` so HTTP servers drain cleanly.
pub async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Startup ownership remains with the caller, which must await lifecycle
/// shutdown after stopping admission to the HTTP server.
pub struct PreparedApp {
    pub router: Router,
    /// The node listener's router (`SESSIONDOCK_NODE_BIND`); `None` unless the
    /// identity, credential and peer networks are all configured.
    pub node_router: Option<Router>,
    pub lifecycle: Option<Arc<lifecycle::service::LifecycleService>>,
    /// Bounded diagnostics writer; `shutdown()` drains it within its deadline.
    pub audit: Option<Arc<audit::AuditService>>,
    /// Report submissions outlive disconnected HTTP callers; drain before lifecycle shutdown.
    pub reports: tokio_util::task::TaskTracker,
}

pub async fn prepare_app(
    config: Config,
    shutdown: tokio_util::sync::CancellationToken,
) -> io::Result<PreparedApp> {
    let (config, launcher, terminal) = tokio::task::spawn_blocking(move || -> io::Result<_> {
        config.validate()?;
        let launcher = match (&config.lifecycle_dir, &config.launcher_config) {
            (Some(_), Some(path)) => {
                let mut launcher = lifecycle::launcher::read_config(path).map_err(io::Error::other)?;
                config.validate_launcher(&launcher)?;
                launcher.codex_remote = codex_sdk::Endpoint::from_config(
                    config.codex_app_server.as_deref(),
                    config.roots.codex.as_deref(),
                    config.state_dir.as_deref(),
                )
                .map(|endpoint| endpoint.with_launcher(Some(&launcher)))
                .and_then(|endpoint| endpoint.tui_remote());
                launcher.model_cache_dir = config.state_dir.as_ref().map(|dir| dir.join("models"));
                Some(launcher)
            }
            (None, None) => None,
            _ => return Err(io::Error::new(io::ErrorKind::InvalidInput,
                "lifecycle startup requires both an initialized lifecycle directory and an explicit launcher configuration")),
        };
        let terminal = prepare_terminal(&config)?;
        Ok((config, launcher, terminal))
    }).await.map_err(io::Error::other)??;
    let quotas = Arc::new(quotas::Quotas::new(
        config.state_dir.as_deref(),
        launcher.as_ref(),
        config.kiro_native_root.as_deref(),
        &config.hostname,
    ));
    let codex_endpoint = codex_sdk::Endpoint::from_config(
        config.codex_app_server.as_deref(),
        config.roots.codex.as_deref(),
        config.state_dir.as_deref(),
    )
    .map(|endpoint| endpoint.with_launcher(launcher.as_ref()));
    let lifecycle = match (config.lifecycle_dir.clone(), launcher.clone()) {
        (Some(directory), Some(launcher)) => {
            let result = lifecycle::service::LifecycleService::open(
                directory,
                launcher,
                terminal.clone().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "lifecycle requires an explicit terminal service",
                    )
                })?,
                Default::default(),
                // HTTP shutdown stops admission and observers first. Accepted
                // report captures must still be able to launch their worker.
                tokio_util::sync::CancellationToken::new(),
            )
            .await;
            match result {
                Ok(service) => Some(Arc::new(service)),
                Err(error) => return Err(io::Error::other(error)),
            }
        }
        _ => None,
    };
    let worker_lifecycle = lifecycle.clone();
    let result = tokio::task::spawn_blocking(move || {
        build_app(
            config,
            shutdown,
            worker_lifecycle,
            terminal,
            launcher,
            quotas,
            codex_endpoint,
        )
    })
    .await
    .map_err(io::Error::other)
    .and_then(|result| result);
    match result {
        Ok(built) => {
            let reports = built
                .state
                .bug_report
                .as_ref()
                .map(|context| context.submissions.clone())
                .unwrap_or_default();
            // Process-evidence binding of pending Codex/Grok launches
            // (`new-status` resolution); no-op unless lifecycle,
            // managed runtime and the process scan are all configured.
            lifecycle::autobind::spawn(built.state);
            Ok(PreparedApp {
                router: built.router,
                node_router: built.node_router,
                lifecycle,
                audit: built.audit,
                reports,
            })
        }
        Err(error) => {
            if let Some(service) = lifecycle {
                let _ = service.shutdown().await;
            }
            Err(error)
        }
    }
}

fn prepare_terminal(config: &Config) -> io::Result<Option<Arc<terminal::TerminalService>>> {
    let service = config
        .ptyhost_dir
        .clone()
        .map(terminal::TerminalService::new)
        .transpose()
        .map_err(io::Error::other)?;
    if let Some(service) = &service {
        // Hosts no longer record; sweep what earlier hosts left once gone.
        match terminal::final_screen::remove_legacy_recordings(service.directory()) {
            Ok(0) => {}
            Ok(removed) => log::info(
                "terminal.legacy_recordings_removed",
                serde_json::json!({"count": removed}),
            ),
            Err(error) => log::warn(
                "terminal.legacy_recordings_failed",
                serde_json::json!({"error": error.to_string()}),
            ),
        }
    }
    Ok(service.map(Arc::new))
}

/// build_app's outputs the caller drives: the routers plus the services whose
/// shutdown and background tasks the caller owns.
struct BuiltApp {
    router: Router,
    node_router: Option<Router>,
    audit: Option<Arc<audit::AuditService>>,
    /// The router's state, for background tasks started from the async context.
    state: AppState,
}

fn build_app(
    mut config: Config,
    shutdown: tokio_util::sync::CancellationToken,
    lifecycle: Option<Arc<lifecycle::service::LifecycleService>>,
    terminal: Option<Arc<terminal::TerminalService>>,
    launcher: Option<lifecycle::launcher::Config>,
    quotas: Arc<quotas::Quotas>,
    codex_endpoint: Option<codex_sdk::Endpoint>,
) -> io::Result<BuiltApp> {
    let launch_adapters = launcher
        .as_ref()
        .map(lifecycle::launcher::entries)
        .unwrap_or_default()
        .into_iter()
        .map(|entry| state::LaunchAdapter {
            source: entry.source,
        })
        .collect();
    let exec_jobs = exec_jobs::Jobs::open(config.state_dir.as_deref(), launcher, shutdown.clone())?;
    let agent_usage = agent_usage::AgentUsage::new(&config, quotas.clone(), shutdown.clone());
    let kiro_catalog = sessions::kiro::Catalog::new(&config, shutdown.clone())?;
    if let Some(catalog) = &kiro_catalog {
        config.roots.kiro = Some(catalog.root.clone());
    }
    let metadata = config
        .state_dir
        .as_deref()
        .map(metadata::MetadataStore::open)
        .transpose()
        .map_err(io::Error::other)?
        .map(Arc::new);
    let native_sdks = native_sdk::NativeSdks::new(
        &config,
        lifecycle.clone(),
        shutdown.clone(),
        kiro_catalog,
        metadata.clone(),
    )?;
    let audit = config
        .audit_dir
        .clone()
        .map(|directory| {
            audit::AuditService::open(directory, config.audit_limits.clone(), shutdown.clone())
        })
        .transpose()?
        .map(Arc::new);
    let runtime = config
        .ptyhost_dir
        .as_ref()
        .map(|directory| {
            let client = ptyhost_client::HostClient::new(
                directory,
                ptyhost_client::Limits {
                    max_line_bytes: 4 * 1024 * 1024, // ptyhost protocol::MAX_LINE; a 1 MiB send plus its guard envelope
                    operation_timeout: std::time::Duration::from_secs(10),
                    ..Default::default()
                },
            )
            .map_err(io::Error::other)?;
            runtime::ManagedRuntime::new(client, Default::default())
                .map(Arc::new)
                .map_err(io::Error::other)
        })
        .transpose()?;
    let search_cache_dir = config.search_cache_dir.clone();
    let files = Some(Arc::new(files::FileService::default()));
    let files_write = if terminal.is_some() || !config.file_write_roots.is_empty() {
        Some(Arc::new(
            files::WriteService::open(config.state_dir.clone()).map_err(io::Error::other)?,
        ))
    } else {
        None
    };
    let mut capabilities = state::capabilities();
    config.integrations.apply(&mut capabilities);
    capabilities["session_clone_local_codex"] = serde_json::json!(
        cfg!(target_os = "linux")
            && config.state_dir.is_some()
            && (config.roots.codex.is_some()
                || config.roots.droid.is_some()
                || config.agy_home.is_some())
    );
    capabilities["terminal_transport"] = serde_json::json!(terminal.is_some());
    capabilities["terminal"] = serde_json::json!(terminal.is_some());
    capabilities["terminal_create"] = serde_json::json!(lifecycle.is_some());
    capabilities["terminal_pending"] = serde_json::json!(lifecycle.is_some());
    capabilities["terminal_bind"] = serde_json::json!(lifecycle.is_some());
    capabilities["terminal_takeover"] = serde_json::json!(lifecycle.is_some());
    capabilities["terminal_complete_dir"] = serde_json::json!(lifecycle.is_some());
    // Stop a managed instance through its host (Ctrl-D → guarded stop); never
    // an external process. Needs the terminal transport and the lifecycle service.
    capabilities["session_freeze"] =
        serde_json::json!(cfg!(target_os = "linux") && lifecycle.is_some() && terminal.is_some());
    capabilities["session_stop"] = serde_json::json!(lifecycle.is_some() && terminal.is_some());
    capabilities["terminal_backend"] = serde_json::json!(terminal.is_some());
    // Raw HTTP text/key input under the page's terminal lease; not a send ledger.
    capabilities["terminal_input"] = serde_json::json!(terminal.is_some());
    capabilities["metadata"] = serde_json::json!(metadata.is_some());
    capabilities["session_relations"] = serde_json::json!(metadata.is_some());
    capabilities["files"] = serde_json::json!(files.is_some());
    capabilities["audit"] = serde_json::json!(audit.is_some());
    let codex_sdk = codex_endpoint
        .map(|endpoint| {
            codex_sdk::CodexSdk::new(
                endpoint,
                shutdown.clone(),
                config.state_dir.clone(),
                metadata.clone(),
            )
        })
        .transpose()?;
    capabilities["codex_sdk"] = serde_json::json!(
        codex_sdk.is_some()
            && !lifecycle
                .as_ref()
                .is_some_and(|service| service.cli_missing(lifecycle::model::Source::Codex))
    );
    capabilities["native_sdks"] = native_sdks.capabilities();
    capabilities["native_sdk_unavailable"] = native_sdks.unavailable();
    // Explicit private trash directory only; routes stay 501 without it.
    let trash = config
        .trash_dir
        .clone()
        .map(|directory| trash::TrashService::open(directory, config.roots.clone()))
        .transpose()?
        .map(Arc::new);
    if let Some(trash) = &trash
        && let Err(error) = trash
            .trashed_sessions()
            .map_err(|error| error.to_string())
            .and_then(|rows| native_sdks.observe_inventory(&rows))
    {
        crate::log::warn(
            "native_sdk.trash_receipts_reconcile_failed",
            serde_json::json!({"error": error}),
        );
    }
    capabilities["trash"] = serde_json::json!(trash.is_some());
    // Native CLI liveness is always discovered on supported platforms.
    // Explicit proc paths remain injectable for isolated tests.
    let proc_scan = runtime::procscan::ProcScanner::supported().then(|| {
        let grok_active = config
            .grok_active
            .clone()
            .or_else(|| {
                config
                    .roots
                    .grok_home()
                    .map(|home| home.join("active_sessions.json"))
            })
            .or_else(|| {
                lifecycle::model::expand_user(std::path::Path::new("~/.grok/active_sessions.json"))
            });
        Arc::new(runtime::procscan::ProcScanner::new(
            config.proc_root.clone(),
            grok_active,
            runtime::procscan::SessionRoots::new(
                [
                    &config.roots.claude,
                    &config.roots.codex,
                    &config.roots.grok,
                    &config.roots.kiro,
                    &config.roots.codebuddy,
                    &config.roots.droid,
                    &config.roots.omp,
                ]
                .into_iter()
                .flatten()
                .map(std::path::PathBuf::as_path),
            )
            .with_agy_home(config.agy_home.clone())
            .with_grok_home(config.roots.grok_home()),
        ))
    });
    capabilities["live"] = serde_json::json!(proc_scan.is_some());
    capabilities["live_partial"] = serde_json::json!(cfg!(windows));
    capabilities["codex_preview"] = serde_json::json!(true);
    // True only with the bundle directory, repository, audit log,
    // terminal transport and lifecycle service together; which CLI a worker
    // runs is decided per request from the source (503 when none).
    capabilities["bug_report"] = serde_json::json!(
        config.bug_report_dir.is_some()
            && config.bug_report_repo.is_some()
            && audit.is_some()
            && terminal.is_some()
            && lifecycle.is_some()
            && metadata.is_some()
            && files_write.is_some()
    );
    capabilities["exec_sources"] = serde_json::json!(
        exec_jobs
            .as_ref()
            .map(|jobs| jobs.sources())
            .unwrap_or_default()
    );
    capabilities["bug_report_worker"] =
        serde_json::json!(config.bug_report_worker && capabilities["bug_report"] == true);
    let local_node_id = config
        .node_id_file
        .as_deref()
        .map(hub::identity::node_id)
        .transpose()?
        .map(Arc::<str>::from);
    // Only full listener configuration opens authenticated Hub transport.
    let node = match (&config.node_token_file, &config.node_id_file) {
        (Some(token), Some(_)) => Some(Arc::new(api::node_auth::NodeIdentity {
            node_id: local_node_id
                .as_deref()
                .expect("configured identity")
                .to_owned(),
            token: hub::NodeToken::load(token)?,
            peers: config.node_peers.clone(),
        })),
        _ => None,
    };
    capabilities["conversation_send"] = serde_json::json!(
        metadata.is_some() && terminal.is_some() && lifecycle.is_some() && files_write.is_some()
    );
    capabilities["cli_chat_sources"] = serde_json::json!([
        "claude",
        "codex",
        "grok",
        "opencode",
        "agy",
        "kiro",
        "codebuddy",
        "droid",
        "omp"
    ]);
    capabilities["conversation_path_completion"] = capabilities["conversation_send"].clone();
    let tree_delete_sources: Vec<&'static str> =
        if trash.is_some() && cfg!(target_os = "linux") && config.state_dir.is_some() {
            [
                ("claude", config.roots.claude.is_some()),
                ("codex", config.roots.codex.is_some()),
                ("grok", config.roots.grok.is_some()),
                ("droid", config.roots.droid.is_some()),
                ("codebuddy", config.roots.codebuddy.is_some()),
                ("omp", config.roots.omp.is_some()),
            ]
            .into_iter()
            .filter_map(|(source, enabled)| enabled.then_some(source))
            .collect()
        } else {
            Vec::new()
        };
    capabilities["session_delete_tree"] = serde_json::json!(!tree_delete_sources.is_empty());
    capabilities["session_delete_tree_sources"] = serde_json::json!(tree_delete_sources);
    let voice = voice::VoiceService::from_env();
    capabilities["voice_input"] = serde_json::json!(voice.is_some());
    capabilities["voice_providers"] = serde_json::json!(
        voice
            .as_ref()
            .map(|service| service.configured_providers())
            .unwrap_or_default()
    );
    let ime = ime::ImeService::from_env();
    capabilities["web_ime"] = serde_json::json!(ime.is_some());
    let capabilities = Arc::new(capabilities);
    let assets = Arc::new(assets::Assets::load(
        &config.web_dir,
        &config.hostname,
        &capabilities,
    )?);
    // One configurable read pool; the
    // response/probe pools are derived by the documented ratios. The cache
    // budgets are process-wide and fixed by the first app built.
    let pools = config.pools.clone();
    if !sessions::budgets::configure(pools.caches()) {
        log::warn("cache.budgets_already_fixed", serde_json::Value::Null);
    }
    if let (Some(home), Some(root)) = (config.roots.grok_home(), &config.roots.grok_unified) {
        sessions::grok_unified::Mirror::new(home.to_path_buf(), root.clone())
            .spawn(shutdown.clone())?;
    }
    // OpenCode keeps sessions in SQLite. Its mirror directory must exist
    // before the index freezes its roots; the mirror runs until shutdown.
    if let (Some(database), Some(root)) =
        (config.opencode_db.clone(), config.roots.opencode.clone())
    {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&root)?;
        sessions::opencode::Mirror::new(database, root).spawn(shutdown.clone())?;
    }
    let agy_transfer =
        if let (Some(home), Some(root)) = (config.agy_home.clone(), config.roots.agy.clone()) {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder.create(&root)?;
            let mirror = sessions::agy::Mirror::new(home.clone(), root.clone())
                .with_transcript_home(config.agy_transcript_home.clone())
                .spawn(shutdown.clone())?;
            Some(transfer::agy::Store {
                home,
                root: root.canonicalize()?,
                transcript_home: config.agy_transcript_home.clone(),
                mirror,
            })
        } else {
            None
        };
    // The canonical spelling rows carry in `path`.
    let opencode_root = config
        .roots
        .opencode
        .as_ref()
        .and_then(|root| root.canonicalize().ok());
    let transfer = if cfg!(target_os = "linux")
        && (config.roots.codex.is_some()
            || config.roots.claude.is_some()
            || config.roots.grok.is_some()
            || config.roots.droid.is_some()
            || agy_transfer.is_some()
            || config.roots.codebuddy.is_some()
            || config.roots.omp.is_some())
    {
        config
            .state_dir
            .as_ref()
            .map(|dir| {
                transfer::service::TransferService::open_with_names(
                    dir.join("transfers"),
                    config.roots.clone(),
                    metadata.clone(),
                    config.codex_index.clone(),
                    agy_transfer,
                )
            })
            .transpose()
            .map_err(io::Error::other)?
            .map(Arc::new)
    } else {
        None
    };
    let reader = Reader {
        store: Arc::new(
            sessions::SessionStore::with_metadata_and_names(
                config.roots.clone(),
                metadata.clone(),
                config.codex_index,
            )
            .with_trash(trash.clone()),
        ),
        workers: Arc::new(Semaphore::new(pools.read_workers)),
    };
    let runtime_probes = Arc::new(Semaphore::new(pools.runtime_probes()));
    // The search-text cache (persistent only with the explicit
    // directory) and its own parse budget. Bodies are built on search requests.
    let search = Arc::new(search::service::SearchService::open(
        reader.store.clone(),
        search_cache_dir,
        config.search_cache_bytes,
        config.search_fold_bytes,
        config.search_workers,
    )?);
    // Every dependency of a bug-report worker must be configured —
    // the bundle directory and repository, the audit log (events.jsonl is the
    // core of a report), the terminal transport and the lifecycle service —
    // else the route stays 501 `bug_report_disabled`.
    let bug_report = match (
        &config.bug_report_dir,
        &config.bug_report_repo,
        &audit,
        &terminal,
        &lifecycle,
        config.ptyhost_dir.as_ref(),
    ) {
        (Some(directory), Some(repository), Some(audit), Some(_), Some(lifecycle), Some(host))
            if config.audit_dir.is_some() =>
        {
            let service = bug_report::BugReportService::open(
                directory.clone(),
                repository.clone(),
                config.audit_dir.clone().expect("checked above"),
                assets.build.clone(),
            )?;
            let client = ptyhost_client::HostClient::new(
                host,
                ptyhost_client::Limits {
                    max_line_bytes: 4 * 1024 * 1024, // ptyhost protocol::MAX_LINE; a 1 MiB send plus its guard envelope
                    operation_timeout: std::time::Duration::from_secs(10),
                    ..Default::default()
                },
            )
            .map_err(io::Error::other)?;
            Some(Arc::new(bug_report::worker::WorkerContext {
                service: Arc::new(service),
                lifecycle: lifecycle.clone(),
                client: Arc::new(client),
                audit: audit.clone(),
                shutdown: shutdown.clone(),
                submissions: tokio_util::task::TaskTracker::new(),
            }))
        }
        _ => None,
    };
    // Live question cards (Claude hook files under the state dir) and
    // Codex approvals (read-only screen capture of the managed instance).
    let prompts = Arc::new(
        bridge::LivePrompts::new(config.state_dir.as_deref(), config.ptyhost_dir.as_deref())
            .map_err(io::Error::other)?,
    );
    let ui_events = Arc::new(ui_events::EventBus::default());
    let conversations = match (&metadata, &terminal, &runtime, &lifecycle, &files_write) {
        (Some(metadata), Some(terminal), Some(runtime), Some(lifecycle), Some(writer)) => {
            let directory = metadata.directory().join("conversations");
            let store = Arc::new(
                conversation::store::Store::open(&directory)
                    .map_err(|e| io::Error::other(e.message))?,
            );
            let events = ui_events.clone();
            store.on_draft_change(move || events.publish_drafts());
            Some(Arc::new(
                conversation::Conversations::new(
                    store,
                    reader.clone(),
                    lifecycle.clone(),
                    Arc::new(delivery::target::ManagedResolver {
                        runtime: runtime.clone(),
                        reader: reader.clone(),
                        lifecycle: Some(lifecycle.clone()),
                        probes: runtime_probes.clone(),
                        proc_scan: proc_scan.clone(),
                    }),
                    Arc::new(delivery::driver::HostTerminalDriver::new(terminal.clone())),
                    writer.clone(),
                    bug_report.as_ref().map(|ctx| ctx.service.clone()),
                )
                .with_codex_sdk(codex_sdk.clone())
                .with_native_sdks(native_sdks.clone()),
            ))
        }
        _ => None,
    };
    if let Some(service) = &conversations {
        service.housekeeping(shutdown.clone());
    }
    storage_maintenance::spawn(config.state_dir.clone(), shutdown.clone());
    let shell_env = config.shell_env_command.clone().map(|command| {
        let watch = config.shell_env_watch.clone();
        let service = Arc::new(shell_env::ShellEnv::new(command, watch));
        // The baseline: what the wrapper produces now, as this service loaded it.
        let startup = service.clone();
        tokio::spawn(async move {
            startup.check().await;
        });
        service
    });
    if let Some(service) = &transfer {
        service.clone().housekeeping(shutdown.clone());
    }
    let state = AppState {
        exec_jobs,
        sdk_streams: Arc::default(),
        agent_usage,
        quotas,
        cleanup_counts: Arc::new(cleanup::Counts::default()),
        transfer,
        shell_env,
        voice,
        ime,
        opencode_root,
        agy_home: config.agy_home.clone(),
        agy_root: config.roots.agy.clone(),
        conversations,
        assets,
        capabilities,
        terminal,
        metadata,
        lifecycle,
        launch_adapters: Arc::new(launch_adapters),
        lifecycle_http: Arc::new(Semaphore::new(pools.responses())),
        media: Arc::new(media::MediaStore::new()),
        history_pages: Arc::new(sessions::PageStore::with_page_events(
            pools.history_page_events,
        )),
        history_page_http: Arc::new(Semaphore::new(pools.responses())),
        media_http: Arc::new(Semaphore::new(pools.responses())),
        media_jobs: Arc::new(Semaphore::new(2)),
        files,
        file_jobs: Arc::new(Semaphore::new(2)),
        files_write,
        file_write_http: Arc::new(Semaphore::new(pools.responses())),
        runtime,
        runtime_probes,
        proc_scan,
        unread: api::unread::Pool::new(pools.read_workers),
        observations: observe::WatchHub::new(reader.clone(), shutdown.clone()),
        reader,
        searches: Arc::new(Semaphore::new(2)),
        search,
        hostname: config.hostname.into(),
        public_hosts: config.public_hosts.into(),
        shutdown,
        audit: audit.clone(),
        trash,
        node,
        local_node_id,
        resource_agent_enabled: config.resource_agent_enabled,
        bug_report_worker: config.bug_report_worker,
        bug_report,
        prompts,
        polls: Arc::new(polls::PollCache::default()),
        ui_events,
        codex_sdk,
        native_sdks,
    };
    exec_jobs::track_parents(&state);
    api::cleanup::spawn(state.clone());
    runtime::process_links::spawn(state.clone());
    runtime::spawn::spawn(state.clone());
    // Same state, own gate, no static fallback: everything the hub proxies.
    let node_router = state.node.as_ref().map(|_| {
        let routes = api::node_router()
            .layer(middleware::from_fn_with_state(
                state.clone(),
                api::transfer_fence::middleware,
            ))
            .with_state(state.clone());
        api::session_address::wrap(
            routes,
            api::session_address::Owner::Node(std::sync::Arc::new(state.clone())),
        )
        .layer(middleware::from_fn(api::gzip_middleware))
        .layer(middleware::from_fn(log::requests))
        .layer(DefaultBodyLimit::disable())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            api::node_auth::node_auth,
        ))
    });
    let router = Router::new()
        .nest("/api", api::router())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            api::transfer_fence::middleware,
        ))
        .fallback(assets::serve)
        .with_state(state.clone());
    let router = api::session_address::wrap(
        router,
        api::session_address::Owner::Node(std::sync::Arc::new(state.clone())),
    )
    .layer(middleware::from_fn(api::gzip_middleware))
    .layer(middleware::from_fn(log::requests))
    .layer(DefaultBodyLimit::disable())
    .layer(middleware::from_fn_with_state(
        state.clone(),
        security::local_only,
    ));
    Ok(BuiltApp {
        router,
        node_router,
        audit,
        state,
    })
}

pub(crate) mod session_links;

mod file_version;
