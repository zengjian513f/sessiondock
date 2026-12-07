//! Resolve the calling session on its own node, independently of --node.
use super::{Client, Result};
use crate::hub::namespace;
use serde_json::{Value, json};
use std::{env, time::Duration};

pub(super) async fn detect(client: &Client) -> Result<Option<String>> {
    if let Some(reference) = env::var("SESSIONDOCK_SESSION_SID")
        .ok()
        .or_else(|| env::var("SESSIONDOCK_SESSION_UID").ok())
        .filter(|v| !v.trim().is_empty())
    {
        return super::session::relation_uid(client, &reference)
            .await
            .map(Some);
    }
    // Ask the local node to identify our live loopback socket by process
    // ancestry. This also covers SDK providers without a session-ID variable.
    let endpoint =
        env::var("SESSIONDOCK_LOCAL_URL").unwrap_or_else(|_| "http://127.0.0.1:8741".into());
    let base = reqwest::Url::parse(&format!("{}/", endpoint.trim_end_matches('/')))?;
    if !matches!(base.scheme(), "http" | "https")
        || !base.host_str().is_some_and(|h| {
            h == "localhost"
                || h.trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        })
    {
        return Err("SESSIONDOCK_LOCAL_URL 需要调用端的 loopback 节点地址".into());
    }
    let local = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(1))
        .timeout(Duration::from_secs(12))
        .build()?;
    let mut local_node = None;
    if let Ok(response) = local.get(base.join("api/session/caller")?).send().await
        && response.status().is_success()
        && let Ok(caller) = response.json::<Value>().await
    {
        local_node = caller["node_id"].as_str().map(str::to_owned);
        if let Some(uid) = caller["uid"].as_str() {
            if client.is_hub() {
                if let Some(node) = &local_node {
                    return Ok(Some(namespace::qualify(node, uid, true)?));
                }
            } else {
                return Ok(Some(uid.into()));
            }
        }
        if let (Some(source), Some(sid)) = (
            caller["parent"]["source"].as_str(),
            caller["parent"]["sid"].as_str(),
        ) {
            let node = caller["parent"]["node_id"]
                .as_str()
                .or(local_node.as_deref());
            return resolve_sid(client, source, sid, node).await;
        }
    }
    let mut identified = false;
    for (key, source) in crate::runtime::procscan::SPAWN_ENV {
        if let Ok(sid) = env::var(key)
            && !sid.is_empty()
        {
            identified = true;
            if let Some(uid) = resolve_sid(client, source, &sid, local_node.as_deref()).await? {
                return Ok(Some(uid));
            }
        }
    }
    if identified {
        return Err("调用环境有原生会话 ID，但入口未找到父会话；可用 --parent UID 指定，或用 --no-parent 独立创建".into());
    }
    Ok(None)
}

async fn resolve_sid(
    client: &Client,
    source: &str,
    sid: &str,
    node: Option<&str>,
) -> Result<Option<String>> {
    let result = client
        .post_global(
            "/api/sessions/resolve",
            json!({"links":[{"sid":format!("{source}:{sid}"),"node":node.unwrap_or("")}]}),
        )
        .await?;
    let row = &result["results"][0];
    match row["status"].as_str() {
        Some("found") if row["session"]["copied"] != true => {
            Ok(row["session"]["uid"].as_str().map(str::to_owned))
        }
        Some("missing") => Ok(None),
        _ => Err(format!(
            "发起会话 {source}:{sid} 的身份无法唯一确认，可用 --parent 或 --no-parent"
        )
        .into()),
    }
}
