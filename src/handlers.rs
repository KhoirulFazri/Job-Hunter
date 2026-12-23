use crate::db::{now_iso, AppStore, Job};
use crate::fetcher::{
    fetch_free_multi_source, fetch_from_gemini_search, fetch_from_jsearch, fetch_from_remotive,
    fetch_from_serpapi,
};
use crate::gemini::{
    chat_upgrade_profile, extract_and_score_from_images, extract_and_score_single_job,
    extract_jobs_from_text, extract_single_job_only, generate_tailored_content,
    heuristic_score_job, list_available_models, sanitize_no_dashes, score_job, ChatTurn,
    ProfileUpgradePatch,
};
use crate::renderer::{build_application_package_sync, list_application_files, slugify, AppFileEntry};
use crate::url_extract::{detect_source_from_url, fetch_and_parse_job_url, FetchJobError};
use axum::{
    extract::{Path as AxumPath, Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::Next,
    response::{Html, IntoResponse, Response},
    Json,
};
use base64::Engine;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::Component;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct LoginAttempt {
    pub failures: u32,
    pub locked_until: Option<Instant>,
}

pub struct AppState {
    pub store: AppStore,
    pub http: Client,
    pub app_password: String,
    pub session_token: String,
    pub login_limiter: Mutex<HashMap<String, LoginAttempt>>,
}

type ApiError = (StatusCode, Json<Value>);

fn err_resp(status: StatusCode, msg: impl Into<String>) -> ApiError {
    (status, Json(json!({ "error": msg.into() })))
}

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn compute_session_token(password: &str) -> String {
    if password.is_empty() {
        return String::new();
    }
    let salt = std::env::var("APP_SESSION_SECRET")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .unwrap_or_else(|_| "job-hunter-default-salt".to_string());
    let first = sha256_bytes(format!("jh-v2:{password}:{salt}").as_bytes());
    let mut second_in = Vec::with_capacity(64);
    second_in.extend_from_slice(&first);
    second_in.extend_from_slice(salt.as_bytes());
    let digest = sha256_bytes(&second_in);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn client_key_from_headers(headers: &HeaderMap) -> String {
    headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "local".to_string())
}

fn is_request_authenticated(state: &AppState, headers: &HeaderMap) -> bool {
    if state.app_password.is_empty() {
        return !state.store.cloud_mode;
    }
    if let Some(pw) = headers.get("x-app-password").and_then(|v| v.to_str().ok()) {
        if ct_eq(pw.as_bytes(), state.app_password.as_bytes()) {
            return true;
        }
    }
    if let Some(cookie_hdr) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
        for part in cookie_hdr.split(';') {
            let trimmed = part.trim();
            if let Some(val) = trimmed.strip_prefix("jh_session=") {
                if ct_eq(val.as_bytes(), state.session_token.as_bytes()) {
                    return true;
                }
            }
        }
    }
    false
}

pub async fn security_headers_middleware(req: Request, next: Next) -> Response {
    let is_api = req.uri().path().starts_with("/api/");
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::X_FRAME_OPTIONS,
        HeaderValue::from_static("SAMEORIGIN"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
    if is_api {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store, private"),
        );
    }
    resp
}

pub async fn auth_middleware(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    if !path.starts_with("/api/")
        || path == "/api/health"
        || path.starts_with("/api/auth/")
    {
        return next.run(req).await;
    }
    if state.store.cloud_mode && state.app_password.is_empty() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "APP_PASSWORD belum diatur pada environment cloud. Akses diblokir demi keamanan." })),
        )
            .into_response();
    }
    if !is_request_authenticated(&state, req.headers()) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "Sesi belum login. Silakan masukkan password aplikasi." })),
        )
            .into_response();
    }
    next.run(req).await
}

pub async fn auth_status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Json<Value> {
    let misconfigured = state.store.cloud_mode && state.app_password.is_empty();
    let auth_required = !state.app_password.is_empty() || state.store.cloud_mode;
    let authenticated = is_request_authenticated(&state, &headers);
    Json(json!({
        "auth_required": auth_required,
        "authenticated": authenticated,
        "misconfigured": misconfigured,
        "cloud_mode": state.store.cloud_mode,
        "db_mode": if state.store.is_neon() { "neon-postgres" } else { "local-json" }
    }))
}

#[derive(Deserialize)]
pub struct LoginReq {
    pub password: String,
}

pub async fn auth_login(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<LoginReq>,
) -> Response {
    if state.store.cloud_mode && state.app_password.is_empty() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "APP_PASSWORD belum diatur di Vercel Environment Variables." })),
        )
            .into_response();
    }

    let client_key = client_key_from_headers(&headers);
    let now = Instant::now();
    {
        let mut map = state.login_limiter.lock().unwrap();
        if let Some(entry) = map.get(&client_key) {
            if let Some(until) = entry.locked_until {
                if now < until {
                    let secs = (until - now).as_secs().max(1);
                    return (
                        StatusCode::TOO_MANY_REQUESTS,
                        Json(json!({ "error": format!("Terlalu banyak percobaan gagal. Coba lagi dalam {secs} detik.") })),
                    )
                        .into_response();
                }
            }
        }
        // Prevent unbounded memory growth
        if map.len() > 256 {
            map.retain(|_, v| v.locked_until.map(|u| now < u).unwrap_or(false));
        }
    }

    if !state.app_password.is_empty()
        && !ct_eq(req.password.as_bytes(), state.app_password.as_bytes())
    {
        let locked_secs = {
            let mut map = state.login_limiter.lock().unwrap();
            let entry = map.entry(client_key).or_insert(LoginAttempt {
                failures: 0,
                locked_until: None,
            });
            entry.failures += 1;
            if entry.failures >= 5 {
                entry.locked_until = Some(Instant::now() + Duration::from_secs(120));
                entry.failures = 0;
                Some(120u64)
            } else {
                None
            }
        };
        tokio::time::sleep(Duration::from_millis(400)).await;
        let msg = match locked_secs {
            Some(s) => format!("Password salah 5 kali. Login dikunci selama {s} detik."),
            None => "Password salah.".to_string(),
        };
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": msg }))).into_response();
    }

    {
        let mut map = state.login_limiter.lock().unwrap();
        map.remove(&client_key);
    }

    let secure_flag = if state.store.cloud_mode { "; Secure" } else { "" };
    let cookie = format!(
        "jh_session={}; Path=/; HttpOnly; SameSite=Lax; Max-Age=2592000{}",
        state.session_token, secure_flag
    );
    (
        StatusCode::OK,
        [(header::SET_COOKIE, cookie)],
        Json(json!({ "authenticated": true })),
    )
        .into_response()
}

pub async fn auth_logout(State(state): State<Arc<AppState>>) -> Response {
    let secure_flag = if state.store.cloud_mode { "; Secure" } else { "" };
    (
        StatusCode::OK,
        [(
            header::SET_COOKIE,
            format!("jh_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{secure_flag}"),
        )],
        Json(json!({ "authenticated": false })),
    )
        .into_response()
}

pub async fn serve_index(State(state): State<Arc<AppState>>) -> Response {
    let idx = state.store.root_dir.join("static").join("index.html");
    match fs::read_to_string(idx) {
        Ok(html) => Html(html).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal memuat static/index.html: {e}"),
        )
            .into_response(),
    }
}

