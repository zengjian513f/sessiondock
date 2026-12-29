//! Ownership and fork graph over row summaries.
//!
//! Summaries are the only input: Claude sidecars belong to the main
//! transcript named by their path, Codex subagent rollouts to the thread
//! their header declares. Two Codex fork relations are kept apart:
//!
//! - the *physical* chain (`history_base`): the fixed prefix an open reads
//!   and the catalog validates; its cut must end on a line boundary of an
//!   indexed main file (KEEP: 501/503/413 mark the row unsupported);
//! - the *logical* lineage (`forked_from_id`): the row is decorated
//!   with (`root_sid`, `fork_depth`, `created`, `title`, `size`); a
//!   missing parent just ends it, nothing here is an error.
//!
//! An agent whose owner is not indexed is no row at all;
//! ambiguous ids, ownership cycles and depth overflow stay visible
//! `supported:false` rows with the same warning text as today. Healthy
//! agents are reachable only as `agent_items` of their owner, each with
//! `active` (native turn state reconciled with the owner's explicit
//! stop evidence in `agent_stops`).
//!
//! A Claude main row whose tail names a `continued-in` session carries
//! `continued_in` = the uid of the main Claude row with that sid (`by_sid`
//! over the rows in path order,
//! the last one wins, a self-reference is dropped); absent when unindexed.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};

use super::agent_stops::{Stops, claude_active};
use super::summary::owner_path;
use super::{CandidateRef, Candidates};
use crate::sessions::{NativeScope, SessionError, path_text};

/// What the index learned about a parent's fixed-prefix cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CutCheck {
    /// `cut == 0` or the byte before `cut` is a LF.
    Boundary,
    NotBoundary,
    /// The parent file is shorter than `cut`.
    BeyondEnd,
    /// The parent could not be read at that offset (changed or vanished).
    Unreadable,
}

/// Native-scope provenance of one physical entry for the runtime catalog.
#[derive(Clone, Debug)]
pub struct CatalogSeed {
    pub uid: String,
    pub source: &'static str,
    pub declared_ids: Vec<String>,
    pub scope: Result<NativeScope, SessionError>,
    pub subagent: bool,
}

pub struct Built {
    /// Freshly built top-level rows `(uid, standalone, row)` not satisfied by
    /// `reuse` (owned agents are folded into `agent_items`, orphan agents are absent).
    pub fresh_rows: Vec<(String, bool, Value)>,
    /// Standalone top-level uids whose previous row/bytes were reused unchanged.
    pub reused_uids: Vec<String>,
    /// Agent uid → root owner uid, for healthy agents only.
    pub owners: BTreeMap<String, String>,
    /// Agent uid → why it has no owner (409 ambiguous id, 501 broken or
    /// missing relation, 413 depth); the code an open of that uid answers
    /// with. Orphans (owner not indexed) are only here, never in `fresh_rows`.
    pub agent_errors: BTreeMap<String, SessionError>,
    pub catalog: im::OrdMap<String, Arc<CatalogSeed>>,
    pub rollouts: BTreeMap<String, Vec<String>>,
}

fn unsupported(message: impl Into<String>) -> SessionError {
    SessionError::new(501, message)
}

pub(super) const MISSING_INITIAL_ROLLOUT: &str =
    "Codex 最早的历史文件不在已配置索引中，无法读取继承历史";

/// A rotated native file can still identify its thread when its initial
/// rollout is gone. Its own UUID cannot substitute for that missing prefix.
fn inherits_initial_rollout(entry: &CandidateRef, sid: &str) -> bool {
    entry.summary.sid == sid
        && entry.summary.agent.is_none()
        && entry.codex_rollout_id().is_some_and(|id| id != sid)
        && entry.summary.codex.as_ref().is_some_and(|meta| {
            meta.history_base["thread_id"].as_str() == Some(sid)
                && meta.history_base["end_byte_offset"].is_u64()
                && meta.history_base["end_ordinal_exclusive"]
                    .as_u64()
                    .is_some_and(|end| Some(end) == meta.start_ordinal)
        })
}

/// Called only after an exact lookup of the immutable UUID found no entry.
pub(super) fn missing_initial_rollout(
    entries: &Candidates,
    child: &str,
    sid: &str,
) -> Option<SessionError> {
    entries
        .get(child)
        .filter(|entry| inherits_initial_rollout(entry, sid))
        .map(|_| unsupported(MISSING_INITIAL_ROLLOUT))
}

pub fn mark_unsupported(row: &mut Value, message: &str) {
    row["supported"] = json!(false);
    if !row["migration_warnings"].is_array() {
        row["migration_warnings"] = json!([]);
    }
    let warnings = row["migration_warnings"]
        .as_array_mut()
        .expect("array above");
    if !warnings.iter().any(|warning| warning == message) {
        warnings.push(json!(message));
    }
    if let Some(object) = row.as_object_mut() {
        object.remove("cursor");
    }
}

