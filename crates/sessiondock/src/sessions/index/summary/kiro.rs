//! Summaries of SessionDock's own Kiro cache; native files are never parsed.
use super::{
    AgentMeta, CLAUDE_HEAD_LINES, Input, Records, RowSummary, SidecarBytes, clip, iso_seconds,
    native_identity, norm_ts, skipped_warnings,
};
use serde_json::Value;
pub(super) fn summarize(input: &Input<'_>) -> RowSummary {
    let (summary, stamp) = match &input.sidecar {
        Some(SidecarBytes::Bytes { bytes, stamp }) => {
            (serde_json::from_slice::<Value>(bytes).ok(), Some(*stamp))
        }
        _ => (None, None),
    };
    let valid = summary
        .as_ref()
        .is_some_and(|value| value["format"] == crate::sessions::kiro::FORMAT);
    let info = summary.unwrap_or(Value::Null);
    let session = &info["session"];
    let sid = session["id"].as_str().unwrap_or_default().to_owned();
    let fallback = iso_seconds(stamp.map_or(0, |stamp| stamp.mtime_ns));
    let created = norm_ts(&session["created"]).unwrap_or(fallback);
    let updated = norm_ts(&session["updated"]).unwrap_or_else(|| created.clone());
    let (native_id, declared_ids) = if valid {
        native_identity(session.get("id").into_iter())
    } else {
        native_identity(std::iter::empty::<&Value>())
    };
    let title = session["title"]
        .as_str()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .unwrap_or("新建 Kiro 会话");
    let records = match &input.data {
        Some(data) => Records::parse(data, CLAUDE_HEAD_LINES),
        None => Records::empty(),
    };
    let mut row = RowSummary::base(
        sid,
        clip(title, 110),
        session["cwd"].as_str().unwrap_or_default().to_owned(),
        created,
        updated,
        input.data.as_ref(),
        stamp,
    );
    row.forked_from_id = info["native"]["forked_from_id"].as_str().map(str::to_owned);
    row.model = session["model"].clone();
    row.agent = info["agent"]["id"].as_str().map(|id| AgentMeta {
        id: id.to_owned(),
        parent_sid: info["agent"]["parent_sid"].as_str().map(str::to_owned),
        title: info["agent"]["title"].as_str().unwrap_or("").to_owned(),
        kind: info["agent"]["type"]
            .as_str()
            .unwrap_or("subagent")
            .to_owned(),
        open_turn: matches!(
            info["agent"]["status"].as_str(),
            Some("pending" | "in_progress")
        ),
        turn_at: None,
    });
    row.native_id = native_id;
    row.declared_ids = declared_ids;
    row.unsupported = (!valid).then(|| "Kiro 私有投影格式不可读取".into());
    if valid {
        row.warnings = skipped_warnings("kiro", &records);
    }
    row.turn = match info["native_status"].as_str() {
        Some("in_progress") => Some("working"),
        Some("idle" | "completed") => Some("idle"),
        Some("failed") => Some("failed"),
        _ => None,
    };
    row
}
