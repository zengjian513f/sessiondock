//! Agy's complete, system-generated transcript (not the truncated transcript).
use std::sync::Arc;

use serde_json::{Value, json};

use super::{ParseOptions, Parser, Skipped, clip, envelopes, normalized, string, tools};
use crate::sessions::{Event, agy::system_message};

/// Resume only the forward Agy reducer, never retain native records here.
/// Media-bearing prefixes and structural sidecars cannot resume this reducer.
/// Summary metadata (including transcript availability) is derived afresh.
pub(in crate::sessions) struct AppendProjection {
    records: usize,
    turn: String,
    skipped: Skipped,
}

impl AppendProjection {
    pub(in crate::sessions) fn retained_weight(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.turn.capacity())
            .saturating_add(
                self.skipped
                    .kinds
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(String, usize)>()),
            )
            .saturating_add(
                self.skipped
                    .kinds
                    .iter()
                    .map(|(kind, _)| kind.capacity())
                    .sum::<usize>(),
            )
            .saturating_add(
                self.skipped
                    .notes
                    .capacity()
                    .saturating_mul(std::mem::size_of::<String>()),
            )
            .saturating_add(
                self.skipped
                    .notes
                    .iter()
                    .map(String::capacity)
                    .sum::<usize>(),
            )
    }
}

/// Supplied only after RecordCache has reused and verified the exact published
/// committed prefix, with matching file identity, summary stamp and options.
pub(in crate::sessions) struct ProjectionPrefix<'a> {
    pub state: &'a AppendProjection,
    pub events: &'a [Event],
    pub committed: u64,
}

pub(in crate::sessions) fn parse_append(
    records: &[(Value, u64)],
    summary: Option<&Value>,
    fallback: &str,
    options: ParseOptions<'_>,
    prefix: Option<ProjectionPrefix<'_>>,
) -> (Value, Vec<Event>, Option<String>, Option<AppendProjection>) {
    let mut meta = metadata(summary.unwrap_or(&Value::Null), records, fallback);
    // The validated record ends are monotone, including across skipped lines.
    // Do not walk the old ASTs to find the first new record.
    let prefix = (!options.unretained)
        .then_some(prefix)
        .flatten()
        .filter(|prefix| {
            records.partition_point(|(_, end)| *end <= prefix.committed) == prefix.state.records
        });
    let start = prefix.as_ref().map_or(0, |prefix| prefix.state.records);
    let mut parser = match prefix {
        Some(prefix) => Parser {
            events: prefix.events.to_vec(),
            turn: prefix.state.turn.clone(),
            skipped: prefix.state.skipped.clone(),
            unretained: options.unretained,
            source: "agy".to_owned(),
            ..Default::default()
        },
        None => Parser {
            unretained: options.unretained,
            source: "agy".to_owned(),
            ..Default::default()
        },
    };
    let mut media_free = true;
    for (record, end) in &records[start..] {
        // Even ignored/invalid URI media stays on the complete projection path:
        // do not carry a possibly omitted descriptor into a later append.
        media_free &= !record["media"]
            .as_array()
            .is_some_and(|media| !media.is_empty());
        if let Err(reason) = parser.agy(record, *end, summary) {
            // A suffix error invalidates the whole projection, including its
            // otherwise valid prefix. Never publish a partial successful view.
            return (meta, Vec::new(), Some(reason), None);
        }
    }
    let state = (!options.unretained && media_free).then(|| AppendProjection {
        records: records.len(),
        turn: parser.turn,
        // Record-only notes: never keep an old summary availability warning.
        skipped: parser.skipped.clone(),
    });
    parser.skipped.invalid_lines(options.invalid_lines);
    if let Some(warning) = summary
        .and_then(|summary| crate::sessions::agy::transcript_warning(summary, !records.is_empty()))
    {
        parser.skipped.warn(warning.to_owned());
    }
    meta["migration_warnings"] = json!(parser.skipped.warnings());
    (meta, parser.events, None, state)
}

