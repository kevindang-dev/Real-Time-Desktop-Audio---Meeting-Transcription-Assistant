export type WordComplexity = "normal" | "medium" | "heavy";

export interface PacedWord {
  id: number;
  raw: string;
  clean: string;
  pronunciationHint: string | null;
  complexity: WordComplexity;
  multiplier: number;
  punctuationPauseMs: number;
  dwellTimeMs: number;
  isLineBreakAfter: boolean;
}

export interface PacingOptions {
  baseWpm: number;
  customJargon?: string[];
}

/**
 * Curated technical terminology & acronym dictionary for interview / architecture contexts.
 * Words here trigger the 2.5x adaptive slowdown so the speaker has ample time to articulate cleanly.
 */
export const TECH_DICTIONARY: ReadonlySet<string> = new Set([
  "api",
  "sdk",
  "sla",
  "slo",
  "sli",
  "sql",
  "nosql",
  "orm",
  "grpc",
  "graphql",
  "rest",
  "http",
  "https",
  "tls",
  "ssl",
  "tcp",
  "udp",
  "dns",
  "cdn",
  "aws",
  "gcp",
  "azure",
  "ci/cd",
  "devops",
  "oauth",
  "oidc",
  "jwt",
  "rbac",
  "abac",
  "csrf",
  "xss",
  "cors",
  "acid",
  "cap",
  "crud",
  "llm",
  "rag",
  "wasm",
  "raft",
  "paxos",
  "redis",
  "kafka",
  "nginx",
  "docker",
  "terraform",
  "ansible",
  "prometheus",
  "grafana",
  "cassandra",
  "dynamodb",
  "mongodb",
  "postgresql",
  "mysql",
  "sqlite",
  "kubernetes",
  "k8s",
  "websocket",
  "sse",
  "latency",
  "throughput",
  "sharding",
  "partitioning",
  "replication",
  "idempotency",
  "idempotent",
  "polymorphism",
  "microservices",
  "observability",
  "telemetry",
  "opentelemetry",
  "backpressure",
  "middleware",
  "concurrency",
  "asynchronous",
  "synchronization",
  "architecture",
  "scalability",
  "serialization",
  "deserialization",
  "authentication",
  "authorization",
  "cryptography",
  "deterministic",
  "virtualization",
  "containerization",
  "orchestration",
  "memoization",
  "recursion",
  "heuristic",
  "amortized",
  "monolith",
  "serverless",
  "embeddings",
  "transformer",
  "quorum",
  "consensus",
  "deadlock",
  "mutex",
  "semaphore",
  "resilience",
  "infrastructure",
  "maintainability",
  "interoperability",
  "distributed",
  "autoscaling",
  "milliseconds",
  "transactions",
  "tauri",
  "tokio",
  "wasapi",
]);

/**
 * Easy-to-read stressed pronunciation guides for common hard technical interview words.
 * Capitalized chunks mark the primary stress so the speaker hits the rhythm effortlessly.
 */
export const PRONUNCIATION_HINTS: Record<string, string> = {
  idempotency: "eye-DEM-puh-ten-see",
  idempotent: "eye-DEM-puh-tent",
  polymorphism: "pol-ee-MOR-fiz-um",
  microservices: "MY-kroh-ser-vis-ez",
  observability: "ob-zer-vuh-BIL-uh-tee",
  kubernetes: "koo-ber-NET-eez",
  postgresql: "POST-gres-Q-L",
  architecture: "AR-ki-tek-cher",
  implementation: "im-pluh-men-TAY-shun",
  synchronization: "sing-kruh-nuh-ZAY-shun",
  scalability: "skay-luh-BIL-uh-tee",
  asynchronous: "ay-SING-kruh-nuhs",
  authentication: "aw-then-ti-KAY-shun",
  authorization: "aw-thuh-ri-ZAY-shun",
  serialization: "seer-ee-uh-li-ZAY-shun",
  deserialization: "dee-seer-ee-uh-li-ZAY-shun",
  orchestration: "or-kes-TRAY-shun",
  deterministic: "dee-ter-muh-NIS-tik",
  virtualization: "ver-choo-uh-li-ZAY-shun",
  containerization: "kun-tay-ner-i-ZAY-shun",
  opentelemetry: "oh-pen-tuh-LEM-uh-tree",
  concurrency: "kun-KUR-en-see",
  telemetry: "tuh-LEM-uh-tree",
  backpressure: "BAK-presh-er",
  partitioning: "par-TISH-uh-ning",
  replication: "rep-li-KAY-shun",
  cryptography: "krip-TOG-ruh-fee",
  availability: "uh-vay-luh-BIL-uh-tee",
  consistency: "kun-SIS-ten-see",
  throughput: "THROO-put",
  latency: "LAY-ten-see",
  memoization: "mem-oh-i-ZAY-shun",
  middleware: "MID-ul-wair",
  heuristic: "hyoo-RIS-tik",
  amortized: "AM-er-tyzed",
  recursion: "ri-KER-zhun",
  consensus: "kun-SEN-sus",
  sharding: "SHAR-ding",
  monolith: "MON-uh-lith",
  serverless: "SER-ver-less",
  graphql: "GRAF-Q-L",
  grpc: "jee-ar-pee-SEE",
  oauth: "OH-awth",
  nginx: "en-jin-EKS",
  kafka: "KAF-kuh",
  redis: "RED-is",
  terraform: "TER-uh-form",
  prometheus: "pruh-MEE-thee-uhs",
  dynamodb: "DY-nuh-moh-dee-bee",
  cassandra: "kuh-SAN-druh",
  "ci/cd": "see-eye see-dee",
  websocket: "WEB-sok-et",
  embeddings: "em-BED-ingz",
  resilience: "ri-ZIL-yens",
  distributed: "dis-TRIB-yoo-tid",
  infrastructure: "IN-fruh-struk-cher",
  maintainability: "mayn-tay-nuh-BIL-uh-tee",
  interoperability: "in-ter-op-er-uh-BIL-uh-tee",
  autoscaling: "AW-toh-skay-ling",
  milliseconds: "MIL-i-sek-undz",
  transactions: "tran-ZAK-shunz",
};

