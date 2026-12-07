//! Durable transfer identities and read-only external-link resolution.
pub(crate) mod public;
pub(crate) mod receipt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Link {
    #[serde(default)]
    pub node: String,
    #[serde(default)]
    pub host: String,
    pub sid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<String>,
}

impl Link {
    /// Parse only the address in a saved URL. Never contact its origin.
    pub(crate) fn parse(
        spec: &str,
        node: &str,
        record: Option<&str>,
    ) -> Result<Self, &'static str> {
        let mut link = Link {
            sid: spec.into(),
            node: node.into(),
            record: record.map(str::to_owned),
            ..Default::default()
        };
        if spec.starts_with('?') || spec.starts_with("https://") || spec.starts_with("http://") {
            let url = reqwest::Url::parse("http://localhost/")
                .unwrap()
                .join(spec)
                .map_err(|_| "无效的会话链接")?;
            let mut sid = None;
            for (key, value) in url.query_pairs() {
                match key.as_ref() {
                    "sid" | "uid" if sid.is_none() => sid = Some(value.into_owned()),
                    "sid" | "uid" => return Err("会话链接包含多个目标"),
                    "node" if !link.node.is_empty() && value != link.node => {
                        return Err("会话链接与所选节点不符");
                    }
                    "node" => link.node = value.into_owned(),
                    "record" if link.record.as_deref().is_some_and(|r| r != value) => {
                        return Err("会话记录选择不一致");
                    }
                    "record" => link.record = Some(value.into_owned()),
                    _ => {}
                }
            }
            link.sid = sid.ok_or("会话链接缺少 SID")?;
        }
        Ok(link)
    }

    pub(crate) fn normalized(&self, record: Option<&str>) -> Result<Self, &'static str> {
        if record
            .zip(self.record.as_deref())
            .is_some_and(|(a, b)| a != b)
        {
            return Err("会话记录选择不一致");
        }
        let mut link = Self::parse(&self.sid, &self.node, self.record.as_deref().or(record))?;
        link.host.clone_from(&self.host);
        Ok(link)
    }
}
#[derive(Default, Deserialize)]
pub struct Request {
    #[serde(default)]
    pub identity: String,
    #[serde(default)]
    pub exact: bool,
    #[serde(default)]
    pub record: Option<String>,
    pub links: Vec<Link>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub created_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub move_seq: Option<u64>,
    pub mode: String,
    pub phase: String,
    pub source_node: String,
    pub target_node: String,
    pub mappings: BTreeMap<String, String>,
    #[serde(default)]
    pub legacy_members: BTreeSet<String>,
    #[serde(default)]
    pub legacy: bool,
}
impl Record {
    pub fn next(&self, spec: &str) -> Option<String> {
        if self.phase != "complete" {
            return None;
        }
        if let Some((owner, agent)) = spec.split_once("/agent:") {
            let source = owner.split_once(':')?.0;
            let target_owner = self.mappings.get(owner)?;
            let target_agent = self
                .mappings
                .get(&format!("{source}:{agent}"))
                .or_else(|| {
                    agent
                        .strip_prefix("agent-")
                        .and_then(|id| self.mappings.get(&format!("{source}:{id}")))
                })?;
            Some(format!(
                "{target_owner}/agent:{}",
                target_agent.split_once(':')?.1
            ))
        } else {
            self.mappings.get(spec).cloned()
        }
    }
}
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn identity(row: &Value) -> String {
    format!(
        "{}:{}",
        row["source"].as_str().unwrap_or(""),
        row["sid"].as_str().unwrap_or("")
    )
}
/// Index a batch once. Multiple physical records can legitimately share every
/// part of a native session address except the record path.
pub(crate) struct LinkIndex<'a> {
    direct: BTreeMap<String, Vec<&'a Value>>,
    origins: BTreeMap<String, Vec<&'a Value>>,
    agents: BTreeMap<String, Vec<(&'a Value, &'a Value)>>,
    native: BTreeMap<String, Vec<&'a Value>>,
    physical: BTreeMap<&'a str, &'a Value>,
}

