use anyhow::Result;
use chrono::Utc;
use sqlx::{sqlite::SqlitePoolOptions, SqlitePool};
use uuid::Uuid;

const OFFLOAD_THRESHOLD_BYTES: usize = 16 * 1024;

#[derive(Clone)]
pub struct Storage {
    pub pool: SqlitePool,
}

impl Storage {
    pub async fn connect(db_url: &str) -> Result<Self> {
        let pool = SqlitePoolOptions::new().max_connections(5).connect(db_url).await?;
        let init_sql = include_str!("../../../migrations/001_init.sql");
        sqlx::raw_sql(init_sql).execute(&pool).await?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS node_trust (node_id TEXT PRIMARY KEY, auto_approve_l2 INTEGER NOT NULL DEFAULT 1, updated_at INTEGER NOT NULL)",
        )
        .execute(&pool)
        .await?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS kv_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at INTEGER NOT NULL)",
        )
        .execute(&pool)
        .await?;
        Ok(Self { pool })
    }

    pub async fn maybe_offload(&self, session_id: &str, kind: &str, text: String) -> Result<String> {
        if text.len() <= OFFLOAD_THRESHOLD_BYTES {
            return Ok(text);
        }
        let id = format!("art_{}", Uuid::new_v4().simple());
        let now = Utc::now().timestamp();
        let bytes = text.as_bytes();

        sqlx::query(
            "INSERT INTO artifacts (id, session_id, kind, byte_size, content_blob, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(&id)
        .bind(session_id)
        .bind(kind)
        .bind(bytes.len() as i64)
        .bind(bytes)
        .bind(now)
        .execute(&self.pool)
        .await?;

        let head: String = text.chars().take(1500).collect();
        let tail: String = text.chars().rev().take(1500).collect::<String>().chars().rev().collect();
        Ok(format!(
            "[Output truncated: {} bytes stored as artifact_id='{}'. Use artifact_read to inspect.]\n--- HEAD ---\n{}\n--- TAIL ---\n{}",
            bytes.len(), id, head, tail
        ))
    }

    pub async fn read_artifact(&self, artifact_id: &str, offset: usize, limit: usize) -> Result<String> {
        let row: (Vec<u8>,) = sqlx::query_as("SELECT content_blob FROM artifacts WHERE id = ?1")
            .bind(artifact_id)
            .fetch_one(&self.pool)
            .await?;
        let text = String::from_utf8_lossy(&row.0);
        let slice: String = text.chars().skip(offset).take(limit).collect();
        Ok(slice)
    }

    pub async fn list_trusted_nodes(&self) -> Result<Vec<String>> {
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT node_id FROM node_trust WHERE auto_approve_l2 != 0 ORDER BY node_id ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|(id,)| id).collect())
    }

    pub async fn set_node_trusted(&self, node_id: &str, trusted: bool) -> Result<()> {
        if trusted {
            let now = Utc::now().timestamp();
            sqlx::query(
                "INSERT INTO node_trust (node_id, auto_approve_l2, updated_at) VALUES (?1, 1, ?2) ON CONFLICT(node_id) DO UPDATE SET auto_approve_l2 = 1, updated_at = excluded.updated_at",
            )
            .bind(node_id)
            .bind(now)
            .execute(&self.pool)
            .await?;
        } else {
            sqlx::query("DELETE FROM node_trust WHERE node_id = ?1")
                .bind(node_id)
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    pub async fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let row: Option<(String,)> = sqlx::query_as("SELECT value FROM kv_settings WHERE key = ?1")
            .bind(key)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|(v,)| v))
    }

    pub async fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let now = Utc::now().timestamp();
        sqlx::query(
            "INSERT INTO kv_settings (key, value, updated_at) VALUES (?1, ?2, ?3) ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        )
        .bind(key)
        .bind(value)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn record_tool_event(
        &self,
        event_id: &str,
        session_id: &str,
        node_id: &str,
        tool_name: &str,
        risk_level: &str,
        args_json: &str,
        result_summary: &str,
        status: &str,
        duration_ms: u64,
    ) -> Result<()> {
        let now = Utc::now().timestamp();
        sqlx::query(
            "INSERT OR IGNORE INTO sessions (id, default_node_id, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)",
        )
        .bind(session_id)
        .bind(node_id)
        .bind(now)
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "INSERT OR REPLACE INTO tool_events (id, session_id, node_id, tool_name, risk_level, args_json, result_summary, status, duration_ms, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )
        .bind(event_id)
        .bind(session_id)
        .bind(node_id)
        .bind(tool_name)
        .bind(risk_level)
        .bind(args_json)
        .bind(result_summary)
        .bind(status)
        .bind(duration_ms as i64)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn count_tool_events(&self, tool_name: &str, status: &str) -> Result<i64> {
        let row: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM tool_events WHERE tool_name = ?1 AND status = ?2",
        )
        .bind(tool_name)
        .bind(status)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.0)
    }
}
