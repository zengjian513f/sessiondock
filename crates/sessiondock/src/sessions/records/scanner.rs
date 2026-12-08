//! Private streaming JSON structure scanner. This is not a media classifier or
//! a file capability: every span is initially unauthorized ordinary text.
//!
//! The caller supplies ONE complete JSON record. Success requires EOF after
//! JSON whitespace; partial JSONL tails are the caller's responsibility. Offsets
//! are relative to that input, not a native file. The fixed 8 KiB input/hash
//! buffers never grow with a large string. Resident statistics are a conservative
//! logical AST weight, including string capacities.
use crate::fingerprint::{Digest, Fingerprint};
use indexmap::IndexMap;
use serde_json::{Number, Value};
use std::io::Read;

const BUFFER: usize = 8192;
// Covers spare vector/ordered-map slots (including key headers and cached
// hashes). KEY_WEIGHT pays hash-table bookkeeping; owned key/text buffers
// additionally charge actual capacity.
const NODE_WEIGHT: usize = 2
    * (std::mem::size_of::<Node>() + std::mem::size_of::<String>() + std::mem::size_of::<usize>())
    + 64;
const KEY_WEIGHT: usize = 96;

#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub inline_string_bytes: usize,
}
impl Limits {
    pub(super) fn native(inline_string_bytes: usize) -> Self {
        Self {
            inline_string_bytes,
        }
    }
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            inline_string_bytes: 64 * 1024,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ErrorKind {
    Syntax,
    Utf8,
    Io,
    Allocation,
    UnmaterializedSpan,
}
/// Deliberately contains no input snippets, key names, paths or reader errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScanError {
    pub kind: ErrorKind,
    pub offset: u64,
}
impl std::fmt::Display for ScanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "native JSON scan {:?} at byte {}",
            self.kind, self.offset
        )
    }
}
impl std::error::Error for ScanError {}

// Strict resident production parsing rejects spans; their source metadata is
// retained for the future, separately authorized extraction/streaming boundary.
pub(crate) struct TextSpan {
    start: u64,
    end: u64,
    decoded_len: u64,
    digest: Digest,
    prefix: Vec<u8>,
    data_suffix: Option<(u64, Digest)>,
}
impl TextSpan {
    /// Half-open PHYSICAL range inside (excluding) the JSON double quotes.
    pub(crate) fn start(&self) -> u64 {
        self.start
    }
    pub(crate) fn end(&self) -> u64 {
        self.end
    }
    /// UTF-8 byte count AFTER JSON unescaping, not character/base64 byte count.
    pub(crate) fn decoded_len(&self) -> u64 {
        self.decoded_len
    }
    /// Fingerprint over ALL decoded UTF-8 bytes, including the discarded inline
    /// prefix. This content fingerprint is not by itself an authorization or MAC.
    pub(crate) fn digest(&self) -> &Digest {
        &self.digest
    }
    /// Bounded decoded bytes, potentially ending inside a Unicode scalar.
    pub(crate) fn prefix(&self) -> &[u8] {
        &self.prefix
    }
    /// Pure lexical evidence after the first comma of a `data:` candidate.
    /// Neither a MIME check nor media authorization.
    pub(crate) fn data_suffix(&self) -> Option<(u64, Digest)> {
        self.data_suffix
    }
}
pub(crate) enum Text {
    Inline(String),
    Span(TextSpan),
}
impl Text {
    /// Ordinary text cannot silently become empty/a marker when not resident.
    /// Future authorized streaming readers must validate their own span source.
    pub(crate) fn into_string(self) -> Result<String, ScanError> {
        match self {
            Self::Inline(value) => Ok(value),
            Self::Span(span) => Err(ScanError {
                kind: ErrorKind::UnmaterializedSpan,
                offset: span.start,
            }),
        }
    }
}
// The private span-capable tree remains available for future extraction; normal
// production resident decoding now chooses the direct Value constructor.
pub(crate) enum Node {
    Null,
    Bool(bool),
    Number(Number),
    String(Text),
    Array(Vec<Node>),
    // preserve_order is part of the existing serde_json/provider contract:
    // tool summaries consume object insertion order, not merely Value equality.
    Object(IndexMap<String, Node>),
}
impl Node {
    /// Replace every remaining private span with text the caller reads back
    /// from its own checked source (verified against the span's decoded
    /// length/SHA-1). Ordinary giant text only: image spans were already
    /// discharged by the provider classifier before this runs, and nothing
    /// here infers media or opens a path.
    pub(crate) fn materialize_spans(
        &mut self,
        materialize: &mut impl FnMut(&TextSpan) -> Result<String, String>,
    ) -> Result<(), String> {
        match self {
            Self::String(text @ Text::Span(_)) => {
                let Text::Span(span) = &*text else {
                    unreachable!("matched a span")
                };
                *text = Text::Inline(materialize(span)?);
                Ok(())
            }
            Self::Array(values) => values
                .iter_mut()
                .try_for_each(|value| value.materialize_spans(materialize)),
            Self::Object(values) => values
                .values_mut()
                .try_for_each(|value| value.materialize_spans(materialize)),
            _ => Ok(()),
        }
    }
    /// Move small retained data into Value. No giant readback, placeholders,
    /// deep clones, image inference or media authorization occurs here.
    pub(crate) fn into_value(self) -> Result<Value, ScanError> {
        Ok(match self {
            Self::Null => Value::Null,
            Self::Bool(value) => Value::Bool(value),
            Self::Number(value) => Value::Number(value),
            Self::String(value) => Value::String(value.into_string()?),
            Self::Array(values) => Value::Array(
                values
                    .into_iter()
                    .map(Self::into_value)
                    .collect::<Result<_, _>>()?,
            ),
            Self::Object(values) => Value::Object(
                values
                    .into_iter()
                    .map(|(key, value)| Ok((key, value.into_value()?)))
                    .collect::<Result<_, ScanError>>()?,
            ),
        })
    }
}
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScanStats {
    pub physical_bytes: u64,
    pub nodes: usize,
    pub keys: usize,
    pub resident_bytes: usize,
    pub peak_resident_bytes: usize,
    pub span_count: usize,
}
pub(crate) struct Document {
    pub root: Node,
    // Accounting evidence for scanner tests and future streamed record indexes.
    pub stats: ScanStats,
}
impl Document {
    pub(crate) fn into_value(self) -> Result<Value, ScanError> {
        self.root.into_value()
    }
}

