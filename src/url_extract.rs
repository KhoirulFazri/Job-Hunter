use crate::gemini::sanitize_no_dashes;
use regex::Regex;
use reqwest::{redirect::Policy, Client, Url};
use serde::Serialize;
use serde_json::Value;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

const MAX_BODY_BYTES: usize = 1_500_000;
const MAX_REDIRECTS: usize = 5;
const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Debug, Clone, Serialize)]
pub struct ParsedJobPage {
    pub url: String,
    pub source: String,
    pub title: String,
    pub company: String,
    pub location: String,
    pub description: String,
    pub raw_text: String,
    pub method: String,
}

#[derive(Debug, Clone)]
pub enum FetchJobError {
    InvalidUrl(String),
    Blocked {
        source: String,
        url: String,
        reason: String,
    },
    Network(String),
}

pub fn detect_source_from_url(url_str: &str) -> String {
    let host = Url::parse(url_str)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_lowercase()))
        .unwrap_or_default();

    if host.contains("jobstreet.") || host.contains("seek.") {
        "JobStreet".to_string()
    } else if host.contains("linkedin.") {
        "LinkedIn".to_string()
    } else if host.contains("glints.") {
        "Glints".to_string()
    } else if host.contains("kalibrr.") {
        "Kalibrr".to_string()
    } else if host.contains("dealls.") {
        "Dealls".to_string()
    } else if host.contains("karir.com") {
        "Karir.com".to_string()
    } else if host.contains("kitalulus.") {
        "KitaLulus".to_string()
    } else if host.contains("loker.id") {
        "Loker.id".to_string()
    } else if host.contains("indeed.") {
        "Indeed".to_string()
    } else if host.contains("instagram.") || host.contains("instagr.am") {
        "Instagram".to_string()
    } else if host.contains("threads.net") || host.contains("threads.com") {
        "Threads".to_string()
    } else if host.contains("remotive.") {
        "Remotive".to_string()
    } else if host.contains("jobicy.") {
        "Jobicy".to_string()
    } else if host.contains("himalayas.") {
        "Himalayas".to_string()
    } else {
        "Karir / Website Resmi".to_string()
    }
}

fn is_disallowed_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    let is_cgnat = o[0] == 100 && (o[1] & 0xc0) == 64;
    let is_benchmark = o[0] == 198 && (o[1] == 18 || o[1] == 19);
    let is_reserved = o[0] >= 240;
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
        || is_cgnat
        || is_benchmark
        || is_reserved
}

fn is_disallowed_ipv6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    // IPv4-mapped ::ffff:a.b.c.d
    if s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0xffff {
        let v4 = Ipv4Addr::new(
            (s[6] >> 8) as u8,
            (s[6] & 0xff) as u8,
            (s[7] >> 8) as u8,
            (s[7] & 0xff) as u8,
        );
        return is_disallowed_ipv4(v4);
    }
    let is_ula = (s[0] & 0xfe00) == 0xfc00;
    let is_link_local = (s[0] & 0xffc0) == 0xfe80;
    ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || is_ula || is_link_local
}

fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_disallowed_ipv4(v4),
        IpAddr::V6(v6) => is_disallowed_ipv6(v6),
    }
}

async fn validate_public_url(url: &Url) -> Result<(), String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err("URL harus diawali http:// atau https://.".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URL tidak boleh berisi kredensial login.".to_string());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "Host URL tidak valid.".to_string())?;
    let host_lower = host.to_lowercase();
    if host_lower == "localhost"
        || host_lower.ends_with(".localhost")
        || host_lower.ends_with(".local")
        || host_lower.ends_with(".internal")
    {
        return Err("Akses ke host lokal/internal tidak diizinkan.".to_string());
    }

    let stripped = host.trim_matches(|c| c == '[' || c == ']');
    if let Ok(ip) = stripped.parse::<IpAddr>() {
        if is_disallowed_ip(ip) {
            return Err("Akses ke alamat IP privat/lokal tidak diizinkan.".to_string());
        }
        return Ok(());
    }

    let port = url.port_or_known_default().unwrap_or(80);
    let addrs = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| format!("Domain tidak dapat di-resolve ({host}): {e}"))?;
    let mut saw_any = false;
    for addr in addrs {
        saw_any = true;
        if is_disallowed_ip(addr.ip()) {
            return Err("Domain mengarah ke alamat IP privat/lokal yang tidak diizinkan.".to_string());
        }
    }
    if !saw_any {
        return Err("Domain tidak mengembalikan alamat IP publik.".to_string());
    }
    Ok(())
}

