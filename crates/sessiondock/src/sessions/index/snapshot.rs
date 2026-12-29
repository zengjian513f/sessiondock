//! Immutable session index snapshot types and candidate identity helpers.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use cap_fs_ext::MetadataExt;
use cap_std::fs::Metadata;
use serde_json::Value;

use super::super::{NativeCatalogEntry, SessionError};
use super::graph;
use super::summary::RowSummary;

/// File version: `dev/ino/size/mtime_ns`. Equal stamps mean the cached
/// summary is still the summary of these bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Stamp {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime_ns: u128,
}

impl Stamp {
    pub(super) fn of(meta: &Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.len(),
            mtime_ns: meta
                .modified()
                .ok()
                .map(cap_std::time::SystemTime::into_std)
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |duration| duration.as_nanos()),
        }
    }
}

/// One physical entry of the candidate table.
#[derive(Clone, Debug)]
pub struct CandidateRef {
    pub uid: String,
    pub source: &'static str,
    pub root: PathBuf,
    /// Display/UID path: the JSONL file, or the Grok session directory.
    pub path: PathBuf,
    /// The JSONL data file (Grok: `chat_history.jsonl`, may not exist).
    pub data: PathBuf,
    /// `agent-*.meta.json` (Claude sidecar) or `summary.json` (Grok).
    pub summary_path: Option<PathBuf>,
    /// Data file stamp; `None` only for a Grok session without a chat file.
    pub stamp: Option<Stamp>,
    pub summary_stamp: Option<Stamp>,
    /// Agent id for sidecar transcripts and Codex subagent rollouts.
    pub agent_id: Option<String>,
    /// Root owner uid of a healthy agent (the main session it is listed under).
    pub owner: Option<String>,
    /// Why an agent has no owner: 409 ambiguous Codex id, or 501 when its owner
    /// is not indexed (no row at all) or the relation is broken.
    /// Opening the agent's uid directly answers with this error.
    pub owner_error: Option<SessionError>,
    pub summary: Arc<RowSummary>,
}

impl CandidateRef {
    /// Native immutable rollout identity, independent of the stable thread id.
    /// Initial files end in the thread UUID; rotated files append `_rolloutUUID`.
    /// Legacy/non-native filenames keep the older ordinal-based resolver.
    pub fn codex_rollout_id(&self) -> Option<&str> {
        if self.source != "codex" || self.summary.native_id.as_ref().ok() != Some(&self.summary.sid)
        {
            return None;
        }
        codex_rollout_id(&self.data, &self.summary.sid)
    }

    /// A subagent transcript (owned or not).
    pub fn is_agent(&self) -> bool {
        self.agent_id.is_some()
    }

    /// Offset after the last complete record, when the tail showed it.
    pub fn committed(&self) -> Option<u64> {
        self.summary.committed
    }

    /// `rs-m2-1` physical head hash of the committed prefix.
    pub fn cursor_head(&self) -> Option<&str> {
        self.summary.cursor_head.as_deref()
    }
}

/// Parse the native filename only when its stable identity agrees with the
/// session_meta header. Used both by summaries and independently parsed prefixes.
pub(crate) fn codex_rollout_id<'a>(path: &'a Path, sid: &str) -> Option<&'a str> {
    let name = path
        .file_name()?
        .to_str()?
        .strip_prefix("rollout-")?
        .strip_suffix(".jsonl")?;
    let timestamp = name.get(..19)?;
    chrono::NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%dT%H-%M-%S").ok()?;
    let ids = name.get(19..)?.strip_prefix('-')?;
    let (thread, rollout) = ids.split_once('_').unwrap_or((ids, ids));
    let uuid = |s: &str| {
        s.len() == 36
            && s.bytes().enumerate().all(|(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }
            })
    };
    (uuid(thread) && uuid(rollout) && thread == sid).then_some(rollout)
}

pub(super) type Candidates = im::OrdMap<String, Arc<CandidateRef>>;

