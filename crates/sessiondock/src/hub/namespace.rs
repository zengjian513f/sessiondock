//! The hub's wire namespace (`federation.py` 31–113): every reference a node
//! hands out is scoped with the node id before it reaches the browser, and
//! unscoped again before it goes back to the node. Native CLI ids, message
//! text, tool arguments and file contents are never touched.
//!
//! Shapes: session uid `<source>:<nid>~<local tail>`; terminal name, trash id
//! and outbox epoch `<nid>~<local>`; media `src` `/api/nodes/<nid>/api/media/…`.

use std::fmt;

use serde_json::{Map, Value};

use super::identity::is_node_id;
use super::registry::Node;

/// Keys whose string value is a scoped session reference.
const REFERENCE_KEYS: [&str; 7] = [
    "uid",
    "from_uid",
    "to_uid",
    "continued_in",
    "current_uid",
    "target_uid",
    "parent_uid",
];
/// Subtrees copied verbatim: message payloads, tool input, file contents and
/// resolved paths may legitimately contain a key called `uid` or `src`.
const OPAQUE_KEYS: [&str; 8] = [
    "data",
    "content",
    "input",
    "arguments",
    "raw",
    "resolved",
    "legacy",
    "legacy_delivery",
];
const MEDIA_PREFIX: &str = "/api/media/";

/// A reference that cannot be scoped or unscoped; the
/// text is the user-facing 400 body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NamespaceError(&'static str);

impl NamespaceError {
    pub fn message(&self) -> &'static str {
        self.0
    }
}

impl fmt::Display for NamespaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for NamespaceError {}

/// Scope a local reference with `node`. `uid` references keep their
/// `<source>:` prefix in front of the node; an empty value stays empty.
pub fn qualify(node: &str, value: &str, uid: bool) -> Result<String, NamespaceError> {
    if value.is_empty() {
        return Ok(String::new());
    }
    if uid {
        let Some((source, tail)) = value.split_once(':') else {
            return Err(NamespaceError("invalid session reference"));
        };
        return Ok(format!("{source}:{node}~{tail}"));
    }
    Ok(format!("{node}~{value}"))
}

/// Split a scoped reference into `(node id, local reference)`; the local
/// reference of a uid keeps its `<source>:` prefix.
pub fn split(value: &str, uid: bool) -> Result<(String, String), NamespaceError> {
    let (prefix, rest) = if uid {
        let Some((source, rest)) = value.split_once(':') else {
            return Err(NamespaceError("missing session source"));
        };
        (format!("{source}:"), rest)
    } else {
        (String::new(), value)
    };
    match rest.split_once('~') {
        Some((node, local)) if is_node_id(node) && !local.is_empty() => {
            Ok((node.to_string(), format!("{prefix}{local}")))
        }
        _ => Err(NamespaceError("missing or invalid machine reference")),
    }
}

/// `federation.public_payload`: scope the protocol fields of a node answer
/// for `path`. Signature of `registry::PublicPayload`, so it can be
/// installed with `Registry::with_public_payload`. A reference the node
/// itself could not scope (a uid without `<source>:`) is left as it is;
/// `try_public_payload` reports it.
pub fn public_payload(data: Value, node: &Node, path: &str) -> Value {
    rewrite(data, node, path, false).unwrap_or_else(|_| unreachable!("lenient rewrite never fails"))
}

/// `public_payload` that refuses a payload with an unscopable reference.
pub fn try_public_payload(data: Value, node: &Node, path: &str) -> Result<Value, NamespaceError> {
    rewrite(data, node, path, true)
}

