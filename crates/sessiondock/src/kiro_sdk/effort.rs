//! Reconcile the model catalog's late menu with this session's ACP evidence.
use super::{Bridge, live::LiveState, transport::Session};
use crate::lifecycle::models::{kiro_level_id, kiro_model_levels, query_kiro_levels};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::sync::Arc;

pub(super) fn is_effort_id(id: &str) -> bool {
    ["effortLevel", "effort", "reasoningEffort"]
        .iter()
        .any(|name| id.eq_ignore_ascii_case(name))
}

pub(super) fn is_effort_option(option: &Value) -> bool {
    option["id"]
        .as_str()
        .or(option["configId"].as_str())
        .is_some_and(is_effort_id)
        || matches!(
            option["category"].as_str(),
            Some("thought_level" | "effort")
        )
}

pub(super) fn changes_selection(frame: &Value) -> bool {
    let id = frame["params"]["configId"].as_str().unwrap_or("");
    frame["method"] == "session/set_model"
        || (frame["method"] == "session/set_config_option"
            && (is_effort_id(id) || matches!(id, "model" | "modelId")))
}

impl LiveState {
    // A standalone selector describes only the model selected in that session.
    fn advertised_levels(&self, model: &str) -> Option<&[Value]> {
        let choices = self
            .config_options
            .iter()
            .filter(|opt| {
                matches!(
                    opt["id"].as_str().or(opt["configId"].as_str()),
                    Some("model" | "modelId")
                ) || opt["category"] == "model"
            })
            .filter_map(|opt| opt["options"].as_array())
            .flatten();
        let legacy = self.models["availableModels"]
            .as_array()
            .or_else(|| self.models.as_array());
        for row in choices.chain(legacy.into_iter().flatten()).filter(|row| {
            row["value"]
                .as_str()
                .or(row["id"].as_str())
                .or(row["modelId"].as_str())
                == Some(model)
        }) {
            if let Some(levels) = kiro_model_levels(row) {
                return Some(levels);
            }
        }
        if self.model.as_deref() != Some(model) {
            return None;
        }
        self.config_options
            .iter()
            .find(|opt| is_effort_option(opt))
            .and_then(|opt| opt["options"].as_array())
            .map(Vec::as_slice)
    }
}

impl Bridge {
    pub(super) async fn catalog_effort_levels(&self, model: &str) -> Option<Vec<String>> {
        let peers: Vec<_> = self.sessions.lock().unwrap().values().cloned().collect();
        for peer in peers {
            if let Some(levels) = peer.state.lock().unwrap().advertised_levels(model) {
                return Some(level_names(levels));
            }
        }
        let profile = self.profile.clone();
        let model = model.to_owned();
        tokio::task::spawn_blocking(move || query_kiro_levels(&profile, &model))
            .await
            .ok()
            .flatten()
    }

    pub(super) async fn effort_params(
        &self,
        session: &Arc<Session>,
        wanted: &str,
        confirmed_model: Option<&str>,
    ) -> Result<Value, String> {
        let (model, params, local_levels) = {
            let state = session.state.lock().unwrap();
            let model = state
                .model
                .as_deref()
                .ok_or("kiro_sdk_setting_unavailable: Kiro 尚未确认当前模型")?;
            let config_id = state
                .config_options
                .iter()
                .find(|opt| is_effort_option(opt))
                .and_then(|o| o["id"].as_str().or(o["configId"].as_str()))
                .unwrap_or("effortLevel");
            let params = json!({"sessionId":state.session_id,"configId":config_id,"value":wanted});
            (
                model.to_owned(),
                params,
                state.advertised_levels(model).map(level_names),
            )
        };
        if let Some(levels) = local_levels {
            check_level(&model, wanted, &levels)?;
        } else if confirmed_model != Some(model.as_str()) {
            let levels = self.catalog_effort_levels(&model).await.ok_or_else(|| {
                format!(
                    "kiro_sdk_setting_unavailable: Kiro 未确认模型 {model} 支持 effort {wanted}"
                )
            })?;
            check_level(&model, wanted, &levels)?;
        }
        Ok(params)
    }
}

pub(super) fn check_level(model: &str, wanted: &str, levels: &[String]) -> Result<(), String> {
    if levels.iter().any(|level| level == wanted) {
        return Ok(());
    }
    let supported = if levels.is_empty() {
        "无".into()
    } else {
        levels.join(", ")
    };
    Err(format!(
        "kiro_sdk_setting_unavailable: Kiro 模型 {model} 不支持 effort {wanted}（可选档位：{supported}）"
    ))
}

