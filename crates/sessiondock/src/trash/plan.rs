//! Deletion planning from one published list snapshot.
//!
//! Every path comes from the published session rows (which the lazy index
//! derived from its own directory walk), never from the request. The fork
//! dependencies are captured from the same rows and recycle-bin manifests.

use std::{fs, io, path::PathBuf};

use serde_json::Value;

use super::{
    TrashError,
    manifest::{FileRole, Stamp},
};
use crate::sessions::{SessionRoots, grok_unified};

fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field].as_str().unwrap_or("")
}

#[derive(Clone, Copy)]
pub(super) enum OptionalFile {
    DroidSettings,
    SubagentMeta,
    SessionExtra,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedFile {
    pub origin: PathBuf,
    pub role: FileRole,
    pub stamp: Stamp,
}

/// Everything a delete needs, captured from one row before any rename.
#[derive(Clone, Debug)]
pub struct Plan {
    pub uid: String,
    pub source: String,
    pub sid: String,
    pub title: String,
    pub cwd: String,
    pub created: String,
    pub updated: String,
    pub origin: PathBuf,
    pub root: PathBuf,
    pub files: Vec<PlannedFile>,
    pub sessions: Vec<Value>,
}

impl Plan {
    pub(super) fn check_projection(
        roots: &SessionRoots,
        path: &std::path::Path,
    ) -> Result<(), TrashError> {
        if crate::transfer::grok_projection_path(roots, path) {
            return Err(TrashError::new(
                409,
                "grok_unified_read_only",
                crate::transfer::GROK_PROJECTION_READ_ONLY,
            ));
        }
        Ok(())
    }

    fn push_file(
        files: &mut Vec<PlannedFile>,
        origin: PathBuf,
        role: FileRole,
    ) -> Result<(), TrashError> {
        let stamp = Stamp::capture_role(&origin, role)?;
        files.push(PlannedFile {
            origin,
            role,
            stamp,
        });
        Ok(())
    }

    pub(super) fn push_if_exists(
        files: &mut Vec<PlannedFile>,
        origin: PathBuf,
        role: FileRole,
        kind: OptionalFile,
    ) -> Result<(), TrashError> {
        match fs::symlink_metadata(&origin) {
            Ok(_) => Self::push_file(files, origin, role),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(match kind {
                OptionalFile::DroidSettings => {
                    TrashError::new(503, "stat_failed", "Droid 会话设置暂时不可检查")
                }
                OptionalFile::SubagentMeta => {
                    TrashError::new(503, "stat_failed", "子代理元数据暂时不可检查")
                }
                OptionalFile::SessionExtra => {
                    TrashError::new(503, "stat_failed", "会话附属文件暂时无法检查")
                }
            }),
        }
    }

    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|file| file.stamp.size).sum()
    }

    /// Derive the file set from the published inventory row.
    pub fn derive(row: &Value, roots: &SessionRoots) -> Result<Self, TrashError> {
        let uid = text(row, "uid").to_owned();
        let source = text(row, "source").to_owned();
        if source == "agy" {
            return Err(TrashError::new(
                409,
                "agy_delete_unsupported",
                "Agy 使用原生 CLI 永久删除，不支持文件回收站或整树删除；请使用删除当前会话",
            ));
        }
        if source == "kiro" {
            return Err(TrashError::new(
                409,
                "kiro_native_delete_required",
                "Kiro 使用官方会话删除接口，不支持文件回收站或整树删除",
            ));
        }
        let sid = text(row, "sid");
        let mut origin = PathBuf::from(text(row, "path"));
        if origin.as_os_str().is_empty() {
            return Err(TrashError::new(
                409,
                "path_missing",
                "索引行没有记录原生路径",
            ));
        }
        let no_root =
            || TrashError::new(409, "root_unconfigured", "该会话来源没有配置的数据源目录");
        let root = if source == "grok" && row["grok_unified"] == true {
            let home = roots.grok_home().ok_or_else(no_root)?;
            let projection = roots.grok_unified.as_ref().ok_or_else(no_root)?;
            let expected = projection.join("sessions").join(sid);
            // Match the index's published spelling (Windows canonical paths
            // carry a verbatim prefix that the inventory omits).
            if text(row, "path") != crate::sessions::path_text(&expected) {
                return Err(TrashError::new(
                    409,
                    "changed_since_inventory",
                    "Grok Unified 会话投影与索引不一致",
                ));
            }
            origin = grok_unified::native_session_for_trash(home, sid).map_err(|error| {
                TrashError::new(
                    409,
                    "changed_since_inventory",
                    format!("无法核对 Grok Unified 原生会话：{error}"),
                )
            })?;
            Self::check_projection(roots, &origin)?;
            origin.parent().expect("Grok sessions root").to_path_buf()
        } else {
            if source == "grok" {
                Self::check_projection(roots, &origin)?;
            }
            match source.as_str() {
                "claude" => roots.claude.as_ref(),
                "codex" => roots.codex.as_ref(),
                "grok" => roots.grok.as_ref(),
                "codebuddy" => roots.codebuddy.as_ref(),
                "droid" => roots.droid.as_ref(),
                "omp" => roots.omp.as_ref(),
                _ => None,
            }
            .ok_or_else(no_root)?
            .clone()
        };
        let mut files = Vec::new();
        match source.as_str() {
            "droid" => {
                Self::push_file(&mut files, origin.clone(), FileRole::Data)?;
                Self::push_if_exists(
                    &mut files,
                    origin.with_extension("settings.json"),
                    FileRole::AgentMeta,
                    OptionalFile::DroidSettings,
                )?;
                if super::file_name_is_valid(sid)
                    && let Some(home) = root.parent()
                {
                    Self::push_if_exists(
                        &mut files,
                        home.join("snapshots/manifests")
                            .join(format!("{sid}.snapshots.json")),
                        FileRole::AgentMeta,
                        OptionalFile::SessionExtra,
                    )?;
                }
            }
            "claude" | "codex" | "omp" | "codebuddy" => {
                Self::push_file(&mut files, origin.clone(), FileRole::Data)?;
                for item in row["agent_items"].as_array().into_iter().flatten() {
                    let path = PathBuf::from(text(item, "path"));
                    if path.as_os_str().is_empty() {
                        return Err(TrashError::new(
                            409,
                            "path_missing",
                            "子代理索引项没有记录原生路径",
                        ));
                    }
                    Self::push_file(&mut files, path.clone(), FileRole::Agent)?;
                    if source == "claude" {
                        // Same rule as the inventory: an `agent-<id>.meta.json`
                        // sidecar next to the transcript belongs to it.
                        Self::push_if_exists(
                            &mut files,
                            path.with_extension("meta.json"),
                            FileRole::AgentMeta,
                            OptionalFile::SubagentMeta,
                        )?;
                    }
                }
            }
            "grok" => {
                // The whole session directory moves
                // (events/updates/prompt_context/... included), not only the
                // two files the index reads.
                Self::push_file(&mut files, origin.clone(), FileRole::Directory)?;
            }
            _ => return Err(TrashError::new(409, "unknown_source", "未知的会话来源")),
        }
        Ok(Self {
            uid,
            sid: sid.to_owned(),
            title: text(row, "title").to_owned(),
            cwd: text(row, "cwd").to_owned(),
            created: text(row, "created").to_owned(),
            updated: text(row, "updated").to_owned(),
            origin,
            root,
            source,
            files,
            sessions: Vec::new(),
        })
    }
}
