//! One-shot native agent invocations, independent of PTY leases and SDK queues.
use crate::{
    error::ApiError,
    lifecycle::{
        launcher::{self, CliProfile},
        model::Source,
    },
};
use axum::http::StatusCode;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fmt::Display,
    io,
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command};
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
pub(crate) struct Launch {
    #[serde(flatten)]
    pub parent: crate::api::launch_parent::Selection,
    source: Source,
    pub cwd: String,
    text: String,
    model: Option<String>,
    effort: Option<String>,
    #[serde(default)]
    ephemeral: bool,
    pub request_id: String,
}

pub(crate) fn failure(error: impl Display) -> ApiError {
    ApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "exec_storage_failed",
        error.to_string(),
    )
}

const OUTPUT_LIFETIME: Duration = Duration::from_secs(300);
pub(crate) struct Jobs {
    wake: tokio::sync::Notify,
    profiles: Vec<CliProfile>,
    db: Mutex<Connection>,
    // A completed ephemeral result can be fetched again after a network error,
    // until acknowledged or expired. Its text never enters SQLite.
    volatile: Mutex<HashMap<String, String>>,
    shutdown: CancellationToken,
}

impl Jobs {
    pub(crate) fn open(
        dir: Option<&Path>,
        config: Option<launcher::Config>,
        shutdown: CancellationToken,
    ) -> io::Result<Option<Arc<Self>>> {
        let (Some(dir), Some(config)) = (dir, config) else {
            return Ok(None);
        };
        let profiles: Vec<_> = config
            .profiles
            .into_iter()
            .filter(|p| matches!(p.source, Source::Codex | Source::Claude))
            .collect();
        if profiles.is_empty() {
            return Ok(None);
        }
        crate::sdk_common::private_dir(dir)?;
        let path = dir.join("exec-jobs.sqlite");
        let db = Connection::open(&path).map_err(io::Error::other)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS jobs (
            job_id TEXT PRIMARY KEY, request_id TEXT NOT NULL UNIQUE, ephemeral INTEGER NOT NULL,
            status TEXT NOT NULL, exit_code INTEGER, output TEXT, source TEXT NOT NULL, parent TEXT, native_sid TEXT, applied INTEGER NOT NULL DEFAULT 0);
            UPDATE jobs SET status='interrupted' WHERE status='running';",
        )
        .map_err(io::Error::other)?;
        Ok(Some(Arc::new(Self {
            wake: Default::default(),
            profiles,
            db: Mutex::new(db),
            volatile: Mutex::default(),
            shutdown,
        })))
    }

    pub(crate) fn sources(&self) -> Vec<&'static str> {
        [Source::Codex, Source::Claude]
            .into_iter()
            .filter(|s| self.profiles.iter().any(|p| p.source == *s))
            .map(Source::as_str)
            .collect()
    }

    async fn database<T: Send + 'static>(
        self: &Arc<Self>,
        f: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, ApiError> {
        let jobs = self.clone();
        tokio::task::spawn_blocking(move || f(&jobs.db.lock().expect("exec database")))
            .await
            .map_err(failure)?
            .map_err(failure)
    }

    fn receipt(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
        Ok(
            json!({"ok":true, "job_id":row.get::<_,String>(0)?, "request_id":row.get::<_,String>(1)?,
            "ephemeral":row.get::<_,bool>(2)?, "status":row.get::<_,String>(3)?, "exit_code":row.get::<_,Option<i32>>(4)?,"native_sid":row.get::<_,Option<String>>(5)?,"nest_parent":row.get::<_,Option<String>>(6)?.and_then(|s|serde_json::from_str::<Value>(&s).ok())}),
        )
    }

    fn stored_request(db: &Connection, id: &str) -> rusqlite::Result<Option<(String, Value)>> {
        db.query_row(
            "SELECT job_id,request_id,ephemeral,status,exit_code,native_sid,json_extract(parent,'$.parent'),source FROM jobs WHERE request_id=?1",
            [id], |row| Ok((row.get(7)?, Self::receipt(row)?)),
        ).optional()
    }

    fn same_job(
        stored: (String, Value),
        source: Source,
        ephemeral: bool,
    ) -> Result<Value, ApiError> {
        let (previous_source, receipt) = stored;
        if previous_source != source.as_str() || receipt["ephemeral"] != ephemeral {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "exec_request_conflict",
                "此 request_id 已用于其他来源或记录模式；新任务请使用新的 request_id",
            ));
        }
        Ok(receipt)
    }

    pub(crate) async fn previous(
        self: &Arc<Self>,
        launch: &Launch,
    ) -> Result<Option<Value>, ApiError> {
        let id = launch.request_id.clone();
        self.database(move |db| Self::stored_request(db, &id))
            .await?
            .map(|stored| Self::same_job(stored, launch.source, launch.ephemeral))
            .transpose()
    }

    pub(crate) async fn start(
        self: &Arc<Self>,
        launch: Launch,
        parent: Option<crate::metadata::LaunchParent>,
    ) -> Result<Value, ApiError> {
        if launch.text.trim().is_empty() || launch.request_id.trim().is_empty() {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "exec_input_missing",
                "exec 需要 prompt 与 request_id",
            ));
        }
        let profile = self
            .profiles
            .iter()
            .find(|p| p.source == launch.source)
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_IMPLEMENTED,
                    "exec_unsupported",
                    "此节点没有为该 agent 配置可用的 exec 模式",
                )
            })?;
        let source = launch.source;
        let structured = parent.is_some() && !launch.ephemeral;
        let choice = parent
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(failure)?;
        let command = launch.command(profile, structured)?;
        let id = crate::lifecycle::store::fresh_request_id().map_err(failure)?;
        let job_id = id.clone();
        let req = launch.request_id;
        let ephemeral = launch.ephemeral;
        let (added, receipt) = self.database(move |db| {
            let added = db.execute("INSERT INTO jobs(job_id,request_id,ephemeral,status,source,parent) VALUES (?1,?2,?3,'running',?4,?5) ON CONFLICT(request_id) DO NOTHING", params![job_id,req,ephemeral,source.as_str(),choice])? == 1;
            let stored = Self::stored_request(db, &req)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            Ok((added, stored))
        }).await?;
        let receipt = Self::same_job(receipt, source, ephemeral)?;
        if added {
            let jobs = self.clone();
            tokio::spawn(async move {
                let (mut status, code, mut output) =
                    match run(command, launch.text, &jobs.shutdown).await {
                        Ok(Some((code, success, output))) => {
                            (if success { "succeeded" } else { "failed" }, code, output)
                        }
                        Ok(None) => ("interrupted", None, String::new()),
                        Err(e) => ("failed", None, e.to_string()),
                    };
                let mut sid = None;
                if structured && let Some(native) = native_result(source, &output) {
                    sid = Some(native.0);
                    output = native.1;
                } else if structured && status == "succeeded" {
                    status = "failed";
                    output = "提供方未返回可核实的原生会话 ID".into();
                }
                if let Err(e) = jobs.finish(id, ephemeral, status, code, output, sid).await {
                    crate::log::warn("exec.finish_failed", json!({"error":e.message}));
                }
            });
        }
        Ok(receipt)
    }

    async fn finish(
        self: &Arc<Self>,
        id: String,
        ephemeral: bool,
        status: &'static str,
        code: Option<i32>,
        output: String,
        sid: Option<String>,
    ) -> Result<(), ApiError> {
        let output = if ephemeral {
            self.volatile
                .lock()
                .expect("exec output")
                .insert(id.clone(), output);
            let jobs = Arc::downgrade(self);
            let expiring = id.clone();
            tokio::spawn(async move {
                tokio::time::sleep(OUTPUT_LIFETIME).await;
                if let Some(jobs) = jobs.upgrade() {
                    jobs.volatile.lock().expect("exec output").remove(&expiring);
                }
            });
            None
        } else {
            Some(output)
        };
        self.database(move |db| {
            db.execute(
                "UPDATE jobs SET status=?2,exit_code=?3,output=?4,native_sid=?5 WHERE job_id=?1",
                params![id, status, code, output, sid],
            )
        })
        .await?;
        self.wake.notify_one();
        Ok(())
    }

    pub(crate) async fn read(
        self: &Arc<Self>,
        id: String,
        output: bool,
    ) -> Result<Value, ApiError> {
        let key = id.clone();
        let result = self.database(move |db| db.query_row("SELECT job_id,request_id,ephemeral,status,exit_code,native_sid,json_extract(parent,'$.parent'),CASE WHEN ?2 THEN output END FROM jobs WHERE job_id=?1",
            params![key,output], |r| Ok((Self::receipt(r)?,r.get::<_,Option<String>>(7)?))).optional()).await?;
        let (mut receipt, saved) = result.ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "exec_not_found",
                "找不到该 exec 任务",
            )
        })?;
        if output && receipt["status"] != "running" {
            receipt["output"] = if receipt["ephemeral"] == true {
                let results = self.volatile.lock().expect("exec output");
                json!(results.get(&id).ok_or_else(|| ApiError::new(
                    StatusCode::GONE,
                    "exec_output_expired",
                    "无痕输出已释放"
                ))?)
            } else {
                json!(saved)
            };
        }
        Ok(receipt)
    }

    pub(crate) async fn ack(self: &Arc<Self>, id: String) -> Result<Value, ApiError> {
        let receipt = self.read(id.clone(), false).await?;
        if receipt["status"] == "running" {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "exec_running",
                "任务仍在运行",
            ));
        }
        self.volatile.lock().expect("exec output").remove(&id);
        Ok(receipt)
    }
}

