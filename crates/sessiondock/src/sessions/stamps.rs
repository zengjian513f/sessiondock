//! Native file stamping, path boundary checks, UID hashing, and Claude pin helpers.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use sha1::{Digest, Sha1};

use super::SessionError;
use super::index::{self, CandidateRef};
use crate::metadata::MetadataSnapshot;

/// `dev/ino/ctime` identity plus size and mtime of one native file: the unit
/// views invalidate on (the index keys its summaries by `dev/ino/size/mtime`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FileStamp {
    pub size: u64,
    pub modified: u128,
    pub identity: String,
    pub file_identity: String,
}

impl FileStamp {
    /// The same file version as an index stamp: size, mtime and `dev/ino`
    /// (the index does not record ctime).
    fn matches(&self, stamp: &index::Stamp) -> bool {
        self.size == stamp.size
            && self.modified == stamp.mtime_ns
            && self.file_identity == format!("{}:{}", stamp.dev, stamp.ino)
    }
}

/// One native file to open: its provider, configured root, display path,
/// data file, optional summary sidecar and the stamps it was last seen with.
/// Paths come from the index's directory walk only (`CandidateRef`), never
/// from a request; `Views` restamps before every open.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Candidate {
    pub uid: String,
    pub source: &'static str,
    pub root: PathBuf,
    pub path: PathBuf,
    pub data: PathBuf,
    pub summary: Option<PathBuf>,
    pub stamps: Vec<FileStamp>,
}

impl Candidate {
    /// Grok's summary is mandatory; chat_history.jsonl may genuinely not exist.
    /// [summary] represents that absence, while [chat, summary] represents a
    /// present chat (including a zero-byte file). Other providers keep [data].
    pub(crate) fn data_stamp(&self) -> Option<&FileStamp> {
        if matches!(self.source, "grok" | "opencode" | "agy" | "kiro")
            && self.summary.is_some()
            && self.stamps.len() == 1
        {
            None
        } else {
            self.stamps.first()
        }
    }

    pub(crate) fn summary_stamp(&self) -> Option<&FileStamp> {
        self.summary.as_ref().and_then(|_| self.stamps.last())
    }

    /// The index entry as an openable candidate. Stamps are left empty on
    /// purpose: `Views` re-`stat`s and treats any difference from its cached
    /// parse as an append or rewrite of that one file.
    pub(super) fn of(entry: &CandidateRef) -> Self {
        Self {
            uid: entry.uid.clone(),
            source: entry.source,
            root: entry.root.clone(),
            path: entry.path.clone(),
            data: entry.data.clone(),
            summary: entry.summary_path.clone(),
            stamps: Vec::new(),
        }
    }

    /// Whether a parse made from this (restamped) candidate describes exactly
    /// the file version the index published for `entry`.
    pub(super) fn is_version_of(&self, entry: &CandidateRef) -> bool {
        self.path == entry.path
            && match (self.data_stamp(), entry.stamp) {
                (Some(stamp), Some(index)) => stamp.matches(&index),
                (None, None) => true,
                _ => false,
            }
            && match (self.summary_stamp(), entry.summary_stamp) {
                (Some(stamp), Some(index)) => stamp.matches(&index),
                (None, None) => true,
                _ => false,
            }
    }
}

pub(crate) fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha1::digest(bytes))
}

pub(crate) fn path_text(path: &Path) -> std::borrow::Cow<'_, str> {
    let text = path.to_string_lossy();
    #[cfg(windows)]
    let text: std::borrow::Cow<'_, str> = {
        // `str(Path.resolve())` uses an ordinary drive/UNC spelling,
        // while Rust canonicalize returns the Win32 verbatim `\\?\` form.
        // UIDs are a hash of that spelling and must stay identical whether
        // the caller passes a configured path or its canonicalized equivalent.
        let spelled = if let Some(rest) = text.strip_prefix("\\\\?\\UNC\\") {
            format!("\\\\{rest}").replace('/', "\\")
        } else if let Some(rest) = text.strip_prefix("\\\\?\\") {
            rest.replace('/', "\\")
        } else {
            text.replace('/', "\\")
        };
        spelled.into()
    };
    text
}

pub(crate) fn uid_for(source: &str, path: &Path) -> String {
    format!("{source}:{}", &hash(path_text(path).as_bytes())[..16])
}

