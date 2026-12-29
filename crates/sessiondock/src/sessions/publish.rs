//! List publication, metadata enrichment, wire serialization caches, and view decorations.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};

use axum::body::Bytes;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use super::search_support::SearchArcRows;
use super::stamps::pin_for;
use super::{
    CandidateRef, IndexSnapshot, OPEN_TTL, SessionError, SessionStore, ViewSnapshot, index,
    sidebar, views,
};
use crate::metadata::MetadataSnapshot;

type CrossRowInputs = (
    bool,
    bool,
    Option<crate::metadata::NestParent>,
    Option<String>,
    Vec<crate::metadata::Predecessor>,
);

type ProjectedRowCache = Option<(bool, usize, Arc<Value>)>;

pub type PublishedPair = (Option<Arc<Value>>, Option<Arc<Value>>);

#[derive(Clone)]
pub(super) struct PublishedRow {
    pub(super) uid: Arc<str>,
    index_row: Arc<Value>,
    enrich_inputs: CrossRowInputs,
    pub(super) enriched: Arc<Value>,
    enriched_bytes: Arc<[u8]>,
    pub(super) wire_row: Arc<Value>,
    wire_bytes: Arc<[u8]>,
    collapsed_wire_row: Option<Arc<Value>>,
    collapsed_wire_bytes: Option<Arc<[u8]>>,
    sidebar: sidebar::RowSidebar,
    projected_cache: Arc<Mutex<ProjectedRowCache>>,
    ui: crate::ui_events::NormalizedRowUi,
}

impl PublishedRow {
    fn in_project(&self, project: &crate::project_scope::ProjectScope) -> bool {
        self.ui
            .cwd
            .as_deref()
            .is_some_and(|path| project.contains(path))
    }

    fn projected_wire_row(&self, open: bool, count: usize) -> Arc<Value> {
        let mut cache = self
            .projected_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((cached_open, cached_count, cached_row)) = cache.as_ref()
            && *cached_open == open
            && *cached_count == count
        {
            return Arc::clone(cached_row);
        }
        let base = if open {
            &self.wire_row
        } else {
            self.collapsed_wire_row.as_ref().unwrap_or(&self.wire_row)
        };
        let mut row = (**base).clone();
        row["child_count"] = json!(count);
        let arc = Arc::new(row);
        *cache = Some((open, count, Arc::clone(&arc)));
        arc
    }
}

fn write_row_with_child_count(out: &mut Vec<u8>, base_bytes: &[u8], count: usize) {
    if let Some(prefix) = base_bytes.strip_suffix(b"}") {
        out.extend_from_slice(prefix);
        if prefix.ends_with(b"{") {
            out.extend_from_slice(b"\"child_count\":");
        } else {
            out.extend_from_slice(b",\"child_count\":");
        }
        serde_json::to_writer(&mut *out, &count).expect("usize serializes");
        out.push(b'}');
    } else {
        out.extend_from_slice(base_bytes);
    }
}

/// The list as published by the facade: the index snapshot it came from,
/// the metadata revision applied and the signed rows. `built_at` and `sig`
/// are kept while the rows are unchanged, so a forced rescan that finds
/// nothing new republishes the same document.
pub(super) struct Published {
    pub(super) index: Arc<IndexSnapshot>,
    pub(super) metadata: Option<Arc<MetadataSnapshot>>,
    pending_deletions: Arc<BTreeSet<(String, String)>>,
    pub(super) rows: Vec<PublishedRow>,
    total_wire_bytes: usize,
    sig: String,
    built_at: f64,
    doc_token: Arc<()>,
    document: OnceLock<Arc<Value>>,
    /// uid → position in `rows`.
    positions: Arc<HashMap<Arc<str>, usize>>,
}

impl Published {
    pub(super) fn document(&self) -> &Arc<Value> {
        self.document.get_or_init(|| {
            let sessions = self
                .rows
                .iter()
                .map(|row| (*row.enriched).clone())
                .collect();
            Arc::new(index::list_document_at(
                sessions,
                self.sig.clone(),
                self.built_at,
            ))
        })
    }

    pub(super) fn row(&self, uid: &str) -> Option<&Value> {
        self.positions
            .get(uid)
            .and_then(|position| self.rows.get(*position))
            .map(|row| row.enriched.as_ref())
    }

    fn metadata_revision(&self) -> Option<u64> {
        self.metadata.as_ref().map(|snapshot| snapshot.revision())
    }
}

pub(super) type ListPreparation<'a> = dyn Fn(&[Value]) -> Result<(), SessionError> + 'a;

pub(super) type PreparedIdentity = (usize, String, String, String);

pub(super) struct ListState {
    pub(super) published: Option<Arc<Published>>,
    /// Identity and birth evidence prepared for an HTTP list. A partial native
    /// header can keep the same UID/SID while its creation time/cwd completes.
    pub(super) prepared_identities: HashMap<String, PreparedIdentity>,
    pub(super) prepared_seen: Vec<u64>,
    pub(super) prepared_epoch: u64,
    pub(super) prepared_signature: Option<String>,
    /// Owner uids that vanished from the index since the views were last
    /// touched; applied before the next use of the view cache.
    pub(super) evictions: Vec<String>,
    pub(super) search_arc_rows: Option<SearchArcRows>,
}

