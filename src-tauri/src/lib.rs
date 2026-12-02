mod ai;
mod audio;
mod config;
mod stealth;
mod vision;

use ai::gemini_web::{
    ask_gemini_web, build_gemini_web_prompt, current_gemini_web_url, effective_target_url,
    extract_gemini_conversation_id, is_session_primed, navigate_gemini_web_if_needed,
    prime_gemini_web_session, toggle_gemini_web_window_impl, EVENT_WEB_CHUNK, EVENT_WEB_DONE,
    EVENT_WEB_ERROR, EVENT_WEB_RESOLVED_URL, GEMINI_WEB_LABEL,
};
use ai::llm::TelemetrySeed;
use ai::{AiPipeline, PipelineErrorEvent, ScreenCapturingEvent, TranscriptEvent};
use audio::vad::VadConfig;
use audio::{AudioCaptureManager, AudioDeviceInfo, AudioUtterance};
use config::{load_config, save_config, AppConfig};
use serde::Serialize;
use stealth::{apply_stealth_window, position_top_center, set_click_through, StealthStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tauri::{AppHandle, Emitter, Listener, Manager, State, WindowEvent};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};
use tokio::sync::mpsc;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiWebSessionStatus {
    pub primed: bool,
    pub chat_name: String,
    pub primed_url: String,
    pub current_url: String,
    pub matches_primed_chat: bool,
}

fn build_session_status(app: &AppHandle, cfg: &AppConfig) -> GeminiWebSessionStatus {
    let current_url = current_gemini_web_url(app).unwrap_or_default();
    let active_opt = (!current_url.is_empty()).then_some(current_url.as_str());
    let primed = is_session_primed(cfg, active_opt);
    let cur_id = extract_gemini_conversation_id(&current_url);
    let primed_id = extract_gemini_conversation_id(&cfg.gemini_web_primed_url);
    let matches_primed_chat = match (cur_id, primed_id) {
        (Some(c), Some(p)) => c == p,
        _ => primed && cfg.gemini_web_primed_url.trim().is_empty(),
    };
    GeminiWebSessionStatus {
        primed,
        chat_name: cfg.gemini_web_chat_name.clone(),
        primed_url: cfg.gemini_web_primed_url.clone(),
        current_url,
        matches_primed_chat,
    }
}

fn persist_primed_state(
    app: &AppHandle,
    config_arc: &Arc<Mutex<AppConfig>>,
    primed: bool,
    resolved_url: Option<String>,
) -> Result<GeminiWebSessionStatus, String> {
    let updated_cfg = {
        let mut guard = config_arc
            .lock()
            .map_err(|_| "Config lock poisoned".to_string())?;
        guard.gemini_web_primed = primed;
        if primed {
            if let Some(url) = resolved_url {
                if extract_gemini_conversation_id(&url).is_some() {
                    guard.gemini_web_primed_url = url;
                }
            }
        } else {
            guard.gemini_web_primed_url.clear();
        }
        guard.sanitize();
        guard.clone()
    };
    save_config(app, &updated_cfg)?;
    let status = build_session_status(app, &updated_cfg);
    let _ = app.emit("config:updated", &updated_cfg);
    let _ = app.emit("gemini-web:session-status", &status);
    Ok(status)
}

pub struct AppState {
    config: Arc<Mutex<AppConfig>>,
    audio: AudioCaptureManager,
    preferred_device: Mutex<Option<String>>,
    utterance_tx: mpsc::UnboundedSender<AudioUtterance>,
    pipeline: Arc<AiPipeline>,
    stealth_status: Mutex<StealthStatus>,
    click_through: AtomicBool,
}

#[tauri::command]
fn get_config(state: State<'_, AppState>) -> Result<AppConfig, String> {
    state
        .config
        .lock()
        .map(|g| g.clone())
        .map_err(|_| "Config lock poisoned".to_string())
}

