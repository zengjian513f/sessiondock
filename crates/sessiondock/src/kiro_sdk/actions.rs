use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::transport::Session;
use super::{Bridge, CachedModels};

pub(super) fn build_prompt_blocks(
    text: &str,
    attachments: &[Value],
    quotes: &[Value],
) -> (Vec<Value>, String) {
    let mut blocks = Vec::new();
    let mut display_parts = Vec::new();

    for q in quotes {
        let qtext = q["text"]
            .as_str()
            .or_else(|| q["content"].as_str())
            .unwrap_or("")
            .trim();
        let path = q["path"].as_str().unwrap_or("");
        if !qtext.is_empty() {
            let formatted = if !path.is_empty() {
                format!("> [{path}]\n> {}", qtext.replace('\n', "\n> "))
            } else {
                format!("> {}", qtext.replace('\n', "\n> "))
            };
            blocks.push(json!({
                "type": "text",
                "text": formatted,
            }));
            display_parts.push(formatted);
        }
    }

    for att in attachments {
        let kind = att["kind"]
            .as_str()
            .or_else(|| att["type"].as_str())
            .unwrap_or("");
        let mime = att["mime"]
            .as_str()
            .or_else(|| att["mimeType"].as_str())
            .or_else(|| att["media_type"].as_str())
            .unwrap_or("image/png");
        let data_url = att["data_url"]
            .as_str()
            .or_else(|| att["data"].as_str())
            .unwrap_or("");
        if kind == "image" || mime.starts_with("image/") || data_url.starts_with("data:image/") {
            let b64 = if let Some((_, b)) = data_url.split_once(";base64,") {
                b
            } else {
                data_url
            };
            if !b64.is_empty() {
                blocks.push(json!({
                    "type": "image",
                    "mimeType": mime,
                    "data": b64,
                }));
            }
        } else if let Some(path) = att["path"].as_str() {
            blocks.push(json!({
                "type": "resource_link",
                "uri": format!("file://{path}"),
                "name": path,
            }));
        }
    }

    if !text.is_empty() || blocks.is_empty() {
        blocks.push(json!({
            "type": "text",
            "text": text,
        }));
    }
    if !text.is_empty() {
        display_parts.push(text.to_string());
    }
    let display_text = if display_parts.is_empty() {
        text.to_string()
    } else {
        display_parts.join("\n\n")
    };
    (blocks, display_text)
}

