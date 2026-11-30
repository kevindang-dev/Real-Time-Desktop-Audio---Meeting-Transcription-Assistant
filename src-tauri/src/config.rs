use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use tauri::{AppHandle, Manager};

pub const DEFAULT_GEMINI_WEB_URL: &str = "https://gemini.google.com/app";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppConfig {
    pub connection_mode: String,
    pub gemini_web_url: String,
    pub stt_model: String,
    pub llm_model: String,
    pub gemini_api_key: String,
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
            stt_model: "gemini-3.5-transcribe".to_string(),
            llm_model: "gemini-4-hydrogen".to_string(),
            gemini_api_key: String::new(),
            personal_context: String::new(),
            response_language: "English".to_string(),
            vad_silence_ms: 950,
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

impl AppConfig {
    /// Enforce safe bounds and defaults across the IPC boundary.
    pub fn sanitize(&mut self) {
        self.connection_mode = match self.connection_mode.trim() {
            "gemini_web" | "api_key" => self.connection_mode.trim().to_string(),
            _ => "gemini_web".to_string(),
        };

        self.gemini_web_url = sanitize_gemini_web_url(&self.gemini_web_url);

        self.response_language = match self.response_language.as_str() {
            "English" | "Bilingual" => self.response_language.clone(),
            _ => "English".to_string(),
        };

        self.stt_model = self.stt_model.trim().chars().take(120).collect();
        if self.stt_model.is_empty() || !self.stt_model.starts_with("gemini") {
            self.stt_model = "gemini-3.5-transcribe".to_string();
        }

        self.llm_model = self.llm_model.trim().chars().take(120).collect();
        if self.llm_model.is_empty() || !self.llm_model.starts_with("gemini") {
            self.llm_model = "gemini-4-hydrogen".to_string();
        }

        self.gemini_api_key = self.gemini_api_key.trim().to_string();
        self.personal_context = self.personal_context.chars().take(12_000).collect();
        self.vad_silence_ms = self.vad_silence_ms.clamp(600, 2000);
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
    if !has_explicit_mode && !cfg.gemini_api_key.trim().is_empty() {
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