impl<'a> LinkIndex<'a> {
    pub fn new(rows: &'a [Value]) -> Self {
        let mut index = Self {
            direct: Default::default(),
            origins: Default::default(),
            agents: Default::default(),
            native: Default::default(),
            physical: Default::default(),
        };
        for row in rows {
            let (Some(uid), Some(sid), Some(source)) = (
                row["uid"].as_str(),
                row["sid"].as_str(),
                row["source"].as_str(),
            ) else {
                continue;
            };
            let name = identity(row);
            index.physical.insert(uid, row);
            index.native.entry(name.clone()).or_default().push(row);
            let mut names = BTreeSet::from([uid, sid, name.as_str()]);
            names.extend(
                row["aliases"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str),
            );
            for key in names {
                index.direct.entry(key.into()).or_default().push(row);
            }
            if row["rewind_sid"].is_null() {
                for old in row["rewind_ancestors"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    for key in [old.to_owned(), format!("{source}:{old}")] {
                        index.origins.entry(key).or_default().push(row);
                    }
                }
                for old in row["rewind_uid_aliases"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    index.origins.entry(old.into()).or_default().push(row);
                }
            }
            for item in row["agent_items"].as_array().into_iter().flatten() {
                if let Some(id) = item["id"].as_str() {
                    for name in [Some(id), id.strip_prefix("agent-")].into_iter().flatten() {
                        for key in [name.to_owned(), format!("{source}:{name}")] {
                            index.agents.entry(key).or_default().push((row, item));
                        }
                    }
                }
            }
        }
        index
    }

    pub fn resolve(&self, spec: &str, exact: bool, record: Option<&str>) -> Value {
        let (owner_spec, agent_spec) = spec
            .split_once("/agent:")
            .map_or((spec, None), |(o, a)| (o, Some(a)));
        let aliases = (!exact && record.is_none())
            .then(|| self.origins.get(owner_spec))
            .flatten();
        let mut found = BTreeMap::new();
        for &start in self
            .direct
            .get(owner_spec)
            .into_iter()
            .chain(aliases)
            .flatten()
            .filter(|r| record.is_none_or(|path| r["path"] == path))
        {
            let mut row = start;
            let mut seen = BTreeSet::new();
            while !exact && record.is_none() {
                if !seen.insert(row["uid"].as_str().unwrap_or("")) {
                    return json!({"sid":spec,"status":"ambiguous"});
                }
                if let Some(sid) = row["rewind_sid"].as_str() {
                    let key = format!("{}:{sid}", row["source"].as_str().unwrap_or(""));
                    let mut candidates = self.native.get(&key).into_iter().flatten().copied();
                    let Some(next) = candidates.next() else {
                        return json!({"sid":spec,"status":"missing","successor_sid":format!("{}:{sid}",row["source"].as_str().unwrap_or(""))});
                    };
                    if candidates.next().is_some() {
                        let target = agent_spec.map_or(key.clone(), |a| format!("{key}/agent:{a}"));
                        return self.resolve(&target, true, None);
                    }
                    row = next;
                } else if let Some(uid) = row["continued_in"].as_str() {
                    let Some(&next) = self.physical.get(uid).filter(|next| {
                        next["source"] == row["source"]
                            && (row["source"] == "claude" || next["sid"] == row["sid"])
                    }) else {
                        return json!({"sid":spec,"status":"unavailable"});
                    };
                    row = next;
                } else {
                    break;
                }
            }
            if let Some(agent) = agent_spec {
                for item in row["agent_items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|a| a["id"] == agent || a["id"] == format!("agent-{agent}"))
                {
                    found.insert(
                        format!(
                            "{}/agent:{}",
                            row["uid"].as_str().unwrap_or(""),
                            item["id"].as_str().unwrap_or("")
                        ),
                        (row, Some(item)),
                    );
                }
            } else {
                found.insert(row["uid"].as_str().unwrap_or("").to_owned(), (row, None));
            }
        }
        if found.is_empty() && agent_spec.is_none() && record.is_none() {
            for &(row, item) in self.agents.get(spec).into_iter().flatten() {
                found.insert(
                    format!(
                        "{}/agent:{}",
                        row["uid"].as_str().unwrap_or(""),
                        item["id"].as_str().unwrap_or("")
                    ),
                    (row, Some(item)),
                );
            }
        }
        let mut sessions = found.into_values().map(|(row, agent)| {
        let canonical = agent.map_or_else(|| identity(row), |a|
            format!("{}/agent:{}",identity(row),a["id"].as_str().unwrap_or("")));
        json!({"sid":canonical,"uid":row["uid"],"agent":agent.map(|a| &a["id"]),
            "title":agent.and_then(|a| a.get("title").filter(|v| v.is_string())).unwrap_or(&row["title"]),
            "record":row["path"],"cwd":row["cwd"],
            "record_required":row["continued_in"].is_string() || row["rewind_sid"].is_string()
                || self.native[&identity(row)].iter().any(|r|r["uid"]!=row["uid"] && r["continued_in"].is_null())})
    }).collect::<Vec<_>>();
        match sessions.len() {
            0 => json!({"sid":spec,"status":"missing"}),
            1 => json!({"sid":spec,"status":"found","session":sessions.pop().unwrap()}),
            _ => json!({"sid":spec,"status":"ambiguous","alternatives":sessions}),
        }
    }
}
