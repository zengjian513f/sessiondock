//! Shared checkpoint writes and diagnostics for the native SDK adapters.

pub(crate) mod commands;
pub(crate) mod host;
pub(crate) mod hosted;
pub(crate) mod outbox;
pub(crate) mod projection;
pub(crate) mod stream_json;
pub(crate) mod usage;
pub(crate) mod writers;

use crate::lifecycle::launcher::CliProfile;
use crate::sessions::native_json;
use std::{io, path::Path};

#[cfg(target_os = "linux")]
pub(crate) fn process_owned(
    tree: &crate::runtime::procscan::ProcTree,
    pid: u32,
    own_pids: &std::collections::BTreeSet<u32>,
) -> bool {
    let mut current = pid;
    let mut visited = std::collections::BTreeSet::new();
    while current > 1 && visited.insert(current) {
        if own_pids.contains(&current) {
            return true;
        }
        let Some(parent) = tree.parent(current) else {
            break;
        };
        current = parent.ppid;
    }
    false
}

pub(crate) fn checkpoint_file(root: &Path, uid: &str, sid: &str) -> std::path::PathBuf {
    let identity = if uid.is_empty() { sid } else { uid };
    let key: String = identity
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    root.join(format!("{key}.json"))
}

pub(crate) fn parse_json(text: &str) -> Result<serde_json::Value, native_json::ScanError> {
    serde_json::from_str(text).or_else(|_| {
        native_json::scan_value(
            text.as_bytes(),
            native_json::Limits {
                inline_string_bytes: text.len(),
            },
        )
    })
}

pub(crate) fn hosted_error_kind<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<&'static str>, D::Error> {
    let value = <Option<String> as serde::Deserialize>::deserialize(d)?;
    Ok(match value.as_deref() {
        Some("transport") => Some("transport"),
        Some("turn") => Some("turn"),
        Some("interrupted") => Some("interrupted"),
        _ => None,
    })
}

pub(crate) fn private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::create_dir_all(path)?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    sdkhost_client::private_dir(path)
}

pub(crate) fn uuid_v4() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

pub(crate) fn blocking_io<T>(f: impl FnOnce() -> T) -> T {
    if tokio::runtime::Handle::try_current()
        .is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
    {
        tokio::task::block_in_place(f)
    } else {
        f()
    }
}

#[derive(Default)]
pub(crate) struct WeakLocks(
    std::sync::Mutex<std::collections::HashMap<String, std::sync::Weak<tokio::sync::Mutex<()>>>>,
);

impl WeakLocks {
    pub(crate) fn get(&self, key: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(lock) = map.get(key).and_then(std::sync::Weak::upgrade) {
            return lock;
        }
        if map.len() >= 64 {
            map.retain(|_, weak| weak.strong_count() > 0);
        }
        let lock = std::sync::Arc::new(tokio::sync::Mutex::new(()));
        map.insert(key.to_owned(), std::sync::Arc::downgrade(&lock));
        lock
    }
}

pub(crate) struct BoundedSet {
    max_entries: usize,
    entries: std::collections::HashMap<String, std::time::Instant>,
}

impl BoundedSet {
    pub(crate) fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            entries: std::collections::HashMap::new(),
        }
    }

    pub(crate) fn insert(&mut self, key: String) {
        let now = std::time::Instant::now();
        if self.entries.insert(key.clone(), now).is_none() && self.entries.len() > self.max_entries
        {
            let keep_target = (self.max_entries * 3 / 4).max(1);
            let evict_count = self.entries.len().saturating_sub(keep_target);
            let mut oldest: Vec<(std::time::Instant, String)> = self
                .entries
                .iter()
                .filter(|(k, _)| k.as_str() != key.as_str())
                .map(|(k, at)| (*at, k.clone()))
                .collect();
            oldest.sort_by_key(|(at, _)| *at);
            for (_, stale) in oldest.into_iter().take(evict_count) {
                self.entries.remove(&stale);
            }
        }
    }

    pub(crate) fn remove(&mut self, key: &str) -> bool {
        self.entries.remove(key).is_some()
    }

    pub(crate) fn contains(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }
}

