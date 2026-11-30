import React, { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  AlertTriangle,
  Bot,
  Briefcase,
  CheckCircle2,
  ExternalLink,
  Eye,
  FileText,
  Globe,
  KeyRound,
  Pause,
  Play,
  Plus,
  Save,
  Settings,
  ShieldAlert,
  Sparkles,
  Square,
  Trash2,
  Upload,
  XCircle,
} from "lucide-react";
import { playApprovalChime, playAuthChime } from "./soundAlert";
import {
  DEFAULT_JH_CONFIG,
  type ActionLogEntry,
  type CvAnalysisResult,
  type FilledFieldValue,
  type JobHunterConfig,
  type JobHunterSnapshot,
  type PendingApprovalItem,
  type TargetSource,
} from "./types";
import "./jobHunter.css";

const WORK_MODE_OPTIONS = ["Full-time", "Part-time", "Remote", "Freelance"];

const MODEL_OPTIONS = [
  { id: "gemini-3.8-flash", label: "Gemini 3.8 Flash (Cân bằng, ổn định)" },
  { id: "gemini-4-hydrogen", label: "Gemini 4 Hydrogen (Suy luận & Vision mạnh)" },
  { id: "gemini-3.6-flash", label: "Gemini 3.6 Flash (Nhanh)" },
  { id: "gemini-3.5-flash-lite", label: "Gemini 3.5 Flash-Lite (Siêu nhanh)" },
  { id: "gemini-2.5-flash", label: "Gemini 2.5 Flash (Dự phòng)" },
];

const INITIAL_SNAPSHOT: JobHunterSnapshot = {
  status: "idle",
  currentStepLabel: "Sẵn sàng",
  currentUrl: "",
  currentTitle: "",
  latestScreenshotB64: "",
  authPromptReason: null,
  errorMessage: null,
  profileDirPath: "",
  currentJob: null,
  logs: [],
  pendingApprovals: [],
  history: [],
};

function arrayBufferToBase64(buffer: ArrayBuffer): string {
  const bytes = new Uint8Array(buffer);
  let binary = "";
  const chunkSize = 0x8000;
  for (let i = 0; i < bytes.length; i += chunkSize) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunkSize));
  }
  return btoa(binary);
}

class JobHunterErrorBoundary extends React.Component<
  { children: React.ReactNode },
  { error: string | null }
> {
  constructor(props: { children: React.ReactNode }) {
    super(props);
    this.state = { error: null };
  }

  static getDerivedStateFromError(err: Error) {
    return { error: err?.message || String(err) };
  }

  render() {
    if (this.state.error) {
      return (
        <div
          className="jh-shell"
          style={{ padding: 24, justifyContent: "center", alignItems: "center" }}
        >
          <div className="jh-card" style={{ maxWidth: 560 }}>
            <div className="jh-card-title" style={{ color: "#fca5a5" }}>
              Lỗi giao diện Auto Job Hunter
            </div>
            <div style={{ fontSize: 12.5, color: "#e2e8f0", wordBreak: "break-word" }}>
              {this.state.error}
            </div>
          </div>
        </div>
      );
    }
    return this.props.children;
  }
}

export const JobHunterApp: React.FC = () => (
  <JobHunterErrorBoundary>
    <JobHunterAppInner />
  </JobHunterErrorBoundary>
);

