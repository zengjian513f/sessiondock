//! The hub's node registry (`hub.py` `Registry`): `hub-nodes.json`, node
//! health with offline strikes, the per-node offline cache with its on-disk
//! session snapshot, conditional `sig` probes and the streaming search reader.
//!
//! The hub owns node state. `Monitor` checks every enabled node each
//! `PROBE_INTERVAL` (and at once when nudged by a user action); page requests
//! only consult that state and never wait on a node known to be down. Machines
//! being switched off is normal, so the last session list of each node is
//! persisted under the cache directory and shown as an offline cache until the
//! node is back. Registration stays a server-side operation: it validates the
//! URL against the allowed networks, asks the node's `/api/meta` and uses the
//! returned `node_id` as the primary key.
//!
//! Locking: one `std::sync::Mutex` over nodes/cache/health, never held across
//! network I/O (a cold search must not serialize heartbeats and lists).

mod agg_cache;
mod config;
mod monitor;
mod query;

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, atomic::AtomicU64},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use indexmap::IndexMap;
use serde_json::Value;
use tokio::sync::Notify;

use super::identity::is_node_id;

pub(crate) use agg_cache::{
    HubSessionRow, MergedSessions, MergedTermList, SessionRows, SessionsAggLookup, SessionsSlotKey,
    TermListAggLookup, TermListAnswerKey,
};
use agg_cache::{NestingState, SessionsAggSlot, TermListAggSlot};
pub use config::{
    DEFAULT_NETWORKS, Health, NODE_PALETTE, Network, Node, NodeRow, Registration, RegistryError,
    parse_networks,
};
pub use monitor::Monitor;
pub(super) use query::write_snapshot_file;
use query::{CacheKey, Cached};
pub use query::{Fetched, Query, SearchEvent, encode_query, stale_payload};

pub const PROBE_INTERVAL: Duration = Duration::from_secs(10);
/// A node that is currently online is only painted offline after this many
/// consecutive failed checks: one slow answer from a busy machine, or a
/// service restart during deployment, must not gray out its console.
pub const OFFLINE_STRIKES: u32 = 2;
/// Paths whose last good answer is served while the node is offline.
pub const CACHED_PATHS: [&str; 2] = ["/api/sessions", "/api/term/list"];
const CACHE_LIMIT: usize = 128;
const CHECK_CONCURRENCY: usize = 16;

type TransferLinksMap = Arc<Mutex<BTreeMap<String, crate::session_links::Record>>>;
pub(crate) type TransferLinksHandle = (TransferLinksMap, Arc<AtomicU64>);

struct Inner {
    nodes: Vec<Node>,
    /// Insertion-ordered so the variant bound evicts the oldest entry.
    cache: IndexMap<CacheKey, Cached>,
    health: HashMap<String, Health>,
}

pub struct Registry {
    pub(crate) transfer_links: OnceLock<TransferLinksHandle>,
    path: PathBuf,
    snapshot_dir: PathBuf,
    snapshots: Arc<super::snapshots::Snapshots>,
    networks: Vec<Network>,
    inner: Mutex<Inner>,
    wake: Notify,
    list_responses: crate::list_sync::RemoteCache,
    nesting_state: Mutex<NestingState>,
    sessions_agg_cache: Mutex<VecDeque<SessionsAggSlot>>,
    term_list_agg_cache: Mutex<VecDeque<TermListAggSlot>>,
}