pub async fn health(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "engine": "rust-axum",
        "db_mode": if state.store.is_neon() { "neon-postgres" } else { "local-json" },
        "cloud_mode": state.store.cloud_mode
    }))
}

pub async fn get_profile(State(state): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let profile = state
        .store
        .load_master_profile()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let has_photo = state.store.load_photo_bytes().await.is_some();
    Ok(Json(json!({
        "profile": profile,
        "has_photo": has_photo
    })))
}

pub async fn save_profile(
    State(state): State<Arc<AppState>>,
    Json(profile): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if !profile.is_object() {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "Master profile harus berupa JSON object valid.",
        ));
    }
    state
        .store
        .save_master_profile(&profile)
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct ProfileChatReq {
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub job_id: Option<u64>,
    #[serde(default)]
    pub history: Vec<ChatTurn>,
    #[serde(default)]
    pub images: Vec<String>,
}

pub async fn profile_chat(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ProfileChatReq>,
) -> Result<Json<Value>, ApiError> {
    if req.message.trim().is_empty() && req.images.is_empty() {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "Ketik pesan atau lampirkan screenshot poster lowongan terlebih dahulu.",
        ));
    }
    if req.images.len() > 2 {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "Maksimal 2 gambar per pesan chat.",
        ));
    }

    let profile = state
        .store
        .load_master_profile()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let settings = state
        .store
        .get_settings()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let job = match req.job_id {
        Some(jid) => state
            .store
            .get_job(jid)
            .await
            .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?,
        None => None,
    };

    let mut parsed_imgs = Vec::with_capacity(req.images.len());
    for raw_img in &req.images {
        let pair = parse_poster_image_data_url(raw_img)
            .map_err(|e| err_resp(StatusCode::BAD_REQUEST, e))?;
        parsed_imgs.push(pair);
    }

    let msg = if req.message.trim().is_empty() {
        "Tolong analisis poster lowongan ini dibanding Master Profile saya dan sarankan skill atau pengalaman yang bisa di-upgrade."
    } else {
        req.message.trim()
    };

    let res = chat_upgrade_profile(
        &state.http,
        &settings.gemini_api_key,
        &settings.gemini_model,
        &profile,
        job.as_ref(),
        &req.history,
        msg,
        &parsed_imgs,
    )
    .await
    .map_err(|e| err_resp(StatusCode::BAD_GATEWAY, e))?;

    Ok(Json(json!({
        "reply": res.reply,
        "has_patch": res.has_patch,
        "patch_summary": res.patch_summary,
        "patch": res.patch
    })))
}

fn push_unique_str(arr: &mut Vec<Value>, val: &str) -> bool {
    let clean = sanitize_no_dashes(val.trim());
    if clean.is_empty() {
        return false;
    }
    let exists = arr
        .iter()
        .any(|v| v.as_str().map(|s| s.trim().eq_ignore_ascii_case(&clean)).unwrap_or(false));
    if !exists {
        arr.push(Value::String(clean));
        true
    } else {
        false
    }
}

pub fn merge_profile_patch(profile: &mut Value, patch: &ProfileUpgradePatch) -> Vec<String> {
    let mut applied = Vec::new();
    let Some(root) = profile.as_object_mut() else {
        return applied;
    };

    // 1. Add skills
    if !patch.add_skills.is_empty() {
        let skills_val = root
            .entry("skills".to_string())
            .or_insert_with(|| json!({}));
        if let Some(skills_map) = skills_val.as_object_mut() {
            for s in &patch.add_skills {
                let key = slugify(&s.category).replace('-', "_");
                if key.is_empty() {
                    continue;
                }
                let arr_val = skills_map.entry(key.clone()).or_insert_with(|| json!([]));
                if let Some(arr) = arr_val.as_array_mut() {
                    let mut added_items = Vec::new();
                    for item in &s.items {
                        if push_unique_str(arr, item) {
                            added_items.push(sanitize_no_dashes(item.trim()));
                        }
                    }
                    if !added_items.is_empty() {
                        applied.push(format!("Skill ({key}): +{}", added_items.join(", ")));
                    }
                }
            }
        }
    }

    // 2. Add experience bullets / tags
    if !patch.add_experience_bullets.is_empty() {
        if let Some(exp_arr) = root.get_mut("experience").and_then(|v| v.as_array_mut()) {
            for add in &patch.add_experience_bullets {
                let target_key = add.company_or_id.trim().to_lowercase();
                let idx = exp_arr
                    .iter()
                    .position(|e| {
                        let id = e.get("id").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
                        let comp = e
                            .get("company")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_lowercase();
                        let role = e
                            .get("role")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_lowercase();
                        !target_key.is_empty() && (id == target_key || comp.contains(&target_key) || target_key.contains(&comp) || role.contains(&target_key))
                    })
                    .or(if exp_arr.is_empty() { None } else { Some(0) });

                if let Some(i) = idx {
                    if let Some(obj) = exp_arr[i].as_object_mut() {
                        let comp_label = obj
                            .get("company")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Pengalaman")
                            .to_string();
                        let mut count = 0usize;
                        let bullets_val = obj
                            .entry("bullets".to_string())
                            .or_insert_with(|| json!([]));
                        if let Some(bullets) = bullets_val.as_array_mut() {
                            for b in &add.bullets {
                                if push_unique_str(bullets, b) {
                                    count += 1;
                                }
                            }
                        }
                        if !add.tags.is_empty() {
                            let tags_val = obj.entry("tags".to_string()).or_insert_with(|| json!([]));
                            if let Some(tags) = tags_val.as_array_mut() {
                                for t in &add.tags {
                                    let _ = push_unique_str(tags, t);
                                }
                            }
                        }
                        if count > 0 {
                            applied.push(format!("Pengalaman ({comp_label}): +{count} poin baru"));
                        }
                    }
                }
            }
        }
    }

    // 3. Add projects
    if !patch.add_projects.is_empty() {
        let proj_val = root
            .entry("projects".to_string())
            .or_insert_with(|| json!([]));
        if let Some(proj_arr) = proj_val.as_array_mut() {
            for p in &patch.add_projects {
                let pname = sanitize_no_dashes(p.name.trim());
                if pname.is_empty() || p.bullets.is_empty() {
                    continue;
                }
                let pid = slugify(&pname).replace('-', "_");
                let existing_pos = proj_arr.iter().position(|item| {
                    let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    id.eq_ignore_ascii_case(&pid) || name.eq_ignore_ascii_case(&pname)
                });
                if let Some(pos) = existing_pos {
                    if let Some(obj) = proj_arr[pos].as_object_mut() {
                        let mut added_b = 0usize;
                        if let Some(bullets) = obj.get_mut("bullets").and_then(|v| v.as_array_mut()) {
                            for b in &p.bullets {
                                if push_unique_str(bullets, b) {
                                    added_b += 1;
                                }
                            }
                        }
                        if added_b > 0 {
                            applied.push(format!("Proyek ({pname}): +{added_b} poin baru"));
                        }
                    }
                } else {
                    let clean_bullets: Vec<Value> = p
                        .bullets
                        .iter()
                        .map(|b| sanitize_no_dashes(b.trim()))
                        .filter(|b| !b.is_empty())
                        .map(Value::String)
                        .collect();
                    let clean_tools: Vec<Value> = p
                        .tools
                        .iter()
                        .map(|t| sanitize_no_dashes(t.trim()))
                        .filter(|t| !t.is_empty())
                        .map(Value::String)
                        .collect();
                    let clean_tags: Vec<Value> = p
                        .tags
                        .iter()
                        .map(|t| sanitize_no_dashes(t.trim()))
                        .filter(|t| !t.is_empty())
                        .map(Value::String)
                        .collect();
                    proj_arr.push(json!({
                        "id": pid,
                        "name": pname,
                        "period": if p.period.trim().is_empty() { "2026".to_string() } else { sanitize_no_dashes(p.period.trim()) },
                        "tools": clean_tools,
                        "tags": clean_tags,
                        "bullets": clean_bullets
                    }));
                    applied.push(format!("Proyek baru: {pname}"));
                }
            }
        }
    }

    // 4. Update summaries
    if !patch.update_summaries.is_empty() {
        let sum_val = root
            .entry("summaries".to_string())
            .or_insert_with(|| json!({}));
        if let Some(sum_map) = sum_val.as_object_mut() {
            for s in &patch.update_summaries {
                let track = s.track.trim().to_lowercase();
                let text = sanitize_no_dashes(s.text.trim());
                if matches!(
                    track.as_str(),
                    "general" | "business_analyst" | "data_analyst" | "ai_ml_engineer"
                ) && !text.is_empty()
                {
                    sum_map.insert(track.clone(), Value::String(text));
                    applied.push(format!("Summary ({track}) diperbarui"));
                }
            }
        }
    }

    applied
}