pub(super) const SERIALIZED_LIST_CACHE_CAP: usize = 16;

/// The serialized `/api/sessions` body of one view (docs/read-model.md
/// "列表响应字节缓存"): the exact bytes a hot request returns while the view
/// document (`sig`, `built_at`, rows) and the cached-view set it borrowed
/// decorations from are the ones it was rendered for.
pub(super) struct SerializedList {
    /// Logical published-document token (`Arc::ptr_eq` across identical publications).
    doc_token: Arc<()>,
    /// `Views::revision` when the decorations were borrowed.
    revision: u64,
    bytes: Bytes,
    prepared: crate::list_sync::PreparedArcList,
    projection: String,
}

pub(super) struct UiSessionsCache {
    doc_token: Arc<()>,
    revision: u64,
    snapshot: Arc<crate::ui_events::SessionsSnapshot>,
}

impl SessionStore {
    /// Publish the list: the index rows (TTL-cached unless `force`) with the
    /// index cursors, the persisted metadata and the timeline pins applied,
    /// re-signed. Cheap when neither the index nor the metadata changed.
    /// Runs the directory walk: call it on a blocking executor.
    pub(super) fn publish(&self, force: bool) -> Result<Arc<Published>, SessionError> {
        self.publish_within(force, index::CHECK_TTL)
    }

    /// `publish` reusing an index younger than `ttl` (see `Index::refresh_within`).
    pub(super) fn publish_within(
        &self,
        force: bool,
        ttl: std::time::Duration,
    ) -> Result<Arc<Published>, SessionError> {
        self.publish_prepared(force, ttl, None)
    }

