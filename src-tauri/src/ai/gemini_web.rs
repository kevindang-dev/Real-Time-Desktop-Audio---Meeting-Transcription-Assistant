use crate::ai::llm::{build_system_prompt, StreamDoneEvent, TokenEvent};
use crate::config::{sanitize_gemini_web_url, AppConfig};
use crate::stealth::apply_capture_exclusion;
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tokio::sync::oneshot;

pub const GEMINI_WEB_LABEL: &str = "gemini_web";
pub const EVENT_WEB_CHUNK: &str = "gemini-web:chunk";
pub const EVENT_WEB_DONE: &str = "gemini-web:done";
pub const EVENT_WEB_ERROR: &str = "gemini-web:error";

const RESPONSE_OVERALL_TIMEOUT: Duration = Duration::from_secs(90);

struct ActiveWebRequest {
    request_id: u64,
    generation_id: u64,
    started_at: Instant,
    full_text: String,
    completion_tx: Option<oneshot::Sender<Result<String, String>>>,
}

pub struct GeminiWebState {
    request_counter: AtomicU64,
    active: Mutex<Option<ActiveWebRequest>>,
    /// Stores `(url | responseLanguage | personalContext)` once sent in the current Gemini Web chat
    /// so follow-up turns don't repeat the entire system/CV context and waste tokens.
    primed_signature: Mutex<Option<String>>,
}

impl Default for GeminiWebState {
    fn default() -> Self {
        Self {
            request_counter: AtomicU64::new(0),
            active: Mutex::new(None),
            primed_signature: Mutex::new(None),
        }
    }
}

pub fn context_signature(config: &AppConfig) -> String {
    format!(
        "{}|{}|{}",
        sanitize_gemini_web_url(&config.gemini_web_url).trim_end_matches('/'),
        config.response_language.trim(),
        config.personal_context.trim()
    )
}

impl GeminiWebState {
    pub fn should_include_context(&self, config: &AppConfig) -> bool {
        let sig = context_signature(config);
        let Ok(guard) = self.primed_signature.lock() else {
            return true;
        };
        guard.as_deref() != Some(sig.as_str())
    }

    pub fn mark_context_primed(&self, config: &AppConfig) {
        let sig = context_signature(config);
        if let Ok(mut guard) = self.primed_signature.lock() {
            *guard = Some(sig);
        }
    }

    pub fn reset_context(&self) {
        if let Ok(mut guard) = self.primed_signature.lock() {
            *guard = None;
        }
    }

    pub fn cancel_active(&self, app: &AppHandle) {
        if let Ok(mut guard) = self.active.lock() {
            if let Some(mut req) = guard.take() {
                if let Some(tx) = req.completion_tx.take() {
                    let _ = tx.send(Ok(String::new()));
                }
            }
        }
        if let Some(win) = app.get_webview_window(GEMINI_WEB_LABEL) {
            let _ = win.eval("if (typeof window.__svCleanup === 'function') { window.__svCleanup(); }");
        }
    }

    pub fn handle_chunk(
        &self,
        app: &AppHandle,
        generation_counter: &AtomicU64,
        request_id: u64,
        delta: String,
    ) {
        if delta.is_empty() {
            return;
        }
        let gen_id = {
            let Ok(mut guard) = self.active.lock() else {
                return;
            };
            let Some(active) = guard.as_mut() else {
                return;
            };
            if active.request_id != request_id {
                return;
            }
            if generation_counter.load(Ordering::SeqCst) != active.generation_id {
                return;
            }
            active.full_text.push_str(&delta);
            active.generation_id
        };

        let payload = TokenEvent {
            generation_id: gen_id,
            token: delta,
        };
        let _ = app.emit("llm-stream-chunk", &payload);
        let _ = app.emit("ai:token", &payload);
    }

