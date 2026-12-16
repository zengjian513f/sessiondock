//! Private identities for threads created before Codex writes their rollout.
//! Completed request results survive restarts; no native history is synthesized.
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs, io,
    path::PathBuf,
    sync::Mutex,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::RpcError;

const MAX_COLD_RECEIPTS: usize = 256;

#[derive(Clone, Serialize, Deserialize)]
struct Receipt {
    request_id: Option<String>,
    result: Value,
    row: Value,
    pending: bool,
}

struct ReceiptCache {
    rows: HashMap<String, Receipt>,
    cold_order: VecDeque<String>,
    has_evicted_cold: bool,
}

impl ReceiptCache {
    fn note_cold(&mut self, uid: String) {
        self.cold_order.push_back(uid);
        let cold_count = self.rows.values().filter(|r| !r.pending).count();
        if cold_count <= MAX_COLD_RECEIPTS {
            return;
        }
        let mut to_evict = cold_count - MAX_COLD_RECEIPTS;
        while to_evict > 0 {
            let Some(oldest) = self.cold_order.pop_front() else {
                break;
            };
            if self.rows.get(&oldest).is_some_and(|r| !r.pending) {
                self.rows.remove(&oldest);
                self.has_evicted_cold = true;
                to_evict -= 1;
            }
        }
    }
}

pub(super) struct Receipts {
    ledger: super::ledger::Ledger,
    cache: Mutex<ReceiptCache>,
}

impl Receipts {
    pub fn open(directory: Option<PathBuf>) -> io::Result<Self> {
        let ledger = super::ledger::Ledger::open(directory.as_deref(), "codex-sdk-sessions")?;
        ledger.index_receipt_lookups()?;
        if let Some(path) = directory
            .as_ref()
            .map(|d| d.join("codex-sdk-sessions.json"))
            .filter(|p| p.exists())
        {
            let old: HashMap<String, Receipt> = serde_json::from_reader(fs::File::open(&path)?)?;
            ledger.import(
                old.into_iter()
                    .map(|(uid, row)| (String::new(), uid, row.pending, row)),
            )?;
            fs::remove_file(path)?;
        }
        let mut rows: HashMap<String, Receipt> = ledger
            .load::<Receipt>(true)?
            .into_iter()
            .map(|(_, row)| (row.row["uid"].as_str().unwrap_or_default().to_owned(), row))
            .collect();
        let (cold_rows, has_evicted_cold) =
            ledger.load_recent_cold::<Receipt>(MAX_COLD_RECEIPTS)?;
        let mut cold_order = VecDeque::with_capacity(cold_rows.len());
        for (_, row) in cold_rows {
            let uid = row.row["uid"].as_str().unwrap_or_default().to_owned();
            if let std::collections::hash_map::Entry::Vacant(entry) = rows.entry(uid) {
                cold_order.push_back(entry.key().clone());
                entry.insert(row);
            }
        }
        Ok(Self {
            ledger,
            cache: Mutex::new(ReceiptCache {
                rows,
                cold_order,
                has_evicted_cold,
            }),
        })
    }

    pub fn completed(&self, request_id: &str) -> Option<Value> {
        let check_ledger = {
            let cache = self.cache.lock().expect("SDK receipts");
            if let Some(receipt) = cache
                .rows
                .values()
                .find(|receipt| receipt.request_id.as_deref() == Some(request_id))
            {
                return Some(receipt.result.clone());
            }
            cache.has_evicted_cold
        };
        if check_ledger {
            return self
                .ledger
                .find_by_request_id::<Receipt>(request_id)
                .ok()
                .flatten()
                .map(|receipt| receipt.result);
        }
        None
    }

    pub fn insert(
        &self,
        request_id: Option<&str>,
        result: Value,
        row: Value,
    ) -> Result<(), RpcError> {
        let uid = row["uid"]
            .as_str()
            .ok_or(RpcError::Disconnected)?
            .to_owned();
        let receipt = Receipt {
            request_id: request_id.map(str::to_owned),
            result,
            row,
            pending: true,
        };
        let mut cache = self.cache.lock().expect("SDK receipts");
        self.save(&uid, &receipt)?;
        cache.rows.insert(uid, receipt);
        Ok(())
    }

