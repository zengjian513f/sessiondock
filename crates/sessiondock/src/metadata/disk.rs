//! Metadata reads and atomic replacement in the configured directory.

use super::{METADATA_FILENAME, MetadataError, MetadataSnapshot, SCHEMA_VERSION, model::Document};
use crate::file_version::FileVersion;
use sha1::{Digest, Sha1};
use std::{
    fs,
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
};

pub(super) struct Disk {
    directory: PathBuf,
}

/// Bytes from one metadata read, plus the existing content hash of those bytes.
pub(super) struct ReadBytes {
    pub(super) bytes: Vec<u8>,
    pub(super) fingerprint: String,
}

fn io_error(error: io::Error) -> MetadataError {
    MetadataError::new(
        if error.kind() == io::ErrorKind::PermissionDenied {
            403
        } else {
            503
        },
        "metadata_io",
        format!("元数据操作失败：{error}"),
    )
}
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha1::digest(bytes))
}

/// Write the existing committed-document fingerprint alongside the bytes
/// already being persisted, without retaining a second full document.
struct HashedFile {
    file: fs::File,
    digest: Sha1,
}
impl Write for HashedFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count = self.file.write(bytes)?;
        self.digest.update(&bytes[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

pub(super) struct Staged {
    #[cfg(target_os = "linux")]
    staging_directory: Option<tempfile::TempDir>,
    #[cfg(target_os = "linux")]
    file_version: Option<FileVersion>,
    path: PathBuf,
    fingerprint: String,
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

impl Disk {
    pub(super) fn open(directory: &Path) -> Result<Self, MetadataError> {
        fs::create_dir_all(directory).map_err(io_error)?;
        Ok(Self {
            directory: directory.canonicalize().map_err(io_error)?,
        })
    }
    pub(super) fn directory(&self) -> &Path {
        &self.directory
    }

    /// Read after a filesystem version change. The existing byte hash keeps
    /// the immutable snapshot when a replacement has identical contents.
    pub(super) fn read(&self) -> Option<ReadBytes> {
        let Ok(bytes) = fs::read(self.directory.join(METADATA_FILENAME)) else {
            return None;
        };
        let fingerprint = hash(&bytes);
        Some(ReadBytes { bytes, fingerprint })
    }

    /// Parse bytes from [`Self::read`]. Malformed and unsupported documents
    /// are empty. Deserialize through `Value` so repeated JSON keys keep the
    /// last value, then apply the one-way nest migration.
    pub(super) fn decode(bytes: &[u8]) -> MetadataSnapshot {
        let document = serde_json::from_slice::<serde_json::Value>(bytes)
            .ok()
            .and_then(|mut value| {
                if let Some(rows) = value["sessions"].as_object_mut() {
                    for row in rows
                        .values_mut()
                        .filter_map(serde_json::Value::as_object_mut)
                    {
                        let independent =
                            row.remove("nest_independent") == Some(serde_json::json!(true));
                        let spawned = row.remove("spawned_by");
                        row.remove("invalid_spawned_by");
                        if independent {
                            row.insert("nest_initialized".into(), serde_json::json!(true));
                            row.remove("nest_parent");
                        } else if !row
                            .get("nest_parent")
                            .is_some_and(serde_json::Value::is_object)
                            && let Some(parent) = spawned.filter(serde_json::Value::is_object)
                        {
                            row.insert("nest_parent".into(), parent);
                            row.insert("nest_initialized".into(), serde_json::json!(false));
                        }
                    }
                }
                serde_json::from_value::<Document>(value).ok()
            })
            .filter(|document| document.schema_version == SCHEMA_VERSION);
        document
            .map(MetadataSnapshot::from_document)
            .unwrap_or_else(MetadataSnapshot::empty)
    }

    pub(super) fn load(&self) -> (MetadataSnapshot, Option<String>) {
        match self.read() {
            Some(file) => (Self::decode(&file.bytes), Some(file.fingerprint)),
            None => (MetadataSnapshot::empty(), None),
        }
    }
    pub(super) fn stage(&self, snapshot: &MetadataSnapshot) -> Result<Staged, MetadataError> {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random)
            .map_err(|_| MetadataError::new(503, "metadata_entropy", "无法创建元数据暂存文件"))?;
        let name: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let path = self.directory.join(format!(".metadata-tmp-{name}"));
        #[cfg(target_os = "linux")]
        let staging_directory = tempfile::Builder::new()
            .prefix(".metadata-stage-")
            .tempdir_in(&self.directory)
            .ok();
        #[cfg(target_os = "linux")]
        let path = staging_directory
            .as_ref()
            .map(|dir| dir.path().join("metadata"))
            .unwrap_or(path);
        let result = (|| {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut output = BufWriter::new(HashedFile {
                file: options.open(&path).map_err(io_error)?,
                digest: Sha1::new(),
            });
            serde_json::to_writer(&mut output, &snapshot.document).map_err(|error| {
                if let Some(kind) = error.io_error_kind() {
                    io_error(io::Error::new(kind, error))
                } else {
                    MetadataError::new(503, "metadata_serialize", "无法序列化元数据")
                }
            })?;
            output.write_all(b"\n").map_err(io_error)?;
            let stored = output
                .into_inner()
                .map_err(|error| io_error(error.into_error()))?;
            stored.file.sync_all().map_err(io_error)?;
            let version = stored
                .file
                .metadata()
                .ok()
                .and_then(|m| FileVersion::from_metadata(&m));
            Ok((format!("{:x}", stored.digest.finalize()), version))
        })();
        match result {
            Ok((fingerprint, _version)) => Ok(Staged {
                path,
                fingerprint,
                #[cfg(target_os = "linux")]
                staging_directory,
                #[cfg(target_os = "linux")]
                file_version: _version,
            }),
            Err(error) => {
                let _ = fs::remove_file(&path);
                Err(error)
            }
        }
    }

    pub(super) fn publish(
        &self,
        mut staged: Staged,
    ) -> Result<(String, Option<FileVersion>), MetadataError> {
        fs::rename(&staged.path, self.directory.join(METADATA_FILENAME)).map_err(io_error)?;
        #[cfg(unix)]
        fs::File::open(&self.directory)
            .and_then(|dir| dir.sync_all())
            .map_err(|_| MetadataError::uncertain())?;
        #[cfg(target_os = "linux")]
        let version = staged.file_version.take().and_then(|version| {
            let dir = staged.staging_directory.as_ref()?.path().metadata().ok()?;
            Some(version.after_private_rename(&dir))
        });
        #[cfg(not(target_os = "linux"))]
        let version = None;
        Ok((std::mem::take(&mut staged.fingerprint), version))
    }
}
