//! Material management (admin) and download recording.

use sqlx::{Acquire, SqliteConnection, SqlitePool};

use crate::database::repositories::categories::CategoryRepo;
use crate::database::repositories::materials::{MaterialRepo, NewMaterial, NewMediaFile};
use crate::database::repositories::statuses::StatusRepo;
use crate::domain::{Material, MediaFile};
use crate::error::{AppError, Result};
use crate::services::catalog::{self, Page};

pub const MAX_FILES_PER_MATERIAL: usize = 10;
pub const MAX_TAGS_PER_MATERIAL: usize = 20;

/// A file attached during the admin dialog (telegram file references only).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DraftFile {
    pub file_id: String,
    pub file_unique_id: String,
    pub file_name: Option<String>,
    pub mime_type: Option<String>,
    pub size_bytes: Option<i64>,
    pub kind: String,
}

/// Draft of a material being assembled in the admin dialog.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct MaterialDraft {
    pub category_ids: Vec<i64>,
    pub files: Vec<DraftFile>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub version: Option<String>,
    pub status_id: Option<i64>,
    pub tags: Vec<String>,
}

/// Full material aggregate for the admin edit screen.
#[derive(Debug, Clone)]
pub struct MaterialFull {
    pub material: Material,
    pub category_ids: Vec<i64>,
    pub files: Vec<MediaFile>,
    pub tag_names: Vec<String>,
}

pub async fn get_full(pool: &SqlitePool, id: i64) -> Result<MaterialFull> {
    let mut conn = pool.acquire().await?;
    let material = MaterialRepo::require(&mut conn, id).await?;
    let category_ids = MaterialRepo::list_category_ids(&mut conn, id).await?;
    let files = MaterialRepo::list_files(&mut conn, id).await?;
    let tag_names = MaterialRepo::list_tag_names(&mut conn, id).await?;
    Ok(MaterialFull {
        material,
        category_ids,
        files,
        tag_names,
    })
}

fn validate_title(title: &str) -> Result<String> {
    let trimmed = title.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 200 {
        return Err(AppError::validation("title must be 1..=200 characters"));
    }
    Ok(trimmed.to_string())
}

