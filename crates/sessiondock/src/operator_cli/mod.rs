//! Session operations through the same Hub and node contracts as the web client.
mod args;
mod client;
mod help;
mod manage;
mod origin;
mod public;
mod session;
mod source_support;
mod terminal;
mod wait;
mod watch;

use args::Args;
use client::Client;
use serde_json::{Value, json};
use std::{ffi::OsString, io::Write};
pub(super) type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub const HELP: &str = r#"sessiondock [--hub URL] [--node NAME|ID] [--json] COMMAND [OPTIONS]

常用操作
  list [--active] [--since 7d]             查找会话
  create --cwd DIR [-p TEXT]               新建 SDK 会话（默认）
  create exec --ephemeral --cwd DIR -p TEXT  无痕短任务，只需最终结果时使用
  send SID -p TEXT                         给 SDK 或交互式 CLI 投递
  status SID / history SID / wait SID --request ID   查看状态、原文或等待投递结果

按用途查命令
  查找          nodes  models  list  search  resolve
  新建与接续    create [sdk|cli|exec]  resume  continue
  通讯与进度    send  steer  status  history  watch  wait
  队列与审批    queue [cancel|retry|steer]  requests  respond
  运行与终端    interrupt  stop [--tree]  freeze  thaw  terminal
  历史与关系    fork  compact  rewind  tree  parent
  整理与资源    rename  group  star  unstar  usage  resources
  迁移与回收    move  delete [--tree]  trash [list|restore|purge]

逐条帮助    sessiondock COMMAND --help 或 sessiondock help COMMAND
创建模式    sessiondock create sdk --help / create cli --help / create exec --help
运行能力    steer、队列、审批、中断和历史编辑走 SDK，具体能力取决于来源。
            terminal、freeze、thaw 需要受控终端。exec 作业用 status / wait --job-id JOB_REF。
选项取值    以 -- 开头的字面值使用 --prompt=--text 等带等号的写法。
公共选项    --hub URL  --node NAME|ID  --json  -h, --help
连接        --hub 默认取 SESSIONDOCK_URL，未设置时使用 http://127.0.0.1:8742/。
            认证代理可用 SESSIONDOCK_AUTHORIZATION 或 SESSIONDOCK_COOKIE。
"#;

fn emit(value: &Value, json: bool) -> Result<()> {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    if json {
        serde_json::to_writer(&mut out, value)?;
    } else if let Some(output) = value["output"]
        .as_str()
        .filter(|_| value["job_id"].is_string())
    {
        write!(out, "{output}")?;
        if output.ends_with('\n') {
            return Ok(out.flush()?);
        }
    } else {
        serde_json::to_writer_pretty(&mut out, value)?;
    }
    writeln!(out)?;
    Ok(out.flush()?)
}

fn route_segment(uid: &str) -> Result<String> {
    let mut url = reqwest::Url::parse("http://localhost/")?;
    url.path_segments_mut().map_err(|_| "无效 UID")?.push(uid);
    Ok(url.path().trim_start_matches('/').to_owned())
}

fn cutoff(since: &str) -> Result<f64> {
    use chrono::{DateTime, NaiveDate};
    if let Ok(date) = DateTime::parse_from_rfc3339(since) {
        return Ok(date.timestamp() as f64);
    }
    if let Ok(date) = NaiveDate::parse_from_str(since, "%Y-%m-%d") {
        return Ok(date
            .and_hms_opt(0, 0, 0)
            .ok_or("日期无效")?
            .and_utc()
            .timestamp() as f64);
    }
    for (unit, factor) in [
        ("s", 1.),
        ("m", 60.),
        ("h", 3600.),
        ("d", 86400.),
        ("w", 604800.),
    ] {
        if let Some(n) = since.strip_suffix(unit) {
            return Ok(std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs_f64()
                - n.parse::<u64>()? as f64 * factor);
        }
    }
    Err("--since 需要 7d、24h、UTC 日期或 RFC3339 时间".into())
}

