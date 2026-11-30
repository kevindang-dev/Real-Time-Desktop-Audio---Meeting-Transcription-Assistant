import React, { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type {
  AppConfig,
  AudioDeviceInfo,
  ConnectionMode,
  StealthStatus,
} from "../types";

interface SettingsDrawerProps {
  config: AppConfig;
  devices: AudioDeviceInfo[];
  selectedDevice: string;
  stealth: StealthStatus | null;
  onSelectDevice: (name: string) => void;
  onSave: (next: AppConfig) => Promise<void>;
  onClose: () => void;
  onRunDemo: () => void;
}

const GEMINI_LLM_PRESETS = [
  { id: "gemini-4-hydrogen", label: "Gemini 4 Hydrogen (Mặc định - Tự chuyển khi bận)" },
  { id: "gemini-3.5-flash-lite", label: "Gemini 3.5 Flash-Lite (Siêu nhanh, ít quá tải)" },
  { id: "gemini-3.6-flash", label: "Gemini 3.6 Flash (Nhanh, ổn định)" },
  { id: "gemini-3.8-flash", label: "Gemini 3.8 Flash (Cân bằng, ổn định)" },
  { id: "gemini-3.1-flash-lite", label: "Gemini 3.1 Flash-Lite (Nhẹ, dự phòng)" },
  { id: "gemini-4-argon", label: "Gemini 4 Argon (Cân bằng)" },
  { id: "gemini-4-neon", label: "Gemini 4 Neon (Suy luận sâu)" },
  { id: "gemini-4-carbon", label: "Gemini 4 Carbon (Cao cấp nhất)" },
];

const GEMINI_STT_PRESETS = [
  { id: "gemini-3.5-transcribe", label: "Gemini 3.5 Transcribe (Chuyên STT - Mặc định)" },
  { id: "gemini-3.5-flash-lite", label: "Gemini 3.5 Flash-Lite (Dự phòng siêu nhanh)" },
  { id: "gemini-3.6-flash", label: "Gemini 3.6 Flash (Dự phòng ổn định)" },
];

export const SettingsDrawer: React.FC<SettingsDrawerProps> = ({
  config,
  devices,
  selectedDevice,
  stealth,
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
  const [webStatusMsg, setWebStatusMsg] = useState<string | null>(null);
  const [saveError, setSaveError] = useState<string | null>(null);

  const isPresetLlm = GEMINI_LLM_PRESETS.some((p) => p.id === draft.llmModel);
  const isPresetStt = GEMINI_STT_PRESETS.some((p) => p.id === draft.sttModel);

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
      const parsedJargon = jargonInput
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean);
      await onSave({
        ...draft,
        geminiWebUrl:
          draft.geminiWebUrl.trim() || "https://gemini.google.com/app",
        sttModel: draft.sttModel.trim() || "gemini-3.5-transcribe",
        llmModel: draft.llmModel.trim() || "gemini-4-hydrogen",
        geminiApiKey: draft.geminiApiKey.trim(),
        customJargon: parsedJargon,
      });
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
        <h3>Chế độ Kết nối Gemini</h3>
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
                <span className="mode-badge">Khuyên dùng</span>
              </strong>
              <div className="settings-hint">
                Dùng gói Pro không giới hạn, không lỗi 429, không cần API Key.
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
              <strong>Gemini API Key (Google AI Studio)</strong>
              <div className="settings-hint">
                Gọi trực tiếp Gemini REST API bằng API Key cá nhân.
              </div>
            </div>
          </label>
        </div>

        {draft.connectionMode === "gemini_web" ? (
          <>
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
              <span className="settings-hint">
                Mặc định <code>https://gemini.google.com/app</code>. Gợi ý dán
                link Gem đã cài sẵn CV &amp; văn phong nói tự nhiên để trả lời
                nhanh và sát hồ sơ nhất.
              </span>
            </div>

            <div className="gemini-web-actions">
              <button
                type="button"
                className="btn-primary"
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
              <label>
                Gemini API Key (Tùy chọn cho STT siêu nhanh)
                <span style={{ color: "#94a3b8" }}>Để trống vẫn dùng bình thường</span>
              </label>
              <input
                type="password"
                placeholder="Tùy chọn: AIza... (nếu muốn tách bước nghe STT qua API)"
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
                <span style={{ color: "#38bdf8" }}>Dùng cho cả Thu âm STT &amp; LLM</span>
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
                <label>Model Nghe &amp; Chép lời (STT)</label>
                <select
                  value={isPresetStt ? draft.sttModel : "__custom_stt__"}
                  onChange={(e) => {
                    if (e.target.value !== "__custom_stt__") {
                      setDraft({ ...draft, sttModel: e.target.value });
                    }
                  }}
                >
                  {GEMINI_STT_PRESETS.map((p) => (
                    <option key={p.id} value={p.id}>
                      {p.label}
                    </option>
                  ))}
                  {!isPresetStt && (
                    <option value="__custom_stt__">Tùy chỉnh: {draft.sttModel}</option>
                  )}
                </select>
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
                  {GEMINI_LLM_PRESETS.map((p) => (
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
            </div>

            <div className="field-group">
              <label>Custom Model ID (Tùy chỉnh mã model LLM)</label>
              <input
                type="text"
                placeholder="Dán mã model từ Google AI Studio (vd: gemini-4-hydrogen)..."
                value={draft.llmModel}
                onChange={(e) => setDraft({ ...draft, llmModel: e.target.value })}
              />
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
          <span className="settings-hint">
            Mặc định tắt để tiết kiệm tốc độ; ưu tiên bấm Alt + S khi cần đọc màn hình.
          </span>
        </div>
      </div>

      <div className="settings-section">
        <h3>Thu âm Hệ thống &amp; Nhận diện dứt câu (VAD)</h3>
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
        <div className="settings-grid">
          <div className="field-group">
            <label>
              Ngưỡng ngắt câu (VAD) <span>{draft.vadSilenceMs} ms</span>
            </label>
            <input
              type="range"
              min={600}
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
            Hồ sơ CV, Dự án &amp; Kinh nghiệm (AI dùng trả lời tiếng Anh)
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
            rows={4}
            placeholder="Senior Backend Engineer (6 yrs Go/Rust/K8s). Led payment ledger migration with idempotency keys cutting p99 latency by 42%..."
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
