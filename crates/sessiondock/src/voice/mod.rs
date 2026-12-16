//! Reusable multi-provider voice-input transcription service (OpenAI, Google AI Studio, OpenRouter).
//!
//! Self-contained HTTP/SSE (`POST /api/voice/transcribe`) and real-time WebSocket
//! (`GET /api/voice/realtime`) proxy with zero coupling to SessionDock domain
//! internals so the same module and frontend widget (`voice-input.js` +
//! `voice-input.css`) can be shared across apps (e.g. SessionDock and MyTavern).

mod catalog;
mod http;
mod pcm;
mod prompt;
mod realtime;
mod transport;

use std::{
    env,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use serde::Deserialize;

use self::{
    catalog::{CachedCatalog, default_models_url_from_chat},
    transport::{clean_opt, is_loopback_url, read_nonempty_env},
};

pub(crate) use self::transport::{MaybeTlsStream, parse_ws_endpoint};

pub const DEFAULT_OPENROUTER_URL: &str = "https://openrouter.ai/api/v1/chat/completions";
pub const DEFAULT_OPENROUTER_MODELS_URL: &str = "https://openrouter.ai/api/v1/models";
pub const DEFAULT_OPENAI_TRANSCRIBE_URL: &str = "https://api.openai.com/v1/audio/transcriptions";
pub const DEFAULT_OPENAI_CHAT_URL: &str = "https://api.openai.com/v1/chat/completions";
pub const DEFAULT_OPENAI_MODELS_URL: &str = "https://api.openai.com/v1/models";
pub const DEFAULT_OPENAI_REALTIME_URL: &str =
    "wss://api.openai.com/v1/realtime?intent=transcription";
pub const DEFAULT_GOOGLE_API_BASE: &str = "https://generativelanguage.googleapis.com";
pub const DEFAULT_GOOGLE_REALTIME_URL: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceProvider {
    OpenAi,
    Google,
    OpenRouter,
}

impl VoiceProvider {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Google => "google",
            Self::OpenRouter => "openrouter",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::OpenAi => "OpenAI",
            Self::Google => "Google AI Studio",
            Self::OpenRouter => "OpenRouter",
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct VoiceConfigFile {
    #[serde(default)]
    proxy: Option<String>,
    #[serde(default)]
    hub_proxy: Option<String>,
    #[serde(default)]
    openai: Option<OpenAiProviderFile>,
    #[serde(default)]
    google: Option<GoogleProviderFile>,
    #[serde(default)]
    openrouter: Option<OpenRouterProviderFile>,
}

#[derive(Debug, Default, Deserialize)]
struct OpenAiProviderFile {
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    transcribe_url: Option<String>,
    #[serde(default)]
    chat_url: Option<String>,
    #[serde(default)]
    models_url: Option<String>,
    #[serde(default)]
    realtime_url: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct GoogleProviderFile {
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    api_base: Option<String>,
    #[serde(default)]
    realtime_url: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct OpenRouterProviderFile {
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    api_url: Option<String>,
    #[serde(default)]
    models_url: Option<String>,
}

#[derive(Clone)]
struct OpenAiConfig {
    api_key: Arc<str>,
    transcribe_url: Arc<str>,
    chat_url: Arc<str>,
    models_url: Arc<str>,
    realtime_url: Arc<str>,
}

#[derive(Clone)]
struct GoogleConfig {
    api_key: Arc<str>,
    api_base: Arc<str>,
    realtime_url: Arc<str>,
}

#[derive(Clone)]
struct OpenRouterConfig {
    api_key: Arc<str>,
    api_url: Arc<str>,
    models_url: Arc<str>,
}

#[derive(Clone)]
pub struct VoiceService {
    remote_client: reqwest::Client,
    loopback_client: reqwest::Client,
    proxy: Option<Arc<str>>,
    openai: Option<OpenAiConfig>,
    google: Option<GoogleConfig>,
    openrouter: Option<OpenRouterConfig>,
    explicit_url_override: bool,
    catalog_cache: Arc<std::sync::RwLock<Option<CachedCatalog>>>,
}

#[derive(Debug, Default, Deserialize)]
pub struct VoiceContextMessage {
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub text: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct VoiceContext {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub messages: Vec<VoiceContextMessage>,
    #[serde(default)]
    pub draft_before: String,
    #[serde(default)]
    pub draft_after: String,
}

#[derive(Debug, Deserialize)]
pub struct TranscribeRequest {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub audio: String,
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub context: Option<VoiceContext>,
}

fn default_prefix_voice_json() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    let bin_dir = exe.parent()?;
    let prefix_dir = bin_dir.parent()?;
    let candidate = prefix_dir.join("etc").join("voice.json");
    candidate.is_file().then_some(candidate)
}

fn load_config_file(path: &Path) -> Option<VoiceConfigFile> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<VoiceConfigFile>(&raw).ok()
}

impl VoiceService {
    pub fn from_env() -> Option<Arc<Self>> {
        Self::from_env_mode(false)
    }

    pub fn from_env_mode(is_hub: bool) -> Option<Arc<Self>> {
        let cfg_env = read_nonempty_env("SESSIONDOCK_VOICE_CONFIG")
            .or_else(|| read_nonempty_env("VOICE_INPUT_CONFIG"));
        if cfg_env
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case("off"))
        {
            return None;
        }
        let legacy_key_env = read_nonempty_env("SESSIONDOCK_VOICE_API_KEY")
            .or_else(|| read_nonempty_env("VOICE_INPUT_API_KEY"));
        if legacy_key_env
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case("off"))
            && read_nonempty_env("SESSIONDOCK_OPENAI_API_KEY").is_none()
            && read_nonempty_env("SESSIONDOCK_GOOGLE_API_KEY").is_none()
            && cfg_env.is_none()
        {
            return None;
        }

        let file_cfg = cfg_env
            .as_deref()
            .map(Path::new)
            .and_then(load_config_file)
            .or_else(|| default_prefix_voice_json().and_then(|p| load_config_file(&p)))
            .unwrap_or_default();

        let explicit_url_override = read_nonempty_env("SESSIONDOCK_VOICE_API_URL").is_some()
            || read_nonempty_env("VOICE_INPUT_API_URL").is_some()
            || read_nonempty_env("SESSIONDOCK_OPENROUTER_MODELS_URL").is_some()
            || read_nonempty_env("SESSIONDOCK_OPENAI_TRANSCRIBE_URL").is_some()
            || read_nonempty_env("SESSIONDOCK_OPENAI_CHAT_URL").is_some()
            || read_nonempty_env("SESSIONDOCK_OPENAI_MODELS_URL").is_some()
            || read_nonempty_env("SESSIONDOCK_OPENAI_REALTIME_URL").is_some()
            || read_nonempty_env("SESSIONDOCK_GOOGLE_API_BASE").is_some()
            || read_nonempty_env("SESSIONDOCK_GOOGLE_REALTIME_URL").is_some();

        let or_file = file_cfg.openrouter.unwrap_or_default();
        let or_key = match legacy_key_env {
            Some(v) if v.eq_ignore_ascii_case("off") => None,
            Some(v) => Some(v),
            None => clean_opt(Some(or_file.api_key))
                .or_else(|| clean_opt(read_nonempty_env("OPENROUTER_API_KEY"))),
        };
        let or_url = read_nonempty_env("SESSIONDOCK_VOICE_API_URL")
            .or_else(|| read_nonempty_env("VOICE_INPUT_API_URL"))
            .or_else(|| clean_opt(or_file.api_url))
            .unwrap_or_else(|| DEFAULT_OPENROUTER_URL.to_string());
        let or_models_url = read_nonempty_env("SESSIONDOCK_OPENROUTER_MODELS_URL")
            .or_else(|| clean_opt(or_file.models_url))
            .unwrap_or_else(|| {
                default_models_url_from_chat(&or_url, DEFAULT_OPENROUTER_MODELS_URL)
            });

        let oa_file = file_cfg.openai.unwrap_or_default();
        let oa_key = match read_nonempty_env("SESSIONDOCK_OPENAI_API_KEY") {
            Some(v) if v.eq_ignore_ascii_case("off") => None,
            Some(v) => Some(v),
            None => clean_opt(Some(oa_file.api_key))
                .or_else(|| clean_opt(read_nonempty_env("OPENAI_API_KEY"))),
        };
        let oa_transcribe_url = read_nonempty_env("SESSIONDOCK_OPENAI_TRANSCRIBE_URL")
            .or_else(|| clean_opt(oa_file.transcribe_url))
            .unwrap_or_else(|| DEFAULT_OPENAI_TRANSCRIBE_URL.to_string());
        let oa_chat_url = read_nonempty_env("SESSIONDOCK_OPENAI_CHAT_URL")
            .or_else(|| clean_opt(oa_file.chat_url))
            .unwrap_or_else(|| DEFAULT_OPENAI_CHAT_URL.to_string());
        let oa_models_url = read_nonempty_env("SESSIONDOCK_OPENAI_MODELS_URL")
            .or_else(|| clean_opt(oa_file.models_url))
            .unwrap_or_else(|| {
                default_models_url_from_chat(&oa_chat_url, DEFAULT_OPENAI_MODELS_URL)
            });
        let oa_realtime_url = read_nonempty_env("SESSIONDOCK_OPENAI_REALTIME_URL")
            .or_else(|| clean_opt(oa_file.realtime_url))
            .unwrap_or_else(|| DEFAULT_OPENAI_REALTIME_URL.to_string());

        let gg_file = file_cfg.google.unwrap_or_default();
        let gg_key = match read_nonempty_env("SESSIONDOCK_GOOGLE_API_KEY") {
            Some(v) if v.eq_ignore_ascii_case("off") => None,
            Some(v) => Some(v),
            None => clean_opt(Some(gg_file.api_key))
                .or_else(|| clean_opt(read_nonempty_env("GEMINI_API_KEY")))
                .or_else(|| clean_opt(read_nonempty_env("GOOGLE_API_KEY"))),
        };
        let gg_api_base = read_nonempty_env("SESSIONDOCK_GOOGLE_API_BASE")
            .or_else(|| clean_opt(gg_file.api_base))
            .unwrap_or_else(|| DEFAULT_GOOGLE_API_BASE.to_string());
        let gg_realtime_url = read_nonempty_env("SESSIONDOCK_GOOGLE_REALTIME_URL")
            .or_else(|| clean_opt(gg_file.realtime_url))
            .unwrap_or_else(|| DEFAULT_GOOGLE_REALTIME_URL.to_string());

        if oa_key.is_none() && gg_key.is_none() && or_key.is_none() {
            return None;
        }

        let has_env_proxy = read_nonempty_env("HTTPS_PROXY").is_some()
            || read_nonempty_env("https_proxy").is_some()
            || read_nonempty_env("HTTP_PROXY").is_some()
            || read_nonempty_env("http_proxy").is_some();
        let proxy = clean_opt(file_cfg.proxy)
            .or_else(|| {
                if is_hub && !has_env_proxy {
                    clean_opt(file_cfg.hub_proxy)
                } else {
                    None
                }
            })
            .map(Arc::<str>::from);
        let mut remote_builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60));
        if let Some(p) = &proxy
            && let Ok(rp) = reqwest::Proxy::all(&**p)
        {
            remote_builder = remote_builder.proxy(rp);
        }
        let remote_client = remote_builder.build().ok()?;
        let loopback_client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .no_proxy()
            .build()
            .ok()?;

        Some(Arc::new(Self {
            remote_client,
            loopback_client,
            proxy,
            openai: oa_key.map(|key| OpenAiConfig {
                api_key: Arc::from(key),
                transcribe_url: Arc::from(oa_transcribe_url),
                chat_url: Arc::from(oa_chat_url),
                models_url: Arc::from(oa_models_url),
                realtime_url: Arc::from(oa_realtime_url),
            }),
            google: gg_key.map(|key| GoogleConfig {
                api_key: Arc::from(key),
                api_base: Arc::from(gg_api_base.trim_end_matches('/').to_string()),
                realtime_url: Arc::from(gg_realtime_url),
            }),
            openrouter: or_key.map(|key| OpenRouterConfig {
                api_key: Arc::from(key),
                api_url: Arc::from(or_url),
                models_url: Arc::from(or_models_url),
            }),
            explicit_url_override,
            catalog_cache: Arc::new(std::sync::RwLock::new(None)),
        }))
    }

    pub fn configured_providers(&self) -> Vec<&'static str> {
        let mut out = Vec::with_capacity(3);
        if self.openai.is_some() {
            out.push("openai");
        }
        if self.google.is_some() {
            out.push("google");
        }
        if self.openrouter.is_some() {
            out.push("openrouter");
        }
        out
    }

    pub fn has_explicit_url_override(&self) -> bool {
        self.explicit_url_override
    }

    pub(super) fn client_for(&self, url: &str) -> &reqwest::Client {
        if is_loopback_url(url) {
            &self.loopback_client
        } else {
            &self.remote_client
        }
    }
}