/// Incremental lenient `public_payload` for `"/api/sessions"` and `"/api/term/list"`
/// when `base` was expanded from a `list_delta` whose baseline already produced
/// `prev_public` for the exact same `node`. Retained rows are cloned directly
/// from `prev_public`, while changed rows and envelope fields run the exact
/// `public_payload` rules. Returns `None` if preconditions are not met so the
/// caller falls back to full `public_payload`.
pub(super) fn public_payload_incremental_with_rows(
    base: &Value,
    prev_public: &Value,
    prev_session_rows: Option<&[std::sync::Arc<super::registry::HubSessionRow>]>,
    origins: &crate::list_sync::CollectionOrigins,
    node: &Node,
    path: &str,
) -> Option<(Value, Option<super::registry::SessionRows>)> {
    if !matches!(path, "/api/sessions" | "/api/term/list") {
        return None;
    }
    let (Value::Object(base_map), Value::Object(prev_map)) = (base, prev_public) else {
        return None;
    };
    if path == "/api/sessions" && !base_map.contains_key("sessions") {
        return None;
    }
    for (name, coll_origins) in origins {
        let base_rows = base_map.get(name).and_then(Value::as_array)?;
        let prev_rows = prev_map.get(name).and_then(Value::as_array)?;
        if base_rows.len() != coll_origins.len() {
            return None;
        }
        let prev_len = prev_rows.len();
        if !coll_origins.iter().all(|origin| match origin {
            crate::list_sync::RowOrigin::Retained(old_idx) => *old_idx < prev_len,
            crate::list_sync::RowOrigin::Changed => true,
        }) {
            return None;
        }
    }
    let prev_sr = (path == "/api/sessions")
        .then(|| {
            let prev_rows = prev_map.get("sessions")?.as_array()?;
            prev_session_rows.filter(|sr| sr.len() == prev_rows.len())
        })
        .flatten();
    let nid = node.id.as_str();
    let mut out_map = Map::with_capacity(base_map.len());
    let mut out_session_rows: Option<super::registry::SessionRows> = None;
    for (key, value) in base_map {
        if let Some(coll_origins) = origins.get(key) {
            let base_rows = value.as_array()?;
            let prev_rows = prev_map.get(key).and_then(Value::as_array)?;
            let is_sessions = path == "/api/sessions" && key == "sessions";
            let terminal =
                path == "/api/term/list" && matches!(key.as_str(), "sessions" | "pending");
            let decorate = is_sessions || terminal;
            let mut rows = Vec::with_capacity(coll_origins.len());
            let mut hub_rows = is_sessions.then(|| Vec::with_capacity(coll_origins.len()));
            for (idx, origin) in coll_origins.iter().enumerate() {
                match origin {
                    crate::list_sync::RowOrigin::Retained(old_idx) => {
                        let cloned_val = prev_rows[*old_idx].clone();
                        if let Some(hr) = &mut hub_rows {
                            let shared = match prev_sr {
                                Some(sr) => std::sync::Arc::clone(&sr[*old_idx]),
                                None => std::sync::Arc::new(
                                    super::registry::HubSessionRow::from_value(cloned_val.clone()),
                                ),
                            };
                            hr.push(shared);
                        }
                        rows.push(cloned_val);
                    }
                    crate::list_sync::RowOrigin::Changed => {
                        let mut row = base_rows[idx].clone();
                        walk_in_place(&mut row, nid, false).ok()?;
                        if decorate && let Some(obj) = row.as_object_mut() {
                            decorate_row(obj, node, terminal, false).ok()?;
                        }
                        if let Some(hr) = &mut hub_rows {
                            hr.push(std::sync::Arc::new(
                                super::registry::HubSessionRow::from_value(row.clone()),
                            ));
                        }
                        rows.push(row);
                    }
                }
            }
            if let Some(hr) = hub_rows {
                out_session_rows = Some(hr.into());
            }
            out_map.insert(key.clone(), Value::Array(rows));
        } else {
            let mut val = value.clone();
            walk_entry_in_place(key.as_str(), &mut val, nid, false).ok()?;
            if path == "/api/term/list"
                && key == "sdk_sessions"
                && let Some(rows) = val.as_array_mut()
            {
                decorate_rows(rows, node, false, false).ok()?;
            }
            out_map.insert(key.clone(), val);
        }
    }
    let out_val = Value::Object(out_map);
    if path == "/api/sessions" && out_session_rows.is_none() {
        out_session_rows = super::registry::HubSessionRow::slice_from_payload(path, &out_val);
    }
    Some((out_val, out_session_rows))
}

