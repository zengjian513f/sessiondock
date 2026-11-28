//! Versioned, SDK-agnostic byte transport to a persistent process owner.

#[cfg(unix)]
use crate::platform::OpenOptionsExt;
use crate::platform::{self, private_dir, private_dir_existing};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Stream {
    Stdout,
    Stderr,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Exit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
}
impl Exit {
    pub fn success(&self) -> bool {
        self.code == Some(0) && self.signal.is_none()
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Status {
    pub pid: u32,
    pub exit: Option<Exit>,
    pub stdin_closed: bool,
    pub stdout_len: u64,
    pub stderr_len: u64,
    pub stdout_eof: bool,
    pub stderr_eof: bool,
    pub output_error: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Receipt {
    pub state: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReadResult {
    #[serde(deserialize_with = "read_bytes")]
    pub bytes: Vec<u8>,
    pub next_offset: u64,
    pub eof: bool,
}
fn read_bytes<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
    use base64::Engine;
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Bytes {
        Encoded(String),
        Legacy(Vec<u8>),
    }
    match Bytes::deserialize(deserializer)? {
        Bytes::Legacy(bytes) => Ok(bytes),
        Bytes::Encoded(text) => base64::engine::general_purpose::STANDARD
            .decode(text)
            .map_err(serde::de::Error::custom),
    }
}
#[derive(Serialize, Deserialize)]
pub enum Request {
    Status,
    Write {
        id: String,
        bytes: Vec<u8>,
    },
    Receipt {
        id: String,
    },
    CloseStdin {
        id: String,
    },
    Signal {
        signal: i32,
    },
    Read {
        stream: Stream,
        offset: u64,
        #[serde(default)]
        compact: bool,
    },
    Remove,
}
#[derive(Serialize, Deserialize)]
pub struct Response {
    pub value: Option<serde_json::Value>,
    pub error: Option<String>,
}
#[derive(Serialize, Deserialize)]
pub struct LaunchSpec {
    /// Optional caller-owned deadline for disposable probes, not interactive sessions.
    #[serde(default)]
    pub lifetime_ms: Option<u64>,
    pub program: Vec<u8>,
    pub args: Vec<Vec<u8>>,
    pub env: Vec<(Vec<u8>, Vec<u8>)>,
    pub cwd: Option<Vec<u8>>,
}
impl LaunchSpec {
    /// Captures the current environment plus command overrides. For an env_clear
    /// command, construct LaunchSpec explicitly with the intended full environment.
    pub fn from_command(command: &tokio::process::Command) -> Self {
        let cmd = command.as_std();
        let mut env: BTreeMap<Vec<u8>, Vec<u8>> = std::env::vars_os()
            .map(|(k, v)| (platform::encode(&k), platform::encode(&v)))
            .collect();
        for (k, v) in cmd.get_envs() {
            #[cfg(windows)]
            env.retain(|name, _| !platform::env_key_eq(name, k));
            if let Some(v) = v {
                env.insert(platform::encode(k), platform::encode(v));
            } else {
                env.remove(&platform::encode(k));
            }
        }
        Self {
            lifetime_ms: None,
            program: platform::encode(cmd.get_program()),
            args: cmd.get_args().map(platform::encode).collect(),
            env: env.into_iter().collect(),
            cwd: cmd
                .get_current_dir()
                .map(|p| platform::encode(p.as_os_str())),
        }
    }
}
fn location(dir: &Path, key: &str) -> io::Result<PathBuf> {
    if key.is_empty()
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "sdkhost key must be a local opaque identifier",
        ));
    }
    Ok(dir.join(key))
}
#[derive(Clone, Debug)]
pub struct Client {
    dir: PathBuf,
}
impl Client {
    /// UTC milliseconds when the host read the last byte of a complete frame.
    /// The optional index survives host exit and output compression. Older
    /// hosts have no index; never substitute the time of this read.
    pub fn received_at(&self, stream: Stream, end: u64) -> io::Result<Option<u64>> {
        use std::io::{Read, Seek, SeekFrom};
        let path = self.dir.join(match stream {
            Stream::Stdout => "stdout.time",
            Stream::Stderr => "stderr.time",
        });
        let mut file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        if end == 0 {
            return Ok(None);
        }
        let count = file.metadata()?.len() / 16;
        let (mut low, mut high) = (0, count);
        let mut row = [0u8; 16];
        while low < high {
            let mid = low + (high - low) / 2;
            file.seek(SeekFrom::Start(mid * 16))?;
            file.read_exact(&mut row)?;
            if u64::from_le_bytes(row[..8].try_into().unwrap()) < end {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        if low == count {
            return Ok(None);
        }
        file.seek(SeekFrom::Start(low * 16))?;
        file.read_exact(&mut row)?;
        Ok(Some(u64::from_le_bytes(row[8..].try_into().unwrap())))
    }

    pub fn directory(&self) -> &Path {
        &self.dir
    }
    pub async fn attach(dir: &Path, key: &str) -> io::Result<Self> {
        let client = Self {
            dir: location(dir, key)?,
        };
        private_dir_existing(&client.dir)?;
        client.status().await?;
        Ok(client)
    }
    pub async fn launch_or_attach(
        dir: &Path,
        key: &str,
        command: &tokio::process::Command,
    ) -> io::Result<Self> {
        Self::launch_spec(dir, key, LaunchSpec::from_command(command)).await
    }
    pub async fn launch_spec(dir: &Path, key: &str, spec: LaunchSpec) -> io::Result<Self> {
        private_dir(dir)?;
        let destination = location(dir, key)?;
        let lock_path = dir.join("launch.lock");
        let _lock = tokio::task::spawn_blocking(move || -> io::Result<std::fs::File> {
            platform::lock(&lock_path)
        })
        .await
        .map_err(io::Error::other)??;
        if destination.exists() {
            return Self::attach(dir, key).await;
        }
        private_dir(&destination)?;
        let executable = executable()?;
        #[cfg(windows)]
        {
            let destination = destination.clone();
            let bytes = serde_json::to_vec(&spec)?;
            tokio::task::spawn_blocking(move || {
                platform::spawn_host(&executable, &destination, &bytes)
            })
            .await
            .map_err(io::Error::other)??;
        }
        #[cfg(unix)]
        {
            let mut cmd = tokio::process::Command::new(executable);
            cmd.arg("--dir")
                .arg(&destination)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null());
            let log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(destination.join("host.log"))?;
            cmd.stderr(log);
            platform::detach(&mut cmd);
            let mut child = match cmd.spawn() {
                Ok(child) => child,
                Err(error) => {
                    // No host was created: only this caller's new empty instance is ours.
                    let _ = std::fs::remove_dir_all(&destination);
                    return Err(error);
                }
            };
            let mut input = child.stdin.take().unwrap();
            input.write_all(&serde_json::to_vec(&spec)?).await?;
            input.shutdown().await?;
            drop(input);
            // Reap the host only when it eventually exits, never kill on client drop.
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
        }
        let client = Self { dir: destination };
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            match client.status().await {
                Ok(_) => return Ok(client),
                Err(e) => {
                    if tokio::time::Instant::now() >= deadline {
                        return Err(e);
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                }
            }
        }
    }
    async fn rpc<T: serde::de::DeserializeOwned>(&self, request: Request) -> io::Result<T> {
        let socket = match platform::connect(&self.dir).await {
            Ok(socket) => socket,
            Err(connect_error) => return self.offline(request, connect_error).await,
        };
        Self::exchange(socket, request).await
    }
    async fn exchange<T: serde::de::DeserializeOwned>(
        mut socket: impl AsyncRead + AsyncWrite + Unpin,
        request: Request,
    ) -> io::Result<T> {
        let mut bytes = serde_json::to_vec(&request)?;
        bytes.push(b'\n');
        socket.write_all(&bytes).await?;
        let mut line = Vec::new();
        BufReader::new(socket).read_until(b'\n', &mut line).await?;
        let response: Response = serde_json::from_slice(&line)?;
        if let Some(error) = response.error {
            return Err(io::Error::other(error));
        }
        serde_json::from_value(response.value.unwrap_or(serde_json::Value::Null))
            .map_err(io::Error::other)
    }
    async fn offline<T: serde::de::DeserializeOwned>(
        &self,
        request: Request,
        connect_error: io::Error,
    ) -> io::Result<T> {
        let mut status: Status =
            serde_json::from_slice(&tokio::fs::read(self.dir.join("status.json")).await?)?;
        let value = match request {
            Request::Status if status.exit.is_some() => {
                let dir = self.dir.clone();
                status = tokio::task::spawn_blocking(move || {
                    if !status.stdout_eof {
                        let len = crate::segments::len(&dir.join("stdout"));
                        status.stdout_len = status.stdout_len.max(len.unwrap_or(0));
                    }
                    if !status.stderr_eof {
                        let len = crate::segments::len(&dir.join("stderr"));
                        status.stderr_len = status.stderr_len.max(len.unwrap_or(0));
                    }
                    status
                })
                .await
                .map_err(io::Error::other)?;
                serde_json::to_value(status)?
            }
            Request::Read { stream, offset, .. } => {
                let path = self.dir.join(match stream {
                    Stream::Stdout => "stdout",
                    Stream::Stderr => "stderr",
                });
                let (mut len, eof) = match stream {
                    Stream::Stdout => (status.stdout_len, status.stdout_eof),
                    Stream::Stderr => (status.stderr_len, status.stderr_eof),
                };
                let buf = tokio::task::spawn_blocking(move || {
                    if !eof && offset >= len {
                        len = len.max(crate::segments::len(&path).unwrap_or(len));
                    }
                    if offset < len {
                        crate::segments::read(&path, offset, (len - offset).min(524288) as usize)
                    } else {
                        Ok(Vec::new())
                    }
                })
                .await
                .map_err(io::Error::other)??;
                let n = buf.len();
                if n == 0 {
                    if let Some(error) = &status.output_error {
                        return Err(io::Error::other(error.clone()));
                    }
                    if !eof {
                        return Err(connect_error);
                    }
                }
                serde_json::to_value(ReadResult {
                    bytes: buf,
                    next_offset: offset + n as u64,
                    eof: n == 0 && eof,
                })?
            }
            Request::Receipt { id } => {
                let path = self.dir.join("receipts.jsonl");
                tokio::task::spawn_blocking(move || {
                    use std::io::BufRead;
                    let file = match std::fs::File::open(path) {
                        Ok(file) => file,
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {
                            return Ok(serde_json::Value::Null);
                        }
                        Err(e) => return Err(e),
                    };
                    let mut found = serde_json::Value::Null;
                    for line in std::io::BufReader::new(file).split(b'\n') {
                        if let Ok(row) = serde_json::from_slice::<serde_json::Value>(&line?)
                            && row["id"] == id
                        {
                            found = row["receipt"].clone();
                        }
                    }
                    Ok::<_, io::Error>(found)
                })
                .await
                .map_err(io::Error::other)??
            }

            Request::Remove if status.exit.is_some() && status.stdout_eof && status.stderr_eof => {
                tokio::fs::remove_dir_all(&self.dir).await?;
                serde_json::Value::Null
            }
            _ => return Err(connect_error),
        };
        serde_json::from_value(value).map_err(io::Error::other)
    }
    pub async fn status(&self) -> io::Result<Status> {
        self.status_with_connection()
            .await
            .map(|(status, _)| status)
    }

    /// The boolean distinguishes a live status reply from an exit record on disk.
    pub async fn status_with_connection(&self) -> io::Result<(Status, bool)> {
        let result = match platform::connect(&self.dir).await {
            Ok(socket) => Self::exchange(socket, Request::Status).await,
            Err(error) => Err(error),
        };
        match result {
            Ok(status) => Ok((status, true)),
            Err(error) => self
                .offline(Request::Status, error)
                .await
                .map(|status| (status, false)),
        }
    }
    pub async fn write(&self, id: &str, bytes: &[u8]) -> io::Result<Receipt> {
        self.rpc(Request::Write {
            id: id.into(),
            bytes: bytes.into(),
        })
        .await
    }
    pub async fn receipt(&self, id: &str) -> io::Result<Option<Receipt>> {
        match self.rpc(Request::Receipt { id: id.into() }).await {
            Ok(value) => Ok(value),
            Err(error) => {
                self.offline(Request::Receipt { id: id.into() }, error)
                    .await
            }
        }
    }
    pub async fn close_stdin(&self, id: &str) -> io::Result<Receipt> {
        self.rpc(Request::CloseStdin { id: id.into() }).await
    }
    pub async fn signal(&self, signal: i32) -> io::Result<()> {
        self.rpc(Request::Signal { signal }).await
    }
    pub async fn read(&self, stream: Stream, offset: u64) -> io::Result<ReadResult> {
        match self
            .rpc(Request::Read {
                stream,
                offset,
                compact: true,
            })
            .await
        {
            Ok(v) => Ok(v),
            Err(e) => {
                self.offline(
                    Request::Read {
                        stream,
                        offset,
                        compact: true,
                    },
                    e,
                )
                .await
            }
        }
    }
    pub async fn wait(&self) -> io::Result<Exit> {
        loop {
            if let Some(exit) = self.status().await?.exit {
                return Ok(exit);
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
    /// Only permitted after process exit; removes host records and stops the host.
    pub async fn remove(&self) -> io::Result<()> {
        match self.rpc(Request::Remove).await {
            Ok(value) => Ok(value),
            Err(error) => self.offline(Request::Remove, error).await,
        }
    }
}

/// Installed host binary, shared by native processes and opaque channel workers.
pub fn executable() -> io::Result<PathBuf> {
    Ok(std::env::var_os("SESSIONDOCK_SDKHOST_BIN")
        .or_else(|| std::env::var_os("SDKHOST"))
        .map(PathBuf::from)
        .unwrap_or(std::env::current_exe()?.with_file_name(if cfg!(windows) {
            "sdkhost.exe"
        } else {
            "sdkhost"
        })))
}
