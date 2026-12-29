//! Checked native record parsing, inherited prefix resolution, and view assembly.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use super::super::{
    Candidate, FileStamp, NativeScope, RewindTarget, SessionError, claude_agent_of, history,
    native_input, providers, records, restamp, scope, timestamp,
};
use super::cache::{Dependencies, Prefix, PrefixCache, PrefixEntry, Retired, ViewRequest};
use super::encoded::{self, EncodedEvents};
use super::select::semantic_anchor;
use super::snapshot::{Event, Parsed, View, ViewParts, accounted_bytes, encode_events};
use crate::metadata::TimelinePin;

/// Which pin a parsed file must carry: the leaf's exact display pin, or any
/// (an owner consulted only for its native identity).
#[derive(Clone, Copy)]
pub(super) enum Pin<'a> {
    Exact(Option<&'a TimelinePin>),
    Any,
}

/// Where a parsed leaf/owner comes from during one build, with its
/// serialized-message size (computed once per parse).
pub(super) trait FileSource {
    fn file(
        &mut self,
        candidate: Candidate,
        pin: Pin<'_>,
    ) -> Result<(Arc<Parsed>, usize), SessionError>;
    /// Whether this build keeps serialized message bytes for hot reads.
    fn retains(&self) -> bool;
}

/// Re-read exactly the frozen committed prefix of a parsed entry with the same
/// checked reader used for inherited prefixes; a byte mismatch is a retry, not
/// permission to validate against a different version than the one displayed.
pub(crate) fn committed_records(parsed: &Parsed) -> Result<Vec<(Value, u64)>, SessionError> {
    let candidate = &parsed.candidate;
    let Some(expected) = candidate.data_stamp() else {
        return Ok(Vec::new());
    };
    let cut = parsed.committed as u64;
    let mut reader =
        native_input::CheckedNative::open_prefix(&candidate.root, &candidate.data, expected, cut)?;
    let mut decoder = records::Decoder::cold();
    let index = records::scan_native_records(&mut reader, &mut decoder, None, candidate)?;
    reader.finish()?;
    if index.committed() != cut
        || index.prefix_hash(cut) != Some(parsed.prefix_hash(parsed.committed))
    {
        return Err(SessionError::new(503, "会话在校验期间变化，请重试"));
    }
    let batch = decoder.finish(parsed.committed);
    if let Some(error) = batch.error {
        return Err(SessionError::new(501, error));
    }
    Ok(batch.records)
}

/// Validate an operator-chosen Claude node against this parsed main session
/// and return the tip to pin plus the boundary it applies to. Reads native
/// bytes only; persisting the pin is the caller's step, and nothing here
/// signals the CLI.
pub(crate) fn claude_rewind_target(
    parsed: &Parsed,
    target: &str,
) -> Result<RewindTarget, SessionError> {
    if parsed.candidate.source != "claude" || !claude_agent_of(&parsed.candidate).is_empty() {
        return Err(SessionError::new(400, "这不是 Claude 主会话"));
    }
    if let Some(error) = parsed.raw_error.as_ref().or(parsed.unsupported.as_ref()) {
        return Err(SessionError::new(501, error.clone()));
    }
    let records = committed_records(parsed)?;
    let tip = providers::claude_pin_target(&records, target).map_err(|error| match error {
        providers::PinTargetError::Unknown => {
            SessionError::new(404, "目标不是这个 Claude 会话的记录节点")
        }
        providers::PinTargetError::Inactive => {
            SessionError::new(409, "目标不在当前 Claude 时间线上，无法固定显示")
        }
        providers::PinTargetError::NoParent => {
            SessionError::new(409, "首条消息之前没有可固定显示的时间线")
        }
        providers::PinTargetError::Unsupported(reason) => SessionError::new(501, reason),
    })?;
    Ok(RewindTarget {
        tip,
        stale_end: parsed.committed as u64,
    })
}

fn read_bounded_limit(
    root: &std::path::Path,
    path: &std::path::Path,
    expected: &FileStamp,
) -> Result<Vec<u8>, SessionError> {
    use std::io::Read;
    let mut file = native_input::CheckedNative::open(root, path, expected)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|_| SessionError::new(503, "会话文件读取失败"))?;
    file.finish()?;
    Ok(bytes)
}

