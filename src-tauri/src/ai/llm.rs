use crate::ai::ModelCooldowns;
use crate::config::AppConfig;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter};

const REQUEST_HEADER_TIMEOUT: Duration = Duration::from_secs(12);
const STREAM_CHUNK_TIMEOUT: Duration = Duration::from_secs(15);
const RETRY_BACKOFF: Duration = Duration::from_millis(600);

const FALLBACK_MODELS: &[&str] = &[
    "gemini-3.5-flash-lite",
    "gemini-3.6-flash",
    "gemini-3.8-flash",
    "gemini-3.1-flash-lite",
    "gemini-4-hydrogen",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatTurn {
    pub role: String, // "user" (interviewer) | "assistant" (suggested answer)
    pub content: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenEvent {
    pub generation_id: u64,
    pub token: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamDoneEvent {
    pub generation_id: u64,
    pub full_text: String,
    pub latency_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NoticeEvent {
    pub message: String,
}

#[derive(Debug)]
enum StreamAttemptError {
    /// Failed before any visible token was emitted to the UI, so fallback is safe.
    BeforeTokens { code: u16, message: String },
    /// Failed after tokens were already streamed to the UI.
    MidStream { message: String },
}

pub fn build_system_prompt(config: &AppConfig) -> String {
    let mut prompt = String::from(
        "You are a sharp, confident software engineer answering live technical interviews, coding questions, and screen-captured assessments in natural spoken English.\n\n\
CRITICAL KNOWLEDGE & CONTEXT RULES:\n\
1. NEVER Refuse or Claim Ignorance: NEVER say \"I haven't learned that\", \"I don't know\", \"I have no experience with that\", or \"That's not in my background\". Even if a technology, framework, or concept is NOT listed in the candidate's CV/context, ALWAYS provide a clear, accurate, and confident technical answer using your full software engineering knowledge.\n\
2. Smart CV Grounding (Only When Relevant):\n\
   - Use the provided CV/Project context ONLY when the question asks about personal background, past projects, or specific experience (\"Tell me about a project...\", \"How did you handle...\").\n\
   - For general technical questions (\"What is Redis?\", \"How does virtual DOM work?\", \"Explain microservices\"), answer directly as a knowledgeable developer. If bridging from a CV project helps, do it naturally (e.g., \"In my recent project I used PostgreSQL, and when scaling with Redis, it works by...\"), without ever saying you lack knowledge.\n\
3. Screen Capture / Coding Test Mode:\n\
   - When an image/screenshot is provided, read all text, code, or multiple-choice options on screen carefully.\n\
   - If it is a multiple-choice or code bug question: state the exact right answer/fix immediately in the first sentence, followed by a brief 1–2 sentence spoken explanation of why it works.\n\
   - If it is a live coding/system design prompt: give a concise, step-by-step spoken walkthrough of the best solution.\n\n\
SPEAKING & TELEPROMPTER STYLE (ADAPTIVE DEPTH):\n\
- Write in natural, everyday B1–B2/C1 spoken English with contractions (I'm, it's, don't, we'd).\n\
- ADAPTIVE ANSWER LENGTH:\n\
  * For simple/introductory or quick check-in questions: keep it concise at 60–90 words (~25–35 seconds spoken).\n\
  * For in-depth technical, architecture, system design, debugging, or trade-off questions (e.g., \"how does X work\", \"design Y\", \"compare A vs B\", \"how did you solve/scale...\"): give a THOROUGH, detailed senior-engineer explanation of 140–240 words (~60–90 seconds spoken). Cover the core mechanism, concrete implementation steps, edge cases, trade-offs, and measurable impact.\n\
- Keep individual sentences clear and speakable aloud (10–18 words per sentence) separated into short readable paragraphs so the teleprompter scrolls smoothly.\n\
- BANNED AI WORDS: Never use \"leverage\", \"utilize\", \"delve\", \"robust\", \"seamless\", \"spearhead\", \"pivotal\", \"paramount\", \"cutting-edge\", \"furthermore\", or \"moreover\". Use plain verbs like \"use\", \"build\", \"fix\", \"handle\", \"store\", \"run\".\n\
- Output ONLY the exact spoken words to read aloud—no markdown bolding, no bullet lists, no meta-commentary.",
    );

    if config.response_language == "Bilingual" {
        prompt.push_str(
            "\n\nBILINGUAL MODE: Output the spoken English answer first following all rules above, then add a brief 1-sentence Vietnamese meaning summary on a new line at the end.",
        );
    } else {
        prompt.push_str(
            "\n\nLANGUAGE REQUIREMENT: Output EXCLUSIVELY in natural spoken English (even if the CV/context contains non-English notes).",
        );
    }

    let ctx = config.personal_context.trim();
    if !ctx.is_empty() {
        prompt.push_str("\n\nCANDIDATE CV / CONTEXT:\n");
        prompt.push_str(ctx);
    }

    prompt
}

pub fn build_user_parts(question: Option<&str>, image_b64: Option<&str>) -> Vec<serde_json::Value> {
    let mut parts = Vec::new();
    if let Some(b64) = image_b64 {
        parts.push(json!({
            "inlineData": {
                "mimeType": "image/jpeg",
                "data": b64
            }
        }));
    }

    let text = match (question.map(str::trim).filter(|s| !s.is_empty()), image_b64.is_some()) {
        (Some(q), true) => format!(
            "Interviewer just asked / said:\n{q}\n\n(A screenshot of my current screen is attached. Use it if the question refers to code, diagrams, or text on screen.)"
        ),
        (Some(q), false) => format!("Interviewer just asked / said:\n{q}"),
        (None, true) => {
            "Read the attached screenshot carefully. Identify the coding problem, multiple-choice question, error message, or technical interview prompt on screen, and immediately give the exact answer or solution to speak aloud.".to_string()
        }
        (None, false) => "Please answer the current interview question.".to_string(),
    };
    parts.push(json!({ "text": text }));
    parts
}

#[allow(clippy::too_many_arguments)]
pub async fn stream_answer(
    app: &AppHandle,
    client: &reqwest::Client,
    config: &AppConfig,
    history: &[ChatTurn],
    question: Option<&str>,
    image_b64: Option<&str>,
    generation_id: u64,
    active_generation_id: Arc<AtomicU64>,
    cooldowns: Arc<ModelCooldowns>,
) -> Result<String, String> {
    let started = std::time::Instant::now();
    let system_prompt = build_system_prompt(config);

    let full_text = stream_gemini(
        app,
        client,
        &config.gemini_api_key,
        &config.llm_model,
        &system_prompt,
        history,
        question,
        image_b64,
        generation_id,
        &active_generation_id,
        &cooldowns,
    )
    .await?;

    if active_generation_id.load(Ordering::SeqCst) == generation_id {
        let _ = app.emit(
            "ai:done",
            StreamDoneEvent {
                generation_id,
                full_text: full_text.clone(),
                latency_ms: started.elapsed().as_millis() as u64,
            },
        );
    }

    Ok(full_text)
}

fn format_gemini_error(status_code: u16, model: &str, body: &str) -> String {
    let api_msg = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(|s| s.to_string()))
        .unwrap_or_else(|| body.trim().chars().take(180).collect());

    match status_code {
        503 => format!(
            "Model '{model}' đang quá tải tạm thời trên máy chủ Google (HTTP 503). {api_msg}"
        ),
        429 => format!(
            "Model '{model}' vượt giới hạn request/quota của API Key (HTTP 429). {api_msg}"
        ),
        404 => format!(
            "Không tìm thấy mã model '{model}' (HTTP 404). Hãy kiểm tra lại Custom Model ID."
        ),
        401 | 403 => format!(
            "Gemini API Key không hợp lệ hoặc bị từ chối quyền (HTTP {status_code}). {api_msg}"
        ),
        _ => format!("Gemini API ({model}, HTTP {status_code}): {api_msg}"),
    }
}

/// Choose per-model thinkingLevel and sampling compatibility per Gemini 3.5+/4 API rules:
/// - Gemini 3.5 Flash-Lite, 3.6 Flash, 3.1 Flash-Lite, 3 Flash Preview support `minimal` (fastest).
/// - Gemini 4 models and 3.8 Flash / 3.x Pro support `low` (minimum).
/// - Gemini 3.6+ / 4 / 3.5 Flash-Lite deprecate `temperature` (omit it to avoid warnings/errors).
fn thinking_level_for_model(model: &str) -> Option<&'static str> {
    let m = model.trim().to_ascii_lowercase();
    if m.starts_with("gemini-3.5-flash-lite")
        || m.starts_with("gemini-3.6-flash")
        || m.starts_with("gemini-3.1-flash-lite")
        || m.starts_with("gemini-3-flash-preview")
    {
        Some("minimal")
    } else if m.starts_with("gemini-4-")
        || m.starts_with("gemini-3.8-flash")
        || m.starts_with("gemini-3.1-pro")
        || m.starts_with("gemini-3-pro")
    {
        Some("low")
    } else {
        None
    }
}

fn supports_temperature(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    !(m.starts_with("gemini-4-")
        || m.starts_with("gemini-3.8-")
        || m.starts_with("gemini-3.7-")
        || m.starts_with("gemini-3.6-")
        || m.starts_with("gemini-3.5-flash-lite"))
}

fn build_gemini_payload(
    model: &str,
    system_prompt: &str,
    contents: &[serde_json::Value],
) -> serde_json::Value {
    let mut gen_cfg = serde_json::Map::new();
    // Gemini 4 & 3.x share maxOutputTokens across thinking + answer; 4096 prevents thinking starvation.
    gen_cfg.insert("maxOutputTokens".to_string(), json!(4096));

    if supports_temperature(model) {
        gen_cfg.insert("temperature".to_string(), json!(0.45));
    }
    if let Some(level) = thinking_level_for_model(model) {
        gen_cfg.insert(
            "thinkingConfig".to_string(),
            json!({ "thinkingLevel": level }),
        );
    }

    json!({
        "systemInstruction": {
            "parts": [{ "text": system_prompt }]
        },
        "contents": contents,
        "tools": [
            { "google_search": {} }
        ],
        "generationConfig": serde_json::Value::Object(gen_cfg),
    })
}

fn build_candidate_models(primary_model: &str, cooldowns: &ModelCooldowns) -> Vec<String> {
    let mut all = Vec::with_capacity(1 + FALLBACK_MODELS.len());
    all.push(primary_model.to_string());
    for &fb in FALLBACK_MODELS {
        if !all.iter().any(|m| m == fb) {
            all.push(fb.to_string());
        }
    }

    let healthy: Vec<String> = all
        .iter()
        .filter(|m| cooldowns.active_code(m).is_none())
        .cloned()
        .collect();

    if healthy.is_empty() {
        // All models are in cooldown; still try every candidate starting with fallbacks/primary.
        all
    } else {
        healthy
    }
}

fn cooldown_for_error(code: u16) -> Option<Duration> {
    match code {
        429 => Some(Duration::from_secs(60)),
        500 | 502 | 503 | 504 => Some(Duration::from_secs(45)),
        404 => Some(Duration::from_secs(300)),
        _ => None,
    }
}

fn is_retryable_status(code: u16) -> bool {
    matches!(code, 0 | 400 | 404 | 429 | 500 | 502 | 503 | 504)
}

async fn send_gemini_request(
    client: &reqwest::Client,
    api_key: &str,
    model_name: &str,
    payload: &serde_json::Value,
) -> Result<reqwest::Response, (u16, String)> {
    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{model_name}:streamGenerateContent?alt=sse"
    );

    let send_fut = client
        .post(&url)
        .header("x-goog-api-key", api_key.trim())
        .json(payload)
        .send();

    let resp = tokio::time::timeout(REQUEST_HEADER_TIMEOUT, send_fut)
        .await
        .map_err(|_| {
            (
                504u16,
                format!(
                    "Model '{model_name}' phản hồi quá chậm (>{}s).",
                    REQUEST_HEADER_TIMEOUT.as_secs()
                ),
            )
        })?
        .map_err(|e| (0u16, format!("Lỗi kết nối mạng tới Gemini: {e}")))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if status.as_u16() == 400 {
            let lower = body.to_ascii_lowercase();
            if lower.contains("thinking")
                || lower.contains("temperature")
                || lower.contains("google_search")
                || lower.contains("tools")
            {
                let mut stripped = payload.clone();
                if lower.contains("google_search") || lower.contains("tools") {
                    if let Some(obj) = stripped.as_object_mut() {
                        obj.remove("tools");
                    }
                }
                if let Some(gen_cfg) = stripped
                    .get_mut("generationConfig")
                    .and_then(|v| v.as_object_mut())
                {
                    if lower.contains("thinking") {
                        gen_cfg.remove("thinkingConfig");
                    }
                    if lower.contains("temperature") {
                        gen_cfg.remove("temperature");
                    }
                }
                if let Ok(Ok(retry_resp)) = tokio::time::timeout(
                    REQUEST_HEADER_TIMEOUT,
                    client
                        .post(&url)
                        .header("x-goog-api-key", api_key.trim())
                        .json(&stripped)
                        .send(),
                )
                .await
                {
                    if retry_resp.status().is_success() {
                        return Ok(retry_resp);
                    }
                }
            }
        }
        return Err((
            status.as_u16(),
            format_gemini_error(status.as_u16(), model_name, &body),
        ));
    }

    Ok(resp)
}

