//! Verified Agy 1.4.2 NDJSON wire format (official headless CLI, not an app-server).
use crate::lifecycle::launcher::{CliProfile, DENIED_ENV};
use serde_json::{Value, json};
use std::{
    io,
    path::{Component, Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

static REDACT_PATTERNS: std::sync::LazyLock<Vec<regex::Regex>> = std::sync::LazyLock::new(|| {
    [
        r"(?i)(bearer\s+)[^\s\x22']+",
        r"(?i)((?:api[_-]?key|access[_-]?token|refresh[_-]?token|password|secret|authorization)\s*[:=]\s*[\x22']?)[^\s,\x22'}]+",
        r"(https?://)[^/\s:@]+:[^/\s@]+@",
    ]
    .into_iter()
    .map(|pattern| regex::Regex::new(pattern).expect("static redact regex"))
    .collect()
});

pub(super) struct ProcessConfig {
    profile: CliProfile,
    home: PathBuf,
    model_cwd: PathBuf,
    pub(super) proc_root: PathBuf,
    secrets: std::sync::Mutex<Vec<String>>,
    owned: std::sync::Mutex<std::collections::HashSet<u32>>,
    pub host_dir: Option<PathBuf>,
    pub adapter_dir: Option<PathBuf>,
}

pub(super) fn validate_sid(sid: &str) -> Result<(), String> {
    let mut parts = Path::new(sid).components();
    if matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none() {
        Ok(())
    } else {
        Err("agy_sdk_invalid_native_identity".into())
    }
}

#[cfg(target_os = "linux")]
pub(super) async fn host_predates_boot(dir: &Path) -> bool {
    use crate::runtime::process::ProcClock;
    use std::time::{Duration, UNIX_EPOCH};

    // sdkhost creates its permanent PID marker once, before starting the CLI.
    // Linux can reuse either recorded PID after reboot.
    let Ok(stat) = tokio::fs::read_to_string("/proc/stat").await else {
        return false;
    };
    let Some(boot) = ProcClock::parse_boot_time(&stat) else {
        return false;
    };
    let Ok(marker) = tokio::fs::metadata(dir.join("host.pid")).await else {
        return false;
    };
    marker
        .modified()
        .is_ok_and(|started| started < UNIX_EPOCH + Duration::from_secs(boot))
}

#[cfg(not(target_os = "linux"))]
pub(super) async fn host_predates_boot(_: &Path) -> bool {
    false
}

impl ProcessConfig {
    pub fn new(
        profile: CliProfile,
        home: PathBuf,
        proc_root: PathBuf,
        state_dir: Option<&PathBuf>,
    ) -> io::Result<Self> {
        // The CLI has no documented --data-dir override. Never silently launch into another HOME.
        let launcher_home = profile.env.get("HOME").map(PathBuf::from).or_else(|| {
            (!profile.env_remove.iter().any(|key| key == "HOME"))
                .then(|| std::env::var_os("HOME").map(PathBuf::from))
                .flatten()
        });
        let expected = launcher_home
            .as_ref()
            .map(|home| home.join(".gemini/antigravity-cli"));
        let resolved = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if expected
            .as_deref()
            .is_none_or(|expected| resolved(expected) != resolved(&home))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "agy_sdk_home_mismatch: launcher HOME must own configured AGY_HOME",
            ));
        }
        let sensitive = |key: &str| {
            let key = key.to_ascii_uppercase();
            ["KEY", "TOKEN", "SECRET", "PASSWORD", "AUTH", "CREDENTIAL"]
                .iter()
                .any(|part| key.contains(part))
        };
        let mut secrets: Vec<_> = std::env::vars()
            .chain(profile.env.clone())
            .filter(|(key, value)| sensitive(key) && !value.is_empty())
            .map(|(_, value)| value)
            .collect();
        secrets.sort_by_key(|value| std::cmp::Reverse(value.len()));
        secrets.dedup();
        Ok(Self {
            host_dir: Some(
                crate::sdk_common::host::state_dir(state_dir.map(|p| p.as_path())).join("sdkhost"),
            ),
            adapter_dir: Some(
                crate::sdk_common::host::state_dir(state_dir.map(|p| p.as_path()))
                    .join("sdk-adapters/agy"),
            ),
            profile,
            home,
            model_cwd: launcher_home.ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "agy_sdk_home_missing")
            })?,
            proc_root,
            secrets: std::sync::Mutex::new(secrets),
            owned: std::sync::Mutex::new(std::collections::HashSet::new()),
        })
    }

    pub fn adopt(&self, pid: u32) {
        self.owned.lock().unwrap().insert(pid);
    }

    pub fn native_path(&self, sid: &str) -> PathBuf {
        self.home.join("conversations").join(format!("{sid}.db"))
    }

    pub fn presence_path(&self, sid: &str) -> PathBuf {
        self.home.join("presence").join(format!("{sid}.lock"))
    }

    pub fn transcript_path(&self, sid: &str) -> PathBuf {
        self.home
            .join("brain")
            .join(sid)
            .join(".system_generated/logs/transcript_full.jsonl")
    }

    fn command(&self, cwd: &Path) -> Command {
        let mut command = Command::new(&self.profile.executable);
        command
            .args(&self.profile.args)
            .current_dir(cwd)
            .kill_on_drop(true);
        for key in &self.profile.env_remove {
            command.env_remove(key);
        }
        command.envs(&self.profile.env);
        for key in DENIED_ENV {
            command.env_remove(key);
        }
        command
    }

    pub fn redact(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for secret in self.secrets.lock().unwrap().iter() {
            text = text.replace(secret, "[redacted]");
        }
        // Retain useful diagnostics while removing recognizable credentials not present in profile.env.
        for regex in &*REDACT_PATTERNS {
            text = regex.replace_all(&text, "${1}[redacted]").into_owned();
        }
        text
    }

    /// Agy has no documented shared local daemon or writer lease. Refuse observed native holders.
    /// Only inspect fd links, never other processes' environment or credentials.
    pub async fn check_available(self: &Arc<Self>, sid: String) -> Result<(), String> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let started = std::time::Instant::now();
            let result = this.check_holders(&sid);
            crate::log::transition(
                "info",
                "agy.sdk.writer_check",
                json!({"source":"agy","session_id":sid,"ms":started.elapsed().as_millis(),
                    "available":result.is_ok()}),
            );
            result
        })
        .await
        .map_err(|_| "agy_sdk_process_scan_failed".to_owned())?
    }

    fn check_holders(&self, sid: &str) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::MetadataExt;
            let native = self.native_path(sid);
            let presence = self.presence_path(sid);
            let mut watched = vec![native];
            if presence.exists() {
                watched.push(presence);
            }
            let targets: Vec<_> = watched
                .into_iter()
                .map(|path| {
                    let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
                    let identity = std::fs::metadata(&path)
                        .ok()
                        .map(|meta| (meta.dev(), meta.ino()));
                    (path, canonical, identity)
                })
                .collect();
            let has_identity = targets.iter().any(|(_, _, identity)| identity.is_some());
            // SAFETY: geteuid has no arguments or memory effects.
            let euid = unsafe { libc::geteuid() };
            let self_pid = std::process::id();
            let entries = std::fs::read_dir(&self.proc_root)
                .map_err(|error| format!("agy_sdk_process_scan: {error}"))?;
            for entry in entries.flatten() {
                let Some(pid) = entry
                    .file_name()
                    .to_str()
                    .and_then(|name| name.parse::<u32>().ok())
                else {
                    continue;
                };
                // Our history/step readers open the native database read-only
                // while SDK admission runs on another worker. They are not an
                // independent CLI owner. Do not exempt other service children.
                if pid == self_pid || self.owned.lock().unwrap().contains(&pid) {
                    continue;
                }
                let directory = entry.path();
                if directory
                    .metadata()
                    .ok()
                    .is_some_and(|meta| meta.uid() != euid)
                {
                    continue;
                }
                let Ok(fds) = std::fs::read_dir(directory.join("fd")) else {
                    continue;
                };
                for fd in fds.flatten() {
                    let link = fd.path();
                    let target = std::fs::read_link(&link).ok();
                    let direct_match = target.as_ref().is_some_and(|t| {
                        targets
                            .iter()
                            .any(|(path, canonical, _)| t == path || t == canonical)
                    });
                    let matched = direct_match
                        || (has_identity
                            && target.as_ref().is_none_or(|t| t.starts_with("/"))
                            && std::fs::metadata(&link)
                                .ok()
                                .map(|meta| (meta.dev(), meta.ino()))
                                .is_some_and(|id| {
                                    targets.iter().any(|(_, _, identity)| *identity == Some(id))
                                }));
                    if matched {
                        crate::log::transition(
                            "info",
                            "agy.sdk.writer_conflict",
                            json!({"source":"agy","session_id":sid,"holder_pid":pid}),
                        );
                        return Err("agy_sdk_session_busy: 原生 conversation 数据库正被独立 Agy/TUI 进程使用；SDK 不接管或终止该进程，请在原生界面正常退出后重试。".into());
                    }
                }
            }
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            let native = self.native_path(sid);
            let presence = self.presence_path(sid);
            let mut watched = vec![native];
            if presence.exists() {
                watched.push(presence);
            }
            let snapshot = crate::sdk_common::writers::snapshot(&self.proc_root, &watched)
                .map_err(|error| format!("agy_sdk_process_scan: {error}"))?;
            let owned = self.owned.lock().unwrap().iter().copied().collect();
            if let Some(holder) = snapshot.processes.iter().find(|process| {
                process.pid != std::process::id()
                    && watched.iter().any(|path| process.holds(path))
                    && !snapshot.owns(process.pid, &owned)
            }) {
                crate::log::transition(
                    "info",
                    "agy.sdk.writer_conflict",
                    json!({"source":"agy","session_id":sid,"holder_pid":holder.pid}),
                );
                return Err("agy_sdk_session_busy: 原生 conversation 数据库正被独立 Agy/TUI 进程使用；SDK 不接管或终止该进程，请在原生界面正常退出后重试。".into());
            }
            Ok(())
        }
    }

    pub async fn models(&self, shutdown: CancellationToken) -> Result<Value, String> {
        let mut command = self.command(&self.model_cwd);
        #[cfg(windows)]
        command.env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
        command
            .arg("models")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let root = self
            .host_dir
            .as_ref()
            .expect("SDK host directory")
            .parent()
            .unwrap();
        let output = crate::sdk_common::host::query(
            root,
            "agy-models",
            &command,
            Duration::from_secs(15),
            shutdown,
        )
        .await
        .map_err(|e| format!("agy_sdk_models: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "agy_sdk_models_failed: {}; {}",
                output.status,
                self.redact(&String::from_utf8_lossy(&output.stderr))
            ));
        }
        let catalog = crate::lifecycle::models::agy_lines(&String::from_utf8_lossy(&output.stdout));
        let models: Vec<_> = catalog.models.iter().map(|model| {
            json!({"id":model.id,"model":model.id,"name":model.name,"displayName":model.name,"efforts":model.efforts})
        }).collect();
        Ok(json!({"models":models,"data":models,"capabilities":super::capabilities()}))
    }
}