pub(super) fn timestamp(nanos: u128) -> String {
    chrono::DateTime::from_timestamp(
        (nanos / 1_000_000_000) as i64,
        (nanos % 1_000_000_000) as u32,
    )
    .unwrap_or_default()
    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub(crate) fn stamp(path: &Path) -> Result<FileStamp, SessionError> {
    #[cfg(windows)]
    {
        let file = fs::File::open(path)
            .map_err(|_| SessionError::new(503, "已配置的会话文件暂时不可读取"))?;
        file_stamp(&file)
    }
    #[cfg(not(windows))]
    {
        let metadata = fs::metadata(path)
            .map_err(|_| SessionError::new(503, "已配置的会话文件暂时不可读取"))?;
        if !metadata.is_file() {
            return Err(SessionError::new(403, "会话输入必须是普通文件"));
        }
        Ok(metadata_stamp(&metadata))
    }
}

pub(super) fn file_stamp(file: &fs::File) -> Result<FileStamp, SessionError> {
    #[cfg(windows)]
    let metadata = cap_std::fs::Metadata::from_file(file)
        .map_err(|_| SessionError::new(503, "已配置的会话文件暂时不可读取"))?;
    #[cfg(not(windows))]
    let metadata = file
        .metadata()
        .map_err(|_| SessionError::new(503, "已配置的会话文件暂时不可读取"))?;
    if !metadata.is_file() {
        return Err(SessionError::new(403, "会话输入必须是普通文件"));
    }
    Ok(metadata_stamp(&metadata))
}

#[cfg(not(windows))]
fn metadata_stamp(metadata: &fs::Metadata) -> FileStamp {
    let modified = metadata
        .modified()
        .unwrap_or(UNIX_EPOCH)
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let identity = {
        use std::os::unix::fs::MetadataExt;
        format!(
            "{}:{}:{}:{}",
            metadata.dev(),
            metadata.ino(),
            metadata.ctime(),
            metadata.ctime_nsec()
        )
    };
    let file_identity = {
        use std::os::unix::fs::MetadataExt;
        format!("{}:{}", metadata.dev(), metadata.ino())
    };
    FileStamp {
        size: metadata.len(),
        modified,
        identity,
        file_identity,
    }
}

#[cfg(windows)]
fn metadata_stamp(metadata: &cap_std::fs::Metadata) -> FileStamp {
    use cap_fs_ext::MetadataExt;
    let modified = metadata
        .modified()
        .ok()
        .map(cap_std::time::SystemTime::into_std)
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_nanos());
    let file_identity = format!("{}:{}", metadata.dev(), metadata.ino());
    FileStamp {
        size: metadata.len(),
        modified,
        identity: file_identity.clone(),
        file_identity,
    }
}

pub(crate) fn trusted_path(root: &Path, path: &Path) -> Result<(), SessionError> {
    if !path.starts_with(root) {
        return Err(SessionError::new(403, "会话输入路径越过已配置的数据源边界"));
    }
    Ok(())
}

fn stamp_data_file(
    source: &str,
    root: &Path,
    path: &Path,
    data: &Path,
) -> Result<Option<FileStamp>, SessionError> {
    if matches!(source, "grok" | "opencode" | "agy" | "kiro") {
        trusted_path(root, path)?;
        let Ok(metadata) = fs::metadata(data) else {
            return Ok(None);
        };
        if !metadata.is_file() {
            return Ok(None);
        }
        trusted_path(root, data)?;
        #[cfg(not(windows))]
        {
            Ok(Some(metadata_stamp(&metadata)))
        }
        #[cfg(windows)]
        {
            stamp(data).map(Some)
        }
    } else {
        trusted_path(root, data)?;
        stamp(data).map(Some)
    }
}

fn check_regular_file(path: &Path) -> Result<(), SessionError> {
    #[cfg(windows)]
    {
        stamp(path).map(|_| ())
    }
    #[cfg(not(windows))]
    {
        let metadata = fs::metadata(path)
            .map_err(|_| SessionError::new(503, "已配置的会话文件暂时不可读取"))?;
        if !metadata.is_file() {
            return Err(SessionError::new(403, "会话输入必须是普通文件"));
        }
        Ok(())
    }
}

fn stamp_candidate_files(
    source: &str,
    root: &Path,
    path: &Path,
    data: &Path,
    summary: Option<&Path>,
) -> Result<(Option<FileStamp>, Option<FileStamp>), SessionError> {
    let data_stamp = stamp_data_file(source, root, path, data)?;
    let summary_stamp = match summary {
        Some(summary) => {
            trusted_path(root, summary)?;
            Some(stamp(summary)?)
        }
        None => None,
    };
    Ok((data_stamp, summary_stamp))
}

pub(crate) fn restamp(candidate: &Candidate) -> Result<Candidate, SessionError> {
    let mut next = candidate.clone();
    next.stamps.clear();
    let (data_stamp, summary_stamp) = stamp_candidate_files(
        candidate.source,
        &candidate.root,
        &candidate.path,
        &candidate.data,
        candidate.summary.as_deref(),
    )?;
    next.stamps.extend(data_stamp);
    next.stamps.extend(summary_stamp);
    Ok(next)
}

pub(super) fn search_data_stamp(entry: &CandidateRef) -> Result<Option<FileStamp>, SessionError> {
    let data_stamp = stamp_data_file(entry.source, &entry.root, &entry.path, &entry.data)?;
    if let Some(summary) = entry.summary_path.as_deref() {
        trusted_path(&entry.root, summary)?;
        check_regular_file(summary)?;
    }
    Ok(data_stamp)
}

pub(super) fn claude_subagent_id<'a>(source: &str, data: &'a Path) -> Option<&'a str> {
    (source == "claude"
        && data
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "subagents"))
    .then(|| {
        data.file_stem()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("agent-"))
            .filter(|agent| !agent.is_empty())
    })
    .flatten()
}

pub(super) fn claude_agent_of(candidate: &Candidate) -> String {
    claude_subagent_id(candidate.source, &candidate.data)
        .unwrap_or("")
        .to_owned()
}

/// The persisted display pin that applies to this physical entry: Claude main
/// sessions only. Anything else parses exactly as before.
pub(super) fn pin_for(
    metadata: Option<&Arc<MetadataSnapshot>>,
    candidate: &Candidate,
    uid: &str,
) -> Option<crate::metadata::TimelinePin> {
    if candidate.source != "claude" || !claude_agent_of(candidate).is_empty() {
        return None;
    }
    metadata?.timeline(uid).cloned()
}