pub(crate) struct BoundedMap<V> {
    max_entries: usize,
    entries: std::collections::HashMap<String, (V, std::time::Instant)>,
}

impl<V> BoundedMap<V> {
    pub(crate) fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            entries: std::collections::HashMap::new(),
        }
    }

    pub(crate) fn get(&self, key: &str) -> Option<&V> {
        self.entries.get(key).map(|(value, _)| value)
    }

    pub(crate) fn insert(&mut self, key: String, value: V) {
        let now = std::time::Instant::now();
        if self.entries.insert(key.clone(), (value, now)).is_none()
            && self.entries.len() > self.max_entries
        {
            let keep_target = (self.max_entries * 3 / 4).max(1);
            let evict_count = self.entries.len().saturating_sub(keep_target);
            let mut oldest: Vec<(std::time::Instant, String)> = self
                .entries
                .iter()
                .filter(|(k, _)| k.as_str() != key.as_str())
                .map(|(k, (_, at))| (*at, k.clone()))
                .collect();
            oldest.sort_by_key(|(at, _)| *at);
            for (_, stale) in oldest.into_iter().take(evict_count) {
                self.entries.remove(&stale);
            }
        }
    }
}

fn write_atomic_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let temporary = path.with_extension("tmp");
    let result = (|| -> io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.create(true).truncate(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

pub(crate) fn save_atomic(path: &Path, value: &impl serde::Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    blocking_io(|| write_atomic_bytes(path, &bytes))
}

pub(crate) fn save_atomic_sync_dir(path: &Path, value: &impl serde::Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    blocking_io(|| {
        write_atomic_bytes(path, &bytes)?;
        #[cfg(unix)]
        if let Some(parent) = path.parent() {
            std::fs::File::open(parent)?.sync_all()?;
        }
        Ok(())
    })
}

pub(crate) fn save_atomic_unique(path: &Path, value: &impl serde::Serialize) -> io::Result<()> {
    use std::io::Write;
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    let suffix = getrandom::u64().map_err(io::Error::other)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "atomic.json".into());
    let temp = parent.join(format!(".{name}.{suffix:016x}.tmp"));
    blocking_io(|| {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(parent)?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let result = (|| {
            let mut file = options.open(&temp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            std::fs::rename(&temp, path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        result
    })
}

pub(crate) fn native_projects_home(
    profile: &CliProfile,
    root: &Path,
    env_var: &str,
    sdk: &str,
) -> Result<std::path::PathBuf, String> {
    let home = profile
        .env
        .get(env_var)
        .map(std::path::PathBuf::from)
        .or_else(|| {
            (root.file_name().is_some_and(|name| name == "projects"))
                .then(|| root.parent().map(Path::to_path_buf))
                .flatten()
        })
        .ok_or_else(|| {
            format!("{sdk}: configure the native {env_var}/projects root, not a mirror")
        })?;
    let expected = home.join("projects");
    let actual = expected
        .canonicalize()
        .or_else(|_| std::path::absolute(&expected))
        .map_err(|_| format!("{sdk}: native config directory unavailable"))?;
    let resolved_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    if actual != resolved_root {
        return Err(format!(
            "{sdk}: launcher {env_var} does not match the configured native root"
        ));
    }
    Ok(home)
}

pub(crate) fn canonical_create_cwd(
    target: &serde_json::Value,
    sdk: &str,
) -> Result<std::path::PathBuf, String> {
    let cwd = std::path::PathBuf::from(
        target["cwd"]
            .as_str()
            .ok_or_else(|| format!("{sdk}: create cwd is required"))?,
    );
    if !cwd.is_absolute() {
        return Err(format!(
            "{sdk}: cwd must be an absolute native working directory"
        ));
    }
    let cwd = cwd
        .canonicalize()
        .map_err(|e| format!("{sdk}: cwd unavailable ({})", e.kind()))?;
    if !cwd.is_dir() {
        return Err(format!("{sdk}: cwd is not a directory"));
    }
    Ok(cwd)
}

pub(crate) fn check_create_request<'a>(
    creates: &std::collections::BTreeMap<String, (serde_json::Value, serde_json::Value)>,
    target: &serde_json::Value,
    input: &'a serde_json::Value,
    sdk: &str,
) -> Result<(&'a str, serde_json::Value, Option<serde_json::Value>), String> {
    let request = input["request_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{sdk}: create request_id is required"))?;
    let identity = serde_json::json!({
        "target": target,
        "model": input["model"],
        "effort": input["effort"],
    });
    if let Some((previous, receipt)) = creates.get(request) {
        return if *previous == identity {
            Ok((request, identity, Some(receipt.clone())))
        } else {
            Err(format!(
                "{sdk}: create request_id already used with different input"
            ))
        };
    }
    Ok((request, identity, None))
}

pub(crate) fn probe_models_cwd(
    target: &serde_json::Value,
    profile: &CliProfile,
) -> Result<std::path::PathBuf, String> {
    match target["cwd"]
        .as_str()
        .map(std::path::PathBuf::from)
        .or_else(|| profile.env.get("HOME").map(std::path::PathBuf::from))
    {
        Some(cwd) => Ok(cwd),
        None => std::env::current_dir().map_err(|e| e.to_string()),
    }
}

pub(crate) fn resolve_project_transcript(
    root: &Path,
    source: &str,
    uid: &str,
    sid: &str,
    initial: Option<std::path::PathBuf>,
) -> Result<std::path::PathBuf, String> {
    if let Some(candidate) = initial
        && crate::sessions::uid_for(source, &candidate) == uid
        && candidate.is_file()
    {
        return Ok(candidate);
    }
    for entry in std::fs::read_dir(root)
        .map_err(|e| format!("{source}_sdk: native root unavailable ({})", e.kind()))?
    {
        let entry = entry
            .map_err(|e| format!("{source}_sdk: native project unavailable ({})", e.kind()))?;
        let candidate = entry.path().join(format!("{sid}.jsonl"));
        if crate::sessions::uid_for(source, &candidate) == uid && candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "{source}_sdk: inventory identity no longer exists under the configured native root"
    ))
}

pub(crate) fn pending_session_value(
    uid: &str,
    source: &str,
    sid: &str,
    cwd: &Path,
    model: &serde_json::Value,
) -> serde_json::Value {
    let started = chrono::DateTime::from_timestamp(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64,
        0,
    )
    .unwrap_or_default()
    .to_rfc3339();
    serde_json::json!({
        "uid": uid,
        "source": source,
        "session_id": sid,
        "cwd": cwd,
        "title": "新会话",
        "model": model,
        "started": started,
        "pending": true,
    })
}

static REDACT_PATTERNS: std::sync::LazyLock<Vec<regex::Regex>> = std::sync::LazyLock::new(|| {
    [
        r#"(?i)(\bBearer\s+)[^\s"']+"#,
        r"(?i)(\bBasic\s+)[A-Za-z0-9+/=]+",
        r"()\bsk-[A-Za-z0-9_-]+",
        r#"(?i)((?:api[_-]?key|access[_-]?token|refresh[_-]?token|token|password|secret|authorization)\s*[:=]\s*["']?)[^\s,;"'}]+"#,
        r"(https?://)[^/\s:@]+:[^/\s@]+@",
    ]
    .into_iter()
    .map(|pattern| regex::Regex::new(pattern).expect("valid SDK redaction regex"))
    .collect()
});

pub(crate) fn diagnostic_secrets(profile: &CliProfile) -> Vec<String> {
    let mut secrets: Vec<String> = std::env::vars()
        .chain(profile.env.clone())
        .filter_map(|(name, value)| {
            let name = name.to_ascii_uppercase();
            (value.len() >= 4
                && ["TOKEN", "KEY", "SECRET", "PASSWORD", "CREDENTIAL", "AUTH"]
                    .iter()
                    .any(|key| name.contains(key)))
            .then_some(value)
        })
        .collect();
    secrets.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    secrets.dedup();
    secrets
}

pub(crate) fn redact(mut text: String, secrets: &[String]) -> String {
    for secret in secrets {
        text = text.replace(secret, "[redacted]");
    }
    // Unknown secret-shaped values in SDK/HTTP diagnostics are redacted too.
    for regex in &*REDACT_PATTERNS {
        text = regex.replace_all(&text, "${1}[redacted]").into_owned();
    }
    text
}
