//! Pure native-record projection. File discovery, inheritance cutoffs and
//! persistent timeline overrides are owned by the session/history layer.

mod agy;
mod claude;
pub(crate) mod codebuddy;
pub(crate) mod droid;
pub(super) mod envelopes;
mod grok;
mod image_content;
pub(crate) mod kiro;
pub(crate) mod omp;
mod opencode;
mod tools;

pub(super) use agy::{AppendProjection, ProjectionPrefix, parse_append as parse_agy_append};

use super::records::native_images::{MediaContext, Sidecar};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};

use super::Event;
pub(super) use super::text::{claude_pasted_text, is_question as question_tool};
use super::text::{
    clip_title as clip, codex_internal, first_nonempty, is_question,
    is_timeline_protocol as timeline_protocol, normalized, output_exit_code, string,
    strip_codex_abort_prefix, strip_grok_user_query, text_parts, tool_text_parts, visible_text,
};
use crate::json_compat::truthy;

pub(super) fn validate_grok_summary(summary: &Value) -> Result<(), String> {
    grok::validate(summary)
}

pub(super) fn grok_untitled_title() -> &'static str {
    grok::UNTITLED_TITLE
}

/// Everything the reference adapters skip silently, counted here and surfaced
/// as non-fatal `migration_warnings`: unknown native kinds (their `if/elif`
/// chains fall through), Codex `session_meta` after the first, complete
/// lines that are not JSON objects (`_iter_records`), and a Claude ancestor
/// walk that stops short of a root (`_active_lineage`). Hard failures
/// (scalar `content`, non-string text, invalid media, record/LF/file budgets)
/// still make the whole session `supported:false`.
#[derive(Clone, Default)]
pub(super) struct Skipped {
    /// Distinct labels in first-seen file order with their counts.
    kinds: Vec<(String, usize)>,
    /// Records/blocks of kinds beyond the listed bound.
    overflow: usize,
    /// Codex `session_meta` records after the first (copied ancestor metas
    /// of old-style forks and subagent rollouts; `and not meta`).
    duplicate_codex_meta: usize,
    /// Complete lines the record scanner could not decode as JSON objects.
    invalid_lines: usize,
    /// Free-form notes (Claude lineage truncation), in the order they arose.
    notes: Vec<String>,
}

/// Distinct unknown kinds listed per session; the rest are one summary line.
pub(super) const MAX_SKIPPED_KINDS: usize = 32;
const MAX_KIND_CHARS: usize = 64;

impl Skipped {
    pub(super) fn duplicate_codex_meta(&mut self) {
        self.duplicate_codex_meta += 1;
    }

    /// The row line the index summary produces for the same count; it leads
    /// the warnings so head/tail summary and full view agree on the order.
    pub(super) fn duplicate_codex_meta_warning(count: usize) -> String {
        format!("跳过重复的Codex session_meta ×{count}")
    }

    /// The scanner's count for the bytes this parse covers (whole file for a
    /// view; the row summary derives its own from head/tail).
    pub(super) fn invalid_lines(&mut self, count: usize) {
        self.invalid_lines = count;
    }

    pub(super) fn warn(&mut self, note: String) {
        self.notes.push(note);
    }

    /// `label` is `<provider> <category>：<kind>`; the kind is clipped so a
    /// hostile record cannot inflate the session row.
    pub(super) fn note(&mut self, category: &str, kind: &str) {
        let kind = if kind.is_empty() {
            "(空)".to_owned()
        } else if kind.chars().count() > MAX_KIND_CHARS {
            kind.chars().take(MAX_KIND_CHARS).collect::<String>() + "…"
        } else {
            kind.to_owned()
        };
        let label = format!("{category}：{kind}");
        if let Some((_, count)) = self.kinds.iter_mut().find(|(known, _)| *known == label) {
            *count += 1;
        } else if self.kinds.len() < MAX_SKIPPED_KINDS {
            self.kinds.push((label, 1));
        } else {
            self.overflow += 1;
        }
    }

