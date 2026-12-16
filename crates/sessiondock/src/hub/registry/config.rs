//! Node registration, display settings, CIDR validation, and registry file persistence.

use std::{
    collections::HashMap,
    fmt, fs,
    io::{self, BufWriter, Write},
    net::{IpAddr, SocketAddr},
    str::FromStr,
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::super::{
    Target,
    client::{Client, ClientError, REQUEST_TIMEOUT},
    identity::{PROTOCOL, is_node_id, is_token},
};
use super::{Inner, Registry, private_create};

/// 机器配色在注册表里按机器配置：加机器只改配置，不用改代码。没配的机器没有颜色。
pub const NODE_PALETTE: [&str; 8] = [
    "blue", "violet", "amber", "teal", "rose", "lime", "cyan", "fuchsia",
];
/// Default node networks: loopback plus the deployment WireGuard /24.
pub const DEFAULT_NETWORKS: &str = "127.0.0.0/8,::1/128,10.0.0.0/24";
const NAME_LIMIT: usize = 80;

/// One `hub-nodes.json` entry. `Debug` hides the token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    pub url: String,
    pub token: String,
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// 注册表里没写 enabled 的机器都算启用；只有设置页明确停用过才是 false。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

impl Node {
    pub fn enabled(&self) -> bool {
        self.enabled != Some(false)
    }

    pub fn color(&self) -> &str {
        self.color.as_deref().unwrap_or("")
    }
}

impl fmt::Debug for Node {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Node")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("url", &self.url)
            .field("color", &self.color)
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

/// An allowed node network in CIDR form, strict like `ipaddress.ip_network`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Network {
    addr: IpAddr,
    prefix: u8,
}

impl Network {
    pub fn contains(&self, addr: IpAddr) -> bool {
        match (self.addr, addr) {
            (IpAddr::V4(net), IpAddr::V4(addr)) => {
                let mask = mask(self.prefix, 32) as u32;
                u32::from(net) & mask == u32::from(addr) & mask
            }
            (IpAddr::V6(net), IpAddr::V6(addr)) => {
                let mask = mask(self.prefix, 128);
                u128::from(net) & mask == u128::from(addr) & mask
            }
            _ => false,
        }
    }
}

/// The top `prefix` bits of a `bits`-wide address, as a `u128`.
fn mask(prefix: u8, bits: u8) -> u128 {
    if prefix == 0 {
        return 0;
    }
    let low = (!0u128) >> (128 - u32::from(bits));
    ((!0u128) << (u32::from(bits) - u32::from(prefix))) & low
}

impl FromStr for Network {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let value = value.trim();
        let (addr, prefix) = match value.split_once('/') {
            Some((addr, prefix)) => (addr, Some(prefix)),
            None => (value, None),
        };
        let addr: IpAddr = addr
            .parse()
            .map_err(|_| format!("{value:?} does not appear to be an IPv4 or IPv6 network"))?;
        let bits = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            Some(prefix) => prefix
                .parse::<u8>()
                .ok()
                .filter(|prefix| *prefix <= bits)
                .ok_or_else(|| format!("{value:?} is not a valid prefix length"))?,
            None => bits,
        };
        if masked(addr, prefix) != addr {
            return Err(format!("{value:?} has host bits set"));
        }
        Ok(Network { addr, prefix })
    }
}

fn masked(addr: IpAddr, prefix: u8) -> IpAddr {
    match addr {
        IpAddr::V4(addr) => IpAddr::V4((u32::from(addr) & mask(prefix, 32) as u32).into()),
        IpAddr::V6(addr) => IpAddr::V6((u128::from(addr) & mask(prefix, 128)).into()),
    }
}

/// Comma-separated CIDR list (`--node-networks` / `SESSIONDOCK_HUB_NETWORKS`).
pub fn parse_networks(value: &str) -> Result<Vec<Network>, String> {
    value.split(',').map(str::parse).collect()
}

