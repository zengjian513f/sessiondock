//! Grok row summary: `GrokAdapter.session_meta` from `summary.json` plus the
//! chat file's stamp. The chat head/tail is only inspected for corrupt lines
//! and unknown record kinds (today's row warnings); no row field comes from it.

use std::path::Path;

use serde_json::Value;

use super::{
    CLAUDE_HEAD_LINES, GrokMeta, Input, Records, RowSummary, clip, declared_single_id,
    decode_sidecar_json, fallback_iso, flatten_text, norm_ts, skipped_warnings, text_if_truthy,
    truthy, unquote,
};

pub(super) fn summarize(input: &Input<'_>) -> RowSummary {
    let path = input.path;
    let directory = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let project = path
        .parent()
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (info, summary_stamp, mut hard_error) = decode_sidecar_json(
        &input.sidecar,
        "Grok summary.json 暂时不可读取",
        "Grok summary.json 不是完整有效的 JSON",
        crate::sessions::providers::validate_grok_summary,
    );
    let base = if info["info"].is_object() {
        &info["info"]
    } else {
        &Value::Null
    };
    let sid = text_if_truthy(&base["id"]).unwrap_or(directory);
    let title = text_if_truthy(&info["generated_title"])
        .or_else(|| text_if_truthy(&info["session_summary"]))
        .unwrap_or_else(|| crate::sessions::providers::grok_untitled_title().to_owned());
    let unified = info["format"] == crate::sessions::grok_unified::FORMAT;
    let cwd = text_if_truthy(&base["cwd"]).unwrap_or_else(|| {
        if unified {
            String::new()
        } else {
            unquote(&project)
        }
    });
    // Chat mtime, or the summary's when the chat does not exist yet.
    let fallback = fallback_iso(input.data.as_ref(), summary_stamp);
    let created = norm_ts(&info["created_at"]).unwrap_or_else(|| fallback.clone());
    let selected = if truthy(&info["last_active_at"]) {
        &info["last_active_at"]
    } else {
        &info["updated_at"]
    };
    let updated = norm_ts(selected).unwrap_or(fallback);
    let records = match &input.data {
        Some(data) => Records::parse(data, CLAUDE_HEAD_LINES),
        None => Records::empty(),
    };
    if hard_error.is_none() {
        for record in records.all() {
            let value = &record.value;
            if matches!(
                value["type"].as_str(),
                Some("user" | "assistant" | "system")
            ) && let Err(reason) = flatten_text(&value["content"])
            {
                hard_error = Some(reason);
                break;
            }
        }
    }
    let warnings = if hard_error.is_some() {
        Vec::new()
    } else {
        skipped_warnings("grok", &records)
    };
    // The session directory's `summary.json` declares its own id
    // (`info.id`, the value Grok's `--session-id`/`--resume` name), so a
    // Grok main session has a native scope for binding, stop and takeover.
    // A summary that failed validation declares nothing.
    let (native_id, declared_ids) = declared_single_id(hard_error.is_none(), base.get("id"));
    let mut row = RowSummary::base(
        sid,
        clip(&title, 110),
        cwd,
        created,
        updated,
        input.data.as_ref(),
        summary_stamp,
    );
    row.model = info["current_model_id"].clone();
    row.branch = info["agent_name"].clone();
    row.grok = Some(GrokMeta {
        unified,
        chat_exists: input.data.is_some(),
    });
    row.native_id = native_id;
    row.declared_ids = declared_ids;
    row.unsupported = hard_error;
    row.warnings = warnings;
    row
}

/// Native turn activity excludes background summary/memory refreshes. Read the
/// same bounded, complete JSONL regions as other inventory summaries; absent or
/// unknown event formats retain the summary fallback.
pub(crate) fn activity_updated(data: &super::DataFile<'_>) -> Option<String> {
    let records = Records::parse(data, CLAUDE_HEAD_LINES);
    records
        .all()
        .filter(|record| {
            matches!(
                record.value["type"].as_str(),
                Some(
                    "turn_started"
                        | "turn_ended"
                        | "loop_started"
                        | "first_token"
                        | "phase_changed"
                        | "tool_started"
                        | "tool_completed"
                        | "permission_requested"
                        | "permission_resolved"
                )
            )
        })
        .filter_map(|record| norm_ts(&record.value["ts"]))
        .max()
}