export function stripPunctuation(raw: string): {
  leading: string;
  core: string;
  trailing: string;
} {
  const match = raw.match(/^([^A-Za-z0-9]*)(.*?)([^A-Za-z0-9]*)$/);
  if (!match) {
    return { leading: "", core: raw, trailing: "" };
  }
  return {
    leading: match[1] ?? "",
    core: match[2] ?? "",
    trailing: match[3] ?? "",
  };
}

export function isCamelOrAcronym(core: string): boolean {
  if (core.length < 2) return false;
  const uppercaseCount = (core.match(/[A-Z]/g) ?? []).length;
  if (uppercaseCount >= 2 && /^[A-Z0-9/-]+$/.test(core)) {
    return true;
  }
  if (/[a-z][A-Z]/.test(core)) {
    return true;
  }
  return false;
}

/**
 * Generate a lightweight phonetic reading cue for the helper bar (never splits the displayed word itself).
 */
export function getPronunciationHint(core: string): string | null {
  if (!core) return null;
  const lower = core.toLowerCase();
  if (PRONUNCIATION_HINTS[lower]) {
    return PRONUNCIATION_HINTS[lower];
  }

  if (/[a-z][A-Z]/.test(core)) {
    const parts = core.split(/(?<=[a-z])(?=[A-Z])/);
    if (parts.length > 1) {
      return parts.join(" - ");
    }
  }

  if (core.length >= 11) {
    const chunks: string[] = [];
    let current = "";
    const isVowel = (ch: string) => "aeiouyAEIOUY".includes(ch);
    for (let i = 0; i < core.length; i++) {
      current += core[i];
      const hasVowel = /[aeiouyAEIOUY]/.test(current);
      const remaining = core.length - 1 - i;
      if (
        hasVowel &&
        current.length >= 3 &&
        remaining >= 3 &&
        !isVowel(core[i]) &&
        isVowel(core[i + 1])
      ) {
        if (current.length >= 4) {
          chunks.push(current.slice(0, -1));
          current = core[i];
        } else {
          chunks.push(current);
          current = "";
        }
      }
    }
    if (current) {
      if (chunks.length > 0 && current.length <= 2) {
        chunks[chunks.length - 1] += current;
      } else {
        chunks.push(current);
      }
    }
    if (chunks.length > 1) {
      return chunks.join("-");
    }
  }

  return null;
}

export function computePunctuationPauseMs(
  trailing: string,
  isLineBreakAfter: boolean
): number {
  if (/[.!?…]/.test(trailing)) {
    return 550;
  }
  if (/[,;:]/.test(trailing)) {
    return 280;
  }
  if (isLineBreakAfter) {
    return 320;
  }
  return 0;
}