const JobHunterAppInner: React.FC = () => {
  const [config, setConfig] = useState<JobHunterConfig>(DEFAULT_JH_CONFIG);
  const [snapshot, setSnapshot] = useState<JobHunterSnapshot>(INITIAL_SNAPSHOT);
  const [showSettings, setShowSettings] = useState(false);
  const [uiNotice, setUiNotice] = useState<string | null>(null);
  const [uiError, setUiError] = useState<string | null>(null);
  const [analyzing, setAnalyzing] = useState(false);
  const [uploadingCv, setUploadingCv] = useState(false);
  const [savingCfg, setSavingCfg] = useState(false);

  const [customSiteName, setCustomSiteName] = useState("");
  const [customSiteUrl, setCustomSiteUrl] = useState("");
  const [zoomImageB64, setZoomImageB64] = useState<string | null>(null);
  const [manualOpenedIds, setManualOpenedIds] = useState<Record<string, boolean>>({});
  const [coverDrafts, setCoverDrafts] = useState<Record<string, string>>({});
  const [fieldDrafts, setFieldDrafts] = useState<Record<string, FilledFieldValue[]>>({});
  const [submittingId, setSubmittingId] = useState<string | null>(null);

  const logBottomRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    let cancelled = false;
    const unlistenAll: Array<() => void> = [];

    const setup = async () => {
      try {
        const [loadedCfg, loadedSnap] = await Promise.all([
          invoke<JobHunterConfig>("jh_get_config"),
          invoke<JobHunterSnapshot>("jh_get_state"),
        ]);
        if (cancelled) return;
        setConfig(loadedCfg);
        setSnapshot(loadedSnap);
      } catch (err) {
        if (!cancelled) {
          setUiError(`Không kết nối được backend Job Hunter: ${String(err)}`);
        }
      }

      try {
        const u1 = await listen<JobHunterSnapshot>("jh:state-updated", (e) => {
          setSnapshot(e.payload);
        });
        const u2 = await listen<ActionLogEntry>("jh:log", (e) => {
          setSnapshot((prev) => ({
            ...prev,
            logs: [...prev.logs.slice(-249), e.payload],
          }));
        });
        const u3 = await listen<PendingApprovalItem>("jh:approval-needed", (e) => {
          playApprovalChime();
          setCoverDrafts((prev) => ({
            ...prev,
            [e.payload.id]: e.payload.coverLetterOrAnswers || "",
          }));
          setFieldDrafts((prev) => ({
            ...prev,
            [e.payload.id]: e.payload.filledFields || [],
          }));
        });
        const u4 = await listen<string>("jh:auth-needed", () => {
          playAuthChime();
        });
        unlistenAll.push(u1, u2, u3, u4);
      } catch {
        // Ignore outside Tauri
      }
    };

    setup();
    return () => {
      cancelled = true;
      unlistenAll.forEach((fn) => fn());
    };
  }, []);

  useEffect(() => {
    logBottomRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [snapshot.logs.length]);

  const persistConfig = useCallback(async (next: JobHunterConfig) => {
    setSavingCfg(true);
    setUiError(null);
    try {
      const saved = await invoke<JobHunterConfig>("jh_save_config", {
        newConfig: next,
      });
      setConfig(saved);
      setUiNotice("Đã lưu cấu hình Auto Job Hunter.");
      setTimeout(() => setUiNotice(null), 2500);
      return saved;
    } catch (err) {
      setUiError(String(err));
      return null;
    } finally {
      setSavingCfg(false);
    }
  }, []);

  const handleImportCopilotKey = async () => {
    setUiError(null);
    try {
      const key = await invoke<string>("jh_import_copilot_api_key");
      const next = { ...config, geminiApiKey: key };
      await persistConfig(next);
      setUiNotice("Đã sao chép API Key từ Interview Copilot sang cấu hình độc lập của Job Hunter.");
    } catch (err) {
      setUiError(String(err));
    }
  };

  const handleCvFileChange = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    if (!file) return;
    setUploadingCv(true);
    setUiError(null);
    try {
      const buf = await file.arrayBuffer();
      const b64 = arrayBufferToBase64(buf);
      const updated = await invoke<JobHunterConfig>("jh_upload_cv", {
        fileName: file.name,
        fileBytesB64: b64,
      });
      setConfig(updated);
      setUiNotice(`Đã nạp CV '${updated.profile.cvFileName}' và lưu file gốc để AI tự upload khi ứng tuyển.`);
    } catch (err) {
      setUiError(`Lỗi đọc file CV: ${String(err)}`);
    } finally {
      setUploadingCv(false);
      e.target.value = "";
    }
  };

  const handleAnalyzeAndDiscover = async () => {
    setAnalyzing(true);
    setUiError(null);
    try {
      await persistConfig(config);
      const res = await invoke<CvAnalysisResult>("jh_analyze_cv_and_discover");
      const refreshed = await invoke<JobHunterConfig>("jh_get_config");
      setConfig(refreshed);
      setUiNotice(
        `AI đã trích xuất ${res.extractedSkills.length} kỹ năng & đề xuất ${res.recommendedTargets.length} nguồn tuyển dụng.`
      );
    } catch (err) {
      setUiError(String(err));
    } finally {
      setAnalyzing(false);
    }
  };

  const handleAddCustomTarget = async (e: React.FormEvent) => {
    e.preventDefault();
    const rawUrl = customSiteUrl.trim();
    if (!rawUrl) return;
    const normalizedUrl = rawUrl.startsWith("http") ? rawUrl : `https://${rawUrl}`;
    const name =
      customSiteName.trim() ||
      (() => {
        try {
          return new URL(normalizedUrl).hostname;
        } catch {
          return normalizedUrl;
        }
      })();

    const newTarget: TargetSource = {
      id: `custom-${Date.now()}`,
      name,
      url: normalizedUrl,
      category: "custom",
      searchQuery: "",
      rationale: "Nguồn do người dùng thêm trực tiếp",
      enabled: true,
    };

    const next = { ...config, targets: [newTarget, ...config.targets] };
    setCustomSiteName("");
    setCustomSiteUrl("");
    await persistConfig(next);
  };

  const handleToggleTarget = async (id: string) => {
    const next = {
      ...config,
      targets: config.targets.map((t) =>
        t.id === id ? { ...t, enabled: !t.enabled } : t
      ),
    };
    setConfig(next);
    await persistConfig(next);
  };

  const handleRemoveTarget = async (id: string) => {
    const next = {
      ...config,
      targets: config.targets.filter((t) => t.id !== id),
    };
    setConfig(next);
    await persistConfig(next);
  };

  const handleWorkModeToggle = (mode: string) => {
    const exists = config.profile.workModes.includes(mode);
    const nextModes = exists
      ? config.profile.workModes.filter((m) => m !== mode)
      : [...config.profile.workModes, mode];
    setConfig({
      ...config,
      profile: { ...config.profile, workModes: nextModes },
    });
  };

  const handleStartHunt = async () => {
    setUiError(null);
    await persistConfig(config);
    try {
      await invoke("jh_start_hunt");
    } catch (err) {
      setUiError(String(err));
    }
  };

  const handlePauseOrResume = async () => {
    try {
      if (snapshot.status === "paused") {
        await invoke("jh_resume_hunt");
      } else {
        await invoke("jh_pause_hunt");
      }
    } catch (err) {
      setUiError(String(err));
    }
  };

  const handleEmergencyStop = async () => {
    try {
      await invoke("jh_stop_hunt");
    } catch (err) {
      setUiError(String(err));
    }
  };

  const handleResolveAuth = async () => {
    try {
      await invoke("jh_resolve_auth_gate");
    } catch (err) {
      setUiError(String(err));
    }
  };

  const handleFocusBrowser = async (itemId?: string) => {
    try {
      await invoke("jh_focus_browser");
      if (itemId) {
        setManualOpenedIds((prev) => ({ ...prev, [itemId]: true }));
      }
    } catch (err) {
      setUiError(String(err));
    }
  };

  const handleApproveAndSubmit = async (item: PendingApprovalItem) => {
    setSubmittingId(item.id);
    setUiError(null);
    try {
      const editedCover = coverDrafts[item.id] ?? item.coverLetterOrAnswers;
      const editedFields = fieldDrafts[item.id] ?? item.filledFields;
      await invoke("jh_approve_and_submit", {
        itemId: item.id,
        editedCoverLetter: editedCover,
        editedFields,
      });
    } catch (err) {
      setUiError(`Lỗi khi nộp hồ sơ: ${String(err)}`);
    } finally {
      setSubmittingId(null);
    }
  };

  const handleConfirmManualSubmit = async (itemId: string) => {
    try {
      await invoke("jh_confirm_manual_submit", { itemId });
    } catch (err) {
      setUiError(String(err));
    }
  };

  const handleSkipApproval = async (itemId: string) => {
    try {
      await invoke("jh_skip_approval", { itemId });
    } catch (err) {
      setUiError(String(err));
    }
  };

  const isRunning =
    snapshot.status === "running" ||
    snapshot.status === "paused" ||
    snapshot.status === "waiting_auth" ||
    snapshot.status === "awaiting_approval" ||
    snapshot.status === "submitting";

  return (
    <div className="jh-shell">
      <header className="jh-header">
        <div className="jh-title-group">
          <span className="jh-title-badge">
            <Briefcase size={16} color="#38bdf8" />
            Autonomous AI Job Hunter
          </span>
          <span className="jh-isolation-tag">
            Độc lập hoàn toàn · Pre-Submit Gate 🔒
          </span>
          <span
            className={`jh-status-pill ${snapshot.status}`}
            title={snapshot.currentStepLabel}
          >
            {snapshot.currentStepLabel}
          </span>
        </div>

        <div className="jh-header-controls">
          <button
            type="button"
            className="jh-btn jh-btn-primary"
            onClick={handleStartHunt}
            disabled={isRunning || analyzing}
          >
            <Play size={13} />
            Chạy Auto Job Hunter
          </button>

          <button
            type="button"
            className="jh-btn"
            onClick={handlePauseOrResume}
            disabled={!isRunning || snapshot.status === "awaiting_approval"}
          >
            {snapshot.status === "paused" ? <Play size={13} /> : <Pause size={13} />}
            {snapshot.status === "paused" ? "Tiếp tục" : "Tạm dừng"}
          </button>

          <button
            type="button"
            className="jh-btn jh-btn-danger"
            onClick={handleEmergencyStop}
            disabled={!isRunning && snapshot.status !== "analyzing"}
          >
            <Square size={12} fill="currentColor" />
            STOP KHẨN CẤP
          </button>

          <button
            type="button"
            className="jh-btn"
            onClick={() => handleFocusBrowser()}
            title="Đưa cửa sổ trình duyệt tự động lên trên cùng"
          >
            <Eye size={13} />
            Xem trình duyệt
          </button>

          <button
            type="button"
            className="jh-btn"
            onClick={() => setShowSettings((s) => !s)}
          >
            <Settings size={13} />
            Cấu hình
          </button>
        </div>
      </header>

      {showSettings && (
        <section className="jh-settings-bar">
          <div className="jh-field">
            <label>Gemini API Key (Cấu hình riêng Job Hunter)</label>
            <div style={{ display: "flex", gap: 6 }}>
              <input
                type="password"
                className="jh-input"
                placeholder="AIza..."
                value={config.geminiApiKey}
                onChange={(e) =>
                  setConfig({ ...config, geminiApiKey: e.target.value })
                }
              />
              <button
                type="button"
                className="jh-btn"
                onClick={handleImportCopilotKey}
                title="Sao chép API Key hiện có từ Interview Copilot"
              >
                <KeyRound size={12} />
                Lấy Key cũ
              </button>
            </div>
          </div>

          <div className="jh-field">
            <label>Model AI Operator (Multimodal Vision + DOM)</label>
            <select
              className="jh-select"
              value={config.llmModel}
              onChange={(e) => setConfig({ ...config, llmModel: e.target.value })}
            >
              {MODEL_OPTIONS.map((m) => (
                <option key={m.id} value={m.id}>
                  {m.label}
                </option>
              ))}
            </select>
          </div>

          <div className="jh-grid-2">
            <div className="jh-field">
              <label>Ngưỡng Match Score (%)</label>
              <input
                type="number"
                min={0}
                max={100}
                className="jh-input"
                value={config.minMatchScore}
                onChange={(e) =>
                  setConfig({
                    ...config,
                    minMatchScore: Number(e.target.value) || 0,
                  })
                }
              />
            </div>
            <div className="jh-field">
              <label>Số job tối đa / phiên</label>
              <input
                type="number"
                min={1}
                max={50}
                className="jh-input"
                value={config.maxJobsPerRun}
                onChange={(e) =>
                  setConfig({
                    ...config,
                    maxJobsPerRun: Number(e.target.value) || 10,
                  })
                }
              />
            </div>
          </div>

          <div className="jh-field">
            <label>Persistent Browser Profile (Lưu Cookie/Session)</label>
            <div style={{ display: "flex", gap: 6, alignItems: "center" }}>
              <input
                type="text"
                readOnly
                className="jh-input"
                value={snapshot.profileDirPath}
                title={snapshot.profileDirPath}
              />
              <button
                type="button"
                className="jh-btn"
                onClick={() =>
                  invoke("jh_clear_profile_session").catch((e) =>
                    setUiError(String(e))
                  )
                }
                title="Xóa toàn bộ cookie & đăng xuất các trang"
              >
                <Trash2 size={12} />
              </button>
              <button
                type="button"
                className="jh-btn jh-btn-primary"
                onClick={() => persistConfig(config)}
                disabled={savingCfg}
              >
                <Save size={12} />
                Lưu
              </button>
            </div>
          </div>
        </section>
      )}

      {snapshot.status === "waiting_auth" && (
        <div className="jh-alert-banner">
          <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
            <ShieldAlert size={16} color="#fbbf24" />
            <span>
              <strong>Yêu cầu thao tác tay:</strong>{" "}
              {snapshot.authPromptReason ||
                "Trang web yêu cầu đăng nhập / 2FA / xác minh CAPTCHA."}
            </span>
          </div>
          <div style={{ display: "flex", gap: 8, flexShrink: 0 }}>
            <button
              type="button"
              className="jh-btn"
              onClick={() => handleFocusBrowser()}
            >
              Mở trình duyệt để đăng nhập
            </button>
            <button
              type="button"
              className="jh-btn jh-btn-amber"
              onClick={handleResolveAuth}
            >
              Tôi đã xử lý xong → Tiếp tục
            </button>
          </div>
        </div>
      )}

      {(uiError || snapshot.errorMessage) && (
        <div className="jh-error-banner">
          {uiError || snapshot.errorMessage}
        </div>
      )}

      {uiNotice && (
        <div
          style={{
            padding: "6px 16px",
            background: "rgba(16, 185, 129, 0.14)",
            borderBottom: "1px solid rgba(52, 211, 153, 0.3)",
            color: "#a7f3d0",
            fontSize: 12,
            flexShrink: 0,
          }}
        >
          {uiNotice}
        </div>
      )}

      <main className="jh-workspace">
        {/* CỘT 1: HỒ SƠ NĂNG LỰC & NGUỒN TÌM VIỆC */}
        <section className="jh-col">
          <div className="jh-col-header">
            <span>1. Hồ sơ & Nguồn Tìm Việc</span>
            <button
              type="button"
              className="jh-btn"
              style={{ padding: "3px 8px", fontSize: 11 }}
              onClick={() => persistConfig(config)}
              disabled={savingCfg}
            >
              <Save size={11} />
              Lưu
            </button>
          </div>

          <div className="jh-col-body">
            <div className="jh-card">
              <div className="jh-card-title">
                <span>
                  <FileText
                    size={13}
                    style={{ verticalAlign: "-2px", marginRight: 5 }}
                  />
                  CV Ứng viên (PDF / DOCX / TXT)
                </span>
                <label className="jh-btn" style={{ padding: "3px 9px", fontSize: 11 }}>
                  <Upload size={11} />
                  {uploadingCv ? "Đang đọc..." : "Nạp File CV"}
                  <input
                    type="file"
                    accept=".pdf,.docx,.txt,.md"
                    style={{ display: "none" }}
                    onChange={handleCvFileChange}
                  />
                </label>
              </div>

              {config.profile.cvFileName ? (
                <div style={{ fontSize: 11.5, color: "#34d399" }}>
                  ✓ Đã lưu: <strong>{config.profile.cvFileName}</strong> (
                  {config.profile.cvText.length.toLocaleString()} ký tự)
                </div>
              ) : (
                <div style={{ fontSize: 11.5, color: "#94a3b8" }}>
                  Chưa nạp file CV. Hãy chọn PDF/DOCX để AI trích xuất kỹ năng & tự
                  đính kèm file khi điền form.
                </div>
              )}

              <div className="jh-grid-2">
                <div className="jh-field">
                  <label>Họ & Tên</label>
                  <input
                    className="jh-input"
                    value={config.profile.fullName}
                    onChange={(e) =>
                      setConfig({
                        ...config,
                        profile: { ...config.profile, fullName: e.target.value },
                      })
                    }
                    placeholder="Nguyễn Văn A"
                  />
                </div>
                <div className="jh-field">
                  <label>Số điện thoại</label>
                  <input
                    className="jh-input"
                    value={config.profile.phone}
                    onChange={(e) =>
                      setConfig({
                        ...config,
                        profile: { ...config.profile, phone: e.target.value },
                      })
                    }
                    placeholder="09xx..."
                  />
                </div>
              </div>

              <div className="jh-grid-2">
                <div className="jh-field">
                  <label>Email ứng tuyển</label>
                  <input
                    className="jh-input"
                    value={config.profile.email}
                    onChange={(e) =>
                      setConfig({
                        ...config,
                        profile: { ...config.profile, email: e.target.value },
                      })
                    }
                    placeholder="you@email.com"
                  />
                </div>
                <div className="jh-field">
                  <label>Mức lương mong muốn</label>
                  <input
                    className="jh-input"
                    value={config.profile.expectedSalary}
                    onChange={(e) =>
                      setConfig({
                        ...config,
                        profile: {
                          ...config.profile,
                          expectedSalary: e.target.value,
                        },
                      })
                    }
                    placeholder="$1500 - $2500 / Thỏa thuận"
                  />
                </div>
              </div>

              <div className="jh-field">
                <label>Vị trí mục tiêu</label>
                <input
                  className="jh-input"
                  value={config.profile.targetRoles}
                  onChange={(e) =>
                    setConfig({
                      ...config,
                      profile: { ...config.profile, targetRoles: e.target.value },
                    })
                  }
                  placeholder="Backend NodeJS, Fullstack React/Rust..."
                />
              </div>

              <div className="jh-grid-2">
                <div className="jh-field">
                  <label>GitHub URL</label>
                  <input
                    className="jh-input"
                    value={config.profile.githubUrl}
                    onChange={(e) =>
                      setConfig({
                        ...config,
                        profile: { ...config.profile, githubUrl: e.target.value },
                      })
                    }
                    placeholder="https://github.com/..."
                  />
                </div>
                <div className="jh-field">
                  <label>Portfolio / LinkedIn</label>
                  <input
                    className="jh-input"
                    value={config.profile.portfolioUrl}
                    onChange={(e) =>
                      setConfig({
                        ...config,
                        profile: {
                          ...config.profile,
                          portfolioUrl: e.target.value,
                        },
                      })
                    }
                    placeholder="https://..."
                  />
                </div>
              </div>

              <div className="jh-field">
                <label>Hình thức làm việc</label>
                <div style={{ display: "flex", flexWrap: "wrap", gap: 10 }}>
                  {WORK_MODE_OPTIONS.map((mode) => (
                    <label key={mode} className="jh-check-row">
                      <input
                        type="checkbox"
                        checked={config.profile.workModes.includes(mode)}
                        onChange={() => handleWorkModeToggle(mode)}
                      />
                      {mode}
                    </label>
                  ))}
                </div>
              </div>

              <button
                type="button"
                className="jh-btn jh-btn-primary"
                onClick={handleAnalyzeAndDiscover}
                disabled={analyzing}
                style={{ justifyContent: "center", marginTop: 4 }}
              >
                <Sparkles size={13} />
                {analyzing
                  ? "AI đang phân tích CV & đề xuất web..."
                  : "AI Phân tích CV & Đề xuất Nguồn Tìm Việc"}
              </button>
            </div>

            {config.extractedSkills.length > 0 && (
              <div className="jh-card">
                <div className="jh-card-title">
                  <span>Kỹ năng cốt lõi AI trích xuất</span>
                </div>
                <div className="jh-chip-list">
                  {config.extractedSkills.map((skill) => (
                    <span key={skill} className="jh-chip">
                      {skill}
                    </span>
                  ))}
                </div>
              </div>
            )}

            <div className="jh-card">
              <div className="jh-card-title">
                <span>
                  <Globe
                    size={13}
                    style={{ verticalAlign: "-2px", marginRight: 5 }}
                  />
                  Nguồn trang web mục tiêu ({config.targets.filter((t) => t.enabled).length})
                </span>
              </div>

              <label className="jh-check-row">
                <input
                  type="checkbox"
                  checked={config.autoDiscoverWeb}
                  onChange={(e) =>
                    setConfig({ ...config, autoDiscoverWeb: e.target.checked })
                  }
                />
                AI tự khám phá mọi nguồn phù hợp (Web Discovery)
              </label>

              <form
                onSubmit={handleAddCustomTarget}
                style={{ display: "flex", flexDirection: "column", gap: 6 }}
              >
                <div style={{ display: "flex", gap: 6 }}>
                  <input
                    className="jh-input"
                    placeholder="Tên trang (tuỳ chọn)"
                    value={customSiteName}
                    onChange={(e) => setCustomSiteName(e.target.value)}
                    style={{ flex: 1 }}
                  />
                  <input
                    className="jh-input"
                    placeholder="https://itviec.com/... hoặc Careers URL"
                    value={customSiteUrl}
                    onChange={(e) => setCustomSiteUrl(e.target.value)}
                    style={{ flex: 2 }}
                  />
                  <button type="submit" className="jh-btn" title="Thêm URL">
                    <Plus size={13} />
                  </button>
                </div>
              </form>

              <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                {config.targets.length === 0 ? (
                  <div className="jh-empty">
                    Bấm "AI Phân tích CV & Đề xuất Nguồn" hoặc thêm URL bất kỳ ở
                    trên.
                  </div>
                ) : (
                  config.targets.map((target) => (
                    <div key={target.id} className="jh-target-item">
                      <div className="jh-target-top">
                        <label className="jh-target-name">
                          <input
                            type="checkbox"
                            checked={target.enabled}
                            onChange={() => handleToggleTarget(target.id)}
                          />
                          <span>{target.name}</span>
                        </label>
                        <button
                          type="button"
                          className="jh-btn"
                          style={{ padding: "2px 6px" }}
                          onClick={() => handleRemoveTarget(target.id)}
                          title="Xóa nguồn"
                        >
                          <Trash2 size={11} />
                        </button>
                      </div>
                      <div className="jh-target-url">{target.url}</div>
                      {target.rationale && (
                        <div className="jh-target-rationale">
                          {target.rationale}
                        </div>
                      )}
                    </div>
                  ))
                )}
              </div>
            </div>
          </div>
        </section>

        {/* CỘT 2: TRẠNG THÁI TRỰC QUAN & LIVE ACTION LOG */}
        <section className="jh-col">
          <div className="jh-col-header">
            <span>
              <Bot
                size={13}
                style={{ verticalAlign: "-2px", marginRight: 5 }}
              />
              2. Precision Operator & Live Action Log
            </span>
            <span style={{ fontSize: 11, color: "#64748b" }}>
              {snapshot.logs.length} bước
            </span>
          </div>

          <div className="jh-col-body">
            <div className="jh-live-browser-box">
              <div className="jh-url-bar">
                <span className="jh-url-text">
                  {snapshot.currentUrl || "Trình duyệt chưa mở phiên nào"}
                </span>
                {snapshot.currentUrl && (
                  <button
                    type="button"
                    className="jh-btn"
                    style={{ padding: "2px 7px", fontSize: 10.5 }}
                    onClick={() => handleFocusBrowser()}
                  >
                    <ExternalLink size={11} />
                    Focus Edge
                  </button>
                )}
              </div>

              {snapshot.latestScreenshotB64 ? (
                <img
                  className="jh-screenshot-preview"
                  src={`data:image/jpeg;base64,${snapshot.latestScreenshotB64}`}
                  alt="Set-of-Marks Browser Preview"
                  onClick={() => setZoomImageB64(snapshot.latestScreenshotB64)}
                  title="Bấm để phóng to ảnh Set-of-Marks DOM"
                />
              ) : (
                <div
                  style={{
                    padding: "26px 14px",
                    textAlign: "center",
                    fontSize: 12,
                    color: "#64748b",
                  }}
                >
                  Ảnh chụp trực quan (DOM [1], [2], [3] + Vision) sẽ hiển thị
                  tại đây khi Agent bắt đầu chạy.
                </div>
              )}
            </div>

            {snapshot.currentJob && (
              <div className="jh-card">
                <div className="jh-card-title">
                  <span>JD đang đánh giá: {snapshot.currentJob.title}</span>
                  <span className="jh-score-badge">
                    Match: {snapshot.currentJob.matchScore}%
                  </span>
                </div>
                <div style={{ fontSize: 11.5, color: "#94a3b8" }}>
                  Công ty: <strong>{snapshot.currentJob.company}</strong> · Quyết
                  định:{" "}
                  <strong style={{ color: "#38bdf8" }}>
                    {snapshot.currentJob.decision.toUpperCase()}
                  </strong>
                </div>
                {snapshot.currentJob.summary && (
                  <div style={{ fontSize: 11.5, color: "#cbd5e1" }}>
                    {snapshot.currentJob.summary}
                  </div>
                )}
              </div>
            )}

            <div className="jh-log-list">
              {snapshot.logs.length === 0 ? (
                <div className="jh-empty">
                  Nhật ký Observe → Think → Act → Verify sẽ stream trực tiếp ở
                  đây.
                </div>
              ) : (
                snapshot.logs.map((entry) => (
                  <div key={entry.id} className="jh-log-row">
                    <div className="jh-log-meta">
                      <span className={`jh-phase ${entry.phase}`}>
                        {entry.phase}
                      </span>
                      <span className="jh-time">{entry.timestamp}</span>
                    </div>
                    <div>{entry.message}</div>
                  </div>
                ))
              )}
              <div ref={logBottomRef} />
            </div>
          </div>
        </section>

        {/* CỘT 3: BẢNG CHỜ DUYỆT CUỐI CÙNG (HUMAN-IN-THE-LOOP GATE) */}
        <section className="jh-col">
          <div className="jh-col-header">
            <span>3. Bảng Chờ Duyệt Cuối Cùng</span>
            <span
              className="jh-score-badge"
              style={
                snapshot.pendingApprovals.length > 0
                  ? {
                      background: "rgba(251, 191, 36, 0.2)",
                      color: "#fde047",
                      borderColor: "rgba(251, 191, 36, 0.45)",
                    }
                  : undefined
              }
            >
              {snapshot.pendingApprovals.length} chờ duyệt
            </span>
          </div>

          <div className="jh-col-body">
            {snapshot.pendingApprovals.length === 0 ? (
              <div className="jh-empty">
                Chưa có hồ sơ nào chờ duyệt.
                <br />
                Khi AI điền xong form ứng tuyển và chạm nút Nộp cuối cùng, luồng
                sẽ tự khóa & đẩy hồ sơ vào đây để bạn kiểm tra.
              </div>
            ) : (
              snapshot.pendingApprovals.map((item) => {
                const coverVal =
                  coverDrafts[item.id] ?? item.coverLetterOrAnswers;
                const fieldsVal = fieldDrafts[item.id] ?? item.filledFields;
                const isSubmitting = submittingId === item.id;
                const wasManualOpened = Boolean(manualOpenedIds[item.id]);

                return (
                  <div key={item.id} className="jh-approval-card">
                    <div className="jh-card-title">
                      <span>{item.jobTitle}</span>
                      <span className="jh-score-badge">
                        Match {item.matchScore}%
                      </span>
                    </div>

                    <div style={{ fontSize: 12, color: "#cbd5e1" }}>
                      <strong>{item.company}</strong> ·{" "}
                      <span style={{ color: "#94a3b8" }}>{item.sourceName}</span>
                    </div>

                    <a
                      href={item.jobUrl}
                      target="_blank"
                      rel="noreferrer"
                      style={{
                        fontSize: 11,
                        color: "#38bdf8",
                        wordBreak: "break-all",
                      }}
                    >
                      {item.jobUrl}
                    </a>

                    {item.matchReasons.length > 0 && (
                      <div style={{ fontSize: 11, color: "#86efac" }}>
                        ✓ Khớp: {item.matchReasons.join(" · ")}
                      </div>
                    )}
                    {item.gapWarnings.length > 0 && (
                      <div style={{ fontSize: 11, color: "#fcd34d" }}>
                        <AlertTriangle
                          size={11}
                          style={{ verticalAlign: "-1px", marginRight: 4 }}
                        />
                        Lưu ý: {item.gapWarnings.join(" · ")}
                      </div>
                    )}

                    {item.screenshotB64 && (
                      <img
                        className="jh-approval-shot"
                        src={`data:image/jpeg;base64,${item.screenshotB64}`}
                        alt="Filled Application Form"
                        onClick={() => setZoomImageB64(item.screenshotB64)}
                        title="Bấm để phóng to ảnh form đã điền"
                      />
                    )}

                    {fieldsVal.length > 0 && (
                      <div style={{ display: "flex", flexDirection: "column", gap: 5 }}>
                        <label style={{ fontSize: 11, color: "#94a3b8", fontWeight: 600 }}>
                          Các trường AI đã điền (có thể sửa nhanh):
                        </label>
                        {fieldsVal.map((f, idx) => (
                          <div key={`${f.fieldName}-${idx}`} className="jh-field">
                            <label>{f.fieldName}</label>
                            <input
                              className="jh-input"
                              value={f.value}
                              onChange={(e) => {
                                const updated = fieldsVal.map((row, rIdx) =>
                                  rIdx === idx
                                    ? { ...row, value: e.target.value }
                                    : row
                                );
                                setFieldDrafts((prev) => ({
                                  ...prev,
                                  [item.id]: updated,
                                }));
                              }}
                            />
                          </div>
                        ))}
                      </div>
                    )}

                    <div className="jh-field">
                      <label>
                        Cover Letter / Câu trả lời AI soạn (có thể chỉnh sửa):
                      </label>
                      <textarea
                        rows={4}
                        className="jh-textarea"
                        value={coverVal}
                        onChange={(e) =>
                          setCoverDrafts((prev) => ({
                            ...prev,
                            [item.id]: e.target.value,
                          }))
                        }
                      />
                    </div>

                    <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                      <button
                        type="button"
                        className="jh-btn"
                        style={{ justifyContent: "center" }}
                        onClick={() => handleFocusBrowser(item.id)}
                      >
                        <ExternalLink size={13} />
                        Mở cửa sổ trình duyệt để xem & tự bấm Nộp
                      </button>

                      {wasManualOpened && (
                        <button
                          type="button"
                          className="jh-btn jh-btn-amber"
                          style={{ justifyContent: "center" }}
                          onClick={() => handleConfirmManualSubmit(item.id)}
                        >
                          <CheckCircle2 size={13} />
                          Tôi đã tự bấm Nộp xong → Chuyển job kế tiếp
                        </button>
                      )}

                      <button
                        type="button"
                        className="jh-btn jh-btn-success"
                        style={{ justifyContent: "center" }}
                        disabled={isSubmitting}
                        onClick={() => handleApproveAndSubmit(item)}
                      >
                        <CheckCircle2 size={13} />
                        {isSubmitting
                          ? "Đang bấm Nộp..."
                          : `Xác nhận cho AI bấm "${item.submitButtonLabel || "Nộp"}" ngay`}
                      </button>

                      <button
                        type="button"
                        className="jh-btn"
                        style={{ justifyContent: "center", color: "#fca5a5" }}
                        disabled={isSubmitting}
                        onClick={() => handleSkipApproval(item.id)}
                      >
                        <XCircle size={13} />
                        Bỏ qua job này
                      </button>
                    </div>
                  </div>
                );
              })
            )}

            {snapshot.history.length > 0 && (
              <div className="jh-card">
                <div className="jh-card-title">
                  <span>Lịch sử xử lý ({snapshot.history.length})</span>
                </div>
                <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                  {snapshot.history.slice(0, 20).map((h) => (
                    <div key={h.id} className="jh-history-item">
                      <div
                        style={{
                          display: "flex",
                          justifyContent: "space-between",
                          gap: 6,
                          fontWeight: 600,
                        }}
                      >
                        <span>
                          {h.jobTitle} @ {h.company}
                        </span>
                        <span style={{ color: "#38bdf8" }}>{h.matchScore}%</span>
                      </div>
                      <div style={{ color: "#94a3b8" }}>
                        {h.timestamp} · <strong>{h.outcome}</strong>
                        {h.note ? ` — ${h.note}` : ""}
                      </div>
                    </div>
                  ))}
                </div>
              </div>
            )}
          </div>
        </section>
      </main>

      {zoomImageB64 && (
        <div
          className="jh-modal-backdrop"
          onClick={() => setZoomImageB64(null)}
        >
          <img
            className="jh-modal-img"
            src={`data:image/jpeg;base64,${zoomImageB64}`}
            alt="Zoomed Screenshot"
          />
        </div>
      )}
    </div>
  );
};

export default JobHunterApp;