    fn publish_prepared(
        &self,
        force: bool,
        ttl: std::time::Duration,
        prepare: Option<&ListPreparation<'_>>,
    ) -> Result<Arc<Published>, SessionError> {
        let mut state = self.list_state()?;
        let index = self.index.refresh_within(force, ttl)?;
        if let Some(prepare) = prepare
            && state.prepared_signature.as_deref() != Some(index.sig())
        {
            let rows = index.row_arcs();
            let same_inventory = if rows.len() == state.prepared_identities.len() {
                state.prepared_epoch = state.prepared_epoch.wrapping_add(1);
                if state.prepared_epoch == 0 {
                    state.prepared_seen.fill(0);
                    state.prepared_epoch = 1;
                }
                let epoch = state.prepared_epoch;
                let ListState {
                    prepared_identities,
                    prepared_seen,
                    ..
                } = &mut *state;
                rows.iter().all(|row| {
                    let uid = row["uid"].as_str().unwrap_or("");
                    let sid = row["sid"].as_str().unwrap_or("");
                    let created = row["created"].as_str().unwrap_or("");
                    let cwd = row["cwd"].as_str().unwrap_or("");
                    let Some((slot, k_sid, k_created, k_cwd)) = prepared_identities.get(uid) else {
                        return false;
                    };
                    if k_sid != sid || k_created != created || k_cwd != cwd {
                        return false;
                    }
                    let Some(mark) = prepared_seen.get_mut(*slot) else {
                        return false;
                    };
                    if *mark == epoch {
                        return false;
                    }
                    *mark = epoch;
                    true
                })
            } else {
                false
            };
            if !same_inventory {
                let subset = rows.iter().all(|row| {
                    let uid = row["uid"].as_str().unwrap_or("");
                    let sid = row["sid"].as_str().unwrap_or("");
                    let created = row["created"].as_str().unwrap_or("");
                    let cwd = row["cwd"].as_str().unwrap_or("");
                    state.prepared_identities.get(uid).is_some_and(
                        |(_, k_sid, k_created, k_cwd)| {
                            k_sid == sid && k_created == created && k_cwd == cwd
                        },
                    )
                });
                if !subset {
                    // Prepare this exact inventory before taking the metadata snapshot.
                    // Internal readers/background ticks and incomplete birth metadata
                    // must not consume the first-list gate for a completed native header.
                    prepare(index.sessions())?;
                }
                let mut identities: HashMap<String, PreparedIdentity> =
                    HashMap::with_capacity(rows.len());
                for row in rows {
                    let uid = row["uid"].as_str().unwrap_or("");
                    let sid = row["sid"].as_str().unwrap_or("");
                    let created = row["created"].as_str().unwrap_or("");
                    let cwd = row["cwd"].as_str().unwrap_or("");
                    let next_slot = identities.len();
                    identities
                        .entry(uid.to_owned())
                        .and_modify(|entry| {
                            entry.1.clear();
                            entry.1.push_str(sid);
                            entry.2.clear();
                            entry.2.push_str(created);
                            entry.3.clear();
                            entry.3.push_str(cwd);
                        })
                        .or_insert_with(|| {
                            (
                                next_slot,
                                sid.to_owned(),
                                created.to_owned(),
                                cwd.to_owned(),
                            )
                        });
                }
                state.prepared_seen.clear();
                state.prepared_seen.resize(identities.len(), 0);
                state.prepared_epoch = 0;
                state.prepared_identities = identities;
            }
            match &mut state.prepared_signature {
                Some(sig) => {
                    sig.clear();
                    sig.push_str(index.sig());
                }
                slot @ None => *slot = Some(index.sig().to_owned()),
            }
        }
        let pending_deletions = self
            .trash
            .as_ref()
            .map(|trash| trash.pending_deletions())
            .transpose()
            .map_err(|error| SessionError::new(error.status, error.message))?
            .unwrap_or_default();
        if let Some(metadata) = &self.metadata
            && state
                .published
                .as_ref()
                .is_none_or(|p| p.index.sig() != index.sig())
        {
            let continued: Vec<Value> = index
                .row_arcs()
                .iter()
                .filter(|r| {
                    r["source"] == "codex"
                        && r["continued_in"]
                            .as_str()
                            .is_some_and(|uid| index.has_native_scope(uid))
                })
                .map(|r| (**r).clone())
                .collect();
            if !continued.is_empty()
                && let Err(error) = metadata.observe_continued_records(&continued)
            {
                crate::log::warn(
                    "sessions.continued_index.write",
                    json!({"error":error.message}),
                );
            }
        }
        let metadata = self.metadata.as_ref().map(|store| store.snapshot());
        let revision = metadata.as_ref().map(|snapshot| snapshot.revision());
        if let Some(previous) = &state.published {
            if Arc::ptr_eq(&previous.index, &index)
                && previous.metadata_revision() == revision
                && previous.pending_deletions == pending_deletions
            {
                return Ok(previous.clone());
            }
            if previous.index.sig() == index.sig()
                && previous.metadata_revision() == revision
                && previous.pending_deletions == pending_deletions
            {
                // Same rows from a fresh walk: keep the document (and its
                // built_at), adopt the newest stamps.
                let gone = if previous.index.keys_generation() != index.keys_generation() {
                    previous
                        .index
                        .candidates()
                        .filter(|entry| {
                            entry.owner.is_none() && index.candidate(&entry.uid).is_none()
                        })
                        .map(|entry| entry.uid.clone())
                        .collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                let published = Arc::new(Published {
                    index,
                    metadata,
                    pending_deletions,
                    rows: previous.rows.clone(),
                    total_wire_bytes: previous.total_wire_bytes,
                    sig: previous.sig.clone(),
                    built_at: previous.built_at,
                    doc_token: Arc::clone(&previous.doc_token),
                    document: previous.document.clone(),
                    positions: Arc::clone(&previous.positions),
                });
                state.evictions.extend(gone);
                state.published = Some(published.clone());
                return Ok(published);
            }
        }
        let row_arcs = index.row_arcs();
        let plans = metadata.as_ref().map(|meta| {
            meta.plan_enrich_arcs(row_arcs, |uid| {
                index
                    .candidate(uid)
                    .map(|entry| entry.summary.created.as_str())
            })
        });
        let can_reuse_rows = state.published.as_ref().is_some_and(|prev| {
            prev.metadata_revision() == revision && prev.pending_deletions == pending_deletions
        });
        let mut published_rows = Vec::with_capacity(row_arcs.len());
        let mut positions = HashMap::with_capacity(row_arcs.len());
        let mut total_wire_bytes = 0usize;
        let mut hasher = Sha1::new();
        hasher.update(b"[");
        let mut plans_iter = plans.into_iter().flatten();
        for (position, curr_arc) in row_arcs.iter().enumerate() {
            let plan: CrossRowInputs =
                plans_iter
                    .next()
                    .unwrap_or((false, false, None, None, Vec::new()));
            let uid_opt = curr_arc["uid"].as_str();
            let uid_str = uid_opt.unwrap_or_default();
            let reused = if can_reuse_rows {
                state.published.as_ref().and_then(|prev| {
                    let &prev_pos = prev.positions.get(uid_str)?;
                    let prev_row = prev.rows.get(prev_pos)?;
                    (prev_row.uid.as_ref() == uid_str
                        && Arc::ptr_eq(&prev_row.index_row, curr_arc)
                        && !plan.1
                        && !prev_row.enrich_inputs.1
                        && prev_row.enrich_inputs == plan)
                        .then(|| prev_row.clone())
                })
            } else {
                None
            };
            let pub_row = reused.unwrap_or_else(|| {
                build_published_row(
                    Arc::clone(curr_arc),
                    plan,
                    &index,
                    metadata.as_deref(),
                    &pending_deletions,
                )
            });
            if position > 0 {
                hasher.update(b",");
            }
            hasher.update(&pub_row.enriched_bytes);
            total_wire_bytes = total_wire_bytes.saturating_add(pub_row.wire_bytes.len());
            if uid_opt.is_some() {
                positions.insert(Arc::clone(&pub_row.uid), position);
            }
            published_rows.push(pub_row);
        }
        hasher.update(b"]");
        let sig = format!("{:x}", hasher.finalize());
        let mut built_at = index::epoch_now();
        let mut doc_token = Arc::new(());
        let mut document = OnceLock::new();
        if let Some(previous) = &state.published {
            if previous.sig == sig {
                built_at = previous.built_at;
                if previous.rows.len() == published_rows.len()
                    && previous
                        .rows
                        .iter()
                        .zip(&published_rows)
                        .all(|(a, b)| Arc::ptr_eq(&a.enriched, &b.enriched))
                {
                    doc_token = Arc::clone(&previous.doc_token);
                    document = previous.document.clone();
                }
            }
            // Views of sessions that vanished from the roots are dropped on
            // the next view-cache use; changed files invalidate themselves.
            if previous.index.keys_generation() != index.keys_generation() {
                let gone = previous
                    .index
                    .candidates()
                    .filter(|entry| entry.owner.is_none() && index.candidate(&entry.uid).is_none())
                    .map(|entry| entry.uid.clone())
                    .collect::<Vec<_>>();
                state.evictions.extend(gone);
            }
        }
        let published = Arc::new(Published {
            index,
            metadata,
            pending_deletions,
            rows: published_rows,
            total_wire_bytes,
            sig,
            built_at,
            doc_token,
            document,
            positions: Arc::new(positions),
        });
        state.published = Some(published.clone());
        Ok(published)
    }

    fn list_within(&self, force: bool, ttl: std::time::Duration) -> Result<Value, SessionError> {
        let published = self.publish_within(force, ttl)?;
        let mut document = (**published.document()).clone();
        // Never wait for an open in progress: a list is independent of the
        // sessions being parsed; their anchors simply stay absent.
        if let Ok(views) = self.views.try_lock() {
            view_decorations(&mut document, &views.decorations(), &published);
        }
        Ok(document)
    }

    pub fn list(&self, force: bool) -> Result<Value, SessionError> {
        self.list_within(force, index::CHECK_TTL)
    }

    /// The same membership as the forced session list, without cloning or
    /// decorating the list response just to look up one UID.
    pub(crate) fn has_listed_session(&self, uid: &str) -> Result<bool, SessionError> {
        Ok(self.publish(true)?.row(uid).is_some())
    }

    pub fn published_row(
        &self,
        force: bool,
        uid: &str,
    ) -> Result<Option<Arc<Value>>, SessionError> {
        let published = self.publish(force)?;
        Ok(published
            .positions
            .get(uid)
            .and_then(|&pos| published.rows.get(pos))
            .map(|row| Arc::clone(&row.enriched)))
    }

    pub fn published_pair(
        &self,
        force: bool,
        first: &str,
        second: Option<&str>,
    ) -> Result<PublishedPair, SessionError> {
        let published = self.publish(force)?;
        let lookup = |uid: &str| {
            published
                .positions
                .get(uid)
                .and_then(|&pos| published.rows.get(pos))
                .map(|row| Arc::clone(&row.enriched))
        };
        Ok((lookup(first), second.and_then(lookup)))
    }

    pub fn relation_info(&self, force: bool, uid: &str) -> Result<Option<Value>, SessionError> {
        let published = self.publish(force)?;
        if !published.positions.contains_key(uid) {
            return Ok(None);
        }
        let patched = self
            .views
            .try_lock()
            .ok()
            .map(|views| decorated_rows(&published, &views.decorations(), true))
            .unwrap_or_default();
        let refs: Vec<&Value> = published
            .rows
            .iter()
            .enumerate()
            .map(|(pos, row)| patched.get(&pos).unwrap_or(row.enriched.as_ref()))
            .collect();
        Ok(crate::metadata::relations::info_rows(
            &refs, false, None, uid,
        ))
    }

    pub fn top_level_catalog_bytes(&self, force: bool) -> Result<Vec<u8>, SessionError> {
        let published = self.publish(force)?;
        let mut patched = self
            .views
            .try_lock()
            .ok()
            .map(|views| decorated_rows(&published, &views.decorations(), true))
            .unwrap_or_default();
        let mut out = Vec::with_capacity(
            published
                .total_wire_bytes
                .saturating_add(published.rows.len())
                .saturating_add(128),
        );
        out.extend_from_slice(b"{\"sessions\":[");
        let mut first = true;
        for (pos, row) in published.rows.iter().enumerate() {
            if !crate::metadata::relations::top_level(&row.enriched) {
                continue;
            }
            if !first {
                out.push(b',');
            }
            first = false;
            if let Some(mut decorated) = patched.remove(&pos) {
                if let Some(object) = decorated.as_object_mut() {
                    object.remove("agent_items");
                }
                serde_json::to_writer(&mut out, &decorated).expect("serde_json::Value serializes");
            } else if Arc::ptr_eq(&row.enriched, &row.wire_row) {
                let bytes = row.collapsed_wire_bytes.as_ref().unwrap_or(&row.wire_bytes);
                out.extend_from_slice(bytes);
            } else {
                let mut collapsed = (*row.enriched).clone();
                if let Some(object) = collapsed.as_object_mut() {
                    object.remove("agent_items");
                }
                serde_json::to_writer(&mut out, &collapsed).expect("serde_json::Value serializes");
            }
        }
        let built_at_value = Value::from(published.built_at);
        out.extend_from_slice(b"],\"sig\":");
        serde_json::to_writer(&mut out, &published.sig).expect("serde_json::Value serializes");
        out.extend_from_slice(b",\"built_at\":");
        serde_json::to_writer(&mut out, &built_at_value).expect("serde_json::Value serializes");
        out.push(b'}');
        Ok(out)
    }

    /// The list for liveness pairing (`/api/live`, the spawner tick): rows
    /// up to `OPEN_TTL` old are good enough to pair processes with sessions,
    /// so the 3 s poll shares one walk with the SSE publisher instead of
    /// forcing its own every time the roots changed.
    pub fn list_recent(&self) -> Result<Value, SessionError> {
        self.list_within(false, OPEN_TTL)
    }

    /// `list_recent` without the clone and the view decorations: the
    /// published document itself (rows, `sig`, `built_at`), for consumers
    /// that read topology fields only (`/api/live`) and key their own
    /// caches on its identity. The same `Arc` comes back while the rows
    /// and metadata are unchanged.
    pub fn recent_document(&self) -> Result<Arc<Value>, SessionError> {
        Ok(self.publish_within(false, OPEN_TTL)?.document().clone())
    }

    /// The published list with cached cursor decorations and wire warnings.
    pub fn list_view(&self, force: bool) -> Result<Value, SessionError> {
        let published = self.publish(force)?;
        Ok(self.render_wire_value(&published))
    }

    /// Normalized session-list and cursor snapshot for `/api/events`, cached
    /// across observer ticks while the published document and view-decoration
    /// revision stay unchanged.
    pub(crate) fn ui_sessions_snapshot(
        &self,
    ) -> Result<Arc<crate::ui_events::SessionsSnapshot>, SessionError> {
        let published = self.publish(false)?;
        {
            let cache = self
                .ui_sessions
                .lock()
                .map_err(|_| SessionError::new(500, "会话事件缓存锁不可用"))?;
            if let Some(entry) = cache.as_ref()
                && Arc::ptr_eq(&entry.doc_token, &published.doc_token)
                && entry.revision == self.views_revision.load(Ordering::Acquire)
            {
                return Ok(entry.snapshot.clone());
            }
        }
        let (mut patched, revision) = self.try_decorated_wire_rows(&published);
        let mut items = Vec::with_capacity(published.rows.len());
        for (pos, row) in published.rows.iter().enumerate() {
            if let Some(decorated) = patched.remove(&pos) {
                items.push(crate::ui_events::normalize_row_ui(
                    decorated,
                    Some(&row.uid),
                ));
            } else {
                items.push(row.ui.clone());
            }
        }
        let snapshot = Arc::new(crate::ui_events::SessionsSnapshot::from_node_rows(items));
        if let Some(revision) = revision {
            let mut cache = self
                .ui_sessions
                .lock()
                .map_err(|_| SessionError::new(500, "会话事件缓存锁不可用"))?;
            let superseded = cache.as_ref().is_some_and(|entry| {
                Arc::ptr_eq(&entry.doc_token, &published.doc_token) && entry.revision > revision
            });
            if !superseded {
                *cache = Some(UiSessionsCache {
                    doc_token: Arc::clone(&published.doc_token),
                    revision,
                    snapshot: snapshot.clone(),
                });
            }
        }
        Ok(snapshot)
    }

    /// Run topology preparation once per newly listed native identity, before
    /// metadata enrichment/signing. The inventory cannot advance between preparation
    /// and rendering; process discovery itself belongs to the caller.
    pub(crate) fn list_view_bytes_prepared(
        &self,
        force: bool,
        sig: &str,
        projection: Option<(&[sidebar::ExpandedParent], &str)>,
        project: Option<&crate::project_scope::ProjectScope>,
        prepare: impl Fn(&[Value]) -> Result<(), SessionError>,
    ) -> Result<(Bytes, Option<crate::list_sync::PreparedArcList>), SessionError> {
        let published = self.publish_prepared(force, index::CHECK_TTL, Some(&prepare))?;
        self.published_view_bytes(published, force, sig, projection, project)
    }

    fn published_view_bytes(
        &self,
        published: Arc<Published>,
        force: bool,
        sig: &str,
        projection: Option<(&[sidebar::ExpandedParent], &str)>,
        project: Option<&crate::project_scope::ProjectScope>,
    ) -> Result<(Bytes, Option<crate::list_sync::PreparedArcList>), SessionError> {
        let mut projection_key = projection.map_or_else(String::new, |(expanded, _)| {
            format!(
                ":main:{}",
                serde_json::to_string(expanded).expect("expanded parents serialize")
            )
        });
        if let Some(project) = project {
            projection_key.push_str(":project:");
            projection_key.push_str(project.path());
        }
        let view_sig = if projection_key.is_empty() {
            published.sig.clone()
        } else {
            format!("{}{}", published.sig, projection_key)
        };
        if !force && !sig.is_empty() && view_sig == sig {
            let unchanged = json!({"unchanged": true, "sig": sig});
            return Ok((
                Bytes::from(serde_json::to_vec(&unchanged).expect("serde_json::Value serializes")),
                None,
            ));
        }
        if !force {
            let mut caches = self
                .serialized
                .lock()
                .map_err(|_| SessionError::new(500, "会话列表缓存锁不可用"))?;
            let current_revision = self.views_revision.load(Ordering::Acquire);
            if let Some(idx) = caches.iter().position(|entry| {
                entry.projection == projection_key
                    && Arc::ptr_eq(&entry.doc_token, &published.doc_token)
                    && entry.revision == current_revision
            }) {
                let entry = caches.remove(idx).expect("matched cache index");
                let out = (entry.bytes.clone(), Some(entry.prepared.clone()));
                caches.push_back(entry);
                return Ok(out);
            }
        }
        let (mut patched, revision) = self.try_decorated_wire_rows(&published);
        let (mut out, session_arcs, child_counts) = if let Some((expanded, node_id)) = projection {
            let plan = sidebar::plan(
                published
                    .rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| project.is_none_or(|scope| row.in_project(scope)))
                    .map(|(pos, row)| (pos, &row.sidebar)),
                expanded,
                node_id,
            );
            let est_bytes = plan.retained.iter().fold(160usize, |acc, item| {
                let row = &published.rows[item.pos];
                let base_len = if item.open {
                    row.wire_bytes.len()
                } else {
                    row.collapsed_wire_bytes
                        .as_ref()
                        .map_or(row.wire_bytes.len(), |bytes| bytes.len())
                };
                acc.saturating_add(base_len).saturating_add(28)
            });
            let mut out = Vec::with_capacity(est_bytes);
            out.extend_from_slice(b"{\"sessions\":[");
            let mut session_arcs = Vec::with_capacity(plan.retained.len());
            for (out_idx, item) in plan.retained.iter().enumerate() {
                if out_idx > 0 {
                    out.push(b',');
                }
                let row = &published.rows[item.pos];
                if let Some(mut decorated) = patched.remove(&item.pos) {
                    if !item.open
                        && let Some(object) = decorated.as_object_mut()
                    {
                        object.remove("agent_items");
                    }
                    decorated["child_count"] = json!(item.child_count);
                    serde_json::to_writer(&mut out, &decorated)
                        .expect("serde_json::Value serializes");
                    session_arcs.push(Arc::new(decorated));
                } else {
                    let base_bytes = if item.open {
                        &row.wire_bytes
                    } else {
                        row.collapsed_wire_bytes.as_ref().unwrap_or(&row.wire_bytes)
                    };
                    write_row_with_child_count(&mut out, base_bytes, item.child_count);
                    session_arcs.push(row.projected_wire_row(item.open, item.child_count));
                }
            }
            (out, session_arcs, Some(plan.child_counts))
        } else {
            let (est_bytes, est_rows) = if let Some(scope) = project {
                published
                    .rows
                    .iter()
                    .filter(|row| row.in_project(scope))
                    .fold((128usize, 0usize), |(bytes, count), row| {
                        (bytes.saturating_add(row.wire_bytes.len() + 1), count + 1)
                    })
            } else {
                (
                    published
                        .total_wire_bytes
                        .saturating_add(published.rows.len())
                        .saturating_add(128),
                    published.rows.len(),
                )
            };
            let mut out = Vec::with_capacity(est_bytes);
            out.extend_from_slice(b"{\"sessions\":[");
            let mut session_arcs = Vec::with_capacity(est_rows);
            let mut first = true;
            for (pos, row) in published.rows.iter().enumerate() {
                if let Some(scope) = project
                    && !row.in_project(scope)
                {
                    continue;
                }
                if !first {
                    out.push(b',');
                }
                first = false;
                if let Some(decorated) = patched.remove(&pos) {
                    serde_json::to_writer(&mut out, &decorated)
                        .expect("serde_json::Value serializes");
                    session_arcs.push(Arc::new(decorated));
                } else {
                    out.extend_from_slice(&row.wire_bytes);
                    session_arcs.push(Arc::clone(&row.wire_row));
                }
            }
            (out, session_arcs, None)
        };
        let built_at_value = Value::from(published.built_at);
        out.extend_from_slice(b"],\"sig\":");
        serde_json::to_writer(&mut out, &view_sig).expect("serde_json::Value serializes");
        out.extend_from_slice(b",\"built_at\":");
        serde_json::to_writer(&mut out, &built_at_value).expect("serde_json::Value serializes");
        let mut envelope = serde_json::Map::with_capacity(3);
        envelope.insert("sig".into(), Value::String(view_sig));
        envelope.insert("built_at".into(), built_at_value);
        if let Some(child_counts) = child_counts {
            out.extend_from_slice(b",\"child_counts\":");
            serde_json::to_writer(&mut out, &child_counts).expect("serde_json::Value serializes");
            envelope.insert("child_counts".into(), child_counts);
        }
        out.push(b'}');
        let bytes = Bytes::from(out);
        let prepared = crate::list_sync::PreparedArcList {
            rows_token: Arc::new(()),
            envelope,
            collections: vec![("sessions", "uid", Arc::new(session_arcs))],
        };
        if let Some(revision) = revision {
            let mut caches = self
                .serialized
                .lock()
                .map_err(|_| SessionError::new(500, "会话列表缓存锁不可用"))?;
            let superseded = caches.iter().any(|entry| {
                entry.projection == projection_key
                    && Arc::ptr_eq(&entry.doc_token, &published.doc_token)
                    && entry.revision > revision
            });
            if !superseded {
                caches.retain(|entry| entry.projection != projection_key);
                if caches.len() >= SERIALIZED_LIST_CACHE_CAP {
                    caches.pop_front();
                }
                caches.push_back(SerializedList {
                    doc_token: Arc::clone(&published.doc_token),
                    revision,
                    bytes: bytes.clone(),
                    prepared: prepared.clone(),
                    projection: projection_key,
                });
            }
        }
        Ok((bytes, Some(prepared)))
    }

