//! OpenCode row summary from the SessionDock mirror (`sessions::opencode`):
//! the session row in `summary.json`, plus the message file's stamp. Head
//! records only supply a title for a session OpenCode has not titled yet.

use super::{Input, MirrorSpec, RowSummary, summarize_mirror, text_if_truthy};

pub const UNTITLED: &str = "OpenCode 会话";

const SPEC: MirrorSpec = MirrorSpec {
    source: "opencode",
    format: crate::sessions::opencode::FORMAT,
    untitled: UNTITLED,
    missing_err: "OpenCode summary.json 暂时不可读取",
    invalid_err: "OpenCode summary.json 不是完整有效的 JSON",
    format_err: "OpenCode summary.json 格式未知",
};

pub(super) fn summarize(input: &Input<'_>) -> RowSummary {
    let (mut row, info, _) = summarize_mirror(
        input,
        &SPEC,
        |_| None,
        |records| {
            records
                .all()
                .find(|record| record.value["type"] == "user")
                .and_then(|record| text_if_truthy(&record.value["data"]["text"]))
        },
    );
    if row.cwd.is_empty()
        && let Some(worktree) = text_if_truthy(&info["project"]["worktree"])
    {
        row.cwd = worktree;
    }
    row.forked_from_id = info["session"]["fork_session_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    row.background_commands = info["background_commands"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    row.background_timers = info["background_timers"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    row
}
