use super::{Args, Client, Result, client::sdk, source_support, wait};
use crate::hub::namespace;
use serde_json::{Value, json};

fn options(args: &Args, body: &mut Value, names: &[&str]) {
    for &key in names {
        if let Some(value) = args.value(key) {
            body[key] = json!(value);
        }
    }
}

pub(super) async fn mode(args: &Args, client: &Client, uid: &str) -> Result<&'static str> {
    match args.value("mode") {
        Some("sdk") => Ok("sdk"),
        Some("cli") => Ok("cli"),
        Some(_) => Err("现有会话的 --mode 须为 sdk 或 cli".into()),
        None if args.flag("agent") || args.flag("turn-id") => Ok("sdk"),
        None if uid.starts_with("tmux:") => Ok("cli"),
        None => {
            let runtime = client.get("/api/session/runtime", &[("uid", uid)]).await?;
            if runtime["sdk"] == true {
                Ok("sdk")
            } else if runtime["tmux"] == true || runtime["external"] == true {
                Ok("cli")
            } else if let Some(id) = args.value("request-id")
                && matches!(args.cmd.as_str(), "send" | "steer")
            {
                match wait::receipt(client, uid, id, "auto", args).await {
                    Ok(row) if row["mode"] == "sdk" => Ok("sdk"),
                    Ok(row) if row["mode"] == "cli" => Ok("cli"),
                    Err(error)
                        if error
                            .downcast_ref::<super::client::HttpError>()
                            .is_none_or(|e| e.status.as_u16() != 404) =>
                    {
                        Err(error)
                    }
                    _ => Err("没有此请求的回执，请指定 --mode sdk 或 cli".into()),
                }
            } else {
                Err(
                    "服务未确认运行模式，请指定 --mode sdk 或 cli；可用 resume 恢复已停止的会话"
                        .into(),
                )
            }
        }
    }
}

async fn send_text(
    args: &Args,
    client: &Client,
    uid: &str,
    mode: &str,
    text: &str,
    id: &str,
    steer: bool,
) -> Result<Value> {
    let mut body = json!({"uid":uid,"text":text,"request_id":id});
    let path = if mode == "cli" {
        "/api/session/conversation/send".to_owned()
    } else {
        if matches!(args.cmd.as_str(), "send" | "steer") {
            options(args, &mut body, &["agent", "model", "effort"]);
        }
        let provider = sdk(uid);
        let method = if steer && provider == "codex-sdk" {
            let current = match args.value("turn-id") {
                Some(id) => id.to_owned(),
                None if args.value("agent").is_none() => client.snapshot(uid).await?["turn"]["id"]
                    .as_str()
                    .ok_or("Codex 没有正在运行的轮次")?
                    .to_owned(),
                None => return Err("引导子代理时需要 --turn-id".into()),
            };
            body["expected_turn_id"] = json!(current);
            "turn"
        } else if steer {
            "steer"
        } else {
            "turn"
        };
        format!("/api/{provider}/{method}")
    };
    let mut result = client
        .post(&path, body)
        .await
        .map_err(|e| format!("请求 {id} 投递失败：{e}"))?;
    result["request_id"] = json!(id);
    if args.flag("wait") {
        result["completion"] = match wait::timed(
            args,
            wait::submission(args, client, uid, Some(id), None, mode),
        )
        .await
        {
            Ok(receipt) => receipt,
            Err(error) if mode == "cli" && result["await_native_echo"] == true => {
                json!({"ok":false,"request_id":id,"state":"sent","consumption":"unverified",
                    "error":format!("提示已提交到终端，原生历史尚未确认：{error}")})
            }
            Err(error) => return Err(format!("请求 {id} 已提交，等待回执失败：{error}").into()),
        };
    }
    Ok(result)
}

