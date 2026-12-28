//! Categories (hierarchical). Cycle prevention helpers live here as plain
//! queries; the rules that use them live in `services::categories`.

use sqlx::SqliteConnection;

use crate::domain::{Category, CategoryAdminView, now_unix};
use crate::error::{AppError, Result};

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

pub struct CategoryRepo;

impl CategoryRepo {
    pub async fn max_sibling_position(
        conn: &mut SqliteConnection,
        parent_id: Option<i64>,
    ) -> Result<i64> {
        Ok(sqlx::query_scalar(
            "SELECT COALESCE(MAX(position), 0) FROM categories WHERE parent_id IS ?1",
        )
        .bind(parent_id)
        .fetch_one(conn)
        .await?)
    }

    pub async fn create(
        conn: &mut SqliteConnection,
        parent_id: Option<i64>,
        name: &str,
        description: &str,
        position: i64,
    ) -> Result<Category> {
        let now = now_unix();
        let id = sqlx::query_scalar::<_, i64>(
            "INSERT INTO categories (parent_id, name, description, position, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?5) RETURNING id",
        )
        .bind(parent_id)
        .bind(name)
        .bind(description)
        .bind(position)
        .bind(now)
        .fetch_one(&mut *conn)
        .await?;
        Self::require(conn, id).await
    }

    pub async fn get(conn: &mut SqliteConnection, id: i64) -> Result<Option<Category>> {
        Ok(
            sqlx::query_as::<_, Category>("SELECT * FROM categories WHERE id = ?1")
                .bind(id)
                .fetch_optional(&mut *conn)
                .await?,
        )
    }

    pub async fn require(conn: &mut SqliteConnection, id: i64) -> Result<Category> {
        Self::get(conn, id)
            .await?
            .ok_or_else(|| AppError::not_found(format!("category {id}")))
    }

    pub async fn set_name(conn: &mut SqliteConnection, id: i64, name: &str) -> Result<()> {
        Self::update_field(conn, id, "name", name).await
    }

    pub async fn set_description(
        conn: &mut SqliteConnection,
        id: i64,
        description: &str,
    ) -> Result<()> {
        Self::update_field(conn, id, "description", description).await
    }

