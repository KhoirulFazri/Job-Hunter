use crate::gemini::{extract_json_block, sanitize_no_dashes, ExtractedJob};
use reqwest::Client;
use serde_json::{json, Value};

const GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta/models";

fn is_open_to_indonesia(loc: &str) -> bool {
    let l = loc.trim().to_lowercase();
    if l.is_empty() {
        return true;
    }
    let allowed = [
        "worldwide",
        "anywhere",
        "global",
        "indonesia",
        "apac",
        "asia",
        "southeast asia",
        "jakarta",
        "remote (worldwide)",
        "remote (anywhere)",
    ];
    allowed.iter().any(|k| l.contains(k))
}

fn is_title_relevant(title: &str, queries: &[String]) -> bool {
    let t = title.to_lowercase();
    for q in queries {
        let words: Vec<String> = q
            .to_lowercase()
            .split_whitespace()
            .filter(|w| w.len() >= 2 && !matches!(*w, "it" | "in" | "or" | "and"))
            .map(|w| w.to_string())
            .collect();
        if words.is_empty() {
            continue;
        }
        if words.iter().all(|w| t.contains(w)) {
            return true;
        }
        // Also match core domain words
        if words.len() >= 2 && words.iter().filter(|w| t.contains(w.as_str())).count() >= 2 {
            return true;
        }
    }
    let core_hits = [
        "data analyst",
        "digital analytics",
        "business analyst",
        "system analyst",
        "data scientist",
        "bi analyst",
        "business intelligence",
        "analytics",
        "machine learning",
        "ai engineer",
        "management trainee",
    ];
    core_hits.iter().any(|k| t.contains(k))
}