    pub fn handle_done(
        &self,
        app: &AppHandle,
        generation_counter: &AtomicU64,
        request_id: u64,
        full_text_from_dom: String,
    ) {
        let completed = {
            let Ok(mut guard) = self.active.lock() else {
                return;
            };
            let Some(active) = guard.as_ref() else {
                return;
            };
            if active.request_id != request_id {
                return;
            }
            guard.take()
        };

        let Some(mut req) = completed else {
            return;
        };

        let final_text = if full_text_from_dom.trim().len() > req.full_text.trim().len() {
            full_text_from_dom
        } else if !req.full_text.trim().is_empty() {
            req.full_text.clone()
        } else {
            full_text_from_dom
        };
        let latency_ms = req.started_at.elapsed().as_millis() as u64;

        if generation_counter.load(Ordering::SeqCst) == req.generation_id {
            // If DOM finalized with extra tail characters not yet sent as chunk, emit them once.
            if final_text.starts_with(&req.full_text) && final_text.len() > req.full_text.len() {
                let tail = final_text[req.full_text.len()..].to_string();
                if !tail.is_empty() {
                    let tail_payload = TokenEvent {
                        generation_id: req.generation_id,
                        token: tail,
                    };
                    let _ = app.emit("llm-stream-chunk", &tail_payload);
                    let _ = app.emit("ai:token", &tail_payload);
                }
            }

            let done_payload = StreamDoneEvent {
                generation_id: req.generation_id,
                full_text: final_text.clone(),
                latency_ms,
            };
            let _ = app.emit("llm-stream-done", &done_payload);
            let _ = app.emit("ai:done", &done_payload);
        }

        if let Some(tx) = req.completion_tx.take() {
            let _ = tx.send(Ok(final_text));
        }
    }

    pub fn handle_error(&self, request_id: u64, message: String) {
        let failed = {
            let Ok(mut guard) = self.active.lock() else {
                return;
            };
            let Some(active) = guard.as_ref() else {
                return;
            };
            if active.request_id != request_id {
                return;
            }
            guard.take()
        };

        if let Some(mut req) = failed {
            if let Some(tx) = req.completion_tx.take() {
                let _ = tx.send(Err(message));
            }
        }
    }
}

fn gemini_web_profile_dir(app: &AppHandle) -> Result<std::path::PathBuf, String> {
    let base = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Không tìm thấy thư mục app data: {e}"))?;
    let dir = base.join("gemini_web_profile");
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Không thể tạo thư mục lưu phiên Gemini Web: {e}"))?;
    Ok(dir)
}

pub fn ensure_gemini_web_window(
    app: &AppHandle,
    target_url: &str,
    visible: bool,
) -> Result<(WebviewWindow, bool), String> {
    let clean_url = sanitize_gemini_web_url(target_url);
    let parsed_url = tauri::Url::parse(&clean_url)
        .map_err(|e| format!("URL Gemini Web không hợp lệ ({clean_url}): {e}"))?;

    if let Some(win) = app.get_webview_window(GEMINI_WEB_LABEL) {
        apply_capture_exclusion(&win);
        if visible {
            let _ = win.show();
            let _ = win.set_focus();
        }
        return Ok((win, false));
    }

    let profile_dir = gemini_web_profile_dir(app)?;
    let win = WebviewWindowBuilder::new(app, GEMINI_WEB_LABEL, WebviewUrl::External(parsed_url))
        .title("Gemini Web Pro — StealthVoice Copilot")
        .inner_size(1040.0, 760.0)
        .center()
        .data_directory(profile_dir)
        .visible(visible)
        .build()
        .map_err(|e| format!("Không thể khởi tạo cửa sổ Gemini Web: {e}"))?;

    apply_capture_exclusion(&win);
    if visible {
        let _ = win.set_focus();
    }
    Ok((win, true))
}

pub fn navigate_gemini_web_if_needed(app: &AppHandle, target_url: &str) -> Result<bool, String> {
    let Some(win) = app.get_webview_window(GEMINI_WEB_LABEL) else {
        return Ok(false);
    };
    let clean_url = sanitize_gemini_web_url(target_url);
    let current = win.url().map(|u| u.to_string()).unwrap_or_default();

    // Do not interrupt an active Google Sign-In flow on accounts.google.com.
    if current.contains("accounts.google.com") {
        return Ok(false);
    }

    let norm_current = current.trim_end_matches('/');
    let norm_target = clean_url.trim_end_matches('/');
    if norm_current != norm_target {
        let parsed = tauri::Url::parse(&clean_url)
            .map_err(|e| format!("URL Gemini Web không hợp lệ: {e}"))?;
        win.navigate(parsed)
            .map_err(|e| format!("Không thể chuyển URL Gemini Web: {e}"))?;
        return Ok(true);
    }
    Ok(false)
}