pub async fn apply_profile_patch(
    State(state): State<Arc<AppState>>,
    Json(patch): Json<ProfileUpgradePatch>,
) -> Result<Json<Value>, ApiError> {
    if patch.is_empty() {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "Tidak ada perubahan profil untuk diterapkan.",
        ));
    }

    let mut profile = state
        .store
        .load_master_profile()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let applied = merge_profile_patch(&mut profile, &patch);
    if applied.is_empty() {
        return Ok(Json(json!({
            "ok": true,
            "applied": [],
            "message": "Semua skill/pengalaman tersebut sudah ada di Master Profile."
        })));
    }

    state
        .store
        .save_master_profile(&profile)
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(Json(json!({
        "ok": true,
        "applied": applied,
        "profile": profile
    })))
}

#[derive(Deserialize)]
pub struct PhotoUploadReq {
    pub photo_base64: String,
}

pub async fn upload_photo(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PhotoUploadReq>,
) -> Result<Json<Value>, ApiError> {
    state
        .store
        .save_photo_base64(&req.photo_base64)
        .await
        .map_err(|e| err_resp(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn get_photo(State(state): State<Arc<AppState>>) -> Response {
    match state.store.load_photo_bytes().await {
        Some(bytes) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "image/jpeg"),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            bytes,
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, "Foto belum diupload.").into_response(),
    }
}

#[derive(Deserialize)]
pub struct BundleFileItem {
    pub category: String,
    pub name: String,
    pub ext: String,
    pub content_type: String,
    pub content_base64: String,
    #[serde(default)]
    pub size_bytes: u64,
}

#[derive(Deserialize)]
pub struct BundleJobItem {
    pub job: Job,
    #[serde(default)]
    pub files: Vec<BundleFileItem>,
}

#[derive(Deserialize)]
pub struct ImportBundleReq {
    pub master_profile: Option<Value>,
    pub photo_base64: Option<String>,
    #[serde(default)]
    pub jobs: Vec<BundleJobItem>,
}

pub async fn import_bundle(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ImportBundleReq>,
) -> Result<Json<Value>, ApiError> {
    let mut profile_saved = false;
    let mut photo_saved = false;
    let mut imported_jobs = 0usize;
    let mut imported_files = 0usize;

    if let Some(prof) = req.master_profile {
        if prof.is_object() {
            state
                .store
                .save_master_profile(&prof)
                .await
                .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            profile_saved = true;
        }
    }

    if let Some(photo) = req.photo_base64 {
        if !photo.trim().is_empty() {
            state
                .store
                .save_photo_base64(&photo)
                .await
                .map_err(|e| err_resp(StatusCode::BAD_REQUEST, e))?;
            photo_saved = true;
        }
    }

    let mut existing = state
        .store
        .list_jobs()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    for item in req.jobs {
        let mut incoming = item.job;
        let existing_match = existing.iter().find(|e| {
            e.title.trim().eq_ignore_ascii_case(incoming.title.trim())
                && e.company.trim().eq_ignore_ascii_case(incoming.company.trim())
        });

        let saved_job = if let Some(found) = existing_match {
            incoming.id = found.id;
            incoming.updated_at = now_iso();
            state
                .store
                .update_job(&incoming)
                .await
                .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            incoming
        } else {
            let saved = state
                .store
                .insert_job(incoming)
                .await
                .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            existing.push(saved.clone());
            saved
        };
        imported_jobs += 1;

        if let Some(neon) = &state.store.neon {
            for f in item.files {
                let sz = if f.size_bytes > 0 {
                    f.size_bytes
                } else {
                    (f.content_base64.len() as u64 * 3) / 4
                };
                neon.upsert_file(
                    saved_job.id,
                    &f.category,
                    &f.name,
                    &f.ext,
                    &f.content_type,
                    &f.content_base64,
                    sz,
                )
                .await
                .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
                imported_files += 1;
            }
        }
    }

    Ok(Json(json!({
        "ok": true,
        "profile_saved": profile_saved,
        "photo_saved": photo_saved,
        "imported_jobs": imported_jobs,
        "imported_files": imported_files
    })))
}

#[derive(Serialize)]
pub struct JobWithFiles {
    #[serde(flatten)]
    pub job: Job,
    pub files: Vec<AppFileEntry>,
}

pub async fn list_jobs(State(state): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let jobs = state
        .store
        .list_jobs()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let settings = state
        .store
        .get_settings()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let db_files_map = if state.store.is_neon() {
        state.store.list_all_db_files_by_job().await
    } else {
        std::collections::HashMap::new()
    };

    let mut items: Vec<JobWithFiles> = jobs
        .into_iter()
        .map(|j| {
            let files = if state.store.is_neon() {
                db_files_map.get(&j.id).cloned().unwrap_or_default()
            } else {
                list_application_files(&state.store.root_dir, &j.folder_slug)
            };
            JobWithFiles { job: j, files }
        })
        .collect();

    items.sort_by(|a, b| {
        b.job
            .match_score
            .unwrap_or(-1)
            .cmp(&a.job.match_score.unwrap_or(-1))
            .then(b.job.id.cmp(&a.job.id))
    });

    Ok(Json(json!({
        "jobs": items,
        "has_gemini_key": !settings.gemini_api_key.trim().is_empty(),
        "cloud_mode": state.store.cloud_mode,
        "db_mode": if state.store.is_neon() { "neon-postgres" } else { "local-json" }
    })))
}

#[derive(Deserialize)]
pub struct CreateJobReq {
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
    pub status: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub short_pitch: Option<String>,
    #[serde(default)]
    pub folder_slug: Option<String>,
}

pub async fn create_job(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateJobReq>,
) -> Result<Json<Value>, ApiError> {
    if req.title.trim().is_empty() || req.company.trim().is_empty() {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "Judul posisi dan nama perusahaan wajib diisi.",
        ));
    }

    let profile = state
        .store
        .load_master_profile()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let settings = state
        .store
        .get_settings()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let ts = now_iso();
    let mut job = Job {
        id: 0,
        title: sanitize_no_dashes(req.title.trim()),
        company: sanitize_no_dashes(req.company.trim()),
        location: sanitize_no_dashes(if req.location.trim().is_empty() {
            "Indonesia"
        } else {
            req.location.trim()
        }),
        source: sanitize_no_dashes(if req.source.trim().is_empty() {
            "Manual"
        } else {
            req.source.trim()
        }),
        url: req.url.trim().to_string(),
        description: sanitize_no_dashes(req.description.trim()),
        status: req.status.unwrap_or_else(|| "new".to_string()),
        match_score: None,
        category: "Lainnya".to_string(),
        verdict: "Belum Dinilai".to_string(),
        recommended_language: "id".to_string(),
        strengths: Vec::new(),
        gaps: Vec::new(),
        interview_tips: Vec::new(),
        folder_slug: req
            .folder_slug
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| slugify(&format!("{}-{}", req.company.trim(), req.title.trim()))),
        short_pitch: sanitize_no_dashes(&req.short_pitch.unwrap_or_default()),
        notes: sanitize_no_dashes(&req.notes.unwrap_or_default()),
        created_at: ts.clone(),
        updated_at: ts,
    };

    if let Ok(scored) = score_job(
        &state.http,
        &settings.gemini_api_key,
        &settings.gemini_model,
        &profile,
        &job,
    )
    .await
    {
        job.match_score = Some(scored.match_score);
        job.category = scored.category;
        job.verdict = scored.verdict;
        job.recommended_language = scored.recommended_language;
        job.strengths = scored.strengths;
        job.gaps = scored.gaps;
        job.interview_tips = scored.interview_tips;
    }

    let saved = state
        .store
        .insert_job(job)
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(Json(json!({ "job": saved })))
}

