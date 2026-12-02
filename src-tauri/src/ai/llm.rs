use crate::ai::{ModelCooldowns, PipelineTelemetryEvent};
use crate::config::AppConfig;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio_util::sync::CancellationToken;

const REQUEST_HEADER_TIMEOUT: Duration = Duration::from_secs(10);
const STREAM_CHUNK_TIMEOUT: Duration = Duration::from_secs(12);
const RETRY_BACKOFF: Duration = Duration::from_millis(350);

const GEMINI_FALLBACK_MODELS: &[&str] = &[
    "gemini-2.5-flash",
    "gemini-2.5-flash-lite",
    "gemini-3.5-flash-lite",
    "gemini-3.6-flash",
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

#[derive(Debug, Clone)]
pub struct TelemetrySeed {
    pub stt_ms: u64,
    pub vad_end_at: Option<Instant>,
    pub stt_provider: String,
    pub llm_provider: String,
}

#[derive(Debug)]
enum StreamAttemptError {
    BeforeTokens { code: u16, message: String },
    MidStream { message: String },
    Cancelled,
}

#[derive(Copy, Clone)]
enum StreamFormat {
    GeminiSse,
    OpenAiSse,
}

pub fn build_system_prompt(config: &AppConfig) -> String {
    let mut prompt = String::from(
        "You are a senior software engineer answering live technical interviews and coding/screen assessments in natural spoken English.\n\
OPENING RULE: Deliver the direct answer, core conclusion, or exact fix within the very first 5 words—zero filler openings (never say \"That's a great question\", \"Sure\", or \"Certainly\").\n\
RULES:\n\
1. Never refuse or claim lack of experience; always give a confident, accurate technical answer.\n\
2. Use the candidate CV/context only when relevant to background or project questions; bridge naturally for general questions.\n\
3. If a screenshot is attached, identify the question/bug/MCQ and state the exact answer first, followed by a brief spoken explanation.\n\
4. Spoken style: everyday English with contractions (I'm, it's, don't), short speakable sentences (10–18 words), separated into short paragraphs.\n\
5. Depth: 60–90 words for quick questions; 140–220 words covering mechanism, trade-offs, and impact for architecture/deep-dive questions.\n\
6. No markdown formatting, no bullet lists, no banned filler buzzwords (\"leverage\", \"utilize\", \"delve\", \"robust\", \"seamless\"). Output ONLY words to speak aloud.",
    );

    if config.response_language == "Bilingual" {
        prompt.push_str(
            "\nBILINGUAL: Give the spoken English answer first, then 1 short Vietnamese meaning summary line at the end.",
        );
    } else {
        prompt.push_str("\nLANGUAGE: Output EXCLUSIVELY in natural spoken English.");
    }

    let ctx = config.personal_context.trim();
    if !ctx.is_empty() {
        prompt.push_str("\n\nCV/CONTEXT:\n");
        let compact_ctx: String = ctx.chars().take(6000).collect();
        prompt.push_str(&compact_ctx);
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
            "Interviewer: {q}\n(Screenshot attached. Answer directly starting with the core point.)"
        ),
        (Some(q), false) => format!("Interviewer: {q}"),
        (None, true) => {
            "Read the attached screenshot (coding problem, MCQ, error, or prompt) and state the exact answer immediately to speak aloud.".to_string()
        }
        (None, false) => "Answer the current interview question directly.".to_string(),
    };
    parts.push(json!({ "text": text }));
    parts
}