    fn try_decorated_wire_rows(
        &self,
        published: &Published,
    ) -> (HashMap<usize, Value>, Option<u64>) {
        match self.views.try_lock().ok() {
            Some(views) => (
                decorated_wire_rows(published, &views.decorations()),
                Some(views.revision()),
            ),
            None => (HashMap::new(), None),
        }
    }

    /// The published list rendered for the wire: assembled from pre-stripped
    /// `wire_row`s, decorated from the view cache when its lock is free (an
    /// open in progress is never waited for; anchors then stay absent).
    fn render_wire_value(&self, published: &Published) -> Value {
        let (mut patched, _) = self.try_decorated_wire_rows(published);
        let mut sessions = Vec::with_capacity(published.rows.len());
        for (pos, row) in published.rows.iter().enumerate() {
            if let Some(decorated) = patched.remove(&pos) {
                sessions.push(decorated);
            } else {
                sessions.push((*row.wire_row).clone());
            }
        }
        index::list_document_at(sessions, published.sig.clone(), published.built_at)
    }
}

fn build_published_row(
    index_row: Arc<Value>,
    enrich_inputs: CrossRowInputs,
    index: &IndexSnapshot,
    metadata: Option<&MetadataSnapshot>,
    pending_deletions: &BTreeSet<(String, String)>,
) -> PublishedRow {
    let mut row = (*index_row).clone();
    index_cursors(&mut row, index);
    if let Some(metadata) = metadata {
        metadata.apply_row_enrich(&mut row, &enrich_inputs);
        timeline_pin_row(&mut row, index, metadata);
    }
    if !pending_deletions.is_empty() {
        let source = row["source"].as_str().unwrap_or_default();
        let sid = row["sid"].as_str().unwrap_or_default();
        if pending_deletions
            .iter()
            .any(|(del_src, del_sid)| del_src == source && del_sid == sid)
        {
            row["pending_delete"] = json!(true);
        }
    }
    let enriched_bytes: Arc<[u8]> = serde_json::to_vec(&row).expect("row serialize").into();
    let uid: Arc<str> = Arc::from(row["uid"].as_str().unwrap_or_default());
    let has_removable_warnings = (row["supported"] != false
        && row.get("migration_warnings").is_some())
        || row
            .get("agent_items")
            .and_then(Value::as_array)
            .is_some_and(|items| {
                items.iter().any(|item| {
                    item["supported"] != false && item.get("migration_warnings").is_some()
                })
            });
    let (enriched, wire_row, wire_bytes, ui) = if has_removable_warnings {
        let mut stripped = row.clone();
        strip_single_row_warnings(&mut stripped);
        let wire_bytes: Arc<[u8]> = serde_json::to_vec(&stripped).expect("row serialize").into();
        let ui = crate::ui_events::normalize_row_ui(stripped.clone(), Some(&uid));
        (Arc::new(row), Arc::new(stripped), wire_bytes, ui)
    } else {
        let ui = crate::ui_events::normalize_row_ui(row.clone(), Some(&uid));
        let enriched = Arc::new(row);
        let wire_row = Arc::clone(&enriched);
        let wire_bytes = Arc::clone(&enriched_bytes);
        (enriched, wire_row, wire_bytes, ui)
    };
    let sidebar = sidebar::RowSidebar::from_wire_row(&wire_row);
    let (collapsed_wire_row, collapsed_wire_bytes) = if wire_row
        .as_object()
        .is_some_and(|object| object.contains_key("agent_items"))
    {
        let mut collapsed = (*wire_row).clone();
        if let Some(object) = collapsed.as_object_mut() {
            object.remove("agent_items");
        }
        let bytes: Arc<[u8]> = serde_json::to_vec(&collapsed)
            .expect("row serialize")
            .into();
        (Some(Arc::new(collapsed)), Some(bytes))
    } else {
        (None, None)
    };
    PublishedRow {
        uid,
        index_row,
        enrich_inputs,
        enriched,
        enriched_bytes,
        wire_row,
        wire_bytes,
        collapsed_wire_row,
        collapsed_wire_bytes,
        sidebar,
        projected_cache: Arc::new(Mutex::new(None)),
        ui,
    }
}