fn rewrite(
    mut data: Value,
    node: &Node,
    path: &str,
    strict: bool,
) -> Result<Value, NamespaceError> {
    let nid = node.id.as_str();
    walk_in_place(&mut data, nid, strict)?;
    let Value::Object(result) = &mut data else {
        return Ok(data);
    };
    if path == "/api/sessions" || path == "/api/search" {
        // `sessions` if present, otherwise `results`.
        let key = if result.contains_key("sessions") {
            "sessions"
        } else {
            "results"
        };
        if let Some(rows) = result.get_mut(key).and_then(Value::as_array_mut) {
            decorate_rows(rows, node, false, false)?;
        }
    }
    if path == "/api/live"
        && result
            .get("identity")
            .is_none_or(|identity| identity != "sid")
    {
        for key in [
            "uids",
            "tmux_uids",
            "sdk_uids",
            "sdk_child_uids",
            "retained_sdk_uids",
            "external_sdk_uids",
            "working_uids",
        ] {
            match result.get_mut(key) {
                Some(Value::Array(items)) => {
                    for item in items {
                        if let Value::String(text) = item
                            && !text.is_empty()
                            && let Some(scoped) = lenient_opt(qualify(nid, text, true), strict)?
                        {
                            *text = scoped;
                        }
                    }
                }
                Some(slot) => *slot = Value::Array(Vec::new()),
                None => {
                    result.insert(key.to_string(), Value::Array(Vec::new()));
                }
            }
        }
        match result.get_mut("started_at") {
            Some(Value::Object(entries)) => {
                if !entries.is_empty() {
                    let cap = entries.len();
                    let previous = std::mem::replace(entries, Map::with_capacity(cap));
                    for (uid, value) in previous {
                        let key = match lenient_opt(qualify(nid, &uid, true), strict)? {
                            Some(scoped) => scoped,
                            None => uid,
                        };
                        entries.insert(key, value);
                    }
                }
            }
            Some(slot) => *slot = Value::Object(Map::new()),
            None => {
                result.insert("started_at".to_string(), Value::Object(Map::new()));
            }
        }
    }
    if path == "/api/term/list" {
        for key in ["sessions", "pending"] {
            if let Some(rows) = result.get_mut(key).and_then(Value::as_array_mut) {
                decorate_rows(rows, node, true, false)?;
            }
        }
        if let Some(rows) = result.get_mut("sdk_sessions").and_then(Value::as_array_mut) {
            decorate_rows(rows, node, false, false)?;
        }
    }
    if matches!(
        path,
        "/api/codex-sdk/create"
            | "/api/codex-sdk/fork"
            | "/api/native-sdk/create"
            | "/api/native-sdk/fork"
    ) && let Some(row) = result.get_mut("session").and_then(Value::as_object_mut)
    {
        decorate_row(row, node, false, false)?;
    }
    if matches!(path, "/api/term/create" | "/api/term/takeover") {
        decorate_row(result, node, true, false)?;
        if let Some(session) = result
            .get_mut("session")
            .filter(|session| truthy(session))
            .and_then(Value::as_object_mut)
        {
            decorate_row(session, node, false, false)?;
        }
    }
    if path == "/api/session/conversation/restart" {
        decorate_row(result, node, true, false)?;
    }
    if path == "/api/bug-report"
        && let Some(worker) = result
            .get_mut("worker")
            .filter(|worker| truthy(worker))
            .and_then(Value::as_object_mut)
    {
        decorate_row(worker, node, true, false)?;
        if let Some(session) = worker.get_mut("session").and_then(Value::as_object_mut) {
            decorate_row(session, node, false, false)?;
        }
    }
    if path.starts_with("/api/session/conversation") {
        if let Some(session) = result
            .get_mut("draft")
            .and_then(|d| d.get_mut("value"))
            .and_then(|v| v.get_mut("session"))
            .and_then(Value::as_object_mut)
        {
            decorate_row(session, node, true, false)?;
        }
        if let Some(drafts) = result.get_mut("drafts").and_then(Value::as_array_mut) {
            for draft in drafts {
                if let Some(session) = draft
                    .get_mut("draft")
                    .and_then(|d| d.get_mut("value"))
                    .and_then(|v| v.get_mut("session"))
                    .and_then(Value::as_object_mut)
                {
                    decorate_row(session, node, true, false)?;
                }
            }
        }
    }
    if path == "/api/trash"
        && let Some(items) = result.get_mut("items").and_then(Value::as_array_mut)
    {
        decorate_rows(items, node, false, true)?;
    }
    if (path.starts_with("/api/messages/") || path == "/api/watch")
        && let Some(meta) = result
            .get_mut("meta")
            .filter(|meta| truthy(meta))
            .and_then(Value::as_object_mut)
    {
        decorate_row(meta, node, false, false)?;
    }
    Ok(data)
}

