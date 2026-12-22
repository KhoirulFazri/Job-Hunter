use crate::db::{now_iso, AppStore, Job};
use crate::fetcher::{fetch_from_jsearch, fetch_from_serpapi};
use crate::gemini::{
    extract_jobs_from_text, generate_tailored_content, sanitize_no_dashes, score_job,
};
use crate::renderer::{build_application_package_sync, list_application_files, slugify, AppFileEntry};
use axum::{
    extract::{Path as AxumPath, State},
    http::{header, StatusCode},
    response::{Html, IntoResponse, Response},
    Json,
};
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
}

type ApiError = (StatusCode, Json<Value>);

fn err_resp(status: StatusCode, msg: impl Into<String>) -> ApiError {
    (status, Json(json!({ "error": msg.into() })))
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

pub async fn health() -> Json<Value> {
    Json(json!({ "ok": true, "engine": "rust-axum" }))
}

pub async fn get_profile(State(state): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let profile = state
        .store
        .load_master_profile()
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(profile))
}

#[derive(Serialize)]
pub struct JobWithFiles {
    #[serde(flatten)]
    pub job: Job,
    pub files: Vec<AppFileEntry>,
}

pub async fn list_jobs(State(state): State<Arc<AppState>>) -> Json<Value> {
    let guard = state.store.state.read().await;
    let mut items: Vec<JobWithFiles> = guard
        .jobs
        .iter()
        .map(|j| JobWithFiles {
            job: j.clone(),
            files: list_application_files(&state.store.root_dir, &j.folder_slug),
        })
        .collect();
    items.sort_by(|a, b| {
        b.job
            .match_score
            .unwrap_or(-1)
            .cmp(&a.job.match_score.unwrap_or(-1))
            .then(b.job.id.cmp(&a.job.id))
    });
    let has_gemini = !guard.settings.gemini_api_key.trim().is_empty();
    Json(json!({
        "jobs": items,
        "has_gemini_key": has_gemini
    }))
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
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let (api_key, model) = {
        let guard = state.store.state.read().await;
        (
            guard.settings.gemini_api_key.clone(),
            guard.settings.gemini_model.clone(),
        )
    };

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
        status: "new".to_string(),
        match_score: None,
        category: "Lainnya".to_string(),
        verdict: "Belum Dinilai".to_string(),
        recommended_language: "id".to_string(),
        strengths: Vec::new(),
        gaps: Vec::new(),
        interview_tips: Vec::new(),
        folder_slug: slugify(&format!("{}-{}", req.company.trim(), req.title.trim())),
        short_pitch: String::new(),
        notes: String::new(),
        created_at: ts.clone(),
        updated_at: ts,
    };

    if let Ok(scored) = score_job(&state.http, &api_key, &model, &profile, &job).await {
        job.match_score = Some(scored.match_score);
        job.category = scored.category;
        job.verdict = scored.verdict;
        job.recommended_language = scored.recommended_language;
        job.strengths = scored.strengths;
        job.gaps = scored.gaps;
        job.interview_tips = scored.interview_tips;
    }

    {
        let mut guard = state.store.state.write().await;
        job.id = guard.next_id;
        guard.next_id += 1;
        guard.jobs.push(job.clone());
    }
    state
        .store
        .save()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(Json(json!({ "job": job })))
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
    let updated = {
        let mut guard = state.store.state.write().await;
        let job = guard
            .jobs
            .iter_mut()
            .find(|j| j.id == id)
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
        job.clone()
    };

    state
        .store
        .save()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(Json(json!({ "job": updated })))
}

pub async fn delete_job(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<u64>,
) -> Result<Json<Value>, ApiError> {
    {
        let mut guard = state.store.state.write().await;
        let before = guard.jobs.len();
        guard.jobs.retain(|j| j.id != id);
        if guard.jobs.len() == before {
            return Err(err_resp(StatusCode::NOT_FOUND, "Lowongan tidak ditemukan."));
        }
    }
    state
        .store
        .save()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(Json(json!({ "deleted": id })))
}

