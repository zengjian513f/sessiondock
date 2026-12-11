//! The local Connect session-control endpoints used by Agy's interactive UI.
//! Credentials and the log belong to this exact bridge runtime, never another CLI.
use crate::hub::client::{Client, Request, Target};
use serde_json::{Value, json};
use std::{
    io,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) struct Control {
    directory: PathBuf,
    pub token: String,
    pub log: PathBuf,
    temporary: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CancellationReceipt {
    turn_id: String,
    request_id: String,
}

pub(super) fn foreground_idle(update: &serde_json::Value, sid: &str) -> bool {
    update["conversationId"] == sid
        && ["status", "executableStatus", "executorLoopStatus"]
            .into_iter()
            .all(|field| update[field] == "CASCADE_RUN_STATUS_IDLE")
}

impl Control {
    pub fn prepare(
        root: Option<&Path>,
        binding: Option<(&str, bool, u64)>,
    ) -> Result<Option<Self>, String> {
        let mut random = [0u8; 32];
        getrandom::fill(&mut random).map_err(|_| "agy_sdk_control_entropy")?;
        let fresh: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let temporary = root.is_none() || binding.is_none();
        let directory = match (root, binding) {
            (Some(root), Some((key, _, _))) => root.join("control").join(key),
            _ => {
                let mut nonce = [0u8; 16];
                getrandom::fill(&mut nonce).map_err(|_| "agy_sdk_control_entropy")?;
                let name: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
                std::env::temp_dir().join(format!("sessiondock-agy-control-{name}"))
            }
        };
        let path = directory.join("token");
        let token = match std::fs::read_to_string(&path) {
            Ok(token) => token,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // An already-running pre-upgrade CLI was not given this grant.
                // Never restart it or invent credentials to implement Stop.
                if binding.is_some_and(|(_, recovering, _)| recovering) {
                    return Ok(None);
                }
                crate::sdk_common::private_dir(&directory)
                    .map_err(|_| "agy_sdk_control_directory")?;
                let mut options = std::fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                let mut file = options.open(&path).map_err(|_| "agy_sdk_control_token")?;
                file.write_all(fresh.as_bytes())
                    .map_err(|_| "agy_sdk_control_token")?;
                fresh
            }
            Err(_) => return Err("agy_sdk_control_token".into()),
        };
        Ok(Some(Self {
            log: directory.join("native.log"),
            directory,
            token,
            temporary,
        }))
    }

    pub fn cancelled_request(&self, turn: &str, foreground: &str) -> Option<String> {
        let bytes = std::fs::read(self.directory.join("cancelled-turn")).ok()?;
        if bytes == turn.as_bytes() {
            // Older bridges recorded the stream turn and blocked any further
            // delivery after cancelling its then-current foreground.
            return Some(foreground.to_owned());
        }
        let receipt: CancellationReceipt = serde_json::from_slice(&bytes).ok()?;
        (receipt.turn_id == turn).then_some(receipt.request_id)
    }

    pub async fn cancel(
        &self,
        pid: u32,
        sid: &str,
        turn: &str,
        request: &str,
    ) -> Result<(), String> {
        self.request(
            pid,
            "CancelCascadeInvocation",
            json!({"cascadeId":sid,
            "killBackgroundTasks":false,"notifyParent":false}),
        )
        .await?;
        let temporary = self.directory.join("cancelled-turn.tmp");
        let receipt = CancellationReceipt {
            turn_id: turn.to_owned(),
            request_id: request.to_owned(),
        };
        let saved = async {
            tokio::fs::write(&temporary, serde_json::to_vec(&receipt)?).await?;
            tokio::fs::rename(&temporary, self.directory.join("cancelled-turn")).await
        }
        .await;
        saved.map_err(|_| "agy_sdk_interrupt_receipt: 原生已接受取消，但回执未持久化。".into())
    }
    pub async fn rename(&self, pid: u32, sid: &str, title: &str) -> Result<(), String> {
        self.request(
            pid,
            "UpdateConversationAnnotations",
            json!({"cascadeId":sid,
            "annotations":{"title":title},"mergeAnnotations":true}),
        )
        .await
        .map(|_| ())
    }

    pub async fn steer(
        &self,
        pid: u32,
        sid: &str,
        request_id: &str,
        text: &str,
        model: Option<&str>,
    ) -> Result<(), String> {
        let body = json!({
            "cascadeId": sid,
            "items": [{"text": text}],
            "deliveryStrategy": "MESSAGE_DELIVERY_STRATEGY_NEXT_INVOCATION",
            "clientMessageId": request_id,
        });
        self.send_cascade_message(pid, body, model, Duration::from_secs(5))
            .await
    }

    pub async fn compact(
        &self,
        pid: u32,
        sid: &str,
        request_id: &str,
        model: Option<&str>,
    ) -> Result<(), String> {
        self.send_cascade_message(
            pid,
            json!({
                "cascadeId": sid,
                "items": [{"item": {"slashCommand": {"info": {
                    "name": "compact", "type": "SLASH_COMMAND_TYPE_SYSTEM"
                }}}}],
                "deliveryStrategy": "MESSAGE_DELIVERY_STRATEGY_NEXT_INVOCATION",
                "clientMessageId": request_id,
                "blocking": true,
                "propagateError": true,
            }),
            model,
            Duration::from_secs(120),
        )
        .await
    }

    async fn send_cascade_message(
        &self,
        pid: u32,
        mut body: Value,
        model: Option<&str>,
        timeout: Duration,
    ) -> Result<(), String> {
        if let Some(model) = model {
            // The native executor can be gone even though the CLI and its stream
            // are alive. Include the model on every invocation that knows it.
            let catalog = self
                .request(pid, "GetCascadeModelConfigData", json!({}))
                .await
                .map_err(|error| {
                    format!("agy_sdk_model_unavailable: 原生模型目录查询失败，消息未发送。{error}")
                })?;
            let unavailable = || {
                format!(
                    "agy_sdk_model_unavailable: 当前原生实例的模型目录无法解析 {model}；消息未发送。"
                )
            };
            let models = catalog["clientModelConfigs"]
                .as_array()
                .ok_or_else(unavailable)?;
            let entry = models
                .iter()
                .find(|entry| entry["modelId"] == model)
                .or_else(|| {
                    // A native transcript can report the display label instead of the ID.
                    let mut labels = models.iter().filter(|entry| entry["label"] == model);
                    let entry = labels.next()?;
                    labels.next().is_none().then_some(entry)
                })
                .ok_or_else(unavailable)?;
            let selected = &entry["modelOrAlias"];
            let mut planner = json!({"requestedModel":selected});
            if let Some(plan_model) = selected.get("model").filter(|value| {
                value.as_i64().is_some_and(|value| value != 0)
                    || value
                        .as_str()
                        .is_some_and(|value| !value.is_empty() && value != "MODEL_UNSPECIFIED")
            }) {
                planner["planModel"] = plan_model.clone();
            } else if selected["alias"].is_null() {
                return Err(unavailable());
            }
            body["cascadeConfig"] = json!({"plannerConfig":planner});
        }
        self.request_with_timeout(pid, "SendUserCascadeMessage", body, timeout)
            .await
            .map(|_| ())
    }

    pub async fn state(
        &self,
        pid: u32,
        sid: &str,
        subscriber: &str,
    ) -> Result<serde_json::Value, String> {
        self.request(
            pid,
            "StreamAgentStateUpdates",
            json!({
                "conversationId": sid, "disableRehydration": true,
                "subscriberId": subscriber,
                // Nonzero empty slices avoid the native zero/default = full-history behavior.
                "initialStepsPageBounds": {"startIndex":1,"endIndexExclusive":1},
                "initialGeneratorMetadatasPageBounds": {"startIndex":1,"endIndexExclusive":1},
                "initialExecutorMetadatasPageBounds": {"startIndex":1,"endIndexExclusive":1}
            }),
        )
        .await
    }

    pub(super) async fn request(
        &self,
        pid: u32,
        method: &str,
        body: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        self.request_with_timeout(pid, method, body, Duration::from_secs(5))
            .await
    }

    async fn request_with_timeout(
        &self,
        pid: u32,
        method: &str,
        body: serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        let port = super::control_log::port(&self.log, pid).await?;
        let target = Target {
            addr: ([127, 0, 0, 1], port).into(),
            token: String::new(),
            tls: false,
        };
        let streaming = method == "StreamAgentStateUpdates";
        let mut body = serde_json::to_vec(&body).unwrap();
        if streaming {
            let mut framed = vec![0];
            framed.extend_from_slice(&(body.len() as u32).to_be_bytes());
            framed.append(&mut body);
            body = framed;
        }
        let path = format!("/exa.language_server_pb.LanguageServerService/{method}");
        let headers = [
            (
                "Content-Type",
                if streaming {
                    "application/connect+json"
                } else {
                    "application/json"
                },
            ),
            ("Connect-Protocol-Version", "1"),
            ("x-codeium-csrf-token", self.token.as_str()),
        ];
        let request = || Request {
            method: "POST",
            target: &path,
            headers: &headers,
            body: Some(&body),
            connect: Duration::from_secs(5),
            idle: timeout,
        };
        let outcome = tokio::time::timeout(timeout, async {
            let client = Client::default();
            let response = client.open(&target, request()).await?;
            let mut status = response.status;
            let mut bytes =
                response_bytes(response.into_body(), streaming && status == 200).await?;
            // Newer native servers use a self-signed TLS listener but retain the
            // same startup label. Retry only an explicit HTTP-to-HTTPS rejection,
            // which cannot have executed the mutation. Never retry unknown results.
            if status == 400
                && String::from_utf8_lossy(&bytes)
                    .contains("Client sent an HTTP request to an HTTPS server")
            {
                let connector = native_tls::TlsConnector::builder()
                    .danger_accept_invalid_certs(true)
                    .danger_accept_invalid_hostnames(true)
                    .build()
                    .map_err(|_| crate::hub::client::ClientError::ConnectionFailed)?;
                let socket = tokio::net::TcpStream::connect(target.addr)
                    .await
                    .map_err(|_| crate::hub::client::ClientError::ConnectionFailed)?;
                // Only our PID's loopback port and instance-owned CSRF grant.
                // The Hub's normal TLS validation is unchanged.
                let socket = tokio_native_tls::TlsConnector::from(connector)
                    .connect("localhost", socket)
                    .await
                    .map_err(|_| crate::hub::client::ClientError::ConnectionFailed)?;
                let response = client.open_on_stream(&target, request(), socket).await?;
                status = response.status;
                bytes = response_bytes(response.into_body(), streaming && status == 200).await?;
            }
            Ok::<_, crate::hub::client::ClientError>((status, bytes))
        })
        .await
        .map_err(|_| "agy_sdk_control_timeout: 原生请求超时；未终结运行时，请核对操作结果。")?
        .map_err(|error| match error {
            crate::hub::client::ClientError::ConnectionRefused
            | crate::hub::client::ClientError::Unreachable
            | crate::hub::client::ClientError::ConnectionFailed => {
                "agy_sdk_control_unavailable: 无法连接本实例的原生管理接口；任务继续运行。"
            }
            _ => "agy_sdk_control_transport: 原生响应未完整到达；未终结运行时，请核对操作结果。",
        })?;
        if outcome.0 != 200 {
            if matches!(method, "ForkConversation" | "RevertToCascadeStep") {
                let native = serde_json::from_slice::<serde_json::Value>(&outcome.1).ok();
                if let Some(message) = native.as_ref().and_then(|v| v["message"].as_str()) {
                    return Err(format!(
                        "agy_sdk_control_failed: {method}（HTTP {}）: {}",
                        outcome.0,
                        message.replace(&self.token, "[redacted]")
                    ));
                }
            }
            return Err(format!(
                "agy_sdk_control_failed: 原生接口拒绝 {method}（HTTP {}）；任务继续运行。",
                outcome.0
            ));
        }
        serde_json::from_slice(&outcome.1).map_err(|_| {
            "agy_sdk_control_transport: 原生响应格式无法确认；未终结运行时，请核对操作结果。".into()
        })
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        if self.temporary {
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }
}

// Read one Connect envelope and drop the subscription immediately. A streaming
// response need not close its HTTP body after its initial state snapshot.
async fn response_bytes(
    mut body: crate::hub::client::Body,
    streaming: bool,
) -> Result<Vec<u8>, crate::hub::client::ClientError> {
    if !streaming {
        return body.read_to_end(usize::MAX).await;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = body.read().await? {
        bytes.extend_from_slice(&chunk);
        if bytes.len() >= 5 {
            let length = u32::from_be_bytes(bytes[1..5].try_into().unwrap()) as usize;
            if bytes.len() >= length + 5 {
                if bytes[0] != 0 {
                    return Ok(Vec::new());
                }
                return Ok(bytes[5..5 + length].to_vec());
            }
        }
    }
    Ok(Vec::new())
}
