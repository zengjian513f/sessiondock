use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io, path::Path};
use tokio::io::{AsyncBufReadExt, BufReader};

#[derive(Deserialize)]
struct Anchor {
    backend: String,
    swarm_id: String,
}

#[derive(Default, Deserialize)]
struct Roster {
    #[serde(default)]
    title: String,
    #[serde(default)]
    members: BTreeMap<String, Member>,
}

#[derive(Deserialize)]
struct Member {
    #[serde(default)]
    role: String,
    #[serde(default)]
    phase: String,
    #[serde(default)]
    desired_state: String,
    #[serde(default)]
    killed: bool,
    #[serde(default)]
    model: String,
}

#[derive(Deserialize, Serialize)]
struct Post {
    seq: u64,
    #[serde(default)]
    agent: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    time: String,
}

/// Read the board owned by the resolved coordinator, including stopped sessions.
/// Agy can append while we read. An unfinished final record belongs to the next read.
pub(crate) async fn read_board(home: &Path, sid: &str) -> Result<Value, String> {
    super::transport::validate_sid(sid)?;
    let directory = home.join("brain").join(sid).join(".system_generated/swarm");
    let Some(anchor) = read_json::<Anchor>(&directory.join("swarm.json")).await? else {
        return Ok(json!({"board": null}));
    };
    if anchor.backend != "local" {
        return Ok(json!({"board": null, "unavailable": "remote"}));
    }
    if anchor.swarm_id != sid {
        return Err("原生 Swarm 看板与当前会话不匹配。".into());
    }
    let roster = read_json::<Roster>(&directory.join("members.json"))
        .await?
        .unwrap_or_default();
    let posts = read_posts(&directory.join("board.jsonl")).await?;
    let members: Vec<_> = roster
        .members
        .into_iter()
        .map(|(name, member)| {
            json!({"name": name, "role": member.role, "phase": member.phase,
            "model": member.model, "killed": member.killed || member.desired_state == "KILLED"})
        })
        .collect();
    Ok(json!({"board": {"title": roster.title, "members": members, "posts": posts}}))
}

async fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    match tokio::fs::read(path).await {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| "原生 Swarm 看板数据暂不可读。".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("无法读取原生 Swarm 看板。".into()),
    }
}

async fn read_posts(path: &Path) -> Result<Vec<Post>, String> {
    let file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err("无法读取原生 Swarm 帖子。".into()),
    };
    let mut reader = BufReader::new(file);
    let mut posts = Vec::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        reader
            .read_until(b'\n', &mut line)
            .await
            .map_err(|_| "无法读取原生 Swarm 帖子。")?;
        if line.last() != Some(&b'\n') {
            return Ok(posts);
        }
        if let Ok(post) = serde_json::from_slice(&line) {
            posts.push(post);
        }
    }
}