pub(super) fn metadata(summary: &Value, records: &[(Value, u64)], fallback: &str) -> Value {
    let session = &summary["session"];
    let title = session["title"]
        .as_str()
        .filter(|v| !v.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| {
            records
                .iter()
                .find(|(v, _)| v["type"] == "USER_INPUT")
                .and_then(|(v, _)| v["content"].as_str())
                .map(crate::sessions::agy::user_text)
        })
        .unwrap_or_else(|| crate::sessions::index::summary::agy::UNTITLED.to_owned());
    let stamp = |v: &Value| match normalized(v) {
        Value::Null => json!(fallback),
        v => v,
    };
    let updated = match (
        normalized(&session["time_updated"]).as_str().map(str::to_owned),
        normalized(&session["transcript_updated"])
            .as_str()
            .map(str::to_owned),
    ) {
        (Some(a), Some(b)) => json!(a.max(b)),
        (Some(a), None) | (None, Some(a)) => json!(a),
        (None, None) => json!(fallback),
    };
    json!({"sid": session["id"], "title": clip(&title), "cwd": session["directory"],
        "created": stamp(&session["time_created"]), "updated": updated,
        "model": session["model"]["id"], "branch": session["agent"],
        "background_logs": session["background_logs"],
        "_is_subagent": session["parent_id"].as_str().is_some_and(|id| !id.trim().is_empty())})
}

/// Presentation only: retain the entire native call in text and never infer
/// call IDs or execute/read any of these arguments.
fn tool_fields(call: &Value) -> Value {
    let name = call["name"].as_str().unwrap_or("Agy 工具调用");
    let args = &call["args"];
    let (kind, input) = match name {
        "run_command" => ("exec_command", json!({"cmd":args["CommandLine"]})),
        "view_file" => {
            let length = args["EndLine"].as_i64().and_then(|end| {
                end.checked_sub(args["StartLine"].as_i64()?)?
                    .checked_add(1)
                    .filter(|length| *length > 0)
            });
            (
                "Read",
                json!({"file_path":args["AbsolutePath"],
                "offset":args["StartLine"], "limit":length}),
            )
        }
        "search_web" => ("WebSearch", json!({"query":args["query"]})),
        "read_url_content" => ("WebFetch", json!({"url":args["Url"]})),
        "replace_file_content" => (
            "Edit",
            json!({
                "file_path":args["TargetFile"], "old_string":args["TargetContent"],
                "new_string":args["ReplacementContent"],
            }),
        ),
        "multi_replace_file_content" => {
            let edits = args["ReplacementChunks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|chunk| {
                    chunk["TargetContent"].is_string() && chunk["ReplacementContent"].is_string()
                })
                .map(|chunk| {
                    json!({
                        "old_string": chunk["TargetContent"],
                        "new_string": chunk["ReplacementContent"],
                    })
                })
                .collect::<Vec<_>>();
            (
                "MultiEdit",
                json!({"file_path": args["TargetFile"], "edits": edits}),
            )
        }
        "write_to_file" => (
            "Write",
            json!({"file_path":args["TargetFile"],
            "content":args["CodeContent"]}),
        ),
        _ => (name, args.clone()),
    };
    let native_summary = || {
        args["toolSummary"]
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .map(clip)
    };
    let summary = if matches!(
        name,
        "replace_file_content" | "multi_replace_file_content" | "write_to_file"
    ) {
        let verb = if name == "write_to_file" {
            "写入"
        } else {
            "修改"
        };
        args["TargetFile"]
            .as_str()
            .filter(|path| !path.is_empty())
            .map(|path| clip(&format!("{verb} {path}")))
            .or_else(native_summary)
    } else if matches!(
        name,
        "run_command" | "view_file" | "search_web" | "read_url_content"
    ) {
        tools::summary(kind, &input).or_else(native_summary)
    } else {
        native_summary().or_else(|| tools::summary(kind, &input))
    };
    let mut fields = json!({"native_type":"PLANNER_RESPONSE", "name":name,
        "summary":summary,"changes":null});
    if let Some(id) = call["sessiondock_call_id"].as_str() {
        fields["call_id"] = id.into();
    }
    // Only observed replacement/write fields establish a diff. Missing
    // fields and unknown tools stay raw calls; writes never infer old content.
    if args["TargetFile"].is_string()
        && ((name == "replace_file_content"
            && args["TargetContent"].is_string()
            && args["ReplacementContent"].is_string())
            || (name == "multi_replace_file_content"
                && input["edits"]
                    .as_array()
                    .is_some_and(|edits| !edits.is_empty()))
            || (name == "write_to_file" && args["CodeContent"].is_string()))
    {
        match tools::changes(kind, &input) {
            Ok(changes) if !changes.is_empty() => fields["changes"] = json!(changes),
            Ok(_) => {}
            Err(reason) => fields["changes_unavailable_reason"] = json!(reason),
        }
    }
    fields
}

