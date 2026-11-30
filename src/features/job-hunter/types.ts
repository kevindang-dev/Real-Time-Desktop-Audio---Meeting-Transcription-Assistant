export interface CandidateProfile {
  fullName: string;
  email: string;
  phone: string;
  location: string;
  cvFilePath: string;
  cvFileName: string;
  cvText: string;
  githubUrl: string;
  portfolioUrl: string;
  linkedinUrl: string;
  expectedSalary: string;
  workModes: string[];
  targetRoles: string;
  experienceSummary: string;
  coverLetterTone: string;
}

export interface TargetSource {
  id: string;
  name: string;
  url: string;
  category: "ai_recommended" | "custom" | "discovered" | string;
  searchQuery: string;
  rationale: string;
  enabled: boolean;
}

export interface JobHunterConfig {
  geminiApiKey: string;
  llmModel: string;
  profile: CandidateProfile;
  targets: TargetSource[];
  autoDiscoverWeb: boolean;
  minMatchScore: number;
  maxJobsPerRun: number;
  headlessBrowser: boolean;
  extractedSkills: string[];
  searchQueries: string[];
}

export interface ActionLogEntry {
  id: number;
  timestamp: string;
  phase: string;
  message: string;
  url: string;
}

export interface FilledFieldValue {
  fieldName: string;
  elementId?: number | null;
  value: string;
}

export interface PendingApprovalItem {
  id: string;
  jobTitle: string;
  company: string;
  jobUrl: string;
  sourceName: string;
  matchScore: number;
  matchReasons: string[];
  gapWarnings: string[];
  coverLetterOrAnswers: string;
  filledFields: FilledFieldValue[];
  submitElementId?: number | null;
  submitButtonLabel: string;
  screenshotB64: string;
  createdAt: string;
}

export interface JobHistoryItem {
  id: string;
  jobTitle: string;
  company: string;
  jobUrl: string;
  matchScore: number;
  outcome: "submitted" | "manual_submitted" | "skipped" | "rejected_low_match" | string;
  note: string;
  timestamp: string;
}

export interface CurrentJobEval {
  title: string;
  company: string;
  url: string;
  matchScore: number;
  decision: string;
  summary: string;
}

export interface JobHunterSnapshot {
  status: string;
  currentStepLabel: string;
  currentUrl: string;
  currentTitle: string;
  latestScreenshotB64: string;
  authPromptReason?: string | null;
  errorMessage?: string | null;
  profileDirPath: string;
  currentJob?: CurrentJobEval | null;
  logs: ActionLogEntry[];
  pendingApprovals: PendingApprovalItem[];
  history: JobHistoryItem[];
}

export interface CvAnalysisResult {
  extractedSkills: string[];
  inferredTitle: string;
  experienceSummary: string;
  searchQueries: string[];
  recommendedTargets: TargetSource[];
}

export const DEFAULT_JH_CONFIG: JobHunterConfig = {
  geminiApiKey: "",
  llmModel: "gemini-3.8-flash",
  profile: {
    fullName: "",
    email: "",
    phone: "",
    location: "Vietnam / Remote",
    cvFilePath: "",
    cvFileName: "",
    cvText: "",
    githubUrl: "",
    portfolioUrl: "",
    linkedinUrl: "",
    expectedSalary: "",
    workModes: ["Full-time", "Remote"],
    targetRoles: "",
    experienceSummary: "",
    coverLetterTone: "Chuyên nghiệp, súc tích, tập trung vào kết quả kỹ thuật",
  },
  targets: [],
  autoDiscoverWeb: true,
  minMatchScore: 70,
  maxJobsPerRun: 10,
  headlessBrowser: false,
  extractedSkills: [],
  searchQueries: [],
};
