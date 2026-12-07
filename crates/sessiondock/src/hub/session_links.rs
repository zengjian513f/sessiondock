//! Resolve saved links through completed transfer records, never by guessing IDs.
use super::{Client, Registry, namespace, transfer::Transfers};
use crate::session_links::{Link, Record, Request};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

type Key = (String, String);

/// Walk the Hub's ordered, completed moves backward without crossing copies
/// or changes of native identity. A return move can revisit a node.
fn previous_move_nodes(row: &Value, moves: &[Record], alias: &str) -> Vec<String> {
    let (Some(uid), Some(source), Some(sid)) = (
        row["uid"].as_str(),
        row["source"].as_str(),
        row["sid"].as_str(),
    ) else {
        return Vec::new();
    };
    let Ok((current_node, local_uid)) = namespace::split(uid, true) else {
        return Vec::new();
    };
    let mut node = current_node.as_str();
    let mut identity = format!("{source}:{sid}");
    if source == "claude"
        && let Some(agent) = row["agent_id"].as_str()
        && !sid.contains("/agent:")
    {
        identity.push_str("/agent:");
        identity.push_str(agent);
    }
    let mut seen = BTreeSet::from([node.to_owned()]);
    let mut previous = Vec::new();
    for record in moves.iter().rev() {
        if record.source_node != node && record.target_node != node {
            continue;
        }
        if !record.mappings.contains_key(&local_uid)
            || record.next(&identity).as_deref() != Some(identity.as_str())
        {
            continue;
        }
        if record.target_node != node {
            break;
        }
        node = &record.source_node;
        if record.next(alias).as_deref() == Some(identity.as_str()) && seen.insert(node.to_owned())
        {
            previous.push(node.to_owned());
        }
    }
    previous
}