/// Why an agent has no owner.
#[derive(Clone)]
enum Unowned {
    /// The owner is not indexed at all: such an agent is never listed,
    /// so it is no row, only the typed error an open by uid answers with.
    Missing(SessionError),
    /// Ambiguous owner, cycle or depth: a visible `supported:false` row.
    Broken(SessionError),
}

impl Unowned {
    fn into_error(self) -> SessionError {
        match self {
            Self::Missing(error) | Self::Broken(error) => error,
        }
    }
}

struct Agent {
    id: String,
    title: String,
    kind: String,
    owner: Result<String, Unowned>,
}

/// Non-subagent Codex entries by native sid.
pub(super) fn mains_by_sid(entries: &Candidates) -> BTreeMap<&str, Vec<&CandidateRef>> {
    let mut mains: BTreeMap<&str, Vec<&CandidateRef>> = BTreeMap::new();
    for entry in entries
        .values()
        .filter(|entry| entry.source == "codex" && entry.summary.agent.is_none())
    {
        mains
            .entry(entry.summary.sid.as_str())
            .or_default()
            .push(entry);
    }
    for group in mains.values_mut() {
        if let Some(generations) = generations(group.clone()) {
            *group = vec![*generations.last().unwrap()];
        }
    }
    mains
}

/// Codex can rotate a rollout while preserving its native thread id.
/// Explicit history_base continuations/rewinds and native empty resets qualify;
/// ordinary duplicate IDs remain conflicts. Native timestamps order generations.
pub(super) fn generations(mut entries: Vec<&CandidateRef>) -> Option<Vec<&CandidateRef>> {
    if entries.len() < 2
        || entries.iter().any(|e| {
            e.source != "codex"
                || e.summary.agent.is_some()
                || e.summary.native_id.as_ref().ok() != Some(&e.summary.sid)
        })
    {
        return None;
    }
    entries.sort_by(|a, b| a.summary.created.cmp(&b.summary.created));
    let sid = &entries[0].summary.sid;
    if entries
        .windows(2)
        .any(|pair| pair[0].summary.created == pair[1].summary.created)
    {
        return None;
    }
    if history_link(entries[0])
        .ok()
        .flatten()
        .is_some_and(|(parent, _)| parent == sid)
        && !(inherits_initial_rollout(entries[0], sid)
            && entries
                .iter()
                .all(|entry| entry.codex_rollout_id().is_some_and(|id| id != sid)))
    {
        return None;
    }
    for (index, entry) in entries.iter().enumerate().skip(1) {
        let codex = entry.summary.codex.as_ref()?;
        let prior = &entries[..index];
        if &entry.summary.sid != sid {
            return None;
        }
        // Reverting before the first prompt starts at ordinal zero with no
        // inherited prefix. The native filename/header pair still identifies
        // a new physical rollout of this thread; no ancestor bytes are read.
        if codex.history_base.is_null()
            && codex.start_ordinal == Some(0)
            && let Some(rollout) = entry.codex_rollout_id()
            && rollout != sid
            && prior
                .iter()
                .all(|e| e.codex_rollout_id().is_some_and(|id| id != rollout))
        {
            continue;
        }
        let parent = codex.history_base["thread_id"].as_str()?;
        let ordinal = codex.history_base["end_ordinal_exclusive"].as_u64()?;
        let bytes = codex.history_base["end_byte_offset"].as_u64()?;
        let inherits_prior = if let Some(rollout) = entry.codex_rollout_id() {
            // A rewind inside inherited history can point straight at the
            // same ancestor with a shorter cut, bypassing this thread's old
            // physical file. Its immutable rollout identity is still new.
            !prior.iter().any(|e| e.codex_rollout_id() == Some(rollout))
                && prior.iter().any(|e| {
                    e.codex_rollout_id() == Some(parent)
                        || e.summary.codex.as_ref().is_some_and(|old| {
                            old.history_base["thread_id"].as_str() == Some(parent)
                                && old.history_base["end_ordinal_exclusive"]
                                    .as_u64()
                                    .is_some_and(|end| ordinal <= end)
                                && old.history_base["end_byte_offset"]
                                    .as_u64()
                                    .is_some_and(|end| bytes <= end)
                        })
                })
        } else {
            parent == sid
        };
        if !inherits_prior || codex.start_ordinal.is_none() || Some(ordinal) != codex.start_ordinal
        {
            return None;
        }
    }
    Some(entries)
}

pub(super) fn rollout_index(entries: &Candidates) -> BTreeMap<String, Vec<String>> {
    let mut rollouts: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (uid, entry) in entries {
        if let Some(id) = entry.codex_rollout_id() {
            rollouts.entry(id.to_owned()).or_default().push(uid.clone());
        }
    }
    rollouts
}

