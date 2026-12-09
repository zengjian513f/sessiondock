//! Shared, viewport-independent conversation presentation. Plans refer to
//! message positions; original bodies and native identities stay authoritative.
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

fn role(m: &Value) -> &str {
    m["role"].as_str().unwrap_or("")
}
fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        _ => v.to_string(),
    }
}
fn text_cow(v: &Value) -> Cow<'_, str> {
    match v {
        Value::String(s) => Cow::Borrowed(s.as_str()),
        Value::Null => Cow::Borrowed(""),
        _ => Cow::Owned(v.to_string()),
    }
}
fn message_text(m: &Value) -> Cow<'_, str> {
    let value = if m["text"].is_null() {
        &m["content"]
    } else {
        &m["text"]
    };
    text_cow(value)
}
fn present(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.),
        _ => true,
    }
}
fn nonempty(v: &Value) -> bool {
    v.as_array().is_some_and(|a| !a.is_empty())
}

struct MsgMeta<'a> {
    raw: &'a Value,
    role: &'a str,
    ts: Option<&'a str>,
    call_id: Option<Cow<'a, str>>,
    turn_id: Option<Cow<'a, str>>,
    has_present_turn_id: bool,
    is_assistant: bool,
    is_user: bool,
    is_final_answer: bool,
    has_phase: bool,
    has_changes: bool,
    is_tool_groupable: bool,
    silent_tool_result: bool,
    msg_silent: bool,
    counted: bool,
    interrupted: bool,
    subtask_outcome: bool,
    user_settings_change: bool,
}

impl<'a> MsgMeta<'a> {
    fn from_value(m: &'a Value, extra_media: bool) -> Self {
        let Some(obj) = m.as_object() else {
            return Self {
                raw: m,
                role: "",
                ts: None,
                call_id: None,
                turn_id: None,
                has_present_turn_id: false,
                is_assistant: false,
                is_user: false,
                is_final_answer: false,
                has_phase: false,
                has_changes: false,
                is_tool_groupable: false,
                silent_tool_result: false,
                msg_silent: false,
                counted: true,
                interrupted: false,
                subtask_outcome: false,
                user_settings_change: false,
            };
        };
        let role = obj.get("role").and_then(Value::as_str).unwrap_or("");
        let is_assistant = role.split('·').next() == Some("assistant");
        let is_user = matches!(role, "user" | "user·subagent");
        let phase_val = obj.get("phase");
        let has_phase = phase_val.is_some_and(present);
        let is_final_answer = is_assistant
            && matches!(
                phase_val.and_then(Value::as_str),
                Some("final" | "final_answer" | "end_turn")
            );
        let has_changes = obj.get("changes").is_some_and(nonempty);
        let is_tool_groupable = matches!(role, "tool" | "tool_result") && !has_changes;
        let call_id = if matches!(role, "tool" | "tool_result") {
            obj.get("call_id").filter(|v| present(v)).map(text_cow)
        } else {
            None
        };
        let turn_val = obj.get("turn_id");
        let turn_id = turn_val.filter(|v| !v.is_null()).map(text_cow);
        let has_present_turn_id = turn_val.is_some_and(present);
        let silent_tool_result = role == "tool_result"
            && !(extra_media || obj.get("media").is_some_and(nonempty))
            && !obj.get("native_files").is_some_and(nonempty)
            && !has_changes
            && message_text(m).trim().is_empty();
        let msg_silent = obj.get("silent").and_then(Value::as_bool) == Some(true);
        let counted = obj.get("counted").and_then(Value::as_bool) != Some(false);
        let interrupted = obj.get("interrupted").is_some_and(present);
        let subtask_outcome = role == "event" && obj.get("subtask_outcome").is_some_and(present);
        let user_settings_change = role == "system"
            && obj.get("native_type").and_then(Value::as_str) == Some("USER_SETTINGS_CHANGE");
        let ts = obj.get("ts").and_then(Value::as_str);
        Self {
            raw: m,
            role,
            ts,
            call_id,
            turn_id,
            has_present_turn_id,
            is_assistant,
            is_user,
            is_final_answer,
            has_phase,
            has_changes,
            is_tool_groupable,
            silent_tool_result,
            msg_silent,
            counted,
            interrupted,
            subtask_outcome,
            user_settings_change,
        }
    }

