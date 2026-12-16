use std::{ops::ControlFlow, pin::Pin, sync::Arc, time::Duration};

use axum::extract::ws::{Message as AxumWsMessage, WebSocket as AxumWebSocket};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_tungstenite::{WebSocketStream, tungstenite::Message as TungMessage};
use tokio_util::sync::CancellationToken;

use super::{
    GoogleConfig, OpenAiConfig, VoiceContext, VoiceProvider, VoiceService,
    catalog::ResolvedModel,
    pcm::{MAX_PREROLL_SAMPLES_16K, decode_pcm16le, encode_pcm16le, resample_pcm16},
    prompt::{build_compact_stt_prompt, looks_like_refusal},
    transport::{MaybeTlsStream, append_url_key, connect_upstream_ws},
};

#[derive(Debug, Deserialize)]
struct RealtimeClientStart {
    #[serde(default)]
    model: String,
    #[serde(default = "default_client_rate")]
    sample_rate: u32,
    #[serde(default)]
    context: Option<VoiceContext>,
}

const fn default_client_rate() -> u32 {
    16_000
}

fn realtime_audio_frame(provider: VoiceProvider, samples: &[i16]) -> TungMessage {
    let b64 = base64::engine::general_purpose::STANDARD.encode(encode_pcm16le(samples));
    let payload = match provider {
        VoiceProvider::Google => json!({
            "realtimeInput": {
                "audio": {
                    "mimeType": "audio/pcm;rate=16000",
                    "data": b64,
                }
            }
        }),
        _ => json!({"type": "input_audio_buffer.append", "audio": b64}),
    };
    TungMessage::Text(payload.to_string().into())
}

async fn forward_realtime_pcm(
    upstream: &mut WebSocketStream<MaybeTlsStream>,
    provider: VoiceProvider,
    raw_pcm: &[u8],
    in_rate: u32,
    target_rate: u32,
    total_samples: &mut usize,
) -> Result<(), ()> {
    let resampled = resample_pcm16(&decode_pcm16le(raw_pcm), in_rate, target_rate);
    if !resampled.is_empty() {
        *total_samples += resampled.len();
        upstream
            .send(realtime_audio_frame(provider, &resampled))
            .await
            .map_err(|_| ())?;
    }
    Ok(())
}

async fn send_ws_json(browser: &mut AxumWebSocket, payload: Value) {
    let _ = browser
        .send(AxumWsMessage::Text(payload.to_string().into()))
        .await;
}

enum RealtimeDriver {
    OpenAi {
        accumulated: String,
    },
    Google {
        committed_text: String,
        last_interim: String,
    },
}

impl RealtimeDriver {
    const fn provider(&self) -> VoiceProvider {
        match self {
            Self::OpenAi { .. } => VoiceProvider::OpenAi,
            Self::Google { .. } => VoiceProvider::Google,
        }
    }

    const fn target_rate(&self) -> u32 {
        match self {
            Self::OpenAi { .. } => 24_000,
            Self::Google { .. } => 16_000,
        }
    }

    const fn preroll_chunk(&self) -> usize {
        match self {
            Self::OpenAi { .. } => 4_800,
            Self::Google { .. } => 3_200,
        }
    }