fn extract_linkedin_job_id(url: &Url) -> Option<String> {
    let host = url.host_str()?.to_lowercase();
    if !host.contains("linkedin.com") {
        return None;
    }
    for (k, v) in url.query_pairs() {
        if k == "currentJobId" && v.chars().all(|c| c.is_ascii_digit()) && v.len() >= 6 {
            return Some(v.to_string());
        }
    }
    let path = url.path();
    let re = Regex::new(r"/jobs/view/(?:[^/]*-)?(\d{6,})").ok()?;
    re.captures(path)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

fn normalize_candidate_urls(raw_url: &str) -> Result<(String, Vec<Url>), String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err("Link lowongan tidak boleh kosong.".to_string());
    }
    let with_scheme = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = Url::parse(&with_scheme).map_err(|e| format!("Format URL tidak valid: {e}"))?;

    if let Some(job_id) = extract_linkedin_job_id(&parsed) {
        let canonical = format!("https://www.linkedin.com/jobs/view/{job_id}/");
        let mut urls = Vec::new();
        if let Ok(guest) = Url::parse(&format!(
            "https://www.linkedin.com/jobs-guest/jobs/api/jobPosting/{job_id}"
        )) {
            urls.push(guest);
        }
        if let Ok(view) = Url::parse(&canonical) {
            urls.push(view);
        }
        return Ok((canonical, urls));
    }

    Ok((parsed.as_str().to_string(), vec![parsed]))
}

async fn fetch_html_ssrf_safe(start_url: &Url) -> Result<(u16, String, String), String> {
    let client = Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(18))
        .build()
        .map_err(|e| format!("Gagal menyiapkan HTTP client: {e}"))?;

    let mut current = start_url.clone();
    for _ in 0..=MAX_REDIRECTS {
        validate_public_url(&current).await?;
        let mut resp = client
            .get(current.clone())
            .header("User-Agent", BROWSER_UA)
            .header(
                "Accept",
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            )
            .header("Accept-Language", "id-ID,id;q=0.9,en-US;q=0.8,en;q=0.7")
            .send()
            .await
            .map_err(|e| format!("Gagal mengakses URL: {e}"))?;

        let status = resp.status();
        if status.is_redirection() {
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "Redirect tanpa header Location.".to_string())?;
            current = current
                .join(loc)
                .map_err(|e| format!("URL redirect tidak valid: {e}"))?;
            continue;
        }

        let mut buf: Vec<u8> = Vec::with_capacity(64 * 1024);
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("Gagal membaca isi halaman: {e}"))?
        {
            if buf.len() + chunk.len() > MAX_BODY_BYTES {
                let take = MAX_BODY_BYTES.saturating_sub(buf.len());
                buf.extend_from_slice(&chunk[..take]);
                break;
            }
            buf.extend_from_slice(&chunk);
        }

        let body = String::from_utf8_lossy(&buf).to_string();
        return Ok((status.as_u16(), current.as_str().to_string(), body));
    }

    Err("Terlalu banyak redirect pada URL lowongan.".to_string())
}

pub fn decode_html_entities(input: &str) -> String {
    let mut s = input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("&#x27;", "'")
        .replace("&#x2F;", "/")
        .replace("&bull;", "- ")
        .replace("&middot;", " - ");

    let re_dec = Regex::new(r"&#(\d{2,6});").unwrap();
    s = re_dec
        .replace_all(&s, |caps: &regex::Captures| {
            caps.get(1)
                .and_then(|m| m.as_str().parse::<u32>().ok())
                .and_then(char::from_u32)
                .map(|c| c.to_string())
                .unwrap_or_default()
        })
        .to_string();

    let re_hex = Regex::new(r"(?i)&#x([0-9a-f]{2,5});").unwrap();
    s = re_hex
        .replace_all(&s, |caps: &regex::Captures| {
            caps.get(1)
                .and_then(|m| u32::from_str_radix(m.as_str(), 16).ok())
                .and_then(char::from_u32)
                .map(|c| c.to_string())
                .unwrap_or_default()
        })
        .to_string();

    sanitize_no_dashes(&s)
}