pub(super) struct Native {
    host: sdkhost_client::Client,
    pump: Option<JoinHandle<()>>,
    output: BufReader<std::pin::Pin<Box<dyn tokio::io::AsyncRead + Send>>>,
    line: Vec<u8>,
    pub stdout_offset: u64,
    pub received_at: Option<String>,
    receipt_times: crate::sdk_message_time::ReceiptTimeCursor,
    live_start: u64,
    pub key: Option<String>,
    pub sid: String,
    pub cwd: String,
    pub model: Option<String>,
    process: Arc<ProcessConfig>,
    pid: u32,
    control: Option<super::control::Control>,
}

impl Drop for Native {
    fn drop(&mut self) {
        self.process.owned.lock().unwrap().remove(&self.pid);
        if let Some(pump) = self.pump.take() {
            pump.abort();
        }
    }
}

impl Native {
    pub fn pid(&self) -> u32 {
        self.pid
    }
    #[allow(clippy::too_many_arguments)]
    pub async fn start(
        process: Arc<ProcessConfig>,
        sid: Option<&str>,
        cwd: &Path,
        model: Option<&str>,
        effort: Option<&str>,
        mode: Option<&str>,
        shutdown: CancellationToken,
        binding: Option<(&str, bool, u64)>,
    ) -> Result<Self, String> {
        if shutdown.is_cancelled() {
            return Err("agy_sdk_shutdown".into());
        }
        let control = super::control::Control::prepare(process.adapter_dir.as_deref(), binding)?;
        let mut command = process.command(cwd);
        if let Some(control) = &control {
            process.secrets.lock().unwrap().push(control.token.clone());
            command
                .arg("--csrf_token")
                .arg(&control.token)
                .arg("--log-file")
                .arg(&control.log);
        }
        command.args([
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ]);
        if let Some(sid) = sid {
            command.arg("--conversation").arg(sid);
        }
        if let Some(model) = model {
            command.arg("--model").arg(model);
        } else if let Some(sid) = sid
            && !process.profile.args.iter().any(|arg| {
                matches!(arg.as_str(), "--model" | "--settings")
                    || arg.starts_with("--model=")
                    || arg.starts_with("--settings=")
            })
            && let Some(observed) = super::transcript::model(&process, sid)
                .await
                .filter(|m| crate::lifecycle::models::valid_resume_model(m))
        {
            command
                .arg("--settings")
                .arg(serde_json::json!({ "model": observed }).to_string());
        }
        // Concrete catalog variants already fix effort, including persisted
        // settings or queued turns created by an older frontend.
        if let Some(effort) =
            effort.filter(|_| model.is_none_or(|id| !crate::lifecycle::models::agy_variant(id)))
        {
            command.arg("--effort").arg(effort);
        }
        if let Some(mode) = mode {
            command.arg("--mode").arg(mode);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let transient_key = format!(
            "agy-query-{}",
            crate::sdk_common::uuid_v4().map_err(|e| e.to_string())?
        );
        let (key, recovering, start) = binding.unwrap_or((&transient_key, false, 0));
        let dir = process.host_dir.as_ref().expect("SDK host directory");
        let host = if recovering {
            sdkhost_client::Client::attach(dir, key).await
        } else {
            sdkhost_client::Client::launch_or_attach(dir, key, &command).await
        }
        .map_err(|error| format!("agy_sdk_host: {error}"))?;
        let pid = host
            .status()
            .await
            .map_err(|e| format!("agy_sdk_host: {e}"))?
            .pid;
        let (reader, mut writer) = tokio::io::duplex(65536);
        let stream_host = host.clone();
        let pump = tokio::spawn(async move {
            // Reuse the original init for identity checks, then resume
            // at the durable beginning of the selected input's output.
            if start > 0 {
                let mut init = Vec::new();
                let mut offset = 0;
                loop {
                    let Ok(chunk) = stream_host
                        .read(sdkhost_client::Stream::Stdout, offset)
                        .await
                    else {
                        return;
                    };
                    offset = chunk.next_offset;
                    init.extend(&chunk.bytes);
                    if let Some(end) = init.iter().position(|byte| *byte == b'\n') {
                        if writer.write_all(&init[..=end]).await.is_err() {
                            return;
                        }
                        break;
                    }
                    if chunk.eof {
                        return;
                    }
                }
            }
            let mut offset = start;
            while let Ok(chunk) = stream_host
                .read(sdkhost_client::Stream::Stdout, offset)
                .await
            {
                offset = chunk.next_offset;
                if !chunk.bytes.is_empty() && writer.write_all(&chunk.bytes).await.is_err() {
                    break;
                }
                if chunk.eof {
                    break;
                }
            }
        });
        process.owned.lock().unwrap().insert(pid);
        let live_start = host
            .status()
            .await
            .map(|s| s.stdout_len)
            .unwrap_or(u64::MAX);
        let receipt_times = crate::sdk_message_time::ReceiptTimeCursor::new(&host);
        let mut native = Self {
            host,
            output: BufReader::new(Box::pin(reader)),
            line: Vec::new(),
            stdout_offset: 0,
            received_at: None,
            receipt_times,
            live_start,
            key: Some(key.to_owned()),
            pump: Some(pump),
            sid: String::new(),
            cwd: String::new(),
            model: None,
            process: process.clone(),
            pid,
            control,
        };
        let init = tokio::select! {
            _=shutdown.cancelled()=>Err("agy_sdk_shutdown".to_owned()),
            line=tokio::time::timeout(Duration::from_secs(20),native.next_line())=>match line {
                Ok(Ok(Some(line)))=>serde_json::from_str::<Value>(&line).map_err(|_|"agy_sdk_invalid_init_json".to_owned()),
                Ok(Ok(None))=>Err("agy_sdk_no_init".into()),
                Ok(Err(error))=>Err(format!("agy_sdk_init_read: {error}")),
                Err(_)=>Err("agy_sdk_init_timeout".into()),
            },
        };
        let result = (|| {
            let init = init?;
            if init["event"] != "init" {
                return Err(format!(
                    "agy_sdk_init_failed: {}",
                    process.redact(
                        init["result"]["error"]
                            .as_str()
                            .unwrap_or("expected init event")
                    )
                ));
            }
            let actual_sid = init["conversation_id"]
                .as_str()
                .ok_or("agy_sdk_init_missing_sid")?;
            validate_sid(actual_sid)?;
            if sid.is_some_and(|sid| sid != actual_sid) {
                return Err("agy_sdk_native_sid_mismatch".into());
            }
            let actual_cwd = init["init"]["cwd"]
                .as_str()
                .ok_or("agy_sdk_init_missing_cwd")?;
            let expected_cwd = cwd.canonicalize().map_err(|_| "agy_sdk_cwd_unavailable")?;
            let actual_directory = Path::new(actual_cwd)
                .canonicalize()
                .map_err(|_| "agy_sdk_native_cwd_unavailable")?;
            if actual_directory != expected_cwd {
                return Err("agy_sdk_native_cwd_mismatch".into());
            }
            if let Some(model) = model
                && init["init"]["model"].as_str() != Some(model)
            {
                return Err("agy_sdk_native_model_mismatch".into());
            }
            native.sid = actual_sid.to_owned();
            native.cwd = actual_cwd.to_owned();
            native.model = super::choice(&init["init"], "model");
            Ok(())
        })();
        if let Err(error) = result {
            if !shutdown.is_cancelled() {
                native.terminate().await;
            }
            let diagnostic = native.diagnostics().await;
            return Err(if diagnostic.is_empty() {
                error
            } else {
                format!("{error}; {diagnostic}")
            });
        }
        if let Some((_, _, offset)) = binding.filter(|(_, _, offset)| *offset > 0) {
            native.stdout_offset = offset;
        }
        Ok(native)
    }

    pub async fn next_line(&mut self) -> io::Result<Option<String>> {
        let read = self.output.read_until(b'\n', &mut self.line).await?;
        if read == 0 && self.line.is_empty() {
            return Ok(None);
        }
        let mut bytes = std::mem::take(&mut self.line);
        self.stdout_offset += bytes.len() as u64;
        self.received_at = self
            .receipt_times
            .received_at(self.stdout_offset, self.live_start);
        if bytes.last() == Some(&b'\n') {
            bytes.pop();
        }
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }

    pub async fn send(&mut self, text: &str, request: &str) -> Result<(), String> {
        let mut bytes = serde_json::to_vec(&json!({"event":"user","message":{"content":text}}))
            .map_err(|_| "agy_sdk_encode")?;
        bytes.push(b'\n');
        {
            let host = &self.host;
            let existing = host
                .receipt(request)
                .await
                .map_err(|e| format!("agy_sdk_write_uncertain: {e}"))?;
            let reused = existing.is_some();
            let receipt = match existing {
                Some(receipt) => receipt,
                None => host
                    .write(request, &bytes)
                    .await
                    .map_err(|e| format!("agy_sdk_write_uncertain: {e}"))?,
            };
            crate::log::transition(
                "info",
                "agy.sdk.write_receipt",
                json!({
                "session_id":self.sid,"host_key":self.key,"delivery_id":request,
                "native_pid":self.pid,"reused":reused,"written":receipt.state=="written",
                "stdout_offset":self.stdout_offset}),
            );
            if receipt.state != "written" {
                return Err(format!("agy_sdk_write_uncertain: {}", receipt.state));
            }
            Ok(())
        }
    }

    pub fn check_event(&self, event: &Value) -> Result<(), String> {
        let sid = event["conversation_id"]
            .as_str()
            .or_else(|| event["step_update"]["conversation_id"].as_str())
            .or_else(|| event["result"]["conversation_id"].as_str());
        if sid.is_some_and(|sid| sid != self.sid) {
            Err("agy_sdk_native_sid_mismatch".into())
        } else {
            Ok(())
        }
    }

    pub async fn close_input(&mut self) -> Result<(), String> {
        {
            let host = &self.host;
            if !host
                .status()
                .await
                .map_err(|e| format!("agy_sdk_eof: {e}"))?
                .stdin_closed
            {
                host.close_stdin("eof")
                    .await
                    .map_err(|e| format!("agy_sdk_eof: {e}"))?;
            }
        }
        Ok(())
    }

    pub fn cancelled_request(&self, turn: &str, foreground: &str) -> Option<String> {
        self.control
            .as_ref()
            .and_then(|control| control.cancelled_request(turn, foreground))
    }

    pub async fn compact(&mut self, request_id: &str) -> Result<(), String> {
        let control = self
            .control
            .as_ref()
            .ok_or("agy_sdk_control_unavailable: 此运行实例没有原生管理接口授权。")?;
        let state = control
            .state(self.pid, &self.sid, "sessiondock-compact")
            .await?;
        if !super::control::foreground_idle(&state["update"], &self.sid) {
            return Err("agy_sdk_compact_busy: 请等待 Agy 前台空闲后再压缩。".into());
        }
        control
            .compact(self.pid, &self.sid, request_id)
            .await
            .map_err(|error| self.process.redact(&error))
    }

    pub async fn history_action(&mut self, method: &str, body: Value) -> Result<Value, String> {
        let control = self
            .control
            .as_ref()
            .ok_or("agy_sdk_control_unavailable: 此运行实例没有原生管理接口授权。")?;
        if method == "RevertToCascadeStep" {
            // init precedes restoration of a cold conversation's run state.
            // The native read subscription hydrates that state without input.
            control.request(self.pid, "StreamAgentStateUpdates", json!({
                "conversationId":self.sid,"disableRehydration":false,
                "subscriberId":"sessiondock-history",
                "initialStepsPageBounds":{"startIndex":1,"endIndexExclusive":1},
                "initialGeneratorMetadatasPageBounds":{"startIndex":1,"endIndexExclusive":1},
                "initialExecutorMetadatasPageBounds":{"startIndex":1,"endIndexExclusive":1}
            })).await?;
        }
        control
            .request(self.pid, method, body)
            .await
            .map_err(|error| self.process.redact(&error))
    }

    pub async fn rename(&mut self, title: &str) -> Result<(), String> {
        let control = self.control.as_ref().ok_or(
            "agy_sdk_rename_unavailable: 此旧运行实例没有原生管理接口授权；请待任务完成后重新启动 SDK。")?;
        control.rename(self.pid, &self.sid, title).await?;
        // The native RPC updates memory before its summary write completes.
        // Await read-only persistence evidence so the next list refresh sees it.
        let path = self.process.home.join("conversation_summaries.db");
        let sid = self.sid.clone();
        let title = title.to_owned();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let (path, sid, title) = (path.clone(), sid.clone(), title.clone());
            let visible = tokio::task::spawn_blocking(move || {
                let db = rusqlite::Connection::open_with_flags(
                    path,
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )
                .ok()?;
                let stored: String = db
                    .query_row(
                        "SELECT title FROM conversation_summaries WHERE conversation_id=?1",
                        [sid],
                        |r| r.get(0),
                    )
                    .ok()?;
                Some(stored == title)
            })
            .await
            .ok()
            .flatten()
                == Some(true);
            if visible {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(
                    "agy_sdk_rename_pending: 原生已接受改名，标题落盘尚未确认；请刷新核对。".into(),
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub async fn interrupt(&mut self, turn: &str, request: &str) -> Result<(), String> {
        let control = self.control.as_ref().ok_or(
            "agy_sdk_interrupt_unavailable: 此旧运行实例没有原生取消接口的授权；已保留运行中的任务，不会用信号或重启代替停止。"
        )?;
        control.cancel(self.pid, &self.sid, turn, request).await
    }

    pub async fn steer(
        &mut self,
        request_id: &str,
        text: &str,
        model: Option<&str>,
    ) -> Result<(), String> {
        let control = self.control.as_ref().ok_or(
            "agy_sdk_steer_unavailable: 此旧运行实例没有原生管理接口授权；请待任务完成后重新启动 SDK。",
        )?;
        control
            .steer(self.pid, &self.sid, request_id, text, model)
            .await
    }

    pub(super) async fn foreground_idle(&mut self) -> bool {
        let Some(control) = &self.control else {
            return false;
        };
        control
            .state(self.pid, &self.sid, "sessiondock-fifo")
            .await
            .is_ok_and(|value| super::control::foreground_idle(&value["update"], &self.sid))
    }

    async fn kill(&mut self) -> std::io::Result<()> {
        crate::log::transition(
            "warn",
            "agy.sdk.kill_requested",
            json!({
            "session_id":self.sid,"host_key":self.key,"native_pid":self.pid,
            "stdout_offset":self.stdout_offset,"hosted":true}),
        );
        let signal = self.host.signal(9).await;
        crate::log::transition(
            "warn",
            "agy.sdk.kill_signal",
            json!({
            "session_id":self.sid,"host_key":self.key,"native_pid":self.pid,
            "signal":"SIGKILL","sent":signal.is_ok()}),
        );
        signal
    }

    pub async fn terminate(&mut self) {
        let _ = self.kill().await;
        let _ = self.host.wait().await;
    }

    pub async fn finish(&mut self, shutdown: CancellationToken) -> Result<ExitStatus, String> {
        {
            let host = &self.host;
            tokio::select! {
                _=shutdown.cancelled()=>Err("agy_sdk_shutdown".into()),
                result=host.wait()=>result.map(host_exit_status).map_err(|error|format!("agy_sdk_wait: {error}")),
            }
        }
    }

    /// Inspect an ended output stream without waiting for a still-running child.
    pub async fn exit_status(&mut self) -> Result<Option<ExitStatus>, String> {
        {
            let host = &self.host;
            host.status()
                .await
                .map(|status| status.exit.map(host_exit_status))
                .map_err(|error| format!("agy_sdk_status: {error}"))
        }
    }

    pub async fn diagnostics(&mut self) -> String {
        {
            let host = &self.host;
            let mut bytes = Vec::new();
            let mut offset = 0;
            while let Ok(chunk) = host.read(sdkhost_client::Stream::Stderr, offset).await {
                let empty = chunk.bytes.is_empty();
                offset = chunk.next_offset;
                bytes.extend(chunk.bytes);
                if chunk.eof || empty {
                    break;
                }
            }
            self.process.redact(&String::from_utf8_lossy(&bytes))
        }
    }

    pub async fn close(self, shutdown: CancellationToken) -> Result<String, String> {
        self.close_after_eof(shutdown, false).await
    }

    pub async fn close_created(self, shutdown: CancellationToken) -> Result<String, String> {
        self.close_after_eof(shutdown, true).await
    }

    async fn close_after_eof(
        mut self,
        shutdown: CancellationToken,
        creating: bool,
    ) -> Result<String, String> {
        self.close_input().await?;
        let result =
            tokio::time::timeout(Duration::from_secs(5), self.finish(shutdown.clone())).await;
        match result {
            Ok(Ok(status)) if status.success() => Ok(self.diagnostics().await),
            Ok(Ok(status)) => Err(format!(
                "agy_sdk_create_exit: {status}; {}",
                self.diagnostics().await
            )),
            Ok(Err(error)) => Err(error),
            Err(_) if !creating => {
                self.terminate().await;
                Err("agy_sdk_create_close_timeout".into())
            }
            Err(_) => {
                // Creation starts this process only to allocate the SID. If EOF
                // stalls after persistence, retire the process before returning
                // the SID so the first prompt can open it without a competing writer.
                let persisted = self.process.native_path(&self.sid).is_file();
                let killed = self.kill().await.is_ok();
                let exit =
                    tokio::time::timeout(Duration::from_secs(5), self.finish(shutdown)).await;
                let stopped = exit.is_ok_and(|status| {
                    status.is_ok_and(|status| {
                        #[cfg(unix)]
                        let forced = {
                            use std::os::unix::process::ExitStatusExt;
                            status.signal() == Some(9)
                        };
                        #[cfg(windows)]
                        let forced = status.code() == Some(1);
                        status.success() || (killed && forced)
                    })
                });
                if persisted && stopped {
                    crate::log::transition(
                        "info",
                        "agy.sdk.create_close_recovered",
                        json!({"session_id":self.sid,"host_key":self.key,"native_pid":self.pid}),
                    );
                    return Ok(self.diagnostics().await);
                }
                Err("agy_sdk_create_close_timeout".into())
            }
        }
    }
}

use crate::sdk_common::host::exit_status as host_exit_status;