    pub async fn set_position(conn: &mut SqliteConnection, id: i64, position: i64) -> Result<()> {
        sqlx::query("UPDATE categories SET position = ?2, updated_at = ?3 WHERE id = ?1")
            .bind(id)
            .bind(position)
            .bind(now_unix())
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    pub async fn set_parent(
        conn: &mut SqliteConnection,
        id: i64,
        parent_id: Option<i64>,
    ) -> Result<()> {
        sqlx::query("UPDATE categories SET parent_id = ?2, updated_at = ?3 WHERE id = ?1")
            .bind(id)
            .bind(parent_id)
            .bind(now_unix())
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    pub async fn apply_default_icon(
        conn: &mut SqliteConnection,
        id: i64,
        icon: Option<&str>,
    ) -> Result<()> {
        sqlx::query("UPDATE categories SET icon_emoji_id = ?2 WHERE id = ?1 AND icon_manually_set = 0 AND icon_emoji_id IS NOT ?2")
            .bind(id)
            .bind(icon)
            .execute(conn)
            .await?;
        Ok(())
    }

    pub async fn set_icon(
        conn: &mut SqliteConnection,
        id: i64,
        icon_emoji_id: Option<&str>,
    ) -> Result<()> {
        sqlx::query("UPDATE categories SET icon_emoji_id = ?2, icon_manually_set = 1, updated_at = ?3 WHERE id = ?1")
            .bind(id)
            .bind(icon_emoji_id)
            .bind(now_unix())
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    pub async fn set_hidden(conn: &mut SqliteConnection, id: i64, hidden: bool) -> Result<()> {
        sqlx::query("UPDATE categories SET is_hidden = ?2, updated_at = ?3 WHERE id = ?1")
            .bind(id)
            .bind(hidden)
            .bind(now_unix())
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// Set or clear the category banner (Telegram file_id). NULL clears it,
    /// making the category fall back to the instance-wide banner.
    pub async fn set_banner(
        conn: &mut SqliteConnection,
        id: i64,
        file_id: Option<&str>,
    ) -> Result<()> {
        sqlx::query("UPDATE categories SET banner_file_id = ?2, updated_at = ?3 WHERE id = ?1")
            .bind(id)
            .bind(file_id)
            .bind(now_unix())
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    async fn update_field(
        conn: &mut SqliteConnection,
        id: i64,
        field: &str,
        value: &str,
    ) -> Result<()> {
        // `field` is only ever a hardcoded column name from the setters above.
        let sql = format!("UPDATE categories SET {field} = ?2, updated_at = ?3 WHERE id = ?1");
        sqlx::query(audited(sql))
            .bind(id)
            .bind(value)
            .bind(now_unix())
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// Direct children of `parent_id` (`None` = root), ordered by position.
    pub async fn list_children(
        conn: &mut SqliteConnection,
        parent_id: Option<i64>,
        include_hidden: bool,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Category>> {
        let hidden_clause = if include_hidden {
            ""
        } else {
            "AND is_hidden = 0"
        };
        let sql = format!(
            "SELECT * FROM categories \
             WHERE parent_id IS ?1 {hidden_clause} \
             ORDER BY position, id LIMIT ?2 OFFSET ?3"
        );
        Ok(sqlx::query_as::<_, Category>(audited(sql))
            .bind(parent_id)
            .bind(limit)
            .bind(offset)
            .fetch_all(&mut *conn)
            .await?)
    }

    pub async fn count_children(
        conn: &mut SqliteConnection,
        parent_id: Option<i64>,
        include_hidden: bool,
    ) -> Result<i64> {
        let hidden_clause = if include_hidden {
            ""
        } else {
            "AND is_hidden = 0"
        };
        let sql = format!("SELECT COUNT(*) FROM categories WHERE parent_id IS ?1 {hidden_clause}");
        Ok(sqlx::query_scalar::<_, i64>(audited(sql))
            .bind(parent_id)
            .fetch_one(&mut *conn)
            .await?)
    }

    /// All ancestors of `id`, root first (recursive CTE).
    pub async fn ancestors(conn: &mut SqliteConnection, id: i64) -> Result<Vec<Category>> {
        let rows = sqlx::query_as::<_, Category>(
            "WITH RECURSIVE anc (id, parent_id, name, description, icon_emoji_id, position, is_hidden, created_at, updated_at, banner_file_id, depth) AS (\
                 SELECT c.id, c.parent_id, c.name, c.description, c.icon_emoji_id, c.position, c.is_hidden, c.created_at, c.updated_at, c.banner_file_id, 0 FROM categories c WHERE c.id = ?1 \
                 UNION ALL \
                 SELECT p.id, p.parent_id, p.name, p.description, p.icon_emoji_id, p.position, p.is_hidden, p.created_at, p.updated_at, p.banner_file_id, a.depth + 1 FROM categories p JOIN anc a ON p.id = a.parent_id\
             ) \
             SELECT id, parent_id, name, description, icon_emoji_id, position, is_hidden, created_at, updated_at, banner_file_id \
             FROM anc ORDER BY depth DESC",
        )
        .bind(id)
        .fetch_all(&mut *conn)
        .await?;
        Ok(rows)
    }

    /// True when `maybe_descendant` equals `ancestor` or sits in its subtree.
    pub async fn is_same_or_descendant(
        conn: &mut SqliteConnection,
        maybe_descendant: i64,
        ancestor: i64,
    ) -> Result<bool> {
        let found = sqlx::query_scalar::<_, i64>(
            "WITH RECURSIVE sub (id) AS (\
                 SELECT id FROM categories WHERE id = ?2 \
                 UNION ALL \
                 SELECT c.id FROM categories c JOIN sub s ON c.parent_id = s.id\
             ) \
             SELECT EXISTS (SELECT 1 FROM sub WHERE id = ?1)",
        )
        .bind(maybe_descendant)
        .bind(ancestor)
        .fetch_one(&mut *conn)
        .await?;
        Ok(found != 0)
    }

    /// Move direct children of `id` to `new_parent` (used before deletion).
    pub async fn reparent_children(
        conn: &mut SqliteConnection,
        id: i64,
        new_parent: Option<i64>,
    ) -> Result<()> {
        sqlx::query("UPDATE categories SET parent_id = ?2, updated_at = ?3 WHERE parent_id = ?1")
            .bind(id)
            .bind(new_parent)
            .bind(now_unix())
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    pub async fn delete(conn: &mut SqliteConnection, id: i64) -> Result<()> {
        sqlx::query("DELETE FROM categories WHERE id = ?1")
            .bind(id)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// Every category, flat, ordered by position (admin pickers).
    pub async fn list_all(conn: &mut SqliteConnection) -> Result<Vec<Category>> {
        Ok(
            sqlx::query_as::<_, Category>("SELECT * FROM categories ORDER BY position, id")
                .fetch_all(&mut *conn)
                .await?,
        )
    }

    /// All categories with aggregated counters for the admin panel.
    pub async fn list_admin_views(conn: &mut SqliteConnection) -> Result<Vec<CategoryAdminView>> {
        Ok(sqlx::query_as::<_, CategoryAdminView>(
            "SELECT c.id, c.parent_id, c.name, c.description, c.icon_emoji_id, c.banner_file_id, c.position, c.is_hidden, \
                (SELECT COUNT(*) FROM categories ch WHERE ch.parent_id = c.id) AS children_count, \
                (SELECT COUNT(*) FROM material_categories mc WHERE mc.category_id = c.id) AS materials_count \
             FROM categories c ORDER BY c.position, c.id",
        )
        .fetch_all(&mut *conn)
        .await?)
    }
}
