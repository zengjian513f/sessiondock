//! Incremental private receipts. Completed identities remain on disk for
//! idempotency; changing one input never rewrites other sessions' snapshots.
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Serialize, de::DeserializeOwned};
use std::{io, path::Path, sync::Mutex};

const UPSERT_RECORD: &str = "INSERT INTO records VALUES (?1,?2,?3,?4) ON CONFLICT(scope,id) DO UPDATE SET active=excluded.active,row=excluded.row";
const SETTLE_COLD_SQL: &str = "UPDATE records SET row=json_set(row,'$.turn_status',?3)
            WHERE active=0 AND scope=?1 AND json_extract(row,'$.turn_id')=?2 AND json_extract(row,'$.state')='sent'
            AND json_extract(row,'$.turn_status') IS NOT ?3";

use crate::sdk_common::blocking_io;

pub(super) struct Ledger(Mutex<Connection>);
impl Ledger {
    pub fn open(root: Option<&Path>, name: &str) -> io::Result<Self> {
        if let Some(root) = root {
            crate::sdk_common::private_dir(root)?;
        }
        let db = match root {
            Some(root) => Connection::open(root.join(format!("{name}.sqlite"))),
            None => Connection::open_in_memory(),
        }
        .map_err(io::Error::other)?;
        #[cfg(unix)]
        if let Some(root) = root {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                root.join(format!("{name}.sqlite")),
                std::fs::Permissions::from_mode(0o600),
            )?;
        }
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA fullfsync=ON; PRAGMA checkpoint_fullfsync=ON;
            CREATE TABLE IF NOT EXISTS records(scope TEXT NOT NULL,id TEXT NOT NULL,active INTEGER NOT NULL,row TEXT NOT NULL,PRIMARY KEY(scope,id));
            CREATE INDEX IF NOT EXISTS active_records ON records(active);
            CREATE INDEX IF NOT EXISTS native_items ON records(scope,json_extract(row,'$.native_item_id'));")
            .map_err(io::Error::other)?;
        Ok(Self(Mutex::new(db)))
    }
    pub fn save<T: Serialize>(
        &self,
        scope: &str,
        id: &str,
        active: bool,
        row: &T,
    ) -> io::Result<()> {
        let encoded = serde_json::to_string(row)?;
        blocking_io(|| {
            let db = self.0.lock().unwrap();
            let mut stmt = db.prepare_cached(UPSERT_RECORD).map_err(io::Error::other)?;
            stmt.execute(params![scope, id, active, encoded])
                .map_err(io::Error::other)?;
            Ok(())
        })
    }
    pub fn save_batch<T: Serialize>(
        &self,
        scope: &str,
        rows: &[(&str, bool, &T)],
        settle_cold: Option<(&str, &str)>,
    ) -> io::Result<()> {
        if rows.is_empty() && settle_cold.is_none() {
            return Ok(());
        }
        let encoded: Vec<(&str, bool, String)> = rows
            .iter()
            .map(|(id, active, row)| Ok((*id, *active, serde_json::to_string(row)?)))
            .collect::<io::Result<_>>()?;
        blocking_io(|| {
            let mut db = self.0.lock().unwrap();
            let tx = db.transaction().map_err(io::Error::other)?;
            if let Some((turn, status)) = settle_cold {
                let mut stmt = tx
                    .prepare_cached(SETTLE_COLD_SQL)
                    .map_err(io::Error::other)?;
                stmt.execute(params![scope, turn, status])
                    .map_err(io::Error::other)?;
            }
            if !encoded.is_empty() {
                let mut stmt = tx.prepare_cached(UPSERT_RECORD).map_err(io::Error::other)?;
                for (id, active, json_row) in &encoded {
                    stmt.execute(params![scope, *id, *active, json_row])
                        .map_err(io::Error::other)?;
                }
            }
            tx.commit().map_err(io::Error::other)
        })
    }
    pub fn import<T: Serialize>(
        &self,
        rows: impl IntoIterator<Item = (String, String, bool, T)>,
    ) -> io::Result<()> {
        let encoded: Vec<(String, String, bool, String)> = rows
            .into_iter()
            .map(|(scope, id, active, row)| Ok((scope, id, active, serde_json::to_string(&row)?)))
            .collect::<io::Result<_>>()?;
        blocking_io(|| {
            let mut db = self.0.lock().unwrap();
            let tx = db.transaction().map_err(io::Error::other)?;
            {
                let mut stmt = tx
                    .prepare_cached("INSERT OR IGNORE INTO records VALUES (?1,?2,?3,?4)")
                    .map_err(io::Error::other)?;
                for (scope, id, active, json_row) in &encoded {
                    stmt.execute(params![scope, id, *active, json_row])
                        .map_err(io::Error::other)?;
                }
            }
            tx.commit().map_err(io::Error::other)
        })
    }
    pub fn load<T: DeserializeOwned>(&self, active_only: bool) -> io::Result<Vec<(String, T)>> {
        let raw: Vec<(String, String)> = blocking_io(|| {
            let db = self.0.lock().unwrap();
            let mut query = db
                .prepare_cached(
                    "SELECT scope,row FROM records WHERE NOT ?1 OR active=1 ORDER BY rowid",
                )
                .map_err(io::Error::other)?;
            query
                .query_map([active_only], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(io::Error::other)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(io::Error::other)
        })?;
        raw.into_iter()
            .map(|(scope, row)| Ok((scope, serde_json::from_str(&row)?)))
            .collect()
    }
    pub fn load_cold_sent_turns(&self) -> io::Result<Vec<(String, String, Option<String>)>> {
        blocking_io(|| {
            let db = self.0.lock().unwrap();
            let mut query = db
                .prepare_cached(
                    "SELECT scope, json_extract(row,'$.turn_id'), json_extract(row,'$.turn_status')
                     FROM records
                     WHERE active=0 AND json_extract(row,'$.state')='sent' AND json_extract(row,'$.turn_id') IS NOT NULL",
                )
                .map_err(io::Error::other)?;
            query
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                })
                .map_err(io::Error::other)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(io::Error::other)
        })
    }
    pub fn get<T: DeserializeOwned>(&self, scope: &str, id: &str) -> io::Result<Option<T>> {
        let row: Option<String> = blocking_io(|| {
            let db = self.0.lock().unwrap();
            let mut stmt = db
                .prepare_cached("SELECT row FROM records WHERE scope=?1 AND id=?2")
                .map_err(io::Error::other)?;
            stmt.query_row([scope, id], |r| r.get(0))
                .optional()
                .map_err(io::Error::other)
        })?;
        row.map(|r| serde_json::from_str(&r).map_err(io::Error::other))
            .transpose()
    }
    /// Consumed inputs leave the hot queue before their turn finishes.
    pub fn index_turn_receipts(&self) -> io::Result<()> {
        self.0.lock().unwrap().execute_batch("CREATE INDEX IF NOT EXISTS input_turns ON records(scope,json_extract(row,'$.turn_id')) WHERE active=0").map_err(io::Error::other)
    }

    pub fn consumed(&self, scope: &str, id: &str) -> io::Result<bool> {
        blocking_io(|| {
            let db = self.0.lock().unwrap();
            let mut stmt = db
                .prepare_cached("SELECT EXISTS(SELECT 1 FROM records WHERE scope=?1 AND json_extract(row,'$.native_item_id')=?2)")
                .map_err(io::Error::other)?;
            stmt.query_row([scope, id], |r| r.get(0))
                .map_err(io::Error::other)
        })
    }

    pub fn index_receipt_lookups(&self) -> io::Result<()> {
        blocking_io(|| {
            self.0
                .lock()
                .unwrap()
                .execute_batch(
                    "CREATE INDEX IF NOT EXISTS receipt_requests ON records(json_extract(row,'$.request_id')) WHERE scope='';
                     CREATE INDEX IF NOT EXISTS receipt_sids ON records(json_extract(row,'$.row.sid')) WHERE scope='';",
                )
                .map_err(io::Error::other)
        })
    }

    pub fn load_recent_cold<T: DeserializeOwned>(
        &self,
        limit: usize,
    ) -> io::Result<(Vec<(String, T)>, bool)> {
        let fetch = i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX);
        let mut raw: Vec<(String, String)> = blocking_io(|| {
            let db = self.0.lock().unwrap();
            let mut query = db
                .prepare_cached(
                    "SELECT id,row FROM records WHERE scope='' AND active=0 ORDER BY rowid DESC LIMIT ?1",
                )
                .map_err(io::Error::other)?;
            query
                .query_map([fetch], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(io::Error::other)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(io::Error::other)
        })?;
        let has_more = raw.len() > limit;
        if has_more {
            raw.truncate(limit);
        }
        raw.reverse();
        let rows = raw
            .into_iter()
            .map(|(id, row)| Ok((id, serde_json::from_str(&row)?)))
            .collect::<io::Result<Vec<_>>>()?;
        Ok((rows, has_more))
    }

    pub fn find_by_request_id<T: DeserializeOwned>(
        &self,
        request_id: &str,
    ) -> io::Result<Option<T>> {
        let row: Option<String> = blocking_io(|| {
            let db = self.0.lock().unwrap();
            let mut stmt = db
                .prepare_cached(
                    "SELECT row FROM records WHERE scope='' AND json_extract(row,'$.request_id')=?1 ORDER BY rowid DESC LIMIT 1",
                )
                .map_err(io::Error::other)?;
            stmt.query_row([request_id], |r| r.get(0))
                .optional()
                .map_err(io::Error::other)
        })?;
        row.map(|r| serde_json::from_str(&r).map_err(io::Error::other))
            .transpose()
    }

    pub fn find_by_sid<T: DeserializeOwned>(&self, sid: &str) -> io::Result<Vec<(String, T)>> {
        let raw: Vec<(String, String)> = blocking_io(|| {
            let db = self.0.lock().unwrap();
            let mut stmt = db
                .prepare_cached(
                    "SELECT id,row FROM records WHERE scope='' AND json_extract(row,'$.row.sid')=?1 ORDER BY rowid",
                )
                .map_err(io::Error::other)?;
            stmt.query_map([sid], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(io::Error::other)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(io::Error::other)
        })?;
        raw.into_iter()
            .map(|(id, row)| Ok((id, serde_json::from_str(&row)?)))
            .collect()
    }
}
