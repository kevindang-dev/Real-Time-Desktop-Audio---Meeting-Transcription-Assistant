pub mod gemini_web;
pub mod llm;
pub mod stt;

use crate::ai::gemini_web::{
    ask_gemini_web, build_gemini_web_prompt, current_gemini_web_url, is_session_primed,
    prewarm_gemini_web, prime_gemini_web_session, GeminiWebState,
};
use crate::ai::llm::{stream_answer, ChatTurn, NoticeEvent, TelemetrySeed};
use crate::ai::stt::{
    spawn_deepgram_stream, transcribe_wav, InterimTranscriptEvent, StreamingFinalUtterance,
};
use crate::audio::AudioUtterance;
use crate::config::AppConfig;
use crate::vision::capture_primary_screen_jpeg_b64;
use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::sync::{mpsc, Mutex};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptEvent {
    pub generation_id: u64,
    pub text: String,
    pub stt_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineTelemetryEvent {
    pub generation_id: u64,
    pub stt_ms: u64,
    pub llm_ttft_ms: u64,
    pub total_e2e_ms: u64,
    pub stt_provider: String,
    pub llm_provider: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineErrorEvent {
    pub stage: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenCapturingEvent {
    pub generation_id: u64,
    pub label: String,
}

/// Tracks temporary per-model cooldowns so overloaded (503/504) or rate-limited (429)
/// models aren't hammered on every subsequent turn.
#[derive(Debug, Default)]
pub struct ModelCooldowns {
    until: StdMutex<HashMap<String, (Instant, u16)>>,
}

impl ModelCooldowns {
    pub fn mark(&self, model: &str, code: u16, duration: Duration) {
        if let Ok(mut map) = self.until.lock() {
            map.insert(model.to_string(), (Instant::now() + duration, code));
        }
    }

    pub fn active_code(&self, model: &str) -> Option<u16> {
        let mut map = self.until.lock().ok()?;
        if let Some(&(expiry, code)) = map.get(model) {
            if Instant::now() < expiry {
                return Some(code);
            }
            map.remove(model);
        }
        None
    }

    pub fn clear(&self) {
        if let Ok(mut map) = self.until.lock() {
            map.clear();
        }
    }
}

pub struct AiPipeline {
    client: reqwest::Client,
    history: Arc<Mutex<Vec<ChatTurn>>>,
    pub generation_counter: Arc<AtomicU64>,
    active_cancel: StdMutex<Option<CancellationToken>>,
    active_stt_cancel: StdMutex<Option<CancellationToken>>,
    deepgram_cancel: StdMutex<Option<CancellationToken>>,
    cooldowns: Arc<ModelCooldowns>,
    pub gemini_web: Arc<GeminiWebState>,
}

impl AiPipeline {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .tcp_nodelay(true)
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(8)
            .http2_keep_alive_interval(Duration::from_secs(15))
            .http2_keep_alive_timeout(Duration::from_secs(10))
            .http2_keep_alive_while_idle(true)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            client,
            history: Arc::new(Mutex::new(Vec::new())),
            generation_counter: Arc::new(AtomicU64::new(0)),
            active_cancel: StdMutex::new(None),
            active_stt_cancel: StdMutex::new(None),
            deepgram_cancel: StdMutex::new(None),
            cooldowns: Arc::new(ModelCooldowns::default()),
            gemini_web: Arc::new(GeminiWebState::default()),
        }
    }

    /// Pre-warm DNS/TCP/TLS/HTTP2 sockets and hidden Gemini WebView before first utterance.
    pub fn prewarm_connections(&self, app: &AppHandle, config: &AppConfig) {
        if config.connection_mode == "gemini_web" {
            prewarm_gemini_web(app, config);
        }

        let mut hosts: Vec<&'static str> = Vec::new();
        if !config.gemini_api_key.trim().is_empty() {
            hosts.push("https://generativelanguage.googleapis.com");
        }
        if !config.groq_api_key.trim().is_empty() {
            hosts.push("https://api.groq.com");
        }
        if !config.openai_api_key.trim().is_empty() {
            hosts.push("https://api.openai.com");
        }

        for host in hosts {
            let client = self.client.clone();
            tauri::async_runtime::spawn(async move {
                let _ = tokio::time::timeout(
                    Duration::from_secs(4),
                    client.head(host).send(),
                )
                .await;
            });
        }
    }

    /// Issue a new generation ID and immediately cancel any in-flight LLM/Vision request (barge-in).
    pub fn next_generation_with_token(&self, app: &AppHandle) -> (u64, CancellationToken) {
        let gen_id = self.generation_counter.fetch_add(1, Ordering::SeqCst) + 1;
        self.gemini_web.cancel_active(app);

        let token = CancellationToken::new();
        if let Ok(mut guard) = self.active_cancel.lock() {
            if let Some(prev) = guard.replace(token.clone()) {
                prev.cancel();
            }
        }
        (gen_id, token)
    }

    fn reset_stt_cancel(&self) -> CancellationToken {
        let token = CancellationToken::new();
        if let Ok(mut guard) = self.active_stt_cancel.lock() {
            if let Some(prev) = guard.replace(token.clone()) {
                prev.cancel();
            }
        }
        token
    }

    pub fn cancel_current(&self, app: &AppHandle) {
        self.generation_counter.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut guard) = self.active_cancel.lock() {
            if let Some(prev) = guard.take() {
                prev.cancel();
            }
        }
        if let Ok(mut guard) = self.active_stt_cancel.lock() {
            if let Some(prev) = guard.take() {
                prev.cancel();
            }
        }
        self.gemini_web.cancel_active(app);
    }

    pub fn clear_cooldowns(&self) {
        self.cooldowns.clear();
    }

    pub async fn clear_history(&self, app: &AppHandle) {
        self.cancel_current(app);
        self.cooldowns.clear();
        let mut guard = self.history.lock().await;
        guard.clear();
    }

    /// Start real-time Deepgram WebSocket STT stream and return the PCM sender + cancellation handle.
    pub fn start_deepgram_stt(
        self: &Arc<Self>,
        app: &AppHandle,
        config: &AppConfig,
    ) -> mpsc::UnboundedSender<Vec<u8>> {
        self.stop_deepgram_stt();

        let cancel_token = CancellationToken::new();
        if let Ok(mut guard) = self.deepgram_cancel.lock() {
            *guard = Some(cancel_token.clone());
        }

        let (pcm_tx, pcm_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (final_tx, mut final_rx) = mpsc::unbounded_channel::<StreamingFinalUtterance>();

        spawn_deepgram_stream(
            app.clone(),
            config.deepgram_api_key.clone(),
            config.deepgram_model.clone(),
            pcm_rx,
            final_tx,
            cancel_token.clone(),
        );

        let pipeline = Arc::clone(self);
        let app_clone = app.clone();
        let cfg_snapshot = config.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::select! {
                    _ = cancel_token.cancelled() => break,
                    maybe_utt = final_rx.recv() => {
                        let Some(utt) = maybe_utt else { break };
                        let p = Arc::clone(&pipeline);
                        let a = app_clone.clone();
                        let c = cfg_snapshot.clone();
                        // Cancel any in-flight answer and dispatch newest transcript immediately.
                        let (gen_id, llm_cancel) = p.next_generation_with_token(&a);
                        tauri::async_runtime::spawn(async move {
                            p.process_final_transcript(
                                &a,
                                c,
                                utt.text,
                                utt.stt_ms,
                                Some(utt.vad_end_at),
                                utt.provider,
                                gen_id,
                                llm_cancel,
                                true,
                            )
                            .await;
                        });
                    }
                }
            }
        });

        pcm_tx
    }

    pub fn stop_deepgram_stt(&self) {
        if let Ok(mut guard) = self.deepgram_cancel.lock() {
            if let Some(prev) = guard.take() {
                prev.cancel();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn generate_answer(
        &self,
        app: &AppHandle,
        config: &AppConfig,
        history: &[ChatTurn],
        question: Option<&str>,
        image_b64: Option<&str>,
        audio_b64: Option<&str>,
        gen_id: u64,
        cancel_token: CancellationToken,
        telemetry_seed: TelemetrySeed,
    ) -> Result<String, String> {
        if config.connection_mode == "gemini_web" {
            if config.gemini_web_auto_prime_new_chat
                && !is_session_primed(config, current_gemini_web_url(app).as_deref())
            {
                let _ = app.emit(
                    "ai:notice",
                    NoticeEvent {
                        message: "Cuộc trò chuyện mới chưa nạp luật — đang nạp 1 lần trước khi trả lời...".to_string(),
                    },
                );
                if let Ok((_, resolved_url)) = prime_gemini_web_session(
                    app,
                    &self.gemini_web,
                    config,
                    Arc::clone(&self.generation_counter),
                )
                .await
                {
                    let _ = app.emit("gemini-web:auto-primed", resolved_url.unwrap_or_default());
                }
            }

            let prompt = build_gemini_web_prompt(question);
            let (att_b64, att_mime) = if let Some(img) = image_b64 {
                (Some(img), Some("image/jpeg"))
            } else if let Some(aud) = audio_b64 {
                (Some(aud), Some("audio/wav"))
            } else {
                (None, None)
            };
            ask_gemini_web(
                app,
                &self.gemini_web,
                config,
                &prompt,
                att_b64,
                att_mime,
                gen_id,
                Arc::clone(&self.generation_counter),
                cancel_token,
                telemetry_seed,
            )
            .await
        } else {
            stream_answer(
                app,
                &self.client,
                config,
                history,
                question,
                image_b64,
                gen_id,
                Arc::clone(&self.generation_counter),
                Arc::clone(&self.cooldowns),
                cancel_token,
                telemetry_seed,
            )
            .await
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn process_final_transcript(
        &self,
        app: &AppHandle,
        config: AppConfig,
        transcript: String,
        stt_ms: u64,
        vad_end_at: Option<Instant>,
        stt_provider: String,
        gen_id: u64,
        cancel_token: CancellationToken,
        return_to_listening: bool,
    ) {
        let trimmed = transcript.trim().to_string();
        if trimmed.is_empty() || cancel_token.is_cancelled() {
            return;
        }

        let _ = app.emit(
            "stt:transcript",
            TranscriptEvent {
                generation_id: gen_id,
                text: trimmed.clone(),
                stt_ms,
            },
        );
        let _ = app.emit("pipeline:status", "thinking");

        let history_snapshot = {
            let guard = self.history.lock().await;
            guard.clone()
        };

        let attached_screen_b64 = if config.auto_attach_screen_on_voice {
            match tokio::task::spawn_blocking(capture_primary_screen_jpeg_b64).await {
                Ok(Ok(b64)) => Some(b64),
                Ok(Err(err)) => {
                    let _ = app.emit(
                        "ai:notice",
                        NoticeEvent {
                            message: format!("Không thể chụp màn hình tự động: {err}"),
                        },
                    );
                    None
                }
                Err(_) => None,
            }
        } else {
            None
        };

        if cancel_token.is_cancelled() || self.generation_counter.load(Ordering::SeqCst) != gen_id {
            return;
        }

        let done_status = if return_to_listening {
            "listening"
        } else {
            "idle"
        };

        let llm_provider = if config.connection_mode == "gemini_web" {
            "gemini_web".to_string()
        } else {
            config.llm_model.clone()
        };

        let telemetry_seed = TelemetrySeed {
            stt_ms,
            vad_end_at,
            stt_provider,
            llm_provider,
        };

        match self
            .generate_answer(
                app,
                &config,
                &history_snapshot,
                Some(&trimmed),
                attached_screen_b64.as_deref(),
                None,
                gen_id,
                cancel_token.clone(),
                telemetry_seed,
            )
            .await
        {
            Ok(answer) => {
                if !cancel_token.is_cancelled()
                    && !answer.trim().is_empty()
                    && self.generation_counter.load(Ordering::SeqCst) == gen_id
                {
                    let mut guard = self.history.lock().await;
                    guard.push(ChatTurn {
                        role: "user".to_string(),
                        content: trimmed,
                    });
                    guard.push(ChatTurn {
                        role: "assistant".to_string(),
                        content: answer,
                    });
                    if guard.len() > 12 {
                        let excess = guard.len() - 12;
                        guard.drain(0..excess);
                    }
                }
                if !cancel_token.is_cancelled()
                    && self.generation_counter.load(Ordering::SeqCst) == gen_id
                {
                    let _ = app.emit("pipeline:status", done_status);
                }
            }
            Err(err) => {
                if !cancel_token.is_cancelled()
                    && self.generation_counter.load(Ordering::SeqCst) == gen_id
                {
                    let _ = app.emit(
                        "ai:error",
                        PipelineErrorEvent {
                            stage: "llm".to_string(),
                            message: err,
                        },
                    );
                    let _ = app.emit("pipeline:status", done_status);
                }
            }
        }
    }

    pub async fn process_question_text(
        &self,
        app: &AppHandle,
        config: AppConfig,
        question: String,
        return_to_listening: bool,
    ) {
        let trimmed = question.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let (gen_id, cancel_token) = self.next_generation_with_token(app);
        let now = Instant::now();
        self.process_final_transcript(
            app,
            config,
            trimmed,
            0,
            Some(now),
            "manual".to_string(),
            gen_id,
            cancel_token,
            return_to_listening,
        )
        .await;
    }

    pub async fn process_screen_analysis(
        &self,
        app: &AppHandle,
        config: AppConfig,
        return_to_listening: bool,
    ) {
        let (gen_id, cancel_token) = self.next_generation_with_token(app);
        let started_at = Instant::now();
        let done_status = if return_to_listening {
            "listening"
        } else {
            "idle"
        };

        let _ = app.emit(
            "screen:capturing",
            ScreenCapturingEvent {
                generation_id: gen_id,
                label: "Đọc màn hình (Alt+S)".to_string(),
            },
        );
        let _ = app.emit("pipeline:status", "reading_screen");

        let capture_res = tokio::task::spawn_blocking(capture_primary_screen_jpeg_b64).await;
        if cancel_token.is_cancelled() || self.generation_counter.load(Ordering::SeqCst) != gen_id {
            return;
        }

        let image_b64 = match capture_res {
            Ok(Ok(b64)) => b64,
            Ok(Err(err)) => {
                let _ = app.emit(
                    "ai:error",
                    PipelineErrorEvent {
                        stage: "vision".to_string(),
                        message: err,
                    },
                );
                let _ = app.emit("pipeline:status", done_status);
                return;
            }
            Err(join_err) => {
                let _ = app.emit(
                    "ai:error",
                    PipelineErrorEvent {
                        stage: "vision".to_string(),
                        message: format!("Lỗi tác vụ chụp màn hình: {join_err}"),
                    },
                );
                let _ = app.emit("pipeline:status", done_status);
                return;
            }
        };

        let history_snapshot = {
            let guard = self.history.lock().await;
            guard.clone()
        };

        let capture_ms = started_at.elapsed().as_millis() as u64;
        let telemetry_seed = TelemetrySeed {
            stt_ms: capture_ms,
            vad_end_at: Some(started_at),
            stt_provider: "screen".to_string(),
            llm_provider: if config.connection_mode == "gemini_web" {
                "gemini_web".to_string()
            } else {
                config.llm_model.clone()
            },
        };

        match self
            .generate_answer(
                app,
                &config,
                &history_snapshot,
                None,
                Some(&image_b64),
                None,
                gen_id,
                cancel_token.clone(),
                telemetry_seed,
            )
            .await
        {
            Ok(answer) => {
                if !cancel_token.is_cancelled()
                    && !answer.trim().is_empty()
                    && self.generation_counter.load(Ordering::SeqCst) == gen_id
                {
                    let mut guard = self.history.lock().await;
                    guard.push(ChatTurn {
                        role: "user".to_string(),
                        content: "[Screen capture analyzed]".to_string(),
                    });
                    guard.push(ChatTurn {
                        role: "assistant".to_string(),
                        content: answer,
                    });
                    if guard.len() > 12 {
                        let excess = guard.len() - 12;
                        guard.drain(0..excess);
                    }
                }
                if !cancel_token.is_cancelled()
                    && self.generation_counter.load(Ordering::SeqCst) == gen_id
                {
                    let _ = app.emit("pipeline:status", done_status);
                }
            }
            Err(err) => {
                if !cancel_token.is_cancelled()
                    && self.generation_counter.load(Ordering::SeqCst) == gen_id
                {
                    let _ = app.emit(
                        "ai:error",
                        PipelineErrorEvent {
                            stage: "vision".to_string(),
                            message: err,
                        },
                    );
                    let _ = app.emit("pipeline:status", done_status);
                }
            }
        }
    }

    pub fn spawn_audio_worker(
        self: Arc<Self>,
        app: AppHandle,
        config_state: Arc<StdMutex<AppConfig>>,
        mut rx: mpsc::UnboundedReceiver<AudioUtterance>,
    ) {
        tauri::async_runtime::spawn(async move {
            let mut preview_acc = String::new();

            while let Some(mut utterance) = rx.recv().await {
                // Drain backlog: if a final utterance arrived right behind previews/older chunks, jump straight to newest.
                while let Ok(newer) = rx.try_recv() {
                    if !newer.is_preview || utterance.is_preview {
                        utterance = newer;
                    }
                }

                let cfg = config_state
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_default();

                if utterance.is_preview {
                    // Progressive HTTP STT chunk preview while speaker is still talking (>4.5s).
                    if cfg.connection_mode == "gemini_web" && !cfg.has_fast_stt_key() {
                        continue;
                    }
                    let stt_cancel = self.reset_stt_cancel();
                    let client = self.client.clone();
                    let cooldowns = Arc::clone(&self.cooldowns);
                    let app_clone = app.clone();
                    let wav = utterance.wav_bytes;
                    let acc_snapshot = preview_acc.clone();
                    tauri::async_runtime::spawn(async move {
                        if let Ok((chunk_text, provider)) =
                            transcribe_wav(&client, &cfg, wav, &cooldowns, &stt_cancel).await
                        {
                            if !stt_cancel.is_cancelled() && !chunk_text.trim().is_empty() {
                                let merged = if acc_snapshot.is_empty() {
                                    chunk_text
                                } else {
                                    format!("{acc_snapshot} {chunk_text}")
                                };
                                let _ = app_clone.emit(
                                    "stt:interim",
                                    InterimTranscriptEvent {
                                        text: merged,
                                        is_final: false,
                                        provider,
                                    },
                                );
                            }
                        }
                    });
                    continue;
                }

                preview_acc.clear();
                // Cancel any in-flight HTTP STT or previous LLM response immediately (barge-in).
                let stt_cancel = self.reset_stt_cancel();
                let (gen_id, llm_cancel) = self.next_generation_with_token(&app);

                let pipeline = Arc::clone(&self);
                let app_clone = app.clone();

                tauri::async_runtime::spawn(async move {
                    if cfg.connection_mode == "gemini_web" && !cfg.has_fast_stt_key() {
                        let _ = app_clone.emit(
                            "stt:transcript",
                            TranscriptEvent {
                                generation_id: gen_id,
                                text: "Đang xử lý giọng nói trực tiếp qua Gemini Web Pro...".to_string(),
                                stt_ms: 0,
                            },
                        );
                        let _ = app_clone.emit("pipeline:status", "thinking");

                        let history_snapshot = {
                            let guard = pipeline.history.lock().await;
                            guard.clone()
                        };
                        let wav_b64 = BASE64_STANDARD.encode(&utterance.wav_bytes);
                        let telemetry_seed = TelemetrySeed {
                            stt_ms: 0,
                            vad_end_at: Some(utterance.vad_end_at),
                            stt_provider: "gemini_web_audio".to_string(),
                            llm_provider: "gemini_web".to_string(),
                        };

                        match pipeline
                            .generate_answer(
                                &app_clone,
                                &cfg,
                                &history_snapshot,
                                None,
                                None,
                                Some(&wav_b64),
                                gen_id,
                                llm_cancel.clone(),
                                telemetry_seed,
                            )
                            .await
                        {
                            Ok(answer) => {
                                if !llm_cancel.is_cancelled()
                                    && !answer.trim().is_empty()
                                    && pipeline.generation_counter.load(Ordering::SeqCst) == gen_id
                                {
                                    let mut guard = pipeline.history.lock().await;
                                    guard.push(ChatTurn {
                                        role: "user".to_string(),
                                        content: "[Voice audio question]".to_string(),
                                    });
                                    guard.push(ChatTurn {
                                        role: "assistant".to_string(),
                                        content: answer,
                                    });
                                    if guard.len() > 12 {
                                        let excess = guard.len() - 12;
                                        guard.drain(0..excess);
                                    }
                                }
                                if !llm_cancel.is_cancelled()
                                    && pipeline.generation_counter.load(Ordering::SeqCst) == gen_id
                                {
                                    let _ = app_clone.emit("pipeline:status", "listening");
                                }
                            }
                            Err(err) => {
                                if !llm_cancel.is_cancelled()
                                    && pipeline.generation_counter.load(Ordering::SeqCst) == gen_id
                                {
                                    let _ = app_clone.emit(
                                        "ai:error",
                                        PipelineErrorEvent {
                                            stage: "llm".to_string(),
                                            message: err,
                                        },
                                    );
                                    let _ = app_clone.emit("pipeline:status", "listening");
                                }
                            }
                        }
                        return;
                    }

                    let _ = app_clone.emit("pipeline:status", "transcribing");

                    match transcribe_wav(
                        &pipeline.client,
                        &cfg,
                        utterance.wav_bytes,
                        &pipeline.cooldowns,
                        &stt_cancel,
                    )
                    .await
                    {
                        Ok((transcript, stt_provider)) if !transcript.trim().is_empty() => {
                            if stt_cancel.is_cancelled()
                                || llm_cancel.is_cancelled()
                                || pipeline.generation_counter.load(Ordering::SeqCst) != gen_id
                            {
                                return;
                            }
                            let stt_ms = utterance.vad_end_at.elapsed().as_millis() as u64;
                            pipeline
                                .process_final_transcript(
                                    &app_clone,
                                    cfg,
                                    transcript,
                                    stt_ms,
                                    Some(utterance.vad_end_at),
                                    stt_provider,
                                    gen_id,
                                    llm_cancel,
                                    true,
                                )
                                .await;
                        }
                        Ok(_) => {
                            if !stt_cancel.is_cancelled()
                                && pipeline.generation_counter.load(Ordering::SeqCst) == gen_id
                            {
                                let _ = app_clone.emit("pipeline:status", "listening");
                            }
                        }
                        Err(err) => {
                            if !stt_cancel.is_cancelled()
                                && pipeline.generation_counter.load(Ordering::SeqCst) == gen_id
                            {
                                let _ = app_clone.emit(
                                    "ai:error",
                                    PipelineErrorEvent {
                                        stage: "stt".to_string(),
                                        message: err,
                                    },
                                );
                                let _ = app_clone.emit("pipeline:status", "listening");
                            }
                        }
                    }
                });
            }
        });
    }
}