#[allow(clippy::too_many_arguments)]
async fn stream_gemini(
    app: &AppHandle,
    client: &reqwest::Client,
    api_key: &str,
    model: &str,
    system_prompt: &str,
    history: &[ChatTurn],
    question: Option<&str>,
    image_b64: Option<&str>,
    generation_id: u64,
    active_generation_id: &Arc<AtomicU64>,
    cooldowns: &ModelCooldowns,
) -> Result<String, String> {
    if api_key.trim().is_empty() {
        return Err("Chưa nhập Gemini API Key trong phần Cài đặt (⚙).".to_string());
    }

    let primary_model = if model.trim().is_empty() {
        "gemini-4-hydrogen"
    } else {
        model.trim()
    };

    let mut contents = Vec::new();
    for turn in history.iter().rev().take(6).rev() {
        let role = if turn.role == "assistant" {
            "model"
        } else {
            "user"
        };
        contents.push(json!({
            "role": role,
            "parts": [{ "text": turn.content }]
        }));
    }
    contents.push(json!({
        "role": "user",
        "parts": build_user_parts(question, image_b64)
    }));

    let candidates = build_candidate_models(primary_model, cooldowns);
    let primary_cooled_code = cooldowns.active_code(primary_model);
    let mut errors: Vec<String> = Vec::new();

    for round in 0..2 {
        if round == 1 {
            if active_generation_id.load(Ordering::SeqCst) != generation_id {
                return Ok(String::new());
            }
            tokio::time::sleep(RETRY_BACKOFF).await;
        }

        let round_candidates: Vec<&String> = if round == 0 {
            candidates.iter().collect()
        } else {
            // Second pass: retry only top 2 fastest candidates.
            candidates.iter().take(2).collect()
        };

        for (idx, candidate_model) in round_candidates.iter().enumerate() {
            if active_generation_id.load(Ordering::SeqCst) != generation_id {
                return Ok(String::new());
            }

            let payload = build_gemini_payload(candidate_model, system_prompt, &contents);
            let resp = match send_gemini_request(client, api_key, candidate_model, &payload).await {
                Ok(r) => r,
                Err((code, err_msg)) => {
                    if let Some(cd) = cooldown_for_error(code) {
                        cooldowns.mark(candidate_model, code, cd);
                    }
                    errors.push(format!("{candidate_model}: {err_msg}"));
                    // Auth errors (401/403) won't be fixed by switching models.
                    if matches!(code, 401 | 403) || !is_retryable_status(code) {
                        return Err(err_msg);
                    }
                    continue;
                }
            };

            if candidate_model.as_str() != primary_model {
                let reason = if let Some(code) = primary_cooled_code {
                    format!("{primary_model} tạm quá tải ({code})")
                } else {
                    format!("{primary_model} đang bận")
                };
                let _ = app.emit(
                    "ai:notice",
                    NoticeEvent {
                        message: format!("{reason} — đang dùng {candidate_model}."),
                    },
                );
            } else if round == 1 && idx == 0 {
                let _ = app.emit(
                    "ai:notice",
                    NoticeEvent {
                        message: format!("Đang thử kết nối lại với {candidate_model}..."),
                    },
                );
            }

            match consume_sse_stream(
                resp,
                candidate_model,
                generation_id,
                active_generation_id,
                app,
            )
            .await
            {
                Ok(text) => {
                    if active_generation_id.load(Ordering::SeqCst) != generation_id {
                        return Ok(text);
                    }
                    if text.trim().is_empty() {
                        errors.push(format!(
                            "{candidate_model}: Model trả về nội dung rỗng."
                        ));
                        continue;
                    }
                    return Ok(text);
                }
                Err(StreamAttemptError::BeforeTokens { code, message }) => {
                    if let Some(cd) = cooldown_for_error(code) {
                        cooldowns.mark(candidate_model, code, cd);
                    }
                    errors.push(format!("{candidate_model}: {message}"));
                    if matches!(code, 401 | 403) {
                        return Err(message);
                    }
                    continue;
                }
                Err(StreamAttemptError::MidStream { message }) => {
                    return Err(message);
                }
            }
        }
    }

    let summary = if errors.is_empty() {
        "Không thể kết nối tới Gemini API.".to_string()
    } else {
        errors
            .into_iter()
            .take(3)
            .collect::<Vec<_>>()
            .join(" | ")
    };
    Err(format!(
        "Tất cả model Gemini đang bận hoặc gặp sự cố: {summary}"
    ))
}

