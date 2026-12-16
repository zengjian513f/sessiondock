//! Private bridge evidence. Native session files are never used as a journal.
use crate::sdk_common::blocking_io;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

const UPSERT_CHECKPOINT_SQL: &str =
    "INSERT INTO checkpoint VALUES(1,?1) ON CONFLICT(id) DO UPDATE SET state=excluded.state";
const UPSERT_ITEM_SQL: &str = "INSERT INTO items VALUES(?1,?2,?3) ON CONFLICT(owner,ordinal) DO UPDATE SET value=excluded.value";
const DELETE_TAIL_SQL: &str = "DELETE FROM items WHERE owner=?1 AND ordinal>=?2";

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Rpc {
    pub key: String,
    pub id: Option<u64>,
    pub write_id: String,
    pub frame: Value,
    pub delivery: Option<String>,
    pub response: Option<Value>,
    pub turn: Option<u64>,
    pub request_key: Option<String>,
}

pub(super) fn path(host_dir: &Path, key: &str) -> PathBuf {
    host_dir
        .parent()
        .unwrap_or(host_dir)
        .join("sdk-adapters")
        .join("kiro")
        .join(format!("{key}.json"))
}

fn database_path(path: &Path) -> PathBuf {
    path.with_extension("sqlite")
}

pub(super) fn exists(path: &Path) -> bool {
    path.exists() || database_path(path).exists()
}

fn database(path: &Path) -> Result<rusqlite::Connection, String> {
    let db_path = database_path(path);
    crate::sdk_common::private_dir(path.parent().ok_or("checkpoint parent missing")?)
        .map_err(|e| e.to_string())?;
    let db = rusqlite::Connection::open(&db_path).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())?;
    }
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
        CREATE TABLE IF NOT EXISTS checkpoint (id INTEGER PRIMARY KEY, state TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS items (owner TEXT NOT NULL, ordinal INTEGER NOT NULL, value TEXT NOT NULL, PRIMARY KEY(owner,ordinal));").map_err(|e|e.to_string())?;
    Ok(db)
}

pub(super) fn load(path: &Path) -> Result<super::live::LiveState, String> {
    blocking_io(|| {
        use rusqlite::OptionalExtension;
        let db = database(path)?;
        let value: Option<String> = db
            .query_row("SELECT state FROM checkpoint WHERE id=1", [], |r| r.get(0))
            .optional()
            .map_err(|e| e.to_string())?;
        let mut state: super::live::LiveState = if let Some(value) = value {
            let mut state = serde_json::from_str(&value).map_err(|e| format!("checkpoint: {e}"))?;
            attach(&mut state, &database_path(path), "[]".into(), false);
            hydrate(&mut state)?;
            state
        } else {
            let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
            let mut state = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            attach(&mut state, &database_path(path), "[]".into(), true);
            state
        };
        state.checkpoint_db = Some(db);
        Ok(state)
    })
}

fn attach(state: &mut super::live::LiveState, path: &Path, key: String, legacy: bool) {
    state.history_store = Some(path.to_owned());
    state.history_key = key.clone();
    state.history_loaded = legacy;
    if legacy {
        state.history_len = state.items.len();
        state.history_dirty = (0..state.items.len()).collect();
        state.persisted_item_count = None;
        state.projection_dirty = true;
    } else {
        state.persisted_item_count = Some(state.history_len);
    }
    for (id, task) in &mut state.subtasks {
        let mut parts: Vec<String> = serde_json::from_str(&key).expect("owned history key");
        parts.push(id.clone());
        attach(
            &mut task.state,
            path,
            serde_json::to_string(&parts).unwrap(),
            legacy,
        );
    }
}