/// A declared physical UUID wins over stable-thread/latest-version lookup.
/// Ambiguous copies of that UUID remain a conflict, even if bytes agree.
pub(super) fn rollout_parent<'a>(
    entries: &'a Candidates,
    rollouts: &BTreeMap<String, Vec<String>>,
    id: &str,
) -> Option<Result<&'a CandidateRef, SessionError>> {
    let ids = rollouts.get(id)?;
    Some(match ids.as_slice() {
        [uid] if entries[uid].summary.agent.is_none() => Ok(&entries[uid]),
        [_] => Err(unsupported("分叉历史不能把子代理文件当作主线程父历史")),
        _ => Err(SessionError::new(409, "父线程 ID 在已配置索引中存在歧义")),
    })
}

/// Resolve a physical prefix independently from the latest logical generation.
/// The requesting file cannot supply its own inherited prefix. Ordinals and
/// byte extent distinguish a historical rollout from its shorter continuation.
pub(super) fn physical_parent<'a>(
    entries: Vec<&'a CandidateRef>,
    child: &str,
    base: &Value,
) -> Option<&'a CandidateRef> {
    if entries.len() == 1 {
        return entries.into_iter().next();
    }
    let generations = generations(entries)?;
    let end = base["end_ordinal_exclusive"].as_u64()?;
    let cut = base["end_byte_offset"].as_u64()?;
    let child_created = generations
        .iter()
        .find(|e| e.uid == child)
        .map(|e| &e.summary.created);
    let mut matches = generations.into_iter().filter(|e| {
        e.uid != child
            && child_created.is_none_or(|created| e.summary.created < *created)
            && e.summary.size >= cut
            && e.summary
                .codex
                .as_ref()
                .and_then(|c| c.start_ordinal)
                .is_some_and(|start| start < end)
            && super::prefix_ordinal(e, cut) == Some(end)
    });
    let parent = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(parent)
}

/// Fork chain, nearest parent first:
/// `forked_from_id` resolved among the main Codex rows by sid (exactly one
/// match), ending at a missing or ambiguous parent or a sid already seen.
pub(super) fn lineage<'a>(
    entry: &'a CandidateRef,
    mains: &BTreeMap<&str, Vec<&'a CandidateRef>>,
) -> Vec<&'a CandidateRef> {
    let mut chain = Vec::new();
    let mut seen = BTreeSet::from([entry.summary.sid.as_str()]);
    let mut current = entry;
    loop {
        let parent_sid = current
            .summary
            .codex
            .as_ref()
            .map(|codex| codex.forked_from_id.as_str())
            .unwrap_or("");
        if parent_sid.is_empty() {
            return chain;
        }
        let Some([parent]) = mains.get(parent_sid).map(Vec::as_slice) else {
            return chain;
        };
        if !seen.insert(parent.summary.sid.as_str()) {
            return chain;
        }
        chain.push(*parent);
        current = parent;
    }
}

/// The logical size: Σ over the chain of
/// `min(cur.history_base.end_byte_offset or 0, parent.size)` with `cur`
/// starting at the row and moving to each parent in turn (a null
/// `history_base` adds 0 and the walk goes on).
fn inherited_size(entry: &CandidateRef, chain: &[&CandidateRef]) -> u64 {
    let mut total = 0;
    let mut current = entry;
    for parent in chain {
        let limit = current
            .summary
            .codex
            .as_ref()
            .and_then(|codex| codex.history_base["end_byte_offset"].as_u64())
            .unwrap_or(0);
        total += limit.min(parent.summary.size);
        current = parent;
    }
    total
}

/// Candidates with filesystem-owned agents, grouped by source and transcript path.
///
/// The key uses `Path`'s `Eq`, the same comparison as
/// `candidate.path == owner_path`. That is lexical component equality,
/// not a canonicalized filesystem path: `..` and symlinks stay as
/// written. Every uid for a path is kept, in `entries` order (the order
/// the per-agent scan collected). Callers still treat one uid as the
/// owner, none as missing, and more than one as ambiguous.
fn project_path_index(entries: &Candidates) -> BTreeMap<(&str, &Path), Vec<&str>> {
    let mut paths: BTreeMap<_, Vec<&str>> = BTreeMap::new();
    for (uid, entry) in entries {
        if matches!(entry.source, "claude" | "codebuddy" | "omp") && !entry.is_agent() {
            paths
                .entry((entry.source, entry.path.as_path()))
                .or_default()
                .push(uid.as_str());
        }
    }
    paths
}

