//! Shared, subscriber-owned UI invalidations. No conversation bodies cross
//! this stream; detailed reads remain demand-driven.
use crate::project_scope::ProjectScope;
use axum::response::{IntoResponse, Response, Sse, sse::Event};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    convert::Infallible,
    future::Future,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::broadcast;

#[derive(Clone)]
pub(crate) struct NormalizedRowUi {
    pub uid: Arc<str>,
    pub cwd: Option<Arc<str>>,
    pub normalized: Arc<Value>,
    pub main_cursor: Option<Arc<Value>>,
    pub agent_cursors: Box<[(Arc<str>, Arc<Value>)]>,
}

pub struct SessionsSnapshot {
    envelope: Value,
    has_sessions_array: bool,
    unique_string_uids: bool,
    rows: Vec<(Arc<str>, Arc<Value>)>,
    cursors: BTreeMap<(Arc<str>, Arc<str>), Arc<Value>>,
    directories: HashMap<Arc<str>, Arc<str>>,
}

pub struct Snapshot {
    pub observation: Option<String>,
    sessions: Arc<SessionsSnapshot>,
    live: Value,
    term: Value,
    /// Hub only: each node's draft epoch (`/api/live` `draft_epochs`).
    drafts: Value,
}

const DIAGNOSTIC_KEYS: [&str; 11] = [
    "sig",
    "built_at",
    "observed_at",
    "cache",
    "scan",
    "last_seen",
    "checked_at",
    "strikes",
    "failed_since",
    "offline_since",
    "draft_epoch",
];

// Observation timestamps and diagnostics do not represent a UI change.
fn stable(value: &mut Value) {
    match value {
        Value::Object(object) => {
            for key in DIAGNOSTIC_KEYS {
                object.remove(key);
            }
            for value in object.values_mut() {
                stable(value);
            }
        }
        Value::Array(items) => {
            for value in items {
                stable(value);
            }
        }
        _ => {}
    }
}
fn row_metadata(row: &mut Value) {
    if let Some(object) = row.as_object_mut() {
        // Cursor notifications carry these row fields together. Rows without
        // cursors still need a list invalidation when their activity changes.
        if object.get("cursor").is_some_and(Value::is_object) {
            object.remove("updated");
            object.remove("size");
        }
        for key in [
            "cursor",
            "mtime",
            "updated_at",
            "last_active",
            "last_active_at",
            "message_count",
            "last_seen",
        ] {
            object.remove(key);
        }
        if let Some(Value::Array(items)) = object.get_mut("agent_items") {
            for item in items.iter_mut() {
                row_metadata(item);
            }
            items.sort_by(|a, b| {
                a["id"]
                    .as_str()
                    .unwrap_or_default()
                    .cmp(b["id"].as_str().unwrap_or_default())
            });
        }
    }
}

pub(crate) fn normalize_row_ui(mut row: Value, uid_hint: Option<&Arc<str>>) -> NormalizedRowUi {
    let uid: Arc<str> = match uid_hint {
        Some(uid) if row["uid"].as_str() == Some(uid.as_ref()) => Arc::clone(uid),
        _ => Arc::from(row["uid"].as_str().unwrap_or_default()),
    };
    let cwd: Option<Arc<str>> = row["cwd"].as_str().map(Arc::from);
    let main_cursor = row["cursor"].is_object().then(|| {
        Arc::new(json!({
            "uid": uid.as_ref(),
            "agent": null,
            "cursor": row["cursor"],
            "_cwd": row["cwd"],
            "updated": row["updated"],
            "size": row["size"],
        }))
    });
    let mut agent_cursors = Vec::new();
    for item in row["agent_items"].as_array().into_iter().flatten() {
        if item["cursor"].is_object() {
            let agent: Arc<str> = Arc::from(item["id"].as_str().unwrap_or_default());
            let cursor = Arc::new(json!({
                "uid": uid.as_ref(),
                "agent": agent.as_ref(),
                "cursor": item["cursor"],
                "_cwd": row["cwd"],
                "updated": item["updated"],
                "size": item["size"],
            }));
            agent_cursors.push((agent, cursor));
        }
    }
    row_metadata(&mut row);
    NormalizedRowUi {
        uid,
        cwd,
        normalized: Arc::new(row),
        main_cursor,
        agent_cursors: agent_cursors.into_boxed_slice(),
    }
}

