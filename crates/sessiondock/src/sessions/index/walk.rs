//! Read-only directory discovery under configured native/mirror session roots.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use cap_fs_ext::DirExt;
use cap_std::ambient_authority;
use cap_std::fs::{Dir, Metadata};

use super::super::{SessionError, SessionRoots, uid_for};
use super::{Cached, CandidateRef, Stamp};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CacheKey {
    pub(super) stamp: Option<Stamp>,
    pub(super) summary_stamp: Option<Stamp>,
    pub(super) events_stamp: Option<Stamp>,
}

/// A candidate as discovered by the walk, before any file content is read.
#[derive(Clone, Debug)]
pub(super) struct Discovered {
    pub(super) source: &'static str,
    pub(super) root: PathBuf,
    pub(super) path: PathBuf,
    pub(super) data: PathBuf,
    pub(super) summary_path: Option<PathBuf>,
    pub(super) stamp: Option<Stamp>,
    pub(super) summary_stamp: Option<Stamp>,
    pub(super) events_stamp: Option<Stamp>,
    pub(super) agent_id: Option<String>,
}

impl Discovered {
    pub(super) fn jsonl(source: &'static str, root: &Path, path: PathBuf, stamp: Stamp) -> Self {
        Self {
            source,
            root: root.to_path_buf(),
            data: path.clone(),
            path,
            summary_path: None,
            stamp: Some(stamp),
            summary_stamp: None,
            events_stamp: None,
            agent_id: None,
        }
    }

    pub(super) fn mirror(
        source: &'static str,
        root: &Path,
        path: PathBuf,
        stamp: Option<Stamp>,
        summary_stamp: Stamp,
    ) -> Self {
        Self {
            source,
            root: root.to_path_buf(),
            summary_path: Some(path.join(super::super::opencode::SUMMARY_FILE)),
            data: path.join(super::super::opencode::MESSAGES_FILE),
            path,
            stamp,
            summary_stamp: Some(summary_stamp),
            events_stamp: None,
            agent_id: None,
        }
    }

    pub(super) fn key(&self) -> CacheKey {
        CacheKey {
            stamp: self.stamp,
            summary_stamp: self.summary_stamp,
            events_stamp: self.events_stamp,
        }
    }

    pub(super) fn entry(&self, cached: &Cached) -> Option<CandidateRef> {
        let uid = if self.source == "kiro" {
            cached.kiro_identity.as_ref()?.0.clone()
        } else {
            uid_for(self.source, &self.path)
        };
        Some(CandidateRef {
            uid,
            source: self.source,
            root: self.root.clone(),
            path: self.path.clone(),
            data: self.data.clone(),
            summary_path: self.summary_path.clone(),
            stamp: cached.key.stamp,
            summary_stamp: cached.key.summary_stamp,
            agent_id: cached
                .summary
                .agent
                .as_ref()
                .map(|agent| agent.id.clone())
                .or_else(|| self.agent_id.clone()),
            owner: None,
            owner_error: None,
            summary: cached.summary.clone(),
        })
    }

    pub(super) fn cached_entry(&self, cached: &mut Cached) -> Option<Arc<CandidateRef>> {
        let agent_id = cached
            .summary
            .agent
            .as_ref()
            .map(|agent| agent.id.as_str())
            .or(self.agent_id.as_deref());
        if let Some(existing) = &cached.entry {
            let same_uid = if self.source == "kiro" {
                cached
                    .kiro_identity
                    .as_ref()
                    .is_some_and(|identity| identity.0 == existing.uid)
            } else {
                true
            };
            if same_uid
                && existing.source == self.source
                && existing.root == self.root
                && existing.path == self.path
                && existing.data == self.data
                && existing.summary_path == self.summary_path
                && existing.stamp == cached.key.stamp
                && existing.summary_stamp == cached.key.summary_stamp
                && existing.agent_id.as_deref() == agent_id
                && existing.owner.is_none()
                && existing.owner_error.is_none()
                && Arc::ptr_eq(&existing.summary, &cached.summary)
            {
                return Some(Arc::clone(existing));
            }
        }
        let built = self.entry(cached).map(Arc::new);
        cached.entry = built.clone();
        built
    }
}

#[derive(Clone, Copy)]
pub(super) enum FileFilter {
    None,
    Jsonl,
    OmpJsonl,
    ClaudeSubagents,
    CodebuddySubagents,
    OmpSubagents,
}

