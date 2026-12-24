//! Keep the exact SQLite values (including opaque raw_summary blobs) in the
//! private operation journal. Never copy the shared database or add tables to it.
use super::{CATALOG, Store, changed, conflict, invalid, regular, selected};
use crate::transfer::{TransferError, group::Group};
use rusqlite::{
    Connection, OpenFlags, TransactionBehavior,
    types::{ToSql, ToSqlOutput, ValueRef},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
enum Cell {
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
    Null,
}

impl Cell {
    fn get(value: ValueRef<'_>) -> rusqlite::Result<Self> {
        Ok(match value {
            ValueRef::Integer(n) => Self::Integer(n),
            ValueRef::Real(n) => Self::Real(n),
            ValueRef::Text(_) => Self::Text(value.as_str()?.into()),
            ValueRef::Blob(data) => Self::Blob(data.into()),
            ValueRef::Null => Self::Null,
        })
    }
}

impl ToSql for Cell {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(match self {
            Self::Integer(n) => ValueRef::Integer(*n),
            Self::Real(n) => ValueRef::Real(*n),
            Self::Text(s) => ValueRef::Text(s.as_bytes()),
            Self::Blob(data) => ValueRef::Blob(data),
            Self::Null => ValueRef::Null,
        }))
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(in crate::transfer) struct Catalog {
    columns: Vec<(String, String)>,
    rows: BTreeMap<String, Vec<Cell>>,
    // Written by the receiver before publishing. Compensation must never
    // remove an identical row that was already owned by that machine.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    reused: BTreeSet<String>,
}

impl Catalog {
    fn read(db: &Connection, ids: &BTreeSet<String>) -> Result<Self, TransferError> {
        // Detect even a newly added child that has not reached the mirror.
        let mut query = db.prepare(
            "SELECT * FROM conversation_summaries
             WHERE conversation_id IN (SELECT value FROM json_each(?1))
                OR parent_conversation_id IN (SELECT value FROM json_each(?1))",
        )?;
        let columns = db
            .prepare(
                "SELECT name, type FROM pragma_table_info('conversation_summaries') ORDER BY cid",
            )?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if query
            .column_names()
            .into_iter()
            .ne(columns.iter().map(|c| c.0.as_str()))
        {
            return Err(invalid());
        }
        let id = query.column_index("conversation_id")?;
        let mut cursor = query.query([serde_json::to_string(ids)?])?;
        let mut rows = BTreeMap::new();
        while let Some(row) = cursor.next()? {
            let sid: String = row.get(id)?;
            let values = (0..columns.len())
                .map(|i| Cell::get(row.get_ref(i)?))
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if rows.insert(sid, values).is_some() {
                return Err(changed());
            }
        }
        Ok(Self {
            columns,
            rows,
            reused: BTreeSet::new(),
        })
    }

    fn cell(&self, sid: &str, key: &str) -> Option<&Cell> {
        self.rows
            .get(sid)?
            .get(self.columns.iter().position(|(name, _)| name == key)?)
    }

    pub(super) fn has_history(&self, sid: &str) -> bool {
        !matches!(self.cell(sid, "step_count"), Some(Cell::Integer(0)))
    }

    pub(super) fn is_reused(&self, sid: &str) -> bool {
        self.reused.contains(sid)
    }

    pub(super) fn validate(&self, group: &Group) -> Result<(), TransferError> {
        if !self.reused.is_empty() || self.rows.keys().ne(selected(group).iter()) {
            return Err(changed());
        }
        for m in group.members.iter().filter(|m| m.source == "agy") {
            let sid = &m.sid;
            if !super::valid_id(sid)
                || self.rows[sid].len() != self.columns.len()
                || !matches!(self.cell(sid, "conversation_id"), Some(Cell::Text(id)) if id == sid)
            {
                return Err(invalid());
            }
            let Some(Cell::Text(parent)) = self.cell(sid, "parent_conversation_id") else {
                return Err(invalid());
            };
            let Some(Cell::Text(workspaces)) = self.cell(sid, "workspace_uris") else {
                return Err(invalid());
            };
            if crate::sessions::agy::workspace_dir(workspaces) != m.cwd
                || m.agent == parent.is_empty()
                || (m.agent
                    && !group.members.iter().any(|p| {
                        p.source == "agy"
                            && p.sid == *parent
                            && group.edges.iter().any(|edge| {
                                edge.from == m.uid && edge.to == p.uid && edge.kind == "subagent"
                            })
                    }))
            {
                return Err(changed());
            }
        }
        Ok(())
    }

    pub(super) fn check_target(&self, current: &Self) -> Result<(), TransferError> {
        if current.columns != self.columns {
            return Err(TransferError::new(
                "move_native_unsupported",
                "两端 Agy 原生会话索引结构不同",
            ));
        }
        if current
            .rows
            .iter()
            .any(|(id, row)| self.rows.get(id) != Some(row))
        {
            return Err(conflict());
        }
        Ok(())
    }

    pub(super) fn preflight(&mut self, store: &Store) -> Result<(), TransferError> {
        let before = store.read_catalog(&self.rows.keys().cloned().collect())?;
        self.check_target(&before)?;
        self.reused = before.rows.into_keys().collect();
        Ok(())
    }

    pub(super) fn publish(&self, store: &Store) -> Result<(), TransferError> {
        let mut db = store.open_catalog(OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ids = self.rows.keys().cloned().collect();
        let current = Self::read(&tx, &ids)?;
        self.check_target(&current)?;
        if current.rows.keys().ne(self.reused.iter()) {
            return Err(changed());
        }
        // Use the verified local column order. No schema or SQL from the peer
        // is executed, and omitted/default values cannot be synthesized.
        let params = vec!["?"; current.columns.len()].join(",");
        let mut insert = tx.prepare(&format!(
            "INSERT INTO conversation_summaries VALUES ({params})"
        ))?;
        for (sid, row) in &self.rows {
            if !self.reused.contains(sid) {
                insert.execute(rusqlite::params_from_iter(row))?;
            }
        }
        drop(insert);
        if Self::read(&tx, &ids)?.rows != self.rows {
            return Err(changed());
        }
        tx.commit()?;
        Ok(())
    }

    // Source retirement and target rollback both permit already removed
    // rows on retry, never a changed row or a newly attached child.
    pub(super) fn remove(&self, store: &Store, apply: bool) -> Result<(), TransferError> {
        let mut db = store.open_catalog(if apply {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        } else {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        })?;
        let tx = db.transaction_with_behavior(if apply {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        })?;
        let current = Self::read(&tx, &self.rows.keys().cloned().collect())?;
        if current.columns != self.columns
            || current
                .rows
                .iter()
                .any(|(sid, row)| self.rows.get(sid) != Some(row))
        {
            return Err(changed());
        }
        if apply {
            let mut delete =
                tx.prepare("DELETE FROM conversation_summaries WHERE conversation_id=?")?;
            for sid in current
                .rows
                .keys()
                .filter(|sid| !self.reused.contains(*sid))
            {
                delete.execute([sid])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

impl Store {
    fn open_catalog(&self, flags: OpenFlags) -> Result<Connection, TransferError> {
        let path = self.home.join(CATALOG);
        if !regular(&path) {
            return Err(TransferError::new(
                "move_native_unsupported",
                "未找到 Agy 原生会话索引，请先在对应节点初始化 Agy",
            ));
        }
        Ok(Connection::open_with_flags(path, flags)?)
    }

    pub(super) fn read_catalog(&self, ids: &BTreeSet<String>) -> Result<Catalog, TransferError> {
        Catalog::read(&self.open_catalog(OpenFlags::SQLITE_OPEN_READ_ONLY)?, ids)
    }
}
