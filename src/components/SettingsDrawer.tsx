import React, { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  DEFAULT_GEMINI_WEB_PRIMING_PROMPT,
  type AppConfig,
  type AudioDeviceInfo,
  type ConnectionMode,
  type GeminiWebSessionStatus,
  type LlmProvider,
  type StealthStatus,
  type SttProvider,
} from "../types";

interface SettingsDrawerProps {
  config: AppConfig;
  devices: AudioDeviceInfo[];
  selectedDevice: string;
  stealth: StealthStatus | null;
  sessionStatus: GeminiWebSessionStatus | null;
  primingSession: boolean;
  onPrimeSession: () => Promise<void>;
  onSelectDevice: (name: string) => void;
  onSave: (next: AppConfig) => Promise<void>;
  onClose: () => void;
  onRunDemo: () => void;
}

const LLM_PRESETS = [
  { id: "gemini-2.5-flash", label: "Gemini 2.5 Flash (TTFT cực thấp - thinkingBudget=0)" },
  { id: "gemini-2.5-flash-lite", label: "Gemini 2.5 Flash-Lite (Siêu nhẹ, phản hồi tức thì)" },
  { id: "llama-3.3-70b-versatile", label: "Groq Llama 3.3 70B Versatile (Ultra-low TTFT)" },
  { id: "gpt-4o-mini", label: "OpenAI GPT-4o Mini (Nhanh, ổn định)" },
  { id: "gemini-3.5-flash-lite", label: "Gemini 3.5 Flash-Lite (Siêu nhanh)" },
  { id: "gemini-3.6-flash", label: "Gemini 3.6 Flash (Nhanh, ổn định)" },
  { id: "gemini-4-hydrogen", label: "Gemini 4 Hydrogen (Cân bằng)" },
];

const STT_PRESETS = [
  { id: "gemini-2.5-flash-lite", label: "Gemini 2.5 Flash-Lite (HTTP STT nhanh)" },
  { id: "gemini-3.5-transcribe", label: "Gemini 3.5 Transcribe (Chuyên STT)" },
  { id: "whisper-large-v3-turbo", label: "Groq Whisper Large v3 Turbo (HTTP siêu nhanh)" },
  { id: "whisper-1", label: "OpenAI Whisper-1 (HTTP)" },
];

