//! Windows CLI observations. Only same-user native CLI images may supply
//! evidence. Persist no prompts, command lines, environment or file contents.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::OpenOptions,
    mem::size_of,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr,
    sync::Arc,
    time::Instant,
};
use windows_sys::Wdk::{
    Storage::FileSystem::{FileProcessIdsUsingFileInformation, NtQueryInformationFile},
    System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_NO_MORE_FILES, GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
        STATUS_BUFFER_OVERFLOW, STATUS_BUFFER_TOO_SMALL, STATUS_INFO_LENGTH_MISMATCH,
        UNICODE_STRING, WAIT_OBJECT_0,
    },
    Storage::FileSystem::{
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        IO::IO_STATUS_BLOCK,
        Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
            QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
        },
    },
    UI::Shell::CommandLineToArgvW,
};

use super::{
    ProcTree, Scan, ScanError, SessionRoots, SessionRow,
    kill::{KillError, KillOutcome},
    matchers::build_identity_key,
    scan::ScanStats,
};
use crate::runtime::process::windows::identity;

fn open(pid: u32, extra: u32) -> Option<OwnedHandle> {
    // SAFETY: no inherited handle. The returned handle is owned exactly once.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | extra, 0, pid) };
    (!handle.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn image(process: HANDLE) -> Option<String> {
    let mut path = vec![0u16; 32768];
    let mut len = path.len() as u32;
    // SAFETY: capacity is passed in WCHARs, success returns the used count.
    if unsafe { QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len) } == 0 {
        return None;
    }
    let text = String::from_utf16_lossy(path.get(..len as usize)?);
    Some(Path::new(&text).file_stem()?.to_str()?.to_ascii_lowercase())
}

fn arguments(handle: HANDLE) -> Option<Vec<String>> {
    let mut needed = 0;
    // SAFETY: the initial null-buffer query only reports the space required.
    unsafe {
        NtQueryInformationProcess(
            handle,
            ProcessCommandLineInformation,
            ptr::null_mut(),
            0,
            &mut needed,
        );
    }
    if (needed as usize) < size_of::<UNICODE_STRING>() {
        return None;
    }
    let mut storage = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
    let mut used = 0;
    // SAFETY: storage is pointer-aligned and has at least 'needed' bytes.
    if unsafe {
        NtQueryInformationProcess(
            handle,
            ProcessCommandLineInformation,
            storage.as_mut_ptr().cast(),
            needed,
            &mut used,
        )
    } < 0
        || used > needed
        || (used as usize) < size_of::<UNICODE_STRING>()
    {
        return None;
    }
    // SAFETY: the header fits. Check that its inline text is in the same allocation.
    let line = unsafe { &*storage.as_ptr().cast::<UNICODE_STRING>() };
    let offset = (line.Buffer as usize).checked_sub(storage.as_ptr() as usize)?;
    if line.Length == 0
        || line.Length % 2 != 0
        || offset % 2 != 0
        || offset.checked_add(line.Length as usize)? > used as usize
    {
        return None;
    }
    // SAFETY: validated UTF-16 address and length; append our own terminator.
    let mut text =
        unsafe { std::slice::from_raw_parts(line.Buffer, line.Length as usize / 2) }.to_vec();
    text.push(0);
    let mut count = 0;
    // SAFETY: CommandLineToArgvW returns 'count' null-terminated strings in one LocalFree block.
    let argv = unsafe { CommandLineToArgvW(text.as_ptr(), &mut count) };
    if argv.is_null() {
        return None;
    }
    let mut args = Vec::new();
    unsafe {
        for i in 0..count {
            let start = *argv.add(i as usize);
            let mut len = 0;
            while *start.add(len) != 0 {
                len += 1;
            }
            args.push(String::from_utf16_lossy(std::slice::from_raw_parts(
                start, len,
            )));
        }
        LocalFree(argv.cast());
    }
    Some(args)
}

fn family(name: &str) -> Option<&'static str> {
    match name {
        "codex" => Some("codex"),
        "claude" => Some("claude"),
        "grok" => Some("grok"),
        "agy" => Some("agy"),
        "droid" => Some("droid"),
        "codebuddy" | "cbc" => Some("codebuddy"),
        "omp" => Some("omp"),
        "opencode" => Some("opencode"),
        "kiro-cli" => Some("kiro"),
        _ => None,
    }
}

