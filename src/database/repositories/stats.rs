//! Aggregate statistics.

use sqlx::SqliteConnection;

use crate::error::Result;

#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub users: i64,
    pub materials_published: i64,
    pub materials_hidden: i64,
    pub categories: i64,
    /// Files SENT by the bot (sum of per-material counters).
    pub files_sent: i64,
}

pub struct StatsRepo;

impl StatsRepo {
    pub async fn collect(conn: &mut SqliteConnection) -> Result<Stats> {
        let users = sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&mut *conn)
            .await?;
        let materials_published =
            sqlx::query_scalar("SELECT COUNT(*) FROM materials WHERE is_published = 1")
                .fetch_one(&mut *conn)
                .await?;
        let materials_hidden =
            sqlx::query_scalar("SELECT COUNT(*) FROM materials WHERE is_published = 0")
                .fetch_one(&mut *conn)
                .await?;
        let categories = sqlx::query_scalar("SELECT COUNT(*) FROM categories")
            .fetch_one(&mut *conn)
            .await?;
        let files_sent = sqlx::query_scalar("SELECT COALESCE(SUM(downloads), 0) FROM materials")
            .fetch_one(&mut *conn)
            .await?;
        Ok(Stats {
            users,
            materials_published,
            materials_hidden,
            categories,
            files_sent,
        })
    }

    /// Most downloaded materials: (title, downloads). Based on the sent-file
    /// counters (a send by the bot, not a confirmed client download).
    pub async fn popular_materials(
        conn: &mut SqliteConnection,
        limit: i64,
    ) -> Result<Vec<(String, i64)>> {
        Ok(sqlx::query_as::<_, (String, i64)>(
            "SELECT title, downloads FROM materials \
             WHERE downloads > 0 ORDER BY downloads DESC, id LIMIT ?1",
        )
        .bind(limit)
        .fetch_all(&mut *conn)
        .await?)
    }
}
