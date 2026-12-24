use super::{
    Command, FIFO_DEFERRED, LaunchSettings, Live, STEER_DEFERRED, Steer, Turn, TurnRequest,
    actions, capabilities, choice, echo, flush_dirty_publish, host_key,
    insert_before_pending_users, is_control_input, log_step, log_turn, project_frame, transcript,
    transport::{Native, ProcessConfig},
    write_binding, write_settings,
};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(super) struct Runtime {
    pub(super) native: Option<Native>,
    pub(super) transcript: transcript::Pending,
}

async fn admit_turn(
    process: &Arc<ProcessConfig>,
    live: &Live,
    input: Value,
    shutdown: &CancellationToken,
) -> Result<(Option<Turn>, Value), String> {
    let request = {
        let data = live.data.lock().unwrap();
        let request =
            choice(&input, "request_id").unwrap_or_else(|| format!("local:{}", data.seq + 1));
        if let Some(receipt) = data.receipts.get(&request) {
            return Ok((None, receipt.clone()));
        }
        request
    };
    let content = input["text"].as_str().ok_or("agy_sdk_missing_text")?;
    // Check when the serialized actor is ready to deliver, before persisting
    // its acceptance. A queued turn may wait behind another native operation.
    tokio::select! {
        biased;
        _ = shutdown.cancelled() => return Err("agy_sdk_shutdown".into()),
        _ = live.stop.cancelled() => return Err("agy_sdk_stopped".into()),
        checked = process.check_available(live.sid.clone()) => checked?,
    }
    let mut data = live.data.lock().unwrap();
    let launch = LaunchSettings::requested(&data, &input);
    let mut turn = Turn {
        id: request.clone(),
        text: content.to_owned(),
        model: launch.model,
        effort: launch.effort,
        mode: launch.mode,
        recovering: false,
        persistent: true,
        runtime_id: request.clone(),
        stdout_offset: 0,
        idle_checkpoint: false,
        rewound_foreground: None,
        first_native_step: None,
        continuation_launch: None,
    };
    if let Some(runtime) = &data.runtime
        && runtime.model == turn.model
        && runtime.effort == turn.effort
        && runtime.mode == turn.mode
    {
        turn.runtime_id = runtime.runtime_id.clone();
        turn.stdout_offset = runtime.stdout_offset;
    }
    let carryover: Vec<Steer> = if turn.runtime_id.is_empty() {
        Vec::new()
    } else {
        data.steers
            .iter()
            .filter(|steer| {
                data.items.iter().any(|item| {
                    item["role"] == "user"
                        && item["request_id"] == steer.id
                        && item["native_id"].is_null()
                        && item["status"] != "unknown"
                })
            })
            .cloned()
            .collect()
    };
    write_settings(
        process.adapter_dir.as_deref(),
        &live.sid,
        &LaunchSettings::for_turn(&turn),
    )?;
    write_binding(
        process.adapter_dir.as_deref(),
        &live.sid,
        &live.cwd,
        &turn,
        &carryover,
    )?;
    if turn.runtime_id.is_empty() {
        for idx in 0..data.items.len() {
            let item = &data.items[idx];
            if item["role"] == "user" && is_control_input(item) && item["native_id"].is_null() {
                data.items.edit_metadata(idx)["status"] = json!("unknown");
            }
        }
    }
    let receipt = json!({"accepted":true,"sdkhost":process.host_dir.is_some(),"request_id":request,"session_id":live.sid,"capabilities":capabilities()});
    data.steers = carryover;
    data.model = turn.model.clone();
    data.effort = turn.effort.clone();
    data.mode = turn.mode.clone();
    data.items.push(json!({"id":format!("agy:request:{request}"),"role":"user","content":content,"request_id":request,"status":"queued","received_at":crate::sdk_message_time::now()}));
    data.receipts.insert(request, receipt.clone());
    data.outstanding += 1;
    data.closed = false;
    data.error = None;
    data.error_kind = None;
    live.publish(&mut data);
    Ok((Some(turn), receipt))
}

