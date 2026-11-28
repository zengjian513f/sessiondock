//! Read-through manifest cache. Directory enumeration and stat keep external
//! changes visible without reopening unchanged manifests or immutable rollouts.
use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Version {
    stamp: manifest::Stamp,
    #[cfg(unix)]
    changed: (i64, i64, u32),
}
impl Version {
    fn read(path: &Path) -> Option<Self> {
        let metadata = fs::metadata(path).ok()?;
        Some(Self {
            stamp: manifest::Stamp::from_metadata(&metadata),
            #[cfg(unix)]
            changed: {
                use std::os::unix::fs::MetadataExt;
                (metadata.ctime(), metadata.ctime_nsec(), metadata.mode())
            },
        })
    }
}

pub(crate) type PendingIds = Arc<BTreeSet<(String, String)>>;
struct Pending {
    root: Version,
    files: Vec<(PathBuf, Version)>,
    ids: PendingIds,
}

/// These local filesystems reliably change a directory's identity or times
/// when an entry is replaced. Network filesystems keep ordinary enumeration.
#[cfg(target_os = "linux")]
fn local_directory(root: &Path) -> bool {
    rustix::fs::statfs(root).is_ok_and(|s| {
        matches!(
            s.f_type as u64,
            0xef53 | 0x9123683e | 0x58465342 | 0x01021994 | 0x794c7630
        )
    })
}
#[cfg(not(target_os = "linux"))]
fn local_directory(_: &Path) -> bool {
    false
}

#[derive(Default)]
pub(super) struct Manifests {
    pending: Option<Pending>,
    entries: BTreeMap<String, CachedManifest>,
}
type CachedManifest = (
    Option<Version>,
    Option<Version>,
    Result<Arc<Manifest>, TrashError>,
);
impl Manifests {
    pub fn read(&mut self, id: &str, path: &Path) -> Result<Arc<Manifest>, TrashError> {
        let directory = Version::read(path);
        let manifest = Version::read(&Manifest::path(path));
        if let Some((prior_dir, prior_file, value)) = self.entries.get(id)
            && directory.is_some()
            && manifest.is_some()
            && *prior_dir == directory
            && *prior_file == manifest
        {
            return value.clone();
        }
        // Keep the pre-read versions: a concurrent replacement is detected on
        // the next scan, never labelled with the version of unread bytes.
        let value = Manifest::read(path).map(Arc::new);
        self.entries
            .insert(id.to_owned(), (directory, manifest, value.clone()));
        value
    }
    /// Check each manifest's filesystem version, preserving external edits.
    pub(super) fn visit(
        &mut self,
        root: &Path,
        mut visit: impl FnMut(&str, Result<Arc<Manifest>, TrashError>),
    ) -> Result<(), TrashError> {
        let mut present = BTreeSet::new();
        let directory = fs::read_dir(root)
            .map_err(|_| TrashError::new(503, "trash_unreadable", "回收站目录暂时不可枚举"))?;
        for entry in directory {
            let entry = entry.map_err(|_| {
                TrashError::new(503, "trash_unreadable", "回收站目录条目暂时不可读取")
            })?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !entry_id_is_valid(name) {
                continue;
            }
            let kind = entry
                .file_type()
                .map_err(|_| TrashError::new(503, "trash_unreadable", "无法检查回收站条目类型"))?;
            if !kind.is_dir() || kind.is_symlink() {
                continue;
            }
            present.insert(name.to_owned());
            visit(name, self.read(name, &entry.path()));
        }
        self.entries.retain(|id, _| present.contains(id));
        Ok(())
    }

    pub(super) fn pending(&mut self, root: &Path) -> Result<PendingIds, TrashError> {
        let root_version = Version::read(root);
        if let (Some(version), Some(old)) = (&root_version, &self.pending)
            && version == &old.root
            && old
                .files
                .iter()
                .all(|(path, stamp)| Version::read(path).as_ref() == Some(stamp))
        {
            return Ok(old.ids.clone());
        }
        let mut ids = BTreeSet::new();
        self.visit(root, |_, manifest| {
            if let Ok(m) = manifest
                && m.deferred
            {
                ids.insert((m.source.clone(), m.sid.clone()));
            }
        })?;
        let ids = Arc::new(ids);
        self.pending = root_version
            .filter(|_| local_directory(root))
            .and_then(|root_version| {
                // The pre-read versions recorded by read() prevent a concurrent
                // replacement from relabelling an older projection. Unreadable
                // entries keep the full path (including permission/ACL checks).
                let files = self
                    .entries
                    .iter()
                    .map(|(id, (_, file, value))| {
                        value.as_ref().ok()?;
                        Some((Manifest::path(&root.join(id)), file.clone()?))
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some(Pending {
                    root: root_version,
                    files,
                    ids: ids.clone(),
                })
            });
        Ok(ids)
    }
}