pub(super) fn hydrate(state: &mut super::live::LiveState) -> Result<(), String> {
    if state.history_loaded {
        return Ok(());
    }
    let Some(path) = state.history_store.clone() else {
        state.history_loaded = true;
        return Ok(());
    };
    let mut slots: Vec<Option<Value>> = blocking_io(|| -> Result<Vec<Option<Value>>, String> {
        let db = rusqlite::Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map_err(|e| e.to_string())?;
        let mut query = db
            .prepare("SELECT ordinal, value FROM items WHERE owner=?1 ORDER BY ordinal")
            .map_err(|e| e.to_string())?;
        let rows = query
            .query_map([&state.history_key], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, rusqlite::types::Value>(1)?))
            })
            .map_err(|e| e.to_string())?;
        let mut slots: Vec<Option<Value>> = vec![None; state.history_len];
        for row in rows {
            let (ordinal, value) = row.map_err(|e| e.to_string())?;
            let value = match value {
                rusqlite::types::Value::Text(text) => serde_json::from_str(&text),
                rusqlite::types::Value::Blob(bytes) => {
                    serde_json::from_reader(flate2::read::GzDecoder::new(bytes.as_slice()))
                }
                _ => return Err("Kiro history body has invalid storage type".into()),
            }
            .map_err(|e| e.to_string())?;
            let slot = usize::try_from(ordinal)
                .ok()
                .and_then(|ordinal| slots.get_mut(ordinal))
                .ok_or("Kiro history checkpoint incomplete")?;
            *slot = Some(value);
        }
        Ok(slots)
    })?;
    let repaired = restore_steers(state, &mut slots);
    let items: Option<Vec<Value>> = slots.into_iter().collect();
    let items = items.ok_or("Kiro history checkpoint incomplete")?;
    state.items.replace(items);
    state.history_loaded = true;
    if !repaired.is_empty() {
        state.history_dirty.extend(repaired);
        state.projection_dirty = true;
        state.item_index.clear();
    }
    Ok(())
}

/// Builds before BUG-20261031-100103-13d7b8 appended accepted steers without
/// marking their rows dirty. Their text and native message ID remain in the
/// steer journal, in delivery order, so the missing rows can be restored.
fn restore_steers(state: &super::live::LiveState, slots: &mut [Option<Value>]) -> Vec<usize> {
    let missing: Vec<usize> = (0..slots.len()).filter(|i| slots[*i].is_none()).collect();
    if missing.is_empty() {
        return missing;
    }
    let present: std::collections::HashSet<&str> = slots
        .iter()
        .flatten()
        .filter_map(|item| item["id"].as_str())
        .collect();
    let steers: Vec<Value> = state
        .journal
        .iter()
        .filter(|rpc| rpc.frame["method"] == "_session/steer")
        .filter_map(|rpc| {
            let result = &rpc.response.as_ref()?["result"];
            if result["queued"] != true {
                return None;
            }
            let id = result["messageId"].as_str()?;
            let text = rpc.frame["params"]["message"].as_str()?;
            (!present.contains(id)).then(|| super::live::steer_item(id, text))
        })
        .collect();
    if steers.len() != missing.len() {
        return Vec::new();
    }
    for (index, item) in missing.iter().zip(steers) {
        slots[*index] = Some(item);
    }
    missing
}

pub(super) fn save(path: &Path, state: &mut super::live::LiveState) -> Result<(), String> {
    blocking_io(|| {
        let mut db = match state.checkpoint_db.take() {
            Some(db) => db,
            None => database(path)?,
        };
        let result = (|| -> Result<(), String> {
            let tx = db.transaction().map_err(|e| e.to_string())?;
            persist_items(&tx, state, &database_path(path), "[]".into())?;
            let encoded = serde_json::to_string(state).map_err(|e| e.to_string())?;
            {
                let mut upsert = tx
                    .prepare_cached(UPSERT_CHECKPOINT_SQL)
                    .map_err(|e| e.to_string())?;
                upsert.execute([encoded]).map_err(|e| e.to_string())?;
            }
            tx.commit().map_err(|e| e.to_string())?;
            committed(state);
            if !state.legacy_checkpoint_removed {
                match std::fs::remove_file(path) {
                    Ok(()) => state.legacy_checkpoint_removed = true,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        state.legacy_checkpoint_removed = true;
                    }
                    Err(e) => return Err(e.to_string()),
                }
            }
            Ok(())
        })();
        state.checkpoint_db = Some(db);
        result.map_err(|e| format!("kiro_sdk_checkpoint: {e}"))
    })
}