#[tauri::command]
async fn update_config(
    app: AppHandle,
    state: State<'_, AppState>,
    mut new_config: AppConfig,
) -> Result<AppConfig, String> {
    new_config.sanitize();
    if let (Some(explicit_id), Some(primed_id)) = (
        extract_gemini_conversation_id(&new_config.gemini_web_url),
        extract_gemini_conversation_id(&new_config.gemini_web_primed_url),
    ) {
        if explicit_id != primed_id {
            new_config.gemini_web_primed = false;
            new_config.gemini_web_primed_url.clear();
        }
    }
    save_config(&app, &new_config)?;
    state.audio.update_vad_config(VadConfig {
        rms_threshold: new_config.vad_rms_threshold,
        silence_hangover_ms: new_config.vad_silence_ms,
    });
    if let Ok(mut guard) = state.config.lock() {
        *guard = new_config.clone();
    }
    state.pipeline.clear_cooldowns();
    state.pipeline.prewarm_connections(&app, &new_config);
    if new_config.connection_mode == "gemini_web" {
        let target = effective_target_url(&new_config);
        let _ = navigate_gemini_web_if_needed(&app, &target);
    }
    if state.audio.is_running() {
        if new_config.effective_stt_provider() == "deepgram_ws"
            && !new_config.deepgram_api_key.trim().is_empty()
        {
            let pcm_tx = state.pipeline.start_deepgram_stt(&app, &new_config);
            state.audio.set_pcm_stream_sender(Some(pcm_tx));
        } else {
            state.pipeline.stop_deepgram_stt();
            state.audio.set_pcm_stream_sender(None);
        }
    }
    let status = build_session_status(&app, &new_config);
    let _ = app.emit("config:updated", &new_config);
    let _ = app.emit("gemini-web:session-status", &status);
    Ok(new_config)
}

#[tauri::command]
fn get_stealth_status(state: State<'_, AppState>) -> Result<StealthStatus, String> {
    let mut status = state
        .stealth_status
        .lock()
        .map(|g| g.clone())
        .map_err(|_| "Stealth lock poisoned".to_string())?;
    status.click_through = state.click_through.load(Ordering::SeqCst);
    Ok(status)
}

#[tauri::command]
fn toggle_click_through(
    app: AppHandle,
    state: State<'_, AppState>,
    enabled: Option<bool>,
) -> Result<bool, String> {
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| "Main window not found".to_string())?;
    let next = enabled.unwrap_or_else(|| !state.click_through.load(Ordering::SeqCst));
    set_click_through(&window, next)?;
    state.click_through.store(next, Ordering::SeqCst);
    let _ = app.emit("hud:click-through", next);
    Ok(next)
}

#[tauri::command]
fn recenter_hud(app: AppHandle) -> Result<(), String> {
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| "Main window not found".to_string())?;
    position_top_center(&window)
}

#[tauri::command]
fn list_audio_devices() -> Vec<AudioDeviceInfo> {
    AudioCaptureManager::list_output_devices()
}

#[tauri::command]
fn set_preferred_audio_device(
    state: State<'_, AppState>,
    device_name: Option<String>,
) -> Result<(), String> {
    let mut guard = state
        .preferred_device
        .lock()
        .map_err(|_| "Preferred device lock poisoned".to_string())?;
    *guard = device_name.filter(|s| !s.trim().is_empty());
    Ok(())
}

fn start_listening_impl(
    app: &AppHandle,
    state: &AppState,
    device_name: Option<String>,
) -> Result<String, String> {
    let cfg = state
        .config
        .lock()
        .map(|g| g.clone())
        .map_err(|_| "Config lock poisoned".to_string())?;

    let has_any_key = cfg.has_fast_stt_key();
    if cfg.connection_mode != "gemini_web" && !has_any_key {
        return Err(
            "Vui lòng nhập API Key (Gemini / Deepgram / Groq / OpenAI) trong Cài đặt (⚙) hoặc chuyển sang chế độ Gemini Web Pro."
                .to_string(),
        );
    }

    // Pre-warm TCP/TLS/HTTP2 sockets & hidden Gemini WebView immediately on Start Capture.
    state.pipeline.prewarm_connections(app, &cfg);

    if cfg.effective_stt_provider() == "deepgram_ws" && !cfg.deepgram_api_key.trim().is_empty() {
        let pcm_tx = state.pipeline.start_deepgram_stt(app, &cfg);
        state.audio.set_pcm_stream_sender(Some(pcm_tx));
    } else {
        state.pipeline.stop_deepgram_stt();
        state.audio.set_pcm_stream_sender(None);
    }

    let dev = state
        .audio
        .start(app.clone(), state.utterance_tx.clone(), device_name)?;
    let _ = app.emit("audio:started", &dev);
    Ok(dev)
}