fn validate_description(description: &str) -> Result<String> {
    let trimmed = description.trim();
    // Empty descriptions are allowed: a material's payload can be its files
    // or its title alone (e.g. importer drafts of attachment-only posts).
    if trimmed.chars().count() > 4000 {
        return Err(AppError::validation(
            "description must be at most 4000 characters",
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_version(version: Option<&str>) -> Result<Option<String>> {
    match version.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) if v.chars().count() > 60 => {
            Err(AppError::validation("version is too long (max 60)"))
        }
        Some(v) => Ok(Some(v.to_string())),
        None => Ok(None),
    }
}

fn validate_tags(tags: &[String]) -> Result<Vec<String>> {
    if tags.len() > MAX_TAGS_PER_MATERIAL {
        return Err(AppError::validation(format!(
            "at most {MAX_TAGS_PER_MATERIAL} tags allowed"
        )));
    }
    let mut out = Vec::new();
    for tag in tags {
        let trimmed = tag.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.chars().count() > 40 {
            return Err(AppError::validation("tag is too long (max 40)"));
        }
        if !out.iter().any(|t: &String| t.eq_ignore_ascii_case(trimmed)) {
            out.push(trimmed.to_string());
        }
    }
    Ok(out)
}

async fn validate_categories(conn: &mut SqliteConnection, category_ids: &[i64]) -> Result<()> {
    if category_ids.is_empty() {
        return Err(AppError::validation("at least one category is required"));
    }
    for id in category_ids {
        CategoryRepo::require(conn, *id).await?;
    }
    Ok(())
}

/// Create a material from a completed draft (unpublished). All related rows
/// are written in one transaction.
pub async fn create(pool: &SqlitePool, actor_id: i64, draft: &MaterialDraft) -> Result<Material> {
    let mut conn = pool.acquire().await?;
    let mut tx = conn.begin().await?;
    let material = create_in_tx(&mut tx, actor_id, draft).await?;
    tx.commit().await?;
    drop(conn);

    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "material.create",
        &material.id.to_string(),
        "ok",
        &material.title,
    )
    .await;
    Ok(material)
}

/// Transaction-composable variant of [`create`]: the caller owns the
/// transaction, so the material can be written atomically together with
/// other rows (the importer persists its progress in the same commit).
/// Validation and the audit entry are the caller's responsibility here;
/// `create` wraps this with both.
pub async fn create_in_tx(
    conn: &mut SqliteConnection,
    actor_id: i64,
    draft: &MaterialDraft,
) -> Result<Material> {
    let _ = actor_id; // audit is written by the outer `create` wrapper
    let title = validate_title(draft.title.as_deref().unwrap_or(""))?;
    let description = validate_description(draft.description.as_deref().unwrap_or(""))?;
    let version = validate_version(draft.version.as_deref())?;
    let tags = validate_tags(&draft.tags)?;
    if draft.files.len() > MAX_FILES_PER_MATERIAL {
        return Err(AppError::validation(format!(
            "at most {MAX_FILES_PER_MATERIAL} files allowed"
        )));
    }

    validate_categories(conn, &draft.category_ids).await?;
    if let Some(status_id) = draft.status_id {
        StatusRepo::require(conn, status_id).await?;
    }

    let material = MaterialRepo::create(
        conn,
        NewMaterial {
            title: &title,
            description: &description,
            version: version.as_deref(),
            status_id: draft.status_id,
        },
    )
    .await?;
    MaterialRepo::set_categories(conn, material.id, &draft.category_ids).await?;
    for (idx, file) in draft.files.iter().enumerate() {
        MaterialRepo::add_file(
            conn,
            material.id,
            NewMediaFile {
                file_id: &file.file_id,
                file_unique_id: &file.file_unique_id,
                file_name: file.file_name.as_deref(),
                mime_type: file.mime_type.as_deref(),
                size_bytes: file.size_bytes,
                kind: &file.kind,
                position: idx as i64,
            },
        )
        .await?;
    }
    MaterialRepo::set_tags(conn, material.id, &tags).await?;
    catalog::rebuild_search_index(conn, material.id).await?;
    Ok(material)
}

pub async fn update_content(
    pool: &SqlitePool,
    actor_id: i64,
    id: i64,
    title: &str,
    description: &str,
    version: Option<&str>,
    status_id: Option<i64>,
) -> Result<()> {
    let title = validate_title(title)?;
    let description = validate_description(description)?;
    let version = validate_version(version)?;
    let mut conn = pool.acquire().await?;
    let mut tx = conn.begin().await?;
    MaterialRepo::require(&mut tx, id).await?;
    if let Some(status_id) = status_id {
        StatusRepo::require(&mut tx, status_id).await?;
    }
    MaterialRepo::update_content(
        &mut tx,
        id,
        &title,
        &description,
        version.as_deref(),
        status_id,
    )
    .await?;
    catalog::rebuild_search_index(&mut tx, id).await?;
    tx.commit().await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "material.update",
        &id.to_string(),
        "ok",
        &title,
    )
    .await;
    Ok(())
}

/// Change only the verification status of a material.
pub async fn set_status(
    pool: &SqlitePool,
    actor_id: i64,
    id: i64,
    status_id: Option<i64>,
) -> Result<()> {
    let mut conn = pool.acquire().await?;
    let material = MaterialRepo::require(&mut conn, id).await?;
    if let Some(status_id) = status_id {
        StatusRepo::require(&mut conn, status_id).await?;
    }
    MaterialRepo::update_content(
        &mut conn,
        id,
        &material.title,
        &material.description,
        material.version.as_deref(),
        status_id,
    )
    .await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "material.set_status",
        &id.to_string(),
        "ok",
        "",
    )
    .await;
    Ok(())
}

pub async fn set_categories(
    pool: &SqlitePool,
    actor_id: i64,
    id: i64,
    category_ids: &[i64],
) -> Result<()> {
    let mut conn = pool.acquire().await?;
    let mut tx = conn.begin().await?;
    MaterialRepo::require(&mut tx, id).await?;
    validate_categories(&mut tx, category_ids).await?;
    MaterialRepo::set_categories(&mut tx, id, category_ids).await?;
    catalog::rebuild_search_index(&mut tx, id).await?;
    tx.commit().await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "material.set_categories",
        &id.to_string(),
        "ok",
        "",
    )
    .await;
    Ok(())
}

