//! Account quota snapshots and optional periodic activation of idle quota windows.
use crate::lifecycle::{
    launcher::{CliProfile, Config},
    model::Source,
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::Mutex,
};

mod auto_start;
mod droid;

pub struct Quotas {
    directory: Option<PathBuf>,
    profiles: Vec<CliProfile>,
    node: String,
    /// Kiro account HOME derived from the configured scope root, as for SDK sessions.
    kiro_home: Option<PathBuf>,
    refresh: [Mutex<Option<Instant>>; 4],
}
const COLLECTED: [&str; 4] = ["codex", "agy", "kiro", "droid"];
fn now() -> String {
    chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).to_rfc3339()
}
fn empty(source: &str) -> Value {
    json!({"source":source,"captured_at":null,"buckets":[],"error":null})
}
fn bucket(id: &str, group: &str, window: Value, remaining: Option<f64>, reset: Value) -> Value {
    json!({"id":id,"group":group,"window":window,"remaining_percent":remaining,"resets_at":reset})
}
fn epoch(value: &Value) -> Value {
    value
        .as_i64()
        .and_then(|v| chrono::DateTime::from_timestamp(v, 0))
        .map(|v| json!(v.to_rfc3339()))
        .unwrap_or(Value::Null)
}
fn snapshot(source: &str, buckets: Vec<Value>) -> Value {
    json!({"source":source,"captured_at":now(),"buckets":buckets,"error":null})
}
async fn read_snapshot(path: &Path, source: &str) -> Option<Value> {
    let bytes = tokio::fs::read(path).await.ok()?;
    let mut value: Value = serde_json::from_slice(&bytes).ok()?;
    if source == "codex"
        && let Some(snapshot) = value.as_object_mut()
    {
        // Existing installations may still have the withdrawn date in their cache.
        snapshot.remove("subscription");
    }
    Some(value)
}
pub fn save(path: &Path, value: &Value) -> std::io::Result<()> {
    crate::sdk_common::save_atomic_unique(path, value)
}
pub(crate) async fn save_async(path: PathBuf, value: Value) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || save(&path, &value))
        .await
        .map_err(std::io::Error::other)?
}
impl Quotas {
    pub fn new(
        state: Option<&Path>,
        config: Option<&Config>,
        kiro_root: Option<&Path>,
        node: &str,
    ) -> Self {
        Self {
            directory: state.map(|p| p.join("quotas")),
            profiles: config.map(|c| c.profiles.clone()).unwrap_or_default(),
            node: node.to_owned(),
            kiro_home: kiro_root
                .and_then(crate::sessions::kiro::account_home)
                .map(Path::to_path_buf),
            refresh: std::array::from_fn(|_| Mutex::new(None)),
        }
    }
    pub async fn read(&self) -> Value {
        let dir = self.directory.as_deref();
        let read_opt = |source: &'static str| async move {
            match dir {
                Some(dir) => read_snapshot(&dir.join(format!("{source}.json")), source).await,
                None => None,
            }
        };
        let claude_check = async move {
            match dir {
                Some(directory) => {
                    tokio::fs::try_exists(directory.parent().unwrap().join("quota-statusline.json"))
                        .await
                        .unwrap_or(false)
                }
                None => false,
            }
        };
        let (claude_configured, codex, claude, agy, kiro, droid) = tokio::join!(
            claude_check,
            read_opt("codex"),
            read_opt("claude"),
            read_opt("agy"),
            read_opt("kiro"),
            read_opt("droid"),
        );
        let mut agents = Vec::with_capacity(5);
        for (source, saved) in [
            ("codex", codex),
            ("claude", claude),
            ("agy", agy),
            ("kiro", kiro),
            ("droid", droid),
        ] {
            let mut value = saved.unwrap_or_else(|| empty(source));
            value["configured"] = json!(
                self.directory.is_some()
                    && ((source == "claude" && claude_configured)
                        || (source != "claude"
                            && self.profiles.iter().any(|p| p.source.as_str() == source)))
            );
            agents.push(value);
        }
        json!({"agents":agents})
    }
    /// Publish an account read from the already connected SDK into the same
    /// snapshot used by external sessions and the quota page.
    pub async fn record_codex(&self, raw: &Value, captured_at: &str) -> Option<Value> {
        let dir = self.directory.as_ref()?;
        let mut value = codex_snapshot(raw).ok()?;
        value["captured_at"] = json!(captured_at);
        let mut completed = self.refresh[0].lock().await;
        let path = dir.join("codex.json");
        let previous = read_snapshot(&path, "codex").await;
        // A failed collector retains its old capture time. It must not discard
        // a successful SDK read merely because the failed attempt ended later.
        if let Some(previous) = previous
            && let Some(saved) = previous["captured_at"].as_str()
            && let (Ok(saved), Ok(incoming)) = (
                chrono::DateTime::parse_from_rfc3339(saved),
                chrono::DateTime::parse_from_rfc3339(captured_at),
            )
            && saved > incoming
        {
            return Some(previous);
        }
        if save_async(path, value.clone()).await.is_ok() {
            *completed = Some(Instant::now());
        }
        Some(value)
    }
    pub async fn collect(&self) -> Value {
        self.collect_selected(None, false, &Value::Null).await
    }
    pub async fn collect_source(&self, source: &str) -> Value {
        self.collect_selected(Some(source), false, &Value::Null)
            .await
    }
    pub async fn collect_cached(&self, source: Option<&str>) -> Value {
        self.collect_selected(source, true, &Value::Null).await
    }
    pub async fn collect_periodic(&self) {
        let settings = match &self.directory {
            Some(dir) => read_snapshot(&dir.join("auto-start.json"), "").await,
            None => None,
        };
        let settings = settings.filter(|value| value["node"] == self.node);
        self.collect_selected(None, true, &settings.unwrap_or(Value::Null))
            .await;
    }
    async fn collect_selected(
        &self,
        selected: Option<&str>,
        cached: bool,
        auto_start: &Value,
    ) -> Value {
        let requested_at = Instant::now();
        let Some(dir) = &self.directory else {
            return self.read().await;
        };
        let collect = async |source: &str| {
            if selected.is_some_and(|selected| selected != source) {
                return None;
            }
            let profile = self.profiles.iter().find(|p| p.source.as_str() == source)?;
            let slot = COLLECTED.iter().position(|name| *name == source)?;
            let mut completed = self.refresh[slot].lock().await;
            let path = dir.join(format!("{source}.json"));
            let previous = read_snapshot(&path, source)
                .await
                .unwrap_or_else(|| empty(source));
            // Share in-flight queries across settings and every SDK session.
            // Automatic reads also reuse recent persisted successes or failures.
            let recent = ["captured_at", "attempted_at"].into_iter().any(|key| {
                previous[key]
                    .as_str()
                    .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
                    .map(|time| {
                        chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now())
                            .signed_duration_since(time)
                            .num_seconds()
                    })
                    .is_some_and(|age| (0..60).contains(&age))
            });
            if completed.is_some_and(|time| time >= requested_at)
                || (cached
                    && (recent
                        || completed.is_some_and(|time| time.elapsed() < Duration::from_secs(60))))
            {
                return None;
            }
            let missing_cli = source != "droid"
                && matches!(tokio::fs::metadata(&profile.executable).await,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound);
            let result = tokio::time::timeout(Duration::from_secs(25), async {
                if missing_cli {
                    Err(())
                } else {
                    query(profile, self.kiro_home.as_deref()).await
                }
            })
            .await;
            let mut value = match result {
                Ok(Ok(value)) => value,
                _ => {
                    let mut previous = previous.clone();
                    previous["error_code"] = json!(if missing_cli {
                        "cli_missing"
                    } else if result.is_err() {
                        "timeout"
                    } else {
                        "query_failed"
                    });
                    previous["error"] = json!(if missing_cli {
                        "配置的 CLI 文件不存在，请修正启动器路径或恢复安装"
                    } else if result.is_err() {
                        "查询超时，保留上次快照"
                    } else {
                        "额度查询失败，请检查账户连接及 CLI 返回结果"
                    });
                    previous["attempted_at"] = json!(now());
                    previous
                }
            };
            if save_async(path.clone(), value.clone()).await.is_err() {
                value["error"] = json!("快照保存失败，本次结果仅在当前页面有效");
            }
            *completed = Some(Instant::now());
            drop(completed);
            if let Some(account) = auto_start[source]
                .as_str()
                .filter(|value| !value.is_empty())
                && value["error"].is_null()
                && auto_start::run(profile, dir, account, &previous, &value).await
            {
                // Re-read the account after sending. A failed verification
                // leaves the original successful snapshot available.
                let mut completed = self.refresh[slot].lock().await;
                if let Ok(Ok(fresh)) = tokio::time::timeout(
                    Duration::from_secs(25),
                    query(profile, self.kiro_home.as_deref()),
                )
                .await
                    && save_async(path.clone(), fresh.clone()).await.is_ok()
                {
                    value = fresh;
                    *completed = Some(Instant::now());
                    if auto_start::observe_activation(dir, profile.source, &[&value])
                        .await
                        .is_err()
                    {
                        eprintln!("quota auto-start: {source} cannot save activation");
                    }
                }
            }
            value["configured"] = json!(true);
            Some(value)
        };
        let (codex, agy, kiro, droid) = tokio::join!(
            collect("codex"),
            collect("agy"),
            collect("kiro"),
            collect("droid")
        );
        let mut data = self.read().await;
        for value in [codex, agy, kiro, droid].into_iter().flatten() {
            if let Some(row) = data["agents"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|row| row["source"] == value["source"])
            {
                *row = value;
            }
        }
        data
    }
}
fn background_cli(profile: &CliProfile) -> Command {
    let mut command = Command::new(&profile.executable);
    crate::lifecycle::launcher::background_command(command.as_std_mut());
    command
        .envs(&profile.env)
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for key in profile
        .env_remove
        .iter()
        .map(String::as_str)
        .chain(crate::lifecycle::launcher::DENIED_ENV)
    {
        command.env_remove(key);
    }
    command
}
async fn query(profile: &CliProfile, kiro_home: Option<&Path>) -> Result<Value, ()> {
    if profile.source == Source::Droid {
        return droid::query(profile).await;
    }
    let mut command = background_cli(profile);
    command.args(&profile.args);
    if profile.source == Source::Kiro {
        return kiro_query(command, profile, kiro_home).await;
    }
    if profile.source == Source::Agy {
        if profile
            .args
            .iter()
            .any(|arg| arg.starts_with("--disable-slash-commands"))
        {
            return Err(());
        }
        // The Agy updater can open a separate Windows Terminal even for a hidden /usage query.
        #[cfg(windows)]
        command.env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
        let output = command
            .args(["-p", "/usage", "--output-format", "json"])
            .output()
            .await
            .map_err(|_| ())?;
        if !output.status.success() {
            return Err(());
        }
        let value: Value = serde_json::from_slice(&output.stdout).map_err(|_| ())?;
        if value["num_turns"] != 0
            || value["status"] != "SUCCESS"
            || value["command"]["name"] != "usage"
        {
            return Err(());
        }
        let groups = value["command"]["data"]["groups"].as_array().ok_or(())?;
        let mut buckets = Vec::new();
        for group in groups {
            for b in group["buckets"].as_array().ok_or(())? {
                buckets.push(bucket(
                    b["id"].as_str().unwrap_or(""),
                    group["name"].as_str().unwrap_or(""),
                    b["window"].clone(),
                    b["remaining_fraction"].as_f64().map(|v| v * 100.),
                    b["reset_time"].clone(),
                ));
            }
        }
        return Ok(snapshot("agy", buckets));
    }
    let mut child = command
        .args(["app-server", "--stdio"])
        .spawn()
        .map_err(|_| ())?;
    let mut input = child.stdin.take().ok_or(())?;
    let mut lines = BufReader::new(child.stdout.take().ok_or(())?).lines();
    input.write_all(b"{\"id\":1,\"method\":\"initialize\",\"params\":{\"clientInfo\":{\"name\":\"sessiondock-quota\",\"version\":\"1\"}}}\n").await.map_err(|_|())?;
    let result=async {
        loop {
            let line=lines.next_line().await.map_err(|_|())?.ok_or(())?;
            let value:Value=serde_json::from_str(&line).map_err(|_|())?;
            if value["id"]==1 {
                if value.get("error").is_some() {return Err(())}
                input.write_all(b"{\"method\":\"initialized\"}\n{\"id\":2,\"method\":\"account/rateLimits/read\"}\n").await.map_err(|_|())?;
            }
            if value["id"]==2 {
                if value.get("error").is_some() {return Err(())}
                let result=&value["result"];
                return codex_snapshot(result);
            }
        }
    }.await;
    let _ = child.kill().await;
    let _ = child.wait().await;
    result
}
fn codex_snapshot(result: &Value) -> Result<Value, ()> {
    let limits: Vec<(&str, &Value)> = match result["rateLimitsByLimitId"].as_object() {
        Some(map) if !map.is_empty() => map.iter().map(|(k, v)| (k.as_str(), v)).collect(),
        _ => vec![("codex", &result["rateLimits"])],
    };
    let mut buckets = Vec::new();
    let mut credit_rows = Vec::new();
    for (id, limit) in limits {
        if limit["credits"].is_object() {
            let c = &limit["credits"];
            let remaining = if c["unlimited"] == true {
                json!("不限量")
            } else {
                c["balance"].clone()
            };
            credit_rows.push(json!({"id":format!("{id}:credits"),"group":format!("{} credits",limit["limitName"].as_str().unwrap_or(id)),"remaining_text":remaining}));
        }
        for window in ["primary", "secondary"] {
            let b = &limit[window];
            if !b.is_object() {
                continue;
            }
            buckets.push(bucket(
                &format!("{id}:{window}"),
                limit["limitName"].as_str().unwrap_or(id),
                b["windowDurationMins"].clone(),
                b["usedPercent"].as_f64().map(|v| 100. - v),
                epoch(&b["resetsAt"]),
            ));
        }
    }
    let resets = &result["rateLimitResetCredits"];
    if buckets.is_empty() && credit_rows.is_empty() && !resets.is_object() {
        return Err(());
    }
    if credit_rows.is_empty() {
        credit_rows.push(json!({"id":"credits","group":"Credits","remaining_text":null}));
    }
    buckets.extend(credit_rows);
    // The authoritative count can exceed the number of detail rows.
    let expiry = resets["credits"].as_array().and_then(|rows| {
        rows.iter()
            .filter(|c| c["status"] == "available")
            .filter_map(|c| c["expiresAt"].as_i64())
            .min()
    });
    buckets.push(json!({"id":"reset-credits","group":"重置卡","remaining_text":resets["availableCount"].as_i64().map(|n|format!("{n} 张")),"expires_at":epoch(&json!(expiry))}));
    Ok(snapshot("codex", buckets))
}
/// Kiro account usage through the CLI's own ACP `_kiro/account/getUsage` handler.
/// It is not listed in `extensionMethods`; an unsupported CLI fails like any query.
async fn kiro_query(
    mut command: Command,
    profile: &CliProfile,
    home: Option<&Path>,
) -> Result<Value, ()> {
    crate::lifecycle::launcher::suppress_kiro_probe_updates(command.as_std_mut());
    if !profile.env.contains_key("HOME")
        && let Some(home) = home
    {
        command.env("HOME", home);
    }
    let mut child = command
        .args(["acp", "--agent-engine=v3", "--auth-method=cli"])
        .spawn()
        .map_err(|_| ())?;
    let mut input = child.stdin.take().ok_or(())?;
    let mut lines = BufReader::new(child.stdout.take().ok_or(())?).lines();
    input.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":1,\"clientInfo\":{\"name\":\"sessiondock-quota\",\"version\":\"1\"},\"clientCapabilities\":{}}}\n").await.map_err(|_| ())?;
    let result = async {
        loop {
            let line = lines.next_line().await.map_err(|_| ())?.ok_or(())?;
            // Notifications and log lines do not answer either request.
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value.get("method").is_some() {
                continue;
            }
            if value["id"] == 1 {
                if value.get("error").is_some() {
                    return Err(());
                }
                input.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"_kiro/account/getUsage\",\"params\":{}}\n").await.map_err(|_| ())?;
            }
            if value["id"] == 2 {
                return kiro_snapshot(&value).ok_or(());
            }
        }
    }
    .await;
    drop(input);
    let _ = child.kill().await;
    let _ = child.wait().await;
    result
}
fn kiro_snapshot(response: &Value) -> Option<Value> {
    let result = &response["result"];
    if response.get("error").is_some() || result["success"] != true {
        return None;
    }
    let data = &result["data"];
    // The native reply carries only the UTC reset date of the billing cycle.
    let reset = data["billingCycleReset"]
        .as_str()
        .and_then(|day| chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d").ok())
        .and_then(|day| day.and_hms_opt(0, 0, 0))
        .map(|time| json!(time.and_utc().to_rfc3339()))
        .unwrap_or(Value::Null);
    let plan = data["planName"].as_str().unwrap_or("Kiro");
    let mut buckets = Vec::new();
    for row in data["usageBreakdowns"].as_array()? {
        let (Some(used), Some(limit)) = (row["used"].as_f64(), row["limit"].as_f64()) else {
            continue;
        };
        let limited = row["hasLimit"] != false && limit > 0.;
        // Native `percentage` is floored to an integer; keep the exact ratio.
        let remaining = limited.then(|| (100. - used * 100. / limit).clamp(0., 100.));
        let kind = row["resourceType"].as_str().unwrap_or("usage");
        let mut value = bucket(
            &format!("kiro:{}", kind.to_ascii_lowercase()),
            plan,
            json!("monthly"),
            remaining,
            reset.clone(),
        );
        value["used"] = json!(used);
        value["limit"] = json!(limit);
        if let Some(unit) = row["displayName"].as_str() {
            value["unit"] = json!(unit);
        }
        if !limited {
            value["remaining_text"] = json!("不限量");
        }
        buckets.push(value);
    }
    if let Some(credits) = kiro_credits(data) {
        buckets.push(credits);
    }
    Some(snapshot("kiro", buckets))
}

fn kiro_credits(data: &Value) -> Option<Value> {
    let mut parts = Vec::new();
    let mut overages = Vec::new();
    let today = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).date_naive();
    for row in data["usageBreakdowns"].as_array()? {
        if !row["resourceType"]
            .as_str()
            .is_some_and(|kind| kind.eq_ignore_ascii_case("credit"))
        {
            continue;
        }
        if let (Some(used), Some(limit)) = (row["used"].as_f64(), row["limit"].as_f64()) {
            parts.push(json!({"kind":"plan", "name":data["planName"], "used":used,
                "limit":limit, "remaining":(limit-used).max(0.), "unlimited":row["hasLimit"] == false}));
        }
        overages.push(
            json!({"used":row["currentOverages"], "rate":row["overageRate"],
            "charges":row["overageCharges"], "currency":row["currency"]}),
        );
    }
    for (field, kind) in [("bonusCredits", "bonus"), ("addOnCredits", "addon")] {
        for row in data[field].as_array().into_iter().flatten() {
            let (Some(used), Some(total)) = (row["used"].as_f64(), row["total"].as_f64()) else {
                continue;
            };
            // The CLI's add-on isActive means the pack currently being consumed;
            // unused queued packs also contribute to the balance. Expiry is only
            // a UTC calendar date, so do not manufacture a precise timestamp.
            let expired = row["expiresAt"].as_str().is_some_and(|date| {
                chrono::NaiveDate::parse_from_str(date, "%b %d, %Y").is_ok_and(|day| day < today)
            });
            parts.push(
                json!({"kind":kind, "name":row["name"], "used":used, "limit":total,
                "remaining":(total-used).max(0.), "expired":expired,
                "days_until_expiry":row["daysUntilExpiry"], "expires_on":row["expiresAt"],
                "is_active":row["isActive"]}),
            );
        }
    }
    if parts.is_empty() {
        return None;
    }
    let unlimited = parts.iter().any(|part| part["unlimited"] == true);
    let remaining: f64 = parts
        .iter()
        .filter(|part| part["expired"] != true)
        .filter_map(|part| part["remaining"].as_f64())
        .sum();
    Some(
        json!({"id":"kiro:credits", "group":"Kiro credits", "unit":"Credits",
        "remaining_text":if unlimited {json!("不限量")} else {json!(remaining)},
        "credit_sources":parts, "overages_enabled":data["overagesEnabled"], "overages":overages}),
    )
}
pub fn claude_snapshot(value: &Value) -> Option<Value> {
    let limits = value.get("rate_limits")?.as_object()?;
    let mut buckets = Vec::new();
    for window in ["five_hour", "seven_day", "spend_limit"] {
        if let Some(b) = limits.get(window).filter(|b| b.is_object()) {
            buckets.push(bucket(
                window,
                "Claude Code",
                json!(window),
                b["used_percentage"].as_f64().map(|v| 100. - v),
                epoch(&b["resets_at"]),
            ));
        }
    }
    if buckets.is_empty() {
        None
    } else {
        Some(snapshot("claude", buckets))
    }
}
