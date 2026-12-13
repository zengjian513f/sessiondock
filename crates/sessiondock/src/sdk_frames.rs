//! Shared native SDK publication and connection-local transport. Persistent/native state stays complete.
mod rows;
pub(crate) use rows::{Edits, Rows};

use rows::{Append, Appends};
use serde::Serialize;
use serde_json::{Value, json, value::RawValue};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::broadcast;

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Change {
    Value {
        value: Value,
    },
    Object {
        fields: Vec<(String, Change)>,
        remove: Vec<String>,
    },
    Array {
        fields: Vec<(usize, Change)>,
    },
    Splice {
        start: usize,
        delete: usize,
        values: Vec<Value>,
    },
    Text {
        start: usize,
        delete: usize,
        #[serde(skip)]
        bytes: std::ops::Range<usize>,
        text: String,
    },
}

fn diff(before: &Value, after: &Value) -> Option<Change> {
    if before == after {
        return None;
    }
    Some(match (before, after) {
        (Value::Object(old), Value::Object(new)) => Change::Object {
            fields: new
                .iter()
                .filter_map(|(key, value)| {
                    let patch = match old.get(key) {
                        Some(previous) => diff(previous, value)?,
                        None => Change::Value {
                            value: value.clone(),
                        },
                    };
                    Some((key.clone(), patch))
                })
                .collect(),
            remove: old
                .keys()
                .filter(|key| !new.contains_key(*key))
                .cloned()
                .collect(),
        },
        (Value::Array(old), Value::Array(new)) if old.len() == new.len() => Change::Array {
            fields: old
                .iter()
                .zip(new)
                .enumerate()
                .filter_map(|(index, (a, b))| diff(a, b).map(|patch| (index, patch)))
                .collect(),
        },
        (Value::Array(old), Value::Array(new)) => {
            let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
            let suffix = old[prefix..]
                .iter()
                .rev()
                .zip(new[prefix..].iter().rev())
                .take_while(|(a, b)| a == b)
                .count();
            Change::Splice {
                start: prefix,
                delete: old.len() - prefix - suffix,
                values: new[prefix..new.len() - suffix].to_vec(),
            }
        }
        (Value::String(old), Value::String(new)) => {
            let mut prefix = old
                .bytes()
                .zip(new.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            while !old.is_char_boundary(prefix) {
                prefix -= 1;
            }
            let mut suffix = old[prefix..]
                .bytes()
                .rev()
                .zip(new[prefix..].bytes().rev())
                .take_while(|(a, b)| a == b)
                .count();
            while !old.is_char_boundary(old.len() - suffix)
                || !new.is_char_boundary(new.len() - suffix)
            {
                suffix -= 1;
            }
            // JavaScript slices UTF-16, not UTF-8 bytes or Unicode scalars.
            Change::Text {
                start: old[..prefix].encode_utf16().count(),
                delete: old[prefix..old.len() - suffix].encode_utf16().count(),
                bytes: prefix..old.len() - suffix,
                text: new[prefix..new.len() - suffix].to_owned(),
            }
        }
        _ => Change::Value {
            value: after.clone(),
        },
    })
}

impl Change {
    /// The source and its subscribers apply exactly the byte positions from
    /// the comparison. Browsers receive the matching UTF-16 positions.
    fn apply(&self, target: &mut Value) -> Option<()> {
        match self {
            Self::Value { value } => *target = value.clone(),
            Self::Object { fields, remove } => {
                let obj = target.as_object_mut()?;
                for key in remove {
                    obj.remove(key);
                }
                for (key, patch) in fields {
                    patch.apply(obj.entry(key).or_insert(Value::Null))?;
                }
            }
            Self::Array { fields } => {
                let items = target.as_array_mut()?;
                for (i, change) in fields {
                    change.apply(items.get_mut(*i)?)?;
                }
            }
            Self::Splice {
                start,
                delete,
                values,
            } => {
                let items = target.as_array_mut()?;
                let end = start.checked_add(*delete)?;
                if end > items.len() {
                    return None;
                }
                items.splice(*start..end, values.iter().cloned());
            }
            Self::Text { bytes, text, .. } => {
                let Value::String(value) = target else {
                    return None;
                };
                value.get(bytes.clone())?;
                value.replace_range(bytes.clone(), text);
            }
        }
        Some(())
    }
}

fn collection(before: &[Value], rows: &[&Value]) -> Option<Change> {
    if before.len() == rows.len() {
        let fields: Vec<_> = before
            .iter()
            .zip(rows)
            .enumerate()
            .filter_map(|(i, (a, b))| diff(a, b).map(|p| (i, p)))
            .collect();
        return (!fields.is_empty()).then_some(Change::Array { fields });
    }
    let start = before
        .iter()
        .zip(rows)
        .take_while(|(a, b)| **a == ***b)
        .count();
    let suffix = before[start..]
        .iter()
        .rev()
        .zip(rows[start..].iter().rev())
        .take_while(|(a, b)| **a == ***b)
        .count();
    Some(Change::Splice {
        start,
        delete: before.len() - start - suffix,
        values: rows[start..rows.len() - suffix]
            .iter()
            .map(|v| (*v).clone())
            .collect(),
    })
}

// A hint describes an append performed by the source itself after the last
// publication. Untyped edits and changes to the visible row order use diff.
fn diff_appended(before: &Value, after: &Value, appends: &Appends, depth: usize) -> Option<Change> {
    let (Some(old), Some(new)) = (before.as_object(), after.as_object()) else {
        return diff(before, after);
    };
    let fields: Vec<_> = new
        .iter()
        .filter_map(|(key, value)| {
            let Some(previous) = old.get(key) else {
                return Some((
                    key.clone(),
                    Change::Value {
                        value: value.clone(),
                    },
                ));
            };
            let mut paths = appends.iter().filter(|(path, _)| path[depth] == key);
            let change = match paths.next() {
                Some((path, start)) if path.len() == depth + 1 => match (start, previous, value) {
                    (Append::Text { bytes, utf16 }, Value::String(old), Value::String(new))
                        if old.len() == *bytes =>
                    {
                        new.get(*bytes..)
                            .filter(|tail| !tail.is_empty())
                            .map(|tail| Change::Text {
                                start: *utf16,
                                delete: 0,
                                bytes: *bytes..*bytes,
                                text: tail.to_owned(),
                            })
                    }
                    (Append::Items(start), Value::Array(old), Value::Array(new))
                        if old.len() == *start && new.len() >= *start =>
                    {
                        (new.len() > *start).then(|| Change::Splice {
                            start: *start,
                            delete: 0,
                            values: new[*start..].to_vec(),
                        })
                    }
                    _ => diff(previous, value),
                },
                Some(first) => {
                    let nested = std::iter::once(first)
                        .chain(paths)
                        .map(|(path, length)| (*path, *length))
                        .collect();
                    diff_appended(previous, value, &nested, depth + 1)
                }
                None => diff(previous, value),
            }?;
            Some((key.clone(), change))
        })
        .collect();
    let remove: Vec<_> = old
        .keys()
        .filter(|key| !new.contains_key(*key))
        .cloned()
        .collect();
    (!fields.is_empty() || !remove.is_empty()).then_some(Change::Object { fields, remove })
}

fn edited_rows(old: &Baseline, rows: &[(usize, &Value)], edits: &Edits) -> Option<Change> {
    let before = old.items.as_array().unwrap();
    if !edits.reordered
        && old.indices.len() <= rows.len()
        && old.indices.iter().zip(rows).all(|(a, (b, _))| a == b)
    {
        let fields: Vec<_> = edits
            .rows
            .iter()
            .filter_map(|(index, appends)| {
                let i = old.indices.binary_search(index).ok()?;
                let after = rows[i].1;
                let patch = match appends {
                    Some(appends) if !appends.is_empty() => {
                        diff_appended(&before[i], after, appends, 0)
                    }
                    _ => diff(&before[i], after),
                }?;
                Some((i, patch))
            })
            .collect();
        if before.len() == rows.len() {
            return (!fields.is_empty()).then_some(Change::Array { fields });
        }
        if fields.is_empty() {
            return Some(Change::Splice {
                start: before.len(),
                delete: 0,
                values: rows[before.len()..]
                    .iter()
                    .map(|(_, row)| (*row).clone())
                    .collect(),
            });
        }
        let start = fields
            .iter()
            .map(|(i, _)| *i)
            .min()
            .expect("non-empty edited fields");
        let suffix = before[start..]
            .iter()
            .rev()
            .zip(rows[start..].iter().rev())
            .take_while(|(a, (_, b))| *a == *b)
            .count();
        return Some(Change::Splice {
            start,
            delete: before.len() - start - suffix,
            values: rows[start..rows.len() - suffix]
                .iter()
                .map(|(_, row)| (*row).clone())
                .collect(),
        });
    }
    collection(
        before,
        &rows.iter().map(|(_, row)| *row).collect::<Vec<_>>(),
    )
}

fn affects_plan(change: &Change, rows: &[(usize, &Value)]) -> bool {
    let Change::Array { fields } = change else {
        return true;
    };
    fields.iter().any(|(index, change)| {
        let Change::Object { fields, remove } = change else {
            return true;
        };
        if !remove.is_empty() {
            return true;
        }
        fields.iter().any(|(key, _)| match key.as_str() {
            "text" | "content" => rows[*index].1["role"] == "tool_result",
            "native" | "native_block" | "native_content" => false,
            _ => true,
        })
    })
}

pub(crate) struct Update {
    header: Value,
    change: Option<Change>,
    wire: OnceLock<Box<RawValue>>,
}
impl Update {
    pub fn apply(&self, packet: &mut Value) -> Option<()> {
        if let Some(change) = &self.change {
            change.apply(packet.get_mut("raw")?)?;
        }
        let raw = packet["raw"].take();
        *packet = self.header.clone();
        packet["raw"] = raw;
        Some(())
    }
}
#[derive(Clone)]
pub(crate) enum Frame {
    Snapshot(Arc<Value>),
    Update(Arc<Update>),
    Wire(Arc<str>),
}

struct Baseline {
    meta: Value,
    items: Value,
    indices: Vec<usize>,
    plan: Value,
}
pub(crate) struct Frames {
    tx: broadcast::Sender<Frame>,
    baseline: Mutex<Option<Baseline>>,
}
impl Frames {
    pub fn new(capacity: usize) -> Self {
        Self {
            tx: broadcast::channel(capacity).0,
            baseline: Default::default(),
        }
    }
    pub fn receiver_count(&self) -> usize {
        self.tx.receiver_count()
    }
    pub fn subscribe(&self) -> broadcast::Receiver<Frame> {
        // Subscribe and snapshot under the provider's state lock. Reconcile a
        // possibly new observer with a complete source baseline on its next update.
        *self.baseline.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.tx.subscribe()
    }
    pub fn send(&self, text: Arc<str>) -> Result<usize, broadcast::error::SendError<Frame>> {
        self.tx.send(Frame::Wire(text))
    }
    pub fn publish<'a>(
        &self,
        source: &str,
        edits: Edits,
        build: impl FnOnce() -> (Value, Vec<(usize, &'a Value)>),
    ) {
        let mut baseline = self.baseline.lock().unwrap_or_else(|e| e.into_inner());
        if self.receiver_count() == 0 {
            *baseline = None;
            return;
        }
        let (mut header, rows) = build();
        let mut meta = header.as_object_mut().unwrap().remove("raw").unwrap();
        crate::native_sdk::NativeSdks::add_input_capabilities(source, &mut meta["capabilities"]);
        let Some(old) = baseline.as_mut() else {
            let values: Vec<_> = rows.iter().map(|(_, row)| *row).collect();
            let plan = crate::presentation::native_plan(source, &meta, &values);
            let items = json!(values);
            *baseline = Some(Baseline {
                meta: meta.clone(),
                items: items.clone(),
                indices: rows.iter().map(|(index, _)| *index).collect(),
                plan: plan.clone(),
            });
            meta["items"] = items;
            meta["presentation"] = plan;
            header["raw"] = meta;
            let _ = self.tx.send(Frame::Snapshot(Arc::new(header)));
            return;
        };
        let items = edited_rows(old, &rows, &edits);
        let complete =
            |m: &Value| m["running"] != true && m["requests"].as_array().is_none_or(Vec::is_empty);
        let layout = if complete(&meta) != complete(&old.meta)
            || items.as_ref().is_some_and(|p| affects_plan(p, &rows))
        {
            let values: Vec<_> = rows.iter().map(|(_, row)| *row).collect();
            let next = crate::presentation::native_plan(source, &meta, &values);
            let change = diff(&old.plan, &next);
            old.plan = next;
            change
        } else {
            None
        };
        let (mut fields, remove) = match diff(&old.meta, &meta) {
            Some(Change::Object { fields, remove }) => (fields, remove),
            None => (Vec::new(), Vec::new()),
            _ => unreachable!("native snapshot raw metadata is always an object"),
        };
        old.meta = meta;
        old.indices.clear();
        old.indices.extend(rows.iter().map(|(index, _)| *index));
        if let Some(change) = items {
            change.apply(&mut old.items).expect("source baseline");
            fields.push(("items".into(), change));
        }
        if let Some(change) = layout {
            fields.push(("presentation".into(), change));
        }
        let change =
            (!fields.is_empty() || !remove.is_empty()).then_some(Change::Object { fields, remove });
        let _ = self.tx.send(Frame::Update(Arc::new(Update {
            header,
            change,
            wire: OnceLock::new(),
        })));
    }
}

pub(crate) enum Receiver {
    Shared(broadcast::Receiver<Frame>),
    Wire(broadcast::Receiver<Arc<str>>),
}
impl From<broadcast::Receiver<Frame>> for Receiver {
    fn from(rx: broadcast::Receiver<Frame>) -> Self {
        Self::Shared(rx)
    }
}
impl From<broadcast::Receiver<Arc<str>>> for Receiver {
    fn from(rx: broadcast::Receiver<Arc<str>>) -> Self {
        Self::Wire(rx)
    }
}
impl Receiver {
    pub async fn recv(&mut self) -> Result<Frame, broadcast::error::RecvError> {
        match self {
            Self::Shared(rx) => rx.recv().await,
            Self::Wire(rx) => rx.recv().await.map(Frame::Wire),
        }
    }
}

pub(crate) struct Encoder {
    enabled: bool,
    previous: Option<Value>,
    version: u64,
}
impl Encoder {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            previous: None,
            version: 0,
        }
    }
    pub fn encode(&mut self, mut snapshot: Value) -> Value {
        if snapshot["type"] != "snapshot" {
            return snapshot;
        }
        if !self.enabled {
            self.previous = Some(snapshot["raw"].clone());
            return snapshot;
        }
        let raw = snapshot["raw"].take();
        if let Some(old) = self.previous.as_ref() {
            snapshot["type"] = json!("snapshot_delta");
            snapshot["snapshot_base"] = json!(self.version);
            snapshot["raw"] = json!(diff(old, &raw));
        } else {
            snapshot["raw"] = raw.clone();
        }
        self.previous = Some(raw);
        self.version += 1;
        snapshot["snapshot_version"] = json!(self.version);
        snapshot
    }
    pub fn update(&mut self, update: &Update, inputs: Value) -> Option<String> {
        let raw = self.previous.as_mut()?;
        if let Some(change) = &update.change {
            change.apply(raw)?;
        }
        let input_changed = raw["input_queue"] != inputs;
        let mut packet = update.header.clone();
        if !self.enabled {
            if input_changed {
                raw["input_queue"] = inputs;
            }
            packet["raw"] = raw.clone();
            return Some(packet.to_string());
        }
        packet["type"] = json!("snapshot_delta");
        packet["snapshot_base"] = json!(self.version);
        self.version += 1;
        packet["snapshot_version"] = json!(self.version);
        if input_changed {
            let mut wire = match &update.change {
                Some(change) => json!(change),
                None => json!({"kind":"object","fields":[],"remove":[]}),
            };
            wire["fields"].as_array_mut()?.push(json!(["input_queue", {
                "kind":"value", "value":inputs
            }]));
            packet["raw"] = wire;
            raw["input_queue"] = inputs;
            return Some(packet.to_string());
        }

        // Only the envelope version is connection-local during ordinary
        // publication. Reuse the encoded provider patch across subscribers.
        #[derive(Serialize)]
        struct Packet<'a> {
            #[serde(flatten)]
            header: Value,
            raw: &'a RawValue,
        }
        let wire = update.wire.get_or_init(|| {
            serde_json::value::to_raw_value(&update.change).expect("serializable native delta")
        });
        serde_json::to_string(&Packet {
            header: packet,
            raw: wire,
        })
        .ok()
    }
}
