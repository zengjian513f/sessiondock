//! Linux adapter: only the current uid's processes, selected environment keys,
//! and established sockets. No commands, environment dumps, signals or writes.
use super::{Connection, Process};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, File},
    io::Read,
    net::{Ipv4Addr, Ipv6Addr},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

pub const IDENTITIES: [(&str, &str); 6] = [
    ("CODEX_THREAD_ID", "codex"),
    ("CODEX_COMPANION_SESSION_ID", "codex"),
    ("CLAUDE_CODE_SESSION_ID", "claude"),
    ("GROK_SESSION_ID", "grok"),
    ("CODEX_SESSION_ID", "codex"),
    ("OPENCODE_SESSION_ID", "opencode"),
];

pub fn opencode_session<'a>(args: &[&'a str]) -> Option<&'a str> {
    if args.first() == Some(&"serve") {
        return None;
    }
    args.iter()
        .enumerate()
        .find_map(|(i, arg)| {
            if matches!(*arg, "--session" | "-s") {
                args.get(i + 1).copied()
            } else {
                arg.strip_prefix("--session=")
            }
        })
        .filter(|sid| !sid.is_empty())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProcStat {
    pub utime_ticks: u64,
    pub stime_ticks: u64,
    pub rss_pages: u64,
    pub threads: u64,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    pub process: Process,
    pub started_at: f64,
    pub parent: u32,
    pub connection: Option<Connection>,
    pub identities: Vec<(String, String)>,
    pub sockets: Vec<Connection>,
    #[serde(default)]
    pub socket_scan_complete: bool,
    pub multiplexed: bool,
    pub shared_parent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stat: Option<ProcStat>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    pub boot_id: String,
    pub entries: BTreeMap<u32, Entry>,
}

/// Identities the nearest owned ancestor (inclusive) inherited from its own
/// launcher. Below that owner they name the launcher, so they must not win
/// over the nearer owner; identities the owner's CLI set itself still count.
pub fn launcher_identities(
    snapshot: &Snapshot,
    pid: u32,
    owned: impl Fn(&Entry) -> bool,
) -> &[(String, String)] {
    let mut current = pid;
    let mut seen = BTreeSet::new();
    while current > 1 && seen.insert(current) {
        let Some(entry) = snapshot.entries.get(&current) else {
            break;
        };
        if entry.shared_parent {
            // A daemon's inherited launcher identity is not its clients'
            // identity. Children with a different native identity still count.
            return &entry.identities;
        }
        if owned(entry) {
            return &entry.identities;
        }
        current = entry.parent;
    }
    &[]
}

fn with_small_text<T>(path: &Path, f: impl FnOnce(&str) -> Option<T>) -> Option<T> {
    let mut file = File::open(path).ok()?;
    let mut buf = [0u8; 512];
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => return f(std::str::from_utf8(&buf[..filled]).ok()?),
            Ok(n) => filled += n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    let mut extra = buf.to_vec();
    file.read_to_end(&mut extra).ok()?;
    f(std::str::from_utf8(&extra).ok()?)
}

fn stat_at(dir: &Path, pid: u32) -> Option<(Process, u32, Option<ProcStat>)> {
    with_small_text(&dir.join("stat"), |stat| {
        let mut fields = stat.get(stat.rfind(')')? + 1..)?.split_ascii_whitespace();
        if fields.next()? == "Z" {
            return None;
        }
        let parent = fields.next()?.parse().ok()?;
        let utime = fields.nth(9)?.parse::<u64>().ok();
        let stime = fields.next()?.parse::<u64>().ok();
        let threads = fields.nth(4)?.parse::<u64>().ok();
        let start = fields.nth(1)?.parse().ok()?;
        let rss = fields.nth(1).and_then(|v| v.parse::<u64>().ok());
        let metrics = match (utime, stime, rss, threads) {
            (Some(utime_ticks), Some(stime_ticks), Some(rss_pages), Some(threads)) => {
                Some(ProcStat {
                    utime_ticks,
                    stime_ticks,
                    rss_pages,
                    threads,
                })
            }
            _ => None,
        };
        Some((Process { pid, start }, parent, metrics))
    })
}