pub(crate) fn read_native_input(
    candidate: &Candidate,
    decoder: &mut records::Decoder,
    probe: Option<u64>,
) -> Result<native_input::RawIndex, SessionError> {
    let Some(expected) = candidate.data_stamp() else {
        return records::scan_records(&b""[..], decoder, probe);
    };
    let mut reader = native_input::CheckedNative::open(&candidate.root, &candidate.data, expected)?;
    let index = records::scan_native_records(&mut reader, decoder, probe, candidate)?;
    reader.finish()?;
    Ok(index)
}

/// Stream ONE candidate file into an immutable [`Parsed`]. `previous` is the
/// last parse of the same file (same stamp lineage) whose ASTs may be reused
/// after full old-prefix digest verification; `cache` retains the resulting
/// ASTs for the next extension. The candidate's stamps are verified again
/// after reading: a change during the read is 503, never a partial snapshot.
pub(crate) fn parse_candidate(
    candidate: Candidate,
    previous: Option<&Parsed>,
    cache: &mut records::RecordCache,
    pin: Option<TimelinePin>,
) -> Result<Parsed, SessionError> {
    parse_candidate_retaining(candidate, previous, cache, pin, true)
}

/// `parse_candidate`, encoding details/checkpoints only when `retain`.
/// Otherwise the parse is search-only and must never back a ViewSnapshot.
pub(crate) fn parse_candidate_retaining(
    candidate: Candidate,
    previous: Option<&Parsed>,
    cache: &mut records::RecordCache,
    pin: Option<TimelinePin>,
    retain: bool,
) -> Result<Parsed, SessionError> {
    let (record_batch, raw_index) =
        cache.decode_input(&candidate, previous, |decoder, probe| {
            read_native_input(&candidate, decoder, probe)
        })?;
    let summary = candidate
        .summary
        .as_ref()
        .map(|path| {
            let bytes = read_bounded_limit(
                &candidate.root,
                path,
                candidate.summary_stamp().expect("summary stamp"),
            )?;
            serde_json::from_slice::<Value>(&bytes)
                .map_err(|_| SessionError::new(503, "会话或子代理元数据尚不是完整有效的 JSON"))
        })
        .transpose()?;
    if candidate.source == "grok" {
        providers::validate_grok_summary(summary.as_ref().expect("Grok summary"))
            .map_err(|reason| SessionError::new(503, reason))?;
    }
    if restamp(&candidate)? != candidate {
        return Err(SessionError::new(503, SessionError::CHANGED_DURING_READ));
    }
    let committed = raw_index.committed() as usize;
    let records = &record_batch.records;
    let mut unsupported = record_batch.error.clone();
    let uid = candidate.uid.clone();
    // Grok falls back to chat mtime, or summary mtime if chat is absent;
    // this is metadata fallback only, never a fictional chat file version.
    let fallback = timestamp(
        candidate
            .data_stamp()
            .or_else(|| candidate.summary_stamp())
            .expect("candidate stamp")
            .modified,
    );
    let agent = claude_agent_of(&candidate);
    // A pin only ever changes the pure Claude parse options; the native file
    // and the CLI are untouched, and supersession by later native records is
    // reported in `timeline_pin`, never applied silently.
    let pin = pin.filter(|_| candidate.source == "claude" && agent.is_empty());
    let outcome = pin
        .as_ref()
        .map(|pin| providers::claude_pin(records, &pin.tip, pin.stale_end));
    let mut options = providers::ParseOptions {
        agent: &agent,
        declared_tip: outcome
            .as_ref()
            .and_then(|outcome| outcome.declared_tip.as_deref()),
        abandoned_after: outcome
            .as_ref()
            .map_or(0, |outcome| outcome.abandoned_after),
        // Lines the scanner skipped are a whole-file note the
        // projection cannot see in `records`.
        invalid_lines: record_batch.invalid,
        unretained: !retain,
        previous_events: None,
    };
    // A probe survives decode_input only if an exact published AST entry
    // was reused and the entire committed prefix matched. A failed probe
    // is discarded by RecordCache's cold restart; no new fingerprint or
    // sampled-header evidence is needed here.
    let verified_previous = previous.filter(|previous| {
        previous.unsupported.is_none()
            && previous.raw_error.is_none()
            && raw_index.probe_digest() == Some(previous.raw_index.committed_digest())
    });
    let (mut meta, events, provider_error, append_projection) = if candidate.source == "agy"
        && retain
        && record_batch.sidecars.is_empty()
        && options.agent.is_empty()
        && options.declared_tip.is_none()
        && options.abandoned_after == 0
    {
        // Metadata/options changes conservatively rebuild even when the native bytes did not change.
        let prefix = verified_previous
            .filter(|previous| {
                previous.pin == pin
                    && previous.candidate.summary_stamp() == candidate.summary_stamp()
            })
            .and_then(|previous| {
                previous
                    .append_projection
                    .as_ref()
                    .map(|state| providers::ProjectionPrefix {
                        state,
                        events: &previous.events,
                        committed: previous.committed as u64,
                    })
            });
        providers::parse_agy_append(records, summary.as_ref(), &fallback, options, prefix)
    } else {
        options.previous_events = verified_previous
            .filter(|previous| previous.encoded.ordered())
            .map(|previous| (previous.events.as_slice(), previous.committed as u64));
        let (meta, events, error) = providers::parse_options_with_media(
            candidate.source,
            &candidate.path,
            records,
            summary.as_ref(),
            &fallback,
            options,
            &record_batch.sidecars,
        );
        (meta, events, error, None)
    };
    if let (Some(pin), Some(outcome)) = (&pin, &outcome) {
        meta["timeline_pin"] = json!({
            "target": pin.target, "tip": pin.tip, "stale_end": pin.stale_end,
            "pinned_at": pin.pinned_at, "retired": outcome.retired.is_some(),
            "native_rewind": false,
        });
        if pin.cli {
            meta["timeline_pin"]["cli"] = json!(true);
        }
        if let Some(retired) = outcome.retired {
            meta["timeline_pin"]["retired_reason"] = json!(retired.code());
            meta["timeline_pin"]["retired_message"] = json!(retired.message());
        }
    }
    let raw_error = unsupported.clone();
    if unsupported.is_none() {
        unsupported = provider_error
    }
    meta["uid"] = json!(uid);
    meta["source"] = json!(candidate.source);
    meta["path"] = json!(super::super::path_text(&candidate.path));
    meta["size"] = json!(raw_index.length());
    if candidate.source == "grok" {
        if retain {
            // The whole session directory, like the row.
            meta["size"] = json!(
                super::super::index::directory_size(&candidate.root, &candidate.path)
                    .unwrap_or_else(|| {
                        candidate.stamps.iter().map(|stamp| stamp.size).sum::<u64>()
                    })
            );
        }
        meta["chat_exists"] = json!(candidate.data_stamp().is_some());
    }
    meta["supported"] = json!(unsupported.is_none());
    // A hard failure is the only warning of an unsupported row; a supported row
    // keeps the provider's non-fatal notes (unknown kinds skipped).
    meta["migration_warnings"] = match &unsupported {
        Some(reason) => json!([reason]),
        None => meta["migration_warnings"]
            .as_array()
            .cloned()
            .map(Value::Array)
            .unwrap_or_else(|| json!([])),
    };
    // One serialization pass: the retained hot-read bytes, the committed
    // semantic digest and the LRU accounting. A previous parse of the same
    // file (an append) lends the bytes of every message it left unchanged.
    // Cold search consumes semantic text only. Serializing large tool output,
    // discovering its image references and hashing detail checkpoints would
    // scan it again despite none of it being searchable. Such parses stay
    // private to search_text and never become a ViewSnapshot or cached file.
    let encoded = if retain {
        encode_events(
            &events,
            true,
            previous.map(|previous| encoded::Previous {
                events: &previous.events,
                encoded: &previous.encoded,
            }),
        )?
    } else {
        EncodedEvents::default()
    };
    let (native_id, _declared) = if !retain {
        (
            Err(SessionError::new(501, "搜索投影不提供原生操作范围")),
            Vec::new(),
        )
    } else if candidate.source == "grok" {
        scope::grok_native_identity(summary.as_ref())
    } else if candidate.source == "kiro" {
        scope::kiro_native_identity(summary.as_ref())
    } else if matches!(candidate.source, "opencode" | "agy") {
        scope::summary_native_identity(summary.as_ref().map(|summary| &summary["session"]["id"]))
    } else {
        scope::native_identity(candidate.source, records)
    };
    cache.retain(candidate.clone(), record_batch);
    let append_projection = if retain && unsupported.is_none() {
        append_projection
    } else {
        None
    };
    let mut parsed = Parsed {
        native_id,
        candidate,
        raw_index,
        committed,
        meta,
        events,
        encoded,
        unsupported,
        raw_error,
        pin,
        append_projection,
    };
    if retain {
        parsed.meta["cursor"] = json!({
            "end": committed, "head": parsed.head(committed),
            "anchor": semantic_anchor(&history::native_identity(&parsed, &agent), &parsed, committed),
        });
    }
    Ok(parsed)
}

