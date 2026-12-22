use crate::db::{now_iso, AppStore, Job};
use crate::fetcher::{
    fetch_free_multi_source, fetch_from_gemini_search, fetch_from_jsearch, fetch_from_remotive,
    fetch_from_serpapi,
};
use crate::gemini::{
    extract_jobs_from_text, generate_tailored_content, heuristic_score_job, list_available_models,
    sanitize_no_dashes, score_job,
};
use crate::renderer::{build_application_package_sync, list_application_files, slugify, AppFileEntry};
use axum::{
    extract::{Path as AxumPath, Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::Next,
    response::{Html, IntoResponse, Response},
    Json,
};
use base64::Engine;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::Component;
use std::process::Command;
use std::sync::Arc;

pub struct AppState {
    pub store: AppStore,
    pub http: Client,
    pub app_password: String,
    pub session_token: String,
}

type ApiError = (StatusCode, Json<Value>);

fn err_resp(status: StatusCode, msg: impl Into<String>) -> ApiError {
    (status, Json(json!({ "error": msg.into() })))
}

pub fn compute_session_token(password: &str) -> String {
    if password.is_empty() {
        return String::new();
    }
    let salt = std::env::var("APP_SESSION_SECRET")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .unwrap_or_else(|_| "job-hunter-default-salt".to_string());
    let combined = format!("jh-v1:{password}:{salt}");
    // Deterministic 128-bit FNV-1a double-pass hex token (survives serverless scale-to-zero)
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x84222325cbf29ce4;
    for (i, b) in combined.as_bytes().iter().enumerate() {
        h1 ^= *b as u64;
        h1 = h1.wrapping_mul(0x100000001b3);
        h2 ^= (*b as u64).wrapping_add(i as u64);
        h2 = h2.wrapping_mul(0x100000001b3);
    }
    format!("{h1:016x}{h2:016x}")
}

fn is_request_authenticated(state: &AppState, headers: &HeaderMap) -> bool {
    if state.app_password.is_empty() {
        return true;
    }
    if let Some(pw) = headers.get("x-app-password").and_then(|v| v.to_str().ok()) {
        if pw == state.app_password {
            return true;
        }
    }
    if let Some(cookie_hdr) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
        for part in cookie_hdr.split(';') {
            let trimmed = part.trim();
            if let Some(val) = trimmed.strip_prefix("jh_session=") {
                if val == state.session_token {
                    return true;
                }
            }
        }
    }
    false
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
    let auth_required = !state.app_password.is_empty();
    let authenticated = is_request_authenticated(&state, &headers);
    Json(json!({
        "auth_required": auth_required,
        "authenticated": authenticated,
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
    Json(req): Json<LoginReq>,
) -> Response {
    if !state.app_password.is_empty() && req.password != state.app_password {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "Password salah." })),
        )
            .into_response();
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

pub async fn auth_logout() -> Response {
    (
        StatusCode::OK,
        [(
            header::SET_COOKIE,
            "jh_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0".to_string(),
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