fn identity_at(dir: &Path, pid: u32) -> Option<(Process, u32)> {
    stat_at(dir, pid).map(|(process, parent, _)| (process, parent))
}

pub fn identity(root: &Path, pid: u32) -> Option<(Process, u32)> {
    identity_at(&root.join(pid.to_string()), pid)
}

fn endpoint(raw: &str) -> Option<(String, u16)> {
    let (ip, port) = raw.split_once(':')?;
    let addr = match ip.len() {
        8 => Ipv4Addr::from(u32::from_str_radix(ip, 16).ok()?.to_ne_bytes()).to_string(),
        32 => {
            let mut bytes = [0u8; 16];
            for i in 0..4 {
                bytes[4 * i..4 * i + 4].copy_from_slice(
                    &u32::from_str_radix(&ip[8 * i..8 * i + 8], 16)
                        .ok()?
                        .to_ne_bytes(),
                );
            }
            let addr = Ipv6Addr::from(bytes);
            addr.to_ipv4_mapped()
                .map_or_else(|| addr.to_string(), |v| v.to_string())
        }
        _ => return None,
    };
    Some((addr, u16::from_str_radix(port, 16).ok()?))
}

fn socket_table(root: &Path) -> BTreeMap<u64, Connection> {
    observed_socket_table(root).0
}

fn observed_socket_table(root: &Path) -> (BTreeMap<u64, Connection>, bool) {
    let mut table = BTreeMap::new();
    let mut complete = true;
    for name in ["tcp", "tcp6"] {
        let Ok(raw) = fs::read_to_string(root.join("net").join(name)) else {
            complete = false;
            continue;
        };
        for line in raw.lines().skip(1) {
            let mut fields = line.split_ascii_whitespace();
            let (Some(_), Some(local), Some(remote), Some("01")) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let Some(inode) = fields.nth(5).and_then(|v| v.parse().ok()) else {
                continue;
            };
            let (Some((client_ip, client_port)), Some((server_ip, server_port))) =
                (endpoint(local), endpoint(remote))
            else {
                continue;
            };
            table.insert(
                inode,
                Connection {
                    client_ip,
                    client_port,
                    server_ip,
                    server_port,
                },
            );
        }
    }
    (table, complete)
}

fn unix_listeners(root: &Path) -> BTreeSet<u64> {
    fs::read_to_string(root.join("net/unix"))
        .unwrap_or_default()
        .lines()
        .skip(1)
        .filter_map(|line| {
            let mut fields = line.split_ascii_whitespace();
            (fields.nth(3) == Some("00010000"))
                .then(|| fields.nth(2)?.parse().ok())
                .flatten()
        })
        .collect()
}

pub fn collect(root: &Path) -> Snapshot {
    #[cfg(unix)]
    let uid = unsafe { libc::geteuid() };
    #[cfg(not(unix))]
    let uid = 0;
    collect_uid(root, uid)
}

struct CachedEnv {
    start: u64,
    cmd: Vec<u8>,
    connection: Option<Connection>,
    identities: Vec<(String, String)>,
}

fn live_boot_id() -> String {
    static BOOT_ID: OnceLock<String> = OnceLock::new();
    if let Some(id) = BOOT_ID.get() {
        return id.clone();
    }
    let id = fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .unwrap_or_default()
        .trim()
        .to_string();
    if !id.is_empty() {
        let _ = BOOT_ID.set(id.clone());
    }
    id
}