    pub(super) fn warnings(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.duplicate_codex_meta > 0 {
            out.push(Self::duplicate_codex_meta_warning(
                self.duplicate_codex_meta,
            ));
        }
        out.extend(
            self.kinds
                .iter()
                .map(|(label, count)| format!("跳过未知的{label} ×{count}")),
        );
        if self.overflow > 0 {
            out.push(format!(
                "另有 {} 条其他未知类型已跳过（超过 {MAX_SKIPPED_KINDS} 种，未逐一列出）",
                self.overflow
            ));
        }
        // Same position as in the row summary (`skipped_warnings`), so the
        // detail merge replaces the head/tail count instead of adding a line.
        out.extend(super::records::invalid_lines_warning(self.invalid_lines));
        out.extend(self.notes.iter().cloned());
        out
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct ParseOptions<'a> {
    pub agent: &'a str,
    pub declared_tip: Option<&'a str>,
    pub abandoned_after: u64,
    /// Complete lines the record scanner skipped before these records
    /// (reported, never re-derived: the projection only sees decoded rows).
    pub invalid_lines: usize,
    /// Search-only transient parse: non-question `"tool"` events keep call-map
    /// registration and role/timestamp placeholders without diff or summary work.
    pub unretained: bool,
    /// Verified committed event prefix from the previous parse of the same file:
    /// lets pure tool-argument summaries/diffs reuse unchanged work on append.
    pub previous_events: Option<(&'a [Event], u64)>,
}

pub(super) fn parse_with_media(
    source: &str,
    path: &Path,
    records: &[(Value, u64)],
    summary: Option<&Value>,
    fallback: &str,
    sidecars: &BTreeMap<u64, Vec<Sidecar>>,
) -> (Value, Vec<Event>, Option<String>) {
    parse_options_with_media(
        source,
        path,
        records,
        summary,
        fallback,
        ParseOptions::default(),
        sidecars,
    )
}

pub(super) use claude::{
    PinTargetError, apply_pin as claude_pin, compact as claude_compact,
    interrupt_record as claude_interrupt, resolve_pin_target as claude_pin_target,
};

pub(crate) fn claude_active_records(records: Vec<Value>) -> Vec<Value> {
    let records: Vec<_> = records
        .into_iter()
        .enumerate()
        .map(|(i, row)| (row, i as u64 + 1))
        .collect();
    let lineage = claude::lineage(&records, ParseOptions::default());
    records
        .into_iter()
        .filter_map(|(row, _)| {
            let active = lineage
                .active
                .as_ref()
                .is_none_or(|ids| row["uuid"].as_str().is_some_and(|id| ids.contains(id)));
            active.then_some(row)
        })
        .collect()
}

/// Production parse with explicit timeline options; the session layer owns
/// the persisted pin and passes only the derived pure options here.
pub(super) fn parse_options_with_media<'a>(
    source: &str,
    path: &Path,
    records: &'a [(Value, u64)],
    summary: Option<&Value>,
    fallback: &str,
    options: ParseOptions<'a>,
    sidecars: &'a BTreeMap<u64, Vec<Sidecar>>,
) -> (Value, Vec<Event>, Option<String>) {
    let buddy_lineage = (source == "codebuddy")
        .then(|| codebuddy::active_ids(records))
        .flatten();
    let media = if sidecars.is_empty() {
        None
    } else {
        match MediaContext::new(records, sidecars) {
            Ok(context) => Some(context),
            Err(error) => {
                return (
                    metadata(source, path, records, summary, fallback, buddy_lineage.as_ref()),
                    Vec::new(),
                    Some(error),
                );
            }
        }
    };
    let mut meta = metadata(source, path, records, summary, fallback, buddy_lineage.as_ref());
    let lineage = (source == "claude").then(|| claude::lineage(records, options));
    if let Some(lineage) = &lineage {
        meta["_timeline_tip"] = json!(lineage.tip);
        if !options.unretained
            && let Value::Object(tasks) =
                claude::background_metadata(path, records, options.agent, lineage)
        {
            meta.as_object_mut().expect("Claude metadata").extend(tasks);
        }
    }
    if source == "claude" && !options.agent.is_empty() {
        meta["sid"] = json!(options.agent);
        meta["_is_subagent"] = json!(true);
        meta["_agent_title"] = json!(
            summary
                .and_then(|value| value["description"].as_str())
                .filter(|title| !title.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!(
                    "子代理 {}",
                    options.agent.chars().take(8).collect::<String>()
                ))
        );
        meta["_agent_type"] = json!(
            summary
                .and_then(|value| value["agentType"].as_str())
                .filter(|kind| !kind.is_empty())
                .unwrap_or("subagent")
        );
        meta["title"] = meta["_agent_title"].clone();
    }
    let unified_grok = summary.is_some_and(|s| s["format"] == super::grok_unified::FORMAT);
    let (previous_events, previous_committed) = options.previous_events.unwrap_or((&[], 0));
    let mut parser = Parser {
        source: source.to_owned(),
        unified_grok,
        media,
        unretained: options.unretained,
        previous_events,
        previous_committed,
        ..Default::default()
    };
    parser.skipped.invalid_lines(options.invalid_lines);
    if source == "agy"
        && let Some(warning) = summary
            .and_then(|value| crate::sessions::agy::transcript_warning(value, !records.is_empty()))
    {
        parser.skipped.warn(warning.to_owned());
    }
    for note in lineage.iter().flat_map(|lineage| &lineage.warnings) {
        parser.skipped.warn(note.clone());
    }
    for (record, end) in records {
        if let Some(active) = &buddy_lineage
            && let Some(id) = record["id"].as_str()
            && !active.contains(id)
        {
            continue;
        }
        let branch = if let Some(lineage) = &lineage {
            let id = claude::graph_id(record, options.agent);
            let abandoned = id.is_some_and(|id| lineage.abandoned.contains(id));
            // A graph node renders when it is on the
            // active chain or below an abandoned input (`abandoned | offshoot`).
            if let Some(id) = id
                && let Some(active) = &lineage.active
                && !active.contains(id)
                && !abandoned
                && !lineage.offshoot.contains(id)
            {
                continue;
            }
            claude::Branch {
                abandoned,
                deferred_abort: id.is_some_and(|id| lineage.deferred_abort.contains(id)),
                continued: id.is_some_and(|id| lineage.continued.contains(id)),
            }
        } else {
            claude::Branch::default()
        };
        let result = match source {
            "claude" => claude::record(&mut parser, record, *end, options.agent, branch),
            "codex" => parser.codex(record, *end),
            "grok" => parser.grok(record, *end, unified_grok),
            "opencode" => parser.opencode(record, *end),
            "agy" => parser.agy(record, *end, summary),
            "kiro" => parser.kiro(record, *end),
            "codebuddy" => parser.codebuddy(record, *end),
            "droid" => parser.droid(record, *end),
            "omp" => parser.omp(record, *end),
            _ => Err("未知原生数据源".to_owned()),
        };
        if let Err(reason) = result {
            return (meta, Vec::new(), Some(reason));
        }
    }
    if source == "codebuddy" || (source == "grok" && unified_grok && !parser.unretained) {
        parser.codebuddy_phases();
    }
    if source == "omp" && !parser.unretained {
        parser.omp_phases();
    }
    // Non-fatal: the session stays supported; the row reports what was skipped.
    meta["migration_warnings"] = json!(parser.skipped.warnings());
    if source == "kiro" && summary.is_none_or(|summary| summary["history_synced"] != true) {
        meta["migration_warnings"]
            .as_array_mut()
            .unwrap()
            .push(json!(
                "Kiro 历史尚未同步；请显式启动 SDK 同步。当前搜索仅覆盖已缓存正文。"
            ));
    }
    (meta, parser.events, None)
}

/// Native API-error/synthetic replies carry no actual model identity.
pub(crate) fn valid_native_model(model: &Value) -> bool {
    model
        .as_str()
        .is_some_and(|id| !id.is_empty() && id != "<synthetic>")
}

pub(crate) fn native_model(source: &str, record: &Value, sidecar: bool) -> Option<Value> {
    let model = match source {
        "codex" if record["type"] == "turn_context" => &record["payload"]["model"],
        "claude"
            if record["type"] == "assistant" && (sidecar || !truthy(&record["isSidechain"])) =>
        {
            &record["message"]["model"]
        }
        _ => return None,
    };
    valid_native_model(model).then(|| model.clone())
}

pub(super) fn boundary_timestamps(records: &[(Value, u64)]) -> (Value, Value) {
    let first = records.iter().enumerate().find_map(|(index, (row, _))| {
        let ts = normalized(&row["timestamp"]);
        (!ts.is_null()).then_some((index, ts))
    });
    let Some((first_index, created)) = first else {
        return (Value::Null, Value::Null);
    };
    let updated = records[first_index + 1..]
        .iter()
        .rev()
        .find_map(|(row, _)| {
            let ts = normalized(&row["timestamp"]);
            (!ts.is_null()).then_some(ts)
        })
        .unwrap_or_else(|| created.clone());
    (created, updated)
}

fn metadata(
    source: &str,
    path: &Path,
    records: &[(Value, u64)],
    summary: Option<&Value>,
    fallback: &str,
    buddy_active: Option<&HashSet<String>>,
) -> Value {
    if source == "grok" {
        return grok::metadata(path, summary.unwrap_or(&Value::Null), fallback);
    }
    if source == "opencode" {
        return opencode::metadata(path, summary.unwrap_or(&Value::Null), records, fallback);
    }
    if source == "agy" {
        return agy::metadata(summary.unwrap_or(&Value::Null), records, fallback);
    }
    if source == "kiro" {
        return kiro::metadata(path, summary.unwrap_or(&Value::Null), records, fallback);
    }
    if source == "codebuddy" {
        return codebuddy::metadata(path, records, fallback, buddy_active);
    }
    if source == "droid" {
        return droid::metadata(path, records, fallback);
    }
    if source == "omp" {
        return omp::metadata(path, records, fallback);
    }
    let filename = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let mut sid = filename.clone();
    let mut title = String::new();
    let mut cwd = String::new();
    let sidecar = path
        .parent()
        .and_then(|p| p.file_name())
        .is_some_and(|p| p == "subagents");
    let model = records
        .iter()
        .rev()
        .find_map(|(record, _)| native_model(source, record, sidecar))
        .unwrap_or(Value::Null);
    let (mut created, mut updated) = boundary_timestamps(records);
    let mut branch = Value::Null;
    let mut custom_title = String::new();
    let mut ai_title = String::new();
    let mut fork = Value::Null;
    let mut codex_meta = None;
    let mut claude_sid_seen = false;
    for (record, _) in records {
        match source {
            "claude" => {
                if !claude_sid_seen
                    && let Some(value) = record["sessionId"].as_str().filter(|sid| !sid.is_empty())
                {
                    sid = value.to_owned();
                    claude_sid_seen = true;
                }
                if cwd.is_empty() {
                    cwd = string(&record["cwd"])
                }
                if branch.is_null() {
                    branch = record["gitBranch"].clone()
                }
                if record["type"] == "custom-title" {
                    custom_title = string(&record["customTitle"])
                }
                if record["type"] == "ai-title" {
                    ai_title = string(&record["aiTitle"])
                }
                if record["type"] == "user"
                    && title.is_empty()
                    && record["isMeta"] != true
                    && record["isCompactSummary"] != true
                    && !truthy(&record["isSidechain"])
                {
                    let text = visible_text(&record["message"]["content"]);
                    if !timeline_protocol(&text) {
                        title = text
                    }
                }
            }
            "codex" => {
                let payload = &record["payload"];
                if record["type"] == "session_meta" && codex_meta.is_none() {
                    codex_meta = Some(payload);
                    let agent = payload["thread_source"] == "subagent"
                        || payload["source"].get("subagent").is_some();
                    sid = first_nonempty(
                        [
                            if agent {
                                &payload["id"]
                            } else {
                                &payload["session_id"]
                            },
                            &payload["id"],
                        ],
                        &sid,
                    );
                    cwd = string(&payload["cwd"]);
                    let native_created = normalized(&payload["timestamp"]);
                    if !native_created.is_null() {
                        created = native_created
                    }
                    fork = payload["forked_from_id"].clone();
                }
                if record["type"] == "response_item"
                    && payload["role"] == "user"
                    && title.is_empty()
                {
                    let text = strip_codex_abort_prefix(&visible_text(
                        &envelopes::codex_title_content(&payload["content"]),
                    ));
                    if !codex_internal(payload, &text) {
                        title = text
                    }
                }
                if codex_meta.is_some() && !title.is_empty() {
                    break;
                }
            }
            _ => break,
        }
    }
    if !custom_title.is_empty() {
        title = custom_title
    } else if !ai_title.is_empty() {
        title = ai_title
    }
    if title.trim().is_empty() {
        title = filename
    }
    if cwd.is_empty() {
        cwd = "(未知)".to_owned()
    }
    if created.is_null() {
        created = json!(fallback)
    }
    if updated.is_null() {
        updated = created.clone()
    }
    let mut meta = json!({
        "sid": sid, "title": clip(&title), "cwd": cwd, "created": created,
        "updated": updated, "model": model, "branch": branch,
    });
    if !fork.is_null() {
        meta["forked_from_id"] = fork
    }
    if let Some(native) = codex_meta {
        let spawn = &native["source"]["subagent"]["thread_spawn"];
        let agent =
            native["thread_source"] == "subagent" || native["source"].get("subagent").is_some();
        meta["history_base"] = if native["history_base"].is_object() {
            native["history_base"].clone()
        } else {
            Value::Null
        };
        meta["forked_from_id"] = json!(string(&native["forked_from_id"]));
        meta["_is_subagent"] = json!(agent);
        meta["_parent_thread_id"] = json!(if agent {
            first_nonempty(
                [
                    &native["parent_thread_id"],
                    &spawn["parent_thread_id"],
                    &native["forked_from_id"],
                ],
                "",
            )
        } else {
            String::new()
        });
        meta["_agent_title"] = json!(first_nonempty(
            [
                &native["agent_path"],
                &spawn["agent_path"],
                &native["agent_nickname"],
                &spawn["agent_nickname"],
            ],
            meta["sid"].as_str().unwrap_or("")
        ));
        meta["_agent_type"] = json!(first_nonempty(
            [&native["agent_role"], &spawn["agent_role"]],
            "subagent"
        ));
    }
    meta
}

#[derive(Default)]
struct Parser<'a> {
    events: Vec<Event>,
    calls: HashMap<String, String>,
    question_calls: HashSet<String>,
    turn: String,
    previous_title: String,
    codex_meta_seen: bool,
    codex_inherits_history: bool,
    codex_active_turn: String,
    codex_local_turns: HashSet<String>,
    codex_user_turns: HashSet<String>,
    unified_grok: bool,
    unretained: bool,
    previous_events: &'a [Event],
    previous_committed: u64,
    prev_tool_cursor: usize,
    prev_output_cursor: usize,
    source: String,
    media: Option<MediaContext<'a>>,
    skipped: Skipped,
}

