use std::sync::Arc;

use axum::{
    body::{Body, Bytes},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::{
    assets::Assets,
    error::ApiError,
    sessions::{SessionError, SessionStore},
};

/// Per-source availability only; ID selection goes through the lifecycle
/// service's entry catalog.
#[derive(Clone)]
pub struct LaunchAdapter {
    pub source: crate::lifecycle::model::Source,
}

#[derive(Clone)]
pub struct AppState {
    pub(crate) exec_jobs: Option<Arc<crate::exec_jobs::Jobs>>,
    pub(crate) sdk_streams: Arc<crate::api::sdk_resume::Registry>,
    pub agent_usage: Arc<crate::agent_usage::AgentUsage>,
    pub quotas: Arc<crate::quotas::Quotas>,
    pub(crate) cleanup_counts: Arc<crate::cleanup::Counts>,
    pub transfer: Option<Arc<crate::transfer::service::TransferService>>,
    pub assets: Arc<Assets>,
    pub capabilities: Arc<Value>,
    pub terminal: Option<Arc<crate::terminal::TerminalService>>,
    pub metadata: Option<Arc<crate::metadata::MetadataStore>>,
    pub conversations: Option<Arc<crate::conversation::Conversations>>,
    pub lifecycle: Option<Arc<crate::lifecycle::service::LifecycleService>>,
    pub launch_adapters: Arc<Vec<LaunchAdapter>>,
    pub lifecycle_http: Arc<Semaphore>,
    pub media: Arc<crate::media::MediaStore>,
    pub history_pages: Arc<crate::sessions::PageStore>,
    pub history_page_http: Arc<Semaphore>,
    pub media_http: Arc<Semaphore>,
    pub media_jobs: Arc<Semaphore>,
    pub files: Option<Arc<crate::files::FileService>>,
    pub file_jobs: Arc<Semaphore>,
    /// Explicit write roots; `None` keeps upload/action/attachment routes `501`.
    pub files_write: Option<Arc<crate::files::WriteService>>,
    pub file_write_http: Arc<Semaphore>,
    pub runtime: Option<Arc<crate::runtime::ManagedRuntime>>,
    pub runtime_probes: Arc<Semaphore>,
    /// Native process discovery on supported platforms; `None` means the
    /// platform has no scanner implementation.
    pub proc_scan: Option<Arc<crate::runtime::procscan::ProcScanner>>,
    /// Spawner recording (needs the scan and the metadata store).
    pub reader: Reader,
    pub(crate) unread: Arc<crate::api::unread::Pool>,
    pub observations: Arc<crate::observe::WatchHub>,
    pub searches: Arc<Semaphore>,
    /// Search-text cache and parse budget; search never
    /// takes a read-pool permit.
    pub search: Arc<crate::search::service::SearchService>,
    pub hostname: Arc<str>,
    /// `Config::public_hosts`, lower-cased; the loopback gate's extra authorities.
    pub public_hosts: Arc<[String]>,
    pub shutdown: tokio_util::sync::CancellationToken,
    pub audit: Option<Arc<crate::audit::AuditService>>,
    /// Session recycle bin; `None` keeps delete/trash routes `501`.
    pub trash: Option<Arc<crate::trash::TrashService>>,
    /// Agy's private mirror (including deletion receipts) and read-only native home.
    pub agy_root: Option<std::path::PathBuf>,
    pub agy_home: Option<std::path::PathBuf>,
    /// SessionDock's OpenCode mirror; deleting an OpenCode session removes
    /// its mirrored directory under this root at once.
    pub opencode_root: Option<std::path::PathBuf>,
    /// Node identity behind the second listener; `None` keeps
    /// `/api/meta` at `protocol: 0` and no hub can register us.
    pub node: Option<Arc<crate::api::node_auth::NodeIdentity>>,
    pub local_node_id: Option<Arc<str>>,
    pub resource_agent_enabled: bool,
    pub bug_report_worker: bool,
    /// Bug-report bundles and workers; `None` keeps
    /// `POST /api/bug-report` 501 and `capabilities.bug_report` false.
    pub bug_report: Option<Arc<crate::bug_report::worker::WorkerContext>>,
    /// Live `prompt` sources for `/api/messages` and `/api/watch`:
    /// Claude question-card files under the state dir, Codex approvals off
    /// the managed instance screen; JSON `null` when neither applies.
    pub prompts: Arc<crate::bridge::LivePrompts>,
    /// Assembled `/api/live` and `/api/term/list` answers keyed on the
    /// source snapshots they came from (docs/liveness.md "Response caches").
    pub polls: Arc<crate::polls::PollCache>,
    pub ui_events: Arc<crate::ui_events::EventBus>,
    /// Shared Codex app-server bridge; `None` keeps `/api/codex-sdk/*` 501.
    pub codex_sdk: Option<Arc<crate::codex_sdk::CodexSdk>>,
    pub native_sdks: Arc<crate::native_sdk::NativeSdks>,
    /// Login-shell environment drift (`SESSIONDOCK_SHELL_ENV_COMMAND`);
    /// `None` answers `/api/shell-env` with `configured: false`.
    pub shell_env: Option<Arc<crate::shell_env::ShellEnv>>,
    /// OpenRouter multimodal voice transcription (`OPENROUTER_API_KEY` /
    /// `SESSIONDOCK_VOICE_API_KEY`); `None` keeps `/api/voice/transcribe` 501.
    pub voice: Option<Arc<crate::voice::VoiceService>>,
    /// Upstream Pinyin Jiajia Web IME proxy (`SESSIONDOCK_IME_URL` / `etc/ime.json`);
    /// `None` keeps `/api/ime/*` 501 and `capabilities.web_ime` false.
    pub ime: Option<Arc<crate::ime::ImeService>>,
}

impl AppState {
    pub fn codex_sdk_available(&self) -> bool {
        self.codex_sdk.is_some()
            && !self
                .lifecycle
                .as_ref()
                .is_some_and(|service| service.cli_missing(crate::lifecycle::model::Source::Codex))
    }
}

#[derive(Clone)]
pub struct Reader {
    pub store: Arc<SessionStore>,
    pub workers: Arc<Semaphore>,
}

/// Queue for an available permit; closing the pool interrupts waiting requests.
/// Dropping the future while queued (a cancelled request) leaves the queue;
/// once returned, the permit is the caller's to hold through its work.
pub async fn admit(
    pool: &Arc<Semaphore>,
    code: &'static str,
) -> Result<OwnedSemaphorePermit, ApiError> {
    pool.clone()
        .acquire_owned()
        .await
        .map_err(|_| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, code, "服务正在关闭"))
}

