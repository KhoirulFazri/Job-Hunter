mod db;
mod fetcher;
mod gemini;
mod handlers;
mod renderer;

use axum::{
    routing::{get, patch, post},
    Router,
};
use db::{load_dotenv, AppStore};
use handlers::AppState;
use reqwest::Client;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tower_http::cors::CorsLayer;

#[tokio::main]
async fn main() {
    let root_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_dotenv(&root_dir);

    let store = AppStore::load_or_init(root_dir).expect("Gagal inisialisasi store Job Hunter");
    let http = Client::builder()
        .timeout(Duration::from_secs(90))
        .build()
        .expect("Gagal membuat HTTP client");

    let state = Arc::new(AppState { store, http });

    let app = Router::new()
        .route("/", get(handlers::serve_index))
        .route("/api/health", get(handlers::health))
        .route("/api/profile", get(handlers::get_profile))
        .route("/api/jobs", get(handlers::list_jobs).post(handlers::create_job))
        .route("/api/jobs/bulk-extract", post(handlers::bulk_extract_jobs))
        .route(
            "/api/jobs/:id",
            patch(handlers::update_job).delete(handlers::delete_job),
        )
        .route("/api/jobs/:id/score", post(handlers::rescore_job))
        .route("/api/jobs/:id/generate", post(handlers::generate_package))
        .route("/api/jobs/:id/open-folder", post(handlers::open_job_folder))
        .route("/api/fetch", post(handlers::fetch_jobs))
        .route(
            "/api/settings",
            get(handlers::get_settings).post(handlers::update_settings),
        )
        .route("/api/files/*filepath", get(handlers::serve_workspace_file))
        .layer(CorsLayer::permissive())
        .with_state(state);

    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8080);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));

    println!("====================================================");
    println!("  Job Hunter Dashboard (Rust + Gemini)");
    println!("  Buka di browser: http://{addr}");
    println!("====================================================");

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("Gagal bind port server");
    axum::serve(listener, app).await.expect("Server error");
}
