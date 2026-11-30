use super::config::browser_profile_dir;
use super::gemini_client::{decide_next_browser_step, AgentDecision, JhModelCooldowns};
use super::sidecar::{PageObservation, SidecarBridge};
use super::types::{
    ActionLogEntry, CurrentJobEval, FilledFieldValue, JobHistoryItem, JobHunterConfig,
    JobHunterSnapshot, PendingApprovalItem, TargetSource,
};
use serde_json::json;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};
use tokio::sync::Notify;

const MAX_STEPS_PER_TARGET: usize = 40;
const MAX_LOG_ENTRIES: usize = 250;

pub fn now_hms_string() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Offset +7h for VN local time display
    let local_secs = (secs + 7 * 3600) % 86400;
    let h = local_secs / 3600;
    let m = (local_secs % 3600) / 60;
    let s = local_secs % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

fn url_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub struct HuntRuntime {
    pub snapshot: Mutex<JobHunterSnapshot>,
    pub is_running: AtomicBool,
    pub stop_flag: AtomicBool,
    pub paused_flag: AtomicBool,
    pub auth_waiting_flag: AtomicBool,
    pub approval_waiting_flag: AtomicBool,
    pub wake_notify: Notify,
    log_counter: AtomicU64,
    item_counter: AtomicU64,
}

impl HuntRuntime {
    pub fn new(profile_dir: String) -> Self {
        Self {
            snapshot: Mutex::new(JobHunterSnapshot {
                status: "idle".to_string(),
                current_step_label: "Sẵn sàng".to_string(),
                current_url: String::new(),
                current_title: String::new(),
                latest_screenshot_b64: String::new(),
                auth_prompt_reason: None,
                error_message: None,
                profile_dir_path: profile_dir,
                current_job: None,
                logs: Vec::new(),
                pending_approvals: Vec::new(),
                history: Vec::new(),
            }),
            is_running: AtomicBool::new(false),
            stop_flag: AtomicBool::new(false),
            paused_flag: AtomicBool::new(false),
            auth_waiting_flag: AtomicBool::new(false),
            approval_waiting_flag: AtomicBool::new(false),
            wake_notify: Notify::new(),
            log_counter: AtomicU64::new(1),
            item_counter: AtomicU64::new(1),
        }
    }

    pub fn next_item_id(&self, prefix: &str) -> String {
        let id = self.item_counter.fetch_add(1, Ordering::SeqCst);
        format!("{prefix}-{id}")
    }

    pub fn push_log(&self, app: &AppHandle, phase: &str, message: impl Into<String>, url: &str) {
        let entry = ActionLogEntry {
            id: self.log_counter.fetch_add(1, Ordering::SeqCst),
            timestamp: now_hms_string(),
            phase: phase.to_string(),
            message: message.into(),
            url: url.to_string(),
        };
        if let Ok(mut guard) = self.snapshot.lock() {
            guard.logs.push(entry.clone());
            if guard.logs.len() > MAX_LOG_ENTRIES {
                let drain_count = guard.logs.len() - MAX_LOG_ENTRIES;
                guard.logs.drain(0..drain_count);
            }
        }
        let _ = app.emit("jh:log", &entry);
    }

    pub fn emit_snapshot(&self, app: &AppHandle) {
        if let Ok(guard) = self.snapshot.lock() {
            let _ = app.emit("jh:state-updated", &*guard);
        }
    }

    pub fn set_status(&self, app: &AppHandle, status: &str, step_label: impl Into<String>) {
        if let Ok(mut guard) = self.snapshot.lock() {
            guard.status = status.to_string();
            guard.current_step_label = step_label.into();
            if status != "error" {
                guard.error_message = None;
            }
        }
        self.emit_snapshot(app);
    }
}

