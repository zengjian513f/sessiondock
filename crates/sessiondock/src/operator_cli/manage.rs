use super::{Args, Client, Result, source_support};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub(super) async fn run(cmd: &str, args: &Args, client: &Client) -> Result<Value> {
    if cmd == "trash" {
        return trash(args, client).await;
    }
    let max = match cmd {
        "queue" => 3,
        "respond" | "rename" | "parent" | "group" => 2,
        _ => 1,
    };
    args.max_pos(max)?;
    let reference = args.required(0, "SID")?;
    if cmd == "move" {
        return move_session(args, client, reference).await;
    }
    let uid =
        if cmd == "delete" && args.flag("tree") && (args.flag("confirm") || args.flag("status")) {
            deletion_uid(client, reference).await?
        } else {
            client.resolve(reference).await?
        };
    if uid.starts_with("tmux:") && matches!(cmd, "freeze" | "thaw" | "stop") {
        if args.flag("tree") || args.value("mode") == Some("sdk") {
            return Err("终端启动回执只标识单个 CLI 实例；会话树和 SDK 需要原生 SID".into());
        }
        let launch = super::terminal::launch(client, &uid).await?;
        if let Some(native) = launch["native_uid"].as_str()
            && launch["record_id"].is_null()
        {
            return match cmd {
                "freeze" | "thaw" => freeze(args, client, native, cmd == "freeze").await,
                _ if args.flag("confirm") => stop(client, native, Some("cli")).await,
                _ => Ok(json!({"uid":uid,"preview":true,"confirm_required":true,"mode":"cli"})),
            };
        }
        let instance = launch["instance_id"]
            .as_str()
            .ok_or("启动回执缺少实例 ID")?;
        let record = launch["record_id"].as_str().ok_or("启动回执缺少记录 ID")?;
        if args.value("instance-id").is_some_and(|id| id != instance) {
            return Err("指定实例与当前启动回执不一致".into());
        }
        if cmd == "stop" {
            if !args.flag("confirm") {
                return Ok(
                    json!({"uid":uid,"preview":true,"confirm_required":true,"mode":"cli","instance_id":instance}),
                );
            }
            let result = client
                .post(
                    "/api/term/kill",
                    json!({"name":launch["name"],"record_id":record,"instance_id":instance}),
                )
                .await?;
            let stopped = matches!(result["state"].as_str(), Some("exited" | "failed"));
            return Ok(
                json!({"uid":uid,"ok":stopped,"state":result["state"],"stopped":stopped,
                "record_id":record,"instance_id":instance}),
            );
        }
        return client
            .post(
                "/api/session/freeze",
                json!({"uid":uid,"instance_id":instance,
            "record_id":record,"launch_id":launch["launch_id"],"frozen":cmd=="freeze"}),
            )
            .await;
    }
    if matches!(
        cmd,
        "queue"
            | "requests"
            | "respond"
            | "interrupt"
            | "usage"
            | "rename"
            | "fork"
            | "rewind"
            | "compact"
    ) {
        source_support::management(cmd, args, &uid)?;
    }
    match cmd {
        "queue" => queue(args, client, &uid).await,
        "requests" => {
            let snapshot = client.snapshot(&uid).await?;
            Ok(json!({"uid":uid,"requests":snapshot["requests"],"sdk_error":snapshot["error"]}))
        }
        "respond" => {
            let key = args.required(1, "KEY")?;
            let result: Value = serde_json::from_str(args.option("result")?)?;
            sdk(client, &uid, "respond", json!({"key":key,"result":result})).await
        }
        "interrupt" => sdk(client, &uid, "interrupt", json!({})).await,
        "freeze" | "thaw" => freeze(args, client, &uid, cmd == "freeze").await,
        "stop" if args.flag("tree") => stop_tree(args, client, &uid).await,
        "stop" => {
            let mode = args.value("mode");
            if mode.is_some_and(|m| !matches!(m, "sdk" | "cli")) {
                return Err("stop --mode must be sdk or cli".into());
            }
            if !args.flag("confirm") {
                let info = client
                    .get_global("/api/session/info", &[("uid", &uid)])
                    .await;
                let turn = info
                    .as_ref()
                    .ok()
                    .filter(|v| v["session"]["stale"] != true)
                    .and_then(|v| v["session"]["turn"].as_str());
                let runtime = client
                    .get_global("/api/session/runtime", &[("uid", &uid)])
                    .await?;
                let idle = if mode != Some("cli") && runtime["sdk"] == true {
                    client.snapshot(&uid).await.is_ok_and(|raw| {
                        raw["error"].is_null()
                            && raw["requests"].as_array().is_some_and(Vec::is_empty)
                            && if codex(&uid) {
                                raw["turn"].is_null()
                            } else {
                                raw["running"] == false
                            }
                    })
                } else {
                    runtime["known"] == true && runtime["working"] != true && turn == Some("idle")
                };
                if !idle {
                    return Ok(
                        json!({"preview":true,"confirm_required":true,"uid":uid,"turn":turn,"mode":mode,
                        "observation_error":info.as_ref().err().map(ToString::to_string)}),
                    );
                }
            }
            stop(client, &uid, mode).await
        }
        "terminal" => super::terminal::open(args, client, &uid).await,
        "tree" => mounted_tree(client, &uid).await,
        "parent" | "group" => metadata(cmd, args, client, &uid).await,
        "star" | "unstar" => {
            client
                .post(
                    "/api/session/star",
                    json!({"uid":uid,"starred":cmd == "star"}),
                )
                .await
        }
        "usage" if codex(&uid) => {
            client
                .get("/api/codex-sdk/recorded-usage", &[("uid", &uid)])
                .await
        }
        "usage" => sdk(client, &uid, "usage", json!({"refresh":false})).await,
        "resources" => {
            let scope = args.value("scope").unwrap_or("inclusive");
            if !matches!(scope, "inclusive" | "direct") {
                return Err("--scope must be direct or inclusive".into());
            }
            client
                .get_global("/api/session/resources", &[("uid", &uid), ("scope", scope)])
                .await
        }
        "rename" | "fork" | "rewind" | "compact" => history_action(cmd, args, client, &uid).await,
        "delete" if args.flag("tree") => delete_tree(args, client, &uid).await,
        "delete" => delete_session(args, client, &uid).await,
        _ => Err(format!("unknown session command: {cmd}").into()),
    }
}

