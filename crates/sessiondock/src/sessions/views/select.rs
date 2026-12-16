//! Checkpoint digests, batch event selection, and response field assembly.

use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use super::super::{CURSOR_SCHEMA, MessageQuery, PageStore, SessionError, hash, pages};
use super::snapshot::{Event, Parsed, Selected, View, ViewSnapshot};

/// Media URLs are granted after selection; the planner only needs to know that
/// an otherwise empty result carries an image and must remain visible.
pub(crate) fn write_presentation_plan(
    out: &mut Vec<u8>,
    selected: &[Selected<'_>],
    split: Option<usize>,
) -> serde_json::Result<()> {
    crate::presentation::write_plans(
        out,
        selected
            .iter()
            .map(|s| (&*s.event.message, !s.event.media.is_empty())),
        split,
        false,
    )
}

pub(crate) fn head(bytes: &[u8], end: usize) -> String {
    format!("{CURSOR_SCHEMA}:{}", &hash(&bytes[..end.min(4096)])[..16])
}

pub(super) fn anchor(view: &View, end: usize) -> String {
    // Fixed inherited event meaning is bound by view.identity. Hashing it again
    // per child would duplicate work and make cheap sidebar cursors impossible.
    semantic_anchor(&view.identity, &view.parsed, end)
}

pub(crate) fn semantic_anchor(identity: &str, parsed: &Parsed, end: usize) -> String {
    // Appending native bytes can REMOVE or amend earlier visible messages.
    // Include the current semantic projection of the consumed prefix, plus
    // fixed inherited history and the selected view identity. Plain appends
    // leave this prefix unchanged; branch switches/rewrites force a reset.
    let projection = if end == parsed.committed {
        parsed.semantic_digest().to_owned()
    } else {
        parsed
            .encoded
            .digest_upto(&parsed.events, end as u64)
            .unwrap_or_else(|| projection_digest(&parsed.events, end))
    };
    let mut identity_parts = json!([
        CURSOR_SCHEMA,
        identity,
        end,
        parsed.prefix_hash(end),
        projection
    ]);
    // A persisted display pin (or its retirement) is a logical-view change
    // even when the consumed prefix bytes and its projection look the same;
    // a stale checkpoint must reset, never diff. Unpinned anchors are unchanged.
    if parsed.pin.is_some() {
        // Stable fields only: the float `pinned_at` and object insertion order
        // must not leak into the cursor identity, or a restart could reset a
        // view whose logical content did not change.
        let pin = &parsed.meta["timeline_pin"];
        identity_parts
            .as_array_mut()
            .expect("array above")
            .push(json!([
                pin["tip"].as_str().unwrap_or(""),
                pin["target"].as_str().unwrap_or(""),
                pin["stale_end"].as_u64().unwrap_or(0),
                pin["retired"].as_bool().unwrap_or(false),
                pin["retired_reason"].as_str().unwrap_or(""),
            ]));
    }
    hash(&serde_json::to_vec(&identity_parts).expect("primitive cursor identity"))
}

pub(crate) fn projection_digest(events: &[Event], end: usize) -> String {
    let mut digest = Sha1::new();
    for event in events {
        if event.end <= end as u64 {
            digest.update(event.end.to_le_bytes());
            let encoded = serde_json::to_vec(&event.message).expect("JSON values serialize");
            digest.update((encoded.len() as u64).to_le_bytes());
            digest.update(encoded);
            for image in &event.media {
                digest.update(image.semantic_key().as_bytes());
            }
        }
    }
    format!("{:x}", digest.finalize())
}

/// One batch's selection: which events go out and the small per-request
/// fields around them. Shared by the `Value` and the byte renderers.
pub(crate) struct Selection<'a> {
    pub selected: Vec<Selected<'a>>,
    pub reset: bool,
    pub start: usize,
    pub total: usize,
    pub partial: Value,
    pub activity: Value,
    pub activity_changed: bool,
}

