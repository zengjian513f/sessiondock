//! Grok Unified's persisted agent.v1 protobufs. Field numbers come from the
//! installed client's ConversationStateStructure and ConversationTurnStructure.
//! Traverse only the manifest's selected root. Other blobs may be superseded
//! turns, forks, system prompts or model context, not visible conversation.
use prost::Message;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{collections::HashMap, io, io::Write};

#[derive(Message)]
struct Conversation {
    #[prost(bytes = "vec", repeated, tag = "1")]
    model_messages: Vec<Vec<u8>>,
    #[prost(bytes = "vec", repeated, tag = "8")]
    turns: Vec<Vec<u8>>,
}

#[derive(Message)]
struct Turn {
    #[prost(message, optional, tag = "1")]
    agent: Option<AgentTurn>,
    #[prost(message, optional, tag = "2")]
    shell: Option<ShellTurn>,
}

#[derive(Message)]
struct AgentTurn {
    #[prost(bytes = "vec", tag = "1")]
    user: Vec<u8>,
    #[prost(bytes = "vec", repeated, tag = "2")]
    steps: Vec<Vec<u8>>,
}

#[derive(Message)]
struct User {
    #[prost(string, tag = "1")]
    text: String,
    #[prost(bool, tag = "5")]
    simulated: bool,
    #[prost(bytes = "vec", tag = "18")]
    text_blob: Vec<u8>,
    #[prost(bool, tag = "24")]
    steer: bool,
    #[prost(uint64, optional, tag = "25")]
    started: Option<u64>,
}

#[derive(Message)]
struct Step {
    #[prost(message, optional, tag = "1")]
    assistant: Option<Assistant>,
    #[prost(message, optional, tag = "2")]
    tool: Option<Tool>,
    #[prost(message, optional, tag = "3")]
    thought: Option<Thought>,
}

#[derive(Message)]
struct Assistant {
    #[prost(string, tag = "1")]
    text: String,
    #[prost(uint64, optional, tag = "2")]
    started: Option<u64>,
}
#[derive(Message)]
struct Thought {
    #[prost(string, tag = "1")]
    text: String,
    #[prost(uint64, optional, tag = "3")]
    started: Option<u64>,
}
#[derive(Message)]
struct Tool {
    #[prost(string, tag = "57")]
    id: String,
    #[prost(uint64, optional, tag = "59")]
    started: Option<u64>,
    #[prost(uint64, optional, tag = "60")]
    completed: Option<u64>,
}
#[derive(Message)]
struct ShellTurn {
    #[prost(bytes = "vec", tag = "1")]
    command: Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    output: Vec<u8>,
}
#[derive(Message)]
struct ShellCommand {
    #[prost(string, tag = "1")]
    command: String,
}
#[derive(Message)]
struct ShellOutput {
    #[prost(string, tag = "1")]
    stdout: String,
    #[prost(string, tag = "2")]
    stderr: String,
}

fn blob(db: &Connection, id: &[u8]) -> io::Result<Vec<u8>> {
    db.prepare_cached("SELECT value FROM cursorDiskKV WHERE key='agentKv:blob:' || lower(hex(?1))")
        .and_then(|mut stmt| stmt.query_row([id], |r| r.get(0)))
        .map_err(io::Error::other)
}

fn decode<T: Message + Default>(db: &Connection, id: &[u8]) -> io::Result<T> {
    T::decode(blob(db, id)?.as_slice()).map_err(io::Error::other)
}

#[derive(Default)]
struct ToolMessages {
    calls: HashMap<String, Value>,
    results: HashMap<String, Value>,
}