pub fn toggle_gemini_web_window_impl(
    app: &AppHandle,
    target_url: &str,
    visible: bool,
) -> Result<bool, String> {
    if visible {
        let (win, created) = ensure_gemini_web_window(app, target_url, true)?;
        if !created {
            let _ = navigate_gemini_web_if_needed(app, target_url);
        }
        apply_capture_exclusion(&win);
        let _ = win.show();
        let _ = win.set_focus();
        Ok(true)
    } else {
        if let Some(win) = app.get_webview_window(GEMINI_WEB_LABEL) {
            win.hide()
                .map_err(|e| format!("Không thể ẩn cửa sổ Gemini Web: {e}"))?;
        }
        Ok(false)
    }
}

pub fn build_gemini_web_prompt(
    config: &AppConfig,
    question: Option<&str>,
    has_image: bool,
    has_audio: bool,
    include_context: bool,
) -> String {
    let is_custom_gem = sanitize_gemini_web_url(&config.gemini_web_url).contains("/gem/");

    let core_task = match (
        question.map(str::trim).filter(|s| !s.is_empty()),
        has_image,
        has_audio,
    ) {
        (Some(q), true, _) => format!(
            "Interviewer asked: {q}\n(A screenshot of my current screen is attached. Answer directly as spoken words to read aloud.)"
        ),
        (Some(q), false, _) => format!("Interviewer asked: {q}"),
        (None, true, _) => {
            "Read the attached screenshot carefully (coding problem, MCQ, error, or technical prompt) and give the exact direct answer in natural spoken English to read aloud.".to_string()
        }
        (None, false, true) => {
            "Listen to the attached audio of the interviewer speaking, and immediately give the direct spoken English answer I should say aloud.".to_string()
        }
        (None, false, false) => "Please answer the current interview question.".to_string(),
    };

    if is_custom_gem {
        if config.response_language == "Bilingual" {
            return format!(
                "{core_task}\n(Answer in spoken English first, then 1 short Vietnamese summary line at the end.)"
            );
        }
        return core_task;
    }

    if !include_context {
        if config.response_language == "Bilingual" {
            return format!(
                "{core_task}\n(Follow the same spoken interview rules above: give a detailed answer for deep technical questions, English first then 1 short Vietnamese summary line.)"
            );
        }
        return core_task;
    }

    let sys = build_system_prompt(config);
    format!(
        "[SESSION CONTEXT — APPLY TO THIS AND ALL FOLLOWING QUESTIONS]\n{sys}\n\n[CURRENT QUESTION]\n{core_task}"
    )
}