impl FileFilter {
    fn matches(self, name: &str) -> bool {
        match self {
            Self::None => false,
            Self::Jsonl => name.ends_with(".jsonl"),
            Self::OmpJsonl => !name.starts_with('.') && name.ends_with(".jsonl"),
            Self::ClaudeSubagents => {
                (name.starts_with("agent-") && name.ends_with(".jsonl"))
                    || name.ends_with(".meta.json")
            }
            Self::CodebuddySubagents => name.starts_with("agent-") && name.ends_with(".jsonl"),
            Self::OmpSubagents => {
                !name.starts_with('.') && name != "changes.jsonl" && name.ends_with(".jsonl")
            }
        }
    }
}

pub(super) struct DirListing {
    pub(super) files: Vec<(String, Stamp)>,
    pub(super) subdirs: Vec<(String, bool)>,
    pub(super) file_alias: bool,
    pub(super) dir_symlink: bool,
}

// Codex home scratch data can contain recovery copies with live rollout IDs.
pub(super) fn codex_history_subdir(at_root: bool, name: &str) -> bool {
    !at_root || name != "tmp"
}

fn utf8_name(entry: &cap_std::fs::DirEntry) -> Option<String> {
    entry.file_name().to_str().map(str::to_owned)
}

// Windows volume/file identities require metadata obtained from an open handle.
// Unix stat already carries the identity and avoids opening every discovery entry.
pub(super) fn file_metadata(path: &Path) -> std::io::Result<Metadata> {
    #[cfg(windows)]
    {
        let metadata = std::fs::metadata(path)?;
        if !metadata.is_file() {
            return Err(std::io::Error::other("expected a regular history file"));
        }
        Metadata::from_file(&std::fs::File::open(path)?)
    }
    #[cfg(not(windows))]
    {
        std::fs::metadata(path).map(Metadata::from_just_metadata)
    }
}

fn regular_file_metadata(dir: &Dir, path: &Path, name: &str) -> std::io::Result<Metadata> {
    #[cfg(windows)]
    {
        let _ = dir;
        file_metadata(&path.join(name))
    }
    #[cfg(not(windows))]
    {
        // `dir.metadata` issues `fstatat` against the open directory fd with no full-path join.
        dir.metadata(name)
            .or_else(|_| file_metadata(&path.join(name)))
    }
}