pub(crate) fn scan<R: Read>(reader: R, limits: Limits) -> Result<Document, ScanError> {
    scan_selected(reader, limits, Projection::All)
}

pub(super) fn scan_selected<R: Read>(
    reader: R,
    limits: Limits,
    projection: Projection,
) -> Result<Document, ScanError> {
    let (root, stats) = scan_into::<_, Node>(reader, limits, projection)?;
    Ok(Document { root, stats })
}

/// Strict resident decode using the same grammar, ordering and duplicate-key
/// behavior as `scan`, but building Value containers directly. A private
/// span is rejected explicitly, never replaced with a marker/empty value.
pub(crate) fn scan_value<R: Read>(reader: R, limits: Limits) -> Result<Value, ScanError> {
    scan_into::<_, Value>(reader, limits, Projection::All).map(|(value, _)| value)
}

/// A caller-specific read model. Only actual object members are projected;
/// selected scalars and arrays at unexpected schema positions stay complete.
#[derive(Clone, Copy)]
pub(crate) enum Projection {
    All,
    Fields(&'static [(&'static str, Projection)]),
    Except(&'static [(&'static str, Option<Projection>)]),
}

impl Projection {
    fn field(self, key: &str) -> Option<Self> {
        match self {
            Self::All => Some(Self::All),
            Self::Fields(fields) => fields
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, child)| *child),
            Self::Except(fields) => fields
                .iter()
                .find(|(name, _)| *name == key)
                .map_or(Some(Self::All), |(_, child)| *child),
        }
    }
}

/// Validate every byte with the scanner's lexical grammar while retaining
/// selected fields. Discarded strings are UTF-8/escape checked without decoded
/// buffers, spans or fingerprints. Container nesting uses an explicit stack.
/// This is a read-model projection, never a replacement for native records.
pub(crate) fn scan_projected(line: &[u8], projection: Projection) -> Result<Value, ScanError> {
    let mut parser = Parser {
        input: Input {
            reader: line,
            bytes: [0; BUFFER],
            position: 0,
            filled: 0,
            offset: 0,
        },
        resident: Resident { used: 0, peak: 0 },
        stats: ScanStats::default(),
        // Retained row fields stay resident even when unusually large.
        limits: Limits {
            inline_string_bytes: line.len(),
        },
    };
    parser.whitespace()?;
    let value = parser
        .projected(Some(projection))?
        .expect("root is selected");
    parser.whitespace()?;
    if parser.input.peek()?.is_some() {
        return Err(parser.error(ErrorKind::Syntax));
    }
    Ok(value)
}

