use super::{
    Args, Client, Result,
    client::{HttpError, sdk},
    emit, source_support,
    wait::timed,
};
use serde_json::json;
use std::time::Duration;

fn transient(error: &(dyn std::error::Error + 'static)) -> bool {
    error.downcast_ref::<reqwest::Error>().is_some()
        || error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::TimedOut)
        || error
            .downcast_ref::<HttpError>()
            .is_some_and(|e| matches!(e.status.as_u16(), 502..=504))
}

pub(super) async fn run(args: &Args, client: &Client) -> Result<()> {
    args.max_pos(1)?;
    let uid = client.resolve(args.required(0, "SID")?).await?;
    if args.flag("agent") {
        source_support::agent_selector(&uid)?;
    }
    let is_sdk = match args.value("mode") {
        Some("sdk") => true,
        Some("cli") => false,
        None if args.flag("agent") && source_support::history_only_agent(&uid) => false,
        None => client.get("/api/session/runtime", &[("uid", &uid)]).await?["sdk"] == true,
        _ => return Err("watch --mode 需要 sdk 或 cli".into()),
    };
    if is_sdk && args.flag("agent") {
        source_support::sdk_agent_selector(&uid)?;
    }
    let path = if is_sdk {
        format!("/api/{}/events", sdk(&uid))
    } else {
        "/api/watch".to_owned()
    };
    timed(args, observe(args, client, &uid, &path, is_sdk)).await
}

async fn observe(args: &Args, client: &Client, uid: &str, path: &str, is_sdk: bool) -> Result<()> {
    let mut cursor = None::<String>;
    let mut history = None::<(String, String, String)>;
    let mut reconnect = false;
    loop {
        let mut query = vec![("uid", uid)];
        if let Some(agent) = args.value("agent") {
            query.push(("agent", agent));
        }
        if is_sdk {
            query.extend([("observe", "1"), ("resume", "1")]);
            if let Some(id) = &cursor {
                query.push(("cursor", id));
            }
        } else if let Some((start, head, anchor)) = &history {
            query.extend([
                ("start", start.as_str()),
                ("head", head.as_str()),
                ("anchor", anchor.as_str()),
            ]);
        }
        let mut stream = match client.stream(path, &query).await {
            Ok(stream) => stream,
            Err(error) if reconnect && transient(error.as_ref()) => {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            Err(error) => return Err(error),
        };
        let mut first = true;
        loop {
            let packet = match stream.next().await {
                Ok(Some(packet)) => packet,
                Ok(None) => break,
                Err(error) if transient(error.as_ref()) => break,
                Err(error) => return Err(error),
            };
            match stream.event.as_str() {
                "heartbeat" => continue,
                "resumed" => {
                    emit(&json!({"event":"replay_complete"}), args.flag("json"))?;
                    continue;
                }
                "migration-error" => return Err(format!("观察失败 {packet}").into()),
                _ => {}
            }
            if reconnect && first {
                let snapshot = if is_sdk {
                    let old_feed = cursor
                        .as_deref()
                        .and_then(|id| id.split_once('.'))
                        .map(|(feed, _)| feed);
                    let new_feed = stream
                        .id
                        .as_deref()
                        .and_then(|id| id.split_once('.'))
                        .map(|(feed, _)| feed);
                    packet["type"] == "snapshot" && (old_feed.is_none() || old_feed != new_feed)
                } else {
                    packet["reset"] == true
                };
                if snapshot {
                    emit(
                        &json!({"event":"resync","possible_gap":true,"snapshot_may_repeat":true}),
                        args.flag("json"),
                    )?;
                }
            }
            emit(
                &super::public::render(client, "watch", packet.clone()).await?,
                args.flag("json"),
            )?;
            if args.flag("once") {
                return Ok(());
            }
            first = false;
            if is_sdk {
                if packet["method"] == "bridge/reset" {
                    cursor = None;
                    break;
                }
                cursor = stream.id.take();
            } else if let (Some(end), Some(head), Some(anchor)) = (
                packet["end"].as_u64(),
                packet["version"]["head"].as_str(),
                packet["anchor"].as_str(),
            ) {
                history = Some((end.to_string(), head.to_owned(), anchor.to_owned()));
            }
        }
        reconnect = true;
        emit(
            &json!({"event":"reconnecting","cursor":cursor,"history_end":history.as_ref().map(|h|&h.0)}),
            args.flag("json"),
        )?;
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}