/// The physical part of the message cursor from the index: `{end, head}`
/// of the committed prefix, for supported rows and their agent items. The
/// semantic `anchor` needs the projection and is added from a cached view.
fn index_cursors(row: &mut Value, index: &IndexSnapshot) {
    let Some(uid) = row["uid"].as_str() else {
        return;
    };
    let uid = uid.to_owned();
    if row["supported"] != false
        && let Some(entry) = index.candidate(&uid)
        && let Some(cursor) = index_cursor(entry)
    {
        row["cursor"] = cursor;
    }
    // `get_mut`, never `row["agent_items"]`: IndexMut would insert a null.
    if let Some(items) = row.get_mut("agent_items").and_then(Value::as_array_mut) {
        for item in items {
            if item["supported"] != false
                && let Some(id) = item["id"].as_str()
                && let Some(entry) = index.agent(&uid, id)
                && let Some(cursor) = index_cursor(entry)
            {
                item["cursor"] = cursor;
            }
        }
    }
}

fn index_cursor(entry: &CandidateRef) -> Option<Value> {
    match (entry.committed(), entry.cursor_head()) {
        (Some(end), Some(head)) => Some(json!({"end": end, "head": head})),
        // A Grok/OpenCode/Agy/Kiro session without a chat file projects to an empty history.
        _ if matches!(entry.source, "grok" | "opencode" | "agy" | "kiro")
            && entry.stamp.is_none() =>
        {
            Some(json!({"end": 0, "head": views::head(&[], 0)}))
        }
        _ => None,
    }
}