pub async fn rescore_job(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<u64>,
) -> Result<Json<Value>, ApiError> {
    let profile = state
        .store
        .load_master_profile()
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let (job_snapshot, api_key, model) = {
        let guard = state.store.state.read().await;
        let j = guard
            .jobs
            .iter()
            .find(|x| x.id == id)
            .cloned()
            .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "Lowongan tidak ditemukan."))?;
        (
            j,
            guard.settings.gemini_api_key.clone(),
            guard.settings.gemini_model.clone(),
        )
    };

    let scored = score_job(&state.http, &api_key, &model, &profile, &job_snapshot)
        .await
        .map_err(|e| err_resp(StatusCode::BAD_GATEWAY, e))?;

    let updated = {
        let mut guard = state.store.state.write().await;
        let j = guard
            .jobs
            .iter_mut()
            .find(|x| x.id == id)
            .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "Lowongan tidak ditemukan."))?;
        j.match_score = Some(scored.match_score);
        j.category = scored.category;
        j.verdict = scored.verdict;
        j.recommended_language = scored.recommended_language;
        j.strengths = scored.strengths;
        j.gaps = scored.gaps;
        j.interview_tips = scored.interview_tips;
        j.updated_at = now_iso();
        j.clone()
    };

    state
        .store
        .save()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(Json(json!({ "job": updated })))
}

#[derive(Deserialize)]
pub struct GenerateReq {
    #[serde(default = "default_lang")]
    pub language: String, // "id" | "en" | "both"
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
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let (job_snapshot, api_key, model) = {
        let guard = state.store.state.read().await;
        let j = guard
            .jobs
            .iter()
            .find(|x| x.id == id)
            .cloned()
            .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "Lowongan tidak ditemukan."))?;
        (
            j,
            guard.settings.gemini_api_key.clone(),
            guard.settings.gemini_model.clone(),
        )
    };

    if api_key.trim().is_empty() {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "GEMINI_API_KEY belum diisi. Buka menu Pengaturan dan masukkan API key dari Google AI Studio.",
        ));
    }

    let langs: Vec<&str> = match req.language.as_str() {
        "en" => vec!["en"],
        "both" => vec!["id", "en"],
        _ => vec!["id"],
    };

    let mut last_slug = job_snapshot.folder_slug.clone();
    let mut last_pitch = job_snapshot.short_pitch.clone();

    for lang in langs {
        let content =
            generate_tailored_content(&state.http, &api_key, &model, &profile, &job_snapshot, lang)
                .await
                .map_err(|e| err_resp(StatusCode::BAD_GATEWAY, e))?;

        let root_clone = state.store.root_dir.clone();
        let profile_clone = profile.clone();
        let job_clone = job_snapshot.clone();
        let lang_owned = lang.to_string();

        let (slug, pitch) = tokio::task::spawn_blocking(move || {
            build_application_package_sync(
                &root_clone,
                &profile_clone,
                &job_clone,
                &content,
                &lang_owned,
            )
        })
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("Task error: {e}")))?
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

        last_slug = slug;
        if lang == "id" || last_pitch.is_empty() {
            last_pitch = pitch;
        }
    }

    let updated = {
        let mut guard = state.store.state.write().await;
        let j = guard
            .jobs
            .iter_mut()
            .find(|x| x.id == id)
            .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "Lowongan tidak ditemukan."))?;
        j.folder_slug = last_slug.clone();
        j.short_pitch = last_pitch;
        if j.status == "new" {
            j.status = "acc".to_string();
        }
        j.updated_at = now_iso();
        j.clone()
    };

    state
        .store
        .save()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let files = list_application_files(&state.store.root_dir, &last_slug);
    Ok(Json(json!({ "job": updated, "files": files })))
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

    let profile = state
        .store
        .load_master_profile()
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let (api_key, model) = {
        let guard = state.store.state.read().await;
        (
            guard.settings.gemini_api_key.clone(),
            guard.settings.gemini_model.clone(),
        )
    };

    let src = if req.default_source.trim().is_empty() {
        "Job Alert"
    } else {
        req.default_source.trim()
    };

    let extracted = extract_jobs_from_text(&state.http, &api_key, &model, &req.raw_text, src)
        .await
        .map_err(|e| err_resp(StatusCode::BAD_GATEWAY, e))?;

    let added = insert_and_score_many(&state, &profile, &api_key, &model, extracted).await?;
    Ok(Json(json!({ "added_count": added.len(), "jobs": added })))
}

#[derive(Deserialize)]
pub struct FetchReq {
    pub provider: String, // "serpapi" | "jsearch"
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
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let (settings_clone, api_key, model) = {
        let guard = state.store.state.read().await;
        (
            guard.settings.clone(),
            guard.settings.gemini_api_key.clone(),
            guard.settings.gemini_model.clone(),
        )
    };

    let queries = req
        .queries
        .filter(|q| !q.is_empty())
        .unwrap_or(settings_clone.target_roles);
    let loc = req
        .location
        .filter(|l| !l.trim().is_empty())
        .unwrap_or_else(|| "Indonesia".to_string());
    let limit = req.limit_per_query.unwrap_or(4).min(10);