// None means validation-only: no Value, key buffer or entries are retained.
enum ProjectionFrame {
    Array(Option<Vec<Value>>),
    Object {
        projection: Option<Projection>,
        values: Option<serde_json::Map<String, Value>>,
        key: Option<String>,
    },
}
impl ProjectionFrame {
    fn finish(self) -> Option<Value> {
        match self {
            Self::Array(values) => values.map(Value::Array),
            Self::Object { values, .. } => values.map(Value::Object),
        }
    }
}

// Output construction is the only variable part of parsing. Statistics remain
// based on the conservative Node shape even when Value is lighter.
trait Build: Sized {
    type Map: Default;
    fn null() -> Self;
    fn boolean(value: bool) -> Self;
    fn number(value: Number) -> Self;
    fn text(value: Text) -> Result<Self, ScanError>;
    fn array(values: Vec<Self>) -> Self;
    fn object(values: Self::Map) -> Self;
    fn insert(values: &mut Self::Map, key: String, value: Self);
}
impl Build for Node {
    type Map = IndexMap<String, Self>;
    fn null() -> Self {
        Self::Null
    }
    fn boolean(value: bool) -> Self {
        Self::Bool(value)
    }
    fn number(value: Number) -> Self {
        Self::Number(value)
    }
    fn text(value: Text) -> Result<Self, ScanError> {
        Ok(Self::String(value))
    }
    fn array(values: Vec<Self>) -> Self {
        Self::Array(values)
    }
    fn object(values: Self::Map) -> Self {
        Self::Object(values)
    }
    fn insert(values: &mut Self::Map, key: String, value: Self) {
        values.insert(key, value);
    }
}
impl Build for Value {
    type Map = serde_json::Map<String, Self>;
    fn null() -> Self {
        Self::Null
    }
    fn boolean(value: bool) -> Self {
        Self::Bool(value)
    }
    fn number(value: Number) -> Self {
        Self::Number(value)
    }
    fn text(value: Text) -> Result<Self, ScanError> {
        value.into_string().map(Self::String)
    }
    fn array(values: Vec<Self>) -> Self {
        Self::Array(values)
    }
    fn object(values: Self::Map) -> Self {
        Self::Object(values)
    }
    fn insert(values: &mut Self::Map, key: String, value: Self) {
        values.insert(key, value);
    }
}

fn scan_into<R: Read, T: Build>(
    reader: R,
    limits: Limits,
    projection: Projection,
) -> Result<(T, ScanStats), ScanError> {
    let mut parser = Parser {
        input: Input {
            reader,
            bytes: [0; BUFFER],
            position: 0,
            filled: 0,
            offset: 0,
        },
        resident: Resident { used: 0, peak: 0 },
        stats: ScanStats::default(),
        limits,
    };
    parser.whitespace()?;
    let root = parser.node::<T>(projection)?;
    parser.whitespace()?;
    if parser.input.peek()?.is_some() {
        return Err(parser.error(ErrorKind::Syntax));
    }
    parser.stats.physical_bytes = parser.input.offset;
    parser.stats.resident_bytes = parser.resident.used;
    parser.stats.peak_resident_bytes = parser.resident.peak;
    Ok((root, parser.stats))
}

struct Input<R> {
    reader: R,
    bytes: [u8; BUFFER],
    position: usize,
    filled: usize,
    offset: u64,
}
impl<R: Read> Input<R> {
    fn peek(&mut self) -> Result<Option<u8>, ScanError> {
        if self.position == self.filled {
            let available = BUFFER;
            self.filled = loop {
                match self.reader.read(&mut self.bytes[..available]) {
                    Ok(size) => break size,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        return Err(ScanError {
                            kind: ErrorKind::Io,
                            offset: self.offset,
                        });
                    }
                }
            };
            self.position = 0;
        }
        if self.position == self.filled {
            return Ok(None);
        }
        Ok(Some(self.bytes[self.position]))
    }
    fn next(&mut self) -> Result<Option<u8>, ScanError> {
        let byte = self.peek()?;
        if byte.is_some() {
            self.advance(1);
        }
        Ok(byte)
    }
    fn advance(&mut self, count: usize) {
        self.position += count;
        self.offset += count as u64;
    }
    fn chunk(&self) -> &[u8] {
        &self.bytes[self.position..self.filled]
    }
}

