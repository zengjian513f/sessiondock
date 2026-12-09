//! Message times from native fields or the earliest backend transport receipt.
use serde_json::Value;

pub(crate) fn now() -> String {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    chrono::DateTime::from_timestamp(elapsed.as_secs() as i64, elapsed.subsec_nanos())
        .expect("current clock")
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub(crate) struct ReceiptTimeCursor {
    path: std::path::PathBuf,
    read_len: u64,
    entries: Vec<(u64, u64)>,
    cursor: usize,
    last_formatted: Option<(u64, String)>,
}

impl ReceiptTimeCursor {
    pub fn new(client: &sdkhost_client::Client) -> Self {
        Self {
            path: client.directory().join("stdout.time"),
            read_len: 0,
            entries: Vec::new(),
            cursor: 0,
            last_formatted: None,
        }
    }

    pub fn received_at(&mut self, end: u64, live_start: u64) -> Option<String> {
        if end == 0 {
            return None;
        }
        if let Some(ms) = self.lookup_ms(end) {
            if let Some((cached_ms, ref cached_text)) = self.last_formatted
                && cached_ms == ms
            {
                return Some(cached_text.clone());
            }
            if let Some(formatted) = chrono::DateTime::from_timestamp_millis(ms as i64)
                .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
            {
                self.last_formatted = Some((ms, formatted.clone()));
                return Some(formatted);
            }
        }
        // An already running old host has no receipt index. Timestamp only
        // output produced after attachment, never its buffered history.
        (end > live_start).then(now)
    }

    fn lookup_ms(&mut self, end: u64) -> Option<u64> {
        if self
            .entries
            .last()
            .is_none_or(|&(last_end, _)| end > last_end)
        {
            let _ = self.refresh();
        }
        if self.entries.is_empty() {
            return None;
        }
        if self.cursor < self.entries.len() {
            let cur_end = self.entries[self.cursor].0;
            if cur_end >= end && (self.cursor == 0 || self.entries[self.cursor - 1].0 < end) {
                return Some(self.entries[self.cursor].1);
            }
            if cur_end < end {
                let next = self.cursor + 1;
                if next < self.entries.len() && self.entries[next].0 >= end {
                    self.cursor = next;
                    return Some(self.entries[next].1);
                }
                let advance = self.entries[next..].partition_point(|&(row_end, _)| row_end < end);
                self.cursor = next + advance;
                return self.entries.get(self.cursor).map(|&(_, ms)| ms);
            }
        }
        self.cursor = self.entries.partition_point(|&(row_end, _)| row_end < end);
        self.entries.get(self.cursor).map(|&(_, ms)| ms)
    }

    fn refresh(&mut self) -> std::io::Result<()> {
        use std::io::{Read, Seek, SeekFrom};
        let mut file = std::fs::File::open(&self.path)?;
        let aligned = (file.metadata()?.len() / 16) * 16;
        if aligned < self.read_len {
            self.entries.clear();
            self.read_len = 0;
            self.cursor = 0;
        }
        if aligned == self.read_len {
            return Ok(());
        }
        if self.read_len > 0 {
            file.seek(SeekFrom::Start(self.read_len))?;
        }
        let to_read = usize::try_from(aligned - self.read_len).map_err(std::io::Error::other)?;
        let mut buf = vec![0u8; to_read];
        file.read_exact(&mut buf)?;
        self.entries.reserve(to_read / 16);
        for chunk in buf.as_chunks::<16>().0 {
            let row_end = u64::from_le_bytes(chunk[..8].try_into().unwrap());
            let utc_ms = u64::from_le_bytes(chunk[8..].try_into().unwrap());
            self.entries.push((row_end, utc_ms));
        }
        self.read_len = aligned;
        Ok(())
    }
}

#[derive(Clone, Default)]
pub(crate) struct MessageTime {
    native: Option<String>,
    pub received: Option<String>,
}

impl MessageTime {
    pub fn new(frame: &Value, received: Option<String>) -> Self {
        Self {
            native: ["/ts", "/timestamp", "/created_at", "/_meta/kiro/timestamp"]
                .iter()
                .find_map(|key| frame.pointer(key).and_then(crate::sessions::text::norm_ts)),
            received,
        }
    }

    pub fn stamp(&self, item: &mut Value) {
        if item["ts"].is_null()
            && let Some(at) = &self.native
        {
            item["ts"] = Value::String(at.clone());
        }
        if item["received_at"].is_null()
            && let Some(at) = &self.received
        {
            item["received_at"] = Value::String(at.clone());
        }
    }
}

pub(crate) fn preserve(item: &mut Value, previous: &Value) {
    for key in ["ts", "timestamp", "received_at"] {
        if (key == "received_at" || item[key].is_null()) && !previous[key].is_null() {
            item[key] = previous[key].clone();
        }
    }
}
