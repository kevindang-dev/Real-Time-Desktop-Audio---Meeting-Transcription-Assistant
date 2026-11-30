pub mod config;
pub mod gemini_client;
pub mod orchestrator;
pub mod sidecar;
pub mod types;

use config::{
    browser_profile_dir, cv_storage_dir, load_jh_config, read_copilot_api_key_readonly,
    save_jh_config,
};
use gemini_client::{analyze_cv_and_propose_strategy, JhModelCooldowns};
use orchestrator::{now_hms_string, run_hunt_loop, HuntRuntime};
use sidecar::SidecarBridge;
use types::{
    CvAnalysisResult, FilledFieldValue, JobHistoryItem, JobHunterConfig, JobHunterSnapshot,
};

use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use serde_json::json;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Manager, State, WebviewUrl, WebviewWindowBuilder};
use tokio::sync::Mutex as TokioMutex;

pub const JOB_HUNTER_WINDOW_LABEL: &str = "job_hunter";

pub struct JobHunterState {
    pub config: Mutex<JobHunterConfig>,
    pub http_client: reqwest::Client,
    pub cooldowns: Arc<JhModelCooldowns>,
    pub sidecar: Arc<SidecarBridge>,
    pub runtime: Arc<HuntRuntime>,
    pub loop_guard: TokioMutex<Option<tauri::async_runtime::JoinHandle<()>>>,
}

impl JobHunterState {
    pub fn new(app: &AppHandle) -> Self {
        let cfg = load_jh_config(app);
        let profile_dir = browser_profile_dir(app)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| "./data/job-hunter-profile".to_string());

        let http_client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            config: Mutex::new(cfg),
            http_client,
            cooldowns: Arc::new(JhModelCooldowns::default()),
            sidecar: Arc::new(SidecarBridge::new()),
            runtime: Arc::new(HuntRuntime::new(profile_dir)),
            loop_guard: TokioMutex::new(None),
        }
    }

    pub fn shutdown(&self) {
        self.runtime.stop_flag.store(true, Ordering::SeqCst);
        self.runtime.paused_flag.store(false, Ordering::SeqCst);
        self.runtime.auth_waiting_flag.store(false, Ordering::SeqCst);
        self.runtime.approval_waiting_flag.store(false, Ordering::SeqCst);
        self.runtime.wake_notify.notify_waiters();
        self.sidecar.force_kill();
    }
}

#[tauri::command]
pub async fn open_job_hunter_window(app: AppHandle) -> Result<(), String> {
    if let Some(existing) = app.get_webview_window(JOB_HUNTER_WINDOW_LABEL) {
        let _ = existing.show();
        let _ = existing.unminimize();
        let _ = existing.set_focus();
        return Ok(());
    }

    let webview_data_dir = config::job_hunter_root_dir(&app)?.join("webview-data");
    let _ = fs::create_dir_all(&webview_data_dir);

    let win = WebviewWindowBuilder::new(
        &app,
        JOB_HUNTER_WINDOW_LABEL,
        WebviewUrl::App("index.html?mode=job-hunter".into()),
    )
    .title("Autonomous AI Job Hunter")
    .inner_size(1240.0, 820.0)
    .min_inner_size(960.0, 640.0)
    .data_directory(webview_data_dir)
    .initialization_script("window.__JH_WINDOW_MODE__ = true;")
    .resizable(true)
    .decorations(true)
    .transparent(false)
    .always_on_top(false)
    .skip_taskbar(false)
    .visible(true)
    .focused(true)
    .center()
    .build()
    .map_err(|e| format!("Không thể mở cửa sổ Auto Job Hunter: {e}"))?;

    let _ = win.show();
    let _ = win.set_focus();
    Ok(())
}

#[tauri::command]
pub fn jh_get_config(state: State<'_, JobHunterState>) -> Result<JobHunterConfig, String> {
    state
        .config
        .lock()
        .map(|g| g.clone())
        .map_err(|_| "JobHunter config lock poisoned".to_string())
}

#[tauri::command]
pub fn jh_save_config(
    app: AppHandle,
    state: State<'_, JobHunterState>,
    new_config: JobHunterConfig,
) -> Result<JobHunterConfig, String> {
    let saved = save_jh_config(&app, &new_config)?;
    if let Ok(mut guard) = state.config.lock() {
        *guard = saved.clone();
    }
    Ok(saved)
}