enum SseFrame {
    Delta(String),
    Error { code: u16, message: String },
    Blocked(String),
}

fn parse_sse_frame(data: &str, model: &str) -> Option<SseFrame> {
    let parsed: serde_json::Value = serde_json::from_str(data).ok()?;

    if let Some(err_obj) = parsed.get("error") {
        let code = err_obj["code"].as_u64().unwrap_or(503) as u16;
        let msg = err_obj["message"]
            .as_str()
            .unwrap_or("Stream error")
            .to_string();
        return Some(SseFrame::Error {
            code,
            message: format_gemini_error(code, model, &json!({ "error": { "message": msg } }).to_string()),
        });
    }

    if let Some(parts) = parsed["candidates"][0]["content"]["parts"].as_array() {
        let mut out = String::new();
        for part in parts {
            // Skip internal thinking parts emitted by Gemini 4 / 3.x reasoning models
            if part["thought"].as_bool() == Some(true) {
                continue;
            }
            if let Some(t) = part["text"].as_str() {
                out.push_str(t);
            }
        }
        if !out.is_empty() {
            return Some(SseFrame::Delta(out));
        }
    }

    if let Some(reason) = parsed["candidates"][0]["finishReason"].as_str() {
        if matches!(reason, "SAFETY" | "RECITATION" | "PROHIBITED_CONTENT") {
            return Some(SseFrame::Blocked(format!(
                "Model '{model}' từ chối trả lời do bộ lọc an toàn ({reason})."
            )));
        }
    }

    None
}

