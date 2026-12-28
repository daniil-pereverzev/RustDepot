//! Module lifecycle management with service-layer authorization
//! (AGENTS.md §5.5): handlers check the role too, but the guard lives here
//! as well so no caller can bypass it. No Telegram types, no HTML.

use sqlx::SqlitePool;

use crate::error::{AppError, Result};
use crate::modules::ModuleContext;
use crate::modules::manager::ModuleManager;

/// Enable or disable a module, enforcing the module's role requirement:
/// owner-only modules (user sessions, external providers) require the owner,
/// all others require a content manager. The action is audit-logged.
pub async fn set_enabled(
    pool: &SqlitePool,
    manager: &ModuleManager,
    actor_id: i64,
    module_id: &str,
    enabled: bool,
    ctx: &ModuleContext,
) -> Result<()> {
    let module = manager
        .get(module_id)
        .ok_or_else(|| AppError::not_found(format!("module {module_id}")))?;
    if module.descriptor().owner_only {
        crate::services::admins::require_owner(pool, actor_id).await?;
    } else {
        crate::services::admins::require_content_manager(pool, actor_id).await?;
    }
    if enabled {
        manager.enable(module_id, ctx).await?;
    } else {
        manager.disable(module_id).await?;
    }
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "module.set_enabled",
        module_id,
        if enabled { "on" } else { "off" },
        "",
    )
    .await;
    Ok(())
}