pub fn html_to_clean_text(html: &str) -> String {
    let mut no_blocks = html.to_string();
    for tag in ["script", "style", "noscript", "svg", "iframe", "template"] {
        let re = Regex::new(&format!(r"(?is)<{tag}\b[^>]*>.*?</{tag}>")).unwrap();
        no_blocks = re.replace_all(&no_blocks, " ").to_string();
    }

    let re_li = Regex::new(r"(?is)<li[^>]*>").unwrap();
    let with_li = re_li.replace_all(&no_blocks, "\n- ");

    let re_br = Regex::new(r"(?is)<(?:br|/p|/div|/li|/h[1-6]|/tr|/section|/article)[^>]*>").unwrap();
    let with_nl = re_br.replace_all(&with_li, "\n");

    let re_tags = Regex::new(r"(?is)<[^>]+>").unwrap();
    let plain = re_tags.replace_all(&with_nl, " ");
    let decoded = decode_html_entities(&plain);

    let mut lines: Vec<String> = Vec::new();
    for raw_line in decoded.lines() {
        let collapsed: String = raw_line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !collapsed.is_empty() {
            lines.push(collapsed);
        }
    }
    sanitize_no_dashes(&lines.join("\n"))
}

fn is_job_posting_type(v: &Value) -> bool {
    match v.get("@type") {
        Some(Value::String(s)) => s.eq_ignore_ascii_case("JobPosting"),
        Some(Value::Array(arr)) => arr
            .iter()
            .any(|x| x.as_str().map(|s| s.eq_ignore_ascii_case("JobPosting")).unwrap_or(false)),
        _ => false,
    }
}

