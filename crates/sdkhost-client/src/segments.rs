//! Lossless active-stream segments. Logical byte offsets never change. A new
//! host seals immutable prefixes; old running hosts keep their ordinary files.
use crate::platform::{self, OpenOptionsExt};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
const SEGMENT: u64 = 8 * 1024 * 1024;
const READER_CHUNK: usize = 256 * 1024;
fn directory(path: &Path) -> PathBuf {
    path.with_extension("parts")
}
fn lock(path: &Path) -> io::Result<File> {
    platform::lock(&path.with_extension("storage-lock"))
}
struct LockGuard<'a>(&'a File);
impl Drop for LockGuard<'_> {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            use std::os::fd::AsRawFd;
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
        #[cfg(not(unix))]
        {
            let _ = self.0.unlock();
        }
    }
}
fn lock_held(file: &File) -> io::Result<LockGuard<'_>> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    #[cfg(not(unix))]
    {
        file.lock()?;
    }
    Ok(LockGuard(file))
}
fn acquire_lock<'a>(path: &Path, slot: &'a mut Option<File>) -> io::Result<LockGuard<'a>> {
    if slot.is_none() {
        *slot = Some(lock(path)?);
        return Ok(LockGuard(slot.as_ref().unwrap()));
    }
    lock_held(slot.as_ref().unwrap())
}
fn create(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
}
fn pieces(path: &Path) -> io::Result<Vec<(u64, PathBuf)>> {
    let mut rows = std::collections::BTreeMap::new();
    for entry in fs::read_dir(directory(path))? {
        let path = entry?.path();
        if !matches!(
            path.extension().and_then(|s| s.to_str()),
            Some("raw" | "gz")
        ) {
            continue;
        }
        let Some(start) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse::<u64>().ok())
        else {
            continue;
        };
        // The gzip is published before removing its immutable raw source.
        if path.extension().is_some_and(|e| e == "gz") || !rows.contains_key(&start) {
            rows.insert(start, path);
        }
    }
    Ok(rows.into_iter().collect())
}
// All access to a stream's layout is under its storage lock. Only sealed
// prefixes are immutable; the last raw file can grow or be replaced by gzip.
type Parts = Vec<(u64, PathBuf)>;
static PARTS: std::sync::Mutex<std::collections::VecDeque<(PathBuf, std::sync::Arc<Parts>)>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

fn indexed_parts(path: &Path, refresh: bool) -> io::Result<std::sync::Arc<Parts>> {
    let mut cache = PARTS.lock().unwrap();
    if let Some(pos) = cache.iter().position(|(name, _)| name == path) {
        let entry = cache.remove(pos).unwrap();
        if !refresh {
            let parts = entry.1.clone();
            cache.push_back(entry);
            return Ok(parts);
        }
    }
    // Other streams have independent storage locks; directory I/O must not
    // block their cache lookups.
    drop(cache);
    let parts = std::sync::Arc::new(pieces(path)?);
    let mut cache = PARTS.lock().unwrap();
    if cache.len() == 16 {
        cache.pop_front();
    }
    cache.push_back((path.to_owned(), parts.clone()));
    Ok(parts)
}

fn piece_size(part: &Path) -> io::Result<u64> {
    if part.extension().is_some_and(|e| e == "gz") {
        let mut file = File::open(part)?;
        file.seek(SeekFrom::End(-4))?;
        let mut bytes = [0; 4];
        file.read_exact(&mut bytes)?;
        Ok(u32::from_le_bytes(bytes) as u64)
    } else {
        Ok(fs::metadata(part)?.len())
    }
}

fn find_piece(parts: &Parts, offset: u64) -> Option<&(u64, PathBuf)> {
    parts
        .partition_point(|(start, _)| *start <= offset)
        .checked_sub(1)
        .map(|i| &parts[i])
}

