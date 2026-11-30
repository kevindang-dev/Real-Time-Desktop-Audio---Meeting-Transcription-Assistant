use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x08000000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomElement {
    pub id: u32,
    pub tag: String,
    pub role: String,
    #[serde(rename = "type")]
    pub input_type: String,
    pub text: String,
    pub label: String,
    pub placeholder: String,
    pub value: String,
    pub href: String,
    pub is_file_input: bool,
    pub is_submit_like: bool,
    pub is_explicit_final_submit: bool,
    pub options: Option<Vec<SelectOption>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectOption {
    pub value: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserTabInfo {
    pub index: usize,
    pub url: String,
    pub title: String,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageObservation {
    pub url: String,
    pub title: String,
    pub elements: Vec<DomElement>,
    pub visible_text: String,
    pub aria_snapshot: String,
    pub screenshot_b64: String,
    pub has_application_form_context: bool,
    pub captcha_detected: bool,
    pub login_wall_detected: bool,
    pub modal_detected: bool,
    pub tabs: Vec<BrowserTabInfo>,
}

struct SidecarProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

pub struct SidecarBridge {
    proc: Arc<Mutex<Option<SidecarProcess>>>,
    active_pid: Arc<AtomicU32>,
    req_counter: AtomicU64,
}

impl Default for SidecarBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl SidecarBridge {
    pub fn new() -> Self {
        Self {
            proc: Arc::new(Mutex::new(None)),
            active_pid: Arc::new(AtomicU32::new(0)),
            req_counter: AtomicU64::new(1),
        }
    }

    fn resolve_sidecar_script() -> Result<PathBuf, String> {
        let mut candidates: Vec<PathBuf> = Vec::new();

        // 1. Compile-time CARGO_MANIFEST_DIR (works in tauri dev & cargo run)
        candidates.push(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("job-hunter-sidecar")
                .join("operator.mjs"),
        );

        // 2. Relative to current executable
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                candidates.push(dir.join("job-hunter-sidecar").join("operator.mjs"));
                candidates.push(dir.join("resources").join("job-hunter-sidecar").join("operator.mjs"));
            }
        }

        // 3. Relative to current working directory
        if let Ok(cwd) = std::env::current_dir() {
            candidates.push(cwd.join("src-tauri").join("job-hunter-sidecar").join("operator.mjs"));
            candidates.push(cwd.join("job-hunter-sidecar").join("operator.mjs"));
        }

        for path in &candidates {
            if path.exists() {
                return Ok(path.clone());
            }
        }

        Err(format!(
            "Không tìm thấy sidecar operator.mjs. Đã kiểm tra: {:?}",
            candidates
        ))
    }

    fn spawn_if_needed(guard: &mut Option<SidecarProcess>, pid_slot: &AtomicU32) -> Result<(), String> {
        if let Some(existing) = guard.as_mut() {
            match existing.child.try_wait() {
                Ok(None) => return Ok(()), // Still running
                _ => {
                    *guard = None;
                    pid_slot.store(0, Ordering::SeqCst);
                }
            }
        }

        let script_path = Self::resolve_sidecar_script()?;
        let sidecar_dir = script_path
            .parent()
            .ok_or_else(|| "Đường dẫn sidecar không hợp lệ".to_string())?;

        if !sidecar_dir.join("node_modules").exists() {
            return Err(format!(
                "Thiếu thư mục node_modules trong '{}'. Vui lòng chạy `npm install` tại thư mục đó.",
                sidecar_dir.display()
            ));
        }

        let mut cmd = Command::new("node");
        cmd.arg(&script_path)
            .current_dir(sidecar_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());

        #[cfg(target_os = "windows")]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn().map_err(|e| {
            format!("Không thể khởi chạy Node.js sidecar (cần cài Node.js >= 18): {e}")
        })?;

        let pid = child.id();
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Không mở được stdin của sidecar".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Không mở được stdout của sidecar".to_string())?;

        pid_slot.store(pid, Ordering::SeqCst);
        *guard = Some(SidecarProcess {
            child,
            stdin,
            stdout: BufReader::new(stdout),
        });

        Ok(())
    }

    pub async fn call(&self, cmd_name: &str, params: Value) -> Result<Value, String> {
        let req_id = self.req_counter.fetch_add(1, Ordering::SeqCst);
        let payload = serde_json::json!({
            "id": req_id,
            "cmd": cmd_name,
            "params": params,
        });
        let line_to_send = format!("{}\n", payload);

        let proc_arc = Arc::clone(&self.proc);
        let pid_arc = Arc::clone(&self.active_pid);

        tokio::task::spawn_blocking(move || {
            let mut guard = proc_arc
                .lock()
                .map_err(|_| "Sidecar mutex poisoned".to_string())?;
            Self::spawn_if_needed(&mut guard, &pid_arc)?;

            let proc = guard
                .as_mut()
                .ok_or_else(|| "Sidecar chưa sẵn sàng".to_string())?;

            if let Err(e) = proc.stdin.write_all(line_to_send.as_bytes()) {
                *guard = None;
                pid_arc.store(0, Ordering::SeqCst);
                return Err(format!("Lỗi gửi lệnh tới sidecar: {e}"));
            }
            if let Err(e) = proc.stdin.flush() {
                *guard = None;
                pid_arc.store(0, Ordering::SeqCst);
                return Err(format!("Lỗi flush lệnh tới sidecar: {e}"));
            }

            loop {
                let mut line = String::new();
                let n = proc.stdout.read_line(&mut line).map_err(|e| {
                    format!("Lỗi đọc phản hồi từ sidecar: {e}")
                })?;
                if n == 0 {
                    *guard = None;
                    pid_arc.store(0, Ordering::SeqCst);
                    return Err("Sidecar process đã đóng kết nối bất ngờ.".to_string());
                }

                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }

                let parsed: Value = match serde_json::from_str(trimmed) {
                    Ok(v) => v,
                    Err(_) => continue,
                };

                // Skip async sidecar events while waiting for matching request id
                if parsed.get("event").is_some() && parsed.get("id").is_none() {
                    continue;
                }

                if parsed.get("id").and_then(|v| v.as_u64()) == Some(req_id) {
                    if parsed.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                        return Ok(parsed.get("result").cloned().unwrap_or(Value::Null));
                    } else {
                        let err = parsed
                            .get("error")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Lỗi không xác định từ Playwright sidecar");
                        return Err(err.to_string());
                    }
                }
            }
        })
        .await
        .map_err(|e| format!("Sidecar task join error: {e}"))?
    }

    pub fn force_kill(&self) {
        let pid = self.active_pid.swap(0, Ordering::SeqCst);
        if pid != 0 {
            #[cfg(target_os = "windows")]
            {
                let mut cmd = Command::new("taskkill");
                cmd.args(["/F", "/T", "/PID", &pid.to_string()]);
                cmd.creation_flags(CREATE_NO_WINDOW);
                let _ = cmd.output();
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = Command::new("kill").args(["-9", &pid.to_string()]).output();
            }
        }
        if let Ok(mut guard) = self.proc.try_lock() {
            if let Some(mut p) = guard.take() {
                let _ = p.child.kill();
            }
        }
    }
}

impl Drop for SidecarBridge {
    fn drop(&mut self) {
        self.force_kill();
    }
}
