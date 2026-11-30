use crate::ai::ModelCooldowns;
use crate::config::AppConfig;
use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use serde_json::json;
use std::time::Duration;

const STT_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const STT_FALLBACK_MODELS: &[&str] = &["gemini-3.5-flash-lite", "gemini-3.6-flash"];

/// Transcribe 16kHz mono WAV bytes using ONLY the user's Gemini API Key.
/// Uses `gemini-3.5-transcribe` by default, with automatic cooldown & fallback to
/// `gemini-3.5-flash-lite` and `gemini-3.6-flash` on overload, rate-limit, timeout, or schema error.
pub async fn transcribe_wav(
    client: &reqwest::Client,
    config: &AppConfig,
    wav_bytes: Vec<u8>,
    cooldowns: &ModelCooldowns,
) -> Result<String, String> {
    let api_key = config.gemini_api_key.trim();
    if api_key.is_empty() {
        return Err("Chưa nhập Gemini API Key trong phần Cài đặt (⚙).".to_string());
    }

    let primary_model = if config.stt_model.trim().is_empty() {
        "gemini-3.5-transcribe"
    } else {
        config.stt_model.trim()
    };

    let audio_b64 = BASE64_STANDARD.encode(&wav_bytes);

    let mut all_candidates = Vec::with_capacity(1 + STT_FALLBACK_MODELS.len());
    all_candidates.push(primary_model.to_string());
    for &fb in STT_FALLBACK_MODELS {
        if !all_candidates.iter().any(|m| m == fb) {
            all_candidates.push(fb.to_string());
        }
    }

    let healthy: Vec<String> = all_candidates
        .iter()
        .filter(|m| cooldowns.active_code(m).is_none())
        .cloned()
        .collect();
    let candidates = if healthy.is_empty() {
        all_candidates
    } else {
        healthy
    };

    let mut errors: Vec<String> = Vec::new();
    for model in &candidates {
        match call_gemini_stt(client, api_key, model, &audio_b64).await {
            Ok(raw_text) => return Ok(filter_stt_hallucinations(&raw_text)),
            Err((code, err_msg)) => {
                if let Some(cd) = stt_cooldown_for_error(code) {
                    cooldowns.mark(model, code, cd);
                }
                if matches!(code, 401 | 403) {
                    return Err(err_msg);
                }
                errors.push(format!("{model}: {err_msg}"));
                let retryable = matches!(code, 0 | 400 | 404 | 429 | 500 | 502 | 503 | 504);
                if !retryable {
                    return Err(err_msg);
                }
            }
        }
    }

    Err(errors.join(" | "))
}

fn stt_cooldown_for_error(code: u16) -> Option<Duration> {
    match code {
        429 => Some(Duration::from_secs(60)),
        500 | 502 | 503 | 504 => Some(Duration::from_secs(45)),
        404 => Some(Duration::from_secs(300)),
        _ => None,
    }
}

fn build_stt_payload(model: &str, audio_b64: &str) -> serde_json::Value {
    let mut gen_cfg = serde_json::Map::new();
    gen_cfg.insert("maxOutputTokens".to_string(), json!(512));

    let m = model.trim().to_ascii_lowercase();
    if m.starts_with("gemini-3.5-flash-lite") || m.starts_with("gemini-3.6-flash") {
        gen_cfg.insert(
            "thinkingConfig".to_string(),
            json!({ "thinkingLevel": "minimal" }),
        );
    }

    json!({
        "contents": [{
            "role": "user",
            "parts": [
                {
                    "inline_data": {
                        "mime_type": "audio/wav",
                        "data": audio_b64
                    }
                },
                {
                    "text": "Transcribe the spoken English speech in this audio verbatim as plain text. Do NOT add timestamps, speaker labels, or commentary. If there is only silence, noise, or no clear speech, output exactly: EMPTY"
                }
            ]
        }],
        "generationConfig": serde_json::Value::Object(gen_cfg),
    })
}