#[derive(Deserialize)]
pub struct UpdateJobReq {
    pub status: Option<String>,
    pub notes: Option<String>,
    pub title: Option<String>,
    pub company: Option<String>,
    pub location: Option<String>,
    pub url: Option<String>,
    pub description: Option<String>,
}

pub async fn update_job(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<u64>,
    Json(req): Json<UpdateJobReq>,
) -> Result<Json<Value>, ApiError> {
    let mut job = state
        .store
        .get_job(id)
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "Lowongan tidak ditemukan."))?;

    if let Some(s) = req.status {
        job.status = s;
    }
    if let Some(n) = req.notes {
        job.notes = sanitize_no_dashes(&n);
    }
    if let Some(t) = req.title {
        job.title = sanitize_no_dashes(&t);
    }
    if let Some(c) = req.company {
        job.company = sanitize_no_dashes(&c);
    }
    if let Some(l) = req.location {
        job.location = sanitize_no_dashes(&l);
    }
    if let Some(u) = req.url {
        job.url = u;
    }
    if let Some(d) = req.description {
        job.description = sanitize_no_dashes(&d);
    }
    job.updated_at = now_iso();

    state
        .store
        .update_job(&job)
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(Json(json!({ "job": job })))
}

pub async fn delete_job(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<u64>,
) -> Result<Json<Value>, ApiError> {
    let ok = state
        .store
        .delete_job(id)
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if !ok {
        return Err(err_resp(StatusCode::NOT_FOUND, "Lowongan tidak ditemukan."));
    }
    Ok(Json(json!({ "deleted": id })))
}

pub async fn rescore_job(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<u64>,
) -> Result<Json<Value>, ApiError> {
    let profile = state
        .store
        .load_master_profile()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let settings = state
        .store
        .get_settings()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let mut job = state
        .store
        .get_job(id)
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "Lowongan tidak ditemukan."))?;

    let scored = score_job(
        &state.http,
        &settings.gemini_api_key,
        &settings.gemini_model,
        &profile,
        &job,
    )
    .await
    .map_err(|e| err_resp(StatusCode::BAD_GATEWAY, e))?;

    job.match_score = Some(scored.match_score);
    job.category = scored.category;
    job.verdict = scored.verdict;
    job.recommended_language = scored.recommended_language;
    job.strengths = scored.strengths;
    job.gaps = scored.gaps;
    job.interview_tips = scored.interview_tips;
    job.updated_at = now_iso();

    state
        .store
        .update_job(&job)
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(Json(json!({ "job": job })))
}

#[derive(Deserialize)]
pub struct GenerateReq {
    #[serde(default = "default_lang")]
    pub language: String,
}

fn default_lang() -> String {
    "id".to_string()
}

pub async fn generate_package(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<u64>,
    Json(req): Json<GenerateReq>,
) -> Result<Json<Value>, ApiError> {
    let profile = state
        .store
        .load_master_profile()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let settings = state
        .store
        .get_settings()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let mut job = state
        .store
        .get_job(id)
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "Lowongan tidak ditemukan."))?;

    if settings.gemini_api_key.trim().is_empty() {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "GEMINI_API_KEY belum diisi. Buka menu Pengaturan dan masukkan API key dari Google AI Studio.",
        ));
    }

    let photo_bytes = state.store.load_photo_bytes().await;
    let use_temp_dir = state.store.is_neon();
    let langs: Vec<&str> = match req.language.as_str() {
        "en" => vec!["en"],
        "both" => vec!["id", "en"],
        _ => vec!["id"],
    };

    let mut last_slug = job.folder_slug.clone();
    let mut last_pitch = job.short_pitch.clone();

    for lang in langs {
        let content = generate_tailored_content(
            &state.http,
            &settings.gemini_api_key,
            &settings.gemini_model,
            &profile,
            &job,
            lang,
        )
        .await
        .map_err(|e| err_resp(StatusCode::BAD_GATEWAY, e))?;

        let root_clone = state.store.root_dir.clone();
        let profile_clone = profile.clone();
        let job_clone = job.clone();
        let lang_owned = lang.to_string();
        let photo_clone = photo_bytes.clone();

        let (slug, pitch, artifacts) = tokio::task::spawn_blocking(move || {
            build_application_package_sync(
                &root_clone,
                &profile_clone,
                &job_clone,
                &content,
                &lang_owned,
                photo_clone,
                use_temp_dir,
            )
        })
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("Task error: {e}")))?
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

        if let Some(neon) = &state.store.neon {
            for art in artifacts {
                let b64 = base64::engine::general_purpose::STANDARD.encode(&art.bytes);
                neon.upsert_file(
                    job.id,
                    &art.category,
                    &art.name,
                    &art.ext,
                    &art.content_type,
                    &b64,
                    art.bytes.len() as u64,
                )
                .await
                .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            }
        }

        last_slug = slug;
        if lang == "id" || last_pitch.is_empty() {
            last_pitch = pitch;
        }
    }

    job.folder_slug = last_slug.clone();
    job.short_pitch = last_pitch;
    if job.status == "new" {
        job.status = "acc".to_string();
    }
    job.updated_at = now_iso();

    state
        .store
        .update_job(&job)
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let files = if state.store.is_neon() {
        state.store.list_job_db_files(job.id).await
    } else {
        list_application_files(&state.store.root_dir, &last_slug)
    };
    Ok(Json(json!({ "job": job, "files": files })))
}