pub(super) fn validate_request(request: &ViewRequest) -> Result<(), SessionError> {
    if request.uid.is_empty() {
        return Err(SessionError::new(404, "会话不存在"));
    }
    if request.selected.is_some() != !request.agent.is_empty() {
        return Err(SessionError::new(404, "子代理不存在或不属于此主会话"));
    }
    if let Some(selected) = &request.selected
        && selected.source != request.owner.source
    {
        return Err(SessionError::new(409, "子代理与主会话的数据源不一致"));
    }
    Ok(())
}

/// The pin applies to the parsed leaf only when it is a Claude main session.
pub(super) fn leaf_pin(request: &ViewRequest, leaf: &Candidate) -> Option<TimelinePin> {
    if request.agent.is_empty() && leaf.source == "claude" && claude_agent_of(leaf).is_empty() {
        request.pin.clone()
    } else {
        None
    }
}

/// View metadata from the published owner row: `session_view`
/// for an agent, the row itself for the main transcript. The
/// row's `migration_warnings` come from the head/tail summary; the detail
/// merges the projection's whole-file notes into them.
pub(super) fn view_meta(request: &ViewRequest, parsed: &Parsed) -> Result<Value, SessionError> {
    let mut meta = request.row.clone();
    if !meta.is_object() {
        return Err(SessionError::new(500, "会话行不是对象"));
    }
    for field in [
        "background_logs",
        "background_commands",
        "background_timers",
    ] {
        if let Some(value) = parsed.meta.get(field) {
            meta[field] = value.clone();
        }
    }
    if request.agent.is_empty() {
        if parsed.candidate.source == "codebuddy"
            && let (Ok(sid), Some(cwd)) = (&parsed.native_id, parsed.meta["cwd"].as_str())
        {
            meta["background_timers"] = json!(providers::codebuddy::background_timers(
                std::path::Path::new(cwd),
                sid,
            ));
        }
        if parsed.meta["timeline_pin"].is_object() {
            meta["timeline_pin"] = parsed.meta["timeline_pin"].clone();
        }
        meta["migration_warnings"] = parsed_warnings(parsed);
        return Ok(meta);
    }
    let item = meta["agent_items"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|item| item["id"] == request.agent)
        .cloned()
        .ok_or_else(|| SessionError::new(404, "子代理不存在或不属于此主会话"))?;
    meta["parent_title"] = meta["title"].clone();
    meta["sid"] = item["id"].clone();
    meta["agent_id"] = item["id"].clone();
    meta["agent_type"] = item["type"].clone();
    meta["title"] = item["title"].clone();
    if request.owner.source == "kiro" {
        meta["subagent_status"] = parsed.meta["subagent_status"].clone();
    }
    for field in [
        "path",
        "cwd",
        "model",
        "created",
        "updated",
        "size",
        "supported",
        "migration_warnings",
    ] {
        if let Some(value) = item.get(field) {
            meta[field] = value.clone()
        }
    }
    meta["migration_warnings"] = parsed_warnings(parsed);
    let object = meta.as_object_mut().expect("metadata object");
    object.remove("cursor");
    // A display pin applies to the main transcript only, never to a
    // subagent view projected from its own sidecar file.
    object.remove("timeline_pin");
    Ok(meta)
}