impl Reader {
    /// Queue for a blocking worker; the caller owns
    /// the permit and must keep it until its blocking work has really ended.
    pub async fn acquire(&self) -> Result<OwnedSemaphorePermit, ApiError> {
        admit(&self.workers, "reader_busy").await
    }

    /// Only bounded background coordinators use a waiting admission. Their
    /// cancellation must not release a permit once blocking work has started.
    pub async fn run_wait<T, F>(
        &self,
        cancel: &tokio_util::sync::CancellationToken,
        work: F,
    ) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&SessionStore) -> Result<T, SessionError> + Send + 'static,
    {
        let permit = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "cancelled", "观察已取消")),
            permit = self.workers.clone().acquire_owned() => permit.map_err(|_| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "reader_busy", "读取服务已关闭"))?,
        };
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            work(&store)
        })
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "reader_failed",
                "只读任务失败",
            )
        })?
        .map_err(ApiError::from)
    }

    /// Queue then spawn: a request cancelled while queued never
    /// holds a permit; one cancelled after spawning retains it until the
    /// blocking work ends.
    pub async fn run<T, F>(&self, work: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&SessionStore) -> Result<T, SessionError> + Send + 'static,
    {
        let permit = self.acquire().await?;
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            work(&store)
        })
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "reader_failed",
                "只读任务失败",
            )
        })?
        .map_err(ApiError::from)
    }
}

/// Serialize large read results inside the bounded worker, not on the async
/// reactor. Holds `Bytes` so a body served from a cache (the session list)
/// is shared, not copied.
pub struct JsonBytes(pub Bytes);

impl JsonBytes {
    pub fn new(value: &Value) -> Self {
        Self(Bytes::from(
            serde_json::to_vec(value).expect("serde_json::Value serializes"),
        ))
    }
}

impl IntoResponse for JsonBytes {
    fn into_response(self) -> Response {
        let length = self.0.len();
        let mut response = Body::from(self.0).into_response();
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            "application/json; charset=utf-8".parse().unwrap(),
        );
        response
            .headers_mut()
            .insert("x-sessiondock-decoded-length", length.into());
        response
    }
}

pub fn capabilities() -> Value {
    json!({
        "backend": "rust", "stage": "replacement", "read_only": false,
        "storage_namespace": "sessiondock.",
        "cleanup_counts": true, "sessions": true, "watch": true, "search": true, "live": false,
        "terminal": false, "audit": false, "files": false,
        "hub": false, "trash": false,
        "session_delete_tree": false, "bug_report": false, "session_clone_local_codex": false,
        "voice_input": false,
        "web_ime": false,
        "media": true, "media_remote": true, "media_lazy": true, "history_pages": true, "unread_batch": true, "ui_events": true, "list_delta": true,
        "media_continuation": true,
        "history_semantics": "limited_native"
    })
}