struct Resident {
    used: usize,
    peak: usize,
}
impl Resident {
    fn add(&mut self, count: usize, offset: u64) -> Result<(), ScanError> {
        let next = self.used.checked_add(count).ok_or(ScanError {
            kind: ErrorKind::Allocation,
            offset,
        })?;
        self.used = next;
        self.peak = self.peak.max(next);
        Ok(())
    }
    fn release(&mut self, count: usize) {
        self.used -= count;
    }
    fn append(
        &mut self,
        string: &mut String,
        text: &str,
        limit: usize,
        offset: u64,
    ) -> Result<(), ScanError> {
        let length = string
            .len()
            .checked_add(text.len())
            .filter(|&length| length <= limit)
            .ok_or(ScanError {
                kind: ErrorKind::Allocation,
                offset,
            })?;
        if length > string.capacity() {
            // Geometric growth is capped at the declared inline/key/number
            // bound. Charge before requesting an allocation.
            let capacity = length
                .max(string.capacity().saturating_mul(2).max(32))
                .min(limit);
            let before = string.capacity();
            self.add(capacity - before, offset)?;
            string
                .try_reserve_exact(capacity - string.len())
                .map_err(|_| ScanError {
                    kind: ErrorKind::Allocation,
                    offset,
                })?;
            if string.capacity() > capacity {
                self.add(string.capacity() - capacity, offset)?;
            }
        }
        string.push_str(text);
        Ok(())
    }
}

// Hash decoded text in blocks even for adversarially escaped input. The small
// prefix is released immediately when it crosses the inline threshold.
struct StringBuild {
    inline: Option<String>,
    decoded_len: u64,
    hash: Option<Box<SpanHash>>,
}
impl StringBuild {
    fn new() -> Self {
        Self {
            inline: Some(String::new()),
            decoded_len: 0,
            hash: None,
        }
    }
    fn feed_str(
        &mut self,
        text: &str,
        threshold: usize,
        key: bool,
        resident: &mut Resident,
        offset: u64,
    ) -> Result<(), ScanError> {
        let bytes = text.as_bytes();
        self.decoded_len += bytes.len() as u64;
        if self.decoded_len > threshold as u64 {
            debug_assert!(
                !key,
                "keys use the complete physical input as their threshold"
            );
            if let Some(inline) = self.inline.take() {
                // Ordinary keys/small strings never initialize the hash buffer
                // or compute a digest. A new span first hashes its ENTIRE
                // previously retained prefix, before releasing that prefix.
                resident.add(256, offset)?; // Retained decoded-prefix capacity.
                let mut hash = Box::new(SpanHash::new());
                hash.feed(inline.as_bytes());
                self.hash = Some(hash);
                resident.release(inline.capacity());
            }
        }
        if let Some(inline) = &mut self.inline {
            resident.append(inline, text, threshold, offset)?;
        }
        if let Some(hash) = &mut self.hash {
            hash.feed(bytes);
        }
        Ok(())
    }
    fn finish(self, start: u64, end: u64) -> Text {
        if let Some(inline) = self.inline {
            return Text::Inline(inline);
        }
        let hash = *self.hash.expect("span initialized a digest");
        Text::Span(TextSpan {
            start,
            end,
            decoded_len: self.decoded_len,
            digest: hash.full.finish(),
            prefix: hash.prefix,
            data_suffix: hash.suffix.map(|(offset, hash)| (offset, hash.finish())),
        })
    }
}
struct SpanHash {
    full: TextHash,
    prefix: Vec<u8>,
    seen: u64,
    suffix: Option<(u64, TextHash)>,
}
impl SpanHash {
    fn new() -> Self {
        Self {
            full: TextHash::new(),
            prefix: Vec::with_capacity(256),
            seen: 0,
            suffix: None,
        }
    }
    fn feed(&mut self, bytes: &[u8]) {
        self.full.feed(bytes);
        let count = bytes.len().min(256 - self.prefix.len());
        self.prefix.extend_from_slice(&bytes[..count]);
        if count != 0
            && self.suffix.is_none()
            && self.prefix.starts_with(b"data:")
            && let Some(comma) = self.prefix.iter().position(|byte| *byte == b',')
        {
            self.suffix = Some(((comma + 1) as u64, TextHash::new()));
        }
        if let Some((offset, hash)) = &mut self.suffix {
            let start = offset.saturating_sub(self.seen).min(bytes.len() as u64) as usize;
            hash.feed(&bytes[start..]);
        }
        self.seen += bytes.len() as u64;
    }
}
struct TextHash {
    hash: Fingerprint,
}
impl TextHash {
    fn new() -> Self {
        Self {
            hash: Fingerprint::new(),
        }
    }
    fn feed(&mut self, bytes: &[u8]) {
        self.hash.update(bytes);
    }
    fn finish(self) -> Digest {
        self.hash.finalize()
    }
}

