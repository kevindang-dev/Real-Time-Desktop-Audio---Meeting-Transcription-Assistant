import { describe, expect, it } from "vitest";
import {
  analyzeWord,
  appendPacedTokens,
  buildPacedTokens,
  getPronunciationHint,
  recalculatePacing,
} from "./lexicalPacer";

describe("Adaptive Lexical Teleprompter Engine", () => {
  const defaultOpts = { baseWpm: 145 };
  const baseMs = 60_000 / 145; // ~413.79ms

  it("uses base WPM (~414ms at 145 WPM) for short common words", () => {
    const word = analyzeWord("system", 0, false, defaultOpts);
    expect(word.complexity).toBe("normal");
    expect(word.multiplier).toBe(1.0);
    expect(word.dwellTimeMs).toBe(Math.round(baseMs));
    expect(word.raw).toBe("system");
  });

  it("applies 1.8x slowdown for words >= 8 chars (< 11 chars, non-dictionary)", () => {
    const word = analyzeWord("approach", 0, false, defaultOpts);
    expect(word.complexity).toBe("medium");
    expect(word.multiplier).toBe(1.8);
    expect(word.dwellTimeMs).toBe(Math.round(baseMs * 1.8));
  });

  it("keeps technical words intact and applies 2.5x slowdown + pronunciation hint", () => {
    const idem = analyzeWord("idempotency", 0, false, defaultOpts);
    expect(idem.raw).toBe("idempotency");
    expect(idem.complexity).toBe("heavy");
    expect(idem.multiplier).toBe(2.5);
    expect(idem.dwellTimeMs).toBe(Math.round(baseMs * 2.5));
    expect(idem.pronunciationHint).toBe("eye-DEM-puh-ten-see");

    const k8s = analyzeWord("Kubernetes", 1, false, defaultOpts);
    expect(k8s.raw).toBe("Kubernetes");
    expect(k8s.complexity).toBe("heavy");
    expect(k8s.multiplier).toBe(2.5);
    expect(k8s.pronunciationHint).toBe("koo-ber-NET-eez");
  });

  it("applies 2.5x slowdown for camelCase and ALL-CAPS acronyms", () => {
    const camel = analyzeWord("useEffect", 0, false, defaultOpts);
    expect(camel.complexity).toBe("heavy");
    expect(camel.multiplier).toBe(2.5);
    expect(camel.pronunciationHint).toBe("use - Effect");

    const acr = analyzeWord("GRPC", 1, false, defaultOpts);
    expect(acr.complexity).toBe("heavy");
    expect(acr.multiplier).toBe(2.5);
  });

  it("adds +280ms for comma/semicolon and +550ms for sentence-ending punctuation", () => {
    const commaWord = analyzeWord("scalability,", 0, false, defaultOpts);
    expect(commaWord.multiplier).toBe(2.5);
    expect(commaWord.punctuationPauseMs).toBe(280);
    expect(commaWord.dwellTimeMs).toBe(Math.round(baseMs * 2.5 + 280));

    const periodWord = analyzeWord("today.", 1, false, defaultOpts);
    expect(periodWord.multiplier).toBe(1.0);
    expect(periodWord.punctuationPauseMs).toBe(550);
    expect(periodWord.dwellTimeMs).toBe(Math.round(baseMs + 550));
  });

  it("supports custom user jargon and live WPM recalculation", () => {
    const tokens = buildPacedTokens("We use ClickHouse here.\nNext point.", {
      baseWpm: 145,
      customJargon: ["clickhouse"],
    });
    expect(tokens).toHaveLength(6);
    expect(tokens[2].complexity).toBe("heavy");
    expect(tokens[3].isLineBreakAfter).toBe(true);

    const faster = recalculatePacing(tokens, {
      baseWpm: 200,
      customJargon: ["clickhouse"],
    });
    expect(faster[0].dwellTimeMs).toBeLessThan(tokens[0].dwellTimeMs);
  });

  it("generates fallback phonetic separation only in helper hint for unseen long words", () => {
    const hint = getPronunciationHint("hyperparameterization");
    expect(hint).toBeTruthy();
    expect(hint).toContain("-");
  });

  it("incrementally appends streamed tokens while preserving completed prefix references", () => {
    const t1 = appendPacedTokens([], "", "We use Redis", defaultOpts);
    expect(t1.map((w) => w.raw)).toEqual(["We", "use", "Redis"]);

    const t2 = appendPacedTokens(
      t1,
      "We use Redis",
      "We use Redis locks for idempotency.",
      defaultOpts
    );
    expect(t2.map((w) => w.raw)).toEqual([
      "We",
      "use",
      "Redis",
      "locks",
      "for",
      "idempotency.",
    ]);
    // Completed prefix tokens keep exact object identity for React.memo
    expect(t2[0]).toBe(t1[0]);
    expect(t2[1]).toBe(t1[1]);
  });
});
