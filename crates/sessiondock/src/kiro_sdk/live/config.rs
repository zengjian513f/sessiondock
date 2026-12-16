use super::LiveState;
use serde_json::{Value, json};

impl LiveState {
    pub(in crate::kiro_sdk) fn apply_config_options(&mut self, arr: &[Value]) {
        self.config_options = arr.to_vec();
        self.sync_from_config_options();
    }

    pub(in crate::kiro_sdk) fn sync_from_config_options(&mut self) {
        // Config options are the native authority; an omitted control must not
        // retain an effort value from a previous model or creation draft.
        self.effort = None;
        let opts = self.config_options.clone();
        for opt in &opts {
            let id = opt["id"]
                .as_str()
                .or_else(|| opt["configId"].as_str())
                .unwrap_or("");
            let cat = opt["category"].as_str().unwrap_or("");
            let cur_str = opt["currentValue"]
                .as_str()
                .or_else(|| opt["value"].as_str())
                .or_else(|| opt["defaultValue"].as_str());

            if id.eq_ignore_ascii_case("model")
                || id.eq_ignore_ascii_case("modelId")
                || cat.eq_ignore_ascii_case("model")
            {
                if let Some(m) = cur_str.map(str::trim).filter(|s| !s.is_empty()) {
                    self.model = Some(m.to_string());
                    self.model_observed = false;
                }
            } else if id.eq_ignore_ascii_case("effortLevel")
                || id.eq_ignore_ascii_case("effort")
                || id.eq_ignore_ascii_case("reasoningEffort")
                || cat.eq_ignore_ascii_case("thought_level")
                || cat.eq_ignore_ascii_case("effort")
            {
                if let Some(e) = cur_str.map(str::trim) {
                    self.effort = if e.is_empty() {
                        None
                    } else {
                        Some(e.to_string())
                    };
                }
            } else if id.eq_ignore_ascii_case("mode") || cat.eq_ignore_ascii_case("mode") {
                if let Some(m) = cur_str.map(str::trim).filter(|s| !s.is_empty()) {
                    self.mode = Some(m.to_string());
                }
                if let Some(options) = opt["options"].as_array() {
                    let available_modes: Vec<Value> = options
                        .iter()
                        .filter_map(|item| {
                            let mode_id = item["value"]
                                .as_str()
                                .or_else(|| item["id"].as_str())
                                .or_else(|| item.as_str())?;
                            let name = item["name"]
                                .as_str()
                                .or_else(|| item["label"].as_str())
                                .unwrap_or(mode_id);
                            let mut row = json!({
                                "id": mode_id,
                                "name": name,
                            });
                            if let Some(desc) = item["description"].as_str() {
                                row["description"] = json!(desc);
                            }
                            Some(row)
                        })
                        .collect();
                    if !available_modes.is_empty() {
                        self.modes = json!({
                            "availableModes": available_modes,
                            "currentModeId": self.mode.clone().unwrap_or_default(),
                        });
                    }
                }
            } else if id.eq_ignore_ascii_case("autopilot")
                || id.eq_ignore_ascii_case("approval")
                || id.eq_ignore_ascii_case("permissionMode")
                || cat.eq_ignore_ascii_case("autopilot")
                || cat.eq_ignore_ascii_case("approval")
            {
                let enabled = opt["currentValue"]
                    .as_bool()
                    .or_else(|| opt["value"].as_bool())
                    .unwrap_or_else(|| {
                        matches!(
                            cur_str.unwrap_or("").trim().to_ascii_lowercase().as_str(),
                            "true"
                                | "1"
                                | "on"
                                | "enabled"
                                | "autopilot"
                                | "auto"
                                | "always"
                                | "bypasspermissions"
                        )
                    });
                self.autopilot = Some(enabled);
                self.permission_mode = Some(if enabled { "autopilot" } else { "default" }.into());
            }
        }
        if !self.effort_supported() {
            self.effort = None;
        }
        self.reconcile_effort_menu();
    }

    pub(in crate::kiro_sdk) fn reported_effort(&self) -> Option<&str> {
        if self.effort_supported() && self.effort.is_some() {
            return self.effort.as_deref();
        }
        self.catalog_effort
            .as_ref()
            .filter(|(model, _)| Some(model) == self.model.as_ref())
            .map(|(_, effort)| effort.as_str())
    }

