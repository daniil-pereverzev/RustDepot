//! Materials, category links, attached files and tags.
//!
//! Visibility rule (user-facing catalog): a material is visible when it is
//! published AND linked to at least one non-hidden category. The rule is
//! enforced in SQL here so no caller can accidentally leak hidden materials.

use sqlx::SqliteConnection;

use crate::domain::{Material, MaterialCategoryLink, MediaFile, now_unix};
use crate::error::{AppError, Result};

/// SQL fragment: material `m` has at least one visible category link.
const VISIBLE_LINK: &str = "EXISTS (\
     SELECT 1 FROM material_categories mc \
     JOIN categories c ON c.id = mc.category_id \
     WHERE mc.material_id = m.id AND c.is_hidden = 0\
 )";

#[derive(Debug, Clone)]
pub struct NewMaterial<'a> {
    pub title: &'a str,
    pub description: &'a str,
    pub version: Option<&'a str>,
    pub status_id: Option<i64>,
}

/// Wrap a dynamically assembled query string after a manual injection audit.
///
/// Audit (kept current with every change to dynamic SQL in this module):
/// every dynamic query here is assembled exclusively from constant fragments
/// (string literals and module-level `const`s); all user-controlled values
/// reach the database only through `.bind()` parameters. No user input is
/// ever interpolated into the SQL text, so `AssertSqlSafe` is justified.
fn audited(sql: String) -> sqlx::AssertSqlSafe<String> {
    sqlx::AssertSqlSafe(sql)
}

#[derive(Debug, Clone)]
pub struct NewMediaFile<'a> {
    pub file_id: &'a str,
    pub file_unique_id: &'a str,
    pub file_name: Option<&'a str>,
    pub mime_type: Option<&'a str>,
    pub size_bytes: Option<i64>,
    pub kind: &'a str,
    pub position: i64,
}

pub struct MaterialRepo;

impl MaterialRepo {
    pub async fn create(conn: &mut SqliteConnection, new: NewMaterial<'_>) -> Result<Material> {
        let now = now_unix();
        let id = sqlx::query_scalar::<_, i64>(
            "INSERT INTO materials \
                 (title, description, version, status_id, is_published, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, 0, ?5, ?5) RETURNING id",
        )
        .bind(new.title)
        .bind(new.description)
        .bind(new.version)
        .bind(new.status_id)
        .bind(now)
        .fetch_one(&mut *conn)
        .await?;
        Self::require(conn, id).await
    }

    pub async fn get(conn: &mut SqliteConnection, id: i64) -> Result<Option<Material>> {
        Ok(
            sqlx::query_as::<_, Material>("SELECT * FROM materials WHERE id = ?1")
                .bind(id)
                .fetch_optional(&mut *conn)
                .await?,
        )
    }

    pub async fn require(conn: &mut SqliteConnection, id: i64) -> Result<Material> {
        Self::get(conn, id)
            .await?
            .ok_or_else(|| AppError::not_found(format!("material {id}")))
    }