async fn catalog(args: &Args, client: &Client) -> Result<Value> {
    match args.cmd.as_str() {
        "nodes" => {
            args.max_pos(0)?;
            let mut catalog = client.get_global("/api/nodes", &[]).await?;
            if let Some(node) = &client.node {
                let rows = catalog["nodes"]
                    .as_array_mut()
                    .ok_or("节点清单缺少 nodes")?;
                rows.retain(|row| row["id"] == *node);
            }
            Ok(catalog)
        }
        "models" => {
            args.max_pos(0)?;
            let source = args.option("source")?;
            source_support::model_source(source)?;
            let refresh = args.flag("refresh");
            match args.value("mode").unwrap_or("sdk") {
                "cli" => {
                    let mut query = vec![("source", source)];
                    if refresh {
                        query.push(("refresh", "1"));
                    }
                    client.get("/api/term/models", &query).await
                }
                "sdk" if source == "codex" => {
                    let query = if refresh {
                        &[("refresh", "1")][..]
                    } else {
                        &[][..]
                    };
                    client.get("/api/codex-sdk/models", query).await
                }
                "sdk" => {
                    let mut body = json!({"source":source});
                    if let Some(cwd) = args.value("cwd") {
                        body["cwd"] = json!(cwd);
                    }
                    if refresh {
                        body["refresh"] = json!(true);
                    }
                    client.post("/api/native-sdk/models", body).await
                }
                _ => Err("models --mode 需要 sdk 或 cli".into()),
            }
        }
        "resolve" => {
            args.max_pos(1)?;
            let reference = match (args.pos.first(), args.value("sid")) {
                (Some(s), None) => s.as_str(),
                (None, Some(s)) => s,
                _ => return Err("resolve 需要一个 SID 或 UID".into()),
            };
            if let Some(source) = args.value("source") {
                if reference.contains(':') && !reference.starts_with(&format!("{source}:")) {
                    return Err("--agent 与 SID 的来源不一致".into());
                }
                if !reference.contains(':') {
                    return client.lookup(&format!("{source}:{reference}")).await;
                }
            }
            client.lookup(reference).await
        }
        "search" => {
            args.max_pos(1)?;
            let mut query = vec![("q", args.required(0, "QUERY")?)];
            for field in ["limit", "source"] {
                if let Some(v) = args.value(field) {
                    query.push((field, v));
                }
            }
            for field in ["case", "regex", "word"] {
                if args.flag(field) {
                    query.push((field, "1"));
                }
            }
            if !client.legacy {
                query.push(("identity", "sid"));
            }
            client.get("/api/search", &query).await
        }
        _ => {
            args.max_pos(0)?;
            let mut query = Vec::new();
            if args.flag("force") {
                query.push(("force", "1"));
            }
            if let Some(v) = args.value("project") {
                query.push(("project", v));
            }
            let since = args.value("since").map(cutoff).transpose()?;
            let identity = if client.legacy {
                &[][..]
            } else {
                &[("identity", "sid")][..]
            };
            query.extend_from_slice(identity);
            let (live, mut value) = if args.flag("active") {
                tokio::try_join!(
                    client.get("/api/live", identity),
                    client.get("/api/sessions", &query),
                )?
            } else {
                (Value::Null, client.get("/api/sessions", &query).await?)
            };
            let key = |r: &Value| {
                ["node_id", "source", "sid", "record"]
                    .map(|k| r[k].as_str().unwrap_or("").to_owned())
            };
            let active: std::collections::HashSet<_> = live["sessions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|r| r["active"] == true)
                .map(key)
                .collect();
            if let Some(rows) = value["sessions"].as_array_mut() {
                rows.retain(|r| {
                    args.value("source").is_none_or(|s| r["source"] == s)
                        && (!args.flag("active")
                            || active.contains(&key(r))
                            || live["uids"]
                                .as_array()
                                .is_some_and(|ids| ids.contains(&r["uid"])))
                        && since.is_none_or(|cutoff| {
                            let stamp = &r["updated"];
                            stamp
                                .as_f64()
                                .or_else(|| {
                                    chrono::DateTime::parse_from_rfc3339(stamp.as_str()?)
                                        .ok()
                                        .map(|t| t.timestamp() as f64)
                                })
                                .is_some_and(|ts| ts >= cutoff)
                        })
                });
            }
            Ok(value)
        }
    }
}

async fn query(args: &Args, client: &Client) -> Result<Value> {
    let job = match (args.value("job-id"), args.pos.as_slice()) {
        (Some(job), []) => Some(job),
        (None, [kind, id]) if kind == "exec" => Some(id.as_str()),
        (Some(_), _) => return Err("--job-id 不能与 UID 同时指定".into()),
        _ => None,
    };
    if let Some(job) = job {
        if !matches!(args.cmd.as_str(), "wait" | "status") {
            return Err("exec 回执支持 status 和 wait".into());
        }
        let mut row = wait::job(args, client, job, args.cmd == "wait").await?;
        let (owner, id) = wait::job_parts(client, job)?;
        row["job_ref"] = json!(owner.map_or_else(|| id.to_owned(), |n| format!("{n}~{id}")));
        return Ok(row);
    }
    args.max_pos(1)?;
    let reference = args.required(0, "SID")?;
    let uid = if args.cmd == "wait" {
        wait::stable_read(|| client.resolve(reference)).await?
    } else {
        client.resolve(reference).await?
    };
    if args.flag("agent") {
        if args.cmd == "history" {
            source_support::agent_selector(&uid)?;
        } else {
            source_support::sdk_agent_selector(&uid)?;
        }
    }
    match args.cmd.as_str() {
        "status" if !args.flag("request-id") => {
            if uid.starts_with("tmux:") {
                return terminal::launch(client, &uid).await;
            }
            client.get("/api/session/runtime", &[("uid", &uid)]).await
        }
        "status" | "wait" => {
            let mode = args.value("mode").unwrap_or("auto");
            if !matches!(mode, "sdk" | "cli" | "auto") {
                return Err("查询回执的 --mode 须为 sdk 或 cli".into());
            }
            if args.cmd == "status" {
                wait::receipt(client, &uid, args.option("request-id")?, mode, args).await
            } else {
                wait::submission(
                    args,
                    client,
                    &uid,
                    args.value("request-id"),
                    args.value("turn-id"),
                    mode,
                )
                .await
            }
        }
        "history" => {
            let mut path = format!("/api/messages/{}", route_segment(&uid)?);
            let mut query = vec![];
            if args.flag("cursor") || args.flag("limit") {
                if args.flag("start") {
                    return Err("--start 与分页 --cursor/--limit 不能同时指定".into());
                }
                path.push_str("/page");
                if !args.flag("cursor") {
                    query.push(("cursor", "first"));
                }
            }
            for opt in ["cursor", "limit", "agent", "start"] {
                if let Some(v) = args.value(opt) {
                    query.push((opt, v));
                }
            }
            client.get(&path, &query).await
        }
        _ => unreachable!(),
    }
}

pub async fn run(arguments: &[OsString]) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse(arguments)?;
    if args.flag("help") || args.cmd == "help" {
        return help::show(&args);
    }
    args.check()?;
    let client = Client::new(&args).await?;
    let result = match args.cmd.as_str() {
        "nodes" | "models" | "list" | "resolve" | "search" => catalog(&args, &client).await?,
        "wait" => wait::timed(&args, query(&args, &client)).await?,
        "status" | "history" => query(&args, &client).await?,
        "watch" => return watch::run(&args, &client).await,
        "create" | "continue" => session::create(&args, &client).await?,
        "resume" => session::resume(&args, &client).await?,
        "send" | "steer" => session::send(&args, &client).await?,
        cmd => manage::run(cmd, &args, &client).await?,
    };
    emit(
        &public::render(&client, &args.cmd, result.clone()).await?,
        args.flag("json"),
    )?;
    if result["ephemeral"] == true && result["output"].is_string() {
        let reference = result["job_ref"].as_str().ok_or("无痕回执缺少 job_ref")?;
        let (owner, id) = wait::job_parts(&client, reference)?;
        let mut body = json!({"job_id":id});
        if let Some(owner) = owner {
            body["_node"] = json!(owner);
        }
        client.post_global("/api/exec/ack", body).await?;
    }
    if [
        &result,
        &result["raw"],
        &result["submission"],
        &result["completion"],
        &result["submission"]["completion"],
        &result["submission"]["raw"],
    ]
    .iter()
    .any(|row| {
        row["ok"] == false
            || row["task_status"] == "failed"
            || (matches!(
                args.cmd.as_str(),
                "send" | "steer" | "create" | "continue" | "resume"
            ) && row["accepted"] == false)
            || matches!(
                row["status"].as_str(),
                Some("failed" | "interrupted" | "cancelled")
            )
            || matches!(
                row["state"].as_str(),
                Some("failed" | "unknown" | "cancelled" | "error")
            )
            || matches!(
                row["turn_status"].as_str(),
                Some("failed" | "interrupted" | "cancelled")
            )
    }) || (args.cmd == "resolve" && result["status"] != "found")
        || (args.cmd == "move"
            && result["phase"] == "aborted"
            && (args.flag("confirm") || result["error"].is_string()))
    {
        return Err("操作未完成，详情见上面的回执".into());
    }
    Ok(())
}
