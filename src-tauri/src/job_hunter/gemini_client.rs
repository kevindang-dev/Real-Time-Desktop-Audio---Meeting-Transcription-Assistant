use super::sidecar::PageObservation;
use super::types::{CvAnalysisResult, JobHunterConfig, TargetSource};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(45);

const FALLBACK_MODELS: &[&str] = &[
    "gemini-3.8-flash",
    "gemini-3.6-flash",
    "gemini-3.5-flash-lite",
    "gemini-4-hydrogen",
    "gemini-2.5-flash",
];

#[derive(Default)]
pub struct JhModelCooldowns {
    until: Mutex<HashMap<String, Instant>>,
}

impl JhModelCooldowns {
    fn mark(&self, model: &str, secs: u64) {
        if let Ok(mut map) = self.until.lock() {
            map.insert(model.to_string(), Instant::now() + Duration::from_secs(secs));
        }
    }

    fn is_cooling(&self, model: &str) -> bool {
        let Ok(mut map) = self.until.lock() else {
            return false;
        };
        if let Some(&expiry) = map.get(model) {
            if Instant::now() < expiry {
                return true;
            }
            map.remove(model);
        }
        false
    }
}

fn thinking_level_for_model(model: &str) -> Option<&'static str> {
    let m = model.trim().to_ascii_lowercase();
    if m.starts_with("gemini-3.5-flash-lite")
        || m.starts_with("gemini-3.6-flash")
        || m.starts_with("gemini-3.1-flash-lite")
        || m.starts_with("gemini-3-flash-preview")
    {
        Some("minimal")
    } else if m.starts_with("gemini-4-")
        || m.starts_with("gemini-3.8-flash")
        || m.starts_with("gemini-3.1-pro")
        || m.starts_with("gemini-3-pro")
    {
        Some("low")
    } else {
        None
    }
}

fn strip_markdown_json(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(after_open) = trimmed.strip_prefix("```json") {
        if let Some(inner) = after_open.strip_suffix("```") {
            return inner.trim();
        }
    }
    if let Some(after_open) = trimmed.strip_prefix("```") {
        if let Some(inner) = after_open.strip_suffix("```") {
            return inner.trim();
        }
    }
    trimmed
}

async fn call_gemini_json(
    client: &reqwest::Client,
    api_key: &str,
    primary_model: &str,
    cooldowns: &JhModelCooldowns,
    system_prompt: &str,
    parts: Vec<Value>,
) -> Result<Value, String> {
    let key = api_key.trim();
    if key.is_empty() {
        return Err("Chưa nhập Gemini API Key trong cài đặt Auto Job Hunter.".to_string());
    }

    let mut candidates = vec![primary_model.trim().to_string()];
    for &fb in FALLBACK_MODELS {
        if !candidates.iter().any(|m| m == fb) {
            candidates.push(fb.to_string());
        }
    }
    let active: Vec<String> = candidates
        .iter()
        .filter(|m| !cooldowns.is_cooling(m))
        .cloned()
        .collect();
    let model_list = if active.is_empty() { candidates } else { active };

    let mut last_err = String::new();
    for model in model_list {
        let mut gen_cfg = serde_json::Map::new();
        gen_cfg.insert("maxOutputTokens".to_string(), json!(4096));
        gen_cfg.insert("responseMimeType".to_string(), json!("application/json"));
        if let Some(level) = thinking_level_for_model(&model) {
            gen_cfg.insert("thinkingConfig".to_string(), json!({ "thinkingLevel": level }));
        }

        let payload = json!({
            "systemInstruction": {
                "parts": [{ "text": system_prompt }]
            },
            "contents": [{
                "role": "user",
                "parts": parts
            }],
            "generationConfig": Value::Object(gen_cfg),
        });

        let url = format!(
            "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
        );

        let resp_res = tokio::time::timeout(
            REQUEST_TIMEOUT,
            client
                .post(&url)
                .header("x-goog-api-key", key)
                .json(&payload)
                .send(),
        )
        .await;

        let resp = match resp_res {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                last_err = format!("Lỗi kết nối Gemini ({model}): {e}");
                continue;
            }
            Err(_) => {
                cooldowns.mark(&model, 30);
                last_err = format!("Model '{model}' timeout sau {}s.", REQUEST_TIMEOUT.as_secs());
                continue;
            }
        };

        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();

        if !(200..300).contains(&status) {
            if matches!(status, 429 | 500 | 502 | 503 | 504) {
                cooldowns.mark(&model, 45);
            } else if status == 404 {
                cooldowns.mark(&model, 300);
            }
            let api_msg = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| v["error"]["message"].as_str().map(String::from))
                .unwrap_or_else(|| body.chars().take(200).collect());
            last_err = format!("Gemini ({model}, HTTP {status}): {api_msg}");
            if status == 401 || status == 403 {
                return Err(last_err);
            }
            continue;
        }

        let root: Value = serde_json::from_str(&body)
            .map_err(|e| format!("Lỗi parse phản hồi Gemini: {e}"))?;

        let mut text_out = String::new();
        if let Some(parts_arr) = root["candidates"][0]["content"]["parts"].as_array() {
            for part in parts_arr {
                if part["thought"].as_bool() == Some(true) {
                    continue;
                }
                if let Some(t) = part["text"].as_str() {
                    text_out.push_str(t);
                }
            }
        }

        let clean = strip_markdown_json(&text_out);
        if clean.is_empty() {
            last_err = format!("Model '{model}' trả về nội dung rỗng.");
            continue;
        }

        match serde_json::from_str::<Value>(clean) {
            Ok(parsed_json) => return Ok(parsed_json),
            Err(e) => {
                last_err = format!("Model '{model}' trả JSON không hợp lệ: {e}");
                continue;
            }
        }
    }

    Err(if last_err.is_empty() {
        "Không có model Gemini nào phản hồi thành công.".to_string()
    } else {
        last_err
    })
}