fn build_target_queue(cfg: &JobHunterConfig) -> Vec<TargetSource> {
    let mut queue: Vec<TargetSource> = cfg
        .targets
        .iter()
        .filter(|t| t.enabled && t.url.trim().starts_with("http"))
        .cloned()
        .collect();

    if cfg.auto_discover_web {
        let mut queries = cfg.search_queries.clone();
        if queries.is_empty() && !cfg.profile.target_roles.trim().is_empty() {
            let skills_hint: String = cfg
                .extracted_skills
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join(" ");
            queries.push(format!(
                "{} {} careers apply",
                cfg.profile.target_roles.trim(),
                skills_hint
            ));
        }
        for (idx, q) in queries.into_iter().take(3).enumerate() {
            let encoded = url_encode_query(&q);
            queue.push(TargetSource {
                id: format!("discover-ddg-{idx}"),
                name: format!("AI Web Discovery #{}: {}", idx + 1, q),
                url: format!("https://duckduckgo.com/?q={encoded}"),
                category: "discovered".to_string(),
                search_query: q,
                rationale: "Tự động khám phá nguồn tuyển dụng & trang Careers công ty trên web mở"
                    .to_string(),
                enabled: true,
            });
        }
    }

    queue
}

async fn wait_while_paused_or_gated(runtime: &HuntRuntime) -> bool {
    loop {
        if runtime.stop_flag.load(Ordering::SeqCst) {
            return false;
        }
        if !runtime.paused_flag.load(Ordering::SeqCst)
            && !runtime.auth_waiting_flag.load(Ordering::SeqCst)
            && !runtime.approval_waiting_flag.load(Ordering::SeqCst)
        {
            return true;
        }
        runtime.wake_notify.notified().await;
    }
}

