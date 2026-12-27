//! Verification statuses.

use sqlx::SqliteConnection;

use crate::domain::{Status, now_unix};
use crate::error::{AppError, Result};

pub struct StatusRepo;

impl StatusRepo {
    pub async fn list(conn: &mut SqliteConnection) -> Result<Vec<Status>> {
        Ok(
            sqlx::query_as::<_, Status>("SELECT * FROM statuses ORDER BY position, id")
                .fetch_all(&mut *conn)
                .await?,
        )
    }

    pub async fn get(conn: &mut SqliteConnection, id: i64) -> Result<Option<Status>> {
        Ok(
            sqlx::query_as::<_, Status>("SELECT * FROM statuses WHERE id = ?1")
                .bind(id)
                .fetch_optional(&mut *conn)
                .await?,
        )
    }

    pub async fn require(conn: &mut SqliteConnection, id: i64) -> Result<Status> {
        Self::get(conn, id)
            .await?
            .ok_or_else(|| AppError::not_found(format!("status {id}")))
    }

    pub async fn create(conn: &mut SqliteConnection, name: &str, position: i64) -> Result<Status> {
        let id = sqlx::query_scalar::<_, i64>(
            "INSERT INTO statuses (name, position, created_at) VALUES (?1, ?2, ?3) RETURNING id",
        )
        .bind(name)
        .bind(position)
        .bind(now_unix())
        .fetch_one(&mut *conn)
        .await?;
        Self::require(conn, id).await
    }

    pub async fn update(
        conn: &mut SqliteConnection,
        id: i64,
        name: &str,
        icon_emoji_id: Option<&str>,
        position: i64,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE statuses SET name = ?2, icon_emoji_id = ?3, position = ?4 WHERE id = ?1",
        )
        .bind(id)
        .bind(name)
        .bind(icon_emoji_id)
        .bind(position)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    pub async fn set_icon(
        conn: &mut SqliteConnection,
        id: i64,
        icon_emoji_id: Option<&str>,
    ) -> Result<()> {
        sqlx::query("UPDATE statuses SET icon_emoji_id = ?2 WHERE id = ?1")
            .bind(id)
            .bind(icon_emoji_id)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    pub async fn set_position(conn: &mut SqliteConnection, id: i64, position: i64) -> Result<()> {
        sqlx::query("UPDATE statuses SET position = ?2 WHERE id = ?1")
            .bind(id)
            .bind(position)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    pub async fn delete(conn: &mut SqliteConnection, id: i64) -> Result<()> {
        sqlx::query("DELETE FROM statuses WHERE id = ?1")
            .bind(id)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// How many materials/links reference this status (for delete confirms).
    pub async fn count_usage(conn: &mut SqliteConnection, id: i64) -> Result<i64> {
        let direct =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM materials WHERE status_id = ?1")
                .bind(id)
                .fetch_one(&mut *conn)
                .await?;
        let per_link = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM material_categories WHERE status_id = ?1",
        )
        .bind(id)
        .fetch_one(&mut *conn)
        .await?;
        Ok(direct + per_link)
    }
}