enum Role<'a> {
    Cli(Option<&'a str>),
    CodexServer,
}

// Keep argument boundaries: a pasted "resume <id>" prompt, a --config value,
// and text following -- are not session selectors. Never claim a shared daemon.
fn selector<'a>(source: &str, args: &'a [String]) -> Result<Role<'a>, ()> {
    let mut words = args.iter().skip(1).map(String::as_str);
    let mut sid = None;
    while let Some(word) = words.next() {
        if word == "--" {
            break;
        }
        let (flag, value) = word
            .split_once('=')
            .map_or((word, None), |(k, v)| (k, Some(v)));
        if source == "codex" && matches!(flag, "app-server" | "--app-server") {
            return Ok(Role::CodexServer);
        }
        if matches!(
            flag,
            "app-server"
                | "daemon"
                | "agent-host"
                | "serve"
                | "acp"
                | "server"
                | "mcp-server"
                | "update"
                | "login"
                | "leader"
                | "--app-server"
                | "--remote"
                | "--listen"
        ) {
            return Err(());
        }
        if flag == "chat" && source == "kiro" {
            continue;
        }
        if flag == "resume" && source == "codex" {
            return Ok(Role::Cli(words.next().filter(|s| !s.starts_with('-'))));
        }
        if !word.starts_with('-') {
            break;
        }
        if matches!(flag, "--resume" | "--resume-id" | "--session-id")
            || (flag == "--conversation" && source == "agy")
            || (flag == "--session" && source == "opencode")
            || (flag == "-r" && matches!(source, "claude" | "agy" | "omp"))
        {
            if sid.is_some() {
                return Err(());
            }
            sid = value
                .or_else(|| words.next())
                .filter(|s| !s.is_empty() && !s.starts_with('-'));
        } else if matches!(
            flag,
            "-c" | "--config"
                | "-m"
                | "--model"
                | "--effort"
                | "-C"
                | "--cd"
                | "--add-dir"
                | "--sandbox"
                | "-s"
                | "--profile"
                | "-p"
                | "--ask-for-approval"
                | "-a"
                | "--enable"
                | "--disable"
                | "--agent"
        ) && value.is_none()
        {
            words.next();
        }
    }
    Ok(Role::Cli(sid))
}

// Query one exact file from the index without reading it or following
// arbitrary process handles. No directory traversal and no exclusive lock.
fn holders(path: &Path) -> Vec<u32> {
    let Ok(file) = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(path)
    else {
        return Vec::new();
    };
    let mut buf = vec![0usize; 16];
    loop {
        let mut iosb = IO_STATUS_BLOCK::default();
        let Ok(bytes) = u32::try_from(std::mem::size_of_val(buf.as_slice())) else {
            return Vec::new();
        };
        // SAFETY: the synchronous file handle and output slice live across this call.
        let status = unsafe {
            NtQueryInformationFile(
                file.as_raw_handle(),
                &mut iosb,
                buf.as_mut_ptr().cast(),
                bytes,
                FileProcessIdsUsingFileInformation,
            )
        };
        if matches!(
            status,
            STATUS_BUFFER_OVERFLOW | STATUS_BUFFER_TOO_SMALL | STATUS_INFO_LENGTH_MISMATCH
        ) {
            let count = buf[0] as u32 as usize;
            if count < buf.len() {
                return Vec::new();
            }
            buf.resize(count + 1, 0);
            continue;
        }
        // ULONG count followed by aligned ULONG_PTR process IDs.
        let count = buf[0] as u32 as usize;
        if status != 0 || count >= buf.len() {
            return Vec::new();
        }
        return buf[1..=count]
            .iter()
            .filter_map(|p| u32::try_from(*p).ok())
            .collect();
    }
}

