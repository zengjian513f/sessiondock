//! Resolve fleet record identities before forwarding an edge to its receiving node.
use super::{Client, Registry, aggregate, namespace, proxy::ProxyError};
use crate::metadata::{Predecessor, relations};
use serde_json::{Map, Value, json};

pub async fn inventory(registry: &Registry, client: &Client) -> Result<Value, ProxyError> {
    aggregate::sessions(registry, client, &[("force".into(), "1".into())])
        .await
        .map_err(|e| ProxyError::Invalid(e.message().into()))
}

/// Read-only inventory for `/api/sessions/relations` and `/api/session/info`:
/// uses each node's cached session index instead of forcing full disk re-scans.
pub async fn read_inventory(registry: &Registry, client: &Client) -> Result<Value, ProxyError> {
    aggregate::sessions(registry, client, &[])
        .await
        .map_err(|e| ProxyError::Invalid(e.message().into()))
}

pub async fn prepare(
    registry: &Registry,
    client: &Client,
    body: &mut Map<String, Value>,
) -> Result<(), ProxyError> {
    body.remove("remote_predecessor");
    let uid = body
        .get("uid")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let predecessor = body
        .get("predecessor_uid")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let remove = body.get("remove") == Some(&json!(true));
    let (owner_node, _) =
        namespace::split(&uid, true).map_err(|e| ProxyError::Invalid(e.to_string()))?;
    let (source_node, source_uid) =
        namespace::split(&predecessor, true).map_err(|e| ProxyError::Invalid(e.to_string()))?;
    if uid == predecessor {
        return Err(ProxyError::Invalid("不能把当前会话设为自己的前序".into()));
    }
    let edge = if remove {
        Predecessor {
            session_uid: source_uid,
            node_id: (source_node != owner_node).then_some(source_node),
            ..Default::default()
        }
    } else {
        let inventory = inventory(registry, client).await?;
        let rows = inventory["sessions"]
            .as_array()
            .ok_or(ProxyError::Upstream)?;
        let find = |uid: &str| rows.iter().find(|r| r["uid"] == uid && r["stale"] != true);
        let owner =
            find(&uid).ok_or_else(|| ProxyError::Invalid("接续会话不存在或机器离线".into()))?;
        let source = find(&predecessor)
            .ok_or_else(|| ProxyError::Invalid("前序会话不存在或机器离线".into()))?;
        if !relations::top_level(owner) || !relations::top_level(source) {
            return Err(ProxyError::Invalid("前后序关系仅用于顶级会话".into()));
        }
        relations::descriptor(source, owner)
    };
    body.insert("remote_predecessor".into(), json!(edge));
    body.remove("predecessor_uid");
    Ok(())
}

fn target_node<'a>(
    body: &'a Map<String, Value>,
    explicit: Option<&'a str>,
    query_node: Option<&'a str>,
) -> Option<&'a str> {
    explicit
        .filter(|node| !node.is_empty())
        .or_else(|| {
            body.get("_node")
                .and_then(Value::as_str)
                .filter(|node| !node.is_empty())
        })
        .or_else(|| query_node.filter(|node| !node.is_empty()))
}

/// Resolve the source before the destination has a native identity.
pub async fn prepare_continuation(
    registry: &Registry,
    client: &Client,
    body: &mut Map<String, Value>,
    explicit: Option<&str>,
    query_node: Option<&str>,
) -> Result<(), ProxyError> {
    body.remove("remote_continuation");
    let Some(uid) = body
        .remove("continuation_uid")
        .and_then(|v| v.as_str().map(str::to_owned))
    else {
        return Ok(());
    };
    let scoped_uid = if let Some(nid) = explicit
        && !uid.contains('~')
    {
        namespace::qualify(nid, &uid, true).map_err(|e| ProxyError::Invalid(e.to_string()))?
    } else {
        uid
    };
    let target = target_node(body, explicit, query_node).unwrap_or("");
    let inventory = inventory(registry, client).await?;
    let source = inventory["sessions"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["uid"] == scoped_uid && r["stale"] != true))
        .ok_or_else(|| ProxyError::Invalid("前序会话不存在或机器离线".into()))?;
    if !relations::top_level(source) {
        return Err(ProxyError::Invalid("前后序关系仅用于顶级会话".into()));
    }
    body.insert(
        "remote_continuation".into(),
        json!(relations::descriptor(source, &json!({"node_id":target}))),
    );
    Ok(())
}

/// New sessions have no UID yet. Resolve the caller on its own registered
/// node before forwarding the immutable creation intent to the destination.
pub(crate) async fn prepare_launch_parent(
    registry: &Registry,
    client: &Client,
    body: &mut Map<String, Value>,
    explicit: Option<&str>,
    query_node: Option<&str>,
) -> Result<(), ProxyError> {
    body.remove("remote_launch_parent");
    let Some(value) = body.remove("launch_parent_uid") else {
        return Ok(());
    };
    let uid = value
        .as_str()
        .ok_or_else(|| ProxyError::Invalid("无效父会话 UID".into()))?;
    if body.get("no_parent") == Some(&Value::Bool(true)) {
        return Err(ProxyError::Invalid("不能同时指定父会话与 no_parent".into()));
    }
    let (node, local) = if let Some(nid) = explicit
        && !uid.contains('~')
    {
        if !uid.contains(':') {
            return Err(ProxyError::Invalid("missing session source".into()));
        }
        (nid.to_owned(), uid.to_owned())
    } else {
        namespace::split(uid, true)?
    };
    let source = registry
        .get(&node)
        .ok_or_else(|| ProxyError::Invalid("父会话所在节点不可用".into()))?;
    let path = format!(
        "/api/launch/identity?uid={}",
        super::proxy::quote(&local, "")
    );
    let (status, mut identity) = registry
        .request(
            client,
            &source,
            &path,
            "GET",
            None,
            std::time::Duration::from_secs(12),
        )
        .await?;
    if status != 200 || identity["sid"].as_str().is_none() {
        return Err(ProxyError::Invalid("父会话不存在或机器离线".into()));
    }
    if target_node(body, explicit, query_node) != Some(node.as_str()) {
        identity["node_id"] = json!(node);
    }
    let through = registry
        .nesting_snapshot()
        .1
        .as_deref()
        .and_then(|r| r.last())
        .and_then(|r| r.move_seq)
        .unwrap_or_default();
    identity["binding"] = json!({"kind":"hub","through":through});
    body.insert("remote_launch_parent".into(), identity);
    Ok(())
}