#[derive(Debug)]
pub enum RegistryError {
    /// Rejected input; the text is user-facing.
    Invalid(String),
    /// No node with this id.
    NotFound(String),
    /// The node did not answer `/api/meta` (registration only).
    Node(ClientError),
    /// The registry or snapshot file could not be written.
    Io(io::Error),
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => f.write_str(message),
            Self::NotFound(id) => write!(f, "机器未注册或已移除：{id}"),
            Self::Node(error) => write!(f, "{}", error.message(REQUEST_TIMEOUT)),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for RegistryError {}

impl From<io::Error> for RegistryError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

fn invalid(message: impl Into<String>) -> RegistryError {
    RegistryError::Invalid(message.into())
}

fn is_https(value: &str) -> bool {
    value
        .split_once("://")
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("https"))
}

/// `Registry.register` input; `id`, when given, must equal the node's own id.
#[derive(Clone, Debug, Default)]
pub struct Registration {
    pub name: String,
    pub url: String,
    pub token: String,
    pub color: String,
    pub id: Option<String>,
}

/// What `register` / `update_display` report back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NodeRow {
    pub id: String,
    pub name: String,
    pub color: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// Node health as the monitor last saw it. Serialized keys are merged into
/// the public node rows.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Health {
    /// `None` until the monitor has checked the node.
    pub online: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strikes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_since: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offline_since: Option<f64>,
}

