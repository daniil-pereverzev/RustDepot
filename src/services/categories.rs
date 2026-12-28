//! Category management: creation, editing, safe deletion, reordering.
//! Cycle prevention is enforced here (never in handlers).

use sqlx::{Acquire, SqlitePool};

use crate::database::repositories::categories::CategoryRepo;
use crate::domain::{Category, CategoryAdminView};
use crate::error::{AppError, Result};

use super::{MoveDirection, reordered_ids};

pub fn validate_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 100 {
        return Err(AppError::validation(
            "category name must be 1..=100 characters",
        ));
    }
    Ok(trimmed.to_string())
}

pub fn validate_description(description: &str) -> Result<String> {
    let trimmed = description.trim();
    if trimmed.chars().count() > 500 {
        return Err(AppError::validation(
            "category description is too long (max 500)",
        ));
    }
    Ok(trimmed.to_string())
}

pub async fn create(
    pool: &SqlitePool,
    actor_id: i64,
    parent_id: Option<i64>,
    name: &str,
    description: &str,
) -> Result<Category> {
    let name = validate_name(name)?;
    let description = validate_description(description)?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if let Some(parent_id) = parent_id {
        CategoryRepo::require(&mut tx, parent_id).await?;
    }
    let max_pos = CategoryRepo::max_sibling_position(&mut tx, parent_id).await?;
    let category = CategoryRepo::create(&mut tx, parent_id, &name, &description, max_pos + 10)
        .await
        .map_err(|e| e.map_unique("a category with this name already exists here"))?;
    let icons = super::emoji::design_icons(&mut tx).await?;
    super::emoji::apply_category_default(&mut tx, &icons, &category).await?;
    let category = CategoryRepo::require(&mut tx, category.id).await?;
    tx.commit().await?;
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "category.create",
        &category.id.to_string(),
        "ok",
        &name,
    )
    .await;
    Ok(category)
}

pub async fn rename(pool: &SqlitePool, actor_id: i64, id: i64, name: &str) -> Result<()> {
    let name = validate_name(name)?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    CategoryRepo::require(&mut tx, id).await?;
    CategoryRepo::set_name(&mut tx, id, &name)
        .await
        .map_err(|e| e.map_unique("a category with this name already exists here"))?;
    let category = CategoryRepo::require(&mut tx, id).await?;
    let icons = super::emoji::design_icons(&mut tx).await?;
    super::emoji::apply_category_default(&mut tx, &icons, &category).await?;
    tx.commit().await?;
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "category.rename",
        &id.to_string(),
        "ok",
        &name,
    )
    .await;
    Ok(())
}

pub async fn set_description(
    pool: &SqlitePool,
    actor_id: i64,
    id: i64,
    description: &str,
) -> Result<()> {
    let description = validate_description(description)?;
    let mut conn = pool.acquire().await?;
    CategoryRepo::require(&mut conn, id).await?;
    CategoryRepo::set_description(&mut conn, id, &description).await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "category.set_description",
        &id.to_string(),
        "ok",
        "",
    )
    .await;
    Ok(())
}

pub async fn set_hidden(pool: &SqlitePool, actor_id: i64, id: i64, hidden: bool) -> Result<()> {
    let mut conn = pool.acquire().await?;
    CategoryRepo::require(&mut conn, id).await?;
    CategoryRepo::set_hidden(&mut conn, id, hidden).await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        if hidden {
            "category.hide"
        } else {
            "category.show"
        },
        &id.to_string(),
        "ok",
        "",
    )
    .await;
    Ok(())
}

/// Set or clear a category banner. `None` clears it, so the category falls
/// back to the instance-wide banner. The file_id is a Telegram reference;
/// no file bytes touch the server.
pub async fn set_banner(
    pool: &SqlitePool,
    actor_id: i64,
    id: i64,
    file_id: Option<&str>,
) -> Result<()> {
    let mut conn = pool.acquire().await?;
    CategoryRepo::require(&mut conn, id).await?;
    CategoryRepo::set_banner(&mut conn, id, file_id).await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        if file_id.is_some() {
            "category.set_banner"
        } else {
            "category.clear_banner"
        },
        &id.to_string(),
        "ok",
        "",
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
    CategoryRepo::require(&mut conn, id).await?;
    CategoryRepo::set_icon(&mut conn, id, icon_emoji_id).await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "category.set_icon",
        &id.to_string(),
        "ok",
        "",
    )
    .await;
    Ok(())
}

