//! Process identity evidence for host-managed instances.
//!
//! Linux reads only the `/proc/<pid>/stat` entries named by an already verified
//! host record (its child and the host itself), plus `/proc/stat` and
//! `/proc/self/auxv` for the boot clock. Nothing enumerates `/proc`, sends a
//! signal, or reads a process owned by another user.
//!
//! Windows opens the named PID with `PROCESS_QUERY_LIMITED_INFORMATION` only
//! and takes the kernel's creation `FILETIME` from `GetProcessTimes` as the
//! start time; the owner check compares the process token's user SID with this
//! service's own. Nothing enumerates the process table, and an exited process
//! whose PID is still reserved by an open handle (our own retained `Child`
//! included) reads as `not_visible`, exactly like a vanished `/proc/<pid>`.
//!
//! macOS asks libproc for the named PID's `proc_bsdinfo` (the query behind
//! `ps`) and takes its epoch-relative start stamp in microseconds; the owner
//! check compares the effective uid with this service's own. A zombie reads as
//! `not_visible` like a Linux `Z` state.
//!
//! Other platforms return a typed `unsupported_platform` reason: absence of a
//! process table is never an exit.

use serde::Serialize;

/// Kernel start time in platform ticks: Linux clock ticks after boot
/// (`/proc/<pid>/stat` field 22), Windows 100 ns `FILETIME` units after the
/// Unix epoch (`GetProcessTimes` creation time). Exact for the life of the
/// process. Identities are compared in ticks, never in converted wall-clock
/// seconds: the reported boot timestamp itself can move by a second under
/// clock adjustments while the ticks of a live process never change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct StartTime(pub u64);

/// One process incarnation. A reused PID has a different start time and is
/// therefore a different process, whatever a stale record claims.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub start_time: StartTime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityFailure {
    /// No process table support on this target; nothing is inferred.
    UnsupportedPlatform,
    /// `/proc/<pid>` does not exist, or the Windows PID names no running
    /// process. On its own this is not proof of exit.
    NotVisible,
    /// The process exists but could not be read (or opened).
    Unreadable,
    /// The process belongs to another user; it is never read.
    NotOwned,
    /// The stat line did not parse, names a different PID, or the PID is 0.
    Malformed,
    /// The PID now carries a different start time: a different process.
    Mismatch,
    /// The PID started after the host record was written: a reused PID.
    StartedAfterRecord,
}

impl ProcessIdentity {
    /// Parse one `/proc/<pid>/stat` line. `comm` may contain spaces and
    /// parentheses, so fields are located after the last `)`.
    pub fn parse_stat(expected_pid: u32, stat: &str) -> Result<Self, IdentityFailure> {
        Self::parse_stat_with_state(expected_pid, stat).map(|(identity, _)| identity)
    }

    /// Parse one `/proc/<pid>/stat` line alongside field 3 (process state).
    pub fn parse_stat_with_state(
        expected_pid: u32,
        stat: &str,
    ) -> Result<(Self, char), IdentityFailure> {
        let open = stat.find(" (").ok_or(IdentityFailure::Malformed)?;
        let pid: u32 = stat[..open]
            .trim()
            .parse()
            .map_err(|_| IdentityFailure::Malformed)?;
        if pid != expected_pid {
            return Err(IdentityFailure::Malformed);
        }
        let close = stat.rfind(')').ok_or(IdentityFailure::Malformed)?;
        if close < open {
            return Err(IdentityFailure::Malformed);
        }
        // Field 3 (state) is the first token after `)`; field 22 is starttime.
        let mut fields = stat[close + 1..].split_ascii_whitespace();
        let state = fields
            .next()
            .and_then(|token| token.chars().next())
            .ok_or(IdentityFailure::Malformed)?;
        let start = fields
            .nth(18)
            .ok_or(IdentityFailure::Malformed)?
            .parse::<u64>()
            .map_err(|_| IdentityFailure::Malformed)?;
        Ok((
            Self {
                pid,
                start_time: StartTime(start),
            },
            state,
        ))
    }