impl Parser<'_> {
    fn emit(&mut self, end: u64, role: &str, text: impl Into<String>, ts: &Value, extra: Value) {
        let mut message = json!({"role": role, "text": text.into(), "ts": ts,
                                 "name": null, "args": null});
        if !self.turn.is_empty() {
            message["turn_id"] = json!(self.turn)
        }
        if let Some(fields) = extra.as_object() {
            for (key, value) in fields {
                message[key] = value.clone()
            }
        }
        self.events.push(Event {
            end,
            message: Arc::new(message),
            media: Vec::new(),
        });
    }

    fn emit_media(
        &mut self,
        end: u64,
        role: &str,
        text: String,
        ts: &Value,
        extra: Value,
        media: Vec<crate::media::NativeImage>,
    ) -> Result<(), String> {
        self.emit(end, role, text, ts, extra);
        self.events.last_mut().expect("emit adds an event").media = media;
        Ok(())
    }

    pub(super) fn interrupt_last_assistant(&mut self, reason: &str) {
        for event in self.events.iter_mut().rev() {
            if event.message["role"] == "assistant" && event.message["turn_id"] == self.turn {
                if event.message["phase"] != "final" {
                    let msg = Arc::make_mut(&mut event.message);
                    msg["interrupted"] = json!(true);
                    msg["interrupt_reason"] = json!(reason);
                }
                break;
            }
        }
    }

    fn status(&mut self, end: u64, state: &str, ts: &Value, extra: Value) {
        let mut fields = if extra.is_object() { extra } else { json!({}) };
        fields["state"] = json!(state);
        self.emit(end, "status", state, ts, fields);
    }

    fn codex(&mut self, record: &Value, end: u64) -> Result<(), String> {
        let kind = record["type"].as_str().unwrap_or("");
        let payload = &record["payload"];
        let ts = normalized(&record["timestamp"]);
        if kind == "session_meta" {
            // Only the first
            // session_meta is this file's identity; old-style forks and
            // subagent rollouts copy their ancestors' metas after it.
            if self.codex_meta_seen {
                self.skipped.duplicate_codex_meta();
                return Ok(());
            }
            if !payload["history_base"].is_null() && !payload["history_base"].is_object() {
                return Err(
                    "Codex history_base 必须是对象或 null；拒绝忽略损坏的继承身份".to_owned(),
                );
            }
            self.codex_meta_seen = true;
            self.codex_inherits_history = payload["history_base"].is_object();
            return Ok(());
        }
        if kind == "turn_context" {
            if let Some(turn) = payload["turn_id"].as_str().filter(|id| !id.is_empty()) {
                self.codex_local_turns.insert(turn.to_owned());
                turn.clone_into(&mut self.codex_active_turn);
            }
            return Ok(());
        }
        if kind == "compacted" {
            self.turn.clear();
            let id = if truthy(&record["ordinal"]) {
                string(&record["ordinal"])
            } else {
                first_nonempty([&ts], &end.to_string())
            };
            self.emit(end, "event", "已压缩", &ts,
                      json!({"counted": false, "event_kind": "compact", "event_id": format!("compact:{id}")}));
            return Ok(());
        }
        if kind == "retained_context" && payload["type"] == "verified_answer" {
            let answers = payload["questions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|entry| {
                    let question = entry["question"].as_str()?;
                    let answer = entry["answer"].as_str()?;
                    (!answer.trim().is_empty()).then(|| format!("{question}\n\n• {answer}"))
                })
                .collect::<Vec<_>>();
            if !answers.is_empty() {
                self.turn = string(&payload["turn_id"]);
                self.emit(end, "answer", answers.join("\n\n"), &ts, json!({}));
            }
            return Ok(());
        }
        if kind != "event_msg" && kind != "response_item" {
            // e.g. token_usage_record / inter_agent_communication_metadata:
            // the reference adapter falls through without a message.
            self.skipped.note("Codex 记录类型", kind);
            return Ok(());
        }
        let native_turn = first_nonempty(
            [
                &payload["turn_id"],
                &payload["internal_chat_message_metadata_passthrough"]["turn_id"],
            ],
            "",
        );
        // Codex turn identity belongs to each native record. Missing identity
        // is not permission to attach a new input to an earlier task_started.
        self.turn = native_turn;
        if kind == "event_msg" {
            match payload["type"].as_str().unwrap_or("") {
                "task_started" => {
                    if !self.turn.is_empty() {
                        self.codex_local_turns.insert(self.turn.clone());
                    }
                    self.codex_active_turn.clone_from(&self.turn);
                    self.status(end, "working", &ts, json!({}));
                }
                "task_complete" => self.status(
                    end,
                    if truthy(&payload["error"]) {
                        "failed"
                    } else {
                        "idle"
                    },
                    &ts,
                    json!({"duration_ms": payload["duration_ms"],
                           "error": payload["error"]["message"]}),
                ),
                "turn_aborted" => {
                    self.interrupt_last_assistant(&first_nonempty(
                        [&payload["reason"]],
                        "本轮在最终答复前被中断",
                    ));
                    self.status(
                        end,
                        "aborted",
                        &ts,
                        json!({"reason": payload["reason"], "duration_ms": payload["duration_ms"]}),
                    );
                }
                "item_completed"
                    if payload["item"]["type"] == "Extension"
                        && payload["item"]["kind"] == "image_gen.generation" =>
                {
                    let item = &payload["item"];
                    if item["status"] == "completed"
                        && let Some(image) = self
                            .media
                            .as_ref()
                            .and_then(|context| context.lookup(item))
                            .or_else(|| {
                                item["result"]
                                    .as_str()
                                    .and_then(crate::media::NativeImage::from_generated_png)
                            })
                    {
                        self.emit_media(
                            end,
                            "event",
                            "生成的图片".into(),
                            &ts,
                            json!({"event_kind":"generated_image", "counted":false, "native_item_id":item["id"]}),
                            vec![image],
                        )?;
                    }
                }
                // These notifications duplicate response_item or are telemetry.
                "user_message" | "agent_message" | "agent_reasoning" | "token_count" => {}
                // e.g. item_completed: skipped like the reference adapter.
                other => self.skipped.note("Codex event_msg", other),
            }
            return Ok(());
        }
        let first_event = self.events.len();
        match payload["type"].as_str().unwrap_or("") {
            "message" => {
                let native_role = payload["role"].as_str().unwrap_or("user");
                if native_role == "developer" {
                    return Ok(());
                }
                let role = match native_role {
                    "tool" => "tool_result",
                    other => other,
                };
                if native_role == "user" {
                    let native_content = &payload["content"];
                    let content = envelopes::codex_title_content(native_content);
                    // Codex can persist a user-role record made entirely of
                    // injected context before the actual first user input.
                    if content.as_array().is_some_and(Vec::is_empty)
                        && native_content
                            .as_array()
                            .is_some_and(|parts| !parts.is_empty())
                    {
                        return Ok(());
                    }
                    let text = strip_codex_abort_prefix(&visible_text(&content));
                    if codex_internal(payload, &text) {
                        return Ok(());
                    }
                }
                let phase = match payload["phase"].as_str() {
                    Some("final_answer") => Some("final"),
                    Some("commentary") => Some("progress"),
                    _ => None,
                };
                let mut extra = json!({});
                // A steer is a separate user bubble with the same native turn
                // ID. Compute this before paging so a hidden prefix cannot
                // make a later input look like the start of a turn.
                if native_role == "user" {
                    // An older input can lack its own ID. Count it within the
                    // observed turn without publishing an inferred ID.
                    let turn = if self.turn.is_empty() {
                        &self.codex_active_turn
                    } else {
                        &self.turn
                    };
                    if !turn.is_empty()
                        && self.codex_user_turns.insert(turn.clone())
                        && !self.turn.is_empty()
                        && (!self.codex_inherits_history || self.codex_local_turns.contains(turn))
                    {
                        extra["codex_turn_start"] = json!(true);
                    }
                }
                if let Some(phase) = phase {
                    extra["phase"] = json!(phase)
                }
                let parts_with_media = if native_role == "user" {
                    image_content::codex_parts_with_media
                } else {
                    image_content::parts_with_media
                };
                let (parts, media) =
                    parts_with_media(&payload["content"], self.media.as_ref(), &mut self.skipped)?;
                let parts = if native_role == "user" {
                    strip_codex_abort_prefix(&parts)
                } else {
                    parts
                };
                if !parts.trim().is_empty() {
                    self.emit_media(end, role, parts, &ts, extra, media)?;
                }
            }
            "reasoning" => {
                let text = text_parts(&payload["summary"], &mut self.skipped)?;
                if !text.trim().is_empty() {
                    self.emit(end, "thinking", text, &ts, json!({}))
                }
            }
            "function_call" | "custom_tool_call" | "local_shell_call" => {
                let name = first_nonempty(
                    [&payload["name"]],
                    payload["type"].as_str().unwrap_or("tool"),
                );
                let input = ["arguments", "input", "action"]
                    .into_iter()
                    .map(|key| &payload[key])
                    .find(|v| !v.is_null())
                    .unwrap_or(&Value::Null);
                self.tool(end, &name, &string(&payload["call_id"]), input, &ts)?;
            }
            "function_call_output" | "custom_tool_call_output" | "local_shell_call_output" => {
                self.output(
                    end,
                    &string(&payload["call_id"]),
                    &payload["output"],
                    false,
                    &ts,
                )?;
            }
            "web_search_call" | "tool_search_call" => {
                if self.unretained {
                    self.emit(end, "tool", String::new(), &ts, Value::Null);
                } else {
                    // The reference adapter pretty-prints `arguments or {}`, so a
                    // missing/empty argument renders as "{}" and a JSON string is
                    // re-indented; other strings are shown as written.
                    let arguments = match &payload["arguments"] {
                        Value::Null => "{}".to_owned(),
                        Value::String(text) if text.is_empty() => "{}".to_owned(),
                        Value::String(text) => serde_json::from_str::<Value>(text)
                            .ok()
                            .and_then(|value| serde_json::to_string_pretty(&value).ok())
                            .unwrap_or_else(|| text.clone()),
                        other => string(other),
                    };
                    self.emit(
                        end,
                        "tool",
                        arguments,
                        &ts,
                        json!({"name": payload["type"]}),
                    );
                }
            }
            // e.g. agent_message: skipped like the reference adapter.
            other => self.skipped.note("Codex response_item", other),
        }
        // Preserve native item identity for joining a paginated history window
        // to an SDK replay of the same (possibly very long) active turn.
        if let Some(id) = payload["id"].as_str().filter(|id| !id.is_empty()) {
            for event in &mut self.events[first_event..] {
                if event.message.get("native_item_id").and_then(Value::as_str) != Some(id) {
                    Arc::make_mut(&mut event.message)["native_item_id"] = json!(id);
                }
            }
        }

        Ok(())
    }

    fn grok(&mut self, record: &Value, end: u64, unified: bool) -> Result<(), String> {
        let kind = record["type"].as_str().unwrap_or("");
        let ts = normalized(&record["timestamp"]);
        match kind {
            "reasoning" => {
                let text = text_parts(&record["summary"], &mut self.skipped)?;
                if !text.trim().is_empty() {
                    self.emit(end, "thinking", text, &ts, json!({}))
                }
            }
            "tool_result" => self.output(
                end,
                &string(&record["tool_call_id"]),
                &record["content"],
                false,
                &ts,
            )?,
            "user" | "assistant" | "system" => {
                let (mut text, media) = image_content::parts_with_media(
                    &record["content"],
                    self.media.as_ref(),
                    &mut self.skipped,
                )?;
                let mut user_query = unified;
                if kind == "user" && (!unified || truthy(&record["steer"])) {
                    let unwrapped = strip_grok_user_query(&text);
                    user_query = unified || unwrapped != text;
                    text = unwrapped;
                }
                // Grok CLI writes the session preamble as the first
                // `type: system` record (no synthetic_reason). Real
                // histories only use this kind for that preamble; it is
                // not conversation. Python still emits it (DELTA).
                if kind != "system"
                    && !truthy(&record["synthetic_reason"])
                    && !text.trim().is_empty()
                    && !(kind == "user" && !user_query && timeline_protocol(&text))
                {
                    if kind == "user" {
                        self.turn = if record["prompt_index"].is_null() {
                            format!("offset:{end}")
                        } else {
                            format!("prompt:{}", record["prompt_index"])
                        };
                    }
                    let extra = if kind == "assistant" {
                        json!({"phase": if unified || record["tool_calls"].as_array().is_some_and(|calls| !calls.is_empty()) { "progress" } else { "final" }})
                    } else {
                        json!({})
                    };
                    self.emit_media(end, kind, text, &ts, extra, media)?;
                }
                if let Some(calls) = record["tool_calls"].as_array() {
                    for call in calls {
                        let name =
                            first_nonempty([&call["name"], &call["function"]["name"]], "tool");
                        let input = if call["arguments"].is_null() {
                            &call["function"]["arguments"]
                        } else {
                            &call["arguments"]
                        };
                        self.tool(end, &name, &string(&call["id"]), input, &ts)?;
                    }
                }
            }
            // Skipped like the reference adapter's if/elif chain.
            other => self.skipped.note("Grok 记录类型", other),
        }
        Ok(())
    }

    fn content(
        &mut self,
        end: u64,
        role: &str,
        content: &Value,
        ts: &Value,
        phase: Option<&str>,
    ) -> Result<(), String> {
        let items = match content {
            Value::Null => return Ok(()),
            Value::Array(items) => items.as_slice(),
            Value::String(_) | Value::Object(_) => std::slice::from_ref(content),
            _ => return Err("原生 content 类型无效".to_owned()),
        };
        for part in items {
            if let Some(image) = image_content::native_image(part, self.media.as_ref()) {
                let mut extra = json!({});
                if let Some(phase) = phase {
                    extra["phase"] = json!(phase);
                }
                self.emit_media(end, role, "[图片]".into(), ts, extra, vec![image])?;
                continue;
            }
            if let Some(text) = part.as_str() {
                if text.trim().is_empty() || (role == "user" && timeline_protocol(text)) {
                    continue;
                }
                let mut extra = json!({});
                if let Some(phase) = phase {
                    extra["phase"] = json!(phase)
                }
                let (text, media) =
                    image_content::parts_with_media(part, self.media.as_ref(), &mut self.skipped)?;
                self.emit_media(end, role, text, ts, extra, media)?;
                continue;
            }
            match part["type"].as_str().unwrap_or("") {
                "text" | "input_text" | "output_text" | "summary_text" => {
                    let (text, media) = image_content::parts_with_media(
                        part,
                        self.media.as_ref(),
                        &mut self.skipped,
                    )?;
                    if role == "user" && timeline_protocol(&text) {
                        continue;
                    }
                    if !text.trim().is_empty() {
                        let mut extra = json!({});
                        if let Some(phase) = phase {
                            extra["phase"] = json!(phase)
                        }
                        self.emit_media(end, role, text, ts, extra, media)?;
                    }
                }
                "thinking" => {
                    let text = string(&part["thinking"]);
                    if !text.trim().is_empty() {
                        self.emit(end, "thinking", text, ts, json!({}))
                    }
                }
                "redacted_thinking" => {}
                "tool_use" => self.tool(
                    end,
                    &first_nonempty([&part["name"]], "tool"),
                    &string(&part["id"]),
                    &part["input"],
                    ts,
                )?,
                "tool_call" => self.tool(
                    end,
                    &first_nonempty([&part["name"], &part["toolName"]], "tool"),
                    &first_nonempty([&part["id"], &part["call_id"], &part["toolCallId"]], ""),
                    if part["input"].is_null() {
                        &part["arguments"]
                    } else {
                        &part["input"]
                    },
                    ts,
                )?,
                "tool_result" => self.output(
                    end,
                    &first_nonempty([&part["tool_use_id"], &part["toolUseId"]], ""),
                    &part["content"],
                    part["is_error"] == true || part["isError"] == true,
                    ts,
                )?,
                // Non-image blocks of an unknown kind are skipped like the
                // reference `_flatten_content`; image-shaped blocks that fail
                // to decode were already rejected above.
                other => self.skipped.note("内容块类型", other),
            }
        }
        Ok(())
    }

    pub(super) fn reused_tool(
        &mut self,
        end: u64,
        name: &str,
        call_id: &str,
    ) -> Option<Arc<Value>> {
        if self.previous_events.is_empty()
            || self.unretained
            || is_question(name)
            || call_id.is_empty()
            || end > self.previous_committed
        {
            return None;
        }
        while self
            .previous_events
            .get(self.prev_tool_cursor)
            .is_some_and(|old| old.end < end)
        {
            self.prev_tool_cursor += 1;
        }
        let mut idx = self.prev_tool_cursor;
        while let Some(old) = self.previous_events.get(idx) {
            if old.end > end {
                return None;
            }
            if old.message["role"] == "tool"
                && old.message["name"].as_str() == Some(name)
                && old.message["call_id"].as_str() == Some(call_id)
            {
                self.prev_tool_cursor = idx + 1;
                return Some(Arc::clone(&old.message));
            }
            idx += 1;
        }
        None
    }

    pub(super) fn reused_output(
        &mut self,
        end: u64,
        call_id: &str,
        name: Option<&str>,
        output: &Value,
        error: bool,
        ts: &Value,
    ) -> Option<Arc<Value>> {
        if self.previous_events.is_empty()
            || self.unretained
            || call_id.is_empty()
            || end > self.previous_committed
            || self.media.is_some()
            || !reusable_plain_output(&self.source, output)
        {
            return None;
        }
        let effective_error =
            error || (image_content::tool_wrapper(output) && output["isError"] == true);
        while self
            .previous_events
            .get(self.prev_output_cursor)
            .is_some_and(|old| old.end < end)
        {
            self.prev_output_cursor += 1;
        }
        let mut idx = self.prev_output_cursor;
        while let Some(old) = self.previous_events.get(idx) {
            if old.end > end {
                return None;
            }
            let error_matches = if effective_error {
                old.message["error"] == true
            } else {
                old.message["error"] == false
                    || (old.message["error"] == true
                        && old
                            .message
                            .get("exit_code")
                            .and_then(Value::as_i64)
                            .is_some_and(|code| code != 0))
            };
            if old.media.is_empty()
                && old.message["role"] == "tool_result"
                && old.message["call_id"].as_str() == Some(call_id)
                && old.message["name"].as_str() == name
                && &old.message["ts"] == ts
                && same_turn(&old.message, &self.turn)
                && error_matches
            {
                self.prev_output_cursor = idx + 1;
                return Some(Arc::clone(&old.message));
            }
            idx += 1;
        }
        None
    }

    fn tool(
        &mut self,
        end: u64,
        name: &str,
        call_id: &str,
        input: &Value,
        ts: &Value,
    ) -> Result<(), String> {
        self.calls.insert(call_id.to_owned(), name.to_owned());
        if self.unretained && !is_question(name) {
            self.emit(end, "tool", String::new(), ts, Value::Null);
            return Ok(());
        }
        if let Some(old) = self.reused_tool(end, name, call_id) {
            if &old["ts"] == ts && same_turn(&old, &self.turn) {
                self.events.push(Event {
                    end,
                    message: old,
                    media: Vec::new(),
                });
                return Ok(());
            }
            let text = old["text"].as_str().unwrap_or("").to_owned();
            let mut fields = json!({
                "name": name,
                "call_id": call_id,
                "summary": old.get("summary").cloned().unwrap_or(Value::Null),
                "changes": old.get("changes").cloned().unwrap_or(Value::Null),
            });
            if let Some(reason) = old.get("changes_unavailable_reason") {
                fields["changes_unavailable_reason"] = reason.clone();
            }
            self.emit(end, "tool", text, ts, fields);
            return Ok(());
        }
        let decoded = tools::decoded(input);
        if let Some((text, questions)) = tools::question_decoded(name, &decoded) {
            if !call_id.is_empty() {
                self.question_calls.insert(call_id.to_owned());
            }
            let fields = if self.source == "grok" && !self.unified_grok {
                json!({"questions": questions})
            } else {
                json!({"name": name, "call_id": call_id, "questions": questions})
            };
            self.emit(end, "question", text, ts, fields);
            self.status(end, "waiting", ts, json!({}));
        } else {
            let mut fields = json!({"name": name, "call_id": call_id, "summary": tools::summary_decoded(name, &decoded), "changes": null});
            match tools::changes_decoded(name, &decoded) {
                Ok(changes) if !changes.is_empty() => fields["changes"] = json!(changes),
                Ok(_) => {}
                Err(reason) => fields["changes_unavailable_reason"] = json!(reason),
            }
            self.emit(end, "tool", string(&decoded), ts, fields);
        }
        Ok(())
    }

    pub(super) fn validate_unretained_tool_items(&mut self, items: &[Value]) -> Result<(), String> {
        for item in items {
            match item {
                Value::String(_) => {}
                Value::Array(nested) => self.validate_unretained_tool_items(nested)?,
                Value::Object(_) => {
                    if matches!(
                        item["type"].as_str(),
                        Some("text" | "input_text" | "output_text" | "summary_text")
                    ) {
                        if !matches!(item["text"], Value::Null | Value::String(_)) {
                            return Err("原生文本块的 text 必须是字符串".into());
                        }
                    } else if !image_content::image_shape(item)
                        && image_content::native_image(item, self.media.as_ref()).is_none()
                    {
                        self.skipped
                            .note("内容块类型", item["type"].as_str().unwrap_or(""));
                    }
                }
                _ => self.skipped.note("内容块类型", "(非对象元素)"),
            }
        }
        Ok(())
    }

    fn validate_unretained_tool_output(&mut self, output: &Value) -> Result<(), String> {
        match output {
            Value::Null | Value::String(_) => Ok(()),
            Value::Array(items) => self.validate_unretained_tool_items(items),
            Value::Object(_) => {
                if image_content::tool_wrapper_with_media(output, self.media.as_ref()) {
                    if let Some(items) = output["content"].as_array() {
                        self.validate_unretained_tool_items(items)?;
                    }
                    Ok(())
                } else if matches!(
                    output["type"].as_str(),
                    Some("text" | "input_text" | "output_text" | "summary_text")
                ) {
                    if matches!(output["text"], Value::Null | Value::String(_)) {
                        Ok(())
                    } else {
                        Err("原生文本块的 text 必须是字符串".into())
                    }
                } else if image_content::image_shape(output)
                    || image_content::native_image(output, self.media.as_ref()).is_some()
                {
                    Ok(())
                } else {
                    self.skipped
                        .note("内容块类型", output["type"].as_str().unwrap_or(""));
                    Ok(())
                }
            }
            _ => Err("原生 content 类型无效".to_owned()),
        }
    }

    fn output(
        &mut self,
        end: u64,
        call_id: &str,
        output: &Value,
        error: bool,
        ts: &Value,
    ) -> Result<(), String> {
        let name = self.calls.get(call_id).cloned();
        let answer = (self.source != "grok" || self.unified_grok)
            && name.as_deref().is_some_and(|name| {
                is_question(name)
                    && (!name.eq_ignore_ascii_case("question")
                        || self.question_calls.contains(call_id))
            });
        if self.unretained && !answer {
            if self.source == "codex" {
                match output {
                    Value::Null | Value::Bool(_) | Value::Number(_) => {}
                    Value::String(s)
                        if !(s.contains("\"wall_time_seconds\"") && s.contains("\"output\"")) => {}
                    _ => {
                        tools::codex_output_with_media(output, self.media.as_ref())?;
                    }
                }
            } else {
                self.validate_unretained_tool_output(output)?;
            }
            self.emit(end, "tool_result", String::new(), ts, Value::Null);
            return Ok(());
        }
        if !answer
            && let Some(shared) =
                self.reused_output(end, call_id, name.as_deref(), output, error, ts)
        {
            self.events.push(Event {
                end,
                message: shared,
                media: Vec::new(),
            });
            return Ok(());
        }
        let error = error
            || self
                .media
                .as_ref()
                .and_then(|context| context.tool_error(output))
                == Some(true)
            || (image_content::tool_wrapper_with_media(output, self.media.as_ref())
                && output["isError"] == true);
        // Remove recognized embedded blocks before any tool-envelope JSON is
        // rendered as text. Keep metadata parsing against the scrubbed shape.
        let (mut text, mut fields, media) = if self.source == "codex" {
            tools::codex_output_with_media(output, self.media.as_ref())?
        } else {
            let (cleaned, media) = image_content::sanitize_tool_cow(output, self.media.as_ref())?;
            let text = tool_text_parts(
                if image_content::tool_wrapper(&cleaned) {
                    &cleaned["content"]
                } else {
                    &cleaned
                },
                &mut self.skipped,
            )?;
            (text, json!({}), media)
        };
        let mut failed = error || fields["error"] == true;
        if let Some(code) = fields["exit_code"]
            .as_i64()
            .or_else(|| output_exit_code(&text))
        {
            failed |= code != 0;
            fields["exit_code"] = json!(code);
        }
        if answer {
            if self.source == "codex"
                || self.unified_grok
                || matches!(self.source.as_str(), "droid" | "opencode" | "omp")
            {
                let (cleaned, _) = tools::sanitize_output_with_media(output, None)?;
                let (answer, cancelled) = tools::answer(&cleaned)?;
                text = answer;
                failed |= cancelled;
            } else if error
                && text.starts_with("The user doesn't want to proceed with this tool use.")
            {
                text = "已取消回答".to_owned();
                failed = true;
            }
        }
        text = envelopes::tool_text(&self.source, name.as_deref(), text);
        fields["name"] = json!(name);
        fields["call_id"] = json!(call_id);
        fields["error"] = json!(failed);
        let text = image_content::placeholder(text, &media);
        self.emit_media(
            end,
            if answer { "answer" } else { "tool_result" },
            text,
            ts,
            fields,
            media,
        )?;
        if answer {
            self.status(end, "working", ts, json!({}))
        }
        Ok(())
    }
}