/// Change the parent category. Rejects cycles: the new parent must not be the
/// category itself or one of its descendants.
pub async fn move_to(
    pool: &SqlitePool,
    actor_id: i64,
    id: i64,
    new_parent: Option<i64>,
) -> Result<()> {
    let mut conn = pool.acquire().await?;
    let category = CategoryRepo::require(&mut conn, id).await?;
    if let Some(parent_id) = new_parent {
        if parent_id == id {
            return Err(AppError::Conflict(
                "a category cannot be its own parent".into(),
            ));
        }
        CategoryRepo::require(&mut conn, parent_id).await?;
        if CategoryRepo::is_same_or_descendant(&mut conn, parent_id, id).await? {
            return Err(AppError::Conflict(
                "cannot move a category into its own subtree (cycle)".into(),
            ));
        }
    }
    CategoryRepo::set_parent(&mut conn, id, new_parent).await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "category.move",
        &id.to_string(),
        "ok",
        &format!("{} -> {:?}", category.name, new_parent),
    )
    .await;
    Ok(())
}

/// Preview of what deleting a category would affect.
#[derive(Debug, Clone, Copy)]
pub struct DeletePreview {
    pub children: i64,
    pub material_links: i64,
}

pub async fn delete_preview(pool: &SqlitePool, id: i64) -> Result<DeletePreview> {
    let mut conn = pool.acquire().await?;
    CategoryRepo::require(&mut conn, id).await?;
    let children = CategoryRepo::count_children(&mut conn, Some(id), true).await?;
    let material_links = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM material_categories WHERE category_id = ?1",
    )
    .bind(id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(DeletePreview {
        children,
        material_links,
    })
}

/// Delete a category. Children are re-parented to the deleted category's
/// parent; material links are removed but MATERIALS ARE NEVER DELETED.
/// When the category has children or linked materials, `confirm` must be true.
pub async fn delete(pool: &SqlitePool, actor_id: i64, id: i64, confirm: bool) -> Result<()> {
    let preview = delete_preview(pool, id).await?;
    if (preview.children > 0 || preview.material_links > 0) && !confirm {
        return Err(AppError::Conflict(format!(
            "category has {} child(ren) and {} material link(s); explicit confirmation required",
            preview.children, preview.material_links
        )));
    }
    let mut conn = pool.acquire().await?;
    let mut tx = conn.begin().await?;
    let category = CategoryRepo::require(&mut tx, id).await?;
    CategoryRepo::reparent_children(&mut tx, id, category.parent_id).await?;
    CategoryRepo::delete(&mut tx, id).await?;
    tx.commit().await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "category.delete",
        &id.to_string(),
        "ok",
        &category.name,
    )
    .await;
    Ok(())
}

/// Move a category up/down among its siblings. Positions are normalized to
/// 10, 20, 30, ... afterwards.
pub async fn reorder(
    pool: &SqlitePool,
    actor_id: i64,
    id: i64,
    direction: MoveDirection,
) -> Result<()> {
    let mut conn = pool.acquire().await?;
    let mut tx = conn.begin().await?;
    let category = CategoryRepo::require(&mut tx, id).await?;
    let siblings = CategoryRepo::list_children(&mut tx, category.parent_id, true, 1000, 0).await?;
    let ids: Vec<i64> = siblings.iter().map(|c| c.id).collect();
    let Some(ordered) = reordered_ids(&ids, id, direction) else {
        // Already at the edge: nothing to do.
        tx.commit().await?;
        return Ok(());
    };
    for (idx, cat_id) in ordered.iter().enumerate() {
        CategoryRepo::set_position(&mut tx, *cat_id, (idx as i64 + 1) * 10).await?;
    }
    tx.commit().await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "category.reorder",
        &id.to_string(),
        "ok",
        "",
    )
    .await;
    Ok(())
}

pub async fn admin_list(pool: &SqlitePool) -> Result<Vec<CategoryAdminView>> {
    let mut conn = pool.acquire().await?;
    CategoryRepo::list_admin_views(&mut conn).await
}