fn live_boot_time() -> f64 {
    static BOOT_TIME: OnceLock<f64> = OnceLock::new();
    if let Some(&time) = BOOT_TIME.get() {
        return time;
    }
    let time = fs::read_to_string("/proc/stat")
        .unwrap_or_default()
        .lines()
        .find_map(|line| {
            line.strip_prefix("btime ")
                .and_then(|value| value.parse::<f64>().ok())
        })
        .unwrap_or(0.0);
    if time > 0.0 {
        let _ = BOOT_TIME.set(time);
    }
    time
}

fn env_cache() -> &'static Mutex<HashMap<u32, CachedEnv>> {
    static CACHE: OnceLock<Mutex<HashMap<u32, CachedEnv>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn parse_environ(env: &[u8]) -> (Option<Connection>, Vec<(String, String)>) {
    let mut identities = Vec::new();
    let mut connection = None;
    for part in env.split(|v| *v == 0) {
        let Ok(part) = std::str::from_utf8(part) else {
            continue;
        };
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        if key == "SSH_CONNECTION" {
            connection = Connection::parse(value);
        }
        if let Some((_, source)) = IDENTITIES.iter().find(|(k, _)| *k == key) {
            identities.push((source.to_string(), value.to_ascii_lowercase()));
        }
    }
    identities.sort_by_key(|(source, sid)| {
        IDENTITIES
            .iter()
            .position(|(_, s)| *s == source)
            .unwrap_or(99)
            + usize::from(sid.is_empty()) * 99
    });
    (connection, identities)
}

pub fn collect_uid(root: &Path, uid: u32) -> Snapshot {
    // Only Unix compares owners; elsewhere there is no uid to match.
    #[cfg(not(unix))]
    let _ = uid;
    let live_proc = root == Path::new("/proc");
    let mut entries = BTreeMap::new();
    let (sockets, sockets_complete) = observed_socket_table(root);
    let mut namespace: Option<Option<PathBuf>> = None;
    let mut listeners: Option<BTreeSet<u64>> = None;
    let boot_id = if live_proc {
        live_boot_id()
    } else {
        fs::read_to_string(root.join("sys/kernel/random/boot_id"))
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let boot_time = if live_proc {
        live_boot_time()
    } else {
        fs::read_to_string(root.join("stat"))
            .unwrap_or_default()
            .lines()
            .find_map(|line| {
                line.strip_prefix("btime ")
                    .and_then(|value| value.parse::<f64>().ok())
            })
            .unwrap_or(0.0)
    };
    #[cfg(target_os = "linux")]
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
    #[cfg(not(target_os = "linux"))]
    let ticks = 100.0;
    let Ok(dirs) = fs::read_dir(root) else {
        return Snapshot { boot_id, entries };
    };
    for dir in dirs.flatten() {
        let Ok(pid) = dir.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if dir.metadata().ok().map(|m| m.uid()) != Some(uid) {
                continue;
            }
        }
        let path = dir.path();
        let Some((process, parent)) = identity_at(&path, pid) else {
            continue;
        };
        let cmd = fs::read(path.join("cmdline")).unwrap_or_default();
        let cached_env = if live_proc {
            env_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&pid)
                .filter(|c| c.start == process.start && c.cmd == cmd)
                .map(|c| (c.connection.clone(), c.identities.clone()))
        } else {
            None
        };
        let (connection, identities) = match cached_env {
            Some(hit) => hit,
            None => match fs::read(path.join("environ")) {
                Ok(env) => {
                    let (connection, identities) = parse_environ(&env);
                    if live_proc {
                        env_cache()
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(
                                pid,
                                CachedEnv {
                                    start: process.start,
                                    cmd: cmd.clone(),
                                    connection: connection.clone(),
                                    identities: identities.clone(),
                                },
                            );
                    }
                    (connection, identities)
                }
                Err(_) => (None, Vec::new()),
            },
        };
        let mut args = cmd
            .split(|v| *v == 0)
            .filter_map(|v| std::str::from_utf8(v).ok());
        let name = args.next().unwrap_or("").rsplit('/').next().unwrap_or("");
        let args: Vec<_> = args.collect();
        let started_at = boot_time + process.start as f64 / ticks;
        let mut entry = Entry {
            process,
            started_at,
            parent,
            connection,
            identities,
            sockets: Vec::new(),
            socket_scan_complete: false,
            multiplexed: args.iter().any(|a| {
                *a == "-M" || a.contains("ControlMaster=yes") || a.contains("ControlMaster=auto")
            }),
            shared_parent: name.starts_with("tmux")
                || name == "sdkhost"
                || (name == "codex" && args.first() == Some(&"app-server"))
                || (name == "opencode" && args.first() == Some(&"serve")),
            stat: None,
        };
        if name == "ssh"
            && let Ok(fds) = fs::read_dir(path.join("fd"))
        {
            let namespace =
                namespace.get_or_insert_with(|| fs::read_link(root.join("self/ns/net")).ok());
            let listeners = listeners.get_or_insert_with(|| unix_listeners(root));
            let mut inodes = BTreeSet::new();
            entry.socket_scan_complete = sockets_complete
                && namespace.is_some()
                && fs::read_link(path.join("ns/net")).ok().as_ref() == namespace.as_ref();
            for fd in fds {
                let Ok(fd) = fd else {
                    entry.socket_scan_complete = false;
                    continue;
                };
                let Ok(target) = fs::read_link(fd.path()) else {
                    entry.socket_scan_complete = false;
                    continue;
                };
                let target = target.to_string_lossy();
                if let Some(inode) = target
                    .strip_prefix("socket:[")
                    .and_then(|s| s.strip_suffix(']'))
                    .and_then(|v| v.parse::<u64>().ok())
                {
                    inodes.insert(inode);
                }
            }
            entry.multiplexed |= inodes.iter().any(|i| listeners.contains(i));
            entry.sockets = inodes
                .iter()
                .filter_map(|i| sockets.get(i).cloned())
                .collect();
        }
        // /proc is not an atomic snapshot. Discard a process that exited or
        // changed identity while its environment and descriptors were read.
        if let Some((current, _, stat)) = stat_at(&path, pid)
            && current == entry.process
        {
            entry.stat = stat;
            entries.insert(pid, entry);
        }
    }
    if live_proc {
        env_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|pid, _| entries.contains_key(pid));
    }
    Snapshot { boot_id, entries }
}

