import React, { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import type { AudioLevelPayload } from "../types";

interface AudioStatusPillProps {
  listening: boolean;
  isStreaming: boolean;
  isPaused: boolean;
  hasAnswer: boolean;
  pipelineStatus: string;
}

/**
 * Isolated status & RMS meter pill.
 * Subscribes directly to high-frequency `audio:level` events (~60ms) so RMS meter
 * animations never trigger re-renders in App or TeleprompterHUD.
 */
export const AudioStatusPill: React.FC<AudioStatusPillProps> = React.memo(
  ({ listening, isStreaming, isPaused, hasAnswer, pipelineStatus }) => {
    const [rmsLevel, setRmsLevel] = useState(0);
    const [speechActive, setSpeechActive] = useState(false);

    useEffect(() => {
      let cancelled = false;
      const unlistenAll: Array<() => void> = [];

      const setup = async () => {
        try {
          const [uLevel, uStop, uErr] = await Promise.all([
            listen<AudioLevelPayload>("audio:level", (e) => {
              setRmsLevel(e.payload.rms);
              setSpeechActive(e.payload.speechActive);
            }),
            listen<void>("audio:stopped", () => {
              setRmsLevel(0);
              setSpeechActive(false);
            }),
            listen<string>("audio:error", () => {
              setRmsLevel(0);
              setSpeechActive(false);
            }),
          ]);
          if (cancelled) {
            uLevel();
            uStop();
            uErr();
          } else {
            unlistenAll.push(uLevel, uStop, uErr);
          }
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

    const meterBars = [0.4, 0.8, 1.0, 0.6].map((scale, idx) => {
      const normalized = Math.min(1, rmsLevel * 18 * scale);
      const heightPx = Math.max(2, Math.round(normalized * 11));
      return <span key={idx} style={{ height: `${heightPx}px` }} />;
    });

    const statusLabel = isStreaming
      ? "ĐANG STREAM"
      : isPaused && hasAnswer
        ? "TẠM DỪNG"
        : pipelineStatus === "reading_screen"
          ? "Đang đọc màn hình..."
          : pipelineStatus === "transcribing"
            ? "STT..."
            : pipelineStatus === "thinking"
              ? "AI NGHĨ..."
              : listening
                ? speechActive
                  ? "CÓ GIỌNG"
                  : "ĐANG NGHE"
                : "SẴN SÀNG";

    const statusClass =
      isStreaming || pipelineStatus === "reading_screen"
        ? "streaming"
        : isPaused && hasAnswer
          ? "paused"
          : listening
            ? "listening"
            : "";

    return (
      <span className={`hud-status-pill ${statusClass}`}>
        {listening && <span className="hud-meter">{meterBars}</span>}
        {statusLabel}
      </span>
    );
  }
);