/// Sliding context window: keeps only the most recent 4 turns (up to 6 if compact)
/// and truncates long prior assistant replies to minimize prompt prefill latency.
pub fn select_sliding_history(history: &[ChatTurn]) -> Vec<ChatTurn> {
    if history.is_empty() {
        return Vec::new();
    }
    let slice = if history.len() > 6 {
        &history[history.len() - 6..]
    } else {
        history
    };

    let total_chars: usize = slice.iter().map(|t| t.content.len()).sum();
    let trimmed_slice = if slice.len() > 4 && total_chars > 1800 {
        &slice[slice.len() - 4..]
    } else {
        slice
    };

    trimmed_slice
        .iter()
        .map(|turn| {
            let max_chars = if turn.role == "assistant" { 420 } else { 320 };
            let content = if turn.content.chars().count() > max_chars {
                let mut s: String = turn.content.chars().take(max_chars).collect();
                s.push_str("...");
                s
            } else {
                turn.content.clone()
            };
            ChatTurn {
                role: turn.role.clone(),
                content,
            }
        })
        .collect()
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
    cancel_token: CancellationToken,
    telemetry_seed: TelemetrySeed,
) -> Result<String, String> {
    let started = Instant::now();
    let system_prompt = build_system_prompt(config);
    let compact_history = select_sliding_history(history);

    let provider = if image_b64.is_some() && config.effective_llm_provider() == "groq" {
        if !config.gemini_api_key.trim().is_empty() {
            "gemini"
        } else if !config.openai_api_key.trim().is_empty() {
            "openai"
        } else {
            "gemini"
        }
    } else {
        config.effective_llm_provider()
    };

    let full_text = match provider {
        "groq" => {
            let model = if config.llm_model.to_ascii_lowercase().starts_with("llama")
                || config.llm_model.to_ascii_lowercase().starts_with("mixtral")
                || config.llm_model.to_ascii_lowercase().starts_with("qwen")
            {
                config.llm_model.trim()
            } else {
                "llama-3.3-70b-versatile"
            };
            stream_openai_compatible(
                app,
                client,
                "https://api.groq.com/openai/v1/chat/completions",
                &config.groq_api_key,
                model,
                &system_prompt,
                &compact_history,
                question,
                None,
                generation_id,
                &active_generation_id,
                &cancel_token,
                &telemetry_seed,
                started,
            )
            .await?
        }
        "openai" => {
            let model = if config.llm_model.to_ascii_lowercase().starts_with("gpt-")
                || config.llm_model.to_ascii_lowercase().starts_with('o')
            {
                config.llm_model.trim()
            } else {
                "gpt-4o-mini"
            };
            stream_openai_compatible(
                app,
                client,
                "https://api.openai.com/openai/v1/chat/completions",
                &config.openai_api_key,
                model,
                &system_prompt,
                &compact_history,
                question,
                image_b64,
                generation_id,
                &active_generation_id,
                &cancel_token,
                &telemetry_seed,
                started,
            )
            .await?
        }
        _ => {
            stream_gemini(
                app,
                client,
                config,
                &system_prompt,
                &compact_history,
                question,
                image_b64,
                generation_id,
                &active_generation_id,
                &cooldowns,
                &cancel_token,
                &telemetry_seed,
                started,
            )
            .await?
        }
    };

    if !cancel_token.is_cancelled() && active_generation_id.load(Ordering::SeqCst) == generation_id {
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

fn thinking_config_for_model(model: &str) -> Option<serde_json::Value> {
    let m = model.trim().to_ascii_lowercase();
    if m.starts_with("gemini-2.5-") {
        // Disable hidden reasoning completely on Gemini 2.5 Flash / Flash-Lite for lowest TTFT.
        Some(json!({ "thinkingBudget": 0 }))
    } else if m.starts_with("gemini-3.5-flash-lite")
        || m.starts_with("gemini-3.6-flash")
        || m.starts_with("gemini-3.1-flash-lite")
        || m.starts_with("gemini-3-flash-preview")
    {
        Some(json!({ "thinkingLevel": "minimal" }))
    } else if m.starts_with("gemini-4-")
        || m.starts_with("gemini-3.8-flash")
        || m.starts_with("gemini-3.1-pro")
        || m.starts_with("gemini-3-pro")
    {
        Some(json!({ "thinkingLevel": "low" }))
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

pub fn build_gemini_payload(
    model: &str,
    system_prompt: &str,
    contents: &[serde_json::Value],
    enable_google_search: bool,
) -> serde_json::Value {
    let mut gen_cfg = serde_json::Map::new();
    gen_cfg.insert("maxOutputTokens".to_string(), json!(1024));

    if supports_temperature(model) {
        gen_cfg.insert("temperature".to_string(), json!(0.35));
    }
    if let Some(thinking_cfg) = thinking_config_for_model(model) {
        gen_cfg.insert("thinkingConfig".to_string(), thinking_cfg);
    }

    let mut payload = json!({
        "systemInstruction": {
            "parts": [{ "text": system_prompt }]
        },
        "contents": contents,
        "generationConfig": serde_json::Value::Object(gen_cfg),
    });

    if enable_google_search {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("tools".to_string(), json!([{ "google_search": {} }]));
        }
    }

    payload
}

fn build_candidate_models(primary_model: &str, cooldowns: &ModelCooldowns) -> Vec<String> {
    let mut all = Vec::with_capacity(1 + GEMINI_FALLBACK_MODELS.len());
    all.push(primary_model.to_string());
    for &fb in GEMINI_FALLBACK_MODELS {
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

#[allow(clippy::too_many_arguments)]
async fn stream_openai_compatible(
    app: &AppHandle,
    client: &reqwest::Client,
    endpoint: &str,
    api_key: &str,
    model: &str,
    system_prompt: &str,
    history: &[ChatTurn],
    question: Option<&str>,
    image_b64: Option<&str>,
    generation_id: u64,
    active_generation_id: &Arc<AtomicU64>,
    cancel_token: &CancellationToken,
    telemetry_seed: &TelemetrySeed,
    started: Instant,
) -> Result<String, String> {
    if api_key.trim().is_empty() {
        return Err(format!("Chưa nhập API Key cho model '{model}'."));
    }

    let mut messages = Vec::with_capacity(history.len() + 2);
    messages.push(json!({ "role": "system", "content": system_prompt }));
    for turn in history {
        messages.push(json!({
            "role": if turn.role == "assistant" { "assistant" } else { "user" },
            "content": turn.content,
        }));
    }

    let user_content = match (question.map(str::trim).filter(|s| !s.is_empty()), image_b64) {
        (q, Some(b64)) => json!([
            {
                "type": "text",
                "text": q.unwrap_or("Read the attached screenshot and give the exact spoken English answer immediately.")
            },
            {
                "type": "image_url",
                "image_url": { "url": format!("data:image/jpeg;base64,{b64}") }
            }
        ]),
        (Some(q), None) => json!(format!("Interviewer: {q}")),
        (None, None) => json!("Answer the current interview question directly."),
    };
    messages.push(json!({ "role": "user", "content": user_content }));

    let payload = json!({
        "model": model,
        "messages": messages,
        "stream": true,
        "temperature": 0.35,
        "max_tokens": 768,
    });

    let send_fut = client
        .post(endpoint)
        .bearer_auth(api_key.trim())
        .json(&payload)
        .send();

    let resp = tokio::select! {
        _ = cancel_token.cancelled() => return Ok(String::new()),
        res = tokio::time::timeout(REQUEST_HEADER_TIMEOUT, send_fut) => {
            res.map_err(|_| format!("Model '{model}' phản hồi quá chậm."))?
                .map_err(|e| format!("Lỗi kết nối tới '{model}': {e}"))?
        }
    };

    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("API ({model}, HTTP {code}): {body}"));
    }

    match consume_sse_stream(
        resp,
        model,
        StreamFormat::OpenAiSse,
        generation_id,
        active_generation_id,
        cancel_token,
        app,
        telemetry_seed,
        started,
    )
    .await
    {
        Ok(text) => Ok(text),
        Err(StreamAttemptError::Cancelled) => Ok(String::new()),
        Err(StreamAttemptError::BeforeTokens { message, .. })
        | Err(StreamAttemptError::MidStream { message }) => Err(message),
    }
}

async fn send_gemini_request(
    client: &reqwest::Client,
    api_key: &str,
    model_name: &str,
    payload: &serde_json::Value,
    cancel_token: &CancellationToken,
) -> Result<reqwest::Response, (u16, String)> {
    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{model_name}:streamGenerateContent?alt=sse"
    );

    let send_fut = client
        .post(&url)
        .header("x-goog-api-key", api_key.trim())
        .json(payload)
        .send();

    let resp = tokio::select! {
        _ = cancel_token.cancelled() => return Err((0u16, String::new())),
        res = tokio::time::timeout(REQUEST_HEADER_TIMEOUT, send_fut) => {
            res.map_err(|_| {
                (
                    504u16,
                    format!(
                        "Model '{model_name}' phản hồi quá chậm (>{}s).",
                        REQUEST_HEADER_TIMEOUT.as_secs()
                    ),
                )
            })?
            .map_err(|e| (0u16, format!("Lỗi kết nối mạng tới Gemini: {e}")))?
        }
    };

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
                let retry_fut = client
                    .post(&url)
                    .header("x-goog-api-key", api_key.trim())
                    .json(&stripped)
                    .send();
                if let Some(Ok(Ok(retry_resp))) = tokio::select! {
                    _ = cancel_token.cancelled() => return Err((0u16, String::new())),
                    r = tokio::time::timeout(REQUEST_HEADER_TIMEOUT, retry_fut) => Some(r),
                } {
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
    config: &AppConfig,
    system_prompt: &str,
    history: &[ChatTurn],
    question: Option<&str>,
    image_b64: Option<&str>,
    generation_id: u64,
    active_generation_id: &Arc<AtomicU64>,
    cooldowns: &ModelCooldowns,
    cancel_token: &CancellationToken,
    telemetry_seed: &TelemetrySeed,
    started: Instant,
) -> Result<String, String> {
    let api_key = config.gemini_api_key.trim();
    if api_key.is_empty() {
        return Err("Chưa nhập Gemini API Key trong phần Cài đặt (⚙).".to_string());
    }

    let primary_model = if config.llm_model.trim().starts_with("gemini") {
        config.llm_model.trim()
    } else {
        "gemini-2.5-flash"
    };

    let mut contents = Vec::with_capacity(history.len() + 1);
    for turn in history {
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
            if cancel_token.is_cancelled()
                || active_generation_id.load(Ordering::SeqCst) != generation_id
            {
                return Ok(String::new());
            }
            tokio::select! {
                _ = cancel_token.cancelled() => return Ok(String::new()),
                _ = tokio::time::sleep(RETRY_BACKOFF) => {}
            }
        }

        let round_candidates: Vec<&String> = if round == 0 {
            candidates.iter().collect()
        } else {
            candidates.iter().take(2).collect()
        };

        for (idx, candidate_model) in round_candidates.iter().enumerate() {
            if cancel_token.is_cancelled()
                || active_generation_id.load(Ordering::SeqCst) != generation_id
            {
                return Ok(String::new());
            }

            let payload = build_gemini_payload(
                candidate_model,
                system_prompt,
                &contents,
                config.enable_google_search,
            );
            let resp =
                match send_gemini_request(client, api_key, candidate_model, &payload, cancel_token)
                    .await
                {
                    Ok(r) => r,
                    Err((code, err_msg)) => {
                        if cancel_token.is_cancelled() {
                            return Ok(String::new());
                        }
                        if let Some(cd) = cooldown_for_error(code) {
                            cooldowns.mark(candidate_model, code, cd);
                        }
                        errors.push(format!("{candidate_model}: {err_msg}"));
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
                StreamFormat::GeminiSse,
                generation_id,
                active_generation_id,
                cancel_token,
                app,
                telemetry_seed,
                started,
            )
            .await
            {
                Ok(text) => {
                    if cancel_token.is_cancelled()
                        || active_generation_id.load(Ordering::SeqCst) != generation_id
                    {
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
                Err(StreamAttemptError::Cancelled) => return Ok(String::new()),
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

fn parse_sse_frame(data: &str, model: &str, format: StreamFormat) -> Option<SseFrame> {
    let parsed: serde_json::Value = serde_json::from_str(data).ok()?;

    if let Some(err_obj) = parsed.get("error") {
        let code = err_obj["code"].as_u64().unwrap_or(503) as u16;
        let msg = err_obj["message"]
            .as_str()
            .unwrap_or("Stream error")
            .to_string();
        return Some(SseFrame::Error {
            code,
            message: format_gemini_error(
                code,
                model,
                &json!({ "error": { "message": msg } }).to_string(),
            ),
        });
    }

    match format {
        StreamFormat::OpenAiSse => {
            if let Some(delta) = parsed["choices"][0]["delta"]["content"].as_str() {
                if !delta.is_empty() {
                    return Some(SseFrame::Delta(delta.to_string()));
                }
            }
        }
        StreamFormat::GeminiSse => {
            if let Some(parts) = parsed["candidates"][0]["content"]["parts"].as_array() {
                let mut out = String::new();
                for part in parts {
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
        }
    }

    None
}

#[allow(clippy::too_many_arguments)]
async fn consume_sse_stream(
    resp: reqwest::Response,
    model: &str,
    format: StreamFormat,
    generation_id: u64,
    active_generation_id: &Arc<AtomicU64>,
    cancel_token: &CancellationToken,
    app: &AppHandle,
    telemetry_seed: &TelemetrySeed,
    started: Instant,
) -> Result<String, StreamAttemptError> {
    let mut byte_stream = resp.bytes_stream();
    let mut raw_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut full_text = String::new();
    let mut first_token_emitted = false;

    loop {
        if cancel_token.is_cancelled()
            || active_generation_id.load(Ordering::SeqCst) != generation_id
        {
            return Err(StreamAttemptError::Cancelled);
        }

        let chunk_opt = tokio::select! {
            _ = cancel_token.cancelled() => return Err(StreamAttemptError::Cancelled),
            next_chunk = tokio::time::timeout(STREAM_CHUNK_TIMEOUT, byte_stream.next()) => {
                match next_chunk {
                    Ok(opt) => opt,
                    Err(_) => {
                        let msg = format!(
                            "Luồng stream từ '{model}' bị treo quá {}s.",
                            STREAM_CHUNK_TIMEOUT.as_secs()
                        );
                        if full_text.is_empty() {
                            return Err(StreamAttemptError::BeforeTokens { code: 504, message: msg });
                        }
                        return Err(StreamAttemptError::MidStream { message: msg });
                    }
                }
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
                match parse_sse_frame(data, model, format) {
                    Some(SseFrame::Delta(token)) => {
                        if !token.is_empty() {
                            if cancel_token.is_cancelled()
                                || active_generation_id.load(Ordering::SeqCst) != generation_id
                            {
                                return Err(StreamAttemptError::Cancelled);
                            }
                            if !first_token_emitted {
                                first_token_emitted = true;
                                let llm_ttft_ms = started.elapsed().as_millis() as u64;
                                let total_e2e_ms = telemetry_seed
                                    .vad_end_at
                                    .map(|t| t.elapsed().as_millis() as u64)
                                    .unwrap_or(telemetry_seed.stt_ms + llm_ttft_ms);
                                let _ = app.emit(
                                    "pipeline:telemetry",
                                    PipelineTelemetryEvent {
                                        generation_id,
                                        stt_ms: telemetry_seed.stt_ms,
                                        llm_ttft_ms,
                                        total_e2e_ms,
                                        stt_provider: telemetry_seed.stt_provider.clone(),
                                        llm_provider: model.to_string(),
                                    },
                                );
                            }
                            full_text.push_str(&token);
                            let _ = app.emit(
                                "llm-delta",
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
    fn defaults_to_fast_gemini_25_flash_and_english_system_prompt() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.stt_model, "gemini-2.5-flash-lite");
        assert_eq!(cfg.llm_model, "gemini-2.5-flash");
        assert_eq!(cfg.response_language, "English");
        assert!(!cfg.enable_google_search);
        assert!(!cfg.auto_attach_screen_on_voice);

        let prompt = build_system_prompt(&cfg);
        assert!(prompt.contains("very first 5 words"));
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
        assert!(prompt.contains("BILINGUAL:"));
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
    fn builds_model_specific_payloads_with_zero_thinking_and_optional_search() {
        let contents = vec![json!({ "role": "user", "parts": [{ "text": "Hi" }] })];

        let g25 = build_gemini_payload("gemini-2.5-flash", "sys", &contents, false);
        assert_eq!(g25["generationConfig"]["thinkingConfig"]["thinkingBudget"], 0);
        assert!(g25.get("tools").is_none());

        let hydrogen = build_gemini_payload("gemini-4-hydrogen", "sys", &contents, true);
        assert_eq!(hydrogen["tools"], json!([{ "google_search": {} }]));
        assert_eq!(hydrogen["generationConfig"]["maxOutputTokens"], 1024);
        assert_eq!(
            hydrogen["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "low"
        );
        assert!(hydrogen["generationConfig"].get("temperature").is_none());

        let lite = build_gemini_payload("gemini-3.5-flash-lite", "sys", &contents, false);
        assert!(lite.get("tools").is_none());
        assert_eq!(
            lite["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "minimal"
        );
        assert!(lite["generationConfig"].get("temperature").is_none());
    }

    #[test]
    fn cooldown_skips_overloaded_primary_and_falls_back_cleanly() {
        let cd = ModelCooldowns::default();
        cd.mark("gemini-2.5-flash", 503, Duration::from_secs(30));

        let candidates = build_candidate_models("gemini-2.5-flash", &cd);
        assert!(!candidates.contains(&"gemini-2.5-flash".to_string()));
        assert_eq!(
            candidates.first().map(String::as_str),
            Some("gemini-2.5-flash-lite")
        );
    }

    #[test]
    fn parses_mid_stream_sse_error_and_openai_delta_frames() {
        let raw = r#"{"error":{"code":503,"message":"The model is overloaded."}}"#;
        match parse_sse_frame(raw, "gemini-2.5-flash", StreamFormat::GeminiSse) {
            Some(SseFrame::Error { code, message }) => {
                assert_eq!(code, 503);
                assert!(message.contains("503"));
            }
            _ => panic!("Expected SSE error frame"),
        }

        let oai = r#"{"choices":[{"delta":{"content":"Use Redis"}}]}"#;
        match parse_sse_frame(oai, "llama-3.3-70b-versatile", StreamFormat::OpenAiSse) {
            Some(SseFrame::Delta(text)) => assert_eq!(text, "Use Redis"),
            _ => panic!("Expected OpenAI delta frame"),
        }
    }

    #[test]
    fn sliding_context_window_caps_turns_and_length() {
        let mut turns = Vec::new();
        for i in 0..10 {
            turns.push(ChatTurn {
                role: if i % 2 == 0 { "user" } else { "assistant" }.to_string(),
                content: "x".repeat(600),
            });
        }
        let compact = select_sliding_history(&turns);
        assert_eq!(compact.len(), 4);
        assert!(compact[1].content.len() <= 423);
    }
}
