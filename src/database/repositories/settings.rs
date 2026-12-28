//! Key-value instance settings.

use std::collections::HashMap;

use sqlx::SqliteConnection;

use crate::domain::now_unix;
use crate::error::Result;

pub struct SettingsRepo;

impl SettingsRepo {
    pub async fn get(conn: &mut SqliteConnection, key: &str) -> Result<Option<String>> {
        Ok(
            sqlx::query_scalar::<_, String>("SELECT value FROM settings WHERE key = ?1")
                .bind(key)
                .fetch_optional(&mut *conn)
                .await?,
        )
    }

    pub async fn get_or(conn: &mut SqliteConnection, key: &str, default: &str) -> Result<String> {
        Ok(Self::get(conn, key)
            .await?
            .unwrap_or_else(|| default.to_string()))
    }

    pub async fn set(conn: &mut SqliteConnection, key: &str, value: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3) \
             ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        )
        .bind(key)
        .bind(value)
        .bind(now_unix())
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    pub async fn delete(conn: &mut SqliteConnection, key: &str) -> Result<()> {
        sqlx::query("DELETE FROM settings WHERE key = ?1")
            .bind(key)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    pub async fn all(conn: &mut SqliteConnection) -> Result<HashMap<String, String>> {
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT key, value FROM settings")
            .fetch_all(&mut *conn)
            .await?;
        Ok(rows.into_iter().collect())
    }
}
