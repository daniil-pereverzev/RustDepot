//! User-facing catalog queries: browsing, search, latest, material cards.
//! Visibility rules are enforced here and in the repository SQL.

use sqlx::{SqliteConnection, SqlitePool};

use crate::database::repositories::categories::CategoryRepo;
use crate::database::repositories::materials::MaterialRepo;
use crate::database::repositories::statuses::StatusRepo;
use crate::domain::{Category, Material, MaterialCard};
use crate::error::Result;

/// A page of a list. `number` is 0-based internally (compact callback data);
/// display numbers are 1-based.
#[derive(Debug, Clone, Copy)]
pub struct Page {
    pub number: u32,
    pub per_page: i64,
    pub total: i64,
}

impl Page {
    pub fn new(number: u32, per_page: i64, total: i64) -> Self {
        let per_page = per_page.max(1);
        let total = total.max(0);
        let total_pages = if total == 0 {
            0
        } else {
            // signed div_ceil is unstable; total >= 0 and per_page >= 1 here.
            ((total + per_page - 1) / per_page) as u32
        };
        // Page numbers arrive from callback data and are attacker-controlled:
        // clamp them into the valid range. This also keeps every downstream
        // `number + 1` inside u32 bounds (no overflow on u32::MAX input).
        let number = if total_pages == 0 {
            0
        } else {
            number.min(total_pages - 1)
        };
        Self {
            number,
            per_page,
            total,
        }
    }

    pub fn offset(&self) -> i64 {
        self.number as i64 * self.per_page
    }

    pub fn total_pages(&self) -> u32 {
        if self.total == 0 {
            0
        } else {
            // signed div_ceil is unstable; total >= 0 and per_page >= 1 here.
            ((self.total + self.per_page - 1) / self.per_page) as u32
        }
    }

    pub fn has_prev(&self) -> bool {
        self.number > 0
    }

    pub fn has_next(&self) -> bool {
        self.number.saturating_add(1) < self.total_pages()
    }

    /// 1-based page number for display.
    pub fn display_number(&self) -> u32 {
        self.number.saturating_add(1)
    }
}

/// Normalize a search query: trim, collapse whitespace, lowercase
/// (Unicode-aware), cap length.
pub fn normalize_query(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    let mut last_was_space = true; // trims leading space too
    for ch in query.trim().chars().flat_map(|c| c.to_lowercase()) {
        if ch.is_whitespace() {
            if !last_was_space {
                out.push(' ');
            }
            last_was_space = true;
        } else {
            out.push(ch);
            last_was_space = false;
        }
        if out.chars().count() >= 100 {
            break;
        }
    }
    out.trim_end().to_string()
}

/// Escape LIKE special characters so user input is matched literally.
pub fn escape_like(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    for ch in query.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '%' => out.push_str("\\%"),
            '_' => out.push_str("\\_"),
            other => out.push(other),
        }
    }
    out
}

