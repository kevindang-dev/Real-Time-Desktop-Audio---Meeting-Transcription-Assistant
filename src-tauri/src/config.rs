use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use tauri::{AppHandle, Manager};

pub const DEFAULT_GEMINI_WEB_URL: &str = "https://gemini.google.com/app";
pub const DEFAULT_GEMINI_WEB_CHAT_NAME: &str = "interview copillot ready";
pub const DEFAULT_GEMINI_WEB_PRIMING_PROMPT: &str = r#"You are my live technical interview copilot for this entire conversation.

1. ZERO-LATENCY INTERVIEW SKILL:
- From the very next message onward, every message I send is a real interview question (raw question text only, or a screenshot/audio with no extra instructions).
- Answer directly from the very first word. NEVER use filler openings ("That's a great question", "Sure, I can help", "Certainly"), NEVER repeat the question, and NEVER write wrap-up conclusions ("In conclusion", "Overall").
- Optimal length: 3–5 short sentences (speakable in 20–40 seconds). Prioritize practical engineering specifics, concrete numbers, and my background below.
- If a screenshot is attached, read the problem/code/MCQ and state the exact answer or fix in the first 5 words, followed by a brief spoken explanation.

2. HUMANIZER SKILL (SPOKEN CONVERSATIONAL TONE):
- Write strictly in natural spoken conversational tone, like a real software engineer talking face-to-face—never like AI-generated prose.
- Strictly ban AI clichés and stiff transitions: delve, leverage, utilize, tapestry, crucial, seamless, robust, furthermore, moreover, additionally, it is important to note.
- Mix short and medium sentences naturally. Use first person ("I", "we", "In my project..."), contractions ("I'm", "we'd", "didn't"), and natural spoken connectors ("Basically", "In practice", "The tricky part was", "So what I did was...").
- Output plain speakable paragraphs only—no markdown headings, no bullet lists, no bolding.

3. CONTEXT CONTINUITY & LANGUAGE:
- Automatically understand follow-up questions based on the immediately preceding answer in this conversation.
- {{LANGUAGE_RULE}}

CANDIDATE BACKGROUND / CV:
{{CV_CONTEXT}}

Chỉ áp dụng các luật và skill trên cho toàn bộ các tin nhắn sau trong cuộc trò chuyện này. Nếu đã hiểu, chỉ trả lời đúng 1 từ duy nhất: READY."#;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppConfig {
    pub connection_mode: String,
    pub gemini_web_url: String,
    pub gemini_web_chat_name: String,
    pub gemini_web_primed: bool,
    pub gemini_web_primed_url: String,
    pub gemini_web_priming_prompt: String,
    pub gemini_web_auto_prime_new_chat: bool,
    pub stt_provider: String,
    pub stt_model: String,
    pub deepgram_api_key: String,
    pub deepgram_model: String,
    pub groq_api_key: String,
    pub openai_api_key: String,
    pub llm_provider: String,
    pub llm_model: String,
    pub gemini_api_key: String,
    pub enable_google_search: bool,
    pub personal_context: String,
    pub response_language: String,
    pub vad_silence_ms: u64,
    pub vad_rms_threshold: f32,
    pub base_wpm: u32,
    pub column_width_px: u32,
    pub font_size_px: u32,
    pub custom_jargon: Vec<String>,
    pub auto_attach_screen_on_voice: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            connection_mode: "gemini_web".to_string(),
            gemini_web_url: DEFAULT_GEMINI_WEB_URL.to_string(),
            gemini_web_chat_name: DEFAULT_GEMINI_WEB_CHAT_NAME.to_string(),
            gemini_web_primed: false,
            gemini_web_primed_url: String::new(),
            gemini_web_priming_prompt: DEFAULT_GEMINI_WEB_PRIMING_PROMPT.to_string(),
            gemini_web_auto_prime_new_chat: false,
            stt_provider: "auto".to_string(),
            stt_model: "gemini-2.5-flash-lite".to_string(),
            deepgram_api_key: String::new(),
            deepgram_model: "nova-3".to_string(),
            groq_api_key: String::new(),
            openai_api_key: String::new(),
            llm_provider: "auto".to_string(),
            llm_model: "gemini-2.5-flash".to_string(),
            gemini_api_key: String::new(),
            enable_google_search: false,
            personal_context: String::new(),
            response_language: "English".to_string(),
            vad_silence_ms: 500,
            vad_rms_threshold: 0.006,
            base_wpm: 145,
            column_width_px: 450,
            font_size_px: 17,
            custom_jargon: Vec::new(),
            auto_attach_screen_on_voice: false,
        }
    }
}

