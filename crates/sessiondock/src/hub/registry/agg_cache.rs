//! Aggregation caches (`sessions` / `term/list`) and O(1) versioned transfer nesting snapshots.

use std::{
    fmt,
    sync::{Arc, OnceLock, atomic::Ordering},
};

use serde_json::{Map, Value};

use super::Registry;

const SESSIONS_AGG_SLOTS: usize = 16;

pub(crate) type SessionRows = Arc<[Arc<HubSessionRow>]>;

pub(crate) struct HubSessionRow {
    pub uid: Arc<str>,
    pub updated: Box<str>,
    pub value: Arc<Value>,
    pub wire_bytes: Box<[u8]>,
    pub canonical_sig_bytes: Box<[u8]>,
    ui: OnceLock<crate::ui_events::NormalizedRowUi>,
}

impl HubSessionRow {
    pub(crate) fn from_value(value: Value) -> Self {
        let uid: Arc<str> = Arc::from(value.get("uid").and_then(Value::as_str).unwrap_or(""));
        let updated: Box<str> = value
            .get("updated")
            .and_then(Value::as_str)
            .unwrap_or("")
            .into();
        let wire_bytes = serde_json::to_vec(&value)
            .expect("JSON serializes")
            .into_boxed_slice();
        let canonical_sig_bytes = super::super::aggregate::canonical_sorted_json_bytes(&value);
        Self {
            uid,
            updated,
            value: Arc::new(value),
            wire_bytes,
            canonical_sig_bytes,
            ui: OnceLock::new(),
        }
    }

    pub(crate) fn slice_from_payload(path: &str, data: &Value) -> Option<SessionRows> {
        if path != "/api/sessions" {
            return None;
        }
        let rows = data.get("sessions")?.as_array()?;
        let built: Vec<Arc<Self>> = rows
            .iter()
            .map(|row| Arc::new(Self::from_value(row.clone())))
            .collect();
        Some(built.into())
    }

    pub(crate) fn normalized_ui(&self) -> &crate::ui_events::NormalizedRowUi {
        self.ui.get_or_init(|| {
            crate::ui_events::normalize_row_ui((*self.value).clone(), Some(&self.uid))
        })
    }
}

impl fmt::Debug for HubSessionRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HubSessionRow")
            .field("uid", &self.uid)
            .field("updated", &self.updated)
            .finish_non_exhaustive()
    }
}

impl PartialEq for HubSessionRow {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.value, &other.value) || self.value == other.value
    }
}

impl Eq for HubSessionRow {}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SessionsSlotKey {
    pub node_ids: Vec<String>,
    pub upstream_query: Vec<(String, String)>,
}

pub(crate) struct MergedSessions {
    pub rows_token: Arc<()>,
    pub rows: SessionRows,
    pub sessions: Arc<Vec<Arc<Value>>>,
    pub sessions_bytes: Box<[u8]>,
    pub truncated: bool,
    pub truncated_nodes: Vec<Value>,
    pub total_pool: Value,
    pub built_at: f64,
}

pub(crate) type CachedSessionsBytes = (Vec<Value>, axum::body::Bytes);

struct SessionsSigEntry {
    reduced_nodes: Vec<Value>,
    errors: Vec<Value>,
    sig: String,
    full_bytes: Option<CachedSessionsBytes>,
}

pub(super) struct SessionsAggSlot {
    key: SessionsSlotKey,
    node_gens: Vec<u64>,
    nesting_rev: u64,
    merged: Arc<MergedSessions>,
    sig_entry: Option<SessionsSigEntry>,
}

pub(crate) enum SessionsAggLookup {
    Full {
        merged: Arc<MergedSessions>,
        sig: String,
        full_bytes: Option<CachedSessionsBytes>,
    },
    MergedOnly(Arc<MergedSessions>),
    Miss,
}

pub(crate) type TermListAnswerKey = (String, Arc<Value>, Option<Value>);

pub(crate) struct MergedTermList {
    pub rows_token: Arc<()>,
    pub errors: Vec<Value>,
    pub enabled: bool,
    pub sources: Map<String, Value>,
    pub sessions: Arc<Vec<Arc<Value>>>,
    pub pending: Arc<Vec<Arc<Value>>>,
    pub sdk_sessions: Vec<Value>,
    pub capabilities: Map<String, Value>,
}

pub(crate) enum TermListAggLookup {
    Full {
        merged: Arc<MergedTermList>,
        bytes: axum::body::Bytes,
    },
    MergedOnly(Arc<MergedTermList>),
    Miss,
}

pub(super) struct TermListAggSlot {
    key: SessionsSlotKey,
    answers: Vec<TermListAnswerKey>,
    merged: Arc<MergedTermList>,
    cached_bytes: Option<CachedSessionsBytes>,
}