fn session_files(row: &SessionRow, roots: &SessionRoots) -> Vec<PathBuf> {
    if row.sid.is_empty() || row.sid.contains(['/', '\\', ':']) {
        return Vec::new();
    }
    let path = Path::new(&row.path);
    match row.source.as_str() {
        "codex" | "claude" | "droid" | "omp"
            if path.is_absolute() && row.path.ends_with(".jsonl") =>
        {
            vec![path.to_owned()]
        }
        "grok" if path.is_absolute() => {
            let mut files = vec![if path.ends_with("events.jsonl") {
                path.to_owned()
            } else {
                path.join("events.jsonl")
            }];
            if let Some(home) = &roots.grok_agent_host {
                files.push(
                    home.join("session-leases")
                        .join(format!("{}.lock", row.sid)),
                );
            }
            files
        }
        "agy" => roots
            .agy_dirs()
            .map(|(chat, presence)| {
                vec![
                    presence.join(format!("{}.lock", row.sid)),
                    chat.join(format!("{}.db", row.sid)),
                ]
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

pub(super) fn collect(rows: &[SessionRow], roots: &SessionRoots) -> Result<Scan, ScanError> {
    let started = Instant::now();
    let mut entries = BTreeMap::new();
    let mut candidates = BTreeMap::new();
    let mut servers = BTreeSet::new();
    // SAFETY: ToolHelp returns a snapshot with an independent owned handle.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(ScanError::Failed);
    }
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut item = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: the entry is sized and the snapshot stays open throughout enumeration.
    let mut ok = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut item) };
    while ok != 0 {
        let pid = item.th32ProcessID;
        if pid != 0
            && let Some(handle) = open(pid, 0)
        {
            let handle = handle.as_raw_handle();
            let end = item
                .szExeFile
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(item.szExeFile.len());
            let name = String::from_utf16_lossy(&item.szExeFile[..end]).to_ascii_lowercase();
            let name = name.strip_suffix(".exe").unwrap_or(&name);
            if let Ok(id) = identity(handle, pid, true) {
                entries.insert(
                    pid,
                    (name.to_owned(), item.th32ParentProcessID, id.start_time.0),
                );
                if let Some(source) = family(name)
                    && image(handle).as_deref() == Some(name)
                    && let Some(args) = arguments(handle)
                    && let Ok(role) = selector(source, &args)
                {
                    match role {
                        Role::CodexServer => {
                            servers.insert(pid);
                        }
                        Role::Cli(sid) => {
                            candidates.insert(pid, (source, sid.map(str::to_owned)));
                        }
                    }
                }
            }
        }
        ok = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut item) };
    }
    // SAFETY: read the error immediately following enumeration.
    if unsafe { GetLastError() } != ERROR_NO_MORE_FILES {
        return Err(ScanError::Failed);
    }
    let tree = Arc::new(ProcTree::windows(&entries));
    candidates.retain(|pid, _| !tree.is_sdkhost_descendant(*pid));
    // Windows parents are same-user, creation-time checked. Never infer
    // ownership from a Desktop window, a SID or an app-server alone.
    servers.retain(|&pid| {
        if tree.is_sdkhost_descendant(pid) {
            return false;
        }
        let mut current = pid;
        for _ in 0..2 {
            let Some(parent) = tree.parent(current) else {
                return false;
            };
            current = parent.ppid;
            match entries.get(&current).map(|e| e.0.as_str()) {
                Some("chatgpt") => return true,
                Some("skydive") => continue,
                _ => return false,
            }
        }
        false
    });
    let mut sids: BTreeMap<String, BTreeSet<i64>> = BTreeMap::new();
    let mut held = BTreeSet::new();
    let mut desktop = BTreeSet::new();
    let mut paths = BTreeMap::<String, BTreeSet<i64>>::new();
    let files: Vec<_> = rows
        .iter()
        .filter(|row| {
            (row.source == "codex" && !servers.is_empty())
                || candidates.values().any(|(source, _)| *source == row.source)
        })
        .flat_map(|row| {
            session_files(row, roots)
                .into_iter()
                .map(move |path| (row, path))
        })
        .collect();
    // FileProcessIdsUsingFileInformation can wait tens of ms per file.
    // Parallelize only these independent queries, never the identity checks.
    let mut observations = vec![Vec::new(); files.len()];
    let chunk = files.len().div_ceil(6).max(1);
    std::thread::scope(|scope| {
        for (batch, result) in files.chunks(chunk).zip(observations.chunks_mut(chunk)) {
            scope.spawn(move || {
                for ((_, path), slot) in batch.iter().zip(result) {
                    *slot = holders(path);
                }
            });
        }
    });
    for ((row, _), owners) in files.into_iter().zip(observations) {
        for pid in owners {
            let shared = row.source == "codex" && servers.contains(&pid);
            if !shared
                && !candidates
                    .get(&pid)
                    .is_some_and(|(source, _)| *source == row.source)
            {
                continue;
            }
            let Some(handle) = open(pid, 0) else { continue };
            if !identity(handle.as_raw_handle(), pid, true)
                .is_ok_and(|id| Some(id.start_time.0) == tree.start_ticks_of(pid))
            {
                continue;
            }
            if shared {
                desktop.insert(row.uid.clone());
                continue;
            }
            held.insert(pid);
            // Several Codex files may have the same SID. A file handle
            // identifies only this path, never the other copies.
            if row.source != "codex" {
                sids.entry(row.identity_key().to_owned())
                    .or_default()
                    .insert(i64::from(pid));
            }
            if !row.path.is_empty()
                && matches!(
                    row.source.as_str(),
                    "codex" | "grok" | "claude" | "droid" | "omp"
                )
            {
                paths
                    .entry(row.path.clone())
                    .or_default()
                    .insert(i64::from(pid));
            }
        }
    }
    // Once the TUI has opened a different rollout (/new, fork), a stale
    // resume argument must not attach the original session to that TUI.
    for (&pid, (source, sid)) in &candidates {
        if !held.contains(&pid)
            && let Some(sid) = sid
            && (*source != "codex"
                || rows
                    .iter()
                    .filter(|row| row.source == "codex" && row.sid.eq_ignore_ascii_case(sid))
                    .take(2)
                    .count()
                    <= 1)
        {
            sids.entry(build_identity_key(source, sid).into_string())
                .or_default()
                .insert(i64::from(pid));
        }
    }
    Ok(Scan {
        stats: ScanStats {
            processes: entries.len(),
            matched: sids.len()
                + desktop.len()
                + rows
                    .iter()
                    .filter(|r| r.source == "codex" && paths.contains_key(&r.path))
                    .count(),
            elapsed_ms: started.elapsed().as_millis() as u64,
        },
        desktop,
        sids,
        paths,
        tree,
        completed: Instant::now(),
        bare_claude: Default::default(),
        bare_droid: Default::default(),
        opencode: Default::default(),
        kiro_acp: Default::default(),
    })
}

