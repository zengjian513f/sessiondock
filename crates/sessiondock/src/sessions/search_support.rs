//! Frozen search pools, structural version keys, and transient search projections.

use std::sync::Arc;

use serde_json::{Value, json};

use super::publish::Published;
use super::stamps::{claude_subagent_id, search_data_stamp};
use super::{
    IndexDeps, IndexSnapshot, Prepared, SessionError, SessionStore, ViewSnapshot, Views, prepare,
    search_text,
};

/// The candidate list one search scans, frozen at admission: rows in the
/// published `updated` order plus the index they came from so each view can
/// be built on demand. Views are not retained by the pool; a cached one is
/// borrowed, a miss is streamed and dropped (docs/read-model.md "搜索").
pub struct SearchArcPool {
    /// Shared row `Arc`s from the published list: zero `Value` deep-clones
    /// until a search candidate actually matches.
    pub rows: Arc<Vec<Arc<Value>>>,
    published: Arc<Published>,
}

impl SearchArcPool {
    pub fn row(&self, uid: &str) -> Option<&Value> {
        self.published.row(uid)
    }

    pub fn agent_uid(&self, owner: &str, id: &str) -> Result<&str, SessionError> {
        self.published
            .index
            .agent(owner, id)
            .map(|entry| entry.uid.as_str())
            .ok_or_else(|| SessionError::new(404, "子代理不存在或不属于此主会话"))
    }

    // Internal search keys may name an owned sidecar; public history access
    // continues to require the owner uid plus agent id through `prepare`.
    fn prepare(&self, uid: &str) -> Result<Prepared, SessionError> {
        let entry = self
            .published
            .index
            .candidate(uid)
            .ok_or_else(|| SessionError::new(404, "会话不存在"))?;
        match (&entry.owner, &entry.agent_id) {
            (Some(owner), Some(agent)) => prepare(&self.published, owner, agent),
            _ => prepare(&self.published, uid, ""),
        }
    }
}

/// The candidate rows of the last search pool, reused while the published
/// list is the same (a search that parsed nothing then allocates no rows).
pub(super) struct SearchArcRows {
    published: Arc<Published>,
    rows: Arc<Vec<Arc<Value>>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchFileStamp {
    pub size: u64,
    pub modified: u128,
    pub identity: String,
}

impl SearchFileStamp {
    pub fn to_json(&self) -> Value {
        json!([self.size, self.modified.to_string(), self.identity])
    }

