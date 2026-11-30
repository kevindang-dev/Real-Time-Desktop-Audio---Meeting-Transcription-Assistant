pub mod gemini_web;
pub mod llm;
pub mod stt;

use crate::ai::gemini_web::{ask_gemini_web, build_gemini_web_prompt, GeminiWebState};
use crate::ai::llm::{stream_answer, ChatTurn, NoticeEvent};
use crate::ai::stt::transcribe_wav;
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

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptEvent {
    pub generation_id: u64,
    pub text: String,
    pub stt_ms: u64,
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
    cooldowns: Arc<ModelCooldowns>,
    pub gemini_web: Arc<GeminiWebState>,
}

impl AiPipeline {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .pool_idle_timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            client,
            history: Arc::new(Mutex::new(Vec::new())),
            generation_counter: Arc::new(AtomicU64::new(0)),
            cooldowns: Arc::new(ModelCooldowns::default()),
            gemini_web: Arc::new(GeminiWebState::default()),
        }
    }

    pub fn next_generation(&self) -> u64 {
        self.generation_counter.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn cancel_current(&self, app: &AppHandle) {
        self.generation_counter.fetch_add(1, Ordering::SeqCst);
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
    ) -> Result<String, String> {
        if config.connection_mode == "gemini_web" {
            let include_context = self.gemini_web.should_include_context(config);
            let prompt = build_gemini_web_prompt(
                config,
                question,
                image_b64.is_some(),
                audio_b64.is_some(),
                include_context,
            );
            let (att_b64, att_mime) = if let Some(img) = image_b64 {
                (Some(img), Some("image/jpeg"))
            } else if let Some(aud) = audio_b64 {
                (Some(aud), Some("audio/wav"))
            } else {
                (None, None)
            };
            let result = ask_gemini_web(
                app,
                &self.gemini_web,
                config,
                &prompt,
                att_b64,
                att_mime,
                gen_id,
                Arc::clone(&self.generation_counter),
            )
            .await;
            if let Ok(ref ans) = result {
                if !ans.trim().is_empty() && include_context {
                    self.gemini_web.mark_context_primed(config);
                }
            }
            result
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
            )
            .await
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
        let gen_id = self.next_generation();
        let _ = app.emit(
            "stt:transcript",
            TranscriptEvent {
                generation_id: gen_id,
                text: trimmed.clone(),
                stt_ms: 0,
            },
        );
        let _ = app.emit("pipeline:status", "thinking");

        let history_snapshot = {
            let guard = self.history.lock().await;
            guard.clone()
        };

        let done_status = if return_to_listening {
            "listening"
        } else {
            "idle"
        };

        match self
            .generate_answer(
                app,
                &config,
                &history_snapshot,
                Some(&trimmed),
                None,
                None,
                gen_id,
            )
            .await
        {
            Ok(answer) => {
                if !answer.trim().is_empty()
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
                    if guard.len() > 16 {
                        let excess = guard.len() - 16;
                        guard.drain(0..excess);
                    }
                }
                if self.generation_counter.load(Ordering::SeqCst) == gen_id {
                    let _ = app.emit("pipeline:status", done_status);
                }
            }
            Err(err) => {
                if self.generation_counter.load(Ordering::SeqCst) == gen_id {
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

    pub async fn process_screen_analysis(
        &self,
        app: &AppHandle,
        config: AppConfig,
        return_to_listening: bool,
    ) {
        let gen_id = self.next_generation();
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
        if self.generation_counter.load(Ordering::SeqCst) != gen_id {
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

        match self
            .generate_answer(
                app,
                &config,
                &history_snapshot,
                None,
                Some(&image_b64),
                None,
                gen_id,
            )
            .await
        {
            Ok(answer) => {
                if !answer.trim().is_empty()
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
                    if guard.len() > 16 {
                        let excess = guard.len() - 16;
                        guard.drain(0..excess);
                    }
                }
                if self.generation_counter.load(Ordering::SeqCst) == gen_id {
                    let _ = app.emit("pipeline:status", done_status);
                }
            }
            Err(err) => {
                if self.generation_counter.load(Ordering::SeqCst) == gen_id {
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
        mut rx: mpsc::UnboundedReceiver<Vec<u8>>,
    ) {
        tauri::async_runtime::spawn(async move {
            while let Some(mut wav_bytes) = rx.recv().await {
                // Coalesce backlogged utterances so old queued audio never floods STT/LLM quotas.
                while let Ok(newer_wav) = rx.try_recv() {
                    wav_bytes = newer_wav;
                }

                let cfg = config_state
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_default();

                let gen_before_stt = self.generation_counter.load(Ordering::SeqCst);

                // In Gemini Web Pro mode without an API key, send the captured audio directly to Gemini Web.
                if cfg.connection_mode == "gemini_web" && cfg.gemini_api_key.trim().is_empty() {
                    let gen_id = self.next_generation();
                    let _ = app.emit(
                        "stt:transcript",
                        TranscriptEvent {
                            generation_id: gen_id,
                            text: "Đang xử lý giọng nói trực tiếp qua Gemini Web Pro...".to_string(),
                            stt_ms: 0,
                        },
                    );
                    let _ = app.emit("pipeline:status", "thinking");

                    let history_snapshot = {
                        let guard = self.history.lock().await;
                        guard.clone()
                    };
                    let wav_b64 = BASE64_STANDARD.encode(&wav_bytes);

                    match self
                        .generate_answer(
                            &app,
                            &cfg,
                            &history_snapshot,
                            None,
                            None,
                            Some(&wav_b64),
                            gen_id,
                        )
                        .await
                    {
                        Ok(answer) => {
                            if !answer.trim().is_empty()
                                && self.generation_counter.load(Ordering::SeqCst) == gen_id
                            {
                                let mut guard = self.history.lock().await;
                                guard.push(ChatTurn {
                                    role: "user".to_string(),
                                    content: "[Voice audio question]".to_string(),
                                });
                                guard.push(ChatTurn {
                                    role: "assistant".to_string(),
                                    content: answer,
                                });
                                if guard.len() > 16 {
                                    let excess = guard.len() - 16;
                                    guard.drain(0..excess);
                                }
                            }
                            if self.generation_counter.load(Ordering::SeqCst) == gen_id {
                                let _ = app.emit("pipeline:status", "listening");
                            }
                        }
                        Err(err) => {
                            if self.generation_counter.load(Ordering::SeqCst) == gen_id {
                                let _ = app.emit(
                                    "ai:error",
                                    PipelineErrorEvent {
                                        stage: "llm".to_string(),
                                        message: err,
                                    },
                                );
                                let _ = app.emit("pipeline:status", "listening");
                            }
                        }
                    }
                    continue;
                }

                let stt_start = Instant::now();
                let _ = app.emit("pipeline:status", "transcribing");

                match transcribe_wav(&self.client, &cfg, wav_bytes, &self.cooldowns).await {
                    Ok(transcript) if !transcript.trim().is_empty() => {
                        // Skip if user cancelled or submitted a manual question while STT was running.
                        if self.generation_counter.load(Ordering::SeqCst) != gen_before_stt {
                            continue;
                        }

                        let stt_ms = stt_start.elapsed().as_millis() as u64;
                        let gen_id = self.next_generation();
                        let _ = app.emit(
                            "stt:transcript",
                            TranscriptEvent {
                                generation_id: gen_id,
                                text: transcript.clone(),
                                stt_ms,
                            },
                        );
                        let _ = app.emit("pipeline:status", "thinking");

                        let history_snapshot = {
                            let guard = self.history.lock().await;
                            guard.clone()
                        };

                        let attached_screen_b64 = if cfg.auto_attach_screen_on_voice {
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

                        if self.generation_counter.load(Ordering::SeqCst) != gen_id {
                            continue;
                        }

                        match self
                            .generate_answer(
                                &app,
                                &cfg,
                                &history_snapshot,
                                Some(&transcript),
                                attached_screen_b64.as_deref(),
                                None,
                                gen_id,
                            )
                            .await
                        {
                            Ok(answer) => {
                                if !answer.trim().is_empty()
                                    && self.generation_counter.load(Ordering::SeqCst) == gen_id
                                {
                                    let mut guard = self.history.lock().await;
                                    guard.push(ChatTurn {
                                        role: "user".to_string(),
                                        content: transcript,
                                    });
                                    guard.push(ChatTurn {
                                        role: "assistant".to_string(),
                                        content: answer,
                                    });
                                    if guard.len() > 16 {
                                        let excess = guard.len() - 16;
                                        guard.drain(0..excess);
                                    }
                                }
                                if self.generation_counter.load(Ordering::SeqCst) == gen_id {
                                    let _ = app.emit("pipeline:status", "listening");
                                }
                            }
                            Err(err) => {
                                if self.generation_counter.load(Ordering::SeqCst) == gen_id {
                                    let _ = app.emit(
                                        "ai:error",
                                        PipelineErrorEvent {
                                            stage: "llm".to_string(),
                                            message: err,
                                        },
                                    );
                                    let _ = app.emit("pipeline:status", "listening");
                                }
                            }
                        }
                    }
                    Ok(_) => {
                        if self.generation_counter.load(Ordering::SeqCst) == gen_before_stt {
                            let _ = app.emit("pipeline:status", "listening");
                        }
                    }
                    Err(err) => {
                        if self.generation_counter.load(Ordering::SeqCst) == gen_before_stt {
                            let _ = app.emit(
                                "ai:error",
                                PipelineErrorEvent {
                                    stage: "stt".to_string(),
                                    message: err,
                                },
                            );
                            let _ = app.emit("pipeline:status", "listening");
                        }
                    }
                }
            }
        });
    }
}