pub(super) fn same_turn(message: &Value, turn: &str) -> bool {
    if turn.is_empty() {
        message.get("turn_id").is_none()
    } else {
        message["turn_id"].as_str() == Some(turn)
    }
}

fn plain_text_item(value: &Value) -> bool {
    match value {
        Value::Null | Value::String(_) => true,
        Value::Array(items) => items.iter().all(plain_text_item),
        Value::Object(_) => {
            value.get("image_url").is_none()
                && matches!(
                    value["type"].as_str(),
                    Some("text" | "input_text" | "output_text" | "summary_text")
                )
                && matches!(value["text"], Value::Null | Value::String(_))
        }
        _ => false,
    }
}

fn codex_media_free(value: &Value) -> bool {
    match value {
        Value::Null | Value::String(_) | Value::Bool(_) | Value::Number(_) => true,
        Value::Array(items) => items.iter().all(codex_media_free),
        Value::Object(_) => {
            !image_content::image_shape(value)
                && value.get("content").is_none_or(codex_media_free)
                && value.get("output").is_none_or(codex_media_free)
        }
    }
}

fn reusable_plain_output(source: &str, output: &Value) -> bool {
    if source == "codex" {
        return codex_media_free(output);
    }
    plain_text_item(output)
        || (image_content::tool_wrapper(output)
            && output["content"]
                .as_array()
                .is_some_and(|items| items.iter().all(plain_text_item)))
}