    /// Exact comparison against a previously captured incarnation.
    pub fn verify(&self, observed: &Self) -> Result<(), IdentityFailure> {
        if self == observed {
            Ok(())
        } else {
            Err(IdentityFailure::Mismatch)
        }
    }
}

/// Clock for turning start ticks into legacy Unix seconds: Linux ticks are
/// counted from `boot_time` at `AT_CLKTCK` per second; Windows ticks are
/// counted from the Unix epoch itself (`boot_time` 0) at `FILETIME_PER_SECOND`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcClock {
    pub boot_time: u64,
    pub ticks_per_second: u64,
}

impl ProcClock {
    #[cfg(target_os = "linux")]
    pub const AT_CLKTCK: usize = 17;
    pub const DEFAULT_TICKS: u64 = 100;
    /// 100 ns `FILETIME` units per second.
    #[cfg(windows)]
    pub const FILETIME_PER_SECOND: u64 = 10_000_000;
    /// macOS `proc_bsdinfo` start stamps are microseconds since the epoch.
    #[cfg(target_os = "macos")]
    pub const MICROS_PER_SECOND: u64 = 1_000_000;

    pub fn unix_seconds(&self, start: StartTime) -> f64 {
        let seconds = self.boot_time as f64 + start.0 as f64 / self.ticks_per_second.max(1) as f64;
        (seconds * 100.0).round() / 100.0
    }

    /// `btime` from `/proc/stat`.
    pub fn parse_boot_time(proc_stat: &str) -> Option<u64> {
        proc_stat
            .lines()
            .find_map(|line| line.strip_prefix("btime "))
            .and_then(|value| value.trim().parse().ok())
    }

    /// `AT_CLKTCK` from the ELF auxiliary vector of this process, the same
    /// source glibc's `sysconf(_SC_CLK_TCK)` uses. No entry means the default.
    #[cfg(target_os = "linux")]
    pub fn parse_auxv(bytes: &[u8]) -> u64 {
        let width = std::mem::size_of::<usize>();
        bytes
            .chunks_exact(width * 2)
            .map(|pair| {
                let key = usize::from_ne_bytes(pair[..width].try_into().expect("width"));
                let value = usize::from_ne_bytes(pair[width..].try_into().expect("width"));
                (key, value)
            })
            .take_while(|(key, _)| *key != 0)
            .find(|(key, _)| *key == Self::AT_CLKTCK)
            .map(|(_, value)| value as u64)
            .filter(|value| *value > 0)
            .unwrap_or(Self::DEFAULT_TICKS)
    }

    /// Latest start (in ticks) a process may have if it was already running
    /// when a record stamped `created` (Unix seconds). Second rounding and boot
    /// clock jitter get a fixed slack; a later start means a reused PID.
    pub fn latest_start_for(&self, created: u64, slack_seconds: u64) -> StartTime {
        let seconds = (created + slack_seconds).saturating_sub(self.boot_time);
        StartTime(seconds.saturating_mul(self.ticks_per_second))
    }
}

#[cfg(target_os = "linux")]
pub const PLATFORM: &str = "linux_proc";
#[cfg(windows)]
pub const PLATFORM: &str = "windows_process_times";
#[cfg(target_os = "macos")]
pub const PLATFORM: &str = "macos_proc_pidinfo";
#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
pub const PLATFORM: &str = "unsupported";

#[cfg(target_os = "linux")]
pub async fn load_clock() -> Option<ProcClock> {
    static TICKS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let stat = tokio::fs::read_to_string("/proc/stat").await.ok()?;
    let boot_time = ProcClock::parse_boot_time(&stat)?;
    let ticks_per_second = *TICKS.get_or_init(|| {
        std::fs::read("/proc/self/auxv")
            .map(|bytes| ProcClock::parse_auxv(&bytes))
            .unwrap_or(ProcClock::DEFAULT_TICKS)
    });
    Some(ProcClock {
        boot_time,
        ticks_per_second,
    })
}