pub fn build_automation_script(
    request_id: u64,
    prompt: &str,
    attachment_b64: Option<&str>,
    attachment_mime: Option<&str>,
    wait_ready_ms: u64,
) -> String {
    let prompt_json = serde_json::to_string(prompt).unwrap_or_else(|_| "\"\"".to_string());
    let att_b64_json = match attachment_b64 {
        Some(b64) if !b64.trim().is_empty() => {
            serde_json::to_string(b64).unwrap_or_else(|_| "null".to_string())
        }
        _ => "null".to_string(),
    };
    let att_mime_json = match attachment_mime {
        Some(m) if !m.trim().is_empty() => {
            serde_json::to_string(m).unwrap_or_else(|_| "\"image/jpeg\"".to_string())
        }
        _ => "\"image/jpeg\"".to_string(),
    };

    format!(
        r#"(function() {{
  const REQUEST_ID = {request_id};
  const PROMPT = {prompt_json};
  const ATTACHMENT_B64 = {att_b64_json};
  const ATTACHMENT_MIME = {att_mime_json};
  const WAIT_READY_MS = {wait_ready_ms};

  if (typeof window.__svCleanup === "function") {{
    try {{ window.__svCleanup(); }} catch (_) {{}}
  }}
  window.__svActiveRequestId = REQUEST_ID;

  const tauriEventEmit = window.__TAURI__ && window.__TAURI__.event && window.__TAURI__.event.emit;
  const tauriInvoke = window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke;

  const emitBridge = (eventName, payload) => {{
    if (tauriEventEmit) {{
      return tauriEventEmit(eventName, payload).catch((err) => {{
        console.error("StealthVoice event.emit error:", eventName, err);
      }});
    }}
    if (tauriInvoke) {{
      return tauriInvoke("plugin:event|emit", {{ event: eventName, payload }}).catch((err) => {{
        console.error("StealthVoice plugin:event|emit error:", eventName, err);
      }});
    }}
    return Promise.resolve();
  }};

  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

  const isVisible = (el) => {{
    if (!el) return false;
    const rect = el.getBoundingClientRect();
    return rect.width > 0 && rect.height > 0 && getComputedStyle(el).visibility !== "hidden";
  }};

  const findInputBox = () => {{
    const selectors = [
      'rich-textarea div[contenteditable="true"]',
      'div.ql-editor[contenteditable="true"]',
      '[role="textbox"][contenteditable="true"]',
      '[role="textbox"]',
      'textarea'
    ];
    for (const sel of selectors) {{
      const list = document.querySelectorAll(sel);
      for (const el of list) {{
        if (isVisible(el)) return el;
      }}
    }}
    return null;
  }};

  const findSendButton = () => {{
    const selectors = [
      'button[aria-label*="Send"]',
      'button[aria-label*="Gửi"]',
      'button.send-button',
      'button[data-mat-icon-name="send"]'
    ];
    for (const sel of selectors) {{
      const list = document.querySelectorAll(sel);
      for (const el of list) {{
        if (isVisible(el)) return el;
      }}
    }}
    return null;
  }};

  const isStopButtonVisible = () => {{
    const selectors = [
      'button[aria-label*="Stop"]',
      'button[aria-label*="Dừng"]',
      'button[aria-label*="Ngừng"]',
      'button[aria-label*="Cancel"]',
      'button[aria-label*="Hủy"]',
      'button.stop-button',
      'button[data-mat-icon-name="stop"]'
    ];
    for (const sel of selectors) {{
      const list = document.querySelectorAll(sel);
      for (const el of list) {{
        if (isVisible(el)) return true;
      }}
    }}
    const stopIcons = document.querySelectorAll('mat-icon[fonticon="stop"], mat-icon[data-mat-icon-name="stop"]');
    for (const icon of stopIcons) {{
      const btn = icon.closest("button");
      if (btn && isVisible(btn)) return true;
    }}
    return false;
  }};

  const extractResponseText = (node) => {{
    if (!node) return "";
    const preferred =
      node.querySelector('message-content .markdown') ||
      node.querySelector('.model-response-text .markdown') ||
      node.querySelector('.model-response-text') ||
      node.querySelector('message-content') ||
      node.querySelector('.markdown') ||
      node;
    const raw = (preferred.innerText !== undefined ? preferred.innerText : preferred.textContent) || "";
    return raw.replace(/\r\n/g, "\n").trimStart();
  }};

  const waitForInput = async (timeoutMs) => {{
    const start = Date.now();
    while (Date.now() - start < timeoutMs) {{
      if (window.__svActiveRequestId !== REQUEST_ID) return null;
      const el = findInputBox();
      if (el) return el;
      await sleep(200);
    }}
    return null;
  }};

  const base64ToFile = (b64, mime) => {{
    const binary = atob(b64);
    const bytes = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i++) {{
      bytes[i] = binary.charCodeAt(i);
    }}
    const ext = mime === "audio/wav" ? "wav" : "jpg";
    return new File([bytes], "capture." + ext, {{ type: mime }});
  }};

  const insertPromptText = (inputEl, text) => {{
    inputEl.focus();
    if (inputEl.tagName === "TEXTAREA" || inputEl.tagName === "INPUT") {{
      inputEl.value = text;
    }} else {{
      try {{
        document.execCommand("selectAll", false, null);
        document.execCommand("insertText", false, text);
      }} catch (_) {{}}
      const current = (inputEl.innerText || inputEl.textContent || "").trim();
      if (!current) {{
        inputEl.textContent = text;
      }}
    }}
    inputEl.dispatchEvent(new InputEvent("input", {{ bubbles: true, inputType: "insertText", data: text }}));
    inputEl.dispatchEvent(new Event("change", {{ bubbles: true }}));
  }};

  (async function run() {{
    if (!tauriEventEmit && !tauriInvoke) {{
      console.error("StealthVoice: Tauri event/IPC bridge unavailable on gemini_web");
      return;
    }}

    const inputEl = await waitForInput(WAIT_READY_MS);
    if (window.__svActiveRequestId !== REQUEST_ID) return;

    if (!inputEl) {{
      const onLogin = location.hostname.includes("accounts.google.com");
      const msg = onLogin
        ? "Gemini Web Pro chưa đăng nhập Google. Hãy vào Cài đặt -> Mở cửa sổ Gemini Web để đăng nhập."
        : "Không tìm thấy khung nhập chat trên Gemini Web. Hãy mở cửa sổ Gemini Web để kiểm tra đăng nhập hoặc tải lại trang.";
      await emitBridge("{EVENT_WEB_ERROR}", {{ requestId: REQUEST_ID, message: msg }});
      return;
    }}

    const initialModelResponses = new Set(document.querySelectorAll("model-response"));
    const initialFallbackResponses = new Set(document.querySelectorAll(".model-response-text, message-content"));

    if (ATTACHMENT_B64) {{
      try {{
        const file = base64ToFile(ATTACHMENT_B64, ATTACHMENT_MIME);
        const dt = new DataTransfer();
        dt.items.add(file);
        inputEl.focus();
        inputEl.dispatchEvent(new ClipboardEvent("paste", {{
          bubbles: true,
          cancelable: true,
          clipboardData: dt
        }}));
        if (ATTACHMENT_MIME.startsWith("audio/")) {{
          inputEl.dispatchEvent(new DragEvent("drop", {{
            bubbles: true,
            cancelable: true,
            dataTransfer: dt
          }}));
          await sleep(800);
        }} else {{
          await sleep(600);
        }}
      }} catch (err) {{
        await emitBridge("{EVENT_WEB_ERROR}", {{
          requestId: REQUEST_ID,
          message: "Không thể dán ảnh/âm thanh vào Gemini Web: " + String(err)
        }});
        return;
      }}
    }}

    if (window.__svActiveRequestId !== REQUEST_ID) return;

    insertPromptText(inputEl, PROMPT);
    await sleep(200);
    if (window.__svActiveRequestId !== REQUEST_ID) return;

    let sendBtn = null;
    for (let attempt = 0; attempt < 10; attempt++) {{
      sendBtn = findSendButton();
      if (sendBtn && !sendBtn.disabled && sendBtn.getAttribute("aria-disabled") !== "true") {{
        break;
      }}
      await sleep(100);
    }}

    if (sendBtn && !sendBtn.disabled && sendBtn.getAttribute("aria-disabled") !== "true") {{
      sendBtn.click();
    }} else {{
      inputEl.focus();
      inputEl.dispatchEvent(new KeyboardEvent("keydown", {{
        key: "Enter",
        code: "Enter",
        keyCode: 13,
        which: 13,
        bubbles: true
      }}));
    }}

    let emittedText = "";
    let lastObservedText = "";
    let lastChangeTime = Date.now();
    let sawGenerating = false;
    let finished = false;
    let observer = null;
    let pollTimer = null;
    let safetyTimer = null;

    const cleanup = () => {{
      finished = true;
      if (observer) {{
        try {{ observer.disconnect(); }} catch (_) {{}}
        observer = null;
      }}
      if (pollTimer) {{
        clearInterval(pollTimer);
        pollTimer = null;
      }}
      if (safetyTimer) {{
        clearTimeout(safetyTimer);
        safetyTimer = null;
      }}
    }};
    window.__svCleanup = cleanup;

    const findLatestNewResponse = () => {{
      const modelList = document.querySelectorAll("model-response");
      for (let i = modelList.length - 1; i >= 0; i--) {{
        if (!initialModelResponses.has(modelList[i])) {{
          return modelList[i];
        }}
      }}
      const fallbackList = document.querySelectorAll(".model-response-text, message-content");
      for (let i = fallbackList.length - 1; i >= 0; i--) {{
        if (!initialFallbackResponses.has(fallbackList[i])) {{
          return fallbackList[i];
        }}
      }}
      return null;
    }};

    const emitDeltaIfAny = (currentText, forceFlush = false) => {{
      if (!currentText) return;
      if (currentText.startsWith(emittedText)) {{
        const delta = currentText.slice(emittedText.length);
        if (delta.length > 0) {{
          emittedText = currentText;
          emitBridge("{EVENT_WEB_CHUNK}", {{ requestId: REQUEST_ID, delta }});
        }}
      }} else if (forceFlush || currentText.length > emittedText.length + 4) {{
        const delta = currentText.length > emittedText.length
          ? currentText.slice(emittedText.length)
          : "";
        emittedText = currentText;
        if (delta.length > 0) {{
          emitBridge("{EVENT_WEB_CHUNK}", {{ requestId: REQUEST_ID, delta }});
        }}
      }}
    }};

    let lastTick = 0;
    const inspectDom = () => {{
      if (finished || window.__svActiveRequestId !== REQUEST_ID) {{
        cleanup();
        return;
      }}
      const now = Date.now();
      const generating = isStopButtonVisible();
      if (generating) {{
        sawGenerating = true;
        lastChangeTime = now;
      }}

      const latestNode = findLatestNewResponse();
      const currentText = extractResponseText(latestNode);
      if (currentText !== lastObservedText) {{
        lastObservedText = currentText;
        lastChangeTime = now;
      }}

      if (now - lastTick >= 150) {{
        lastTick = now;
        emitDeltaIfAny(currentText, false);
      }}

      const hasContent = currentText.trim().length > 0;
      if ((hasContent || sawGenerating) && !generating && hasContent && (now - lastChangeTime >= 800)) {{
        emitDeltaIfAny(currentText, true);
        cleanup();
        emitBridge("{EVENT_WEB_DONE}", {{
          requestId: REQUEST_ID,
          fullText: currentText
        }});
      }}
    }};

    observer = new MutationObserver(() => {{
      if (!finished) inspectDom();
    }});
    if (document.body) {{
      observer.observe(document.body, {{
        childList: true,
        subtree: true,
        characterData: true
      }});
    }}

    pollTimer = setInterval(inspectDom, 150);
    safetyTimer = setTimeout(() => {{
      if (finished) return;
      cleanup();
      if (lastObservedText.trim().length > 0) {{
        emitDeltaIfAny(lastObservedText, true);
        emitBridge("{EVENT_WEB_DONE}", {{
          requestId: REQUEST_ID,
          fullText: lastObservedText
        }});
      }} else {{
        emitBridge("{EVENT_WEB_ERROR}", {{
          requestId: REQUEST_ID,
          message: "Gemini Web phản hồi quá lâu (>90s). Hãy kiểm tra cửa sổ Gemini Web."
        }});
      }}
    }}, 90000);
  }})();
}})();"#,
        EVENT_WEB_ERROR = EVENT_WEB_ERROR,
        EVENT_WEB_CHUNK = EVENT_WEB_CHUNK,
        EVENT_WEB_DONE = EVENT_WEB_DONE,
    )
}

