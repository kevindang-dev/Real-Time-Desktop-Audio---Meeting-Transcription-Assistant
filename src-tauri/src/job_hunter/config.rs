use super::types::JobHunterConfig;
use std::fs;
use std::path::PathBuf;
use tauri::{AppHandle, Manager};

pub fn job_hunter_root_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Không thể xác định app_data_dir: {e}"))?
        .join("job-hunter");
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Không thể tạo thư mục job-hunter: {e}"))?;
    Ok(dir)
}

pub fn cv_storage_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = job_hunter_root_dir(app)?.join("cv");
    fs::create_dir_all(&dir).map_err(|e| format!("Không thể tạo thư mục lưu CV: {e}"))?;
    Ok(dir)
}

pub fn browser_profile_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = job_hunter_root_dir(app)?.join("browser-profile");
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Không thể tạo thư mục Browser Profile: {e}"))?;
    Ok(dir)
}

fn config_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(job_hunter_root_dir(app)?.join("config.json"))
}

pub fn load_jh_config(app: &AppHandle) -> JobHunterConfig {
    let Ok(path) = config_path(app) else {
        return JobHunterConfig::default();
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return JobHunterConfig::default();
    };
    let mut cfg: JobHunterConfig = serde_json::from_str(&raw).unwrap_or_default();
    cfg.sanitize();
    cfg
}

pub fn save_jh_config(app: &AppHandle, config: &JobHunterConfig) -> Result<JobHunterConfig, String> {
    let path = config_path(app)?;
    let mut sanitized = config.clone();
    sanitized.sanitize();
    let json = serde_json::to_string_pretty(&sanitized)
        .map_err(|e| format!("Lỗi serialize config Job Hunter: {e}"))?;
    fs::write(path, json).map_err(|e| format!("Lỗi ghi config Job Hunter: {e}"))?;
    Ok(sanitized)
}

/// Read-only helper so the user can optionally import their existing Gemini API key
/// from Interview Copilot's config without modifying Interview Copilot at all.
pub fn read_copilot_api_key_readonly(app: &AppHandle) -> Option<String> {
    let app_dir = app.path().app_data_dir().ok()?;
    let copilot_cfg_path = app_dir.join("config.json");
    let raw = fs::read_to_string(copilot_cfg_path).ok()?;
    let parsed: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let key = parsed.get("geminiApiKey")?.as_str()?.trim().to_string();
    if key.is_empty() {
        None
    } else {
        Some(key)
    }
}
