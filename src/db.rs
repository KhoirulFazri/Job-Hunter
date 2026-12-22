use crate::neon::NeonClient;
use crate::renderer::AppFileEntry;
use base64::Engine;
use chrono::Local;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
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
    pub status: String,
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
                .unwrap_or_else(|_| "gemini-4-hydrogen".to_string()),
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
    pub neon: Option<NeonClient>,
    pub local_state: Arc<RwLock<StoreData>>,
    pub cloud_mode: bool,
}

pub fn now_iso() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

pub fn load_dotenv(root_dir: &Path) {
    for fname in [".env.local", ".env"] {
        let env_path = root_dir.join(fname);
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
}

fn apply_env_fallbacks(s: &mut Settings) {
    if s.gemini_model.starts_with("gemini-2.5-") || s.gemini_model.trim().is_empty() {
        s.gemini_model = "gemini-4-hydrogen".to_string();
    }
    if s.gemini_api_key.trim().is_empty() {
        if let Ok(v) = std::env::var("GEMINI_API_KEY") {
            s.gemini_api_key = v;
        }
    }
    if s.serpapi_key.trim().is_empty() {
        if let Ok(v) = std::env::var("SERPAPI_KEY") {
            s.serpapi_key = v;
        }
    }
    if s.jsearch_api_key.trim().is_empty() {
        if let Ok(v) = std::env::var("JSEARCH_API_KEY") {
            s.jsearch_api_key = v;
        }
    }
}

impl AppStore {
    pub async fn init(root_dir: PathBuf, http: Client) -> Result<Self, String> {
        let cloud_mode = std::env::var("VERCEL").is_ok()
            || std::env::var("CLOUD_MODE").map(|v| v == "1").unwrap_or(false);

        let db_url = std::env::var("DATABASE_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("POSTGRES_URL")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });

        let neon = if let Some(url) = db_url {
            let client = NeonClient::from_conn_str(http, &url)?;
            client.init_schema().await?;
            println!("  Storage: Neon Postgres (HTTP Serverless)");
            Some(client)
        } else {
            println!("  Storage: Local JSON (data/store.json)");
            None
        };

        let data_path = root_dir.join("data").join("store.json");
        let mut local_data = if neon.is_none() {
            let data_dir = root_dir.join("data");
            let _ = fs::create_dir_all(&data_dir);
            if data_path.exists() {
                let raw = fs::read_to_string(&data_path)
                    .map_err(|e| format!("Gagal membaca store.json: {e}"))?;
                serde_json::from_str::<StoreData>(&raw)
                    .map_err(|e| format!("Gagal parse store.json: {e}"))?
            } else {
                StoreData {
                    next_id: 1,
                    settings: Settings::default(),
                    jobs: Vec::new(),
                }
            }
        } else {
            StoreData {
                next_id: 1,
                settings: Settings::default(),
                jobs: Vec::new(),
            }
        };

        apply_env_fallbacks(&mut local_data.settings);

        let store = Self {
            root_dir,
            data_path,
            neon,
            local_state: Arc::new(RwLock::new(local_data.clone())),
            cloud_mode,
        };

        if store.neon.is_none() {
            store.write_local(&local_data)?;
        }
        Ok(store)
    }

    pub fn is_neon(&self) -> bool {
        self.neon.is_some()
    }

    fn write_local(&self, data: &StoreData) -> Result<(), String> {
        let serialized = serde_json::to_string_pretty(data)
            .map_err(|e| format!("Gagal serialize store.json: {e}"))?;
        let tmp_path = self.data_path.with_extension("json.tmp");
        fs::write(&tmp_path, serialized)
            .map_err(|e| format!("Gagal menulis file sementara: {e}"))?;
        fs::rename(&tmp_path, &self.data_path)
            .map_err(|e| format!("Gagal menyimpan store.json: {e}"))?;
        Ok(())
    }

    pub async fn get_settings(&self) -> Result<Settings, String> {
        if let Some(neon) = &self.neon {
            let mut s = match neon.get_kv("settings").await? {
                Some(raw) => serde_json::from_str::<Settings>(&raw).unwrap_or_default(),
                None => Settings::default(),
            };
            apply_env_fallbacks(&mut s);
            return Ok(s);
        }
        let guard = self.local_state.read().await;
        Ok(guard.settings.clone())
    }

    pub async fn save_settings(&self, s: &Settings) -> Result<(), String> {
        if let Some(neon) = &self.neon {
            let raw = serde_json::to_string(s)
                .map_err(|e| format!("Gagal serialize settings: {e}"))?;
            neon.set_kv("settings", &raw).await?;
            return Ok(());
        }
        let mut guard = self.local_state.write().await;
        guard.settings = s.clone();
        self.write_local(&guard)
    }

    pub async fn list_jobs(&self) -> Result<Vec<Job>, String> {
        if let Some(neon) = &self.neon {
            let rows = neon.list_jobs_raw().await?;
            let mut jobs = Vec::new();
            for (id, mut val) in rows {
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("id".to_string(), Value::from(id));
                }
                if let Ok(job) = serde_json::from_value::<Job>(val) {
                    jobs.push(job);
                }
            }
            return Ok(jobs);
        }
        let guard = self.local_state.read().await;
        Ok(guard.jobs.clone())
    }

    pub async fn get_job(&self, id: u64) -> Result<Option<Job>, String> {
        let jobs = self.list_jobs().await?;
        Ok(jobs.into_iter().find(|j| j.id == id))
    }

    pub async fn insert_job(&self, mut job: Job) -> Result<Job, String> {
        if let Some(neon) = &self.neon {
            let val = serde_json::to_value(&job)
                .map_err(|e| format!("Gagal serialize job: {e}"))?;
            let id = neon.insert_job_raw(&val).await?;
            job.id = id;
            let val_with_id = serde_json::to_value(&job)
                .map_err(|e| format!("Gagal serialize job: {e}"))?;
            let _ = neon.update_job_raw(id, &val_with_id).await;
            return Ok(job);
        }
        let mut guard = self.local_state.write().await;
        job.id = guard.next_id;
        guard.next_id += 1;
        guard.jobs.push(job.clone());
        self.write_local(&guard)?;
        Ok(job)
    }

    pub async fn update_job(&self, job: &Job) -> Result<bool, String> {
        if let Some(neon) = &self.neon {
            let val = serde_json::to_value(job)
                .map_err(|e| format!("Gagal serialize job: {e}"))?;
            return neon.update_job_raw(job.id, &val).await;
        }
        let mut guard = self.local_state.write().await;
        if let Some(existing) = guard.jobs.iter_mut().find(|j| j.id == job.id) {
            *existing = job.clone();
            self.write_local(&guard)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub async fn delete_job(&self, id: u64) -> Result<bool, String> {
        if let Some(neon) = &self.neon {
            return neon.delete_job_raw(id).await;
        }
        let mut guard = self.local_state.write().await;
        let before = guard.jobs.len();
        guard.jobs.retain(|j| j.id != id);
        if guard.jobs.len() == before {
            return Ok(false);
        }
        self.write_local(&guard)?;
        Ok(true)
    }

    pub async fn load_master_profile(&self) -> Result<Value, String> {
        if let Some(neon) = &self.neon {
            if let Some(raw) = neon.get_kv("master_profile").await? {
                if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
                    return Ok(parsed);
                }
            }
        }
        let local_path = self.root_dir.join("master").join("master_profile.json");
        if local_path.exists() {
            let raw = fs::read_to_string(&local_path)
                .map_err(|e| format!("Gagal membaca master_profile.json: {e}"))?;
            return serde_json::from_str(&raw)
                .map_err(|e| format!("master_profile.json tidak valid: {e}"));
        }
        let example_path = self
            .root_dir
            .join("master")
            .join("master_profile.example.json");
        if example_path.exists() {
            let raw = fs::read_to_string(&example_path)
                .map_err(|e| format!("Gagal membaca master_profile.example.json: {e}"))?;
            return serde_json::from_str(&raw)
                .map_err(|e| format!("master_profile.example.json tidak valid: {e}"));
        }
        Err("Master profile belum diatur. Upload master_profile.json lewat menu Profil & Foto.".to_string())
    }

    pub async fn save_master_profile(&self, profile: &Value) -> Result<(), String> {
        let pretty = serde_json::to_string_pretty(profile)
            .map_err(|e| format!("Gagal serialize master profile: {e}"))?;
        if let Some(neon) = &self.neon {
            return neon.set_kv("master_profile", &pretty).await;
        }
        let master_dir = self.root_dir.join("master");
        let _ = fs::create_dir_all(&master_dir);
        fs::write(master_dir.join("master_profile.json"), pretty)
            .map_err(|e| format!("Gagal menyimpan master_profile.json: {e}"))
    }

    pub async fn load_photo_bytes(&self) -> Option<Vec<u8>> {
        if let Some(neon) = &self.neon {
            if let Ok(Some(b64)) = neon.get_kv("photo_base64").await {
                let clean = b64.split(',').last().unwrap_or(&b64).trim();
                if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(clean) {
                    return Some(bytes);
                }
            }
        }
        let local_photo = self.root_dir.join("master").join("photo.jpg");
        fs::read(local_photo).ok()
    }

    pub async fn save_photo_base64(&self, data_url_or_b64: &str) -> Result<(), String> {
        let clean = data_url_or_b64
            .split(',')
            .last()
            .unwrap_or(data_url_or_b64)
            .trim();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(clean)
            .map_err(|e| format!("Format base64 foto tidak valid: {e}"))?;
        if bytes.len() > 3 * 1024 * 1024 {
            return Err("Ukuran foto terlalu besar (maksimal 3 MB).".to_string());
        }
        if let Some(neon) = &self.neon {
            return neon.set_kv("photo_base64", clean).await;
        }
        let master_dir = self.root_dir.join("master");
        let _ = fs::create_dir_all(&master_dir);
        fs::write(master_dir.join("photo.jpg"), bytes)
            .map_err(|e| format!("Gagal menyimpan photo.jpg: {e}"))
    }

    pub async fn list_all_db_files_by_job(&self) -> HashMap<u64, Vec<AppFileEntry>> {
        let mut map: HashMap<u64, Vec<AppFileEntry>> = HashMap::new();
        let Some(neon) = &self.neon else {
            return map;
        };
        if let Ok(rows) = neon.list_all_file_metas().await {
            for r in rows {
                let id = r
                    .get("id")
                    .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse::<u64>().ok()))
                    .unwrap_or(0);
                let job_id = r
                    .get("job_id")
                    .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse::<u64>().ok()))
                    .unwrap_or(0);
                let name = r.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let category = r.get("category").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let ext = r.get("ext").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let size_bytes = r
                    .get("size_bytes")
                    .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse::<u64>().ok()))
                    .unwrap_or(0);
                if id > 0 && job_id > 0 {
                    map.entry(job_id).or_default().push(AppFileEntry {
                        name,
                        category,
                        rel_url: format!("/api/files/db/{id}"),
                        ext,
                        size_bytes,
                    });
                }
            }
        }
        map
    }

    pub async fn list_job_db_files(&self, job_id: u64) -> Vec<AppFileEntry> {
        let Some(neon) = &self.neon else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if let Ok(rows) = neon.list_job_file_metas(job_id).await {
            for r in rows {
                let id = r
                    .get("id")
                    .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse::<u64>().ok()))
                    .unwrap_or(0);
                let name = r.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let category = r.get("category").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let ext = r.get("ext").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let size_bytes = r
                    .get("size_bytes")
                    .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse::<u64>().ok()))
                    .unwrap_or(0);
                if id > 0 {
                    out.push(AppFileEntry {
                        name,
                        category,
                        rel_url: format!("/api/files/db/{id}"),
                        ext,
                        size_bytes,
                    });
                }
            }
        }
        out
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