pub async fn fetch_from_gemini_search(
    client: &Client,
    api_key: &str,
    model: &str,
    profile: &Value,
    queries: &[String],
    location: &str,
    limit_per_query: usize,
) -> Result<Vec<ExtractedJob>, String> {
    if api_key.trim().is_empty() {
        return Err("GEMINI_API_KEY belum diisi di Pengaturan.".to_string());
    }

    let roles_str = queries.join(", ");
    let max_total = (queries.len() * limit_per_query).clamp(5, 10);
    let url = format!("{GEMINI_BASE_URL}/{model}:generateContent");
    let profile_summary = profile
        .pointer("/summaries/general")
        .and_then(|v| v.as_str())
        .unwrap_or("Informatics Engineering graduate skilled in Data Analytics, Business Analysis, Python, SQL, Excel, Tableau, Power BI, and AI tools.");

    let prompt = format!(
        "Cari lowongan kerja terbaru yang masih aktif di {location} (atau Remote) dari situs seperti JobStreet Indonesia, LinkedIn, Glints, Kalibrr, atau halaman karir resmi perusahaan untuk posisi: {roles_str}. \
Profil kandidat: {profile_summary} \
Ambil maksimal {max_total} lowongan NYATA dari hasil pencarian Google yang cocok untuk Fresh Graduate atau pengalaman 0-2 tahun. Jangan mengarang perusahaan atau URL palsu. \
Sekaligus nilai kecocokan tiap lowongan (match_score 0-100, verdict, strengths, gaps, interview_tips) dalam Bahasa Indonesia. \
JANGAN pernah memakai tanda em-dash atau en-dash. \
Kembalikan HANYA blok JSON valid dengan format persis ini tanpa teks tambahan:\n\
```json\n\
{{\n\
  \"jobs\": [\n\
    {{\n\
      \"title\": \"Judul Posisi\",\n\
      \"company\": \"Nama Perusahaan\",\n\
      \"location\": \"Kota / Remote\",\n\
      \"source\": \"JobStreet | LinkedIn | Glints | Kalibrr | Website Perusahaan\",\n\
      \"url\": \"https://...\",\n\
      \"description\": \"Ringkasan tanggung jawab dan kualifikasi utama (3-5 kalimat)\",\n\
      \"match_score\": 82,\n\
      \"category\": \"Data Analyst / BI | IT Business Analyst | Data Science / AI | IT Management Trainee\",\n\
      \"verdict\": \"Sangat Cocok | Cocok | Cukup Cocok\",\n\
      \"strengths\": [\"Kekuatan 1\", \"Kekuatan 2\"],\n\
      \"gaps\": [\"Catatan/celah 1\"],\n\
      \"interview_tips\": [\"Tips 1\", \"Tips 2\"]\n\
    }}\n\
  ]\n\
}}\n\
```"
    );

    let payload = json!({
        "contents": [{ "role": "user", "parts": [{ "text": prompt }] }],
        "tools": [{ "google_search": {} }]
    });

    let resp = client
        .post(&url)
        .header("x-goog-api-key", api_key)
        .json(&payload)
        .send()
        .await
        .map_err(|e| format!("Gagal menghubungi Gemini Search: {e}"))?;

    let status = resp.status();
    let body_text = resp
        .text()
        .await
        .map_err(|e| format!("Gagal membaca respons Gemini Search: {e}"))?;

    if !status.is_success() {
        let msg = serde_json::from_str::<Value>(&body_text)
            .ok()
            .and_then(|v| {
                v.pointer("/error/message")
                    .and_then(|m| m.as_str())
                    .map(|s| s.to_string())
            })
            .unwrap_or_else(|| body_text.chars().take(280).collect());
        if status.as_u16() == 429 {
            return Err("Gemini Google Search memerlukan billing aktif di Google AI Studio (kuota tool search = 0 di free tier). Gunakan opsi 'Multi-Source Gratis (Remotive + Jobicy + Himalayas)', JSearch, atau Ekstrak Teks/Email Job Alert!".to_string());
        }
        return Err(format!("Gemini Search error ({status}): {msg}"));
    }

    let resp_json: Value = serde_json::from_str(&body_text)
        .map_err(|e| format!("Respons Gemini Search bukan JSON valid: {e}"))?;
    let parts = resp_json
        .pointer("/candidates/0/content/parts")
        .and_then(|p| p.as_array())
        .ok_or_else(|| "Gemini Search tidak mengembalikan hasil.".to_string())?;

    let mut combined = String::new();
    for p in parts {
        if let Some(t) = p.get("text").and_then(|x| x.as_str()) {
            combined.push_str(t);
        }
    }

    let parsed = extract_json_block(&combined)?;
    let arr = parsed
        .get("jobs")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "Format daftar lowongan dari Gemini Search tidak ditemukan.".to_string())?;

    let mut results = Vec::new();
    for item in arr {
        let title = item.get("title").and_then(|v| v.as_str()).unwrap_or("").trim();
        let company = item.get("company").and_then(|v| v.as_str()).unwrap_or("").trim();
        if title.is_empty() || company.is_empty() {
            continue;
        }
        let loc = item.get("location").and_then(|v| v.as_str()).unwrap_or(location);
        let src = item.get("source").and_then(|v| v.as_str()).unwrap_or("Google Search");
        let link = item.get("url").and_then(|v| v.as_str()).unwrap_or("");
        let desc = item.get("description").and_then(|v| v.as_str()).unwrap_or("");
        let match_score = item.get("match_score").and_then(|v| v.as_i64()).map(|n| n as i32);
        let category = item.get("category").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let verdict = item.get("verdict").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let str_list = |key: &str| -> Vec<String> {
            item.get(key)
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(sanitize_no_dashes))
                        .collect()
                })
                .unwrap_or_default()
        };
        results.push(ExtractedJob {
            title: sanitize_no_dashes(title),
            company: sanitize_no_dashes(company),
            location: sanitize_no_dashes(loc),
            source: sanitize_no_dashes(src),
            url: link.trim().to_string(),
            description: sanitize_no_dashes(desc),
            match_score,
            category: sanitize_no_dashes(&category),
            verdict: sanitize_no_dashes(&verdict),
            strengths: str_list("strengths"),
            gaps: str_list("gaps"),
            interview_tips: str_list("interview_tips"),
        });
    }
    Ok(results)
}

