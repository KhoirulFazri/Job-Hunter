use crate::db::Job;
use regex::Regex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta/models";

pub fn sanitize_no_dashes(input: &str) -> String {
    let s = input
        .replace('\u{2014}', " - ")
        .replace('\u{2013}', "-")
        .replace("&mdash;", " - ")
        .replace("&ndash;", "-")
        .replace("&#8212;", " - ")
        .replace("&#8211;", "-");
    let re = Regex::new(r"\s+-\s+-\s+").unwrap();
    re.replace_all(&s, " - ").to_string()
}

pub fn sanitize_json_value(val: &mut Value) {
    match val {
        Value::String(s) => *s = sanitize_no_dashes(s),
        Value::Array(arr) => {
            for item in arr.iter_mut() {
                sanitize_json_value(item);
            }
        }
        Value::Object(map) => {
            for (_, v) in map.iter_mut() {
                sanitize_json_value(v);
            }
        }
        _ => {}
    }
}

pub fn extract_json_block(raw: &str) -> Result<Value, String> {
    let trimmed = raw.trim();
    let candidate = if let Some(start) = trimmed.find("```json") {
        let rest = &trimmed[start + 7..];
        rest.find("```").map(|end| &rest[..end]).unwrap_or(rest)
    } else if let Some(start) = trimmed.find("```") {
        let rest = &trimmed[start + 3..];
        rest.find("```").map(|end| &rest[..end]).unwrap_or(rest)
    } else if let (Some(s), Some(e)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if e > s {
            &trimmed[s..=e]
        } else {
            trimmed
        }
    } else {
        trimmed
    };

    let mut parsed: Value = serde_json::from_str(candidate.trim())
        .map_err(|e| format!("Gagal memparsing JSON dari Gemini: {e}"))?;
    sanitize_json_value(&mut parsed);
    Ok(parsed)
}

pub async fn list_available_models(client: &Client, api_key: &str) -> Result<Vec<String>, String> {
    if api_key.trim().is_empty() {
        return Ok(vec![
            "gemini-3.5-flash-lite".to_string(),
            "gemini-3.6-flash".to_string(),
        ]);
    }
    let resp = client
        .get(GEMINI_BASE_URL)
        .header("x-goog-api-key", api_key)
        .send()
        .await
        .map_err(|e| format!("Gagal mengambil daftar model Gemini: {e}"))?;

    if !resp.status().is_success() {
        return Ok(vec![
            "gemini-3.5-flash-lite".to_string(),
            "gemini-3.6-flash".to_string(),
        ]);
    }

    let data: Value = resp.json().await.unwrap_or(Value::Null);
    let mut models = Vec::new();
    if let Some(arr) = data.get("models").and_then(|v| v.as_array()) {
        for m in arr {
            let name = m
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim_start_matches("models/");
            let supports_gen = m
                .get("supportedGenerationMethods")
                .and_then(|v| v.as_array())
                .map(|methods| {
                    methods
                        .iter()
                        .any(|x| x.as_str() == Some("generateContent"))
                })
                .unwrap_or(false);
            if supports_gen
                && name.starts_with("gemini-")
                && !name.contains("embedding")
                && !name.contains("tts")
                && !name.contains("image")
                && !name.contains("vision")
            {
                models.push(name.to_string());
            }
        }
    }
    if models.is_empty() {
        models.push("gemini-3.5-flash-lite".to_string());
    } else {
        models.sort();
        models.reverse();
    }
    Ok(models)
}

pub async fn call_gemini_json(
    client: &Client,
    api_key: &str,
    model: &str,
    system_prompt: &str,
    user_prompt: &str,
    temperature: f32,
) -> Result<Value, String> {
    call_gemini_multimodal_json(
        client,
        api_key,
        model,
        system_prompt,
        user_prompt,
        &[],
        temperature,
    )
    .await
}

