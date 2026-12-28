//! Persistent dialog state access (survives restarts).

use sqlx::SqlitePool;

use crate::database::repositories::dialogs::DialogRepo;
use crate::domain::DialogRecord;
use crate::error::Result;

pub async fn get(pool: &SqlitePool, user_id: i64) -> Result<Option<DialogRecord>> {
    let mut conn = pool.acquire().await?;
    DialogRepo::get(&mut conn, user_id).await
}

pub async fn set(pool: &SqlitePool, user_id: i64, state: &str, data_json: &str) -> Result<()> {
    let mut conn = pool.acquire().await?;
    DialogRepo::set(&mut conn, user_id, state, data_json).await
}

/// Store a dialog with a typed JSON payload.
pub async fn set_data<T: serde::Serialize>(
    pool: &SqlitePool,
    user_id: i64,
    state: &str,
    data: &T,
) -> Result<()> {
    let json = serde_json::to_string(data)
        .map_err(|e| crate::error::AppError::Internal(format!("dialog serialize: {e}")))?;
    set(pool, user_id, state, &json).await
}

/// Load and parse the typed payload of a dialog.
pub fn parse_data<T: serde::de::DeserializeOwned>(record: &DialogRecord) -> Result<T> {
    serde_json::from_str(&record.data)
        .map_err(|e| crate::error::AppError::Dialog(format!("corrupt dialog data: {e}")))
}

pub async fn clear(pool: &SqlitePool, user_id: i64) -> Result<()> {
    let mut conn = pool.acquire().await?;
    DialogRepo::clear(&mut conn, user_id).await
}

/// Clear a localization edit only when its state and payload still match.
/// The final conditional delete protects a newer dialog installed after the
/// read, including during in-flight free-text input.
pub async fn clear_localization_edit(
    pool: &SqlitePool,
    user_id: i64,
    state: &str,
    locale: Option<&str>,
    key: Option<&str>,
) -> Result<bool> {
    let mut conn = pool.acquire().await?;
    let Some(record) = DialogRepo::get(&mut conn, user_id).await? else {
        return Ok(false);
    };
    if record.state != state {
        return Ok(false);
    }
    if locale.is_none() && key.is_none() {
        return DialogRepo::clear_if_unchanged(&mut conn, user_id, &record.state, &record.data)
            .await;
    }
    let data: serde_json::Value = parse_data(&record)?;
    let field_matches = |field: &str, expected: Option<&str>| {
        expected.is_none_or(|expected| {
            data.get(field).and_then(serde_json::Value::as_str) == Some(expected)
        })
    };
    if !field_matches("locale", locale) || !field_matches("key", key) {
        return Ok(false);
    }
    DialogRepo::clear_if_unchanged(&mut conn, user_id, &record.state, &record.data).await
}