/// Match a direct local HTTP client's live socket, never a forwarded address.
/// Return exact process incarnations so callers can recheck after attribution.
pub fn local_socket_owners(
    root: &Path,
    peer: std::net::SocketAddr,
    snapshot: &Snapshot,
) -> Vec<Process> {
    let ip = match peer.ip() {
        std::net::IpAddr::V6(ip) => ip
            .to_ipv4_mapped()
            .map_or_else(|| ip.to_string(), |ip| ip.to_string()),
        ip => ip.to_string(),
    };
    let inodes: BTreeSet<_> = socket_table(root)
        .into_iter()
        .filter(|(_, socket)| socket.client_ip == ip && socket.client_port == peer.port())
        .map(|(inode, _)| inode)
        .collect();
    if inodes.is_empty() {
        return vec![];
    }
    snapshot
        .entries
        .values()
        .filter_map(|entry| {
            let holds = fs::read_dir(root.join(entry.process.pid.to_string()).join("fd"))
                .into_iter()
                .flatten()
                .flatten()
                .any(|fd| {
                    fs::read_link(fd.path())
                        .ok()
                        .and_then(|target| {
                            target
                                .to_str()?
                                .strip_prefix("socket:[")?
                                .strip_suffix(']')?
                                .parse::<u64>()
                                .ok()
                        })
                        .is_some_and(|inode| inodes.contains(&inode))
                });
            (holds && identity(root, entry.process.pid).is_some_and(|(p, _)| p == entry.process))
                .then(|| entry.process.clone())
        })
        .collect()
}