/// Authoritative whole-file non-fatal notes from the completed projection.
/// Replaces head/tail summary notes so stale warnings cleared by a full parse
/// never linger on the opened detail view.
fn parsed_warnings(parsed: &Parsed) -> Value {
    parsed.meta["migration_warnings"]
        .as_array()
        .cloned()
        .map(Value::Array)
        .unwrap_or_else(|| json!([]))
}

pub(super) struct Built {
    pub(super) view: View,
    pub(super) owner: Option<Arc<Parsed>>,
    pub(super) prefixes: Vec<Prefix>,
    pub(super) inherited_encoded: usize,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build(
    request: &ViewRequest,
    deps: &dyn Dependencies,
    files: &mut dyn FileSource,
    prefix_cache: Option<&Mutex<PrefixCache>>,
    owner: Candidate,
    selected: Option<Candidate>,
    pin: Option<TimelinePin>,
    old_prefixes: Option<&[Prefix]>,
    old_inherited: Option<(Arc<Vec<Event>>, Arc<EncodedEvents>)>,
    include_native_scope: bool,
) -> Result<Built, SessionError> {
    let leaf = selected.clone().unwrap_or_else(|| owner.clone());
    let (parsed, _) = files.file(leaf, Pin::Exact(pin.as_ref()))?;
    let owner_parsed = if include_native_scope && request.requires_owner_history() {
        Some(files.file(owner, Pin::Any)?.0)
    } else {
        None
    };
    if let Some(error) = parsed.raw_error.as_ref().or(parsed.unsupported.as_ref()) {
        return Err(SessionError::new(501, error.clone()));
    }
    // Search consumes only the leaf's semantic text and inherited prefixes.
    // Reading the full owner for every sidecar would multiply cold-search I/O;
    // transient search views are never used to authorize native operations.
    let native_scope = match (
        include_native_scope,
        selected.is_some(),
        owner_parsed.as_deref(),
    ) {
        (true, true, None) => Err(SessionError::new(
            501,
            "主会话历史不可读取，子代理只提供历史视图",
        )),
        (true, _, owner) => native_scope(request, owner.unwrap_or(&parsed), &parsed),
        (false, _, _) => Err(SessionError::new(501, "搜索投影不提供原生操作范围")),
    };
    // Inherited fixed prefixes: reuse the previous chain only when the leaf
    // still declares the same direct parent/cut and every parent file still
    // carries exactly the stamp it was read with (deepest ancestor first).
    let declared = history::history_link(parsed.candidate.source, &parsed.meta)?
        .map(|(sid, cut)| (sid.to_owned(), cut));
    let reusable = old_prefixes.filter(|prefixes| {
        declared == prefixes.last().map(|p| (p.thread.clone(), p.cut))
            && prefixes
                .iter()
                .all(|prefix| restamp(&prefix.candidate).is_ok_and(|now| now == prefix.candidate))
    });
    let (prefixes, inherited, inherited_encoded) = match (reusable, old_inherited) {
        (Some(prefixes), Some((inherited, encoded))) => (
            prefixes
                .iter()
                .map(|prefix| Prefix {
                    child: prefix.child.clone(),
                    base: prefix.base.clone(),
                    thread: prefix.thread.clone(),
                    candidate: prefix.candidate.clone(),
                    cut: prefix.cut,
                    digest: prefix.digest.clone(),
                })
                .collect::<Vec<_>>(),
            inherited,
            encoded,
        ),
        _ => {
            let mut chain = Chain {
                deps,
                cache: prefix_cache,
                segments: Vec::new(),
                raw_bytes: 0,
                prefixes: Vec::new(),
                seen: BTreeSet::from([parsed.candidate.uid.clone()]),
            };
            chain.inherit(parsed.candidate.source, &parsed.meta, &parsed.candidate.uid)?;
            let prefixes = std::mem::take(&mut chain.prefixes);
            let inherited = chain.inherited();
            let encoded = Arc::new(if files.retains() {
                encode_events(inherited.as_slice(), true, None)?
            } else {
                EncodedEvents::default()
            });
            (prefixes, inherited, encoded)
        }
    };
    let inherited_bytes = accounted_bytes(&inherited_encoded, inherited.iter());
    let digests = prefixes
        .iter()
        .map(|prefix| prefix.digest.clone())
        .collect::<Vec<_>>();
    let identity =
        history::inherited_identity(history::native_identity(&parsed, &request.agent), digests);
    let meta = if files.retains() {
        view_meta(request, &parsed)?
    } else if !request.row.is_object() {
        return Err(SessionError::new(500, "会话行不是对象"));
    } else if !request.agent.is_empty()
        && !request.row["agent_items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["id"] == request.agent))
    {
        return Err(SessionError::new(404, "子代理不存在或不属于此主会话"));
    } else {
        Value::Null
    };
    let mut sources = vec![parsed.candidate.clone()];
    sources.extend(prefixes.iter().map(|prefix| prefix.candidate.clone()));
    let mut dependencies = BTreeSet::from([request.uid.clone()]);
    dependencies.insert(parsed.candidate.uid.clone());
    for prefix in &prefixes {
        dependencies.insert(prefix.candidate.uid.clone());
    }
    Ok(Built {
        view: View::new(ViewParts {
            parsed,
            meta,
            inherited,
            inherited_encoded,
            identity,
            native_scope,
            sources,
            dependencies: dependencies.into_iter().collect(),
        }),
        owner: owner_parsed,
        prefixes,
        inherited_encoded: inherited_bytes,
    })
}

/// Identity of the selected view: Claude sidecar `sessionId`
/// is compared with the owner's, Codex agents carry their own thread id.
fn native_scope(
    request: &ViewRequest,
    owner: &Parsed,
    selected: &Parsed,
) -> Result<NativeScope, SessionError> {
    let source = owner.candidate.source;
    if source == "kiro" && !request.agent.is_empty() {
        return Err(SessionError::new(
            501,
            "Kiro 子代理只提供历史视图，不是可独立控制的原生会话",
        ));
    }
    if source != selected.candidate.source
        || !matches!(
            source,
            "claude"
                | "codex"
                | "grok"
                | "opencode"
                | "agy"
                | "kiro"
                | "codebuddy"
                | "droid"
                | "omp"
        )
    {
        return Err(SessionError::new(501, "此数据源尚不支持原生操作范围"));
    }
    for parsed in [owner, selected] {
        if let Some(error) = parsed.raw_error.as_ref().or(parsed.unsupported.as_ref()) {
            return Err(SessionError::new(501, error.clone()));
        }
    }
    let owner_id = owner.native_id.as_ref().map_err(Clone::clone)?;
    let selected_id = selected.native_id.as_ref().map_err(Clone::clone)?;
    if source == "claude" && owner_id != selected_id {
        return Err(SessionError::new(
            409,
            "Claude 子代理声明的会话 ID 与主会话不一致",
        ));
    }
    Ok(NativeScope {
        source: source.to_owned(),
        uid: request.uid.clone(),
        session_id: if source == "claude" {
            owner_id
        } else {
            selected_id
        }
        .clone(),
        agent_id: (!request.agent.is_empty()).then(|| request.agent.clone()),
    })
}

/// Walks Codex `history_base` chains through the caller's index, reading each
/// parent's fixed prefix `[0, cut)` through its own checked handle. Prefixes
/// are reparsed independently: filtering a parent's full tail by offset would
/// retain later rollback/interrupt edits to earlier messages.
struct Chain<'a> {
    deps: &'a dyn Dependencies,
    cache: Option<&'a Mutex<PrefixCache>>,
    /// Projected prefixes, deepest ancestor first, already at physical end 0.
    segments: Vec<Arc<Vec<Event>>>,
    raw_bytes: usize,
    prefixes: Vec<Prefix>,
    seen: BTreeSet<String>,
}

impl Chain<'_> {
    /// The inherited events: one parent's prefix is shared as-is, a deeper
    /// chain is concatenated once.
    fn inherited(mut self) -> Arc<Vec<Event>> {
        match self.segments.len() {
            0 => Arc::new(Vec::new()),
            1 => self.segments.pop().expect("one segment"),
            _ => Arc::new(
                self.segments
                    .iter()
                    .flat_map(|segment| segment.iter().cloned())
                    .collect(),
            ),
        }
    }

