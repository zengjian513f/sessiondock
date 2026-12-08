//! Read-only identities of dedicated SDK runtimes. Never starts a native host.
use crate::file_version::FileVersion;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

#[derive(Clone, serde::Deserialize)]
struct Identity {
    host_key: Option<String>,
    #[serde(default)]
    sid: Option<String>,
}
// Cache only tiny identities, never full Live/transcript values. Eviction merely
// re-reads a checkpoint; missing files are not retained.
static IDENTITIES: LazyLock<Mutex<indexmap::IndexMap<PathBuf, (FileVersion, Identity)>>> =
    LazyLock::new(Default::default);

// Single-instance sdkhost exits are terminal; entries invalidate automatically
// whenever status.json changes or disappears.
static EXITED_HOSTS: LazyLock<Mutex<indexmap::IndexMap<PathBuf, FileVersion>>> =
    LazyLock::new(Default::default);

pub(crate) fn present_checkpoints(directory: &Path) -> HashSet<String> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return HashSet::new();
    };
    let mut present = HashSet::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        if let Some(stem) = name.to_str().and_then(|s| s.strip_suffix(".json"))
            && !stem.is_empty()
        {
            present.insert(stem.to_owned());
        }
    }
    present
}

fn hex_key(uid: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut key = String::with_capacity(uid.len() * 2);
    for &byte in uid.as_bytes() {
        key.push(HEX[(byte >> 4) as usize] as char);
        key.push(HEX[(byte & 0x0f) as usize] as char);
    }
    key
}

fn checkpoint_host_in(adapter_dir: &Path, key: &str, sid: &str) -> Option<String> {
    let path = adapter_dir.join(format!("{key}.json"));
    let Some(version) = FileVersion::read(&path) else {
        let mut cache = IDENTITIES.lock().unwrap_or_else(|e| e.into_inner());
        cache.shift_remove(&path);
        return None;
    };
    let cached = {
        let cache = IDENTITIES.lock().unwrap_or_else(|e| e.into_inner());
        cache
            .get(&path)
            .and_then(|(prior, identity)| (*prior == version).then(|| identity.clone()))
    };
    let identity = if let Some(identity) = cached {
        identity
    } else {
        let parsed = std::fs::File::open(&path).ok().and_then(|file| {
            serde_json::from_reader::<_, Identity>(std::io::BufReader::new(file)).ok()
        });
        let mut cache = IDENTITIES.lock().unwrap_or_else(|e| e.into_inner());
        let Some(identity) = parsed else {
            cache.shift_remove(&path);
            return None;
        };
        cache.insert(path, (version, identity.clone()));
        while cache.len() > 1024 {
            cache.shift_remove_index(0);
        }
        identity
    };
    if identity.sid.as_deref().is_some_and(|saved| saved != sid) {
        return None;
    }
    identity.host_key
}

pub(crate) async fn checkpoint_owners(
    proc_root: &Path,
    state: &Path,
    source: &str,
    identities: &[(String, String)],
) -> Vec<(String, process_links::Process)> {
    if identities.is_empty() {
        return Vec::new();
    }
    let adapter_dir = state.join("sdk-adapters").join(source);
    let present = present_checkpoints(&adapter_dir);
    if present.is_empty() {
        return Vec::new();
    }
    let host_dir = state.join("sdkhost");
    let mut owners = Vec::new();
    for (uid, sid) in identities {
        let key = hex_key(uid);
        if !present.contains(&key) {
            continue;
        }
        if let Some(host_key) = checkpoint_host_in(&adapter_dir, &key, sid)
            && let Some(process) = hosted_process(proc_root, &host_dir, &host_key).await
        {
            owners.push((uid.clone(), process));
        }
    }
    owners
}

fn valid_host_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn is_cached_exited_host(status_path: &Path) -> bool {
    let cached = {
        let cache = EXITED_HOSTS.lock().unwrap_or_else(|e| e.into_inner());
        cache.get(status_path).cloned()
    };
    let Some(cached) = cached else {
        return false;
    };
    if FileVersion::read(status_path).as_ref() == Some(&cached) {
        return true;
    }
    let mut cache = EXITED_HOSTS.lock().unwrap_or_else(|e| e.into_inner());
    if cache.get(status_path) == Some(&cached) {
        cache.shift_remove(status_path);
    }
    false
}

fn record_exited_host(status_path: PathBuf) {
    let Some(version) = FileVersion::read(&status_path) else {
        return;
    };
    let mut cache = EXITED_HOSTS.lock().unwrap_or_else(|e| e.into_inner());
    cache.insert(status_path, version);
    while cache.len() > 1024 {
        cache.shift_remove_index(0);
    }
}

pub(crate) async fn hosted_process(
    proc_root: &Path,
    directory: &Path,
    key: &str,
) -> Option<process_links::Process> {
    if !valid_host_key(key) {
        return None;
    }
    let status_path = directory.join(key).join("status.json");
    if is_cached_exited_host(&status_path) {
        return None;
    }
    let client = sdkhost_client::Client::attach(directory, key).await.ok()?;
    let before = client.status().await.ok()?;
    if before.exit.is_some() {
        record_exited_host(status_path);
        return None;
    }
    let (process, _) = process_links::linux::identity(proc_root, before.pid)?;
    let after = client.status().await.ok()?;
    if after.exit.is_some() {
        record_exited_host(status_path);
        return None;
    }
    (after.pid == process.pid).then_some(process)
}