/// Only Agy's native command header establishes the exit code. The same
/// sentence inside Output, a file, or a checkpoint is ordinary text.
fn command_exit_code(content: &str) -> Option<i64> {
    let mut lines = content.lines();
    for label in ["Created At: ", "Completed At: "] {
        chrono::DateTime::parse_from_rfc3339(lines.next()?.strip_prefix(label)?).ok()?;
    }
    if !lines.next()?.is_empty() {
        return None;
    }
    lines
        .next()?
        .strip_prefix("The command exited with code ")?
        .strip_suffix('.')?
        .parse()
        .ok()
}

impl Parser<'_> {
    pub(super) fn agy(
        &mut self,
        record: &Value,
        end: u64,
        summary: Option<&Value>,
    ) -> Result<(), String> {
        let first_event = self.events.len();
        let ts = normalized(&record["created_at"]);
        // The native format references media files by URI; it never embeds
        // image bytes. Keep normal selected-view file grants and validation.
        let mut media = Vec::new();
        let mut files = Vec::new();
        for item in record["media"].as_array().into_iter().flatten() {
            if item["mime_type"]
                .as_str()
                .is_some_and(|mime| mime.starts_with("image/"))
            {
                if let Some(uri) = item["uri"].as_str()
                    && let Some(image) = crate::media::NativeImage::from_block(
                        &json!({"type":"image_url","image_url":{"url":uri}}),
                    )
                {
                    media.push(image);
                }
            } else if let Some(uri) = item["uri"].as_str().filter(|uri| !uri.trim().is_empty()) {
                files.push(json!({"ref":uri,"mime":item["mime_type"]}));
            } else {
                self.skipped
                    .note("Agy 媒体类型", item["mime_type"].as_str().unwrap_or(""));
            }
        }
        match record["type"].as_str().unwrap_or("") {
            "USER_INPUT" => {
                self.turn = format!("step:{}", record["step_index"]);
                let content = string(&record["content"]);
                let (text, tail) =
                    crate::sessions::agy::user_envelope(&content).unwrap_or((&content, ""));
                let parts = envelopes::fields(tail);
                let metadata: Vec<_> = parts
                    .iter()
                    .flatten()
                    .filter(|(tag, _)| *tag == "ADDITIONAL_METADATA")
                    .map(|(tag, body)| json!({"tag":tag,"text":body.trim()}))
                    .collect();
                if !text.trim().is_empty() || !media.is_empty() || !files.is_empty() {
                    self.emit_media(
                        end,
                        "user",
                        super::image_content::placeholder(text.to_owned(), &media),
                        &ts,
                        json!({"native_type":"USER_INPUT", "native_metadata":metadata,"native_files":files}),
                        media,
                    )?;
                }
                if let Some(parts) = parts {
                    for (tag, body) in parts {
                        if tag != "ADDITIONAL_METADATA" && !body.trim().is_empty() {
                            self.emit(
                                end,
                                "system",
                                body.trim(),
                                &ts,
                                json!({"native_type":tag,"counted":false}),
                            );
                        }
                    }
                } else if !tail.trim().is_empty() {
                    self.emit(
                        end,
                        "system",
                        tail.trim(),
                        &ts,
                        json!({"native_type":"AGY_USER_METADATA","counted":false}),
                    );
                }
            }
            "SYSTEM_MESSAGE" => {
                let (text, mut extra) = system_message(&string(&record["content"]));
                extra["native_files"] = json!(files);
                if !text.trim().is_empty() || !media.is_empty() || !files.is_empty() {
                    self.emit_media(
                        end,
                        "system",
                        super::image_content::placeholder(text, &media),
                        &ts,
                        extra,
                        media,
                    )?;
                }
            }
            "PLANNER_RESPONSE" => {
                let calls = record["tool_calls"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let thinking = string(&record["thinking"]);
                if !thinking.trim().is_empty() {
                    self.emit(
                        end,
                        "thinking",
                        thinking,
                        &ts,
                        json!({"native_type":"PLANNER_RESPONSE"}),
                    );
                }
                let text = string(&record["content"]);
                if !text.trim().is_empty() || !media.is_empty() || !files.is_empty() {
                    self.emit_media(
                        end,
                        "assistant",
                        super::image_content::placeholder(text, &media),
                        &ts,
                        json!({"native_type":"PLANNER_RESPONSE", "native_files":files,"phase":if calls.is_empty() && record["status"] == "DONE" { "final" } else { "progress" }}),
                        media,
                    )?;
                }
                if self.unretained {
                    for _ in calls {
                        self.emit(end, "tool", String::new(), &ts, Value::Null);
                    }
                } else {
                    for call in calls {
                        let fields = tool_fields(call);
                        let mut raw = call.clone();
                        if let Some(raw) = raw.as_object_mut() {
                            raw.remove("sessiondock_call_id");
                        }
                        self.emit(end, "tool", string(&raw), &ts, fields);
                    }
                }
            }
            "CHECKPOINT" => {
                if self.unretained {
                    if !record["content"].is_null() && record["content"].as_str() != Some("") {
                        self.emit(end, "event", String::new(), &ts, Value::Null);
                    }
                } else {
                    let content = string(&record["content"]);
                    if !content.is_empty() {
                        self.emit(
                            end,
                            "event",
                            "已压缩",
                            &ts,
                            json!({
                                "native_type":"CHECKPOINT", "counted":false, "event_kind":"compact",
                                "details":content,
                            }),
                        );
                    }
                }
            }
            "ERROR_MESSAGE" => {
                let text = record["content"]
                    .as_str()
                    .filter(|text| !text.trim().is_empty())
                    .or(record["error"].as_str())
                    .unwrap_or("");
                if !text.is_empty() || !media.is_empty() || !files.is_empty() {
                    self.emit_media(
                        end,
                        "assistant",
                        super::image_content::placeholder(text.to_owned(), &media),
                        &ts,
                        json!({"native_type":"ERROR_MESSAGE", "phase":"progress","error":true,"native_files":files}),
                        media,
                    )?;
                }
            }
            other => {
                if self.unretained {
                    let has_content = match &record["content"] {
                        Value::Null => false,
                        Value::String(s) => !s.is_empty(),
                        _ => true,
                    } || record["error"].as_str().is_some_and(|s| !s.is_empty())
                        || !media.is_empty()
                        || !files.is_empty()
                        || summary
                            .and_then(|meta| crate::sessions::agy::record_command_log(record, meta))
                            .is_some();
                    if has_content {
                        self.emit(end, "tool_result", String::new(), &ts, Value::Null);
                    } else {
                        self.skipped.note("Agy 记录类型", other);
                    }
                } else {
                    if let Some(log) = summary
                        .and_then(|meta| crate::sessions::agy::record_command_log(record, meta))
                    {
                        files.push(log);
                    }
                    let mut content = string(&record["content"]);
                    if content.trim().is_empty()
                        && let Some(error) = record["error"].as_str()
                    {
                        content = error.to_owned();
                    }
                    if !content.is_empty() || !media.is_empty() || !files.is_empty() {
                        // Generic/unknown steps publish their own content. The
                        // transcript has no documented cross-step call ID, so do
                        // not attach a result to an unrelated call by position.
                        let exit_code = (other == "GENERIC")
                            .then(|| command_exit_code(&content))
                            .flatten();
                        let content = super::image_content::placeholder(content, &media);
                        self.emit_media(end, "tool_result", content, &ts,
                            json!({"native_type":other,"native_files":files,"name":if other == "GENERIC" { "工具结果" } else { other },
                                "call_id":record["sessiondock_call_id"],
                                "exit_code":exit_code,
                                "error":exit_code.is_some_and(|code| code != 0) || record["status"]=="ERROR" || record["error"].as_str().is_some_and(|error| !error.trim().is_empty())}), media)?;
                    } else {
                        self.skipped.note("Agy 记录类型", other);
                    }
                }
            }
        }
        // A turn ID identifies its USER_INPUT, not the individual native step.
        // Keep the step on every projection (including tool calls and metadata)
        // so SDK replay can join the persisted transcript without replacing it.
        if !self.unretained
            && let Some(index) = record["step_index"].as_u64()
        {
            for event in &mut self.events[first_event..] {
                if event
                    .message
                    .get("native_step_index")
                    .and_then(Value::as_u64)
                    != Some(index)
                    || event.message.get("native_step_status") != Some(&record["status"])
                {
                    let msg = Arc::make_mut(&mut event.message);
                    msg["native_step_index"] = json!(index);
                    msg["native_step_status"] = record["status"].clone();
                }
            }
        }
        Ok(())
    }
}
