//! Read-only session list, messages, grant pages, input history, and SSE watch.
//! Page queries use opaque cursors. The publisher owns file checks and each
//! subscriber renders its own checkpoint.
//! Main-session packets carry the live `prompt` (`bridge::live`: Claude
//! question-card file, Codex approval screen),
//! and the watch loop emits `prompt_only` packets when only that changes.
//! This layer does not interpret native history or move live cursors.
use std::{convert::Infallible, sync::Arc, time::Duration};

use axum::{
    body::{Body, Bytes},
    extract::{Path, Query, State, rejection::QueryRejection},
    http::{HeaderMap, StatusCode, header},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    bridge::{CodexProbe, LivePrompts, PromptScope},
    error::ApiError,
    files::FileService,
    media::MediaStore,
    sessions::{MessageBody, MessageQuery, PageStore, SessionError, SessionStore},
    state::{AppState, JsonBytes},
};

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct ListQuery {
    identity: String,
    force: String,
    sig: String,
    children: String,
    expanded: String,
    project: String,
}

/// Responses above this many bytes schedule a coalesced `malloc_trim` once
/// they have left the process (docs/read-model.md "常驻内存预算").
const LARGE_RESPONSE: usize = 4 * 1024 * 1024;

fn request_log_mode() -> crate::log::RequestLog {
    static MODE: std::sync::OnceLock<crate::log::RequestLog> = std::sync::OnceLock::new();
    *MODE.get_or_init(crate::log::RequestLog::from_env)
}

fn query_error(error: QueryRejection) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, "invalid_query", error.body_text())
}

pub async fn list(
    State(state): State<AppState>,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(query) = query.map_err(query_error)?;
    let expanded: Vec<crate::sessions::sidebar::ExpandedParent> = if query.expanded.is_empty() {
        Vec::new()
    } else {
        serde_json::from_str(&query.expanded).map_err(|error| {
            ApiError::new(StatusCode::BAD_REQUEST, "invalid_query", error.to_string())
        })?
    };
    let node_id = state
        .node
        .as_ref()
        .map(|node| node.node_id.clone())
        .unwrap_or_default();
    let host = state.hostname.clone();
    let public_node = state.local_node_id.clone();
    let scanner = state.proc_scan.clone();
    let metadata = state.metadata.clone();
    let native_sdks = state.native_sdks.clone();
    let handle = tokio::runtime::Handle::current();
    let project = crate::project_scope::ProjectScope::parse(&query.project);
    let (body, prepared) = state
        .reader
        .run(move |store| {
            let (bytes, prepared) = store.list_view_bytes_prepared(
                query.force == "1",
                &query.sig,
                (query.children == "hidden").then_some((expanded.as_slice(), node_id.as_str())),
                project.as_ref(),
                |rows| {
                    native_sdks
                        .observe_inventory(rows)
                        .map_err(|message| SessionError {
                            status: 503,
                            message,
                        })?;
                    if let (Some(scanner), Some(metadata)) = (&scanner, &metadata) {
                        crate::runtime::spawn::prepare_list(
                            scanner,
                            metadata,
                            &native_sdks,
                            &handle,
                            rows,
                        )
                        .map_err(|error| SessionError {
                            status: error.status,
                            message: error.message,
                        })?;
                    }
                    Ok(())
                },
            )?;
            if query.identity == "sid" {
                let value = if let Some(prepared) = prepared {
                    let mut map = serde_json::Map::with_capacity(
                        prepared.collections.len() + prepared.envelope.len() + 1,
                    );
                    for (name, _, rows) in prepared.collections {
                        map.insert(
                            name.into(),
                            Value::Array(rows.iter().map(|row| (**row).clone()).collect()),
                        );
                    }
                    map.extend(prepared.envelope);
                    Value::Object(map)
                } else {
                    serde_json::from_slice(&bytes).map_err(|e| SessionError {
                        status: 500,
                        message: e.to_string(),
                    })?
                };
                let value = crate::session_links::public::list(
                    value,
                    public_node.as_deref().unwrap_or(&node_id),
                    &host,
                );
                return Ok((
                    JsonBytes(serde_json::to_vec(&value).expect("inventory JSON").into()),
                    None,
                ));
            }
            Ok((JsonBytes(bytes), prepared))
        })
        .await?;
    let mut response = body.into_response();
    if let Some(prepared) = prepared {
        response.extensions_mut().insert(prepared);
    }
    Ok(response)
}