pub async fn fetch_from_remotive(
    client: &Client,
    queries: &[String],
    limit_per_query: usize,
) -> Result<Vec<ExtractedJob>, String> {
    let mut results = Vec::new();
    let html_tag_re = regex::Regex::new(r"<[^>]+>").unwrap();
    let ws_re = regex::Regex::new(r"\s+").unwrap();

    for q in queries.iter().take(4) {
        let resp = client
            .get("https://remotive.com/api/remote-jobs")
            .query(&[("search", q.as_str()), ("limit", "30")])
            .send()
            .await
            .map_err(|e| format!("Gagal menghubungi Remotive API: {e}"))?;

        if !resp.status().is_success() {
            continue;
        }
        let data: Value = resp.json().await.unwrap_or(Value::Null);
        let mut added_q = 0usize;
        if let Some(items) = data.get("jobs").and_then(|v| v.as_array()) {
            for item in items {
                if added_q >= limit_per_query {
                    break;
                }
                let title = item.get("title").and_then(|v| v.as_str()).unwrap_or("");
                let company = item.get("company_name").and_then(|v| v.as_str()).unwrap_or("");
                if title.is_empty() || company.is_empty() {
                    continue;
                }
                let loc = item
                    .get("candidate_required_location")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Worldwide");
                if !is_open_to_indonesia(loc) || !is_title_relevant(title, queries) {
                    continue;
                }
                let url = item.get("url").and_then(|v| v.as_str()).unwrap_or("");
                let raw_desc = item.get("description").and_then(|v| v.as_str()).unwrap_or("");
                let plain = html_tag_re.replace_all(raw_desc, " ");
                let clean_desc: String = ws_re.replace_all(&plain, " ").trim().chars().take(1800).collect();

                results.push(ExtractedJob {
                    title: sanitize_no_dashes(title),
                    company: sanitize_no_dashes(company),
                    location: sanitize_no_dashes(&format!("Remote ({loc})")),
                    source: "Remotive".to_string(),
                    url: url.to_string(),
                    description: sanitize_no_dashes(&clean_desc),
                    match_score: None,
                    category: String::new(),
                    verdict: String::new(),
                    strengths: Vec::new(),
                    gaps: Vec::new(),
                    interview_tips: Vec::new(),
                });
                added_q += 1;
            }
        }
    }
    Ok(results)
}

pub async fn fetch_from_jobicy(
    client: &Client,
    queries: &[String],
    limit_per_query: usize,
) -> Result<Vec<ExtractedJob>, String> {
    let mut results = Vec::new();
    let html_tag_re = regex::Regex::new(r"<[^>]+>").unwrap();
    let ws_re = regex::Regex::new(r"\s+").unwrap();

    for q in queries.iter().take(4) {
        let tag = q.split_whitespace().next().unwrap_or("data").to_lowercase();
        let resp = client
            .get("https://jobicy.com/api/v2/remote-jobs")
            .query(&[
                ("count", "30"),
                ("tag", &tag),
            ])
            .send()
            .await;

        let resp = match resp {
            Ok(r) if r.status().is_success() => r,
            _ => continue,
        };
        let data: Value = resp.json().await.unwrap_or(Value::Null);
        let mut added_q = 0usize;
        if let Some(items) = data.get("jobs").and_then(|v| v.as_array()) {
            for item in items {
                if added_q >= limit_per_query {
                    break;
                }
                let title = item.get("jobTitle").and_then(|v| v.as_str()).unwrap_or("");
                let company = item.get("companyName").and_then(|v| v.as_str()).unwrap_or("");
                if title.is_empty() || company.is_empty() {
                    continue;
                }
                let geo = item.get("jobGeo").and_then(|v| v.as_str()).unwrap_or("Anywhere");
                if !is_open_to_indonesia(geo) || !is_title_relevant(title, queries) {
                    continue;
                }
                let url = item.get("url").and_then(|v| v.as_str()).unwrap_or("");
                let raw_desc = item
                    .get("jobDescription")
                    .and_then(|v| v.as_str())
                    .or_else(|| item.get("jobExcerpt").and_then(|v| v.as_str()))
                    .unwrap_or("");
                let plain = html_tag_re.replace_all(raw_desc, " ");
                let clean_desc: String = ws_re.replace_all(&plain, " ").trim().chars().take(1800).collect();

                results.push(ExtractedJob {
                    title: sanitize_no_dashes(title),
                    company: sanitize_no_dashes(company),
                    location: sanitize_no_dashes(&format!("Remote ({geo})")),
                    source: "Jobicy".to_string(),
                    url: url.to_string(),
                    description: sanitize_no_dashes(&clean_desc),
                    match_score: None,
                    category: String::new(),
                    verdict: String::new(),
                    strengths: Vec::new(),
                    gaps: Vec::new(),
                    interview_tips: Vec::new(),
                });
                added_q += 1;
            }
        }
    }
    Ok(results)
}

