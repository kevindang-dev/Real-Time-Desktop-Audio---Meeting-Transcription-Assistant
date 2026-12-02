use crate::ai::llm::{StreamDoneEvent, TelemetrySeed, TokenEvent};
use crate::ai::PipelineTelemetryEvent;
use crate::config::{sanitize_gemini_web_url, AppConfig, DEFAULT_GEMINI_WEB_PRIMING_PROMPT};
use crate::stealth::apply_capture_exclusion;
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

pub const GEMINI_WEB_LABEL: &str = "gemini_web";
pub const EVENT_WEB_CHUNK: &str = "gemini-web:chunk";
pub const EVENT_WEB_DONE: &str = "gemini-web:done";
pub const EVENT_WEB_ERROR: &str = "gemini-web:error";
pub const EVENT_WEB_RESOLVED_URL: &str = "gemini-web:resolved-url";

const RESPONSE_OVERALL_TIMEOUT: Duration = Duration::from_secs(90);
const PRIME_TIMEOUT: Duration = Duration::from_secs(30);

struct ActiveWebRequest {
    request_id: u64,
    generation_id: u64,
    started_at: Instant,
    telemetry_seed: TelemetrySeed,
    first_token_emitted: bool,
    emit_to_hud: bool,
    full_text: String,
    completion_tx: Option<oneshot::Sender<Result<String, String>>>,
}

pub struct GeminiWebState {
    request_counter: AtomicU64,
    active: Mutex<Option<ActiveWebRequest>>,
}

impl Default for GeminiWebState {
    fn default() -> Self {
        Self {
            request_counter: AtomicU64::new(0),
            active: Mutex::new(None),
        }
    }
}

/// Extract canonical Gemini conversation or Gem ID (e.g. `app/abc123` or `gem/xyz`).
/// Returns `None` for bare `https://gemini.google.com/app` or `/u/0/app`.
pub fn extract_gemini_conversation_id(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_fragment = trimmed.split('#').next().unwrap_or(trimmed);
    let without_query = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);
    let trimmed_slash = without_query.trim_end_matches('/');

    let path = if let Some(rest) = trimmed_slash.strip_prefix("https://gemini.google.com") {
        rest
    } else if let Some(rest) = trimmed_slash.strip_prefix("http://gemini.google.com") {
        rest
    } else {
        return None;
    };

    let mut segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() >= 2 && segments[0] == "u" && segments[1].chars().all(|c| c.is_ascii_digit()) {
        segments.drain(0..2);
    }

    match segments.as_slice() {
        ["app", id, ..] if !id.is_empty() && *id != "new" => Some(format!("app/{id}")),
        ["gem", id, ..] if !id.is_empty() => Some(format!("gem/{id}")),
        _ => None,
    }
}

/// Resolve the preferred URL to open or pre-warm: explicit conversation/gem URL in `gemini_web_url`,
/// or the persisted `gemini_web_primed_url` when `gemini_web_url` is the generic `/app` landing page.
pub fn effective_target_url(config: &AppConfig) -> String {
    let clean_url = sanitize_gemini_web_url(&config.gemini_web_url);
    if extract_gemini_conversation_id(&clean_url).is_some() {
        return clean_url;
    }
    let clean_primed = config.gemini_web_primed_url.trim();
    if !clean_primed.is_empty() && extract_gemini_conversation_id(clean_primed).is_some() {
        return sanitize_gemini_web_url(clean_primed);
    }
    clean_url
}

/// Check whether the current session is primed according to persisted config and active WebView URL.
pub fn is_session_primed(config: &AppConfig, active_url: Option<&str>) -> bool {
    if !config.gemini_web_primed {
        return false;
    }
    let primed_id = extract_gemini_conversation_id(&config.gemini_web_primed_url);
    let Some(cur_url) = active_url else {
        return true;
    };
    let cur_id = extract_gemini_conversation_id(cur_url);
    match (cur_id, primed_id) {
        (Some(c), Some(p)) => c == p,
        _ => true,
    }
}