fn find_job_posting_node(val: &Value) -> Option<&Value> {
    match val {
        Value::Object(map) => {
            if is_job_posting_type(val) {
                return Some(val);
            }
            if let Some(graph) = map.get("@graph") {
                if let Some(found) = find_job_posting_node(graph) {
                    return Some(found);
                }
            }
            for v in map.values() {
                if matches!(v, Value::Object(_) | Value::Array(_)) {
                    if let Some(found) = find_job_posting_node(v) {
                        return Some(found);
                    }
                }
            }
            None
        }
        Value::Array(arr) => {
            for item in arr {
                if let Some(found) = find_job_posting_node(item) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn extract_location_from_jsonld(node: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    let push_addr = |addr: &Value, parts: &mut Vec<String>| {
        let locality = addr.get("addressLocality").and_then(|v| v.as_str()).unwrap_or("").trim();
        let region = addr.get("addressRegion").and_then(|v| v.as_str()).unwrap_or("").trim();
        let country = match addr.get("addressCountry") {
            Some(Value::String(s)) => s.trim(),
            Some(Value::Object(m)) => m.get("name").and_then(|v| v.as_str()).unwrap_or("").trim(),
            _ => "",
        };
        for p in [locality, region, country] {
            if !p.is_empty() && !parts.iter().any(|x| x.eq_ignore_ascii_case(p)) {
                parts.push(p.to_string());
            }
        }
    };

    if let Some(jl) = node.get("jobLocation") {
        match jl {
            Value::Object(m) => {
                if let Some(addr) = m.get("address") {
                    push_addr(addr, &mut parts);
                } else {
                    push_addr(jl, &mut parts);
                }
            }
            Value::Array(arr) => {
                for item in arr.iter().take(2) {
                    if let Some(addr) = item.get("address") {
                        push_addr(addr, &mut parts);
                    } else {
                        push_addr(item, &mut parts);
                    }
                }
            }
            _ => {}
        }
    }

    let is_remote = node
        .get("jobLocationType")
        .and_then(|v| v.as_str())
        .map(|s| s.eq_ignore_ascii_case("TELECOMMUTE"))
        .unwrap_or(false);
    if is_remote && !parts.iter().any(|x| x.to_lowercase().contains("remote")) {
        parts.push("Remote".to_string());
    }

    if parts.is_empty() {
        "Indonesia".to_string()
    } else {
        sanitize_no_dashes(&parts.join(", "))
    }
}

fn extract_json_ld_job(html: &str) -> Option<(String, String, String, String)> {
    let re = Regex::new(r#"(?is)<script[^>]*type=["']application/ld\+json["'][^>]*>(.*?)</script>"#)
        .ok()?;
    for caps in re.captures_iter(html) {
        let raw = caps.get(1)?.as_str().trim();
        if raw.is_empty() {
            continue;
        }
        let parsed: Value = match serde_json::from_str(raw) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if let Some(jp) = find_job_posting_node(&parsed) {
            let title = jp
                .get("title")
                .or_else(|| jp.get("name"))
                .and_then(|v| v.as_str())
                .map(|s| decode_html_entities(s).trim().to_string())
                .unwrap_or_default();

            let company = match jp.get("hiringOrganization") {
                Some(Value::String(s)) => decode_html_entities(s).trim().to_string(),
                Some(Value::Object(m)) => m
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(|s| decode_html_entities(s).trim().to_string())
                    .unwrap_or_default(),
                Some(Value::Array(arr)) => arr
                    .first()
                    .and_then(|x| x.get("name").and_then(|v| v.as_str()))
                    .map(|s| decode_html_entities(s).trim().to_string())
                    .unwrap_or_default(),
                _ => String::new(),
            };

            let location = extract_location_from_jsonld(jp);
            let raw_desc = jp
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let description = html_to_clean_text(raw_desc)
                .chars()
                .take(8000)
                .collect::<String>();

            if !title.is_empty() && !company.is_empty() && description.len() >= 40 {
                return Some((title, company, location, description));
            }
        }
    }
    None
}

fn extract_linkedin_guest_html(html: &str) -> Option<(String, String, String, String)> {
    let re_title = Regex::new(r#"(?is)<h[12][^>]*class="[^"]*top-card-layout__title[^"]*"[^>]*>(.*?)</h[12]>"#).ok()?;
    let title = re_title
        .captures(html)
        .and_then(|c| c.get(1))
        .map(|m| html_to_clean_text(m.as_str()))
        .unwrap_or_default();

    let re_org = Regex::new(r#"(?is)<a[^>]*class="[^"]*topcard__org-name-link[^"]*"[^>]*>(.*?)</a>"#).ok()?;
    let company = re_org
        .captures(html)
        .and_then(|c| c.get(1))
        .map(|m| html_to_clean_text(m.as_str()))
        .unwrap_or_default();

    let re_loc = Regex::new(r#"(?is)<span[^>]*class="[^"]*topcard__flavor--bullet[^"]*"[^>]*>(.*?)</span>"#).ok()?;
    let location = re_loc
        .captures(html)
        .and_then(|c| c.get(1))
        .map(|m| html_to_clean_text(m.as_str()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Indonesia".to_string());

    let re_desc = Regex::new(r#"(?is)<div[^>]*class="[^"]*show-more-less-html__markup[^"]*"[^>]*>(.*?)</div>"#).ok()?;
    let description = re_desc
        .captures(html)
        .and_then(|c| c.get(1))
        .map(|m| html_to_clean_text(m.as_str()).chars().take(8000).collect::<String>())
        .unwrap_or_default();

    if !title.is_empty() && !company.is_empty() && description.len() >= 40 {
        Some((title, company, location, description))
    } else {
        None
    }
}

fn extract_meta_tag(html: &str, key: &str) -> String {
    let pattern = format!(
        r#"(?is)<meta[^>]+(?:property|name)=["']{}["'][^>]+content=["']([^"']+)["']"#,
        regex::escape(key)
    );
    if let Ok(re) = Regex::new(&pattern) {
        if let Some(c) = re.captures(html) {
            if let Some(m) = c.get(1) {
                return decode_html_entities(m.as_str()).trim().to_string();
            }
        }
    }
    let pattern_rev = format!(
        r#"(?is)<meta[^>]+content=["']([^"']+)["'][^>]+(?:property|name)=["']{}["']"#,
        regex::escape(key)
    );
    if let Ok(re) = Regex::new(&pattern_rev) {
        if let Some(c) = re.captures(html) {
            if let Some(m) = c.get(1) {
                return decode_html_entities(m.as_str()).trim().to_string();
            }
        }
    }
    String::new()
}

fn extract_html_title(html: &str) -> String {
    let re = Regex::new(r"(?is)<title[^>]*>(.*?)</title>").unwrap();
    re.captures(html)
        .and_then(|c| c.get(1))
        .map(|m| decode_html_entities(m.as_str()).trim().to_string())
        .unwrap_or_default()
}

fn detect_blocked_reason(status: u16, final_url: &str, html: &str) -> Option<String> {
    let lower = html.to_lowercase();
    let url_lower = final_url.to_lowercase();

    if url_lower.contains("/authwall") || url_lower.contains("/login") || url_lower.contains("/signin") {
        return Some("Halaman meminta login untuk melihat detail lowongan.".to_string());
    }
    if matches!(status, 401 | 403 | 429 | 503 | 999) {
        return Some(format!(
            "Portal menolak akses server otomatis (HTTP {status} / proteksi anti-bot)."
        ));
    }
    let bot_markers = [
        "cf-challenge",
        "challenge-platform",
        "just a moment...",
        "verify you are human",
        "checking your browser",
        "enable javascript and cookies to continue",
        "challenges.cloudflare.com",
        "authwall",
    ];
    if bot_markers.iter().any(|m| lower.contains(m)) {
        return Some("Portal menggunakan proteksi anti-bot / Cloudflare atau halaman wajib login.".to_string());
    }
    None
}

pub async fn fetch_and_parse_job_url(raw_url: &str) -> Result<ParsedJobPage, FetchJobError> {
    let (canonical_url, candidates) =
        normalize_candidate_urls(raw_url).map_err(FetchJobError::InvalidUrl)?;
    let source = detect_source_from_url(&canonical_url);

    let mut last_blocked: Option<String> = None;
    let mut last_err: Option<String> = None;

    for candidate in candidates {
        match fetch_html_ssrf_safe(&candidate).await {
            Ok((status, final_url, html)) => {
                // 1. JSON-LD JobPosting (standard Google Jobs schema, fastest & most accurate)
                if let Some((title, company, location, description)) = extract_json_ld_job(&html) {
                    return Ok(ParsedJobPage {
                        url: canonical_url,
                        source,
                        title,
                        company,
                        location,
                        description,
                        raw_text: String::new(),
                        method: "json-ld".to_string(),
                    });
                }

                // 2. LinkedIn guest job HTML markup
                if source == "LinkedIn" {
                    if let Some((title, company, location, description)) =
                        extract_linkedin_guest_html(&html)
                    {
                        return Ok(ParsedJobPage {
                            url: canonical_url,
                            source,
                            title,
                            company,
                            location,
                            description,
                            raw_text: String::new(),
                            method: "linkedin-guest".to_string(),
                        });
                    }
                }

                // 3. Check if blocked by anti-bot / login wall
                if let Some(reason) = detect_blocked_reason(status, &final_url, &html) {
                    last_blocked = Some(reason);
                    continue;
                }

                if status >= 400 {
                    last_err = Some(format!("Halaman mengembalikan status HTTP {status}."));
                    continue;
                }

                // 4. General HTML metadata + visible text (for Gemini AI extraction)
                let og_title = extract_meta_tag(&html, "og:title");
                let page_title = extract_html_title(&html);
                let og_desc = extract_meta_tag(&html, "og:description");
                let meta_desc = extract_meta_tag(&html, "description");
                let visible = html_to_clean_text(&html);

                if visible.len() < 120 && og_desc.len() < 40 && meta_desc.len() < 40 {
                    last_blocked = Some(
                        "Halaman lowongan dirender sepenuhnya via JavaScript atau membutuhkan login di browser."
                            .to_string(),
                    );
                    continue;
                }

                let mut combined = String::new();
                if !og_title.is_empty() {
                    combined.push_str(&format!("OG_TITLE: {og_title}\n"));
                }
                if !page_title.is_empty() && page_title != og_title {
                    combined.push_str(&format!("PAGE_TITLE: {page_title}\n"));
                }
                if !og_desc.is_empty() {
                    combined.push_str(&format!("OG_DESC: {og_desc}\n"));
                } else if !meta_desc.is_empty() {
                    combined.push_str(&format!("META_DESC: {meta_desc}\n"));
                }
                combined.push_str("\nPAGE_CONTENT:\n");
                combined.push_str(&visible.chars().take(12000).collect::<String>());

                let fallback_title = if !og_title.is_empty() {
                    og_title
                } else {
                    page_title
                };
                let fallback_desc = if !visible.is_empty() {
                    visible.chars().take(4000).collect::<String>()
                } else {
                    og_desc
                };

                return Ok(ParsedJobPage {
                    url: canonical_url,
                    source,
                    title: fallback_title,
                    company: String::new(),
                    location: "Indonesia".to_string(),
                    description: fallback_desc,
                    raw_text: combined,
                    method: "html-text".to_string(),
                });
            }
            Err(e) => {
                last_err = Some(e);
            }
        }
    }

    if let Some(reason) = last_blocked {
        return Err(FetchJobError::Blocked {
            source,
            url: canonical_url,
            reason,
        });
    }

    Err(FetchJobError::Network(last_err.unwrap_or_else(|| {
        "Tidak dapat mengakses halaman lowongan.".to_string()
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_private_and_metadata_ips() {
        assert!(is_disallowed_ip("127.0.0.1".parse().unwrap()));
        assert!(is_disallowed_ip("10.0.0.5".parse().unwrap()));
        assert!(is_disallowed_ip("172.16.0.1".parse().unwrap()));
        assert!(is_disallowed_ip("192.168.1.1".parse().unwrap()));
        assert!(is_disallowed_ip("169.254.169.254".parse().unwrap()));
        assert!(is_disallowed_ip("100.64.0.1".parse().unwrap()));
        assert!(is_disallowed_ip("::1".parse().unwrap()));
        assert!(is_disallowed_ip("::ffff:127.0.0.1".parse().unwrap()));
        assert!(is_disallowed_ip("fc00::1".parse().unwrap()));
        assert!(is_disallowed_ip("fe80::1".parse().unwrap()));
        assert!(!is_disallowed_ip("8.8.8.8".parse().unwrap()));
        assert!(!is_disallowed_ip("1.1.1.1".parse().unwrap()));
    }

    #[test]
    fn normalizes_linkedin_search_url() {
        let (canonical, urls) = normalize_candidate_urls(
            "https://www.linkedin.com/jobs/search/?currentJobId=4123456789&keywords=Data%20Analyst",
        )
        .unwrap();
        assert_eq!(canonical, "https://www.linkedin.com/jobs/view/4123456789/");
        assert!(urls[0].as_str().contains("/jobs-guest/jobs/api/jobPosting/4123456789"));
    }

    #[test]
    fn parses_json_ld_job_posting_and_strips_dashes() {
        let html = r#"
        <html><head>
        <script type="application/ld+json">
        {
          "@context": "https://schema.org",
          "@graph": [{
            "@type": "JobPosting",
            "title": "Digital Analytics Staff",
            "hiringOrganization": { "name": "PT Topindo Atlas Asia" },
            "jobLocation": { "address": { "addressLocality": "Jakarta", "addressCountry": "ID" } },
            "description": "<p>Mengumpulkan &amp; menganalisis data \u2014 dashboard harian.</p><ul><li>Excel &amp; SQL</li><li>Laporan berkala</li></ul>"
          }]
        }
        </script>
        </head><body></body></html>"#;

        let (title, company, loc, desc) = extract_json_ld_job(html).expect("should parse json-ld");
        assert_eq!(title, "Digital Analytics Staff");
        assert_eq!(company, "PT Topindo Atlas Asia");
        assert_eq!(loc, "Jakarta, ID");
        assert!(desc.contains("Excel & SQL"));
        assert!(!desc.contains('\u{2014}'));
        assert!(!desc.contains('\u{2013}'));
    }

    #[test]
    fn detects_cloudflare_and_authwall() {
        assert!(detect_blocked_reason(403, "https://id.jobstreet.com/id/job/1", "Access Denied").is_some());
        assert!(detect_blocked_reason(200, "https://www.linkedin.com/authwall", "Sign in").is_some());
        assert!(detect_blocked_reason(200, "https://example.com/job/1", "<html><body>Just a moment... cf-challenge</body></html>").is_some());
        assert!(detect_blocked_reason(200, "https://example.com/job/1", "<html><body><h1>Data Analyst</h1></body></html>").is_none());
    }

    #[test]
    fn strips_scripts_and_styles_cleanly() {
        let html = "<html><head><style>body{color:red}</style><script>alert(1)</script></head><body><h1>Data Analyst</h1><p>SQL &amp; Python</p></body></html>";
        let clean = html_to_clean_text(html);
        assert!(clean.contains("Data Analyst"));
        assert!(clean.contains("SQL & Python"));
        assert!(!clean.contains("alert(1)"));
        assert!(!clean.contains("color:red"));
    }

    #[test]
    fn detects_ig_and_threads_sources() {
        assert_eq!(detect_source_from_url("https://www.instagram.com/p/C8xyz123/"), "Instagram");
        assert_eq!(detect_source_from_url("https://www.threads.net/@loker/post/abc"), "Threads");
        assert_eq!(detect_source_from_url("https://www.threads.com/@loker/post/abc"), "Threads");
    }
}
