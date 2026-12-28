//! Persistent dialog states (admin wizards, user input flows).

use sqlx::SqliteConnection;

use crate::domain::{DialogRecord, now_unix};
use crate::error::Result;

pub struct DialogRepo;

impl DialogRepo {
    pub async fn get(conn: &mut SqliteConnection, user_id: i64) -> Result<Option<DialogRecord>> {
        Ok(
            sqlx::query_as::<_, DialogRecord>("SELECT * FROM dialogs WHERE user_id = ?1")
                .bind(user_id)
                .fetch_optional(&mut *conn)
                .await?,
        )
    }

    /// Create or replace the dialog of a user. `data` is a JSON document.
    pub async fn set(
        conn: &mut SqliteConnection,
        user_id: i64,
        state: &str,
        data: &str,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO dialogs (user_id, state, data, updated_at) VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT (user_id) DO UPDATE SET \
                 state = excluded.state, data = excluded.data, updated_at = excluded.updated_at",
        )
        .bind(user_id)
        .bind(state)
        .bind(data)
        .bind(now_unix())
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    pub async fn clear(conn: &mut SqliteConnection, user_id: i64) -> Result<()> {
        sqlx::query("DELETE FROM dialogs WHERE user_id = ?1")
            .bind(user_id)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// Delete only the exact record that was inspected by the caller. If a
    /// newer dialog replaced it in the meantime, this is a no-op.
    pub async fn clear_if_unchanged(
        conn: &mut SqliteConnection,
        user_id: i64,
        state: &str,
        data: &str,
    ) -> Result<bool> {
        let deleted =
            sqlx::query("DELETE FROM dialogs WHERE user_id = ?1 AND state = ?2 AND data = ?3")
                .bind(user_id)
                .bind(state)
                .bind(data)
                .execute(&mut *conn)
                .await?
                .rows_affected();
        Ok(deleted > 0)
    }
}
