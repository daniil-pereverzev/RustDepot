//! Category management: creation, editing, safe deletion, reordering.
//! Cycle prevention is enforced here (never in handlers).

use sqlx::{Acquire, SqliteConnection, SqlitePool};

use crate::database::repositories::categories::CategoryRepo;
use crate::domain::importer::{
    CategoryProposal, OTHER_CATEGORY_ALIASES, OTHER_CATEGORY_NAMES, cap_chars, eq_ignore_case,
    pick_localized,
};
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

// ----- importer catalog resolution (tx-composable, called by the pipeline) -----

/// Maximum new categories one import group may create (spam bound).
const MAX_CREATED_PER_GROUP: usize = 10;

/// Resolve the importer's catalog placement requests against the existing
/// catalog, CREATING missing entries so unstructured material is never
/// dropped for lack of a pre-existing category:
///
/// - an exact (case-insensitive) name match is reused;
/// - otherwise the entry is created under the requested parent family
///   (a missing family is created one level, at the root or under its own
///   prefix family), or under the longest existing category whose name is
///   a word-boundary prefix of the mention ("Gemini 4 Neon" → child of
///   "Gemini"), or at the root when no family matches;
/// - when nothing was requested or resolved, the source's fallback category
///   applies, else the "Other" category (found by alias, created localized
///   when absent).
///
/// Runs inside the caller's transaction so category creation commits
/// atomically with the material draft. Creations are bounded
/// ([`MAX_CREATED_PER_GROUP`]) so a spammy source cannot flood the catalog.
pub async fn resolve_import_categories(
    conn: &mut SqliteConnection,
    requests: &[CategoryProposal],
    fallback_category_id: Option<i64>,
    locale: &str,
) -> Result<Vec<i64>> {
    let known = CategoryRepo::list_all(conn).await?;
    let mut resolver = ImportResolver {
        conn,
        known,
        created: 0,
    };
    let mut ids: Vec<i64> = Vec::new();
    for request in requests {
        if let Some(id) = resolver
            .resolve(&request.name, request.parent.as_deref())
            .await?
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    if ids.is_empty()
        && let Some(fallback) = fallback_category_id
    {
        if resolver.known.iter().any(|c| c.id == fallback) {
            ids.push(fallback);
        } else {
            tracing::warn!(fallback, "import fallback category no longer exists");
        }
    }
    if ids.is_empty() {
        ids.push(resolver.other_category(locale).await?);
    }
    Ok(ids)
}

struct ImportResolver<'a> {
    conn: &'a mut SqliteConnection,
    /// Mirror of the categories table, updated with every creation so
    /// later requests in the same group see earlier ones.
    known: Vec<Category>,
    created: usize,
}

impl ImportResolver<'_> {
    fn find_by_name(&self, name: &str) -> Option<i64> {
        self.known
            .iter()
            .find(|c| eq_ignore_case(&c.name, name))
            .map(|c| c.id)
    }

    /// Longest existing category whose name is a word-boundary prefix of
    /// the mention (case-insensitive): "gemini 4 neon" → "Gemini", while
    /// "chatgpt4" does NOT nest under "ChatGPT" (no boundary).
    fn family_prefix(&self, name: &str) -> Option<i64> {
        let lowered = name.to_lowercase();
        self.known
            .iter()
            .filter(|c| {
                let candidate = c.name.to_lowercase();
                lowered.len() > candidate.len()
                    && lowered.starts_with(&candidate)
                    && lowered[candidate.len()..]
                        .chars()
                        .next()
                        .is_some_and(|ch| !ch.is_alphanumeric())
            })
            .max_by_key(|c| c.name.chars().count())
            .map(|c| c.id)
    }

    /// Resolve one mention: reuse an exact match, else create the entry
    /// under the hinted family (itself resolved one level), the prefix
    /// family, or the root.
    async fn resolve(&mut self, name: &str, parent_hint: Option<&str>) -> Result<Option<i64>> {
        let name = name.trim();
        if name.is_empty() {
            return Ok(None);
        }
        if let Some(id) = self.find_by_name(name) {
            return Ok(Some(id));
        }
        if self.created >= MAX_CREATED_PER_GROUP {
            tracing::warn!(name, "import category creation cap reached");
            return Ok(None);
        }
        let mut parent_id = match parent_hint.map(str::trim).filter(|h| !h.is_empty()) {
            Some(hint) => self.resolve_family(hint).await?,
            None => None,
        };
        if parent_id.is_none() {
            parent_id = self.family_prefix(name);
        }
        let category = self.create_category(parent_id, name).await?;
        Ok(Some(category.id))
    }

    /// Resolve a parent family mention one level: exact match, else create
    /// it at the root or under its own prefix family. Proposals carry a
    /// single parent name, so no deeper chains are possible.
    async fn resolve_family(&mut self, name: &str) -> Result<Option<i64>> {
        let name = name.trim();
        if name.is_empty() {
            return Ok(None);
        }
        if let Some(id) = self.find_by_name(name) {
            return Ok(Some(id));
        }
        if self.created >= MAX_CREATED_PER_GROUP {
            tracing::warn!(name, "import category creation cap reached");
            return Ok(None);
        }
        let parent_id = self.family_prefix(name);
        let category = self.create_category(parent_id, name).await?;
        Ok(Some(category.id))
    }

    async fn create_category(&mut self, parent_id: Option<i64>, name: &str) -> Result<Category> {
        let name = validate_name(&cap_chars(name, 100))?;
        let position = CategoryRepo::max_sibling_position(self.conn, parent_id).await? + 10;
        match CategoryRepo::create(self.conn, parent_id, &name, "", position).await {
            Ok(category) => {
                let icons = super::emoji::design_icons(self.conn).await?;
                super::emoji::apply_category_default(self.conn, &icons, &category).await?;
                let category = CategoryRepo::require(self.conn, category.id).await?;
                self.known.push(category.clone());
                self.created += 1;
                tracing::info!(
                    category_id = category.id,
                    parent_id,
                    name = %category.name,
                    "import created a missing catalog category"
                );
                Ok(category)
            }
            Err(err) => {
                // Unique index on (parent_id, name): a concurrent run may
                // have created the same entry first — reuse it if present.
                self.known = CategoryRepo::list_all(self.conn).await?;
                if let Some(existing) = self
                    .known
                    .iter()
                    .find(|c| c.parent_id == parent_id && eq_ignore_case(&c.name, &name))
                {
                    return Ok(existing.clone());
                }
                Err(err)
            }
        }
    }

    /// The "Other" catch-all category: an existing alias match (root
    /// preferred), else a localized creation.
    async fn other_category(&mut self, locale: &str) -> Result<i64> {
        let is_other = |c: &Category| {
            OTHER_CATEGORY_ALIASES
                .iter()
                .any(|alias| eq_ignore_case(alias, &c.name))
        };
        let existing = self
            .known
            .iter()
            .find(|c| c.parent_id.is_none() && is_other(c))
            .or_else(|| self.known.iter().find(|c| is_other(c)))
            .map(|c| c.id);
        if let Some(id) = existing {
            return Ok(id);
        }
        let name = pick_localized(locale, &OTHER_CATEGORY_NAMES);
        let category = self.create_category(None, name).await?;
        Ok(category.id)
    }
}