    const fn disconnect_error(&self) -> &'static str {
        match self {
            Self::OpenAi { .. } => "实时语音连接已断开",
            Self::Google { .. } => "Google 实时语音连接已断开",
        }
    }

    async fn send_commit(
        &self,
        upstream: &mut WebSocketStream<MaybeTlsStream>,
        total_samples: usize,
    ) -> Duration {
        match self {
            Self::OpenAi { .. } => {
                if total_samples < 2_880 {
                    let pad = vec![0i16; 2_880 - total_samples];
                    let _ = upstream
                        .send(realtime_audio_frame(VoiceProvider::OpenAi, &pad))
                        .await;
                }
                let _ = upstream
                    .send(TungMessage::Text(
                        json!({"type": "input_audio_buffer.commit"})
                            .to_string()
                            .into(),
                    ))
                    .await;
                Duration::from_secs(12)
            }
            Self::Google { .. } => {
                let _ = upstream
                    .send(TungMessage::Text(
                        json!({"realtimeInput": {"audioStreamEnd": true}})
                            .to_string()
                            .into(),
                    ))
                    .await;
                Duration::from_millis(2800)
            }
        }
    }

    fn finalize_text(&mut self) -> String {
        match self {
            Self::OpenAi { accumulated } => {
                if looks_like_refusal(accumulated) {
                    String::new()
                } else {
                    std::mem::take(accumulated)
                }
            }
            Self::Google {
                committed_text,
                last_interim,
            } => {
                if !last_interim.is_empty() {
                    committed_text.push_str(last_interim);
                    last_interim.clear();
                }
                if looks_like_refusal(committed_text) {
                    String::new()
                } else {
                    std::mem::take(committed_text)
                }
            }
        }
    }

    async fn handle_upstream_message(
        &mut self,
        msg: TungMessage,
        committed: bool,
        browser: &mut AxumWebSocket,
        post_commit_deadline: &mut Option<Pin<Box<tokio::time::Sleep>>>,
        canonical_id: &str,
    ) -> ControlFlow<()> {
        match self {
            Self::OpenAi { accumulated } => {
                let TungMessage::Text(txt) = msg else {
                    return ControlFlow::Continue(());
                };
                let Ok(ev) = serde_json::from_str::<Value>(&txt) else {
                    return ControlFlow::Continue(());
                };
                match ev.get("type").and_then(Value::as_str) {
                    Some("conversation.item.input_audio_transcription.delta") => {
                        if let Some(d) = ev.get("delta").and_then(Value::as_str)
                            && !d.is_empty()
                        {
                            accumulated.push_str(d);
                            send_ws_json(browser, json!({"type": "delta", "delta": d})).await;
                        }
                    }
                    Some("conversation.item.input_audio_transcription.completed") => {
                        let mut final_txt = ev
                            .get("transcript")
                            .and_then(Value::as_str)
                            .unwrap_or(accumulated)
                            .to_string();
                        if looks_like_refusal(&final_txt) {
                            final_txt.clear();
                        }
                        if committed {
                            send_ws_json(
                                browser,
                                json!({"type": "done", "text": final_txt, "model": canonical_id}),
                            )
                            .await;
                            return ControlFlow::Break(());
                        }
                        *accumulated = final_txt;
                    }
                    Some("conversation.item.input_audio_transcription.failed" | "error") => {
                        let msg = ev
                            .get("error")
                            .and_then(|e| e.get("message"))
                            .and_then(Value::as_str)
                            .unwrap_or("实时语音识别出错");
                        send_ws_json(browser, json!({"type": "error", "error": msg})).await;
                        return ControlFlow::Break(());
                    }
                    _ => {}
                }
                ControlFlow::Continue(())
            }
            Self::Google {
                committed_text,
                last_interim,
            } => {
                let ev_opt = match msg {
                    TungMessage::Text(txt) => serde_json::from_str::<Value>(&txt).ok(),
                    TungMessage::Binary(bin) => serde_json::from_slice::<Value>(&bin).ok(),
                    _ => None,
                };
                let Some(ev) = ev_opt else {
                    return ControlFlow::Continue(());
                };
                if let Some(err) = ev.get("error") {
                    let msg = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("Google 实时语音错误");
                    send_ws_json(browser, json!({"type": "error", "error": msg})).await;
                    return ControlFlow::Break(());
                }
                if let Some(sc) = ev.get("serverContent") {
                    if committed {
                        *post_commit_deadline =
                            Some(Box::pin(tokio::time::sleep(Duration::from_millis(2800))));
                    }
                    if let Some(interim) = sc
                        .get("interimInputTranscription")
                        .and_then(|v| v.get("text"))
                        .and_then(Value::as_str)
                    {
                        *last_interim = interim.to_string();
                        send_ws_json(browser, json!({"type": "interim", "text": interim})).await;
                    }
                    if let Some(seg) = sc
                        .get("inputTranscription")
                        .and_then(|v| v.get("text"))
                        .and_then(Value::as_str)
                    {
                        last_interim.clear();
                        if !seg.is_empty() {
                            committed_text.push_str(seg);
                            send_ws_json(browser, json!({"type": "segment", "text": seg})).await;
                        }
                    }
                    let done_flag = sc.get("generationComplete").and_then(Value::as_bool)
                        == Some(true)
                        || sc.get("turnComplete").and_then(Value::as_bool) == Some(true);
                    if committed && done_flag {
                        let text = self.finalize_text();
                        send_ws_json(
                            browser,
                            json!({"type": "done", "text": text, "model": canonical_id}),
                        )
                        .await;
                        return ControlFlow::Break(());
                    }
                }
                ControlFlow::Continue(())
            }
        }
    }
}