pub async fn fetch_from_himalayas(
    client: &Client,
    queries: &[String],
    limit_per_query: usize,
) -> Result<Vec<ExtractedJob>, String> {
    let mut results = Vec::new();
    let html_tag_re = regex::Regex::new(r"<[^>]+>").unwrap();
    let ws_re = regex::Regex::new(r"\s+").unwrap();

    for q in queries.iter().take(4) {
        let resp = client
            .get("https://himalayas.app/jobs/api/search")
            .query(&[
                ("q", q.as_str()),
                ("limit", "25"),
            ])
            .send()
            .await;

        let resp = match resp {
            Ok(r) if r.status().is_success() => r,
            _ => continue,
        };
        let data: Value = resp.json().await.unwrap_or(Value::Null);
        let mut added_q = 0usize;
        if let Some(items) = data.get("jobs").and_then(|v| v.as_array()) {
            for item in items {
                if added_q >= limit_per_query {
                    break;
                }
                let title = item.get("title").and_then(|v| v.as_str()).unwrap_or("");
                let company = item.get("companyName").and_then(|v| v.as_str()).unwrap_or("");
                if title.is_empty() || company.is_empty() {
                    continue;
                }
                let locs: Vec<&str> = item
                    .get("locationRestrictions")
                    .and_then(|v| v.as_array())
                    .map(|arr| arr.iter().filter_map(|x| x.as_str()).collect())
                    .unwrap_or_default();
                let loc_label = if locs.is_empty() {
                    "Remote (Worldwide)".to_string()
                } else {
                    format!("Remote ({})", locs.join(", "))
                };
                if !is_open_to_indonesia(&loc_label) || !is_title_relevant(title, queries) {
                    continue;
                }
                let url = item
                    .get("applicationLink")
                    .and_then(|v| v.as_str())
                    .or_else(|| item.get("guid").and_then(|v| v.as_str()))
                    .unwrap_or("");
                let raw_desc = item
                    .get("description")
                    .and_then(|v| v.as_str())
                    .or_else(|| item.get("excerpt").and_then(|v| v.as_str()))
                    .unwrap_or("");
                let plain = html_tag_re.replace_all(raw_desc, " ");
                let clean_desc: String = ws_re.replace_all(&plain, " ").trim().chars().take(1800).collect();

                results.push(ExtractedJob {
                    title: sanitize_no_dashes(title),
                    company: sanitize_no_dashes(company),
                    location: sanitize_no_dashes(&loc_label),
                    source: "Himalayas".to_string(),
                    url: url.to_string(),
                    description: sanitize_no_dashes(&clean_desc),
                    match_score: None,
                    category: String::new(),
                    verdict: String::new(),
                    strengths: Vec::new(),
                    gaps: Vec::new(),
                    interview_tips: Vec::new(),
                });
                added_q += 1;
            }
        }
    }
    Ok(results)
}

pub async fn fetch_free_multi_source(
    client: &Client,
    queries: &[String],
    limit_per_query: usize,
) -> Result<Vec<ExtractedJob>, String> {
    let per_src = limit_per_query.clamp(2, 5);
    let (r1, r2, r3) = tokio::join!(
        fetch_from_remotive(client, queries, per_src),
        fetch_from_jobicy(client, queries, per_src),
        fetch_from_himalayas(client, queries, per_src)
    );
    let mut all = Vec::new();
    if let Ok(mut v) = r1 { all.append(&mut v); }
    if let Ok(mut v) = r2 { all.append(&mut v); }
    if let Ok(mut v) = r3 { all.append(&mut v); }
    Ok(all)
}