fn pick_fallback_models(available: &[String], primary: &str) -> Vec<String> {
    let mut candidates: Vec<&String> = available
        .iter()
        .filter(|m| {
            let low = m.to_lowercase();
            !m.eq_ignore_ascii_case(primary)
                && low.starts_with("gemini-")
                && !low.contains("2.5")
                && !low.contains("embedding")
                && !low.contains("tts")
                && !low.contains("image")
                && !low.contains("vision")
                && !low.contains("audio")
                && !low.contains("robotics")
                && !low.contains("computer-use")
        })
        .collect();

    candidates.sort_by_key(|m| {
        let low = m.to_lowercase();
        if low.contains("flash-lite") {
            0
        } else if low.contains("flash") {
            1
        } else if low.contains("hydrogen") || low.contains("lite") {
            2
        } else {
            3
        }
    });

    candidates.into_iter().take(3).cloned().collect()
}

async fn send_single_gemini_call(
    client: &Client,
    api_key: &str,
    model: &str,
    payload: &Value,
) -> Result<Value, (u16, String)> {
    let url = format!("{GEMINI_BASE_URL}/{model}:generateContent");
    let resp = client
        .post(&url)
        .header("x-goog-api-key", api_key)
        .json(payload)
        .send()
        .await
        .map_err(|e| (0u16, format!("Gagal menghubungi Gemini API ({model}): {e}")))?;

    let status = resp.status();
    let body_text = resp
        .text()
        .await
        .map_err(|e| (status.as_u16(), format!("Gagal membaca respons Gemini API: {e}")))?;

    if !status.is_success() {
        let msg = serde_json::from_str::<Value>(&body_text)
            .ok()
            .and_then(|v| {
                v.pointer("/error/message")
                    .and_then(|m| m.as_str())
                    .map(|s| s.to_string())
            })
            .unwrap_or_else(|| body_text.chars().take(280).collect());
        return Err((status.as_u16(), format!("Gemini API error ({status}): {msg}")));
    }

    let resp_json: Value = serde_json::from_str(&body_text)
        .map_err(|e| (200u16, format!("Respons Gemini bukan JSON valid: {e}")))?;
    let parts = resp_json
        .pointer("/candidates/0/content/parts")
        .and_then(|p| p.as_array())
        .ok_or_else(|| (200u16, "Gemini tidak mengembalikan kandidat jawaban.".to_string()))?;

    let mut combined = String::new();
    for p in parts {
        if let Some(t) = p.get("text").and_then(|x| x.as_str()) {
            combined.push_str(t);
        }
    }
    extract_json_block(&combined).map_err(|e| (200u16, e))
}

