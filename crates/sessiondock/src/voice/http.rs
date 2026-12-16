use axum::{
    body::{Body, Bytes},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::Engine;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{
    GoogleConfig, OpenAiConfig, TranscribeRequest, VoiceContext, VoiceService,
    catalog::{ModelTransport, ResolvedModel},
    prompt::{
        SYSTEM_PROMPT, TagStripper, build_compact_stt_prompt, build_user_prompt, looks_like_refusal,
    },
};
use crate::error::ApiError;

const ALLOWED_FORMATS: &[&str] = &["wav", "mp3", "ogg", "flac", "m4a", "aac"];
const MAX_AUDIO_BYTES: usize = 6 * 1024 * 1024;

fn mime_for_format(format: &str) -> &'static str {
    match format {
        "mp3" => "audio/mpeg",
        "ogg" => "audio/ogg",
        "flac" => "audio/flac",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        _ => "audio/wav",
    }
}

fn sse_frame(value: &Value) -> Bytes {
    let mut out = b"data: ".to_vec();
    out.extend(serde_json::to_vec(value).expect("JSON serializes"));
    out.extend_from_slice(b"\n\n");
    Bytes::from(out)
}

fn sse_response<S>(stream: S) -> Response
where
    S: futures_util::Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static,
{
    let mut response = (StatusCode::OK, Body::from_stream(stream)).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
    response
}

fn build_multipart_transcription_body(
    boundary: &str,
    model: &str,
    prompt: &str,
    format: &str,
    audio_bytes: &[u8],
) -> Vec<u8> {
    let mut body = Vec::with_capacity(audio_bytes.len() + 1024);
    let mut push_field = |name: &str, value: &str| {
        body.extend_from_slice(b"--");
        body.extend_from_slice(boundary.as_bytes());
        body.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
        body.extend_from_slice(name.as_bytes());
        body.extend_from_slice(b"\"\r\n\r\n");
        body.extend_from_slice(value.as_bytes());
        body.extend_from_slice(b"\r\n");
    };
    push_field("model", model);
    push_field("stream", "true");
    push_field("response_format", "json");
    if !prompt.is_empty() {
        push_field("prompt", prompt);
    }
    body.extend_from_slice(b"--");
    body.extend_from_slice(boundary.as_bytes());
    body.extend_from_slice(
        format!(
            "\r\nContent-Disposition: form-data; name=\"file\"; filename=\"speech.{format}\"\r\nContent-Type: {}\r\n\r\n",
            mime_for_format(format)
        )
        .as_bytes(),
    );
    body.extend_from_slice(audio_bytes);
    body.extend_from_slice(b"\r\n--");
    body.extend_from_slice(boundary.as_bytes());
    body.extend_from_slice(b"--\r\n");
    body
}

enum SseParser {
    ChatChoices(TagStripper),
    GoogleParts(TagStripper),
    OpenAiTranscript(String),
}

