//! Node HTTP querying, list-sync caching, health transitions, and snapshot file writing.

use std::{
    fs,
    io::{self, BufWriter, Write},
    path::Path,
    sync::{
        Arc, OnceLock, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use futures_util::StreamExt;
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::super::client::{
    BULK_WRITE_TIMEOUT, Client, ClientError, JSON_LIMIT, Request, request_failure,
};
use super::agg_cache::{HubSessionRow, SessionRows};
use super::config::{Health, Node};
use super::{
    CACHE_LIMIT, CACHED_PATHS, CHECK_CONCURRENCY, Inner, OFFLINE_STRIKES, Registry, now,
    private_create, sessions_key,
};

/// Query string pairs as sent upstream (`urlencode(query, doseq=True)`).
pub type Query = [(String, String)];

/// `quote_plus` on keys and values.
pub fn encode_query(query: &Query) -> String {
    let mut out = String::new();
    for (key, value) in query {
        if !out.is_empty() {
            out.push('&');
        }
        quote_plus(key, &mut out);
        out.push('=');
        quote_plus(value, &mut out);
    }
    out
}

fn quote_plus(value: &str, out: &mut String) {
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
}

/// Streamed search events (`progress` / `matches` callbacks).
#[derive(Clone, Debug, PartialEq)]
pub enum SearchEvent {
    Progress { done: u64, total: u64 },
    Matches(Vec<Value>),
}

/// One node's answer: the (public) payload plus the failure record the
/// aggregate lists under `errors`, if any.
#[derive(Clone, Debug, PartialEq)]
pub struct Fetched {
    pub data: Arc<Value>,
    pub failure: Option<Value>,
}

pub(super) type CacheKey = (String, String, String);

fn next_cache_gen() -> u64 {
    static NEXT_GEN: AtomicU64 = AtomicU64::new(1);
    NEXT_GEN.fetch_add(1, Ordering::Relaxed)
}

type StaleCached = (u64, Arc<Value>, Option<SessionRows>);

struct QueryOutcome {
    status: u16,
    data: Arc<Value>,
    session_rows: Option<SessionRows>,
    origin: Option<(Weak<Value>, Node)>,
    reused_gen: Option<u64>,
}

/// One cached public payload.
#[derive(Clone)]
pub(super) struct Cached {
    pub(super) generation: u64,
    pub(super) stamp: f64,
    pub(super) data: Arc<Value>,
    pub(super) session_rows: Option<SessionRows>,
    /// The upstream list response `data` was rewritten from, and the node it
    /// was rewritten for. A node read that reports this exact list unchanged
    /// reuses `data` instead of rewriting the list again. Weak: the list
    /// transport alone decides how long upstream baselines live.
    pub(super) origin: Option<(Weak<Value>, Node)>,
    /// `stale_payload` of this entry, built on the first offline read. A new
    /// stamp replaces it.
    stale: Arc<OnceLock<StaleCached>>,
}

impl Cached {
    pub(super) fn new(
        stamp: f64,
        data: Arc<Value>,
        session_rows: Option<SessionRows>,
        origin: Option<(Weak<Value>, Node)>,
    ) -> Self {
        Self::with_gen(next_cache_gen(), stamp, data, session_rows, origin)
    }

    fn with_gen(
        generation: u64,
        stamp: f64,
        data: Arc<Value>,
        session_rows: Option<SessionRows>,
        origin: Option<(Weak<Value>, Node)>,
    ) -> Self {
        Self {
            generation,
            stamp,
            data,
            session_rows,
            origin,
            stale: Default::default(),
        }
    }

    /// The offline copy and its monotonic generation, shared by every request
    /// until the entry changes. Stale rows carry `stale: true, last_seen` and
    /// remain strictly isolated from online `session_rows`.
    fn stale_with_gen(&self, path: &str) -> StaleCached {
        self.stale
            .get_or_init(|| {
                let stale_data = Arc::new(stale_payload(path, Some((self.stamp, &self.data))));
                let stale_rows = HubSessionRow::slice_from_payload(path, &stale_data);
                (next_cache_gen(), stale_data, stale_rows)
            })
            .clone()
    }
}

/// A node answer before `public_payload`.
enum Answer {
    Value(Value),
    /// A list read; the complete response is also the next upstream baseline.
    List(Arc<Value>),
    /// The node reported the list unchanged against this baseline.
    Baseline(Arc<Value>),
}

struct RawListResponse {
    scope: String,
    baseline: Option<Arc<Value>>,
    status: u16,
    raw: Vec<u8>,
}

fn is_list(method: &str, path: &str) -> bool {
    method == "GET"
        && matches!(
            path.split('?').next(),
            Some("/api/sessions" | "/api/term/list")
        )
}

impl Registry {
    /// Conditional session fetch: the list transport sends only the changed
    /// rows, and an unchanged list reuses the cached payload, so heartbeats
    /// cost bytes, not megabytes.
    pub async fn check(&self, client: &Client, node: &Node) -> Fetched {
        self.query(client, node, "/api/sessions", &[], client.timeout, None)
            .await
    }

    /// One monitor pass: refresh state and the session snapshot of every node.
    pub async fn check_all(&self, client: &Client) {
        let nodes = self.all();
        futures_util::stream::iter(nodes)
            .map(|node| async move {
                self.check(client, &node).await;
            })
            .buffer_unordered(CHECK_CONCURRENCY)
            .collect::<Vec<()>>()
            .await;
    }

    /// Unlike live and list reads, metadata never enters the node's catalog
    /// queue. Only a missing route permits the legacy live check.
    async fn probe_identity(&self, client: &Client, node: &Node) -> Option<bool> {
        match self
            .request(client, node, "/api/meta", "GET", None, client.recheck)
            .await
        {
            Ok((200, meta)) => Some(
                meta["mode"] == "local"
                    && meta["protocol"] == super::super::identity::PROTOCOL
                    && meta["node_id"].as_str() == Some(node.id.as_str()),
            ),
            Ok((404 | 405, _)) => None,
            _ => Some(false),
        }
    }

    /// Give a slow catalog read an independent proof of reachability without
    /// making healthy nodes do extra work or adding a second timeout when down.
    async fn catalog_read<T>(
        &self,
        client: &Client,
        node: &Node,
        timeout: Duration,
        read: impl Future<Output = T>,
    ) -> (T, Option<f64>) {
        let probe = async {
            tokio::time::sleep(timeout / 2).await;
            (self.probe_identity(client, node).await == Some(true)).then(now)
        };
        tokio::pin!(read);
        tokio::select! {
            result = &mut read => (result, None),
            confirmed = probe => (read.await, confirmed),
        }
    }

    /// Quick inline re-check before refusing an explicit action on an offline
    /// node, so a machine that just came back is usable at once.
    pub async fn recheck(&self, client: &Client, node: &Node) -> bool {
        let reachable = match self.probe_identity(client, node).await {
            Some(true) => {
                let mut inner = self.lock();
                let current = inner.nodes.iter().any(|n| n == node && n.enabled());
                if current {
                    let state = inner.health.entry(node.id.clone()).or_default();
                    *state = Health {
                        online: Some(true),
                        checked_at: Some(now()),
                        last_seen: state.last_seen,
                        ..Health::default()
                    };
                }
                current
            }
            Some(false) => false,
            None => {
                self.query(client, node, "/api/live", &[], client.recheck, None)
                    .await;
                !self.offline(&node.id)
            }
        };
        self.nudge();
        reachable
    }

    /// `Registry.request`: one JSON round trip with the node headers.
    pub async fn request(
        &self,
        client: &Client,
        node: &Node,
        path: &str,
        method: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<(u16, Value), ClientError> {
        if is_list(method, path) {
            let (status, answer) = self.list_request(client, node, path, timeout).await?;
            return Ok(match answer {
                Answer::Value(data) => (status, data),
                Answer::List(data) | Answer::Baseline(data) => (status, Arc::unwrap_or_clone(data)),
            });
        }
        let target = self
            .target(node)
            .map_err(|_| ClientError::Invalid("invalid node url"))?;
        client.json(&target, method, path, body, timeout).await
    }

    async fn fetch_raw_list(
        &self,
        client: &Client,
        node: &Node,
        path: &str,
        timeout: Duration,
    ) -> Result<RawListResponse, ClientError> {
        let target = self
            .target(node)
            .map_err(|_| ClientError::Invalid("invalid node url"))?;
        let (route, query) = path.split_once('?').unwrap_or((path, ""));
        let query = query
            .split('&')
            .filter(|part| !part.starts_with("sig=") && !part.is_empty())
            .collect::<Vec<_>>()
            .join("&");
        let path = if query.is_empty() {
            route.to_owned()
        } else {
            format!("{route}?{query}")
        };
        let scope = format!("{}\n{}\n{}", node.url, node.token, path);
        let baseline = self.list_responses.get(&scope);
        let known = baseline
            .as_ref()
            .and_then(|v| v["list_version"].as_str())
            .unwrap_or("new");
        let response = client
            .request(
                &target,
                Request {
                    method: "GET",
                    target: &path,
                    headers: &[(crate::list_sync::HEADER, known)],
                    body: None,
                    connect: timeout,
                    idle: timeout,
                },
                JSON_LIMIT,
            )
            .await?;
        Ok(RawListResponse {
            scope,
            baseline,
            status: response.status,
            raw: response.body,
        })
    }

    /// A list `GET` over the list transport. The transport revision supersedes
    /// the node's conditional `sig`, which is never forwarded. It also covers
    /// terminal lists, which otherwise cross WG in full.
    async fn list_request(
        &self,
        client: &Client,
        node: &Node,
        path: &str,
        timeout: Duration,
    ) -> Result<(u16, Answer), ClientError> {
        let RawListResponse {
            scope,
            baseline,
            status,
            raw,
        } = self.fetch_raw_list(client, node, path, timeout).await?;
        let responses = self.list_responses.clone();
        client
            .work(move || {
                let data = serde_json::from_slice(&raw)
                    .map_err(|_| ClientError::Invalid("body is not JSON"))?;
                if status != 200 {
                    return Ok((status, Answer::Value(data)));
                }
                let expanded = crate::list_sync::expand(data, baseline.as_deref())
                    .ok_or(ClientError::Invalid("invalid list delta"))?;
                Ok(match (expanded, baseline) {
                    (crate::list_sync::Expanded::Baseline, Some(baseline)) => {
                        responses.refresh(&scope, &baseline);
                        (status, Answer::Baseline(baseline))
                    }
                    (crate::list_sync::Expanded::Complete(data), _) => {
                        let data = Arc::new(data);
                        responses.put(scope, data.clone());
                        (status, Answer::List(data))
                    }
                    // `expand` only reports the baseline when there is one.
                    (crate::list_sync::Expanded::Baseline, None) => {
                        return Err(ClientError::Invalid("invalid list delta"));
                    }
                })
            })
            .await?
    }

    /// A bulk write: connect within `client.timeout`, then wait up to
    /// `BULK_WRITE_TIMEOUT` for the node's single answer.
    pub async fn bulk_write(
        &self,
        client: &Client,
        node: &Node,
        path: &str,
        body: &Value,
    ) -> Result<(u16, Value), ClientError> {
        let target = self
            .target(node)
            .map_err(|_| ClientError::Invalid("invalid node url"))?;
        client
            .json_idle(
                &target,
                "POST",
                path,
                Some(body),
                client.timeout,
                BULK_WRITE_TIMEOUT,
            )
            .await
    }

    /// Keep reading while the node makes progress, including cold scans.
    /// Streams `progress`/`matches` to `events`; a JSON (non-NDJSON) answer is
    /// returned whole for old nodes.
    async fn search_request(
        &self,
        client: &Client,
        node: &Node,
        query: &Query,
        events: Option<&mpsc::Sender<SearchEvent>>,
        found: &mut IndexMap<String, Value>,
    ) -> Result<(u16, Value), ClientError> {
        let target = self
            .target(node)
            .map_err(|_| ClientError::Invalid("invalid node url"))?;
        let mut pairs: Vec<(String, String)> = query
            .iter()
            .filter(|(key, _)| key != "progress")
            .cloned()
            .collect();
        pairs.push(("progress".to_string(), "1".to_string()));
        let path = format!("/api/search?{}", encode_query(&pairs));
        let response = client
            .open(
                &target,
                Request {
                    method: "GET",
                    target: &path,
                    headers: &[],
                    body: None,
                    connect: client.timeout,
                    idle: client.search_idle,
                },
            )
            .await?;
        let status = response.status;
        let ndjson = response
            .header("Content-Type")
            .is_some_and(|value| value.contains("application/x-ndjson"));
        let mut body = response.into_body();
        if !ndjson {
            let raw = body.read_to_end(JSON_LIMIT).await?;
            let value = serde_json::from_slice(&raw)
                .map_err(|_| ClientError::Invalid("body is not JSON"))?;
            return Ok((status, value));
        }
        let mut remaining = JSON_LIMIT;
        loop {
            let Some(line) = body.read_line(remaining + 1).await? else {
                return Err(ClientError::Invalid("搜索响应不完整"));
            };
            remaining = remaining
                .checked_sub(line.len())
                .ok_or(ClientError::Invalid("节点响应过大"))?;
            let mut event: Value = serde_json::from_slice(&line)
                .map_err(|_| ClientError::Invalid("bad search event"))?;
            match event.get("type").and_then(Value::as_str) {
                Some("progress") => {
                    let done =
                        integer(&event["done"]).ok_or(ClientError::Invalid("bad progress"))?;
                    let total =
                        integer(&event["total"]).ok_or(ClientError::Invalid("bad progress"))?;
                    if let Some(events) = events
                        && events
                            .send(SearchEvent::Progress { done, total })
                            .await
                            .is_err()
                    {
                        return Err(ClientError::Invalid("search cancelled"));
                    }
                }
                Some("matches") => {
                    if !event.get("results").is_some_and(Value::is_array) {
                        return Err(ClientError::Invalid("bad matches"));
                    }
                    let results = event["results"].take();
                    let mut public = super::super::namespace::public_payload(
                        json!({"results": results}),
                        node,
                        "/api/search",
                    );
                    let rows = match public.get_mut("results").map(Value::take) {
                        Some(Value::Array(rows)) => rows,
                        _ => Vec::new(),
                    };
                    for row in &rows {
                        let uid = row
                            .get("uid")
                            .and_then(Value::as_str)
                            .ok_or(ClientError::Invalid("row without uid"))?;
                        found.insert(uid.to_string(), row.clone());
                    }
                    if let Some(events) = events
                        && events.send(SearchEvent::Matches(rows)).await.is_err()
                    {
                        return Err(ClientError::Invalid("search cancelled"));
                    }
                }
                Some("result") => {
                    let data = event
                        .get_mut("data")
                        .map(Value::take)
                        .ok_or(ClientError::Invalid("result without data"))?;
                    return Ok((status, data));
                }
                Some("error") => return Err(ClientError::Invalid("节点搜索失败")),
                _ => {}
            }
        }
    }

    /// Fetch `path` from a node, record its health, cache cacheable answers
    /// and fall back to the offline cache on failure. Never holds the lock
    /// across the network round trip.
    pub async fn query(
        &self,
        client: &Client,
        node: &Node,
        path: &str,
        query: &Query,
        timeout: Duration,
        events: Option<&mpsc::Sender<SearchEvent>>,
    ) -> Fetched {
        self.query_with_gen(client, node, path, query, timeout, events)
            .await
            .0
    }

    pub(crate) async fn query_with_gen(
        &self,
        client: &Client,
        node: &Node,
        path: &str,
        query: &Query,
        timeout: Duration,
        events: Option<&mpsc::Sender<SearchEvent>>,
    ) -> (Fetched, Option<u64>, Option<SessionRows>) {
        let encoded = encode_query(query);
        // A conditional signature selects a revision, not a different list.
        // Keeping it in the key retains up to 128 full historical snapshots.
        let canonical_sessions =
            path == "/api/sessions" && query.iter().all(|(key, _)| key == "force" || key == "sig");
        let key = if canonical_sessions {
            sessions_key(&node.id)
        } else {
            (node.id.clone(), path.to_string(), encoded.clone())
        };
        let stamp = now();
        let mut found: IndexMap<String, Value> = IndexMap::new();
        let search = path == "/api/search";
        let mut confirmed_at = None;
        let outcome = if search {
            let result = self
                .search_request(client, node, query, events, &mut found)
                .await;
            match result {
                Ok((status, data)) => {
                    let node_owned = node.clone();
                    let path_owned = path.to_owned();
                    client
                        .work(move || {
                            let data = if status == 200 && data.is_object() {
                                super::super::namespace::public_payload(
                                    data,
                                    &node_owned,
                                    &path_owned,
                                )
                            } else {
                                data
                            };
                            QueryOutcome {
                                status,
                                data: Arc::new(data),
                                session_rows: None,
                                origin: None,
                                reused_gen: None,
                            }
                        })
                        .await
                }
                Err(error) => Err(error),
            }
        } else {
            let target = if encoded.is_empty() {
                format!("{path}?")
            } else {
                format!("{path}?{encoded}")
            };
            if is_list("GET", &target) {
                let read = self.fetch_raw_list(client, node, &target, timeout);
                let response;
                (response, confirmed_at) = self.catalog_read(client, node, timeout, read).await;
                match response {
                    Ok(RawListResponse {
                        scope,
                        baseline,
                        status,
                        raw,
                    }) => {
                        let cached_public = baseline
                            .as_ref()
                            .and_then(|base| self.reusable(&key, node, base));
                        let responses = self.list_responses.clone();
                        let node_owned = node.clone();
                        let path_owned = path.to_owned();
                        client
                            .work(move || {
                                let data: Value = serde_json::from_slice(&raw)
                                    .map_err(|_| ClientError::Invalid("body is not JSON"))?;
                                if status != 200 {
                                    return Ok(QueryOutcome {
                                        status,
                                        data: Arc::new(data),
                                        session_rows: None,
                                        origin: None,
                                        reused_gen: None,
                                    });
                                }
                                let expanded = crate::list_sync::expand_with_origins(
                                    data,
                                    baseline.as_deref(),
                                )
                                .ok_or(ClientError::Invalid("invalid list delta"))?;
                                match (expanded, baseline) {
                                    (
                                        crate::list_sync::ExpandedWithOrigins::Baseline,
                                        Some(base),
                                    ) => {
                                        responses.refresh(&scope, &base);
                                        if let Some((generation, reused_data, reused_rows)) =
                                            cached_public
                                        {
                                            let session_rows = reused_rows.or_else(|| {
                                                HubSessionRow::slice_from_payload(
                                                    &path_owned,
                                                    &reused_data,
                                                )
                                            });
                                            return Ok(QueryOutcome {
                                                status,
                                                data: reused_data,
                                                session_rows,
                                                origin: None,
                                                reused_gen: Some(generation),
                                            });
                                        }
                                        let rewritten = if base.is_object() {
                                            super::super::namespace::public_payload(
                                                (*base).clone(),
                                                &node_owned,
                                                &path_owned,
                                            )
                                        } else {
                                            (*base).clone()
                                        };
                                        let session_rows = HubSessionRow::slice_from_payload(
                                            &path_owned,
                                            &rewritten,
                                        );
                                        let origin = Some((Arc::downgrade(&base), node_owned));
                                        Ok(QueryOutcome {
                                            status,
                                            data: Arc::new(rewritten),
                                            session_rows,
                                            origin,
                                            reused_gen: None,
                                        })
                                    }
                                    (
                                        crate::list_sync::ExpandedWithOrigins::Complete {
                                            data,
                                            origins,
                                        },
                                        _,
                                    ) => {
                                        let base = Arc::new(data);
                                        responses.put(scope, base.clone());
                                        let (rewritten, session_rows) = if !base.is_object() {
                                            ((*base).clone(), None)
                                        } else if let (
                                            Some(origins),
                                            Some((_, prev_public, prev_rows)),
                                        ) = (origins.as_ref(), cached_public.as_ref())
                                            && let Some(inc) = super::super::namespace::public_payload_incremental_with_rows(
                                                &base,
                                                prev_public,
                                                prev_rows.as_deref(),
                                                origins,
                                                &node_owned,
                                                &path_owned,
                                            )
                                        {
                                            inc
                                        } else {
                                            let rewritten = super::super::namespace::public_payload(
                                                (*base).clone(),
                                                &node_owned,
                                                &path_owned,
                                            );
                                            let rows = HubSessionRow::slice_from_payload(
                                                &path_owned,
                                                &rewritten,
                                            );
                                            (rewritten, rows)
                                        };
                                        let origin = Some((Arc::downgrade(&base), node_owned));
                                        Ok(QueryOutcome {
                                            status,
                                            data: Arc::new(rewritten),
                                            session_rows,
                                            origin,
                                            reused_gen: None,
                                        })
                                    }
                                    (crate::list_sync::ExpandedWithOrigins::Baseline, None) => {
                                        Err(ClientError::Invalid("invalid list delta"))
                                    }
                                }
                            })
                            .await
                            .and_then(|inner| inner)
                    }
                    Err(error) => Err(error),
                }
            } else {
                let read = self.request(client, node, &target, "GET", None, timeout);
                let response = if path == "/api/live" {
                    let result;
                    (result, confirmed_at) = self.catalog_read(client, node, timeout, read).await;
                    result
                } else {
                    read.await
                };
                match response {
                    Ok((status, data)) => {
                        let node_owned = node.clone();
                        let path_owned = path.to_owned();
                        client
                            .work(move || {
                                let (data, session_rows) = if status == 200 && data.is_object() {
                                    let rewritten = super::super::namespace::public_payload(
                                        data,
                                        &node_owned,
                                        &path_owned,
                                    );
                                    let rows =
                                        HubSessionRow::slice_from_payload(&path_owned, &rewritten);
                                    (rewritten, rows)
                                } else {
                                    (data, None)
                                };
                                QueryOutcome {
                                    status,
                                    data: Arc::new(data),
                                    session_rows,
                                    origin: None,
                                    reused_gen: None,
                                }
                            })
                            .await
                    }
                    Err(error) => Err(error),
                }
            }
        };
        let (status, error) = match outcome {
            Ok(QueryOutcome {
                status,
                data,
                session_rows,
                origin,
                reused_gen,
            }) if status == 200 => {
                if !data.is_object() {
                    (Some(status), ClientError::Invalid("body is not an object"))
                } else {
                    let cache_gen = {
                        let mut inner = self.lock();
                        let cache_gen = if let Some(generation) = reused_gen {
                            // Same payload, seen now: offline rows report this
                            // read as their `last_seen`, while the online `data`
                            // retains its baseline generation.
                            if let Some(entry) = inner.cache.get_mut(&key)
                                && Arc::ptr_eq(&entry.data, &data)
                            {
                                *entry = Cached::with_gen(
                                    generation,
                                    stamp,
                                    data.clone(),
                                    session_rows.clone().or_else(|| entry.session_rows.clone()),
                                    entry.origin.take(),
                                );
                            }
                            (!search).then_some(generation)
                        } else if !search {
                            let entry =
                                Cached::new(stamp, data.clone(), session_rows.clone(), origin);
                            let generation = entry.generation;
                            inner.cache.insert(key.clone(), entry);
                            // Bound variant caches (debug views / forced refreshes).
                            while inner.cache.len() > CACHE_LIMIT {
                                inner.cache.shift_remove_index(0);
                            }
                            Some(generation)
                        } else {
                            None
                        };
                        inner.health.insert(
                            node.id.clone(),
                            Health {
                                online: Some(true),
                                last_seen: Some(stamp),
                                checked_at: Some(stamp),
                                ..Health::default()
                            },
                        );
                        if canonical_sessions
                            && inner
                                .nodes
                                .iter()
                                .any(|current| current == node && current.enabled())
                        {
                            self.snapshots.update(&node.id, stamp, data.clone());
                        }
                        cache_gen
                    };
                    return (
                        Fetched {
                            data,
                            failure: None,
                        },
                        cache_gen,
                        session_rows,
                    );
                }
            }
            Ok(QueryOutcome { status, .. }) => {
                (Some(status), ClientError::Invalid("non-200 status"))
            }
            Err(error) => (None, error),
        };
        // Errors intentionally omit URL / token / upstream text.
        let waited = if search { client.search_idle } else { timeout };
        let (code, reason) = request_failure(Some(&error), status, waited);
        let (prior, cached, went_offline) = {
            let mut inner = self.lock();
            let prior = inner.health.get(&node.id).cloned().unwrap_or_default();
            let mut went_offline = false;
            // The catalog still failed: keep its timeout and stale payload.
            // Never let an earlier probe overwrite a later disconnection.
            if let Some(checked) = confirmed_at.filter(|_| error == ClientError::Timeout) {
                if prior.checked_at.is_none_or(|at| at <= checked)
                    && inner.nodes.iter().any(|n| n == node && n.enabled())
                {
                    inner.health.insert(
                        node.id.clone(),
                        Health {
                            online: Some(true),
                            last_seen: prior.last_seen,
                            checked_at: Some(checked),
                            error: Some(reason.clone()),
                            error_code: Some(code.to_string()),
                            failed_path: Some(path.to_string()),
                            ..Health::default()
                        },
                    );
                }
            } else if !search {
                // A failed search says nothing about the node's live/terminal APIs.
                let checked = now();
                let strikes = prior.strikes.unwrap_or(0) + 1;
                let failed_since = prior.failed_since.unwrap_or(checked);
                // Hold a previously reachable node visible for one more
                // probe; its own requests still report their real error.
                let tentative = prior.online == Some(true) && strikes < OFFLINE_STRIKES;
                let mut state = Health {
                    online: Some(tentative),
                    error: Some(reason.clone()),
                    error_code: Some(code.to_string()),
                    failed_path: Some(path.to_string()),
                    checked_at: Some(checked),
                    strikes: Some(strikes),
                    failed_since: Some(failed_since),
                    ..prior.clone()
                };
                state.offline_since = if tentative {
                    None
                } else {
                    // Report the outage from its first failure, not from the
                    // probe that finally gave up on the node.
                    prior.offline_since.or(Some(failed_since))
                };
                went_offline = prior.online == Some(true) && !tentative;
                inner.health.insert(node.id.clone(), state);
            }
            let cached = self.cached(&inner, &node.id, path, &key);
            (prior, cached, went_offline)
        };
        if went_offline {
            self.snapshots.flush(Some(&node.id), true).await;
        }
        let (cache_gen, mut data, mut session_rows) = match &cached {
            Some(cached) => {
                let (generation, data, stale_rows) = cached.stale_with_gen(path);
                ((!search).then_some(generation), data, stale_rows)
            }
            None => (
                (!search).then_some(0),
                Arc::new(stale_payload(path, None)),
                None,
            ),
        };
        if search && !found.is_empty() {
            // Search answers are never cached, so this copy is the small `{}`.
            let mut partial = Arc::unwrap_or_clone(data);
            partial["results"] = Value::Array(found.into_values().collect());
            data = Arc::new(partial);
            session_rows = None;
        }
        (
            Fetched {
                data,
                failure: Some(json!({
                    "node_id": node.id, "name": node.name,
                    "error": reason, "error_code": code, "last_seen": prior.last_seen,
                })),
            },
            cache_gen,
            session_rows,
        )
    }

    /// The cached payload a node read reporting `base` unchanged may reuse:
    /// rewritten from that exact upstream list for this exact node.
    fn reusable(
        &self,
        key: &CacheKey,
        node: &Node,
        base: &Arc<Value>,
    ) -> Option<(u64, Arc<Value>, Option<SessionRows>)> {
        let inner = self.lock();
        let entry = inner.cache.get(key)?;
        let (origin, from) = entry.origin.as_ref()?;
        // The weak reference keeps the allocation, so its address is not reused.
        (std::ptr::eq(origin.as_ptr(), Arc::as_ptr(base)) && from == node).then(|| {
            (
                entry.generation,
                entry.data.clone(),
                entry.session_rows.clone(),
            )
        })
    }

    fn cached(&self, inner: &Inner, nid: &str, path: &str, key: &CacheKey) -> Option<Cached> {
        let mut cached = if CACHED_PATHS.contains(&path) {
            inner.cache.get(key).cloned()
        } else {
            None
        };
        if cached.is_none() && path == "/api/sessions" {
            cached = inner.cache.get(&sessions_key(nid)).cloned();
        }
        cached
    }

    /// Return the node's most recent cached `/api/sessions` payload if present,
    /// without issuing an upstream network request.
    pub fn cached_sessions(&self, nid: &str) -> Option<Arc<Value>> {
        self.lock()
            .cache
            .get(&sessions_key(nid))
            .map(|entry| entry.data.clone())
    }

    /// Aggregate-side query: a node the monitor knows to be offline is never
    /// waited on. Its last failure and offline cache are returned instead.
    pub async fn fetch(
        &self,
        client: &Client,
        node: &Node,
        path: &str,
        query: &Query,
        events: Option<&mpsc::Sender<SearchEvent>>,
    ) -> Fetched {
        self.fetch_with_gen(client, node, path, query, events)
            .await
            .0
    }

    pub(crate) async fn fetch_with_gen(
        &self,
        client: &Client,
        node: &Node,
        path: &str,
        query: &Query,
        events: Option<&mpsc::Sender<SearchEvent>>,
    ) -> (Fetched, Option<u64>, Option<SessionRows>) {
        let nid = &node.id;
        let key: CacheKey = (nid.clone(), path.to_string(), encode_query(query));
        let (health, cached) = {
            let inner = self.lock();
            (
                inner.health.get(nid).cloned().unwrap_or_default(),
                self.cached(&inner, nid, path, &key),
            )
        };
        // Never hold registry state while waiting for network I/O. A cold search
        // otherwise serializes every node, heartbeat, list and creation response.
        if health.online != Some(false) {
            return self
                .query_with_gen(client, node, path, query, client.timeout, events)
                .await;
        }
        let non_search = path != "/api/search";
        let (cache_gen, data, session_rows) = match &cached {
            Some(cached) => {
                let (generation, data, stale_rows) = cached.stale_with_gen(path);
                (non_search.then_some(generation), data, stale_rows)
            }
            None => (
                non_search.then_some(0),
                Arc::new(stale_payload(path, None)),
                None,
            ),
        };
        (
            Fetched {
                data,
                failure: Some(json!({
                    "node_id": nid, "name": node.name,
                    "error": health.error.clone().unwrap_or_else(|| "节点暂时离线".to_string()),
                    "error_code": health.error_code.clone().unwrap_or_else(|| "connection_failed".to_string()),
                    "last_seen": health.last_seen, "offline_since": health.offline_since,
                })),
            },
            cache_gen,
            session_rows,
        )
    }
}

/// Deep copy of the last good answer `(stamp, data)` with rows marked stale;
/// a terminal list additionally reports itself disabled. The registry builds
/// it once per cache entry (`Cached::stale`).
pub fn stale_payload(path: &str, cached: Option<(f64, &Value)>) -> Value {
    let mut data = cached
        .map(|(_, data)| data.clone())
        .unwrap_or_else(|| json!({}));
    if let Some((stamp, _)) = cached {
        for key in ["sessions", "pending", "sdk_sessions"] {
            if let Some(rows) = data.get_mut(key).and_then(Value::as_array_mut) {
                for row in rows.iter_mut().filter_map(Value::as_object_mut) {
                    row.insert("stale".into(), Value::Bool(true));
                    row.insert("last_seen".into(), json!(stamp));
                }
            }
        }
    }
    if path == "/api/term/list"
        && let Some(map) = data.as_object_mut()
    {
        map.insert("enabled".into(), Value::Bool(false));
        map.insert("sources".into(), json!({}));
    }
    data
}

/// `int(value)` for progress counters.
fn integer(value: &Value) -> Option<u64> {
    match value {
        Value::Number(number) => number
            .as_f64()
            .filter(|number| *number >= 0.0)
            .map(|number| number as u64),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// `hub-cache/<nid>.sessions.json` = `{stamp, data}`, 0600, temp + rename.
pub(in crate::hub) fn write_snapshot_file(
    dir: &Path,
    nid: &str,
    stamp: f64,
    data: &Value,
) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp = dir.join(format!("{nid}.sessions.tmp-{}-{seq}", std::process::id()));
    #[derive(Serialize)]
    struct Snapshot<'a> {
        stamp: f64,
        data: &'a Value,
    }
    // JSON serialization emits many tiny writes. Buffer them and borrow the
    // payload instead of cloning the entire session list into another Value.
    let result = (|| -> io::Result<()> {
        let mut file = BufWriter::new(private_create(&temp)?);
        serde_json::to_writer(&mut file, &Snapshot { stamp, data })?;
        file.flush()?;
        drop(file);
        fs::rename(&temp, dir.join(format!("{nid}.sessions.json")))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}
