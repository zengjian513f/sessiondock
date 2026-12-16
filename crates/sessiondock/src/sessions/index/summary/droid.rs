//! Factory Droid native transcript row summary.
use serde_json::Value;

use super::{
    AgentMeta, CLAUDE_HEAD_LINES, Input, Records, RowSummary, clip, native_identity,
    record_time_bounds,
};

pub(super) fn summarize(input: &Input<'_>) -> RowSummary {
    let Some(data) = &input.data else {
        let stem = input
            .path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        return RowSummary::unreadable(&stem, None);
    };
    let records = Records::parse(data, CLAUDE_HEAD_LINES);
    let head = records
        .all()
        .find(|record| record.value["type"] == "session_start")
        .map(|record| &*record.value);
    let sid = head
        .and_then(|head| head["id"].as_str().or_else(|| head["sessionId"].as_str()))
        .or_else(|| input.path.file_stem().and_then(|s| s.to_str()))
        .unwrap_or("")
        .to_owned();
    let cwd = head
        .and_then(|head| head["cwd"].as_str())
        .map(str::trim)
        .filter(|cwd| !cwd.is_empty())
        .unwrap_or("(未知)")
        .to_owned();
    let title = head
        .and_then(|head| head["title"].as_str())
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .unwrap_or("新建 Droid 会话")
        .to_owned();
    let model = records
        .all()
        .rev()
        .find_map(|record| {
            let candidate = &record.value["message"]["modelId"];
            crate::sessions::providers::valid_native_model(candidate).then(|| candidate.clone())
        })
        .unwrap_or(Value::Null);
    let (created, updated) = record_time_bounds(&records, data.stamp.mtime_ns);
    let (native_id, declared_ids) = native_identity(
        records
            .all()
            .filter(|r| r.value["type"] == "session_start")
            .filter_map(|r| r.value.get("id").or_else(|| r.value.get("sessionId"))),
    );
    // Native calling metadata identifies a delegated child. `parent` instead
    // identifies a fork, which remains an independently listed conversation.
    let agent = head
        .and_then(|head| head["callingSessionId"].as_str())
        .filter(|parent| !parent.is_empty())
        .map(|parent| AgentMeta {
            id: sid.clone(),
            parent_sid: Some(parent.to_owned()),
            title: title.clone(),
            kind: "subagent".to_owned(),
            // A child relationship is not evidence that its process is active.
            open_turn: false,
            turn_at: None,
        });
    let mut row = RowSummary::base(
        sid,
        clip(&title, 110),
        cwd,
        created,
        updated,
        Some(data),
        None,
    );
    row.forked_from_id = head
        .and_then(|head| head["parent"].as_str())
        .filter(|parent| !parent.is_empty())
        .map(str::to_owned);
    row.model = model;
    row.agent = agent;
    row.native_id = native_id;
    row.declared_ids = declared_ids;
    row
}