impl ToolMessages {
    fn read(db: &Connection, root: &Conversation) -> io::Result<Self> {
        let mut messages = Self::default();
        for id in &root.model_messages {
            let bytes = blob(db, id)?;
            let msg: Value = serde_json::from_slice(&bytes)?;
            if !matches!(msg["role"].as_str(), Some("assistant" | "tool")) {
                continue;
            }
            for block in msg["content"].as_array().into_iter().flatten() {
                let Some(key) = block["toolCallId"].as_str() else {
                    continue;
                };
                match block["type"].as_str() {
                    Some("tool-call") => {
                        messages.calls.insert(key.into(), json!({"id":key,"name":block["toolName"],"arguments":block.get("input").unwrap_or(&block["args"])}));
                    }
                    Some("tool-result") => {
                        let value = block.get("output").unwrap_or(&block["result"]);
                        let content = value.get("value").unwrap_or(value);
                        messages.results.insert(
                            key.into(),
                            if content.is_string() {
                                content.clone()
                            } else {
                                json!(content.to_string())
                            },
                        );
                    }
                    _ => {}
                }
            }
        }
        Ok(messages)
    }
}

fn line(out: &mut Vec<u8>, value: Value) -> io::Result<()> {
    serde_json::to_writer(&mut *out, &value)?;
    out.write_all(b"\n")
}

// Linear manifests keep previous turns and model messages in sequenced KV rows.
// The current turn stays in the root header and can change on every native commit.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinearRoot {
    version: u64,
    turns: [u64; 2],
    body: [u64; 2],
    archives: [u64; 2],
    prompt_prefix: Vec<String>,
    summary_slot: Vec<String>,
    last_turn: Option<String>,
    structure_id: Option<String>,
    #[serde(default)]
    epoch: u64,
}

fn blob_id(hex: &str) -> io::Result<Vec<u8>> {
    if hex.len() != 64 || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(io::Error::other("invalid Grok blob reference"));
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).map_err(io::Error::other))
        .collect()
}

fn linear_list(db: &Connection, list: &str, [start, end]: [u64; 2]) -> io::Result<Vec<Vec<u8>>> {
    let key = |seq: u64| format!("agentHost:{list}:{seq:012}");
    let mut stmt = db
        .prepare_cached("SELECT key,value FROM cursorDiskKV WHERE key>=?1 AND key<?2 ORDER BY key")
        .map_err(io::Error::other)?;
    let mut rows = stmt
        .query([key(start), key(end)])
        .map_err(io::Error::other)?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().map_err(io::Error::other)? {
        let actual: String = row.get(0).map_err(io::Error::other)?;
        if actual != key(start + ids.len() as u64) {
            return Err(io::Error::other("missing Grok list entry"));
        }
        ids.push(row.get(1).map_err(io::Error::other)?);
    }
    if end.checked_sub(start) != Some(ids.len() as u64) {
        return Err(io::Error::other("incomplete Grok list"));
    }
    Ok(ids)
}

fn selected_root(db: &Connection, manifest: &Value) -> io::Result<Conversation> {
    let root_id = manifest["latestRootBlobIdHex"]
        .as_str()
        .ok_or_else(|| io::Error::other("missing Grok transcript root"))?;
    let bytes = blob(db, &blob_id(root_id)?)?;
    match manifest["manifestVersion"].as_u64() {
        Some(1) => Conversation::decode(bytes.as_slice()).map_err(io::Error::other),
        Some(2) => {
            let (len, body) = bytes
                .split_at_checked(4)
                .ok_or_else(|| io::Error::other("missing Grok root header"))?;
            let size = u32::from_le_bytes(len.try_into().unwrap()) as usize;
            let header: LinearRoot = serde_json::from_slice(
                body.get(..size)
                    .ok_or_else(|| io::Error::other("incomplete Grok root header"))?,
            )?;
            let heads = &manifest["listHeads"];
            if header.version != 1
                || heads["turns"] != header.turns[1]
                || heads["prompt"] != header.body[1]
                || heads["archives"] != header.archives[1]
                || header.epoch != manifest["conversionEpoch"].as_u64().unwrap_or(0)
                || header.structure_id.as_deref() != manifest["latestStructureIdHex"].as_str()
            {
                return Err(io::Error::other("Grok root differs from manifest"));
            }
            let mut turns = linear_list(db, "turns", header.turns)?;
            if let Some(last) = header.last_turn {
                turns.push(blob_id(&last)?)
            }
            let mut model_messages = header
                .prompt_prefix
                .iter()
                .chain(&header.summary_slot)
                .map(|id| blob_id(id))
                .collect::<io::Result<Vec<_>>>()?;
            model_messages.extend(linear_list(db, "prompt", header.body)?);
            Ok(Conversation {
                turns,
                model_messages,
            })
        }
        version => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("unsupported Grok manifest version {version:?}"),
        )),
    }
}