/// Match the sidecar to a main transcript of the same source.
fn project_owner(
    paths: &BTreeMap<(&str, &Path), Vec<&str>>,
    entry: &CandidateRef,
) -> Result<String, Unowned> {
    let expected = if entry.source == "omp" {
        super::summary::omp_owner_path(&entry.path)
    } else {
        owner_path(&entry.path)
    };
    let matches = expected.as_ref().and_then(|owner| {
        paths
            .get(&(entry.source, owner.as_path()))
            .map(Vec::as_slice)
    });
    let source = match entry.source {
        "codebuddy" => "CodeBuddy",
        "omp" => "OMP",
        _ => "Claude",
    };
    match matches {
        Some([owner]) => Ok((*owner).to_owned()),
        None | Some([]) => Err(Unowned::Missing(unsupported(format!(
            "{source} 子代理的主会话不在已配置索引中"
        )))),
        Some(_) => Err(Unowned::Broken(unsupported(format!(
            "{source} 子代理的主会话路径存在歧义"
        )))),
    }
}

struct Graph<'a> {
    entries: &'a Candidates,
    sids: BTreeMap<(&'a str, &'a str), Vec<String>>,
    rollouts: BTreeMap<String, Vec<String>>,
    mains: BTreeMap<&'a str, Vec<&'a CandidateRef>>,
    /// Claude `by_sid`: main transcripts by sid, the last in path
    /// order winning (`continued_in` targets).
    claude_by_sid: BTreeMap<&'a str, &'a str>,
    agents: BTreeMap<String, Agent>,
    /// (uid, cut) → validation outcome, resolved once per build.
    cuts: BTreeMap<(String, u64), CutCheck>,
    /// Owner uid → subagent stop evidence (only owners the index
    /// scanned: those with a sidecar whose turn is open).
    stops: &'a BTreeMap<String, Stops>,
}

impl<'a> Graph<'a> {
    fn new(
        entries: &'a Candidates,
        check_cut: &mut dyn FnMut(&CandidateRef, u64) -> CutCheck,
        stops: &'a BTreeMap<String, Stops>,
    ) -> Self {
        let mut graph = Self {
            entries,
            sids: BTreeMap::new(),
            rollouts: rollout_index(entries),
            mains: mains_by_sid(entries),
            claude_by_sid: BTreeMap::new(),
            agents: BTreeMap::new(),
            cuts: BTreeMap::new(),
            stops,
        };
        for (uid, entry) in entries {
            let sid = entry.summary.sid.as_str();
            if !sid.is_empty() {
                graph
                    .sids
                    .entry((entry.source, sid))
                    .or_default()
                    .push(uid.clone());
            }
        }
        let mut claude_mains: Vec<&CandidateRef> = entries
            .values()
            .map(Arc::as_ref)
            .filter(|entry| entry.source == "claude" && entry.summary.agent.is_none())
            .collect();
        // Owners are sorted as path strings (`sorted(owners)`).
        claude_mains.sort_by(|left, right| left.path.as_os_str().cmp(right.path.as_os_str()));
        for entry in claude_mains {
            if !entry.summary.sid.is_empty() {
                graph
                    .claude_by_sid
                    .insert(entry.summary.sid.as_str(), entry.uid.as_str());
            }
        }
        let project_paths = project_path_index(entries);
        for (uid, entry) in entries {
            let Some(agent) = &entry.summary.agent else {
                continue;
            };
            let owner = if matches!(entry.source, "claude" | "codebuddy") {
                project_owner(&project_paths, entry)
            } else if entry.source == "omp" {
                match project_owner(&project_paths, entry) {
                    Err(Unowned::Missing(_)) if agent.parent_sid.is_some() => {
                        graph.agent_owner(entry)
                    }
                    other => other,
                }
            } else {
                graph.agent_owner(entry)
            };
            let title = if agent.title.is_empty() {
                format!("子代理 {}", agent.id.chars().take(8).collect::<String>())
            } else {
                agent.title.clone()
            };
            let kind = if agent.kind.is_empty() {
                "subagent".to_owned()
            } else {
                agent.kind.clone()
            };
            graph.agents.insert(
                uid.clone(),
                Agent {
                    id: agent.id.clone(),
                    title,
                    kind,
                    owner,
                },
            );
        }
        // Resolve every declared fork cut once, in uid order.
        for entry in entries.values() {
            if let Ok(Some((sid, cut))) = history_link(entry)
                && let Ok(parent) = graph.history_parent(
                    sid,
                    &entry.uid,
                    &entry.summary.codex.as_ref().unwrap().history_base,
                )
                && !graph.cuts.contains_key(&(parent.clone(), cut))
            {
                let outcome = check_cut(&entries[&parent], cut);
                graph.cuts.insert((parent, cut), outcome);
            }
        }
        graph
    }

