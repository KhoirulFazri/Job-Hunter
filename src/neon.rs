use reqwest::Client;
use serde_json::{json, Value};

#[derive(Clone)]
pub struct NeonClient {
    pub http: Client,
    pub conn_str: String,
    pub endpoint_url: String,
}

impl NeonClient {
    pub fn from_conn_str(http: Client, conn_str: &str) -> Result<Self, String> {
        let trimmed = conn_str.trim();
        let after_at = trimmed
            .split('@')
            .nth(1)
            .ok_or_else(|| "Format DATABASE_URL tidak valid (tidak ditemukan '@').".to_string())?;
        let host_port = after_at
            .split('/')
            .next()
            .ok_or_else(|| "Format DATABASE_URL tidak valid (host tidak ditemukan).".to_string())?;
        let host = host_port.split(':').next().unwrap_or(host_port).trim();
        if host.is_empty() {
            return Err("Host Neon Postgres kosong di DATABASE_URL.".to_string());
        }
        let endpoint_url = format!("https://{host}/sql");
        Ok(Self {
            http,
            conn_str: trimmed.to_string(),
            endpoint_url,
        })
    }

    pub async fn query(&self, sql: &str, params: Vec<Value>) -> Result<Vec<Value>, String> {
        let payload = json!({
            "query": sql,
            "params": params
        });
        let resp = self
            .http
            .post(&self.endpoint_url)
            .header("Neon-Connection-String", &self.conn_str)
            .header("Content-Type", "application/json")
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("Gagal menghubungi Neon Postgres HTTP API: {e}"))?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("Gagal membaca respons Neon Postgres: {e}"))?;

        if !status.is_success() {
            return Err(format!(
                "Neon Postgres error ({status}): {}",
                text.chars().take(300).collect::<String>()
            ));
        }

        let parsed: Value = serde_json::from_str(&text)
            .map_err(|e| format!("Respons Neon bukan JSON valid: {e}"))?;
        let rows = parsed
            .get("rows")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        Ok(rows)
    }

    pub async fn init_schema(&self) -> Result<(), String> {
        self.query(
            "CREATE TABLE IF NOT EXISTS jh_kv (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL,
                updated_at TIMESTAMPTZ DEFAULT NOW()
            )",
            vec![],
        )
        .await?;

        self.query(
            "CREATE TABLE IF NOT EXISTS jh_jobs (
                id BIGSERIAL PRIMARY KEY,
                data JSONB NOT NULL,
                updated_at TIMESTAMPTZ DEFAULT NOW()
            )",
            vec![],
        )
        .await?;

        self.query(
            "CREATE TABLE IF NOT EXISTS jh_files (
                id BIGSERIAL PRIMARY KEY,
                job_id BIGINT NOT NULL REFERENCES jh_jobs(id) ON DELETE CASCADE,
                category TEXT NOT NULL,
                name TEXT NOT NULL,
                ext TEXT NOT NULL,
                content_type TEXT NOT NULL,
                content_base64 TEXT NOT NULL,
                size_bytes BIGINT NOT NULL,
                created_at TIMESTAMPTZ DEFAULT NOW(),
                UNIQUE(job_id, category, name)
            )",
            vec![],
        )
        .await?;

        Ok(())
    }

    pub async fn get_kv(&self, key: &str) -> Result<Option<String>, String> {
        let rows = self
            .query("SELECT value FROM jh_kv WHERE key = $1", vec![json!(key)])
            .await?;
        Ok(rows
            .first()
            .and_then(|r| r.get("value"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()))
    }

    pub async fn set_kv(&self, key: &str, value: &str) -> Result<(), String> {
        self.query(
            "INSERT INTO jh_kv (key, value, updated_at) VALUES ($1, $2, NOW())
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = NOW()",
            vec![json!(key), json!(value)],
        )
        .await?;
        Ok(())
    }

    pub async fn list_jobs_raw(&self) -> Result<Vec<(u64, Value)>, String> {
        let rows = self
            .query("SELECT id, data FROM jh_jobs ORDER BY id DESC", vec![])
            .await?;
        let mut out = Vec::new();
        for r in rows {
            let id = r
                .get("id")
                .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse::<u64>().ok()))
                .unwrap_or(0);
            if id == 0 {
                continue;
            }
            if let Some(d) = r.get("data") {
                let val = if let Some(s) = d.as_str() {
                    serde_json::from_str::<Value>(s).unwrap_or_else(|_| d.clone())
                } else {
                    d.clone()
                };
                out.push((id, val));
            }
        }
        Ok(out)
    }

    pub async fn insert_job_raw(&self, data: &Value) -> Result<u64, String> {
        let data_str = serde_json::to_string(data)
            .map_err(|e| format!("Gagal serialize job JSON: {e}"))?;
        let rows = self
            .query(
                "INSERT INTO jh_jobs (data, updated_at) VALUES ($1::jsonb, NOW()) RETURNING id",
                vec![json!(data_str)],
            )
            .await?;
        let id = rows
            .first()
            .and_then(|r| r.get("id"))
            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse::<u64>().ok()))
            .ok_or_else(|| "Gagal mendapatkan ID job baru dari Neon Postgres.".to_string())?;
        Ok(id)
    }

    pub async fn update_job_raw(&self, id: u64, data: &Value) -> Result<bool, String> {
        let data_str = serde_json::to_string(data)
            .map_err(|e| format!("Gagal serialize job JSON: {e}"))?;
        let rows = self
            .query(
                "UPDATE jh_jobs SET data = $1::jsonb, updated_at = NOW() WHERE id = $2 RETURNING id",
                vec![json!(data_str), json!(id as i64)],
            )
            .await?;
        Ok(!rows.is_empty())
    }

    pub async fn delete_job_raw(&self, id: u64) -> Result<bool, String> {
        let rows = self
            .query(
                "DELETE FROM jh_jobs WHERE id = $1 RETURNING id",
                vec![json!(id as i64)],
            )
            .await?;
        Ok(!rows.is_empty())
    }

    pub async fn upsert_file(
        &self,
        job_id: u64,
        category: &str,
        name: &str,
        ext: &str,
        content_type: &str,
        content_base64: &str,
        size_bytes: u64,
    ) -> Result<u64, String> {
        let rows = self
            .query(
                "INSERT INTO jh_files (job_id, category, name, ext, content_type, content_base64, size_bytes, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, NOW())
                 ON CONFLICT (job_id, category, name) DO UPDATE
                 SET ext = EXCLUDED.ext,
                     content_type = EXCLUDED.content_type,
                     content_base64 = EXCLUDED.content_base64,
                     size_bytes = EXCLUDED.size_bytes,
                     created_at = NOW()
                 RETURNING id",
                vec![
                    json!(job_id as i64),
                    json!(category),
                    json!(name),
                    json!(ext),
                    json!(content_type),
                    json!(content_base64),
                    json!(size_bytes as i64),
                ],
            )
            .await?;
        let id = rows
            .first()
            .and_then(|r| r.get("id"))
            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse::<u64>().ok()))
            .unwrap_or(0);
        Ok(id)
    }

    pub async fn list_all_file_metas(&self) -> Result<Vec<Value>, String> {
        self.query(
            "SELECT id, job_id, category, name, ext, size_bytes FROM jh_files ORDER BY category ASC, name ASC",
            vec![],
        )
        .await
    }

    pub async fn list_job_file_metas(&self, job_id: u64) -> Result<Vec<Value>, String> {
        self.query(
            "SELECT id, job_id, category, name, ext, size_bytes FROM jh_files WHERE job_id = $1 ORDER BY category ASC, name ASC",
            vec![json!(job_id as i64)],
        )
        .await
    }

    pub async fn get_file_by_id(&self, file_id: u64) -> Result<Option<Value>, String> {
        let rows = self
            .query(
                "SELECT id, name, content_type, content_base64 FROM jh_files WHERE id = $1",
                vec![json!(file_id as i64)],
            )
            .await?;
        Ok(rows.into_iter().next())
    }
}