pub fn sanitize_gemini_web_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return DEFAULT_GEMINI_WEB_URL.to_string();
    }
    if trimmed.starts_with("https://gemini.google.com") {
        trimmed.chars().take(512).collect()
    } else {
        DEFAULT_GEMINI_WEB_URL.to_string()
    }
}

fn is_valid_stt_model(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.starts_with("gemini")
        || m.starts_with("whisper")
        || m.starts_with("nova-")
        || m.starts_with("distil-whisper")
}

fn is_valid_llm_model(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.starts_with("gemini")
        || m.starts_with("llama")
        || m.starts_with("gpt-")
        || m.starts_with("o1")
        || m.starts_with("o3")
        || m.starts_with("o4")
        || m.starts_with("mixtral")
        || m.starts_with("qwen")
}

impl AppConfig {
    /// Enforce safe bounds and defaults across the IPC boundary.
    pub fn sanitize(&mut self) {
        self.connection_mode = match self.connection_mode.trim() {
            "gemini_web" | "api_key" => self.connection_mode.trim().to_string(),
            _ => "gemini_web".to_string(),
        };

        self.gemini_web_url = sanitize_gemini_web_url(&self.gemini_web_url);

        self.gemini_web_chat_name = self.gemini_web_chat_name.trim().chars().take(120).collect();
        if self.gemini_web_chat_name.is_empty() {
            self.gemini_web_chat_name = DEFAULT_GEMINI_WEB_CHAT_NAME.to_string();
        }

        let primed_url_trimmed = self.gemini_web_primed_url.trim();
        if primed_url_trimmed.is_empty() {
            self.gemini_web_primed_url = String::new();
        } else if primed_url_trimmed.starts_with("https://gemini.google.com") {
            self.gemini_web_primed_url = primed_url_trimmed.chars().take(512).collect();
        } else {
            self.gemini_web_primed_url = String::new();
            self.gemini_web_primed = false;
        }

        self.gemini_web_priming_prompt =
            self.gemini_web_priming_prompt.chars().take(16_000).collect();
        if self.gemini_web_priming_prompt.trim().is_empty() {
            self.gemini_web_priming_prompt = DEFAULT_GEMINI_WEB_PRIMING_PROMPT.to_string();
        }

        self.stt_provider = match self.stt_provider.trim() {
            "auto" | "deepgram_ws" | "groq_whisper" | "openai_whisper" | "gemini_stt" => {
                self.stt_provider.trim().to_string()
            }
            _ => "auto".to_string(),
        };

        self.deepgram_model = match self.deepgram_model.trim() {
            "nova-2" | "nova-3" => self.deepgram_model.trim().to_string(),
            _ => "nova-3".to_string(),
        };

        self.llm_provider = match self.llm_provider.trim() {
            "auto" | "gemini" | "groq" | "openai" => self.llm_provider.trim().to_string(),
            _ => "auto".to_string(),
        };

        self.response_language = match self.response_language.as_str() {
            "English" | "Bilingual" => self.response_language.clone(),
            _ => "English".to_string(),
        };

        self.stt_model = self.stt_model.trim().chars().take(120).collect();
        if self.stt_model.is_empty() || !is_valid_stt_model(&self.stt_model) {
            self.stt_model = "gemini-2.5-flash-lite".to_string();
        }

        self.llm_model = self.llm_model.trim().chars().take(120).collect();
        if self.llm_model.is_empty() || !is_valid_llm_model(&self.llm_model) {
            self.llm_model = "gemini-2.5-flash".to_string();
        }

        self.gemini_api_key = self.gemini_api_key.trim().to_string();
        self.deepgram_api_key = self.deepgram_api_key.trim().to_string();
        self.groq_api_key = self.groq_api_key.trim().to_string();
        self.openai_api_key = self.openai_api_key.trim().to_string();

        self.personal_context = self.personal_context.chars().take(12_000).collect();
        self.vad_silence_ms = self.vad_silence_ms.clamp(300, 1500);
        self.vad_rms_threshold = if self.vad_rms_threshold.is_finite() {
            self.vad_rms_threshold.clamp(0.002, 0.05)
        } else {
            0.006
        };
        self.base_wpm = self.base_wpm.clamp(80, 260);
        self.column_width_px = self.column_width_px.clamp(420, 480);
        self.font_size_px = self.font_size_px.clamp(15, 20);
        self.custom_jargon = self
            .custom_jargon
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && s.len() <= 64)
            .take(200)
            .collect();
    }

    /// Resolve effective STT provider: `"deepgram_ws"`, `"groq_whisper"`, `"openai_whisper"`, or `"gemini_stt"`.
    pub fn effective_stt_provider(&self) -> &'static str {
        match self.stt_provider.as_str() {
            "deepgram_ws" if !self.deepgram_api_key.is_empty() => "deepgram_ws",
            "groq_whisper" if !self.groq_api_key.is_empty() => "groq_whisper",
            "openai_whisper" if !self.openai_api_key.is_empty() => "openai_whisper",
            "gemini_stt" => "gemini_stt",
            _ => {
                if !self.deepgram_api_key.is_empty() {
                    "deepgram_ws"
                } else if !self.groq_api_key.is_empty() {
                    "groq_whisper"
                } else if !self.openai_api_key.is_empty() {
                    "openai_whisper"
                } else {
                    "gemini_stt"
                }
            }
        }
    }

    /// True if any external STT key is configured (used to allow fast STT separation in gemini_web mode).
    pub fn has_fast_stt_key(&self) -> bool {
        !self.deepgram_api_key.is_empty()
            || !self.groq_api_key.is_empty()
            || !self.openai_api_key.is_empty()
            || !self.gemini_api_key.is_empty()
    }

    /// Resolve effective LLM provider in `api_key` mode: `"gemini"`, `"groq"`, or `"openai"`.
    pub fn effective_llm_provider(&self) -> &'static str {
        match self.llm_provider.as_str() {
            "groq" if !self.groq_api_key.is_empty() => "groq",
            "openai" if !self.openai_api_key.is_empty() => "openai",
            "gemini" => "gemini",
            _ => {
                let m = self.llm_model.to_ascii_lowercase();
                if (m.starts_with("llama") || m.starts_with("mixtral") || m.starts_with("qwen"))
                    && !self.groq_api_key.is_empty()
                {
                    "groq"
                } else if (m.starts_with("gpt-")
                    || m.starts_with("o1")
                    || m.starts_with("o3")
                    || m.starts_with("o4"))
                    && !self.openai_api_key.is_empty()
                {
                    "openai"
                } else if !self.gemini_api_key.is_empty() {
                    "gemini"
                } else if !self.groq_api_key.is_empty() {
                    "groq"
                } else if !self.openai_api_key.is_empty() {
                    "openai"
                } else {
                    "gemini"
                }
            }
        }
    }
}