/// Render the One-Time Master Priming Prompt from editable template + CV + response language.
pub fn render_master_priming_prompt(config: &AppConfig) -> String {
    let template = if config.gemini_web_priming_prompt.trim().is_empty() {
        DEFAULT_GEMINI_WEB_PRIMING_PROMPT
    } else {
        config.gemini_web_priming_prompt.as_str()
    };

    let lang_rule = if config.response_language == "Bilingual" {
        "Give the natural spoken English answer first, then add 1 short Vietnamese summary line at the end."
    } else {
        "Output EXCLUSIVELY in natural spoken English."
    };

    let cv_ctx: String = {
        let trimmed = config.personal_context.trim();
        if trimmed.is_empty() {
            "(No specific CV provided; answer from strong practical senior software engineering experience.)".to_string()
        } else {
            trimmed.chars().take(6000).collect()
        }
    };

    template
        .replace("{{LANGUAGE_RULE}}", lang_rule)
        .replace("{{CV_CONTEXT}}", &cv_ctx)
}

/// Live-interview prompt builder for Gemini Web: ALWAYS returns 100% raw question text only
/// (zero system prompt, zero CV, zero prefix/suffix wrappers).
pub fn build_gemini_web_prompt(question: Option<&str>) -> String {
    question.map(str::trim).unwrap_or("").to_string()
}

