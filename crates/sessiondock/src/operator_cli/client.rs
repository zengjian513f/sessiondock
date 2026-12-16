use super::{Args, Result, wait::Events};
use crate::hub::namespace;
use reqwest::{Method, Response, Url, header};
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Debug)]
pub(super) struct HttpError {
    pub status: reqwest::StatusCode,
    code: String,
    message: String,
}
impl HttpError {
    pub(super) fn session_changed(&self) -> bool {
        self.status == reqwest::StatusCode::SERVICE_UNAVAILABLE
            && self.code == "session_error"
            && self.message == crate::sessions::SessionError::CHANGED_DURING_READ
    }
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HTTP {} {} {}", self.status, self.code, self.message)
    }
}
impl std::error::Error for HttpError {}

pub(super) struct Client {
    pub(super) addresses: std::cell::RefCell<std::collections::BTreeMap<String, String>>,
    nodes_cache: std::cell::RefCell<Option<Value>>,
    pub(super) legacy: bool,
    pub base: Url,
    pub node: Option<String>,
    http: reqwest::Client,
    hub: bool,
    local_node: Option<String>,
    can_follow_copy: bool,
    build: String,
    exact: bool,
    pub(super) record: Option<String>,
}

impl Client {
    pub async fn new(args: &Args) -> Result<Self> {
        let endpoint = args
            .value("hub")
            .map(String::from)
            .or_else(|| std::env::var("SESSIONDOCK_URL").ok())
            .unwrap_or_else(|| "http://127.0.0.1:8742/".to_owned());
        let base = Url::parse(&format!("{}/", endpoint.trim_end_matches('/')))?;
        if !matches!(base.scheme(), "https" | "http")
            || base.host().is_none()
            || base.query().is_some()
            || base.fragment().is_some()
            || !base.username().is_empty()
            || base.password().is_some()
        {
            return Err("需要不含凭据、查询或片段的 HTTP(S) 服务地址".into());
        }
        let mut headers = header::HeaderMap::new();
        for (env, key) in [
            ("SESSIONDOCK_AUTHORIZATION", header::AUTHORIZATION),
            ("SESSIONDOCK_COOKIE", header::COOKIE),
        ] {
            if let Ok(v) = std::env::var(env) {
                let mut value = header::HeaderValue::from_str(&v)?;
                value.set_sensitive(true);
                headers.insert(key, value);
            }
        }
        let http = reqwest::Client::builder()
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let mut client = Self {
            addresses: Default::default(),
            nodes_cache: Default::default(),
            legacy: std::env::var("SESSIONDOCK_IDENTITY").as_deref() == Ok("legacy"),
            http,
            base,
            node: None,
            hub: false,
            local_node: None,
            can_follow_copy: matches!(args.cmd.as_str(), "resolve" | "history" | "tree" | "usage"),
            build: String::new(),
            record: args.value("record").map(str::to_owned),
            exact: args.flag("exact")
                || !matches!(
                    args.cmd.as_str(),
                    "resolve"
                        | "status"
                        | "send"
                        | "history"
                        | "tree"
                        | "star"
                        | "unstar"
                        | "group"
                        | "parent"
                        | "usage"
                )
                || args.cmd == "status" && (args.flag("request-id") || args.flag("turn-id"))
                || args.flag("cursor")
                || args.flag("start"),
        };
        let meta = client.get_global("/api/meta", &[]).await?;
        client.hub = meta["mode"] == "hub";
        client.local_node = meta["node_id"].as_str().map(str::to_owned);
        client.build = meta["build"].as_str().unwrap_or("").to_owned();
        if let Some(name) = args.value("node") {
            let id = client.resolve_node(name).await?;
            if client.hub {
                client.node = Some(id);
            }
        }
        Ok(client)
    }
    pub(super) fn is_hub(&self) -> bool {
        self.hub
    }
    pub(super) fn http(&self) -> &reqwest::Client {
        &self.http
    }
    pub fn url(&self, path: &str) -> Result<Url> {
        Ok(self.base.join(path.trim_start_matches('/'))?)
    }
    pub async fn resolve_node(&self, name: &str) -> Result<String> {
        let nodes = self.get_global("/api/nodes", &[]).await?;
        let found: Vec<_> = nodes["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|n| {
                n["id"] == name
                    || n["name"]
                        .as_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case(name))
            })
            .filter_map(|n| n["id"].as_str())
            .map(str::to_owned)
            .collect();
        *self.nodes_cache.borrow_mut() = Some(nodes);
        match found.as_slice() {
            [id] => Ok(id.clone()),
            [] => Err(format!("找不到启用的节点 {name}").into()),
            _ => Err(format!("节点名称 {name} 有多个匹配，请使用节点 ID").into()),
        }
    }
    pub async fn lookup(&self, reference: &str) -> Result<Value> {
        self.lookup_scoped(reference, self.node.as_deref().unwrap_or(""), self.exact)
            .await
    }
    pub(super) async fn lookup_scoped(
        &self,
        reference: &str,
        node: &str,
        exact: bool,
    ) -> Result<Value> {
        let address = crate::session_links::Link::parse(reference, node, self.record.as_deref())?;
        let mut sid = address.sid;
        let scope = address.node;
        let record = address.record;
        if let Ok((owner, local)) = namespace::split(&sid, true) {
            if (!scope.is_empty() && scope != owner)
                || (!self.hub && self.local_node.as_ref() != Some(&owner))
            {
                return Err("会话标识的机器与所选服务或 --node 不一致".into());
            }
            if !self.hub {
                sid = local;
            }
        }
        if !self.hub && !scope.is_empty() && self.local_node.as_deref() != Some(&scope) {
            return Err("会话链接与本机不符".into());
        }
        let result = self
            .post_global(
                "/api/sessions/resolve",
                json!({"exact":exact,"record":record,"links":[{"sid":sid,"node":scope}]}),
            )
            .await?;
        if (exact || record.is_some())
            && result["exact_supported"] != true
            && result["results"][0]["status"] == "found"
            && (record.is_some() || result["results"][0]["session"]["uid"] != reference)
        {
            return Err("目标服务尚不支持精确记录，请使用原始记录或升级后重试".into());
        }
        let session = &result["results"][0]["session"];
        if let (Some(uid), Some(address)) =
            (session["uid"].as_str(), super::public::reference(session))
        {
            self.addresses.borrow_mut().insert(uid.into(), address);
        }
        result["results"]
            .get(0)
            .cloned()
            .ok_or_else(|| "服务未返回会话解析结果".into())
    }
    pub async fn resolve(&self, reference: &str) -> Result<String> {
        if reference.is_empty() {
            return Err("需要会话 SID".into());
        }
        if reference.starts_with("tmux:") {
            // A launch reference names an exact PTY, even before a native
            // catalog row exists. Keep node ownership when routing through a Hub.
            if let Ok((owner, local)) = namespace::split(reference, true) {
                if self.node.as_ref().is_some_and(|node| node != &owner)
                    || (!self.hub && self.local_node.as_ref() != Some(&owner))
                {
                    return Err("终端启动回执与所选节点不一致".into());
                }
                return Ok(if self.hub { reference.into() } else { local });
            }
            if !self.hub {
                return Ok(reference.into());
            }
            let owner = self
                .node
                .as_deref()
                .ok_or("Hub 需要完整 launch_ref 或 --node")?;
            return Ok(namespace::qualify(owner, reference, true)?);
        }
        let row = self.lookup(reference).await?;
        if row["status"] == "missing"
            && row["successor_sid"].is_null()
            && self.record.is_none()
            && reference.contains(':')
        {
            // Pending SDK and terminal receipts can precede the first catalog row.
            if namespace::split(reference, true).is_ok() || !self.hub {
                return Ok(reference.to_owned());
            }
            if let Some(node) = &self.node {
                return Ok(namespace::qualify(node, reference, true)?);
            }
        }
        if row["status"] != "found" {
            return Err(format!("无法唯一解析 {reference}: {}", row["status"]).into());
        }
        if row["session"]["copied"] == true && !self.can_follow_copy {
            return Err("原会话已不可用。操作副本需要显式选择其 SID 和节点".into());
        }
        if row["session"]["agent"].is_string() {
            return Err("子代理需要使用主会话 SID 和 --agent ID".into());
        }
        let uid = row["session"]["uid"]
            .as_str()
            .ok_or("解析结果缺少会话记录")?;
        if let (Some(node), Ok((owner, _))) = (&self.node, namespace::split(uid, true))
            && node != &owner
        {
            return Err("解析后的会话已转移到另一节点，请显式选中该节点".into());
        }
        Ok(uid.to_owned())
    }
    async fn success(response: Response) -> Result<Response> {
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let data = response.json::<Value>().await.unwrap_or(Value::Null);
        let msg = data["error"]
            .as_str()
            .or_else(|| data["message"].as_str())
            .unwrap_or("");
        Err(Box::new(HttpError {
            status,
            code: data["code"].as_str().unwrap_or("").to_owned(),
            message: msg.to_owned(),
        }))
    }
    pub async fn get_global(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        if path == "/api/nodes"
            && query.is_empty()
            && let Some(cached) = self.nodes_cache.borrow_mut().take()
        {
            return Ok(cached);
        }
        let mut req = self.http.get(self.url(path)?).query(query);
        if let Some(timeout) = short_read_timeout(path) {
            req = req.timeout(timeout);
        }
        let response = req.send().await?;
        Ok(Self::success(response).await?.json().await?)
    }
    pub async fn post_global(&self, path: &str, body: Value) -> Result<Value> {
        self.write(Method::POST, path, body).await
    }
    async fn write(&self, method: Method, path: &str, mut body: Value) -> Result<Value> {
        if matches!(
            path,
            "/api/session/conversation/send"
                | "/api/session/conversation/check"
                | "/api/session/conversation/restart"
                | "/api/term/send"
                | "/api/term/create"
        ) {
            body["_build"] = json!(self.build);
        }
        let response = self
            .http
            .request(method, self.url(path)?)
            .json(&body)
            .send()
            .await?;
        Ok(Self::success(response).await?.json().await?)
    }
    fn read_url(&self, path: &str, query: &[(&str, &str)]) -> Result<Url> {
        let mut url = self.url(path)?;
        if let Some(node) = &self.node {
            if matches!(
                path,
                "/api/sessions" | "/api/search" | "/api/term/list" | "/api/live" | "/api/trash"
            ) {
                if query.iter().any(|&(k, v)| k == "identity" && v == "sid") {
                    url.query_pairs_mut().append_pair("nodes", node);
                } else {
                    url = self.url(&format!("/api/nodes/{node}{path}"))?;
                }
            } else if !query.iter().any(|(k, _)| *k == "node") {
                url.query_pairs_mut().append_pair("node", node);
            }
        }
        url.query_pairs_mut().extend_pairs(query.iter().copied());
        Ok(url)
    }
    pub async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        let mut req = self.http.get(self.read_url(path, query)?);
        if let Some(timeout) = short_read_timeout(path) {
            req = req.timeout(timeout);
        }
        let response = req.send().await?;
        Ok(Self::success(response).await?.json().await?)
    }
    pub async fn post(&self, path: &str, mut body: Value) -> Result<Value> {
        if let Some(node) = &self.node {
            body["_node"] = json!(node);
        }
        self.post_global(path, body).await
    }
    pub async fn stream(&self, path: &str, query: &[(&str, &str)]) -> Result<Events> {
        let response = self
            .http
            .get(self.read_url(path, query)?)
            .header(header::ACCEPT, "text/event-stream")
            .send()
            .await?;
        Ok(Events::new(Self::success(response).await?))
    }
    pub async fn snapshot(&self, uid: &str) -> Result<Value> {
        let path = format!("/api/{}/events", sdk(uid));
        let mut stream = self
            .stream(&path, &[("uid", uid), ("observe", "1")])
            .await?;
        while let Some(packet) = stream.next().await? {
            if packet["type"] == "snapshot" {
                return Ok(packet["raw"].clone());
            }
        }
        Err("事件流结束，未收到 SDK 快照".into())
    }
    pub fn target_for_create(&self) -> Result<()> {
        if self.hub && self.node.is_none() {
            return Err("通过 Hub 在新机器上创建会话需要 --node".into());
        }
        Ok(())
    }
}

fn short_read_timeout(path: &str) -> Option<Duration> {
    matches!(
        path,
        "/api/meta"
            | "/api/nodes"
            | "/api/live"
            | "/api/term/list"
            | "/api/session/info"
            | "/api/session/runtime"
            | "/api/session/submission"
            | "/api/session/conversation"
            | "/api/session/resources"
            | "/api/session/transfers"
            | "/api/exec/status"
            | "/api/codex-sdk/recorded-usage"
    )
    .then_some(Duration::from_secs(30))
}

pub(super) fn sdk(uid: &str) -> &'static str {
    if uid.split(':').next() == Some("codex") {
        "codex-sdk"
    } else {
        "native-sdk"
    }
}