fn source(path: &Path) -> io::Result<Box<dyn Read>> {
    let file = File::open(path)?;
    Ok(if path.extension().is_some_and(|e| e == "gz") {
        Box::new(flate2::read::MultiGzDecoder::new(file))
    } else {
        Box::new(file)
    })
}
pub fn exists(path: &Path) -> bool {
    directory(path).is_dir() && !path.with_extension("gz").is_file()
}

pub struct Writer {
    path: PathBuf,
    tail: PathBuf,
    file: File,
    lock_file: Option<File>,
    start: u64,
    end: u64,
    segmented: bool,
}
impl Writer {
    pub fn new(path: PathBuf) -> io::Result<Self> {
        let file = OpenOptions::new().append(true).mode(0o600).open(&path)?;
        Ok(Self {
            tail: path.clone(),
            path,
            file,
            lock_file: None,
            start: 0,
            end: 0,
            segmented: false,
        })
    }
    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        let _lock = acquire_lock(&self.path, &mut self.lock_file)?;
        self.file.write_all(bytes)?;
        self.end += bytes.len() as u64;
        if self.end - self.start < SEGMENT {
            return Ok(());
        }
        let dir = directory(&self.path);
        if !self.segmented {
            platform::private_dir(&dir)?;
            self.tail = dir.join(format!("{:020}.raw", self.start));
            platform::replace(&self.path, &self.tail)?;
            self.segmented = true;
        }
        let encoded = self.tail.with_extension("gz");
        let temporary = self.tail.with_extension("tmp");
        let output = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&temporary)?;
        let mut encoder = flate2::write::GzEncoder::new(output, flate2::Compression::fast());
        io::copy(&mut File::open(&self.tail)?, &mut encoder)?;
        encoder.finish()?.sync_all()?;
        platform::replace(&temporary, &encoded)?;
        #[cfg(unix)]
        File::open(&dir)?.sync_all()?;
        let next = dir.join(format!("{:020}.raw", self.end));
        self.file = create(&next)?;
        fs::remove_file(&self.tail)?;
        self.tail = next;
        self.start = self.end;
        Ok(())
    }
    pub fn finish(mut self) -> io::Result<()> {
        let _lock = acquire_lock(&self.path, &mut self.lock_file)?;
        self.file.sync_all()?;
        if !self.segmented {
            return Ok(());
        }
        drop(self.file);
        // Sealed segments are valid RFC 1952 gzip members; concatenate them
        // directly and compress only the final raw tail. `cold::open` reads
        // with `MultiGzDecoder` (as does standard gunzip).
        let temporary = self.path.with_extension("finish-tmp");
        let result = (|| -> io::Result<()> {
            let mut output = OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .mode(0o600)
                .open(&temporary)?;
            let mut wrote_any = false;
            for (_, path) in pieces(&self.path)? {
                if path.extension().is_some_and(|e| e == "gz") {
                    io::copy(&mut File::open(&path)?, &mut output)?;
                    wrote_any = true;
                } else {
                    let mut raw = File::open(&path)?;
                    if wrote_any && raw.metadata()?.len() == 0 {
                        continue;
                    }
                    let mut encoder =
                        flate2::write::GzEncoder::new(&mut output, flate2::Compression::fast());
                    io::copy(&mut raw, &mut encoder)?;
                    encoder.finish()?;
                    wrote_any = true;
                }
            }
            output.sync_all()?;
            platform::replace(&temporary, &self.path.with_extension("gz"))?;
            #[cfg(unix)]
            File::open(self.path.parent().unwrap())?.sync_all()?;
            fs::remove_dir_all(directory(&self.path))?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }
}

/// Bounded seeks into active segments. A single recently decoded segment is
/// cached for sequential recovery; it never limits accepted output or history.
type DecodedSegment = (PathBuf, std::time::SystemTime, u64, Vec<u8>);
static CACHE: std::sync::Mutex<Option<DecodedSegment>> = std::sync::Mutex::new(None);
pub fn read(path: &Path, offset: u64, count: usize) -> io::Result<Vec<u8>> {
    let guard = lock(path)?;
    let mut parts = if exists(path) {
        Some(indexed_parts(path, false)?)
    } else {
        None
    };
    if let Some(known) = &parts {
        // If another process rotated, finished, or recovered the stream,
        // locate the requested offset in its current layout again.
        let covered = find_piece(known, offset).is_some_and(|(start, part)| {
            piece_size(part).is_ok_and(|size| offset - start < size)
                && !(part.extension().is_some_and(|e| e == "raw")
                    && part.with_extension("gz").is_file())
        });
        if !covered {
            parts = Some(indexed_parts(path, true)?);
        }
    }
    if parts
        .as_ref()
        .is_none_or(|rows| rows.is_empty() && path.is_file())
    {
        let mut file = match File::open(path) {
            Ok(file) => {
                drop(guard);
                file
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                drop(guard);
                crate::cold::open(path)?
            }
            Err(error) => return Err(error),
        };
        file.seek(SeekFrom::Start(offset))?;
        let mut bytes = vec![0; count];
        let n = file.read(&mut bytes)?;
        bytes.truncate(n);
        return Ok(bytes);
    }
    let Some((start, part)) = find_piece(parts.as_ref().unwrap(), offset) else {
        return Ok(Vec::new());
    };
    let within = offset - start;
    if part.extension().is_some_and(|e| e == "raw") {
        let mut file = File::open(part)?;
        file.seek(SeekFrom::Start(within))?;
        let mut bytes = vec![0; count];
        let n = file.read(&mut bytes)?;
        bytes.truncate(n);
        return Ok(bytes);
    }
    let mut cache = CACHE.lock().unwrap();
    let metadata = fs::metadata(part)?;
    let modified = metadata.modified()?;
    let size = metadata.len();
    if cache
        .as_ref()
        .is_none_or(|(name, time, len, _)| name != part || *time != modified || *len != size)
    {
        let mut bytes = Vec::new();
        source(part)?.read_to_end(&mut bytes)?;
        *cache = Some((part.clone(), modified, size, bytes));
    }
    let bytes = &cache.as_ref().unwrap().3;
    let start = usize::try_from(within)
        .unwrap_or(usize::MAX)
        .min(bytes.len());
    Ok(bytes[start..start.saturating_add(count).min(bytes.len())].to_vec())
}

pub fn len(path: &Path) -> io::Result<u64> {
    let _lock = lock(path)?;
    if !exists(path) {
        return Ok(fs::metadata(path)?.len());
    }
    let mut parts = indexed_parts(path, false)?;
    // A raw tail without a published gzip sibling is the writer's last
    // segment. Its current file size includes appends since the index was read.
    if let Some((start, tail)) = parts.last()
        && tail.extension().is_some_and(|e| e == "raw")
        && !tail.with_extension("gz").is_file()
        && let Ok(size) = fs::metadata(tail).map(|m| m.len())
    {
        return Ok(start + size);
    }
    parts = indexed_parts(path, true)?;
    match parts.last() {
        Some((start, part)) => Ok(start + piece_size(part)?),
        None => Ok(fs::metadata(path).map(|m| m.len()).unwrap_or(0)),
    }
}

/// A synchronous logical stream for read-only projection upgrades. It works
/// with ordinary files, active segments and the final cold gzip representation.
pub struct Reader {
    path: PathBuf,
    offset: u64,
    buffer: Vec<u8>,
    pos: usize,
}
impl Reader {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            offset: 0,
            buffer: Vec::new(),
            pos: 0,
        }
    }
}
impl Read for Reader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.pos >= self.buffer.len() {
            let want = buffer.len().max(READER_CHUNK);
            let bytes = read(&self.path, self.offset, want)?;
            if bytes.is_empty() {
                return Ok(0);
            }
            self.offset += bytes.len() as u64;
            self.buffer = bytes;
            self.pos = 0;
        }
        let available = &self.buffer[self.pos..];
        let take = buffer.len().min(available.len());
        buffer[..take].copy_from_slice(&available[..take]);
        self.pos += take;
        if self.pos == self.buffer.len() {
            self.buffer.clear();
            self.pos = 0;
        }
        Ok(take)
    }
}
