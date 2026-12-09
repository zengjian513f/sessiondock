//! Agy row summary from the SessionDock mirror (`sessions::agy`):
//! the session row in `summary.json`, plus the message file's stamp. Head
//! records only supply a title for a session Agy has not titled yet.

use super::{
    AgentMeta, CLAUDE_HEAD_LINES, Input, Records, RowSummary, clip, declared_single_id,
    decode_sidecar_json, fallback_iso, norm_ts, skipped_warnings, text_if_truthy,
};

pub const UNTITLED: &str = "Agy 会话";

pub(super) fn summarize(input: &Input<'_>) -> RowSummary {
    let directory = input
        .path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (info, summary_stamp, hard_error) = decode_sidecar_json(
        &input.sidecar,
        "Agy summary.json 暂时不可读取",
        "Agy summary.json 不是完整有效的 JSON",
        |value| {
            (value["format"] == crate::sessions::agy::FORMAT)
                .then_some(())
                .ok_or_else(|| "Agy summary.json 格式未知".to_owned())
        },
    );
    let session = &info["session"];
    let sid = text_if_truthy(&session["id"]).unwrap_or(directory);
    let records = match &input.data {
        Some(data) => Records::parse(data, CLAUDE_HEAD_LINES),
        None => Records::empty(),
    };
    let title = text_if_truthy(&session["title"])
        .or_else(|| {
            records
                .all()
                .find(|record| record.value["type"] == "USER_INPUT")
                .and_then(|record| {
                    record.value["content"]
                        .as_str()
                        .map(crate::sessions::agy::user_text)
                })
        })
        .unwrap_or_else(|| UNTITLED.to_owned());
    let fallback = fallback_iso(input.data.as_ref(), summary_stamp);
    let created = norm_ts(&session["time_created"]).unwrap_or_else(|| fallback.clone());
    // The native catalog can regress while its conversation still has newer steps.
    let updated = norm_ts(&session["time_updated"])
        .max(norm_ts(&session["transcript_updated"]))
        .unwrap_or(fallback);
    let mut warnings = if hard_error.is_some() {
        Vec::new()
    } else {
        skipped_warnings("agy", &records)
    };
    if let Some(warning) =
        crate::sessions::agy::transcript_warning(&info, records.all().next().is_some())
    {
        warnings.push(warning.to_owned());
    }
    let (native_id, declared_ids) = declared_single_id(hard_error.is_none(), session.get("id"));
    let agent = text_if_truthy(&session["parent_id"]).map(|parent_sid| AgentMeta {
        id: sid.clone(),
        parent_sid: Some(parent_sid),
        title: text_if_truthy(&session["title"])
            .or_else(|| text_if_truthy(&session["agent"]))
            .unwrap_or_else(|| title.clone()),
        kind: text_if_truthy(&session["agent"]).unwrap_or_else(|| "subagent".to_owned()),
        open_turn: session["status"] == "CASCADE_RUN_STATUS_RUNNING"
            || session["background_tasks"]
                .as_u64()
                .is_some_and(|count| count > 0),
        turn_at: None,
    });
    let mut row = RowSummary::base(
        sid,
        clip(title.trim(), 110),
        text_if_truthy(&session["directory"]).unwrap_or_default(),
        created,
        updated,
        input.data.as_ref(),
        summary_stamp,
    );
    row.model = session["model"]["id"].clone();
    row.branch = session["agent"].clone();
    row.agent = agent;
    row.native_id = native_id;
    row.declared_ids = declared_ids;
    row.unsupported = hard_error;
    row.warnings = warnings;
    row.background_commands = session["background_commands"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    row.background_timers =
        serde_json::from_value(session["background_timers"].clone()).unwrap_or_default();
    row
}