#[derive(Deserialize)]
pub struct BulkExtractReq {
    pub raw_text: String,
    #[serde(default)]
    pub default_source: String,
}

pub async fn bulk_extract_jobs(
    State(state): State<Arc<AppState>>,
    Json(req): Json<BulkExtractReq>,
) -> Result<Json<Value>, ApiError> {
    if req.raw_text.trim().is_empty() {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "Tempel teks email Job Alert atau daftar lowongan terlebih dahulu.",
        ));
    }

    let settings = state
        .store
        .get_settings()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let src = if req.default_source.trim().is_empty() {
        "Job Alert"
    } else {
        req.default_source.trim()
    };

    let extracted = extract_jobs_from_text(
        &state.http,
        &settings.gemini_api_key,
        &settings.gemini_model,
        &req.raw_text,
        src,
    )
    .await
    .map_err(|e| err_resp(StatusCode::BAD_GATEWAY, e))?;

    let added = insert_and_score_many(&state, extracted).await?;
    Ok(Json(json!({ "added_count": added.len(), "jobs": added })))
}

#[derive(Deserialize)]
pub struct ParseUrlReq {
    pub url: String,
}

fn blocked_err(source: &str, url: &str, reason: &str) -> ApiError {
    let tip = if source == "Instagram" || source == "Threads" {
        format!(
            "{reason} Untuk {source}, cukup upload atau tempel (Ctrl+V) screenshot poster lowongannya di bawah (bisa 1-3 slide), atau tempel teks caption-nya."
        )
    } else {
        format!(
            "{reason} Silakan buka link {source} di browser kamu, tekan Ctrl+A lalu Ctrl+C, lalu tempel teksnya di kotak 'Tempel Teks Halaman' (atau upload screenshot posternya) di bawah."
        )
    };
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "error": tip,
            "blocked": true,
            "source": source,
            "url": url
        })),
    )
}

fn parse_poster_image_data_url(raw: &str) -> Result<(String, String), String> {
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix("data:")
        .ok_or_else(|| "Format gambar poster tidak valid (harus data URL base64).".to_string())?;
    let (meta, b64) = rest
        .split_once(',')
        .ok_or_else(|| "Data URL gambar poster tidak lengkap.".to_string())?;
    if !meta.to_lowercase().ends_with(";base64") {
        return Err("Gambar poster harus menggunakan encoding base64.".to_string());
    }
    let mime = meta[..meta.len() - 7].trim().to_lowercase();
    let norm_mime = match mime.as_str() {
        "image/jpeg" | "image/jpg" => "image/jpeg",
        "image/png" => "image/png",
        "image/webp" => "image/webp",
        _ => return Err("Format poster hanya mendukung JPG, PNG, atau WebP.".to_string()),
    };

    let clean_b64: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(&clean_b64)
        .map_err(|_| "Isi base64 gambar poster rusak.".to_string())?;
    if decoded.len() < 16 {
        return Err("File gambar poster kosong atau terlalu kecil.".to_string());
    }
    if decoded.len() > 1_200_000 {
        return Err("Ukuran tiap gambar poster maksimal 1.2 MB.".to_string());
    }
    let magic_ok = match norm_mime {
        "image/jpeg" => decoded.starts_with(&[0xFF, 0xD8, 0xFF]),
        "image/png" => decoded.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
        "image/webp" => decoded.starts_with(b"RIFF") && decoded.len() >= 12 && &decoded[8..12] == b"WEBP",
        _ => false,
    };
    if !magic_ok {
        return Err("Isi file bukan gambar JPG/PNG/WebP yang valid.".to_string());
    }
    Ok((norm_mime.to_string(), clean_b64))
}

pub async fn parse_job_url(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ParseUrlReq>,
) -> Result<Json<Value>, ApiError> {
    let settings = state
        .store
        .get_settings()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let mut parsed = match fetch_and_parse_job_url(&req.url).await {
        Ok(p) => p,
        Err(FetchJobError::InvalidUrl(e)) => return Err(err_resp(StatusCode::BAD_REQUEST, e)),
        Err(FetchJobError::Blocked {
            source,
            url,
            reason,
        }) => return Err(blocked_err(&source, &url, &reason)),
        Err(FetchJobError::Network(e)) => return Err(err_resp(StatusCode::BAD_GATEWAY, e)),
    };

    if parsed.method == "html-text" && !settings.gemini_api_key.trim().is_empty() {
        if let Ok(ai) = extract_single_job_only(
            &state.http,
            &settings.gemini_api_key,
            &settings.gemini_model,
            &parsed.url,
            &parsed.source,
            &parsed.raw_text,
        )
        .await
        {
            if !ai.title.trim().is_empty() {
                parsed.title = sanitize_no_dashes(ai.title.trim());
            }
            if !ai.company.trim().is_empty() {
                parsed.company = sanitize_no_dashes(ai.company.trim());
            }
            if !ai.location.trim().is_empty() {
                parsed.location = sanitize_no_dashes(ai.location.trim());
            }
            if !ai.description.trim().is_empty() {
                parsed.description = sanitize_no_dashes(ai.description.trim());
            }
            parsed.method = "html-ai".to_string();
        }
    }

    Ok(Json(json!({
        "ok": true,
        "url": parsed.url,
        "source": parsed.source,
        "title": parsed.title,
        "company": parsed.company,
        "location": parsed.location,
        "description": parsed.description,
        "method": parsed.method
    })))
}

#[derive(Deserialize)]
pub struct CreateFromUrlReq {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub fallback_text: String,
    #[serde(default)]
    pub images: Vec<String>,
}