impl Health {
    fn to_map(&self) -> Map<String, Value> {
        match serde_json::to_value(self) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

fn merge_health(row: &mut Map<String, Value>, health: Option<&Health>) {
    match health {
        Some(health) => row.extend(health.to_map()),
        None => {
            row.insert("online".into(), Value::Null);
        }
    }
}

impl Registry {
    /// `http(s)://<literal IP>[:port]` with no path, credentials, query or
    /// fragment, inside one of the allowed networks. Literal IPs eliminate DNS
    /// rebinding and make the allowlist auditable.
    pub fn validate_url(&self, value: &str) -> Result<SocketAddr, RegistryError> {
        const SHAPE: &str = "节点地址必须是 http(s)://私网IP:端口，不含路径或凭据";
        let Some((scheme, rest)) = value.split_once("://") else {
            return Err(invalid(SHAPE));
        };
        let tls = scheme.eq_ignore_ascii_case("https");
        if !scheme.eq_ignore_ascii_case("http") && !tls {
            return Err(invalid(SHAPE));
        }
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(end);
        if !(tail.is_empty() || tail == "/") || authority.contains('@') || authority.is_empty() {
            return Err(invalid(SHAPE));
        }
        let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
            let Some((host, port)) = rest.split_once(']') else {
                return Err(invalid(SHAPE));
            };
            match port.strip_prefix(':') {
                Some(port) => (host, Some(port)),
                None if port.is_empty() => (host, None),
                None => return Err(invalid(SHAPE)),
            }
        } else {
            // `urlparse` splits an unbracketed authority at the first colon.
            match authority.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority, None),
            }
        };
        if host.is_empty() {
            return Err(invalid(SHAPE));
        }
        let address: IpAddr = host.parse().map_err(|_| invalid(SHAPE))?;
        if !self
            .networks
            .iter()
            .any(|network| network.contains(address))
        {
            return Err(invalid("节点地址不在 Hub 允许的网络内"));
        }
        let port = match port.filter(|port| !port.is_empty()) {
            Some(port) => port
                .parse::<u16>()
                .ok()
                .filter(|port| *port >= 1)
                .ok_or_else(|| invalid("invalid port"))?,
            None => {
                if tls {
                    443
                } else {
                    80
                }
            }
        };
        Ok(SocketAddr::new(address, port))
    }

    /// Where requests to this node go; the URL was validated at registration.
    pub fn target(&self, node: &Node) -> Result<Target, RegistryError> {
        Ok(Target {
            addr: self.validate_url(&node.url)?,
            token: node.token.clone(),
            tls: is_https(&node.url),
        })
    }

    fn save(&self, inner: &Inner) -> io::Result<()> {
        if let Some(parent) = self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }
        let temp = self.path.with_extension("tmp");
        let mut writer = BufWriter::new(private_create(&temp)?);
        serde_json::to_writer_pretty(&mut writer, &inner.nodes)?;
        writer.flush()?;
        writer.get_ref().sync_all()?;
        drop(writer);
        fs::rename(&temp, &self.path)
    }

    /// Server-side registration: validate, ask the node who it is, replace any
    /// entry with that id, forget its cache/health/snapshot, nudge the monitor.
    pub async fn register(
        &self,
        client: &Client,
        body: Registration,
    ) -> Result<NodeRow, RegistryError> {
        let name = body.name.trim().to_string();
        let token = body.token.trim().to_string();
        let url = body.url.trim_end_matches('/').to_string();
        if name.is_empty() || name.chars().count() > NAME_LIMIT || !is_token(&token) {
            return Err(invalid("请输入机器名称、地址和至少 32 字符的节点凭据"));
        }
        let addr = self.validate_url(&url)?;
        let target = Target {
            addr,
            token: token.clone(),
            tls: is_https(&url),
        };
        let (status, meta) = client
            .json(&target, "GET", "/api/meta", None, client.timeout)
            .await
            .map_err(RegistryError::Node)?;
        let node_id = meta.get("node_id").and_then(Value::as_str).unwrap_or("");
        if status != 200
            || meta.get("mode").and_then(Value::as_str) != Some("local")
            || meta.get("protocol").and_then(Value::as_u64) != Some(u64::from(PROTOCOL))
            || !is_node_id(node_id)
        {
            return Err(invalid("节点认证或协议检查失败，请先升级节点并配置凭据"));
        }
        let color = body.color.trim().to_lowercase();
        if !color.is_empty() && !NODE_PALETTE.contains(&color.as_str()) {
            return Err(invalid(format!(
                "机器颜色只能取 {}",
                NODE_PALETTE.join("、")
            )));
        }
        let node = Node {
            url,
            token,
            id: node_id.to_string(),
            name: name.clone(),
            color: (!color.is_empty()).then_some(color.clone()),
            enabled: None,
        };
        {
            let mut inner = self.lock();
            if body
                .id
                .as_deref()
                .is_some_and(|expected| !expected.is_empty() && expected != node.id)
            {
                return Err(invalid("地址对应另一台机器，不能覆盖原节点身份"));
            }
            inner.nodes.retain(|existing| existing.id != node.id);
            inner.nodes.push(node.clone());
            inner.cache.retain(|key, _| key.0 != node.id);
            inner.health.remove(&node.id);
            self.drop_snapshot(&node.id);
            self.save(&inner)?;
        }
        self.nudge();
        Ok(NodeRow {
            id: node.id,
            name,
            color,
            enabled: None,
        })
    }

    /// 改机器的名称、配色和启用状态。地址和凭据不在这里，它们只在服务器端注册时设定。
    pub fn update_display(
        &self,
        nid: &str,
        name: Option<&str>,
        color: Option<&str>,
        enabled: Option<bool>,
    ) -> Result<NodeRow, RegistryError> {
        let mut wake = false;
        let row = {
            let mut inner = self.lock();
            let index = inner
                .nodes
                .iter()
                .position(|node| node.id == nid)
                .ok_or_else(|| RegistryError::NotFound(nid.to_string()))?;
            if let Some(name) = name {
                let clean = name.trim();
                if clean.is_empty() || clean.chars().count() > NAME_LIMIT {
                    return Err(invalid("机器名称不能为空，且不超过 80 个字符"));
                }
                if inner
                    .nodes
                    .iter()
                    .any(|node| node.id != nid && node.name == clean)
                {
                    return Err(invalid(format!("已有机器叫 {clean}")));
                }
                inner.nodes[index].name = clean.to_string();
            }
            if let Some(color) = color {
                let clean = color.trim().to_lowercase();
                if !clean.is_empty() && !NODE_PALETTE.contains(&clean.as_str()) {
                    return Err(invalid(format!(
                        "机器颜色只能取 {}",
                        NODE_PALETTE.join("、")
                    )));
                }
                inner.nodes[index].color = (!clean.is_empty()).then_some(clean);
            }
            if let Some(flag) = enabled
                && flag != inner.nodes[index].enabled()
            {
                if flag {
                    inner.nodes[index].enabled = None;
                    let node = inner.nodes[index].clone();
                    // 磁盘快照没删，重新启用后先把上次的列表拿回来
                    self.load_snapshot(&mut inner, &node);
                    wake = true;
                } else {
                    // 停用即视同不存在：内存里的健康状态和缓存一并清掉，监控不再探它
                    inner.nodes[index].enabled = Some(false);
                    inner.cache.retain(|key, _| key.0 != nid);
                    inner.health.remove(nid);
                    self.clear_sessions_agg_cache();
                }
            }
            self.save(&inner)?;
            let node = &inner.nodes[index];
            NodeRow {
                id: node.id.clone(),
                name: node.name.clone(),
                color: node.color().to_string(),
                enabled: Some(node.enabled()),
            }
        };
        if wake {
            self.nudge();
        }
        Ok(row)
    }

    pub fn remove(&self, nid: &str) -> io::Result<()> {
        let mut inner = self.lock();
        inner.nodes.retain(|node| node.id != nid);
        inner.cache.retain(|key, _| key.0 != nid);
        inner.health.remove(nid);
        self.clear_sessions_agg_cache();
        self.drop_snapshot(nid);
        self.save(&inner)
    }

    /// Enabled machines with their health, never url or token.
    pub fn public(&self) -> Vec<Value> {
        let inner = self.lock();
        inner
            .nodes
            .iter()
            .filter(|node| node.enabled())
            .map(|node| {
                let mut row = Map::new();
                row.insert("id".into(), node.id.clone().into());
                row.insert("name".into(), node.name.clone().into());
                row.insert("color".into(), node.color().into());
                merge_health(&mut row, inner.health.get(&node.id));
                Value::Object(row)
            })
            .collect()
    }

    /// 设置页用的完整名单：按注册表顺序，含停用的机器；顺序不随启用状态变，
    /// 只由用户在设置页拖动决定。
    pub fn machines(&self) -> Vec<Value> {
        let inner = self.lock();
        inner
            .nodes
            .iter()
            .map(|node| {
                let mut row = Map::new();
                row.insert("id".into(), node.id.clone().into());
                row.insert("name".into(), node.name.clone().into());
                row.insert("color".into(), node.color().into());
                row.insert("enabled".into(), node.enabled().into());
                merge_health(
                    &mut row,
                    if node.enabled() {
                        inner.health.get(&node.id)
                    } else {
                        None
                    },
                );
                Value::Object(row)
            })
            .collect()
    }

    /// 按设置页拖出来的顺序重排注册表；必须是全部机器（含停用的）的一个排列。
    pub fn reorder(&self, ids: &[String]) -> Result<Vec<String>, RegistryError> {
        let mut inner = self.lock();
        let known: Vec<String> = inner.nodes.iter().map(|node| node.id.clone()).collect();
        let mut sorted_ids = ids.to_vec();
        sorted_ids.sort();
        let mut sorted_known = known.clone();
        sorted_known.sort();
        let distinct = sorted_ids.windows(2).all(|pair| pair[0] != pair[1]);
        if sorted_ids != sorted_known || !distinct {
            return Err(invalid("顺序必须包含每台机器各一次"));
        }
        if ids != known.as_slice() {
            let mut by_id: HashMap<String, Node> = inner
                .nodes
                .drain(..)
                .map(|node| (node.id.clone(), node))
                .collect();
            inner.nodes = ids
                .iter()
                .map(|id| by_id.remove(id).expect("checked permutation"))
                .collect();
            self.save(&inner)?;
        }
        Ok(inner.nodes.iter().map(|node| node.id.clone()).collect())
    }

    /// `reorder` from a JSON body value with a shape check.
    pub fn reorder_json(&self, ids: &Value) -> Result<Vec<String>, RegistryError> {
        let ids: Vec<String> = ids
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .ok_or_else(|| invalid("ids 必须是机器 id 列表"))?;
        self.reorder(&ids)
    }
}