    /// `[0, cut)` of `candidate` projected: from the shared cache when it holds
    /// exactly this stamp, else parsed now (and retained for the next fork).
    fn prefix(
        &self,
        candidate: &Candidate,
        sid: &str,
        cut: usize,
    ) -> Result<(Value, Arc<Vec<Event>>, String), SessionError> {
        let eviction = if let Some(cache) = self.cache {
            let mut cache = cache
                .lock()
                .map_err(|_| SessionError::new(500, "继承历史缓存锁不可用"))?;
            if let Some(hit) = cache.get(candidate, cut) {
                return Ok(hit);
            }
            Some(cache.eviction)
        } else {
            None
        };
        let (meta, events, digest) = parse_prefix(candidate, sid, cut)?;
        let events = Arc::new(
            events
                .into_iter()
                .map(|event| Event {
                    end: 0,
                    message: event.message,
                    media: event.media,
                })
                .collect::<Vec<_>>(),
        );
        if let Some(cache) = self.cache {
            // Byte accounting only: the prefix cache keeps events, not their bytes.
            let encoded = accounted_bytes(&encode_events(&events, false, None)?, events.iter());
            // Restamp outside the lock; an eviction during the read also
            // vetoes admission, even if the path was recreated with old bytes.
            let current = restamp(candidate)? == *candidate;
            let entry = PrefixEntry {
                candidate: candidate.clone(),
                meta: meta.clone(),
                events: events.clone(),
                digest: digest.clone(),
                encoded,
                used: Instant::now(),
            };
            let mut retired = Retired::default();
            if let Ok(mut cache) = cache.lock()
                && current
                && Some(cache.eviction) == eviction
            {
                cache.insert(cut, entry, &mut retired);
            }
        }
        Ok((meta, events, digest))
    }