struct Resolver<'a> {
    exact: bool,
    record: Option<String>,
    registry: &'a Registry,
    client: &'a Client,
    transfers: &'a Transfers,
    records: Vec<Record>,
    cache: BTreeMap<Key, Value>,
    unavailable: BTreeSet<String>,
    hydrated: BTreeSet<String>,
}
impl Resolver<'_> {
    async fn fetch(&mut self, keys: &[Key]) {
        let mut groups = BTreeMap::<String, BTreeSet<String>>::new();
        for (node, sid) in keys {
            if self.unavailable.contains(node) {
                self.cache
                    .insert((node.clone(), sid.clone()), json!({"status":"unavailable"}));
            }
            if !self.cache.contains_key(&(node.clone(), sid.clone())) {
                groups.entry(node.clone()).or_default().insert(sid.clone());
            }
        }
        let (registry, client, exact, record) = (
            self.registry,
            self.client,
            self.exact,
            self.record.as_deref(),
        );
        let replies = futures_util::future::join_all(groups.into_iter().map(|(node,ids)| async move {
            let ids: Vec<_> = ids.into_iter().collect();
            let response = match registry.get(&node) {
                Some(peer) => registry.request(client,&peer,"/api/sessions/resolve","POST",Some(&json!({"exact":exact,"record":record,"links":ids.iter().map(|sid|json!({"sid":sid})).collect::<Vec<_>>()})),Duration::from_secs(5)).await.ok(),
                None => None,
            };
            (node,ids,response)
        })).await;
        for (node, ids, response) in replies {
            let data = response
                .filter(|(status, _)| *status == 200)
                .map(|(_, data)| data);
            if data.is_none() {
                self.unavailable.insert(node.clone());
            }
            for (i, sid) in ids.iter().enumerate() {
                let mut row = data
                    .as_ref()
                    .and_then(|d| d["results"].get(i))
                    .cloned()
                    .unwrap_or_else(|| json!({"status":"unavailable"}));
                if (self.exact || self.record.is_some())
                    && data.as_ref().is_some_and(|d| d["exact_supported"] != true)
                    && (self.record.is_some()
                        || row["status"] == "found" && row["session"]["uid"] != *sid)
                {
                    row = json!({"status":"unavailable","reason":"节点尚不支持精确记录解析"});
                }
                let qualify = |session: &mut Value| {
                    if let Some(uid) = session["uid"]
                        .as_str()
                        .and_then(|s| namespace::qualify(&node, s, true).ok())
                    {
                        session["uid"] = uid.into();
                    }
                    session["node"] = node.clone().into();
                    session["node_name"] = self
                        .registry
                        .find(&node)
                        .map(|n| n.name)
                        .unwrap_or_else(|| node.clone())
                        .into();
                };
                if row["status"] == "found" {
                    qualify(&mut row["session"]);
                }
                if let Some(alts) = row["alternatives"].as_array_mut() {
                    alts.iter_mut().for_each(qualify);
                }
                self.cache.insert((node.clone(), sid.clone()), row);
            }
            if let Some(data) = data {
                for mut record in serde_json::from_value::<Vec<Record>>(data["transfers"].clone())
                    .unwrap_or_default()
                {
                    record.source_node = node.clone();
                    record.target_node = node.clone();
                    if !self
                        .records
                        .iter()
                        .any(|r| r.id == record.id && r.source_node == node)
                    {
                        self.records.push(record);
                    }
                }
            }
        }
    }
    async fn resolve(&mut self, roots: Vec<Key>) -> Value {
        if roots.is_empty() {
            return json!({"status":"unavailable","alternatives":[],"reason":"无法确认原会话所在机器"});
        }
        let mut frontier: Vec<_> = roots
            .into_iter()
            .map(|k| (k, Vec::<String>::new(), false))
            .collect();
        let mut visited = BTreeSet::new();
        let mut uncertain = false;
        let mut alternatives = Vec::new();
        while !frontier.is_empty() {
            frontier.retain(|(key, _, _)| visited.insert(key.clone()));
            self.fetch(
                &frontier
                    .iter()
                    .map(|(k, _, _)| k.clone())
                    .collect::<Vec<_>>(),
            )
            .await;
            let mut next = Vec::new();
            let mut found = Vec::new();
            for (key, path, copied) in frontier {
                let row = self
                    .cache
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| json!({"status":"unavailable"}));
                match row["status"].as_str() {
                    Some("found") => {
                        let mut session = row["session"].clone();
                        session["via"] = json!(path);
                        session["copied"] = copied.into();
                        found.push(session);
                        continue;
                    }
                    Some("ambiguous") if path.is_empty() => {
                        return row;
                    }
                    Some("missing") => {}
                    _ => uncertain = true,
                }
                if self.exact || self.record.is_some() {
                    continue;
                }
                if let Some(sid) = row["successor_sid"].as_str() {
                    next.push((
                        (key.0.clone(), sid.to_owned()),
                        path,
                        copied,
                        (0, String::new()),
                    ));
                    continue;
                }
                // Old Hub receipts predate identity maps. Backfill only records
                // relevant to this link, under their existing journal gate.
                let legacy: Vec<_> = self
                    .records
                    .iter()
                    .filter(|r| {
                        r.legacy
                            && r.phase == "complete"
                            && r.source_node == key.0
                            && (r
                                .legacy_members
                                .contains(key.1.split("/agent:").next().unwrap_or(&key.1))
                                || r.next(&key.1).is_some())
                    })
                    .map(|r| r.id.clone())
                    .collect();
                for id in legacy {
                    if !self.hydrated.insert(id.clone()) {
                        uncertain |= self
                            .records
                            .iter()
                            .any(|r| r.id == id && r.next(&key.1).is_none());
                        continue;
                    }
                    if let Some(record) = self
                        .transfers
                        .hydrate_links(self.registry, self.client, &id)
                        .await
                    {
                        self.records.retain(|r| r.id != id);
                        self.records.push(record);
                    } else if self
                        .records
                        .iter()
                        .any(|r| r.id == id && r.next(&key.1).is_none())
                    {
                        uncertain = true;
                    }
                }
                let mut edges: Vec<_> = self
                    .records
                    .iter()
                    .filter(|r| r.source_node == key.0)
                    .filter_map(|r| r.next(&key.1).map(|sid| (r, sid)))
                    .collect();
                edges.sort_by(|(a, _), (b, _)| (a.created_ms, &a.id).cmp(&(b.created_ms, &b.id)));
                for (edge, sid) in edges {
                    let mut route = path.clone();
                    route.push(edge.id.clone());
                    next.push((
                        (edge.target_node.clone(), sid),
                        route,
                        copied || edge.mode == "clone",
                        (edge.created_ms, edge.id.clone()),
                    ));
                }
            }
            if !found.is_empty() {
                // Unscoped original IDs must still name one physical conversation.
                if found.len() > 1 && found[0]["via"].as_array().is_some_and(Vec::is_empty) {
                    return json!({"status":"ambiguous","alternatives":found});
                }
                if !uncertain {
                    return json!({"status":"found","session":found.remove(0)});
                }
                alternatives.extend(found);
            }
            next.sort_by(|a, b| a.3.cmp(&b.3));
            frontier = next
                .into_iter()
                .map(|(key, path, copied, _)| (key, path, copied))
                .collect();
        }
        json!({"status":if uncertain{"unavailable"}else{"missing"},"alternatives":alternatives})
    }
}
fn roots(registry: &Registry, link: &Link) -> Vec<Key> {
    if let Ok((node, sid)) = namespace::split(&link.sid, true) {
        if !link.node.is_empty() && link.node != node {
            return Vec::new();
        }
        return vec![(node, sid)];
    }
    if !link.node.is_empty() {
        return vec![(link.node.clone(), link.sid.clone())];
    }
    let nodes: Vec<_> = registry
        .all()
        .into_iter()
        .filter(|n| link.host.is_empty() || n.name.eq_ignore_ascii_case(&link.host))
        .collect();
    if !link.host.is_empty() && nodes.len() != 1 {
        return Vec::new();
    }
    nodes
        .into_iter()
        .map(|n| (n.id, link.sid.clone()))
        .collect()
}
pub async fn resolve(
    registry: &Registry,
    client: &Client,
    transfers: &Transfers,
    body: Request,
) -> Value {
    let sid_output = body.identity == "sid";
    let mut results = vec![json!({"status":"missing"}); body.links.len()];
    let mut groups = BTreeMap::<Option<String>, Vec<_>>::new();
    for (index, link) in body.links.iter().enumerate() {
        if let Ok(link) = link.normalized(body.record.as_deref()) {
            groups
                .entry(link.record.clone())
                .or_default()
                .push((index, roots(registry, &link)));
        }
    }
    for (record, items) in groups {
        let mut resolver = Resolver {
            exact: body.exact,
            record,
            registry,
            client,
            transfers,
            records: transfers.link_records(),
            cache: BTreeMap::new(),
            unavailable: BTreeSet::new(),
            hydrated: BTreeSet::new(),
        };
        resolver
            .fetch(
                &items
                    .iter()
                    .flat_map(|(_, keys)| keys.iter().cloned())
                    .collect::<Vec<_>>(),
            )
            .await;
        for (index, keys) in items {
            results[index] = resolver.resolve(keys).await;
        }
    }
    for (row, link) in results.iter_mut().zip(body.links) {
        row["requested"] = json!(link);
    }
    let mut value = json!({"results":results, "exact_supported":true});
    if sid_output {
        crate::session_links::public::resolution(&mut value);
    }
    value
}