/// A stop request carries the same immutable observation used by the SID
/// matcher. Open every exact CLI instance and validate its owner and birth
/// time before stopping any. Do not signal a console, parent, tree or daemon.
pub(super) fn stop(scan: &Scan, pids: &[i64]) -> Result<KillOutcome, KillError> {
    let mut targets = Vec::new();
    for &pid in pids {
        let pid = u32::try_from(pid).map_err(|_| KillError::IdentityMismatch)?;
        if pid == 0
            || pid == std::process::id()
            || scan.tree.is_sdkhost_descendant(pid)
            || !scan
                .sids
                .values()
                .chain(scan.paths.values())
                .any(|owners| owners.contains(&i64::from(pid)))
        {
            return Err(KillError::IdentityMismatch);
        }
        let process = open(pid, PROCESS_TERMINATE | PROCESS_SYNCHRONIZE)
            .ok_or(KillError::IdentityMismatch)?;
        let h = process.as_raw_handle();
        let id = identity(h, pid, true).map_err(|_| KillError::IdentityMismatch)?;
        if Some(id.start_time.0) != scan.tree.start_ticks_of(pid)
            || image(h).as_deref().and_then(family).is_none()
        {
            return Err(KillError::IdentityMismatch);
        }
        targets.push((pid, process));
    }
    let mut result = KillOutcome::default();
    for (pid, process) in targets {
        // SAFETY: the handle remains open from validation through confirmed
        // exit. No name or PID based lookup occurs between these operations.
        let h = process.as_raw_handle();
        if unsafe { TerminateProcess(h, 1) } != 0
            && unsafe { WaitForSingleObject(h, 6000) } == WAIT_OBJECT_0
        {
            result.killed.push(pid);
        } else {
            result.remaining.push(pid);
        }
    }
    Ok(result)
}