    /// A Codex subagent's owner by its declared parent thread id.
    /// Looked up by sid; dropped when nothing matches.
    fn agent_owner(&self, entry: &CandidateRef) -> Result<String, Unowned> {
        let parent = entry
            .summary
            .agent
            .as_ref()
            .and_then(|agent| agent.parent_sid.as_deref())
            .or_else(|| {
                entry
                    .summary
                    .codex
                    .as_ref()
                    .map(|codex| codex.parent_thread_id.as_str())
            })
            .unwrap_or("");
        match self.sid(entry.source, parent) {
            Ok(uid) => Ok(uid),
            Err(error) if error.status == 409 => Err(Unowned::Broken(error)),
            Err(error) => Err(Unowned::Missing(error)),
        }
    }

    fn sid(&self, source: &str, sid: &str) -> Result<String, SessionError> {
        if sid.is_empty() {
            return Err(unsupported("历史依赖或子代理缺少父线程 ID"));
        }
        match self.sids.get(&(source, sid)).map(Vec::as_slice) {
            Some([uid]) => Ok(uid.clone()),
            Some(ids) => generations(ids.iter().map(|uid| self.entries[uid].as_ref()).collect())
                .and_then(|entries| entries.last().map(|entry| entry.uid.clone()))
                .ok_or_else(|| SessionError::new(409, "父线程 ID 在已配置索引中存在歧义")),
            None => Err(unsupported(
                "父线程不在已配置索引中，请确认显式数据源包含其原生文件",
            )),
        }
    }

    fn history_parent(&self, sid: &str, child: &str, base: &Value) -> Result<String, SessionError> {
        if let Some(parent) = rollout_parent(self.entries, &self.rollouts, sid) {
            return parent.map(|entry| entry.uid.clone());
        }
        if let Some(error) = missing_initial_rollout(self.entries, child, sid) {
            return Err(error);
        }
        let uid = match self.sids.get(&("codex", sid)) {
            Some(ids) if ids.len() > 1 => physical_parent(
                ids.iter().map(|uid| self.entries[uid].as_ref()).collect(),
                child,
                base,
            )
            .map(|entry| entry.uid.clone())
            .ok_or_else(|| SessionError::new(409, "父线程 ID 在已配置索引中存在歧义"))?,
            _ => self.sid("codex", sid)?,
        };
        if self.agents.contains_key(&uid) {
            return Err(unsupported("分叉历史不能把子代理文件当作主线程父历史"));
        }
        Ok(uid)
    }

    fn ambiguous_agent(&self, uid: &str) -> bool {
        let entry = &self.entries[uid];
        entry.source == "codex"
            && self.agents.contains_key(uid)
            && self
                .sids
                .get(&("codex", entry.summary.sid.as_str()))
                .is_some_and(|ids| ids.len() != 1)
    }

    fn ownership(&self, uid: &str) -> Result<(String, Vec<String>), Unowned> {
        let mut current = uid.to_owned();
        let mut chain = Vec::new();
        let mut seen = BTreeSet::new();
        loop {
            if !seen.insert(current.clone()) {
                return Err(Unowned::Broken(unsupported("子代理归属关系存在循环")));
            }
            chain.push(current.clone());
            let Some(agent) = self.agents.get(&current) else {
                return Ok((current, chain));
            };
            current = match &agent.owner {
                Ok(owner) => owner.clone(),
                Err(lost) => return Err(lost.clone()),
            };
        }
    }

    fn check_cut(&self, parent: &str, cut: u64) -> Result<(), SessionError> {
        match self.cuts.get(&(parent.to_owned(), cut)) {
            Some(CutCheck::Boundary) => Ok(()),
            Some(CutCheck::BeyondEnd) => Err(unsupported("父历史固定前缀超出完整原生数据范围")),
            Some(CutCheck::NotBoundary) => Err(unsupported("父历史固定前缀不在完整 JSONL 行边界")),
            Some(CutCheck::Unreadable) | None => Err(SessionError::new(
                503,
                "父历史固定前缀在读取期间变化，请重试",
            )),
        }
    }

    /// Metadata-only validation of the declared physical chain, nearest
    /// parent first: what an open reads.
    fn chain(&self, uid: &str) -> Result<Vec<(String, u64)>, SessionError> {
        let mut current = uid.to_owned();
        let mut chain = Vec::new();
        let mut seen = BTreeSet::from([current.clone()]);
        loop {
            let Some((sid, cut)) = history_link(&self.entries[&current])? else {
                return Ok(chain);
            };
            let parent = self.history_parent(
                sid,
                &current,
                &self.entries[&current]
                    .summary
                    .codex
                    .as_ref()
                    .unwrap()
                    .history_base,
            )?;
            if !seen.insert(parent.clone()) {
                return Err(unsupported("分叉历史依赖存在循环"));
            }
            self.check_cut(&parent, cut)?;
            chain.push((parent.clone(), cut));
            current = parent;
        }
    }