    fn inherit(&mut self, source: &str, meta: &Value, child: &str) -> Result<(), SessionError> {
        let Some((sid, cut)) = history::history_link(source, meta)? else {
            return Ok(());
        };
        let candidate = self
            .deps
            .thread_from("codex", sid, child, &meta["history_base"])?;
        let uid = candidate.uid.clone();
        if !self.seen.insert(uid.clone()) {
            return Err(SessionError::new(501, "分叉历史依赖存在循环"));
        }
        let candidate = restamp(&candidate)?;
        self.raw_bytes = self
            .raw_bytes
            .checked_add(cut)
            .ok_or_else(|| SessionError::new(413, "继承历史预算溢出"))?;
        let (candidate, (prefix_meta, prefix_events, digest)) =
            match self.prefix(&candidate, sid, cut) {
                // A parent appended between the index's stat and this open is an
                // ordinary append of an unrelated tail: read it once more with
                // its current stamp before reporting a retry.
                Err(error) if error.status == 503 => {
                    let fresh = restamp(&candidate)?;
                    if fresh == candidate {
                        return Err(error);
                    }
                    let parsed = self.prefix(&fresh, sid, cut)?;
                    (fresh, parsed)
                }
                other => (candidate, other?),
            };
        // Zero is an empty prefix, not permission to include grandparents.
        if cut > 0 {
            self.inherit(candidate.source, &prefix_meta, &uid)?;
            self.segments.push(prefix_events);
        }
        self.prefixes.push(Prefix {
            child: child.to_owned(),
            base: meta["history_base"].clone(),
            thread: sid.to_owned(),
            digest: json!([uid, cut, digest]),
            candidate,
            cut,
        });
        Ok(())
    }
}

