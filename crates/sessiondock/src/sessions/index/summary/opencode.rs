//! OpenCode row summary from the SessionDock mirror (`sessions::opencode`):
//! the session row in `summary.json`, plus the message file's stamp. Head
//! records only supply a title for a session OpenCode has not titled yet.

use super::{
    CLAUDE_HEAD_LINES, Input, Records, RowSummary, clip, declared_single_id, decode_sidecar_json,
    fallback_iso, norm_ts, skipped_warnings, text_if_truthy,
};

pub const UNTITLED: &str = "OpenCode 会话";

pub(super) fn summarize(input: &Input<'_>) -> RowSummary {
    let directory = input
        .path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (info, summary_stamp, hard_error) = decode_sidecar_json(
        &input.sidecar,
        "OpenCode summary.json 暂时不可读取",
        "OpenCode summary.json 不是完整有效的 JSON",
        |value| {
            (value["format"] == crate::sessions::opencode::FORMAT)
                .then_some(())
                .ok_or_else(|| "OpenCode summary.json 格式未知".to_owned())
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
                .find(|record| record.value["type"] == "user")
                .and_then(|record| text_if_truthy(&record.value["data"]["text"]))
        })
        .unwrap_or_else(|| UNTITLED.to_owned());
    let fallback = fallback_iso(input.data.as_ref(), summary_stamp);
    let created = norm_ts(&session["time_created"]).unwrap_or_else(|| fallback.clone());
    let updated = norm_ts(&session["time_updated"]).unwrap_or(fallback);
    let warnings = if hard_error.is_some() {
        Vec::new()
    } else {
        skipped_warnings("opencode", &records)
    };
    let (native_id, declared_ids) = declared_single_id(hard_error.is_none(), session.get("id"));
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
    row.native_id = native_id;
    row.declared_ids = declared_ids;
    row.unsupported = hard_error;
    row.warnings = warnings;
    row
}