    fn row(&self, uid: &str) -> Value {
        let entry = &self.entries[uid];
        let mut row = base_row(entry);
        if let Some(reason) = &entry.summary.unsupported {
            mark_unsupported(&mut row, reason);
        }
        if let Err(error) = self.chain(uid) {
            mark_unsupported(&mut row, &error.message);
        }
        // Main rows only; `title` here is the
        // root's base title, the name index overrides it afterwards.
        if entry.summary.agent.is_none() {
            row["title"] = json!(self.base_title(entry));
            let chain = lineage(entry, &self.mains);
            if let Some(root) = chain.last() {
                row["root_sid"] = json!(root.summary.sid);
                row["fork_depth"] = json!(chain.len());
                row["created"] = json!(root.summary.created);
                row["title"] = json!(self.base_title(root));
                row["size"] = json!(entry.summary.size + inherited_size(entry, &chain));
            }
            if entry.source == "claude"
                && let Some(sid) = &entry.summary.continued_in_sid
                && let Some(target) = self.claude_by_sid.get(sid.as_str())
                && *target != uid
            {
                row["continued_in"] = json!(target);
            }
            if let Some(latest) = self.later_generation(uid) {
                row["continued_in"] = json!(latest);
            }
            main_activity(&mut row, entry);
        }
        row
    }

    /// A new physical rollout is still the same named conversation. Retain its
    /// first real input title across validated generations, including empty
    /// rewinds; an initially empty rollout must not hide a later first input.
    /// Explicit names are applied afterwards by the native name index.
    fn base_title(&self, entry: &CandidateRef) -> String {
        if entry.source == "codex"
            && let Some(ids) = self.sids.get(&("codex", entry.summary.sid.as_str()))
            && let Some(versions) = generations(
                ids.iter()
                    .map(|id| self.entries[id].as_ref())
                    .filter(|version| version.summary.agent.is_none())
                    .collect(),
            )
            && let Some(original) = versions.iter().find(|version| {
                version
                    .summary
                    .codex
                    .as_ref()
                    .is_some_and(|meta| meta.has_user_title)
            })
        {
            return original.summary.title.clone();
        }
        entry.summary.title.clone()
    }

    /// A rotated Codex rollout is one native thread: an older generation
    /// row names the latest generation as `continued_in` (the list shows
    /// that one only) once the latest row's chain validates, or both rows
    /// lack the same initial rollout. Keep readable older rows accessible
    /// when their replacement lacks history.
    fn later_generation(&self, uid: &str) -> Option<&str> {
        let entry = &self.entries[uid];
        if entry.source != "codex" {
            return None;
        }
        let ids = self.sids.get(&("codex", entry.summary.sid.as_str()))?;
        let mains = ids
            .iter()
            .map(|id| self.entries[id].as_ref())
            .filter(|entry| entry.summary.agent.is_none())
            .collect();
        let latest = generations(mains)?.last()?.uid.as_str();
        if latest == uid || self.entries[latest].summary.unsupported.is_some() {
            return None;
        }
        match self.chain(latest) {
            Ok(_) => Some(latest),
            Err(error) if error.message == MISSING_INITIAL_ROLLOUT => self
                .chain(uid)
                .err()
                .filter(|error| error.message == MISSING_INITIAL_ROLLOUT)
                .map(|_| latest),
            Err(_) => None,
        }
    }

    /// A Codex subagent's own turn state; a
    /// Claude sidecar's turn state against its owner's stop notices.
    fn agent_active(&self, owner: &str, uid: &str) -> bool {
        let entry = &self.entries[uid];
        let open_turn = entry
            .summary
            .agent
            .as_ref()
            .is_some_and(|agent| agent.open_turn);
        if entry.source == "codex" {
            let agent = entry.summary.agent.as_ref().unwrap();
            let parent = &entry.summary.codex.as_ref().unwrap().parent_thread_id;
            let stopped_at = self
                .sids
                .get(&("codex", parent.as_str()))
                .into_iter()
                .flatten()
                .filter_map(|uid| self.stops.get(uid)?.get(&agent.title))
                .max();
            return open_turn
                && stopped_at.is_none_or(|stopped| {
                    agent
                        .turn_at
                        .as_deref()
                        .is_some_and(|at| super::agent_stops::ts_after(at, stopped))
                });
        }
        if entry.source != "claude" {
            return open_turn;
        }
        let stopped_at = self
            .stops
            .get(owner)
            .and_then(|stops| stops.get(&self.agents[uid].id))
            .map(String::as_str);
        claude_active(open_turn, &entry.summary.updated, stopped_at)
    }

