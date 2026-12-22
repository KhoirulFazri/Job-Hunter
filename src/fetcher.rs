use crate::gemini::{sanitize_no_dashes, ExtractedJob};
use reqwest::Client;
use serde_json::Value;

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
                });
            }
        }
    }
    Ok(results)
}
