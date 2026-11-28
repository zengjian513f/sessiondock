//! Observe selected backend waits before their HTTP request has a result.
use axum::{
    body::{Body, Bytes},
    response::Response,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::task::JoinHandle;

struct Stage {
    name: &'static str,
    since: Instant,
    rpc: Option<String>,
    reported: bool,
}

impl Stage {
    fn new(name: &'static str, rpc: Option<&str>) -> Self {
        Self {
            name,
            since: Instant::now(),
            rpc: rpc.map(str::to_owned),
            reported: false,
        }
    }
}

struct State {
    stage: Stage,
    chunks: u64,
    bytes: u64,
    sdk_events: u64,
    heartbeats: u64,
    last_sdk_event: Option<Instant>,
}

struct Inner {
    context: Value,
    state: Mutex<State>,
    threshold: Duration,
}

impl Inner {
    fn fields(&self, state: &State) -> Value {
        let mut fields = self.context.clone();
        fields["phase"] = json!(state.stage.name);
        fields["ms"] = json!(state.stage.since.elapsed().as_millis());
        if let Some(rpc) = &state.stage.rpc {
            fields["rpc"] = json!(rpc);
        }
        if fields["kind"] == "stream" {
            fields["chunks"] = json!(state.chunks);
            fields["bytes"] = json!(state.bytes);
            fields["sdk_events"] = json!(state.sdk_events);
            fields["heartbeats"] = json!(state.heartbeats);
            fields["last_sdk_event_ms"] =
                json!(state.last_sdk_event.map(|at| at.elapsed().as_millis()));
        }
        fields
    }

    fn check(&self) {
        let fields = {
            let mut state = self.state.lock().unwrap();
            if state.stage.reported || state.stage.since.elapsed() < self.threshold {
                return;
            }
            state.stage.reported = true;
            self.fields(&state)
        };
        super::transition("warn", "backend.waiting", fields);
    }
}

#[derive(Clone)]
pub(crate) struct Progress(Arc<Inner>);

impl Progress {
    pub(crate) fn set(&self, name: &'static str, rpc: Option<&str>) {
        self.advance(name, rpc, None);
    }

    fn advance(&self, name: &'static str, rpc: Option<&str>, chunk: Option<&Bytes>) {
        let resumed = {
            let mut state = self.0.state.lock().unwrap();
            let resumed = (state.stage.reported || state.stage.since.elapsed() >= self.0.threshold)
                .then(|| self.0.fields(&state));
            state.stage = Stage::new(name, rpc);
            if let Some(chunk) = chunk {
                state.chunks += 1;
                state.bytes += chunk.len() as u64;
                let event = if chunk.starts_with(b"id:") {
                    chunk
                        .iter()
                        .position(|byte| *byte == b'\n')
                        .map(|end| &chunk[end + 1..])
                        .unwrap_or_default()
                } else {
                    chunk.as_ref()
                };
                if event.starts_with(b"event: sdk\n") || event.starts_with(b"event: sdk\r\n") {
                    state.sdk_events += 1;
                    state.last_sdk_event = Some(Instant::now());
                } else if event.starts_with(b"event: heartbeat\n")
                    || event.starts_with(b"event: heartbeat\r\n")
                {
                    state.heartbeats += 1;
                }
            }
            resumed
        };
        if let Some(mut fields) = resumed {
            fields["next_phase"] = json!(name);
            super::transition("info", "backend.progress", fields);
        }
    }
}

pub(super) struct Watch {
    pub progress: Progress,
    worker: JoinHandle<()>,
    started: Instant,
    outcome: &'static str,
    stream: bool,
}

impl Watch {
    pub(super) fn new(mut context: Value, phase: &'static str, stream: bool) -> Self {
        context["kind"] = json!(if stream { "stream" } else { "request" });
        let threshold = Duration::from_secs(if stream { 20 } else { 2 });
        if stream {
            super::transition("info", "backend.stream_open", context.clone());
        }
        let inner = Arc::new(Inner {
            context,
            state: Mutex::new(State {
                stage: Stage::new(phase, None),
                chunks: 0,
                bytes: 0,
                sdk_events: 0,
                heartbeats: 0,
                last_sdk_event: None,
            }),
            threshold,
        });
        let observed = inner.clone();
        let worker = tokio::spawn(async move {
            let sample = Duration::from_secs(if stream { 5 } else { 1 });
            loop {
                tokio::time::sleep(sample).await;
                observed.check();
            }
        });
        Self {
            progress: Progress(inner),
            worker,
            started: Instant::now(),
            outcome: if stream {
                "downstream_closed"
            } else {
                "request_cancelled"
            },
            stream,
        }
    }

    pub(super) fn outcome(&mut self, outcome: &'static str) {
        self.outcome = outcome;
    }

    fn first_bytes(&self) {
        let mut fields = self.progress.0.context.clone();
        fields["ms"] = json!(self.started.elapsed().as_millis());
        super::transition("info", "backend.stream_first_bytes", fields);
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.worker.abort();
        let inner = &self.progress.0;
        let fields = {
            let state = inner.state.lock().unwrap();
            if !self.stream
                && !state.stage.reported
                && state.stage.since.elapsed() < inner.threshold
            {
                return;
            }
            inner.fields(&state)
        };
        let mut fields = fields;
        fields["duration_ms"] = json!(self.started.elapsed().as_millis());
        fields["outcome"] = json!(self.outcome);
        super::transition(
            "info",
            if self.stream {
                "backend.stream_end"
            } else {
                "backend.wait_end"
            },
            fields,
        );
    }
}

pub(super) fn observe_stream(response: Response, context: Value) -> Response {
    let (parts, body) = response.into_parts();
    let mut input = body.into_data_stream();
    let mut watch = Watch::new(context, "downstream_poll", true);
    let output = async_stream::stream! {
        let mut first = true;
        loop {
            watch.progress.set("stream_source", None);
            match input.next().await {
                Some(Ok(chunk)) => {
                    if first && !chunk.is_empty() {
                        watch.first_bytes();
                        first = false;
                    }
                    watch.progress.advance("downstream_poll", None, Some(&chunk));
                    yield Ok(chunk);
                }
                Some(Err(error)) => {
                    watch.outcome("body_error");
                    yield Err(error);
                    break;
                }
                None => {
                    watch.outcome("body_finished");
                    break;
                }
            }
        }
    };
    Response::from_parts(parts, Body::from_stream(output))
}