    fn agent_item(&self, owner: &str, uid: &str) -> Value {
        let info = &self.agents[uid];
        let row = self.row(uid);
        let mut item = json!({"id": info.id, "title": info.title, "type": info.kind,
            "active": self.agent_active(owner, uid)});
        for field in [
            "path",
            "cwd",
            "model",
            "created",
            "updated",
            "size",
            "supported",
            "migration_warnings",
            "cursor",
        ] {
            if let Some(value) = row.get(field) {
                item[field] = value.clone();
            }
        }
        item
    }

    fn select_main(&self, uid: &str) -> Result<(), SessionError> {
        if self.agents.contains_key(uid) {
            if self.ambiguous_agent(uid) {
                return Err(SessionError::new(409, "Codex 子代理 ID 在索引中存在歧义"));
            }
            self.ownership(uid).map_err(Unowned::into_error)?;
            return Err(SessionError::new(404, "子代理必须通过所属主会话访问"));
        }
        Ok(())
    }

    fn native_scope(&self, uid: &str) -> Result<NativeScope, SessionError> {
        native_scope(&self.entries[uid])
    }
}

fn native_scope(entry: &CandidateRef) -> Result<NativeScope, SessionError> {
    if !matches!(
        entry.source,
        "claude" | "codex" | "grok" | "opencode" | "agy" | "kiro" | "codebuddy" | "droid" | "omp"
    ) {
        return Err(unsupported("此数据源尚不支持原生操作范围"));
    }
    if let Some(error) = &entry.summary.unsupported {
        return Err(unsupported(error.clone()));
    }
    let id = entry.summary.native_id.clone()?;
    Ok(NativeScope {
        source: entry.source.to_owned(),
        uid: entry.uid.clone(),
        session_id: id,
        agent_id: None,
    })
}

fn main_activity(row: &mut Value, entry: &CandidateRef) {
    if let Some(turn) = entry.summary.turn {
        row["turn"] = json!(turn);
    }
    // A main turn that ended while its background tasks still run
    // waits for them (an open question still wins).
    if entry.summary.background > 0 {
        row["background"] = json!(entry.summary.background);
        if row["turn"] != "waiting" {
            row["turn"] = json!("working");
        }
    }
}

/// Same row and native scope as the full graph for a main entry proven
/// independent of the ownership graph, generations and inherited history.
pub(super) fn independent(entry: &CandidateRef) -> (Value, CatalogSeed) {
    let mut row = base_row(entry);
    if let Some(reason) = &entry.summary.unsupported {
        mark_unsupported(&mut row, reason);
    }
    main_activity(&mut row, entry);
    let seed = CatalogSeed {
        uid: entry.uid.clone(),
        source: entry.source,
        declared_ids: entry.summary.declared_ids.clone(),
        scope: native_scope(entry),
        subagent: false,
    };
    (row, seed)
}

/// The public fields today's `parse_candidate` + `public_meta` leave on a
/// row before graph decoration (no `cursor`: it needs the projection).
fn base_row(entry: &CandidateRef) -> Value {
    let summary = &entry.summary;
    let mut row = json!({
        "sid": summary.sid, "title": summary.title, "cwd": summary.cwd,
        "created": summary.created, "updated": summary.updated,
        "model": summary.model, "branch": summary.branch,
    });
    if let Some(parent) = &summary.forked_from_id {
        row["forked_from_id"] = json!(parent);
    }
    if let Some(codex) = &summary.codex
        && codex.has_meta
    {
        row["forked_from_id"] = json!(codex.forked_from_id);
        row["history_base"] = codex.history_base.clone();
    }
    row["migration_warnings"] = json!(summary.migration_warnings());
    row["uid"] = json!(entry.uid);
    row["source"] = json!(entry.source);
    row["path"] = json!(path_text(&entry.path));
    row["size"] = json!(summary.size);
    if let Some(grok) = &summary.grok {
        row["chat_exists"] = json!(grok.chat_exists);
        if grok.unified {
            row["grok_unified"] = json!(true);
        }
    }
    row["supported"] = json!(summary.supported());
    row
}

/// `history::history_link` over a summary: the declared fixed-prefix parent
/// (`history_base.thread_id or forked_from_id`,
/// `limit = end_byte_offset`). A null `history_base` inherits nothing, so a
/// fork without one is self-contained, and `forked_from_id` may name a
/// different thread than `history_base.thread_id` (a rewind past the
/// parent's own fork point): the physical file is the one to read.
pub(super) fn history_link(entry: &CandidateRef) -> Result<Option<(&str, u64)>, SessionError> {
    let Some(codex) = &entry.summary.codex else {
        return Ok(None);
    };
    crate::sessions::history::codex_history_base(&codex.history_base, &codex.forked_from_id)
}