    fn same_turn(&self, other: &Self) -> bool {
        match (&self.turn_id, &other.turn_id) {
            (Some(left), Some(right)) => left == right,
            _ => false,
        }
    }
}

#[derive(Clone, Copy)]
struct Entry {
    index: usize,
    result: Option<usize>,
    silent: bool,
}
impl Entry {
    fn wire(self) -> Value {
        json!({"index":self.index,"result":self.result,"silent":self.silent})
    }
}

enum PlanItem {
    Single(Entry),
    Group { entries: Vec<Entry>, tail: bool },
}
impl PlanItem {
    fn into_wire(self) -> Value {
        match self {
            Self::Single(entry) => json!({"m":entry.wire()}),
            Self::Group { entries, tail } => {
                let group: Vec<Value> = entries.into_iter().map(Entry::wire).collect();
                json!({"g":group,"tail":tail})
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Conclusion {
    start: usize,
    end: usize,
    tail: usize,
    inferred: bool,
    stopped: bool,
    continued: bool,
}

#[derive(Clone, Copy)]
struct SegmentOpts {
    complete: bool,
    foldable: bool,
    open_tail: bool,
    native: bool,
}

enum TailVariants {
    Same(Vec<Value>),
    FoldEqualsComplete {
        active: Vec<Value>,
        folded: Vec<Value>,
    },
    Distinct {
        active: Vec<Value>,
        fold: Vec<Value>,
        complete: Vec<Value>,
    },
}

struct Planner<'a> {
    metas: Vec<MsgMeta<'a>>,
}
impl<'a> Planner<'a> {
    fn from_items(items: impl IntoIterator<Item = (&'a Value, bool)>) -> Self {
        let iter = items.into_iter();
        let (lower, _) = iter.size_hint();
        let mut metas = Vec::with_capacity(lower);
        for (m, extra_media) in iter {
            metas.push(MsgMeta::from_value(m, extra_media));
        }
        Self { metas }
    }

    fn plan_items(&self, ids: &[usize], open_tail: bool) -> Vec<PlanItem> {
        let mut entries: Vec<Entry> = Vec::with_capacity(ids.len());
        let mut calls: HashMap<&str, usize> = HashMap::new();
        for &i in ids {
            let meta = &self.metas[i];
            if meta.role == "tool" {
                if let Some(call_id) = meta.call_id.as_deref() {
                    calls.insert(call_id, entries.len());
                }
                entries.push(Entry {
                    index: i,
                    result: None,
                    silent: false,
                });
            } else if meta.role == "tool_result"
                && let Some(call_id) = meta.call_id.as_deref()
                && let Some(owner) = calls.remove(call_id)
            {
                entries[owner].result = Some(i);
            } else {
                entries.push(Entry {
                    index: i,
                    result: None,
                    silent: false,
                });
            }
        }
        let mut out = Vec::new();
        let mut run = Vec::new();
        let flush = |out: &mut Vec<PlanItem>, run: &mut Vec<Entry>, tail: bool| {
            if !run.is_empty() {
                out.push(PlanItem::Group {
                    entries: std::mem::take(run),
                    tail,
                });
            }
        };
        for mut entry in entries {
            let meta = &self.metas[entry.index];
            if meta.silent_tool_result {
                flush(&mut out, &mut run, false);
                entry.silent = true;
                out.push(PlanItem::Single(entry));
            } else if meta.is_tool_groupable {
                run.push(entry);
            } else {
                flush(&mut out, &mut run, false);
                out.push(PlanItem::Single(entry));
            }
        }
        flush(&mut out, &mut run, open_tail);
        out
    }

    fn messages(&self, ids: &[usize], open_tail: bool) -> Vec<Value> {
        self.plan_items(ids, open_tail)
            .into_iter()
            .map(PlanItem::into_wire)
            .collect()
    }

    fn key(&self, ids: &[usize], native: bool) -> String {
        if native && let Some(&first) = ids.first() {
            let meta = &self.metas[first];
            return if meta.has_present_turn_id {
                meta.turn_id.as_deref().unwrap_or("").to_owned()
            } else {
                text(&meta.raw["id"])
            };
        }
        if let Some(meta) = ids
            .iter()
            .map(|&i| &self.metas[i])
            .find(|meta| meta.has_present_turn_id)
        {
            return meta.turn_id.as_deref().unwrap_or("").to_owned();
        }
        let Some(&first) = ids.first() else {
            return "turn:".into();
        };
        let meta = &self.metas[first];
        if native {
            return text(&meta.raw["id"]);
        }
        format!(
            "{}:{}",
            meta.ts.filter(|s| !s.is_empty()).unwrap_or("turn"),
            message_text(meta.raw).chars().take(80).collect::<String>()
        )
    }

    fn summary(&self, ids: &[usize], native: bool) -> Value {
        let mut counts = [0usize; 5];
        let mut errors = 0;
        let mut paths = Vec::<String>::new();
        let mut seen_paths = HashSet::<Cow<'a, str>>::new();
        let mut added = 0.;
        let mut removed = 0.;
        let mut time_span: Option<(i64, i64)> = None;
        let mut time_count = 0usize;
        let mut last_ts: Option<(&str, Option<i64>)> = None;
        let number = |v: &Value| -> Option<f64> {
            match v {
                Value::Null => Some(0.),
                Value::Bool(b) => Some(if *b { 1. } else { 0. }),
                Value::Number(n) => n.as_f64(),
                Value::String(s) => {
                    if s.trim().is_empty() {
                        Some(0.)
                    } else {
                        s.parse().ok()
                    }
                }
                _ => None,
            }
        };
        for &i in ids {
            let meta = &self.metas[i];
            let m = meta.raw;
            if meta.is_assistant {
                counts[0] += 1;
            }
            match meta.role {
                "thinking" => counts[1] += 1,
                "tool" => counts[2] += 1,
                "tool_result" => counts[3] += 1,
                "question" => counts[4] += 1,
                _ => {}
            }
            let result_error = if native && meta.role == "tool" {
                let result = if m["result"].is_null() {
                    &m["tool_result"]
                } else {
                    &m["result"]
                };
                let failed = present(&m["error"])
                    || present(&m["is_error"])
                    || matches!(m["status"].as_str(), Some("failed" | "ERROR"));
                if result["role"] == "tool_result" {
                    present(&result["error"])
                } else {
                    failed
                        && (!result.is_null()
                            || present(&m["tool_content"])
                            || matches!(m["status"].as_str(), Some("failed" | "ERROR")))
                }
            } else {
                present(&m["result"]["error"])
            };
            if present(&m["error"])
                || result_error
                || number(&m["exit_code"]).is_some_and(|n| n.is_finite() && n != 0.)
            {
                errors += 1;
            }
            if meta.has_changes
                && let Some(changes) = m["changes"].as_array()
            {
                for change in changes {
                    let path_val = &change["path"];
                    if present(path_val) {
                        let path = text_cow(path_val);
                        if !seen_paths.contains(path.as_ref()) {
                            let owned = path.as_ref().to_owned();
                            seen_paths.insert(path);
                            paths.push(owned);
                        }
                    }
                    added += number(&change["added"])
                        .filter(|n| n.is_finite())
                        .unwrap_or(0.);
                    removed += number(&change["removed"])
                        .filter(|n| n.is_finite())
                        .unwrap_or(0.);
                }
            }
            if let Some(s) = meta.ts {
                let parsed_ms = match last_ts {
                    Some((prev_s, prev_ms)) if prev_s == s => prev_ms,
                    _ => {
                        let ms = chrono::DateTime::parse_from_rfc3339(s)
                            .ok()
                            .map(|at| at.timestamp_millis());
                        last_ts = Some((s, ms));
                        ms
                    }
                };
                if let Some(ms) = parsed_ms {
                    time_span = Some(match time_span {
                        Some((min, max)) => (min.min(ms), max.max(ms)),
                        None => (ms, ms),
                    });
                    time_count += 1;
                }
            }
        }
        let mut stats = Vec::new();
        if counts[0] > 0 {
            stats.push(format!("{} 条进展", counts[0]));
        }
        if counts[1] > 0 {
            stats.push(format!("{} 段思考", counts[1]));
        }
        let calls = if counts[2] > 0 { counts[2] } else { counts[3] };
        if calls > 0 {
            stats.push(format!("🔧 {calls}"));
        }
        if !paths.is_empty() {
            stats.push(format!(
                "修改 {} 个文件{}",
                paths.len(),
                if added != 0. || removed != 0. {
                    format!(" +{added} −{removed}")
                } else {
                    String::new()
                }
            ));
        }
        if counts[4] > 0 {
            stats.push(format!("{} 次确认", counts[4]));
        }
        if errors > 0 {
            stats.push(format!("调用报错 {errors}"));
        }
        if time_count > 1
            && let Some((min, max)) = time_span
        {
            let duration = max - min;
            if duration >= 1000 {
                let seconds = duration as f64 / 1000.;
                if seconds < 10. {
                    stats.push(format!("{} 秒", seconds.round()));
                } else {
                    let seconds = seconds.round() as i64;
                    let (h, m, s) = (seconds / 3600, seconds % 3600 / 60, seconds % 60);
                    let mut parts = Vec::new();
                    if h > 0 {
                        parts.push(format!("{h} 小时"));
                    }
                    if m > 0 {
                        parts.push(format!("{m} 分"));
                    }
                    if s > 0 || (h == 0 && m == 0) {
                        parts.push(format!("{s} 秒"));
                    }
                    stats.push(parts.join(" "));
                }
            }
        }
        if stats.is_empty() {
            stats.push(format!("{} 条记录", ids.len()));
        }
        json!({"stats":stats,"paths":paths,"errors":errors})
    }

    fn meaningful_len(&self, body: &[usize]) -> usize {
        body.iter()
            .rposition(|&i| self.metas[i].counted)
            .map_or(0, |i| i + 1)
    }

    fn explicit_conclusion(&self, body: &[usize], meaningful: usize) -> Option<Conclusion> {
        for (i, &msg_idx) in body[..meaningful].iter().enumerate() {
            let meta = &self.metas[msg_idx];
            if meta.role == "assistant" && meta.is_final_answer {
                let mut end = i + 1;
                while end < meaningful && self.metas[body[end]].is_final_answer {
                    end += 1;
                }
                return Some(Conclusion {
                    start: i,
                    end,
                    tail: end,
                    inferred: false,
                    stopped: false,
                    continued: end < meaningful,
                });
            }
        }
        if meaningful > 0 && self.metas[body[meaningful - 1]].is_final_answer {
            let mut start = meaningful - 1;
            while start > 0 && self.metas[body[start - 1]].is_final_answer {
                start -= 1;
            }
            return Some(Conclusion {
                start,
                end: meaningful,
                tail: meaningful,
                inferred: false,
                stopped: false,
                continued: false,
            });
        }
        None
    }

    fn inferred_conclusion(
        &self,
        ids: &[usize],
        body: &[usize],
        meaningful: usize,
    ) -> Option<Conclusion> {
        if meaningful == 0 {
            return None;
        }
        let interrupted = ids.iter().any(|&i| self.metas[i].interrupted);
        if interrupted {
            return (0..meaningful)
                .rev()
                .find(|&i| self.metas[body[i]].is_assistant && self.metas[body[i]].interrupted)
                .map(|i| Conclusion {
                    start: i,
                    end: i + 1,
                    tail: meaningful,
                    inferred: true,
                    stopped: true,
                    continued: false,
                });
        }
        let last = &self.metas[body[meaningful - 1]];
        if last.is_assistant && !last.has_phase {
            return Some(Conclusion {
                start: meaningful - 1,
                end: meaningful,
                tail: meaningful,
                inferred: true,
                stopped: false,
                continued: false,
            });
        }
        None
    }

    fn segment(&self, ids: &[usize], prompt: usize, opts: SegmentOpts) -> Vec<Value> {
        if let Some((&last, prefix)) = ids.split_last()
            && self.metas[last].subtask_outcome
        {
            let mut out = self.segment(
                prefix,
                prompt.min(prefix.len()),
                SegmentOpts {
                    complete: true,
                    foldable: true,
                    open_tail: false,
                    native: opts.native,
                },
            );
            out.push(json!({"m":{"index":last}}));
            return out;
        }
        let body = &ids[prompt..];
        let meaningful = self.meaningful_len(body);
        let conclusion = self.explicit_conclusion(body, meaningful).or_else(|| {
            opts.complete
                .then(|| self.inferred_conclusion(ids, body, meaningful))
                .flatten()
        });
        self.segment_with_conclusion(ids, prompt, conclusion, opts)
    }

    fn segment_with_conclusion(
        &self,
        ids: &[usize],
        prompt: usize,
        conclusion: Option<Conclusion>,
        opts: SegmentOpts,
    ) -> Vec<Value> {
        if conclusion.is_none() && !opts.foldable {
            return self.messages(ids, opts.open_tail);
        }
        let body = &ids[prompt..];
        let (process, final_ids, rest, end, inferred, stopped, continued) = match conclusion {
            Some(c) => {
                let process: Cow<'_, [usize]> = if c.stopped && c.end < c.tail {
                    let mut combined = Vec::with_capacity(c.start + (c.tail - c.end));
                    combined.extend_from_slice(&body[..c.start]);
                    combined.extend_from_slice(&body[c.end..c.tail]);
                    Cow::Owned(combined)
                } else {
                    Cow::Borrowed(&body[..c.start])
                };
                (
                    process,
                    &body[c.start..c.end],
                    &body[c.tail..],
                    c.end,
                    c.inferred,
                    c.stopped,
                    c.continued,
                )
            }
            None => (
                Cow::Borrowed(body),
                &[][..],
                &[][..],
                0,
                false,
                false,
                false,
            ),
        };
        let plan_items = self.plan_items(&process, false);
        let size = plan_items
            .iter()
            .filter(|item| match item {
                PlanItem::Group { .. } => true,
                PlanItem::Single(entry) => !entry.silent && !self.metas[entry.index].msg_silent,
            })
            .count();
        let lone_thinking = size == 1
            && plan_items.iter().any(|item| {
                matches!(item, PlanItem::Single(entry) if self.metas[entry.index].role == "thinking")
            });
        if size == 0 || (size < 2 && !stopped && !lone_thinking) {
            if !continued {
                return self.messages(ids, false);
            }
            let mut out = self.messages(&ids[..prompt + end], false);
            out.extend(self.segment(rest, 0, opts));
            return out;
        }
        let plan: Vec<Value> = plan_items.into_iter().map(PlanItem::into_wire).collect();
        let tail = if continued {
            self.segment(rest, 0, opts)
        } else {
            self.messages(rest, false)
        };
        let mut out: Vec<Value> = ids[..prompt]
            .iter()
            .enumerate()
            .map(|(i, id)| json!({"m":{"index":id},"sealedTurnHead":i==0}))
            .collect();
        out.push(json!({"turn":{"items":process.as_ref(),"plan":plan,"key":self.key(ids,opts.native),
            "summary":self.summary(&process, opts.native),"hasConclusion":!final_ids.is_empty(),"inferred":inferred,"interrupted":stopped}}));
        out.extend(self.messages(final_ids, false));
        out.extend(tail);
        out
    }

    fn segment_variants(&self, ids: &[usize], prompt: usize, native: bool) -> TailVariants {
        let active_opts = SegmentOpts {
            complete: false,
            foldable: false,
            open_tail: true,
            native,
        };
        let fold_opts = SegmentOpts {
            complete: false,
            foldable: true,
            open_tail: true,
            native,
        };
        let complete_opts = SegmentOpts {
            complete: true,
            foldable: true,
            open_tail: true,
            native,
        };
        if ids
            .last()
            .is_some_and(|&last| self.metas[last].subtask_outcome)
        {
            return TailVariants::Same(self.segment(ids, prompt, active_opts));
        }
        let body = &ids[prompt..];
        let meaningful = self.meaningful_len(body);
        if let Some(explicit) = self.explicit_conclusion(body, meaningful) {
            if !explicit.continued {
                return TailVariants::Same(self.segment_with_conclusion(
                    ids,
                    prompt,
                    Some(explicit),
                    active_opts,
                ));
            }
            return TailVariants::Distinct {
                active: self.segment_with_conclusion(ids, prompt, Some(explicit), active_opts),
                fold: self.segment_with_conclusion(ids, prompt, Some(explicit), fold_opts),
                complete: self.segment_with_conclusion(ids, prompt, Some(explicit), complete_opts),
            };
        }
        let inferred = self.inferred_conclusion(ids, body, meaningful);
        let active = self.messages(ids, true);
        let folded = self.segment_with_conclusion(ids, prompt, None, fold_opts);
        match inferred {
            None => TailVariants::FoldEqualsComplete { active, folded },
            Some(c) => TailVariants::Distinct {
                active,
                fold: folded,
                complete: self.segment_with_conclusion(ids, prompt, Some(c), complete_opts),
            },
        }
    }

    fn next_turn(&self, ids: &[usize], start: usize) -> (usize, usize) {
        let head = &self.metas[ids[start]];
        let mut next = start + 1;
        while next < ids.len() {
            let cur = &self.metas[ids[next]];
            if cur.is_user && head.same_turn(cur) {
                next += 1;
            } else {
                break;
            }
        }
        while next < ids.len() && !self.metas[ids[next]].is_user {
            next += 1;
        }
        let turn = &ids[start..next];
        let turn_head = &self.metas[turn[0]];
        let mut prompt = 1;
        while prompt < turn.len() {
            let cur = &self.metas[turn[prompt]];
            if (cur.is_user && turn_head.same_turn(cur)) || cur.user_settings_change {
                prompt += 1;
            } else {
                break;
            }
        }
        (next, prompt)
    }

    fn turns(&self, ids: &[usize], complete: bool, fold_tail: bool, native: bool) -> Vec<Value> {
        let Some(mut start) = ids.iter().position(|&i| self.metas[i].is_user) else {
            return self.segment(
                ids,
                0,
                SegmentOpts {
                    complete,
                    foldable: fold_tail,
                    open_tail: true,
                    native,
                },
            );
        };
        let mut out = self.segment(
            &ids[..start],
            0,
            SegmentOpts {
                complete: true,
                foldable: true,
                open_tail: false,
                native,
            },
        );
        while start < ids.len() {
            let (next, prompt) = self.next_turn(ids, start);
            let turn = &ids[start..next];
            let historical = next < ids.len();
            out.extend(self.segment(
                turn,
                prompt,
                SegmentOpts {
                    complete: historical || complete,
                    foldable: historical || fold_tail,
                    open_tail: !historical,
                    native,
                },
            ));
            start = next;
        }
        out
    }

    fn turn_variants(&self, ids: &[usize], native: bool) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
        let Some(mut start) = ids.iter().position(|&i| self.metas[i].is_user) else {
            return match self.segment_variants(ids, 0, native) {
                TailVariants::Same(one) => (one.clone(), one.clone(), one),
                TailVariants::FoldEqualsComplete { active, folded } => {
                    (active, folded.clone(), folded)
                }
                TailVariants::Distinct {
                    active,
                    fold,
                    complete,
                } => (active, fold, complete),
            };
        };
        let mut base = self.segment(
            &ids[..start],
            0,
            SegmentOpts {
                complete: true,
                foldable: true,
                open_tail: false,
                native,
            },
        );
        loop {
            let (next, prompt) = self.next_turn(ids, start);
            let turn = &ids[start..next];
            if next < ids.len() {
                base.extend(self.segment(
                    turn,
                    prompt,
                    SegmentOpts {
                        complete: true,
                        foldable: true,
                        open_tail: false,
                        native,
                    },
                ));
                start = next;
            } else {
                return match self.segment_variants(turn, prompt, native) {
                    TailVariants::Same(tail) => {
                        let mut fold = Vec::with_capacity(base.len() + tail.len());
                        fold.extend_from_slice(&base);
                        fold.extend_from_slice(&tail);
                        let mut complete = Vec::with_capacity(base.len() + tail.len());
                        complete.extend_from_slice(&base);
                        complete.extend_from_slice(&tail);
                        base.extend(tail);
                        (base, fold, complete)
                    }
                    TailVariants::FoldEqualsComplete { active, folded } => {
                        let mut fold = Vec::with_capacity(base.len() + folded.len());
                        fold.extend_from_slice(&base);
                        fold.extend_from_slice(&folded);
                        let mut complete = Vec::with_capacity(base.len() + folded.len());
                        complete.extend_from_slice(&base);
                        complete.extend(folded);
                        base.extend(active);
                        (base, fold, complete)
                    }
                    TailVariants::Distinct {
                        active,
                        fold: fold_tail,
                        complete: complete_tail,
                    } => {
                        let mut fold = Vec::with_capacity(base.len() + fold_tail.len());
                        fold.extend_from_slice(&base);
                        fold.extend(fold_tail);
                        let mut complete = Vec::with_capacity(base.len() + complete_tail.len());
                        complete.extend_from_slice(&base);
                        complete.extend(complete_tail);
                        base.extend(active);
                        (base, fold, complete)
                    }
                };
            }
        }
    }

    fn write_turn_variants(
        &self,
        out: &mut Vec<u8>,
        ids: &[usize],
        native: bool,
    ) -> serde_json::Result<()> {
        fn encode_slice_inner(items: &[Value], buf: &mut Vec<u8>) -> serde_json::Result<()> {
            buf.clear();
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    buf.push(b',');
                }
                serde_json::to_writer(&mut *buf, item)?;
            }
            Ok(())
        }

        fn write_joined_array(out: &mut Vec<u8>, base_inner: &[u8], tail_inner: &[u8]) {
            out.push(b'[');
            out.extend_from_slice(base_inner);
            if !base_inner.is_empty() && !tail_inner.is_empty() {
                out.push(b',');
            }
            out.extend_from_slice(tail_inner);
            out.push(b']');
        }

        fn write_variants_from_tail(
            out: &mut Vec<u8>,
            base_inner: &[u8],
            variants: TailVariants,
        ) -> serde_json::Result<()> {
            match variants {
                TailVariants::Same(tail) => {
                    let mut tail_buf = Vec::new();
                    encode_slice_inner(&tail, &mut tail_buf)?;
                    out.extend_from_slice(b"\"active\":");
                    write_joined_array(out, base_inner, &tail_buf);
                    out.extend_from_slice(b",\"fold\":");
                    write_joined_array(out, base_inner, &tail_buf);
                    out.extend_from_slice(b",\"complete\":");
                    write_joined_array(out, base_inner, &tail_buf);
                }
                TailVariants::FoldEqualsComplete { active, folded } => {
                    let mut tail_buf = Vec::new();
                    encode_slice_inner(&active, &mut tail_buf)?;
                    out.extend_from_slice(b"\"active\":");
                    write_joined_array(out, base_inner, &tail_buf);
                    encode_slice_inner(&folded, &mut tail_buf)?;
                    out.extend_from_slice(b",\"fold\":");
                    write_joined_array(out, base_inner, &tail_buf);
                    out.extend_from_slice(b",\"complete\":");
                    write_joined_array(out, base_inner, &tail_buf);
                }
                TailVariants::Distinct {
                    active,
                    fold,
                    complete,
                } => {
                    let mut tail_buf = Vec::new();
                    encode_slice_inner(&active, &mut tail_buf)?;
                    out.extend_from_slice(b"\"active\":");
                    write_joined_array(out, base_inner, &tail_buf);
                    encode_slice_inner(&fold, &mut tail_buf)?;
                    out.extend_from_slice(b",\"fold\":");
                    write_joined_array(out, base_inner, &tail_buf);
                    encode_slice_inner(&complete, &mut tail_buf)?;
                    out.extend_from_slice(b",\"complete\":");
                    write_joined_array(out, base_inner, &tail_buf);
                }
            }
            Ok(())
        }

        let Some(mut start) = ids.iter().position(|&i| self.metas[i].is_user) else {
            return write_variants_from_tail(out, &[], self.segment_variants(ids, 0, native));
        };
        let mut base = self.segment(
            &ids[..start],
            0,
            SegmentOpts {
                complete: true,
                foldable: true,
                open_tail: false,
                native,
            },
        );
        loop {
            let (next, prompt) = self.next_turn(ids, start);
            let turn = &ids[start..next];
            if next < ids.len() {
                base.extend(self.segment(
                    turn,
                    prompt,
                    SegmentOpts {
                        complete: true,
                        foldable: true,
                        open_tail: false,
                        native,
                    },
                ));
                start = next;
            } else {
                let mut base_buf = Vec::with_capacity(base.len().saturating_mul(64));
                encode_slice_inner(&base, &mut base_buf)?;
                return write_variants_from_tail(
                    out,
                    &base_buf,
                    self.segment_variants(turn, prompt, native),
                );
            }
        }
    }
}