export const SettingsDrawer: React.FC<SettingsDrawerProps> = ({
  config,
  devices,
  selectedDevice,
  stealth,
  sessionStatus,
  primingSession,
  onPrimeSession,
  onSelectDevice,
  onSave,
  onClose,
  onRunDemo,
}) => {
  const [draft, setDraft] = useState<AppConfig>(config);
  const [jargonInput, setJargonInput] = useState(
    config.customJargon.join(", ")
  );
  const [saving, setSaving] = useState(false);
  const [togglingWeb, setTogglingWeb] = useState(false);
  const [togglingPrimed, setTogglingPrimed] = useState(false);
  const [webStatusMsg, setWebStatusMsg] = useState<string | null>(null);
  const [saveError, setSaveError] = useState<string | null>(null);

  useEffect(() => {
    setDraft((prev) => ({
      ...prev,
      geminiWebPrimed: config.geminiWebPrimed,
      geminiWebPrimedUrl: config.geminiWebPrimedUrl,
    }));
  }, [config.geminiWebPrimed, config.geminiWebPrimedUrl]);

  const isPresetLlm = LLM_PRESETS.some((p) => p.id === draft.llmModel);
  const isPresetStt = STT_PRESETS.some((p) => p.id === draft.sttModel);
  const isPrimed = sessionStatus ? sessionStatus.primed : draft.geminiWebPrimed;

  const buildNormalizedConfig = (): AppConfig => {
    const parsedJargon = jargonInput
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean);
    return {
      ...draft,
      geminiWebUrl:
        draft.geminiWebUrl.trim() || "https://gemini.google.com/app",
      geminiWebChatName:
        draft.geminiWebChatName.trim() || "interview copillot ready",
      geminiWebPrimingPrompt:
        draft.geminiWebPrimingPrompt.trim() ||
        DEFAULT_GEMINI_WEB_PRIMING_PROMPT,
      sttModel: draft.sttModel.trim() || "gemini-2.5-flash-lite",
      llmModel: draft.llmModel.trim() || "gemini-2.5-flash",
      geminiApiKey: draft.geminiApiKey.trim(),
      deepgramApiKey: draft.deepgramApiKey.trim(),
      groqApiKey: draft.groqApiKey.trim(),
      openaiApiKey: draft.openaiApiKey.trim(),
      customJargon: parsedJargon,
    };
  };

  const handlePrimeFromSettings = async () => {
    setWebStatusMsg(null);
    setSaveError(null);
    try {
      const normalized = buildNormalizedConfig();
      setDraft(normalized);
      await onSave(normalized);
      await onPrimeSession();
      setWebStatusMsg(
        "Đã nạp Master Priming Prompt 1 lần thành công. Từ giờ câu hỏi sẽ gửi trần 100%."
      );
    } catch (err) {
      setWebStatusMsg(`Lỗi khi nạp luật: ${String(err)}`);
    }
  };

  const handleToggleManualPrimed = async () => {
    setWebStatusMsg(null);
    setSaveError(null);
    setTogglingPrimed(true);
    try {
      const next = !isPrimed;
      const updatedStatus = await invoke<GeminiWebSessionStatus>(
        "set_gemini_web_primed",
        { primed: next }
      );
      setDraft((prev) => ({
        ...prev,
        geminiWebPrimed: updatedStatus.primed,
        geminiWebPrimedUrl: updatedStatus.primedUrl,
      }));
      setWebStatusMsg(
        updatedStatus.primed
          ? "Đã đánh dấu cuộc trò chuyện là Đã nạp sẵn (Session: Primed ✓)."
          : "Đã đặt lại trạng thái về Chưa nạp luật."
      );
    } catch (err) {
      setWebStatusMsg(`Không thể cập nhật trạng thái Primed: ${String(err)}`);
    } finally {
      setTogglingPrimed(false);
    }
  };

  const handleToggleGeminiWeb = async (visible: boolean) => {
    setWebStatusMsg(null);
    setSaveError(null);
    setTogglingWeb(true);
    try {
      const normalizedUrl =
        draft.geminiWebUrl.trim() || "https://gemini.google.com/app";
      const nextDraft: AppConfig = {
        ...draft,
        geminiWebUrl: normalizedUrl,
      };
      setDraft(nextDraft);
      await onSave(nextDraft);
      await invoke<boolean>("toggle_gemini_web_window", { visible });
      setWebStatusMsg(
        visible
          ? "Đã mở cửa sổ Gemini Web (đã bật chống quay/chụp màn hình). Hãy đăng nhập nếu cần rồi bấm Ẩn hoặc đóng cửa sổ."
          : "Đã ẩn cửa sổ Gemini Web để chạy ngầm."
      );
    } catch (err) {
      setWebStatusMsg(`Không thể thao tác cửa sổ Gemini Web: ${String(err)}`);
    } finally {
      setTogglingWeb(false);
    }
  };

  const handleCvUpload = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    if (!file) return;
    const text = await file.text();
    setDraft((prev) => ({
      ...prev,
      personalContext: text.slice(0, 12000),
    }));
  };

  const handleSave = async () => {
    setSaving(true);
    setSaveError(null);
    try {
      await onSave(buildNormalizedConfig());
      onClose();
    } catch (err) {
      setSaveError(`Không thể lưu cài đặt: ${String(err)}`);
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="settings-panel">
      <div className="settings-section">
        <h3>Trạng thái Tàng hình Chia sẻ Màn hình</h3>
        <div style={{ fontSize: 11, color: "#cbd5e1", lineHeight: 1.45 }}>
          <div>
            Chống quay/chụp màn hình:{" "}
            <strong
              style={{
                color: stealth?.captureExcluded ? "#34d399" : "#fbbf24",
              }}
            >
              {stealth?.captureExcluded ? "ĐANG BẬT (Vô hình)" : "CHƯA XÁC MINH"}
            </strong>
          </div>
          <div>
            Ẩn Taskbar &amp; Alt+Tab:{" "}
            <strong>{stealth?.toolWindowApplied ? "CÓ" : "KHÔNG"}</strong> ·{" "}
            {stealth?.detail ?? "Đang khởi tạo"}
          </div>
        </div>
      </div>

      <div className="settings-section">
        <h3>Nghe &amp; Ra Chữ Thời Gian Thực (Streaming STT)</h3>
        <div className="settings-grid">
          <div className="field-group">
            <label>Nguồn STT ưu tiên</label>
            <select
              value={draft.sttProvider}
              onChange={(e) =>
                setDraft({
                  ...draft,
                  sttProvider: e.target.value as SttProvider,
                })
              }
            >
              <option value="auto">Tự động (Ưu tiên Deepgram WS → Groq → Gemini)</option>
              <option value="deepgram_ws">Deepgram WebSocket (Ra chữ tức thì)</option>
              <option value="groq_whisper">Groq Whisper HTTP (Siêu nhanh)</option>
              <option value="openai_whisper">OpenAI Whisper HTTP</option>
              <option value="gemini_stt">Gemini REST STT (Fallback)</option>
            </select>
          </div>
          <div className="field-group">
            <label>Deepgram Model</label>
            <select
              value={draft.deepgramModel}
              onChange={(e) =>
                setDraft({
                  ...draft,
                  deepgramModel: e.target.value as "nova-3" | "nova-2",
                })
              }
            >
              <option value="nova-3">Nova-3 (Chính xác &amp; Nhanh nhất)</option>
              <option value="nova-2">Nova-2 (Ổn định)</option>
            </select>
          </div>
        </div>

        <div className="field-group">
          <label>
            Deepgram API Key (Streaming WebSocket PCM16 - Ưu tiên số 1)
          </label>
          <input
            type="password"
            placeholder="Token Deepgram (hiện chữ ngay lúc người nói đang nói)..."
            value={draft.deepgramApiKey}
            onChange={(e) =>
              setDraft({ ...draft, deepgramApiKey: e.target.value })
            }
          />
        </div>

        <div className="settings-grid">
          <div className="field-group">
            <label>Groq API Key (Whisper / Llama 3.3)</label>
            <input
              type="password"
              placeholder="gsk_..."
              value={draft.groqApiKey}
              onChange={(e) =>
                setDraft({ ...draft, groqApiKey: e.target.value })
              }
            />
          </div>
          <div className="field-group">
            <label>OpenAI API Key (Whisper-1 / GPT-4o-mini)</label>
            <input
              type="password"
              placeholder="sk-..."
              value={draft.openaiApiKey}
              onChange={(e) =>
                setDraft({ ...draft, openaiApiKey: e.target.value })
              }
            />
          </div>
        </div>
      </div>

      <div className="settings-section">
        <h3>Chế độ Trả lời AI (LLM)</h3>
        <div className="mode-selector">
          <label
            className={`mode-option ${
              draft.connectionMode === "gemini_web" ? "selected" : ""
            }`}
          >
            <input
              type="radio"
              name="connectionMode"
              value="gemini_web"
              checked={draft.connectionMode === "gemini_web"}
              onChange={() =>
                setDraft({
                  ...draft,
                  connectionMode: "gemini_web" as ConnectionMode,
                })
              }
            />
            <div>
              <strong>
                Gemini Web Pro{" "}
                <span className="mode-badge">Pre-warmed</span>
              </strong>
              <div className="settings-hint">
                Dùng gói Pro không giới hạn qua WebView ngầm + MutationObserver &lt;50ms.
              </div>
            </div>
          </label>

          <label
            className={`mode-option ${
              draft.connectionMode === "api_key" ? "selected" : ""
            }`}
          >
            <input
              type="radio"
              name="connectionMode"
              value="api_key"
              checked={draft.connectionMode === "api_key"}
              onChange={() =>
                setDraft({
                  ...draft,
                  connectionMode: "api_key" as ConnectionMode,
                })
              }
            />
            <div>
              <strong>API Key Trực tiếp (SSE Streaming TTFT &lt;800ms)</strong>
              <div className="settings-hint">
                Gọi thẳng Gemini 2.5 Flash (tắt thinking), Groq Llama 3.3, hoặc OpenAI GPT-4o-mini.
              </div>
            </div>
          </label>
        </div>

        {draft.connectionMode === "gemini_web" ? (
          <>
            <div className="settings-grid">
              <div className="field-group">
                <label>Link Gem hoặc Gemini URL</label>
                <input
                  type="url"
                  placeholder="https://gemini.google.com/app"
                  value={draft.geminiWebUrl}
                  onChange={(e) =>
                    setDraft({ ...draft, geminiWebUrl: e.target.value })
                  }
                />
              </div>
              <div className="field-group">
                <label>Tên cuộc trò chuyện cố định</label>
                <input
                  type="text"
                  placeholder="interview copillot ready"
                  value={draft.geminiWebChatName}
                  onChange={(e) =>
                    setDraft({ ...draft, geminiWebChatName: e.target.value })
                  }
                />
              </div>
            </div>

            <div className="gemini-prime-box">
              <div className="gemini-prime-header">
                <span
                  className={`hud-prime-pill ${
                    isPrimed ? "primed" : "unprimed"
                  }`}
                >
                  {isPrimed ? "Session: Primed ✓" : "Chưa nạp luật"}
                </span>
                <span className="settings-hint">
                  {(sessionStatus?.primedUrl || draft.geminiWebPrimedUrl)
                    ? `ID đã lưu: ${
                        (sessionStatus?.primedUrl || draft.geminiWebPrimedUrl)
                          .replace("https://gemini.google.com", "")
                      }`
                    : "Chưa gắn ID cuộc trò chuyện đã nạp"}
                </span>
              </div>
              <div className="gemini-web-actions">
                <button
                  type="button"
                  className="btn-primary"
                  onClick={handlePrimeFromSettings}
                  disabled={primingSession || togglingWeb}
                >
                  {primingSession
                    ? "Đang nạp luật..."
                    : isPrimed
                      ? "Re-prime (Nạp lại 1 lần)"
                      : "Nạp luật 1 lần (Prime)"}
                </button>
                <button
                  type="button"
                  className="btn-secondary"
                  onClick={handleToggleManualPrimed}
                  disabled={togglingPrimed || primingSession}
                >
                  {isPrimed ? "Đặt lại chưa nạp" : "Đánh dấu đã nạp sẵn"}
                </button>
              </div>
            </div>

            <div className="gemini-web-actions">
              <button
                type="button"
                className="btn-secondary"
                onClick={() => handleToggleGeminiWeb(true)}
                disabled={togglingWeb}
              >
                {togglingWeb
                  ? "Đang mở cửa sổ..."
                  : "Mở cửa sổ Gemini Web để đăng nhập / kiểm tra"}
              </button>
              <button
                type="button"
                className="btn-secondary"
                onClick={() => handleToggleGeminiWeb(false)}
                disabled={togglingWeb}
              >
                Ẩn cửa sổ Web
              </button>
            </div>

            {webStatusMsg && (
              <div className="settings-hint" style={{ color: "#7dd3fc" }}>
                {webStatusMsg}
              </div>
            )}

            <div className="field-group">
              <label className="settings-toggle-row">
                <input
                  type="checkbox"
                  checked={draft.geminiWebAutoPrimeNewChat}
                  onChange={(e) =>
                    setDraft({
                      ...draft,
                      geminiWebAutoPrimeNewChat: e.target.checked,
                    })
                  }
                />
                <span>
                  Tự động nạp luật 1 lần nếu mở cuộc trò chuyện mới chưa nạp
                </span>
              </label>
            </div>

            <div className="field-group">
              <label>
                Master Priming Prompt (Chỉ gửi 1 lần khi Prime)
                <button
                  type="button"
                  className="link-reset-btn"
                  onClick={() =>
                    setDraft({
                      ...draft,
                      geminiWebPrimingPrompt: DEFAULT_GEMINI_WEB_PRIMING_PROMPT,
                    })
                  }
                >
                  Khôi phục mặc định
                </button>
              </label>
              <textarea
                rows={6}
                value={draft.geminiWebPrimingPrompt}
                onChange={(e) =>
                  setDraft({
                    ...draft,
                    geminiWebPrimingPrompt: e.target.value,
                  })
                }
              />
              <div className="settings-hint">
                Biến tự động chèn: <code>{"{{LANGUAGE_RULE}}"}</code> và{" "}
                <code>{"{{CV_CONTEXT}}"}</code>. Khi chạy phỏng vấn thật, app
                chỉ gửi nguyên văn câu hỏi trần.
              </div>
            </div>

            <div className="field-group">
              <label>
                Gemini API Key (Tùy chọn cho STT nếu không dùng Deepgram/Groq)
              </label>
              <input
                type="password"
                placeholder="AIza..."
                value={draft.geminiApiKey}
                onChange={(e) =>
                  setDraft({ ...draft, geminiApiKey: e.target.value })
                }
              />
            </div>
          </>
        ) : (
          <>
            <div className="field-group">
              <label>
                Gemini API Key
                <span style={{ color: "#38bdf8" }}>Dùng cho Gemini Flash / Vision / STT</span>
              </label>
              <input
                type="password"
                placeholder="AIza..."
                value={draft.geminiApiKey}
                onChange={(e) =>
                  setDraft({ ...draft, geminiApiKey: e.target.value })
                }
              />
            </div>

            <div className="settings-grid">
              <div className="field-group">
                <label>Provider LLM</label>
                <select
                  value={draft.llmProvider}
                  onChange={(e) =>
                    setDraft({
                      ...draft,
                      llmProvider: e.target.value as LlmProvider,
                    })
                  }
                >
                  <option value="auto">Tự động theo mã Model</option>
                  <option value="gemini">Google Gemini</option>
                  <option value="groq">Groq (Llama 3.3)</option>
                  <option value="openai">OpenAI (GPT-4o)</option>
                </select>
              </div>
              <div className="field-group">
                <label>Model HTTP STT Fallback</label>
                <select
                  value={isPresetStt ? draft.sttModel : "__custom_stt__"}
                  onChange={(e) => {
                    if (e.target.value !== "__custom_stt__") {
                      setDraft({ ...draft, sttModel: e.target.value });
                    }
                  }}
                >
                  {STT_PRESETS.map((p) => (
                    <option key={p.id} value={p.id}>
                      {p.label}
                    </option>
                  ))}
                  {!isPresetStt && (
                    <option value="__custom_stt__">Tùy chỉnh: {draft.sttModel}</option>
                  )}
                </select>
              </div>
            </div>

            <div className="field-group">
              <label>Chọn nhanh Model LLM</label>
              <select
                value={isPresetLlm ? draft.llmModel : "__custom__"}
                onChange={(e) => {
                  if (e.target.value !== "__custom__") {
                    setDraft({ ...draft, llmModel: e.target.value });
                  }
                }}
              >
                {LLM_PRESETS.map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.label}
                  </option>
                ))}
                {!isPresetLlm && (
                  <option value="__custom__">
                    Tùy chỉnh: {draft.llmModel || "Custom"}
                  </option>
                )}
              </select>
            </div>

            <div className="field-group">
              <label>Custom Model ID</label>
              <input
                type="text"
                placeholder="gemini-2.5-flash, llama-3.3-70b-versatile, gpt-4o-mini..."
                value={draft.llmModel}
                onChange={(e) => setDraft({ ...draft, llmModel: e.target.value })}
              />
            </div>

            <div className="field-group">
              <label className="settings-toggle-row">
                <input
                  type="checkbox"
                  checked={draft.enableGoogleSearch}
                  onChange={(e) =>
                    setDraft({
                      ...draft,
                      enableGoogleSearch: e.target.checked,
                    })
                  }
                />
                <span>Bật Google Search Grounding (tăng trễ 1–3 giây)</span>
              </label>
            </div>
          </>
        )}

        <div className="field-group">
          <label>Ngôn ngữ câu trả lời của AI</label>
          <select
            value={draft.responseLanguage}
            onChange={(e) =>
              setDraft({
                ...draft,
                responseLanguage: e.target
                  .value as AppConfig["responseLanguage"],
              })
            }
          >
            <option value="English">Tiếng Anh (English Only)</option>
            <option value="Bilingual">Song ngữ Anh - Việt (Bilingual)</option>
          </select>
        </div>

        <div className="field-group">
          <label className="settings-toggle-row">
            <input
              type="checkbox"
              checked={draft.autoAttachScreenOnVoice}
              onChange={(e) =>
                setDraft({
                  ...draft,
                  autoAttachScreenOnVoice: e.target.checked,
                })
              }
            />
            <span>Tự động đính kèm ảnh màn hình khi có câu hỏi giọng nói</span>
          </label>
        </div>
      </div>

      <div className="settings-section">
        <h3>Thu âm Hệ thống &amp; Endpointing VAD (Phản xạ nhanh)</h3>
        <div className="field-group">
          <label>Nguồn âm thanh đầu ra (WASAPI Loopback)</label>
          <select
            value={selectedDevice}
            onChange={(e) => onSelectDevice(e.target.value)}
          >
            <option value="">Thiết bị đầu ra mặc định của hệ thống</option>
            {devices.map((d) => (
              <option key={d.name} value={d.name}>
                {d.name} {d.isDefault ? "(Mặc định)" : ""}
              </option>
            ))}
          </select>
        </div>

        <div className="vad-presets">
          <button
            type="button"
            className={`btn-preset ${draft.vadSilenceMs <= 400 ? "active" : ""}`}
            onClick={() => setDraft({ ...draft, vadSilenceMs: 350 })}
          >
            Siêu nhanh (350ms)
          </button>
          <button
            type="button"
            className={`btn-preset ${
              draft.vadSilenceMs > 400 && draft.vadSilenceMs <= 600
                ? "active"
                : ""
            }`}
            onClick={() => setDraft({ ...draft, vadSilenceMs: 500 })}
          >
            Khuyên dùng (500ms)
          </button>
          <button
            type="button"
            className={`btn-preset ${draft.vadSilenceMs > 600 ? "active" : ""}`}
            onClick={() => setDraft({ ...draft, vadSilenceMs: 750 })}
          >
            Chờ kỹ (750ms)
          </button>
        </div>

        <div className="settings-grid">
          <div className="field-group">
            <label>
              Endpointing / Chờ im lặng <span>{draft.vadSilenceMs} ms</span>
            </label>
            <input
              type="range"
              min={300}
              max={1500}
              step={50}
              value={draft.vadSilenceMs}
              onChange={(e) =>
                setDraft({ ...draft, vadSilenceMs: Number(e.target.value) })
              }
            />
          </div>
          <div className="field-group">
            <label>
              Độ nhạy âm thanh (RMS) <span>{draft.vadRmsThreshold.toFixed(3)}</span>
            </label>
            <input
              type="range"
              min={0.002}
              max={0.03}
              step={0.002}
              value={draft.vadRmsThreshold}
              onChange={(e) =>
                setDraft({
                  ...draft,
                  vadRmsThreshold: Number(e.target.value),
                })
              }
            />
          </div>
        </div>
      </div>

      <div className="settings-section">
        <h3>Ngữ cảnh cá nhân &amp; CV ứng tuyển</h3>
        <div className="field-group">
          <label>
            Hồ sơ CV, Dự án &amp; Kinh nghiệm
            <label
              style={{
                color: "#38bdf8",
                cursor: "pointer",
                textDecoration: "underline",
              }}
            >
              Tải file .txt/.md
              <input
                type="file"
                accept=".txt,.md,.json"
                onChange={handleCvUpload}
                style={{ display: "none" }}
              />
            </label>
          </label>
          <textarea
            rows={3}
            placeholder="Senior Backend Engineer (6 yrs Go/Rust/K8s)..."
            value={draft.personalContext}
            onChange={(e) =>
              setDraft({ ...draft, personalContext: e.target.value })
            }
          />
        </div>
      </div>

      <div className="settings-section">
        <h3>Giao diện HUD &amp; Nhịp đọc thích ứng</h3>
        <div className="settings-grid">
          <div className="field-group">
            <label>
              Độ rộng cột chữ <span>{draft.columnWidthPx}px</span>
            </label>
            <input
              type="range"
              min={420}
              max={480}
              step={5}
              value={draft.columnWidthPx}
              onChange={(e) =>
                setDraft({ ...draft, columnWidthPx: Number(e.target.value) })
              }
            />
          </div>
          <div className="field-group">
            <label>
              Cỡ chữ HUD <span>{draft.fontSizePx}px</span>
            </label>
            <input
              type="range"
              min={15}
              max={20}
              step={1}
              value={draft.fontSizePx}
              onChange={(e) =>
                setDraft({ ...draft, fontSizePx: Number(e.target.value) })
              }
            />
          </div>
          <div className="field-group">
            <label>
              Tốc độ nền <span>{draft.baseWpm} WPM</span>
            </label>
            <input
              type="range"
              min={90}
              max={240}
              step={5}
              value={draft.baseWpm}
              onChange={(e) =>
                setDraft({ ...draft, baseWpm: Number(e.target.value) })
              }
            />
          </div>
          <div className="field-group">
            <label>Thuật ngữ chuyên ngành (chậm 2.5x)</label>
            <input
              placeholder="ClickHouse, Raft, Envoy"
              value={jargonInput}
              onChange={(e) => setJargonInput(e.target.value)}
            />
          </div>
        </div>
      </div>

      {saveError && <div className="hud-error-banner">{saveError}</div>}

      <div className="settings-actions">
        <button type="button" className="btn-secondary" onClick={onRunDemo}>
          Chạy thử Teleprompter
        </button>
        <button type="button" className="btn-secondary" onClick={onClose}>
          Hủy
        </button>
        <button
          type="button"
          className="btn-primary"
          onClick={handleSave}
          disabled={saving}
        >
          {saving ? "Đang lưu..." : "Lưu & Áp dụng"}
        </button>
      </div>
    </div>
  );
};