/// The persisted Claude display pin on its row, from the metadata alone:
/// `retired:false` is certain while the file has not grown past the pinned
/// boundary; otherwise retirement needs the projection and comes from the
/// cached view (`view_decorations`) or the opened session.
fn timeline_pin_row(row: &mut Value, index: &IndexSnapshot, metadata: &MetadataSnapshot) {
    let Some(uid) = row["uid"].as_str() else {
        return;
    };
    let Some(entry) = index.candidate(uid) else {
        return;
    };
    if entry.source != "claude" || entry.is_agent() {
        return;
    }
    let Some(pin) = metadata.timeline(uid) else {
        return;
    };
    let mut value = json!({
        "target": pin.target, "tip": pin.tip, "stale_end": pin.stale_end,
        "pinned_at": pin.pinned_at, "native_rewind": false,
    });
    if pin.cli {
        value["cli"] = json!(true);
    }
    if entry.committed() == Some(pin.stale_end) {
        value["retired"] = json!(false);
    }
    row["timeline_pin"] = value;
}

/// Public list rows carry `migration_warnings` only when unsupported (the
/// fatal reason, like the batch-35 contract); the non-fatal notes of a
/// supported row (and of its `agent_items`) stay in the detail `meta` only.
/// Nothing in the frontend reads it.
fn strip_single_row_warnings(row: &mut Value) {
    fn strip(row: &mut Value) {
        if row["supported"] != false
            && let Some(object) = row.as_object_mut()
        {
            object.remove("migration_warnings");
        }
    }
    strip(row);
    // `get_mut`, never `row["agent_items"]`: IndexMut would insert a null.
    for item in row
        .get_mut("agent_items")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        strip(item);
    }
}