/// Build the rows, agent ownership and catalog seeds for one snapshot.
/// `stops` are the Claude subagent stop notices per owner uid the index
/// scanned for this snapshot (owners with an open-turn sidecar).
/// `reuse` selects standalone main sessions whose row and serialized bytes
/// can be carried forward from the previous snapshot without rebuilding.
pub fn build(
    entries: &Candidates,
    check_cut: &mut dyn FnMut(&CandidateRef, u64) -> CutCheck,
    stops: &BTreeMap<String, Stops>,
    prev_catalog: Option<&im::OrdMap<String, Arc<CatalogSeed>>>,
    reuse: impl Fn(&str, &CandidateRef) -> bool,
) -> Built {
    let graph = Graph::new(entries, check_cut, stops);
    let mut fresh_rows: BTreeMap<String, (bool, Value)> = BTreeMap::new();
    let mut reused_uids = Vec::new();
    let mut owned: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut owners = BTreeMap::new();
    let mut agent_errors = BTreeMap::new();
    for uid in graph.agents.keys() {
        if graph.ambiguous_agent(uid) {
            let error = SessionError::new(409, "Codex 子代理 ID 在索引中存在歧义");
            let mut row = graph.row(uid);
            mark_unsupported(&mut row, &error.message);
            fresh_rows.insert(uid.clone(), (false, row));
            agent_errors.insert(uid.clone(), error);
            continue;
        }
        match graph.ownership(uid) {
            Ok((owner, _)) => {
                owned.entry(owner.clone()).or_default().push(uid.clone());
                owners.insert(uid.clone(), owner);
            }
            Err(Unowned::Missing(error)) => {
                agent_errors.insert(uid.clone(), error);
            }
            Err(Unowned::Broken(error)) => {
                let mut row = graph.row(uid);
                mark_unsupported(&mut row, &error.message);
                fresh_rows.insert(uid.clone(), (false, row));
                agent_errors.insert(uid.clone(), error);
            }
        }
    }
    for (uid, entry) in entries {
        if graph.agents.contains_key(uid) {
            continue;
        }
        let standalone = !owned.contains_key(uid)
            && (entry.source != "claude" || entry.summary.continued_in_sid.is_none())
            && entry.summary.codex.as_ref().is_none_or(|codex| {
                codex.history_base.is_null() && codex.forked_from_id.is_empty()
            })
            && (entry.source != "codex"
                || graph
                    .sids
                    .get(&("codex", entry.summary.sid.as_str()))
                    .is_none_or(|ids| ids.len() <= 1));
        if standalone && reuse(uid, entry) {
            reused_uids.push(uid.clone());
        } else {
            fresh_rows.insert(uid.clone(), (standalone, graph.row(uid)));
        }
    }
    for (uid, mut agents) in owned {
        agents.sort_by(|left, right| {
            (
                entries[left].summary.created.as_str(),
                &graph.agents[left].id,
            )
                .cmp(&(
                    entries[right].summary.created.as_str(),
                    &graph.agents[right].id,
                ))
        });
        if let Some((_, row)) = fresh_rows.get_mut(&uid) {
            let items: Vec<Value> = agents
                .iter()
                .map(|agent| graph.agent_item(&uid, agent))
                .collect();
            // A main turn that ended while background subagents still run
            // is not idle: it waits for them (an open question still wins).
            if items.iter().any(|item| item["active"] == true) && row["turn"] != "waiting" {
                row["turn"] = json!("working");
            }
            row["agent_items"] = Value::Array(items);
            row["agents"] = json!(agents.len());
        }
    }
    let reused_set: HashSet<&str> = reused_uids.iter().map(String::as_str).collect();
    let catalog_seed = |uid: &str, entry: &CandidateRef| {
        Arc::new(CatalogSeed {
            uid: uid.to_owned(),
            source: entry.source,
            declared_ids: entry.summary.declared_ids.clone(),
            scope: graph.select_main(uid).and_then(|()| {
                graph.chain(uid)?;
                graph.native_scope(uid)
            }),
            subagent: graph.agents.contains_key(uid),
        })
    };
    let catalog = if let Some(prev) = prev_catalog {
        let mut catalog = prev.clone();
        let vanished: Vec<String> = catalog
            .keys()
            .filter(|uid| !entries.contains_key(*uid))
            .cloned()
            .collect();
        for uid in vanished {
            catalog.remove(&uid);
        }
        for (uid, entry) in entries {
            if reused_set.contains(uid.as_str()) && catalog.contains_key(uid.as_str()) {
                continue;
            }
            catalog.insert(uid.clone(), catalog_seed(uid, entry));
        }
        catalog
    } else {
        entries
            .iter()
            .map(|(uid, entry)| (uid.clone(), catalog_seed(uid, entry)))
            .collect()
    };
    Built {
        fresh_rows: fresh_rows
            .into_iter()
            .map(|(uid, (standalone, row))| (uid, standalone, row))
            .collect(),
        reused_uids,
        owners,
        agent_errors,
        catalog,
        rollouts: graph.rollouts,
    }
}
