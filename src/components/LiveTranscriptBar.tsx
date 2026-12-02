import React, { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import type {
  InterimTranscriptEvent,
  ScreenCapturingEvent,
  TranscriptEvent,
} from "../types";

interface LiveTranscriptBarProps {
  demoQuestion?: string;
}

/**
 * Isolated live transcript bar.
 * Renders real-time Deepgram / progressive STT interim text while the speaker is talking,
 * and finalizes cleanly on `stt:transcript` without re-rendering TeleprompterHUD.
 */
export const LiveTranscriptBar: React.FC<LiveTranscriptBarProps> = React.memo(
  ({ demoQuestion }) => {
    const [text, setText] = useState("");
    const [isLiveInterim, setIsLiveInterim] = useState(false);

    useEffect(() => {
      if (demoQuestion !== undefined) {
        setText(demoQuestion);
        setIsLiveInterim(false);
      }
    }, [demoQuestion]);

    useEffect(() => {
      let cancelled = false;
      const unlistenAll: Array<() => void> = [];

      const setup = async () => {
        try {
          const [uInterim, uFinal, uScreen, uClear] = await Promise.all([
            listen<InterimTranscriptEvent>("stt:interim", (e) => {
              if (!e.payload.text.trim()) return;
              setText(e.payload.text);
              setIsLiveInterim(!e.payload.isFinal);
            }),
            listen<TranscriptEvent>("stt:transcript", (e) => {
              setText(e.payload.text);
              setIsLiveInterim(false);
            }),
            listen<ScreenCapturingEvent>("screen:capturing", (e) => {
              setText(e.payload.label);
              setIsLiveInterim(false);
            }),
            listen<void>("hud:clear", () => {
              setText("");
              setIsLiveInterim(false);
            }),
          ]);
          if (cancelled) {
            uInterim();
            uFinal();
            uScreen();
            uClear();
          } else {
            unlistenAll.push(uInterim, uFinal, uScreen, uClear);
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

    if (!text) return null;

    return (
      <div className="hud-question-bar" title={text}>
        {isLiveInterim ? (
          <span className="hud-live-badge">
            <span className="hud-live-dot" />
            LIVE
          </span>
        ) : (
          <strong>Câu hỏi:</strong>
        )}
        {text}
      </div>
    );
  }
);