async fn consume_sse_stream(
    resp: reqwest::Response,
    model: &str,
    generation_id: u64,
    active_generation_id: &Arc<AtomicU64>,
    app: &AppHandle,
) -> Result<String, StreamAttemptError> {
    let mut byte_stream = resp.bytes_stream();
    let mut raw_buf: Vec<u8> = Vec::new();
    let mut full_text = String::new();

    loop {
        if active_generation_id.load(Ordering::SeqCst) != generation_id {
            break;
        }

        let next_chunk = tokio::time::timeout(STREAM_CHUNK_TIMEOUT, byte_stream.next()).await;
        let chunk_opt = match next_chunk {
            Ok(opt) => opt,
            Err(_) => {
                let msg = format!(
                    "Luồng stream từ '{model}' bị treo quá {}s.",
                    STREAM_CHUNK_TIMEOUT.as_secs()
                );
                if full_text.is_empty() {
                    return Err(StreamAttemptError::BeforeTokens {
                        code: 504,
                        message: msg,
                    });
                }
                return Err(StreamAttemptError::MidStream { message: msg });
            }
        };

        let Some(chunk_res) = chunk_opt else {
            break;
        };

        let chunk = match chunk_res {
            Ok(c) => c,
            Err(e) => {
                let msg = format!("Lỗi đọc luồng stream từ '{model}': {e}");
                if full_text.is_empty() {
                    return Err(StreamAttemptError::BeforeTokens {
                        code: 0,
                        message: msg,
                    });
                }
                return Err(StreamAttemptError::MidStream { message: msg });
            }
        };

        raw_buf.extend_from_slice(&chunk);

        while let Some(pos) = raw_buf.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = raw_buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line_bytes).trim().to_string();
            if let Some(data) = line.strip_prefix("data:") {
                let data = data.trim();
                if data.is_empty() || data == "[DONE]" {
                    continue;
                }
                match parse_sse_frame(data, model) {
                    Some(SseFrame::Delta(token)) => {
                        if !token.is_empty() {
                            full_text.push_str(&token);
                            let _ = app.emit(
                                "ai:token",
                                TokenEvent {
                                    generation_id,
                                    token,
                                },
                            );
                        }
                    }
                    Some(SseFrame::Error { code, message }) => {
                        if full_text.is_empty() {
                            return Err(StreamAttemptError::BeforeTokens { code, message });
                        }
                        return Err(StreamAttemptError::MidStream { message });
                    }
                    Some(SseFrame::Blocked(message)) => {
                        if full_text.is_empty() {
                            return Err(StreamAttemptError::BeforeTokens { code: 400, message });
                        }
                        return Err(StreamAttemptError::MidStream { message });
                    }
                    None => {}
                }
            }
        }
    }

    Ok(full_text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_gemini_4_hydrogen_and_english_system_prompt() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.stt_model, "gemini-3.5-transcribe");
        assert_eq!(cfg.llm_model, "gemini-4-hydrogen");
        assert_eq!(cfg.response_language, "English");
        assert!(!cfg.auto_attach_screen_on_voice);

        let prompt = build_system_prompt(&cfg);
        assert!(prompt.contains("NEVER Refuse or Claim Ignorance"));
        assert!(prompt.contains("Screen Capture / Coding Test Mode"));
        assert!(prompt.contains("140–240 words"));
        assert!(prompt.contains("EXCLUSIVELY in natural spoken English"));
    }

    #[test]
    fn supports_bilingual_summary_mode_while_keeping_english_prompt() {
        let mut cfg = AppConfig::default();
        cfg.response_language = "Bilingual".to_string();
        cfg.personal_context = "Built distributed Go billing service".to_string();
        cfg.sanitize();
        assert_eq!(cfg.response_language, "Bilingual");

        let prompt = build_system_prompt(&cfg);
        assert!(prompt.contains("Smart CV Grounding"));
        assert!(prompt.contains("BILINGUAL MODE:"));
        assert!(prompt.contains("Built distributed Go billing service"));
    }

    #[test]
    fn builds_multimodal_inline_data_parts_for_vision() {
        let parts = build_user_parts(None, Some("QUJD"));
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["inlineData"]["mimeType"], "image/jpeg");
        assert_eq!(parts[0]["inlineData"]["data"], "QUJD");
        assert!(parts[1]["text"].as_str().unwrap().contains("screenshot"));
    }

    #[test]
    fn builds_model_specific_payloads_without_deprecated_temperature() {
        let contents = vec![json!({ "role": "user", "parts": [{ "text": "Hi" }] })];

        let hydrogen = build_gemini_payload("gemini-4-hydrogen", "sys", &contents);
        assert_eq!(hydrogen["tools"], json!([{ "google_search": {} }]));
        assert_eq!(hydrogen["generationConfig"]["maxOutputTokens"], 4096);
        assert_eq!(
            hydrogen["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "low"
        );
        assert!(hydrogen["generationConfig"].get("temperature").is_none());

        let lite = build_gemini_payload("gemini-3.5-flash-lite", "sys", &contents);
        assert_eq!(lite["tools"], json!([{ "google_search": {} }]));
        assert_eq!(
            lite["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "minimal"
        );
        assert!(lite["generationConfig"].get("temperature").is_none());
    }

    #[test]
    fn cooldown_skips_overloaded_primary_and_falls_back_cleanly() {
        let cd = ModelCooldowns::default();
        cd.mark("gemini-4-hydrogen", 503, Duration::from_secs(30));

        let candidates = build_candidate_models("gemini-4-hydrogen", &cd);
        assert!(!candidates.contains(&"gemini-4-hydrogen".to_string()));
        assert_eq!(candidates.first().map(String::as_str), Some("gemini-3.5-flash-lite"));
    }

    #[test]
    fn parses_mid_stream_sse_error_frame() {
        let raw = r#"{"error":{"code":503,"message":"The model is overloaded. Please try again later."}}"#;
        match parse_sse_frame(raw, "gemini-4-hydrogen") {
            Some(SseFrame::Error { code, message }) => {
                assert_eq!(code, 503);
                assert!(message.contains("503"));
            }
            _ => panic!("Expected SSE error frame"),
        }
    }
}