pub async fn create_job_from_url(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateFromUrlReq>,
) -> Result<Json<Value>, ApiError> {
    let url_trimmed = req.url.trim();
    let fallback_trimmed = req.fallback_text.trim();
    let has_images = !req.images.is_empty();

    if url_trimmed.is_empty() && fallback_trimmed.is_empty() && !has_images {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "Masukkan link lowongan, upload screenshot poster, atau tempel teks lowongan terlebih dahulu.",
        ));
    }
    if req.images.len() > 3 {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "Maksimal 3 gambar/slide poster dalam satu kali proses.",
        ));
    }

    let profile = state
        .store
        .load_master_profile()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let settings = state
        .store
        .get_settings()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let ts = now_iso();
    let mut job = Job {
        id: 0,
        title: String::new(),
        company: String::new(),
        location: "Indonesia".to_string(),
        source: if !url_trimmed.is_empty() {
            detect_source_from_url(url_trimmed)
        } else if has_images {
            "Instagram / Threads".to_string()
        } else {
            "Manual".to_string()
        },
        url: url_trimmed.to_string(),
        description: String::new(),
        status: "new".to_string(),
        match_score: None,
        category: "Lainnya".to_string(),
        verdict: "Belum Dinilai".to_string(),
        recommended_language: "id".to_string(),
        strengths: Vec::new(),
        gaps: Vec::new(),
        interview_tips: Vec::new(),
        folder_slug: String::new(),
        short_pitch: String::new(),
        notes: String::new(),
        created_at: ts.clone(),
        updated_at: ts,
    };

    let method: String;

    if has_images {
        if settings.gemini_api_key.trim().is_empty() {
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                "GEMINI_API_KEY belum diisi di Pengaturan untuk membaca gambar poster lowongan.",
            ));
        }
        let mut parsed_imgs = Vec::with_capacity(req.images.len());
        for raw_img in &req.images {
            let pair = parse_poster_image_data_url(raw_img)
                .map_err(|e| err_resp(StatusCode::BAD_REQUEST, e))?;
            parsed_imgs.push(pair);
        }

        let ai = extract_and_score_from_images(
            &state.http,
            &settings.gemini_api_key,
            &settings.gemini_model,
            &profile,
            url_trimmed,
            &job.source,
            fallback_trimmed,
            &parsed_imgs,
        )
        .await
        .map_err(|e| err_resp(StatusCode::BAD_GATEWAY, e))?;

        if ai.title.trim().is_empty() || ai.company.trim().is_empty() {
            return Err(err_resp(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Judul posisi atau nama perusahaan tidak terbaca jelas di gambar poster. Coba screenshot lebih jelas atau sertakan caption-nya.",
            ));
        }

        job.title = sanitize_no_dashes(ai.title.trim());
        job.company = sanitize_no_dashes(ai.company.trim());
        job.location = sanitize_no_dashes(ai.location.trim());
        job.description = sanitize_no_dashes(ai.description.trim());
        if !ai.apply_notes.trim().is_empty() {
            job.notes = sanitize_no_dashes(ai.apply_notes.trim());
        }
        job.match_score = Some(ai.match_score);
        job.category = sanitize_no_dashes(&ai.category);
        job.verdict = sanitize_no_dashes(&ai.verdict);
        job.recommended_language = ai.recommended_language;
        job.strengths = ai.strengths;
        job.gaps = ai.gaps;
        job.interview_tips = ai.interview_tips;
        method = "poster-vision-ai".to_string();
    } else if !fallback_trimmed.is_empty() {
        if settings.gemini_api_key.trim().is_empty() {
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                "GEMINI_API_KEY belum diisi di Pengaturan untuk mengekstrak teks halaman secara otomatis.",
            ));
        }
        let ai = extract_and_score_single_job(
            &state.http,
            &settings.gemini_api_key,
            &settings.gemini_model,
            &profile,
            url_trimmed,
            &job.source,
            fallback_trimmed,
        )
        .await
        .map_err(|e| err_resp(StatusCode::BAD_GATEWAY, e))?;

        if ai.title.trim().is_empty() || ai.company.trim().is_empty() {
            return Err(err_resp(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Judul posisi atau nama perusahaan tidak ditemukan pada teks yang ditempel. Pastikan seluruh deskripsi lowongan ikut tersalin.",
            ));
        }

        job.title = sanitize_no_dashes(ai.title.trim());
        job.company = sanitize_no_dashes(ai.company.trim());
        job.location = sanitize_no_dashes(ai.location.trim());
        job.description = sanitize_no_dashes(ai.description.trim());
        job.match_score = Some(ai.match_score);
        job.category = sanitize_no_dashes(&ai.category);
        job.verdict = sanitize_no_dashes(&ai.verdict);
        job.recommended_language = ai.recommended_language;
        job.strengths = ai.strengths;
        job.gaps = ai.gaps;
        job.interview_tips = ai.interview_tips;
        method = "pasted-text-ai".to_string();
    } else {
        let parsed = match fetch_and_parse_job_url(url_trimmed).await {
            Ok(p) => p,
            Err(FetchJobError::InvalidUrl(e)) => return Err(err_resp(StatusCode::BAD_REQUEST, e)),
            Err(FetchJobError::Blocked {
                source,
                url,
                reason,
            }) => return Err(blocked_err(&source, &url, &reason)),
            Err(FetchJobError::Network(e)) => return Err(err_resp(StatusCode::BAD_GATEWAY, e)),
        };

        job.url = parsed.url.clone();
        job.source = parsed.source.clone();

        if matches!(parsed.method.as_str(), "json-ld" | "linkedin-guest") {
            job.title = sanitize_no_dashes(parsed.title.trim());
            job.company = sanitize_no_dashes(parsed.company.trim());
            job.location = sanitize_no_dashes(parsed.location.trim());
            job.description = sanitize_no_dashes(parsed.description.trim());
            if let Ok(scored) = score_job(
                &state.http,
                &settings.gemini_api_key,
                &settings.gemini_model,
                &profile,
                &job,
            )
            .await
            {
                job.match_score = Some(scored.match_score);
                job.category = scored.category;
                job.verdict = scored.verdict;
                job.recommended_language = scored.recommended_language;
                job.strengths = scored.strengths;
                job.gaps = scored.gaps;
                job.interview_tips = scored.interview_tips;
            }
            method = parsed.method;
        } else if !settings.gemini_api_key.trim().is_empty() {
            let ai = extract_and_score_single_job(
                &state.http,
                &settings.gemini_api_key,
                &settings.gemini_model,
                &profile,
                &parsed.url,
                &parsed.source,
                &parsed.raw_text,
            )
            .await
            .map_err(|e| err_resp(StatusCode::BAD_GATEWAY, e))?;

            if ai.title.trim().is_empty() || ai.company.trim().is_empty() {
                return Err(blocked_err(
                    &parsed.source,
                    &parsed.url,
                    "Detail lowongan pada halaman tidak terbaca lengkap oleh server (kemungkinan dirender dinamis di browser).",
                ));
            }
            job.title = sanitize_no_dashes(ai.title.trim());
            job.company = sanitize_no_dashes(ai.company.trim());
            job.location = sanitize_no_dashes(ai.location.trim());
            job.description = sanitize_no_dashes(ai.description.trim());
            job.match_score = Some(ai.match_score);
            job.category = sanitize_no_dashes(&ai.category);
            job.verdict = sanitize_no_dashes(&ai.verdict);
            job.recommended_language = ai.recommended_language;
            job.strengths = ai.strengths;
            job.gaps = ai.gaps;
            job.interview_tips = ai.interview_tips;
            method = "html-ai".to_string();
        } else {
            if parsed.title.trim().is_empty() {
                return Err(blocked_err(
                    &parsed.source,
                    &parsed.url,
                    "Judul lowongan tidak ditemukan otomatis dan GEMINI_API_KEY belum diisi.",
                ));
            }
            job.title = sanitize_no_dashes(parsed.title.trim());
            job.company = if parsed.company.trim().is_empty() {
                parsed.source.clone()
            } else {
                sanitize_no_dashes(parsed.company.trim())
            };
            job.location = sanitize_no_dashes(parsed.location.trim());
            job.description = sanitize_no_dashes(parsed.description.trim());
            let scored = heuristic_score_job(&job);
            job.match_score = Some(scored.match_score);
            job.category = scored.category;
            job.verdict = scored.verdict;
            job.recommended_language = scored.recommended_language;
            job.strengths = scored.strengths;
            job.gaps = scored.gaps;
            job.interview_tips = scored.interview_tips;
            method = "html-meta".to_string();
        }
    }

    job.folder_slug = slugify(&format!("{}-{}", job.company, job.title));

    let existing = state
        .store
        .list_jobs()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let matched_existing = existing.into_iter().find(|e| {
        (!job.url.is_empty() && !e.url.is_empty() && e.url.trim().eq_ignore_ascii_case(job.url.trim()))
            || (e.title.trim().eq_ignore_ascii_case(job.title.trim())
                && e.company.trim().eq_ignore_ascii_case(job.company.trim()))
    });

    let (saved, deduplicated) = if let Some(mut prev) = matched_existing {
        prev.title = job.title;
        prev.company = job.company;
        prev.location = job.location;
        prev.source = job.source;
        if !job.url.is_empty() {
            prev.url = job.url;
        }
        if !job.description.is_empty() {
            prev.description = job.description;
        }
        if !job.notes.is_empty() && prev.notes.is_empty() {
            prev.notes = job.notes;
        }
        if job.match_score.is_some() {
            prev.match_score = job.match_score;
            prev.category = job.category;
            prev.verdict = job.verdict;
            prev.recommended_language = job.recommended_language;
            prev.strengths = job.strengths;
            prev.gaps = job.gaps;
            prev.interview_tips = job.interview_tips;
        }
        prev.updated_at = now_iso();
        state
            .store
            .update_job(&prev)
            .await
            .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        (prev, true)
    } else {
        let inserted = state
            .store
            .insert_job(job)
            .await
            .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        (inserted, false)
    };

    Ok(Json(json!({
        "job": saved,
        "method": method,
        "deduplicated": deduplicated
    })))
}

