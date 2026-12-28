//! Custom emoji registry (imported from telegram sticker sets).

use sqlx::SqliteConnection;

use crate::domain::{CustomEmoji, now_unix};
use crate::error::Result;

/// One emoji to import from a sticker set.
#[derive(Debug, Clone)]
pub struct NewEmoji {
    pub custom_emoji_id: String,
    pub fallback_emoji: Option<String>,
}

pub struct EmojiRepo;

impl EmojiRepo {
    /// Keep previously assigned IDs and labels addressable after a pack refresh.
    /// Only stickers in the new response get a current position.
    pub async fn retire_positions(conn: &mut SqliteConnection, set_name: &str) -> Result<()> {
        sqlx::query("UPDATE custom_emoji SET position = -1 WHERE set_name = ?1 COLLATE NOCASE")
            .bind(set_name)
            .execute(conn)
            .await?;
        Ok(())
    }

    /// Insert imported emoji idempotently (keyed by `custom_emoji_id`).
    pub async fn upsert_many(
        conn: &mut SqliteConnection,
        set_name: &str,
        items: &[NewEmoji],
    ) -> Result<usize> {
        let mut count = 0;
        for (idx, item) in items.iter().enumerate() {
            sqlx::query(
                "INSERT INTO custom_emoji (custom_emoji_id, set_name, fallback_emoji, position, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT (custom_emoji_id) DO UPDATE SET \
                     set_name = excluded.set_name, \
                     fallback_emoji = excluded.fallback_emoji, position = excluded.position",
            )
            .bind(&item.custom_emoji_id)
            .bind(set_name)
            .bind(&item.fallback_emoji)
            .bind(idx as i64)
            .bind(now_unix())
            .execute(&mut *conn)
            .await?;
            count += 1;
        }
        Ok(count)
    }

    pub async fn list(conn: &mut SqliteConnection) -> Result<Vec<CustomEmoji>> {
        Ok(sqlx::query_as::<_, CustomEmoji>(
            "SELECT * FROM custom_emoji ORDER BY set_name, position < 0, position, custom_emoji_id",
        )
        .fetch_all(&mut *conn)
        .await?)
    }

    pub async fn list_by_set(
        conn: &mut SqliteConnection,
        set_name: &str,
    ) -> Result<Vec<CustomEmoji>> {
        Ok(sqlx::query_as::<_, CustomEmoji>(
            "SELECT * FROM custom_emoji WHERE set_name = ?1 COLLATE NOCASE AND position >= 0 ORDER BY position, custom_emoji_id",
        )
        .bind(set_name)
        .fetch_all(&mut *conn)
        .await?)
    }

    pub async fn get(
        conn: &mut SqliteConnection,
        custom_emoji_id: &str,
    ) -> Result<Option<CustomEmoji>> {
        Ok(sqlx::query_as::<_, CustomEmoji>(
            "SELECT * FROM custom_emoji WHERE custom_emoji_id = ?1",
        )
        .bind(custom_emoji_id)
        .fetch_optional(&mut *conn)
        .await?)
    }

    pub async fn set_label(
        conn: &mut SqliteConnection,
        custom_emoji_id: &str,
        label: &str,
    ) -> Result<()> {
        sqlx::query("UPDATE custom_emoji SET label = ?2 WHERE custom_emoji_id = ?1")
            .bind(custom_emoji_id)
            .bind(label)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    pub async fn count(conn: &mut SqliteConnection) -> Result<i64> {
        Ok(sqlx::query_scalar("SELECT COUNT(*) FROM custom_emoji")
            .fetch_one(&mut *conn)
            .await?)
    }
}
