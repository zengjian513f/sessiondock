//! Background sidebar reads share the session store, never its foreground
//! permits. A slow native projection can outlive the Hub HTTP request.
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{Json, extract::State};
use futures_util::{StreamExt, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    sync::{Semaphore, watch},
    time::Instant,
};

use crate::{
    sessions::{MessageQuery, SessionStore},
    state::AppState,
};

/// Leave room for transport and serialization inside the Hub's 10 s timeout.
/// One deadline covers the entire batch, including waiting for a worker.
const RESPONSE_WAIT: Duration = Duration::from_secs(2);
const RESUME_GRACE: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
pub(super) struct Batch {
    views: Vec<View>,
    #[serde(default)]
    defer: bool,
}

#[derive(Deserialize)]
struct View {
    #[serde(default)]
    resume: Option<u64>,
    #[serde(flatten)]
    input: Input,
}

// Only the fields consumed by append-only selection are part of a read.
// Different agent views and different cursors must never share counts.
#[derive(Deserialize, Eq, PartialEq, Ord, PartialOrd)]
struct Input {
    uid: String,
    #[serde(default)]
    agent: String,
    #[serde(default)]
    start: u64,
    #[serde(default)]
    head: String,
    #[serde(default)]
    anchor: String,
}

impl Input {
    fn read(&self, store: &SessionStore) -> Value {
        let query = MessageQuery {
            agent: self.agent.clone(),
            start: self.start,
            head: self.head.clone(),
            anchor: self.anchor.clone(),
            append: "1".into(),
            window: String::new(),
        };
        match store
            .snapshot(&self.uid, &self.agent)
            .and_then(|snapshot| snapshot.unread_summary(&query))
        {
            Ok(summary) => summary,
            Err(error) => json!({"error": error.message, "status": error.status}),
        }
    }
}

type Reply = watch::Receiver<Option<Value>>;

struct Deferred {
    input: Arc<Input>,
    reply: Reply,
    expires: Instant,
}

#[derive(Default)]
struct Registry {
    next: u64,
    active: BTreeMap<Arc<Input>, (u64, watch::Sender<Option<Value>>)>,
    // Only deferred callers need a hand-off across HTTP requests. Retain the
    // small count response, never a ViewSnapshot or any message bodies.
    deferred: BTreeMap<u64, Deferred>,
}

pub(crate) struct Pool {
    slots: Arc<Semaphore>,
    registry: Mutex<Registry>,
}

impl Pool {
    pub(crate) fn new(read_workers: usize) -> Arc<Self> {
        Arc::new(Self {
            slots: Arc::new(Semaphore::new(read_workers.clamp(1, 2))),
            registry: Mutex::default(),
        })
    }

    fn subscribe(
        self: &Arc<Self>,
        store: Arc<SessionStore>,
        input: &Arc<Input>,
        resume: Option<u64>,
    ) -> (u64, Reply) {
        let mut registry = self.registry.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(id) = resume
            && let Some(job) = registry.deferred.get(&id)
            && job.input == *input
            && job.expires > Instant::now()
        {
            return (id, job.reply.clone());
        }
        if let Some((id, tx)) = registry.active.get(input) {
            return (*id, tx.subscribe());
        }
        registry.next += 1;
        let id = registry.next;
        let (tx, rx) = watch::channel(None);
        registry.active.insert(input.clone(), (id, tx.clone()));
        let pool = self.clone();
        let input = input.clone();
        tokio::spawn(async move {
            let permit = loop {
                tokio::select! {
                    permit = pool.slots.clone().acquire_owned() => break permit.expect("pool stays open"),
                    _ = tx.closed() => {
                        // Another request may already have joined.
                        let mut registry = pool.registry.lock().unwrap_or_else(|e| e.into_inner());
                        if tx.is_closed() {
                            registry.active.remove(&input);
                            return;
                        }
                    }
                }
            };
            let key = input.clone();
            let result = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                input.read(&store)
            })
            .await
            .unwrap_or_else(|_| failed());
            let mut registry = pool.registry.lock().unwrap_or_else(|e| e.into_inner());
            registry.active.remove(&key);
            tx.send_replace(Some(result));
        });
        (id, rx)
    }

    fn retain(self: &Arc<Self>, id: u64, input: Arc<Input>, rx: Reply) {
        let mut registry = self.registry.lock().unwrap_or_else(|e| e.into_inner());
        let mut expires = Instant::now() + RESUME_GRACE;
        if let Some(job) = registry.deferred.get_mut(&id) {
            job.expires = expires;
            return;
        }
        registry.deferred.insert(
            id,
            Deferred {
                input,
                reply: rx,
                expires,
            },
        );
        // A long projection may span many polls. Expire after the last one,
        // not halfway through a live read. Abandoned queued work can cancel.
        let pool = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep_until(expires).await;
                let Some(pool) = pool.upgrade() else { break };
                let mut registry = pool.registry.lock().unwrap_or_else(|e| e.into_inner());
                let Some(job) = registry.deferred.get(&id) else {
                    break;
                };
                expires = job.expires;
                if expires <= Instant::now() {
                    registry.deferred.remove(&id);
                    break;
                }
            }
        });
    }

    async fn summary(
        self: &Arc<Self>,
        store: Arc<SessionStore>,
        view: View,
        deadline: Option<Instant>,
    ) -> Value {
        if deadline.is_some_and(|end| end <= Instant::now()) {
            // Not scheduled yet. The next batch will pick up this view.
            return json!({"pending":true, "resume":view.resume});
        }
        let input = Arc::new(view.input);
        let (id, mut rx) = self.subscribe(store, &input, view.resume);
        if rx.borrow().is_none() {
            if let Some(end) = deadline {
                if tokio::time::timeout_at(end, rx.changed()).await.is_err() {
                    self.retain(id, input, rx);
                    return json!({"pending":true, "resume":id});
                }
            } else {
                let _ = rx.changed().await;
            }
        }
        rx.borrow().clone().unwrap_or_else(failed)
    }
}

fn failed() -> Value {
    json!({"error":"未读统计任务失败","status":503})
}

pub(super) async fn unread(State(state): State<AppState>, Json(batch): Json<Batch>) -> Json<Value> {
    let deadline = batch.defer.then(|| Instant::now() + RESPONSE_WAIT);
    let mut results = vec![Value::Null; batch.views.len()];
    let mut reads = stream::iter(batch.views.into_iter().enumerate())
        .map(|(index, view)| {
            let read = state
                .unread
                .summary(state.reader.store.clone(), view, deadline);
            async move { (index, read.await) }
        })
        .buffer_unordered(2);
    while let Some((index, value)) = reads.next().await {
        results[index] = value;
    }
    Json(json!({"results": results}))
}