impl Launch {
    fn command(&self, profile: &CliProfile, structured: bool) -> Result<Command, ApiError> {
        let exe = launcher::current_executable(&profile.executable).map_err(|e| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "exec_unavailable",
                e.to_string(),
            )
        })?;
        let mut command = Command::new(exe);
        command.args(&profile.args).current_dir(&self.cwd);
        for name in &profile.env_remove {
            command.env_remove(name);
        }
        command.envs(&profile.env);
        for name in launcher::DENIED_ENV {
            command.env_remove(name);
        }
        match self.source {
            Source::Codex => {
                command.arg("exec");
                if structured {
                    command.arg("--json");
                }
                if self.ephemeral {
                    command.arg("--ephemeral");
                }
                if let Some(model) = &self.model {
                    command.arg("--model").arg(model);
                }
                if let Some(effort) = &self.effort {
                    command
                        .arg("-c")
                        .arg(format!("model_reasoning_effort={}", json!(effort)));
                }
                command.arg("-");
            }
            Source::Claude => {
                command.args([
                    "--print",
                    "--output-format",
                    if structured { "json" } else { "text" },
                ]);
                if self.ephemeral {
                    command.arg("--no-session-persistence");
                }
                if let Some(model) = &self.model {
                    command.arg("--model").arg(model);
                }
                if let Some(effort) = &self.effort {
                    command.arg("--effort").arg(effort);
                }
            }
            _ => {
                return Err(ApiError::new(
                    StatusCode::NOT_IMPLEMENTED,
                    "exec_unsupported",
                    "此 agent 不支持 exec",
                ));
            }
        }
        Ok(command)
    }
}

