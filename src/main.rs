mod db;
mod fetcher;
mod gemini;
mod handlers;
mod neon;
mod renderer;
mod url_extract;

use axum::{
    extract::DefaultBodyLimit,
    middleware,
    routing::{get, patch, post},
    Router,
};
use db::{load_dotenv, AppStore};
use handlers::{
    auth_middleware, compute_session_token, security_headers_middleware, AppState,
};
use reqwest::Client;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[tokio::main]
async fn main() {
    let root_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_dotenv(&root_dir);

    let http = Client::builder()
        .timeout(Duration::from_secs(90))
        .build()
        .expect("Gagal membuat HTTP client");

    let store = AppStore::init(root_dir, http.clone())
        .await
        .expect("Gagal inisialisasi store Job Hunter");

    let app_password = std::env::var("APP_PASSWORD").unwrap_or_default().trim().to_string();
    let session_token = compute_session_token(&app_password);
    let cloud_mode = store.cloud_mode;

    let state = Arc::new(AppState {
        store,
        http,
        app_password: app_password.clone(),
        session_token,
        login_limiter: Mutex::new(HashMap::new()),
    });

    let app = Router::new()
        .route("/", get(handlers::serve_index))
        .route("/api/health", get(handlers::health))
        .route("/api/auth/status", get(handlers::auth_status))
        .route("/api/auth/login", post(handlers::auth_login))
        .route("/api/auth/logout", post(handlers::auth_logout))
        .route(
            "/api/profile",
            get(handlers::get_profile).post(handlers::save_profile),
        )
        .route("/api/profile/chat", post(handlers::profile_chat))
        .route("/api/profile/apply-patch", post(handlers::apply_profile_patch))
        .route(
            "/api/profile/photo",
            get(handlers::get_photo).post(handlers::upload_photo),
        )
        .route("/api/import-bundle", post(handlers::import_bundle))
        .route("/api/jobs", get(handlers::list_jobs).post(handlers::create_job))
        .route("/api/jobs/parse-url", post(handlers::parse_job_url))
        .route("/api/jobs/from-url", post(handlers::create_job_from_url))
        .route("/api/jobs/bulk-extract", post(handlers::bulk_extract_jobs))
        .route(
            "/api/jobs/:id",
            patch(handlers::update_job).delete(handlers::delete_job),
        )
        .route("/api/jobs/:id/score", post(handlers::rescore_job))
        .route("/api/jobs/:id/generate", post(handlers::generate_package))
        .route("/api/jobs/:id/open-folder", post(handlers::open_job_folder))
        .route("/api/fetch", post(handlers::fetch_jobs))
        .route("/api/gemini-models", get(handlers::get_gemini_models))
        .route(
            "/api/settings",
            get(handlers::get_settings).post(handlers::update_settings),
        )
        .route("/api/files/db/:file_id", get(handlers::serve_db_file))
        .route("/api/files/*filepath", get(handlers::serve_workspace_file))
        .layer(DefaultBodyLimit::max(4 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(state.clone(), auth_middleware))
        .layer(middleware::from_fn(security_headers_middleware))
        .with_state(state);

    let default_port = if cloud_mode { 80 } else { 8080 };
    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default_port);

    let bind_ip = if cloud_mode {
        [0, 0, 0, 0]
    } else {
        [127, 0, 0, 1]
    };
    let addr = SocketAddr::from((bind_ip, port));

    println!("====================================================");
    println!("  Job Hunter Dashboard v0.2 (Rust + Neon + Gemini)");
    println!("  Auth: {}", if app_password.is_empty() { "Nonaktif (Lokal)" } else { "Aktif (Password)" });
    println!("  Listening: http://{addr}");
    println!("====================================================");

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("Gagal bind port server");
    axum::serve(listener, app).await.expect("Server error");
}
