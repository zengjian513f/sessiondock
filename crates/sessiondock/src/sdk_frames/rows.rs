//! Source-owned rows and changes accumulated since their last publication.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::ops::{Deref, Index, IndexMut};
use std::sync::OnceLock;

type Path = &'static [&'static str];
pub(super) type Appends = BTreeMap<Path, Append>;

#[derive(Clone, Copy)]
pub(super) enum Append {
    Text { bytes: usize, utf16: usize },
    Items(usize),
}

#[derive(Default)]
pub(crate) struct Edits {
    pub(super) reordered: bool,
    // None means any field could have changed, including a same-length replacement.
    pub(super) rows: BTreeMap<usize, Option<Appends>>,
}

#[derive(Default, Serialize)]
#[serde(transparent)]
pub(crate) struct Rows {
    values: Vec<Value>,
    #[serde(skip)]
    edits: Edits,
    #[serde(skip)]
    lengths: BTreeMap<usize, Appends>,
    #[serde(skip)]
    wire_sizes: Vec<OnceLock<usize>>,
}

impl Rows {
    pub fn take_edits(&mut self) -> Edits {
        std::mem::take(&mut self.edits)
    }

    pub fn push(&mut self, value: Value) {
        self.values.push(value);
        self.wire_sizes.push(OnceLock::new());
    }

    pub fn insert(&mut self, index: usize, value: Value) {
        if index == self.len() {
            self.push(value);
        } else {
            self.values.insert(index, value);
            self.invalidate_order();
        }
    }

    pub fn replace(&mut self, values: Vec<Value>) {
        self.values = values;
        self.invalidate_order();
    }

    pub fn clear(&mut self) {
        self.replace(Vec::new());
    }

    pub fn retain(&mut self, keep: impl FnMut(&Value) -> bool) {
        let n = self.len();
        self.values.retain(keep);
        if self.len() != n {
            self.invalidate_order();
        }
    }

    pub fn invalidate_order(&mut self) {
        self.edits.reordered = true;
        self.edits.rows.clear();
        self.lengths.clear();
        self.wire_sizes.clear();
        self.wire_sizes
            .resize_with(self.values.len(), OnceLock::new);
    }

    pub fn get_mut(&mut self, index: usize) -> Option<&mut Value> {
        let row = self.values.get_mut(index)?;
        self.edits.rows.insert(index, None);
        if let Some(size) = self.wire_sizes.get_mut(index) {
            size.take();
        }
        self.lengths.remove(&index);
        Some(row)
    }

    pub fn find_mut(&mut self, find: impl FnMut(&Value) -> bool) -> Option<&mut Value> {
        let index = self.iter().position(find)?;
        self.get_mut(index)
    }

    pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, Value> {
        self.invalidate_order();
        self.values.iter_mut()
    }

    /// Edit other fields while keeping the values at tracked append paths
    /// intact. A replacement of any of those strings must use `get_mut`.
    pub fn edit_metadata(&mut self, index: usize) -> &mut Value {
        self.edits
            .rows
            .entry(index)
            .or_insert_with(|| Some(BTreeMap::new()));
        if let Some(size) = self.wire_sizes.get_mut(index) {
            size.take();
        }
        &mut self.values[index]
    }

    /// Text is authoritative. Older checkpoints may have different or missing
    /// content. Synchronize it once, then append directly to both strings.
    pub fn append_mirrored(&mut self, index: usize, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        const TEXT: Path = &["text"];
        const CONTENT: Path = &["content"];
        if !self
            .lengths
            .get(&index)
            .is_some_and(|fields| fields.contains_key(CONTENT))
            && !(self.values[index]["text"].is_string()
                && self.values[index]["content"] == self.values[index]["text"])
        {
            let value = self.get_mut(index).expect("native item index");
            if !value["text"].is_string() {
                value["text"] = Value::String(String::new());
            }
            value["content"] = value["text"].clone();
        }
        self.append(index, TEXT, chunk);
        self.append(index, CONTENT, chunk);
    }

    pub fn append(&mut self, index: usize, path: Path, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        let mut value = &mut self.values[index];
        for &key in path {
            value = &mut value[key];
        }
        let Value::String(text) = value else {
            unreachable!("tracked append targets an existing string");
        };
        let length = self
            .lengths
            .entry(index)
            .or_default()
            .entry(path)
            .or_insert_with(|| Append::Text {
                bytes: text.len(),
                utf16: text.encode_utf16().count(),
            });
        if let Some(appends) = self
            .edits
            .rows
            .entry(index)
            .or_insert_with(|| Some(BTreeMap::new()))
        {
            appends.entry(path).or_insert(*length);
        }
        text.push_str(chunk);
        if let Some(size) = self.wire_sizes.get_mut(index).and_then(OnceLock::get_mut) {
            *size += serialized_len(chunk) - 2;
        }
        if let Append::Text { bytes, utf16 } = length {
            *bytes += chunk.len();
            *utf16 += chunk.encode_utf16().count();
        }
    }

    pub fn push_value(&mut self, index: usize, path: Path, item: Value) {
        let mut value = &mut self.values[index];
        for &key in path {
            value = &mut value[key];
        }
        let Value::Array(items) = value else {
            unreachable!("tracked push targets an existing array");
        };
        let was_empty = items.is_empty();
        let start = self
            .lengths
            .entry(index)
            .or_default()
            .entry(path)
            .or_insert_with(|| Append::Items(items.len()));
        if let Some(appends) = self
            .edits
            .rows
            .entry(index)
            .or_insert_with(|| Some(BTreeMap::new()))
        {
            appends.entry(path).or_insert(*start);
        }
        if let Some(size) = self.wire_sizes.get_mut(index).and_then(OnceLock::get_mut) {
            *size += usize::from(!was_empty) + serialized_len(&item);
        }
        items.push(item);
        *start = Append::Items(items.len());
    }
}

impl Deref for Rows {
    type Target = [Value];

    fn deref(&self) -> &Self::Target {
        &self.values
    }
}

impl IndexMut<usize> for Rows {
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        self.get_mut(index).expect("native item index")
    }
}

impl<I: std::slice::SliceIndex<[Value]>> Index<I> for Rows {
    type Output = I::Output;

    fn index(&self, index: I) -> &Self::Output {
        &self.values[index]
    }
}

impl<'de> Deserialize<'de> for Rows {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let values = Vec::<Value>::deserialize(deserializer)?;
        let mut rows = Self::default();
        rows.replace(values);
        Ok(rows)
    }
}

impl Rows {
    pub fn serialized_len(&self, index: usize) -> usize {
        *self.wire_sizes[index].get_or_init(|| serialized_len(&self.values[index]))
    }
}

/// Count the encoded length without allocating JSON text.
fn serialized_len(item: &(impl Serialize + ?Sized)) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    let _ = serde_json::to_writer(&mut count, item);
    count.0
}