fn decorated_wire_rows(
    published: &Published,
    views: &BTreeMap<(String, String), Arc<ViewSnapshot>>,
) -> HashMap<usize, Value> {
    decorated_rows(published, views, false)
}

fn can_decorate_view(published: &Published, uid: &str, agent: &str, view: &ViewSnapshot) -> bool {
    if agent.is_empty() {
        published
            .index
            .candidate(uid)
            .is_some_and(|entry| view.view.parsed.candidate.is_version_of(entry))
            && view.view.parsed.pin
                == pin_for(
                    published.metadata.as_ref(),
                    &view.view.parsed.candidate,
                    uid,
                )
    } else {
        published
            .index
            .agent(uid, agent)
            .is_some_and(|entry| view.view.parsed.candidate.is_version_of(entry))
    }
}

fn apply_view_decoration(row: &mut Value, agent: &str, view: &ViewSnapshot) {
    if agent.is_empty() {
        if row["cursor"].is_object() {
            row["cursor"]["anchor"] = json!(view.anchor);
        }
        if row["timeline_pin"].is_object() && view.view.meta["timeline_pin"].is_object() {
            row["timeline_pin"] = view.view.meta["timeline_pin"].clone();
        }
    } else if let Some(items) = row.get_mut("agent_items").and_then(Value::as_array_mut) {
        for item in items {
            if item["id"].as_str() == Some(agent) && item["cursor"].is_object() {
                item["cursor"]["anchor"] = json!(view.anchor);
            }
        }
    }
}