async fn collect_preroll_while<F, T>(
    browser: &mut AxumWebSocket,
    in_rate: u32,
    target_rate: u32,
    shutdown: &CancellationToken,
    connect_fut: F,
) -> Option<(T, Vec<i16>, bool)>
where
    F: std::future::Future<Output = Result<T, String>>,
{
    tokio::pin!(connect_fut);
    let mut preroll = Vec::<i16>::new();
    let mut committed = false;
    let max_samples = ((MAX_PREROLL_SAMPLES_16K as u64) * (target_rate as u64) / 16_000) as usize;

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return None,
            res = &mut connect_fut => {
                match res {
                    Ok(up) => return Some((up, preroll, committed)),
                    Err(err) => {
                        send_ws_json(browser, json!({"type": "error", "error": err})).await;
                        return None;
                    }
                }
            }
            msg = browser.recv() => {
                match msg {
                    Some(Ok(AxumWsMessage::Binary(bytes))) => {
                        if !committed && preroll.len() < max_samples {
                            let resampled = resample_pcm16(&decode_pcm16le(&bytes), in_rate, target_rate);
                            preroll.extend_from_slice(&resampled);
                        }
                    }
                    Some(Ok(AxumWsMessage::Text(txt))) => {
                        if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                            match val.get("type").and_then(Value::as_str) {
                                Some("audio") => {
                                    if !committed
                                        && preroll.len() < max_samples
                                        && let Some(b64) = val.get("audio").and_then(Value::as_str)
                                        && let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(b64)
                                    {
                                        let resampled = resample_pcm16(&decode_pcm16le(&raw), in_rate, target_rate);
                                        preroll.extend_from_slice(&resampled);
                                    }
                                }
                                Some("commit") => committed = true,
                                Some("cancel") => return None,
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(AxumWsMessage::Close(_))) | None | Some(Err(_)) => return None,
                    _ => {}
                }
            }
        }
    }
}