impl SessionsSnapshot {
    #[allow(dead_code)]
    pub fn new(mut sessions: Value) -> Self {
        let raw_rows = sessions.as_object_mut().and_then(|object| {
            if object.get("sessions").is_some_and(Value::is_array) {
                object.remove("sessions")
            } else {
                None
            }
        });
        let has_sessions_array = raw_rows.is_some();
        let items = match raw_rows {
            Some(Value::Array(rows)) => rows
                .into_iter()
                .map(|row| normalize_row_ui(row, None))
                .collect(),
            _ => Vec::new(),
        };
        if let Some(object) = sessions.as_object_mut() {
            for key in DIAGNOSTIC_KEYS {
                object.remove(key);
            }
            for value in object.values_mut() {
                stable(value);
            }
        } else {
            stable(&mut sessions);
        }
        Self::assemble(sessions, has_sessions_array, items)
    }

    pub(crate) fn from_node_rows(items: Vec<NormalizedRowUi>) -> Self {
        Self::assemble(Value::Object(serde_json::Map::new()), true, items)
    }

    pub(crate) fn from_envelope_and_rows(mut envelope: Value, items: Vec<NormalizedRowUi>) -> Self {
        if let Some(object) = envelope.as_object_mut() {
            object.remove("sessions");
            for key in DIAGNOSTIC_KEYS {
                object.remove(key);
            }
            for value in object.values_mut() {
                stable(value);
            }
        } else {
            stable(&mut envelope);
        }
        Self::assemble(envelope, true, items)
    }

    fn assemble(envelope: Value, has_sessions_array: bool, items: Vec<NormalizedRowUi>) -> Self {
        let empty_agent: Arc<str> = Arc::from("");
        let mut cursors = BTreeMap::new();
        let mut directories = HashMap::with_capacity(items.len());
        let mut rows = Vec::with_capacity(items.len());
        let mut all_string_uids = true;
        for item in items {
            if !item.normalized["uid"].is_string() {
                all_string_uids = false;
            }
            if let Some(cwd) = item.cwd {
                directories.insert(Arc::clone(&item.uid), cwd);
            }
            if let Some(cursor) = item.main_cursor {
                cursors.insert((Arc::clone(&item.uid), Arc::clone(&empty_agent)), cursor);
            }
            for (agent, cursor) in item.agent_cursors.into_vec() {
                cursors.insert((Arc::clone(&item.uid), agent), cursor);
            }
            rows.push((item.uid, item.normalized));
        }
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        let unique_string_uids =
            all_string_uids && rows.windows(2).all(|pair| pair[0].0 < pair[1].0);
        Self {
            envelope,
            has_sessions_array,
            unique_string_uids,
            rows,
            cursors,
            directories,
        }
    }

    pub fn normalized_node_envelope(nodes: &Value, errors: &Value) -> (Value, Value) {
        let mut nodes = nodes.clone();
        let mut errors = errors.clone();
        stable(&mut nodes);
        stable(&mut errors);
        (nodes, errors)
    }

    pub fn nodes(&self) -> &Value {
        &self.envelope["nodes"]
    }

    pub fn errors(&self) -> &Value {
        &self.envelope["errors"]
    }
}

