export type ConnectionMode = "gemini_web" | "api_key";

export type SttProvider =
  | "auto"
  | "deepgram_ws"
  | "groq_whisper"
  | "openai_whisper"
  | "gemini_stt";

export type LlmProvider = "auto" | "gemini" | "groq" | "openai";

export interface AppConfig {
  connectionMode: ConnectionMode;
  geminiWebUrl: string;
  geminiWebChatName: string;
  geminiWebPrimed: boolean;
  geminiWebPrimedUrl: string;
  geminiWebPrimingPrompt: string;
  geminiWebAutoPrimeNewChat: boolean;
  sttProvider: SttProvider;
  sttModel: string;
  deepgramApiKey: string;
  deepgramModel: "nova-3" | "nova-2";
  groqApiKey: string;
  openaiApiKey: string;
  llmProvider: LlmProvider;
  llmModel: string;
  geminiApiKey: string;
  enableGoogleSearch: boolean;
  personalContext: string;
  responseLanguage: "English" | "Bilingual";
  vadSilenceMs: number;
  vadRmsThreshold: number;
  baseWpm: number;
  columnWidthPx: number;
  fontSizePx: number;
  customJargon: string[];
  autoAttachScreenOnVoice: boolean;
}

export interface StealthStatus {
  captureExcluded: boolean;
  toolWindowApplied: boolean;
  clickThrough: boolean;
  topCenterPositioned: boolean;
  platform: string;
  detail: string;
}

export interface AudioDeviceInfo {
  name: string;
  isDefault: boolean;
}

export interface AudioLevelPayload {
  rms: number;
  speechActive: boolean;
  deviceName: string;
}

export interface InterimTranscriptEvent {
  text: string;
  isFinal: boolean;
  provider: string;
}

export interface TranscriptEvent {
  generationId: number;
  text: string;
  sttMs: number;
}

export interface PipelineTelemetryEvent {
  generationId: number;
  sttMs: number;
  llmTtftMs: number;
  totalE2eMs: number;
  sttProvider: string;
  llmProvider: string;
}

export interface ScreenCapturingEvent {
  generationId: number;
  label: string;
}

export interface TokenEvent {
  generationId: number;
  token: string;
}

export interface StreamDoneEvent {
  generationId: number;
  fullText: string;
  latencyMs: number;
}

export interface PipelineErrorEvent {
  stage: string;
  message: string;
}

export interface GeminiWebSessionStatus {
  primed: boolean;
  chatName: string;
  primedUrl: string;
  currentUrl: string;
  matchesPrimedChat: boolean;
}

export const DEFAULT_GEMINI_WEB_PRIMING_PROMPT = `You are my live technical interview copilot for this entire conversation.

1. ZERO-LATENCY INTERVIEW SKILL:
- From the very next message onward, every message I send is a real interview question (raw question text only, or a screenshot/audio with no extra instructions).
- Answer directly from the very first word. NEVER use filler openings ("That's a great question", "Sure, I can help", "Certainly"), NEVER repeat the question, and NEVER write wrap-up conclusions ("In conclusion", "Overall").
- Optimal length: 3–5 short sentences (speakable in 20–40 seconds). Prioritize practical engineering specifics, concrete numbers, and my background below.
- If a screenshot is attached, read the problem/code/MCQ and state the exact answer or fix in the first 5 words, followed by a brief spoken explanation.

2. HUMANIZER SKILL (SPOKEN CONVERSATIONAL TONE):
- Write strictly in natural spoken conversational tone, like a real software engineer talking face-to-face—never like AI-generated prose.
- Strictly ban AI clichés and stiff transitions: delve, leverage, utilize, tapestry, crucial, seamless, robust, furthermore, moreover, additionally, it is important to note.
- Mix short and medium sentences naturally. Use first person ("I", "we", "In my project..."), contractions ("I'm", "we'd", "didn't"), and natural spoken connectors ("Basically", "In practice", "The tricky part was", "So what I did was...").
- Output plain speakable paragraphs only—no markdown headings, no bullet lists, no bolding.

3. CONTEXT CONTINUITY & LANGUAGE:
- Automatically understand follow-up questions based on the immediately preceding answer in this conversation.
- {{LANGUAGE_RULE}}

CANDIDATE BACKGROUND / CV:
{{CV_CONTEXT}}

Chỉ áp dụng các luật và skill trên cho toàn bộ các tin nhắn sau trong cuộc trò chuyện này. Nếu đã hiểu, chỉ trả lời đúng 1 từ duy nhất: READY.`;

export const DEFAULT_CONFIG: AppConfig = {
  connectionMode: "gemini_web",
  geminiWebUrl: "https://gemini.google.com/app",
  geminiWebChatName: "interview copillot ready",
  geminiWebPrimed: false,
  geminiWebPrimedUrl: "",
  geminiWebPrimingPrompt: DEFAULT_GEMINI_WEB_PRIMING_PROMPT,
  geminiWebAutoPrimeNewChat: false,
  sttProvider: "auto",
  sttModel: "gemini-2.5-flash-lite",
  deepgramApiKey: "",
  deepgramModel: "nova-3",
  groqApiKey: "",
  openaiApiKey: "",
  llmProvider: "auto",
  llmModel: "gemini-2.5-flash",
  geminiApiKey: "",
  enableGoogleSearch: false,
  personalContext: "",
  responseLanguage: "English",
  vadSilenceMs: 500,
  vadRmsThreshold: 0.006,
  baseWpm: 145,
  columnWidthPx: 450,
  fontSizePx: 17,
  customJargon: [],
  autoAttachScreenOnVoice: false,
};