    pub async fn update_content(
        conn: &mut SqliteConnection,
        id: i64,
        title: &str,
        description: &str,
        version: Option<&str>,
        status_id: Option<i64>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE materials SET title = ?2, description = ?3, version = ?4, status_id = ?5, \
             updated_at = ?6 WHERE id = ?1",
        )
        .bind(id)
        .bind(title)
        .bind(description)
        .bind(version)
        .bind(status_id)
        .bind(now_unix())
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    pub async fn set_published(
        conn: &mut SqliteConnection,
        id: i64,
        published: bool,
    ) -> Result<()> {
        let now = now_unix();
        // published_at is set on first publication and kept afterwards.
        sqlx::query(
            "UPDATE materials SET is_published = ?2, \
             published_at = CASE WHEN ?2 = 1 AND published_at IS NULL THEN ?3 ELSE published_at END, \
             updated_at = ?3 WHERE id = ?1",
        )
        .bind(id)
        .bind(published)
        .bind(now)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    pub async fn set_search_index(conn: &mut SqliteConnection, id: i64, index: &str) -> Result<()> {
        sqlx::query("UPDATE materials SET search_index = ?2 WHERE id = ?1")
            .bind(id)
            .bind(index)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// Store the importer's content fingerprint on a material (migration
    /// 0007). Written inside the import group's commit transaction; hand-
    /// created materials keep the empty default and never match lookups.
    pub async fn set_content_fingerprint(
        conn: &mut SqliteConnection,
        id: i64,
        fingerprint: &str,
    ) -> Result<()> {
        sqlx::query("UPDATE materials SET content_fingerprint = ?2 WHERE id = ?1")
            .bind(id)
            .bind(fingerprint)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// Find a material by its importer content fingerprint (cross-source
    /// deduplication). The empty fingerprint never matches: hand-created
    /// materials and pre-0007 rows keep the default ''.
    pub async fn find_id_by_fingerprint(
        conn: &mut SqliteConnection,
        fingerprint: &str,
    ) -> Result<Option<i64>> {
        Ok(sqlx::query_scalar::<_, i64>(
            "SELECT id FROM materials WHERE content_fingerprint = ?1 AND content_fingerprint != '' \
             ORDER BY id LIMIT 1",
        )
        .bind(fingerprint)
        .fetch_optional(&mut *conn)
        .await?)
    }

    pub async fn delete(conn: &mut SqliteConnection, id: i64) -> Result<()> {
        sqlx::query("DELETE FROM materials WHERE id = ?1")
            .bind(id)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    // ----- category links -----

    pub async fn set_categories(
        conn: &mut SqliteConnection,
        material_id: i64,
        category_ids: &[i64],
    ) -> Result<()> {
        sqlx::query("DELETE FROM material_categories WHERE material_id = ?1")
            .bind(material_id)
            .execute(&mut *conn)
            .await?;
        for category_id in category_ids {
            Self::add_category_link(conn, material_id, *category_id, None).await?;
        }
        Ok(())
    }

    pub async fn add_category_link(
        conn: &mut SqliteConnection,
        material_id: i64,
        category_id: i64,
        status_id: Option<i64>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO material_categories (material_id, category_id, status_id) \
             VALUES (?1, ?2, ?3) \
             ON CONFLICT (material_id, category_id) DO NOTHING",
        )
        .bind(material_id)
        .bind(category_id)
        .bind(status_id)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    pub async fn remove_category_link(
        conn: &mut SqliteConnection,
        material_id: i64,
        category_id: i64,
    ) -> Result<()> {
        sqlx::query("DELETE FROM material_categories WHERE material_id = ?1 AND category_id = ?2")
            .bind(material_id)
            .bind(category_id)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    pub async fn set_link_status(
        conn: &mut SqliteConnection,
        material_id: i64,
        category_id: i64,
        status_id: Option<i64>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE material_categories SET status_id = ?3 \
             WHERE material_id = ?1 AND category_id = ?2",
        )
        .bind(material_id)
        .bind(category_id)
        .bind(status_id)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    pub async fn list_links(
        conn: &mut SqliteConnection,
        material_id: i64,
    ) -> Result<Vec<MaterialCategoryLink>> {
        Ok(sqlx::query_as::<_, MaterialCategoryLink>(
            "SELECT * FROM material_categories WHERE material_id = ?1 ORDER BY category_id",
        )
        .bind(material_id)
        .fetch_all(&mut *conn)
        .await?)
    }

    pub async fn list_category_ids(
        conn: &mut SqliteConnection,
        material_id: i64,
    ) -> Result<Vec<i64>> {
        Ok(sqlx::query_scalar::<_, i64>(
            "SELECT category_id FROM material_categories WHERE material_id = ?1 ORDER BY category_id",
        )
        .bind(material_id)
        .fetch_all(&mut *conn)
        .await?)
    }

    pub async fn list_category_names(
        conn: &mut SqliteConnection,
        material_id: i64,
    ) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar::<_, String>(
            "SELECT c.name FROM material_categories mc \
             JOIN categories c ON c.id = mc.category_id \
             WHERE mc.material_id = ?1 ORDER BY c.position, c.id",
        )
        .bind(material_id)
        .fetch_all(&mut *conn)
        .await?)
    }

    // ----- files -----

    /// Attach a file. Idempotent per (material, file_unique_id): re-adding the
    /// same telegram file returns the existing row.
    pub async fn add_file(
        conn: &mut SqliteConnection,
        material_id: i64,
        new: NewMediaFile<'_>,
    ) -> Result<MediaFile> {
        sqlx::query(
            "INSERT INTO media_files \
                 (material_id, file_id, file_unique_id, file_name, mime_type, size_bytes, kind, position, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
             ON CONFLICT (material_id, file_unique_id) DO NOTHING",
        )
        .bind(material_id)
        .bind(new.file_id)
        .bind(new.file_unique_id)
        .bind(new.file_name)
        .bind(new.mime_type)
        .bind(new.size_bytes)
        .bind(new.kind)
        .bind(new.position)
        .bind(now_unix())
        .execute(&mut *conn)
        .await?;
        sqlx::query_as::<_, MediaFile>(
            "SELECT * FROM media_files WHERE material_id = ?1 AND file_unique_id = ?2",
        )
        .bind(material_id)
        .bind(new.file_unique_id)
        .fetch_one(&mut *conn)
        .await
        .map_err(Into::into)
    }

    pub async fn list_files(
        conn: &mut SqliteConnection,
        material_id: i64,
    ) -> Result<Vec<MediaFile>> {
        Ok(sqlx::query_as::<_, MediaFile>(
            "SELECT * FROM media_files WHERE material_id = ?1 ORDER BY position, id",
        )
        .bind(material_id)
        .fetch_all(&mut *conn)
        .await?)
    }

    pub async fn get_file(conn: &mut SqliteConnection, file_id: i64) -> Result<Option<MediaFile>> {
        Ok(
            sqlx::query_as::<_, MediaFile>("SELECT * FROM media_files WHERE id = ?1")
                .bind(file_id)
                .fetch_optional(&mut *conn)
                .await?,
        )
    }

    /// Replace the telegram file behind an existing media_files row, keeping
    /// its id and position (used by the admin "replace file" action).
    pub async fn replace_file(
        conn: &mut SqliteConnection,
        file_id: i64,
        new: NewMediaFile<'_>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE media_files SET file_id = ?2, file_unique_id = ?3, file_name = ?4, \
             mime_type = ?5, size_bytes = ?6, kind = ?7 WHERE id = ?1",
        )
        .bind(file_id)
        .bind(new.file_id)
        .bind(new.file_unique_id)
        .bind(new.file_name)
        .bind(new.mime_type)
        .bind(new.size_bytes)
        .bind(new.kind)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    pub async fn delete_file(conn: &mut SqliteConnection, file_id: i64) -> Result<()> {
        sqlx::query("DELETE FROM media_files WHERE id = ?1")
            .bind(file_id)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    pub async fn set_file_position(
        conn: &mut SqliteConnection,
        file_id: i64,
        position: i64,
    ) -> Result<()> {
        sqlx::query("UPDATE media_files SET position = ?2 WHERE id = ?1")
            .bind(file_id)
            .bind(position)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    // ----- tags -----

    /// Replace the tag set of a material. Tags are created on demand,
    /// matched case-insensitively.
    pub async fn set_tags(
        conn: &mut SqliteConnection,
        material_id: i64,
        tag_names: &[String],
    ) -> Result<()> {
        sqlx::query("DELETE FROM material_tags WHERE material_id = ?1")
            .bind(material_id)
            .execute(&mut *conn)
            .await?;
        for name in tag_names {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                continue;
            }
            sqlx::query("INSERT INTO tags (name) VALUES (?1) ON CONFLICT (name) DO NOTHING")
                .bind(trimmed)
                .execute(&mut *conn)
                .await?;
            sqlx::query(
                "INSERT INTO material_tags (material_id, tag_id) \
                 SELECT ?1, id FROM tags WHERE name = ?2 COLLATE NOCASE \
                 ON CONFLICT DO NOTHING",
            )
            .bind(material_id)
            .bind(trimmed)
            .execute(&mut *conn)
            .await?;
        }
        Ok(())
    }

    pub async fn list_tag_names(
        conn: &mut SqliteConnection,
        material_id: i64,
    ) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar::<_, String>(
            "SELECT t.name FROM material_tags mt JOIN tags t ON t.id = mt.tag_id \
             WHERE mt.material_id = ?1 ORDER BY t.name",
        )
        .bind(material_id)
        .fetch_all(&mut *conn)
        .await?)
    }

    // ----- downloads -----

    /// Record that the bot SENT a file to a user. Increments the material
    /// counter and appends an event row. Must run inside the caller's
    /// transaction together with the successful send bookkeeping.
    ///
    /// Semantics: a "download" is a successful send by the bot, NOT a
    /// confirmed client-side download.
    pub async fn record_download(
        conn: &mut SqliteConnection,
        material_id: i64,
        media_file_id: Option<i64>,
        user_id: i64,
    ) -> Result<()> {
        sqlx::query("UPDATE materials SET downloads = downloads + 1 WHERE id = ?1")
            .bind(material_id)
            .execute(&mut *conn)
            .await?;
        sqlx::query(
            "INSERT INTO download_events (material_id, media_file_id, user_id, sent_at) \
             VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(material_id)
        .bind(media_file_id)
        .bind(user_id)
        .bind(now_unix())
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    // ----- user-facing catalog queries (visibility enforced) -----

    /// Published materials linked to `category_id` (the category itself is
    /// expected to be visible; the service checks that before browsing).
    pub async fn list_by_category(
        conn: &mut SqliteConnection,
        category_id: i64,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Material>> {
        Ok(sqlx::query_as::<_, Material>(
            "SELECT m.* FROM materials m \
             JOIN material_categories mc ON mc.material_id = m.id AND mc.category_id = ?1 \
             WHERE m.is_published = 1 \
             ORDER BY m.published_at DESC, m.id DESC LIMIT ?2 OFFSET ?3",
        )
        .bind(category_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(&mut *conn)
        .await?)
    }

    pub async fn count_by_category(conn: &mut SqliteConnection, category_id: i64) -> Result<i64> {
        Ok(sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM materials m \
             JOIN material_categories mc ON mc.material_id = m.id AND mc.category_id = ?1 \
             WHERE m.is_published = 1",
        )
        .bind(category_id)
        .fetch_one(&mut *conn)
        .await?)
    }

    /// Recently published visible materials.
    pub async fn list_latest(
        conn: &mut SqliteConnection,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Material>> {
        let sql = format!(
            "SELECT m.* FROM materials m WHERE m.is_published = 1 AND {VISIBLE_LINK} \
             ORDER BY m.published_at DESC, m.id DESC LIMIT ?1 OFFSET ?2"
        );
        Ok(sqlx::query_as::<_, Material>(audited(sql))
            .bind(limit)
            .bind(offset)
            .fetch_all(&mut *conn)
            .await?)
    }

    pub async fn count_latest(conn: &mut SqliteConnection) -> Result<i64> {
        let sql =
            format!("SELECT COUNT(*) FROM materials m WHERE m.is_published = 1 AND {VISIBLE_LINK}");
        Ok(sqlx::query_scalar::<_, i64>(audited(sql))
            .fetch_one(&mut *conn)
            .await?)
    }

    /// Search visible materials. `normalized_query` must already be lowercased
    /// and LIKE-escaped by the service (see `services::catalog::escape_like`).
    pub async fn search(
        conn: &mut SqliteConnection,
        normalized_query: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Material>> {
        let sql = format!(
            "SELECT m.* FROM materials m \
             WHERE m.is_published = 1 AND {VISIBLE_LINK} \
               AND m.search_index LIKE '%' || ?1 || '%' ESCAPE '\\' \
             ORDER BY m.published_at DESC, m.id DESC LIMIT ?2 OFFSET ?3"
        );
        Ok(sqlx::query_as::<_, Material>(audited(sql))
            .bind(normalized_query)
            .bind(limit)
            .bind(offset)
            .fetch_all(&mut *conn)
            .await?)
    }

    pub async fn count_search(conn: &mut SqliteConnection, normalized_query: &str) -> Result<i64> {
        let sql = format!(
            "SELECT COUNT(*) FROM materials m \
             WHERE m.is_published = 1 AND {VISIBLE_LINK} \
               AND m.search_index LIKE '%' || ?1 || '%' ESCAPE '\\'"
        );
        Ok(sqlx::query_scalar::<_, i64>(audited(sql))
            .bind(normalized_query)
            .fetch_one(&mut *conn)
            .await?)
    }

    /// Visibility re-check for direct (possibly stale) material access.
    pub async fn is_visible(conn: &mut SqliteConnection, material_id: i64) -> Result<bool> {
        let sql = format!(
            "SELECT EXISTS (SELECT 1 FROM materials m \
             WHERE m.id = ?1 AND m.is_published = 1 AND {VISIBLE_LINK})"
        );
        Ok(sqlx::query_scalar::<_, i64>(audited(sql))
            .bind(material_id)
            .fetch_one(&mut *conn)
            .await?
            != 0)
    }

    // ----- admin queries -----

    /// Admin list: all materials (published or not), optional category filter
    /// and text filter (matches the search index).
    pub async fn list_admin(
        conn: &mut SqliteConnection,
        category_id: Option<i64>,
        query: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Material>> {
        let mut sql = String::from("SELECT DISTINCT m.* FROM materials m ");
        if category_id.is_some() {
            sql.push_str("JOIN material_categories mc ON mc.material_id = m.id ");
        }
        sql.push_str("WHERE 1=1 ");
        if category_id.is_some() {
            sql.push_str("AND mc.category_id = ?1 ");
        }
        if query.is_some() {
            sql.push_str("AND m.search_index LIKE '%' || ?2 || '%' ESCAPE '\\' ");
        }
        sql.push_str("ORDER BY m.updated_at DESC, m.id DESC LIMIT ?3 OFFSET ?4");

        let mut q = sqlx::query_as::<_, Material>(audited(sql));
        if let Some(cid) = category_id {
            q = q.bind(cid);
        } else {
            q = q.bind(Option::<i64>::None);
        }
        if let Some(query) = query {
            q = q.bind(query);
        } else {
            q = q.bind(Option::<&str>::None);
        }
        Ok(q.bind(limit).bind(offset).fetch_all(&mut *conn).await?)
    }

    pub async fn count_admin(
        conn: &mut SqliteConnection,
        category_id: Option<i64>,
        query: Option<&str>,
    ) -> Result<i64> {
        let mut sql = String::from("SELECT COUNT(DISTINCT m.id) FROM materials m ");
        if category_id.is_some() {
            sql.push_str("JOIN material_categories mc ON mc.material_id = m.id ");
        }
        sql.push_str("WHERE 1=1 ");
        if category_id.is_some() {
            sql.push_str("AND mc.category_id = ?1 ");
        }
        if query.is_some() {
            sql.push_str("AND m.search_index LIKE '%' || ?2 || '%' ESCAPE '\\' ");
        }
        let mut q = sqlx::query_scalar::<_, i64>(audited(sql));
        if let Some(cid) = category_id {
            q = q.bind(cid);
        } else {
            q = q.bind(Option::<i64>::None);
        }
        if let Some(query) = query {
            q = q.bind(query);
        } else {
            q = q.bind(Option::<&str>::None);
        }
        Ok(q.fetch_one(&mut *conn).await?)
    }
}