async fn pump_realtime_session<F>(
    mut browser: AxumWebSocket,
    mut driver: RealtimeDriver,
    canonical_id: &str,
    in_rate: u32,
    shutdown: CancellationToken,
    setup_fut: F,
) where
    F: std::future::Future<Output = Result<WebSocketStream<MaybeTlsStream>, String>>,
{
    let provider = driver.provider();
    let target_rate = driver.target_rate();
    let Some((mut upstream, preroll, mut committed)) =
        collect_preroll_while(&mut browser, in_rate, target_rate, &shutdown, setup_fut).await
    else {
        return;
    };

    send_ws_json(
        &mut browser,
        json!({
            "type": "ready",
            "provider": provider.as_str(),
            "model": canonical_id,
        }),
    )
    .await;

    let mut total_samples = 0usize;
    for chunk in preroll.chunks(driver.preroll_chunk()) {
        if upstream
            .send(realtime_audio_frame(provider, chunk))
            .await
            .is_err()
        {
            return;
        }
        total_samples += chunk.len();
    }

    let mut post_commit_deadline: Option<Pin<Box<tokio::time::Sleep>>> = None;
    if committed {
        if total_samples == 0 {
            send_ws_json(
                &mut browser,
                json!({"type": "done", "text": "", "model": canonical_id}),
            )
            .await;
            return;
        }
        let timeout = driver.send_commit(&mut upstream, total_samples).await;
        post_commit_deadline = Some(Box::pin(tokio::time::sleep(timeout)));
    }

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            _ = async {
                if let Some(timer) = &mut post_commit_deadline {
                    timer.await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                let text = driver.finalize_text();
                send_ws_json(
                    &mut browser,
                    json!({"type": "done", "text": text, "model": canonical_id}),
                ).await;
                break;
            }
            bmsg = browser.recv() => {
                match bmsg {
                    Some(Ok(AxumWsMessage::Binary(bytes))) if !committed => {
                        if forward_realtime_pcm(
                            &mut upstream,
                            provider,
                            &bytes,
                            in_rate,
                            target_rate,
                            &mut total_samples,
                        )
                        .await
                        .is_err()
                        {
                            break;
                        }
                    }
                    Some(Ok(AxumWsMessage::Text(txt))) => {
                        if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                            match val.get("type").and_then(Value::as_str) {
                                Some("audio") if !committed => {
                                    if let Some(b64_in) = val.get("audio").and_then(Value::as_str)
                                        && let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(b64_in)
                                    {
                                        let _ = forward_realtime_pcm(
                                            &mut upstream,
                                            provider,
                                            &raw,
                                            in_rate,
                                            target_rate,
                                            &mut total_samples,
                                        )
                                        .await;
                                    }
                                }
                                Some("commit") if !committed => {
                                    committed = true;
                                    if total_samples == 0 {
                                        send_ws_json(
                                            &mut browser,
                                            json!({"type": "done", "text": "", "model": canonical_id}),
                                        ).await;
                                        break;
                                    }
                                    let timeout = driver.send_commit(&mut upstream, total_samples).await;
                                    post_commit_deadline = Some(Box::pin(tokio::time::sleep(timeout)));
                                }
                                Some("cancel") => break,
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(AxumWsMessage::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
            umsg = upstream.next() => {
                match umsg {
                    Some(Ok(TungMessage::Close(_))) | None | Some(Err(_)) => {
                        if committed {
                            let text = driver.finalize_text();
                            send_ws_json(
                                &mut browser,
                                json!({"type": "done", "text": text, "model": canonical_id}),
                            ).await;
                        } else {
                            send_ws_json(
                                &mut browser,
                                json!({"type": "error", "error": driver.disconnect_error()}),
                            ).await;
                        }
                        break;
                    }
                    Some(Ok(msg)) => {
                        if driver
                            .handle_upstream_message(
                                msg,
                                committed,
                                &mut browser,
                                &mut post_commit_deadline,
                                canonical_id,
                            )
                            .await
                            .is_break()
                        {
                            break;
                        }
                    }
                }
            }
        }
    }
    let _ = upstream.close(None).await;
}

impl VoiceService {
    pub async fn handle_realtime_ws(
        self: Arc<Self>,
        mut browser: AxumWebSocket,
        shutdown: CancellationToken,
    ) {
        let start_msg = tokio::select! {
            _ = shutdown.cancelled() => return,
            res = tokio::time::timeout(Duration::from_secs(10), browser.recv()) => {
                match res {
                    Ok(Some(Ok(AxumWsMessage::Text(txt)))) => txt.to_string(),
                    _ => {
                        send_ws_json(&mut browser, json!({"type": "error", "error": "缺少实时语音初始化帧"})).await;
                        return;
                    }
                }
            }
        };

        let start: RealtimeClientStart = match serde_json::from_str(&start_msg) {
            Ok(s) => s,
            Err(_) => {
                send_ws_json(
                    &mut browser,
                    json!({"type": "error", "error": "无效的实时语音初始化参数"}),
                )
                .await;
                return;
            }
        };

        let spec = if start.model.trim().is_empty() {
            match self.default_realtime_model() {
                Some(s) => s,
                None => {
                    send_ws_json(
                        &mut browser,
                        json!({"type": "error", "error": "未配置实时流式语音服务"}),
                    )
                    .await;
                    return;
                }
            }
        } else {
            match self.resolve_model(&start.model) {
                Some(s) if s.is_realtime() => s,
                _ => {
                    send_ws_json(
                        &mut browser,
                        json!({"type": "error", "error": "不支持的实时流式语音模型"}),
                    )
                    .await;
                    return;
                }
            }
        };

        let in_rate = start.sample_rate.clamp(8_000, 96_000);
        match spec.provider {
            VoiceProvider::OpenAi => {
                let Some(cfg) = self.openai.clone() else {
                    send_ws_json(
                        &mut browser,
                        json!({"type": "error", "error": "未配置 OpenAI API Key"}),
                    )
                    .await;
                    return;
                };
                self.pump_openai_realtime(
                    browser,
                    spec,
                    cfg,
                    in_rate,
                    start.context.as_ref(),
                    shutdown,
                )
                .await;
            }
            VoiceProvider::Google => {
                let Some(cfg) = self.google.clone() else {
                    send_ws_json(
                        &mut browser,
                        json!({"type": "error", "error": "未配置 Google AI Studio API Key"}),
                    )
                    .await;
                    return;
                };
                self.pump_google_realtime(
                    browser,
                    spec,
                    cfg,
                    in_rate,
                    start.context.as_ref(),
                    shutdown,
                )
                .await;
            }
            VoiceProvider::OpenRouter => {}
        }
    }

    async fn pump_openai_realtime(
        &self,
        browser: AxumWebSocket,
        spec: ResolvedModel,
        cfg: OpenAiConfig,
        in_rate: u32,
        context: Option<&VoiceContext>,
        shutdown: CancellationToken,
    ) {
        let prompt = build_compact_stt_prompt(context);
        let auth_val = format!("Bearer {}", cfg.api_key);
        let proxy = self.proxy.clone();
        let url = cfg.realtime_url.clone();
        let upstream_model = spec.upstream_model.clone();

        let setup_fut = async move {
            let mut ws = connect_upstream_ws(
                &url,
                &[("Authorization", auth_val.as_str())],
                proxy.as_deref(),
            )
            .await?;
            // Wait for session.created
            match tokio::time::timeout(Duration::from_secs(8), ws.next()).await {
                Ok(Some(Ok(_))) => {}
                _ => return Err("OpenAI 实时语音未返回初始化事件".to_string()),
            }
            let mut transcription = json!({"model": &*upstream_model});
            if !prompt.is_empty() {
                transcription["prompt"] = Value::String(prompt);
            }
            let update = json!({
                "type": "session.update",
                "session": {
                    "type": "transcription",
                    "audio": {
                        "input": {
                            "format": {"type": "audio/pcm", "rate": 24000},
                            "transcription": transcription,
                            "turn_detection": Value::Null,
                        }
                    }
                }
            });
            ws.send(TungMessage::Text(update.to_string().into()))
                .await
                .map_err(|e| format!("发送 OpenAI 会话配置失败：{e}"))?;
            // Wait for session.updated or error
            loop {
                let next = tokio::time::timeout(Duration::from_secs(8), ws.next())
                    .await
                    .map_err(|_| "OpenAI 会话初始化超时".to_string())?;
                match next {
                    Some(Ok(TungMessage::Text(txt))) => {
                        if let Ok(ev) = serde_json::from_str::<Value>(&txt) {
                            match ev.get("type").and_then(Value::as_str) {
                                Some("session.updated") => break,
                                Some("error") => {
                                    let msg = ev
                                        .get("error")
                                        .and_then(|e| e.get("message"))
                                        .and_then(Value::as_str)
                                        .unwrap_or("会话配置被拒绝");
                                    return Err(format!("OpenAI 实时配置错误：{msg}"));
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(_)) => {}
                    _ => return Err("OpenAI 实时连接已断开".to_string()),
                }
            }
            Ok(ws)
        };

        pump_realtime_session(
            browser,
            RealtimeDriver::OpenAi {
                accumulated: String::new(),
            },
            &spec.canonical_id,
            in_rate,
            shutdown,
            setup_fut,
        )
        .await;
    }

    async fn pump_google_realtime(
        &self,
        browser: AxumWebSocket,
        spec: ResolvedModel,
        cfg: GoogleConfig,
        in_rate: u32,
        context: Option<&VoiceContext>,
        shutdown: CancellationToken,
    ) {
        let prompt = build_compact_stt_prompt(context);
        let ws_url = append_url_key(&cfg.realtime_url, &cfg.api_key);
        let proxy = self.proxy.clone();
        let upstream_model = spec.upstream_model.clone();

        let setup_fut = async move {
            let mut ws = connect_upstream_ws(&ws_url, &[], proxy.as_deref()).await?;
            let setup = json!({
                "setup": {
                    "model": &*upstream_model,
                    "generationConfig": {
                        "responseModalities": ["TEXT"]
                    }
                }
            });
            ws.send(TungMessage::Text(setup.to_string().into()))
                .await
                .map_err(|e| format!("发送 Google Live 初始化失败：{e}"))?;
            // Wait for setupComplete
            loop {
                let next = tokio::time::timeout(Duration::from_secs(8), ws.next())
                    .await
                    .map_err(|_| "Google Live 初始化超时".to_string())?;
                match next {
                    Some(Ok(TungMessage::Text(txt))) => {
                        if let Ok(ev) = serde_json::from_str::<Value>(&txt) {
                            if ev.get("setupComplete").is_some() {
                                break;
                            }
                            if let Some(err) = ev.get("error") {
                                let msg = err
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("Google Live 初始化错误");
                                return Err(msg.to_string());
                            }
                        }
                    }
                    Some(Ok(TungMessage::Binary(bin))) => {
                        if let Ok(ev) = serde_json::from_slice::<Value>(&bin)
                            && ev.get("setupComplete").is_some()
                        {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                    _ => return Err("Google Live 连接已断开".to_string()),
                }
            }
            if !prompt.is_empty() {
                let ctx_msg = json!({
                    "clientContent": {
                        "turns": [{"role": "user", "parts": [{"text": prompt}]}],
                        "turnComplete": false
                    }
                });
                let _ = ws.send(TungMessage::Text(ctx_msg.to_string().into())).await;
            }
            Ok(ws)
        };

        pump_realtime_session(
            browser,
            RealtimeDriver::Google {
                committed_text: String::new(),
                last_interim: String::new(),
            },
            &spec.canonical_id,
            in_rate,
            shutdown,
            setup_fut,
        )
        .await;
    }
}