struct FastKey {
    child: Option<Projection>,
    retained: Option<String>,
}

struct NumberBuf {
    stack: [u8; 64],
    len: usize,
    heap: String,
}

struct Parser<R> {
    input: Input<R>,
    resident: Resident,
    stats: ScanStats,
    limits: Limits,
}
impl<R: Read> Parser<R> {
    fn error(&self, kind: ErrorKind) -> ScanError {
        ScanError {
            kind,
            offset: self.input.offset,
        }
    }
    fn whitespace(&mut self) -> Result<(), ScanError> {
        while matches!(self.input.peek()?, Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.input.advance(1);
        }
        Ok(())
    }
    fn expect(&mut self, byte: u8) -> Result<(), ScanError> {
        if self.input.next()? != Some(byte) {
            return Err(self.error(ErrorKind::Syntax));
        }
        Ok(())
    }
    /// Fast path for an unescaped object key contained within the current input
    /// chunk: borrows the validated `&str`, consults `projection` first, and
    /// allocates an owned `String` only when the member is retained. Any key
    /// with escapes, control bytes, invalid UTF-8, or a buffer split leaves the
    /// cursor untouched so `selected_string` preserves exact error offsets.
    fn try_fast_key(
        &mut self,
        projection: Option<Projection>,
    ) -> Result<Option<FastKey>, ScanError> {
        if self.input.peek()?.is_none() {
            return Ok(None);
        }
        let start = self.input.offset + 1;
        let chunk = self.input.chunk();
        if chunk.first() != Some(&b'"') {
            return Ok(None);
        }
        let rest = &chunk[1..];
        let Some(quote) = memchr::memchr2(b'"', b'\\', rest) else {
            return Ok(None);
        };
        if rest[quote] != b'"' || rest[..quote].iter().any(|&byte| byte < 0x20) {
            return Ok(None);
        }
        let Ok(raw_key) = std::str::from_utf8(&rest[..quote]) else {
            return Ok(None);
        };
        let child = projection.and_then(|proj| proj.field(raw_key));
        let retained = if child.is_some() {
            let mut owned = String::new();
            self.resident
                .append(&mut owned, raw_key, usize::MAX, start)?;
            Some(owned)
        } else {
            None
        };
        let advance = quote + 2;
        self.input.advance(advance);
        Ok(Some(FastKey { child, retained }))
    }

    fn projected_key(
        &mut self,
        frame: &mut ProjectionFrame,
    ) -> Result<Option<Projection>, ScanError> {
        let ProjectionFrame::Object {
            projection, key, ..
        } = frame
        else {
            unreachable!("object key on an array")
        };
        let child = if let Some(fast) = self.try_fast_key(*projection)? {
            *key = fast.retained;
            fast.child
        } else {
            *key = self
                .selected_string(true, projection.is_some())?
                .map(Text::into_string)
                .transpose()?;
            projection
                .and_then(|projection| projection.field(key.as_deref().expect("selected key")))
        };
        self.whitespace()?;
        self.expect(b':')?;
        self.whitespace()?;
        Ok(child)
    }