export function analyzeWord(
  raw: string,
  id: number,
  isLineBreakAfter: boolean,
  options: PacingOptions
): PacedWord {
  const clampedWpm = Math.min(260, Math.max(80, options.baseWpm || 145));
  const baseWordMs = 60_000 / clampedWpm;
  const { core, trailing } = stripPunctuation(raw);
  const lowerCore = core.toLowerCase();

  const customSet =
    options.customJargon && options.customJargon.length > 0
      ? new Set(options.customJargon.map((j) => j.trim().toLowerCase()))
      : null;

  const isInDict =
    TECH_DICTIONARY.has(lowerCore) || (customSet?.has(lowerCore) ?? false);
  const isCamelOrAcr = isCamelOrAcronym(core);

  let complexity: WordComplexity = "normal";
  let multiplier = 1.0;

  if (core.length >= 11 || isInDict || isCamelOrAcr) {
    complexity = "heavy";
    multiplier = 2.5;
  } else if (core.length >= 8) {
    complexity = "medium";
    multiplier = 1.8;
  }

  const punctuationPauseMs = computePunctuationPauseMs(
    trailing,
    isLineBreakAfter
  );
  const dwellTimeMs = Math.round(baseWordMs * multiplier + punctuationPauseMs);

  const pronunciationHint =
    complexity === "heavy" ? getPronunciationHint(core) : null;

  return {
    id,
    raw,
    clean: core,
    pronunciationHint,
    complexity,
    multiplier,
    punctuationPauseMs,
    dwellTimeMs,
    isLineBreakAfter,
  };
}

/**
 * Tokenize full or streamed text into PacedWords, preserving line breaks and keeping every word intact.
 */
export function buildPacedTokens(
  text: string,
  options: PacingOptions,
  startId = 0
): PacedWord[] {
  if (!text.trim()) return [];

  const tokens: PacedWord[] = [];
  const lines = text.split(/\r?\n/);
  let id = startId;

  for (let lineIdx = 0; lineIdx < lines.length; lineIdx++) {
    const lineWords = lines[lineIdx].trim().split(/\s+/).filter(Boolean);
    for (let wIdx = 0; wIdx < lineWords.length; wIdx++) {
      const isLastInLine = wIdx === lineWords.length - 1;
      const hasMoreLines = lineIdx < lines.length - 1;
      tokens.push(
        analyzeWord(lineWords[wIdx], id++, isLastInLine && hasMoreLines, options)
      );
    }
  }

  return tokens;
}

/**
 * Incremental tokenizer for live streaming: reuses already-complete prefix tokens
 * by object reference and only re-parses from the last safe whitespace/newline boundary.
 */
export function appendPacedTokens(
  prevTokens: PacedWord[],
  prevText: string,
  nextText: string,
  options: PacingOptions
): PacedWord[] {
  if (!nextText.trim()) return [];
  if (
    prevTokens.length === 0 ||
    !prevText ||
    !nextText.startsWith(prevText)
  ) {
    return buildPacedTokens(nextText, options, 0);
  }

  if (prevText === nextText) {
    return prevTokens;
  }

  // Find the last whitespace inside prevText so the token touching the stream boundary is safely re-parsed.
  const trimmedPrev = prevText.replace(/\s+$/, "");
  let cutPos = -1;
  for (let i = trimmedPrev.length - 1; i >= 0; i--) {
    const ch = trimmedPrev[i];
    if (ch === " " || ch === "\t" || ch === "\n" || ch === "\r") {
      cutPos = i + 1;
      break;
    }
  }

  if (cutPos <= 0) {
    return buildPacedTokens(nextText, options, 0);
  }

  // Count exact words in the frozen prefix [0..cutPos] so we keep their exact PacedWord object references.
  const frozenText = nextText.slice(0, cutPos);
  const frozenWordMatches = frozenText.trim().split(/\s+/).filter(Boolean);
  const keepCount = frozenWordMatches.length;

  if (keepCount === 0 || keepCount > prevTokens.length) {
    return buildPacedTokens(nextText, options, 0);
  }

  // If a trailing newline was just appended right after the frozen prefix's last word, re-parse one extra word.
  const safeKeepCount =
    prevTokens[keepCount - 1].isLineBreakAfter === false &&
    /[\r\n]/.test(nextText.slice(cutPos - 1, cutPos + 1))
      ? keepCount - 1
      : keepCount;

  if (safeKeepCount <= 0) {
    return buildPacedTokens(nextText, options, 0);
  }

  const tailStart =
    safeKeepCount === keepCount
      ? cutPos
      : Math.max(0, frozenText.lastIndexOf(prevTokens[safeKeepCount].raw));

  const tailTokens = buildPacedTokens(
    nextText.slice(tailStart),
    options,
    safeKeepCount
  );

  const prefix = prevTokens.slice(0, safeKeepCount);
  return prefix.concat(tailTokens);
}

export function recalculatePacing(
  words: PacedWord[],
  options: PacingOptions
): PacedWord[] {
  return words.map((w) =>
    analyzeWord(w.raw, w.id, w.isLineBreakAfter, options)
  );
}