impl Snapshot {
    pub fn from_sessions(
        sessions: Arc<SessionsSnapshot>,
        mut live: Value,
        mut term: Value,
    ) -> Self {
        let drafts = live
            .as_object_mut()
            .and_then(|live| live.remove("draft_epochs"))
            .unwrap_or(Value::Null);
        for field in ["uids", "tmux_uids", "sdk_uids"] {
            if let Some(items) = live[field].as_array_mut() {
                items.sort_by(|a, b| match (a.as_str(), b.as_str()) {
                    (Some(x), Some(y)) => x.cmp(y),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => a.to_string().cmp(&b.to_string()),
                });
            }
        }
        for field in ["sessions", "pending"] {
            if let Some(items) = term[field].as_array_mut() {
                items.sort_by(|a, b| {
                    a["name"]
                        .as_str()
                        .unwrap_or_default()
                        .cmp(b["name"].as_str().unwrap_or_default())
                });
            }
        }
        stable(&mut live);
        stable(&mut term);
        Self {
            observation: None,
            sessions,
            live,
            term,
            drafts,
        }
    }

    fn change(&self, previous: &Self, scoped: bool) -> Option<Value> {
        let same_sessions = Arc::ptr_eq(&self.sessions, &previous.sessions);
        let cursors: Vec<_> = if same_sessions {
            Vec::new()
        } else {
            diff_cursors(&previous.sessions.cursors, &self.sessions.cursors)
        };
        let sessions = !same_sessions && !same_sessions_state(&self.sessions, &previous.sessions);
        let live = self.live != previous.live;
        let term = self.term != previous.term;
        // A node reporting a new draft epoch, or newly reachable, may hold a
        // draft another page changed; a node that went away carries none.
        let drafts = self.drafts.as_object().is_some_and(|now| {
            now.iter()
                .any(|(node, epoch)| previous.drafts.get(node) != Some(epoch))
        });
        (sessions || live || term || drafts || !cursors.is_empty()).then(|| {
            let mut change = json!({"sessions":sessions,"live":live,"term":term,"cursors":cursors});
            if scoped && sessions {
                change["_session_paths"] =
                    json!(changed_session_paths(&previous.sessions, &self.sessions));
            }
            if scoped && term {
                change["_term_paths"] = json!(changed_paths(
                    &previous.term,
                    &self.term,
                    &[
                        ("sessions", "name"),
                        ("pending", "name"),
                        ("sdk_sessions", "uid")
                    ],
                ));
            }
            if scoped && live {
                change["_live_paths"] = json!(changed_live_paths(previous, self));
            }
            if drafts {
                change["drafts"] = json!(true);
            }
            change
        })
    }
}

fn diff_cursors(
    previous: &BTreeMap<(Arc<str>, Arc<str>), Arc<Value>>,
    current: &BTreeMap<(Arc<str>, Arc<str>), Arc<Value>>,
) -> Vec<Value> {
    let mut out = Vec::new();
    let mut prev_iter = previous.iter().peekable();
    for (key, value) in current {
        while let Some(&(prev_key, _)) = prev_iter.peek() {
            if prev_key < key {
                prev_iter.next();
            } else {
                break;
            }
        }
        let unchanged = match prev_iter.peek() {
            Some(&(prev_key, prev_val)) if prev_key == key => {
                prev_iter.next();
                Arc::ptr_eq(prev_val, value) || prev_val == value
            }
            _ => false,
        };
        if !unchanged {
            out.push((**value).clone());
        }
    }
    out
}

fn same_sessions_state(a: &SessionsSnapshot, b: &SessionsSnapshot) -> bool {
    a.has_sessions_array == b.has_sessions_array
        && a.rows.len() == b.rows.len()
        && a.envelope == b.envelope
        && a.rows
            .iter()
            .zip(&b.rows)
            .all(|((ka, va), (kb, vb))| ka == kb && (Arc::ptr_eq(va, vb) || va == vb))
}