pub(super) async fn send(args: &Args, client: &Client) -> Result<Value> {
    args.max_pos(2)?;
    let text = args
        .prompt(args.pos.get(1).map(String::as_str))?
        .ok_or("缺少要发送的提示词")?;
    let steer = args.cmd == "steer";
    if !steer && args.flag("turn-id") {
        return Err("--turn-id 只用于 steer".into());
    }
    let uid = client.resolve(args.required(0, "SID")?).await?;
    let mode = mode(args, client, &uid).await?;
    source_support::sending(args, &uid, mode, steer)?;
    send_text(args, client, &uid, mode, &text, &args.request_id()?, steer).await
}

pub(super) async fn relation_uid(client: &Client, reference: &str) -> Result<String> {
    // A parent or predecessor can own a different node than the new session.
    let (node, reference) = if let Some((name, sid)) =
        reference.split_once('/').filter(|(name, sid)| {
            !name.is_empty() && !name.starts_with('?') && !name.contains(':') && sid.contains(':')
        }) {
        if !client.is_hub() {
            return Err("使用 NODE/SOURCE:SID 指定父会话或前序会话需要连接 Hub，请设置 --hub 或 SESSIONDOCK_URL".into());
        }
        (client.resolve_node(name).await?, sid)
    } else {
        (String::new(), reference)
    };
    if !node.is_empty()
        || namespace::split(reference, true).is_ok()
        || reference.starts_with('?')
        || reference.starts_with("https://")
        || reference.starts_with("http://")
    {
        let row = client.lookup_scoped(reference, &node, false).await?;
        if row["status"] == "found"
            && row["session"]["copied"] != true
            && let Some(uid) = row["session"]["uid"].as_str()
        {
            return Ok(uid.into());
        }
        if row["status"] == "missing" && namespace::split(reference, true).is_ok() {
            return Ok(reference.to_owned());
        }
        return Err("父会话或前序会话无法唯一确定".into());
    }
    client.resolve(reference).await
}