fn level_names(levels: &[Value]) -> Vec<String> {
    levels
        .iter()
        .filter_map(kiro_level_id)
        .map(str::to_owned)
        .collect()
}

impl LiveState {
    pub(super) fn reconcile_effort_menu(&mut self) {
        let Some((model, confirmed)) = &self.catalog_effort else {
            return;
        };
        if self.model.as_ref() != Some(model)
            || self.advertised_levels(model).is_some_and(|levels| {
                !levels
                    .iter()
                    .filter_map(kiro_level_id)
                    .any(|level| level == confirmed)
            })
        {
            self.catalog_effort = None;
            return;
        }
        let Some(option_index) = self.config_options.iter().position(is_effort_option) else {
            return;
        };
        let choice = self
            .config_options
            .iter()
            .filter(|opt| opt["category"] == "model" || opt["id"] == "model")
            .filter_map(|opt| opt["options"].as_array())
            .flatten()
            .find(|opt| opt["value"].as_str() == Some(model));
        let option = &self.config_options[option_index];
        if choice.is_some_and(|opt| {
            opt["_meta"]["kiro"]["defaultEffortLevel"].is_string()
                && opt["_meta"]["kiro"]["defaultEffortLevel"] == option["currentValue"]
        }) && self.effort_supported()
            && option["options"]
                .as_array()
                .is_some_and(|opts| opts.iter().any(|o| o["value"].as_str() == Some(confirmed)))
        {
            self.effort = Some(confirmed.clone());
            self.config_options[option_index]["currentValue"] = json!(confirmed);
        } else {
            self.catalog_effort = None;
        }
    }

    // Older checkpoints discarded the list confirmation when the menu arrived.
    // Recover only from the same host's consumed responses and notifications.
    pub(super) fn upgrade_effort_evidence(&mut self, stdout: &Path) {
        if self.effort_evidence {
            return;
        }
        self.effort_evidence = true;
        if self.catalog_effort.is_some() || !self.config_options.iter().any(is_effort_option) {
            return;
        }
        let Some(create) = self
            .journal
            .iter()
            .position(|rpc| rpc.key == "create:effort")
        else {
            return;
        };
        let wanted = &self.journal[create].frame["params"]["value"];
        let subsequent = &self.journal[create + 1..];
        if subsequent.iter().any(|rpc| changes_selection(&rpc.frame)) {
            return;
        }
        let Some((id, model, effort)) = subsequent.iter().find_map(|rpc| {
            if rpc.frame["method"] != "session/list" {
                return None;
            }
            let row = rpc.response.as_ref()?["result"]["sessions"]
                .as_array()?
                .iter()
                .find(|row| row["sessionId"] == self.session_id && row["cwd"] == self.cwd)?;
            let meta = &row["_meta"]["kiro"];
            (meta["effortLevel"] == *wanted).then_some((
                rpc.id?,
                meta["modelId"].as_str()?,
                wanted.as_str()?,
            ))
        }) else {
            return;
        };
        if self.model.as_deref() != Some(model) {
            return;
        }

        let mut replay = LiveState::new();
        replay.observing = true;
        replay.model = Some(model.into());
        replay.session_id = self.session_id.clone();
        let mut listed = false;
        let reader = sdkhost_client::segments::Reader::new(stdout.to_owned());
        let mut consumed = reader.take(self.stdout_offset);
        for line in BufReader::with_capacity(512 * 1024, &mut consumed).lines() {
            let Ok(line) = line else { return };
            let Ok(frame) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if !listed {
                if frame.get("method").is_none() && frame["id"] == id {
                    replay.catalog_effort = Some((model.into(), effort.into()));
                    listed = true;
                }
                continue;
            }
            let params = &frame["params"];
            let u = &params["update"];
            if params["sessionId"] == self.session_id
                && u["_meta"]["kiro"]["agentSubtaskId"].is_null()
            {
                if matches!(
                    u["sessionUpdate"].as_str(),
                    Some("config_option_update" | "config_options_update")
                ) {
                    replay.apply_single_config_update(u);
                } else {
                    // A later explicit model or effort supersedes the creation evidence.
                    let metadata = if u.is_null() { params } else { u };
                    for fields in [metadata, &metadata["_meta"]["kiro"], &metadata["kiro"]] {
                        if fields["effortLevel"].is_string()
                            || fields["modelId"].as_str().is_some_and(|m| m != model)
                        {
                            return;
                        }
                    }
                }
            }
            if replay.catalog_effort.is_none() {
                return;
            }
        }
        if listed && consumed.limit() == 0 {
            self.catalog_effort = replay.catalog_effort;
            self.reconcile_effort_menu();
        }
    }
}
