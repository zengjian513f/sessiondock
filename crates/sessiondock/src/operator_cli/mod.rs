//! Session operations through the same Hub and node contracts as the web client.
mod args;
mod client;
mod manage;
mod origin;
mod session;
mod terminal;
mod wait;
mod watch;

use args::Args;
use client::Client;
use serde_json::{Value, json};
use std::{ffi::OsString, io::Write};
pub(super) type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub const HELP: &str = r#"sessiondock [--hub URL] [--node NAME|ID] [--json] COMMAND [OPTIONS]

  nodes                            列出已注册节点
  models --agent SOURCE [--mode sdk|cli]
  list [--active] [--since 7d] [--agent SOURCE] [--project PATH]
  search QUERY [--agent SOURCE] [--regex] [--word] [--case] [--limit N]
  resolve SID|UID | resolve --sid SID [--agent SOURCE]
  create [sdk|cli|exec] --agent SOURCE --cwd REMOTE_DIR [-p TEXT]
         [--model MODEL] [--effort LEVEL] [--request-id ID]
         [--parent UID | --no-parent] [--create-cwd] [--wait]
  create exec --cwd REMOTE_DIR -p TEXT [--ephemeral] [--detach]
  resume UID [--mode sdk|cli] [-p TEXT]
  continue PREDECESSOR [--agent SOURCE] [--cwd REMOTE_DIR] [-p TEXT]
  status UID [--request ID] | status --job-id JOB
  history UID [--agent AGENT_ID] [--start OFFSET | --cursor CURSOR --limit N]
  watch UID [--mode sdk|cli] [--once] [--timeout SECONDS]
  send UID [TEXT | -p TEXT | --prompt-file PATH] [--mode sdk|cli] [--wait]
  steer UID [TEXT | -p TEXT | --prompt-file PATH] [--turn TURN_ID]
  wait UID --request ID | wait UID --turn TURN_ID | wait --job-id JOB
  queue UID [cancel|retry|steer ITEM] [--confirm]
  requests UID | respond UID KEY --result JSON | interrupt UID
  stop UID [--tree] [--mode sdk|cli] | freeze UID | thaw UID
  terminal UID [--link | --force]
  rename UID TITLE | fork UID [--before ID] | compact UID
  rewind UID --before ID [--last-seen ID] [--confirm]
  tree UID | parent UID [PARENT|--clear] | group UID [NAME|--clear] | star UID | unstar UID
  usage UID | resources UID [--scope direct|inclusive]
  move UID --to NODE [--members UID,UID] [--plan | --apply --operation-id ID]
  delete UID [--confirm] | delete UID --tree [--request-id ID]
  delete UID --tree --confirm --members UID,UID --request-id ID
  delete UID --tree --status --request-id ID
  trash [list|restore ID|purge ID --confirm [--members UID,UID]]

--hub 默认使用 SESSIONDOCK_URL，未设置时连接 http://127.0.0.1:8742/。
通过认证代理访问时可设置 SESSIONDOCK_AUTHORIZATION 或 SESSIONDOCK_COOKIE。
创建默认使用 SDK。选择来源时 --agent 与 --source 等效，读取子代理历史时 --agent 表示子代理 ID。
-p 等同于 --prompt。--prompt-file - 从标准输入读取原文，保留换行。
在会话中调用 create 或 continue 会自动记录发起会话为父级。--parent 显式指定父级，--no-parent 关闭。
重试创建或发送时沿用 --request-id。--timeout 的单位为秒，到期可用原回执继续查询。
exec 的 job_ref 包含所属节点。wait 输出无痕任务的结果后会通知节点释放输出。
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
            client.get_global("/api/nodes", &[]).await
        }
        "models" => {
            args.max_pos(0)?;
            let source = args.option("source")?;
            match args.value("mode").unwrap_or("sdk") {
                "cli" => client.get("/api/term/models", &[("source", source)]).await,
                "sdk" if source == "codex" => client.get("/api/codex-sdk/models", &[]).await,
                "sdk" => {
                    let mut body = json!({"source":source});
                    if let Some(cwd) = args.value("cwd") {
                        body["cwd"] = json!(cwd);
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
            let live = if args.flag("active") {
                client.get("/api/live", &[]).await?
            } else {
                Value::Null
            };
            let mut value = client.get("/api/sessions", &query).await?;
            if let Some(rows) = value["sessions"].as_array_mut() {
                rows.retain(|r| {
                    args.value("source").is_none_or(|s| r["source"] == s)
                        && (!args.flag("active")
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
    let uid = client.resolve(args.required(0, "UID")?).await?;
    match args.cmd.as_str() {
        "status" if !args.flag("request-id") => {
            if let Some(name) = uid.strip_prefix("tmux:") {
                let list = client.get("/api/term/list", &[("force", "1")]).await?;
                let bound = list["sessions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|r| r["name"] == name);
                let receipt = list["pending"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|r| r["name"] == name);
                let mut status = receipt
                    .or(bound)
                    .cloned()
                    .ok_or("终端启动回执不在当前会话清单中")?;
                status["uid"] = json!(uid);
                if let Some(row) = bound {
                    status["native_uid"] = row["uid"].clone();
                }
                return Ok(status);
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
            if args.flag("cursor") {
                path.push_str("/page");
            } else if args.flag("limit") {
                return Err("--limit 需要与分页 --cursor 一起使用".into());
            }
            if args.flag("start") && args.flag("cursor") {
                return Err("--start 与 --cursor 不能同时指定".into());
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
        print!("{HELP}");
        return Ok(());
    }
    args.check()?;
    let client = Client::new(&args).await?;
    let result = match args.cmd.as_str() {
        "nodes" | "models" | "list" | "resolve" | "search" => catalog(&args, &client).await?,
        "status" | "history" | "wait" => query(&args, &client).await?,
        "watch" => return watch::run(&args, &client).await,
        "create" | "continue" => session::create(&args, &client).await?,
        "resume" => session::resume(&args, &client).await?,
        "send" | "steer" => session::send(&args, &client).await?,
        cmd => manage::run(cmd, &args, &client).await?,
    };
    emit(&result, args.flag("json"))?;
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
    {
        return Err("操作未完成，详情见上面的回执".into());
    }
    Ok(())
}