/// Cached sorted completed move records paired with the `links_version` they
/// were computed from so unchanged reads return an `Arc` clone in O(1).
pub(super) struct NestingState {
    seen_ver: u64,
    rev: u64,
    records: Arc<[crate::session_links::Record]>,
}

impl NestingState {
    pub(super) fn new() -> Self {
        Self {
            seen_ver: 0,
            rev: 1,
            records: Arc::from([]),
        }
    }
}

impl Registry {
    /// Monotonic revision and sorted completed move records for cross-node
    /// nesting relocation (`transfer_links`).
    pub(crate) fn nesting_snapshot(&self) -> (u64, Option<Arc<[crate::session_links::Record]>>) {
        let Some((links, links_version)) = self.transfer_links.get() else {
            return (0, None);
        };
        let observed_ver = links_version.load(Ordering::Acquire);
        {
            let state = self
                .nesting_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.seen_ver == observed_ver {
                return (state.rev, Some(state.records.clone()));
            }
        }
        // Snapshot both the map and its version under `links` lock; writers
        // mutate `links` and increment `links_version` under that same lock.
        let (ver, completed): (u64, Option<Vec<crate::session_links::Record>>) = {
            let guard = links.lock().unwrap_or_else(|error| error.into_inner());
            let ver = links_version.load(Ordering::Acquire);
            let completed = if !guard
                .values()
                .any(|record| record.mode == "move" && record.phase == "complete")
            {
                None
            } else {
                Some(
                    guard
                        .values()
                        .filter(|record| record.mode == "move" && record.phase == "complete")
                        .cloned()
                        .collect(),
                )
            };
            (ver, completed)
        };
        let mut state = self
            .nesting_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Monotonic guard against a concurrent slow-path reader that observed a
        // newer version and updated `state` first.
        if ver > state.seen_ver {
            match completed {
                None => {
                    if !state.records.is_empty() {
                        state.rev += 1;
                        state.records = Arc::from([]);
                    }
                }
                Some(mut records) => {
                    records.sort_by(|a, b| {
                        (a.move_seq, a.created_ms, &a.id).cmp(&(b.move_seq, b.created_ms, &b.id))
                    });
                    if !same_move_records(&state.records, &records) {
                        state.rev += 1;
                        state.records = Arc::from(records);
                    }
                }
            }
            state.seen_ver = ver;
        }
        (state.rev, Some(state.records.clone()))
    }

    /// Copy-on-write nesting relocation: inspects `payload` first and only
    /// clones the underlying `Value` tree via `Arc::make_mut` when at least
    /// one row on `node` actually requires relocation mutation.
    pub(crate) fn relocate_nesting_with_records(
        payload: &mut Arc<Value>,
        node: &str,
        records: Option<&[crate::session_links::Record]>,
    ) {
        let Some(records) = records else {
            return;
        };
        if super::super::nest::needs_relocation(payload, node, records) {
            super::super::nest::relocate_payload(Arc::make_mut(payload), node, records);
        }
    }