impl Registry {
    /// Load `hub-nodes.json` (absent = empty), validate every URL and seed the
    /// offline cache of enabled nodes from their snapshots.
    pub fn open(path: &Path, networks: Vec<Network>, cache_dir: &Path) -> io::Result<Self> {
        let nodes: Vec<Node> = match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: {error}", path.display()),
                )
            })?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        let registry = Self {
            transfer_links: OnceLock::new(),
            path: path.to_path_buf(),
            snapshot_dir: cache_dir.to_path_buf(),
            snapshots: Arc::new(super::snapshots::Snapshots::new(
                cache_dir.to_path_buf(),
                Duration::from_secs(60),
            )),
            networks,
            inner: Mutex::new(Inner {
                nodes: Vec::new(),
                cache: IndexMap::new(),
                health: HashMap::new(),
            }),
            wake: Notify::new(),
            list_responses: Default::default(),
            nesting_state: Mutex::new(NestingState::new()),
            sessions_agg_cache: Mutex::new(VecDeque::new()),
            term_list_agg_cache: Mutex::new(VecDeque::new()),
        };
        for node in &nodes {
            if !is_node_id(&node.id) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: invalid node id", path.display()),
                ));
            }
            registry.validate_url(&node.url).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: {error}", path.display()),
                )
            })?;
        }
        {
            let mut inner = registry.lock();
            for node in nodes.iter().filter(|node| node.enabled()) {
                registry.load_snapshot(&mut inner, node);
            }
            inner.nodes = nodes;
        }
        Ok(registry)
    }

    pub fn with_snapshot_interval(mut self, interval: Duration) -> Self {
        let snapshots = super::snapshots::Snapshots::new(self.snapshot_dir.clone(), interval);
        for (key, cached) in &self.lock().cache {
            if key.1 == "/api/sessions" && key.2.is_empty() {
                snapshots.seed(
                    &key.0,
                    cached.data.get("sig").cloned().unwrap_or(Value::Null),
                );
            }
        }
        self.snapshots = Arc::new(snapshots);
        self
    }

    pub async fn flush_snapshots(&self) {
        self.snapshots.flush(None, true).await;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    // ---- node state -------------------------------------------------------

    pub fn snapshot_path(&self, nid: &str) -> PathBuf {
        self.snapshot_dir.join(format!("{nid}.sessions.json"))
    }

    /// Seed the offline cache from disk so a switched-off machine still lists
    /// its sessions after a hub restart. State stays unknown until the monitor
    /// has checked the node.
    fn load_snapshot(&self, inner: &mut Inner, node: &Node) {
        let Ok(bytes) = fs::read(self.snapshot_path(&node.id)) else {
            return;
        };
        let Ok(raw) = serde_json::from_slice::<Value>(&bytes) else {
            return;
        };
        let Some(stamp) = number(&raw["stamp"]) else {
            return;
        };
        let data = raw["data"].clone();
        if !data.is_object() || !data["sessions"].is_array() {
            return;
        }
        self.snapshots
            .seed(&node.id, data.get("sig").cloned().unwrap_or(Value::Null));
        let data = Arc::new(data);
        let session_rows = HubSessionRow::slice_from_payload("/api/sessions", &data);
        inner.cache.insert(
            sessions_key(&node.id),
            Cached::new(stamp, data, session_rows, None),
        );
        inner.health.entry(node.id.clone()).or_insert(Health {
            online: None,
            last_seen: Some(stamp),
            ..Health::default()
        });
    }

    fn drop_snapshot(&self, nid: &str) {
        self.snapshots.remove(nid);
    }

    /// Health of one node; `None` when the monitor never recorded it (or the
    /// node is disabled).
    pub fn state(&self, nid: &str) -> Option<Health> {
        self.lock().health.get(nid).cloned()
    }

    pub fn offline(&self, nid: &str) -> bool {
        self.state(nid)
            .is_some_and(|health| health.online == Some(false))
    }

    /// Ask the monitor to re-check now (a user just acted on an offline node).
    pub fn nudge(&self) {
        self.wake.notify_one();
    }

    /// 只含启用的机器：聚合、监控、代理和 uid 解析都从这里取，停用的机器对它们
    /// 不存在（双系统的两台机器有一台开着另一台必然关着，不必反复去探）。
    pub fn all(&self) -> Vec<Node> {
        self.lock()
            .nodes
            .iter()
            .filter(|node| node.enabled())
            .cloned()
            .collect()
    }

    pub fn get(&self, nid: &str) -> Option<Node> {
        self.all().into_iter().find(|node| node.id == nid)
    }

    /// 包括停用的机器；只有设置页改属性（含重新启用）用它。
    pub fn find(&self, nid: &str) -> Option<Node> {
        self.lock()
            .nodes
            .iter()
            .find(|node| node.id == nid)
            .cloned()
    }
}

fn sessions_key(nid: &str) -> CacheKey {
    (nid.to_string(), "/api/sessions".to_string(), String::new())
}

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs_f64())
        .unwrap_or(0.0)
}

/// `os.open(O_WRONLY|O_CREAT|O_TRUNC, 0o600)`.
fn private_create(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}
