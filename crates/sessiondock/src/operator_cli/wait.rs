use super::{Args, Client, Result, client::sdk};
use serde_json::{Value, json};
use std::{collections::HashSet, time::Duration};

pub(super) struct Events {
    response: reqwest::Response,
    buffer: Vec<u8>,
    next_line: usize,
    data: Vec<u8>,
    pub event: String,
    pub id: Option<String>,
}
impl Events {
    pub fn new(response: reqwest::Response) -> Self {
        Self {
            response,
            buffer: Vec::new(),
            next_line: 0,
            data: Vec::new(),
            event: String::new(),
            id: None,
        }
    }
    pub async fn next(&mut self) -> Result<Option<Value>> {
        self.event.clear();
        self.id = None;
        let mut search = self.next_line;
        loop {
            if let Some(end) = self.buffer[search..].iter().position(|b| *b == b'\n') {
                let end = end + search;
                let line = &self.buffer[self.next_line..end];
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                self.next_line = end + 1;
                search = self.next_line;
                if line.is_empty() && !self.data.is_empty() {
                    let data = serde_json::from_slice(&self.data)?;
                    self.data.clear();
                    return Ok(Some(data));
                }
                if let Some(event) = line.strip_prefix(b"event:") {
                    self.event = std::str::from_utf8(event)?.trim().to_owned();
                }
                if let Some(id) = line.strip_prefix(b"id:") {
                    self.id = Some(std::str::from_utf8(id)?.trim().to_owned());
                }
                if let Some(data) = line.strip_prefix(b"data:") {
                    if !self.data.is_empty() {
                        self.data.push(b'\n');
                    }
                    self.data
                        .extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
                }
            } else {
                self.buffer.drain(..self.next_line);
                self.next_line = 0;
                search = self.buffer.len();
                let chunk = tokio::time::timeout(Duration::from_secs(45), self.response.chunk())
                    .await
                    .map_err(|_| {
                        std::io::Error::new(std::io::ErrorKind::TimedOut, "事件流心跳超时")
                    })??;
                match chunk {
                    Some(bytes) => self.buffer.extend_from_slice(&bytes),
                    None => return Ok(None),
                }
            }
        }
    }
}

pub(super) async fn timed<T>(args: &Args, task: impl Future<Output = Result<T>>) -> Result<T> {
    match args.value("timeout") {
        Some(seconds) => Ok(
            tokio::time::timeout(Duration::from_secs(seconds.parse()?), task)
                .await
                .map_err(|_| "等待超时，可使用相同的会话及回执 ID 继续查询")??,
        ),
        None => task.await,
    }
}