#[derive(Deserialize)]
pub struct FetchReq {
    pub provider: String,
    pub queries: Option<Vec<String>>,
    pub location: Option<String>,
    pub limit_per_query: Option<usize>,
}

pub async fn fetch_jobs(
    State(state): State<Arc<AppState>>,
    Json(req): Json<FetchReq>,
) -> Result<Json<Value>, ApiError> {
    let profile = state
        .store
        .load_master_profile()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let settings = state
        .store
        .get_settings()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let queries = req
        .queries
        .filter(|q| !q.is_empty())
        .unwrap_or(settings.target_roles.clone());
    let loc = req
        .location
        .filter(|l| !l.trim().is_empty())
        .unwrap_or_else(|| "Indonesia".to_string());
    let limit = req.limit_per_query.unwrap_or(4).min(10);

    let fetched = match req.provider.as_str() {
        "free_multi" => fetch_free_multi_source(&state.http, &queries, limit)
            .await
            .map_err(|e| err_resp(StatusCode::BAD_GATEWAY, e))?,
        "gemini_search" => fetch_from_gemini_search(
            &state.http,
            &settings.gemini_api_key,
            &settings.gemini_model,
            &profile,
            &queries,
            &loc,
            limit,
        )
        .await
        .map_err(|e| err_resp(StatusCode::BAD_GATEWAY, e))?,
        "remotive" => fetch_from_remotive(&state.http, &queries, limit)
            .await
            .map_err(|e| err_resp(StatusCode::BAD_GATEWAY, e))?,
        "serpapi" => {
            fetch_from_serpapi(&state.http, &settings.serpapi_key, &queries, &loc, limit)
                .await
                .map_err(|e| err_resp(StatusCode::BAD_REQUEST, e))?
        }
        "jsearch" => fetch_from_jsearch(&state.http, &settings.jsearch_api_key, &queries, limit)
            .await
            .map_err(|e| err_resp(StatusCode::BAD_REQUEST, e))?,
        _ => {
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                "Provider tidak dikenal.",
            ))
        }
    };

    let added = insert_and_score_many(&state, fetched).await?;
    Ok(Json(json!({ "added_count": added.len(), "jobs": added })))
}

async fn insert_and_score_many(
    state: &Arc<AppState>,
    items: Vec<crate::gemini::ExtractedJob>,
) -> Result<Vec<Job>, ApiError> {
    let mut existing = state
        .store
        .list_jobs()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let mut added = Vec::new();

    for item in items {
        if AppStore::is_duplicate(&existing, &item.title, &item.company, &item.url) {
            continue;
        }
        let ts = now_iso();
        let mut job = Job {
            id: 0,
            title: sanitize_no_dashes(&item.title),
            company: sanitize_no_dashes(&item.company),
            location: sanitize_no_dashes(&item.location),
            source: sanitize_no_dashes(&item.source),
            url: item.url,
            description: sanitize_no_dashes(&item.description),
            status: "new".to_string(),
            match_score: None,
            category: "Lainnya".to_string(),
            verdict: "Belum Dinilai".to_string(),
            recommended_language: "id".to_string(),
            strengths: Vec::new(),
            gaps: Vec::new(),
            interview_tips: Vec::new(),
            folder_slug: slugify(&format!("{}-{}", item.company, item.title)),
            short_pitch: String::new(),
            notes: String::new(),
            created_at: ts.clone(),
            updated_at: ts,
        };
        if let Some(ms) = item.match_score {
            job.match_score = Some(ms);
            job.category = if item.category.is_empty() {
                "Data / Tech".to_string()
            } else {
                item.category
            };
            job.verdict = if item.verdict.is_empty() {
                "Cocok".to_string()
            } else {
                item.verdict
            };
            job.strengths = item.strengths;
            job.gaps = item.gaps;
            job.interview_tips = item.interview_tips;
        } else {
            let scored = heuristic_score_job(&job);
            job.match_score = Some(scored.match_score);
            job.category = scored.category;
            job.verdict = scored.verdict;
            job.recommended_language = scored.recommended_language;
            job.strengths = scored.strengths;
            job.gaps = scored.gaps;
            job.interview_tips = scored.interview_tips;
        }

        let saved = state
            .store
            .insert_job(job)
            .await
            .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        existing.push(saved.clone());
        added.push(saved);
    }
    Ok(added)
}

pub async fn open_job_folder(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<u64>,
) -> Result<Json<Value>, ApiError> {
    if state.store.cloud_mode {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "Fitur buka Windows Explorer hanya tersedia saat dijalankan lokal di komputer.",
        ));
    }
    let job = state
        .store
        .get_job(id)
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "Lowongan tidak ditemukan."))?;
    let folder = state.store.root_dir.join("applications").join(&job.folder_slug);
    let _ = fs::create_dir_all(&folder);
    let _ = Command::new("explorer.exe").arg(&folder).spawn();
    Ok(Json(json!({ "opened": folder.to_string_lossy() })))
}

fn mask_key(k: &str) -> String {
    let trimmed = k.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.len() <= 8 {
        return "****".to_string();
    }
    format!(
        "{}...{}",
        &trimmed[..4],
        &trimmed[trimmed.len().saturating_sub(4)..]
    )
}

pub async fn get_gemini_models(State(state): State<Arc<AppState>>) -> Json<Value> {
    let api_key = state
        .store
        .get_settings()
        .await
        .map(|s| s.gemini_api_key)
        .unwrap_or_default();
    let models = list_available_models(&state.http, &api_key)
        .await
        .unwrap_or_else(|_| vec!["gemini-4-hydrogen".to_string()]);
    Json(json!({ "models": models }))
}

