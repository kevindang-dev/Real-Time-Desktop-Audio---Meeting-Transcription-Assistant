import React, { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { LogicalSize } from "@tauri-apps/api/dpi";
import {
  Crosshair,
  Eraser,
  Mic,
  MicOff,
  MousePointerClick,
  Pause,
  Play,
  ScanEye,
  Send,
  Settings,
  ShieldCheck,
  Sparkles,
  Square,
} from "lucide-react";
import { AudioStatusPill } from "./components/AudioStatusPill";
import { LiveTranscriptBar } from "./components/LiveTranscriptBar";
import { SettingsDrawer } from "./components/SettingsDrawer";
import { TelemetryBadge } from "./components/TelemetryBadge";
import { TeleprompterHUD } from "./components/TeleprompterHUD";
import {
  type AppConfig,
  type AudioDeviceInfo,
  DEFAULT_CONFIG,
  type GeminiWebSessionStatus,
  type PipelineErrorEvent,
  type ScreenCapturingEvent,
  type StealthStatus,
  type StreamDoneEvent,
  type TokenEvent,
  type TranscriptEvent,
} from "./types";

const DEMO_ANSWER = `In my last distributed system, I prevented duplicate charges using idempotency keys backed by PostgreSQL transactions and Redis locks.

Every client request carried a unique UUID header, so retries returned the cached response instead of triggering side effects.

For observability and scalability across microservices, we exported OpenTelemetry traces to Prometheus, keeping p99 latency under 45 milliseconds during Kubernetes autoscaling.`;

export function App() {
  const [config, setConfig] = useState<AppConfig>(DEFAULT_CONFIG);
  const [stealth, setStealth] = useState<StealthStatus | null>(null);
  const [devices, setDevices] = useState<AudioDeviceInfo[]>([]);
  const [selectedDevice, setSelectedDevice] = useState("");
  const [listening, setListening] = useState(false);
  const [pipelineStatus, setPipelineStatus] = useState<string>("idle");

  const [demoQuestion, setDemoQuestion] = useState<string | undefined>(
    undefined
  );
  const [answerText, setAnswerText] = useState("");
  const [activeWordIdx, setActiveWordIdx] = useState(0);
  const [isPaused, setIsPaused] = useState(false);
  const [isStreaming, setIsStreaming] = useState(false);
  const [clickThrough, setClickThrough] = useState(false);
  const [showSettings, setShowSettings] = useState(false);
  const [manualInput, setManualInput] = useState("");
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [noticeMsg, setNoticeMsg] = useState<string | null>(null);
  const [webSessionStatus, setWebSessionStatus] =
    useState<GeminiWebSessionStatus | null>(null);
  const [primingSession, setPrimingSession] = useState(false);

  const activeGenRef = useRef<number>(0);
  const hasFirstTokenRef = useRef<boolean>(false);
  const pendingDeltaRef = useRef<string>("");
  const rafIdRef = useRef<number | null>(null);

  const cancelPendingDeltaFlush = useCallback(() => {
    if (rafIdRef.current !== null) {
      window.cancelAnimationFrame(rafIdRef.current);
      rafIdRef.current = null;
    }
    pendingDeltaRef.current = "";
    hasFirstTokenRef.current = false;
  }, []);

  // Sync CSS design variables with HUD typography & narrow reading column bounds
  useEffect(() => {
    const root = document.documentElement;
    root.style.setProperty("--column-width", `${config.columnWidthPx}px`);
    root.style.setProperty("--prompt-font-size", `${config.fontSizePx}px`);
  }, [config.columnWidthPx, config.fontSizePx]);

  // Initial Tauri bootstrap + event subscriptions
  useEffect(() => {
    let cancelled = false;
    const unlistenAll: Array<() => void> = [];

    const register = async <T,>(
      event: string,
      handler: (payload: T) => void
    ) => {
      const unlisten = await listen<T>(event, (e) => handler(e.payload));
      if (cancelled) {
        unlisten();
      } else {
        unlistenAll.push(unlisten);
      }
    };

    const init = async () => {
      try {
        const [loadedCfg, stealthInfo, audioDevs, sessionSt] = await Promise.all([
          invoke<AppConfig>("get_config"),
          invoke<StealthStatus>("get_stealth_status"),
          invoke<AudioDeviceInfo[]>("list_audio_devices"),
          invoke<GeminiWebSessionStatus>("get_gemini_web_session_status"),
        ]);
        if (cancelled) return;
        setConfig(loadedCfg);
        setStealth(stealthInfo);
        setClickThrough(stealthInfo.clickThrough);
        setDevices(audioDevs);
        setWebSessionStatus(sessionSt);
      } catch (err) {
        console.warn("Running outside Tauri or init warning:", err);
      }

      try {
        await Promise.all([
          register<string>("pipeline:status", (p) => {
            setPipelineStatus(p);
          }),
          register<TranscriptEvent>("stt:transcript", (p) => {
            activeGenRef.current = p.generationId;
            cancelPendingDeltaFlush();
            setDemoQuestion(undefined);
            setAnswerText("");
            setActiveWordIdx(0);
            setIsPaused(false);
            setIsStreaming(true);
            setErrorMsg(null);
            setNoticeMsg(null);
          }),
          register<ScreenCapturingEvent>("screen:capturing", (p) => {
            activeGenRef.current = p.generationId;
            cancelPendingDeltaFlush();
            setDemoQuestion(undefined);
            setAnswerText("");
            setActiveWordIdx(0);
            setIsPaused(false);
            setIsStreaming(false);
            setPipelineStatus("reading_screen");
            setErrorMsg(null);
            setNoticeMsg(null);
          }),
          register<TokenEvent>("llm-delta", (p) => {
            if (p.generationId !== activeGenRef.current) return;
            // Zero-buffer first-token render: flush first token synchronously at 0ms delay,
            // then coalesce high-frequency subsequent chunks within 1 animation frame.
            if (!hasFirstTokenRef.current) {
              hasFirstTokenRef.current = true;
              setIsStreaming(true);
              setAnswerText((prev) => prev + p.token);
              return;
            }
            pendingDeltaRef.current += p.token;
            if (rafIdRef.current === null) {
              rafIdRef.current = window.requestAnimationFrame(() => {
                rafIdRef.current = null;
                const chunk = pendingDeltaRef.current;
                if (chunk) {
                  pendingDeltaRef.current = "";
                  setAnswerText((prev) => prev + chunk);
                }
              });
            }
          }),
          register<StreamDoneEvent>("ai:done", (p) => {
            if (p.generationId !== activeGenRef.current) return;
            if (rafIdRef.current !== null) {
              window.cancelAnimationFrame(rafIdRef.current);
              rafIdRef.current = null;
            }
            const leftover = pendingDeltaRef.current;
            pendingDeltaRef.current = "";
            if (leftover) {
              setAnswerText((prev) => prev + leftover);
            }
            setIsStreaming(false);
          }),
          register<PipelineErrorEvent>("ai:error", (p) => {
            cancelPendingDeltaFlush();
            setIsStreaming(false);
            setErrorMsg(`[Lỗi ${p.stage.toUpperCase()}] ${p.message}`);
          }),
          register<{ message: string }>("ai:notice", (p) => {
            setNoticeMsg(p.message);
          }),
          register<string>("audio:started", () => {
            setErrorMsg(null);
            setListening(true);
            setPipelineStatus((prev) => (prev === "idle" ? "listening" : prev));
          }),
          register<void>("audio:stopped", () => {
            setListening(false);
            setPipelineStatus((prev) => (prev === "listening" ? "idle" : prev));
          }),
          register<string>("audio:error", (p) => {
            setListening(false);
            setPipelineStatus((prev) => (prev === "listening" ? "idle" : prev));
            setErrorMsg(p);
          }),
          register<void>("teleprompter:toggle-pause", () => {
            setIsPaused((prev) => !prev);
          }),
          register<number>("teleprompter:speed-delta", (delta) => {
            setConfig((prev) => {
              const nextWpm = Math.min(260, Math.max(80, prev.baseWpm + delta));
              const updated = { ...prev, baseWpm: nextWpm };
              invoke("update_config", { newConfig: updated }).catch(() => {});
              return updated;
            });
          }),
          register<void>("hud:clear", () => {
            activeGenRef.current += 1;
            cancelPendingDeltaFlush();
            setDemoQuestion(undefined);
            setAnswerText("");
            setActiveWordIdx(0);
            setIsStreaming(false);
            setErrorMsg(null);
            setNoticeMsg(null);
          }),
          register<boolean>("hud:click-through", (val) => {
            setClickThrough(val);
          }),
          register<AppConfig>("config:updated", (cfg) => {
            setConfig(cfg);
          }),
          register<GeminiWebSessionStatus>("gemini-web:session-status", (st) => {
            setWebSessionStatus(st);
          }),
        ]);
      } catch {
        // Ignore when previewed in plain browser
      }
    };

    init();
    return () => {
      cancelled = true;
      cancelPendingDeltaFlush();
      unlistenAll.forEach((fn) => fn());
    };
  }, [cancelPendingDeltaFlush]);

  // Expand window slightly when settings drawer is open, snap back when closed
  useEffect(() => {
    const resize = async () => {
      try {
        const win = getCurrentWebviewWindow();
        await win.setSize(
          new LogicalSize(620, showSettings ? 620 : 350)
        );
      } catch {
        // Ignore in web preview
      }
    };
    resize();
  }, [showSettings]);

  const handleSelectDevice = (deviceName: string) => {
    setSelectedDevice(deviceName);
    invoke("set_preferred_audio_device", {
      deviceName: deviceName || null,
    }).catch(() => {});
  };

  const handleStartListening = async () => {
    if (listening) return;
    setErrorMsg(null);
    try {
      await invoke<string>("start_listening", {
        deviceName: selectedDevice || null,
      });
      setListening(true);
      setPipelineStatus((prev) => (prev === "idle" ? "listening" : prev));
    } catch (err) {
      setErrorMsg(String(err));
    }
  };

  const handleStopListening = async () => {
    if (!listening) return;
    setErrorMsg(null);
    try {
      await invoke("stop_listening");
      setListening(false);
      setPipelineStatus((prev) => (prev === "listening" ? "idle" : prev));
    } catch (err) {
      setErrorMsg(String(err));
    }
  };

  const handleCaptureScreen = async () => {
    if (clickThrough) return;
    setErrorMsg(null);
    setNoticeMsg(null);
    try {
      await invoke("capture_and_analyze_screen");
    } catch (err) {
      setErrorMsg(String(err));
    }
  };

  const handleClear = async () => {
    activeGenRef.current += 1;
    cancelPendingDeltaFlush();
    setDemoQuestion(undefined);
    setAnswerText("");
    setActiveWordIdx(0);
    setIsStreaming(false);
    setErrorMsg(null);
    setNoticeMsg(null);
    try {
      await invoke("clear_session");
    } catch {
      // Ignore in web preview
    }
  };

  const handleToggleClickThrough = async () => {
    try {
      const next = await invoke<boolean>("toggle_click_through", {
        enabled: null,
      });
      setClickThrough(next);
    } catch {
      setClickThrough((prev) => !prev);
    }
  };

  const handleSaveConfig = async (next: AppConfig) => {
    try {
      const saved = await invoke<AppConfig>("update_config", {
        newConfig: next,
      });
      setConfig(saved);
    } catch (err) {
      const isTauri = Boolean(
        (window as unknown as { __TAURI_INTERNALS__?: unknown })
          .__TAURI_INTERNALS__
      );
      if (!isTauri) {
        setConfig(next);
        return;
      }
      throw err;
    }
  };

  const handleAskManual = async (e: React.FormEvent) => {
    e.preventDefault();
    const q = manualInput.trim();
    if (!q) return;
    setManualInput("");
    setErrorMsg(null);
    setNoticeMsg(null);
    try {
      await invoke("ask_manual_question", { question: q });
    } catch (err) {
      setErrorMsg(String(err));
    }
  };

  const handleRunDemo = useCallback(() => {
    setShowSettings(false);
    setErrorMsg(null);
    setNoticeMsg(null);
    cancelPendingDeltaFlush();
    setDemoQuestion(
      "How did you handle idempotency and observability in your microservices?"
    );
    setAnswerText(DEMO_ANSWER);
    setActiveWordIdx(0);
    setIsPaused(false);
    setIsStreaming(false);
  }, [cancelPendingDeltaFlush]);

  const handleSelectWord = useCallback((idx: number) => {
    setActiveWordIdx(idx);
    setIsPaused(false);
  }, []);

  const handlePrimeSession = useCallback(async () => {
    if (primingSession) return;
    setPrimingSession(true);
    setErrorMsg(null);
    setNoticeMsg(null);
    try {
      const status = await invoke<GeminiWebSessionStatus>(
        "prime_interview_session"
      );
      setWebSessionStatus(status);
    } catch (err) {
      setErrorMsg(String(err));
    } finally {
      setPrimingSession(false);
    }
  }, [primingSession]);

  const isSessionPrimed = webSessionStatus
    ? webSessionStatus.primed
    : config.geminiWebPrimed;

  return (
    <div className={`hud-shell ${clickThrough ? "click-through" : ""}`}>
      <header className="hud-topbar">
        <div className="hud-drag-area" data-tauri-drag-region>
          <span
            className={`hud-brand-dot ${stealth?.captureExcluded ? "" : "warn"}`}
          />
          <span
            className={`hud-stealth-tag ${stealth?.captureExcluded ? "" : "warn"}`}
            title={
              stealth?.detail ?? "Trạng thái tàng hình khi chia sẻ màn hình"
            }
          >
            <ShieldCheck
              size={11}
              style={{ verticalAlign: "-1px", marginRight: 3 }}
            />
            {stealth?.captureExcluded ? "ẨN MÀN" : "HUD"}
          </span>
          <AudioStatusPill
            listening={listening}
            isStreaming={isStreaming}
            isPaused={isPaused}
            hasAnswer={Boolean(answerText)}
            pipelineStatus={pipelineStatus}
          />
          {config.connectionMode === "gemini_web" && (
            <>
              <span
                className={`hud-prime-pill ${
                  isSessionPrimed ? "primed" : "unprimed"
                }`}
                title={
                  isSessionPrimed
                    ? `Đã nạp luật cho "${
                        webSessionStatus?.chatName || config.geminiWebChatName
                      }"${
                        webSessionStatus?.primedUrl
                          ? ` (${webSessionStatus.primedUrl})`
                          : ""
                      }`
                    : `Chưa nạp luật cho "${
                        webSessionStatus?.chatName || config.geminiWebChatName
                      }". Bấm "Nạp luật 1 lần" để khởi tạo.`
                }
              >
                {isSessionPrimed ? "Session: Primed ✓" : "Chưa nạp luật"}
              </span>
              <button
                type="button"
                className={`hud-btn hud-btn-prime ${
                  isSessionPrimed ? "" : "needs-prime"
                }`}
                onClick={handlePrimeSession}
                disabled={primingSession || clickThrough}
                title={
                  isSessionPrimed
                    ? "Re-prime: Gửi lại Master Prompt 1 lần (khi vừa sửa CV hoặc skill)"
                    : "Nạp luật 1 lần (Prime) vào cuộc trò chuyện cố định"
                }
              >
                <Sparkles size={11} />
                {primingSession
                  ? "Đang nạp..."
                  : isSessionPrimed
                    ? "Re-prime"
                    : "Nạp luật 1 lần"}
              </button>
            </>
          )}
        </div>

        <div className="hud-actions">
          <span className="hud-wpm-badge" title="Tốc độ đọc nền hiện tại">
            {config.baseWpm} WPM
          </span>

          <button
            type="button"
            className={`hud-btn hud-btn-vision ${
              pipelineStatus === "reading_screen" ? "active" : ""
            }`}
            onClick={handleCaptureScreen}
            disabled={clickThrough}
            title="Chụp & đọc đề bài/code trên màn hình chính (Alt+S)"
          >
            <ScanEye size={12} />
            Đọc màn hình (Alt+S)
          </button>

          <button
            type="button"
            className={`hud-btn ${listening ? "mic-on" : ""}`}
            onClick={handleStartListening}
            disabled={listening}
            title={
              listening
                ? "Đang thu âm thanh hệ thống (Alt+X để dừng)"
                : "Bắt đầu thu âm thanh hệ thống (Alt+X)"
            }
          >
            {listening ? <Mic size={12} /> : <MicOff size={12} />}
            {listening ? "Đang thu" : "Thu âm"}
          </button>

          <button
            type="button"
            className={`hud-btn hud-btn-stop ${listening ? "active" : ""}`}
            onClick={handleStopListening}
            disabled={!listening}
            title="Dừng thu âm thanh hệ thống (Alt+X)"
          >
            <Square size={10} fill="currentColor" />
            Dừng thu
          </button>

          <button
            type="button"
            className="hud-btn"
            onClick={() => setIsPaused((p) => !p)}
            title="Tạm dừng / Tiếp tục chạy chữ (Alt+P)"
          >
            {isPaused ? <Play size={12} /> : <Pause size={12} />}
          </button>

          <button
            type="button"
            className={`hud-btn ${clickThrough ? "active" : ""}`}
            onClick={handleToggleClickThrough}
            title="Bật/tắt chế độ bấm xuyên chuột (Alt+K)"
          >
            <MousePointerClick size={12} />
          </button>

          <button
            type="button"
            className="hud-btn"
            onClick={() => invoke("recenter_hud").catch(() => {})}
            title="Đưa HUD về chính giữa mép trên dưới Webcam"
          >
            <Crosshair size={12} />
          </button>

          <button
            type="button"
            className="hud-btn"
            onClick={handleClear}
            title="Xóa nhanh màn hình (Alt+C)"
          >
            <Eraser size={12} />
          </button>

          <button
            type="button"
            className={`hud-btn ${showSettings ? "active" : ""}`}
            onClick={() => setShowSettings((s) => !s)}
            title="Cài đặt AI, API Key & Ngữ cảnh CV"
          >
            <Settings size={12} />
          </button>
        </div>
      </header>

      {showSettings ? (
        <SettingsDrawer
          config={config}
          devices={devices}
          selectedDevice={selectedDevice}
          stealth={stealth}
          sessionStatus={webSessionStatus}
          primingSession={primingSession}
          onPrimeSession={handlePrimeSession}
          onSelectDevice={handleSelectDevice}
          onSave={handleSaveConfig}
          onClose={() => setShowSettings(false)}
          onRunDemo={handleRunDemo}
        />
      ) : (
        <>
          <LiveTranscriptBar demoQuestion={demoQuestion} />

          {noticeMsg && <div className="hud-notice-banner">{noticeMsg}</div>}
          {errorMsg && <div className="hud-error-banner">{errorMsg}</div>}

          <TeleprompterHUD
            text={answerText}
            baseWpm={config.baseWpm}
            customJargon={config.customJargon}
            isPaused={isPaused}
            isStreaming={isStreaming}
            isThinking={pipelineStatus === "thinking"}
            isReadingScreen={pipelineStatus === "reading_screen"}
            activeIndex={activeWordIdx}
            onAdvanceWord={setActiveWordIdx}
            onSelectWord={handleSelectWord}
            onRunDemo={handleRunDemo}
          />

          <footer className="hud-footer">
            <form className="hud-quick-ask" onSubmit={handleAskManual}>
              <input
                type="text"
                placeholder="Nhập câu hỏi phỏng vấn thủ công..."
                value={manualInput}
                onChange={(e) => setManualInput(e.target.value)}
              />
              <button
                type="submit"
                className="hud-btn"
                title="Gửi câu hỏi tới AI"
              >
                <Send size={11} />
              </button>
            </form>
            <div className="hud-footer-bottom">
              <div className="hud-hotkey-strip">
                <span>
                  <kbd>Alt+S</kbd> Đọc màn · <kbd>Alt+X</kbd> Thu/Dừng ·{" "}
                  <kbd>Alt+H</kbd> Ẩn · <kbd>Alt+P</kbd> Dừng chữ ·{" "}
                  <kbd>Alt+↑/↓</kbd> Tốc độ · <kbd>Alt+C</kbd> Xóa ·{" "}
                  <kbd>Alt+K</kbd>{" "}
                  {clickThrough ? "Mở khóa chuột" : "Xuyên chuột"}
                </span>
              </div>
              <TelemetryBadge />
            </div>
          </footer>
        </>
      )}
    </div>
  );
}

export default App;
