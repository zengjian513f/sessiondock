use super::{ProcTree, process_stamp};
use serde_json::Value;
use std::path::PathBuf;

pub(super) fn session_id(tree: &ProcTree, pid: u32) -> Option<String> {
    let environment = std::fs::read(tree.root().join(pid.to_string()).join("environ")).ok()?;
    let variable = |name: &str| {
        environment.split(|byte| *byte == 0).find_map(|entry| {
            entry
                .strip_prefix(name.as_bytes())
                .filter(|value| !value.is_empty())
                .and_then(|value| std::str::from_utf8(value).ok())
        })
    };
    let directory = variable("CLAUDE_CONFIG_DIR=")
        .map(PathBuf::from)
        .or_else(|| variable("HOME=").map(|home| PathBuf::from(home).join(".claude")))?;
    let path = directory.join("sessions").join(format!("{pid}.json"));
    let record: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let (state, started) = process_stamp(tree.root(), pid)?;
    if state == 'Z'
        || record["pid"].as_u64() != Some(u64::from(pid))
        || record["procStart"].as_str()?.parse::<u64>().ok()? != started
    {
        return None;
    }
    record["sessionId"]
        .as_str()
        .filter(|sid| !sid.is_empty())
        .map(str::to_ascii_lowercase)
}