/// Windows start times are already epoch-relative `FILETIME` ticks.
#[cfg(windows)]
pub async fn load_clock() -> Option<ProcClock> {
    Some(ProcClock {
        boot_time: 0,
        ticks_per_second: ProcClock::FILETIME_PER_SECOND,
    })
}

/// macOS start times are epoch-relative microseconds (`pbi_start_tvsec` /
/// `pbi_start_tvusec` of `PROC_PIDTBSDINFO`).
#[cfg(target_os = "macos")]
pub async fn load_clock() -> Option<ProcClock> {
    Some(ProcClock {
        boot_time: 0,
        ticks_per_second: ProcClock::MICROS_PER_SECOND,
    })
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
pub async fn load_clock() -> Option<ProcClock> {
    None
}

/// Read one named process. `check_owner` additionally refuses a process whose
/// `/proc/<pid>` directory is owned by a different user than this service.
#[cfg(target_os = "linux")]
pub async fn observe(pid: u32, check_owner: bool) -> Result<ProcessIdentity, IdentityFailure> {
    observe_linux(pid, check_owner).map(|(identity, _)| identity)
}

/// Read one named process and whether its kernel state is stopped (`T`/`t`).
#[cfg(target_os = "linux")]
pub async fn observe_with_frozen(
    pid: u32,
    check_owner: bool,
) -> Result<(ProcessIdentity, bool), IdentityFailure> {
    observe_linux(pid, check_owner)
}

#[cfg(target_os = "linux")]
fn observe_linux(pid: u32, check_owner: bool) -> Result<(ProcessIdentity, bool), IdentityFailure> {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;

    if pid == 0 {
        return Err(IdentityFailure::Malformed);
    }
    if check_owner {
        let owner = std::fs::metadata(format!("/proc/{pid}"))
            .map_err(io_failure)?
            .uid();
        // SAFETY: plain libc query without side effects.
        let own = unsafe { libc::geteuid() };
        if owner != own {
            return Err(IdentityFailure::NotOwned);
        }
    }
    let mut file = std::fs::File::open(format!("/proc/{pid}/stat")).map_err(io_failure)?;
    let mut stack = [0u8; 512];
    let mut used = 0;
    while used < stack.len() {
        match file.read(&mut stack[used..]) {
            Ok(0) => break,
            Ok(n) => used += n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(io_failure(error)),
        }
    }
    let overflow = if used == stack.len() {
        let mut extra = Vec::new();
        file.read_to_end(&mut extra).map_err(io_failure)?;
        if extra.is_empty() {
            None
        } else {
            let mut full = Vec::with_capacity(stack.len() + extra.len());
            full.extend_from_slice(&stack);
            full.extend_from_slice(&extra);
            Some(full)
        }
    } else {
        None
    };
    let bytes = overflow.as_deref().unwrap_or(&stack[..used]);
    let stat = std::str::from_utf8(bytes).map_err(|_| IdentityFailure::Malformed)?;
    let (identity, state) = ProcessIdentity::parse_stat_with_state(pid, stat)?;
    Ok((identity, matches!(state, 'T' | 't')))
}

#[cfg(not(target_os = "linux"))]
pub async fn observe_with_frozen(
    pid: u32,
    check_owner: bool,
) -> Result<(ProcessIdentity, bool), IdentityFailure> {
    observe(pid, check_owner)
        .await
        .map(|identity| (identity, false))
}

#[cfg(target_os = "linux")]
fn io_failure(error: std::io::Error) -> IdentityFailure {
    if error.kind() == std::io::ErrorKind::NotFound {
        IdentityFailure::NotVisible
    } else {
        IdentityFailure::Unreadable
    }
}

/// Read one named process through a query-only handle. `check_owner`
/// additionally refuses a process whose token user SID differs from ours; a
/// token that cannot be opened or compared is refused too, never passed.
#[cfg(windows)]
pub async fn observe(pid: u32, check_owner: bool) -> Result<ProcessIdentity, IdentityFailure> {
    // Four fast kernel queries on one handle; nothing here blocks or waits.
    windows::observe(pid, check_owner)
}

/// Read one named process through `proc_pidinfo(PROC_PIDTBSDINFO)`, the
/// libproc query behind `ps`. `check_owner` additionally refuses a process
/// whose effective uid differs from ours.
#[cfg(target_os = "macos")]
pub async fn observe(pid: u32, check_owner: bool) -> Result<ProcessIdentity, IdentityFailure> {
    // One kernel query, no handle, nothing blocks or waits.
    macos::observe(pid, check_owner)
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
pub async fn observe(_pid: u32, _check_owner: bool) -> Result<ProcessIdentity, IdentityFailure> {
    Err(IdentityFailure::UnsupportedPlatform)
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{IdentityFailure, ProcessIdentity, StartTime};

    pub(super) fn observe(pid: u32, check_owner: bool) -> Result<ProcessIdentity, IdentityFailure> {
        if pid == 0 || pid > i32::MAX as u32 {
            return Err(IdentityFailure::Malformed);
        }
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: the buffer is exactly one proc_bsdinfo; libproc writes at
        // most `size` bytes and reports how many it filled.
        let written = unsafe {
            libc::proc_pidinfo(
                pid as libc::c_int,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if written <= 0 {
            return Err(match std::io::Error::last_os_error().raw_os_error() {
                // The documented result for a PID that names no process.
                Some(libc::ESRCH) => IdentityFailure::NotVisible,
                // The kernel refuses another user's (or a protected) process
                // outright; that is the owner check answered by the kernel.
                Some(libc::EPERM) if check_owner => IdentityFailure::NotOwned,
                _ => IdentityFailure::Unreadable,
            });
        }
        if written != size {
            return Err(IdentityFailure::Unreadable);
        }
        // SAFETY: the kernel filled the whole structure (`written == size`).
        let info = unsafe { info.assume_init() };
        if info.pbi_pid != pid {
            return Err(IdentityFailure::Malformed);
        }
        if info.pbi_status == libc::SZOMB {
            // Reaped-in-waiting: as gone as a vanished /proc entry.
            return Err(IdentityFailure::NotVisible);
        }
        // SAFETY: plain libc query without side effects.
        if check_owner && info.pbi_uid != unsafe { libc::geteuid() } {
            return Err(IdentityFailure::NotOwned);
        }
        let start = info
            .pbi_start_tvsec
            .checked_mul(1_000_000)
            .and_then(|micros| micros.checked_add(info.pbi_start_tvusec))
            .ok_or(IdentityFailure::Malformed)?;
        Ok(ProcessIdentity {
            pid,
            start_time: StartTime(start),
        })
    }
}

#[cfg(windows)]
pub(crate) mod windows {
    use super::{IdentityFailure, ProcessIdentity, StartTime};
    use std::ptr;
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, FILETIME, GetLastError,
            HANDLE, STILL_ACTIVE,
        },
        Security::{EqualSid, GetTokenInformation, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser},
        System::Threading::{
            GetCurrentProcess, GetExitCodeProcess, GetProcessTimes, OpenProcess, OpenProcessToken,
            PROCESS_QUERY_LIMITED_INFORMATION,
        },
    };

    /// 100 ns intervals between 1601-01-01 (`FILETIME` zero) and 1970-01-01.
    const EPOCH_OFFSET: u64 = 116_444_736_000_000_000;

    struct Handle(HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the handle was returned open by OpenProcess or
            // OpenProcessToken and is closed exactly once here.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// `TOKEN_USER` plus its trailing SID, kept alive for `EqualSid`.
    struct TokenUserBuffer(Vec<u64>);
    impl TokenUserBuffer {
        fn read(token: HANDLE) -> Result<Self, IdentityFailure> {
            let mut needed = 0u32;
            // SAFETY: a zero-length query only reports the required size.
            unsafe { GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut needed) };
            let words = (needed as usize).div_ceil(std::mem::size_of::<u64>());
            if needed == 0 || words == 0 || needed > 64 * 1024 {
                return Err(IdentityFailure::Unreadable);
            }
            let mut buffer = vec![0u64; words];
            let mut written = 0u32;
            // SAFETY: the buffer is 8-byte aligned (TOKEN_USER holds a
            // pointer) and at least `needed` bytes long.
            let ok = unsafe {
                GetTokenInformation(
                    token,
                    TokenUser,
                    buffer.as_mut_ptr().cast(),
                    needed,
                    &mut written,
                )
            };
            if ok == 0 || written as usize > words * std::mem::size_of::<u64>() {
                return Err(IdentityFailure::Unreadable);
            }
            Ok(Self(buffer))
        }
        fn sid(&self) -> PSID {
            // SAFETY: `read` filled the buffer with a TOKEN_USER whose Sid
            // pointer refers into this same buffer, which is still alive.
            unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
        }
    }

    fn token_user(
        process: HANDLE,
        denied: IdentityFailure,
    ) -> Result<TokenUserBuffer, IdentityFailure> {
        let mut token: HANDLE = ptr::null_mut();
        // SAFETY: `process` is an open handle; `token` receives a new handle.
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
            // SAFETY: plain thread-local error read.
            return Err(if unsafe { GetLastError() } == ERROR_ACCESS_DENIED {
                denied
            } else {
                IdentityFailure::Unreadable
            });
        }
        let token = Handle(token);
        TokenUserBuffer::read(token.0)
    }

    fn filetime(value: FILETIME) -> u64 {
        (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime)
    }

    pub(super) fn observe(pid: u32, check_owner: bool) -> Result<ProcessIdentity, IdentityFailure> {
        if pid == 0 {
            return Err(IdentityFailure::Malformed);
        }
        // SAFETY: plain Win32 call; a null result is checked below.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            // SAFETY: plain thread-local error read.
            return Err(match unsafe { GetLastError() } {
                // The documented result for a PID that names no process.
                ERROR_INVALID_PARAMETER => IdentityFailure::NotVisible,
                _ => IdentityFailure::Unreadable,
            });
        }
        let process = Handle(process);
        identity(process.0, pid, check_owner)
    }

    // The caller holds the same open process object across the identity
    // check and any subsequent operation. A PID alone is never authority.
    pub(crate) fn identity(
        process: HANDLE,
        pid: u32,
        check_owner: bool,
    ) -> Result<ProcessIdentity, IdentityFailure> {
        let mut code = 0u32;
        // SAFETY: open handle with query rights; `code` receives the status.
        if unsafe { GetExitCodeProcess(process, &mut code) } == 0 {
            return Err(IdentityFailure::Unreadable);
        }
        if code != STILL_ACTIVE as u32 {
            // Exited, PID merely reserved by an open handle: as gone as a
            // vanished /proc entry.
            return Err(IdentityFailure::NotVisible);
        }
        if check_owner {
            let theirs = token_user(process, IdentityFailure::NotOwned)?;
            // SAFETY: the pseudo-handle needs no closing; token_user only
            // opens a token from it.
            let ours = token_user(unsafe { GetCurrentProcess() }, IdentityFailure::Unreadable)?;
            // SAFETY: both SIDs point into buffers that outlive this call.
            if unsafe { EqualSid(theirs.sid(), ours.sid()) } == 0 {
                return Err(IdentityFailure::NotOwned);
            }
        }
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut creation, mut exit, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: open handle with query rights; all four out-params are valid.
        if unsafe { GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user) }
            == 0
        {
            return Err(IdentityFailure::Unreadable);
        }
        let start = filetime(creation)
            .checked_sub(EPOCH_OFFSET)
            .ok_or(IdentityFailure::Malformed)?;
        Ok(ProcessIdentity {
            pid,
            start_time: StartTime(start),
        })
    }
}