/// Scope reference keys, media `src` and `epoch` in place everywhere
/// except inside opaque subtrees.
fn walk_in_place(value: &mut Value, nid: &str, strict: bool) -> Result<(), NamespaceError> {
    match value {
        Value::Array(items) => {
            for item in items {
                walk_in_place(item, nid, strict)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                walk_entry_in_place(key.as_str(), value, nid, strict)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn walk_entry_in_place(
    key: &str,
    value: &mut Value,
    nid: &str,
    strict: bool,
) -> Result<(), NamespaceError> {
    match (key, value) {
        ("required_uids", Value::Array(items)) => {
            for item in items {
                if let Value::String(uid) = item
                    && !uid.is_empty()
                    && let Ok(scoped) = qualify(nid, uid, true)
                {
                    *uid = scoped;
                }
            }
        }
        (key, Value::String(text)) if REFERENCE_KEYS.contains(&key) && !text.is_empty() => {
            if let Some(scoped) = lenient_opt(qualify(nid, text, true), strict)? {
                *text = scoped;
            }
        }
        ("src", Value::String(text)) if text.starts_with(MEDIA_PREFIX) => {
            *text = format!("/api/nodes/{nid}{text}");
        }
        ("epoch", Value::String(text)) => {
            *text = qualify(nid, text, false)?;
        }
        (key, _) if OPAQUE_KEYS.contains(&key) => {}
        (_, other) => walk_in_place(other, nid, strict)?,
    }
    Ok(())
}

/// In lenient mode an unscopable reference stays as the node sent it.
fn lenient_opt(
    scoped: Result<String, NamespaceError>,
    strict: bool,
) -> Result<Option<String>, NamespaceError> {
    match scoped {
        Ok(value) => Ok(Some(value)),
        Err(error) if strict => Err(error),
        Err(_) => Ok(None),
    }
}

/// Stamp `node_id`/`node_name` on a row; a terminal row's
/// `name` and a trash row's `id` are scoped as well.
pub fn decorate_row(
    row: &mut Map<String, Value>,
    node: &Node,
    terminal: bool,
    trash: bool,
) -> Result<(), NamespaceError> {
    row.insert("node_id".to_string(), Value::String(node.id.clone()));
    row.insert("node_name".to_string(), Value::String(node.name.clone()));
    if terminal
        && let Some(name) = row
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
    {
        let scoped = qualify(&node.id, name, false)?;
        row.insert("name".to_string(), Value::String(scoped));
    }
    if trash
        && let Some(id) = row
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
    {
        let scoped = qualify(&node.id, id, false)?;
        row.insert("id".to_string(), Value::String(scoped));
    }
    Ok(())
}

/// `decorate_row` over every object in `rows`; other elements are skipped.
pub fn decorate_rows(
    rows: &mut [Value],
    node: &Node,
    terminal: bool,
    trash: bool,
) -> Result<(), NamespaceError> {
    for row in rows.iter_mut().filter_map(Value::as_object_mut) {
        decorate_row(row, node, terminal, trash)?;
    }
    Ok(())
}

/// Truthiness of a JSON value.
pub(super) use crate::json_compat::truthy;