pub(super) async fn actor(
    process: Arc<ProcessConfig>,
    live: Arc<Live>,
    mut receiver: mpsc::UnboundedReceiver<Command>,
    shutdown: CancellationToken,
) {
    let mut pending = std::collections::VecDeque::new();
    let mut runtime = Runtime::default();
    loop {
        if shutdown.is_cancelled() || live.stop.is_cancelled() {
            break;
        }
        let command = if let Some(turn) = pending.pop_front() {
            Some(Command::Turn(turn))
        } else {
            tokio::select! {
                _ = shutdown.cancelled() => None,
                _ = live.stop.cancelled() => None,
                command = receiver.recv() => command,
                line = async {
                    match runtime.native.as_mut() {
                        Some(native) => native.next_line().await,
                        None => std::future::pending().await,
                    }
                } => {
                    let mut next = Some(line);
                    let mut coalesced = 0usize;
                    let mut dirty_publish = false;
                    while let Some(line) = next.take() {
                        match line {
                            Ok(Some(line)) => {
                                let turn = live.data.lock().unwrap().runtime.clone();
                                if let Some(turn) = turn
                                    && turn.rewound_foreground.is_none()
                                    && let Ok(event) = serde_json::from_str::<Value>(&line)
                                    && runtime.native.as_ref().unwrap().check_event(&event).is_ok()
                                {
                                    if event["event"] == "step_update" {
                                        let step = &event["step_update"];
                                        let will_refresh_transcript = !runtime.transcript.is_empty()
                                            || (matches!(
                                                step["step_type"].as_str(),
                                                Some(
                                                    "user_input"
                                                        | "agent_response"
                                                        | "system_message"
                                                        | "error_message"
                                                )
                                            ) && step["state"] == "DONE");
                                        let (received_at, has_more) = {
                                            let native = runtime.native.as_ref().unwrap();
                                            log_step(&live, &turn, native, step, true);
                                            (native.received_at.clone(), native.has_buffered_line())
                                        };
                                        let defer_publish = coalesced + 1 < 64
                                            && !will_refresh_transcript
                                            && has_more;
                                        project_frame(
                                            &process,
                                            &live,
                                            &turn,
                                            step,
                                            received_at,
                                            !defer_publish,
                                        )
                                        .await;
                                        dirty_publish = defer_publish;
                                        runtime.transcript.observe(step);
                                        runtime.transcript.refresh(&process, &live, &turn).await;
                                    } else if event["event"] == "result" {
                                        flush_dirty_publish(&live, &mut dirty_publish);
                                        echo::refresh(&process, &live, &turn).await;
                                        runtime.transcript.refresh(&process, &live, &turn).await;
                                        let value = &event["result"];
                                        let status = value["status"].as_str().unwrap_or("INVALID");
                                        let evidence = transcript::conflicting_result(
                                            &process,
                                            &live,
                                            &turn.id,
                                            value,
                                        )
                                        .await;
                                        let conflict = evidence["conflict"] == true;
                                        let historical_error = evidence["historical_error"] == true;
                                        let retried_error = evidence["retried_error"] == true;
                                        let recovered_ok = status == "SUCCESS"
                                            || historical_error
                                            || retried_error;
                                        log_turn(
                                            "warn",
                                            "agy.sdk.idle_result",
                                            &live,
                                            &turn,
                                            json!({
                                                "native_pid": runtime.native.as_ref().unwrap().pid(),
                                                "stdout_offset": runtime.native.as_ref().unwrap().stdout_offset,
                                                "success": status == "SUCCESS",
                                                "conflict": conflict,
                                                "historical_error": historical_error,
                                                "retried_error": retried_error,
                                                "effective_status": if recovered_ok { "SUCCESS" } else { "ERROR" },
                                                "error_present": value["error"].is_string(),
                                                "evidence": evidence
                                            }),
                                        );
                                        if historical_error {
                                            live.diagnostic(format!(
                                                "\nAgy idle result.status=ERROR (prior turn; current native response completed): {}\n",
                                                process.redact(value["error"].as_str().unwrap_or_default())
                                            ));
                                        } else if retried_error {
                                            live.diagnostic(format!(
                                                "\nAgy idle result.status=ERROR (transient API retry recovered; current native response completed): {}\n",
                                                process.redact(value["error"].as_str().unwrap_or_default())
                                            ));
                                        } else if conflict {
                                            live.diagnostic(format!(
                                                "\nAgy idle result.status=ERROR: {}\n",
                                                process.redact(value["error"].as_str().unwrap_or_default())
                                            ));
                                        }
                                        let mut data = live.data.lock().unwrap();
                                        if value["usage"].is_object() {
                                            data.usage = value["usage"].clone();
                                        }
                                        if conflict {
                                            data.error = Some(
                                                "agy_sdk_result_conflict: 输入已被原生读取，中断后已有完整回复，但原生最终回执仍报告旧中断；请核对会话结果，不要直接重发。"
                                                    .into(),
                                            );
                                            data.error_kind = Some("uncertain");
                                        } else if !recovered_ok {
                                            let detail = value["error"]
                                                .as_str()
                                                .filter(|text| !text.trim().is_empty())
                                                .unwrap_or("原生后台任务失败");
                                            data.error = Some(format!(
                                                "agy_sdk_native_{status}: {}",
                                                process.redact(detail)
                                            ));
                                            data.error_kind = Some("turn");
                                        }
                                        live.publish(&mut data);
                                    }
                                    let runtime_native_offset =
                                        runtime.native.as_ref().unwrap().stdout_offset;
                                    if let Some(runtime) = live.data.lock().unwrap().runtime.as_mut()
                                    {
                                        runtime.stdout_offset = runtime_native_offset;
                                    }
                                }
                                coalesced += 1;
                                if coalesced < 64
                                    && runtime
                                        .native
                                        .as_ref()
                                        .is_some_and(Native::has_buffered_line)
                                {
                                    next = Some(runtime.native.as_mut().unwrap().next_line().await);
                                }
                            }
                            ended @ (Ok(None) | Err(_)) => {
                                flush_dirty_publish(&live, &mut dirty_publish);
                                let mut native = runtime.native.take().unwrap();
                                let status = match native.exit_status().await {
                                    Ok(Some(status)) => status.to_string(),
                                    Ok(None) => "原生进程尚未退出".into(),
                                    Err(error) => process.redact(&error),
                                };
                                let reason = match ended {
                                    Err(error) => format!(
                                        "读取原生输出失败：{}",
                                        process.redact(&error.to_string())
                                    ),
                                    _ => "原生输出已结束".into(),
                                };
                                let error = format!(
                                    "agy_sdk_runtime_closed: {reason}（{status}）；下次发送将启动同一会话的新运行实例。"
                                );
                                live.diagnostic(native.diagnostics().await);
                                let mut data = live.data.lock().unwrap();
                                data.runtime = None;
                                data.closed = true;
                                data.diagnostics.push_str(&format!("\n{error}\n"));
                                // EOF describes the runtime, not the completed turn.
                                // In particular, replaying an old exited host must
                                // retain its conflicting-result evidence and kind.
                                if data.error.is_none() {
                                    data.error = Some(error);
                                    data.error_kind = Some("transport");
                                }
                                live.publish(&mut data);
                            }
                        }
                    }
                    flush_dirty_publish(&live, &mut dirty_publish);
                    continue;
                }
                _ = tokio::time::sleep(std::time::Duration::from_millis(350)), if !runtime.transcript.is_empty() || echo::pending(&live, None) => {
                    let turn = live.data.lock().unwrap().runtime.clone();
                    if let Some(turn) = turn {
                        echo::refresh(&process, &live, &turn).await;
                        runtime.transcript.refresh(&process, &live, &turn).await;
                    }
                    continue;
                }
            }
        };
        let Some(command) = command else {
            break;
        };
        match command {
            Command::History(method, input, reply) => {
                let result = actions::execute(
                    &process,
                    &live,
                    &mut runtime,
                    &method,
                    &input,
                    shutdown.clone(),
                )
                .await;
                let _ = reply.send(result);
            }
            Command::Rename(title, reply) => {
                let result = async {
                    if let Some(native) = runtime.native.as_mut() {
                        native.rename(&title).await?;
                    } else {
                        let (model, effort, mode) = {
                            let data = live.data.lock().unwrap();
                            (data.model.clone(), data.effort.clone(), data.mode.clone())
                        };
                        let mut native = Native::start(
                            process.clone(),
                            Some(&live.sid),
                            std::path::Path::new(&live.cwd),
                            model.as_deref(),
                            effort.as_deref(),
                            mode.as_deref(),
                            shutdown.clone(),
                            None,
                        )
                        .await?;
                        let result = native.rename(&title).await;
                        let closed = native.close(shutdown.clone()).await;
                        result?;
                        live.diagnostic(closed?);
                    }
                    Ok(json!({"renamed":true,"session_id":live.sid,"title":title}))
                }
                .await;
                let _ = reply.send(result);
            }
            Command::Steer(steer, _, reply) => {
                let _ = reply.send(Err(if steer.fifo {
                    FIFO_DEFERRED.into()
                } else {
                    "agy_sdk_idle: 当前回合已结束，未发送引导；请重新发送。".into()
                }));
            }
            Command::Interrupt(_, reply) => {
                let _ = reply.send(Err("agy_sdk_idle".into()));
            }
            Command::Turn(request) => {
                let mut turn = match request {
                    TurnRequest::Submit(input, reply) => {
                        match admit_turn(&process, &live, input, &shutdown).await {
                            Ok((turn, receipt)) => {
                                let _ = reply.send(Ok(receipt));
                                let Some(turn) = turn else { continue };
                                turn
                            }
                            Err(error) => {
                                let _ = reply.send(Err(error));
                                continue;
                            }
                        }
                    }
                    TurnRequest::Recover(turn) => turn,
                };
                {
                    let mut data = live.data.lock().unwrap();
                    data.active = Some(turn.id.clone());
                    data.closed = false;
                    data.rewound_foreground = turn.rewound_foreground.clone();
                    data.active_launch = Some(LaunchSettings::active_for_turn(&turn));
                    data.foreground_idle = false;
                    data.cancelling = false;
                    data.error = None;
                    data.error_kind = None;
                    data.compact = Value::Null;
                    if let Some(idx) = data
                        .items
                        .iter()
                        .rposition(|item| item["request_id"] == turn.id && item["role"] == "user")
                    {
                        data.items.edit_metadata(idx)["status"] = json!("running");
                    }
                    live.publish(&mut data);
                }
                let outcome = execute(
                    &process,
                    &live,
                    &mut turn,
                    &mut receiver,
                    &mut pending,
                    &mut runtime,
                    shutdown.clone(),
                )
                .await;
                let mut data = live.data.lock().unwrap();
                let conflict = outcome
                    .as_ref()
                    .is_err_and(|error| error.starts_with("agy_sdk_result_conflict:"));
                let retained = reusable_result(&outcome) && turn.persistent;
                log_turn(
                    if outcome.is_ok() { "info" } else { "warn" },
                    "agy.sdk.turn_finished",
                    &live,
                    &turn,
                    json!({"success":outcome.is_ok(),"conflict":conflict,
                        "runtime_retained":retained && runtime.native.is_some(),
                        "stopping":live.stop.is_cancelled(),"shutdown":shutdown.is_cancelled()}),
                );
                data.runtime = if retained {
                    runtime.native.as_ref().map(|native| {
                        let mut runtime = turn.clone();
                        runtime.stdout_offset = native.stdout_offset;
                        runtime
                    })
                } else {
                    None
                };
                data.active = None;
                data.rewound_foreground = None;
                data.active_launch = None;
                if !retained || runtime.native.is_none() {
                    data.foreground_idle = false;
                    data.closed = true;
                }
                data.cancel_pending = false;
                data.cancel_error = None;
                data.cancelling = false;
                data.outstanding = data.outstanding.saturating_sub(1);
                if let Some(idx) = data
                    .items
                    .iter()
                    .rposition(|item| item["request_id"] == turn.id && item["role"] == "user")
                {
                    data.items.edit_metadata(idx)["status"] = json!(if outcome.is_ok() {
                        "completed"
                    } else if conflict {
                        "unknown"
                    } else {
                        "failed"
                    });
                }
                if !retained || runtime.native.is_none() {
                    for idx in 0..data.items.len() {
                        let item = &data.items[idx];
                        if item["role"] == "user"
                            && is_control_input(item)
                            && item["native_id"].is_null()
                        {
                            data.items.edit_metadata(idx)["status"] = json!("unknown");
                        }
                    }
                }
                data.last_turn = json!({"id":turn.id,"status":match &outcome {
                    Ok(()) => "completed",
                    Err(error) if error.starts_with("agy_sdk_interrupted") || error.starts_with("agy_sdk_native_INTERRUPTED") || error.starts_with("agy_sdk_native_CANCELED") => "interrupted",
                    Err(_) if conflict => "unknown",
                    Err(_) => "failed",
                }});
                if let Err(error) = outcome {
                    data.error_kind = Some(if conflict {
                        "uncertain"
                    } else if error.starts_with("agy_sdk_interrupted")
                        || error.starts_with("agy_sdk_native_INTERRUPTED")
                        || error.starts_with("agy_sdk_native_CANCELED")
                    {
                        "interrupted"
                    } else if error.starts_with("agy_sdk_native_") {
                        "turn"
                    } else {
                        "transport"
                    });
                    data.error = Some(error.clone());
                    if !conflict {
                        data.items.push(json!({"id":format!("agy:error:{}",turn.id),"role":"system","content":error,"error":true,"received_at":crate::sdk_message_time::now()}));
                    }
                }
                live.publish(&mut data);
            }
        }
        if shutdown.is_cancelled() || live.stop.is_cancelled() {
            break;
        }
    }
    if shutdown.is_cancelled() {
        return;
    }
    if let Some(mut native) = runtime.native {
        native.terminate().await;
    }
    let mut data = live.data.lock().unwrap();
    if data.outstanding > 0 {
        data.error_kind = Some("transport");
        data.error = Some("agy_sdk_shutdown: 已接受工作未完成，不会自动重放。".into());
    }
    data.outstanding = 0;
    data.active = None;
    live.publish(&mut data);
}