pub async fn fetch_from_serpapi(
    client: &Client,
    api_key: &str,
    queries: &[String],
    location: &str,
    limit_per_query: usize,
) -> Result<Vec<ExtractedJob>, String> {
    if api_key.trim().is_empty() {
        return Err("SERPAPI_KEY belum diisi di Pengaturan.".to_string());
    }
    let mut results = Vec::new();
    for q in queries {
        let resp = client
            .get("https://serpapi.com/search.json")
            .query(&[
                ("engine", "google_jobs"),
                ("q", q.as_str()),
                ("location", location),
                ("hl", "id"),
                ("api_key", api_key),
            ])
            .send()
            .await
            .map_err(|e| format!("Gagal menghubungi SerpApi: {e}"))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!(
                "SerpApi error ({status}): {}",
                txt.chars().take(200).collect::<String>()
            ));
        }
        let data: Value = resp
            .json()
            .await
            .map_err(|e| format!("Respons SerpApi tidak valid: {e}"))?;
        if let Some(items) = data.get("jobs_results").and_then(|v| v.as_array()) {
            for item in items.iter().take(limit_per_query) {
                let title = item
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                let company = item
                    .get("company_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                if title.is_empty() || company.is_empty() {
                    continue;
                }
                let loc = item
                    .get("location")
                    .and_then(|v| v.as_str())
                    .unwrap_or(location);
                let via = item
                    .get("via")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Google Jobs")
                    .replace("via ", "");
                let url = item
                    .pointer("/apply_options/0/link")
                    .and_then(|v| v.as_str())
                    .or_else(|| item.get("share_link").and_then(|v| v.as_str()))
                    .unwrap_or_default();
                let desc = item
                    .get("description")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();

                results.push(ExtractedJob {
                    title: sanitize_no_dashes(title),
                    company: sanitize_no_dashes(company),
                    location: sanitize_no_dashes(loc),
                    source: sanitize_no_dashes(&via),
                    url: url.to_string(),
                    description: sanitize_no_dashes(desc),
                    match_score: None,
                    category: String::new(),
                    verdict: String::new(),
                    strengths: Vec::new(),
                    gaps: Vec::new(),
                    interview_tips: Vec::new(),
                });
            }
        }
    }
    Ok(results)
}

pub async fn fetch_from_jsearch(
    client: &Client,
    rapidapi_key: &str,
    queries: &[String],
    limit_per_query: usize,
) -> Result<Vec<ExtractedJob>, String> {
    if rapidapi_key.trim().is_empty() {
        return Err("JSEARCH_API_KEY (RapidAPI) belum diisi di Pengaturan.".to_string());
    }
    let mut results = Vec::new();
    for q in queries {
        let query_str = format!("{q} in Indonesia");
        let resp = client
            .get("https://jsearch.p.rapidapi.com/search")
            .header("X-RapidAPI-Key", rapidapi_key)
            .header("X-RapidAPI-Host", "jsearch.p.rapidapi.com")
            .query(&[
                ("query", query_str.as_str()),
                ("page", "1"),
                ("num_pages", "1"),
                ("date_posted", "week"),
            ])
            .send()
            .await
            .map_err(|e| format!("Gagal menghubungi JSearch: {e}"))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!(
                "JSearch error ({status}): {}",
                txt.chars().take(200).collect::<String>()
            ));
        }
        let data: Value = resp
            .json()
            .await
            .map_err(|e| format!("Respons JSearch tidak valid: {e}"))?;
        if let Some(items) = data.get("data").and_then(|v| v.as_array()) {
            for item in items.iter().take(limit_per_query) {
                let title = item
                    .get("job_title")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                let company = item
                    .get("employer_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                if title.is_empty() || company.is_empty() {
                    continue;
                }
                let city = item.get("job_city").and_then(|v| v.as_str()).unwrap_or("");
                let country = item
                    .get("job_country")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Indonesia");
                let is_remote = item
                    .get("job_is_remote")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let mut loc = if !city.is_empty() {
                    format!("{city}, {country}")
                } else {
                    country.to_string()
                };
                if is_remote {
                    loc.push_str(" (Remote)");
                }
                let publisher = item
                    .get("job_publisher")
                    .and_then(|v| v.as_str())
                    .unwrap_or("JSearch");
                let url = item
                    .get("job_apply_link")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                let desc = item
                    .get("job_description")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();

                results.push(ExtractedJob {
                    title: sanitize_no_dashes(title),
                    company: sanitize_no_dashes(company),
                    location: sanitize_no_dashes(&loc),
                    source: sanitize_no_dashes(publisher),
                    url: url.to_string(),
                    description: sanitize_no_dashes(desc),
                    match_score: None,
                    category: String::new(),
                    verdict: String::new(),
                    strengths: Vec::new(),
                    gaps: Vec::new(),
                    interview_tips: Vec::new(),
                });
            }
        }
    }
    Ok(results)
}