/// Head and tail are separate spans: no process or conclusion crosses a gap.
pub(crate) fn plans<'a>(
    items: impl IntoIterator<Item = (&'a Value, bool)>,
    split: Option<usize>,
    native: bool,
) -> Value {
    let planner = Planner::from_items(items);
    let len = planner.metas.len();
    let ranges = match split {
        Some(n) => vec![(0, n.min(len)), (n.min(len), len)],
        None => vec![(0, len)],
    };
    let spans: Vec<Value> = ranges
        .into_iter()
        .filter(|(a, b)| a < b)
        .map(|(start, end)| {
            let ids: Vec<_> = (start..end).collect();
            let (active, fold, complete) = planner.turn_variants(&ids, native);
            json!({
                "start": start,
                "end": end,
                "active": active,
                "fold": fold,
                "complete": complete,
            })
        })
        .collect();
    json!({"version": 1, "spans": spans})
}

/// Byte-identical to `serde_json::to_writer(out, &plans(items, split, native))`,
/// encoding the shared historical `base` prefix of each span once instead of
/// deep-cloning `base` twice and serializing it three times.
pub(crate) fn write_plans<'a>(
    out: &mut Vec<u8>,
    items: impl IntoIterator<Item = (&'a Value, bool)>,
    split: Option<usize>,
    native: bool,
) -> serde_json::Result<()> {
    let planner = Planner::from_items(items);
    let len = planner.metas.len();
    let mut ranges = [(0usize, 0usize); 2];
    let range_count = match split {
        Some(n) => {
            let mid = n.min(len);
            ranges[0] = (0, mid);
            ranges[1] = (mid, len);
            2
        }
        None => {
            ranges[0] = (0, len);
            1
        }
    };
    out.extend_from_slice(b"{\"version\":1,\"spans\":[");
    let mut first_span = true;
    for &(start, end) in &ranges[..range_count] {
        if start >= end {
            continue;
        }
        if !first_span {
            out.push(b',');
        }
        first_span = false;
        out.extend_from_slice(b"{\"start\":");
        serde_json::to_writer(&mut *out, &start)?;
        out.extend_from_slice(b",\"end\":");
        serde_json::to_writer(&mut *out, &end)?;
        out.push(b',');
        let ids: Vec<_> = (start..end).collect();
        planner.write_turn_variants(out, &ids, native)?;
        out.push(b'}');
    }
    out.extend_from_slice(b"]}");
    Ok(())
}

