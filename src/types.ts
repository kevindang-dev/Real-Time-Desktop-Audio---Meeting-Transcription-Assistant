export type ConnectionMode = "gemini_web" | "api_key";

export interface AppConfig {
  connectionMode: ConnectionMode;
  geminiWebUrl: string;
  sttModel: string;
  llmModel: string;
  geminiApiKey: string;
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

export interface TranscriptEvent {
  generationId: number;
  text: string;
  sttMs: number;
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

export const DEFAULT_CONFIG: AppConfig = {
  connectionMode: "gemini_web",
  geminiWebUrl: "https://gemini.google.com/app",
  sttModel: "gemini-3.5-transcribe",
  llmModel: "gemini-4-hydrogen",
  geminiApiKey: "",
  personalContext: "",
  responseLanguage: "English",
  vadSilenceMs: 950,
  vadRmsThreshold: 0.006,
  baseWpm: 145,
  columnWidthPx: 450,
  fontSizePx: 17,
  customJargon: [],
  autoAttachScreenOnVoice: false,
};
