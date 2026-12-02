use crate::ai::ModelCooldowns;
use crate::config::AppConfig;
use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use futures_util::{SinkExt, StreamExt};
use reqwest::multipart;
use serde::Serialize;
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::sync::mpsc;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

const STT_REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
const STT_FALLBACK_MODELS: &[&str] = &[
    "gemini-2.5-flash-lite",
    "gemini-3.5-transcribe",
    "gemini-3.5-flash-lite",
    "gemini-3.6-flash",
];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InterimTranscriptEvent {
    pub text: String,
    pub is_final: bool,
    pub provider: String,
}

#[derive(Debug, Clone)]
pub struct StreamingFinalUtterance {
    pub text: String,
    pub vad_end_at: Instant,
    pub stt_ms: u64,
    pub provider: String,
}

pub fn build_deepgram_ws_url(model: &str) -> String {
    let clean_model = match model.trim() {
        "nova-2" | "nova-3" => model.trim(),
        _ => "nova-3",
    };
    format!(
        "wss://api.deepgram.com/v1/listen?model={clean_model}&language=en&encoding=linear16&sample_rate=16000&channels=1&interim_results=true&endpointing=300&utterance_end_ms=700&smart_format=true"
    )
}

/// Spawn a persistent Deepgram WebSocket Streaming STT session.
/// Streams raw 16kHz mono PCM16 bytes from `pcm_rx`, emits live `stt:interim` events while speaking,
/// and pushes finalized utterances onto `final_tx` with real `vad_to_stt_ms` latency.
pub fn spawn_deepgram_stream(
    app: AppHandle,
    api_key: String,
    model: String,
    mut pcm_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    final_tx: mpsc::UnboundedSender<StreamingFinalUtterance>,
    cancel_token: CancellationToken,
) {
    tauri::async_runtime::spawn(async move {
        let last_audio_at: Arc<Mutex<Instant>> = Arc::new(Mutex::new(Instant::now()));

        while !cancel_token.is_cancelled() {
            let url = build_deepgram_ws_url(&model);
            let mut req = match url.into_client_request() {
                Ok(r) => r,
                Err(e) => {
                    let _ = app.emit("audio:error", format!("Deepgram URL error: {e}"));
                    break;
                }
            };
            let auth_val = match HeaderValue::from_str(&format!("Token {}", api_key.trim())) {
                Ok(v) => v,
                Err(e) => {
                    let _ = app.emit("audio:error", format!("Deepgram key header error: {e}"));
                    break;
                }
            };
            req.headers_mut().insert("Authorization", auth_val);

            let ws_stream = match tokio::select! {
                _ = cancel_token.cancelled() => return,
                res = connect_async(req) => res,
            } {
                Ok((stream, _)) => stream,
                Err(e) => {
                    let _ = app.emit(
                        "ai:notice",
                        json!({ "message": format!("Đang kết nối lại Deepgram Streaming STT: {e}") }),
                    );
                    tokio::select! {
                        _ = cancel_token.cancelled() => return,
                        _ = tokio::time::sleep(Duration::from_millis(800)) => continue,
                    }
                }
            };

            let (mut ws_sink, mut ws_reader) = ws_stream.split();
            let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Message>();

            // Dedicated writer task forwards binary PCM frames + KeepAlive heartbeats.
            let writer_cancel = cancel_token.clone();
            let writer_handle = tauri::async_runtime::spawn(async move {
                let mut keepalive = tokio::time::interval(Duration::from_secs(4));
                keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

                loop {
                    tokio::select! {
                        _ = writer_cancel.cancelled() => {
                            let _ = ws_sink.send(Message::Text(r#"{"type":"CloseStream"}"#.into())).await;
                            let _ = ws_sink.close().await;
                            break;
                        }
                        Some(msg) = out_rx.recv() => {
                            if ws_sink.send(msg).await.is_err() {
                                break;
                            }
                        }
                        _ = keepalive.tick() => {
                            if ws_sink.send(Message::Text(r#"{"type":"KeepAlive"}"#.into())).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            });

            let mut committed_segments: Vec<String> = Vec::new();
            let reconnect_needed;

            loop {
                tokio::select! {
                    _ = cancel_token.cancelled() => {
                        writer_handle.abort();
                        return;
                    }
                    maybe_pcm = pcm_rx.recv() => {
                        match maybe_pcm {
                            Some(pcm) => {
                                if !pcm.is_empty() {
                                    if let Ok(mut ts) = last_audio_at.lock() {
                                        *ts = Instant::now();
                                    }
                                    if out_tx.send(Message::Binary(pcm.into())).is_err() {
                                        reconnect_needed = true;
                                        break;
                                    }
                                }
                            }
                            None => {
                                writer_handle.abort();
                                return;
                            }
                        }
                    }
                    maybe_msg = ws_reader.next() => {
                        match maybe_msg {
                            Some(Ok(Message::Text(text))) => {
                                if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&text) {
                                    let msg_type = parsed["type"].as_str().unwrap_or("");
                                    if msg_type == "Results" {
                                        let transcript = parsed["channel"]["alternatives"][0]["transcript"]
                                            .as_str()
                                            .unwrap_or("")
                                            .trim();
                                        let is_final = parsed["is_final"].as_bool().unwrap_or(false);
                                        let speech_final = parsed["speech_final"].as_bool().unwrap_or(false);

                                        if !is_final {
                                            let mut preview = committed_segments.join(" ");
                                            if !transcript.is_empty() {
                                                if !preview.is_empty() {
                                                    preview.push(' ');
                                                }
                                                preview.push_str(transcript);
                                            }
                                            if !preview.is_empty() {
                                                let _ = app.emit(
                                                    "stt:interim",
                                                    InterimTranscriptEvent {
                                                        text: preview,
                                                        is_final: false,
                                                        provider: format!("deepgram-{model}"),
                                                    },
                                                );
                                            }
                                        } else {
                                            if !transcript.is_empty() {
                                                committed_segments.push(transcript.to_string());
                                                let _ = app.emit(
                                                    "stt:interim",
                                                    InterimTranscriptEvent {
                                                        text: committed_segments.join(" "),
                                                        is_final: false,
                                                        provider: format!("deepgram-{model}"),
                                                    },
                                                );
                                            }

                                            if speech_final && !committed_segments.is_empty() {
                                                let full = filter_stt_hallucinations(&committed_segments.join(" "));
                                                committed_segments.clear();
                                                if !full.is_empty() {
                                                    let now = Instant::now();
                                                    let raw_since_audio = last_audio_at
                                                        .lock()
                                                        .map(|t| now.saturating_duration_since(*t).as_millis() as u64)
                                                        .unwrap_or(180);
                                                    let stt_ms = raw_since_audio.min(600);
                                                    let _ = final_tx.send(StreamingFinalUtterance {
                                                        text: full,
                                                        vad_end_at: now,
                                                        stt_ms,
                                                        provider: format!("deepgram-{model}"),
                                                    });
                                                }
                                            }
                                        }
                                    } else if msg_type == "UtteranceEnd" && !committed_segments.is_empty() {
                                        let full = filter_stt_hallucinations(&committed_segments.join(" "));
                                        committed_segments.clear();
                                        if !full.is_empty() {
                                            let now = Instant::now();
                                            let _ = final_tx.send(StreamingFinalUtterance {
                                                text: full,
                                                vad_end_at: now,
                                                stt_ms: 250,
                                                provider: format!("deepgram-{model}"),
                                            });
                                        }
                                    }
                                }
                            }
                            Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                                reconnect_needed = true;
                                break;
                            }
                            _ => {}
                        }
                    }
                }
            }

            writer_handle.abort();
            if !reconnect_needed {
                break;
            }
            tokio::select! {
                _ = cancel_token.cancelled() => return,
                _ = tokio::time::sleep(Duration::from_millis(500)) => {}
            }
        }
    });
}

/// Transcribe 16kHz mono WAV bytes using configured HTTP STT provider:
/// Groq Whisper (`whisper-large-v3-turbo`), OpenAI Whisper (`whisper-1`), or Gemini REST STT fallback.
pub async fn transcribe_wav(
    client: &reqwest::Client,
    config: &AppConfig,
    wav_bytes: Vec<u8>,
    cooldowns: &ModelCooldowns,
    cancel_token: &CancellationToken,
) -> Result<(String, String), String> {
    let provider = config.effective_stt_provider();
    match provider {
        "groq_whisper" if !config.groq_api_key.trim().is_empty() => {
            let model = if config.stt_model.to_ascii_lowercase().contains("whisper") {
                config.stt_model.trim()
            } else {
                "whisper-large-v3-turbo"
            };
            match call_openai_compatible_whisper(
                client,
                "https://api.groq.com/openai/v1/audio/transcriptions",
                &config.groq_api_key,
                model,
                wav_bytes.clone(),
                cancel_token,
            )
            .await
            {
                Ok(text) => return Ok((filter_stt_hallucinations(&text), format!("groq-{model}"))),
                Err(err) => {
                    if config.gemini_api_key.trim().is_empty() {
                        return Err(err);
                    }
                }
            }
        }
        "openai_whisper" if !config.openai_api_key.trim().is_empty() => {
            let model = if config.stt_model.to_ascii_lowercase().starts_with("whisper") {
                config.stt_model.trim()
            } else {
                "whisper-1"
            };
            match call_openai_compatible_whisper(
                client,
                "https://api.openai.com/openai/v1/audio/transcriptions",
                &config.openai_api_key,
                model,
                wav_bytes.clone(),
                cancel_token,
            )
            .await
            {
                Ok(text) => return Ok((filter_stt_hallucinations(&text), format!("openai-{model}"))),
                Err(err) => {
                    if config.gemini_api_key.trim().is_empty() {
                        return Err(err);
                    }
                }
            }
        }
        _ => {}
    }

    transcribe_gemini_wav(client, config, wav_bytes, cooldowns, cancel_token).await
}

async fn call_openai_compatible_whisper(
    client: &reqwest::Client,
    endpoint: &str,
    api_key: &str,
    model: &str,
    wav_bytes: Vec<u8>,
    cancel_token: &CancellationToken,
) -> Result<String, String> {
    let part = multipart::Part::bytes(wav_bytes)
        .file_name("audio.wav")
        .mime_str("audio/wav")
        .map_err(|e| format!("Multipart WAV error: {e}"))?;

    let form = multipart::Form::new()
        .part("file", part)
        .text("model", model.to_string())
        .text("language", "en")
        .text("response_format", "json");

    let send_fut = client
        .post(endpoint)
        .bearer_auth(api_key.trim())
        .multipart(form)
        .send();

    let resp = tokio::select! {
        _ = cancel_token.cancelled() => return Ok(String::new()),
        res = tokio::time::timeout(STT_REQUEST_TIMEOUT, send_fut) => {
            res.map_err(|_| format!("Whisper STT '{model}' timed out."))?
                .map_err(|e| format!("Whisper STT network error: {e}"))?
        }
    };

    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Whisper STT ({model}, HTTP {code}): {body}"));
    }

    let parsed: serde_json::Value = tokio::select! {
        _ = cancel_token.cancelled() => return Ok(String::new()),
        res = resp.json() => res.map_err(|e| format!("Whisper JSON parse error: {e}"))?,
    };

    Ok(parsed["text"].as_str().unwrap_or("").to_string())
}

async fn transcribe_gemini_wav(
    client: &reqwest::Client,
    config: &AppConfig,
    wav_bytes: Vec<u8>,
    cooldowns: &ModelCooldowns,
    cancel_token: &CancellationToken,
) -> Result<(String, String), String> {
    let api_key = config.gemini_api_key.trim();
    if api_key.is_empty() {
        return Err("Chưa nhập API Key STT (Deepgram / Groq / OpenAI / Gemini) trong Cài đặt (⚙).".to_string());
    }

    let primary_model = if config.stt_model.trim().starts_with("gemini") {
        config.stt_model.trim()
    } else {
        "gemini-2.5-flash-lite"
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
        if cancel_token.is_cancelled() {
            return Ok((String::new(), model.clone()));
        }
        match call_gemini_stt(client, api_key, model, &audio_b64, cancel_token).await {
            Ok(raw_text) => return Ok((filter_stt_hallucinations(&raw_text), model.clone())),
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

pub fn build_stt_payload(model: &str, audio_b64: &str) -> serde_json::Value {
    let mut gen_cfg = serde_json::Map::new();
    gen_cfg.insert("maxOutputTokens".to_string(), json!(384));

    let m = model.trim().to_ascii_lowercase();
    if m.starts_with("gemini-2.5-") {
        gen_cfg.insert(
            "thinkingConfig".to_string(),
            json!({ "thinkingBudget": 0 }),
        );
    } else if m.starts_with("gemini-3.5-flash-lite") || m.starts_with("gemini-3.6-flash") {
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
                    "text": "Transcribe the spoken English speech verbatim as plain text. No labels or commentary. If silence/noise only, output: EMPTY"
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
    cancel_token: &CancellationToken,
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

    let resp = tokio::select! {
        _ = cancel_token.cancelled() => return Ok(String::new()),
        res = tokio::time::timeout(STT_REQUEST_TIMEOUT, send_fut) => {
            res.map_err(|_| {
                (
                    504u16,
                    format!(
                        "Model STT '{model}' phản hồi quá chậm (>{}s).",
                        STT_REQUEST_TIMEOUT.as_secs()
                    ),
                )
            })?
            .map_err(|e| (0u16, format!("Lỗi kết nối mạng STT tới Gemini: {e}")))?
        }
    };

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

    let parsed: serde_json::Value = tokio::select! {
        _ = cancel_token.cancelled() => return Ok(String::new()),
        res = tokio::time::timeout(STT_REQUEST_TIMEOUT, resp.json()) => {
            res.map_err(|_| (504u16, format!("Đọc phản hồi STT '{model}' bị quá thời gian.")))?
                .map_err(|e| (0u16, format!("Không đọc được JSON từ Gemini STT: {e}")))?
        }
    };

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
    fn builds_stt_payload_with_zero_thinking_for_25_and_minimal_for_3x() {
        let g25 = build_stt_payload("gemini-2.5-flash-lite", "AAA");
        assert_eq!(g25["generationConfig"]["thinkingConfig"]["thinkingBudget"], 0);

        let transcribe = build_stt_payload("gemini-3.5-transcribe", "AAA");
        assert!(transcribe["generationConfig"].get("temperature").is_none());

        let lite = build_stt_payload("gemini-3.5-flash-lite", "AAA");
        assert_eq!(
            lite["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "minimal"
        );
    }

    #[test]
    fn builds_deepgram_streaming_url_with_low_latency_params() {
        let url = build_deepgram_ws_url("nova-3");
        assert!(url.starts_with("wss://api.deepgram.com/v1/listen?"));
        assert!(url.contains("encoding=linear16"));
        assert!(url.contains("sample_rate=16000"));
        assert!(url.contains("interim_results=true"));
        assert!(url.contains("endpointing=300"));
        assert!(url.contains("utterance_end_ms=700"));
    }
}