fn changed_session_paths<'a>(
    before: &'a SessionsSnapshot,
    after: &'a SessionsSnapshot,
) -> Option<BTreeSet<&'a str>> {
    let old_env = before.envelope.as_object()?;
    let new_env = after.envelope.as_object()?;
    if old_env != new_env || before.has_sessions_array != after.has_sessions_array {
        return None;
    }
    let mut paths = BTreeSet::new();
    if before.unique_string_uids && after.unique_string_uids {
        let (mut i, mut j) = (0, 0);
        while i < before.rows.len() && j < after.rows.len() {
            let (ka, va) = &before.rows[i];
            let (kb, vb) = &after.rows[j];
            match ka.cmp(kb) {
                std::cmp::Ordering::Less => {
                    paths.insert(va["cwd"].as_str()?);
                    i += 1;
                }
                std::cmp::Ordering::Greater => {
                    paths.insert(vb["cwd"].as_str()?);
                    j += 1;
                }
                std::cmp::Ordering::Equal => {
                    if !Arc::ptr_eq(va, vb) && va != vb {
                        paths.insert(va["cwd"].as_str()?);
                        paths.insert(vb["cwd"].as_str()?);
                    }
                    i += 1;
                    j += 1;
                }
            }
        }
        for (_, va) in &before.rows[i..] {
            paths.insert(va["cwd"].as_str()?);
        }
        for (_, vb) in &after.rows[j..] {
            paths.insert(vb["cwd"].as_str()?);
        }
        return Some(paths);
    }
    let old: BTreeMap<_, _> = before
        .rows
        .iter()
        .map(|(_, row)| (row["uid"].as_str(), row))
        .collect();
    let new: BTreeMap<_, _> = after
        .rows
        .iter()
        .map(|(_, row)| (row["uid"].as_str(), row))
        .collect();
    for (key, row) in &old {
        if !new
            .get(key)
            .is_some_and(|other| Arc::ptr_eq(row, other) || row == other)
        {
            paths.insert(row["cwd"].as_str()?);
        }
    }
    for (key, row) in &new {
        if !old
            .get(key)
            .is_some_and(|other| Arc::ptr_eq(row, other) || row == other)
        {
            paths.insert(row["cwd"].as_str()?);
        }
    }
    Some(paths)
}

fn changed_live_paths<'a>(before: &'a Snapshot, after: &'a Snapshot) -> Option<BTreeSet<&'a str>> {
    let uid_fields = [
        "uids",
        "tmux_uids",
        "sdk_uids",
        "sdk_child_uids",
        "retained_sdk_uids",
        "external_sdk_uids",
        "working_uids",
    ];
    let old = before.live.as_object()?;
    let new = after.live.as_object()?;
    let scoped = |key: &str| uid_fields.contains(&key) || key == "started_at";
    if old
        .iter()
        .any(|(key, value)| !scoped(key) && new.get(key) != Some(value))
        || new.keys().any(|key| !scoped(key) && !old.contains_key(key))
    {
        return None;
    }
    let mut changed = BTreeSet::new();
    for field in uid_fields {
        if before.live[field] == after.live[field] {
            continue;
        }
        let old: BTreeSet<_> = before.live[field]
            .as_array()?
            .iter()
            .map(Value::as_str)
            .collect();
        let new: BTreeSet<_> = after.live[field]
            .as_array()?
            .iter()
            .map(Value::as_str)
            .collect();
        changed.extend(old.symmetric_difference(&new).copied());
    }
    if before.live["started_at"] != after.live["started_at"] {
        let old = before.live["started_at"].as_object()?;
        let new = after.live["started_at"].as_object()?;
        for (key, value) in old {
            if new.get(key) != Some(value) {
                changed.insert(Some(key));
            }
        }
        for (key, value) in new {
            if old.get(key) != Some(value) {
                changed.insert(Some(key));
            }
        }
    }
    let mut paths = BTreeSet::new();
    for uid in changed {
        let uid = uid?;
        let mut found = false;
        for snap in [before, after] {
            let dirs = &snap.sessions.directories;
            if let Some(path) = dirs.get(uid).or_else(|| {
                uid.rsplit_once(':')
                    .and_then(|(parent, _)| dirs.get(parent))
            }) {
                found = true;
                paths.insert(path.as_ref());
            }
        }
        if !found {
            return None;
        }
    }
    Some(paths)
}

