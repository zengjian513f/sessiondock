//! JSONL fields consumed by index/summary, including shared provider predicates.
//! This projection is private to list summaries and `native_state`'s title and
//! deep-record fallback scans. Native history, search text and stop-evidence
//! scans keep their existing decoders. Summary sidecars also retain their existing decoder.
use serde_json::Value;

use super::scanner::{self, Projection, ScanError};
use Projection::{All, Fields};

const PAYLOAD: Projection = Fields(&[
    ("type", All),
    ("role", All),
    ("name", All),
    ("error", All),
    ("model", All),
    // Content stays complete: title envelopes classify native image shapes,
    // and flatten_text must still report malformed text/content fields.
    ("content", All),
    ("internal_chat_message_metadata_passthrough", All),
    // session_meta identity, inheritance and subagent ownership/labels.
    // source/history_base are also exposed to downstream index consumers.
    ("id", All),
    ("session_id", All),
    ("timestamp", All),
    ("cwd", All),
    ("thread_source", All),
    ("source", All),
    ("history_base", All),
    ("forked_from_id", All),
    ("parent_thread_id", All),
    ("agent_path", All),
    ("agent_nickname", All),
    ("agent_role", All),
    ("item", Fields(&[("type", All), ("kind", All), ("status", All)])),
]);

const MESSAGE: Projection = Fields(&[
    ("role", All),
    ("type", All),
    ("kind", All),
    ("name", All),
    ("error", All),
    ("content", All),
    ("model", All),
    ("modelId", All),
    ("provider", All),
    ("stop_reason", All),
    ("stopReason", All),
    ("errorMessage", All),
    ("timestamp", All),
]);

const ROOT: &[(&str, Projection)] = &[
    ("type", All),
    ("kind", All),
    ("id", All),
    ("role", All),
    ("ordinal", All),
    ("timestamp", All),
    ("ts", All),
    ("sessionId", All),
    ("cwd", All),
    ("gitBranch", All),
    ("title", All),
    ("task", All),
    ("customTitle", All),
    ("aiTitle", All),
    ("model", All),
    ("resolvedModel", All),
    ("parentSession", All),
    ("forkTrigger", All),
    ("agent", All),
    ("parent", All),
    ("callingSessionId", All),
    ("error", All),
    ("providerData", All),
    ("continuedInSessionId", All),
    ("isSidechain", All),
    ("isMeta", All),
    ("isCompactSummary", All),
    ("isApiErrorMessage", All),
    ("interruptedMessageId", All),
    ("subtype", All),
    // The shared compact predicate only tests whether this is an object.
    ("compactMetadata", Fields(&[])),
    ("message", MESSAGE),
    ("payload", PAYLOAD),
    ("attachment", Fields(&[("type", All)])),
    (
        "toolUseResult",
        Fields(&[("taskId", All), ("backgroundTaskId", All), ("task_id", All)]),
    ),
    // Grok shape validation, Claude queue notices and Agy title/skip rules.
    ("content", All),
    ("media", All),
    // OpenCode's fallback user title.
    ("data", Fields(&[("text", All)])),
];

pub(in crate::sessions) fn decode(line: &[u8]) -> Result<Value, ScanError> {
    // Keep the established serde-first path for ordinary small records. This
    // threshold only selects a decoder; larger records remain fully readable.
    if line.len() <= super::SPAN_THRESHOLD {
        return super::decode_record(line);
    }
    let value = scanner::scan_projected(line, Fields(ROOT))?;
    // session_meta uses payload truthiness to choose the first metadata.
    // An object containing only unrecognized fields is still truthy. Re-read
    // that rare shape in full rather than inventing a sentinel field or losing
    // its effect on identity selection. The scanner still checks all bytes.
    if value["type"] == "session_meta"
        && value["payload"]
            .as_object()
            .is_some_and(|payload| payload.is_empty())
    {
        return scanner::scan_projected(line, All);
    }
    Ok(value)
}