pub async fn get_settings(State(state): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let s = state
        .store
        .get_settings()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({
        "has_gemini_key": !s.gemini_api_key.trim().is_empty(),
        "gemini_key_masked": mask_key(&s.gemini_api_key),
        "gemini_model": s.gemini_model,
        "has_serpapi_key": !s.serpapi_key.trim().is_empty(),
        "serpapi_key_masked": mask_key(&s.serpapi_key),
        "has_jsearch_key": !s.jsearch_api_key.trim().is_empty(),
        "jsearch_key_masked": mask_key(&s.jsearch_api_key),
        "target_roles": s.target_roles,
        "preferred_locations": s.preferred_locations
    })))
}

#[derive(Deserialize)]
pub struct UpdateSettingsReq {
    pub gemini_api_key: Option<String>,
    pub gemini_model: Option<String>,
    pub serpapi_key: Option<String>,
    pub jsearch_api_key: Option<String>,
    pub target_roles: Option<Vec<String>>,
    pub preferred_locations: Option<String>,
}

pub async fn update_settings(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UpdateSettingsReq>,
) -> Result<Json<Value>, ApiError> {
    let mut s = state
        .store
        .get_settings()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if let Some(k) = req.gemini_api_key {
        if !k.trim().is_empty() {
            s.gemini_api_key = k.trim().to_string();
        }
    }
    if let Some(m) = req.gemini_model {
        if !m.trim().is_empty() {
            s.gemini_model = m.trim().to_string();
        }
    }
    if let Some(k) = req.serpapi_key {
        if !k.trim().is_empty() {
            s.serpapi_key = k.trim().to_string();
        }
    }
    if let Some(k) = req.jsearch_api_key {
        if !k.trim().is_empty() {
            s.jsearch_api_key = k.trim().to_string();
        }
    }
    if let Some(roles) = req.target_roles {
        s.target_roles = roles;
    }
    if let Some(loc) = req.preferred_locations {
        s.preferred_locations = sanitize_no_dashes(&loc);
    }

    state
        .store
        .save_settings(&s)
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    get_settings(State(state)).await
}

pub async fn serve_db_file(
    State(state): State<Arc<AppState>>,
    AxumPath(file_id): AxumPath<u64>,
) -> Response {
    let Some(neon) = &state.store.neon else {
        return (StatusCode::NOT_FOUND, "Mode database Neon tidak aktif.").into_response();
    };
    match neon.get_file_by_id(file_id).await {
        Ok(Some(row)) => {
            let ctype = row
                .get("content_type")
                .and_then(|v| v.as_str())
                .unwrap_or("application/pdf")
                .to_string();
            let b64 = row
                .get("content_base64")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            match base64::engine::general_purpose::STANDARD.decode(b64) {
                Ok(bytes) => (
                    StatusCode::OK,
                    [
                        (header::CONTENT_TYPE, ctype),
                        (header::CONTENT_DISPOSITION, "inline".to_string()),
                    ],
                    bytes,
                )
                    .into_response(),
                Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "File rusak di database.").into_response(),
            }
        }
        _ => (StatusCode::NOT_FOUND, "File tidak ditemukan di database.").into_response(),
    }
}

pub async fn serve_workspace_file(
    State(state): State<Arc<AppState>>,
    AxumPath(rel_path): AxumPath<String>,
) -> Response {
    let rel = std::path::Path::new(&rel_path);
    for comp in rel.components() {
        if matches!(
            comp,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return (StatusCode::FORBIDDEN, "Path tidak diizinkan.").into_response();
        }
    }
    if !(rel_path.starts_with("applications/") || rel_path.starts_with("master/")) {
        return (
            StatusCode::FORBIDDEN,
            "Hanya file di folder applications atau master yang dapat diakses.",
        )
            .into_response();
    }

    let full_path = state.store.root_dir.join(rel);
    match fs::read(&full_path) {
        Ok(bytes) => {
            let ext = full_path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();
            let content_type = match ext.as_str() {
                "pdf" => "application/pdf",
                "md" | "txt" => "text/plain; charset=utf-8",
                "html" => "text/html; charset=utf-8",
                "jpg" | "jpeg" => "image/jpeg",
                "png" => "image/png",
                _ => "application/octet-stream",
            };
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, content_type),
                    (header::CONTENT_DISPOSITION, "inline"),
                ],
                bytes,
            )
                .into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "File tidak ditemukan.").into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_poster_image_magic_bytes() {
        let mut fake_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0];
        fake_jpeg.extend_from_slice(&[0u8; 24]);
        let b64_jpg = base64::engine::general_purpose::STANDARD.encode(&fake_jpeg);
        let ok = parse_poster_image_data_url(&format!("data:image/jpeg;base64,{b64_jpg}"));
        assert!(ok.is_ok());
        assert_eq!(ok.unwrap().0, "image/jpeg");

        let mut fake_png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        fake_png.extend_from_slice(&[0u8; 24]);
        let b64_png = base64::engine::general_purpose::STANDARD.encode(&fake_png);
        assert!(parse_poster_image_data_url(&format!("data:image/png;base64,{b64_png}")).is_ok());

        let svg = base64::engine::general_purpose::STANDARD.encode(b"<svg><script>alert(1)</script></svg>");
        assert!(parse_poster_image_data_url(&format!("data:image/svg+xml;base64,{svg}")).is_err());
        assert!(parse_poster_image_data_url(&format!("data:image/png;base64,{svg}")).is_err());
    }

    #[test]
    fn merges_profile_patch_safely_without_clobbering_fields() {
        let mut profile = json!({
            "personal": { "full_name": "Test Candidate" },
            "certificates": [{ "title": "Data Cert" }],
            "summaries": { "ai_ml_engineer": "Old summary" },
            "experience": [{
                "id": "intern_ba",
                "company": "Example Corp",
                "role": "Intern",
                "tags": ["business_analyst"],
                "bullets": ["Existing bullet"]
            }],
            "projects": [],
            "skills": { "programming_data_and_ai_ml": ["Python"] }
        });

        let patch = ProfileUpgradePatch {
            add_skills: vec![crate::gemini::ProfileSkillAdd {
                category: "programming_data_and_ai_ml".to_string(),
                items: vec![
                    "Python".to_string(),
                    "LLM Knowledge Base (Gemini / NotebookLM)".to_string(),
                ],
            }],
            add_experience_bullets: vec![crate::gemini::ProfileExpBulletAdd {
                company_or_id: "intern_ba".to_string(),
                bullets: vec!["Updated user manual docs \u{2014} for Gemini NotebookLM.".to_string()],
                tags: vec!["llm".to_string()],
            }],
            add_projects: vec![],
            update_summaries: vec![crate::gemini::ProfileSummaryPatch {
                track: "ai_ml_engineer".to_string(),
                text: "Updated AI summary with LLM knowledge base.".to_string(),
            }],
        };

        let applied = merge_profile_patch(&mut profile, &patch);
        assert_eq!(applied.len(), 3);
        assert_eq!(profile["personal"]["full_name"], "Test Candidate");
        assert_eq!(profile["certificates"].as_array().unwrap().len(), 1);
        assert_eq!(profile["skills"]["programming_data_and_ai_ml"].as_array().unwrap().len(), 2);
        let bullets = profile["experience"][0]["bullets"].as_array().unwrap();
        assert_eq!(bullets.len(), 2);
        assert!(!bullets[1].as_str().unwrap().contains('\u{2014}'));
    }
}
