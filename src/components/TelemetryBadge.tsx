import React, { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import type { PipelineTelemetryEvent } from "../types";

/**
 * Compact latency telemetry badge (`STT: Xms | AI: Yms | Total: Zms`).
 * Subscribes directly to `pipeline:telemetry` so updates never re-render TeleprompterHUD.
 */
export const TelemetryBadge: React.FC = React.memo(() => {
  const [telemetry, setTelemetry] = useState<PipelineTelemetryEvent | null>(
    null
  );

  useEffect(() => {
    let cancelled = false;
    const unlistenAll: Array<() => void> = [];

    const setup = async () => {
      try {
        const [uTel, uClear] = await Promise.all([
          listen<PipelineTelemetryEvent>("pipeline:telemetry", (e) => {
            setTelemetry(e.payload);
          }),
          listen<void>("hud:clear", () => {
            setTelemetry(null);
          }),
        ]);
        if (cancelled) {
          uTel();
          uClear();
        } else {
          unlistenAll.push(uTel, uClear);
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

  if (!telemetry) return null;

  const tier =
    telemetry.totalE2eMs <= 1000
      ? "fast"
      : telemetry.totalE2eMs <= 1800
        ? "ok"
        : "slow";

  return (
    <div
      className={`hud-telemetry-badge ${tier}`}
      title={`STT (${telemetry.sttProvider}) -> LLM (${telemetry.llmProvider})`}
    >
      STT: {telemetry.sttMs}ms | AI: {telemetry.llmTtftMs}ms | Total:{" "}
      {telemetry.totalE2eMs}ms
    </div>
  );
});