// A valid ERROR receipt ends a turn, not the persistent CLI. Keep its binding
// as well as its process so the next explicit input uses the same runtime.
// Native turn cancellation also retains its runtime. Protocol failures and
// unknown result statuses still take the cleanup path.
fn reusable_result(outcome: &Result<(), String>) -> bool {
    outcome.is_ok()
        || outcome.as_ref().is_err_and(|error| {
            error.starts_with("agy_sdk_result_conflict:")
                || error.starts_with("agy_sdk_native_ERROR:")
                || error.starts_with("agy_sdk_interrupted:")
                || error.starts_with("agy_sdk_native_CANCELED:")
                || error.starts_with("agy_sdk_native_INTERRUPTED:")
        })
}

async fn execute(
    process: &Arc<ProcessConfig>,
    live: &Arc<Live>,
    turn: &mut Turn,
    receiver: &mut mpsc::UnboundedReceiver<Command>,
    pending: &mut std::collections::VecDeque<TurnRequest>,
    runtime: &mut Runtime,
    shutdown: CancellationToken,
) -> Result<(), String> {
    let Runtime {
        native: slot,
        transcript,
    } = runtime;
    log_turn(
        "info",
        "agy.sdk.turn_started",
        live,
        turn,
        json!({"persistent":turn.persistent,"replay_offset":turn.stdout_offset,
            "runtime_attached":slot.is_some()}),
    );
    if turn.recovering {
        process.check_available(live.sid.clone()).await?;
    }
    let runtime = if turn.runtime_id.is_empty() {
        &turn.id
    } else {
        &turn.runtime_id
    };
    let key = host_key(&live.sid, runtime);
    if slot
        .as_ref()
        .is_some_and(|native| native.key.as_deref() != Some(&key))
    {
        let mut previous = slot.take().unwrap();
        previous.close_input().await?;
        match tokio::time::timeout(
            std::time::Duration::from_secs(5),
            previous.finish(shutdown.clone()),
        )
        .await
        {
            Ok(result) => {
                result?;
            }
            Err(_) => {
                previous.terminate().await;
                return Err("agy_sdk_settings_close_timeout".into());
            }
        }
    }
    if slot.is_none() {
        *slot = Some(
            Native::start(
                process.clone(),
                Some(&live.sid),
                std::path::Path::new(&live.cwd),
                turn.model.as_deref(),
                turn.effort.as_deref(),
                turn.mode.as_deref(),
                shutdown.clone(),
                Some((&key, turn.recovering, turn.stdout_offset)),
            )
            .await?,
        );
        live.observe_init_model(slot.as_ref().unwrap().model.clone(), turn.recovering);
    }
    let native = slot.as_mut().unwrap();
    if turn.recovering && turn.idle_checkpoint {
        return Ok(());
    }
    if !turn.recovering {
        turn.first_native_step = echo::first_native_step(process, live).await;
        if turn.first_native_step.is_some() {
            let data = live.data.lock().unwrap();
            // A newer admission may already own the durable binding.
            if data.outstanding == 1
                && let Err(error) = write_binding(
                    process.adapter_dir.as_deref(),
                    &live.sid,
                    &live.cwd,
                    turn,
                    &data.steers,
                )
            {
                log_turn(
                    "warn",
                    "agy.sdk.echo_binding_failed",
                    live,
                    turn,
                    json!({"error":error}),
                );
            }
        }
    }
    let mut process_finished = false;
    let mut interrupt_reply: Option<oneshot::Sender<Result<Value, String>>> = None;
    let outcome = async {
        tokio::select! {
            _ = shutdown.cancelled() => { return Err("agy_sdk_shutdown".into()); }
            sent = native.send(&turn.text, if turn.persistent { &turn.id } else { "input" }) => sent?,
        }
        log_turn(
            "info",
            "agy.sdk.input_written",
            live,
            turn,
            json!({
                "native_pid": native.pid(),
                "stdout_offset": native.stdout_offset,
                "persistent": turn.persistent,
                "input_bytes": turn.text.len()
            }),
        );
        // Preserve EOF completion only for bindings created before persistent runtimes.
        if !turn.persistent {
            native.close_input().await?;
        }
        let mut result = None;
        let mut foreground = live
            .data
            .lock()
            .unwrap()
            .foreground_request()
            .unwrap_or(&turn.id)
            .to_owned();
        let mut cancelled = native.cancelled_request(&turn.id, &foreground);
        if cancelled.as_deref() == Some(&foreground) {
            let mut data = live.data.lock().unwrap();
            data.cancelling = true;
            live.publish(&mut data);
        }
        let mut saw_assistant = false;
        loop {
            // A successful pipe write can precede the native invocation. Connect
            // can acknowledge CancelCascadeInvocation even in that gap.
            let deferred_ready = {
                let data = live.data.lock().unwrap();
                data.cancel_pending && data.consumed(&foreground)
            };
            if interrupt_reply.is_some() || deferred_ready {
                let answer = native.interrupt(&turn.id, &foreground).await;
                log_turn(
                    "info",
                    "agy.sdk.interrupt",
                    live,
                    turn,
                    json!({
                        "native_pid": native.pid(),
                        "method": "CancelCascadeInvocation",
                        "kill_background_tasks": false,
                        "sent": answer.is_ok(),
                        "interrupt_request_id": foreground,
                        "stdout_offset": native.stdout_offset
                    }),
                );
                {
                    let mut data = live.data.lock().unwrap();
                    data.cancel_pending = false;
                    data.cancel_error = answer.as_ref().err().cloned();
                    if answer.is_ok() {
                        cancelled = Some(foreground.clone());
                        data.cancelling = true;
                        data.foreground_idle = false;
                        data.diagnostics.push_str("\n原生已接受当前前台任务的取消请求。子代理和后台任务继续运行，前台空闲后可继续发送。\n");
                    }
                    live.publish(&mut data);
                }
                if let Some(reply) = interrupt_reply.take() {
                    let _ = reply
                        .send(answer.map(|()| json!({"interrupted":true,"session_id":live.sid})));
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_millis(350)), if !transcript.is_empty() || echo::pending(live, Some(turn)) => {
                    echo::refresh(process, live, turn).await;
                    saw_assistant |= transcript.refresh(process, live, turn).await;
                }
                _ = shutdown.cancelled() => { return Err("agy_sdk_shutdown".into()); }
                _ = live.stop.cancelled() => { native.terminate().await; return Err("agy_sdk_stopped".into()); }
                command = receiver.recv() => match command {
                    Some(Command::Turn(turn)) => pending.push_back(turn),
                    Some(Command::Steer(mut steer, fifo_input, reply)) => {
                        if let Some(existing) = live.data.lock().unwrap().steer_outcomes.get(&steer.id).cloned() {
                            let _ = reply.send(existing);
                            continue;
                        }
                        let mut continuation_launch = None;
                        let mut previous_model = None;
                        if let Some(input) = fifo_input {
                            let ready = {
                                let data = live.data.lock().unwrap();
                                data.foreground_idle
                                    && !data.cancel_pending
                                    && LaunchSettings::requested(&data, &input)
                                        .can_continue_from(&LaunchSettings::active_for_turn(turn))
                            };
                            if !ready {
                                let _ = reply.send(Err(FIFO_DEFERRED.into()));
                                continue;
                            }
                            if !native.foreground_idle().await {
                                let mut data = live.data.lock().unwrap();
                                if data.foreground_idle {
                                    data.foreground_idle = false;
                                    live.publish(&mut data);
                                }
                                let _ = reply.send(Err(FIFO_DEFERRED.into()));
                                continue;
                            }
                            // Settings may change while the foreground RPC is in flight.
                            let data = live.data.lock().unwrap();
                            let selected = LaunchSettings::requested(&data, &input);
                            if !selected.can_continue_from(&LaunchSettings::active_for_turn(turn)) {
                                let _ = reply.send(Err(FIFO_DEFERRED.into()));
                                continue;
                            }
                            previous_model = data.model.clone();
                            continuation_launch = Some(selected);
                        } else {
                            let (pending, cancelling, idle, settings_pending) = {
                                let data = live.data.lock().unwrap();
                                (
                                    data.cancel_pending,
                                    data.cancelling,
                                    data.foreground_idle,
                                    data.launch_change_pending(),
                                )
                            };
                            if settings_pending {
                                let _ = reply.send(Err(STEER_DEFERRED.into()));
                                continue;
                            }
                            if pending || (cancelling && (!idle || !native.foreground_idle().await)) {
                                let _ = reply.send(Err("agy_sdk_cancelling: 当前回合正在停止，无法发送引导。".into()));
                                continue;
                            }
                            steer.after_cancel = cancelling;
                        }
                        let active_launch = LaunchSettings::active_for_turn(turn);
                        let model = continuation_launch
                            .as_ref()
                            .and_then(|selected| selected.model.clone())
                            .or(active_launch.model)
                            .or_else(|| live.data.lock().unwrap().observed_model.clone());
                        let answer = native.steer(&steer.id, &steer.text, model.as_deref()).await;
                        log_turn(
                            if answer.is_ok() { "info" } else { "warn" },
                            "agy.sdk.steer",
                            live,
                            turn,
                            json!({
                                "native_pid": native.pid(),
                                "steer_id": steer.id,
                                "method": "SendUserCascadeMessage",
                                "sent": answer.is_ok(),
                                "fifo": steer.fifo,
                                "stdout_offset": native.stdout_offset,
                                "input_bytes": steer.text.len()
                            }),
                        );
                        let outcome = match answer {
                            Ok(()) => {
                                if let Some(selected) = continuation_launch {
                                    turn.continuation_launch = Some(selected);
                                }
                                let receipt = json!({"accepted":true,"queued":true,"sdkhost":process.host_dir.is_some(),
                                    "request_id":steer.id,"session_id":live.sid,"consumption":"unverified","capabilities":capabilities()});
                                {
                                    let mut data = live.data.lock().unwrap();
                                    data.foreground_idle = false;
                                    let active = LaunchSettings::active_for_turn(turn);
                                    // Like ordinary turns, a FIFO model choice becomes the
                                    // default unless settings changed during the native call.
                                    let model_changed = steer.fifo && data.model == previous_model && data.model != active.model;
                                    if model_changed {
                                        data.model = active.model.clone();
                                    }
                                    data.active_launch = Some(active);
                                    if steer.fifo || steer.after_cancel {
                                        foreground = steer.id.clone();
                                        data.cancelling = false;
                                        data.cancel_error = None;
                                    }
                                    data.items.push(steer.item());
                                    data.steers.push(steer.clone());
                                    data.receipts.insert(steer.id.clone(), receipt.clone());
                                    data.steer_outcomes.insert(steer.id.clone(), Ok(receipt.clone()));
                                    if let Err(error) = write_binding(
                                        process.adapter_dir.as_deref(), &live.sid, &live.cwd, turn, &data.steers,
                                    ) {
                                        log_turn("warn", "agy.sdk.steer_binding_failed", live, turn, json!({"steer_id":steer.id,"error":error}));
                                    }
                                    if model_changed {
                                        let settings = LaunchSettings::requested(&data, &Value::Null);
                                        if let Err(error) = write_settings(process.adapter_dir.as_deref(), &live.sid, &settings) {
                                            log_turn("warn", "agy.sdk.steer_settings_failed", live, turn, json!({"error":error}));
                                        }
                                    }
                                    live.publish(&mut data);
                                }
                                Ok(receipt)
                            }
                            Err(error) => {
                                live.data.lock().unwrap().steer_outcomes.insert(steer.id.clone(), Err(error.clone()));
                                Err(error)
                            }
                        };
                        let _ = reply.send(outcome);
                    }
                    Some(Command::History(method, input, reply)) => {
                        let result = if method == "revert" {
                            actions::revert_foreground(process, live, native, turn, transcript, &foreground, &input).await
                        } else {
                            Err(actions::history_busy(&live.data.lock().unwrap()))
                        };
                        let _ = reply.send(result);
                    }
                    Some(Command::Rename(title, reply)) => {
                        let result = native
                            .rename(&title)
                            .await
                            .map(|()| json!({"renamed":true,"session_id":live.sid,"title":title}));
                        let _ = reply.send(result);
                    }
                    Some(Command::Interrupt(request, reply)) => {
                        let mut data = live.data.lock().unwrap();
                        if request != foreground || data.foreground_idle {
                            let _ = reply.send(Err("agy_sdk_idle".into()));
                        } else if cancelled.as_deref() == Some(&foreground) {
                            let _ = reply.send(Ok(json!({"interrupted":true,"session_id":live.sid})));
                        } else if data.consumed(&foreground) {
                            interrupt_reply = Some(reply);
                        } else {
                            if !data.cancel_pending {
                                data.cancel_pending = true;
                                live.publish(&mut data);
                            }
                            let _ = reply.send(Ok(json!({"interrupted":false,"pending":true,"session_id":live.sid})));
                        }
                    }
                    None => {
                        native.terminate().await;
                        return Err("agy_sdk_shutdown".into());
                    }
                },
                line = native.next_line() => {
                    let mut next = Some(line);
                    let mut coalesced = 0usize;
                    let mut dirty_publish = false;
                    let mut eof_closed = false;
                    while let Some(line) = next.take() {
                        let line = match line {
                            Ok(Some(line)) => line,
                            Ok(None) => {
                                flush_dirty_publish(live, &mut dirty_publish);
                                log_turn(
                                    "info",
                                    "agy.sdk.output_closed",
                                    live,
                                    turn,
                                    json!({
                                        "native_pid": native.pid(),
                                        "stdout_offset": native.stdout_offset,
                                        "result_seen": result.is_some()
                                    }),
                                );
                                eof_closed = true;
                                break;
                            }
                            Err(error) => {
                                flush_dirty_publish(live, &mut dirty_publish);
                                log_turn(
                                    "warn",
                                    "agy.sdk.read_failed",
                                    live,
                                    turn,
                                    json!({
                                        "native_pid": native.pid(),
                                        "stdout_offset": native.stdout_offset,
                                        "io_kind": format!("{:?}", error.kind())
                                    }),
                                );
                                native.terminate().await;
                                return Err(format!("agy_sdk_read: {error}"));
                            }
                        };
                        let event: Value = match serde_json::from_str(&line) {
                            Ok(event) => event,
                            Err(_) => {
                                flush_dirty_publish(live, &mut dirty_publish);
                                native.terminate().await;
                                return Err("agy_sdk_invalid_ndjson".into());
                            }
                        };
                        if let Err(error) = native.check_event(&event) {
                            flush_dirty_publish(live, &mut dirty_publish);
                            native.terminate().await;
                            return Err(error);
                        }
                        match event["event"].as_str() {
                            Some("step_update") => {
                                let step = &event["step_update"];
                                log_step(live, turn, native, step, false);
                                if turn.rewound_foreground.is_none() {
                                    let will_refresh_transcript = !transcript.is_empty()
                                        || (matches!(
                                            step["step_type"].as_str(),
                                            Some(
                                                "user_input"
                                                    | "agent_response"
                                                    | "system_message"
                                                    | "error_message"
                                            )
                                        ) && step["state"] == "DONE");
                                    let defer_publish = coalesced + 1 < 64
                                        && !will_refresh_transcript
                                        && native.has_buffered_line();
                                    saw_assistant |= project_frame(
                                        process,
                                        live,
                                        turn,
                                        step,
                                        native.received_at.clone(),
                                        !defer_publish,
                                    )
                                    .await;
                                    dirty_publish = defer_publish;
                                    transcript.observe(step);
                                    saw_assistant |= transcript.refresh(process, live, turn).await;
                                } else {
                                    flush_dirty_publish(live, &mut dirty_publish);
                                    // The old stream can still send abandoned bodies. New
                                    // input evidence and conversation text come from SQLite
                                    // and the native transcript until this stream ends.
                                    echo::refresh(process, live, turn).await;
                                }
                            }
                            Some("result") => {
                                flush_dirty_publish(live, &mut dirty_publish);
                                echo::refresh(process, live, turn).await;
                                saw_assistant |= transcript.refresh(process, live, turn).await;
                                let value = &event["result"];
                                if value["usage"].is_object() {
                                    let mut data = live.data.lock().unwrap();
                                    data.usage = value["usage"].clone();
                                    live.publish(&mut data);
                                }
                                if turn.rewound_foreground.as_deref() == Some(&foreground) {
                                    return Ok(());
                                }
                                if turn.rewound_foreground.is_none()
                                    && !saw_assistant
                                    && value["response"]
                                        .as_str()
                                        .is_some_and(|text| !text.trim().is_empty())
                                {
                                    let mut data = live.data.lock().unwrap();
                                    insert_before_pending_users(
                                        &mut data.items,
                                        json!({"id":format!("agy:result:{}",turn.id),"role":"assistant","content":value["response"],"phase":"final","native":value,"received_at":native.received_at}),
                                    );
                                    live.publish(&mut data);
                                }
                                let status = value["status"].as_str().unwrap_or("INVALID");
                                let interrupted = cancelled.as_deref() == Some(&foreground);
                                // A delayed stream receipt can include output from
                                // several foreground invocations. Read its native
                                // evidence from the new input after a cancellation.
                                let result_request = if (cancelled.is_some()
                                    || turn.rewound_foreground.is_some())
                                    && !interrupted
                                    && live.data.lock().unwrap().consumed(&foreground)
                                {
                                    &foreground
                                } else {
                                    &turn.id
                                };
                                let evidence = transcript::conflicting_result(
                                    process,
                                    live,
                                    result_request,
                                    value,
                                )
                                .await;
                                let conflict = !interrupted && evidence["conflict"] == true;
                                let historical_error =
                                    !interrupted && evidence["historical_error"] == true;
                                let retried_error =
                                    !interrupted && evidence["retried_error"] == true;
                                let recovered_ok =
                                    status == "SUCCESS" || historical_error || retried_error;
                                log_turn(
                                    if status == "SUCCESS" { "info" } else { "warn" },
                                    "agy.sdk.result",
                                    live,
                                    turn,
                                    json!({
                                        "native_pid": native.pid(),
                                        "stdout_offset": native.stdout_offset,
                                        "status": match status { "SUCCESS" | "ERROR" | "INTERRUPTED" | "CANCELED" => status, _ => "INVALID" },
                                        "error_present": value["error"].is_string(),
                                        "response_bytes": value["response"].as_str().map(str::len).unwrap_or(0),
                                        "interrupted": interrupted,
                                        "saw_assistant": saw_assistant,
                                        "conflict": conflict,
                                        "historical_error": historical_error,
                                        "retried_error": retried_error,
                                        "effective_status": if recovered_ok { "SUCCESS" } else { "ERROR" },
                                        "evidence": evidence
                                    }),
                                );
                                if historical_error {
                                    live.diagnostic(format!(
                                        "\nAgy result.status=ERROR (prior turn; current native response completed): {}\n",
                                        process.redact(value["error"].as_str().unwrap_or_default())
                                    ));
                                } else if retried_error {
                                    live.diagnostic(format!(
                                        "\nAgy result.status=ERROR (transient API retry recovered; current native response completed): {}\n",
                                        process.redact(value["error"].as_str().unwrap_or_default())
                                    ));
                                }
                                if conflict {
                                    live.diagnostic(format!(
                                        "\nAgy result.status=ERROR: {}\n",
                                        process.redact(value["error"].as_str().unwrap_or_default())
                                    ));
                                    return Err(
                                        "agy_sdk_result_conflict: 输入已被原生读取，中断后已有完整回复，但原生最终回执仍报告旧中断；请核对会话结果，不要直接重发。"
                                            .into(),
                                    );
                                }
                                let detail = value["error"]
                                    .as_str()
                                    .filter(|text| !text.trim().is_empty())
                                    .unwrap_or(status);
                                result = Some(if recovered_ok {
                                    Ok(())
                                } else {
                                    Err(format!(
                                        "agy_sdk_native_{status}: {}",
                                        process.redact(detail)
                                    ))
                                });
                                if turn.persistent {
                                    if interrupted {
                                        return Err(
                                            "agy_sdk_interrupted: 已取消当前 Agy 回合；子代理、后台任务及运行时保留。"
                                                .into(),
                                        );
                                    }
                                    return result.take().unwrap();
                                }
                            }
                            _ => {
                                let mut data = live.data.lock().unwrap();
                                let id = format!("agy:event:{}:{}", turn.id, data.seq);
                                data.items.push(json!({"id":id,"role":"system","content":event.to_string(),"native":event,"received_at":native.received_at}));
                                live.publish(&mut data);
                                dirty_publish = false;
                            }
                        }
                        coalesced += 1;
                        if coalesced < 64 && native.has_buffered_line() {
                            next = Some(native.next_line().await);
                        }
                    }
                    flush_dirty_publish(live, &mut dirty_publish);
                    if eof_closed {
                        break;
                    }
                }
            }
        }
        let status = native.finish(shutdown.clone()).await?;
        process_finished = true;
        if cancelled.as_deref() == Some(&foreground) {
            return Err("agy_sdk_interrupted: 已通过原生接口取消当前 Agy 回合。".into());
        }
        match result {
            Some(outcome) => outcome.and_then(|()| {
                if status.success() {
                    Ok(())
                } else {
                    Err(format!("agy_sdk_exit: {status}"))
                }
            }),
            None => Err(format!(
                "agy_sdk_no_result: {status}; 已接受输入不会自动重发。"
            )),
        }
    }
    .await;
    if turn.persistent && !process_finished && reusable_result(&outcome) {
        // Hosted stderr is readable without closing the pipe. A direct child's
        // collector stays attached until exit; awaiting it here would abort it.
        if outcome.is_err() && process.host_dir.is_some() {
            live.diagnostic(native.diagnostics().await);
        }
        return outcome;
    }
    if outcome.is_err() && !process_finished && !shutdown.is_cancelled() {
        log_turn(
            "warn",
            "agy.sdk.terminate",
            live,
            turn,
            json!({
                "native_pid": native.pid(),
                "stdout_offset": native.stdout_offset,
                "reason": "turn_error",
                "stopping": live.stop.is_cancelled()
            }),
        );
        native.terminate().await;
    }
    live.diagnostic(native.diagnostics().await);
    if !shutdown.is_cancelled() {
        *slot = None;
    }
    outcome
}
