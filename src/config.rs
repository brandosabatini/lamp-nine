//! Runtime configuration, read only from environment variables.
//! Secrets (Twilio auth token, LLM API key) are never read from files in the repo.

use std::{env, path::PathBuf, time::Duration};

#[derive(Clone, Debug)]
pub struct Config {
    /// Address to bind, e.g. `0.0.0.0:8080`.
    pub bind: String,
    /// Public HTTPS base URL Twilio reaches us at (no trailing slash),
    /// e.g. `https://lamp-nine.example.com` or an ngrok URL.
    pub public_url: String,
    /// Twilio auth token, used only to validate `X-Twilio-Signature`.
    pub twilio_auth_token: Option<String>,
    /// Skip signature validation (local development only).
    pub skip_signature_validation: bool,
    /// Secret used to hash phone numbers and sign session tickets.
    pub server_secret: String,
    pub llm: LlmConfig,
    pub voice: VoiceConfig,
    pub limits: Limits,
    pub data_dir: PathBuf,
}

#[derive(Clone, Debug)]
pub struct LlmConfig {
    /// `anthropic`, `gemini`, `groq`, `openai` (any Chat Completions server) or `mock`.
    pub provider: String,
    pub api_key: Option<String>,
    pub model: String,
    pub base_url: String,
    /// `low`, `medium`, `high`... Lower effort means faster first token.
    pub effort: String,
    pub max_tokens: u32,
    /// Server-side refusal fallbacks (`default` or `off`).
    pub fallbacks: String,
    pub timeout: Duration,
}

#[derive(Clone, Debug)]
pub struct VoiceConfig {
    pub tts_provider: String,
    /// The Keeper's voice.
    pub voice: String,
    /// A second voice for "crossed line" moments (optional).
    pub echo_voice: Option<String>,
    pub transcription_provider: String,
    pub speech_model: Option<String>,
    pub language: String,
}

#[derive(Clone, Debug)]
pub struct Limits {
    pub max_call: Duration,
    pub max_calls_per_caller_per_day: u32,
    pub max_concurrent_calls: usize,
    pub max_turns_per_call: u32,
    pub silence_nudge_after: Duration,
    /// Comma separated E.164 prefixes allowed to call (empty = everyone).
    pub allowed_prefixes: Vec<String>,
    /// If the model has produced no words after this long, say a short filler ("Mm.").
    pub filler_after: Duration,
    /// Estimated TTS speaking rate, used to wait for a farewell to finish before hanging up.
    pub speech_chars_per_sec: f32,
}

fn var(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn var_or(name: &str, default: &str) -> String {
    var(name).unwrap_or_else(|| default.to_string())
}

fn num<T: std::str::FromStr>(name: &str, default: T) -> T {
    var(name).and_then(|v| v.parse().ok()).unwrap_or(default)
}

pub const DEFAULT_KEEPER_VOICE: &str = "pFZP5JQG7iQjIQuC4Bku-v4-1.0_0.45_0.8";
pub const DEFAULT_ECHO_VOICE: &str = "pqHfZKP75CvOlQylNhV4-v4-1.0_0.3_0.75";

/// Default model per provider. Gemini's default is on Google's free tier.
pub fn default_model(provider: &str) -> &'static str {
    match provider {
        "gemini" => "gemini-3.8-flash",
        // Three models, each with its own free-tier limits, used in rotation.
        "groq" => "openai/gpt-oss-120b,qwen/qwen3.8-27b,openai/gpt-oss-20b",
        "openai" => "gpt-5-mini",
        _ => "claude-opus-5-5",
    }
}

pub fn default_base_url(provider: &str) -> &'static str {
    match provider {
        "gemini" => crate::llm::openai_compat::GEMINI_BASE_URL,
        "openai" => crate::llm::openai_compat::OPENAI_BASE_URL,
        "groq" => crate::llm::openai_compat::GROQ_BASE_URL,
        _ => "https://api.anthropic.com",
    }
}