    pub fn matches_json(&self, value: &Value) -> bool {
        let Some(items) = value.as_array() else {
            return false;
        };
        items.len() == 3
            && items[0].is_u64()
            && items[0].as_u64() == Some(self.size)
            && items[1]
                .as_str()
                .is_some_and(|text| eq_u128_decimal(text, self.modified))
            && items[2].as_str() == Some(self.identity.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchChainParent {
    pub path: String,
    pub cut: u64,
    pub data: Option<SearchFileStamp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchChainVersion {
    Parents(Vec<SearchChainParent>),
    Error { status: u16, message: String },
}

impl SearchChainVersion {
    pub fn to_json(&self) -> Value {
        match self {
            Self::Parents(parents) => Value::Array(
                parents
                    .iter()
                    .map(|parent| {
                        json!([
                            parent.path,
                            parent.cut,
                            parent.data.as_ref().map(SearchFileStamp::to_json),
                        ])
                    })
                    .collect(),
            ),
            Self::Error { status, message } => json!({"error": [status, message]}),
        }
    }

    pub fn matches_json(&self, value: &Value) -> bool {
        match self {
            Self::Parents(parents) => value.as_array().is_some_and(|items| {
                items.len() == parents.len()
                    && items.iter().zip(parents).all(|(item, parent)| {
                        item.as_array().is_some_and(|arr| {
                            arr.len() == 3
                                && arr[0].as_str() == Some(parent.path.as_str())
                                && arr[1].is_u64()
                                && arr[1].as_u64() == Some(parent.cut)
                                && match &parent.data {
                                    Some(stamp) => stamp.matches_json(&arr[2]),
                                    None => arr[2].is_null(),
                                }
                        })
                    })
            }),
            Self::Error { status, message } => value.as_object().is_some_and(|map| {
                map.len() == 1
                    && map
                        .get("error")
                        .and_then(Value::as_array)
                        .is_some_and(|arr| {
                            arr.len() == 2
                                && arr[0].is_u64()
                                && arr[0].as_u64() == Some(u64::from(*status))
                                && arr[1].as_str() == Some(message.as_str())
                        })
            }),
        }
    }
}

/// Lossless structural version key for one searchable view (`SessionStore::search_version`):
/// exact field-for-field representation of the on-disk `SCHEMA = 2` JSON version object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchVersionKey {
    pub source: &'static str,
    pub path: String,
    pub data: Option<SearchFileStamp>,
    pub pin: Option<(String, u64)>,
    pub chain: SearchChainVersion,
}

impl SearchVersionKey {
    pub fn to_json(&self) -> Value {
        json!({
            "source": self.source,
            "path": self.path,
            "data": self.data.as_ref().map(SearchFileStamp::to_json),
            "pin": self.pin.as_ref().map(|(tip, stale_end)| json!([tip, stale_end])),
            "chain": self.chain.to_json(),
        })
    }

    pub fn matches_json(&self, value: &Value) -> bool {
        let Some(map) = value.as_object() else {
            return false;
        };
        map.len() == 5
            && map.get("source").and_then(Value::as_str) == Some(self.source)
            && map.get("path").and_then(Value::as_str) == Some(self.path.as_str())
            && map.get("data").is_some_and(|data| match &self.data {
                Some(stamp) => stamp.matches_json(data),
                None => data.is_null(),
            })
            && map.get("pin").is_some_and(|pin| match &self.pin {
                Some((tip, stale_end)) => pin.as_array().is_some_and(|arr| {
                    arr.len() == 2
                        && arr[0].as_str() == Some(tip.as_str())
                        && arr[1].is_u64()
                        && arr[1].as_u64() == Some(*stale_end)
                }),
                None => pin.is_null(),
            })
            && map
                .get("chain")
                .is_some_and(|chain| self.chain.matches_json(chain))
    }
}

/// The version of one main view's searchable text (`SessionStore::search_version`):
/// a structural key that changes exactly when a parse could yield a different
/// body, plus the data file's `dev:ino` and size for the search-text cache's
/// parse budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchVersion {
    pub key: SearchVersionKey,
    pub data: Option<(String, u64)>,
}

fn eq_u128_decimal(text: &str, mut n: u128) -> bool {
    let mut buf = [0u8; 39];
    let mut pos = buf.len();
    if n == 0 {
        pos -= 1;
        buf[pos] = b'0';
    } else {
        while n > 0 {
            pos -= 1;
            buf[pos] = b'0' + (n % 10) as u8;
            n /= 10;
        }
    }
    text.as_bytes() == &buf[pos..]
}

/// One published list plus the index behind it, for consumers that need
/// rows and the verified native catalog from the same snapshot (trash file
/// sets, lifecycle resume/takeover, `/api/live`). No file is parsed for it.
pub struct SessionSnapshot {
    pub list: Value,
    index: Arc<IndexSnapshot>,
}

impl SessionSnapshot {
    /// All physical candidates from exactly the publication behind `list`.
    /// Transfer planning must not rescan midway through graph traversal.
    pub fn index(&self) -> &IndexSnapshot {
        &self.index
    }

    /// Control identity evidence from the index summaries of this snapshot.
    pub fn native_catalog(&self) -> crate::runtime::NativeCatalog {
        self.index.catalog()
    }
}

impl SessionStore {
    /// Rows and the verified native catalog from one fresh index snapshot.
    /// Run on the blocking reader (directory walk).
    pub fn search_snapshot(&self) -> Result<SessionSnapshot, SessionError> {
        let published = self.publish(true)?;
        Ok(SessionSnapshot {
            list: (**published.document()).clone(),
            index: published.index.clone(),
        })
    }

    /// Freeze the candidate list for one search without deep-cloning rows.
    /// Run on the blocking reader.
    pub fn search_arc_pool(&self) -> Result<SearchArcPool, SessionError> {
        let published = self.publish(false)?;
        if let Some(cached) = &self.list_state()?.search_arc_rows
            && Arc::ptr_eq(&cached.published, &published)
        {
            return Ok(SearchArcPool {
                rows: cached.rows.clone(),
                published,
            });
        }
        let rows: Arc<Vec<Arc<Value>>> = Arc::new(
            published
                .rows
                .iter()
                .map(|row| Arc::clone(&row.wire_row))
                .collect(),
        );
        self.list_state()?.search_arc_rows = Some(SearchArcRows {
            published: published.clone(),
            rows: rows.clone(),
        });
        Ok(SearchArcPool { rows, published })
    }

    /// The cached view when it still describes the current files, without
    /// streaming anything.
    pub fn search_view_cached(
        &self,
        pool: &SearchArcPool,
        uid: &str,
    ) -> Result<Option<Arc<ViewSnapshot>>, SessionError> {
        let prepared = pool.prepare(uid)?;
        let deps = IndexDeps {
            index: &prepared.published.index,
        };
        drop(self.views()?);
        Views::cached_current(&self.views, &prepared.request, &deps)
    }

    /// A one-off projection of the main view outside every lock; nothing is
    /// retained (search-text cache misses of idle sessions).
    pub fn search_text_transient(
        &self,
        pool: &SearchArcPool,
        uid: &str,
    ) -> Result<String, SessionError> {
        let prepared = pool.prepare(uid)?;
        let deps = IndexDeps {
            index: &prepared.published.index,
        };
        let prefixes = self.views()?.prefixes();
        search_text(&prepared.request, &deps, Some(&prefixes))
    }

    /// Everything the searchable text of the main view depends on, from
    /// `stat` and the index alone (no file content): the data file version,
    /// the Claude display pin and the declared Codex fixed-prefix chain with
    /// each parent's version — or the graph error that makes it unreadable.
    /// Metadata sidecars, names and rows never enter the text, so they are
    /// deliberately not part of it. 503 when a file cannot be stamped.
    pub fn search_version(
        &self,
        pool: &SearchArcPool,
        uid: &str,
    ) -> Result<SearchVersion, SessionError> {
        let index = &pool.published.index;
        let owner = index
            .candidate(uid)
            .ok_or_else(|| SessionError::new(404, "会话不存在"))?;
        if owner.is_agent() && owner.owner.is_none() {
            return Err(owner
                .owner_error
                .clone()
                .unwrap_or_else(|| SessionError::new(404, "子代理必须通过所属主会话访问")));
        }
        let (data, data_stamp) = match search_data_stamp(owner)? {
            Some(file_stamp) => (
                Some((file_stamp.file_identity, file_stamp.size)),
                Some(SearchFileStamp {
                    size: file_stamp.size,
                    modified: file_stamp.modified,
                    identity: file_stamp.identity,
                }),
            ),
            None => (None, None),
        };
        let pin = (!owner.is_agent()
            && owner.source == "claude"
            && claude_subagent_id(owner.source, &owner.data).is_none())
        .then(|| {
            pool.published
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.timeline(uid))
                .map(|pin| (pin.tip.clone(), pin.stale_end))
        })
        .flatten();
        let chain = match index.physical_chain(uid) {
            Ok(chain) => {
                let mut parents = Vec::with_capacity(chain.len());
                for (parent, cut) in chain {
                    let parent_data =
                        search_data_stamp(parent)?.map(|file_stamp| SearchFileStamp {
                            size: file_stamp.size,
                            modified: file_stamp.modified,
                            identity: file_stamp.identity,
                        });
                    parents.push(SearchChainParent {
                        path: parent.path.to_string_lossy().into_owned(),
                        cut,
                        data: parent_data,
                    });
                }
                SearchChainVersion::Parents(parents)
            }
            Err(error) => SearchChainVersion::Error {
                status: error.status,
                message: error.message,
            },
        };
        Ok(SearchVersion {
            key: SearchVersionKey {
                source: owner.source,
                path: owner.path.to_string_lossy().into_owned(),
                data: data_stamp,
                pin,
                chain,
            },
            data,
        })
    }
}