    pub(in crate::kiro_sdk) fn effort_supported(&self) -> bool {
        // Schema 1: a standalone effort config option (Codex-style).
        let advertised = self.config_options.iter().any(|option| {
            let id = option["id"]
                .as_str()
                .or_else(|| option["configId"].as_str())
                .unwrap_or("");
            let category = option["category"].as_str().unwrap_or("");
            ["effortLevel", "effort", "reasoningEffort"]
                .iter()
                .any(|name| id.eq_ignore_ascii_case(name))
                || ["thought_level", "effort"]
                    .iter()
                    .any(|name| category.eq_ignore_ascii_case(name))
        });
        if advertised {
            return !self
                .config_options
                .iter()
                .filter_map(|option| option["options"].as_array())
                .flatten()
                .any(|option| {
                    option["value"].as_str().or_else(|| option["id"].as_str())
                        == self.model.as_deref()
                        && option["_meta"]["kiro"]["hasEffort"] == false
                });
        }
        // Schema 2: Kiro embeds effort per model via the model option's
        // `_meta.kiro` (`hasEffort` + `effortLevels`). Effort is selectable
        // when the currently selected model advertises non-empty levels. The
        // native set/echo path for this schema is not yet verified against the
        // real ACP, so the live footer gate is handled separately; here we only
        // report selectability for the picker surfaces.
        self.config_options
            .iter()
            .filter_map(|option| option["options"].as_array())
            .flatten()
            .any(|option| {
                let is_current = option["value"].as_str().or_else(|| option["id"].as_str())
                    == self.model.as_deref();
                let meta = &option["_meta"]["kiro"];
                is_current
                    && meta["hasEffort"].as_bool() != Some(false)
                    && meta["effortLevels"]
                        .as_array()
                        .is_some_and(|levels| !levels.is_empty())
            })
    }

    pub(in crate::kiro_sdk) fn update_config_option_value(&mut self, config_id: &str, value: &str) {
        let mut found = false;
        for opt in &mut self.config_options {
            let id = opt["id"]
                .as_str()
                .or_else(|| opt["configId"].as_str())
                .unwrap_or("");
            if id.eq_ignore_ascii_case(config_id) {
                if let Some(obj) = opt.as_object_mut() {
                    obj.insert("currentValue".into(), json!(value));
                }
                found = true;
            }
        }
        if !found {
            self.config_options.push(json!({
                "id": config_id,
                "currentValue": value,
            }));
        }
        self.sync_from_config_options();
    }

    pub(in crate::kiro_sdk) fn apply_single_config_update(&mut self, u: &Value) {
        if let Some(arr) = u
            .get("configOptions")
            .or_else(|| u.get("options"))
            .and_then(|v| v.as_array())
            && !arr.is_empty()
            && arr[0]
                .get("id")
                .or_else(|| arr[0].get("configId"))
                .is_some()
        {
            self.apply_config_options(arr);
            return;
        }
        if let Some(cid) = u["configId"].as_str().or_else(|| u["id"].as_str()) {
            if super::super::effort::is_effort_id(cid) {
                self.catalog_effort = None;
            }
            let val = u["currentValue"]
                .as_str()
                .or_else(|| u["value"].as_str())
                .unwrap_or("");
            let mut found = false;
            for opt in &mut self.config_options {
                let id = opt["id"]
                    .as_str()
                    .or_else(|| opt["configId"].as_str())
                    .unwrap_or("");
                if id.eq_ignore_ascii_case(cid) {
                    if let Some(obj) = opt.as_object_mut() {
                        obj.insert("currentValue".into(), json!(val));
                        if let Some(opts) = u.get("options").and_then(|v| v.as_array()) {
                            obj.insert("options".into(), json!(opts));
                        }
                    }
                    found = true;
                }
            }
            if !found {
                let mut entry = json!({
                    "id": cid,
                    "currentValue": val,
                });
                if let Some(opts) = u.get("options").and_then(|v| v.as_array()) {
                    entry["options"] = json!(opts);
                }
                self.config_options.push(entry);
            }
            self.sync_from_config_options();
        }
    }
}