fn stop_listening_impl(app: &AppHandle, state: &AppState) {
    state.audio.stop();
    state.pipeline.stop_deepgram_stt();
    let _ = app.emit("audio:stopped", ());
}

#[tauri::command]
fn start_listening(
    app: AppHandle,
    state: State<'_, AppState>,
    device_name: Option<String>,
) -> Result<String, String> {
    let normalized = device_name.filter(|s| !s.trim().is_empty());
    if let Ok(mut guard) = state.preferred_device.lock() {
        *guard = normalized.clone();
    }
    start_listening_impl(&app, &state, normalized)
}

#[tauri::command]
fn stop_listening(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    stop_listening_impl(&app, &state);
    Ok(())
}

#[tauri::command]
fn flush_audio_utterance(state: State<'_, AppState>) {
    state.audio.request_flush();
}

#[tauri::command]
async fn ask_manual_question(
    app: AppHandle,
    state: State<'_, AppState>,
    question: String,
) -> Result<(), String> {
    let trimmed = question.trim().to_string();
    if trimmed.is_empty() || trimmed.len() > 4000 {
        return Err("Question must be between 1 and 4000 characters".to_string());
    }
    let cfg = state
        .config
        .lock()
        .map(|g| g.clone())
        .map_err(|_| "Config lock poisoned".to_string())?;
    let pipeline = Arc::clone(&state.pipeline);
    let is_listening = state.audio.is_running();
    tauri::async_runtime::spawn(async move {
        pipeline
            .process_question_text(&app, cfg, trimmed, is_listening)
            .await;
    });
    Ok(())
}

fn spawn_screen_analysis(app: &AppHandle, state: &AppState) -> Result<(), String> {
    let cfg = state
        .config
        .lock()
        .map(|g| g.clone())
        .map_err(|_| "Config lock poisoned".to_string())?;
    if cfg.connection_mode != "gemini_web"
        && cfg.gemini_api_key.trim().is_empty()
        && cfg.openai_api_key.trim().is_empty()
    {
        return Err(
            "Vui lòng nhập Gemini/OpenAI API Key trong Cài đặt (⚙) hoặc chuyển sang chế độ Gemini Web Pro trước khi đọc màn hình."
                .to_string(),
        );
    }
    let app_handle = app.clone();
    let pipeline = Arc::clone(&state.pipeline);
    let is_listening = state.audio.is_running();
    tauri::async_runtime::spawn(async move {
        pipeline
            .process_screen_analysis(&app_handle, cfg, is_listening)
            .await;
    });
    Ok(())
}

#[tauri::command]
async fn capture_and_analyze_screen(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    spawn_screen_analysis(&app, &state)
}

#[tauri::command]
async fn toggle_gemini_web_window(
    app: AppHandle,
    state: State<'_, AppState>,
    visible: bool,
) -> Result<bool, String> {
    let cfg = state
        .config
        .lock()
        .map(|g| g.clone())
        .map_err(|_| "Config lock poisoned".to_string())?;
    toggle_gemini_web_window_impl(&app, &cfg, visible)
}

