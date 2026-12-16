//! Aggregated `/api/search` (single-body JSON and streaming NDJSON progress).

use std::{sync::Arc, time::Duration};

use futures_util::Stream;
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use tokio::sync::{Semaphore, mpsc};

use super::super::{
    client::Client,
    namespace::truthy,
    nest::relocate_payload,
    registry::{Fetched, Node, Registry, SearchEvent},
};
use super::{
    AggregateError, Answer, FAN_OUT, Params, envelope, gather, invalid, selected, sum, upstream,
};

/// A search stream emits `{"type":"heartbeat"}` after this long without a
/// node event so browsers and proxies keep the connection open.
pub const HEARTBEAT: Duration = Duration::from_secs(1);

/// Rows across nodes in the hub's order: newest `updated` first, ties by
/// uid descending (`sort(key=(updated, uid), reverse=True)`).
fn merged_rows(answers: &[Answer], key: &str) -> Vec<Value> {
    let slices: Vec<&[Value]> = answers
        .iter()
        .filter_map(|answer| {
            answer
                .data
                .get(key)
                .and_then(Value::as_array)
                .map(Vec::as_slice)
        })
        .collect();
    let total: usize = slices.iter().map(|rows| rows.len()).sum();
    let mut keyed: Vec<(&str, &str, &Value)> = Vec::with_capacity(total);
    for rows in slices {
        for row in rows {
            let updated = row.get("updated").and_then(Value::as_str).unwrap_or("");
            let uid = row.get("uid").and_then(Value::as_str).unwrap_or("");
            keyed.push((updated, uid, row));
        }
    }
    keyed.sort_by(|a, b| (b.0, b.1).cmp(&(a.0, a.1)));
    keyed.into_iter().map(|(_, _, row)| row.clone()).collect()
}

/// `sessions`/`results` plus `truncated`, `truncated_nodes`, `total_pool`.
fn merge_rows(result: &mut Map<String, Value>, answers: &[Answer], key: &str) {
    result.insert(key.into(), Value::Array(merged_rows(answers, key)));
    result.insert(
        "truncated".into(),
        Value::Bool(answers.iter().any(|answer| answer.flag("truncated"))),
    );
    result.insert(
        "truncated_nodes".into(),
        Value::Array(
            answers
                .iter()
                .filter(|answer| answer.flag("truncated"))
                .map(|answer| Value::String(answer.node.id.clone()))
                .collect(),
        ),
    );
    result.insert(
        "total_pool".into(),
        sum(answers.iter().map(|answer| answer.data.get("total_pool"))),
    );
}

async fn prepare_search(
    registry: &Registry,
    client: &Client,
    query: &Params,
) -> Result<(Vec<Value>, Vec<Answer>), AggregateError> {
    let nodes = selected(registry, query)?;
    let (_, move_records) = registry.nesting_snapshot();
    let mut answers = gather(registry, client, nodes, "/api/search", &upstream(query)).await;
    for answer in &mut answers {
        Registry::relocate_nesting_with_records(
            &mut answer.data,
            &answer.node.id,
            move_records.as_deref(),
        );
    }
    Ok((registry.public(), answers))
}

/// `GET /api/search` without `progress=1`: one JSON body like `sessions`
/// (unsigned).
pub async fn search(
    registry: &Registry,
    client: &Client,
    query: &Params,
) -> Result<Value, AggregateError> {
    let (nodes, answers) = prepare_search(registry, client, query).await?;
    client
        .work(move || Value::Object(search_body(nodes, &answers)))
        .await
        .map_err(|_| invalid("Hub 聚合任务失败"))
}

pub async fn search_bytes(
    registry: &Registry,
    client: &Client,
    query: &Params,
) -> Result<axum::body::Bytes, AggregateError> {
    let (nodes, answers) = prepare_search(registry, client, query).await?;
    client
        .work(move || {
            let body = Value::Object(search_body(nodes, &answers));
            axum::body::Bytes::from(serde_json::to_vec(&body).expect("JSON serializes"))
        })
        .await
        .map_err(|_| invalid("Hub 聚合任务失败"))
}

fn search_body(nodes: Vec<Value>, answers: &[Answer]) -> Map<String, Value> {
    let mut result = envelope(nodes, answers);
    merge_rows(&mut result, answers, "results");
    result
}

/// What a node scan reports into the shared queue.
enum Event {
    Progress { done: u64, total: u64 },
    Matches(Vec<Value>),
    Result(Fetched),
}

/// One row of the `progress` event's `nodes`.
struct Scan {
    node: Node,
    done: Value,
    total: Value,
    state: &'static str,
}

impl Scan {
    fn row(&self) -> Value {
        json!({
            "id": self.node.id, "name": self.node.name,
            "done": self.done, "total": self.total, "state": self.state,
        })
    }
}

fn progress_line(scans: &IndexMap<String, Scan>) -> String {
    let rows: Vec<Value> = scans.values().map(Scan::row).collect();
    line(&json!({
        "type": "progress",
        "done": sum(scans.values().map(|scan| Some(&scan.done))),
        "total": sum(scans.values().map(|scan| truthy(&scan.total).then_some(&scan.total))),
        "total_known": scans.values().all(|scan| !scan.total.is_null()),
        "nodes": rows,
    }))
}