/// Set the per-category status override for a material link.
pub async fn set_link_status(
    pool: &SqlitePool,
    actor_id: i64,
    material_id: i64,
    category_id: i64,
    status_id: Option<i64>,
) -> Result<()> {
    let mut conn = pool.acquire().await?;
    MaterialRepo::require(&mut conn, material_id).await?;
    CategoryRepo::require(&mut conn, category_id).await?;
    if let Some(status_id) = status_id {
        StatusRepo::require(&mut conn, status_id).await?;
    }
    MaterialRepo::set_link_status(&mut conn, material_id, category_id, status_id).await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "material.set_link_status",
        &material_id.to_string(),
        "ok",
        "",
    )
    .await;
    Ok(())
}

pub async fn add_file(
    pool: &SqlitePool,
    actor_id: i64,
    material_id: i64,
    file: &DraftFile,
) -> Result<MediaFile> {
    let mut conn = pool.acquire().await?;
    let mut tx = conn.begin().await?;
    MaterialRepo::require(&mut tx, material_id).await?;
    let existing = MaterialRepo::list_files(&mut tx, material_id).await?;
    if existing.len() >= MAX_FILES_PER_MATERIAL
        && !existing
            .iter()
            .any(|f| f.file_unique_id == file.file_unique_id)
    {
        return Err(AppError::validation(format!(
            "at most {MAX_FILES_PER_MATERIAL} files allowed"
        )));
    }
    let position = existing.len() as i64;
    let saved = MaterialRepo::add_file(
        &mut tx,
        material_id,
        NewMediaFile {
            file_id: &file.file_id,
            file_unique_id: &file.file_unique_id,
            file_name: file.file_name.as_deref(),
            mime_type: file.mime_type.as_deref(),
            size_bytes: file.size_bytes,
            kind: &file.kind,
            position,
        },
    )
    .await?;
    tx.commit().await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "material.add_file",
        &material_id.to_string(),
        "ok",
        "",
    )
    .await;
    Ok(saved)
}

pub async fn remove_file(
    pool: &SqlitePool,
    actor_id: i64,
    material_id: i64,
    file_id: i64,
) -> Result<()> {
    let mut conn = pool.acquire().await?;
    let file = MaterialRepo::get_file(&mut conn, file_id)
        .await?
        .ok_or_else(|| AppError::not_found(format!("file {file_id}")))?;
    if file.material_id != material_id {
        return Err(AppError::forbidden("file does not belong to this material"));
    }
    MaterialRepo::delete_file(&mut conn, file_id).await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "material.remove_file",
        &material_id.to_string(),
        "ok",
        "",
    )
    .await;
    Ok(())
}

/// Replace the telegram file behind an existing attachment, keeping the row
/// id and display position. The material's download counter is unchanged
/// (it counts sends of the material, not of a specific file revision).
pub async fn replace_file(
    pool: &SqlitePool,
    actor_id: i64,
    material_id: i64,
    file_id: i64,
    file: &DraftFile,
) -> Result<()> {
    let mut conn = pool.acquire().await?;
    let mut tx = conn.begin().await?;
    let existing = MaterialRepo::get_file(&mut tx, file_id)
        .await?
        .ok_or_else(|| AppError::not_found(format!("file {file_id}")))?;
    if existing.material_id != material_id {
        return Err(AppError::forbidden("file does not belong to this material"));
    }
    // The (material_id, file_unique_id) pair is unique: refuse to replace a
    // file with one that is already attached to this material as another row.
    let duplicates = MaterialRepo::list_files(&mut tx, material_id).await?;
    if duplicates
        .iter()
        .any(|f| f.id != file_id && f.file_unique_id == file.file_unique_id)
    {
        return Err(AppError::validation(
            "this file is already attached to the material",
        ));
    }
    MaterialRepo::replace_file(
        &mut tx,
        file_id,
        NewMediaFile {
            file_id: &file.file_id,
            file_unique_id: &file.file_unique_id,
            file_name: file.file_name.as_deref(),
            mime_type: file.mime_type.as_deref(),
            size_bytes: file.size_bytes,
            kind: &file.kind,
            position: existing.position,
        },
    )
    .await?;
    tx.commit().await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "material.replace_file",
        &material_id.to_string(),
        "ok",
        "",
    )
    .await;
    Ok(())
}