/// Read and project exactly `[0, cut)` of a parent candidate. The scan itself
/// proves the cut is a committed LF boundary and yields its prefix digest;
/// the parent's tail is never read, so its later edits cannot leak in.
fn parse_prefix(
    candidate: &Candidate,
    sid: &str,
    cut: usize,
) -> Result<(Value, Vec<Event>, String), SessionError> {
    let unsupported = |message: &str| SessionError::new(501, message.to_owned());
    let expected = candidate
        .data_stamp()
        .ok_or_else(|| unsupported("父历史缺少原生输入"))?;
    if cut as u64 > expected.size {
        return Err(unsupported("父历史固定前缀超出完整原生数据范围"));
    }
    if cut == 0 {
        return Ok((Value::Null, Vec::new(), format!("{:x}", Sha1::digest([]))));
    }
    let mut reader = native_input::CheckedNative::open_prefix(
        &candidate.root,
        &candidate.data,
        expected,
        cut as u64,
    )?;
    let mut decoder = records::Decoder::cold();
    let index = records::scan_native_records(&mut reader, &mut decoder, None, candidate)?;
    reader.finish()?;
    if index.committed() != cut as u64 {
        return Err(unsupported("父历史固定前缀不在完整 JSONL 行边界"));
    }
    let digest = index
        .prefix_hash(cut as u64)
        .expect("committed cut is a checkpoint");
    let batch = decoder.finish(cut);
    if let Some(error) = batch.error {
        return Err(unsupported(&format!("父历史前缀不受支持：{error}")));
    }
    let records = batch.records;
    let fallback = timestamp(expected.modified);
    let (meta, events, error) = providers::parse_with_media(
        candidate.source,
        &candidate.path,
        &records,
        None,
        &fallback,
        &batch.sidecars,
    );
    if let Some(error) = error {
        return Err(unsupported(&format!("父历史固定前缀不受支持：{error}")));
    }
    let parsed_sid = meta["sid"].as_str().unwrap_or("");
    let physical_id =
        super::super::index::codex_rollout_id(&candidate.data, parsed_sid).unwrap_or(parsed_sid);
    if physical_id != sid {
        return Err(unsupported("父历史固定前缀不包含相同线程身份"));
    }
    Ok((meta, events, digest))
}
