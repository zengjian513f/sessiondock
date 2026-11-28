//! Filesystem-only versions for read caches; never reads or hashes file contents.
use std::{fs, path::Path, time::SystemTime};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileVersion {
    size: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64, u32),
    #[cfg(windows)]
    attributes: u32,
}
impl FileVersion {
    pub fn size(&self) -> u64 {
        self.size
    }
    pub fn same_file(&self, other: &Self) -> bool {
        #[cfg(unix)]
        {
            (self.identity.0, self.identity.1) == (other.identity.0, other.identity.1)
        }
        #[cfg(not(unix))]
        {
            self.created == other.created
        }
    }
    /// Linux rename updates an inode's ctime. When the source was in an
    /// exclusive staging directory its new directory mtime identifies our
    /// rename. A filesystem using different timestamps simply misses the
    /// next exact version check. Never take this value from the public path.
    #[cfg(target_os = "linux")]
    pub(crate) fn after_private_rename(mut self, source_directory: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        self.identity.2 = source_directory.mtime();
        self.identity.3 = source_directory.mtime_nsec();
        self
    }
    pub fn read(path: &Path) -> Option<Self> {
        Self::from_metadata(&fs::metadata(path).ok()?)
    }
    pub fn from_metadata(metadata: &fs::Metadata) -> Option<Self> {
        if !metadata.is_file() {
            return None;
        }
        Some(Self {
            size: metadata.len(),
            modified: metadata.modified().ok(),
            created: metadata.created().ok(),
            #[cfg(unix)]
            identity: {
                use std::os::unix::fs::MetadataExt;
                (
                    metadata.dev(),
                    metadata.ino(),
                    metadata.ctime(),
                    metadata.ctime_nsec(),
                    metadata.mode(),
                )
            },
            #[cfg(windows)]
            attributes: {
                use std::os::windows::fs::MetadataExt;
                metadata.file_attributes()
            },
        })
    }
}