pub(super) fn extract_models_from_config_options(
    config_options: &[Value],
    v2_models: &Value,
) -> (Vec<Value>, Option<String>, Option<String>) {
    let mut models_out = Vec::new();
    let mut current_model = None;
    let mut current_effort = None;
    let mut efforts_list: Vec<String> = Vec::new();
    let mut default_effort: Option<String> = None;

    for opt in config_options {
        let id = opt["id"]
            .as_str()
            .or_else(|| opt["configId"].as_str())
            .unwrap_or("");
        let cat = opt["category"].as_str().unwrap_or("");
        if id.eq_ignore_ascii_case("effortLevel")
            || id.eq_ignore_ascii_case("effort")
            || id.eq_ignore_ascii_case("reasoningEffort")
            || cat.eq_ignore_ascii_case("thought_level")
            || cat.eq_ignore_ascii_case("effort")
        {
            if let Some(cur) = opt["currentValue"]
                .as_str()
                .or_else(|| opt["value"].as_str())
                .filter(|s| !s.trim().is_empty())
            {
                current_effort = Some(cur.to_string());
                default_effort = Some(cur.to_string());
            }
            if let Some(arr) = opt["options"].as_array() {
                for item in arr {
                    if let Some(val) = item["value"]
                        .as_str()
                        .or_else(|| item["id"].as_str())
                        .or_else(|| item.as_str())
                        .filter(|s| !s.trim().is_empty())
                        && !efforts_list.contains(&val.to_string())
                    {
                        efforts_list.push(val.to_string());
                    }
                }
            }
        }
    }

    for opt in config_options {
        let id = opt["id"]
            .as_str()
            .or_else(|| opt["configId"].as_str())
            .unwrap_or("");
        let cat = opt["category"].as_str().unwrap_or("");
        if id.eq_ignore_ascii_case("model")
            || id.eq_ignore_ascii_case("modelId")
            || cat.eq_ignore_ascii_case("model")
        {
            if let Some(cur) = opt["currentValue"]
                .as_str()
                .or_else(|| opt["value"].as_str())
                .filter(|s| !s.trim().is_empty())
            {
                current_model = Some(cur.to_string());
            }
            if let Some(arr) = opt["options"].as_array() {
                for item in arr {
                    let Some(mid) = item["value"]
                        .as_str()
                        .or_else(|| item["id"].as_str())
                        .or_else(|| item["modelId"].as_str())
                        .or_else(|| item.as_str())
                        .filter(|s| !s.trim().is_empty())
                    else {
                        continue;
                    };
                    let name = item["name"]
                        .as_str()
                        .or_else(|| item["label"].as_str())
                        .unwrap_or(mid);
                    // Kiro advertises a model's effort levels only inside its
                    // per-model `_meta.kiro.effortLevels`; `efforts`/
                    // `supportedReasoningEfforts` are absent. Fall back to that
                    // schema before the config-wide effort list.
                    let mut item_efforts: Vec<String> =
                        crate::lifecycle::models::kiro_model_levels(item)
                            .map(|ea| {
                                ea.iter()
                                    .filter_map(crate::lifecycle::models::kiro_level_id)
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_else(|| efforts_list.clone());
                    let has_effort = item["_meta"]["kiro"]["hasEffort"].as_bool();
                    if has_effort == Some(false) {
                        item_efforts.clear();
                    }
                    // A model may carry its own default effort (Kiro's
                    // `_meta.kiro.defaultEffortLevel`); prefer it over the
                    // config-wide effort currentValue for this row.
                    let item_default_effort = item["_meta"]["kiro"]["defaultEffortLevel"]
                        .as_str()
                        .map(str::to_string)
                        .filter(|d| item_efforts.contains(d))
                        .or_else(|| default_effort.clone());
                    let mut row = json!({
                        "hasEffort": has_effort,
                        "id": mid,
                        "name": name,
                        "displayName": name,
                        "efforts": item_efforts,
                        "supportedReasoningEfforts": item_efforts,
                    });
                    if let Some(desc) = item["description"].as_str() {
                        row["description"] = json!(desc);
                    }
                    if let Some(de) = item_default_effort
                        .as_ref()
                        .filter(|_| !item_efforts.is_empty())
                    {
                        row["default_effort"] = json!(de);
                        row["defaultReasoningEffort"] = json!(de);
                    }
                    models_out.push(row);
                }
            }
        }
    }

    if models_out.is_empty() {
        if current_model.is_none() {
            current_model = v2_models["currentModelId"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string);
        }
        if let Some(avail) = v2_models["availableModels"]
            .as_array()
            .or_else(|| v2_models.as_array())
        {
            for m in avail {
                let Some(mid) = m["modelId"]
                    .as_str()
                    .or_else(|| m["id"].as_str())
                    .or_else(|| m["value"].as_str())
                    .filter(|s| !s.trim().is_empty())
                else {
                    continue;
                };
                let name = m["name"]
                    .as_str()
                    .or_else(|| m["displayName"].as_str())
                    .unwrap_or(mid);
                let item_efforts = if m["_meta"]["kiro"]["hasEffort"] == false {
                    Vec::new()
                } else {
                    efforts_list.clone()
                };
                models_out.push(json!({
                    "id": mid,
                    "name": name,
                    "displayName": name,
                    "efforts": item_efforts,
                    "supportedReasoningEfforts": item_efforts,
                }));
            }
        }
    }

    (models_out, current_model, current_effort)
}

fn ensure_model_in_list(list: &mut Vec<Value>, model_id: Option<&str>) {
    let Some(mid) = model_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    let exists = list
        .iter()
        .any(|item| item["id"].as_str() == Some(mid) || item["name"].as_str() == Some(mid));
    if !exists {
        let efforts: Vec<Value> = Vec::new();
        list.insert(
            0,
            json!({
                "id": mid,
                "name": mid,
                "displayName": mid,
                "efforts": efforts,
                "supportedReasoningEfforts": efforts,
            }),
        );
    }
}

impl Bridge {
    pub(super) async fn check_conflict(
        &self,
        sid: &str,
        own_pid: Option<u32>,
    ) -> Result<(), String> {
        if sid.is_empty() {
            return Ok(());
        }
        let proc_root = self.proc_root.clone();
        let sid = sid.to_owned();
        let profile_home = if cfg!(windows) {
            self.profile
                .env
                .get("HOME")
                .or_else(|| self.profile.env.get("USERPROFILE"))
                .cloned()
        } else {
            None
        };
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            if cfg!(not(target_os = "linux")) || proc_root.join("sdk-writers.json").is_file() {
                // Windows file ownership queries need concrete log paths. Resolve
                // only this launcher's native HOME; never treat a directory listing
                // or an unopened log as live ACP ownership.
                let mut files = Vec::new();
                if cfg!(windows) {
                    let home = profile_home
                        .or_else(|| std::env::var("HOME").ok())
                        .or_else(|| std::env::var("USERPROFILE").ok());
                    let mut pending: Vec<_> = home
                        .into_iter()
                        .map(|home| std::path::PathBuf::from(home).join(".kiro/logs"))
                        .collect();
                    while let Some(directory) = pending.pop() {
                        let entries = match std::fs::read_dir(directory) {
                            Ok(entries) => entries,
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                            Err(error) => {
                                return Err(format!(
                                    "kiro_sdk: log ownership observation: {error}"
                                ));
                            }
                        };
                        for entry in entries {
                            let entry = entry.map_err(|error| error.to_string())?;
                            let kind = entry.file_type().map_err(|error| error.to_string())?;
                            if kind.is_dir() {
                                pending.push(entry.path());
                            } else if kind.is_file() && entry.file_name() == "kiro.log" {
                                files.push(entry.path());
                            }
                        }
                    }
                }
                let snapshot = crate::sdk_common::writers::snapshot(&proc_root, &files)?;
                let owned = own_pid.into_iter().collect();
                for process in &snapshot.processes {
                    if snapshot.owns(process.pid, &owned) {
                        continue;
                    }
                    if !(process.is_cli("kiro")
                        || process.is_cli("kiro-cli")
                        || process.is_cli("kiro-cli-chat")
                        || crate::runtime::procscan::is_kiro_acp_cmd(&process.args.join(" ")))
                    {
                        continue;
                    }
                    let explicit = process
                        .option(&["--resume-id"])
                        .is_some_and(|value| value.eq_ignore_ascii_case(&sid));
                    if explicit || process.kiro_sessions().contains(&sid.to_ascii_lowercase()) {
                        return Err("kiro_sdk_session_busy: 该 Kiro 会话由独立 CLI/ACP 程序运行；请先在原程序结束会话。".into());
                    }
                }
                return Ok(());
            }
            // Only an explicit CLI resume identity is evidence of external ownership.
            // Kiro's private lock files and storage layout are not an integration API.
            let tree = Arc::new(crate::runtime::procscan::ProcTree::open(proc_root));
            let roots = crate::runtime::procscan::SessionRoots::default();
            let scan = crate::runtime::procscan::scan(tree.clone(), None, &roots);
            let is_ours = |pid: i64| -> bool {
                let Some(own) = own_pid else {
                    return false;
                };
                let mut current = pid.unsigned_abs() as u32;
                let mut seen = std::collections::BTreeSet::new();
                while current != 0 && seen.insert(current) {
                    if current == own {
                        return true;
                    }
                    let Some(parent) = scan.tree.parent(current) else {
                        break;
                    };
                    let started = scan.tree.started_at(current).unwrap_or(0.0);
                    if let Some(parent_started) = scan.tree.started_at(parent.ppid)
                        && started > 0.0
                        && parent_started > started
                    {
                        break;
                    }
                    current = parent.ppid;
                }
                false
            };
            let sid_only = sid.to_ascii_lowercase();
            let sid_lower = format!("kiro:{sid_only}");
            if scan
                .kiro_acp
                .get(&sid_only)
                .is_some_and(|pids| pids.iter().any(|pid| !is_ours(i64::from(*pid))))
            {
                return Err("kiro_sdk_session_busy: 该 Kiro 会话由外部 ACP 程序运行；当前仅可查看，请先在原程序结束会话。".into());
            }
            if scan
                .sids
                .get(&sid_lower)
                .is_some_and(|pids| pids.iter().any(|pid| !is_ours(*pid)))
            {
                return Err(
                    "kiro_sdk_session_busy: 该 Kiro 会话正在 CLI 终端中运行，请先停止 CLI 终端再启动 SDK 模式。"
                        .into(),
                );
            }
            Ok(())
        })
        .await
        .map_err(|error| format!("kiro_sdk: process scan failed: {error}"))?
    }

    pub(super) fn setting_params(
        session: &Arc<Session>,
        kind: &str,
        val: &str,
    ) -> Result<Value, String> {
        let sid = session.session_id.lock().unwrap().clone();
        if sid.is_empty() {
            return Err("session_id not initialized".into());
        }
        let (config_id, wire_value) = {
            let state = session.state.lock().unwrap();
            let option = state
                .config_options
                .iter()
                .find(|option| {
                    let id = option["id"]
                        .as_str()
                        .or_else(|| option["configId"].as_str())
                        .unwrap_or("");
                    let category = option["category"].as_str().unwrap_or("");
                    id.eq_ignore_ascii_case(kind)
                        || match kind {
                            "model" => {
                                id.eq_ignore_ascii_case("modelId")
                                    || category.eq_ignore_ascii_case("model")
                            }
                            "mode" => category.eq_ignore_ascii_case("mode"),
                            "permission_mode" | "autopilot" => {
                                ["autopilot", "approval", "permissionMode"]
                                    .iter()
                                    .any(|name| id.eq_ignore_ascii_case(name))
                                    || ["autopilot", "approval"]
                                        .iter()
                                        .any(|name| category.eq_ignore_ascii_case(name))
                            }
                            _ => false,
                        }
                })
                .ok_or_else(|| {
                    format!("kiro_sdk_setting_unavailable: 当前 Kiro 未广告 {kind} 配置")
                })?;
            let id = option["id"]
                .as_str()
                .or_else(|| option["configId"].as_str())
                .ok_or("Kiro 配置缺少 ID")?;
            let wire = if matches!(kind, "permission_mode" | "autopilot") {
                let enabled = matches!(
                    val.to_ascii_lowercase().as_str(),
                    "true"
                        | "1"
                        | "on"
                        | "enabled"
                        | "autopilot"
                        | "auto"
                        | "always"
                        | "bypasspermissions"
                );
                let accepted: &[&str] = if enabled {
                    &["on", "true", "autopilot"]
                } else {
                    &["off", "false", "default"]
                };
                option["options"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|option| option["value"].as_str())
                    .find(|value| accepted.contains(value))
                    .ok_or("kiro_sdk_setting_unavailable: Kiro 未广告对应的自动批准选项")?
                    .to_owned()
            } else {
                val.to_owned()
            };
            (id.to_owned(), wire)
        };
        Ok(json!({"sessionId":sid,"configId":config_id,"value":wire_value}))
    }

    pub(super) async fn apply_setting(
        &self,
        session: &Arc<Session>,
        kind: &str,
        val: &str,
    ) -> Result<(), String> {
        let is_effort = super::effort::is_effort_id(kind)
            || session
                .state
                .lock()
                .unwrap()
                .config_options
                .iter()
                .any(|option| {
                    super::effort::is_effort_option(option)
                        && option["id"].as_str().or(option["configId"].as_str()) == Some(kind)
                });
        let params = if is_effort {
            self.effort_params(session, val, None).await?
        } else {
            Self::setting_params(session, kind, val)?
        };
        let body = session.request("session/set_config_option", params).await?;
        body["configOptions"]
            .as_array()
            .ok_or("kiro_sdk_setting_unconfirmed: Kiro 未返回更新后的配置，设置结果尚未确认")?;
        // The transport already reduced the response in ACP wire order.
        Ok(())
    }

    pub(super) async fn models_action(&self, uid: &str, target: &Value, refresh: bool) -> Value {
        let observed_from_target = target["observed_model"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        // 1. If session is already running in memory, read its live configOptions/models
        let existing_session = if !uid.is_empty() {
            self.sessions.lock().unwrap().get(uid).cloned()
        } else {
            None
        };
        if let Some(session) = existing_session {
            let (mut list, mut cur_model, mut model_observed, mut cur_effort, config_options) = {
                let st = session.state.lock().unwrap();
                let (list, extracted_model, extracted_effort) =
                    extract_models_from_config_options(&st.config_options, &st.models);
                (
                    list,
                    st.model.clone().or(extracted_model),
                    st.model_observed,
                    st.reported_effort()
                        .map(str::to_owned)
                        .or(extracted_effort.filter(|_| st.effort_supported())),
                    st.config_options.clone(),
                )
            };

            if cur_model.is_none() {
                let sid = self.resolve_sid(uid);
                if let Some(metadata) = self.catalog.resolve_sid(&sid).map(|entry| entry.metadata) {
                    cur_model = metadata["_meta"]["kiro"]["modelId"]
                        .as_str()
                        .or_else(|| metadata["model"].as_str())
                        .or_else(|| metadata["currentModelId"].as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    if cur_effort.is_none() {
                        cur_effort = metadata["_meta"]["kiro"]["effortLevel"]
                            .as_str()
                            .or_else(|| metadata["effort"].as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                    }
                    if cur_model.is_some() {
                        model_observed = true;
                    }
                }
                if cur_model.is_none() && observed_from_target.is_some() {
                    cur_model = observed_from_target;
                    model_observed = true;
                }
            }

            if refresh || list.is_empty() {
                let (catalog_list, default_m) = self.catalog_or_probe_models(refresh).await;
                if !catalog_list.is_empty() {
                    list = catalog_list;
                }
                if cur_model.is_none() {
                    cur_model = default_m;
                }
            }
            ensure_model_in_list(&mut list, cur_model.as_deref());
            return json!({
                "models": list,
                "current_model": cur_model,
                "model": cur_model,
                "model_observed": model_observed,
                "effort": cur_effort,
                "configOptions": config_options,
            });
        }

        // 2. Use confirmed official catalog metadata when no SDK process is running.
        let (mut list, default_model) = self.catalog_or_probe_models(refresh).await;
        if !uid.is_empty() {
            let sid = self.resolve_sid(uid);
            let mut catalog_model = None;
            let mut catalog_effort = None;
            if let Some(metadata) = self.catalog.resolve_sid(&sid).map(|entry| entry.metadata) {
                catalog_model = metadata["_meta"]["kiro"]["modelId"]
                    .as_str()
                    .or_else(|| metadata["model"].as_str())
                    .or_else(|| metadata["currentModelId"].as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                catalog_effort = metadata["_meta"]["kiro"]["effortLevel"]
                    .as_str()
                    .or_else(|| metadata["effort"].as_str())
                    .or_else(|| metadata["reasoningEffort"].as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                if let Some(arr) = metadata.get("configOptions").and_then(|v| v.as_array()) {
                    let (d_list, dm, de) = extract_models_from_config_options(arr, &Value::Null);
                    if !d_list.is_empty() && (!refresh || list.is_empty()) {
                        list = d_list;
                    }
                    if catalog_model.is_none() {
                        catalog_model = dm;
                    }
                    if catalog_effort.is_none() {
                        catalog_effort = de;
                    }
                }
            }
            if catalog_model.is_none() {
                catalog_model = observed_from_target;
            }
            let model_observed = catalog_model.is_some();
            let chosen_model = catalog_model.or(default_model);
            ensure_model_in_list(&mut list, chosen_model.as_deref());
            return json!({
                "models": list,
                "current_model": chosen_model,
                "model": chosen_model,
                "model_observed": model_observed,
                "effort": catalog_effort,
            });
        }

        // 3. UID-less models request for new-session modal picker
        ensure_model_in_list(&mut list, default_model.as_deref());
        json!({
            "models": list,
            "default_model": default_model,
            "current_model": default_model,
            "model": default_model,
        })
    }

    pub(crate) fn live_models_catalog(&self) -> Option<Value> {
        let sessions: Vec<Arc<Session>> = self.sessions.lock().unwrap().values().cloned().collect();
        for s in sessions {
            let st = s.state.lock().unwrap();
            let (mut list, cur, _) =
                extract_models_from_config_options(&st.config_options, &st.models);
            if !list.is_empty() {
                let default_model = cur.or_else(|| st.model.clone());
                ensure_model_in_list(&mut list, default_model.as_deref());
                return Some(json!({
                    "models": list,
                    "default_model": default_model,
                    "current_model": default_model,
                    "model": default_model,
                }));
            }
        }
        None
    }

    pub(super) async fn catalog_or_probe_models(
        &self,
        refresh: bool,
    ) -> (Vec<Value>, Option<String>) {
        // A running session's live config_options carry per-model effort
        // metadata the CLI's `--list-models` never reports. Use them directly
        // unless an explicit refresh was requested, and merge their effort
        // metadata onto refreshed CLI results.
        let mut live_found: Option<(Vec<Value>, Option<String>)> = None;
        {
            let sessions: Vec<Arc<Session>> =
                self.sessions.lock().unwrap().values().cloned().collect();
            for s in sessions {
                let st = s.state.lock().unwrap();
                let (list, cur, _) =
                    extract_models_from_config_options(&st.config_options, &st.models);
                if !list.is_empty() {
                    live_found = Some((list, cur.or_else(|| st.model.clone())));
                    break;
                }
            }
        }
        if !refresh {
            if let Some(found) = live_found {
                return found;
            }
            if let Some(cached) = self.models_cache.lock().unwrap().as_ref()
                && cached.at.elapsed() < Duration::from_secs(600)
                && !cached.models.is_empty()
            {
                return (cached.models.clone(), cached.default_model.clone());
            }
        }

        // The CLI may wait for its account catalog over the network. Keep it
        // off Tokio workers so opening/replaying sessions and SSE keep progressing.
        let profile = self.profile.clone();
        let cat = tokio::task::spawn_blocking(move || crate::lifecycle::models::catalog(&profile))
            .await
            .unwrap_or_default();
        if !cat.models.is_empty() {
            let live_by_id: std::collections::HashMap<String, Value> = live_found
                .as_ref()
                .map(|(rows, _)| {
                    rows.iter()
                        .filter_map(|r| Some((r["id"].as_str()?.to_owned(), r.clone())))
                        .collect()
                })
                .unwrap_or_default();
            let list: Vec<Value> = cat
                .models
                .iter()
                .map(|m| {
                    live_by_id
                        .get(&m.id)
                        .cloned()
                        .unwrap_or_else(|| super::model_row(m))
                })
                .collect();
            let default_model = cat
                .default_model
                .or_else(|| live_found.and_then(|(_, dm)| dm));
            *self.models_cache.lock().unwrap() = Some(CachedModels {
                at: Instant::now(),
                models: list.clone(),
                default_model: default_model.clone(),
            });
            return (list, default_model);
        }

        if let Some(found) = live_found {
            return found;
        }
        // CLI catalog failure must not create a native session merely to populate
        // a picker. Keep any previously confirmed catalog; otherwise show none.
        if let Some(cached) = self.models_cache.lock().unwrap().as_ref() {
            return (cached.models.clone(), cached.default_model.clone());
        }
        (Vec::new(), None)
    }

    pub(super) async fn respond(&self, uid: &str, payload: &Value) -> Result<Value, String> {
        let lock = self.lock_for(uid);
        let _guard = lock.lock().await;
        let session = self.get_session(uid)?;
        let key = payload["key"]
            .as_str()
            .ok_or("missing request key")?
            .to_string();
        let result = payload.get("result").cloned().unwrap_or(Value::Null);
        let rpc_res = if key.starts_with("perm-") {
            if result.as_str() == Some("cancelled")
                || result["outcome"].as_str() == Some("cancelled")
                || result["behavior"].as_str() == Some("cancel")
            {
                json!({
                    "outcome": { "outcome": "cancelled" }
                })
            } else {
                let option_id = result
                    .as_str()
                    .or_else(|| result["optionId"].as_str())
                    .or_else(|| result["id"].as_str())
                    .or_else(|| result["value"].as_str())
                    .or_else(|| result["outcome"]["optionId"].as_str())
                    .ok_or("Kiro permission response requires a native optionId")?;
                json!({
                    "outcome": {
                        "outcome": "selected",
                        "optionId": option_id,
                    }
                })
            }
        } else if result["behavior"].as_str() == Some("deny")
            || result["action"].as_str() == Some("decline")
            || result["action"].as_str() == Some("cancel")
        {
            let action = result["action"].as_str().unwrap_or("decline");
            json!({
                "action": action,
                "cancelled": true,
                "answers": {},
                "answer": Value::Null,
            })
        } else {
            let mut answer_str = String::new();
            let mut answers_map = serde_json::Map::new();
            if let Some(s) = result.as_str() {
                answer_str = s.to_string();
                answers_map.insert("answer".into(), json!(s));
            } else if let Some(ans_obj) = result.get("answers").and_then(|v| v.as_object()) {
                answers_map = ans_obj.clone();
                if let Some((_, first_val)) = ans_obj.iter().next() {
                    if let Some(s) = first_val.as_str() {
                        answer_str = s.to_string();
                    } else if let Some(arr) = first_val.as_array() {
                        let joined: Vec<String> = arr
                            .iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect();
                        answer_str = joined.join(", ");
                    } else {
                        answer_str = first_val.to_string();
                    }
                }
            } else if let Some(ans_val) = result.get("answer") {
                if let Some(s) = ans_val.as_str() {
                    answer_str = s.to_string();
                    answers_map.insert("answer".into(), json!(s));
                } else if let Some(obj) = ans_val.as_object() {
                    answers_map = obj.clone();
                    if let Some((_, first_val)) = obj.iter().next() {
                        answer_str = first_val
                            .as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| first_val.to_string());
                    }
                }
            } else if let Some(content_obj) = result.get("content").and_then(|v| v.as_object()) {
                answers_map = content_obj.clone();
                if let Some((_, first_val)) = content_obj.iter().next() {
                    answer_str = first_val
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| first_val.to_string());
                }
            }
            let content_val = if let Some(c) = result.get("content") {
                c.clone()
            } else if !answers_map.is_empty() {
                Value::Object(answers_map.clone())
            } else {
                json!({ "answer": answer_str })
            };
            json!({
                "action": "accept",
                "answer": answer_str,
                "value": answer_str,
                "text": answer_str,
                "answers": Value::Object(answers_map),
                "content": content_val,
            })
        };
        let pending_card = if key.starts_with("perm-") {
            None
        } else {
            session
                .state
                .lock()
                .unwrap()
                .requests
                .get(&key)
                .map(|pending| pending.card.clone())
        };
        session.respond_pending(&key, rpc_res.clone()).await?;
        if let Some(card) = pending_card {
            let answer_text = format_kiro_answer(&card, &rpc_res);
            if !answer_text.is_empty() {
                let mut st = session.state.lock().unwrap();
                st.record_answer(&key, answer_text);
                let _ = st.persist();
                st.broadcast();
            }
        }
        Ok(session.snapshot())
    }

    pub(super) async fn steer(&self, uid: &str, payload: &Value) -> Result<Value, String> {
        let session = self.get_session(uid)?;
        let text = payload["text"].as_str().unwrap_or("").trim().to_string();
        let attachments = payload["attachments"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if !attachments.is_empty() {
            return Err("Kiro 原生引导只支持文字；请移除附件或使用普通排队发送。".into());
        }
        if text.is_empty() {
            return Err("引导内容不能为空".into());
        }
        let request = payload["request_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("Kiro 引导缺少稳定 request_id")?;
        let sid = session.session_id.lock().unwrap().clone();
        if !session.state.lock().unwrap().running {
            return Err("当前没有运行中的任务；请用 Enter 开始新回合。".into());
        }
        // Official Kiro 2.24.1 uses this unadvertised text-only extension.
        // Journal the write; an uncertain delivery must never fall back or resend.
        let result = session
            .request_once(
                &format!("steer:{request}"),
                "_session/steer",
                json!({"sessionId":sid,"message":text,"messageId":request}),
            )
            .await?;
        if result["queued"] != true {
            return Err(format!(
                "Kiro 未接收引导：{}",
                result["dropped"].as_str().unwrap_or("缺少 queued 确认")
            ));
        }
        let id = result["messageId"]
            .as_str()
            .ok_or("Kiro 引导回执缺少 messageId，请核对原生历史")?;
        Ok(json!({"accepted":true,"queued":true,"messageId":id,"consumption":"unverified"}))
    }

    pub(super) async fn handle_queue_action(
        &self,
        uid: &str,
        payload: &Value,
    ) -> Result<Value, String> {
        let action = payload["action"].as_str().unwrap_or("");
        if action == "steer" || payload["operation"].as_str() == Some("steer") {
            return self.steer(uid, payload).await;
        }
        let session = self.get_session(uid)?;
        Ok(session.snapshot())
    }

    pub(super) async fn compact(&self, uid: &str) -> Result<Value, String> {
        let session = self.get_session(uid)?;
        if !session
            .state
            .lock()
            .unwrap()
            .supports_method("_kiro/session/compact")
        {
            return Err("kiro_sdk_compact_unavailable: 当前 Kiro 未广告压缩能力".into());
        }
        let sid = session.session_id.lock().unwrap().clone();
        {
            let mut st = session.state.lock().unwrap();
            st.compact = Some(json!({ "state": "compacting" }));
            st.status = Some("compacting".into());
            st.publish();
        }
        let res = session
            .request("_kiro/session/compact", json!({"sessionId": sid}))
            .await;
        match res {
            Ok(val) => {
                {
                    let mut st = session.state.lock().unwrap();
                    st.apply_metadata(&val);
                    st.compact = Some(json!({ "state": "success" }));
                    st.status = None;
                    st.publish();
                }
                Ok(session.snapshot())
            }
            Err(err) => {
                {
                    let mut st = session.state.lock().unwrap();
                    st.compact = Some(json!({
                        "state": "failed",
                        "error": err,
                    }));
                    st.status = None;
                    st.publish();
                }
                Err(format!("kiro_sdk_compact_failed: {err}"))
            }
        }
    }

    pub(super) async fn rename_session(&self, uid: &str, payload: &Value) -> Result<Value, String> {
        let title = payload["title"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("会话名称不能为空")?;
        let request = payload["request_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("Kiro 改名请求缺少稳定 request_id")?;
        let session = self.ensure_open(uid, payload).await?;
        let sid = session.session_id.lock().unwrap().clone();
        // The official 2.24.1 TUI uses this extension even though initialize
        // omits it from extensionMethods. Never submit /rename as a prompt.
        let result = session
            .request_once(
                &format!("rename:{request}"),
                "_kiro/session/rename",
                json!({"sessionId":sid,"title":title}),
            )
            .await?;
        if result["success"] != true {
            return Err("kiro_sdk_rename_failed: 原生未确认改名".into());
        }
        // The native notification precedes the response and contains the
        // canonical title (Kiro may shorten it). Never project the input over it.
        let title = session
            .state
            .lock()
            .unwrap()
            .title
            .clone()
            .ok_or("kiro_sdk_rename_pending: 原生已接受改名，但尚未返回标题，请刷新核对。")?;
        self.catalog.remember_rename(&sid, &title, uid).await?;
        tokio::task::spawn_blocking(move || {
            let mut state = session.state.lock().unwrap();
            session.project(&mut state);
            state.publish();
        })
        .await
        .map_err(|e| e.to_string())?;
        Ok(json!({"renamed":true,"session_id":sid,"title":title}))
    }

    pub(super) async fn fork_session(
        &self,
        uid: &str,
        cwd: &str,
        payload: &Value,
    ) -> Result<Value, String> {
        let rewind = payload["intent"] == "rewind";
        if ["nth_user", "turn_index", "prompt_index"]
            .iter()
            .any(|key| payload.get(*key).is_some_and(|value| !value.is_null()))
            || !payload["before"].is_null() && (!rewind || !payload["messageId"].is_null())
        {
            return Err(
                "kiro_sdk_fork_position_unavailable: Kiro 按整轮分支，请使用原生 messageId".into(),
            );
        }
        let source = self.catalog.resolve_uid(uid)?;
        self.check_conflict(&source.sid, None).await?;
        let cwd = if cwd.is_empty() {
            source.cwd.as_str()
        } else {
            cwd
        };
        let request_id = payload["request_id"]
            .as_str()
            .filter(|value| !value.is_empty())
            .ok_or("Kiro 分叉请求缺少稳定 request_id")?;
        let before = payload["before"].as_str().filter(|id| !id.is_empty());
        if rewind && before.is_none() && !payload["messageId"].is_string() {
            return Err("Kiro 回退需要原生 messageId".into());
        }
        let mut params = json!({"sessionId":source.sid, "cwd":cwd, "mcpServers":[]});
        let (method, message_id) = if let Some(selected) = before {
            let catalog = self.catalog.clone();
            let entry = source.clone();
            let selected = selected.to_owned();
            match tokio::task::spawn_blocking(move || catalog.rewind_before(&entry, &selected))
                .await
                .map_err(|error| error.to_string())??
            {
                Some(id) => ("session/fork", Some(id)),
                None => {
                    let mut settings = json!({"policyPreset":super::startup_policy(payload)});
                    if let Some(model) = source.metadata["_meta"]["kiro"]["modelId"]
                        .as_str()
                        .or_else(|| source.metadata["model"].as_str())
                    {
                        settings["modelId"] = json!(model);
                    }
                    params = json!({"cwd":cwd,"mcpServers":[],"_meta":{"kiro":settings}});
                    ("session/new", None)
                }
            }
        } else if let Some(message_id) = payload.get("messageId").filter(|value| !value.is_null()) {
            let message_id = message_id
                .as_str()
                .filter(|value| !value.is_empty())
                .ok_or("Kiro 分支需要非空原生 messageId")?;
            ("session/fork", Some(message_id.to_owned()))
        } else {
            ("session/fork", None)
        };
        if let Some(message_id) = message_id {
            params["_meta"] = json!({"kiro":{"messageId":message_id,"createdReason":"rewind"}});
        }
        let result = self
            .mutate_once(
                &format!("fork:{}:{request_id}", source.uid),
                method,
                cwd,
                params,
                rewind.then_some(source.sid.as_str()),
            )
            .await?;
        let sid = result["sessionId"]
            .as_str()
            .filter(|sid| !sid.is_empty())
            .ok_or("kiro_sdk_fork_failed: 原生分叉未返回会话 ID；请刷新目录核对，不要重复分叉")?;
        if sid == source.sid {
            return Err("kiro_sdk_fork_failed: 原生分叉返回了源会话 ID".into());
        }
        let mut metadata = result.clone();
        metadata["cwd"] = json!(cwd);
        metadata["forked_from_id"] = json!(source.sid);
        let entry = self.catalog.remember_native(sid, metadata).await?;
        Ok(
            json!({"uid":entry.uid,"session_id":entry.sid,"cwd":entry.cwd,
            "session":{"uid":entry.uid,"sid":entry.sid,"session_id":entry.sid,
            "source":"kiro","cwd":entry.cwd,"path":entry.path,"sdk":true}}),
        )
    }

    pub(super) async fn delete_session(&self, uid: &str) -> Result<Value, String> {
        let canonical = self.catalog.resolve_uid(uid)?.uid;
        let lock = self.lock_for(&canonical);
        let _guard = lock.lock().await;
        let entry = self.catalog.resolve_uid(uid)?;
        if self
            .loaded_uids()
            .iter()
            .any(|loaded| loaded == uid || loaded == &entry.uid)
        {
            return Err("kiro_sdk_session_busy: 请先停止 SDK 会话再删除".into());
        }
        self.check_conflict(&entry.sid, None).await?;
        self.mutate_once(
            &format!("delete:{}", entry.uid),
            "session/delete",
            &entry.cwd,
            json!({"sessionId":entry.sid}),
            None,
        )
        .await?;
        self.catalog.mark_deleted(uid).await?;
        Ok(json!({"uid":uid,"discarded":true,"native_deleted":true}))
    }
}

fn format_kiro_answer(card: &Value, rpc_res: &Value) -> String {
    let fallback_prompt = card["title"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| card["description"].as_str().filter(|s| !s.trim().is_empty()))
        .unwrap_or("问题");
    if rpc_res["cancelled"] == true {
        return format!("{fallback_prompt}\n\n• 已取消");
    }
    let val_to_text = |v: &Value| -> String {
        if let Some(s) = v.as_str() {
            s.trim().to_owned()
        } else if let Some(arr) = v.as_array() {
            arr.iter()
                .filter_map(|item| item.as_str().map(str::trim).filter(|s| !s.is_empty()))
                .collect::<Vec<_>>()
                .join(", ")
        } else if v.is_null() {
            String::new()
        } else {
            v.to_string()
        }
    };
    let answers_obj = rpc_res.get("answers").and_then(|v| v.as_object());
    if let (Some(questions), Some(answers)) = (card["questions"].as_array(), answers_obj)
        && !questions.is_empty()
    {
        let mut parts = Vec::new();
        for q in questions {
            let prompt = q["question"]
                .as_str()
                .or_else(|| q["title"].as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(fallback_prompt);
            let matched = ["id", "key", "question", "title"]
                .iter()
                .filter_map(|field| q[*field].as_str())
                .find_map(|k| answers.get(k))
                .or_else(|| (questions.len() == 1).then(|| answers.get("answer")).flatten());
            if let Some(ans) = matched.map(val_to_text).filter(|s| !s.is_empty()) {
                parts.push(format!("{prompt}\n\n• {ans}"));
            }
        }
        if !parts.is_empty() {
            return parts.join("\n\n");
        }
    }
    if let Some(ans) = rpc_res["answer"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return format!("{fallback_prompt}\n\n• {ans}");
    }
    if let Some(answers) = answers_obj {
        let parts: Vec<String> = answers
            .iter()
            .filter_map(|(k, v)| {
                let ans = val_to_text(v);
                (!ans.is_empty()).then(|| format!("{k}: {ans}"))
            })
            .collect();
        if !parts.is_empty() {
            return format!("{fallback_prompt}\n\n• {}", parts.join("\n• "));
        }
    }
    String::new()
}

pub(super) fn generate_uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::fill(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}
