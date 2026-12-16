//! Agy row summary from the SessionDock mirror (`sessions::agy`):
//! the session row in `summary.json`, plus the message file's stamp. Head
//! records only supply a title for a session Agy has not titled yet.

use super::{AgentMeta, Input, MirrorSpec, RowSummary, norm_ts, summarize_mirror, text_if_truthy};

pub const UNTITLED: &str = "Agy 会话";

const SPEC: MirrorSpec = MirrorSpec {
    source: "agy",
    format: crate::sessions::agy::FORMAT,
    untitled: UNTITLED,
    missing_err: "Agy summary.json 暂时不可读取",
    invalid_err: "Agy summary.json 不是完整有效的 JSON",
    format_err: "Agy summary.json 格式未知",
};

pub(super) fn summarize(input: &Input<'_>) -> RowSummary {
    let mut fallback_title = None;
    let (mut row, info, records) = summarize_mirror(
        input,
        &SPEC,
        // The native catalog can regress while its conversation still has newer steps.
        |session| norm_ts(&session["transcript_updated"]),
        |records| {
            fallback_title = records
                .all()
                .find(|record| record.value["type"] == "USER_INPUT")
                .and_then(|record| {
                    record.value["content"]
                        .as_str()
                        .map(crate::sessions::agy::user_text)
                });
            fallback_title.clone()
        },
    );
    let session = &info["session"];
    let raw_title = text_if_truthy(&session["title"])
        .filter(|t| !t.trim().is_empty())
        .or(fallback_title)
        .unwrap_or_else(|| UNTITLED.to_owned());
    if let Some(warning) =
        crate::sessions::agy::transcript_warning(&info, records.all().next().is_some())
    {
        row.warnings.push(warning.to_owned());
    }
    row.agent = text_if_truthy(&session["parent_id"]).map(|parent_sid| AgentMeta {
        id: row.sid.clone(),
        parent_sid: Some(parent_sid),
        title: text_if_truthy(&session["title"])
            .or_else(|| text_if_truthy(&session["agent"]))
            .unwrap_or(raw_title),
        kind: text_if_truthy(&session["agent"]).unwrap_or_else(|| "subagent".to_owned()),
        open_turn: session["status"] == "CASCADE_RUN_STATUS_RUNNING"
            || session["background_tasks"]
                .as_u64()
                .is_some_and(|count| count > 0),
        turn_at: None,
    });
    row.background_commands = session["background_commands"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    row.background_timers =
        serde_json::from_value::<Vec<crate::sessions::agy::BackgroundTimer>>(
            session["background_timers"].clone(),
        )
        .map(|timers| {
            timers
                .into_iter()
                .filter_map(|timer| serde_json::to_value(timer).ok())
                .collect()
        })
        .unwrap_or_default();
    row
}