fn decorated_rows(
    published: &Published,
    views: &BTreeMap<(String, String), Arc<ViewSnapshot>>,
    use_enriched: bool,
) -> HashMap<usize, Value> {
    let mut patched = HashMap::new();
    if views.is_empty() {
        return patched;
    }
    for ((uid, agent), view) in views {
        let Some(&pos) = published.positions.get(uid.as_str()) else {
            continue;
        };
        let Some(base) = published
            .rows
            .get(pos)
            .filter(|row| row.uid.as_ref() == uid.as_str())
        else {
            continue;
        };
        let source_row = if use_enriched {
            &base.enriched
        } else {
            &base.wire_row
        };
        if !can_decorate_view(published, uid, agent, view)
            || (!agent.is_empty() && !source_row.get("agent_items").is_some_and(Value::is_array))
        {
            continue;
        }
        let row = patched.entry(pos).or_insert_with(|| (**source_row).clone());
        apply_view_decoration(row, agent, view);
    }
    patched
}

/// Borrow from the view cache what the list cannot derive itself, for every
/// row whose cached view is exactly the file version (and pin) the index
/// published: the semantic `cursor.anchor` and the pin's retirement state.
fn view_decorations(
    document: &mut Value,
    views: &BTreeMap<(String, String), Arc<ViewSnapshot>>,
    published: &Published,
) {
    if views.is_empty() {
        return;
    }
    let Some(rows) = document["sessions"].as_array_mut() else {
        return;
    };
    for ((uid, agent), view) in views {
        let Some(&pos) = published.positions.get(uid.as_str()) else {
            continue;
        };
        let Some(row) = rows
            .get_mut(pos)
            .filter(|row| row["uid"].as_str() == Some(uid.as_str()))
        else {
            continue;
        };
        if can_decorate_view(published, uid, agent, view) {
            apply_view_decoration(row, agent, view);
        }
    }
}
