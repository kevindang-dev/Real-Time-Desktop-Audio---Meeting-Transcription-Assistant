import React, { useEffect, useMemo, useRef } from "react";
import { buildPacedTokens, type PacedWord } from "../engine/lexicalPacer";

interface TeleprompterHUDProps {
  text: string;
  baseWpm: number;
  customJargon: string[];
  isPaused: boolean;
  isStreaming: boolean;
  isThinking?: boolean;
  isReadingScreen?: boolean;
  activeIndex: number;
  onAdvanceWord: (nextIndex: number) => void;
  onSelectWord: (index: number) => void;
  onRunDemo: () => void;
}

export const TeleprompterHUD: React.FC<TeleprompterHUDProps> = ({
  text,
  baseWpm,
  customJargon,
  isPaused,
  isStreaming,
  isThinking = false,
  isReadingScreen = false,
  activeIndex,
  onAdvanceWord,
  onSelectWord,
  onRunDemo,
}) => {
  const scrollContainerRef = useRef<HTMLDivElement | null>(null);
  const wordRefs = useRef<Map<number, HTMLSpanElement>>(new Map());

  const words: PacedWord[] = useMemo(
    () => buildPacedTokens(text, { baseWpm, customJargon }),
    [text, baseWpm, customJargon]
  );

  // Adaptive Lexical Pacing Timer: pauses longer on long & technical words without splitting them
  useEffect(() => {
    if (isPaused || words.length === 0) return;
    if (activeIndex >= words.length) return;

    if (isStreaming && activeIndex >= words.length - 1) return;

    const currentWord = words[activeIndex];
    if (!currentWord) return;

    const timer = window.setTimeout(() => {
      if (activeIndex + 1 < words.length) {
        onAdvanceWord(activeIndex + 1);
      }
    }, currentWord.dwellTimeMs);

    return () => window.clearTimeout(timer);
  }, [activeIndex, isPaused, isStreaming, words, onAdvanceWord]);

  // Keep the active word centered inside the Focal Zone so pupil sweep stays minimal
  useEffect(() => {
    const container = scrollContainerRef.current;
    const activeEl = wordRefs.current.get(activeIndex);
    if (!container || !activeEl) return;

    const targetTop =
      activeEl.offsetTop -
      container.clientHeight / 2 +
      activeEl.offsetHeight / 2;

    container.scrollTo({
      top: Math.max(0, targetTop),
      behavior: "smooth",
    });
  }, [activeIndex, words.length]);

  // Find active or upcoming (next 1-2 words) hard word pronunciation hint to prime the speaker
  const cueWord = useMemo(() => {
    for (let offset = 0; offset <= 2; offset++) {
      const candidate = words[activeIndex + offset];
      if (candidate?.pronunciationHint) {
        return { word: candidate, isUpcoming: offset > 0 };
      }
    }
    return null;
  }, [words, activeIndex]);

  if (!text.trim()) {
    if (isStreaming || isThinking || isReadingScreen) {
      return (
        <div className="teleprompter-stage">
          <div className="teleprompter-empty">
            <p style={{ color: "#7dd3fc" }}>
              {isReadingScreen
                ? "Đang đọc màn hình..."
                : "AI đang tổng hợp câu trả lời tiếng Anh..."}
            </p>
          </div>
        </div>
      );
    }
    return (
      <div className="teleprompter-stage">
        <div className="teleprompter-empty">
          <p>
            Khung HUD đã neo ngay dưới Webcam. Nhấn <strong>Thu âm</strong> để
            nghe tiếng cuộc họp, bấm <strong>Đọc màn hình (Alt+S)</strong> để
            giải đề/code trên màn hình, hoặc chạy thử nhịp đọc.
          </p>
          <button type="button" className="btn-secondary" onClick={onRunDemo}>
            Chạy thử Teleprompter
          </button>
        </div>
      </div>
    );
  }

  return (
    <div className="teleprompter-stage">
      {cueWord && (
        <div className="tp-pronounce-bar">
          <span className="tp-pronounce-tag">
            {cueWord.isUpcoming ? "Sắp đọc" : "Phát âm"}
          </span>
          <strong className="tp-pronounce-word">{cueWord.word.clean}</strong>
          <span className="tp-pronounce-arrow">→</span>
          <span className="tp-pronounce-guide">
            {cueWord.word.pronunciationHint}
          </span>
        </div>
      )}
      <div className="focal-zone-band" aria-hidden="true" />
      <div ref={scrollContainerRef} className="teleprompter-scroll">
        <div className="teleprompter-flow">
          {words.map((word, idx) => {
            const distance = Math.abs(idx - activeIndex);
            const stateClass =
              idx === activeIndex
                ? "active"
                : idx < activeIndex
                  ? distance <= 6
                    ? "near"
                    : "past"
                  : distance <= 8
                    ? "near"
                    : "upcoming";

            return (
              <React.Fragment key={word.id}>
                <span
                  ref={(el) => {
                    if (el) wordRefs.current.set(idx, el);
                    else wordRefs.current.delete(idx);
                  }}
                  onClick={() => onSelectWord(idx)}
                  title={`Dừng ${word.dwellTimeMs}ms (${word.multiplier}x${word.punctuationPauseMs ? ` +${word.punctuationPauseMs}ms nghỉ` : ""})`}
                  className={`tp-word ${stateClass} ${word.complexity}`}
                >
                  {word.raw}
                </span>{" "}
                {word.isLineBreakAfter && <span className="tp-linebreak" />}
              </React.Fragment>
            );
          })}
        </div>
      </div>
    </div>
  );
};