fn sse_transcription_response(
    mut upstream: reqwest::Response,
    canonical: String,
    shutdown: CancellationToken,
    mut parser: SseParser,
) -> Response {
    let stream = async_stream::stream! {
        let mut line_buf = Vec::<u8>::new();
        let mut stream_failed = false;

        loop {
            let next_chunk = tokio::select! {
                _ = shutdown.cancelled() => break,
                chunk = upstream.chunk() => chunk,
            };
            let chunk = match next_chunk {
                Ok(Some(bytes)) => bytes,
                Ok(None) => break,
                Err(_) => {
                    stream_failed = true;
                    yield Ok::<Bytes, std::io::Error>(sse_frame(&json!({
                        "error": "语音流读取中断",
                        "code": "voice_stream_interrupted"
                    })));
                    break;
                }
            };
            line_buf.extend_from_slice(&chunk);
            while let Some(nl) = line_buf.iter().position(|&b| b == b'\n') {
                let mut raw_line: Vec<u8> = line_buf.drain(..=nl).collect();
                while matches!(raw_line.last(), Some(b'\n' | b'\r')) {
                    raw_line.pop();
                }
                let Ok(line) = std::str::from_utf8(&raw_line) else { continue };
                let Some(data) = line.trim().strip_prefix("data:") else { continue };
                let data = data.trim();
                if data.is_empty() || data == "[DONE]" { continue; }
                let Ok(event) = serde_json::from_str::<Value>(data) else { continue };
                if let Some(err_msg) = event
                    .get("error")
                    .and_then(|e| e.get("message").or(Some(e)))
                    .and_then(Value::as_str)
                {
                    stream_failed = true;
                    yield Ok(sse_frame(&json!({
                        "error": format!("语音识别中断：{err_msg}"),
                        "code": "voice_stream_error"
                    })));
                    break;
                }
                match &mut parser {
                    SseParser::ChatChoices(stripper) => {
                        let delta = event
                            .get("choices")
                            .and_then(Value::as_array)
                            .and_then(|c| c.first())
                            .and_then(|c| c.get("delta"))
                            .and_then(|d| d.get("content"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if let Some(piece) = stripper.push(delta) {
                            yield Ok(sse_frame(&json!({"delta": piece})));
                        }
                    }
                    SseParser::GoogleParts(stripper) => {
                        if let Some(parts) = event
                            .get("candidates")
                            .and_then(Value::as_array)
                            .and_then(|c| c.first())
                            .and_then(|c| c.get("content"))
                            .and_then(|c| c.get("parts"))
                            .and_then(Value::as_array)
                        {
                            for part in parts {
                                if part.get("thought").and_then(Value::as_bool) == Some(true) {
                                    continue;
                                }
                                if let Some(text) = part.get("text").and_then(Value::as_str)
                                    && let Some(piece) = stripper.push(text)
                                {
                                    yield Ok(sse_frame(&json!({"delta": piece})));
                                }
                            }
                        }
                    }
                    SseParser::OpenAiTranscript(final_text) => {
                        match event.get("type").and_then(Value::as_str) {
                            Some("transcript.text.delta") => {
                                if let Some(delta) = event.get("delta").and_then(Value::as_str)
                                    && !delta.is_empty()
                                {
                                    final_text.push_str(delta);
                                    yield Ok(sse_frame(&json!({"delta": delta})));
                                }
                            }
                            Some("transcript.text.done") => {
                                if let Some(done_txt) = event.get("text").and_then(Value::as_str) {
                                    *final_text = done_txt.to_string();
                                }
                            }
                            _ => {
                                if let Some(txt) = event.get("text").and_then(Value::as_str)
                                    && final_text.is_empty()
                                {
                                    *final_text = txt.to_string();
                                }
                            }
                        }
                    }
                }
            }
            if stream_failed { break; }
        }

        if !stream_failed {
            let text = match parser {
                SseParser::ChatChoices(mut stripper) | SseParser::GoogleParts(mut stripper) => {
                    if let Some(tail) = stripper.finish() {
                        yield Ok(sse_frame(&json!({"delta": tail})));
                    }
                    stripper.final_text
                }
                SseParser::OpenAiTranscript(mut final_text) => {
                    if looks_like_refusal(&final_text) {
                        final_text.clear();
                    }
                    final_text
                }
            };
            yield Ok(sse_frame(&json!({
                "done": true,
                "text": text,
                "model": canonical,
            })));
        }
    };
    sse_response(stream)
}

impl VoiceService {
    pub async fn transcribe(
        &self,
        req: TranscribeRequest,
        shutdown: CancellationToken,
    ) -> Result<Response, ApiError> {
        let spec = if req.model.trim().is_empty() {
            self.default_http_model().ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_IMPLEMENTED,
                    "voice_input_unconfigured",
                    "未配置可用的语音识别服务",
                )
            })?
        } else {
            self.resolve_model(&req.model).ok_or_else(|| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "invalid_voice_model",
                    "不支持的语音识别模型",
                )
            })?
        };

        if spec.is_realtime() {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "voice_realtime_required",
                "该实时流式语音模型请通过 /api/voice/realtime WebSocket 调用",
            ));
        }

        let format = if req.format.trim().is_empty() {
            "wav"
        } else {
            let trimmed = req.format.trim().to_ascii_lowercase();
            ALLOWED_FORMATS
                .iter()
                .copied()
                .find(|allowed| *allowed == trimmed)
                .ok_or_else(|| {
                    ApiError::new(
                        StatusCode::BAD_REQUEST,
                        "invalid_audio_format",
                        "不支持的音频格式",
                    )
                })?
        };
        let raw_b64 = req
            .audio
            .trim()
            .split_once(";base64,")
            .map(|(_, data)| data.trim())
            .unwrap_or_else(|| req.audio.trim());
        if raw_b64.is_empty() {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "empty_audio",
                "录音数据为空",
            ));
        }
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(raw_b64)
            .map_err(|_| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "invalid_audio_base64",
                    "音频 Base64 编码无效",
                )
            })?;
        if decoded.is_empty() || decoded.len() > MAX_AUDIO_BYTES {
            return Err(ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "audio_size_invalid",
                "录音时长或大小超出限制",
            ));
        }

        match spec.transport {
            ModelTransport::OpenRouterChatAudio => {
                let cfg = self.openrouter.as_ref().ok_or_else(|| {
                    ApiError::new(
                        StatusCode::NOT_IMPLEMENTED,
                        "voice_provider_unconfigured",
                        format!("未配置 {} API Key", spec.provider.display_name()),
                    )
                })?;
                self.transcribe_chat_audio(
                    &spec,
                    &cfg.api_url,
                    &cfg.api_key,
                    true,
                    false,
                    raw_b64,
                    format,
                    req.context.as_ref(),
                    shutdown,
                )
                .await
            }
            ModelTransport::GoogleGenerateContent => {
                let cfg = self.google.as_ref().ok_or_else(|| {
                    ApiError::new(
                        StatusCode::NOT_IMPLEMENTED,
                        "voice_provider_unconfigured",
                        format!("未配置 {} API Key", spec.provider.display_name()),
                    )
                })?;
                self.transcribe_google(&spec, cfg, raw_b64, format, req.context.as_ref(), shutdown)
                    .await
            }
            ModelTransport::OpenAiMultipartStt => {
                let cfg = self.openai.as_ref().ok_or_else(|| {
                    ApiError::new(
                        StatusCode::NOT_IMPLEMENTED,
                        "voice_provider_unconfigured",
                        format!("未配置 {} API Key", spec.provider.display_name()),
                    )
                })?;
                self.transcribe_openai_http(
                    &spec,
                    cfg,
                    &decoded,
                    format,
                    req.context.as_ref(),
                    shutdown,
                )
                .await
            }
            ModelTransport::OpenAiChatAudio => {
                let cfg = self.openai.as_ref().ok_or_else(|| {
                    ApiError::new(
                        StatusCode::NOT_IMPLEMENTED,
                        "voice_provider_unconfigured",
                        format!("未配置 {} API Key", spec.provider.display_name()),
                    )
                })?;
                self.transcribe_chat_audio(
                    &spec,
                    &cfg.chat_url,
                    &cfg.api_key,
                    false,
                    true,
                    raw_b64,
                    format,
                    req.context.as_ref(),
                    shutdown,
                )
                .await
            }
            ModelTransport::RealtimeWs => unreachable!("realtime models rejected above"),
        }
    }

    async fn send_upstream(
        &self,
        builder: reqwest::RequestBuilder,
        shutdown: &CancellationToken,
    ) -> Result<reqwest::Response, ApiError> {
        let mut upstream = tokio::select! {
            _ = shutdown.cancelled() => {
                return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "cancelled", "服务正在关闭"));
            }
            res = builder.send() => res.map_err(|error| {
                let message = if error.is_timeout() {
                    "连接语音识别服务超时"
                } else {
                    "无法连接语音识别服务"
                };
                ApiError::new(StatusCode::BAD_GATEWAY, "voice_upstream_unreachable", message)
            })?,
        };
        if !upstream.status().is_success() {
            let status_code = upstream.status();
            let detail = upstream
                .text()
                .await
                .ok()
                .and_then(|body| serde_json::from_str::<Value>(&body).ok())
                .and_then(|val| {
                    val.get("error")
                        .and_then(|err| err.get("message").or(Some(err)))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| format!("HTTP {}", status_code.as_u16()));
            let mapped = if status_code == StatusCode::BAD_REQUEST {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::BAD_GATEWAY
            };
            return Err(ApiError::new(
                mapped,
                "voice_upstream_error",
                format!("语音识别请求失败：{detail}"),
            ));
        }
        let _ = &mut upstream;
        Ok(upstream)
    }

    #[allow(clippy::too_many_arguments)]
    async fn transcribe_chat_audio(
        &self,
        spec: &ResolvedModel,
        api_url: &str,
        api_key: &str,
        is_openrouter: bool,
        include_text_modality: bool,
        raw_b64: &str,
        format: &str,
        context: Option<&VoiceContext>,
        shutdown: CancellationToken,
    ) -> Result<Response, ApiError> {
        let user_prompt = build_user_prompt(context);
        let audio_block = json!({
            "type": "input_audio",
            "input_audio": {
                "data": raw_b64,
                "format": format,
            }
        });
        let messages = if spec.upstream_model.starts_with("xiaomi/") {
            json!([
                {
                    "role": "user",
                    "content": [
                        {"type": "text", "text": format!("{SYSTEM_PROMPT}\n\n{user_prompt}")},
                        audio_block,
                    ]
                }
            ])
        } else {
            json!([
                {"role": "system", "content": SYSTEM_PROMPT},
                {
                    "role": "user",
                    "content": [
                        {"type": "text", "text": user_prompt},
                        audio_block,
                    ]
                }
            ])
        };
        let mut payload = json!({
            "model": &*spec.upstream_model,
            "stream": true,
            "messages": messages,
        });
        if include_text_modality {
            payload["modalities"] = json!(["text"]);
        } else {
            payload["temperature"] = json!(0);
        }

        let mut req = self
            .client_for(api_url)
            .post(api_url)
            .header(header::AUTHORIZATION, format!("Bearer {api_key}"))
            .header(header::CONTENT_TYPE, "application/json");
        if is_openrouter {
            req = req.header("X-Title", "SessionDock Voice Input");
        }
        let upstream = self.send_upstream(req.json(&payload), &shutdown).await?;
        Ok(sse_transcription_response(
            upstream,
            spec.canonical_id.to_string(),
            shutdown,
            SseParser::ChatChoices(TagStripper::new()),
        ))
    }

    async fn transcribe_google(
        &self,
        spec: &ResolvedModel,
        cfg: &GoogleConfig,
        raw_b64: &str,
        format: &str,
        context: Option<&VoiceContext>,
        shutdown: CancellationToken,
    ) -> Result<Response, ApiError> {
        let url = format!(
            "{}/v1beta/models/{}:streamGenerateContent?alt=sse",
            cfg.api_base, spec.upstream_model
        );
        let user_prompt = build_user_prompt(context);
        let model_low = spec.upstream_model.to_ascii_lowercase();
        let dedicated_transcribe = model_low.ends_with("-transcribe");
        let mut gen_cfg = json!({
            "temperature": 0.0
        });
        if model_low.starts_with("gemini-4-") {
            gen_cfg["thinkingConfig"] = json!({
                "thinkingLevel": "LOW"
            });
        }
        let payload = if dedicated_transcribe {
            // Dedicated `gemini-*-transcribe` models reject `systemInstruction` (HTTP 400);
            // pass a compact instruction alongside the inline audio part instead.
            let compact = build_compact_stt_prompt(context);
            let prompt_text = if compact.is_empty() {
                "Transcribe the attached audio accurately in its original language. Output only the transcribed text.".to_string()
            } else {
                format!(
                    "Transcribe the attached audio accurately in its original language. Output only the transcribed text.\nContext terms: {compact}"
                )
            };
            json!({
                "contents": [{
                    "role": "user",
                    "parts": [
                        {
                            "inlineData": {
                                "mimeType": mime_for_format(format),
                                "data": raw_b64,
                            }
                        },
                        {"text": prompt_text}
                    ]
                }],
                "generationConfig": gen_cfg
            })
        } else {
            json!({
                "systemInstruction": {
                    "parts": [{"text": SYSTEM_PROMPT}]
                },
                "contents": [{
                    "role": "user",
                    "parts": [
                        {"text": user_prompt},
                        {
                            "inlineData": {
                                "mimeType": mime_for_format(format),
                                "data": raw_b64,
                            }
                        }
                    ]
                }],
                "generationConfig": gen_cfg
            })
        };

        let req = self
            .client_for(&url)
            .post(&url)
            .header("x-goog-api-key", &*cfg.api_key)
            .header(header::CONTENT_TYPE, "application/json")
            .json(&payload);
        let upstream = self.send_upstream(req, &shutdown).await?;
        Ok(sse_transcription_response(
            upstream,
            spec.canonical_id.to_string(),
            shutdown,
            SseParser::GoogleParts(TagStripper::new()),
        ))
    }

    async fn transcribe_openai_http(
        &self,
        spec: &ResolvedModel,
        cfg: &OpenAiConfig,
        audio_bytes: &[u8],
        format: &str,
        context: Option<&VoiceContext>,
        shutdown: CancellationToken,
    ) -> Result<Response, ApiError> {
        let boundary = "----SessionDockVoiceInputBoundary9a7f3c";
        let prompt = build_compact_stt_prompt(context);
        let body = build_multipart_transcription_body(
            boundary,
            &spec.upstream_model,
            &prompt,
            format,
            audio_bytes,
        );
        let req = self
            .client_for(&cfg.transcribe_url)
            .post(&*cfg.transcribe_url)
            .header(header::AUTHORIZATION, format!("Bearer {}", cfg.api_key))
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body);
        let upstream = self.send_upstream(req, &shutdown).await?;
        Ok(sse_transcription_response(
            upstream,
            spec.canonical_id.to_string(),
            shutdown,
            SseParser::OpenAiTranscript(String::new()),
        ))
    }
}