impl Config {
    pub fn from_env() -> Config {
        let provider = var_or("LLM_PROVIDER", "anthropic");
        Config {
            // PORT and RENDER_EXTERNAL_URL are set automatically by hosts such as Render.
            bind: var("BIND").unwrap_or_else(|| format!("0.0.0.0:{}", var_or("PORT", "8080"))),
            public_url: var("PUBLIC_URL")
                .or_else(|| var("RENDER_EXTERNAL_URL"))
                .unwrap_or_else(|| "http://localhost:8080".into())
                .trim_end_matches('/')
                .to_string(),
            twilio_auth_token: var("TWILIO_AUTH_TOKEN"),
            skip_signature_validation: var("SKIP_SIGNATURE_VALIDATION").is_some_and(|v| v == "true"),
            server_secret: var("SERVER_SECRET").unwrap_or_else(|| {
                tracing::warn!("SERVER_SECRET not set; using an ephemeral random secret (caller memory will not survive restarts)");
                ephemeral_secret()
            }),
            llm: LlmConfig {
                api_key: var("LLM_API_KEY").or_else(|| match provider.as_str() {
                    "gemini" => var("GEMINI_API_KEY"),
                    "openai" => var("OPENAI_API_KEY"),
                    "groq" => var("GROQ_API_KEY"),
                    _ => var("ANTHROPIC_API_KEY"),
                }),
                model: var("LLM_MODEL").unwrap_or_else(|| default_model(&provider).to_string()),
                base_url: var("LLM_BASE_URL")
                    .or_else(|| (provider == "anthropic").then(|| var("ANTHROPIC_BASE_URL")).flatten())
                    .unwrap_or_else(|| default_base_url(&provider).to_string()),
                effort: var_or("LLM_EFFORT", "low"),
                max_tokens: num("LLM_MAX_TOKENS", 1024),
                fallbacks: var_or("LLM_FALLBACKS", "default"),
                timeout: Duration::from_secs(num("LLM_TIMEOUT_SECS", 20)),
                provider,
            },
            voice: VoiceConfig {
                tts_provider: var_or("TTS_PROVIDER", "ElevenLabs"),
                // VOICE_ID-MODEL-SPEED_STABILITY_SIMILARITY. Lily (warm, British,
                // middle-aged) on ElevenLabs v4, with lower stability for a more
                // expressive, human delivery (v4 requires speed 1.0).
                voice: var_or("KEEPER_VOICE", DEFAULT_KEEPER_VOICE),
                // Bill (old, American) for the ghostly voices on a crossed line.
                echo_voice: var("ECHO_VOICE").or_else(|| Some(DEFAULT_ECHO_VOICE.into())),
                transcription_provider: var_or("TRANSCRIPTION_PROVIDER", "Deepgram"),
                speech_model: var("SPEECH_MODEL"),
                language: var_or("LANGUAGE", "en-US"),
            },
            limits: Limits {
                max_call: Duration::from_secs(num("MAX_CALL_SECS", 420)),
                max_calls_per_caller_per_day: num("MAX_CALLS_PER_CALLER_PER_DAY", 12),
                max_concurrent_calls: num("MAX_CONCURRENT_CALLS", 8),
                max_turns_per_call: num("MAX_TURNS_PER_CALL", 60),
                silence_nudge_after: Duration::from_secs(num("SILENCE_NUDGE_SECS", 18)),
                allowed_prefixes: var("ALLOWED_CALLER_PREFIXES")
                    .map(|v| v.split(',').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect())
                    .unwrap_or_default(),
                filler_after: Duration::from_millis(num("FILLER_AFTER_MS", 1800)),
                speech_chars_per_sec: num("SPEECH_CHARS_PER_SEC", 14.0),
            },
            data_dir: PathBuf::from(var_or("DATA_DIR", "./data")),
        }
    }

    /// The WebSocket URL Twilio should connect to.
    pub fn ws_url(&self) -> String {
        let base = self
            .public_url
            .replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1);
        format!("{base}/ws")
    }

    /// A config suitable for tests and the offline text harness.
    pub fn for_tests(data_dir: PathBuf) -> Config {
        Config {
            bind: "127.0.0.1:0".into(),
            public_url: "https://lamp.test".into(),
            twilio_auth_token: Some("test-auth-token".into()),
            skip_signature_validation: false,
            server_secret: "test-secret".into(),
            llm: LlmConfig {
                provider: "mock".into(),
                api_key: None,
                model: "mock".into(),
                base_url: String::new(),
                effort: "low".into(),
                max_tokens: 256,
                fallbacks: "off".into(),
                timeout: Duration::from_secs(5),
            },
            voice: VoiceConfig {
                tts_provider: "ElevenLabs".into(),
                voice: "keeper".into(),
                echo_voice: Some("echo".into()),
                transcription_provider: "Deepgram".into(),
                speech_model: None,
                language: "en-US".into(),
            },
            limits: Limits {
                max_call: Duration::from_secs(300),
                max_calls_per_caller_per_day: 3,
                max_concurrent_calls: 2,
                max_turns_per_call: 50,
                silence_nudge_after: Duration::from_secs(3600),
                allowed_prefixes: vec![],
                filler_after: Duration::from_secs(60),
                speech_chars_per_sec: 100_000.0,
            },
            data_dir,
        }
    }
}

fn ephemeral_secret() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut out = String::new();
    for _ in 0..4 {
        let mut h = RandomState::new().build_hasher();
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
        );
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}