    pub(super) fn clear_sessions_agg_cache(&self) {
        self.sessions_agg_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.term_list_agg_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    pub(crate) fn lookup_term_list_agg(
        &self,
        key: &SessionsSlotKey,
        answers: &[TermListAnswerKey],
        nodes: &[Value],
    ) -> TermListAggLookup {
        let mut cache = self
            .term_list_agg_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(index) = cache.iter().position(|slot| &slot.key == key) else {
            return TermListAggLookup::Miss;
        };
        if index + 1 < cache.len()
            && let Some(slot) = cache.remove(index)
        {
            cache.push_back(slot);
        }
        let Some(slot) = cache.back() else {
            return TermListAggLookup::Miss;
        };
        if slot.answers.len() != answers.len() {
            return TermListAggLookup::Miss;
        }
        let same_answers =
            slot.answers.iter().zip(answers.iter()).all(|(prev, cur)| {
                prev.0 == cur.0 && Arc::ptr_eq(&prev.1, &cur.1) && prev.2 == cur.2
            });
        if !same_answers {
            return TermListAggLookup::Miss;
        }
        if let Some((cached_nodes, cached_bytes)) = &slot.cached_bytes
            && cached_nodes == nodes
        {
            return TermListAggLookup::Full {
                merged: slot.merged.clone(),
                bytes: cached_bytes.clone(),
            };
        }
        TermListAggLookup::MergedOnly(slot.merged.clone())
    }

    pub(crate) fn store_term_list_agg_bytes(
        &self,
        key: &SessionsSlotKey,
        answers: &[TermListAnswerKey],
        nodes: Vec<Value>,
        bytes: axum::body::Bytes,
    ) {
        let mut cache = self
            .term_list_agg_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(slot) = cache.iter_mut().find(|slot| {
            &slot.key == key
                && slot.answers.len() == answers.len()
                && slot.answers.iter().zip(answers.iter()).all(|(prev, cur)| {
                    prev.0 == cur.0 && Arc::ptr_eq(&prev.1, &cur.1) && prev.2 == cur.2
                })
        }) {
            slot.cached_bytes = Some((nodes, bytes));
        }
    }

    pub(crate) fn store_term_list_agg(
        &self,
        key: SessionsSlotKey,
        answers: Vec<TermListAnswerKey>,
        merged: Arc<MergedTermList>,
        nodes: Vec<Value>,
        bytes: axum::body::Bytes,
    ) {
        let mut cache = self
            .term_list_agg_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(index) = cache.iter().position(|slot| slot.key == key) {
            cache.remove(index);
        }
        cache.push_back(TermListAggSlot {
            key,
            answers,
            merged,
            cached_bytes: Some((nodes, bytes)),
        });
        while cache.len() > SESSIONS_AGG_SLOTS {
            cache.pop_front();
        }
    }

    pub(crate) fn lookup_sessions_agg(
        &self,
        key: &SessionsSlotKey,
        node_gens: &[u64],
        nesting_rev: u64,
        reduced_nodes: &[Value],
        errors: &[Value],
    ) -> SessionsAggLookup {
        let mut cache = self
            .sessions_agg_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(index) = cache.iter().position(|slot| &slot.key == key) else {
            return SessionsAggLookup::Miss;
        };
        if index + 1 < cache.len()
            && let Some(slot) = cache.remove(index)
        {
            cache.push_back(slot);
        }
        let Some(slot) = cache.back() else {
            return SessionsAggLookup::Miss;
        };
        if slot.node_gens != node_gens || slot.nesting_rev != nesting_rev {
            return SessionsAggLookup::Miss;
        }
        if let Some(sig_entry) = &slot.sig_entry
            && sig_entry.reduced_nodes == reduced_nodes
            && sig_entry.errors == errors
        {
            return SessionsAggLookup::Full {
                merged: slot.merged.clone(),
                sig: sig_entry.sig.clone(),
                full_bytes: sig_entry.full_bytes.clone(),
            };
        }
        SessionsAggLookup::MergedOnly(slot.merged.clone())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn store_sessions_agg_sig(
        &self,
        key: &SessionsSlotKey,
        node_gens: &[u64],
        nesting_rev: u64,
        reduced_nodes: Vec<Value>,
        errors: Vec<Value>,
        sig: String,
        full_bytes: Option<CachedSessionsBytes>,
    ) {
        let mut cache = self
            .sessions_agg_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(slot) = cache.iter_mut().find(|slot| {
            &slot.key == key && slot.node_gens == node_gens && slot.nesting_rev == nesting_rev
        }) {
            slot.sig_entry = Some(SessionsSigEntry {
                reduced_nodes,
                errors,
                sig,
                full_bytes,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn store_sessions_agg_bytes(
        &self,
        key: &SessionsSlotKey,
        node_gens: &[u64],
        nesting_rev: u64,
        errors: &[Value],
        sig: &str,
        nodes: Vec<Value>,
        bytes: axum::body::Bytes,
    ) {
        let mut cache = self
            .sessions_agg_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(slot) = cache.iter_mut().find(|slot| {
            &slot.key == key && slot.node_gens == node_gens && slot.nesting_rev == nesting_rev
        }) && let Some(entry) = &mut slot.sig_entry
            && entry.sig == sig
            && entry.errors == errors
        {
            entry.full_bytes = Some((nodes, bytes));
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn store_sessions_agg(
        &self,
        key: SessionsSlotKey,
        node_gens: Vec<u64>,
        nesting_rev: u64,
        merged: Arc<MergedSessions>,
        reduced_nodes: Vec<Value>,
        errors: Vec<Value>,
        sig: String,
        full_bytes: Option<CachedSessionsBytes>,
    ) {
        let mut cache = self
            .sessions_agg_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let next = SessionsAggSlot {
            key,
            node_gens,
            nesting_rev,
            merged,
            sig_entry: Some(SessionsSigEntry {
                reduced_nodes,
                errors,
                sig,
                full_bytes,
            }),
        };
        if let Some(index) = cache.iter().position(|slot| slot.key == next.key) {
            cache.remove(index);
        }
        cache.push_back(next);
        while cache.len() > SESSIONS_AGG_SLOTS {
            cache.pop_front();
        }
    }
}

fn same_move_records(
    left: &[crate::session_links::Record],
    right: &[crate::session_links::Record],
) -> bool {
    left.len() == right.len()
        && left.iter().zip(right.iter()).all(|(a, b)| {
            a.id == b.id
                && a.created_ms == b.created_ms
                && a.move_seq == b.move_seq
                && a.mode == b.mode
                && a.phase == b.phase
                && a.source_node == b.source_node
                && a.target_node == b.target_node
                && a.mappings == b.mappings
        })
}