/// Single-pass directory listing returning matching files with their stamps and
/// subdirectories (with symlink flags), avoiding duplicate `getdents64` scans
/// and skipping `stat` on entries that cannot match `file_filter`.
pub(super) fn list_dir(
    dir: &Dir,
    path: &Path,
    file_filter: FileFilter,
    want_subdirs: bool,
    follow_dir_symlinks: bool,
) -> std::io::Result<DirListing> {
    let entries = dir.entries()?;
    let mut files = Vec::new();
    let mut subdirs = Vec::new();
    let mut file_alias = false;
    let mut dir_symlink = false;
    for entry in entries {
        let Ok(entry) = entry else {
            file_alias = true;
            dir_symlink = true;
            continue;
        };
        let Ok(kind) = entry.file_type() else {
            file_alias = true;
            dir_symlink = true;
            continue;
        };
        let Some(name) = utf8_name(&entry) else {
            continue;
        };
        if kind.is_dir() {
            if want_subdirs {
                subdirs.push((name, false));
            }
            continue;
        }
        if kind.is_file() {
            if !file_filter.matches(&name) {
                continue;
            }
            let Ok(meta) = regular_file_metadata(dir, path, &name) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            #[cfg(unix)]
            if !file_alias {
                use cap_fs_ext::MetadataExt;
                if meta.nlink() > 1 {
                    file_alias = true;
                }
            }
            files.push((name, Stamp::of(&meta)));
            continue;
        }
        if kind.is_symlink() {
            let file_match = file_filter.matches(&name);
            if file_match {
                file_alias = true;
            }
            if want_subdirs && follow_dir_symlinks {
                dir_symlink = true;
            }
            if !file_match && !(want_subdirs && follow_dir_symlinks) {
                continue;
            }
            let full = path.join(&name);
            let Ok(std_meta) = std::fs::metadata(&full) else {
                continue;
            };
            if std_meta.is_dir() && want_subdirs && follow_dir_symlinks {
                subdirs.push((name, true));
            } else if std_meta.is_file() && file_match {
                #[cfg(windows)]
                let Ok(meta) = file_metadata(&full) else {
                    continue;
                };
                #[cfg(not(windows))]
                let meta = Metadata::from_just_metadata(std_meta);
                files.push((name, Stamp::of(&meta)));
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    subdirs.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(DirListing {
        files,
        subdirs,
        file_alias,
        dir_symlink,
    })
}

pub(super) fn collect_jsonl_files(
    source: &'static str,
    root: &Path,
    dir_path: &Path,
    listed: Vec<(String, Stamp)>,
    out: &mut Vec<Discovered>,
) {
    for (name, stamp) in listed {
        if name.ends_with(".jsonl") && stamp.size > 0 {
            out.push(Discovered::jsonl(source, root, dir_path.join(name), stamp));
        }
    }
}

pub(super) fn collect_subagents(
    source: &'static str,
    root: &Path,
    dir_path: &Path,
    listed: &[(String, Stamp)],
    out: &mut Vec<Discovered>,
) {
    let sidecars: HashMap<&str, Stamp> = listed
        .iter()
        .filter(|(name, _)| source == "claude" && name.ends_with(".meta.json"))
        .map(|(name, stamp)| (name.as_str(), *stamp))
        .collect();
    for (name, stamp) in listed {
        let Some(stem) = name.strip_suffix(".jsonl") else {
            continue;
        };
        let Some(id) = stem.strip_prefix("agent-") else {
            continue;
        };
        if stamp.size == 0 {
            continue;
        }
        let sidecar = format!("{stem}.meta.json");
        let summary_stamp = sidecars.get(sidecar.as_str()).copied();
        let path = dir_path.join(name);
        out.push(Discovered {
            source,
            root: root.to_path_buf(),
            data: path.clone(),
            path,
            summary_path: summary_stamp.map(|_| dir_path.join(&sidecar)),
            stamp: Some(*stamp),
            summary_stamp,
            events_stamp: None,
            agent_id: Some(id.to_owned()),
        });
    }
}

pub(super) fn collect_omp_subagents(
    root: &Path,
    dir_path: &Path,
    listed: &[(String, Stamp)],
    out: &mut Vec<Discovered>,
) {
    for (name, stamp) in listed {
        if name.starts_with('.') || name == "changes.jsonl" || stamp.size == 0 {
            continue;
        }
        let Some(stem) = name.strip_suffix(".jsonl") else {
            continue;
        };
        if stem.is_empty() {
            continue;
        }
        let path = dir_path.join(name);
        out.push(Discovered {
            source: "omp",
            root: root.to_path_buf(),
            data: path.clone(),
            path,
            summary_path: None,
            stamp: Some(*stamp),
            summary_stamp: None,
            events_stamp: None,
            agent_id: Some(stem.to_owned()),
        });
    }
}

pub(super) fn discover_walk(roots: &SessionRoots) -> Result<Vec<Discovered>, SessionError> {
    let mut found = Vec::new();
    for (source, configured) in roots.discovery_roots() {
        let Some(root) = configured else { continue };
        let dir = match Dir::open_ambient_dir(root, ambient_authority()) {
            Ok(dir) => dir,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                return Err(SessionError::new(
                    503,
                    format!("{source} 数据源目录暂时不可枚举"),
                ));
            }
        };
        let mut walk = Walk {
            root,
            found: &mut found,
        };
        match source {
            "claude" | "codebuddy" => walk.project_sessions(&dir, source)?,
            "droid" => walk.droid(&dir)?,
            "omp" => walk.omp(&dir)?,
            "codex" => walk.codex(&dir, PathBuf::new(), true)?,
            "opencode" | "agy" => walk.database_mirror(&dir, source)?,
            "kiro" => walk.database_mirror(&dir, "kiro")?,
            _ => walk.grok(&dir, source)?,
        }
    }
    Ok(found)
}

fn root_enum_error(source: &str) -> SessionError {
    SessionError::new(503, format!("{source} 数据源目录暂时不可枚举"))
}

struct Walk<'a> {
    root: &'a Path,
    found: &'a mut Vec<Discovered>,
}

impl Walk<'_> {
    /// `<root>/<project>/<sid>.jsonl` and `<root>/<project>/<sid>/subagents/agent-*.jsonl`.
    fn project_sessions(&mut self, root: &Dir, source: &'static str) -> Result<(), SessionError> {
        let root_listing = list_dir(root, self.root, FileFilter::None, true, true)
            .map_err(|_| root_enum_error(source))?;
        let subagent_filter = if source == "claude" {
            FileFilter::ClaudeSubagents
        } else {
            FileFilter::CodebuddySubagents
        };
        for (project, _) in root_listing.subdirs {
            let project_path = self.root.join(&project);
            let Ok(project_dir) = Dir::open_ambient_dir(&project_path, ambient_authority()) else {
                continue;
            };
            let Ok(listing) = list_dir(&project_dir, &project_path, FileFilter::Jsonl, true, true)
            else {
                continue;
            };
            collect_jsonl_files(source, self.root, &project_path, listing.files, self.found);
            for (session, _) in listing.subdirs {
                let agents_path = project_path.join(&session).join("subagents");
                let Ok(agents_dir) = Dir::open_ambient_dir(&agents_path, ambient_authority())
                else {
                    continue;
                };
                let Ok(sub_listing) =
                    list_dir(&agents_dir, &agents_path, subagent_filter, false, false)
                else {
                    continue;
                };
                collect_subagents(
                    source,
                    self.root,
                    &agents_path,
                    &sub_listing.files,
                    self.found,
                );
            }
        }
        Ok(())
    }

    fn droid(&mut self, root: &Dir) -> Result<(), SessionError> {
        let root_listing = list_dir(root, self.root, FileFilter::Jsonl, true, true)
            .map_err(|_| root_enum_error("droid"))?;
        collect_jsonl_files(
            "droid",
            self.root,
            self.root,
            root_listing.files,
            self.found,
        );
        for (project, _) in root_listing.subdirs {
            let project_path = self.root.join(&project);
            let Ok(project_dir) = Dir::open_ambient_dir(&project_path, ambient_authority()) else {
                continue;
            };
            let Ok(listing) =
                list_dir(&project_dir, &project_path, FileFilter::Jsonl, false, false)
            else {
                continue;
            };
            collect_jsonl_files("droid", self.root, &project_path, listing.files, self.found);
        }
        Ok(())
    }

    /// `<root>/<encoded-cwd>/<ts>_<sid>.jsonl` and `<root>/<encoded-cwd>/<ts>_<sid>/<agent>.jsonl`.
    fn omp(&mut self, root: &Dir) -> Result<(), SessionError> {
        let root_listing = list_dir(root, self.root, FileFilter::None, true, true)
            .map_err(|_| root_enum_error("omp"))?;
        for (project, _) in root_listing.subdirs {
            let project_path = self.root.join(&project);
            let Ok(project_dir) = Dir::open_ambient_dir(&project_path, ambient_authority()) else {
                continue;
            };
            let Ok(listing) = list_dir(
                &project_dir,
                &project_path,
                FileFilter::OmpJsonl,
                true,
                true,
            ) else {
                continue;
            };
            collect_jsonl_files("omp", self.root, &project_path, listing.files, self.found);
            for (session, _) in listing.subdirs {
                let session_path = project_path.join(&session);
                let Ok(session_dir) = Dir::open_ambient_dir(&session_path, ambient_authority())
                else {
                    continue;
                };
                let Ok(sub_listing) = list_dir(
                    &session_dir,
                    &session_path,
                    FileFilter::OmpSubagents,
                    false,
                    false,
                ) else {
                    continue;
                };
                collect_omp_subagents(self.root, &session_path, &sub_listing.files, self.found);
            }
        }
        Ok(())
    }

    /// History JSONL under the root, excluding its scratch directory.
    fn codex(&mut self, dir: &Dir, relative: PathBuf, is_root: bool) -> Result<(), SessionError> {
        let path = self.root.join(&relative);
        let listing = match list_dir(dir, &path, FileFilter::Jsonl, true, false) {
            Ok(listing) => listing,
            Err(_) if is_root => return Err(root_enum_error("codex")),
            Err(_) => return Ok(()),
        };
        collect_jsonl_files("codex", self.root, &path, listing.files, self.found);
        for (child, _) in listing.subdirs {
            if !codex_history_subdir(relative.as_os_str().is_empty(), &child) {
                continue;
            }
            let Ok(child_dir) = dir.open_dir_nofollow(&child) else {
                continue;
            };
            self.codex(&child_dir, relative.join(&child), false)?;
        }
        Ok(())
    }

    /// `<root>/<cwd>/<session>/summary.json` (+ optional `chat_history.jsonl`).
    fn grok(&mut self, root: &Dir, source: &str) -> Result<(), SessionError> {
        let root_listing = list_dir(root, self.root, FileFilter::None, true, false)
            .map_err(|_| root_enum_error(source))?;
        for (project, _) in root_listing.subdirs {
            let Ok(project_dir) = root.open_dir_nofollow(&project) else {
                continue;
            };
            let project_path = self.root.join(&project);
            let Ok(project_listing) =
                list_dir(&project_dir, &project_path, FileFilter::None, true, false)
            else {
                continue;
            };
            for (session, _) in project_listing.subdirs {
                let path = project_path.join(&session);
                if !std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_dir()) {
                    continue;
                }
                if let Some(found) = discover_grok_dir(self.root, path) {
                    self.found.push(found);
                }
            }
        }
        Ok(())
    }

    /// `<mirror>/<project>/<session>/` with `summary.json` and an optional
    /// `messages.jsonl` (`sessions::opencode`). A session whose summary is
    /// not there yet is not listed; a missing message file is an empty history.
    fn database_mirror(&mut self, root: &Dir, source: &'static str) -> Result<(), SessionError> {
        let root_listing = list_dir(root, self.root, FileFilter::None, true, false)
            .map_err(|_| root_enum_error(source))?;
        for (project, _) in root_listing.subdirs {
            let Ok(project_dir) = root.open_dir_nofollow(&project) else {
                continue;
            };
            let project_path = self.root.join(&project);
            let Ok(project_listing) =
                list_dir(&project_dir, &project_path, FileFilter::None, true, true)
            else {
                continue;
            };
            for (session, _) in project_listing.subdirs {
                let path = project_path.join(&session);
                if !self.try_mirror_entry(path.clone(), source) {
                    continue;
                }
                if source == "kiro" {
                    let agents_path = path.join("agents");
                    if let Ok(agents) = Dir::open_ambient_dir(&agents_path, ambient_authority())
                        && let Ok(agents_listing) =
                            list_dir(&agents, &agents_path, FileFilter::None, true, true)
                    {
                        for (agent, _) in agents_listing.subdirs {
                            self.try_mirror_entry(agents_path.join(agent), source);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn try_mirror_entry(&mut self, path: PathBuf, source: &'static str) -> bool {
        let Ok(summary) = file_metadata(&path.join(super::super::opencode::SUMMARY_FILE)) else {
            return false;
        };
        if !summary.is_file() {
            return false;
        }
        let stamp = file_metadata(&path.join(super::super::opencode::MESSAGES_FILE))
            .ok()
            .filter(|meta| meta.is_file())
            .map(|meta| Stamp::of(&meta));
        self.found.push(Discovered::mirror(
            source,
            self.root,
            path,
            stamp,
            Stamp::of(&summary),
        ));
        true
    }
}

pub(super) fn discover_grok_dir(root: &Path, path: PathBuf) -> Option<Discovered> {
    let summary_file = path.join("summary.json");
    let summary = file_metadata(&summary_file)
        .ok()
        .filter(|meta| meta.is_file())?;
    // Only a genuinely absent, inaccessible, or non-file chat is an empty history.
    let chat_file = path.join("chat_history.jsonl");
    let chat = file_metadata(&chat_file)
        .ok()
        .filter(|meta| meta.is_file())
        .map(|meta| Stamp::of(&meta));
    let events_stamp = file_metadata(&path.join("events.jsonl"))
        .ok()
        .filter(|meta| meta.is_file())
        .map(|meta| Stamp::of(&meta));
    Some(Discovered {
        source: "grok",
        root: root.to_path_buf(),
        data: chat_file,
        summary_path: Some(summary_file),
        path,
        stamp: chat,
        summary_stamp: Some(Stamp::of(&summary)),
        events_stamp,
        agent_id: None,
    })
}

/// The bytes of every regular
/// file under the Grok session directory, recursively. Symlinked directories
/// are not entered (`rglob` recurses with `follow_symlinks=False`), a
/// symlinked file counts its target's size like `Path.is_file()`; the walk
/// is not otherwise capped. `None` when the directory cannot be opened.
pub(crate) fn directory_size(root: &Path, dir: &Path) -> Option<u64> {
    let relative = dir.strip_prefix(root).ok()?;
    let mut handle = Dir::open_ambient_dir(root, ambient_authority()).ok()?;
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return None;
        };
        handle = handle.open_dir_nofollow(name).ok()?;
    }
    let mut total = 0;
    directory_size_in(&handle, &mut total);
    Some(total)
}

fn directory_size_in(dir: &Dir, total: &mut u64) {
    let Ok(entries) = dir.entries() else {
        return;
    };
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if let Ok(child) = dir.open_dir_nofollow(entry.file_name()) {
                directory_size_in(&child, total);
            }
            continue;
        }
        if !kind.is_file() && !kind.is_symlink() {
            continue;
        }
        // A link counts its target like `Path.is_file()`/`stat()` do, as
        // long as the target stays inside this directory's sandbox.
        let meta = if kind.is_symlink() {
            dir.metadata(entry.file_name())
        } else {
            entry.metadata()
        };
        if let Ok(meta) = meta
            && meta.is_file()
        {
            *total = total.saturating_add(meta.len());
        }
    }
}
