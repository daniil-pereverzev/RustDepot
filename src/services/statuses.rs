//! Verification status management.

use sqlx::{Acquire, SqliteConnection, SqlitePool};

use crate::database::repositories::statuses::StatusRepo;
use crate::domain::Status;
use crate::domain::importer::{
    NOT_TESTED_STATUS_ALIASES, NOT_TESTED_STATUS_NAMES, eq_ignore_case, pick_localized,
};
use crate::error::{AppError, Result};

use super::{MoveDirection, reordered_ids};

pub async fn list(pool: &SqlitePool) -> Result<Vec<Status>> {
    let mut conn = pool.acquire().await?;
    StatusRepo::list(&mut conn).await
}

pub async fn create(pool: &SqlitePool, actor_id: i64, name: &str) -> Result<Status> {
    let name = validate_name(name)?;
    let mut conn = pool.acquire().await?;
    let mut tx = conn.begin().await?;
    let max_pos = sqlx::query_scalar::<_, i64>("SELECT COALESCE(MAX(position), 0) FROM statuses")
        .fetch_one(&mut *tx)
        .await?;
    let status = StatusRepo::create(&mut tx, &name, max_pos + 10)
        .await
        .map_err(|e| e.map_unique("a status with this name already exists"))?;
    tx.commit().await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "status.create",
        &status.id.to_string(),
        "ok",
        &name,
    )
    .await;
    Ok(status)
}

pub async fn update(
    pool: &SqlitePool,
    actor_id: i64,
    id: i64,
    name: &str,
    position: i64,
) -> Result<()> {
    let name = validate_name(name)?;
    let mut conn = pool.acquire().await?;
    let existing = StatusRepo::require(&mut conn, id).await?;
    StatusRepo::update(
        &mut conn,
        id,
        &name,
        existing.icon_emoji_id.as_deref(),
        position,
    )
    .await
    .map_err(|e| e.map_unique("a status with this name already exists"))?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "status.update",
        &id.to_string(),
        "ok",
        &name,
    )
    .await;
    Ok(())
}

pub async fn set_icon(
    pool: &SqlitePool,
    actor_id: i64,
    id: i64,
    icon_emoji_id: Option<&str>,
) -> Result<()> {
    let mut conn = pool.acquire().await?;
    StatusRepo::require(&mut conn, id).await?;
    StatusRepo::set_icon(&mut conn, id, icon_emoji_id).await?;
    drop(conn);
    crate::services::audit::log_lossy(pool, actor_id, "status.set_icon", &id.to_string(), "ok", "")
        .await;
    Ok(())
}

/// Delete a status. When it is in use, `confirm` must be true; references are
/// then cleared (FK ON DELETE SET NULL).
pub async fn delete(pool: &SqlitePool, actor_id: i64, id: i64, confirm: bool) -> Result<()> {
    let mut conn = pool.acquire().await?;
    StatusRepo::require(&mut conn, id).await?;
    let usage = StatusRepo::count_usage(&mut conn, id).await?;
    if usage > 0 && !confirm {
        return Err(AppError::Conflict(format!(
            "status is used by {usage} material link(s); confirmation required"
        )));
    }
    StatusRepo::delete(&mut conn, id).await?;
    drop(conn);
    crate::services::audit::log_lossy(pool, actor_id, "status.delete", &id.to_string(), "ok", "")
        .await;
    Ok(())
}

pub fn validate_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 60 {
        return Err(AppError::validation(
            "status name must be 1..=60 characters",
        ));
    }
    Ok(trimmed.to_string())
}

/// Resolve the importer's declared status against the existing statuses.
///
/// - an exact (case-insensitive) match is reused;
/// - anything else — absent or unrecognized — falls back to the neutral
///   "Not tested" status (found by alias across locales), so unknown
///   material is never labeled with an invented verification result;
/// - arbitrary declared names are NEVER created as new statuses (that
///   would let source text mint verification claims); the neutral default
///   itself is recreated localized only when an instance deleted it.
///
/// Tx-composable: runs inside the caller's transaction.
pub async fn resolve_import_status(
    conn: &mut SqliteConnection,
    declared: Option<&str>,
    locale: &str,
) -> Result<Option<i64>> {
    let statuses = StatusRepo::list(conn).await?;
    if let Some(declared) = declared.map(str::trim).filter(|d| !d.is_empty())
        && let Some(status) = statuses.iter().find(|s| eq_ignore_case(&s.name, declared))
    {
        return Ok(Some(status.id));
    }
    if let Some(status) = statuses.iter().find(|s| {
        NOT_TESTED_STATUS_ALIASES
            .iter()
            .any(|alias| eq_ignore_case(alias, &s.name))
    }) {
        return Ok(Some(status.id));
    }
    // Safety net for instances where the seeded default was renamed or
    // deleted: recreate the neutral status, never a declared one.
    let name = pick_localized(locale, &NOT_TESTED_STATUS_NAMES);
    let max_pos = sqlx::query_scalar::<_, i64>("SELECT COALESCE(MAX(position), 0) FROM statuses")
        .fetch_one(&mut *conn)
        .await?;
    match StatusRepo::create(conn, name, max_pos + 10).await {
        Ok(status) => Ok(Some(status.id)),
        Err(err) => {
            // UNIQUE(name): a concurrent run recreated it first — reuse.
            let statuses = StatusRepo::list(conn).await?;
            if let Some(status) = statuses.iter().find(|s| eq_ignore_case(&s.name, name)) {
                return Ok(Some(status.id));
            }
            Err(err)
        }
    }
}

/// Move a status up/down in the display order. Positions are normalized to
/// 10, 20, 30, ... afterwards (same scheme as categories).
pub async fn reorder(
    pool: &SqlitePool,
    actor_id: i64,
    id: i64,
    direction: MoveDirection,
) -> Result<()> {
    let mut conn = pool.acquire().await?;
    let mut tx = conn.begin().await?;
    StatusRepo::require(&mut tx, id).await?;
    let statuses = StatusRepo::list(&mut tx).await?;
    let ids: Vec<i64> = statuses.iter().map(|s| s.id).collect();
    let Some(ordered) = reordered_ids(&ids, id, direction) else {
        tx.commit().await?;
        return Ok(());
    };
    for (idx, status_id) in ordered.iter().enumerate() {
        StatusRepo::set_position(&mut tx, *status_id, (idx as i64 + 1) * 10).await?;
    }
    tx.commit().await?;
    drop(conn);
    crate::services::audit::log_lossy(pool, actor_id, "status.reorder", &id.to_string(), "ok", "")
        .await;
    Ok(())
}