fn codex(uid: &str) -> bool {
    uid.starts_with("codex:")
}

async fn sdk(client: &Client, uid: &str, method: &str, mut body: Value) -> Result<Value> {
    let prefix = super::client::sdk(uid);
    body["uid"] = json!(uid);
    client.post(&format!("/api/{prefix}/{method}"), body).await
}

async fn queue(args: &Args, client: &Client, uid: &str) -> Result<Value> {
    let Some(action) = args.pos.get(1).map(String::as_str) else {
        let snapshot = client.snapshot(uid).await?;
        return Ok(if codex(uid) {
            json!({"uid":uid, "queue":snapshot["summary"]["queue"], "accepted":snapshot["summary"]["accepted"]})
        } else {
            json!({"uid":uid,"queue":snapshot["queue"],"input_queue":snapshot["input_queue"],"steers":snapshot["steers"],"sdk_error":snapshot["error"]})
        });
    };
    if !matches!(action, "retry" | "cancel" | "steer") {
        return Err("queue expects cancel, retry or steer".into());
    }
    let id = args.required(2, "queued input ID")?;
    if codex(uid) {
        return sdk(client, uid, "queue", json!({"id":id,"action":action})).await;
    }
    let mut body =
        json!({"id":id,"confirmed":args.flag("confirm"),"request_id":args.request_id()?});
    let method = match action {
        "cancel" => "queue_cancel",
        "retry" => "queue_retry",
        _ if id.starts_with("bridge:") => "queue_steer",
        _ => {
            body["delivery"] = json!("steer");
            "queue_update"
        }
    };
    sdk(client, uid, method, body).await
}

