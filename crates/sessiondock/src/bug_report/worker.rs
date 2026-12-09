//! The bug-report worker.
//!
//! The processing instance owns an ordinary server draft and uses the common
//! one-shot conversation sender. SEND success is the submission boundary.
//! Native history is independent and never causes an Enter resend.

use std::{
    sync::Arc,
    time::{Duration, SystemTime},
};

use ptyhost_client::HostClient;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{BugReportService, Report, source_label, source_name, update_manifest};
use crate::{
    audit::{AuditService, query::ServerEvent},
    lifecycle::{
        model::{LaunchSpec, Source, State},
        service::LifecycleService,
    },
};

/// Origin label recorded in audit rows for the worker's server-originated
/// input (no browser lease is claimed under this name any more).
pub const PAGE: &str = "sessiondock-bug-report";
/// How long injection waits for a ready composer.
pub const READY_TIMEOUT: Duration = Duration::from_secs(90);
const POLL: Duration = Duration::from_millis(250);
fn now_text() -> String {
    crate::audit::query::rfc3339(SystemTime::now())
}

/// Services the worker needs; built once by `lib.rs`.
#[derive(Clone)]
pub struct WorkerContext {
    pub service: Arc<BugReportService>,
    pub lifecycle: Arc<LifecycleService>,
    pub client: Arc<HostClient>,
    pub audit: Arc<AuditService>,
    pub shutdown: CancellationToken,
    pub submissions: tokio_util::task::TaskTracker,
}

impl WorkerContext {
    fn audit(&self, event: &'static str, severity: &'static str, report_id: &str, data: Value) {
        self.audit.record(ServerEvent {
            event,
            category: "bug-report",
            severity,
            uid: "",
            trace_id: report_id,
            page_id: "",
            build: "",
            data,
        });
    }
}