/// Immutable published list state.
#[derive(Debug)]
pub struct IndexSnapshot {
    pub(super) sessions: Vec<Arc<Value>>,
    pub(super) flat_sessions: OnceLock<Vec<Value>>,
    pub(super) sig: String,
    pub(super) keys_generation: u64,
    pub(super) candidates: Candidates,
    pub(super) aliases: Arc<BTreeMap<String, String>>,
    pub(super) codex_parents: Arc<BTreeSet<String>>,
    /// (source, native sid) → uids of every entry declaring it.
    pub(super) threads: Arc<BTreeMap<(String, String), Vec<String>>>,
    /// Immutable Codex rollout UUID → all matching physical entries.
    pub(super) rollouts: Arc<BTreeMap<String, Vec<String>>>,
    /// Owner uid → uids of its healthy agents.
    pub(super) agents: Arc<BTreeMap<String, Vec<String>>>,
    pub(super) catalog: im::OrdMap<String, Arc<graph::CatalogSeed>>,
}

impl IndexSnapshot {
    pub fn sessions(&self) -> &[Value] {
        self.flat_sessions
            .get_or_init(|| self.sessions.iter().map(|row| (**row).clone()).collect())
            .as_slice()
    }

    pub(crate) fn row_arcs(&self) -> &[Arc<Value>] {
        &self.sessions
    }

    pub(crate) fn keys_generation(&self) -> u64 {
        self.keys_generation
    }

    pub fn sig(&self) -> &str {
        &self.sig
    }

    pub fn candidate(&self, uid: &str) -> Option<&CandidateRef> {
        self.candidates
            .get(uid)
            .or_else(|| {
                self.aliases
                    .get(uid)
                    .and_then(|canonical| self.candidates.get(canonical))
            })
            .map(Arc::as_ref)
    }

    pub fn candidates(&self) -> impl Iterator<Item = &CandidateRef> {
        self.candidates.values().map(Arc::as_ref)
    }

    pub(in crate::sessions) fn has_native_scope(&self, uid: &str) -> bool {
        self.catalog
            .get(uid)
            .is_some_and(|entry| entry.scope.is_ok())
    }

    pub(in crate::sessions) fn missing_initial_rollout(&self, uid: &str) -> bool {
        self.catalog
            .get(uid)
            .and_then(|entry| entry.scope.as_ref().err())
            .is_some_and(|error| error.message == graph::MISSING_INITIAL_ROLLOUT)
    }

    /// The healthy agent `id` listed under the main session `owner`
    /// (`row["agent_items"]`), by exact id; never by joining paths.
    pub fn agent(&self, owner: &str, id: &str) -> Option<&CandidateRef> {
        self.agents
            .get(owner)?
            .iter()
            .filter_map(|uid| self.candidates.get(uid))
            .find(|entry| entry.agent_id.as_deref() == Some(id))
            .map(Arc::as_ref)
    }

    /// The unique main (non-subagent) `source` transcript declaring the
    /// native thread id `sid`: a Codex fixed-prefix parent
    /// (`views::Dependencies::thread`). 501 when unindexed or a subagent
    /// file, 409 when the id is ambiguous — the graph's own rules.
    pub fn thread(&self, source: &str, sid: &str) -> Result<&CandidateRef, SessionError> {
        if source != "codex" {
            return Err(SessionError::new(501, "此数据源没有分叉父历史"));
        }
        if sid.is_empty() {
            return Err(SessionError::new(501, "历史依赖或子代理缺少父线程 ID"));
        }
        match self
            .threads
            .get(&(source.to_owned(), sid.to_owned()))
            .map(Vec::as_slice)
        {
            Some([uid]) => {
                let entry = &self.candidates[uid];
                if entry.summary.agent.is_some() {
                    return Err(SessionError::new(
                        501,
                        "分叉历史不能把子代理文件当作主线程父历史",
                    ));
                }
                Ok(entry)
            }
            Some(_) => Err(SessionError::new(409, "父线程 ID 在已配置索引中存在歧义")),
            None => Err(SessionError::new(
                501,
                "父线程不在已配置索引中，请确认显式数据源包含其原生文件",
            )),
        }
    }