async fn history_action(cmd: &str, args: &Args, client: &Client, uid: &str) -> Result<Value> {
    let source = source_support::provider(uid);
    let mut method = cmd;
    let mut body = json!({"request_id":args.request_id()?});
    match cmd {
        "rename" => {
            body[if codex(uid) { "name" } else { "title" }] = json!(args.required(1, "TITLE")?)
        }
        "fork" => {
            if let Some(before) = args.value("before") {
                match source {
                    "codex" => {
                        body["last_turn_id"] = json!(before);
                        body["before_turn_id"] = json!(before);
                    }
                    "grok" => body["prompt_index"] = json!(grok_prompt_index(before)?),
                    "kiro" => body["messageId"] = json!(before),
                    _ => body["before"] = json!(before),
                }
            }
        }
        "rewind" => {
            let before = args.value("before").ok_or("rewind requires --before ID")?;
            match source {
                "codex" => {
                    method = "revert";
                    body["before_turn_id"] = json!(before);
                }
                "grok" => body["prompt_index"] = json!(grok_prompt_index(before)?),
                "droid" => {
                    body["before"] = json!(before);
                    body["files_to_restore"] = json!([]);
                    body["files_to_delete"] = json!([]);
                }
                "kiro" => {
                    method = "fork";
                    body["intent"] = json!("rewind");
                    body["messageId"] = json!(before);
                }
                _ => {
                    method = "revert";
                    body["message_id"] = json!(before);
                }
            }
            if let Some(last) = args.value("last-seen") {
                if source != "claude" {
                    return Err("--last-seen is a Claude message UUID".into());
                }
                body["last_seen_user_message_uuid"] = json!(last);
            }
            if !args.flag("confirm") {
                return Ok(
                    json!({"preview":true,"uid":uid,"method":method,"before":before,"confirm_required":true}),
                );
            }
        }
        _ => {}
    }
    let mut receipt = sdk(client, uid, method, body).await?;
    if cmd == "rewind" && source == "kiro" {
        let child = receipt["uid"]
            .as_str()
            .or_else(|| receipt["raw"]["uid"].as_str())
            .ok_or("Kiro did not return its fork UID")?;
        if child == uid {
            return Err("Kiro fork receipt points to the source session".into());
        }
        // The CLI has no view to select the fork in. Record the sidebar change only
        // after native identity has been confirmed, preserving the fork receipt on failure.
        match client
            .post_global(
                "/api/sessions/fork-visibility",
                json!({"uids":[uid],"visible":false}),
            )
            .await
        {
            Ok(result) => receipt["visibility"] = result,
            Err(err) => {
                receipt["ok"] = json!(false);
                receipt["visibility_error"] = json!(err.to_string());
            }
        }
    }
    Ok(receipt)
}

fn grok_prompt_index(before: &str) -> Result<u64> {
    before
        .strip_prefix("prompt:")
        .unwrap_or(before)
        .parse()
        .map_err(|_| "Grok --before 需要原生 prompt_index（例如 2 或 prompt:2）".into())
}

async fn metadata(cmd: &str, args: &Args, client: &Client, uid: &str) -> Result<Value> {
    let arg = args.pos.get(1);
    if args.flag("clear") && arg.is_some() {
        return Err("--clear cannot be combined with a new value".into());
    }
    if arg.is_none() && !args.flag("clear") {
        let info = client
            .get_global("/api/session/info", &[("uid", uid)])
            .await?;
        let field = if cmd == "parent" {
            "nest_parent"
        } else {
            "group"
        };
        return Ok(json!({"uid":uid, field:info["session"][field]}));
    }
    if cmd == "group" {
        client
            .post(
                "/api/session/group",
                json!({"uid":uid,"set_group":true,"group":arg}),
            )
            .await
    } else {
        // A qualified parent can belong to another node. The Hub verifies and binds it.
        let parent = match arg {
            Some(s) if crate::hub::namespace::split(s, true).is_ok() => Some(s.clone()),
            Some(s) => Some(client.resolve(s).await?),
            None => None,
        };
        client
            .post_global("/api/session/nest", json!({"uid":uid,"parent_uid":parent}))
            .await
    }
}

async fn freeze(args: &Args, client: &Client, uid: &str, frozen: bool) -> Result<Value> {
    let list = client.get("/api/term/list", &[("force", "1")]).await?;
    let mut matches = list["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| {
            r["uid"] == uid
                && r["stale"] != true
                && r["instance_id"].is_string()
                && r["frozen"].is_boolean()
        });
    let expected = args.value("instance-id");
    let mut matches = matches
        .by_ref()
        .filter(|r| expected.is_none_or(|id| r["instance_id"] == id));
    let row = matches
        .next()
        .ok_or("no matching live, freeze-capable managed instance")?;
    if matches.next().is_some() {
        return Err("multiple managed instances match; specify --instance-id".into());
    }
    client
        .post(
            "/api/session/freeze",
            json!({"uid":uid,"instance_id":row["instance_id"],"frozen":frozen}),
        )
        .await
}

async fn stop(client: &Client, uid: &str, mode: Option<&str>) -> Result<Value> {
    let is_sdk = match mode {
        Some("sdk") => true,
        Some("cli") => false,
        None => {
            client
                .get_global("/api/session/runtime", &[("uid", uid)])
                .await?["sdk"]
                == true
        }
        _ => return Err("stop --mode must be sdk or cli".into()),
    };
    if is_sdk && mode.is_none() && codex(uid) {
        // The ordinary stop of a recorded Codex session includes both its
        // SDK thread tree and a verified CLI owner, as in the session list.
        // A launch without a recorded row can only be stopped by the SDK.
        match client
            .get_global("/api/session/info", &[("uid", uid)])
            .await
        {
            Ok(_) => {
                return client
                    .post_global("/api/session/stop", json!({"uid":uid}))
                    .await;
            }
            Err(error)
                if error
                    .downcast_ref::<super::client::HttpError>()
                    .is_some_and(|e| e.status == reqwest::StatusCode::NOT_FOUND) => {}
            Err(error) => return Err(error),
        }
    }
    if is_sdk {
        // Tree members may live on a different node than the selected root.
        let path = if codex(uid) {
            "/api/codex-sdk/stop"
        } else {
            "/api/native-sdk/stop"
        };
        client.post_global(path, json!({"uid":uid})).await
    } else {
        let mut body = json!({"uid":uid});
        if mode == Some("cli") {
            body["mode"] = json!("cli");
        }
        client.post_global("/api/session/stop", body).await
    }
}

