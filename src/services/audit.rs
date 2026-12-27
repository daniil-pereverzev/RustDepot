//! Audit logging helper. Audit entries never contain secrets or file content.

use sqlx::SqlitePool;

use crate::database::repositories::audit::AuditRepo;
use crate::error::Result;

/// Write an audit entry, propagating errors.
pub async fn log(
    pool: &SqlitePool,
    user_id: i64,
    action: &str,
    target: &str,
    result: &str,
    details: &str,
) -> Result<()> {
    let mut conn = pool.acquire().await?;
    AuditRepo::add(&mut conn, user_id, action, target, result, details).await
}

/// Write an audit entry without failing the calling operation; failures are
/// reported to the log (audit must not break the primary action).
pub async fn log_lossy(
    pool: &SqlitePool,
    user_id: i64,
    action: &str,
    target: &str,
    result: &str,
    details: &str,
) {
    if let Err(err) = log(pool, user_id, action, target, result, details).await {
        tracing::warn!(%err, action, "failed to write audit entry");
    }
}