/// Runs at the provider's publication point, before fan-out to browser streams.
pub(crate) fn native_snapshot(source: &str, mut snapshot: Value) -> Value {
    let Some(items) = snapshot["raw"]["items"].as_array() else {
        return snapshot;
    };
    let rows: Vec<_> = items.iter().collect();
    snapshot["raw"]["presentation"] = native_plan(source, &snapshot["raw"], &rows);
    snapshot
}

pub(crate) fn native_plan(source: &str, raw: &Value, items: &[&Value]) -> Value {
    let messages: Vec<_> = items
        .iter()
        .copied()
        .filter(|m| {
            !(source == "kiro"
                && role(m) == "system"
                && (m["kind"] == "compact" || m["type"] == "compact"))
                && !(source == "agy" && role(m) == "system" && m["native_type"] == "checkpoint")
        })
        .collect();
    let complete = raw["running"] != true && !nonempty(&raw["requests"]);
    let ids: Vec<_> = (0..messages.len()).collect();
    let planner = Planner::from_items(messages.iter().map(|&m| (m, false)));
    let mut span = json!({"start": 0, "end": messages.len()});
    span[if complete { "complete" } else { "active" }] =
        json!(planner.turns(&ids, complete, complete, true));
    let mut presentation = json!({"version": 1, "spans": [span]});
    presentation["ids"] = json!(messages.iter().map(|m| text(&m["id"])).collect::<Vec<_>>());
    presentation
}