async fn run(
    mut command: Command,
    prompt: String,
    shutdown: &CancellationToken,
) -> io::Result<Option<(Option<i32>, bool, String)>> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn()?;
    #[cfg(unix)]
    let group = child.id();
    let mut stdin = child.stdin.take().expect("piped input");
    let write = async move { stdin.write_all(prompt.as_bytes()).await };
    tokio::select! {
        result = async { tokio::join!(write, child.wait_with_output()) } => {
            let (sent, result) = result;
            let result = result?;
            let mut output = String::from_utf8_lossy(&result.stdout).into_owned();
            if !result.status.success() && !result.stderr.is_empty() {
                if !output.is_empty() { output.push('\n'); }
                output.push_str(&String::from_utf8_lossy(&result.stderr));
            } else if result.status.success() { sent?; }
            Ok(Some((result.status.code(),result.status.success(),output)))
        }
        _ = shutdown.cancelled() => {
            #[cfg(unix)]
            if let Some(group) = group { unsafe { libc::kill(-(group as i32),libc::SIGKILL); } }
            Ok(None)
        }
    }
}

fn native_result(source: Source, output: &str) -> Option<(String, String)> {
    if source == Source::Claude {
        let value: Value = serde_json::from_str(output.trim()).ok()?;
        return Some((
            value["session_id"].as_str()?.into(),
            value["result"].as_str()?.into(),
        ));
    }
    let mut sid = None;
    let mut answer = String::new();
    for frame in output
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    {
        if frame["type"] == "thread.started" {
            sid = frame["thread_id"].as_str().map(str::to_owned);
        }
        if frame["type"] == "item.completed"
            && frame["item"]["type"] == "agent_message"
            && let Some(text) = frame["item"]["text"].as_str()
        {
            answer = text.to_string();
        }
    }
    Some((sid?, answer))
}