#[tauri::command]
fn get_gemini_web_session_status(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<GeminiWebSessionStatus, String> {
    let cfg = state
        .config
        .lock()
        .map(|g| g.clone())
        .map_err(|_| "Config lock poisoned".to_string())?;
    Ok(build_session_status(&app, &cfg))
}

#[tauri::command]
async fn prime_interview_session(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<GeminiWebSessionStatus, String> {
    let cfg = state
        .config
        .lock()
        .map(|g| g.clone())
        .map_err(|_| "Config lock poisoned".to_string())?;

    state.pipeline.cancel_current(&app);
    let _ = app.emit(
        "ai:notice",
        ai::llm::NoticeEvent {
            message: format!(
                "Đang nạp luật 1 lần vào cuộc trò chuyện \"{}\"...",
                cfg.gemini_web_chat_name
            ),
        },
    );

    let (reply, resolved_url) = prime_gemini_web_session(
        &app,
        &state.pipeline.gemini_web,
        &cfg,
        Arc::clone(&state.pipeline.generation_counter),
    )
    .await?;

    if reply.trim().is_empty() {
        return Err("Không nhận được phản hồi xác nhận từ Gemini Web.".to_string());
    }

    let status = persist_primed_state(&app, &state.config, true, resolved_url)?;
    let _ = app.emit(
        "ai:notice",
        ai::llm::NoticeEvent {
            message: format!(
                "Đã nạp luật xong ({}). Từ giờ chỉ gửi câu hỏi trần!",
                reply.trim()
            ),
        },
    );
    Ok(status)
}

#[tauri::command]
fn set_gemini_web_primed(
    app: AppHandle,
    state: State<'_, AppState>,
    primed: bool,
) -> Result<GeminiWebSessionStatus, String> {
    let current_url = current_gemini_web_url(&app).filter(|u| extract_gemini_conversation_id(u).is_some());
    persist_primed_state(&app, &state.config, primed, current_url)
}

#[tauri::command]
async fn send_to_gemini_web(
    app: AppHandle,
    state: State<'_, AppState>,
    prompt: String,
    image_base64: Option<String>,
) -> Result<String, String> {
    let cfg = state
        .config
        .lock()
        .map(|g| g.clone())
        .map_err(|_| "Config lock poisoned".to_string())?;
    let (gen_id, cancel_token) = state.pipeline.next_generation_with_token(&app);
    let trimmed = prompt.trim();
    if trimmed.is_empty() && image_base64.is_some() {
        let _ = app.emit(
            "screen:capturing",
            ScreenCapturingEvent {
                generation_id: gen_id,
                label: "Đọc màn hình (Gemini Web)".to_string(),
            },
        );
    } else if !trimmed.is_empty() {
        let _ = app.emit(
            "stt:transcript",
            TranscriptEvent {
                generation_id: gen_id,
                text: trimmed.to_string(),
                stt_ms: 0,
            },
        );
    }
    let _ = app.emit("pipeline:status", "thinking");

    let mime = image_base64.as_ref().map(|_| "image/jpeg");
    let final_prompt = build_gemini_web_prompt(if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    });
    let telemetry_seed = TelemetrySeed {
        stt_ms: 0,
        vad_end_at: Some(Instant::now()),
        stt_provider: "manual".to_string(),
        llm_provider: "gemini_web".to_string(),
    };
    let res = ask_gemini_web(
        &app,
        &state.pipeline.gemini_web,
        &cfg,
        &final_prompt,
        image_base64.as_deref(),
        mime,
        gen_id,
        Arc::clone(&state.pipeline.generation_counter),
        cancel_token,
        telemetry_seed,
    )
    .await;

    let done_status = if state.audio.is_running() {
        "listening"
    } else {
        "idle"
    };
    if let Err(ref err) = res {
        let _ = app.emit(
            "ai:error",
            PipelineErrorEvent {
                stage: "llm".to_string(),
                message: err.clone(),
            },
        );
    }
    let _ = app.emit("pipeline:status", done_status);
    res
}

#[tauri::command]
fn gemini_web_stream_chunk(
    app: AppHandle,
    state: State<'_, AppState>,
    request_id: u64,
    delta: String,
) {
    state.pipeline.gemini_web.handle_chunk(
        &app,
        &state.pipeline.generation_counter,
        request_id,
        delta,
    );
}

#[tauri::command]
fn gemini_web_stream_done(
    app: AppHandle,
    state: State<'_, AppState>,
    request_id: u64,
    full_text: String,
) {
    state.pipeline.gemini_web.handle_done(
        &app,
        &state.pipeline.generation_counter,
        request_id,
        full_text,
    );
}

#[tauri::command]
fn gemini_web_stream_error(
    state: State<'_, AppState>,
    request_id: u64,
    message: String,
) {
    state.pipeline.gemini_web.handle_error(request_id, message);
}

#[tauri::command]
async fn clear_session(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    state.pipeline.clear_history(&app).await;
    let _ = app.emit("hud:clear", ());
    Ok(())
}

fn register_global_hotkeys(app: &AppHandle) -> Result<(), String> {
    let alt_h = Shortcut::new(Some(Modifiers::ALT), Code::KeyH);
    let alt_p = Shortcut::new(Some(Modifiers::ALT), Code::KeyP);
    let alt_up = Shortcut::new(Some(Modifiers::ALT), Code::ArrowUp);
    let alt_down = Shortcut::new(Some(Modifiers::ALT), Code::ArrowDown);
    let alt_c = Shortcut::new(Some(Modifiers::ALT), Code::KeyC);
    let alt_k = Shortcut::new(Some(Modifiers::ALT), Code::KeyK);
    let alt_s = Shortcut::new(Some(Modifiers::ALT), Code::KeyS);
    let alt_x = Shortcut::new(Some(Modifiers::ALT), Code::KeyX);

    app.plugin(
        tauri_plugin_global_shortcut::Builder::new()
            .with_handler(move |app, shortcut, event| {
                if event.state() != ShortcutState::Pressed {
                    return;
                }
                if shortcut == &alt_h {
                    if let Some(win) = app.get_webview_window("main") {
                        let is_vis = win.is_visible().unwrap_or(true);
                        if is_vis {
                            let _ = win.hide();
                        } else {
                            let _ = win.show();
                            let _ = position_top_center(&win);
                        }
                        let _ = app.emit("hud:visibility", !is_vis);
                    }
                } else if shortcut == &alt_p {
                    let _ = app.emit("teleprompter:toggle-pause", ());
                } else if shortcut == &alt_up {
                    let _ = app.emit("teleprompter:speed-delta", 10i32);
                } else if shortcut == &alt_down {
                    let _ = app.emit("teleprompter:speed-delta", -10i32);
                } else if shortcut == &alt_c {
                    let state = app.state::<AppState>();
                    state.pipeline.cancel_current(app);
                    let _ = app.emit("hud:clear", ());
                } else if shortcut == &alt_k {
                    if let Some(win) = app.get_webview_window("main") {
                        let state = app.state::<AppState>();
                        let next = !state.click_through.load(Ordering::SeqCst);
                        if set_click_through(&win, next).is_ok() {
                            state.click_through.store(next, Ordering::SeqCst);
                            let _ = app.emit("hud:click-through", next);
                        }
                    }
                } else if shortcut == &alt_s {
                    let state = app.state::<AppState>();
                    if let Err(err) = spawn_screen_analysis(app, &state) {
                        let _ = app.emit(
                            "ai:error",
                            PipelineErrorEvent {
                                stage: "vision".to_string(),
                                message: err,
                            },
                        );
                    }
                } else if shortcut == &alt_x {
                    let state = app.state::<AppState>();
                    if state.audio.is_running() {
                        stop_listening_impl(app, &state);
                    } else {
                        let preferred = state
                            .preferred_device
                            .lock()
                            .ok()
                            .and_then(|g| g.clone());
                        if let Err(err) = start_listening_impl(app, &state, preferred) {
                            let _ = app.emit("audio:error", err);
                        }
                    }
                }
            })
            .build(),
    )
    .map_err(|e| format!("Failed to initialize global shortcut plugin: {e}"))?;

    let gs = app.global_shortcut();
    for sc in [alt_h, alt_p, alt_up, alt_down, alt_c, alt_k, alt_s, alt_x] {
        let _ = gs.register(sc);
    }
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let handle = app.handle().clone();
            let initial_cfg = load_config(&handle);
            let vad_cfg = VadConfig {
                rms_threshold: initial_cfg.vad_rms_threshold,
                silence_hangover_ms: initial_cfg.vad_silence_ms,
            };

            let config_arc = Arc::new(Mutex::new(initial_cfg.clone()));
            let (utterance_tx, utterance_rx) = mpsc::unbounded_channel::<AudioUtterance>();
            let pipeline = Arc::new(AiPipeline::new());
            Arc::clone(&pipeline).spawn_audio_worker(
                handle.clone(),
                Arc::clone(&config_arc),
                utterance_rx,
            );
            pipeline.prewarm_connections(&handle, &initial_cfg);

            {
                let h_chunk = handle.clone();
                let p_chunk = Arc::clone(&pipeline);
                handle.listen(EVENT_WEB_CHUNK, move |event| {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(event.payload()) {
                        let req_id = v["requestId"].as_u64().unwrap_or(0);
                        let delta = v["delta"].as_str().unwrap_or("").to_string();
                        if req_id > 0 && !delta.is_empty() {
                            p_chunk.gemini_web.handle_chunk(
                                &h_chunk,
                                &p_chunk.generation_counter,
                                req_id,
                                delta,
                            );
                        }
                    }
                });

                let h_done = handle.clone();
                let p_done = Arc::clone(&pipeline);
                handle.listen(EVENT_WEB_DONE, move |event| {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(event.payload()) {
                        let req_id = v["requestId"].as_u64().unwrap_or(0);
                        let full_text = v["fullText"].as_str().unwrap_or("").to_string();
                        if req_id > 0 {
                            p_done.gemini_web.handle_done(
                                &h_done,
                                &p_done.generation_counter,
                                req_id,
                                full_text,
                            );
                        }
                    }
                });

                let p_err = Arc::clone(&pipeline);
                handle.listen(EVENT_WEB_ERROR, move |event| {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(event.payload()) {
                        let req_id = v["requestId"].as_u64().unwrap_or(0);
                        let msg = v["message"]
                            .as_str()
                            .unwrap_or("Lỗi không xác định từ Gemini Web.")
                            .to_string();
                        if req_id > 0 {
                            p_err.gemini_web.handle_error(req_id, msg);
                        }
                    }
                });

                let h_res = handle.clone();
                let cfg_res = Arc::clone(&config_arc);
                handle.listen(EVENT_WEB_RESOLVED_URL, move |event| {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(event.payload()) {
                        let url = v["url"].as_str().unwrap_or("").trim().to_string();
                        let is_priming = v["isPriming"].as_bool().unwrap_or(false);
                        if extract_gemini_conversation_id(&url).is_some() {
                            let should_save = {
                                cfg_res
                                    .lock()
                                    .map(|g| {
                                        is_priming
                                            || (g.gemini_web_primed
                                                && g.gemini_web_primed_url.trim().is_empty())
                                    })
                                    .unwrap_or(false)
                            };
                            if should_save {
                                let _ = persist_primed_state(&h_res, &cfg_res, true, Some(url));
                            } else if let Ok(guard) = cfg_res.lock() {
                                let status = build_session_status(&h_res, &guard);
                                let _ = h_res.emit("gemini-web:session-status", &status);
                            }
                        }
                    }
                });

                let h_auto = handle.clone();
                let cfg_auto = Arc::clone(&config_arc);
                handle.listen("gemini-web:auto-primed", move |event| {
                    let url = serde_json::from_str::<String>(event.payload())
                        .ok()
                        .filter(|s| extract_gemini_conversation_id(s).is_some());
                    let _ = persist_primed_state(&h_auto, &cfg_auto, true, url);
                });
            }

            let stealth_status = if let Some(win) = handle.get_webview_window("main") {
                apply_stealth_window(&win)
            } else {
                StealthStatus {
                    capture_excluded: false,
                    tool_window_applied: false,
                    click_through: false,
                    top_center_positioned: false,
                    platform: std::env::consts::OS.to_string(),
                    detail: "Main window missing at setup".to_string(),
                }
            };

            app.manage(AppState {
                config: config_arc,
                audio: AudioCaptureManager::new(vad_cfg),
                preferred_device: Mutex::new(None),
                utterance_tx,
                pipeline,
                stealth_status: Mutex::new(stealth_status),
                click_through: AtomicBool::new(false),
            });

            let _ = register_global_hotkeys(&handle);
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == GEMINI_WEB_LABEL {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_config,
            update_config,
            get_stealth_status,
            toggle_click_through,
            recenter_hud,
            list_audio_devices,
            set_preferred_audio_device,
            start_listening,
            stop_listening,
            flush_audio_utterance,
            ask_manual_question,
            capture_and_analyze_screen,
            toggle_gemini_web_window,
            get_gemini_web_session_status,
            prime_interview_session,
            set_gemini_web_primed,
            send_to_gemini_web,
            gemini_web_stream_chunk,
            gemini_web_stream_done,
            gemini_web_stream_error,
            clear_session,
        ])
        .run(tauri::generate_context!())
        .expect("error while running StealthVoice Copilot");
}
