//! Render normalized items from SessionDock's ACP and native-history projections.
use super::{Parser, image_content, normalized, string};
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn metadata(
    _path: &Path,
    summary: &Value,
    _records: &[(Value, u64)],
    fallback: &str,
) -> Value {
    let session = &summary["session"];
    let created = match normalized(&session["created"]) {
        Value::Null => json!(fallback),
        ts => ts,
    };
    let updated = match normalized(&session["updated"]) {
        Value::Null => created.clone(),
        ts => ts,
    };
    json!({"sid":session["id"],"title":session["title"],"cwd":session["cwd"],
        "forked_from_id":summary["native"]["forked_from_id"],
        "model":session["model"],"created":created,
        "subagent_status":summary["agent"]["status"],
        "updated":updated,
        "history_coverage":if summary["history_synced"] == true { "cached" } else { "not_synced" }})
}
impl Parser<'_> {
    pub(super) fn kiro(&mut self, record: &Value, end: u64) -> Result<(), String> {
        if record["format"] != crate::sessions::kiro::FORMAT {
            return Err("未知 Kiro 投影格式".into());
        }
        let item = &record["item"];
        let role = item["role"].as_str().unwrap_or("system");
        if self.unretained {
            if role != "tool" {
                self.emit(end, role, string(&item["text"]), &Value::Null, Value::Null);
            }
            return Ok(());
        }
        let ts = normalized(&item["timestamp"]);
        let mut text = string(&item["text"]);
        let mut media = Vec::new();
        if let Some(content) = item.get("content")
            && !content.is_null()
        {
            let (extracted, extracted_media) =
                image_content::parts_with_media(content, self.media.as_ref(), &mut self.skipped)?;
            media = extracted_media;
            if text.is_empty() && !extracted.is_empty() {
                text = extracted;
            }
        }
        let mut extra = item.clone();
        if let Some(object) = extra.as_object_mut() {
            object.remove("role");
            object.remove("text");
            object.remove("content");
        }
        if role == "tool" {
            let input = item
                .get("input")
                .filter(|v| !v.is_null())
                .or_else(|| item.get("tool_input"));
            if let Some(input) = input {
                text = string(input);
            }
            let result = item
                .get("result")
                .filter(|v| !v.is_null())
                .or_else(|| item.get("tool_result"))
                .filter(|v| !v.is_null());
            if let Some(result) = result {
                extra["result"] = if result["role"] == "tool_result" {
                    result.clone()
                } else {
                    json!({"role":"tool_result","text":string(result),
                        "error":item["error"] == true || item["status"] == "failed"})
                };
            }
        }
        let text = image_content::placeholder(text, &media);
        self.emit_media(end, role, text, &ts, extra, media)
    }
}