    pub fn pending(&self) -> Result<Vec<Value>, RpcError> {
        let mut cache = self.cache.lock().expect("SDK receipts");
        let mut newly_cold = Vec::new();
        for (uid, receipt) in cache.rows.iter_mut().filter(|(_, r)| r.pending) {
            if receipt.row["path"]
                .as_str()
                .is_some_and(|path| std::path::Path::new(path).is_file())
            {
                let mut next = receipt.clone();
                next.pending = false;
                self.save(uid, &next)?;
                *receipt = next;
                newly_cold.push(uid.clone());
            }
        }
        for uid in newly_cold {
            cache.note_cold(uid);
        }
        Ok(cache
            .rows
            .values()
            .filter(|r| r.pending)
            .map(|r| r.row.clone())
            .collect())
    }

    pub fn live_uids(&self, loaded: &[String]) -> Vec<String> {
        let (mut uids, check_ledger) = {
            let cache = self.cache.lock().expect("SDK receipts");
            let uids: Vec<String> = cache
                .rows
                .iter()
                .filter(|(_, receipt)| {
                    receipt.row["sid"]
                        .as_str()
                        .is_some_and(|sid| loaded.iter().any(|id| id == sid))
                        && (receipt.pending
                            || receipt.row["path"]
                                .as_str()
                                .is_some_and(|path| std::path::Path::new(path).is_file()))
                })
                .map(|(uid, _)| uid.clone())
                .collect();
            (uids, cache.has_evicted_cold)
        };
        if check_ledger && !loaded.is_empty() {
            let mut seen: HashSet<String> = uids.iter().cloned().collect();
            for sid in loaded {
                if let Ok(rows) = self.ledger.find_by_sid::<Receipt>(sid) {
                    for (uid, receipt) in rows {
                        if !seen.contains(&uid)
                            && (receipt.pending
                                || receipt.row["path"]
                                    .as_str()
                                    .is_some_and(|path| std::path::Path::new(path).is_file()))
                        {
                            seen.insert(uid.clone());
                            uids.push(uid);
                        }
                    }
                }
            }
        }
        uids
    }

    pub fn thread(&self, uid: &str) -> Option<String> {
        let cache = self.cache.lock().expect("SDK receipts");
        let receipt = cache.rows.get(uid).filter(|receipt| receipt.pending)?;
        receipt.row["sid"].as_str().map(str::to_owned)
    }

    pub fn session(&self, uid: &str) -> Option<Value> {
        let cache = self.cache.lock().expect("SDK receipts");
        let receipt = cache.rows.get(uid).filter(|receipt| receipt.pending)?;
        (!receipt.row["path"]
            .as_str()
            .is_some_and(|path| std::path::Path::new(path).is_file()))
        .then(|| receipt.row.clone())
    }

    pub fn set_name(&self, thread_id: &str, name: &str) -> Result<(), RpcError> {
        let (updated_uids, check_ledger) = {
            let mut cache = self.cache.lock().expect("SDK receipts");
            let mut updated_uids = HashSet::new();
            for (uid, receipt) in cache
                .rows
                .iter_mut()
                .filter(|(_, r)| r.row["sid"] == thread_id && r.row["title"] != name)
            {
                let mut next = receipt.clone();
                next.row["title"] = Value::String(name.to_owned());
                next.result["thread"]["name"] = Value::String(name.to_owned());
                self.save(uid, &next)?;
                *receipt = next;
                updated_uids.insert(uid.clone());
            }
            (updated_uids, cache.has_evicted_cold)
        };
        if check_ledger {
            let cold = self
                .ledger
                .find_by_sid::<Receipt>(thread_id)
                .map_err(|error| RpcError::Storage(format!("SDK 回执查询失败：{error}")))?;
            for (uid, mut receipt) in cold {
                if updated_uids.contains(&uid) || receipt.row["title"] == name {
                    continue;
                }
                receipt.row["title"] = Value::String(name.to_owned());
                receipt.result["thread"]["name"] = Value::String(name.to_owned());
                self.save(&uid, &receipt)?;
            }
        }
        Ok(())
    }

    pub fn discard(&self, uid: &str) -> Result<(), RpcError> {
        let mut cache = self.cache.lock().expect("SDK receipts");
        if let Some(receipt) = cache.rows.get_mut(uid).filter(|r| r.pending) {
            let mut next = receipt.clone();
            next.pending = false;
            self.save(uid, &next)?;
            *receipt = next;
            cache.note_cold(uid.to_owned());
        }
        Ok(())
    }

    fn save(&self, uid: &str, receipt: &Receipt) -> Result<(), RpcError> {
        self.ledger
            .save("", uid, receipt.pending, receipt)
            .map_err(|e| RpcError::Storage(format!("Codex 创建回执保存失败：{e}")))
    }
}
