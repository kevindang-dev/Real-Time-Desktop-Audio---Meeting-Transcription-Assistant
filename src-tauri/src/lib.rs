mod ai;
mod audio;
mod config;
mod job_hunter;
mod stealth;
mod vision;

use ai::gemini_web::{
    ask_gemini_web, build_gemini_web_prompt, navigate_gemini_web_if_needed,
    toggle_gemini_web_window_impl, EVENT_WEB_CHUNK, EVENT_WEB_DONE, EVENT_WEB_ERROR,
    GEMINI_WEB_LABEL,
};
use ai::{AiPipeline, PipelineErrorEvent, ScreenCapturingEvent, TranscriptEvent};
use audio::vad::VadConfig;
use audio::{AudioCaptureManager, AudioDeviceInfo};
use config::{load_config, save_config, AppConfig};
use stealth::{apply_stealth_window, position_top_center, set_click_through, StealthStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Listener, Manager, State, WindowEvent};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};
use tokio::sync::mpsc;

pub struct AppState {
    config: Arc<Mutex<AppConfig>>,
    audio: AudioCaptureManager,
    preferred_device: Mutex<Option<String>>,
    utterance_tx: mpsc::UnboundedSender<Vec<u8>>,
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
    save_config(&app, &new_config)?;
    state.audio.update_vad_config(VadConfig {
        rms_threshold: new_config.vad_rms_threshold,
        silence_hangover_ms: new_config.vad_silence_ms,
    });
    if let Ok(mut guard) = state.config.lock() {
        *guard = new_config.clone();
    }
    state.pipeline.clear_cooldowns();
    if new_config.connection_mode == "gemini_web" {
        if let Ok(navigated) = navigate_gemini_web_if_needed(&app, &new_config.gemini_web_url) {
            if navigated {
                state.pipeline.gemini_web.reset_context();
            }
        }
    }
    let _ = app.emit("config:updated", &new_config);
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
    let needs_key = state
        .config
        .lock()
        .map(|g| g.connection_mode != "gemini_web" && g.gemini_api_key.trim().is_empty())
        .unwrap_or(true);
    if needs_key {
        return Err("Vui lòng nhập Gemini API Key trong Cài đặt (⚙) hoặc chuyển sang chế độ Gemini Web Pro.".to_string());
    }
    let dev = state
        .audio
        .start(app.clone(), state.utterance_tx.clone(), device_name)?;
    let _ = app.emit("audio:started", &dev);
    Ok(dev)
}

fn stop_listening_impl(app: &AppHandle, state: &AppState) {
    state.audio.stop();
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
    if cfg.connection_mode != "gemini_web" && cfg.gemini_api_key.trim().is_empty() {
        return Err(
            "Vui lòng nhập Gemini API Key trong Cài đặt (⚙) hoặc chuyển sang chế độ Gemini Web Pro trước khi đọc màn hình."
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
    let url = state
        .config
        .lock()
        .map(|g| g.gemini_web_url.clone())
        .map_err(|_| "Config lock poisoned".to_string())?;
    toggle_gemini_web_window_impl(&app, &url, visible)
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
    let gen_id = state.pipeline.next_generation();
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
    let include_context = state.pipeline.gemini_web.should_include_context(&cfg);
    let final_prompt = build_gemini_web_prompt(
        &cfg,
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        },
        image_base64.is_some(),
        false,
        include_context,
    );
    let res = ask_gemini_web(
        &app,
        &state.pipeline.gemini_web,
        &cfg,
        &final_prompt,
        image_base64.as_deref(),
        mime,
        gen_id,
        Arc::clone(&state.pipeline.generation_counter),
    )
    .await;
    if let Ok(ref ans) = res {
        if !ans.trim().is_empty() && include_context {
            state.pipeline.gemini_web.mark_context_primed(&cfg);
        }
    }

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

            let config_arc = Arc::new(Mutex::new(initial_cfg));
            let (utterance_tx, utterance_rx) = mpsc::unbounded_channel::<Vec<u8>>();
            let pipeline = Arc::new(AiPipeline::new());
            Arc::clone(&pipeline).spawn_audio_worker(
                handle.clone(),
                Arc::clone(&config_arc),
                utterance_rx,
            );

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
            app.manage(job_hunter::JobHunterState::new(&handle));

            let _ = register_global_hotkeys(&handle);
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == GEMINI_WEB_LABEL {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    let _ = window.hide();
                }
            } else if window.label() == job_hunter::JOB_HUNTER_WINDOW_LABEL {
                if let WindowEvent::CloseRequested { .. } = event {
                    window.app_handle().state::<job_hunter::JobHunterState>().shutdown();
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
            send_to_gemini_web,
            gemini_web_stream_chunk,
            gemini_web_stream_done,
            gemini_web_stream_error,
            clear_session,
            job_hunter::open_job_hunter_window,
            job_hunter::jh_get_config,
            job_hunter::jh_save_config,
            job_hunter::jh_import_copilot_api_key,
            job_hunter::jh_get_state,
            job_hunter::jh_upload_cv,
            job_hunter::jh_analyze_cv_and_discover,
            job_hunter::jh_start_hunt,
            job_hunter::jh_pause_hunt,
            job_hunter::jh_resume_hunt,
            job_hunter::jh_stop_hunt,
            job_hunter::jh_resolve_auth_gate,
            job_hunter::jh_focus_browser,
            job_hunter::jh_approve_and_submit,
            job_hunter::jh_confirm_manual_submit,
            job_hunter::jh_skip_approval,
            job_hunter::jh_clear_profile_session,
        ])
        .run(tauri::generate_context!())
        .expect("error while running StealthVoice Copilot");
}