#[derive(Deserialize)]
pub struct UnreadBatch {
    views: Vec<UnreadView>,
}

#[derive(Deserialize)]
struct UnreadView {
    uid: String,
    #[serde(flatten)]
    query: MessageQuery,
}

/// Read-only POST so a changing set of background cursors fits in one request.
/// Results retain input order; one invalid view does not discard other counts.
pub async fn unread(
    State(state): State<AppState>,
    axum::Json(batch): axum::Json<UnreadBatch>,
) -> Result<axum::Json<Value>, ApiError> {
    state
        .reader
        .run(move |store| {
            let results: Vec<Value> = batch
                .views
                .into_iter()
                .map(|mut view| {
                    view.query.append = "1".into();
                    view.query.window.clear();
                    match store
                        .snapshot(&view.uid, &view.query.agent)
                        .and_then(|snapshot| snapshot.unread_summary(&view.query))
                    {
                        Ok(summary) => summary,
                        Err(error) => json!({"error": error.message, "status": error.status}),
                    }
                })
                .collect();
            Ok(axum::Json(json!({"results": results})))
        })
        .await
}

pub async fn messages(
    State(state): State<AppState>,
    Path(uid): Path<String>,
    query: Result<Query<MessageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Result<JsonBytes, ApiError> {
    let Query(query) = query.map_err(query_error)?;
    let media = state.media.clone();
    let files = state.files.clone();
    let pages = state.history_pages.clone();
    let prompts = state.prompts.clone();
    let uid_for_cli = uid.clone();
    let query_agent_empty = query.agent.is_empty();
    let started = std::time::Instant::now();
    let progress = crate::log::request_progress();
    crate::log::phase("history_reader_queue");
    let (body, scope, mut prompt, echoes, queued_ms, snapshot_ms, body_ms) = state
        .reader
        .run(move |store| {
            let queued_ms = started.elapsed().as_millis();
            if let Some(progress) = &progress {
                progress.set("history_snapshot", None);
            }
            let snapshot = store.snapshot(&uid, &query.agent)?;
            let snapshot_done_ms = started.elapsed().as_millis();
            if let Some(progress) = &progress {
                progress.set("history_render", None);
            }
            let scope = query.agent.is_empty().then(|| PromptScope::of(&snapshot));
            // A hot read splices retained bytes and leaves no projection
            // temporaries behind (a cold open's parse trims its own in
            // `Views::file`); what a large response leaves is its own
            // buffer, freed after the send, so the trim runs later and off
            // this path instead of costing every big read ~10 ms.
            let body = snapshot.messages_body(&query, &media, files.as_deref(), &pages)?;
            let prompt = claude_prompt_field(&prompts, scope.as_ref(), &snapshot, &body);
            if body.size() > LARGE_RESPONSE {
                crate::sessions::memory::release_soon();
            }
            let echoes = if query_agent_empty {
                body.echoes(&snapshot)
            } else {
                Vec::new()
            };
            let body_done_ms = started.elapsed().as_millis();
            Ok((
                body,
                scope,
                prompt,
                echoes,
                queued_ms,
                snapshot_done_ms - queued_ms,
                body_done_ms - snapshot_done_ms,
            ))
        })
        .await?;
    let read_ms = started.elapsed().as_millis();
    crate::log::phase("history_echo_reconciliation");
    retire_echo_list(&state, &uid_for_cli, &echoes).await;
    let echo_ms = started.elapsed().as_millis() - read_ms;
    // `result["prompt"]` is set for every main view:
    // null unless a Claude card or a Codex approval is live.
    if let Some(scope) = scope {
        crate::log::phase("history_live_prompt");
        codex_prompt_field(
            &state,
            scope.as_ref(),
            &mut prompt,
            &mut CodexProbe::default(),
        )
        .await;
    }
    let elapsed_ms = started.elapsed().as_millis();
    let slow = elapsed_ms >= crate::log::SLOW_MS;
    if slow || request_log_mode() == crate::log::RequestLog::All {
        crate::log::emit(
            if slow { "warn" } else { "info" },
            if slow {
                "history.open.slow"
            } else {
                "history.open.ready"
            },
            json!({
                "uid": uid_for_cli, "read_ms": read_ms, "echo_ms": echo_ms,
                "queued_ms": queued_ms, "snapshot_ms": snapshot_ms, "body_ms": body_ms,
                "read_resume_ms": read_ms - queued_ms - snapshot_ms - body_ms,
                "trace": crate::log::id_header(&headers, "x-sessiondock-trace"),
                "page": crate::log::id_header(&headers, "x-sessiondock-page"),
                "prompt_ms": elapsed_ms - read_ms - echo_ms, "ms": elapsed_ms,
            }),
        );
    }
    crate::log::phase("history_response");
    let cli = cli_field(&state, &uid_for_cli, query_agent_empty);
    Ok(JsonBytes(
        body.finish_with(prompt.as_ref(), cli.as_ref()).into(),
    ))
}

/// The Claude half of the `prompt` field, on the blocking reader (it reads
/// and may clear the card file). Runs only for a main view (`scope` given):
/// `Some(prompt)` is the field to append, `None` omits it (agent views).
fn claude_prompt_field(
    prompts: &LivePrompts,
    scope: Option<&Option<PromptScope>>,
    snapshot: &Arc<crate::sessions::ViewSnapshot>,
    body: &MessageBody,
) -> Option<Value> {
    match scope {
        Some(Some(PromptScope::Claude { sid })) => {
            Some(prompts.claude_prompt_unless(sid, |tool_id| body.answers(snapshot, tool_id)))
        }
        Some(_) => Some(Value::Null),
        None => None,
    }
}

/// The Codex half of the `prompt` field: a screen capture of the managed
/// instance, on the async runtime after the blocking read.
async fn codex_prompt_field(
    state: &AppState,
    scope: Option<&PromptScope>,
    prompt: &mut Option<Value>,
    probe: &mut CodexProbe,
) {
    if let Some(PromptScope::Codex { uid }) = scope {
        *prompt = Some(state.prompts.codex_prompt(state, uid, probe).await);
    }
}

/// Opaque grant lookups for history pages and per-message media pages. Both
/// ignore unrelated query parameters.
#[derive(Deserialize)]
pub struct PageQuery {
    cursor: String,
    #[serde(default)]
    agent: String,
    resume: Option<String>,
    next: Option<usize>,
    direction: Option<String>,
    limit: Option<usize>,
}
struct PageBody {
    bytes: Bytes,
    _permit: Arc<tokio::sync::OwnedSemaphorePermit>,
}
impl AsRef<[u8]> for PageBody {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}
/// Shared read resources for one grant-based page read on the blocking reader.
struct PageResources {
    pages: Arc<PageStore>,
    media: Arc<MediaStore>,
    files: Option<Arc<FileService>>,
}
/// Common admission, response budget and headers for grant-based page reads.
/// One of the response permits (`Pools::responses`, queued within the bounded
/// wait) is held until the response body is released.
async fn page_response<F>(
    state: AppState,
    query: Result<Query<PageQuery>, QueryRejection>,
    work: F,
) -> Result<Response, ApiError>
where
    F: FnOnce(&SessionStore, &PageResources, &PageQuery) -> Result<Vec<u8>, SessionError>
        + Send
        + 'static,
{
    let Query(query) = query.map_err(query_error)?;
    let resources = PageResources {
        pages: state.history_pages.clone(),
        media: state.media.clone(),
        files: state.files.clone(),
    };
    let permit =
        Arc::new(crate::state::admit(&state.history_page_http, "history_page_busy").await?);
    let worker_permit = permit.clone();
    let bytes = state
        .reader
        .run(move |store| {
            let _permit = worker_permit;
            Ok(JsonBytes(work(store, &resources, &query)?.into()))
        })
        .await?;
    let length = bytes.0.len();
    if length > LARGE_RESPONSE {
        crate::sessions::memory::release_soon();
    }
    let mut response = Body::from(Bytes::from_owner(PageBody {
        bytes: bytes.0,
        _permit: permit,
    }))
    .into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        "application/json; charset=utf-8".parse().unwrap(),
    );
    headers.insert(header::CONTENT_LENGTH, length.into());
    headers.insert(header::CACHE_CONTROL, "private, no-store".parse().unwrap());
    headers.insert("x-content-type-options", "nosniff".parse().unwrap());
    headers.insert("x-sessiondock-decoded-length", length.into());
    Ok(response)
}
pub async fn history_page(
    State(state): State<AppState>,
    Path(uid): Path<String>,
    query: Result<Query<PageQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    page_response(state, query, move |store, resources, query| {
        let options = crate::sessions::HistoryPageOptions {
            backward: query.direction.as_deref() == Some("backward"),
            limit: query.limit,
        };
        if query.cursor == "first" {
            return store.snapshot(&uid, &query.agent)?.first_history_page_body(
                &resources.media,
                resources.files.as_deref(),
                &resources.pages,
                &options,
            );
        }
        let grant = resources.pages.lookup_or_resume(
            &query.cursor,
            &uid,
            &query.agent,
            query.resume.as_deref(),
            query.next,
        )?;
        store.snapshot(&uid, &query.agent)?.history_page_body(
            grant,
            &query.cursor,
            &resources.media,
            resources.files.as_deref(),
            &resources.pages,
            &options,
        )
    })
    .await
}
/// Continuation of one message's typed images beyond the inline limit.
pub async fn media_page(
    State(state): State<AppState>,
    Path(uid): Path<String>,
    query: Result<Query<PageQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    page_response(state, query, move |store, resources, query| {
        let grant = resources
            .pages
            .lookup_media(&query.cursor, &uid, &query.agent)?;
        store.snapshot(&uid, &query.agent)?.media_page_body(
            grant,
            &query.cursor,
            &resources.media,
            resources.files.as_deref(),
            &resources.pages,
        )
    })
    .await
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct ViewQuery {
    uid: String,
    agent: String,
    start: u64,
    head: String,
    anchor: String,
}

impl ViewQuery {
    fn cursor(&self) -> MessageQuery {
        MessageQuery {
            agent: self.agent.clone(),
            start: self.start,
            head: self.head.clone(),
            anchor: self.anchor.clone(),
            window: "1".into(),
            ..Default::default()
        }
    }
}

pub async fn input_history(
    State(state): State<AppState>,
    query: Result<Query<ViewQuery>, QueryRejection>,
) -> Result<JsonBytes, ApiError> {
    let Query(query) = query.map_err(query_error)?;
    state
        .reader
        .run(move |store| {
            let snapshot = store.snapshot(&query.uid, &query.agent)?;
            Ok(JsonBytes::new(&snapshot.input_history()))
        })
        .await
}

struct Packet {
    body: MessageBody,
    /// The `prompt` field to append (`None` on agent views).
    prompt: Option<Value>,
    /// The `cli` field to append (`None` on agent views).
    cli: Option<Value>,
    query: MessageQuery,
}

impl Packet {
    /// The SSE data (the document with its `prompt` and `cli` appended) and
    /// the cursor the next packet continues from.
    fn data(self) -> (String, MessageQuery) {
        let data = String::from_utf8(
            self.body
                .finish_with(self.prompt.as_ref(), self.cli.as_ref()),
        )
        .expect("serde_json output and its spliced copies are UTF-8");
        if data.len() > LARGE_RESPONSE {
            crate::sessions::memory::release_soon();
        }
        (data, self.query)
    }
}

fn packet(body: MessageBody, prompt: Option<Value>, requested: MessageQuery) -> Packet {
    let query = MessageQuery {
        start: body.end(),
        head: body.head().into(),
        anchor: body.anchor().into(),
        agent: requested.agent,
        window: "1".into(),
        ..Default::default()
    };
    Packet {
        body,
        prompt,
        cli: None,
        query,
    }
}

/// Emit `{"prompt_only": true, "prompt": ...}` as a `prompt` packet.
fn prompt_only(prompt: Value) -> String {
    json!({"prompt_only": true, "prompt": prompt}).to_string()
}

/// Poll spacing for the Claude file stamp / Codex screen (0.4 s).
const PROMPT_POLL: Duration = Duration::from_millis(500);
/// How often a watcher refreshes the session's CLI state; readings younger
/// than `CLI_MAX_AGE` are shared by every watcher and CHECK (docs/cli-state.md).
const CLI_POLL: Duration = Duration::from_millis(1000);
const CLI_MAX_AGE: Duration = Duration::from_millis(900);

/// The `cli` field for a main view: the state the conversation service has
/// for this session, JSON null before its first identification.
fn cli_field(state: &AppState, uid: &str, main_view: bool) -> Option<Value> {
    if !main_view {
        return None;
    }
    let service = state.conversations.as_ref()?;
    Some(
        service
            .cli_state(uid)
            .map(|cli| cli.to_value())
            .unwrap_or(Value::Null),
    )
}

/// Refreshes the session's CLI state for a watcher tick; a failure or a
/// slow host leaves the last state in place.
async fn observe_cli(state: &AppState, uid: &str) -> Option<Value> {
    let service = state.conversations.as_ref()?;
    let observed =
        tokio::time::timeout(Duration::from_secs(8), service.observe(uid, CLI_MAX_AGE)).await;
    match observed {
        Ok(Ok(cli)) => Some(cli.to_value()),
        _ => service.cli_state(uid).map(|cli| cli.to_value()),
    }
}

/// Retires queued sends echoed by a batch's user/command records. A session
/// nothing has identified yet (a page opening the native view of a launch)
/// is resolved only if these echoes could match a queued send.
async fn retire_echo_list(
    state: &AppState,
    uid: &str,
    echoes: &[crate::conversation::cli_state::Echo],
) -> bool {
    let Some(service) = state.conversations.as_ref() else {
        return false;
    };
    if echoes.is_empty() || service.ensure_cli_key(uid, echoes).await.is_none() {
        return false;
    }
    let has_queue = service
        .cli_state(uid)
        .is_some_and(|cli| !cli.queued.is_empty());
    has_queue && service.retire_echoes(uid, echoes)
}

/// Retires queued sends echoed by this packet's user/command records.
fn retire_echoes(
    state: &AppState,
    uid: &str,
    body: &MessageBody,
    snapshot: &crate::sessions::ViewSnapshot,
) -> bool {
    let Some(service) = state.conversations.as_ref() else {
        return false;
    };
    let has_queue = service
        .cli_state(uid)
        .is_some_and(|cli| !cli.queued.is_empty());
    has_queue && service.retire_echoes(uid, &body.echoes(snapshot))
}

fn service_transcript(state: &AppState, uid: &str) -> Option<String> {
    state.conversations.as_ref()?.cli_transcript(uid)
}

/// Emit `{"cli_only": true, "cli": ...}` as a CLI-state packet.
fn cli_only(cli: &Value) -> String {
    json!({"cli_only": true, "cli": cli}).to_string()
}

pub async fn watch(
    State(state): State<AppState>,
    query: Result<Query<ViewQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(query) = query.map_err(query_error)?;
    let cursor = query.cursor();
    let main_view = query.agent.is_empty();
    let watched_uid = query.uid.clone();
    let mut subscription = state.observations.subscribe(query.uid, query.agent).await?;
    let snapshot = subscription.current()?;
    // `claude_sid` / `codex_session` only for a main session; the
    // scope comes from this view's validated records.
    let scope = cursor
        .agent
        .is_empty()
        .then(|| PromptScope::of(&snapshot))
        .flatten();
    let media = state.media.clone();
    let files = state.files.clone();
    let pages = state.history_pages.clone();
    let prompts = state.prompts.clone();
    let first_scope = scope.clone();
    let mut probe = CodexProbe::default();
    let mut first = state
        .reader
        .run(move |_| {
            let body = snapshot.messages_body(&cursor, &media, files.as_deref(), &pages)?;
            let prompt = if first_scope.is_some() {
                claude_prompt_field(&prompts, Some(&first_scope), &snapshot, &body)
            } else {
                None
            };
            let echoes = if main_view {
                body.echoes(&snapshot)
            } else {
                Vec::new()
            };
            let initial_claude_rev = match &first_scope {
                Some(PromptScope::Claude { sid }) => prompts.claude_revision(sid),
                _ => None,
            };
            Ok((packet(body, prompt, cursor), echoes, initial_claude_rev))
        })
        .await?;
    let initial_claude_rev = first.2;
    let first_echoes = std::mem::take(&mut first.1);
    let mut first = first.0;
    codex_prompt_field(&state, scope.as_ref(), &mut first.prompt, &mut probe).await;
    if main_view {
        // Identify the session first so the echoes retire against its key.
        let observed = observe_cli(&state, &watched_uid).await;
        first.cli = if retire_echo_list(&state, &watched_uid, &first_echoes).await {
            cli_field(&state, &watched_uid, true)
        } else {
            observed.or_else(|| cli_field(&state, &watched_uid, true))
        };
    }
    let stream = async_stream::stream! {
        // `prompt_revision` / `codex_prompt`: what the last packet carried.
        let mut claude_revision = initial_claude_rev;
        let mut codex_prompt = first.prompt.clone().unwrap_or(Value::Null);
        let mut last_cli = first.cli.clone().unwrap_or(Value::Null);
        let mut poll = tokio::time::interval(PROMPT_POLL);
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let cli_watched = main_view && state.conversations.is_some();
        let claude_view = matches!(scope, Some(PromptScope::Claude { .. }));
        // Editor text, input code, transcript and view anchor of the last
        // rewind check: an unchanged screen and view is not classified again.
        let mut last_rewind_probe = (Value::Null, Value::Null, None, String::new());
        let mut cli_poll = tokio::time::interval(CLI_POLL);
        cli_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        cli_poll.tick().await; // The first packet already carried a reading.
        // A byte checkpoint does not encode the browser's metadata version.
        // Always send one aligned batch so a reconnect catches a preference or
        // menu change that occurred between its HTTP snapshot and subscribe.
        let (first_data, mut cursor) = first.data();
        yield Ok::<Event, Infallible>(Event::default().data(first_data));
        loop {
            let changed = tokio::select! {
                _ = state.shutdown.cancelled() => break,
                changed = subscription.changed() => changed,
                _ = cli_poll.tick(), if cli_watched => {
                    // A changed input state, editor or queue without new
                    // records is a `cli_only` packet.
                    let mut observed = observe_cli(&state, &watched_uid).await;
                    // A Claude TUI rewind leaves the JSONL untouched until the
                    // next input; follow it from the editor and transcript.
                    if claude_view
                        && let Some(current) = &observed
                        && let Ok(snapshot) = subscription.peek()
                    {
                        let probe = (current["editor"]["text"].clone(), current["input"]["code"].clone(),
                            service_transcript(&state, &watched_uid), snapshot.anchor.clone());
                        if probe != last_rewind_probe {
                            last_rewind_probe = probe;
                            if super::metadata::follow_cli_rewind(&state, &watched_uid, current, &snapshot).await {
                                observed = cli_field(&state, &watched_uid, true);
                            }
                        }
                    }
                    if let Some(current) = observed
                        && current != last_cli
                    {
                        last_cli = current;
                        yield Ok(Event::default().data(cli_only(&last_cli)));
                    }
                    continue;
                }
                _ = poll.tick(), if scope.is_some() => {
                    // A changed card file stamp or approval screen
                    // without new records is a `prompt_only` packet.
                    match &scope {
                        Some(PromptScope::Claude { sid }) => {
                            let live = state.prompts.clone();
                            let wanted = sid.clone();
                            let prev_rev = claude_revision;
                            let current = tokio::task::spawn_blocking(move || {
                                let rev = live.claude_revision(&wanted);
                                if rev != prev_rev {
                                    let prompt = if rev.is_some() {
                                        live.claude_prompt_raw(&wanted)
                                    } else {
                                        Value::Null
                                    };
                                    Some((rev, prompt))
                                } else {
                                    None
                                }
                            })
                            .await
                            .ok()
                            .flatten();
                            if let Some((rev, prompt)) = current {
                                claude_revision = rev;
                                yield Ok(Event::default().data(prompt_only(prompt)));
                            }
                        }
                        Some(PromptScope::Codex { uid }) => {
                            let current = state.prompts.codex_prompt(&state, uid, &mut probe).await;
                            if current != codex_prompt {
                                codex_prompt = current.clone();
                                yield Ok(Event::default().data(prompt_only(current)));
                            }
                        }
                        None => {}
                    }
                    continue;
                }
            };
            let request_cursor = cursor.clone();
            let snapshot = changed.and_then(|_| subscription.current());
            let media = state.media.clone();
            let files = state.files.clone();
            let pages = state.history_pages.clone();
            let prompts = state.prompts.clone();
            let packet_scope = scope.clone();
            let echo_state = state.clone();
            let echo_uid = watched_uid.clone();
            let result = match snapshot {
                Ok(snapshot) => state.reader.run_wait(&state.shutdown, move |_| {
                    let body = snapshot.messages_body(&request_cursor, &media, files.as_deref(), &pages)?;
                    let prompt = if packet_scope.is_some() {
                        claude_prompt_field(&prompts, Some(&packet_scope), &snapshot, &body)
                    } else {
                        None
                    };
                    if main_view {
                        retire_echoes(&echo_state, &echo_uid, &body, &snapshot);
                    }
                    // `_claude_prompt` may have deleted the file: resync the stamp off the async worker.
                    let next_claude_rev = match &packet_scope {
                        Some(PromptScope::Claude { sid }) => prompts.claude_revision(sid),
                        _ => None,
                    };
                    Ok((packet(body, prompt, request_cursor), next_claude_rev))
                }).await,
                Err(error) => Err(error),
            };
            match result {
                Ok((mut next, next_claude_rev)) => {
                    codex_prompt_field(&state, scope.as_ref(), &mut next.prompt, &mut probe).await;
                    if main_view {
                        next.cli = cli_field(&state, &watched_uid, true);
                        last_cli = next.cli.clone().unwrap_or(Value::Null);
                    }
                    match &scope {
                        Some(PromptScope::Claude { .. }) => claude_revision = next_claude_rev,
                        Some(PromptScope::Codex { .. }) => codex_prompt = next.prompt.clone().unwrap_or(Value::Null),
                        None => {}
                    }
                    // The publisher already compares the complete revision,
                    // including view metadata. A changed agent menu/preference
                    // can have exactly the same byte checkpoint and no messages.
                    let (data, query) = next.data();
                    yield Ok(Event::default().data(data));
                    cursor = query;
                }
                Err(error) => {
                    yield Ok(Event::default().event("migration-error")
                        .data(json!({"error": error.message, "code": error.code,
                            "status": error.status.as_u16()}).to_string()));
                    break;
                }
            }
        }
    };
    let mut response = Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("ping"),
        )
        .into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", "no".parse().unwrap());
    Ok(response)
}