async fn mounted_tree(client: &Client, uid: &str) -> Result<Value> {
    let catalog = client
        .get_global("/api/sessions", &[("online_only", "1")])
        .await?;
    let rows = catalog["sessions"]
        .as_array()
        .ok_or("invalid session list")?;
    let by_uid: BTreeMap<_, _> = rows
        .iter()
        .filter(|row| row["agent_id"].as_str().unwrap_or("").is_empty())
        .filter_map(|row| Some((row["uid"].as_str()?, row)))
        .collect();
    if !by_uid.contains_key(uid) {
        return Err("selected session is missing from the session list".into());
    }
    let own_key = |r: &Value| {
        (
            r["node_id"].as_str().unwrap_or("").to_owned(),
            r["source"].as_str().unwrap_or("").to_owned(),
            r["sid"].as_str().unwrap_or("").to_owned(),
        )
    };
    let mut by_key = BTreeMap::new();
    let mut forks = BTreeMap::new();
    for &row in by_uid.values() {
        let (node, source, sid) = own_key(row);
        if let Some(parent_sid) = row["forked_from_id"].as_str() {
            forks
                .entry((node.clone(), source.clone(), parent_sid.to_owned()))
                .or_insert_with(Vec::new)
                .push(row);
        }
        by_key.insert((node, source, sid), row);
    }
    let live = client.get_global("/api/live", &[("force", "1")]).await?;
    let live_uids: BTreeSet<_> = ["uids", "sdk_child_uids"]
        .iter()
        .flat_map(|field| {
            live[*field]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
        })
        .collect();
    for rows in forks.values_mut() {
        rows.sort_by(|a, b| {
            let a_live = live_uids.contains(a["uid"].as_str().unwrap_or(""));
            let b_live = live_uids.contains(b["uid"].as_str().unwrap_or(""));
            b_live
                .cmp(&a_live)
                .then_with(|| b["created"].as_str().cmp(&a["created"].as_str()))
        });
    }
    let hidden_fork = |r: &Value| r["fork_parent"] == true && r["fork_parent_visible"] != true;
    let continued = |r: &Value| {
        r["continued_in"]
            .as_str()
            .and_then(|next| by_uid.get(next))
            .copied()
    };
    let visible =
        |r: &Value| r["pending_delete"] != true && !hidden_fork(r) && continued(r).is_none();
    let mut children = BTreeMap::<&str, Vec<&str>>::new();
    for (&child, row) in &by_uid {
        if !visible(row) {
            continue;
        }
        let spec = &row["nest_parent"];
        let Some(sid) = spec["sid"].as_str() else {
            continue;
        };
        let key = (
            spec["node_id"]
                .as_str()
                .filter(|node| !node.is_empty())
                .unwrap_or(row["node_id"].as_str().unwrap_or(""))
                .to_owned(),
            spec["source"].as_str().unwrap_or("").to_owned(),
            sid.to_owned(),
        );
        let mut parent = by_key.get(&key).copied();
        let mut seen = BTreeSet::from([child]);
        while let Some(p) = parent {
            let Some(id) = p["uid"].as_str() else {
                break;
            };
            if !seen.insert(id) {
                break;
            }
            if visible(p) {
                children.entry(id).or_default().push(child);
                break;
            }
            parent = if let Some(next) = continued(p) {
                (p["source"] == next["source"] && p["node_id"] == next["node_id"]).then_some(next)
            } else if matches!(p["source"].as_str(), Some("kiro" | "droid")) {
                p["rewind_sid"].as_str().and_then(|sid| {
                    let (node, source, _) = own_key(p);
                    by_key.get(&(node, source, sid.into())).copied()
                })
            } else if hidden_fork(p) {
                forks.get(&own_key(p)).and_then(|v| v.first()).copied()
            } else {
                None
            };
        }
    }
    let terms = client.get_global("/api/term/list", &[]).await?;
    let mut bound = BTreeMap::new();
    for term in terms["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["stale"] != true && row["instance_id"].is_string())
    {
        let Some(origin) = term["uid"].as_str() else {
            continue;
        };
        let mut current = origin;
        let mut seen = BTreeSet::new();
        while seen.insert(current) {
            bound
                .entry(current)
                .or_insert_with(BTreeSet::new)
                .insert(origin);
            let Some(row) = by_uid.get(current) else {
                break;
            };
            let Some(next) = continued(row).and_then(|r| r["uid"].as_str()) else {
                break;
            };
            current = next;
        }
    }
    let mut queue = VecDeque::from([(uid, None::<&str>)]);
    let mut members = Vec::new();
    let mut visited = BTreeSet::new();
    while let Some((id, parent)) = queue.pop_front() {
        if !visited.insert(id) {
            continue;
        }
        let row = by_uid[id];
        // Only redirect a continuation's stop when exactly one live host owns its chain.
        let owner = bound
            .get(id)
            .filter(|owners| owners.len() == 1)
            .and_then(|owners| owners.first())
            .copied();
        let stop_uid = if live_uids.contains(id) {
            id
        } else {
            owner.unwrap_or(id)
        };
        members.push(json!({"uid":id,"parent_uid":parent,"node_id":row["node_id"],"title":row["title"],"running":live_uids.contains(id) || owner.is_some(),"stop_uid":stop_uid,"turn":row["turn"],"stale":row["stale"] == true}));
        queue.extend(
            children
                .get(id)
                .into_iter()
                .flatten()
                .map(|&child| (child, Some(id))),
        );
    }
    Ok(
        json!({"uid":uid,"sessions":members,"partial":catalog["partial"] == true || live["partial"] == true || terms["partial"] == true,"live_known":live["known"],"errors":{"sessions":catalog["errors"],"live":live["errors"],"terminals":terms["errors"]}}),
    )
}

async fn stop_tree(args: &Args, client: &Client, uid: &str) -> Result<Value> {
    if args.value("mode").is_some() {
        return Err("--mode selects one session; use stop --tree without --mode".into());
    }
    let tree = mounted_tree(client, uid).await?;
    if tree["live_known"] == false {
        return Err("session liveness is unknown".into());
    }
    let targets = tree["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["running"] == true && r["stale"] != true)
        .collect::<Vec<_>>();
    if !args.flag("confirm") && targets.iter().any(|r| r["turn"] != "idle") {
        return Ok(
            json!({"preview":true,"confirm_required":true,"uid":uid,"targets":targets,"partial":tree["partial"],"errors":tree["errors"]}),
        );
    }
    let mut outcomes = Vec::new();
    let mut failed = 0;
    let mut stopped = BTreeMap::new();
    for member in targets {
        let id = member["stop_uid"].as_str().ok_or("missing stop UID")?;
        let outcome = if let Some(previous) = stopped.get(id) {
            previous
        } else {
            let result = match stop(client, id, None).await {
                Ok(receipt) => json!({"receipt":receipt}),
                Err(error) => {
                    failed += 1;
                    json!({"error":error.to_string()})
                }
            };
            stopped.entry(id).or_insert(result)
        };
        let mut outcome = outcome.clone();
        outcome["uid"] = member["uid"].clone();
        outcome["stop_uid"] = json!(id);
        outcomes.push(outcome);
    }
    let mut uncertain = 0;
    if !outcomes.is_empty() {
        let refreshed = client.get_global("/api/live", &[("force", "1")]).await;
        for row in outcomes.iter_mut().filter(|row| row["receipt"].is_object()) {
            let id = row["stop_uid"].as_str().unwrap_or("");
            let node = crate::hub::namespace::split(id, true)
                .ok()
                .map(|(node, _)| node);
            let observation = refreshed.as_ref().ok().filter(|live| {
                live["known"] != false
                    && !live["errors"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|e| e["node_id"].as_str() == node.as_deref())
            });
            let observed_exit = observation.is_some_and(|live| {
                ["uids", "sdk_child_uids"].iter().all(|key| {
                    !live[*key]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|value| value == id)
                })
            });
            let confirmed = row["receipt"]["stage"] != "uncertain"
                && (observed_exit
                    || observation.is_none()
                        && (row["receipt"]["stopped"] == true
                            || row["receipt"]["raw"]["stopped"] == true));
            row["state"] = json!(if confirmed { "stopped" } else { "uncertain" });
            if !confirmed {
                uncertain += 1;
            }
        }
    }
    Ok(
        json!({"uid":uid,"ok":failed==0 && uncertain==0,"results":outcomes,"failed":failed,"uncertain":uncertain,"partial":tree["partial"],"errors":tree["errors"]}),
    )
}

async fn move_source(client: &Client, reference: &str, id: Option<&str>) -> Result<(String, bool)> {
    let Some(id) = id else {
        return Ok((client.resolve(reference).await?, false));
    };
    let response = client
        .get_global("/api/session/transfers", &[("operation_id", id)])
        .await?;
    let Some(task) = response.get("operation") else {
        // Older Hubs return the task drawer even for a single operation.
        let submitted = ["operations", "recent"].iter().any(|key| {
            response[key]
                .as_array()
                .into_iter()
                .flatten()
                .any(|row| row["request"]["operation_id"] == id)
        });
        return Ok((client.resolve(reference).await?, submitted));
    };
    let Some(bound) = task["request"]["uid"].as_str() else {
        return Ok((client.resolve(reference).await?, false));
    };
    let mut anchor = task["anchor"].clone();
    anchor["uid"] = json!(bound);
    let link = crate::session_links::Link::parse(
        reference,
        client.node.as_deref().unwrap_or(""),
        client.record.as_deref(),
    )?;
    if let Some(path) = &link.record {
        let (_, local_uid) = crate::hub::namespace::split(bound, true)?;
        if let Some((source, _)) = local_uid.split_once(':')
            && crate::sessions::uid_for(source, std::path::Path::new(path)) == local_uid
        {
            anchor["path"] = json!(path);
        }
    }
    let uid = match manifest_uid(client, reference, &[anchor])? {
        Some(uid) => uid,
        None => client.resolve(reference).await?,
    };
    Ok((uid, true))
}

async fn move_session(args: &Args, client: &Client, reference: &str) -> Result<Value> {
    let (uid, submitted) = move_source(client, reference, args.value("operation-id")).await?;
    let uid = uid.as_str();
    let (source, _) = crate::hub::namespace::split(uid, true)
        .map_err(|_| "cross-machine move requires a Hub URL and node-qualified session")?;
    let dest = client
        .resolve_node(args.value("to").ok_or("move requires --to NODE")?)
        .await?;
    if dest == source {
        return Err("move destination must differ from source".into());
    }
    let modes = ["confirm", "cancel", "status"]
        .iter()
        .filter(|key| args.flag(key))
        .count();
    if modes > 1 || (args.flag("plan") && modes > 0) {
        return Err("choose one of --plan, --apply, --cancel and --status".into());
    }
    let mut body = json!({"uid":uid,"target_node":dest});
    if let Some(id) = args.value("operation-id") {
        if modes != 1 || args.value("members").is_some() {
            return Err("--operation-id requires --confirm, --status or --cancel and uses the preview's original members".into());
        }
        body["operation_id"] = json!(id);
        // A prepared preview lives on the source. After submission, the Hub owns its durable journal.
        let endpoint = match (submitted, args.flag("cancel")) {
            (true, true) => "/api/session/transfer/cancel",
            (true, false) => "/api/session/transfer/progress",
            (false, true) => "/api/session/clone/cancel",
            (false, false) => "/api/session/clone/progress",
        };
        if !submitted {
            let mut preview = client
                .post_global("/api/session/clone/progress", body.clone())
                .await?;
            if preview["target_node"] != dest {
                return Err("operation belongs to a different destination".into());
            }
            if args.flag("confirm")
                && matches!(preview["phase"].as_str(), Some("aborting" | "aborted"))
            {
                preview["ok"] = json!(false);
                if preview["error"].is_null() {
                    preview["error"] = json!("迁移预览已结束，请重新生成并核对清单");
                }
                return Ok(preview);
            }
            if args.flag("status") {
                return Ok(preview);
            }
            if args.flag("cancel") && preview["phase"] != "planned" {
                return Err("only an unsubmitted preview can be canceled at the source".into());
            }
        }
        if args.flag("confirm") {
            body["mode"] = json!("move");
            body["new_ids"] = json!(false);
            return client
                .post_global("/api/session/transfer/start", body)
                .await;
        }
        return client.post_global(endpoint, body).await;
    }
    if modes != 0 {
        return Err("supply the --operation-id from the move preview".into());
    }
    let tree = client
        .post_global("/api/session/transfer/tree", json!({"uid":uid}))
        .await?;
    let members = if let Some(list) = args.value("members") {
        let mut selected = Vec::new();
        for item in list.split(',') {
            let row = client.lookup_scoped(item, &source, true).await?;
            let id = row["session"]["uid"]
                .as_str()
                .filter(|_| row["status"] == "found")
                .ok_or("迁移成员无法唯一定位到源节点上的记录")?;
            selected.push(id.to_owned());
        }
        selected
    } else {
        tree["sessions"]
            .as_array()
            .ok_or("invalid move selection tree")?
            .iter()
            .filter(|r| r["selectable"] == true)
            .flat_map(|r| match r["member_uids"].as_array() {
                Some(v) => v.iter().filter_map(Value::as_str).collect(),
                None => r["uid"].as_str().into_iter().collect::<Vec<_>>(),
            })
            .map(str::to_owned)
            .collect()
    };
    if members.is_empty() {
        return Err(format!("no selectable sessions in move tree: {tree}").into());
    }
    body["mode"] = json!("move");
    body["new_ids"] = json!(false);
    body["selected_uids"] = json!(members);
    let plan = client.post_global("/api/session/clone/plan", body).await?;
    if plan["new_ids"] != false
        || plan["mode"] != "move"
        || plan["target_node"] != dest
        || !plan["operation_id"].is_string()
    {
        return Err("source did not return a bound, ID-preserving move preview".into());
    }
    Ok(plan)
}

// Trash manifests are the authority after the native file leaves the index.
// Match the confirmed selector against the retained rows without opening paths.
fn manifest_uid(client: &Client, reference: &str, rows: &[Value]) -> Result<Option<String>> {
    let address = crate::session_links::Link::parse(
        reference,
        client.node.as_deref().unwrap_or(""),
        client.record.as_deref(),
    )?;
    let mut node = (!address.node.is_empty()).then_some(address.node);
    let mut name = address.sid;
    let record = address.record;
    if let Ok((scope, unscoped)) = crate::hub::namespace::split(&name, true) {
        if node.as_ref().is_some_and(|n| *n != scope) {
            return Err("会话与所选机器不符".into());
        }
        node = Some(scope);
        name = unscoped;
    }
    let mut matched = BTreeSet::new();
    for row in rows {
        let Some(uid) = row["uid"].as_str() else {
            continue;
        };
        let scoped = crate::hub::namespace::split(uid, true).ok();
        let local = scoped.as_ref().map_or(uid, |(_, v)| v.as_str());
        if node
            .as_ref()
            .is_some_and(|n| scoped.as_ref().is_some_and(|(s, _)| s != n))
            || record
                .as_ref()
                .is_some_and(|p| row["path"] != *p && row["origin"] != *p)
        {
            continue;
        }
        if local == name
            || row["sid"] == name
            || row["source"]
                .as_str()
                .zip(row["sid"].as_str())
                .is_some_and(|(s, id)| format!("{s}:{id}") == name)
        {
            matched.insert(uid.to_owned());
        }
    }
    if matched.len() > 1 {
        return Err("多条已归档记录匹配。请使用预览中的精确记录链接".into());
    }
    Ok(matched.pop_first())
}

async fn deletion_uid(client: &Client, reference: &str) -> Result<String> {
    let active = client.lookup(reference).await?;
    if active["status"] != "missing" {
        return client.resolve(reference).await;
    }
    let trash = client.get("/api/trash", &[]).await?;
    let mut rows = Vec::new();
    for entry in trash["items"].as_array().into_iter().flatten() {
        rows.push(entry.clone());
        for key in ["sessions", "cascade_sessions"] {
            rows.extend(entry[key].as_array().into_iter().flatten().cloned());
        }
    }
    if let Some(uid) = manifest_uid(client, reference, &rows)? {
        let mut ids = BTreeSet::new();
        for row in &rows {
            crate::session_links::receipt::scan(row, &mut ids, &mut client.addresses.borrow_mut());
        }
        return Ok(uid);
    }
    client.resolve(reference).await
}

async fn delete_tree(args: &Args, client: &Client, uid: &str) -> Result<Value> {
    let confirm = args.flag("confirm");
    let status = args.flag("status");
    if confirm && status {
        return Err("整树删除的 --confirm 和 --status 需分开调用".into());
    }
    if args.flag("members") && !confirm {
        return Err("--members 只用于确认预览中的整树成员".into());
    }
    let request_id = if confirm || status {
        args.option("request-id")?.to_owned()
    } else {
        args.request_id()?
    };
    if !crate::trash::entry_id_is_valid(&request_id) {
        return Err("删除请求标识无效".into());
    }
    if !confirm && !status {
        let mut plan = client
            .post_global("/api/session/tree/plan", json!({"uid":uid}))
            .await?;
        let members = plan["sessions"]
            .as_array()
            .ok_or("删除清单缺少 sessions")?
            .iter()
            .map(|row| {
                row["uid"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or("删除清单成员缺少会话标识")
            })
            .collect::<std::result::Result<BTreeSet<_>, _>>()?;
        if members.is_empty() {
            return Err("删除清单没有会话成员".into());
        }
        plan["members"] = json!(members);
        plan["request_id"] = json!(request_id);
        plan["preview"] = json!(true);
        plan["confirm_required"] = json!(true);
        return Ok(plan);
    }
    let mut body = json!({"uid":uid, "request_id":request_id});
    let path = if confirm {
        // Replay the operator's exact set, even if the sessions have since been
        // restored or deleted. The owner verifies the set under its member locks.
        let mut members = BTreeSet::new();
        for reference in args.option("members")?.split(',') {
            members.insert(deletion_uid(client, reference).await?);
        }
        body["uids"] = json!(members);
        "/api/session/tree/delete"
    } else {
        "/api/session/tree/progress"
    };
    let mut receipt = client.post_global(path, body).await?;
    if receipt["phase"] == "failed" {
        receipt["ok"] = json!(false);
    }
    Ok(receipt)
}

async fn delete_session(args: &Args, client: &Client, uid: &str) -> Result<Value> {
    if !args.flag("confirm") {
        let info = client
            .get_global("/api/session/info", &[("uid", uid)])
            .await?;
        let kind = match info["session"]["source"].as_str() {
            Some("opencode") => "permanent_with_native_children",
            Some("agy" | "kiro") => "permanent",
            _ => "trash",
        };
        return Ok(
            json!({"preview":true,"confirm_required":true,"uid":uid,"title":info["session"]["title"],"effect":kind}),
        );
    }
    let result = client
        .post_global("/api/sessions/delete", json!({"uids":[uid]}))
        .await?;
    if result["errors"].as_array().is_some_and(|e| !e.is_empty()) {
        return Err(format!("delete failed: {}", result["errors"]).into());
    }
    Ok(result)
}

async fn trash(args: &Args, client: &Client) -> Result<Value> {
    let action = args.pos.first().map(String::as_str).unwrap_or("list");
    args.max_pos(if action == "list" { 1 } else { 2 })?;
    if args.value("members").is_some() && (action != "purge" || !args.flag("confirm")) {
        return Err(
            "--members is the cascade shown by a trash purge preview; use it with --confirm".into(),
        );
    }
    let list = if let Some(node) = &client.node {
        client.get_global("/api/trash", &[("nodes", node)]).await?
    } else {
        client.get_global("/api/trash", &[]).await?
    };
    if action == "list" {
        return Ok(list);
    }
    if !matches!(action, "restore" | "purge") {
        return Err("trash expects list, restore or purge".into());
    }
    let id = args.required(1, "trash entry ID")?;
    let qualified = match &client.node {
        Some(node) if !id.contains('~') => crate::hub::namespace::qualify(node, id, false)?,
        Some(node) if crate::hub::namespace::split(id, false)?.0 != *node => {
            return Err("trash ID belongs to a different node".into());
        }
        _ => id.to_owned(),
    };
    if action == "restore" {
        return client
            .post_global("/api/trash/restore", json!({"id":qualified}))
            .await;
    }
    let item = list["items"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["id"] == qualified))
        .ok_or("trash entry absent from selected node inventory")?;
    let retained: Vec<_> = ["sessions", "cascade_sessions"]
        .into_iter()
        .flat_map(|key| item[key].as_array().into_iter().flatten())
        .cloned()
        .collect();
    let mut affected = BTreeSet::new();
    if item["deferred"] == true {
        for row in &retained {
            affected.insert(
                row["uid"]
                    .as_str()
                    .ok_or("missing cascade member SID")?
                    .to_owned(),
            );
        }
    }
    if !args.flag("confirm") {
        return Ok(json!({"preview":true,"confirm_required":true,"entry":item,"uids":affected}));
    }
    // The confirmed scope belongs to the operator's preview. Rebuilding that
    // scope here would authorize children added between preview and execution.
    let mut confirmed = BTreeSet::new();
    for reference in args.value("members").into_iter().flat_map(|v| v.split(',')) {
        let uid = manifest_uid(client, reference, &retained)?
            .ok_or("cascade changed or unconfirmed; inspect the purge preview")?;
        confirmed.insert(uid);
    }
    if confirmed != affected {
        return Err("cascade changed or unconfirmed; inspect trash purge ID and pass its members with --members SID,SID".into());
    }
    let result = client
        .post_global("/api/trash/purge", json!({"id":qualified,"uids":confirmed}))
        .await?;
    if result["errors"].as_array().is_some_and(|e| !e.is_empty()) {
        return Err(format!("purge failed: {}", result["errors"]).into());
    }
    Ok(result)
}
