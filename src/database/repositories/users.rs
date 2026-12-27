//! Users and roles.

use sqlx::SqliteConnection;

use crate::domain::{Role, User, now_unix};
use crate::error::{AppError, Result};

pub struct UserRepo;

impl UserRepo {
    /// Insert or refresh a telegram user on incoming updates.
    /// Never touches the role: roles are managed explicitly.
    pub async fn upsert_telegram_user(
        conn: &mut SqliteConnection,
        id: i64,
        username: Option<&str>,
        first_name: Option<&str>,
    ) -> Result<User> {
        let now = now_unix();
        sqlx::query(
            "INSERT INTO users (id, username, first_name, created_at, last_seen_at) \
             VALUES (?1, ?2, ?3, ?4, ?4) \
             ON CONFLICT (id) DO UPDATE SET \
                 username = excluded.username, \
                 first_name = excluded.first_name, \
                 last_seen_at = excluded.last_seen_at",
        )
        .bind(id)
        .bind(username)
        .bind(first_name)
        .bind(now)
        .execute(&mut *conn)
        .await?;
        Self::require(conn, id).await
    }

    pub async fn get(conn: &mut SqliteConnection, id: i64) -> Result<Option<User>> {
        Ok(
            sqlx::query_as::<_, User>("SELECT * FROM users WHERE id = ?1")
                .bind(id)
                .fetch_optional(&mut *conn)
                .await?,
        )
    }

    pub async fn require(conn: &mut SqliteConnection, id: i64) -> Result<User> {
        Self::get(conn, id)
            .await?
            .ok_or_else(|| AppError::not_found(format!("user {id}")))
    }

    pub async fn set_locale(
        conn: &mut SqliteConnection,
        id: i64,
        locale: Option<&str>,
    ) -> Result<()> {
        sqlx::query("UPDATE users SET locale = ?2 WHERE id = ?1")
            .bind(id)
            .bind(locale)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    pub async fn set_role(conn: &mut SqliteConnection, id: i64, role: Role) -> Result<()> {
        sqlx::query("UPDATE users SET role = ?2 WHERE id = ?1")
            .bind(id)
            .bind(role.as_str())
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    pub async fn set_blocked(conn: &mut SqliteConnection, id: i64, blocked: bool) -> Result<()> {
        sqlx::query("UPDATE users SET is_blocked = ?2 WHERE id = ?1")
            .bind(id)
            .bind(blocked)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    pub async fn list_by_role(conn: &mut SqliteConnection, role: Role) -> Result<Vec<User>> {
        Ok(
            sqlx::query_as::<_, User>("SELECT * FROM users WHERE role = ?1 ORDER BY id")
                .bind(role.as_str())
                .fetch_all(&mut *conn)
                .await?,
        )
    }

    pub async fn count(conn: &mut SqliteConnection) -> Result<i64> {
        Ok(sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&mut *conn)
            .await?)
    }
}
