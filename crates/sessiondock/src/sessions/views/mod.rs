//! Per-session views on demand: one opened session is
//! streamed through the existing checked, incremental record path and kept in
//! a bounded LRU; the session list never builds views. Design: docs/read-model.md.
//!
//! The unit of work is ONE candidate file: `parse_candidate` streams it through
//! `RecordCache`/`CheckedNative`/`RawIndex`/provider projection into an
//! immutable [`Parsed`]; [`Views`] composes a [`ViewSnapshot`] from that leaf,
//! its inherited fixed prefixes (Codex `history_base` parents, obtained through
//! the caller's [`Dependencies`] callback — never by joining paths here) and
//! the owner's published list row. Appends extend from the last committed
//! offset (full old-prefix digest verification, reused ASTs); rewrites,
//! truncation, stamp or pin changes rebuild; a file that changes while it is
//! being read keeps its existing per-session retry codes (503/409).

pub(crate) mod body;
mod cache;
mod encoded;
mod parse;
mod select;
mod snapshot;

pub(crate) use body::MessageBody;
pub(crate) use cache::{Dependencies, ViewRequest, Views, search_text};
pub(crate) use parse::claude_rewind_target;
pub(crate) use select::{Selection, head, write_presentation_plan};
pub use snapshot::ViewSnapshot;
pub(crate) use snapshot::{Event, Parsed, Selected, Slot};

// `body.rs` imports these helpers from `super`.
use super::{SessionError, media_projection, pages};
use select::batch_fields_without_presentation;
