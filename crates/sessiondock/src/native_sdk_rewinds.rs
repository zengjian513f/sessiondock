//! A rewind can succeed in the provider before SessionDock returns its receipt.
//! Keep the operation key before dispatch and recover only from the provider's
//! saved success. Recovery never starts a CLI or repeats a native operation.
use super::{NativeSdks, Provider};
use serde_json::Value;

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Intent {
    pub uid: String,
    pub sid: String,
    pub method: String,
    pub request: String,
}

impl Intent {
    pub fn new(source: &str, method: &str, target: &Value, input: &Value) -> Option<Self> {
        if target["agent"]
            .as_str()
            .is_some_and(|agent| !agent.is_empty())
        {
            return None;
        }
        let rewind = match source {
            "kiro" => method == "fork" && input["intent"] == "rewind",
            "droid" => matches!(method, "rewind" | "compact"),
            _ => false,
        };
        if !rewind {
            return None;
        }
        Some(Self {
            uid: target["uid"].as_str()?.into(),
            sid: target["session_id"].as_str()?.into(),
            method: method.into(),
            request: input["request_id"].as_str()?.into(),
        })
    }
}

impl NativeSdks {
    pub(super) fn admit_rewind(&self, intent: &Intent) -> Result<(), String> {
        self.input_queue.track_rewind(intent, false)
    }

    pub(super) fn project_rewind(
        &self,
        intent: &Intent,
        uid: &str,
        sid: &str,
    ) -> Result<(), String> {
        if let Some(meta) = &self.metadata
            && intent.sid != sid
        {
            meta.record_rewind(&intent.uid, &intent.sid, uid, sid, &intent.request)
                .map_err(|e| e.to_string())?;
        }
        self.input_queue.track_rewind(intent, true)
    }

    pub(super) fn recover_rewinds(&self) -> Result<(), String> {
        for intent in self.input_queue.pending_rewinds()? {
            let provider = intent
                .uid
                .split_once(':')
                .and_then(|(source, _)| self.providers.get(source));
            let result = match provider {
                Some(Provider::Kiro(bridge)) => {
                    bridge.completed_rewind(&intent.uid, &intent.sid, &intent.request)?
                }
                Some(Provider::Droid(bridge)) => bridge.completed_rewind(
                    &intent.uid,
                    &intent.sid,
                    &intent.method,
                    &intent.request,
                )?,
                _ => None,
            };
            if let Some((uid, sid)) = result {
                self.project_rewind(&intent, &uid, &sid)?;
            }
        }
        Ok(())
    }
}