/// A committed `/rewind` that Grok Unified writes back to the stored turns
/// only with the next prompt. Until then Grok shows the conversation as cut.
#[derive(serde::Deserialize)]
pub(super) struct PendingRewind {
    turn_count: usize,
    last_turn_id: Vec<u8>,
    prompts_before: usize,
}

pub(super) fn history(
    db: &Connection,
    manifest: &Value,
    pending: Option<&PendingRewind>,
) -> io::Result<Vec<u8>> {
    let root = selected_root(db, manifest)?;
    // A pending rewind picked on another conversation state no longer applies.
    let keep_prompts = pending
        .filter(|p| p.turn_count == root.turns.len() && root.turns.last() == Some(&p.last_turn_id))
        .map(|p| p.prompts_before);
    let mut prompts = 0;
    let mut out = Vec::new();
    let mut tools = None;
    for (index, id) in root.turns.iter().enumerate() {
        let turn: Turn = decode(db, id)?;
        if turn.agent.is_some() {
            if keep_prompts == Some(prompts) {
                break;
            }
            prompts += 1;
        }
        if let Some(agent) = turn.agent {
            let user: User = decode(db, &agent.user)?;
            if !user.simulated {
                let text = if user.text.is_empty() && !user.text_blob.is_empty() {
                    String::from_utf8(blob(db, &user.text_blob)?).map_err(io::Error::other)?
                } else {
                    user.text
                };
                let mut record = json!({"type":"user","timestamp":user.started,"prompt_index":index,"content":text});
                // Only a message sent while Grok was working is stored
                // inside the <user_query> envelope; typed text is verbatim.
                if user.steer {
                    record["steer"] = json!(true);
                }
                line(&mut out, record)?;
            }
            for id in agent.steps {
                let step: Step = decode(db, &id)?;
                if let Some(reply) = step.assistant {
                    line(
                        &mut out,
                        json!({"type":"assistant","content":reply.text,"timestamp":reply.started}),
                    )?;
                } else if let Some(thought) = step.thought {
                    line(
                        &mut out,
                        json!({"type":"reasoning","summary":thought.text,"timestamp":thought.started}),
                    )?;
                } else if let Some(tool) = step.tool {
                    if tools.is_none() {
                        tools = Some(ToolMessages::read(db, &root)?);
                    }
                    if let Some(messages) = &tools {
                        let call = messages
                            .calls
                            .get(&tool.id)
                            .cloned()
                            .unwrap_or_else(|| json!({"id":tool.id,"name":"tool"}));
                        line(
                            &mut out,
                            json!({"type":"assistant","timestamp":tool.started,"tool_calls":[call]}),
                        )?;
                        if let Some(result) = messages.results.get(&tool.id) {
                            line(
                                &mut out,
                                json!({"type":"tool_result","timestamp":tool.completed,"tool_call_id":tool.id,"content":result}),
                            )?;
                        }
                    }
                }
            }
        } else if let Some(shell) = turn.shell {
            let command: ShellCommand = decode(db, &shell.command)?;
            let id = format!("shell-{index}");
            line(
                &mut out,
                json!({"type":"assistant","tool_calls":[{"id":id,"name":"shell","arguments":{"command":command.command}}]}),
            )?;
            if !shell.output.is_empty() {
                let output: ShellOutput = decode(db, &shell.output)?;
                line(
                    &mut out,
                    json!({"type":"tool_result","tool_call_id":id,"content":format!("{}{}",output.stdout,output.stderr)}),
                )?;
            }
        }
    }
    Ok(out)
}