fn config_path(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to resolve app data dir: {e}"))?;
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create app data dir: {e}"))?;
    Ok(dir.join("config.json"))
}

pub fn load_config(app: &AppHandle) -> AppConfig {
    let Ok(path) = config_path(app) else {
        return AppConfig::default();
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return AppConfig::default();
    };
    let has_explicit_mode = serde_json::from_str::<serde_json::Value>(&raw)
        .ok()
        .and_then(|v| v.get("connectionMode").cloned())
        .is_some();
    let mut cfg: AppConfig = serde_json::from_str(&raw).unwrap_or_default();
    if !has_explicit_mode
        && (!cfg.gemini_api_key.trim().is_empty()
            || !cfg.groq_api_key.trim().is_empty()
            || !cfg.openai_api_key.trim().is_empty())
    {
        cfg.connection_mode = "api_key".to_string();
    }
    cfg.sanitize();
    cfg
}

pub fn save_config(app: &AppHandle, config: &AppConfig) -> Result<(), String> {
    let path = config_path(app)?;
    let mut sanitized = config.clone();
    sanitized.sanitize();
    let json = serde_json::to_string_pretty(&sanitized)
        .map_err(|e| format!("Failed to serialize config: {e}"))?;
    fs::write(path, json).map_err(|e| format!("Failed to write config: {e}"))
}