/// One NDJSON line (`json.dumps(event, ensure_ascii=False) + "\n"`).
fn line(event: &Value) -> String {
    let mut text = serde_json::to_string(event).expect("JSON value serializes");
    text.push('\n');
    text
}

/// Aborts the node scans when the browser goes away mid-stream.
struct AbortOnDrop(Vec<tokio::task::JoinHandle<()>>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

/// `GET /api/search?progress=1`: the NDJSON stream — an initial `progress`
/// line, then `progress` (per node scan step), `matches`, `heartbeat`
/// (after `HEARTBEAT` without events) and one final `result` line whose
/// `data` is the JSON `search` body. Selection errors surface before the
/// stream exists so the caller can still answer 400.
pub fn search_stream(
    registry: Arc<Registry>,
    client: Arc<Client>,
    query: &Params,
) -> Result<impl Stream<Item = String> + Send + 'static, AggregateError> {
    let nodes = selected(&registry, query)?;
    // All events in this search describe nesting at the same point in time.
    let (_, move_records) = registry.nesting_snapshot();
    let upstream: Arc<Vec<(String, String)>> = Arc::new(upstream(query));
    Ok(async_stream::stream! {
        let (tx, mut rx) = mpsc::channel::<(String, Event)>(64);
        let pool = Arc::new(Semaphore::new(FAN_OUT));
        let mut scans: IndexMap<String, Scan> = IndexMap::new();
        let mut tasks = Vec::new();
        for node in &nodes {
            let offline = registry.offline(&node.id);
            scans.insert(node.id.clone(), Scan {
                node: node.clone(),
                done: json!(0),
                total: if offline { json!(0) } else { Value::Null },
                state: if offline { "offline" } else { "preparing" },
            });
            tasks.push(tokio::spawn(scan(
                registry.clone(), client.clone(), node.clone(), upstream.clone(),
                pool.clone(), tx.clone(),
            )));
        }
        drop(tx);
        let _guard = AbortOnDrop(tasks);
        yield progress_line(&scans);
        let mut answers: Vec<Answer> = Vec::new();
        while answers.len() < nodes.len() {
            let (nid, event) = match tokio::time::timeout(HEARTBEAT, rx.recv()).await {
                Err(_) => {
                    // Keep the browser/proxy alive while a node parses a large file.
                    yield line(&json!({"type": "heartbeat"}));
                    continue;
                }
                Ok(None) => break,
                Ok(Some(event)) => event,
            };
            let Some(scan) = scans.get_mut(&nid) else { continue };
            match event {
                Event::Progress { done, total } => {
                    scan.done = json!(done);
                    scan.total = json!(total);
                    scan.state = "scanning";
                    yield progress_line(&scans);
                }
                Event::Matches(rows) => {
                    let mut results = Value::Array(rows);
                    if let Some(records) = move_records.as_deref() {
                        relocate_payload(&mut results, &nid, records);
                    }
                    yield line(&json!({"type": "matches", "results": results}));
                }
                Event::Result(Fetched { mut data, failure }) => {
                    Registry::relocate_nesting_with_records(&mut data, &nid, move_records.as_deref());
                    let node = scan.node.clone();
                    if failure.is_some() {
                        scan.state = if registry.offline(&nid) { "offline" } else { "error" };
                        if scan.state == "offline" && scan.total.is_null() {
                            scan.total = json!(0);
                        }
                    } else {
                        let total = if scan.total.is_null() {
                            data.get("total_pool").cloned().unwrap_or(json!(0))
                        } else {
                            scan.total.clone()
                        };
                        let truncated = data.get("truncated").is_some_and(truthy);
                        scan.done = match data.get("scanned") {
                            Some(scanned) => scanned.clone(),
                            None if truncated => scan.done.clone(),
                            None => total.clone(),
                        };
                        scan.total = total;
                        scan.state = if truncated { "limited" } else { "done" };
                    }
                    yield progress_line(&scans);
                    if let Some(rows) = data.get("results").filter(|rows| truthy(rows)) {
                        yield line(&json!({"type": "matches", "results": rows}));
                    }
                    answers.push(Answer {
                        node,
                        data,
                        failure,
                        cache_gen: None,
                        session_rows: None,
                    });
                }
            }
        }
        yield line(&json!({"type": "result", "data": search_body(registry.public(), &answers)}));
    })
}

/// One node's scan: forward its progress/matches, then its final answer,
/// strictly in that order.
async fn scan(
    registry: Arc<Registry>,
    client: Arc<Client>,
    node: Node,
    upstream: Arc<Vec<(String, String)>>,
    pool: Arc<Semaphore>,
    tx: mpsc::Sender<(String, Event)>,
) {
    let Ok(_permit) = pool.acquire().await else {
        return;
    };
    let (events, mut received) = mpsc::channel::<SearchEvent>(64);
    let forward = {
        let tx = tx.clone();
        let nid = node.id.clone();
        tokio::spawn(async move {
            while let Some(event) = received.recv().await {
                let event = match event {
                    SearchEvent::Progress { done, total } => Event::Progress { done, total },
                    SearchEvent::Matches(rows) => Event::Matches(rows),
                };
                if tx.send((nid.clone(), event)).await.is_err() {
                    break;
                }
            }
        })
    };
    let fetched = registry
        .fetch(&client, &node, "/api/search", &upstream, Some(&events))
        .await;
    drop(events);
    let _ = forward.await;
    let _ = tx.send((node.id, Event::Result(fetched))).await;
}