async fn call_gemini_stt(
    client: &reqwest::Client,
    api_key: &str,
    model: &str,
    audio_b64: &str,
) -> Result<String, (u16, String)> {
    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
    );

    let payload = build_stt_payload(model, audio_b64);

    let send_fut = client
        .post(&url)
        .header("x-goog-api-key", api_key)
        .json(&payload)
        .send();

    let resp = tokio::time::timeout(STT_REQUEST_TIMEOUT, send_fut)
        .await
        .map_err(|_| {
            (
                504u16,
                format!(
                    "Model STT '{model}' phản hồi quá chậm (>{}s).",
                    STT_REQUEST_TIMEOUT.as_secs()
                ),
            )
        })?
        .map_err(|e| (0u16, format!("Lỗi kết nối mạng STT tới Gemini: {e}")))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        let api_msg = serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v["error"]["message"].as_str().map(|s| s.to_string()))
            .unwrap_or_else(|| body.trim().chars().take(160).collect());

        let friendly = match status.as_u16() {
            503 => format!("Model STT '{model}' đang quá tải (503). {api_msg}"),
            429 => format!("Model STT '{model}' vượt giới hạn request (429). {api_msg}"),
            401 | 403 => "Gemini API Key không hợp lệ hoặc bị từ chối quyền STT.".to_string(),
            _ => format!("Lỗi Gemini STT ({}): {api_msg}", status.as_u16()),
        };
        return Err((status.as_u16(), friendly));
    }

    let parsed: serde_json::Value = tokio::time::timeout(STT_REQUEST_TIMEOUT, resp.json())
        .await
        .map_err(|_| (504u16, format!("Đọc phản hồi STT '{model}' bị quá thời gian.")))?
        .map_err(|e| (0u16, format!("Không đọc được JSON từ Gemini STT: {e}")))?;

    let mut transcript = String::new();
    if let Some(parts) = parsed["candidates"][0]["content"]["parts"].as_array() {
        for part in parts {
            if part["thought"].as_bool() == Some(true) {
                continue;
            }
            if let Some(t) = part["text"].as_str() {
                transcript.push_str(t);
            }
        }
    }

    Ok(transcript)
}

pub fn filter_stt_hallucinations(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_lowercase();
    const ARTIFACTS: &[&str] = &[
        "empty",
        "empty.",
        "thank you.",
        "thank you",
        "thanks for watching.",
        "thanks for watching!",
        "you",
        "uh",
        "uh.",
        "um",
        "um.",
        "hmm",
        "hmm.",
        "mhm",
        "[blank_audio]",
        "[inaudible]",
        "(inaudible)",
        "[silence]",
        "(silence)",
        "silence",
        "[music]",
        "(music)",
        "[noise]",
        "(noise)",
        "(applause)",
        "(laughter)",
        "00:00",
        "...",
    ];
    if ARTIFACTS.contains(&lower.as_str()) {
        return String::new();
    }
    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_gemini_and_whisper_silence_artifacts() {
        assert_eq!(filter_stt_hallucinations("EMPTY"), "");
        assert_eq!(filter_stt_hallucinations("00:00"), "");
        assert_eq!(filter_stt_hallucinations("Thank you."), "");
        assert_eq!(filter_stt_hallucinations("  [BLANK_AUDIO]  "), "");
        assert_eq!(filter_stt_hallucinations("[inaudible]"), "");
        assert_eq!(filter_stt_hallucinations("(music)"), "");
        assert_eq!(
            filter_stt_hallucinations("Can you explain eventual consistency?"),
            "Can you explain eventual consistency?"
        );
    }

    #[test]
    fn builds_stt_payload_without_deprecated_temperature() {
        let transcribe = build_stt_payload("gemini-3.5-transcribe", "AAA");
        assert!(transcribe["generationConfig"].get("temperature").is_none());

        let lite = build_stt_payload("gemini-3.5-flash-lite", "AAA");
        assert_eq!(
            lite["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "minimal"
        );
    }
}