pub async fn analyze_cv_and_propose_strategy(
    client: &reqwest::Client,
    cooldowns: &JhModelCooldowns,
    cfg: &JobHunterConfig,
) -> Result<CvAnalysisResult, String> {
    let system_prompt = r#"You are an elite Career Strategist & Job Search Architect.
Analyze the candidate's CV and preferences, then extract core skills and propose the best, diverse job search platforms and direct search URLs.

Output STRICT JSON matching this exact schema:
{
  "extractedSkills": ["skill1", "skill2", ...],
  "inferredTitle": "Primary role title",
  "experienceSummary": "Concise 2-sentence Vietnamese summary of seniority, years of experience, and strengths",
  "searchQueries": ["query 1", "query 2", ...],
  "recommendedTargets": [
    {
      "id": "unique-slug",
      "name": "Platform or Target Name (e.g. ITviec, TopDev, LinkedIn Jobs, VietnamWorks, Glints, Wellfound, Upwork, YC Work at a Startup, Direct Company Careers via DuckDuckGo)",
      "url": "https://... direct pre-filtered search URL ready to open in browser",
      "category": "ai_recommended",
      "searchQuery": "exact keyword used",
      "rationale": "1 short Vietnamese sentence explaining why this platform fits the CV",
      "enabled": true
    }
  ]
}

Rules:
- Include 6 to 9 high-signal targets tailored to the candidate's location, workModes (Remote/Full-time/Freelance), and tech stack.
- Do NOT restrict to just 1-2 sites: mix Vietnam tech boards (ITviec, TopDev, VietnamWorks, Glints) and global/remote boards (LinkedIn, Wellfound, Upwork, RemoteOK, YC Work at a Startup) plus open-web ATS career searches on DuckDuckGo (e.g. site:jobs.lever.co OR site:boards.greenhouse.io OR site:jobs.ashbyhq.com with candidate skills).
- Every URL MUST be a valid https:// URL."#;

    let profile_json = json!({
        "fullName": cfg.profile.full_name,
        "location": cfg.profile.location,
        "expectedSalary": cfg.profile.expected_salary,
        "workModes": cfg.profile.work_modes,
        "targetRoles": cfg.profile.target_roles,
        "githubUrl": cfg.profile.github_url,
        "portfolioUrl": cfg.profile.portfolio_url,
        "cvText": cfg.profile.cv_text.chars().take(16000).collect::<String>(),
    });

    let val = call_gemini_json(
        client,
        &cfg.gemini_api_key,
        &cfg.llm_model,
        cooldowns,
        system_prompt,
        vec![json!({ "text": serde_json::to_string_pretty(&profile_json).unwrap_or_default() })],
    )
    .await?;

    let extracted_skills = val["extractedSkills"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let inferred_title = val["inferredTitle"]
        .as_str()
        .unwrap_or(&cfg.profile.target_roles)
        .to_string();

    let experience_summary = val["experienceSummary"]
        .as_str()
        .unwrap_or("")
        .to_string();

    let search_queries = val["searchQueries"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let recommended_targets = val["recommendedTargets"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .enumerate()
                .filter_map(|(i, v)| {
                    let url = v["url"].as_str()?.trim().to_string();
                    if !url.starts_with("http") {
                        return None;
                    }
                    Some(TargetSource {
                        id: v["id"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map(String::from)
                            .unwrap_or_else(|| format!("ai-target-{i}")),
                        name: v["name"].as_str().unwrap_or("Job Source").to_string(),
                        url,
                        category: "ai_recommended".to_string(),
                        search_query: v["searchQuery"].as_str().unwrap_or("").to_string(),
                        rationale: v["rationale"].as_str().unwrap_or("").to_string(),
                        enabled: v["enabled"].as_bool().unwrap_or(true),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(CvAnalysisResult {
        extracted_skills,
        inferred_title,
        experience_summary,
        search_queries,
        recommended_targets,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobEvaluationDecision {
    pub title: String,
    pub company: String,
    pub url: String,
    pub match_score: u32,
    pub match_reasons: Vec<String>,
    pub gap_warnings: Vec<String>,
    pub decision: String, // "apply" | "skip"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilledFieldDecision {
    pub field_name: String,
    pub element_id: Option<u32>,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentAction {
    #[serde(rename = "type")]
    pub action_type: String,
    pub url: Option<String>,
    pub element_id: Option<u32>,
    pub text: Option<String>,
    pub press_enter: Option<bool>,
    pub clear_first: Option<bool>,
    pub value_or_label: Option<String>,
    pub direction: Option<String>,
    pub amount: Option<u32>,
    pub key: Option<String>,
    pub index: Option<usize>,
    pub reason: Option<String>,
    // For ready_for_approval
    pub submit_element_id: Option<u32>,
    pub submit_button_label: Option<String>,
    pub job_title: Option<String>,
    pub company: Option<String>,
    pub match_score: Option<u32>,
    pub match_reasons: Option<Vec<String>>,
    pub gap_warnings: Option<Vec<String>>,
    pub cover_letter_or_answers: Option<String>,
    pub filled_summary: Option<Vec<FilledFieldDecision>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDecision {
    pub observation_summary: String,
    pub page_kind: String,
    pub verification_of_previous_step: String,
    pub job_evaluation: Option<JobEvaluationDecision>,
    pub action: AgentAction,
}

#[allow(clippy::too_many_arguments)]
pub async fn decide_next_browser_step(
    client: &reqwest::Client,
    cooldowns: &JhModelCooldowns,
    cfg: &JobHunterConfig,
    current_target_name: &str,
    current_target_url: &str,
    obs: &PageObservation,
    recent_steps: &[String],
    visited_job_urls: &[String],
) -> Result<AgentDecision, String> {
    let system_prompt = r#"You are an Autonomous Browser & Computer Operator helping a candidate find jobs, evaluate Job Descriptions (JD), and fill job application forms with extreme precision.

CRITICAL SAFETY RULE (NEVER VIOLATE):
- You MUST NEVER click any final application submission button ("Submit Application", "Apply Now" inside a filled form, "Nộp hồ sơ", "Send Proposal", "Confirm & Apply", "Gửi hồ sơ").
- Once the application form is completely filled (Name, Email, Phone, Links, Salary, Cover Letter / Screening Questions) and CV is attached, and you see the final Submit button [id], you MUST output action.type = "ready_for_approval" with submitElementId, filledSummary, and coverLetterOrAnswers.
- Note: Clicking an "Apply" / "Ứng tuyển" button on a job listing/JD page that merely OPENS the application form or redirects to the form IS allowed when the form is not yet open!

AUTH / CAPTCHA RULE:
- If the page requires login/sign-in, 2FA, or shows a CAPTCHA / Cloudflare challenge blocking progress, immediately output action.type = "pause_for_auth" with a clear Vietnamese reason. Never attempt to solve or bypass CAPTCHAs.

OBSERVE - THINK - ACT - VERIFY LOOP:
1. Inspect the Set-of-Marks numbered screenshot ([1], [2], [3]...) AND the interactive elements list + ariaSnapshot + visibleText.
2. First check if a popup/cookie banner/ad modal is blocking the view -> click its Close/Accept/Dismiss element or press_key "Escape".
3. On search results: look for relevant job cards/links not yet in visitedJobUrls, or type search keywords into the search input if needed, or scroll down to reveal more jobs.
4. On a JD page: read visibleText carefully, compare requirements (years of experience, required stack, location/remote) against the candidate CV, compute matchScore (0..100).
   - If matchScore < minMatchScore (e.g. Senior 5+ yrs when candidate is Junior): set jobEvaluation.decision = "skip", and navigate back or click another job / "next_target" if exhausted.
   - If matchScore >= minMatchScore: set jobEvaluation.decision = "apply" and click the button/link that opens the application form.
5. On an application form: fill all relevant inputs cleanly one by one (or upload CV using action.type = "upload_cv" on the file input / upload button elementId). Write tailored Cover Letter / screening answers grounded truthfully in the candidate's CV.
6. When all visible required fields + CV are filled and the final Submit button is visible -> emit action.type = "ready_for_approval".

Output STRICT JSON matching this schema:
{
  "observationSummary": "Short Vietnamese description of what is currently on screen",
  "pageKind": "search_results | job_detail | application_form | login_or_captcha | popup_blocker | other",
  "verificationOfPreviousStep": "Short Vietnamese check on whether the previous action succeeded",
  "jobEvaluation": null OR {
    "title": "Job Title",
    "company": "Company Name",
    "url": "current job url",
    "matchScore": 85,
    "matchReasons": ["reason 1", "reason 2"],
    "gapWarnings": ["gap 1"],
    "decision": "apply | skip"
  },
  "action": {
    "type": "navigate | click | type | select | upload_cv | scroll | press_key | go_back | switch_tab | pause_for_auth | ready_for_approval | next_target",
    "url": "...",
    "elementId": 12,
    "text": "...",
    "pressEnter": false,
    "clearFirst": true,
    "valueOrLabel": "...",
    "direction": "down",
    "amount": 550,
    "key": "Escape",
    "index": 0,
    "reason": "Short Vietnamese explanation",
    "submitElementId": 25,
    "submitButtonLabel": "Nộp hồ sơ",
    "jobTitle": "...",
    "company": "...",
    "matchScore": 85,
    "matchReasons": ["..."],
    "gapWarnings": ["..."],
    "coverLetterOrAnswers": "...",
    "filledSummary": [
      { "fieldName": "Cover Letter", "elementId": 18, "value": "..." }
    ]
  }
}"#;

    let compact_elements: Vec<Value> = obs
        .elements
        .iter()
        .take(110)
        .map(|el| {
            json!({
                "id": el.id,
                "tag": el.tag,
                "role": el.role,
                "type": el.input_type,
                "text": el.text,
                "label": el.label,
                "placeholder": el.placeholder,
                "value": el.value,
                "href": el.href,
                "isFileInput": el.is_file_input,
                "isSubmitLike": el.is_submit_like,
                "options": el.options,
            })
        })
        .collect();

    let context_payload = json!({
        "targetSource": { "name": current_target_name, "startUrl": current_target_url },
        "minMatchScore": cfg.min_match_score,
        "candidate": {
            "fullName": cfg.profile.full_name,
            "email": cfg.profile.email,
            "phone": cfg.profile.phone,
            "location": cfg.profile.location,
            "githubUrl": cfg.profile.github_url,
            "portfolioUrl": cfg.profile.portfolio_url,
            "linkedinUrl": cfg.profile.linkedin_url,
            "expectedSalary": cfg.profile.expected_salary,
            "workModes": cfg.profile.work_modes,
            "targetRoles": cfg.profile.target_roles,
            "hasCvFileOnDisk": !cfg.profile.cv_file_path.is_empty(),
            "cvFileName": cfg.profile.cv_file_name,
            "coverLetterTone": cfg.profile.cover_letter_tone,
            "extractedSkills": cfg.extracted_skills,
            "cvTextExcerpt": cfg.profile.cv_text.chars().take(7000).collect::<String>(),
        },
        "page": {
            "url": obs.url,
            "title": obs.title,
            "hasApplicationFormContext": obs.has_application_form_context,
            "captchaDetected": obs.captcha_detected,
            "loginWallDetected": obs.login_wall_detected,
            "modalDetected": obs.modal_detected,
            "tabs": obs.tabs,
            "elements": compact_elements,
            "ariaSnapshot": obs.aria_snapshot.chars().take(4000).collect::<String>(),
            "visibleText": obs.visible_text.chars().take(8000).collect::<String>(),
        },
        "recentSteps": recent_steps,
        "visitedJobUrls": visited_job_urls.iter().rev().take(25).collect::<Vec<_>>(),
    });

    let mut parts = Vec::new();
    if !obs.screenshot_b64.trim().is_empty() {
        parts.push(json!({
            "inlineData": {
                "mimeType": "image/jpeg",
                "data": obs.screenshot_b64
            }
        }));
    }
    parts.push(json!({
        "text": serde_json::to_string(&context_payload).unwrap_or_default()
    }));

    let val = call_gemini_json(
        client,
        &cfg.gemini_api_key,
        &cfg.llm_model,
        cooldowns,
        system_prompt,
        parts,
    )
    .await?;

    serde_json::from_value::<AgentDecision>(val)
        .map_err(|e| format!("Lỗi giải mã quyết định AI (AgentDecision): {e}"))
}