fn changed_paths<'a>(
    before: &'a Value,
    after: &'a Value,
    fields: &[(&str, &str)],
) -> Option<BTreeSet<&'a str>> {
    // Envelope changes affect every page. In particular, retain node
    // availability, capabilities and offline/recovery notifications.
    let is_row_field = |key: &str| fields.iter().any(|(field, _)| *field == key);
    let old = before.as_object()?;
    let new = after.as_object()?;
    if old
        .iter()
        .any(|(key, value)| !is_row_field(key) && new.get(key) != Some(value))
        || new
            .keys()
            .any(|key| !is_row_field(key) && !old.contains_key(key))
    {
        return None;
    }
    let mut paths = BTreeSet::new();
    for &(field, id) in fields {
        let old: BTreeMap<_, _> = before[field]
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| (row[id].as_str(), row))
            .collect();
        let new: BTreeMap<_, _> = after[field]
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| (row[id].as_str(), row))
            .collect();
        for (key, row) in &old {
            if new.get(key) != Some(row) {
                paths.insert(row["cwd"].as_str()?);
            }
        }
        for (key, row) in &new {
            if old.get(key) != Some(row) {
                paths.insert(row["cwd"].as_str()?);
            }
        }
    }
    Some(paths)
}

fn project_change(mut change: Value, project: Option<&ProjectScope>) -> Option<Value> {
    let data = change.as_object_mut()?;
    for (field, paths) in [
        ("sessions", "_session_paths"),
        ("term", "_term_paths"),
        ("live", "_live_paths"),
    ] {
        if let Some(paths) = data.remove(paths)
            && let (Some(project), Some(paths)) = (project, paths.as_array())
            && !paths
                .iter()
                .any(|path| path.as_str().is_some_and(|path| project.contains(path)))
        {
            data.insert(field.to_owned(), Value::Bool(false));
        }
    }
    if let Some(cursors) = data.get_mut("cursors").and_then(Value::as_array_mut) {
        cursors.retain_mut(|cursor| {
            let cwd = cursor.as_object_mut().and_then(|row| row.remove("_cwd"));
            match (project, cwd.as_ref().and_then(Value::as_str)) {
                (Some(project), Some(path)) => project.contains(path),
                _ => true,
            }
        });
    }
    let relevant = data
        .values()
        .any(|value| value == true || value.as_array().is_some_and(|rows| !rows.is_empty()));
    relevant.then_some(change)
}