/// The pending instance is running and the injection task
/// is started; the returned object is the route's `worker`.
#[allow(clippy::too_many_arguments)] // Explicit launch and revision guards at the route boundary.
pub async fn launch(
    ctx: &WorkerContext,
    report: &Report,
    source: Source,
    cols: u16,
    rows: u16,
    conversations: Arc<crate::conversation::Conversations>,
    draft_uid: String,
    draft_revision: Option<u64>,
    (model, effort, service_tier): (Option<String>, Option<String>, Option<String>),
) -> Result<Value, String> {
    let label = source_label(source);
    let entry = ctx
        .lifecycle
        .entry_for(source, false)
        .ok_or_else(|| format!("本机找不到 {} 命令", source_name(source)))?
        .clone();
    let repository = ctx.service.repository().to_path_buf();
    let adapter_id = entry.id.clone();
    let spec = tokio::task::spawn_blocking(move || {
        if entry.profile {
            LaunchSpec::profile_new(source, adapter_id, &repository)
                .and_then(|spec| spec.with_choice(model, effort, service_tier))
        } else {
            LaunchSpec::new(source, adapter_id, &repository)
        }
    })
    .await
    .map_err(|_| "启动参数校验任务异常退出".to_owned())?
    .map_err(|error| format!("仓库目录不能作为 {label} 会话的工作目录：{error}"))?;
    let request_id = format!("bug-report-{}", report.report_id);
    let record = ctx
        .lifecycle
        .create(request_id, spec)
        .await
        .map_err(|error| format!("{label} 会话启动失败：{error}"))?;
    if record.state() != State::Running || record.cancel_requested() {
        return Err(format!(
            "{label} 会话未进入运行状态：{:?}{}",
            record.state(),
            record
                .failure()
                .map(|failure| format!("（{failure:?}）"))
                .unwrap_or_default()
        ));
    }
    let title = report.prompt.lines().next().unwrap_or("BUG:");
    ctx.service
        .note_worker(record.record_id(), &report.report_id, title);
    let declared_sid = record.declared_sid().map(str::to_owned);
    let worker = json!({
        "name": record.host_name(), "source": source_name(source), "sid": declared_sid,
        "cwd": record.spec().cwd(), "token": declared_sid.clone().unwrap_or_else(|| record.launch_id().to_owned()),
        "title": title, "kind": "bug-report",
        "report_id": report.report_id,
        "record_id": record.record_id(), "launch_id": record.launch_id(),
        "instance_id": record.instance_id(), "profile": record.spec().adapter_id(), "cols": cols, "rows": rows,
    });
    let launched_at = SystemTime::now();
    update_manifest(
        &report.path,
        json!({"status": "starting", "tmux": record.host_name(), "worker": worker,
            "worker_source": source_name(source),
            "launched_at": crate::audit::query::rfc3339(launched_at)}),
    )
    .map_err(|error| format!("无法更新 manifest.json：{error}"))?;
    ctx.audit(
        "bug_report.worker_started",
        "info",
        &report.report_id,
        json!({"report_id": report.report_id, "tmux": record.host_name(),
            "record_id": record.record_id(), "cwd": record.spec().cwd(), "source": source_name(source)}),
    );
    let uid = format!("tmux:{}", record.host_name());
    let identity = conversations
        .identity(&draft_uid)
        .await
        .map_err(|e| e.message)?;
    conversations
        .store
        .link(&format!("launch:{}", record.record_id()), &identity.key)
        .map_err(|e| e.message)?;
    let previous = conversations.store.draft(&identity.key);
    if draft_revision.is_some_and(|revision| revision != previous.revision) {
        return Err("草稿已被另一页面修改；诊断已保存，未发送".into());
    }
    let request_id = format!("report-send:{}", report.report_id);
    let original = std::fs::read_to_string(report.path.join("description.md"))
        .map_err(|e| format!("报告正文读取失败：{e}"))?;
    let mut value = previous.value.clone();
    if !value.is_object() {
        value = json!({"text":original.trim_end(),"attachments":[],"quotes":[]});
    }
    value["session"] = worker.clone();
    value["session"]["uid"] = json!(uid);
    value["report_prompt"] = json!(report.prompt);
    value["requestId"] = json!(request_id);
    value["report_text"] = value["text"].clone();
    value["requestText"] = json!(serde_json::to_string(&json!({
        "text":value["text"],
        "attachments":value["attachments"].as_array().into_iter().flatten()
            .filter(|a| a["uploaded"]["upload_id"].is_string())
            .map(|a| json!({"upload_id":a["uploaded"]["upload_id"],"number":a["number"]})).collect::<Vec<_>>(),
        "quotes":value["quotes"].as_array().cloned().unwrap_or_default()
    })).map_err(|e| e.to_string())?);
    let draft = conversations
        .store
        .save(&identity.key, previous.revision, value)
        .map_err(|e| e.message)?;
    let input = crate::conversation::SendInput {
        uid,
        name: record.host_name().into(),
        request_id,
        text: draft.value["text"].as_str().unwrap_or("").into(),
        draft_revision: Some(draft.revision),
        // Report attachments were already published when freezing diagnostics.
        attachments: draft.value["attachments"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|a| a["uploaded"]["upload_id"].is_string())
            .map(|a| json!({"upload_id":a["uploaded"]["upload_id"],"number":a["number"]}))
            .collect(),
        quotes: draft.value["quotes"]
            .as_array()
            .cloned()
            .unwrap_or_default(),
        lease: None,
        _build: String::new(),
    };
    let report_id = report.report_id.clone();
    let prompt = report.prompt.clone();
    let context = ctx.clone();
    tokio::spawn(async move {
        let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
        let result = loop {
            if context.shutdown.is_cancelled() {
                break Err("服务正在关闭，输入保留".to_owned());
            }
            match conversations
                .send_with_prompt(input.clone(), Some(prompt.clone()))
                .await
            {
                Ok(value) => break Ok(value),
                Err(error)
                    if (crate::conversation::transient_input_error(error.code)
                        || error.code == "cli_not_ready")
                        && tokio::time::Instant::now() < deadline =>
                {
                    // A just-launched Codex often paints a banner before the
                    // composer; that is unknown, not empty-starting. Keep
                    // polling until READY_TIMEOUT. Known menus stay blocked.
                    tokio::time::sleep(POLL).await;
                }
                Err(error) => break Err(error.message),
            }
        };
        if let Err(message) = &result {
            conversations
                .report_startup_failed(&input.uid, &input.request_id, message.clone())
                .await;
        }
        let status = match result {
            Ok(value) => json!({"status":"submitted", "submission":value,
                "injection":{"origin":PAGE,"submitted_at":now_text(),"basis":"SEND"}}),
            Err(message) => json!({"status":"failed", "error":message,
                "injection":{"origin":PAGE,"basis":"SEND","draft_retained":true}}),
        };
        context.audit("bug_report.worker_submission", "info", &report_id, status);
    });
    Ok(worker)
}