/// Read-only batch lookup. Missing and ambiguous are distinct from transport failure.
pub async fn resolve_links(
    State(state): State<AppState>,
    axum::Json(body): axum::Json<crate::session_links::Request>,
) -> Result<axum::Json<Value>, ApiError> {
    let records = state
        .transfer
        .as_ref()
        .map(|t| t.link_records())
        .unwrap_or_default();
    let metadata = state.metadata.clone();
    let native = state.native_sdks.clone();
    let codex = state.codex_sdk.clone();
    let node = state
        .node
        .as_ref()
        .map(|n| n.node_id.clone())
        .or_else(|| state.local_node_id.as_deref().map(str::to_owned));
    state
        .reader
        .run(move |store| {
            let mut rows = if body.exact {
                store
                    .search_snapshot()?
                    .list
                    .get_mut("sessions")
                    .and_then(Value::as_array_mut)
                    .map(std::mem::take)
                    .unwrap_or_default()
            } else {
                store
                    .search_arc_pool()?
                    .rows
                    .iter()
                    .map(|row| (**row).clone())
                    .collect()
            };
            let indexed: std::collections::HashSet<_> =
                rows.iter().filter_map(|r| r["uid"].as_str()).collect();
            let mut pending = native.pending();
            if let Some(sdk) = codex {
                pending.extend(sdk.pending().map_err(|e| SessionError {
                    status: 503,
                    message: e.to_string(),
                })?);
            }
            let pending = pending
                .into_iter()
                .filter(|r| r["uid"].as_str().is_some_and(|u| !indexed.contains(u)))
                .collect::<Vec<_>>();
            rows.extend(pending);
            let mut aliases_unavailable = false;
            if let Some(store) = metadata {
                let meta = store.snapshot();
                meta.enrich(&mut rows);
                if !body.exact {
                    let graph = store.continued_records().unwrap_or_else(|error| {
                        crate::log::warn(
                            "sessions.continued_index.read",
                            json!({"error":error.message}),
                        );
                        aliases_unavailable = true;
                        Default::default()
                    });
                    for row in &mut rows {
                        let uid = row["uid"].as_str().unwrap_or("");
                        let sid = row["sid"].as_str().unwrap_or("");
                        let mut aliases = graph.previous(uid, sid);
                        aliases.extend(meta.record_aliases(uid, sid).map(str::to_owned));
                        if !aliases.is_empty() {
                            row["rewind_uid_aliases"] = json!(aliases);
                        }
                    }
                }
            }
            let index = crate::session_links::LinkIndex::new(&rows);
            let results: Vec<_> = body
                .links
                .iter()
                .map(|original| {
                    let Ok(link) = original.normalized(body.record.as_deref()) else {
                        return json!({"status":"missing"});
                    };
                    let scoped = crate::hub::namespace::split(&link.sid, true).ok();
                    let owner = scoped.as_ref().map(|(n, _)| n.as_str());
                    if owner.is_some_and(|n| {
                        node.as_deref() != Some(n) || !link.node.is_empty() && link.node != n
                    }) || !link.node.is_empty() && node.as_ref().is_some_and(|n| n != &link.node)
                    {
                        return json!({"status":"missing"});
                    }
                    let local = scoped.as_ref().map_or(&link.sid, |(_, s)| s);
                    let row = index.resolve(local, body.exact, link.record.as_deref());
                    if aliases_unavailable
                        && row["status"] == "missing"
                        && (local.starts_with("codex:") || !local.contains(':'))
                    {
                        json!({"status":"unavailable","reason":"旧记录索引暂不可用"})
                    } else {
                        row
                    }
                })
                .collect();
            let records: Vec<_> = records
                .into_iter()
                .filter(|r| body.links.iter().any(|l| r.next(&l.sid).is_some()))
                .collect();
            let mut value = json!({"results":results,"transfers":records,"exact_supported":true});
            if body.identity == "sid" {
                crate::session_links::public::resolution(&mut value);
            }
            Ok(axum::Json(value))
        })
        .await
}