/// Attribute an old research link only to a completed ID-preserving move.
/// A preceding rewind can have a different registered SID.
pub(crate) fn research_moves(
    rows: &[Value],
    moves: &[Record],
) -> BTreeMap<String, BTreeMap<String, Vec<String>>> {
    let mut result = BTreeMap::new();
    if moves.is_empty() {
        return result;
    }
    let moved: BTreeSet<_> = moves.iter().flat_map(|r| r.mappings.keys()).collect();
    let mut origins = BTreeMap::new();
    for row in rows {
        let key = (
            row["node_id"].as_str(),
            row["source"].as_str(),
            row["sid"].as_str(),
        );
        origins
            .entry(key)
            .and_modify(|v| *v = None)
            .or_insert(Some(row));
    }
    for row in rows {
        let (Some(uid), Some(src), Some(sid)) = (
            row["uid"].as_str(),
            row["source"].as_str(),
            row["sid"].as_str(),
        ) else {
            continue;
        };
        let Ok((_, local)) = namespace::split(uid, true) else {
            continue;
        };
        let mut refs = BTreeMap::new();
        for id in std::iter::once(sid).chain(
            row["rewind_ancestors"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str),
        ) {
            let mut addr = format!("{src}:{id}");
            if src == "claude"
                && let Some(agent) = row["agent_id"].as_str()
                && !id.contains("/agent:")
            {
                addr.push_str("/agent:");
                addr.push_str(agent);
            }
            let mut nodes = if moved.contains(&local) {
                previous_move_nodes(row, moves, &addr)
            } else {
                Vec::new()
            };
            if id != sid
                && let Some(Some(prior)) =
                    origins.get(&(row["node_id"].as_str(), Some(src), Some(id)))
            {
                for node in previous_move_nodes(prior, moves, &addr) {
                    if !nodes.contains(&node) {
                        nodes.push(node);
                    }
                }
            }
            if !nodes.is_empty() {
                refs.insert(addr, nodes);
            }
        }
        if !refs.is_empty() {
            result.insert(uid.to_owned(), refs);
        }
    }
    result
}