/// Build the lowercased search corpus of a material.
pub fn build_search_index(
    title: &str,
    description: &str,
    version: Option<&str>,
    tag_names: &[String],
    category_names: &[String],
) -> String {
    let mut parts: Vec<String> = vec![title.to_lowercase(), description.to_lowercase()];
    if let Some(v) = version {
        parts.push(v.to_lowercase());
    }
    parts.extend(tag_names.iter().map(|t| t.to_lowercase()));
    parts.extend(category_names.iter().map(|c| c.to_lowercase()));
    parts
        .into_iter()
        .filter(|p| !p.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub async fn root_categories(
    pool: &SqlitePool,
    page_number: u32,
    per_page: i64,
) -> Result<(Vec<Category>, Page)> {
    let mut conn = pool.acquire().await?;
    let total = CategoryRepo::count_children(&mut conn, None, false).await?;
    let page = Page::new(page_number, per_page, total);
    let items =
        CategoryRepo::list_children(&mut conn, None, false, page.per_page, page.offset()).await?;
    Ok((items, page))
}

pub async fn subcategories(
    pool: &SqlitePool,
    parent_id: i64,
    page_number: u32,
    per_page: i64,
) -> Result<(Vec<Category>, Page)> {
    let mut conn = pool.acquire().await?;
    let total = CategoryRepo::count_children(&mut conn, Some(parent_id), false).await?;
    let page = Page::new(page_number, per_page, total);
    let items = CategoryRepo::list_children(
        &mut conn,
        Some(parent_id),
        false,
        page.per_page,
        page.offset(),
    )
    .await?;
    Ok((items, page))
}

pub async fn category_materials(
    pool: &SqlitePool,
    category_id: i64,
    page_number: u32,
    per_page: i64,
) -> Result<(Vec<Material>, Page)> {
    let mut conn = pool.acquire().await?;
    let total = MaterialRepo::count_by_category(&mut conn, category_id).await?;
    let page = Page::new(page_number, per_page, total);
    let items =
        MaterialRepo::list_by_category(&mut conn, category_id, page.per_page, page.offset())
            .await?;
    Ok((items, page))
}

pub async fn latest(
    pool: &SqlitePool,
    page_number: u32,
    per_page: i64,
) -> Result<(Vec<Material>, Page)> {
    let mut conn = pool.acquire().await?;
    let total = MaterialRepo::count_latest(&mut conn).await?;
    let page = Page::new(page_number, per_page, total);
    let items = MaterialRepo::list_latest(&mut conn, page.per_page, page.offset()).await?;
    Ok((items, page))
}

pub async fn search(
    pool: &SqlitePool,
    query: &str,
    page_number: u32,
    per_page: i64,
) -> Result<(Vec<Material>, Page)> {
    let normalized = escape_like(&normalize_query(query));
    let mut conn = pool.acquire().await?;
    let total = MaterialRepo::count_search(&mut conn, &normalized).await?;
    let page = Page::new(page_number, per_page, total);
    let items = MaterialRepo::search(&mut conn, &normalized, page.per_page, page.offset()).await?;
    Ok((items, page))
}

/// Breadcrumbs for a category: ancestors root-first, then the category itself.
pub async fn breadcrumbs(pool: &SqlitePool, category_id: i64) -> Result<Vec<Category>> {
    let mut conn = pool.acquire().await?;
    CategoryRepo::ancestors(&mut conn, category_id).await
}

/// Assemble a user-facing material card. Returns `None` when the material is
/// not visible (unpublished or only linked to hidden categories) — this
/// re-check protects stale buttons.
pub async fn material_card(
    pool: &SqlitePool,
    material_id: i64,
    context_category: Option<i64>,
) -> Result<Option<MaterialCard>> {
    let mut conn = pool.acquire().await?;
    if !MaterialRepo::is_visible(&mut conn, material_id).await? {
        return Ok(None);
    }
    let material = MaterialRepo::require(&mut conn, material_id).await?;

    // Status resolution: per-link override in the current category context
    // wins over the material-wide status.
    let mut status_id = material.status_id;
    if let Some(cat_id) = context_category {
        for link in MaterialRepo::list_links(&mut conn, material_id).await? {
            if link.category_id == cat_id {
                if link.status_id.is_some() {
                    status_id = link.status_id;
                }
                break;
            }
        }
    }
    let (status_name, status_icon) = match status_id {
        Some(id) => {
            let status = StatusRepo::get(&mut conn, id).await?;
            match status {
                Some(s) => (Some(s.name), s.icon_emoji_id),
                None => (None, None),
            }
        }
        None => (None, None),
    };

    let category_names = MaterialRepo::list_category_names(&mut conn, material_id).await?;
    let tag_names = MaterialRepo::list_tag_names(&mut conn, material_id).await?;
    let files = MaterialRepo::list_files(&mut conn, material_id).await?;

    Ok(Some(MaterialCard {
        material,
        status_name,
        status_icon,
        category_names,
        tag_names,
        files,
    }))
}

/// Rebuild the search index of a material inside an existing transaction.
pub async fn rebuild_search_index(conn: &mut SqliteConnection, material_id: i64) -> Result<()> {
    let material = MaterialRepo::require(conn, material_id).await?;
    let tags = MaterialRepo::list_tag_names(conn, material_id).await?;
    let categories = MaterialRepo::list_category_names(conn, material_id).await?;
    let index = build_search_index(
        &material.title,
        &material.description,
        material.version.as_deref(),
        &tags,
        &categories,
    );
    MaterialRepo::set_search_index(conn, material_id, &index).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_math() {
        let page = Page::new(0, 8, 0);
        assert_eq!(page.total_pages(), 0);
        assert!(!page.has_next());
        assert!(!page.has_prev());

        let page = Page::new(0, 8, 17);
        assert_eq!(page.total_pages(), 3);
        assert!(page.has_next());
        assert!(!page.has_prev());
        assert_eq!(page.offset(), 0);

        let page = Page::new(2, 8, 17);
        assert_eq!(page.offset(), 16);
        assert!(!page.has_next());
        assert!(page.has_prev());
        assert_eq!(page.display_number(), 3);
    }

    #[test]
    fn page_number_is_clamped_and_overflow_safe() {
        // Attacker-controlled callback page numbers must never overflow or
        // produce out-of-range pages.
        let page = Page::new(u32::MAX, 8, 17);
        assert_eq!(page.number, 2, "clamped to the last page");
        assert_eq!(page.display_number(), 3);
        assert!(!page.has_next());
        assert_eq!(page.offset(), 16);

        let page = Page::new(u32::MAX, 8, 0);
        assert_eq!(page.number, 0);
        assert_eq!(page.display_number(), 1);
        assert!(!page.has_next());

        let page = Page::new(99, 8, 17);
        assert_eq!(page.number, 2, "stale deep link clamps to last page");
    }

    #[test]
    fn normalize_query_lowercases_and_collapses() {
        assert_eq!(normalize_query("  Hello   WORLD "), "hello world");
        assert_eq!(normalize_query("ПРИВЕТ Мир"), "привет мир");
        assert_eq!(normalize_query(""), "");
    }

    #[test]
    fn escape_like_escapes_specials() {
        assert_eq!(escape_like("a%b_c\\d"), "a\\%b\\_c\\\\d");
        assert_eq!(escape_like("plain"), "plain");
    }

    #[test]
    fn search_index_includes_all_fields() {
        let index = build_search_index(
            "Title",
            "Desc",
            Some("1.0"),
            &["Tag1".to_string()],
            &["Cat".to_string()],
        );
        assert_eq!(index, "title desc 1.0 tag1 cat");
    }
}
