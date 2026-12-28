//! Persistent cache for Telegram file ids of bundled brand assets.
//!
//! Keys are content-sensitive and created by `bot::branding`; this service
//! deliberately knows nothing about Telegram types or image bytes.

use sqlx::SqlitePool;

use crate::database::repositories::settings::SettingsRepo;
use crate::error::Result;

pub async fn cached_file_id(pool: &SqlitePool, cache_key: &str) -> Result<Option<String>> {
    let mut conn = pool.acquire().await?;
    Ok(SettingsRepo::get(&mut conn, cache_key)
        .await?
        .filter(|value| !value.is_empty()))
}

pub async fn store_file_id(pool: &SqlitePool, cache_key: &str, file_id: &str) -> Result<()> {
    if file_id.trim().is_empty() {
        return Ok(());
    }
    let mut conn = pool.acquire().await?;
    SettingsRepo::set(&mut conn, cache_key, file_id).await
}

pub async fn evict_file_id(pool: &SqlitePool, cache_key: &str) -> Result<()> {
    let mut conn = pool.acquire().await?;
    SettingsRepo::delete(&mut conn, cache_key).await
}