#[tauri::command]
pub fn jh_import_copilot_api_key(app: AppHandle) -> Result<String, String> {
    read_copilot_api_key_readonly(&app).ok_or_else(|| {
        "Không tìm thấy Gemini API Key trong Interview Copilot. Bạn có thể nhập key trực tiếp tại đây."
            .to_string()
    })
}

#[tauri::command]
pub fn jh_get_state(state: State<'_, JobHunterState>) -> Result<JobHunterSnapshot, String> {
    state
        .runtime
        .snapshot
        .lock()
        .map(|g| g.clone())
        .map_err(|_| "JobHunter snapshot lock poisoned".to_string())
}

#[tauri::command]
pub async fn jh_upload_cv(
    app: AppHandle,
    state: State<'_, JobHunterState>,
    file_name: String,
    file_bytes_b64: String,
) -> Result<JobHunterConfig, String> {
    let clean_name: String = PathBuf::from(&file_name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("candidate_cv.pdf")
        .chars()
        .map(|c| if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect();

    let raw_bytes = BASE64_STANDARD
        .decode(file_bytes_b64.trim())
        .map_err(|e| format!("Lỗi giải mã nội dung file CV: {e}"))?;

    let dest_path = cv_storage_dir(&app)?.join(&clean_name);
    fs::write(&dest_path, &raw_bytes)
        .map_err(|e| format!("Không thể lưu file CV lên ổ đĩa: {e}"))?;

    let dest_str = dest_path.to_string_lossy().to_string();
    let parsed = state
        .sidecar
        .call("parse_cv", json!({ "filePath": dest_str }))
        .await?;

    let extracted_text = parsed
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let mut next_cfg = state
        .config
        .lock()
        .map(|g| g.clone())
        .map_err(|_| "JobHunter config lock poisoned".to_string())?;

    next_cfg.profile.cv_file_path = dest_str;
    next_cfg.profile.cv_file_name = clean_name;
    next_cfg.profile.cv_text = extracted_text;

    let saved = save_jh_config(&app, &next_cfg)?;
    if let Ok(mut guard) = state.config.lock() {
        *guard = saved.clone();
    }

    state.runtime.push_log(
        &app,
        "PLAN",
        format!(
            "Đã nạp & trích xuất CV '{}' ({} ký tự).",
            saved.profile.cv_file_name,
            saved.profile.cv_text.len()
        ),
        "",
    );
    state.runtime.emit_snapshot(&app);

    Ok(saved)
}

#[tauri::command]
pub async fn jh_analyze_cv_and_discover(
    app: AppHandle,
    state: State<'_, JobHunterState>,
) -> Result<CvAnalysisResult, String> {
    let cfg = state
        .config
        .lock()
        .map(|g| g.clone())
        .map_err(|_| "JobHunter config lock poisoned".to_string())?;

    if cfg.profile.cv_text.trim().is_empty() && cfg.profile.target_roles.trim().is_empty() {
        return Err("Vui lòng tải lên File CV hoặc nhập Vị trí mục tiêu trước khi phân tích.".to_string());
    }

    state
        .runtime
        .set_status(&app, "analyzing", "AI đang phân tích CV & đề xuất nguồn tuyển dụng...");
    state.runtime.push_log(
        &app,
        "PLAN",
        "AI đang phân tích kỹ năng cốt lõi từ CV và xây dựng chiến lược tìm việc đa nền tảng...",
        "",
    );

    let analysis =
        analyze_cv_and_propose_strategy(&state.http_client, &state.cooldowns, &cfg).await;

    let analysis = match analysis {
        Ok(a) => a,
        Err(err) => {
            state.runtime.set_status(&app, "idle", "Phân tích thất bại");
            state.runtime.push_log(&app, "ERROR", &err, "");
            return Err(err);
        }
    };

    // Merge AI recommended targets while keeping user's custom targets intact
    let mut updated_cfg = cfg;
    updated_cfg.extracted_skills = analysis.extracted_skills.clone();
    updated_cfg.search_queries = analysis.search_queries.clone();
    if updated_cfg.profile.target_roles.trim().is_empty() {
        updated_cfg.profile.target_roles = analysis.inferred_title.clone();
    }
    if updated_cfg.profile.experience_summary.trim().is_empty() {
        updated_cfg.profile.experience_summary = analysis.experience_summary.clone();
    }

    let custom_targets: Vec<_> = updated_cfg
        .targets
        .into_iter()
        .filter(|t| t.category == "custom")
        .collect();
    let mut merged = analysis.recommended_targets.clone();
    merged.extend(custom_targets);
    updated_cfg.targets = merged;

    let saved = save_jh_config(&app, &updated_cfg)?;
    if let Ok(mut guard) = state.config.lock() {
        *guard = saved;
    }

    state.runtime.set_status(&app, "idle", "Sẵn sàng chạy tự động");
    state.runtime.push_log(
        &app,
        "PLAN",
        format!(
            "Đã trích xuất {} kỹ năng và đề xuất {} nguồn tuyển dụng phù hợp.",
            analysis.extracted_skills.len(),
            analysis.recommended_targets.len()
        ),
        "",
    );

    Ok(analysis)
}

#[tauri::command]
pub async fn jh_start_hunt(
    app: AppHandle,
    state: State<'_, JobHunterState>,
) -> Result<(), String> {
    let mut guard = state.loop_guard.lock().await;
    if state.runtime.is_running.load(Ordering::SeqCst) {
        return Err("Auto Job Hunter đang chạy. Hãy bấm Tạm dừng hoặc Dừng khẩn cấp trước.".to_string());
    }

    let cfg = state
        .config
        .lock()
        .map(|g| g.clone())
        .map_err(|_| "JobHunter config lock poisoned".to_string())?;

    if cfg.gemini_api_key.trim().is_empty() {
        return Err("Vui lòng nhập Gemini API Key trong cài đặt Auto Job Hunter trước khi chạy.".to_string());
    }

    state.runtime.is_running.store(true, Ordering::SeqCst);
    state.runtime.stop_flag.store(false, Ordering::SeqCst);
    state.runtime.paused_flag.store(false, Ordering::SeqCst);
    state.runtime.auth_waiting_flag.store(false, Ordering::SeqCst);
    state.runtime.approval_waiting_flag.store(false, Ordering::SeqCst);
    if let Ok(mut snap) = state.runtime.snapshot.lock() {
        snap.auth_prompt_reason = None;
        snap.error_message = None;
    }

    let app_clone = app.clone();
    let client = state.http_client.clone();
    let cooldowns = Arc::clone(&state.cooldowns);
    let sidecar = Arc::clone(&state.sidecar);
    let runtime = Arc::clone(&state.runtime);

    let handle = tauri::async_runtime::spawn(async move {
        let rt_done = Arc::clone(&runtime);
        run_hunt_loop(app_clone, cfg, client, cooldowns, sidecar, runtime).await;
        rt_done.is_running.store(false, Ordering::SeqCst);
    });
    *guard = Some(handle);
    Ok(())
}

#[tauri::command]
pub fn jh_pause_hunt(app: AppHandle, state: State<'_, JobHunterState>) -> Result<(), String> {
    state.runtime.paused_flag.store(true, Ordering::SeqCst);
    state
        .runtime
        .set_status(&app, "paused", "Đã tạm dừng bởi người dùng");
    state
        .runtime
        .push_log(&app, "PLAN", "Người dùng đã tạm dừng luồng tự động.", "");
    Ok(())
}

#[tauri::command]
pub fn jh_resume_hunt(app: AppHandle, state: State<'_, JobHunterState>) -> Result<(), String> {
    state.runtime.paused_flag.store(false, Ordering::SeqCst);
    state
        .runtime
        .set_status(&app, "running", "Đang tiếp tục...");
    state
        .runtime
        .push_log(&app, "PLAN", "Tiếp tục luồng tìm việc tự động.", "");
    state.runtime.wake_notify.notify_waiters();
    Ok(())
}

#[tauri::command]
pub fn jh_stop_hunt(app: AppHandle, state: State<'_, JobHunterState>) -> Result<(), String> {
    state.runtime.stop_flag.store(true, Ordering::SeqCst);
    state.runtime.paused_flag.store(false, Ordering::SeqCst);
    state.runtime.auth_waiting_flag.store(false, Ordering::SeqCst);
    state.runtime.approval_waiting_flag.store(false, Ordering::SeqCst);
    state.runtime.wake_notify.notify_waiters();
    state.sidecar.force_kill();
    state
        .runtime
        .set_status(&app, "idle", "Đã dừng khẩn cấp");
    state.runtime.push_log(
        &app,
        "PLAN",
        "EMERGENCY STOP: Đã ngắt ngay tác vụ tự động & đóng phiên trình duyệt.",
        "",
    );
    Ok(())
}

#[tauri::command]
pub fn jh_resolve_auth_gate(app: AppHandle, state: State<'_, JobHunterState>) -> Result<(), String> {
    state.runtime.auth_waiting_flag.store(false, Ordering::SeqCst);
    if let Ok(mut g) = state.runtime.snapshot.lock() {
        g.auth_prompt_reason = None;
    }
    state
        .runtime
        .set_status(&app, "running", "Đã xác nhận đăng nhập/CAPTCHA -> Tiếp tục...");
    state.runtime.wake_notify.notify_waiters();
    Ok(())
}

#[tauri::command]
pub async fn jh_focus_browser(state: State<'_, JobHunterState>) -> Result<(), String> {
    state.sidecar.call("focus_browser", json!({})).await?;
    Ok(())
}

#[tauri::command]
pub async fn jh_approve_and_submit(
    app: AppHandle,
    state: State<'_, JobHunterState>,
    item_id: String,
    edited_cover_letter: String,
    edited_fields: Vec<FilledFieldValue>,
) -> Result<(), String> {
    let item = {
        let guard = state
            .runtime
            .snapshot
            .lock()
            .map_err(|_| "Snapshot lock poisoned".to_string())?;
        guard
            .pending_approvals
            .iter()
            .find(|p| p.id == item_id)
            .cloned()
            .ok_or_else(|| "Không tìm thấy hồ sơ trong hàng đợi duyệt.".to_string())?
    };

    state
        .runtime
        .set_status(&app, "submitting", format!("Đang bấm Nộp theo xác nhận cho '{}'...", item.job_title));

    // Collect field edits (including edited cover letter if mapped to an elementId)
    let mut field_edits: Vec<serde_json::Value> = edited_fields
        .iter()
        .filter_map(|f| {
            f.element_id.map(|eid| {
                json!({
                    "elementId": eid,
                    "value": f.value
                })
            })
        })
        .collect();

    if !edited_cover_letter.trim().is_empty() {
        if let Some(cl_field) = item.filled_fields.iter().find(|f| {
            let n = f.field_name.to_lowercase();
            (n.contains("cover") || n.contains("letter") || n.contains("thư") || n.contains("note") || n.contains("message"))
                && f.element_id.is_some()
        }) {
            if let Some(eid) = cl_field.element_id {
                field_edits.push(json!({
                    "elementId": eid,
                    "value": edited_cover_letter
                }));
            }
        }
    }

    // EXPLICIT USER-APPROVED SUBMIT GATE UNLOCK
    let res = state
        .sidecar
        .call(
            "approve_and_submit",
            json!({
                "submitElementId": item.submit_element_id,
                "fieldEdits": field_edits,
                "explicitUserApprovedSubmit": true,
            }),
        )
        .await?;

    let after_shot = res
        .get("screenshotB64")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    if let Ok(mut guard) = state.runtime.snapshot.lock() {
        guard.pending_approvals.retain(|p| p.id != item_id);
        if !after_shot.is_empty() {
            guard.latest_screenshot_b64 = after_shot;
        }
        guard.history.insert(
            0,
            JobHistoryItem {
                id: state.runtime.next_item_id("hist"),
                job_title: item.job_title.clone(),
                company: item.company.clone(),
                job_url: item.job_url.clone(),
                match_score: item.match_score,
                outcome: "submitted".to_string(),
                note: "Người dùng đã duyệt & AI đã bấm Nộp".to_string(),
                timestamp: now_hms_string(),
            },
        );
    }

    state.runtime.push_log(
        &app,
        "GATE",
        format!("ĐÃ NỘP HỒ SƠ: '{}' tại {} (được bạn xác nhận).", item.job_title, item.company),
        &item.job_url,
    );

    let still_pending = state
        .runtime
        .snapshot
        .lock()
        .map(|g| !g.pending_approvals.is_empty())
        .unwrap_or(false);

    if !still_pending {
        state
            .runtime
            .approval_waiting_flag
            .store(false, Ordering::SeqCst);
        state
            .runtime
            .set_status(&app, "running", "Đang chuyển sang công việc tiếp theo...");
        state.runtime.wake_notify.notify_waiters();
    } else {
        state.runtime.emit_snapshot(&app);
    }

    Ok(())
}

#[tauri::command]
pub fn jh_confirm_manual_submit(
    app: AppHandle,
    state: State<'_, JobHunterState>,
    item_id: String,
) -> Result<(), String> {
    let mut removed = None;
    if let Ok(mut guard) = state.runtime.snapshot.lock() {
        if let Some(pos) = guard.pending_approvals.iter().position(|p| p.id == item_id) {
            let item = guard.pending_approvals.remove(pos);
            guard.history.insert(
                0,
                JobHistoryItem {
                    id: state.runtime.next_item_id("hist"),
                    job_title: item.job_title.clone(),
                    company: item.company.clone(),
                    job_url: item.job_url.clone(),
                    match_score: item.match_score,
                    outcome: "manual_submitted".to_string(),
                    note: "Người dùng tự kiểm tra & bấm Nộp trực tiếp trên trình duyệt".to_string(),
                    timestamp: now_hms_string(),
                },
            );
            removed = Some(item);
        }
    }

    let Some(item) = removed else {
        return Err("Không tìm thấy hồ sơ trong hàng đợi.".to_string());
    };

    state.runtime.push_log(
        &app,
        "GATE",
        format!("Đã xác nhận tự nộp thủ công '{}' @ {}. Chuyển sang job kế tiếp.", item.job_title, item.company),
        &item.job_url,
    );
    state
        .runtime
        .approval_waiting_flag
        .store(false, Ordering::SeqCst);
    state
        .runtime
        .set_status(&app, "running", "Đang chuyển sang công việc tiếp theo...");
    state.runtime.wake_notify.notify_waiters();
    Ok(())
}

#[tauri::command]
pub fn jh_skip_approval(
    app: AppHandle,
    state: State<'_, JobHunterState>,
    item_id: String,
) -> Result<(), String> {
    let mut removed = None;
    if let Ok(mut guard) = state.runtime.snapshot.lock() {
        if let Some(pos) = guard.pending_approvals.iter().position(|p| p.id == item_id) {
            let item = guard.pending_approvals.remove(pos);
            guard.history.insert(
                0,
                JobHistoryItem {
                    id: state.runtime.next_item_id("hist"),
                    job_title: item.job_title.clone(),
                    company: item.company.clone(),
                    job_url: item.job_url.clone(),
                    match_score: item.match_score,
                    outcome: "skipped".to_string(),
                    note: "Người dùng chọn bỏ qua ở bước duyệt cuối".to_string(),
                    timestamp: now_hms_string(),
                },
            );
            removed = Some(item);
        }
    }

    if let Some(item) = removed {
        state.runtime.push_log(
            &app,
            "GATE",
            format!("Đã bỏ qua job '{}' @ {}. Chuyển sang tìm job tiếp theo.", item.job_title, item.company),
            &item.job_url,
        );
    }

    state
        .runtime
        .approval_waiting_flag
        .store(false, Ordering::SeqCst);
    state
        .runtime
        .set_status(&app, "running", "Đã bỏ qua -> Đang tìm công việc tiếp theo...");
    state.runtime.wake_notify.notify_waiters();
    Ok(())
}

#[tauri::command]
pub fn jh_clear_profile_session(
    app: AppHandle,
    state: State<'_, JobHunterState>,
) -> Result<(), String> {
    state.sidecar.force_kill();
    let dir = browser_profile_dir(&app)?;
    if dir.exists() {
        let _ = fs::remove_dir_all(&dir);
    }
    fs::create_dir_all(&dir).map_err(|e| format!("Không thể tạo lại profile dir: {e}"))?;
    state.runtime.push_log(
        &app,
        "PLAN",
        "Đã xóa sạch cookie/session trong Browser Profile.",
        "",
    );
    state.runtime.emit_snapshot(&app);
    Ok(())
}