#[allow(clippy::too_many_arguments)]
pub async fn ask_gemini_web(
    app: &AppHandle,
    web_state: &Arc<GeminiWebState>,
    config: &AppConfig,
    prompt: &str,
    attachment_b64: Option<&str>,
    attachment_mime: Option<&str>,
    generation_id: u64,
    active_generation_id: Arc<AtomicU64>,
) -> Result<String, String> {
    let (win, created) = ensure_gemini_web_window(app, &config.gemini_web_url, false)?;
    let navigated = if !created {
        navigate_gemini_web_if_needed(app, &config.gemini_web_url).unwrap_or(false)
    } else {
        false
    };

    let request_id = web_state.request_counter.fetch_add(1, Ordering::SeqCst) + 1;
    let (tx, rx) = oneshot::channel::<Result<String, String>>();

    {
        let mut guard = web_state
            .active
            .lock()
            .map_err(|_| "GeminiWeb state lock poisoned".to_string())?;
        if let Some(mut prev) = guard.take() {
            if let Some(prev_tx) = prev.completion_tx.take() {
                let _ = prev_tx.send(Ok(String::new()));
            }
        }
        *guard = Some(ActiveWebRequest {
            request_id,
            generation_id,
            started_at: Instant::now(),
            full_text: String::new(),
            completion_tx: Some(tx),
        });
    }

    if created || navigated {
        // Give a freshly opened or navigated WebView a brief head start to initialize Gemini.
        tokio::time::sleep(Duration::from_millis(1200)).await;
    }

    if active_generation_id.load(Ordering::SeqCst) != generation_id {
        web_state.cancel_active(app);
        return Ok(String::new());
    }

    let wait_ready_ms = if created || navigated { 15_000 } else { 5_000 };
    let script = build_automation_script(
        request_id,
        prompt,
        attachment_b64,
        attachment_mime,
        wait_ready_ms,
    );

    if let Err(e) = win.eval(&script) {
        web_state.handle_error(request_id, format!("Lỗi tiêm script vào Gemini Web: {e}"));
        return Err(format!("Lỗi tiêm script vào Gemini Web: {e}"));
    }

    match tokio::time::timeout(RESPONSE_OVERALL_TIMEOUT + Duration::from_secs(5), rx).await {
        Ok(Ok(Ok(text))) => Ok(text),
        Ok(Ok(Err(err))) => Err(err),
        Ok(Err(_)) => Err("Phiên Gemini Web đã bị hủy giữa chừng.".to_string()),
        Err(_) => {
            web_state.cancel_active(app);
            Err("Hết thời gian chờ phản hồi từ Gemini Web.".to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_clean_gem_prompt_without_bloating_custom_gem_instructions() {
        let mut cfg = AppConfig::default();
        cfg.gemini_web_url = "https://gemini.google.com/gem/my-interview-gem".to_string();
        let prompt =
            build_gemini_web_prompt(&cfg, Some("Explain Raft consensus"), false, false, true);
        assert_eq!(prompt, "Interviewer asked: Explain Raft consensus");
        assert!(!prompt.contains("[SESSION CONTEXT"));
    }

    #[test]
    fn includes_context_only_when_not_yet_primed_in_session() {
        let mut cfg = AppConfig::default();
        cfg.personal_context = "6 yrs Rust/Go backend".to_string();
        let state = GeminiWebState::default();

        assert!(state.should_include_context(&cfg));
        let first = build_gemini_web_prompt(&cfg, Some("What is Redis?"), false, false, true);
        assert!(first.contains("[SESSION CONTEXT"));
        assert!(first.contains("6 yrs Rust/Go backend"));
        assert!(first.contains("Interviewer asked: What is Redis?"));

        state.mark_context_primed(&cfg);
        assert!(!state.should_include_context(&cfg));
        let second =
            build_gemini_web_prompt(&cfg, Some("How does Raft work?"), false, false, false);
        assert!(!second.contains("[SESSION CONTEXT"));
        assert!(!second.contains("6 yrs Rust/Go backend"));
        assert_eq!(second, "Interviewer asked: How does Raft work?");

        // Changing CV context invalidates the primed signature
        cfg.personal_context = "7 yrs Rust/K8s".to_string();
        assert!(state.should_include_context(&cfg));
    }

    #[test]
    fn builds_automation_script_using_allowed_event_emit_bridge() {
        let script = build_automation_script(
            42,
            "Explain \"idempotency\"",
            Some("QUJD"),
            Some("image/jpeg"),
            5000,
        );
        assert!(script.contains("const REQUEST_ID = 42;"));
        assert!(script.contains(r#"rich-textarea div[contenteditable="true"]"#));
        assert!(script.contains(r#"div.ql-editor[contenteditable="true"]"#));
        assert!(script.contains("ClipboardEvent"));
        assert!(script.contains("MutationObserver"));
        assert!(script.contains("gemini-web:chunk"));
        assert!(script.contains("gemini-web:done"));
        assert!(script.contains("event.emit"));
    }

    #[test]
    fn serializes_prompt_with_quotes_and_newlines_safely() {
        let script = build_automation_script(7, "line1\n\"line2\"", None, None, 1000);
        assert!(script.contains(r#"line1\n\"line2\""#));
    }
}