fn persist_items(
    tx: &rusqlite::Transaction<'_>,
    state: &mut super::live::LiveState,
    path: &Path,
    key: String,
) -> Result<(), String> {
    if state.history_store.is_none() {
        state.history_store = Some(path.to_owned());
        state.history_key = key.clone();
        state.history_loaded = true;
        state.history_dirty.extend(0..state.items.len());
    }
    if state.history_loaded {
        state.history_len = state.items.len();
        if !state.history_dirty.is_empty() {
            let mut upsert = tx
                .prepare_cached(UPSERT_ITEM_SQL)
                .map_err(|e| e.to_string())?;
            for index in &state.history_dirty {
                if let Some(value) = state.items.get(*index) {
                    upsert
                        .execute(rusqlite::params![key, *index, encode(value)?])
                        .map_err(|e| e.to_string())?;
                }
            }
        }
        if state
            .persisted_item_count
            .is_none_or(|prev| state.items.len() < prev)
        {
            let mut delete_tail = tx
                .prepare_cached(DELETE_TAIL_SQL)
                .map_err(|e| e.to_string())?;
            delete_tail
                .execute(rusqlite::params![key, state.items.len()])
                .map_err(|e| e.to_string())?;
        }
    }
    for (id, task) in &mut state.subtasks {
        let mut parts: Vec<String> = serde_json::from_str(&key).expect("owned history key");
        parts.push(id.clone());
        persist_items(
            tx,
            &mut task.state,
            path,
            serde_json::to_string(&parts).unwrap(),
        )?;
    }
    Ok(())
}
fn committed(state: &mut super::live::LiveState) {
    if state.history_loaded {
        state.persisted_item_count = Some(state.items.len());
    }
    state.history_dirty.clear();
    for task in state.subtasks.values_mut() {
        committed(&mut task.state);
    }
}

/// Once the read-model has the body, completed children leave the live working set.
pub(super) fn projected(state: &mut super::live::LiveState) {
    state.projection_dirty = false;
    for task in state.subtasks.values_mut() {
        projected(&mut task.state);
        if task.state.history_store.is_some()
            && !matches!(task.status.as_str(), "pending" | "in_progress")
        {
            task.state.items.clear();
            task.state.item_index.clear();
            task.state.history_loaded = false;
        }
    }
}

pub(super) fn prepare_projection(state: &mut super::live::LiveState) -> Result<(), String> {
    if state.projection_dirty {
        hydrate(state)?;
    }
    for task in state.subtasks.values_mut() {
        prepare_projection(&mut task.state)?;
    }
    Ok(())
}

fn encode(value: &Value) -> Result<Vec<u8>, String> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    serde_json::to_writer(&mut encoder, value).map_err(|e| e.to_string())?;
    encoder.finish().map_err(|e| e.to_string())
}

/// Import a closed host without replacing a checkpoint a live adapter has
/// already committed. An interrupted import is retried in the next pass.
pub(super) fn migrate(path: &Path) -> Result<(), String> {
    blocking_io(|| {
        let mut db = database(path)?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        let exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM checkpoint WHERE id=1)",
                [],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        if !exists {
            let mut state: super::live::LiveState = serde_json::from_reader(
                std::io::BufReader::new(std::fs::File::open(path).map_err(|e| e.to_string())?),
            )
            .map_err(|e| e.to_string())?;
            attach(&mut state, &database_path(path), "[]".into(), true);
            persist_items(&tx, &mut state, &database_path(path), "[]".into())?;
            tx.execute(
                "INSERT INTO checkpoint VALUES(1,?1)",
                [serde_json::to_string(&state).map_err(|e| e.to_string())?],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    })
}