pub(super) fn validate_message_query(query: &MessageQuery) -> Result<(), SessionError> {
    if !["", "0", "1"].contains(&query.append.as_str())
        || !["", "0", "1"].contains(&query.window.as_str())
    {
        return Err(SessionError::new(400, "append 和 window 只接受 0 或 1"));
    }
    Ok(())
}

pub(super) fn select_batch<'a>(
    snapshot: &'a ViewSnapshot,
    query: &MessageQuery,
    pages: Option<&PageStore>,
) -> Result<Selection<'a>, SessionError> {
    let view = &snapshot.view;
    let parsed = &view.parsed;
    let start = usize::try_from(query.start).unwrap_or(usize::MAX);
    let valid = snapshot.valid_checkpoint(query);
    let reset = !valid;
    let begin = if reset { 0 } else { start };
    let append_reset = reset && query.append == "1";
    let (selected, total, activity, partial) = if append_reset {
        (Vec::new(), 0, None, Value::Null)
    } else if reset {
        let count = view.message_count();
        let (head, tail, partial) = if query.window == "1"
            && let Some(pages) = pages
        {
            pages::window(snapshot, pages)?
        } else if query.window == "1" && count > 600 {
            (
                100,
                count - 500,
                json!({"head": 100, "tail": 500, "omitted": count - 600}),
            )
        } else {
            (count, count, Value::Null)
        };
        let selected = (0..head)
            .chain(tail..count)
            .map(|index| view.selected_at(index))
            .collect();
        let activity = parsed
            .encoded
            .last_status()
            .map(|index| &parsed.events[index])
            .or_else(|| {
                view.inherited_encoded
                    .last_status()
                    .map(|index| &view.inherited[index])
            });
        let total = parsed.encoded.counted() + view.inherited_encoded.counted();
        (selected, total, activity, partial)
    } else {
        let end = begin as u64;
        let encoded = &parsed.encoded;
        let inherited = view.inherited_encoded.message_count();
        let (selected, activity) = if encoded.ordered() {
            let selected = (encoded.message_count_through(end)..encoded.message_count())
                .map(|index| view.selected_at(view.position_with_rename(inherited + index)))
                .collect::<Vec<_>>();
            let activity = encoded
                .last_status()
                .map(|index| &parsed.events[index])
                .filter(|event| event.end > end);
            (selected, activity)
        } else {
            let selected = (0..encoded.message_count())
                .map(|index| view.selected_at(view.position_with_rename(inherited + index)))
                .filter(|item| item.event.end > end)
                .collect::<Vec<_>>();
            let activity = parsed
                .events
                .iter()
                .rev()
                .find(|event| event.end > end && event.message["role"] == "status");
            (selected, activity)
        };
        let total = selected
            .iter()
            .filter(|item| item.event.message["counted"] != false)
            .count();
        (selected, total, activity, Value::Null)
    };
    let activity_changed = activity.is_some();
    let activity = activity.map_or(Value::Null, |event| (*event.message).clone());
    Ok(Selection {
        selected,
        reset,
        start: if append_reset {
            parsed.committed
        } else {
            begin
        },
        total,
        partial,
        activity,
        activity_changed,
    })
}

/// The per-request fields before `messages` (`meta` … `anchor`), the gap split
/// point for `presentation`, and the fields after `presentation`
/// (`message_total` … `activity`).
pub(super) fn batch_fields_without_presentation(
    snapshot: &ViewSnapshot,
    selection: &Selection<'_>,
) -> (Value, Option<usize>, Value) {
    let view = &snapshot.view;
    let parsed = &view.parsed;
    let current_anchor = &snapshot.anchor;
    let mut meta = view.meta.clone();
    meta["cursor"] = json!({"end": parsed.committed,
        "head": parsed.head(parsed.committed), "anchor": current_anchor});
    let head = json!({
        "meta": meta,
        "version": snapshot.version(),
        "reset": selection.reset, "start": selection.start,
        "end": parsed.committed, "anchor": current_anchor,
    });
    let split = selection.partial["head"].as_u64().map(|n| n as usize);
    let tail = json!({
        "message_total": selection.total, "partial": selection.partial,
        "activity_changed": selection.activity_changed, "activity": selection.activity,
    });
    (head, split, tail)
}