pub async fn set_tags(pool: &SqlitePool, actor_id: i64, id: i64, tags: &[String]) -> Result<()> {
    let tags = validate_tags(tags)?;
    let mut conn = pool.acquire().await?;
    let mut tx = conn.begin().await?;
    MaterialRepo::require(&mut tx, id).await?;
    MaterialRepo::set_tags(&mut tx, id, &tags).await?;
    catalog::rebuild_search_index(&mut tx, id).await?;
    tx.commit().await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "material.set_tags",
        &id.to_string(),
        "ok",
        "",
    )
    .await;
    Ok(())
}

/// Publish a material. Requires at least one category and some payload —
/// either a file or a non-empty description — so users never see an empty
/// card. Text-only materials (e.g. imported prompts without attachments)
/// are publishable: the card renders the description as an expandable quote.
pub async fn publish(pool: &SqlitePool, actor_id: i64, id: i64) -> Result<()> {
    let mut conn = pool.acquire().await?;
    let mut tx = conn.begin().await?;
    let material = MaterialRepo::require(&mut tx, id).await?;
    let categories = MaterialRepo::list_category_ids(&mut tx, id).await?;
    if categories.is_empty() {
        return Err(AppError::validation(
            "material needs at least one category before publishing",
        ));
    }
    let files = MaterialRepo::list_files(&mut tx, id).await?;
    if files.is_empty() && material.description.trim().is_empty() {
        return Err(AppError::validation(
            "material needs at least one file or a non-empty description before publishing",
        ));
    }
    MaterialRepo::set_published(&mut tx, id, true).await?;
    tx.commit().await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "material.publish",
        &id.to_string(),
        "ok",
        "",
    )
    .await;
    Ok(())
}

/// Hide a material (unpublish). It disappears from the catalog immediately,
/// including via stale buttons (visibility is re-checked on every access).
pub async fn unpublish(pool: &SqlitePool, actor_id: i64, id: i64) -> Result<()> {
    let mut conn = pool.acquire().await?;
    MaterialRepo::require(&mut conn, id).await?;
    MaterialRepo::set_published(&mut conn, id, false).await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "material.unpublish",
        &id.to_string(),
        "ok",
        "",
    )
    .await;
    Ok(())
}

pub async fn delete(pool: &SqlitePool, actor_id: i64, id: i64) -> Result<()> {
    let mut conn = pool.acquire().await?;
    MaterialRepo::require(&mut conn, id).await?;
    MaterialRepo::delete(&mut conn, id).await?;
    drop(conn);
    crate::services::audit::log_lossy(pool, actor_id, "material.delete", &id.to_string(), "ok", "")
        .await;
    Ok(())
}

/// Record that the bot successfully SENT a file of this material to a user.
/// Called only after the telegram send returned success.
///
/// Semantics: a "download" is a send by the bot, not a confirmed client-side
/// download.
pub async fn record_file_sent(
    pool: &SqlitePool,
    material_id: i64,
    media_file_id: i64,
    user_id: i64,
) -> Result<()> {
    let mut conn = pool.acquire().await?;
    let mut tx = conn.begin().await?;
    MaterialRepo::record_download(&mut tx, material_id, Some(media_file_id), user_id).await?;
    tx.commit().await?;
    Ok(())
}

/// Admin list with optional category/text filters.
pub async fn admin_list(
    pool: &SqlitePool,
    category_id: Option<i64>,
    query: Option<&str>,
    page_number: u32,
    per_page: i64,
) -> Result<(Vec<Material>, Page)> {
    let normalized = query.map(|q| catalog::escape_like(&catalog::normalize_query(q)));
    let mut conn = pool.acquire().await?;
    let total = MaterialRepo::count_admin(&mut conn, category_id, normalized.as_deref()).await?;
    let page = Page::new(page_number, per_page, total);
    let items = MaterialRepo::list_admin(
        &mut conn,
        category_id,
        normalized.as_deref(),
        page.per_page,
        page.offset(),
    )
    .await?;
    Ok((items, page))
}
