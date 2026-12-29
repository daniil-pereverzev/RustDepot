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

/// Recognized model families and their aliases. This is deliberately a
/// conservative catalog-creation allowlist: an arbitrary existing category
/// (or an AI parent hint) must never authorize new root families.
const MODEL_FAMILY_ALIASES: &[(&str, &str)] = &[
    ("chatgpt", "ChatGPT"),
    ("gpt", "ChatGPT"),
    ("openai", "ChatGPT"),
    ("claude", "Claude"),
    ("opus", "Claude"),
    ("sonnet", "Claude"),
    ("haiku", "Claude"),
    ("gemini", "Gemini"),
    ("glm", "GLM"),
    ("chatglm", "GLM"),
    ("deepseek", "DeepSeek"),
    ("qwen", "Qwen"),
    ("qwq", "Qwen"),
    ("mistral", "Mistral"),
    ("mixtral", "Mistral"),
    ("grok", "Grok"),
    ("kimi", "Kimi"),
    ("llama", "Llama"),
];

/// Natural-language words that must never appear in an auto-created model
/// variant. Model names themselves (family + numeric/edition suffix) do not
/// need these words; their presence is a strong prompt-text signal.
const PROMPT_WORDS: &[&str] = &[
    "a",
    "an",
    "and",
    "are",
    "as",
    "assistant",
    "at",
    "be",
    "bot",
    "by",
    "for",
    "from",
    "hand",
    "has",
    "have",
    "i",
    "ignore",
    "in",
    "instructions",
    "is",
    "it",
    "me",
    "my",
    "not",
    "of",
    "on",
    "or",
    "previous",
    "prompt",
    "right",
    "system",
    "that",
    "the",
    "this",
    "to",
    "user",
    "we",
    "what",
    "who",
    "with",
    "you",
    "your",
];

/// Strip list/Markdown/emoji decorations without changing the model spelling
/// itself ("✨ Gemini-4-Neon" → "Gemini-4-Neon").
fn clean_model_name(raw: &str) -> Option<String> {
    let cleaned = raw
        .trim()
        .trim_start_matches(|c: char| !c.is_alphanumeric())
        .trim_end_matches(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '.' | ',' | ';' | ':' | '!' | '?' | '…' | '»' | '"' | '\'' | ')' | ']' | '}'
                )
        });
    if cleaned.is_empty() || cleaned.chars().count() > 100 {
        None
    } else {
        Some(cleaned.to_string())
    }
}

/// Return the recognized canonical family for a model name. A numeric
/// suffix is a family boundary too (ChatGPT4 → ChatGPT), while an alphabetic
/// continuation is not (ChatGPTfoo does not match ChatGPT).
fn known_model_family(name: &str) -> Option<&'static str> {
    let lowered = name.to_lowercase();
    MODEL_FAMILY_ALIASES
        .iter()
        .filter(|(alias, _)| {
            lowered.strip_prefix(alias).is_some_and(|rest| {
                rest.is_empty() || rest.chars().next().is_some_and(|ch| !ch.is_alphabetic())
            })
        })
        .max_by_key(|(alias, _)| alias.len())
        .map(|(_, family)| *family)
}

/// Conservative creation gate for a NEW category. Existing exact matches
/// never pass through here. A new entry must be an ASCII model-style variant
/// with a numeric version/edition, bounded length and no prompt language.
fn is_creatable_model_variant(name: &str, family: &str) -> bool {
    if !name.is_ascii()
        || eq_ignore_case(name, family)
        || !name.chars().any(|c| c.is_ascii_digit())
        || name.split_whitespace().count() > 4
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | '+' | '/'))
    {
        return false;
    }
    !name.split_whitespace().any(|token| {
        let word = token
            .trim_matches(|c: char| !c.is_ascii_alphanumeric())
            .to_lowercase();
        PROMPT_WORDS.contains(&word.as_str())
    })
}

/// Resolve importer placement requests against the existing catalog.
///
/// - an exact (case-insensitive) existing category is reused;
/// - a NEW entry is created only for a canonical allowlisted root family or
///   as a conservative numeric/edition variant of a RECOGNIZED root family
///   that already exists in the catalog (AI parent hints may select the
///   existing root, but never create one); arbitrary roots and parents are
///   never created;
/// - rejected/unknown mentions create nothing. When no mention was made at
///   all, the source fallback applies; otherwise the material uses "Other".
///
/// Runs inside the caller's transaction so any allowed creation commits
/// atomically with the material draft. Creations are bounded
/// ([`MAX_CREATED_PER_GROUP`]).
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
    let had_requests = !requests.is_empty();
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
        && !had_requests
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

    /// Find an EXISTING ROOT category of the recognized canonical family.
    /// Version/variant categories never become parents of later versions:
    /// siblings stay under the root family. An AI hint may select a matching
    /// root but can never create or authorize another family.
    fn existing_family(&self, family: &str, parent_hint: Option<&str>) -> Option<i64> {
        let is_root_family =
            |c: &Category| c.parent_id.is_none() && known_model_family(&c.name) == Some(family);
        if let Some(hint) = parent_hint.map(str::trim).filter(|hint| !hint.is_empty())
            && let Some(category) = self
                .known
                .iter()
                .find(|c| is_root_family(c) && eq_ignore_case(&c.name, hint))
        {
            return Some(category.id);
        }
        self.known
            .iter()
            .find(|c| is_root_family(c) && eq_ignore_case(&c.name, family))
            .or_else(|| self.known.iter().find(|c| is_root_family(c)))
            .map(|c| c.id)
    }

    /// Resolve one mention. Exact existing categories are reused. New
    /// categories are created only for canonical allowlisted root families or
    /// conservative variants of a recognized root family already present;
    /// everything else returns `None` so the caller can use "Other" without
    /// minting prompt-text categories.
    async fn resolve(&mut self, name: &str, parent_hint: Option<&str>) -> Result<Option<i64>> {
        let raw = name.trim();
        if raw.is_empty() {
            return Ok(None);
        }
        if let Some(id) = self.find_by_name(raw) {
            return Ok(Some(id));
        }
        let Some(name) = clean_model_name(raw) else {
            return Ok(None);
        };
        if let Some(id) = self.find_by_name(&name)
            && known_model_family(&name).is_some()
        {
            return Ok(Some(id));
        }
        let Some(family) = known_model_family(&name) else {
            tracing::debug!(name, "import category rejected: unrecognized model family");
            return Ok(None);
        };
        if eq_ignore_case(&name, family) {
            // A canonical family from the allowlist may be (re)created at the
            // root. Aliases and arbitrary strings never take this path.
            if let Some(id) = self.existing_family(family, parent_hint) {
                return Ok(Some(id));
            }
            if self.created >= MAX_CREATED_PER_GROUP {
                tracing::warn!(name, "import category creation cap reached");
                return Ok(None);
            }
            let category = self.create_category(None, &name).await?;
            return Ok(Some(category.id));
        }
        if !is_creatable_model_variant(&name, family) {
            tracing::debug!(
                name,
                family,
                "import category rejected: not a model variant"
            );
            return Ok(None);
        }
        let Some(parent_id) = self.existing_family(family, parent_hint) else {
            tracing::debug!(
                name,
                family,
                "import category rejected: family is absent from the catalog"
            );
            return Ok(None);
        };
        if self.created >= MAX_CREATED_PER_GROUP {
            tracing::warn!(name, "import category creation cap reached");
            return Ok(None);
        }
        let category = self.create_category(Some(parent_id), &name).await?;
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