impl GeminiWebState {
    pub fn cancel_active(&self, app: &AppHandle) {
        if let Ok(mut guard) = self.active.lock() {
            if let Some(mut req) = guard.take() {
                if let Some(tx) = req.completion_tx.take() {
                    let _ = tx.send(Ok(String::new()));
                }
            }
        }
        if let Some(win) = app.get_webview_window(GEMINI_WEB_LABEL) {
            let _ = win.eval("if (typeof window.__svCleanup === 'function') { window.__svCleanup(true); }");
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
        let (gen_id, emit_to_hud, telemetry) = {
            let Ok(mut guard) = self.active.lock() else {
                return;
            };
            let Some(active) = guard.as_mut() else {
                return;
            };
            if active.request_id != request_id {
                return;
            }
            if active.emit_to_hud && generation_counter.load(Ordering::SeqCst) != active.generation_id
            {
                return;
            }
            active.full_text.push_str(&delta);
            let telemetry_opt = if active.emit_to_hud && !active.first_token_emitted {
                active.first_token_emitted = true;
                let llm_ttft_ms = active.started_at.elapsed().as_millis() as u64;
                let total_e2e_ms = active
                    .telemetry_seed
                    .vad_end_at
                    .map(|t| t.elapsed().as_millis() as u64)
                    .unwrap_or(active.telemetry_seed.stt_ms + llm_ttft_ms);
                Some(PipelineTelemetryEvent {
                    generation_id: active.generation_id,
                    stt_ms: active.telemetry_seed.stt_ms,
                    llm_ttft_ms,
                    total_e2e_ms,
                    stt_provider: active.telemetry_seed.stt_provider.clone(),
                    llm_provider: active.telemetry_seed.llm_provider.clone(),
                })
            } else {
                None
            };
            (active.generation_id, active.emit_to_hud, telemetry_opt)
        };

        if !emit_to_hud {
            return;
        }

        if let Some(tel) = telemetry {
            let _ = app.emit("pipeline:telemetry", tel);
        }

        let payload = TokenEvent {
            generation_id: gen_id,
            token: delta,
        };
        let _ = app.emit("llm-delta", &payload);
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

        if req.emit_to_hud && generation_counter.load(Ordering::SeqCst) == req.generation_id {
            if final_text.starts_with(&req.full_text) && final_text.len() > req.full_text.len() {
                let tail = final_text[req.full_text.len()..].to_string();
                if !tail.is_empty() {
                    if !req.first_token_emitted {
                        let total_e2e_ms = req
                            .telemetry_seed
                            .vad_end_at
                            .map(|t| t.elapsed().as_millis() as u64)
                            .unwrap_or(req.telemetry_seed.stt_ms + latency_ms);
                        let _ = app.emit(
                            "pipeline:telemetry",
                            PipelineTelemetryEvent {
                                generation_id: req.generation_id,
                                stt_ms: req.telemetry_seed.stt_ms,
                                llm_ttft_ms: latency_ms,
                                total_e2e_ms,
                                stt_provider: req.telemetry_seed.stt_provider.clone(),
                                llm_provider: req.telemetry_seed.llm_provider.clone(),
                            },
                        );
                    }
                    let tail_payload = TokenEvent {
                        generation_id: req.generation_id,
                        token: tail,
                    };
                    let _ = app.emit("llm-delta", &tail_payload);
                }
            }

            let done_payload = StreamDoneEvent {
                generation_id: req.generation_id,
                full_text: final_text.clone(),
                latency_ms,
            };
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

/// Pre-warm the hidden Gemini WebView window early so input box and session are ready before speech.
pub fn prewarm_gemini_web(app: &AppHandle, config: &AppConfig) {
    let target = effective_target_url(config);
    if let Ok((win, created)) = ensure_gemini_web_window(app, &target, false) {
        if !created {
            let _ = navigate_gemini_web_if_needed(app, &target);
        }
        let _ = win.eval("document.querySelector('rich-textarea div[contenteditable=\"true\"], div.ql-editor[contenteditable=\"true\"]');");
    }
}

/// Navigate only when the WebView is NOT already on the target conversation (never reloads an active chat).
pub fn navigate_gemini_web_if_needed(app: &AppHandle, target_url: &str) -> Result<bool, String> {
    let Some(win) = app.get_webview_window(GEMINI_WEB_LABEL) else {
        return Ok(false);
    };
    let clean_url = sanitize_gemini_web_url(target_url);
    let current = win.url().map(|u| u.to_string()).unwrap_or_default();

    if current.contains("accounts.google.com") {
        return Ok(false);
    }

    let cur_id = extract_gemini_conversation_id(&current);
    let tgt_id = extract_gemini_conversation_id(&clean_url);

    // Already inside the exact target conversation ID -> zero reload.
    if cur_id.is_some() && cur_id == tgt_id {
        return Ok(false);
    }

    // Config points to generic `/app` while WebView is already inside an open conversation -> don't wipe it!
    if tgt_id.is_none() && cur_id.is_some() {
        return Ok(false);
    }

    let norm_current = current.trim_end_matches('/');
    let norm_target = clean_url.trim_end_matches('/');
    if norm_current != norm_target && (tgt_id.is_some() || !current.contains("gemini.google.com")) {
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
    config: &AppConfig,
    visible: bool,
) -> Result<bool, String> {
    let target = effective_target_url(config);
    if visible {
        let (win, created) = ensure_gemini_web_window(app, &target, true)?;
        if !created {
            let _ = navigate_gemini_web_if_needed(app, &target);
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

pub fn current_gemini_web_url(app: &AppHandle) -> Option<String> {
    app.get_webview_window(GEMINI_WEB_LABEL)
        .and_then(|win| win.url().ok())
        .map(|u| u.to_string())
}

pub fn build_automation_script(
    request_id: u64,
    prompt: &str,
    attachment_b64: Option<&str>,
    attachment_mime: Option<&str>,
    wait_ready_ms: u64,
    target_chat_name: &str,
    expected_chat_id: Option<&str>,
    is_priming: bool,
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
    let chat_name_json =
        serde_json::to_string(target_chat_name.trim()).unwrap_or_else(|_| "\"\"".to_string());
    let expected_id_json = match expected_chat_id {
        Some(id) if !id.trim().is_empty() => {
            serde_json::to_string(id.trim()).unwrap_or_else(|_| "null".to_string())
        }
        _ => "null".to_string(),
    };
    let is_priming_js = if is_priming { "true" } else { "false" };

    format!(
        r#"(function() {{
  const REQUEST_ID = {request_id};
  const PROMPT = {prompt_json};
  const ATTACHMENT_B64 = {att_b64_json};
  const ATTACHMENT_MIME = {att_mime_json};
  const WAIT_READY_MS = {wait_ready_ms};
  const TARGET_CHAT_NAME = {chat_name_json};
  const EXPECTED_CHAT_ID = {expected_id_json};
  const IS_PRIMING = {is_priming_js};

  if (typeof window.__svCleanup === "function") {{
    try {{ window.__svCleanup(false); }} catch (_) {{}}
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
  const nextFrame = () => new Promise((resolve) => requestAnimationFrame(resolve));
  const norm = (s) => (s || "").replace(/\s+/g, " ").trim().toLowerCase();
  const hasConversationIdInUrl = (href) => /\/(?:u\/\d+\/)?(?:app|gem)\/[^/?#]+/.test(href || "");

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

  const findStopButton = () => {{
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
        if (isVisible(el)) return el;
      }}
    }}
    const stopIcons = document.querySelectorAll('mat-icon[fonticon="stop"], mat-icon[data-mat-icon-name="stop"]');
    for (const icon of stopIcons) {{
      const btn = icon.closest("button");
      if (btn && isVisible(btn)) return btn;
    }}
    return null;
  }};

  const isStopButtonVisible = () => Boolean(findStopButton());

  const isChatLoading = () => {{
    const spinnerSelectors = [
      'mat-spinner',
      'mat-progress-spinner',
      '[role="progressbar"]',
      '.loading-spinner',
      'loading-indicator'
    ];
    for (const sel of spinnerSelectors) {{
      const els = document.querySelectorAll(sel);
      for (const el of els) {{
        if (isVisible(el)) return true;
      }}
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

  const waitForInput = (timeoutMs) => {{
    const immediate = findInputBox();
    if (immediate) return Promise.resolve(immediate);
    return new Promise((resolve) => {{
      const deadline = Date.now() + timeoutMs;
      let settled = false;
      let observer = null;
      let pollId = null;

      const finish = (el) => {{
        if (settled) return;
        settled = true;
        if (observer) {{
          try {{ observer.disconnect(); }} catch (_) {{}}
        }}
        if (pollId) clearInterval(pollId);
        resolve(el);
      }};

      const check = () => {{
        if (window.__svActiveRequestId !== REQUEST_ID) {{
          finish(null);
          return;
        }}
        const el = findInputBox();
        if (el) {{
          finish(el);
        }} else if (Date.now() >= deadline) {{
          finish(null);
        }}
      }};

      if (document.body) {{
        observer = new MutationObserver(check);
        observer.observe(document.body, {{ childList: true, subtree: true }});
      }}
      pollId = setInterval(check, 20);
    }});
  }};

  const isAlreadyOnTargetChat = () => {{
    if (EXPECTED_CHAT_ID && location.href.includes(EXPECTED_CHAT_ID)) {{
      return true;
    }}
    const targetNorm = norm(TARGET_CHAT_NAME);
    if (!targetNorm) return false;

    const docTitle = norm(document.title);
    if (docTitle && docTitle !== "gemini" && docTitle !== "google gemini" && docTitle.includes(targetNorm)) {{
      return true;
    }}

    const titleSelectors = [
      '[data-test-id="conversation-title"]',
      '.conversation-title',
      'top-bar-actions .title',
      'a[aria-current="page"]',
      '[aria-selected="true"]'
    ];
    for (const sel of titleSelectors) {{
      const els = document.querySelectorAll(sel);
      for (const el of els) {{
        if (isVisible(el) && norm(el.textContent).includes(targetNorm)) {{
          return true;
        }}
      }}
    }}
    return false;
  }};

  const findSidebarChatItem = (targetNorm) => {{
    const selectors = [
      'a[href*="/app/"]',
      '[data-test-id="conversation"]',
      '.conversation-item',
      'conversations-list a',
      'conversations-list [role="button"]'
    ];
    for (const sel of selectors) {{
      const els = document.querySelectorAll(sel);
      for (const el of els) {{
        const txt = norm(el.textContent);
        if (txt === targetNorm || txt.startsWith(targetNorm)) {{
          return el;
        }}
      }}
    }}
    return null;
  }};

  // Constraint #1: Wait for `/app/<id>` URL switch AND stable chat history DOM before snapshotting prevResponseCount.
  const ensureTargetChatIfNeeded = async () => {{
    if (isAlreadyOnTargetChat()) return;
    const targetNorm = norm(TARGET_CHAT_NAME);
    if (!targetNorm) return;

    let item = findSidebarChatItem(targetNorm);
    if (!item) {{
      const menuSelectors = [
        'button[data-test-id="side-nav-menu-button"]',
        'button[aria-label*="Main menu"]',
        'button[aria-label*="Menu"]',
        'button[aria-label*="Trình đơn"]'
      ];
      let menuBtn = null;
      for (const sel of menuSelectors) {{
        const candidate = document.querySelector(sel);
        if (isVisible(candidate)) {{
          menuBtn = candidate;
          break;
        }}
      }}
      if (menuBtn) {{
        menuBtn.click();
        const openStart = Date.now();
        while (Date.now() - openStart < 700) {{
          if (window.__svActiveRequestId !== REQUEST_ID) return;
          item = findSidebarChatItem(targetNorm);
          if (item) break;
          await sleep(25);
        }}
      }}
    }}

    if (!item) return;

    const prevHref = location.href;
    item.click();

    // Wait for URL to transition to `/app/<id>` (or `/gem/<id>`).
    const urlStart = Date.now();
    while (Date.now() - urlStart < 4000) {{
      if (window.__svActiveRequestId !== REQUEST_ID) return;
      if (location.href !== prevHref && hasConversationIdInUrl(location.href)) break;
      await sleep(25);
    }}

    // Wait for history DOM to settle and spinners to disappear.
    let lastCount = -1;
    let stableSince = Date.now();
    const domStart = Date.now();
    while (Date.now() - domStart < 2500) {{
      if (window.__svActiveRequestId !== REQUEST_ID) return;
      const count = document.querySelectorAll("model-response, .model-response-text, message-content").length;
      const loading = isChatLoading();
      const inputReady = Boolean(findInputBox());
      if (count !== lastCount || loading) {{
        lastCount = count;
        stableSince = Date.now();
      }} else if (inputReady && !loading && (Date.now() - stableSince >= 120)) {{
        break;
      }}
      await sleep(30);
    }}
  }};

  const waitForStopCleared = async (maxMs = 250) => {{
    const stopBtn = findStopButton();
    if (!stopBtn) return;
    stopBtn.click();
    const start = Date.now();
    while (Date.now() - start < maxMs) {{
      if (window.__svActiveRequestId !== REQUEST_ID) return;
      await nextFrame();
      if (!isStopButtonVisible()) return;
    }}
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
        if (text.length > 0) {{
          document.execCommand("insertText", false, text);
        }} else {{
          document.execCommand("delete", false, null);
        }}
      }} catch (_) {{}}
      if (text.length > 0) {{
        const current = (inputEl.innerText || inputEl.textContent || "").trim();
        if (!current) {{
          inputEl.textContent = text;
        }}
      }}
    }}
    inputEl.dispatchEvent(new InputEvent("input", {{ bubbles: true, inputType: "insertText", data: text }}));
    inputEl.dispatchEvent(new Event("change", {{ bubbles: true }}));
  }};

  const waitSendEnabled = (maxMs = 180) => {{
    const immediate = findSendButton();
    if (immediate && !immediate.disabled && immediate.getAttribute("aria-disabled") !== "true") {{
      return Promise.resolve(immediate);
    }}
    return new Promise((resolve) => {{
      const deadline = Date.now() + maxMs;
      let done = false;
      const finish = (btn) => {{
        if (done) return;
        done = true;
        resolve(btn);
      }};
      const step = () => {{
        if (window.__svActiveRequestId !== REQUEST_ID) {{
          finish(null);
          return;
        }}
        const btn = findSendButton();
        if (btn && !btn.disabled && btn.getAttribute("aria-disabled") !== "true") {{
          finish(btn);
          return;
        }}
        if (Date.now() >= deadline) {{
          finish(null);
          return;
        }}
        requestAnimationFrame(step);
      }};
      requestAnimationFrame(step);
    }});
  }};

  const maybeEmitResolvedUrl = async (waitForId) => {{
    if (waitForId && !hasConversationIdInUrl(location.href)) {{
      const start = Date.now();
      while (Date.now() - start < 1500) {{
        if (hasConversationIdInUrl(location.href)) break;
        await sleep(25);
      }}
    }}
    if (hasConversationIdInUrl(location.href)) {{
      await emitBridge("{EVENT_WEB_RESOLVED_URL}", {{
        requestId: REQUEST_ID,
        url: location.href,
        isPriming: IS_PRIMING
      }});
    }}
  }};

  (async function run() {{
    if (!tauriEventEmit && !tauriInvoke) {{
      console.error("StealthVoice: Tauri event/IPC bridge unavailable on gemini_web");
      return;
    }}

    // Fast Override (Constraint #3): click Stop first if previous generation is still streaming.
    await waitForStopCleared(250);
    if (window.__svActiveRequestId !== REQUEST_ID) return;

    const initialInput = await waitForInput(WAIT_READY_MS);
    if (window.__svActiveRequestId !== REQUEST_ID) return;

    if (!initialInput) {{
      const onLogin = location.hostname.includes("accounts.google.com");
      const msg = onLogin
        ? "Gemini Web Pro chưa đăng nhập Google. Hãy vào Cài đặt -> Mở cửa sổ Gemini Web để đăng nhập."
        : "Không tìm thấy khung nhập chat trên Gemini Web. Hãy mở cửa sổ Gemini Web để kiểm tra đăng nhập hoặc tải lại trang.";
      await emitBridge("{EVENT_WEB_ERROR}", {{ requestId: REQUEST_ID, message: msg }});
      return;
    }}

    // Skip sidebar search if already in the target conversation; otherwise switch & wait for settled DOM.
    await ensureTargetChatIfNeeded();
    if (window.__svActiveRequestId !== REQUEST_ID) return;

    const inputEl = findInputBox() || await waitForInput(4000);
    if (window.__svActiveRequestId !== REQUEST_ID || !inputEl) return;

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
          await sleep(350);
        }} else {{
          await sleep(220);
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

    // Zero-Delay Input Injection in a single DOM step.
    insertPromptText(inputEl, PROMPT);
    await nextFrame();
    if (window.__svActiveRequestId !== REQUEST_ID) return;

    const sendBtn = await waitSendEnabled(180);
    if (window.__svActiveRequestId !== REQUEST_ID) return;

    // Constraint #3: Snapshot exact response count/nodes RIGHT AT submit time so only the new response streams.
    const modelNodesBeforeSend = document.querySelectorAll("model-response");
    const prevResponseCount = modelNodesBeforeSend.length;
    const initialModelResponses = new Set(modelNodesBeforeSend);
    const fallbackNodesBeforeSend = document.querySelectorAll(".model-response-text, message-content");
    const prevFallbackCount = fallbackNodesBeforeSend.length;
    const initialFallbackResponses = new Set(fallbackNodesBeforeSend);

    let emittedText = "";
    let lastObservedText = "";
    let lastChangeTime = Date.now();
    let sawGenerating = false;
    let finished = false;
    let lockedTargetNode = null;
    let rootObserver = null;
    let targetObserver = null;
    let pollTimer = null;
    let safetyTimer = null;
    let rafPending = false;

    const cleanup = (clickStop = false) => {{
      finished = true;
      if (clickStop) {{
        const sb = findStopButton();
        if (sb) {{
          try {{ sb.click(); }} catch (_) {{}}
        }}
      }}
      if (rootObserver) {{
        try {{ rootObserver.disconnect(); }} catch (_) {{}}
        rootObserver = null;
      }}
      if (targetObserver) {{
        try {{ targetObserver.disconnect(); }} catch (_) {{}}
        targetObserver = null;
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
      if (modelList.length > prevResponseCount) {{
        for (let i = modelList.length - 1; i >= prevResponseCount; i--) {{
          if (!initialModelResponses.has(modelList[i])) {{
            return modelList[i];
          }}
        }}
      }}
      const fallbackList = document.querySelectorAll(".model-response-text, message-content");
      if (fallbackList.length > prevFallbackCount) {{
        for (let i = fallbackList.length - 1; i >= prevFallbackCount; i--) {{
          if (!initialFallbackResponses.has(fallbackList[i])) {{
            return fallbackList[i];
          }}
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
      }} else if (forceFlush || currentText.length > emittedText.length + 2) {{
        const delta = currentText.length > emittedText.length
          ? currentText.slice(emittedText.length)
          : "";
        emittedText = currentText;
        if (delta.length > 0) {{
          emitBridge("{EVENT_WEB_CHUNK}", {{ requestId: REQUEST_ID, delta }});
        }}
      }}
    }};

    const finishSuccess = async (finalText) => {{
      cleanup(false);
      // Constraint #2: Ensure URL has `/app/<id>` before emitting resolved-url & done.
      await maybeEmitResolvedUrl(IS_PRIMING);
      await emitBridge("{EVENT_WEB_DONE}", {{
        requestId: REQUEST_ID,
        fullText: finalText
      }});
    }};

    const inspectDom = () => {{
      rafPending = false;
      if (finished || window.__svActiveRequestId !== REQUEST_ID) {{
        cleanup(false);
        return;
      }}
      const now = Date.now();
      const generating = isStopButtonVisible();
      if (generating) {{
        sawGenerating = true;
        lastChangeTime = now;
      }}

      const latestNode = lockedTargetNode || findLatestNewResponse();
      if (latestNode && latestNode !== lockedTargetNode) {{
        lockedTargetNode = latestNode;
        if (targetObserver) {{
          try {{ targetObserver.disconnect(); }} catch (_) {{}}
        }}
        targetObserver = new MutationObserver(() => scheduleInspect());
        targetObserver.observe(lockedTargetNode, {{
          childList: true,
          subtree: true,
          characterData: true
        }});
        if (rootObserver) {{
          try {{ rootObserver.disconnect(); }} catch (_) {{}}
          rootObserver = null;
        }}
      }}

      const currentText = extractResponseText(latestNode);
      if (currentText !== lastObservedText) {{
        lastObservedText = currentText;
        lastChangeTime = now;
        emitDeltaIfAny(currentText, false);
      }}

      const hasContent = currentText.trim().length > 0;
      if ((hasContent || sawGenerating) && !generating && hasContent && (now - lastChangeTime >= 150)) {{
        emitDeltaIfAny(currentText, true);
        finishSuccess(currentText);
      }}
    }};

    const scheduleInspect = () => {{
      if (finished || rafPending) return;
      rafPending = true;
      requestAnimationFrame(inspectDom);
    }};

    rootObserver = new MutationObserver(() => scheduleInspect());
    if (document.body) {{
      rootObserver.observe(document.body, {{
        childList: true,
        subtree: true
      }});
    }}

    if (sendBtn) {{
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

    if (!IS_PRIMING) {{
      maybeEmitResolvedUrl(false);
    }}

    pollTimer = setInterval(inspectDom, 150);
    safetyTimer = setTimeout(() => {{
      if (finished) return;
      if (lastObservedText.trim().length > 0) {{
        emitDeltaIfAny(lastObservedText, true);
        finishSuccess(lastObservedText);
      }} else {{
        cleanup(false);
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
        EVENT_WEB_RESOLVED_URL = EVENT_WEB_RESOLVED_URL,
    )
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_gemini_web_request(
    app: &AppHandle,
    web_state: &Arc<GeminiWebState>,
    config: &AppConfig,
    prompt: &str,
    attachment_b64: Option<&str>,
    attachment_mime: Option<&str>,
    generation_id: u64,
    active_generation_id: Arc<AtomicU64>,
    cancel_token: CancellationToken,
    telemetry_seed: TelemetrySeed,
    emit_to_hud: bool,
    is_priming: bool,
    timeout: Duration,
) -> Result<String, String> {
    let target_url = effective_target_url(config);
    let (win, created) = ensure_gemini_web_window(app, &target_url, false)?;
    let navigated = if !created {
        navigate_gemini_web_if_needed(app, &target_url).unwrap_or(false)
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
            telemetry_seed,
            first_token_emitted: false,
            emit_to_hud,
            full_text: String::new(),
            completion_tx: Some(tx),
        });
    }

    if cancel_token.is_cancelled()
        || (emit_to_hud && active_generation_id.load(Ordering::SeqCst) != generation_id)
    {
        web_state.cancel_active(app);
        return Ok(String::new());
    }

    let wait_ready_ms = if created || navigated { 15_000 } else { 4_000 };
    let expected_chat_id = extract_gemini_conversation_id(&target_url);
    let script = build_automation_script(
        request_id,
        prompt,
        attachment_b64,
        attachment_mime,
        wait_ready_ms,
        &config.gemini_web_chat_name,
        expected_chat_id.as_deref(),
        is_priming,
    );

    if let Err(e) = win.eval(&script) {
        web_state.handle_error(request_id, format!("Lỗi tiêm script vào Gemini Web: {e}"));
        return Err(format!("Lỗi tiêm script vào Gemini Web: {e}"));
    }

    tokio::select! {
        _ = cancel_token.cancelled() => {
            web_state.cancel_active(app);
            Ok(String::new())
        }
        res = tokio::time::timeout(timeout, rx) => {
            match res {
                Ok(Ok(Ok(text))) => Ok(text),
                Ok(Ok(Err(err))) => Err(err),
                Ok(Err(_)) => Err("Phiên Gemini Web đã bị hủy giữa chừng.".to_string()),
                Err(_) => {
                    web_state.cancel_active(app);
                    Err("Hết thời gian chờ phản hồi từ Gemini Web.".to_string())
                }
            }
        }
    }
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
    cancel_token: CancellationToken,
    telemetry_seed: TelemetrySeed,
) -> Result<String, String> {
    dispatch_gemini_web_request(
        app,
        web_state,
        config,
        prompt,
        attachment_b64,
        attachment_mime,
        generation_id,
        active_generation_id,
        cancel_token,
        telemetry_seed,
        true,
        false,
        RESPONSE_OVERALL_TIMEOUT + Duration::from_secs(5),
    )
    .await
}

pub async fn prime_gemini_web_session(
    app: &AppHandle,
    web_state: &Arc<GeminiWebState>,
    config: &AppConfig,
    active_generation_id: Arc<AtomicU64>,
) -> Result<(String, Option<String>), String> {
    let priming_prompt = render_master_priming_prompt(config);
    let cancel_token = CancellationToken::new();
    let telemetry_seed = TelemetrySeed {
        stt_ms: 0,
        vad_end_at: None,
        stt_provider: "prime".to_string(),
        llm_provider: "gemini_web".to_string(),
    };
    let reply = dispatch_gemini_web_request(
        app,
        web_state,
        config,
        &priming_prompt,
        None,
        None,
        0,
        active_generation_id,
        cancel_token,
        telemetry_seed,
        false,
        true,
        PRIME_TIMEOUT,
    )
    .await?;

    let resolved_url = current_gemini_web_url(app)
        .filter(|u| extract_gemini_conversation_id(u).is_some())
        .or_else(|| {
            let eff = effective_target_url(config);
            extract_gemini_conversation_id(&eff).map(|_| eff)
        });

    Ok((reply, resolved_url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_raw_question_only_with_zero_wrappers() {
        let q = build_gemini_web_prompt(Some("  How do you handle race conditions in PostgreSQL?  "));
        assert_eq!(q, "How do you handle race conditions in PostgreSQL?");
        assert!(!q.contains("Interviewer"));
        assert!(!q.contains("[SESSION CONTEXT"));
        assert_eq!(build_gemini_web_prompt(None), "");
    }

    #[test]
    fn extracts_conversation_id_from_standard_and_account_urls() {
        assert_eq!(
            extract_gemini_conversation_id("https://gemini.google.com/app"),
            None
        );
        assert_eq!(
            extract_gemini_conversation_id("https://gemini.google.com/u/0/app/"),
            None
        );
        assert_eq!(
            extract_gemini_conversation_id("https://gemini.google.com/app/abc123def?hl=en"),
            Some("app/abc123def".to_string())
        );
        assert_eq!(
            extract_gemini_conversation_id("https://gemini.google.com/u/1/app/abc123def#top"),
            Some("app/abc123def".to_string())
        );
        assert_eq!(
            extract_gemini_conversation_id("https://gemini.google.com/gem/my-gem-id"),
            Some("gem/my-gem-id".to_string())
        );
    }

    #[test]
    fn checks_persisted_primed_status_against_conversation_id() {
        let mut cfg = AppConfig::default();
        assert!(!is_session_primed(&cfg, None));

        cfg.gemini_web_primed = true;
        cfg.gemini_web_primed_url = "https://gemini.google.com/app/chat-ready-1".to_string();
        assert!(is_session_primed(
            &cfg,
            Some("https://gemini.google.com/u/0/app/chat-ready-1")
        ));
        assert!(!is_session_primed(
            &cfg,
            Some("https://gemini.google.com/app/other-chat-9")
        ));
        assert_eq!(
            effective_target_url(&cfg),
            "https://gemini.google.com/app/chat-ready-1"
        );
    }

    #[test]
    fn renders_master_priming_prompt_with_cv_and_ready_ack() {
        let mut cfg = AppConfig::default();
        cfg.personal_context = "6 yrs Rust and PostgreSQL".to_string();
        cfg.response_language = "Bilingual".to_string();
        let prompt = render_master_priming_prompt(&cfg);
        assert!(prompt.contains("ZERO-LATENCY INTERVIEW SKILL"));
        assert!(prompt.contains("HUMANIZER SKILL"));
        assert!(prompt.contains("6 yrs Rust and PostgreSQL"));
        assert!(prompt.contains("Vietnamese summary line"));
        assert!(prompt.trim_end().ends_with("READY."));
    }

    #[test]
    fn builds_automation_script_with_fast_override_and_constraints() {
        let script = build_automation_script(
            42,
            "Explain \"idempotency\"",
            Some("QUJD"),
            Some("image/jpeg"),
            4000,
            "interview copillot ready",
            Some("app/abc123"),
            false,
        );
        assert!(script.contains("const REQUEST_ID = 42;"));
        assert!(script.contains("waitForStopCleared"));
        assert!(script.contains("ensureTargetChatIfNeeded"));
        assert!(script.contains("prevResponseCount"));
        assert!(script.contains("maybeEmitResolvedUrl"));
        assert!(script.contains("MutationObserver"));
        assert!(script.contains("gemini-web:resolved-url"));
    }

    #[test]
    fn serializes_prompt_with_quotes_and_newlines_safely() {
        let script = build_automation_script(
            7,
            "line1\n\"line2\"",
            None,
            None,
            1000,
            "interview copillot ready",
            None,
            true,
        );
        assert!(script.contains(r#"line1\n\"line2\""#));
        assert!(script.contains("const IS_PRIMING = true;"));
    }
}
