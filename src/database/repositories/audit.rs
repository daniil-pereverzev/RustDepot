//! Administrative audit log.

use sqlx::SqliteConnection;

use crate::domain::{AuditEntry, now_unix};
use crate::error::Result;

pub struct AuditRepo;

impl AuditRepo {
    /// Record an administrative action. `details` must never contain secrets
    /// or file contents (caller responsibility, see AGENTS.md §7).
    pub async fn add(
        conn: &mut SqliteConnection,
        user_id: i64,
        action: &str,
        target: &str,
        result: &str,
        details: &str,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO audit_log (user_id, action, target, result, details, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(user_id)
        .bind(action)
        .bind(target)
        .bind(result)
        .bind(details)
        .bind(now_unix())
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    pub async fn list_recent(
        conn: &mut SqliteConnection,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<AuditEntry>> {
        Ok(sqlx::query_as::<_, AuditEntry>(
            "SELECT * FROM audit_log ORDER BY id DESC LIMIT ?1 OFFSET ?2",
        )
        .bind(limit)
        .bind(offset)
        .fetch_all(&mut *conn)
        .await?)
    }

    pub async fn count(conn: &mut SqliteConnection) -> Result<i64> {
        Ok(sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
            .fetch_one(&mut *conn)
            .await?)
    }
}