pub async fn call_gemini_multimodal_json(
    client: &Client,
    api_key: &str,
    model: &str,
    system_prompt: &str,
    user_prompt: &str,
    images: &[(String, String)],
    temperature: f32,
) -> Result<Value, String> {
    if api_key.trim().is_empty() {
        return Err("GEMINI_API_KEY belum diisi. Silakan masukkan di menu Pengaturan.".to_string());
    }

    let _ = temperature;
    let mut user_parts = vec![json!({ "text": user_prompt })];
    for (mime, b64) in images {
        user_parts.push(json!({
            "inline_data": {
                "mime_type": mime,
                "data": b64
            }
        }));
    }

    let payload = json!({
        "system_instruction": { "parts": [{ "text": system_prompt }] },
        "contents": [{ "role": "user", "parts": user_parts }],
        "generationConfig": {
            "responseMimeType": "application/json"
        }
    });

    // Attempt 1 on preferred model
    let first_err = match send_single_gemini_call(client, api_key, model, &payload).await {
        Ok(val) => return Ok(val),
        Err((code, msg)) => {
            if !matches!(code, 429 | 500 | 502 | 503 | 504) {
                return Err(msg);
            }
            (code, msg)
        }
    };

    // Attempt 2 on preferred model after short backoff for transient 503/5xx spikes
    let mut last_err = first_err.1;
    if matches!(first_err.0, 500 | 502 | 503 | 504) {
        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
        match send_single_gemini_call(client, api_key, model, &payload).await {
            Ok(val) => return Ok(val),
            Err((_, msg)) => last_err = msg,
        }
    }

    // Automatic fallback to another available Gemini model in the same account
    if let Ok(avail) = list_available_models(client, api_key).await {
        for fb_model in pick_fallback_models(&avail, model) {
            match send_single_gemini_call(client, api_key, &fb_model, &payload).await {
                Ok(val) => return Ok(val),
                Err((code, msg)) => {
                    if !matches!(code, 404 | 429 | 500 | 502 | 503 | 504) {
                        last_err = msg;
                    }
                }
            }
        }
    }

    Err(format!(
        "{last_err} (Server Google Gemini sedang padat sementara, sudah dicoba ulang + model cadangan. Silakan klik Coba Kirim Ulang beberapa detik lagi.)"
    ))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoreResult {
    pub match_score: i32,
    pub category: String,
    pub verdict: String,
    pub recommended_language: String,
    pub strengths: Vec<String>,
    pub gaps: Vec<String>,
    pub interview_tips: Vec<String>,
}

pub fn heuristic_score_job(job: &Job) -> ScoreResult {
    let text = format!("{} {}", job.title, job.description).to_lowercase();
    let groups: Vec<(&str, Vec<&str>)> = vec![
        (
            "Data Analyst / BI",
            vec![
                "data analyst",
                "digital analytics",
                "business intelligence",
                "tableau",
                "power bi",
                "excel",
                "google sheets",
                "sql",
                "dashboard",
                "reporting",
            ],
        ),
        (
            "IT Business Analyst",
            vec![
                "business analyst",
                "system analyst",
                "brd",
                "uat",
                "requirement",
                "process",
                "flowchart",
                "uml",
            ],
        ),
        (
            "Data Science / AI",
            vec![
                "data scientist",
                "machine learning",
                "ai ",
                "llm",
                "python",
                "pandas",
                "scikit",
                "gemini",
                "claude",
                "chatgpt",
            ],
        ),
        (
            "IT Management Trainee",
            vec![
                "management trainee",
                "mt ",
                "odp",
                "fresh graduate",
                "graduate program",
            ],
        ),
    ];

    let mut best_cat = "Lainnya";
    let mut best_hits = 0usize;
    let mut matched: Vec<String> = Vec::new();
    for (cat, kws) in &groups {
        let mut cat_hits = 0usize;
        for kw in kws {
            if text.contains(kw) {
                cat_hits += 1;
                let clean = kw.trim().to_string();
                if !matched.contains(&clean) {
                    matched.push(clean);
                }
            }
        }
        if cat_hits > best_hits {
            best_hits = cat_hits;
            best_cat = cat;
        }
    }

    let score = if matched.is_empty() {
        50
    } else {
        (48 + (matched.len() as i32) * 6).min(92)
    };
    let verdict = if score >= 80 {
        "Sangat Cocok"
    } else if score >= 68 {
        "Cocok"
    } else if score >= 55 {
        "Cukup Cocok"
    } else {
        "Perlu Dicek"
    };

    let is_id = ["kualifikasi", "tanggung jawab", "persyaratan", "mampu", "lulusan"]
        .iter()
        .any(|w| text.contains(w));

    ScoreResult {
        match_score: score,
        category: best_cat.to_string(),
        verdict: verdict.to_string(),
        recommended_language: if is_id { "id" } else { "en" }.to_string(),
        strengths: vec![
            if matched.is_empty() {
                "Profil dan pengalaman di master_profile.json relevan untuk ditinjau lebih lanjut.".to_string()
            } else {
                format!("Kecocokan kata kunci dengan profil: {}.", matched.into_iter().take(8).collect::<Vec<_>>().join(", "))
            },
            "Pengalaman dan proyek pada Master Profile dapat disesuaikan untuk posisi ini.".to_string(),
        ],
        gaps: vec![
            "Skor sementara (mode offline). Masukkan GEMINI_API_KEY di Pengaturan untuk evaluasi mendalam dan generate CV otomatis.".to_string(),
        ],
        interview_tips: vec![
            "Siapkan penjelasan jelas mengenai ketersediaan waktu mulai bekerja.".to_string(),
            "Tonjolkan proyek dari Master Profile yang paling relevan dengan deskripsi pekerjaan ini.".to_string(),
        ],
    }
}

pub async fn score_job(
    client: &Client,
    api_key: &str,
    model: &str,
    profile: &Value,
    job: &Job,
) -> Result<ScoreResult, String> {
    if api_key.trim().is_empty() {
        return Ok(heuristic_score_job(job));
    }

    let system_prompt = "You are a senior Indonesian tech and data career advisor. \
Evaluate how well the candidate matches a job listing strictly based on master_profile.json. \
CRITICAL RULES: \
1. NEVER use em-dash (U+2014) or en-dash (U+2013) anywhere. Use standard hyphen (-) or commas instead. \
2. NEVER fabricate metrics, tools, or experience not in the master profile. \
3. Write strengths, gaps, and interview_tips in concise, natural Indonesian. \
Return ONLY valid JSON with exact keys: \
match_score (integer 0-100), category (string), verdict (Sangat Cocok | Cocok | Cukup Cocok | Kurang Cocok), \
recommended_language (id | en), strengths (array of 3-4 strings), gaps (array of 2-3 strings), interview_tips (array of 3 strings).";

    let user_prompt = format!(
        "MASTER PROFILE:\n{}\n\nJOB LISTING:\nTitle: {}\nCompany: {}\nLocation: {}\nSource: {}\nDescription:\n{}",
        serde_json::to_string(profile).unwrap_or_default(),
        job.title,
        job.company,
        job.location,
        job.source,
        job.description
    );

    let val = call_gemini_json(client, api_key, model, system_prompt, &user_prompt, 0.2).await?;
    serde_json::from_value::<ScoreResult>(val)
        .map_err(|e| format!("Format skor Gemini tidak sesuai: {e}"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExpItem {
    pub company: String,
    pub location: String,
    pub role: String,
    pub period: String,
    pub bullets: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjItem {
    pub name: String,
    pub period: String,
    pub tools: String,
    pub bullets: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillGroup {
    pub label: String,
    pub items: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClHighlight {
    pub title: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoverLetterData {
    pub subject: String,
    pub greeting: String,
    pub opening: String,
    pub bridge: String,
    pub highlights: Vec<ClHighlight>,
    pub motivation: String,
    pub closing: String,
    pub sign_off: String,
    pub short_pitch: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TailoredContent {
    pub headline: String,
    pub summary: String,
    pub experience: Vec<ExpItem>,
    pub selected_projects: Vec<ProjItem>,
    pub additional_projects: Vec<ProjItem>,
    pub skills_groups: Vec<SkillGroup>,
    pub cover_letter: CoverLetterData,
}

pub async fn generate_tailored_content(
    client: &Client,
    api_key: &str,
    model: &str,
    profile: &Value,
    job: &Job,
    language: &str,
) -> Result<TailoredContent, String> {
    let lang_desc = if language == "id" {
        "Bahasa Indonesia profesional dan natural (pertahankan istilah industri/teknis umum seperti SQL, Python, BRD, UAT, Dashboard, Tableau, Power BI, Google Sheets, Microsoft Excel)"
    } else {
        "Professional, concise English"
    };

    let system_prompt = format!(
        "You are an expert ATS resume writer crafting a tailored CV and Cover Letter in {lang_desc}. \
HARD CONSTRAINTS: \
1. NEVER use em-dash (U+2014) or en-dash (U+2013) anywhere. Use standard hyphen (-) or commas. \
2. NEVER invent or fabricate numbers, percentages, user counts, or tools not present in master_profile.json. \
3. Use qualitative outcome-driven impact statements (explain what improved or was enabled without fake numbers). \
4. Re-order experience bullets, projects, and skill categories so the most relevant items for the target job appear FIRST. \
5. Keep ATS 1-Page content crisp so it fits strictly on 1 A4 page: up to 4 selected_projects (1 concise bullet each), \
concise bullets for each experience entry from master_profile.json, and 4 concise skill groups. \
6. Place remaining projects from master_profile.json into additional_projects for the 2-page Corporate CV. \
Return ONLY valid JSON with exact schema: \
{{\"headline\":\"...\",\"summary\":\"...\",\"experience\":[{{\"company\":\"...\",\"location\":\"...\",\"role\":\"...\",\"period\":\"...\",\"bullets\":[\"...\"]}}],\
\"selected_projects\":[{{\"name\":\"...\",\"period\":\"...\",\"tools\":\"...\",\"bullets\":[\"...\"]}}],\
\"additional_projects\":[{{\"name\":\"...\",\"period\":\"...\",\"tools\":\"...\",\"bullets\":[\"...\"]}}],\
\"skills_groups\":[{{\"label\":\"...\",\"items\":\"...\"}}],\
\"cover_letter\":{{\"subject\":\"...\",\"greeting\":\"...\",\"opening\":\"...\",\"bridge\":\"...\",\"highlights\":[{{\"title\":\"...\",\"detail\":\"...\"}}],\
\"motivation\":\"...\",\"closing\":\"...\",\"sign_off\":\"...\",\"short_pitch\":\"...\"}}}}"
    );

    let user_prompt = format!(
        "TARGET LANGUAGE: {}\n\nMASTER PROFILE:\n{}\n\nTARGET JOB:\nTitle: {}\nCompany: {}\nLocation: {}\nSource: {}\nDescription:\n{}",
        language.to_uppercase(),
        serde_json::to_string(profile).unwrap_or_default(),
        job.title,
        job.company,
        job.location,
        job.source,
        job.description
    );

    let val = call_gemini_json(client, api_key, model, &system_prompt, &user_prompt, 0.3).await?;
    serde_json::from_value::<TailoredContent>(val)
        .map_err(|e| format!("Format hasil generate CV Gemini tidak sesuai: {e}"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedJob {
    pub title: String,
    pub company: String,
    #[serde(default)]
    pub location: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub match_score: Option<i32>,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub verdict: String,
    #[serde(default)]
    pub strengths: Vec<String>,
    #[serde(default)]
    pub gaps: Vec<String>,
    #[serde(default)]
    pub interview_tips: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ExtractedJobList {
    jobs: Vec<ExtractedJob>,
}

pub async fn extract_jobs_from_text(
    client: &Client,
    api_key: &str,
    model: &str,
    raw_text: &str,
    default_source: &str,
) -> Result<Vec<ExtractedJob>, String> {
    let system_prompt = "Extract all real job listings from the provided pasted text (such as Job Alert emails from LinkedIn, JobStreet, Glints, Kalibrr, or copied search results). \
NEVER use em-dash or en-dash. Skip ads/footers. \
Return ONLY valid JSON: {\"jobs\": [{\"title\": \"...\", \"company\": \"...\", \"location\": \"...\", \"source\": \"...\", \"url\": \"...\", \"description\": \"...\"}]}.";

    let user_prompt = format!(
        "DEFAULT SOURCE IF UNCLEAR: {default_source}\n\nRAW TEXT:\n{}",
        raw_text.chars().take(18000).collect::<String>()
    );

    let val = call_gemini_json(client, api_key, model, system_prompt, &user_prompt, 0.1).await?;
    let parsed = serde_json::from_value::<ExtractedJobList>(val)
        .map_err(|e| format!("Gagal memparsing daftar lowongan dari Gemini: {e}"))?;

    Ok(parsed
        .jobs
        .into_iter()
        .filter(|j| !j.title.trim().is_empty() && !j.company.trim().is_empty())
        .map(|mut j| {
            if j.source.trim().is_empty() {
                j.source = default_source.to_string();
            }
            if j.location.trim().is_empty() {
                j.location = "Indonesia".to_string();
            }
            j
        })
        .collect())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SingleExtractedJob {
    pub title: String,
    pub company: String,
    #[serde(default)]
    pub location: String,
    #[serde(default)]
    pub description: String,
}

pub async fn extract_single_job_only(
    client: &Client,
    api_key: &str,
    model: &str,
    url: &str,
    source_hint: &str,
    raw_text: &str,
) -> Result<SingleExtractedJob, String> {
    let system_prompt = "Extract ONE real job posting from the provided webpage text or copied job listing. \
CRITICAL RULES: \
1. NEVER use em-dash (U+2014) or en-dash (U+2013). Use standard hyphen (-) or commas. \
2. Keep description thorough: include Key Responsibilities, Qualifications/Skills, and work mode if present, formatted cleanly with newlines and hyphen bullets. \
3. Skip navigation bars, cookies banners, and related job recommendations. \
Return ONLY valid JSON: {\"title\":\"...\",\"company\":\"...\",\"location\":\"...\",\"description\":\"...\"}.";

    let user_prompt = format!(
        "URL: {url}\nPORTAL: {source_hint}\n\nTEXT:\n{}",
        raw_text.chars().take(15000).collect::<String>()
    );

    let val = call_gemini_json(client, api_key, model, system_prompt, &user_prompt, 0.1).await?;
    let mut parsed = serde_json::from_value::<SingleExtractedJob>(val)
        .map_err(|e| format!("Gagal memparsing detail lowongan dari Gemini: {e}"))?;
    if parsed.location.trim().is_empty() {
        parsed.location = "Indonesia".to_string();
    }
    Ok(parsed)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedAndScoredJob {
    pub title: String,
    pub company: String,
    #[serde(default)]
    pub location: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub apply_notes: String,
    #[serde(default)]
    pub match_score: i32,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub verdict: String,
    #[serde(default)]
    pub recommended_language: String,
    #[serde(default)]
    pub strengths: Vec<String>,
    #[serde(default)]
    pub gaps: Vec<String>,
    #[serde(default)]
    pub interview_tips: Vec<String>,
}

pub async fn extract_and_score_single_job(
    client: &Client,
    api_key: &str,
    model: &str,
    profile: &Value,
    url: &str,
    source_hint: &str,
    raw_text: &str,
) -> Result<ExtractedAndScoredJob, String> {
    let system_prompt = "You are a senior Indonesian tech and data career advisor. \
From the provided job webpage text or pasted job listing, extract the single primary job posting AND evaluate how well the candidate matches it strictly based on master_profile.json. \
CRITICAL RULES: \
1. NEVER use em-dash (U+2014) or en-dash (U+2013) anywhere. Use standard hyphen (-) or commas instead. \
2. NEVER fabricate metrics, tools, or experience not in master_profile.json. \
3. Keep description clean and complete (Key Responsibilities + Qualifications + work mode), ignoring navbar/footer/related-jobs noise. \
4. Write strengths, gaps, and interview_tips in concise, natural Indonesian. \
Return ONLY valid JSON with exact keys: \
title (string), company (string), location (string), description (string), \
match_score (integer 0-100), category (string), verdict (Sangat Cocok | Cocok | Cukup Cocok | Kurang Cocok), \
recommended_language (id | en), strengths (array of 3-4 strings), gaps (array of 2-3 strings), interview_tips (array of 3 strings).";

    let user_prompt = format!(
        "MASTER PROFILE:\n{}\n\nJOB URL: {}\nPORTAL: {}\n\nRAW PAGE / PASTED TEXT:\n{}",
        serde_json::to_string(profile).unwrap_or_default(),
        url,
        source_hint,
        raw_text.chars().take(15000).collect::<String>()
    );

    let val = call_gemini_json(client, api_key, model, system_prompt, &user_prompt, 0.2).await?;
    let mut parsed = serde_json::from_value::<ExtractedAndScoredJob>(val)
        .map_err(|e| format!("Format hasil ekstrak & skor Gemini tidak sesuai: {e}"))?;
    if parsed.location.trim().is_empty() {
        parsed.location = "Indonesia".to_string();
    }
    if parsed.category.trim().is_empty() {
        parsed.category = "Lainnya".to_string();
    }
    if parsed.verdict.trim().is_empty() {
        parsed.verdict = "Perlu Dicek".to_string();
    }
    if !matches!(parsed.recommended_language.as_str(), "id" | "en") {
        parsed.recommended_language = "id".to_string();
    }
    parsed.match_score = parsed.match_score.clamp(0, 100);
    Ok(parsed)
}

pub async fn extract_and_score_from_images(
    client: &Client,
    api_key: &str,
    model: &str,
    profile: &Value,
    url: &str,
    source_hint: &str,
    caption_text: &str,
    images: &[(String, String)],
) -> Result<ExtractedAndScoredJob, String> {
    let system_prompt = "You are a senior Indonesian tech and data career advisor. \
Read ALL attached job poster / Instagram / Threads screenshot images (plus optional caption text), extract the single job posting cleanly (if multiple roles appear on one poster, pick the role most relevant to master_profile.json and mention other roles briefly in description), AND evaluate how well the candidate matches strictly based on master_profile.json. \
CRITICAL RULES: \
1. NEVER use em-dash (U+2014) or en-dash (U+2013) anywhere. Use standard hyphen (-) or commas instead. \
2. NEVER fabricate metrics, tools, or experience not in master_profile.json. \
3. In description, include Key Responsibilities, Qualifications/Skills, work mode, and any apply link/email found in the poster. \
4. Put concise application instructions found in the poster (HR email, required email subject format, Google Form/apply link, deadline) into apply_notes (empty string if none). \
5. Write strengths, gaps, and interview_tips in concise, natural Indonesian. \
Return ONLY valid JSON with exact keys: \
title (string), company (string), location (string), description (string), apply_notes (string), \
match_score (integer 0-100), category (string), verdict (Sangat Cocok | Cocok | Cukup Cocok | Kurang Cocok), \
recommended_language (id | en), strengths (array of 3-4 strings), gaps (array of 2-3 strings), interview_tips (array of 3 strings).";

    let extra_caption = if caption_text.trim().is_empty() {
        "(tidak ada caption tambahan)".to_string()
    } else {
        caption_text.chars().take(6000).collect::<String>()
    };

    let user_prompt = format!(
        "MASTER PROFILE:\n{}\n\nPOST URL (optional): {}\nSOURCE: {}\nOPTIONAL CAPTION / TEXT:\n{}\n\nRead the attached {} poster/screenshot image(s) carefully and return the JSON.",
        serde_json::to_string(profile).unwrap_or_default(),
        if url.is_empty() { "(tidak ada)" } else { url },
        source_hint,
        extra_caption,
        images.len()
    );

    let val = call_gemini_multimodal_json(
        client,
        api_key,
        model,
        system_prompt,
        &user_prompt,
        images,
        0.2,
    )
    .await?;

    let mut parsed = serde_json::from_value::<ExtractedAndScoredJob>(val)
        .map_err(|e| format!("Format hasil baca poster Gemini tidak sesuai: {e}"))?;
    if parsed.location.trim().is_empty() {
        parsed.location = "Indonesia".to_string();
    }
    if parsed.category.trim().is_empty() {
        parsed.category = "Lainnya".to_string();
    }
    if parsed.verdict.trim().is_empty() {
        parsed.verdict = "Perlu Dicek".to_string();
    }
    if !matches!(parsed.recommended_language.as_str(), "id" | "en") {
        parsed.recommended_language = "id".to_string();
    }
    parsed.match_score = parsed.match_score.clamp(0, 100);
    Ok(parsed)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatTurn {
    pub role: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProfileSkillAdd {
    pub category: String,
    #[serde(default)]
    pub items: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProfileExpBulletAdd {
    pub company_or_id: String,
    #[serde(default)]
    pub bullets: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProfileProjectAdd {
    pub name: String,
    #[serde(default)]
    pub period: String,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub bullets: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProfileSummaryPatch {
    pub track: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProfileUpgradePatch {
    #[serde(default)]
    pub add_skills: Vec<ProfileSkillAdd>,
    #[serde(default)]
    pub add_experience_bullets: Vec<ProfileExpBulletAdd>,
    #[serde(default)]
    pub add_projects: Vec<ProfileProjectAdd>,
    #[serde(default)]
    pub update_summaries: Vec<ProfileSummaryPatch>,
}

impl ProfileUpgradePatch {
    pub fn is_empty(&self) -> bool {
        self.add_skills.iter().all(|s| s.items.is_empty())
            && self.add_experience_bullets.iter().all(|e| e.bullets.is_empty() && e.tags.is_empty())
            && self.add_projects.is_empty()
            && self.update_summaries.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileChatResult {
    pub reply: String,
    #[serde(default)]
    pub has_patch: bool,
    #[serde(default)]
    pub patch_summary: Vec<String>,
    #[serde(default)]
    pub patch: ProfileUpgradePatch,
}

pub async fn chat_upgrade_profile(
    client: &Client,
    api_key: &str,
    model: &str,
    profile: &Value,
    job: Option<&Job>,
    history: &[ChatTurn],
    user_message: &str,
    images: &[(String, String)],
) -> Result<ProfileChatResult, String> {
    let system_prompt = "You are a senior Indonesian tech & data career coach integrated into Job Hunter Dashboard. \
Your job is to help the candidate honestly discover, frame, and upgrade their Master Profile (master_profile.json) with real skills, internship contributions, and projects relevant to target job openings. \
HARD RULES: \
1. NEVER use em-dash (U+2014) or en-dash (U+2013) anywhere. Use standard hyphen (-) or commas instead. \
2. NEVER fabricate numbers, percentages, tools, or experiences the user did not actually do or already have in master_profile.json. Use qualitative outcome-driven phrasing. \
3. Write `reply` and `patch_summary` in warm, clear, concise Indonesian. \
4. Write `patch` entries (`bullets`, `items`, `update_summaries`) in crisp, ATS-friendly professional English matching the existing style of master_profile.json. \
5. ONLY set `has_patch: true` and populate `patch` when the user shares concrete real experience, tools, coursework, or projects to add/update (or explicitly asks to apply a drafted upgrade). If the user is only asking for gap analysis or advice, set `has_patch: false`, leave `patch` empty, and ask specific questions to uncover real unrecorded experience. \
6. In `add_skills`, use existing skill keys from master_profile.json whenever possible (programming_data_and_ai_ml, business_process_and_documentation, visualization_and_bi, modeling_and_project_tools, productivity_tools, soft_skills). \
7. In `add_experience_bullets`, set `company_or_id` to the exact `id` from master_profile.json matching where the experience happened. \
Return ONLY valid JSON with exact schema: \
{\"reply\":\"...\",\"has_patch\":true,\"patch_summary\":[\"...\"],\"patch\":{\"add_skills\":[{\"category\":\"programming_data_and_ai_ml\",\"items\":[\"...\"]}],\"add_experience_bullets\":[{\"company_or_id\":\"exp_id\",\"bullets\":[\"...\"],\"tags\":[\"ai\",\"llm\"]}],\"add_projects\":[{\"name\":\"...\",\"period\":\"2026\",\"tools\":[\"...\"],\"tags\":[\"...\"],\"bullets\":[\"...\"]}],\"update_summaries\":[{\"track\":\"ai_ml_engineer\",\"text\":\"...\"}]}}";

    let job_ctx = match job {
        Some(j) => format!(
            "SELECTED TARGET JOB:\nTitle: {}\nCompany: {}\nLocation: {}\nMatch Score: {:?}\nStrengths: {:?}\nGaps: {:?}\nDescription:\n{}\n",
            j.title,
            j.company,
            j.location,
            j.match_score,
            j.strengths,
            j.gaps,
            j.description.chars().take(4000).collect::<String>()
        ),
        None => "SELECTED TARGET JOB: (none selected; general profile upgrade mode)\n".to_string(),
    };

    let hist_text = if history.is_empty() {
        "(start of conversation)".to_string()
    } else {
        history
            .iter()
            .rev()
            .take(8)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|t| {
                format!(
                    "{}: {}",
                    if t.role == "user" { "USER" } else { "COACH" },
                    t.text.chars().take(1200).collect::<String>()
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let user_prompt = format!(
        "CURRENT MASTER PROFILE:\n{}\n\n{}\nCONVERSATION HISTORY:\n{}\n\nLATEST USER MESSAGE:\n{}",
        serde_json::to_string(profile).unwrap_or_default(),
        job_ctx,
        hist_text,
        user_message.chars().take(4000).collect::<String>()
    );

    let val = call_gemini_multimodal_json(
        client,
        api_key,
        model,
        system_prompt,
        &user_prompt,
        images,
        0.25,
    )
    .await?;

    let mut res = serde_json::from_value::<ProfileChatResult>(val)
        .map_err(|e| format!("Format respons chatbot Gemini tidak sesuai: {e}"))?;
    if res.patch.is_empty() {
        res.has_patch = false;
    }
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_healthy_fallback_models_in_priority_order() {
        let avail = vec![
            "gemini-4-hydrogen".to_string(),
            "gemini-2.5-flash".to_string(),
            "gemini-3.6-pro".to_string(),
            "gemini-3.6-flash".to_string(),
            "gemini-3.5-flash-lite".to_string(),
            "gemini-embedding-001".to_string(),
        ];
        let fb = pick_fallback_models(&avail, "gemini-4-hydrogen");
        assert_eq!(fb[0], "gemini-3.5-flash-lite");
        assert_eq!(fb[1], "gemini-3.6-flash");
        assert_eq!(fb[2], "gemini-3.6-pro");
        assert!(!fb.iter().any(|m| m == "gemini-4-hydrogen" || m.contains("2.5")));
    }
}