/// Only live history growth is safe to retry here. The enclosing wait owns
/// the deadline, including reference resolution and all subsequent polls.
pub(super) async fn stable_read<T, F: Future<Output = Result<T>>>(
    mut read: impl FnMut() -> F,
) -> Result<T> {
    loop {
        match read().await {
            Err(error)
                if error
                    .downcast_ref::<super::client::HttpError>()
                    .is_some_and(super::client::HttpError::session_changed) =>
            {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            result => return result,
        }
    }
}

pub(super) async fn receipt(
    client: &Client,
    uid: &str,
    id: &str,
    mode: &str,
    args: &Args,
) -> Result<Value> {
    let mut query = vec![("uid", uid), ("request_id", id)];
    if let Some(agent) = args.value("agent") {
        query.push(("agent", agent));
    }
    let cli = mode == "cli" || (mode == "auto" && uid.starts_with("tmux:"));
    if !cli {
        match client.get("/api/session/submission", &query).await {
            Ok(mut row) => {
                row["mode"] = json!("sdk");
                if row["runtime_error"]
                    .as_str()
                    .is_some_and(|message| !message.is_empty())
                {
                    row["task_status"] = json!("failed");
                }
                return Ok(row);
            }
            Err(error)
                if mode == "auto"
                    && args.value("agent").is_none()
                    && error
                        .downcast_ref::<super::client::HttpError>()
                        .is_some_and(|e| matches!(e.status.as_u16(), 404 | 501)) => {}
            Err(error) => return Err(error),
        }
    }
    if args.value("agent").is_some() {
        return Err("CLI 回执不支持 --agent".into());
    }
    let mut row = client.get("/api/session/conversation", &query).await?;
    // Conversation responses also carry the unrelated Web draft. A receipt query
    // should not export another editor's saved text.
    if let Some(map) = row.as_object_mut() {
        map.remove("draft");
    }
    row["mode"] = json!("cli");
    Ok(row)
}

fn turn_terminal(status: &Value) -> bool {
    matches!(
        status.as_str(),
        Some("completed" | "failed" | "interrupted" | "cancelled" | "canceled")
    )
}

async fn find_turn(
    client: &Client,
    uid: &str,
    turn: &str,
    agent: Option<&str>,
) -> Result<Option<Value>> {
    if sdk(uid) != "codex-sdk" {
        return Err("按 turn ID 查询仅支持 Codex SDK；其他来源请用 --request-id".into());
    }
    let mut body = json!({"uid":uid});
    if let Some(agent) = agent {
        body["agent"] = json!(agent);
    }
    let mut cursors = HashSet::new();
    loop {
        let result = client.post("/api/codex-sdk/turns", body.clone()).await?;
        let page = &result["raw"];
        if let Some(row) = page["data"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|row| row["id"] == turn)
        {
            return Ok(Some(row.clone()));
        }
        let Some(cursor) = page["nextCursor"].as_str().filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        if !cursors.insert(cursor.to_owned()) {
            return Err("服务重复返回相同的轮次分页游标".into());
        }
        body["cursor"] = json!(cursor);
    }
}

pub(super) async fn submission(
    args: &Args,
    client: &Client,
    uid: &str,
    id: Option<&str>,
    turn: Option<&str>,
    mode: &str,
) -> Result<Value> {
    if id.is_some() == turn.is_some() {
        return Err("wait 需要 --request-id 或 --turn-id 之一".into());
    }
    if turn.is_some() && mode == "cli" {
        return Err("--turn-id 仅适用于 SDK".into());
    }
    loop {
        if let Some(id) = id {
            let mut row = stable_read(|| receipt(client, uid, id, mode, args)).await?;
            let state = row["state"].as_str().ok_or("回执缺少投递状态")?;
            if matches!(state, "failed" | "unknown" | "cancelled" | "error") {
                return Ok(row);
            }
            if matches!(state, "completed" | "sent") {
                if row["mode"] == "sdk" && sdk(uid) == "codex-sdk" {
                    if turn_terminal(&row["turn_status"]) {
                        return Ok(row);
                    }
                    if row["turn_id"].as_str().is_none() {
                        row["task_status"] = json!("unknown");
                        return Ok(row);
                    }
                } else if row["mode"] == "cli"
                    && row["await_native_echo"] == true
                    && row["consumption"] != "observed"
                {
                    stable_read(|| super::terminal::observe_first_input(client, uid)).await?;
                } else if row["runtime_state"].as_str().is_none_or(str::is_empty) {
                    if row["task_status"].is_null() {
                        row["task_status"] = json!("unknown");
                    }
                    return Ok(row);
                }
            }
        } else if let Some(turn) = turn {
            let row = stable_read(|| find_turn(client, uid, turn, args.value("agent")))
                .await?
                .ok_or("找不到指定的轮次")?;
            if turn_terminal(&row["status"]) {
                return Ok(row);
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

pub(super) fn job_parts<'a>(
    client: &'a Client,
    reference: &'a str,
) -> Result<(Option<&'a str>, &'a str)> {
    let (owner, id) = match reference.split_once('~') {
        Some((owner, id)) if crate::hub::identity::is_node_id(owner) => {
            if !client.is_hub() || client.node.as_deref().is_some_and(|node| node != owner) {
                return Err("job ID 的机器与 --node 不一致".into());
            }
            (Some(owner), id)
        }
        _ => (client.node.as_deref(), reference),
    };
    if client.is_hub() && owner.is_none() {
        return Err("Hub 查询 exec 需要 --node 或完整的 job_ref".into());
    }
    if id.is_empty() {
        return Err("缺少 job ID".into());
    }
    Ok((owner, id))
}

pub(super) async fn job(
    args: &Args,
    client: &Client,
    reference: &str,
    wait: bool,
) -> Result<Value> {
    let (owner, id) = job_parts(client, reference)?;
    let mut query = vec![("job_id", id)];
    if let Some(node) = owner {
        query.push(("node", node));
    }
    timed(args, async {
        loop {
            let status = client.get("/api/exec/status", &query).await?;
            if !wait {
                return Ok(status);
            }
            match status["status"].as_str() {
                Some("succeeded" | "failed" | "interrupted") => {
                    return client.get("/api/exec/output", &query).await;
                }
                Some("queued" | "starting" | "running" | "pending") => (),
                _ => return Err(format!("未知的 exec 状态 {}", status["status"]).into()),
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
    })
    .await
}