#[derive(Default)]
pub struct EventBus {
    sender: Mutex<Option<broadcast::Sender<Value>>>,
    /// Draft changes so far; `/api/live` reports it so the Hub's observer
    /// can relay a node's draft change to Hub pages.
    draft_epoch: AtomicU64,
    /// Each new page needs a baseline observed after it subscribed, even when
    /// the shared observer never saw a short-lived reconnect state.
    subscriber_epoch: AtomicU64,
    scoped_subscribers: AtomicU64,
}
impl EventBus {
    /// Invalidate directory reads after a completed metadata write. Snapshot
    /// sampling alone can miss a change and its reversal between observations.
    pub fn publish_sessions(&self) {
        let sender_slot = self.sender.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sender) = sender_slot.as_ref() {
            let _ = sender.send(json!({"sessions":true}));
        }
    }

    /// A draft revision changed: open composers read their draft at once
    /// instead of waiting for the next input CHECK.
    pub fn publish_drafts(&self) {
        self.draft_epoch.fetch_add(1, Ordering::Relaxed);
        let sender_slot = self.sender.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sender) = sender_slot.as_ref() {
            let _ = sender.send(json!({"drafts":true}));
        }
    }

    pub fn draft_epoch(&self) -> u64 {
        self.draft_epoch.load(Ordering::Relaxed)
    }

    pub fn subscribe<F, Fut>(self: &Arc<Self>, observe: F) -> broadcast::Receiver<Value>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<Snapshot>> + Send + 'static,
    {
        let mut sender_slot = self.sender.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sender) = sender_slot.as_ref() {
            let receiver = sender.subscribe();
            self.subscriber_epoch.fetch_add(1, Ordering::AcqRel);
            return receiver;
        }
        let (sender, receiver) = broadcast::channel(32);
        self.subscriber_epoch.fetch_add(1, Ordering::AcqRel);
        *sender_slot = Some(sender.clone());
        let bus = self.clone();
        tokio::spawn(async move {
            let mut previous = None;
            let mut reconciled_epoch = 0;
            loop {
                // Check and remove under the subscribe lock so a new subscriber
                // cannot attach between the last-receiver check and removal.
                {
                    let mut sender_slot = bus.sender.lock().unwrap_or_else(|e| e.into_inner());
                    if sender.receiver_count() == 0 {
                        *sender_slot = None;
                        break;
                    }
                }
                // Subscriptions arriving during this observation must wait
                // for the next one; this snapshot may predate their HTTP reads.
                let observed_epoch = bus.subscriber_epoch.load(Ordering::Acquire);
                if let Some(snapshot) = observe().await {
                    let change = if previous.is_none() || observed_epoch != reconciled_epoch {
                        reconciled_epoch = observed_epoch;
                        Some(json!({"initial":true}))
                    } else {
                        let scoped = bus.scoped_subscribers.load(Ordering::Relaxed) != 0;
                        previous
                            .as_ref()
                            .and_then(|old| snapshot.change(old, scoped))
                    };
                    if let Some(mut change) = change {
                        if let Some(token) = &snapshot.observation {
                            change["observation"] = json!(token);
                        }
                        let _ = sender.send(change);
                    }
                    previous = Some(snapshot);
                } else {
                    // Keep the connection, but release the browser to its
                    // compatibility polls until observation recovers.
                    previous = None;
                    let _ = sender.send(json!({"retry":true}));
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
        receiver
    }
}

struct ScopedSubscription(Arc<EventBus>);

impl Drop for ScopedSubscription {
    fn drop(&mut self) {
        self.0.scoped_subscribers.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(crate) fn stream(
    bus: Arc<EventBus>,
    mut receiver: broadcast::Receiver<Value>,
    shutdown: tokio_util::sync::CancellationToken,
    project: Option<ProjectScope>,
) -> Response {
    let scoped = project.as_ref().map(|_| {
        bus.scoped_subscribers.fetch_add(1, Ordering::Relaxed);
        ScopedSubscription(bus)
    });
    let stream = async_stream::stream! {
        let _scoped = scoped;
        yield Ok::<_, Infallible>(Event::default().event("change").data("{\"initial\":true}"));
        let mut heartbeat = tokio::time::interval(Duration::from_secs(10));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let received = tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = heartbeat.tick() => {
                    // SSE comments keep proxies alive but are invisible to
                    // EventSource. A named event lets pages detect half-open links.
                    yield Ok(Event::default().event("heartbeat").data("{}"));
                    continue;
                },
                received = receiver.recv() => received,
            };
            let value = match received {
                Ok(value) => value,
                Err(broadcast::error::RecvError::Lagged(_)) => json!({"initial":true}),
                Err(broadcast::error::RecvError::Closed) => break,
            };
            if let Some(value) = project_change(value, project.as_ref()) {
                yield Ok(Event::default().event("change").data(value.to_string()));
            }
        }
    };
    let mut response = Sse::new(stream).into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", "no".parse().unwrap());
    response
        .headers_mut()
        .insert("cache-control", "no-cache".parse().unwrap());
    response
}
