use chrono::Local;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::RwLock;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub id: u64,
    pub title: String,
    pub company: String,
    pub location: String,
    pub source: String,
    pub url: String,
    pub description: String,
    pub status: String, // new | acc | submitted | interview | offer | rejected | skipped
    pub match_score: Option<i32>,
    pub category: String,
    pub verdict: String,
    pub recommended_language: String,
    pub strengths: Vec<String>,
    pub gaps: Vec<String>,
    pub interview_tips: Vec<String>,
    pub folder_slug: String,
    pub short_pitch: String,
    pub notes: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub gemini_api_key: String,
    pub gemini_model: String,
    pub serpapi_key: String,
    pub jsearch_api_key: String,
    pub target_roles: Vec<String>,
    pub preferred_locations: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            gemini_api_key: std::env::var("GEMINI_API_KEY").unwrap_or_default(),
            gemini_model: std::env::var("GEMINI_MODEL")
                .unwrap_or_else(|_| "gemini-2.5-flash".to_string()),
            serpapi_key: std::env::var("SERPAPI_KEY").unwrap_or_default(),
            jsearch_api_key: std::env::var("JSEARCH_API_KEY").unwrap_or_default(),
            target_roles: vec![
                "Data Analyst".to_string(),
                "Digital Analytics".to_string(),
                "IT Business Analyst".to_string(),
                "Data Scientist".to_string(),
                "IT Management Trainee".to_string(),
            ],
            preferred_locations: "Jabodetabek, Indonesia, Remote".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoreData {
    pub next_id: u64,
    pub settings: Settings,
    pub jobs: Vec<Job>,
}

pub struct AppStore {
    pub root_dir: PathBuf,
    pub data_path: PathBuf,
    pub state: Arc<RwLock<StoreData>>,
}

pub fn now_iso() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

pub fn load_dotenv(root_dir: &Path) {
    let env_path = root_dir.join(".env");
    if let Ok(content) = fs::read_to_string(env_path) {
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                let key = k.trim();
                let val = v.trim().trim_matches('"').trim_matches('\'');
                if !key.is_empty() && std::env::var(key).is_err() {
                    std::env::set_var(key, val);
                }
            }
        }
    }
}

impl AppStore {
    pub fn load_or_init(root_dir: PathBuf) -> Result<Self, String> {
        let data_dir = root_dir.join("data");
        fs::create_dir_all(&data_dir).map_err(|e| format!("Gagal membuat folder data: {e}"))?;
        let data_path = data_dir.join("store.json");

        let mut store_data = if data_path.exists() {
            let raw = fs::read_to_string(&data_path)
                .map_err(|e| format!("Gagal membaca store.json: {e}"))?;
            serde_json::from_str::<StoreData>(&raw)
                .map_err(|e| format!("Gagal parse store.json: {e}"))?
        } else {
            Self::default_seeded_data()
        };

        // Fallback to environment variables if saved keys are empty
        if store_data.settings.gemini_api_key.is_empty() {
            if let Ok(v) = std::env::var("GEMINI_API_KEY") {
                store_data.settings.gemini_api_key = v;
            }
        }
        if store_data.settings.serpapi_key.is_empty() {
            if let Ok(v) = std::env::var("SERPAPI_KEY") {
                store_data.settings.serpapi_key = v;
            }
        }
        if store_data.settings.jsearch_api_key.is_empty() {
            if let Ok(v) = std::env::var("JSEARCH_API_KEY") {
                store_data.settings.jsearch_api_key = v;
            }
        }

        let store = Self {
            root_dir,
            data_path,
            state: Arc::new(RwLock::new(store_data.clone())),
        };
        store.write_data(&store_data)?;
        Ok(store)
    }

    fn default_seeded_data() -> StoreData {
        StoreData {
            next_id: 1,
            settings: Settings::default(),
            jobs: Vec::new(),
        }
    }

    pub async fn save(&self) -> Result<(), String> {
        let guard = self.state.read().await;
        self.write_data(&guard)
    }

    fn write_data(&self, data: &StoreData) -> Result<(), String> {
        let serialized = serde_json::to_string_pretty(data)
            .map_err(|e| format!("Gagal serialize store.json: {e}"))?;
        let tmp_path = self.data_path.with_extension("json.tmp");
        fs::write(&tmp_path, serialized)
            .map_err(|e| format!("Gagal menulis file sementara: {e}"))?;
        fs::rename(&tmp_path, &self.data_path)
            .map_err(|e| format!("Gagal menyimpan store.json: {e}"))?;
        Ok(())
    }

    pub fn load_master_profile(&self) -> Result<serde_json::Value, String> {
        let path = self.root_dir.join("master").join("master_profile.json");
        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("Gagal membaca master_profile.json: {e}"))?;
        serde_json::from_str(&raw).map_err(|e| format!("master_profile.json tidak valid: {e}"))
    }

    pub fn is_duplicate(jobs: &[Job], title: &str, company: &str, url: &str) -> bool {
        let t_norm = title.trim().to_lowercase();
        let c_norm = company.trim().to_lowercase();
        let u_norm = url.trim().to_lowercase();
        jobs.iter().any(|j| {
            (!u_norm.is_empty() && j.url.trim().to_lowercase() == u_norm)
                || (j.title.trim().to_lowercase() == t_norm
                    && j.company.trim().to_lowercase() == c_norm)
        })
    }
}
