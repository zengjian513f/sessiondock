//! Oh My Pi (`omp`) native JSONL session row summary.
use std::path::Path;

use serde_json::Value;

use super::{
    AgentMeta, CLAUDE_HEAD_LINES, Input, Records, RowSummary, clip, flatten_text, native_identity,
    record_time_bounds, skipped_warnings, title_from_text,
};

/// Extract the UUID suffix from `<timestamp>_<uuid>.jsonl` when present.
pub(crate) fn stem_sid(path: &Path) -> String {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    if let Some((_, suffix)) = stem.rsplit_once('_')
        && !suffix.is_empty()
    {
        return suffix.to_owned();
    }
    stem.to_owned()
}

pub(in crate::sessions) fn model_label(record: &Value) -> Option<String> {
    match record["type"].as_str()? {
        "model_change" => record["model"]
            .as_str()
            .filter(|m| !m.is_empty())
            .map(str::to_owned),
        "session_init" => record["resolvedModel"]
            .as_str()
            .filter(|m| !m.is_empty())
            .map(str::to_owned),
        "message" if record["message"]["role"] == "assistant" => {
            let model = record["message"]["model"]
                .as_str()
                .filter(|m| !m.is_empty())?;
            let provider = record["message"]["provider"]
                .as_str()
                .filter(|p| !p.is_empty());
            Some(match provider {
                Some(p) if !model.starts_with(&format!("{p}/")) => format!("{p}/{model}"),
                _ => model.to_owned(),
            })
        }
        _ => None,
    }
}

fn record_title(record: &Value) -> Option<String> {
    record["title"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
}

pub(in crate::sessions) fn explicit_title<'a>(
    records: impl DoubleEndedIterator<Item = &'a Value> + Clone,
) -> Option<String> {
    records
        .clone()
        .rev()
        .find(|v| v["type"] == "title_change")
        .and_then(record_title)
        .or_else(|| {
            records
                .into_iter()
                .find(|v| v["type"] == "title")
                .and_then(record_title)
        })
}

pub(in crate::sessions) fn first_user_title<'a>(
    records: impl Iterator<Item = &'a Value>,
) -> Option<String> {
    for v in records {
        if v["type"] == "message"
            && v["message"]["role"] == "user"
            && let Ok(text) = flatten_text(&v["message"]["content"])
            && !text.trim().is_empty()
        {
            let title = title_from_text(&text);
            if !title.is_empty() {
                return Some(title);
            }
        }
    }
    None
}

pub(in crate::sessions::index) fn turn_state_of(v: &Value) -> Option<&'static str> {
    if v["type"] != "message" {
        return None;
    }
    let msg = &v["message"];
    match msg["role"].as_str()? {
        "assistant" => Some(match msg["stopReason"].as_str() {
            Some("aborted") => "aborted",
            Some("error") => "failed",
            Some("toolUse") => "working",
            Some("stop" | "length") => "idle",
            _ if msg["errorMessage"]
                .as_str()
                .is_some_and(|e| !e.trim().is_empty()) =>
            {
                "failed"
            }
            _ => "idle",
        }),
        "user" | "toolResult" => Some("working"),
        _ => None,
    }
}

fn turn_state(records: &Records) -> Option<&'static str> {
    records.all().rev().find_map(|record| turn_state_of(&record.value))
}

pub(super) fn summarize(input: &Input<'_>) -> RowSummary {
    let Some(data) = &input.data else {
        return RowSummary::unreadable(&stem_sid(input.path), None);
    };
    let records = Records::parse(data, CLAUDE_HEAD_LINES);
    let session = records
        .all()
        .find(|record| record.value["type"] == "session")
        .map(|record| &*record.value);
    let sid = session
        .and_then(|s| s["id"].as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| stem_sid(input.path));
    let cwd = session
        .and_then(|s| s["cwd"].as_str())
        .filter(|c| !c.is_empty())
        .unwrap_or("(未知)")
        .to_owned();

    let values = records.all().map(|r| &*r.value);
    let init_task = values
        .clone()
        .find(|v| v["type"] == "session_init")
        .and_then(|v| v["task"].as_str())
        .filter(|t| !t.trim().is_empty())
        .map(title_from_text)
        .filter(|t| !t.is_empty());

    let title = explicit_title(values.clone())
        .or_else(|| first_user_title(values))
        .or(init_task)
        .unwrap_or_else(|| {
            if let Some(agent_id) = input.agent_id {
                agent_id.to_owned()
            } else {
                "新建 OMP 会话".to_owned()
            }
        });

    let model = records
        .all()
        .rev()
        .find_map(|r| model_label(&r.value))
        .map_or(Value::Null, Value::String);

    let (created, updated) = record_time_bounds(&records, data.stamp.mtime_ns);

    let (native_id, declared_ids) = native_identity(
        records
            .all()
            .filter(|r| r.value["type"] == "session")
            .filter_map(|r| r.value.get("id")),
    );

    let parent_session = session.and_then(|s| {
        s["parentSession"]
            .as_str()
            .filter(|p| !p.is_empty())
            .or_else(|| s["continuationOf"].as_str().filter(|p| !p.is_empty()))
    });
    let parent_sid = parent_session.map(|p| stem_sid(Path::new(p)));
    let is_subagent = input.agent_id.is_some()
        || session
            .and_then(|s| s["forkTrigger"].as_str())
            .is_some_and(|t| matches!(t, "subagent" | "task"));

    let agent = if is_subagent {
        let agent_id = input
            .agent_id
            .map(str::to_owned)
            .unwrap_or_else(|| sid.clone());
        let kind = records
            .all()
            .find(|r| r.value["type"] == "session_init")
            .and_then(|r| r.value["agent"].as_str())
            .filter(|k| !k.is_empty())
            .unwrap_or("subagent")
            .to_owned();
        let open_turn = matches!(turn_state(&records), Some("working"));
        Some(AgentMeta {
            id: agent_id,
            parent_sid: parent_sid.clone(),
            title: clip(&title, 110),
            kind,
            open_turn,
            turn_at: None,
        })
    } else {
        None
    };

    let mut row = RowSummary::base(
        sid,
        clip(&title, 110),
        cwd,
        created,
        updated,
        Some(data),
        None,
    );
    if !is_subagent {
        row.forked_from_id = parent_sid;
        row.turn = turn_state(&records);
    }
    row.model = model;
    row.agent = agent;
    row.native_id = native_id;
    row.declared_ids = declared_ids;
    row.warnings = skipped_warnings("omp", &records);
    row
}