#[allow(clippy::too_many_arguments)]
fn build_pending_item(
    runtime: &HuntRuntime,
    obs: &PageObservation,
    target_name: &str,
    decision: Option<&AgentDecision>,
    fallback_submit_id: Option<u32>,
    fallback_submit_label: Option<String>,
) -> PendingApprovalItem {
    let current_job_snap = runtime
        .snapshot
        .lock()
        .ok()
        .and_then(|g| g.current_job.clone());

    let act = decision.map(|d| &d.action);
    let eval = decision.and_then(|d| d.job_evaluation.as_ref());

    let job_title = act
        .and_then(|a| a.job_title.clone())
        .or_else(|| eval.map(|e| e.title.clone()))
        .or_else(|| current_job_snap.as_ref().map(|j| j.title.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| obs.title.clone());

    let company = act
        .and_then(|a| a.company.clone())
        .or_else(|| eval.map(|e| e.company.clone()))
        .or_else(|| current_job_snap.as_ref().map(|j| j.company.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| target_name.to_string());

    let match_score = act
        .and_then(|a| a.match_score)
        .or_else(|| eval.map(|e| e.match_score))
        .or_else(|| current_job_snap.as_ref().map(|j| j.match_score))
        .unwrap_or(75);

    let match_reasons = act
        .and_then(|a| a.match_reasons.clone())
        .or_else(|| eval.map(|e| e.match_reasons.clone()))
        .unwrap_or_default();

    let gap_warnings = act
        .and_then(|a| a.gap_warnings.clone())
        .or_else(|| eval.map(|e| e.gap_warnings.clone()))
        .unwrap_or_default();

    let filled_fields = act
        .and_then(|a| a.filled_summary.clone())
        .unwrap_or_default()
        .into_iter()
        .map(|f| FilledFieldValue {
            field_name: f.field_name,
            element_id: f.element_id,
            value: f.value,
        })
        .collect();

    let cover_letter_or_answers = act
        .and_then(|a| a.cover_letter_or_answers.clone())
        .unwrap_or_default();

    let submit_element_id = act.and_then(|a| a.submit_element_id).or(fallback_submit_id);
    let submit_button_label = act
        .and_then(|a| a.submit_button_label.clone())
        .or(fallback_submit_label)
        .unwrap_or_else(|| "Nộp hồ sơ".to_string());

    PendingApprovalItem {
        id: runtime.next_item_id("approval"),
        job_title,
        company,
        job_url: obs.url.clone(),
        source_name: target_name.to_string(),
        match_score,
        match_reasons,
        gap_warnings,
        cover_letter_or_answers,
        filled_fields,
        submit_element_id,
        submit_button_label,
        screenshot_b64: obs.screenshot_b64.clone(),
        created_at: now_hms_string(),
    }
}

async fn enter_approval_gate(
    app: &AppHandle,
    runtime: &HuntRuntime,
    item: PendingApprovalItem,
) -> bool {
    let title = item.job_title.clone();
    let company = item.company.clone();
    let url = item.job_url.clone();

    if let Ok(mut guard) = runtime.snapshot.lock() {
        guard.pending_approvals.push(item.clone());
        guard.status = "awaiting_approval".to_string();
        guard.current_step_label = format!("CHỜ DUYỆT: {title} ({company})");
    }
    runtime.approval_waiting_flag.store(true, Ordering::SeqCst);
    runtime.push_log(
        app,
        "GATE",
        format!("Đã điền xong form '{title}' tại {company}. ĐANG CHỜ BẠN DUYỆT trước khi nộp!"),
        &url,
    );
    let _ = app.emit("jh:approval-needed", &item);
    runtime.emit_snapshot(app);

    wait_while_paused_or_gated(runtime).await
}

pub async fn run_hunt_loop(
    app: AppHandle,
    cfg: JobHunterConfig,
    http_client: reqwest::Client,
    cooldowns: Arc<JhModelCooldowns>,
    sidecar: Arc<SidecarBridge>,
    runtime: Arc<HuntRuntime>,
) {
    let profile_dir = match browser_profile_dir(&app) {
        Ok(d) => d.to_string_lossy().to_string(),
        Err(e) => {
            runtime.push_log(&app, "ERROR", &e, "");
            if let Ok(mut g) = runtime.snapshot.lock() {
                g.status = "error".to_string();
                g.error_message = Some(e);
            }
            runtime.emit_snapshot(&app);
            return;
        }
    };

    let targets = build_target_queue(&cfg);
    if targets.is_empty() {
        let msg = "Chưa có nguồn trang web nào được bật. Hãy chạy 'Phân tích CV & Đề xuất nguồn' hoặc thêm URL tùy chỉnh.";
        runtime.push_log(&app, "ERROR", msg, "");
        if let Ok(mut g) = runtime.snapshot.lock() {
            g.status = "error".to_string();
            g.error_message = Some(msg.to_string());
        }
        runtime.emit_snapshot(&app);
        return;
    }

    runtime.set_status(&app, "running", "Đang khởi động trình duyệt với Persistent Profile...");
    runtime.push_log(
        &app,
        "PLAN",
        format!(
            "Khởi chạy Auto Job Hunter ({} nguồn mục tiêu, ngưỡng Match >= {}%, Profile: {})",
            targets.len(),
            cfg.min_match_score,
            profile_dir
        ),
        "",
    );

    if let Err(err) = sidecar
        .call(
            "launch_browser",
            json!({
                "profileDir": profile_dir,
                "headless": cfg.headless_browser,
            }),
        )
        .await
    {
        runtime.push_log(&app, "ERROR", &err, "");
        if let Ok(mut g) = runtime.snapshot.lock() {
            g.status = "error".to_string();
            g.error_message = Some(err);
        }
        runtime.emit_snapshot(&app);
        return;
    }

    let mut visited_urls: Vec<String> = Vec::new();
    let mut visited_set: HashSet<String> = HashSet::new();
    let mut skipped_eval_keys: HashSet<String> = HashSet::new();
    let mut approvals_count: u32 = 0;

    'target_loop: for target in targets {
        if runtime.stop_flag.load(Ordering::SeqCst) {
            break;
        }
        if approvals_count >= cfg.max_jobs_per_run {
            runtime.push_log(
                &app,
                "PLAN",
                format!("Đã đạt giới hạn {} job trong phiên chạy này.", cfg.max_jobs_per_run),
                "",
            );
            break;
        }

        runtime.set_status(
            &app,
            "running",
            format!("Đang mở nguồn: {}", target.name),
        );
        runtime.push_log(
            &app,
            "ACT",
            format!("Điều hướng tới {} ({})", target.name, target.url),
            &target.url,
        );

        if let Err(err) = sidecar.call("navigate", json!({ "url": target.url })).await {
            runtime.push_log(
                &app,
                "ERROR",
                format!("Không mở được {}: {err}", target.name),
                &target.url,
            );
            continue;
        }

        let mut recent_steps: Vec<String> = Vec::new();

        for step_idx in 1..=MAX_STEPS_PER_TARGET {
            if !wait_while_paused_or_gated(&runtime).await {
                break 'target_loop;
            }
            if approvals_count >= cfg.max_jobs_per_run {
                break 'target_loop;
            }

            // 1. OBSERVE
            runtime.set_status(
                &app,
                "running",
                format!("[{}] Bước {step_idx}: Đang quan sát DOM & chụp màn hình...", target.name),
            );

            let obs_val = match sidecar.call("observe", json!({})).await {
                Ok(v) => v,
                Err(err) => {
                    runtime.push_log(&app, "ERROR", format!("Lỗi Observe: {err}"), "");
                    break;
                }
            };
            let obs: PageObservation = match serde_json::from_value(obs_val) {
                Ok(o) => o,
                Err(err) => {
                    runtime.push_log(&app, "ERROR", format!("Lỗi parse observation: {err}"), "");
                    break;
                }
            };

            if let Ok(mut guard) = runtime.snapshot.lock() {
                guard.current_url = obs.url.clone();
                guard.current_title = obs.title.clone();
                guard.latest_screenshot_b64 = obs.screenshot_b64.clone();
            }
            runtime.emit_snapshot(&app);

            // 2. AUTO AUTH / CAPTCHA CHECK
            if obs.captcha_detected || obs.login_wall_detected {
                let reason = if obs.captcha_detected {
                    format!(
                        "Phát hiện CAPTCHA / Anti-bot tại '{}'. Vui lòng xác minh thủ công trên cửa sổ trình duyệt rồi bấm Tiếp tục.",
                        obs.url
                    )
                } else {
                    format!(
                        "Trang '{}' yêu cầu Đăng nhập / 2FA. Hãy đăng nhập 1 lần trên trình duyệt để lưu phiên vào Browser Profile rồi bấm Tiếp tục.",
                        obs.url
                    )
                };
                if let Ok(mut guard) = runtime.snapshot.lock() {
                    guard.status = "waiting_auth".to_string();
                    guard.current_step_label = "Tạm dừng: Chờ đăng nhập / CAPTCHA".to_string();
                    guard.auth_prompt_reason = Some(reason.clone());
                }
                runtime.auth_waiting_flag.store(true, Ordering::SeqCst);
                runtime.push_log(&app, "AUTH", &reason, &obs.url);
                let _ = app.emit("jh:auth-needed", &reason);
                runtime.emit_snapshot(&app);
                let _ = sidecar.call("focus_browser", json!({})).await;

                if !wait_while_paused_or_gated(&runtime).await {
                    break 'target_loop;
                }
                runtime.push_log(&app, "AUTH", "Người dùng đã xác nhận xử lý xong -> Tiếp tục quan sát trang.", &obs.url);
                continue;
            }

            // 3. THINK
            runtime.set_status(
                &app,
                "running",
                format!("[{}] Bước {step_idx}: AI đang suy luận bước tiếp theo...", target.name),
            );

            let decision = match decide_next_browser_step(
                &http_client,
                &cooldowns,
                &cfg,
                &target.name,
                &target.url,
                &obs,
                &recent_steps,
                &visited_urls,
            )
            .await
            {
                Ok(d) => d,
                Err(err) => {
                    runtime.push_log(&app, "ERROR", format!("AI Think lỗi: {err}"), &obs.url);
                    recent_steps.push(format!("Step {step_idx}: AI error: {err}"));
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    continue;
                }
            };

            runtime.push_log(
                &app,
                "THINK",
                format!(
                    "{} | Kiểm chứng bước trước: {}",
                    decision.observation_summary, decision.verification_of_previous_step
                ),
                &obs.url,
            );

            // Track JD Evaluation if present
            if let Some(ref eval) = decision.job_evaluation {
                let eval_key = format!("{}|{}", eval.url, eval.title);
                if let Ok(mut guard) = runtime.snapshot.lock() {
                    guard.current_job = Some(CurrentJobEval {
                        title: eval.title.clone(),
                        company: eval.company.clone(),
                        url: eval.url.clone(),
                        match_score: eval.match_score,
                        decision: eval.decision.clone(),
                        summary: eval.match_reasons.join(" · "),
                    });
                }
                if !visited_set.contains(&eval.url) && !eval.url.is_empty() {
                    visited_set.insert(eval.url.clone());
                    visited_urls.push(eval.url.clone());
                }

                let below_threshold = eval.match_score < cfg.min_match_score || eval.decision == "skip";
                if !skipped_eval_keys.contains(&eval_key) {
                    if below_threshold {
                        skipped_eval_keys.insert(eval_key);
                        runtime.push_log(
                            &app,
                            "VERIFY",
                            format!(
                                "Bỏ qua JD '{}' @ {} (Match {}% < ngưỡng {}%). Lý do: {}",
                                eval.title,
                                eval.company,
                                eval.match_score,
                                cfg.min_match_score,
                                eval.gap_warnings.join(", ")
                            ),
                            &obs.url,
                        );
                        if let Ok(mut guard) = runtime.snapshot.lock() {
                            guard.history.insert(
                                0,
                                JobHistoryItem {
                                    id: runtime.next_item_id("hist"),
                                    job_title: eval.title.clone(),
                                    company: eval.company.clone(),
                                    job_url: eval.url.clone(),
                                    match_score: eval.match_score,
                                    outcome: "rejected_low_match".to_string(),
                                    note: eval.gap_warnings.join("; "),
                                    timestamp: now_hms_string(),
                                },
                            );
                        }
                    } else {
                        skipped_eval_keys.insert(eval_key);
                        runtime.push_log(
                            &app,
                            "VERIFY",
                            format!(
                                "JD Phù hợp ({}%): '{}' @ {} -> Tiến hành ứng tuyển.",
                                eval.match_score, eval.title, eval.company
                            ),
                            &obs.url,
                        );
                    }
                }
                runtime.emit_snapshot(&app);
            }

            let action_type = decision.action.action_type.as_str();

            // 4. HANDLE SPECIAL GATES
            if action_type == "next_target" {
                runtime.push_log(
                    &app,
                    "PLAN",
                    format!(
                        "Chuyển sang nguồn tiếp theo: {}",
                        decision.action.reason.as_deref().unwrap_or("Hoàn tất nguồn hiện tại")
                    ),
                    &obs.url,
                );
                break;
            }

            if action_type == "pause_for_auth" {
                let reason = decision
                    .action
                    .reason
                    .clone()
                    .unwrap_or_else(|| "Cần đăng nhập / xác minh thủ công để tiếp tục.".to_string());
                if let Ok(mut guard) = runtime.snapshot.lock() {
                    guard.status = "waiting_auth".to_string();
                    guard.current_step_label = "Tạm dừng: Chờ đăng nhập / CAPTCHA".to_string();
                    guard.auth_prompt_reason = Some(reason.clone());
                }
                runtime.auth_waiting_flag.store(true, Ordering::SeqCst);
                runtime.push_log(&app, "AUTH", &reason, &obs.url);
                let _ = app.emit("jh:auth-needed", &reason);
                runtime.emit_snapshot(&app);
                let _ = sidecar.call("focus_browser", json!({})).await;

                if !wait_while_paused_or_gated(&runtime).await {
                    break 'target_loop;
                }
                continue;
            }

            if action_type == "ready_for_approval" {
                let item = build_pending_item(&runtime, &obs, &target.name, Some(&decision), None, None);
                approvals_count += 1;
                if !enter_approval_gate(&app, &runtime, item).await {
                    break 'target_loop;
                }
                recent_steps.push("User resolved approval gate; continue to next job.".to_string());
                if recent_steps.len() > 8 {
                    recent_steps.remove(0);
                }
                // After submitting/skipping one job, return to target search URL if still on confirmation page
                let _ = sidecar.call("navigate", json!({ "url": target.url })).await;
                continue;
            }

            // HARD RUST-SIDE PRE-SUBMIT GUARD ON CLICK
            if action_type == "click" {
                if let Some(el_id) = decision.action.element_id {
                    if let Some(el) = obs.elements.iter().find(|e| e.id == el_id) {
                        if el.is_explicit_final_submit
                            || (obs.has_application_form_context && el.is_submit_like)
                        {
                            let label = if el.text.is_empty() {
                                el.label.clone()
                            } else {
                                el.text.clone()
                            };
                            runtime.push_log(
                                &app,
                                "GATE",
                                format!(
                                    "Chốt chặn cứng đã chặn click nút nộp cuối cùng [{el_id}] '{label}' -> Đưa lên Bảng Chờ Duyệt."
                                ),
                                &obs.url,
                            );
                            let item = build_pending_item(
                                &runtime,
                                &obs,
                                &target.name,
                                Some(&decision),
                                Some(el_id),
                                Some(label),
                            );
                            approvals_count += 1;
                            if !enter_approval_gate(&app, &runtime, item).await {
                                break 'target_loop;
                            }
                            let _ = sidecar.call("navigate", json!({ "url": target.url })).await;
                            continue;
                        }
                    }
                }
            }

            // 5. ACT
            let action_desc = format!(
                "{} {}",
                action_type,
                decision
                    .action
                    .reason
                    .as_deref()
                    .unwrap_or("")
            );
            runtime.push_log(&app, "ACT", &action_desc, &obs.url);

            let act_payload = json!({
                "action": decision.action,
                "cvFilePath": cfg.profile.cv_file_path,
                "explicitUserApprovedSubmit": false, // ALWAYS FALSE in autonomous loop!
            });

            match sidecar.call("act", act_payload).await {
                Ok(res) => {
                    if res.get("blockedByPreSubmitGate").and_then(|v| v.as_bool()) == Some(true) {
                        let btn_text = res
                            .get("elementText")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Nộp hồ sơ")
                            .to_string();
                        let item = build_pending_item(
                            &runtime,
                            &obs,
                            &target.name,
                            Some(&decision),
                            decision.action.element_id,
                            Some(btn_text),
                        );
                        approvals_count += 1;
                        if !enter_approval_gate(&app, &runtime, item).await {
                            break 'target_loop;
                        }
                        let _ = sidecar.call("navigate", json!({ "url": target.url })).await;
                        continue;
                    }
                    let new_url = res
                        .get("newUrl")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&obs.url);
                    recent_steps.push(format!(
                        "Step {step_idx}: {action_type} -> OK (url={new_url})"
                    ));
                }
                Err(err) => {
                    runtime.push_log(&app, "ERROR", format!("Thao tác thất bại: {err}"), &obs.url);
                    recent_steps.push(format!(
                        "Step {step_idx}: {action_type} -> ERROR: {err}"
                    ));
                }
            }

            if recent_steps.len() > 8 {
                recent_steps.remove(0);
            }
        }
    }

    if runtime.stop_flag.load(Ordering::SeqCst) {
        runtime.set_status(&app, "idle", "Đã dừng theo yêu cầu người dùng.");
        runtime.push_log(&app, "PLAN", "Phiên Auto Job Hunter đã dừng khẩn cấp.", "");
    } else {
        runtime.set_status(&app, "completed", "Đã hoàn tất chu trình tìm việc.");
        runtime.push_log(&app, "PLAN", "Hoàn tất duyệt toàn bộ các nguồn mục tiêu.", "");
    }
}
