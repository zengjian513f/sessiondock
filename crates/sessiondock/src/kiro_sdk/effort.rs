//! Reconcile the model catalog's late menu with this session's ACP evidence.
use super::live::LiveState;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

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
    pub(super) fn reconcile_effort_menu(&mut self) {
        let Some((model, confirmed)) = &self.catalog_effort else {
            return;
        };
        if self.model.as_ref() != Some(model) {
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