/// Session files can appear after the native process exits or after a node
/// restart. Only settle a durable decision against a unique source/SID pair.
pub(crate) fn track_parents(state: &crate::state::AppState) {
    let (Some(jobs), Some(store)) = (state.exec_jobs.clone(), state.metadata.clone()) else {
        return;
    };
    let reader = state.reader.clone();
    let events = state.ui_events.clone();
    tokio::spawn(async move {
        loop {
            let pending = jobs.database(|db| {
                let mut q=db.prepare("SELECT job_id,source,native_sid,parent FROM jobs WHERE applied=0 AND native_sid IS NOT NULL AND parent IS NOT NULL")?;
                q.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?)))?.collect::<rusqlite::Result<Vec<_>>>()
            }).await;
            let pending = match pending {
                Ok(pending) => pending,
                Err(e) => {
                    crate::log::warn("exec.parents_failed", json!({"error":e.message}));
                    Vec::new()
                }
            };
            let retry = !pending.is_empty();
            if retry {
                let store = store.clone();
                if let Ok(applied) = reader
                    .run(move |s| {
                        let inventory = s.list(true)?;
                        let rows = inventory["sessions"].as_array().expect("session rows");
                        let mut applied = Vec::new();
                        for (job, source, sid, choice) in pending {
                            let mut candidates = rows
                                .iter()
                                .filter(|r| r["source"] == source && r["sid"] == sid);
                            if let Some(uid) = candidates.next().and_then(|r| r["uid"].as_str())
                                && candidates.next().is_none()
                                && let Ok(choice) =
                                    serde_json::from_str::<crate::metadata::LaunchParent>(&choice)
                                && choice.apply(&store, uid).is_ok()
                            {
                                applied.push(job);
                            }
                        }
                        Ok(applied)
                    })
                    .await
                    && !applied.is_empty()
                {
                    let _ = jobs
                        .database(move |db| {
                            for job in applied {
                                db.execute("UPDATE jobs SET applied=1 WHERE job_id=?1", [job])?;
                            }
                            Ok(())
                        })
                        .await;
                    events.publish_sessions();
                }
            }
            tokio::select! {
                _=jobs.shutdown.cancelled()=>break,
                _=jobs.wake.notified()=>{},
                _=tokio::time::sleep(Duration::from_secs(10)),if retry=>{},
            }
        }
    });
}