pub(super) async fn create(args: &Args, client: &Client) -> Result<Value> {
    let continuing = args.cmd == "continue";
    args.max_pos(1)?;
    let positional_mode = (!continuing)
        .then(|| args.pos.first().map(String::as_str))
        .flatten();
    if positional_mode.is_some() && args.flag("mode") {
        return Err("创建模式只能指定一次".into());
    }
    let mode = args.value("mode").or(positional_mode).unwrap_or("sdk");
    if !matches!(mode, "sdk" | "cli" | "exec") {
        return Err("创建模式须为 sdk、cli 或 exec".into());
    }
    if mode != "exec" && (args.flag("ephemeral") || args.flag("detach")) {
        return Err("--ephemeral 和 --detach 仅用于 exec".into());
    }
    if mode == "exec" && (continuing || args.flag("create-cwd") || args.flag("wait")) {
        return Err("exec 支持 --detach 或前台等待，需要目标机已有的工作目录".into());
    }
    let prompt = args.prompt(None)?;
    if args.flag("wait") && prompt.is_none() {
        return Err("--wait 需要首条提示词".into());
    }
    client.target_for_create()?;
    let origin = if continuing {
        let uid = relation_uid(client, args.required(0, "前序 UID")?).await?;
        if args.value("cwd").is_some() && args.value("source").is_some() {
            Some((uid, Value::Null))
        } else {
            let info = client
                .get_global("/api/session/info", &[("uid", &uid)])
                .await?;
            Some((uid, info["session"].clone()))
        }
    } else {
        None
    };
    let source = args
        .value("source")
        .or_else(|| origin.as_ref()?.1["source"].as_str())
        .unwrap_or("codex");
    let cwd = args
        .value("cwd")
        .or_else(|| origin.as_ref()?.1["cwd"].as_str())
        .ok_or("缺少目标机器上的 --cwd")?;
    if cwd.trim().is_empty() || source.trim().is_empty() {
        return Err("source 和 cwd 不能为空".into());
    }
    source_support::creation(source, mode, args)?;
    let parent = match args.value("parent") {
        Some(reference) => Some(relation_uid(client, reference).await?),
        None if args.flag("no-parent") => None,
        None => super::origin::detect(client).await?,
    };
    let id = args.request_id()?;
    let mut body = json!({"source":source,"cwd":cwd,"request_id":id});
    options(args, &mut body, &["model", "effort"]);
    if mode == "cli" && (args.flag("model") || args.flag("effort")) {
        body["require_model_options"] = json!(true);
    }
    if args.flag("no-parent") {
        body["no_parent"] = json!(true);
    } else if let Some(uid) = parent {
        body["launch_parent_uid"] = json!(uid);
    }
    if args.flag("create-cwd") {
        body["create_cwd"] = json!(true);
    }
    if let Some((uid, _)) = &origin {
        body["continuation_uid"] = json!(uid);
    }
    if mode == "exec" {
        body["text"] = json!(prompt.ok_or("exec 需要 --prompt 或 --prompt-file")?);
        body["ephemeral"] = json!(args.flag("ephemeral"));
        let mut result = client
            .post("/api/exec/create", body)
            .await
            .map_err(|e| format!("创建请求 {id}: {e}"))?;
        let job_id = result["job_id"]
            .as_str()
            .ok_or("exec 创建回执缺少 job_id")?;
        let reference = client
            .node
            .as_ref()
            .map_or_else(|| job_id.to_owned(), |n| format!("{n}~{job_id}"));
        if !args.flag("detach") {
            result = wait::job(args, client, &reference, true)
                .await
                .map_err(|e| format!("exec {reference}，请求 {id}: {e}"))?;
        }
        result["job_ref"] = json!(reference);
        result["request_id"] = json!(id);
        return Ok(result);
    }
    let path = if mode == "cli" {
        "/api/term/create"
    } else if source == "codex" {
        "/api/codex-sdk/create"
    } else {
        "/api/native-sdk/create"
    };
    let mut result = client
        .post(path, body)
        .await
        .map_err(|e| format!("创建请求 {id}: {e}"))?;
    let uid = match (mode, result["uid"].as_str(), result["name"].as_str()) {
        (_, Some(uid), _) => uid.to_owned(),
        ("cli", None, Some(name)) => format!("tmux:{name}"),
        _ => return Err(format!("创建请求 {id} 返回了缺少身份的回执").into()),
    };
    result["uid"] = json!(uid);
    result["request_id"] = json!(id);
    if let Some(text) = prompt {
        match send_text(args, client, &uid, mode, &text, &id, false).await {
            Ok(submission) => {
                if submission["completion"]["ok"] == false {
                    result["ok"] = json!(false);
                }
                result["submission"] = submission;
            }
            Err(error) => {
                result["ok"] = json!(false);
                result["submission_error"] = json!(error.to_string());
                if mode == "cli" {
                    result["action"] =
                        json!("使用 terminal 打开本次启动回执，处理原生界面后用原请求 ID 重试。");
                }
            }
        }
    }
    Ok(result)
}

pub(super) async fn resume(args: &Args, client: &Client) -> Result<Value> {
    args.max_pos(1)?;
    let uid = client.resolve(args.required(0, "SID")?).await?;
    let mode = args.value("mode").unwrap_or("sdk");
    let path = match mode {
        "cli" if matches!(source_support::provider(&uid), "shell" | "tmux") => {
            return Err("resume 需要已识别的原生会话 UID；可用 terminal 连接正在运行的 PTY".into());
        }
        "cli" => "/api/term/takeover".to_owned(),
        "sdk" => {
            source_support::sdk_source(source_support::provider(&uid))?;
            format!("/api/{}/open", sdk(&uid))
        }
        _ => return Err("resume --mode 须为 sdk 或 cli".into()),
    };
    let prompt = args.prompt(None)?;
    if args.flag("wait") && prompt.is_none() {
        return Err("--wait 需要提示词".into());
    }
    let id = args.request_id()?;
    let mut result = client
        .post(&path, json!({"uid":uid,"request_id":id}))
        .await?;
    result["uid"] = json!(uid);
    if let Some(text) = prompt {
        if result["needs_confirm"] == true {
            return Err("外部 CLI 的接管需要用户在终端入口确认".into());
        }
        result["submission"] = send_text(args, client, &uid, mode, &text, &id, false).await?;
    }
    Ok(result)
}