    fn projected(&mut self, mut selected: Option<Projection>) -> Result<Option<Value>, ScanError> {
        let mut stack = Vec::<ProjectionFrame>::new();
        'node: loop {
            let mut value = match self.input.peek()? {
                Some(b'{') => {
                    self.input.advance(1);
                    self.whitespace()?;
                    let mut frame = ProjectionFrame::Object {
                        projection: selected,
                        values: selected.map(|_| serde_json::Map::new()),
                        key: None,
                    };
                    if self.input.peek()? == Some(b'}') {
                        self.input.advance(1);
                        frame.finish()
                    } else {
                        selected = self.projected_key(&mut frame)?;
                        stack.push(frame);
                        continue 'node;
                    }
                }
                Some(b'[') => {
                    self.input.advance(1);
                    self.whitespace()?;
                    let frame = ProjectionFrame::Array(selected.map(|_| Vec::new()));
                    if self.input.peek()? == Some(b']') {
                        self.input.advance(1);
                        frame.finish()
                    } else {
                        selected = selected.map(|_| Projection::All);
                        stack.push(frame);
                        continue 'node;
                    }
                }
                Some(b'"') => self
                    .selected_string(false, selected.is_some())?
                    .map(Text::into_string)
                    .transpose()?
                    .map(Value::String),
                Some(b'-' | b'0'..=b'9') => {
                    // Discarded numbers receive the same representability
                    // verdict as retained numbers, through the same parser.
                    let number = self.number()?;
                    selected.map(|_| Value::Number(number))
                }
                Some(b'n') => {
                    for byte in b"null" {
                        self.expect(*byte)?;
                    }
                    selected.map(|_| Value::Null)
                }
                Some(b't') => {
                    for byte in b"true" {
                        self.expect(*byte)?;
                    }
                    selected.map(|_| Value::Bool(true))
                }
                Some(b'f') => {
                    for byte in b"false" {
                        self.expect(*byte)?;
                    }
                    selected.map(|_| Value::Bool(false))
                }
                _ => return Err(self.error(ErrorKind::Syntax)),
            };
            loop {
                let Some(frame) = stack.last_mut() else {
                    return Ok(value);
                };
                match frame {
                    ProjectionFrame::Array(values) => {
                        if let Some(values) = values {
                            values.push(value.take().expect("selected array element"));
                        }
                    }
                    ProjectionFrame::Object { values, key, .. } => {
                        if let Some(value) = value.take() {
                            values
                                .as_mut()
                                .expect("selected object")
                                .insert(key.take().expect("selected object key"), value);
                        }
                        *key = None;
                    }
                }
                self.whitespace()?;
                let close = match frame {
                    ProjectionFrame::Array(_) => b']',
                    ProjectionFrame::Object { .. } => b'}',
                };
                match self.input.next()? {
                    Some(byte) if byte == close => {
                        value = stack.pop().expect("container frame").finish();
                    }
                    Some(b',') => {
                        self.whitespace()?;
                        selected = match frame {
                            ProjectionFrame::Array(values) => {
                                values.as_ref().map(|_| Projection::All)
                            }
                            ProjectionFrame::Object { .. } => self.projected_key(frame)?,
                        };
                        continue 'node;
                    }
                    _ => return Err(self.error(ErrorKind::Syntax)),
                }
            }
        }
    }

    fn node<T: Build>(&mut self, projection: Projection) -> Result<T, ScanError> {
        self.stats.nodes += 1;
        self.resident.add(NODE_WEIGHT, self.input.offset)?;
        match self.input.peek()? {
            Some(b'n') => {
                for byte in b"null" {
                    self.expect(*byte)?;
                }
                Ok(T::null())
            }
            Some(b't') => {
                for byte in b"true" {
                    self.expect(*byte)?;
                }
                Ok(T::boolean(true))
            }
            Some(b'f') => {
                for byte in b"false" {
                    self.expect(*byte)?;
                }
                Ok(T::boolean(false))
            }
            Some(b'"') => T::text(self.string(false)?),
            Some(b'-' | b'0'..=b'9') => self.number().map(T::number),
            Some(b'[') => self.array::<T>(),
            Some(b'{') => self.object::<T>(projection),
            _ => Err(self.error(ErrorKind::Syntax)),
        }
    }
    fn array<T: Build>(&mut self) -> Result<T, ScanError> {
        self.expect(b'[')?;
        self.whitespace()?;
        let mut values = Vec::new();
        if self.input.peek()? == Some(b']') {
            self.input.advance(1);
            return Ok(T::array(values));
        }
        loop {
            values.push(self.node::<T>(Projection::All)?);
            self.whitespace()?;
            match self.input.next()? {
                Some(b']') => return Ok(T::array(values)),
                Some(b',') => self.whitespace()?,
                _ => return Err(self.error(ErrorKind::Syntax)),
            }
        }
    }
    fn object<T: Build>(&mut self, projection: Projection) -> Result<T, ScanError> {
        self.expect(b'{')?;
        self.whitespace()?;
        let mut values = T::Map::default();
        if self.input.peek()? == Some(b'}') {
            self.input.advance(1);
            return Ok(T::object(values));
        }
        loop {
            self.stats.keys += 1;
            self.resident.add(KEY_WEIGHT, self.input.offset)?;
            let (child, key) = if let Some(fast) = self.try_fast_key(Some(projection))? {
                (fast.child, fast.retained)
            } else {
                let key = self.string(true)?.into_string()?;
                let child = projection.field(&key);
                (child, child.is_some().then_some(key))
            };
            self.whitespace()?;
            self.expect(b':')?;
            self.whitespace()?;
            if let Some(child) = child {
                let value = self.node::<T>(child)?;
                T::insert(&mut values, key.expect("selected object key"), value);
            } else {
                self.projected(None)?;
            }
            self.whitespace()?;
            match self.input.next()? {
                Some(b'}') => return Ok(T::object(values)),
                Some(b',') => self.whitespace()?,
                _ => return Err(self.error(ErrorKind::Syntax)),
            }
        }
    }
    fn string(&mut self, key: bool) -> Result<Text, ScanError> {
        Ok(self.selected_string(key, true)?.expect("retained string"))
    }
    fn selected_string(&mut self, key: bool, retain: bool) -> Result<Option<Text>, ScanError> {
        self.expect(b'"')?;
        let start = self.input.offset;
        let threshold = if key {
            usize::MAX
        } else {
            self.limits.inline_string_bytes
        };
        let mut build = retain.then(StringBuild::new);
        loop {
            match self.input.peek()? {
                Some(b'"') => {
                    let end = self.input.offset;
                    self.input.advance(1);
                    let text = build.map(|build| build.finish(start, end));
                    if matches!(text, Some(Text::Span(_))) {
                        self.stats.span_count += 1;
                    }
                    return Ok(text);
                }
                Some(b'\\') => {
                    self.input.advance(1);
                    let character = match self.input.next()? {
                        Some(b'"') => '"',
                        Some(b'\\') => '\\',
                        Some(b'/') => '/',
                        Some(b'b') => '\u{0008}',
                        Some(b'f') => '\u{000c}',
                        Some(b'n') => '\n',
                        Some(b'r') => '\r',
                        Some(b't') => '\t',
                        Some(b'u') => self.unicode_escape()?,
                        _ => return Err(self.error(ErrorKind::Syntax)),
                    };
                    let mut bytes = [0; 4];
                    if let Some(build) = &mut build {
                        build.feed_str(
                            character.encode_utf8(&mut bytes),
                            threshold,
                            key,
                            &mut self.resident,
                            self.input.offset,
                        )?;
                    }
                }
                Some(0..=0x1f) | None => return Err(self.error(ErrorKind::Syntax)),
                Some(_) => {
                    let chunk = self.input.chunk();
                    // The bulk of a string (base64, tool text) is a run with
                    // no quote or backslash: find its end with a SIMD search,
                    // then the first control byte inside the run, if any.
                    let end = memchr::memchr2(b'"', b'\\', chunk).unwrap_or(chunk.len());
                    let end = chunk[..end]
                        .iter()
                        .position(|&byte| byte < 0x20)
                        .unwrap_or(end);
                    let valid = match std::str::from_utf8(&chunk[..end]) {
                        Ok(valid) => Some(valid),
                        Err(error) if error.valid_up_to() != 0 => Some(
                            std::str::from_utf8(&chunk[..error.valid_up_to()])
                                .expect("valid UTF-8 prefix"),
                        ),
                        Err(error) if error.error_len().is_some() => {
                            return Err(self.error(ErrorKind::Utf8));
                        }
                        Err(_) => None,
                    };
                    if let Some(valid) = valid {
                        let count = valid.len();
                        if let Some(build) = &mut build {
                            build.feed_str(
                                valid,
                                threshold,
                                key,
                                &mut self.resident,
                                self.input.offset,
                            )?;
                        }
                        self.input.advance(count);
                    } else {
                        // Only a scalar split by the fixed input buffer gets
                        // byte-wise treatment; ordinary/base64 runs stay bulk.
                        let first = self
                            .input
                            .next()?
                            .ok_or_else(|| self.error(ErrorKind::Syntax))?;
                        let width = match first {
                            0xc2..=0xdf => 2,
                            0xe0..=0xef => 3,
                            0xf0..=0xf4 => 4,
                            _ => return Err(self.error(ErrorKind::Utf8)),
                        };
                        let mut scalar = [0; 4];
                        scalar[0] = first;
                        for byte in &mut scalar[1..width] {
                            *byte = self
                                .input
                                .next()?
                                .ok_or_else(|| self.error(ErrorKind::Utf8))?;
                        }
                        let valid = std::str::from_utf8(&scalar[..width])
                            .map_err(|_| self.error(ErrorKind::Utf8))?;
                        if let Some(build) = &mut build {
                            build.feed_str(
                                valid,
                                threshold,
                                key,
                                &mut self.resident,
                                self.input.offset,
                            )?;
                        }
                    }
                }
            }
        }
    }
    fn hex4(&mut self) -> Result<u16, ScanError> {
        let mut value = 0;
        for _ in 0..4 {
            let nibble = match self.input.next()? {
                Some(byte @ b'0'..=b'9') => byte - b'0',
                Some(byte @ b'a'..=b'f') => byte - b'a' + 10,
                Some(byte @ b'A'..=b'F') => byte - b'A' + 10,
                _ => return Err(self.error(ErrorKind::Syntax)),
            };
            value = value * 16 + nibble as u16;
        }
        Ok(value)
    }
    fn unicode_escape(&mut self) -> Result<char, ScanError> {
        let first = self.hex4()?;
        let scalar = match first {
            0xd800..=0xdbff => {
                self.expect(b'\\')?;
                self.expect(b'u')?;
                let second = self.hex4()?;
                if !(0xdc00..=0xdfff).contains(&second) {
                    return Err(self.error(ErrorKind::Syntax));
                }
                0x10000 + ((first as u32 - 0xd800) << 10) + (second as u32 - 0xdc00)
            }
            0xdc00..=0xdfff => return Err(self.error(ErrorKind::Syntax)),
            _ => first as u32,
        };
        char::from_u32(scalar).ok_or_else(|| self.error(ErrorKind::Syntax))
    }
    fn number_byte(&mut self, token: &mut NumberBuf) -> Result<(), ScanError> {
        let byte = self
            .input
            .next()?
            .ok_or_else(|| self.error(ErrorKind::Syntax))?;
        if !byte.is_ascii() {
            return Err(self.error(ErrorKind::Syntax));
        }
        if token.heap.is_empty() {
            if token.len < token.stack.len() {
                token.stack[token.len] = byte;
                token.len += 1;
                return Ok(());
            }
            let prefix = std::str::from_utf8(&token.stack[..token.len])
                .map_err(|_| self.error(ErrorKind::Syntax))?;
            self.resident
                .append(&mut token.heap, prefix, usize::MAX, self.input.offset)?;
        }
        let buffer = [byte];
        self.resident.append(
            &mut token.heap,
            std::str::from_utf8(&buffer).map_err(|_| self.error(ErrorKind::Syntax))?,
            usize::MAX,
            self.input.offset,
        )
    }
    fn digits(&mut self, token: &mut NumberBuf) -> Result<(), ScanError> {
        if !matches!(self.input.peek()?, Some(b'0'..=b'9')) {
            return Err(self.error(ErrorKind::Syntax));
        }
        while matches!(self.input.peek()?, Some(b'0'..=b'9')) {
            let chunk = self.input.chunk();
            let count = chunk
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            if token.heap.is_empty() && token.len + count <= token.stack.len() {
                token.stack[token.len..token.len + count].copy_from_slice(&chunk[..count]);
                token.len += count;
                self.input.advance(count);
            } else {
                for _ in 0..count {
                    self.number_byte(token)?;
                }
            }
        }
        Ok(())
    }
    fn number(&mut self) -> Result<Number, ScanError> {
        let mut token = NumberBuf {
            stack: [0; 64],
            len: 0,
            heap: String::new(),
        };
        if self.input.peek()? == Some(b'-') {
            self.number_byte(&mut token)?;
        }
        match self.input.peek()? {
            Some(b'0') => self.number_byte(&mut token)?,
            Some(b'1'..=b'9') => self.digits(&mut token)?,
            _ => return Err(self.error(ErrorKind::Syntax)),
        }
        if self.input.peek()? == Some(b'.') {
            self.number_byte(&mut token)?;
            self.digits(&mut token)?;
        }
        if matches!(self.input.peek()?, Some(b'e' | b'E')) {
            self.number_byte(&mut token)?;
            if matches!(self.input.peek()?, Some(b'+' | b'-')) {
                self.number_byte(&mut token)?;
            }
            self.digits(&mut token)?;
        }
        let text = if token.heap.is_empty() {
            std::str::from_utf8(&token.stack[..token.len])
                .map_err(|_| self.error(ErrorKind::Syntax))?
        } else {
            token.heap.as_str()
        };
        let result = serde_json::from_str(text).map_err(|_| self.error(ErrorKind::Syntax));
        if token.heap.capacity() > 0 {
            self.resident.release(token.heap.capacity());
        }
        result
    }
}
