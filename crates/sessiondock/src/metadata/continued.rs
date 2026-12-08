//! Private index of verified Codex rollout edges. Observing a native generation
//! does not edit the user's session preferences. Multiple successors remain
//! distinct so a saved link can report ambiguity.
use rusqlite::{Connection, OpenFlags, params};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::Path,
    sync::Mutex,
};

type SidEdges = HashMap<String, HashSet<String>>;
pub(super) type EdgeCache = HashMap<String, SidEdges>;

#[derive(Default)]
pub(crate) struct Records(BTreeMap<String, BTreeMap<String, Vec<String>>>);

impl Records {
    pub(crate) fn read(dir: &Path) -> rusqlite::Result<Self> {
        let path = dir.join("continued-records.sqlite");
        if !path.exists() {
            return Ok(Self::default());
        }
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut query = db.prepare("SELECT sid, current, previous FROM edges")?;
        let mut result = Self::default();
        for pair in query.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))? {
            let (sid, current, previous) = pair?;
            result
                .0
                .entry(sid)
                .or_default()
                .entry(current)
                .or_default()
                .push(previous);
        }
        Ok(result)
    }

    pub(crate) fn previous(&self, uid: &str, sid: &str) -> BTreeSet<String> {
        let mut result = BTreeSet::new();
        let Some(edges) = self.0.get(sid) else {
            return result;
        };
        let mut pending = vec![uid];
        while let Some(current) = pending.pop() {
            for prior in edges.get(current).into_iter().flatten() {
                if prior != uid && result.insert(prior.clone()) {
                    pending.push(prior);
                }
            }
        }
        result
    }
}

pub(super) fn observe(
    dir: &Path,
    rows: &[serde_json::Value],
    known: &Mutex<EdgeCache>,
) -> rusqlite::Result<()> {
    let edges = || {
        rows.iter()
            .filter(|r| r["source"] == "codex")
            .filter_map(|r| {
                Some((
                    r["sid"].as_str()?,
                    r["uid"].as_str()?,
                    r["continued_in"].as_str()?,
                ))
            })
    };
    if edges().next().is_none() {
        return Ok(());
    }
    let path = dir.join("continued-records.sqlite");
    let mut cache = known.lock().unwrap_or_else(|e| e.into_inner());
    if !cache.is_empty() && !path.is_file() {
        cache.clear();
    }
    let is_cached = |cache: &EdgeCache, sid: &str, previous: &str, current: &str| {
        cache
            .get(sid)
            .and_then(|by_prev| by_prev.get(previous))
            .is_some_and(|currents| currents.contains(current))
    };
    if !cache.is_empty()
        && edges().all(|(sid, previous, current)| is_cached(&cache, sid, previous, current))
    {
        return Ok(());
    }
    let mut db = Connection::open(&path)?;
    let tx = db.transaction()?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS edges(sid TEXT NOT NULL,current TEXT NOT NULL, previous TEXT NOT NULL, PRIMARY KEY(sid,current,previous)) WITHOUT ROWID")?;
    let mut inserted = Vec::new();
    {
        let mut add =
            tx.prepare("INSERT OR IGNORE INTO edges(sid,current,previous) VALUES (?1,?2,?3)")?;
        for (sid, previous, current) in edges() {
            if !is_cached(&cache, sid, previous, current) {
                add.execute(params![sid, current, previous])?;
                inserted.push((sid, previous, current));
            }
        }
    }
    tx.commit()?;
    for (sid, previous, current) in inserted {
        cache
            .entry(sid.to_owned())
            .or_default()
            .entry(previous.to_owned())
            .or_default()
            .insert(current.to_owned());
    }
    Ok(())
}
