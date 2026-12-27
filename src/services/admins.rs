//! Authorization and administrator management.
//!
//! Every protected action must call `require_content_manager` or
//! `require_owner` at its start (AGENTS.md §5.5). Default deny.

use sqlx::SqlitePool;

use crate::database::repositories::users::UserRepo;
use crate::domain::{Role, User};
use crate::error::{AppError, Result};

/// Resolve the role of a user. Unknown users are plain users (default deny).
pub async fn role_of(pool: &SqlitePool, user_id: i64) -> Role {
    let mut conn = match pool.acquire().await {
        Ok(c) => c,
        Err(err) => {
            tracing::error!(%err, "auth: cannot acquire connection");
            return Role::User;
        }
    };
    match UserRepo::get(&mut conn, user_id).await {
        Ok(Some(user)) => user.role,
        Ok(None) => Role::User,
        Err(err) => {
            tracing::error!(%err, "auth: cannot load user");
            Role::User
        }
    }
}

/// Load a user and require a role that may manage catalog content.
pub async fn require_content_manager(pool: &SqlitePool, user_id: i64) -> Result<User> {
    let mut conn = pool.acquire().await?;
    let user = UserRepo::get(&mut conn, user_id)
        .await?
        .ok_or_else(|| AppError::forbidden("unknown user"))?;
    if user.is_blocked {
        return Err(AppError::forbidden("user is blocked"));
    }
    if !user.role.can_manage_content() {
        return Err(AppError::forbidden("administrator role required"));
    }
    Ok(user)
}

/// Load a user and require the owner role.
pub async fn require_owner(pool: &SqlitePool, user_id: i64) -> Result<User> {
    let user = require_content_manager(pool, user_id).await?;
    if !user.role.is_owner() {
        return Err(AppError::forbidden("owner role required"));
    }
    Ok(user)
}

/// Grant the administrator role. Only the owner may do this; the owner
/// account itself can never be modified through this function.
pub async fn add_admin(pool: &SqlitePool, actor_id: i64, target_id: i64) -> Result<()> {
    require_owner(pool, actor_id).await?;
    if target_id == actor_id {
        return Err(AppError::validation("the owner already has full access"));
    }
    let mut conn = pool.acquire().await?;
    let target = UserRepo::get(&mut conn, target_id).await?;
    if let Some(t) = &target
        && t.role.is_owner()
    {
        return Err(AppError::forbidden("the owner role cannot be changed here"));
    }
    // Create the row if the user never started the bot yet, so admins can be
    // provisioned in advance.
    if target.is_none() {
        UserRepo::upsert_telegram_user(&mut conn, target_id, None, None).await?;
    }
    UserRepo::set_role(&mut conn, target_id, Role::Admin).await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "admin.add",
        &target_id.to_string(),
        "ok",
        "",
    )
    .await;
    Ok(())
}

/// Revoke the administrator role. Only the owner; the owner cannot be demoted
/// here (ownership changes only via the OWNER_ID environment variable).
pub async fn remove_admin(pool: &SqlitePool, actor_id: i64, target_id: i64) -> Result<()> {
    require_owner(pool, actor_id).await?;
    let mut conn = pool.acquire().await?;
    let target = UserRepo::get(&mut conn, target_id)
        .await?
        .ok_or_else(|| AppError::not_found(format!("user {target_id}")))?;
    if target.role.is_owner() {
        return Err(AppError::forbidden(
            "the owner cannot be demoted via the panel (change OWNER_ID instead)",
        ));
    }
    if target.role != Role::Admin {
        return Err(AppError::validation("user is not an administrator"));
    }
    UserRepo::set_role(&mut conn, target_id, Role::User).await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "admin.remove",
        &target_id.to_string(),
        "ok",
        "",
    )
    .await;
    Ok(())
}

/// All users with the administrator role (the owner is listed separately).
pub async fn list_admins(pool: &SqlitePool) -> Result<Vec<User>> {
    let mut conn = pool.acquire().await?;
    UserRepo::list_by_role(&mut conn, Role::Admin).await
}

pub async fn get_owner(pool: &SqlitePool) -> Result<Option<User>> {
    let mut conn = pool.acquire().await?;
    Ok(UserRepo::list_by_role(&mut conn, Role::Owner)
        .await?
        .into_iter()
        .next())
}
