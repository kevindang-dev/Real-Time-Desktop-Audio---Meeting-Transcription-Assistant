use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CandidateProfile {
    pub full_name: String,
    pub email: String,
    pub phone: String,
    pub location: String,
    pub cv_file_path: String,
    pub cv_file_name: String,
    pub cv_text: String,
    pub github_url: String,
    pub portfolio_url: String,
    pub linkedin_url: String,
    pub expected_salary: String,
    pub work_modes: Vec<String>,
    pub target_roles: String,
    pub experience_summary: String,
    pub cover_letter_tone: String,
}

impl Default for CandidateProfile {
    fn default() -> Self {
        Self {
            full_name: String::new(),
            email: String::new(),
            phone: String::new(),
            location: "Vietnam / Remote".to_string(),
            cv_file_path: String::new(),
            cv_file_name: String::new(),
            cv_text: String::new(),
            github_url: String::new(),
            portfolio_url: String::new(),
            linkedin_url: String::new(),
            expected_salary: String::new(),
            work_modes: vec!["Full-time".to_string(), "Remote".to_string()],
            target_roles: String::new(),
            experience_summary: String::new(),
            cover_letter_tone: "Chuyên nghiệp, súc tích, tập trung vào kết quả kỹ thuật".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TargetSource {
    pub id: String,
    pub name: String,
    pub url: String,
    pub category: String, // "ai_recommended" | "custom" | "discovered"
    pub search_query: String,
    pub rationale: String,
    pub enabled: bool,
}

impl Default for TargetSource {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            url: String::new(),
            category: "custom".to_string(),
            search_query: String::new(),
            rationale: String::new(),
            enabled: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct JobHunterConfig {
    pub gemini_api_key: String,
    pub llm_model: String,
    pub profile: CandidateProfile,
    pub targets: Vec<TargetSource>,
    pub auto_discover_web: bool,
    pub min_match_score: u32,
    pub max_jobs_per_run: u32,
    pub headless_browser: bool,
    pub extracted_skills: Vec<String>,
    pub search_queries: Vec<String>,
}

impl Default for JobHunterConfig {
    fn default() -> Self {
        Self {
            gemini_api_key: String::new(),
            llm_model: "gemini-3.8-flash".to_string(),
            profile: CandidateProfile::default(),
            targets: Vec::new(),
            auto_discover_web: true,
            min_match_score: 70,
            max_jobs_per_run: 10,
            headless_browser: false,
            extracted_skills: Vec::new(),
            search_queries: Vec::new(),
        }
    }
}

impl JobHunterConfig {
    pub fn sanitize(&mut self) {
        self.gemini_api_key = self.gemini_api_key.trim().to_string();
        self.llm_model = self.llm_model.trim().chars().take(120).collect();
        if self.llm_model.is_empty() {
            self.llm_model = "gemini-3.8-flash".to_string();
        }
        self.min_match_score = self.min_match_score.clamp(0, 100);
        self.max_jobs_per_run = self.max_jobs_per_run.clamp(1, 50);
        self.profile.cv_text = self.profile.cv_text.chars().take(24_000).collect();
        self.extracted_skills = self
            .extracted_skills
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .take(60)
            .collect();
        self.search_queries = self
            .search_queries
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .take(15)
            .collect();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionLogEntry {
    pub id: u64,
    pub timestamp: String,
    pub phase: String, // "PLAN" | "OBSERVE" | "THINK" | "ACT" | "VERIFY" | "GATE" | "AUTH" | "ERROR"
    pub message: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilledFieldValue {
    pub field_name: String,
    pub element_id: Option<u32>,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingApprovalItem {
    pub id: String,
    pub job_title: String,
    pub company: String,
    pub job_url: String,
    pub source_name: String,
    pub match_score: u32,
    pub match_reasons: Vec<String>,
    pub gap_warnings: Vec<String>,
    pub cover_letter_or_answers: String,
    pub filled_fields: Vec<FilledFieldValue>,
    pub submit_element_id: Option<u32>,
    pub submit_button_label: String,
    pub screenshot_b64: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobHistoryItem {
    pub id: String,
    pub job_title: String,
    pub company: String,
    pub job_url: String,
    pub match_score: u32,
    pub outcome: String, // "submitted" | "manual_submitted" | "skipped" | "rejected_low_match"
    pub note: String,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CurrentJobEval {
    pub title: String,
    pub company: String,
    pub url: String,
    pub match_score: u32,
    pub decision: String,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobHunterSnapshot {
    pub status: String, // "idle" | "analyzing" | "running" | "paused" | "waiting_auth" | "awaiting_approval" | "submitting" | "completed" | "error"
    pub current_step_label: String,
    pub current_url: String,
    pub current_title: String,
    pub latest_screenshot_b64: String,
    pub auth_prompt_reason: Option<String>,
    pub error_message: Option<String>,
    pub profile_dir_path: String,
    pub current_job: Option<CurrentJobEval>,
    pub logs: Vec<ActionLogEntry>,
    pub pending_approvals: Vec<PendingApprovalItem>,
    pub history: Vec<JobHistoryItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CvAnalysisResult {
    pub extracted_skills: Vec<String>,
    pub inferred_title: String,
    pub experience_summary: String,
    pub search_queries: Vec<String>,
    pub recommended_targets: Vec<TargetSource>,
}