    let fetched = match req.provider.as_str() {
        "serpapi" => {
            fetch_from_serpapi(&state.http, &settings_clone.serpapi_key, &queries, &loc, limit)
                .await
                .map_err(|e| err_resp(StatusCode::BAD_REQUEST, e))?
        }
        "jsearch" => {
            fetch_from_jsearch(&state.http, &settings_clone.jsearch_api_key, &queries, limit)
                .await
                .map_err(|e| err_resp(StatusCode::BAD_REQUEST, e))?
        }
        _ => {
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                "Provider tidak dikenal. Gunakan serpapi atau jsearch.",
            ))
        }
    };

    let added = insert_and_score_many(&state, &profile, &api_key, &model, fetched).await?;
    Ok(Json(json!({ "added_count": added.len(), "jobs": added })))
}

async fn insert_and_score_many(
    state: &Arc<AppState>,
    profile: &Value,
    api_key: &str,
    model: &str,
    items: Vec<crate::gemini::ExtractedJob>,
) -> Result<Vec<Job>, ApiError> {
    let mut added = Vec::new();
    for item in items {
        let is_dup = {
            let guard = state.store.state.read().await;
            AppStore::is_duplicate(&guard.jobs, &item.title, &item.company, &item.url)
        };
        if is_dup {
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
        if let Ok(scored) = score_job(&state.http, api_key, model, profile, &job).await {
            job.match_score = Some(scored.match_score);
            job.category = scored.category;
            job.verdict = scored.verdict;
            job.recommended_language = scored.recommended_language;
            job.strengths = scored.strengths;
            job.gaps = scored.gaps;
            job.interview_tips = scored.interview_tips;
        }
        {
            let mut guard = state.store.state.write().await;
            job.id = guard.next_id;
            guard.next_id += 1;
            guard.jobs.push(job.clone());
        }
        added.push(job);
    }

    state
        .store
        .save()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(added)
}

pub async fn open_job_folder(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<u64>,
) -> Result<Json<Value>, ApiError> {
    let slug = {
        let guard = state.store.state.read().await;
        guard
            .jobs
            .iter()
            .find(|j| j.id == id)
            .map(|j| j.folder_slug.clone())
            .ok_or_else(|| err_resp(StatusCode::NOT_FOUND, "Lowongan tidak ditemukan."))?
    };
    let folder = state.store.root_dir.join("applications").join(&slug);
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

pub async fn get_settings(State(state): State<Arc<AppState>>) -> Json<Value> {
    let guard = state.store.state.read().await;
    let s = &guard.settings;
    Json(json!({
        "has_gemini_key": !s.gemini_api_key.trim().is_empty(),
        "gemini_key_masked": mask_key(&s.gemini_api_key),
        "gemini_model": s.gemini_model,
        "has_serpapi_key": !s.serpapi_key.trim().is_empty(),
        "serpapi_key_masked": mask_key(&s.serpapi_key),
        "has_jsearch_key": !s.jsearch_api_key.trim().is_empty(),
        "jsearch_key_masked": mask_key(&s.jsearch_api_key),
        "target_roles": s.target_roles,
        "preferred_locations": s.preferred_locations
    }))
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
    {
        let mut guard = state.store.state.write().await;
        if let Some(k) = req.gemini_api_key {
            if !k.trim().is_empty() {
                guard.settings.gemini_api_key = k.trim().to_string();
            }
        }
        if let Some(m) = req.gemini_model {
            if !m.trim().is_empty() {
                guard.settings.gemini_model = m.trim().to_string();
            }
        }
        if let Some(k) = req.serpapi_key {
            if !k.trim().is_empty() {
                guard.settings.serpapi_key = k.trim().to_string();
            }
        }
        if let Some(k) = req.jsearch_api_key {
            if !k.trim().is_empty() {
                guard.settings.jsearch_api_key = k.trim().to_string();
            }
        }
        if let Some(roles) = req.target_roles {
            guard.settings.target_roles = roles;
        }
        if let Some(loc) = req.preferred_locations {
            guard.settings.preferred_locations = sanitize_no_dashes(&loc);
        }
    }
    state
        .store
        .save()
        .await
        .map_err(|e| err_resp(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(get_settings(State(state)).await)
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
        return (StatusCode::FORBIDDEN, "Hanya file di folder applications atau master yang dapat diakses.").into_response();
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