    pub fn thread_from(
        &self,
        source: &str,
        sid: &str,
        child: &str,
        base: &Value,
    ) -> Result<&CandidateRef, SessionError> {
        if source == "codex"
            && let Some(parent) = graph::rollout_parent(&self.candidates, &self.rollouts, sid)
        {
            return parent;
        }
        if source == "codex"
            && let Some(error) = graph::missing_initial_rollout(&self.candidates, child, sid)
        {
            return Err(error);
        }
        if source == "codex"
            && let Some(ids) = self.threads.get(&(source.to_owned(), sid.to_owned()))
            && ids.len() > 1
        {
            return graph::physical_parent(
                ids.iter()
                    .map(|uid| self.candidates[uid].as_ref())
                    .collect(),
                child,
                base,
            )
            .ok_or_else(|| SessionError::new(409, "父线程 ID 在已配置索引中存在歧义"));
        }
        self.thread(source, sid)
    }

    /// The declared physical fixed-prefix chain of a main Codex transcript,
    /// nearest parent first, from summaries alone (`Graph::chain` without the
    /// cut check): `(parent, cut)` pairs an open will read. Errors are the
    /// graph's own 501/409/413 codes, so a search-text version can carry the
    /// same failure the row shows instead of parsing the leaf to find it.
    pub fn physical_chain(&self, uid: &str) -> Result<Vec<(&CandidateRef, u64)>, SessionError> {
        let mut current = self
            .candidates
            .get(uid)
            .map(Arc::as_ref)
            .ok_or_else(|| SessionError::new(404, "会话不存在"))?;
        let mut chain = Vec::new();
        let mut seen = BTreeSet::from([uid.to_owned()]);
        while let Some((sid, cut)) = graph::history_link(current)? {
            let parent = self.thread_from(
                "codex",
                sid,
                &current.uid,
                &current.summary.codex.as_ref().unwrap().history_base,
            )?;
            if !seen.insert(parent.uid.clone()) {
                return Err(SessionError::new(501, "分叉历史依赖存在循环"));
            }
            chain.push((parent, cut));
            current = parent;
        }
        Ok(chain)
    }

    /// Verified runtime identity catalog from this snapshot's summaries.
    pub fn catalog(&self) -> crate::runtime::NativeCatalog {
        let mut catalog = crate::runtime::NativeCatalog::from_native_entries(
            self.catalog
                .values()
                .map(|seed| NativeCatalogEntry {
                    uid: seed.uid.clone(),
                    source: seed.source.to_owned(),
                    declared_ids: seed.declared_ids.clone(),
                    scope: seed.scope.clone(),
                    subagent: seed.subagent,
                })
                .collect(),
            self.sessions(),
        );
        for ids in self.threads.values() {
            if let Some(entries) = graph::generations(
                ids.iter()
                    .map(|uid| self.candidates[uid].as_ref())
                    .collect(),
            ) && entries
                .iter()
                .all(|entry| self.physical_chain(&entry.uid).is_ok())
            {
                let latest = &entries.last().unwrap().uid;
                catalog.alias_generations(
                    &entries
                        .iter()
                        .map(|entry| entry.uid.clone())
                        .collect::<Vec<_>>(),
                    latest,
                );
            }
        }
        catalog
    }
}

pub(crate) fn list_document_at(rows: Vec<Value>, sig: String, built_at: f64) -> Value {
    Value::Object(serde_json::Map::from_iter([
        ("sessions".into(), Value::Array(rows)),
        ("sig".into(), Value::String(sig)),
        ("built_at".into(), Value::from(built_at)),
    ]))
}

pub(crate) fn epoch_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

pub(super) fn row_order(left: &Value, right: &Value) -> std::cmp::Ordering {
    right["updated"]
        .as_str()
        .cmp(&left["updated"].as_str())
        .then_with(|| left["uid"].as_str().cmp(&right["uid"].as_str()))
}
