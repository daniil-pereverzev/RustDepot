//! THE message rendering system (single system, AGENTS.md §5.3).
//! Every user-visible text is built here from localization keys.
//! All dynamic user content is HTML-escaped in this module.

pub mod localization;
pub mod rich;

use crate::domain::{Category, MaterialCard};
use crate::localization::Locales;
use crate::services::catalog::Page;
use crate::services::materials::MaterialFull;
use crate::services::settings::SettingsView;

/// Escape text for telegram HTML parse mode.
pub fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

/// Civil date (year, month, day) for a count of days since 1970-01-01.
/// Howard Hinnant's `civil_from_days` algorithm; proleptic Gregorian calendar,
/// valid for negative day counts too.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Format a unix timestamp as `YYYY-MM-DD HH:MM UTC`.
pub fn format_date(timestamp: i64) -> String {
    let days = timestamp.div_euclid(86_400);
    let secs = timestamp.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        secs / 3600,
        (secs % 3600) / 60
    )
}

/// Format a unix timestamp as `YYYY-MM-DD`.
pub fn format_day(timestamp: i64) -> String {
    let (y, m, d) = civil_from_days(timestamp.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// Truncate a string to `max` chars (for button labels).
pub fn truncate(input: &str, max: usize) -> String {
    if input.chars().count() <= max {
        input.to_string()
    } else {
        let mut s: String = input.chars().take(max.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

pub struct Renderer<'a> {
    pub locales: &'a Locales,
    pub locale: &'a str,
}

impl<'a> Renderer<'a> {
    pub fn new(locales: &'a Locales, locale: &'a str) -> Self {
        Self { locales, locale }
    }

    pub fn t(&self, key: &str) -> String {
        self.locales.text(self.locale, key)
    }

    pub fn tf(&self, key: &str, args: &[(&str, &str)]) -> String {
        self.locales.t(self.locale, key, args)
    }

    // ----- user views -----

    pub fn main_menu(&self, settings: &SettingsView) -> String {
        let name = escape_html(&settings.bot_name);
        let mut text = if settings.menu_title_enabled {
            self.tf("menu.welcome", &[("name", &name)])
        } else {
            String::new()
        };
        if self.locales.text(self.locale, "menu.greeting_enabled") == "1" {
            let description = self.t("menu.default_description");
            if !description.trim().is_empty() {
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                if rich::validate_formatting(&description) {
                    // Admin-approved subset: tags are whitelisted, entities
                    // and HTTP(S) links are validated by the rich parser.
                    // Plain text is unchanged; invalid raw '&' is escaped.
                    text.push_str(&description);
                } else {
                    text.push_str(&escape_html(&description));
                }
            }
        }
        text
    }

    pub fn category_view(
        &self,
        category: &Category,
        breadcrumbs: &[Category],
        subs_total: i64,
        mats_total: i64,
    ) -> String {
        let mut text = String::new();
        if !breadcrumbs.is_empty() {
            let trail: Vec<String> = breadcrumbs
                .iter()
                .map(|c| escape_html(&truncate(&c.name, 30)))
                .collect();
            text.push_str(&trail.join(" › "));
            text.push_str("\n\n");
        }
        text.push_str(&format!("<b>{}</b>", escape_html(&category.name)));
        if !category.description.trim().is_empty() {
            text.push('\n');
            text.push_str(&escape_html(&category.description));
        }
        if subs_total == 0 && mats_total == 0 {
            text.push_str("\n\n");
            text.push_str(&self.t("cat.empty"));
        }
        text
    }

    /// User-facing material card. Empty optional fields are omitted.
    pub fn material_card(&self, card: &MaterialCard) -> String {
        let m = &card.material;
        let mut text = format!("<b>{}</b>", escape_html(&m.title));
        if !m.description.trim().is_empty() {
            // Rich message: the description (the "instruction" of a prompt
            // card) is an expandable blockquote, so long texts collapse
            // instead of flooding the card. Pure HTML parse_mode, so
            // editMessageText navigation works unchanged (Bot API 7.3+).
            text.push_str("\n\n<blockquote expandable>");
            text.push_str(&escape_html(&m.description));
            text.push_str("</blockquote>");
        }
        if let Some(version) = m.version.as_deref().filter(|v| !v.trim().is_empty()) {
            text.push('\n');
            text.push_str(&self.tf("mat.version", &[("version", &escape_html(version))]));
        }
        if let Some(status) = card.status_name.as_deref() {
            text.push('\n');
            text.push_str(&self.tf("mat.status", &[("status", &escape_html(status))]));
        }
        if !card.category_names.is_empty() {
            let cats = card
                .category_names
                .iter()
                .map(|c| escape_html(c))
                .collect::<Vec<_>>()
                .join(", ");
            text.push('\n');
            text.push_str(&self.tf("mat.categories", &[("categories", &cats)]));
        }
        if !card.tag_names.is_empty() {
            let tags = card
                .tag_names
                .iter()
                .map(|t| escape_html(t))
                .collect::<Vec<_>>()
                .join(", ");
            text.push('\n');
            text.push_str(&self.tf("mat.tags", &[("tags", &tags)]));
        }
        if let Some(published) = m.published_at {
            text.push('\n');
            text.push_str(&self.tf("mat.published", &[("date", &format_day(published))]));
        }
        if m.updated_at != m.created_at {
            text.push('\n');
            text.push_str(&self.tf("mat.updated", &[("date", &format_day(m.updated_at))]));
        }
        text.push('\n');
        text.push_str(&self.tf("mat.downloads", &[("count", &m.downloads.to_string())]));
        text
    }

    pub fn material_unavailable(&self) -> String {
        self.t("mat.unavailable")
    }

    pub fn search_results(&self, query: &str, total: i64) -> String {
        if total == 0 {
            self.tf("search.empty", &[("query", &escape_html(query))])
        } else {
            self.tf("search.title", &[("query", &escape_html(query))])
        }
    }

    pub fn latest_view(&self, total: i64) -> String {
        if total == 0 {
            self.t("latest.empty")
        } else {
            self.t("latest.title")
        }
    }

    pub fn language_view(&self) -> String {
        self.t("menu.choose_language")
    }

    pub fn page_label(&self, page: &Page) -> String {
        self.tf(
            "common.page",
            &[
                ("current", &page.display_number().to_string()),
                ("total", &page.total_pages().max(1).to_string()),
            ],
        )
    }

    // ----- admin views -----

    pub fn admin_menu(&self) -> String {
        self.t("admin.title")
    }

    pub fn material_admin_card(&self, full: &MaterialFull, status_name: Option<&str>) -> String {
        let m = &full.material;
        let mark = if m.is_published {
            self.t("admin.published_mark")
        } else {
            self.t("admin.draft_mark")
        };
        let mut text = format!(
            "{} <b>{}</b>\n<code>ID {}</code>",
            mark,
            escape_html(&m.title),
            m.id
        );
        if !m.description.trim().is_empty() {
            text.push_str("\n\n");
            text.push_str(&escape_html(&truncate(&m.description, 300)));
        }
        if let Some(version) = m.version.as_deref().filter(|v| !v.trim().is_empty()) {
            text.push('\n');
            text.push_str(&self.tf("mat.version", &[("version", &escape_html(version))]));
        }
        if let Some(status) = status_name {
            text.push('\n');
            text.push_str(&self.tf("mat.status", &[("status", &escape_html(status))]));
        }
        if !full.tag_names.is_empty() {
            let tags = full
                .tag_names
                .iter()
                .map(|t| escape_html(t))
                .collect::<Vec<_>>()
                .join(", ");
            text.push('\n');
            text.push_str(&self.tf("admin.tags_list", &[("tags", &tags)]));
        }
        text.push('\n');
        text.push_str(&self.tf(
            "admin.files_list",
            &[("count", &full.files.len().to_string())],
        ));
        for file in &full.files {
            let name = file.file_name.as_deref().unwrap_or(&file.file_unique_id);
            text.push_str("\n• ");
            text.push_str(&escape_html(&truncate(name, 40)));
        }
        text.push('\n');
        text.push_str(&self.tf("mat.downloads", &[("count", &m.downloads.to_string())]));
        text
    }

    pub fn category_admin_card(
        &self,
        view: &crate::domain::CategoryAdminView,
        parent_name: &str,
    ) -> String {
        // "Hidden: Yes/No" — unambiguous; enabled/disabled read as if they
        // described the category itself rather than the hidden flag.
        let hidden = if view.is_hidden {
            self.t("common.yes")
        } else {
            self.t("common.no")
        };
        let mut text = format!("<b>{}</b>", escape_html(&view.name));
        if !view.description.trim().is_empty() {
            text.push('\n');
            text.push_str(&escape_html(&view.description));
        }
        text.push_str("\n\n");
        text.push_str(&self.tf(
            "admin.category_info",
            &[
                ("id", &view.id.to_string()),
                ("parent", &escape_html(parent_name)),
                ("position", &view.position.to_string()),
                ("hidden", &hidden),
                ("children", &view.children_count.to_string()),
                ("materials", &view.materials_count.to_string()),
            ],
        ));
        text
    }

    pub fn confirm_delete_material(&self, title: &str) -> String {
        self.tf("admin.confirm_delete", &[("title", &escape_html(title))])
    }

    pub fn confirm_delete_category(&self, name: &str, children: i64, links: i64) -> String {
        self.tf(
            "admin.confirm_delete_category",
            &[
                ("name", &escape_html(name)),
                ("children", &children.to_string()),
                ("links", &links.to_string()),
            ],
        )
    }

    pub fn confirm_delete_status(&self, name: &str, count: i64) -> String {
        self.tf(
            "admin.confirm_delete_status",
            &[("name", &escape_html(name)), ("count", &count.to_string())],
        )
    }

    pub fn confirm_file_delete(&self, name: &str) -> String {
        self.tf("admin.confirm_file_delete", &[("name", &escape_html(name))])
    }

    pub fn confirm_remove_admin(&self, user_id: i64) -> String {
        self.tf(
            "admin.confirm_remove_admin",
            &[("id", &user_id.to_string())],
        )
    }

    pub fn stats_view(
        &self,
        stats: &crate::database::repositories::stats::Stats,
        top: &[(String, i64)],
    ) -> String {
        let mut text = self.t("admin.stats_title");
        text.push_str("\n\n");
        text.push_str(&self.tf(
            "admin.stats_text",
            &[
                ("users", &stats.users.to_string()),
                ("published", &stats.materials_published.to_string()),
                ("hidden", &stats.materials_hidden.to_string()),
                ("categories", &stats.categories.to_string()),
                ("files_sent", &stats.files_sent.to_string()),
            ],
        ));
        text.push_str("\n\n");
        text.push_str(&self.t("admin.stats_top"));
        if top.is_empty() {
            text.push('\n');
            text.push_str(&self.t("admin.stats_no_top"));
        } else {
            for (title, downloads) in top {
                text.push_str("\n• ");
                text.push_str(&escape_html(&truncate(title, 40)));
                text.push_str(&format!(" — {downloads}"));
            }
        }
        text
    }

    pub fn audit_view(&self, entries: &[crate::domain::AuditEntry], page: &Page) -> String {
        if entries.is_empty() {
            return self.t("admin.audit_empty");
        }
        let mut text = self.tf(
            "admin.audit_title",
            &[
                ("current", &page.display_number().to_string()),
                ("total", &page.total_pages().max(1).to_string()),
            ],
        );
        for entry in entries {
            text.push('\n');
            text.push_str(&self.tf(
                "admin.audit_line",
                &[
                    ("time", &format_date(entry.created_at)),
                    ("user", &entry.user_id.to_string()),
                    ("action", &escape_html(&entry.action)),
                    ("target", &escape_html(&truncate(&entry.target, 20))),
                    ("result", &escape_html(&entry.result)),
                ],
            ));
        }
        text
    }

    pub fn settings_view(&self, settings: &SettingsView) -> String {
        let mut text = self.t("admin.settings_title");
        text.push_str("\n\n");
        text.push_str(&self.tf(
            "admin.set_name",
            &[("value", &escape_html(&settings.bot_name))],
        ));
        text.push('\n');
        text.push_str(&self.tf(
            "admin.set_page_size",
            &[("value", &settings.page_size.to_string())],
        ));
        text.push('\n');
        text.push_str(&self.tf("admin.set_locale", &[("value", &settings.default_locale)]));
        for (key, enabled) in [
            ("admin.set_rich_menu", settings.rich_menu_enabled),
            ("admin.set_menu_title", settings.menu_title_enabled),
            ("admin.set_branding", settings.branding_enabled),
        ] {
            let value = self.t(if enabled {
                "common.enabled"
            } else {
                "common.disabled"
            });
            text.push('\n');
            text.push_str(&self.tf(key, &[("value", &value)]));
        }
        let banner = if settings.banner_file_id.is_some() {
            self.t("admin.banner_set")
        } else {
            self.t("admin.banner_not_set")
        };
        text.push('\n');
        text.push_str(&self.tf("admin.set_banner", &[("value", &banner)]));
        text
    }

    pub fn emoji_item_view(&self, emoji: &crate::domain::CustomEmoji) -> String {
        let label = if emoji.label.is_empty() {
            emoji.fallback_emoji.clone().unwrap_or_default()
        } else {
            emoji.label.clone()
        };
        self.tf(
            "admin.emoji_item",
            &[
                ("label", &escape_html(&label)),
                ("id", &escape_html(&emoji.custom_emoji_id)),
                ("set", &escape_html(&emoji.set_name)),
                (
                    "fallback",
                    &escape_html(emoji.fallback_emoji.as_deref().unwrap_or("—")),
                ),
            ],
        )
    }

    /// Map an application error to a localized user-facing message.
    pub fn error_text(&self, err: &crate::error::AppError) -> String {
        use crate::error::AppError;
        match err {
            AppError::Validation(_) => self.t("err.validation"),
            AppError::Conflict(_) => self.t("err.conflict"),
            AppError::NotFound(_) => self.t("err.not_found"),
            AppError::Forbidden(_) => self.t("err.forbidden"),
            _ => self.t("err.generic"),
        }
    }

    // ----- admin list views -----

    pub fn admin_materials_view(&self, page: &Page) -> String {
        if page.total == 0 {
            self.t("admin.materials_empty")
        } else {
            self.tf(
                "admin.materials_title",
                &[
                    ("current", &page.display_number().to_string()),
                    ("total", &page.total_pages().max(1).to_string()),
                ],
            )
        }
    }

    pub fn admin_categories_view(&self) -> String {
        self.t("admin.categories_title")
    }

    pub fn admin_statuses_view(&self) -> String {
        self.t("admin.statuses_title")
    }

    pub fn admin_status_card_view(&self, status: &crate::domain::Status, usage: i64) -> String {
        let mut text = format!("<b>{}</b>", escape_html(&status.name));
        text.push_str("\n\n");
        text.push_str(&self.tf(
            "admin.status_info",
            &[
                ("id", &status.id.to_string()),
                ("position", &status.position.to_string()),
                ("count", &usage.to_string()),
            ],
        ));
        text
    }

    pub fn admin_admins_view(
        &self,
        owner: Option<&crate::domain::User>,
        admins: &[crate::domain::User],
    ) -> String {
        let mut text = self.t("admin.admins_title");
        text.push_str("\n\n");
        if let Some(owner) = owner {
            text.push_str(&self.tf(
                "admin.owner_line",
                &[
                    ("name", &escape_html(&user_display_name(owner))),
                    ("id", &owner.id.to_string()),
                ],
            ));
            text.push('\n');
        }
        if admins.is_empty() {
            text.push_str(&self.t("admin.no_admins"));
        } else {
            for admin in admins {
                text.push_str(&self.tf(
                    "admin.admin_line",
                    &[
                        ("name", &escape_html(&user_display_name(admin))),
                        ("id", &admin.id.to_string()),
                    ],
                ));
                text.push('\n');
            }
        }
        text
    }

    pub fn admin_emoji_home_view(&self, count: i64) -> String {
        let mut text = self.t("admin.emoji_title");
        if count == 0 {
            text.push_str("\n\n");
            text.push_str(&self.t("admin.emoji_empty"));
        }
        text
    }

    pub fn admin_emoji_list_view(&self, page: &Page) -> String {
        self.tf(
            "admin.emoji_list_title",
            &[
                ("current", &page.display_number().to_string()),
                ("total", &page.total_pages().max(1).to_string()),
            ],
        )
    }
}

/// Display name of a user for admin lists (no localization needed).
pub fn user_display_name(user: &crate::domain::User) -> String {
    if let Some(first) = user.first_name.as_deref().filter(|s| !s.trim().is_empty()) {
        first.to_string()
    } else if let Some(username) = user.username.as_deref().filter(|s| !s.trim().is_empty()) {
        format!("@{username}")
    } else {
        user.id.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Material;

    #[test]
    fn escape_html_escapes_markup() {
        assert_eq!(escape_html("a<b>&c</b>"), "a&lt;b&gt;&amp;c&lt;/b&gt;");
        assert_eq!(escape_html("plain"), "plain");
    }

    #[test]
    fn truncate_handles_long_strings() {
        assert_eq!(truncate("short", 10), "short");
        let long = "x".repeat(50);
        assert_eq!(truncate(&long, 10).chars().count(), 10);
        assert!(truncate(&long, 10).ends_with('…'));
    }

    #[test]
    fn format_date_valid() {
        assert_eq!(format_day(0), "1970-01-01");
        assert_eq!(format_date(0), "1970-01-01 00:00 UTC");
        assert_eq!(format_day(86_400), "1970-01-02");
        // 2023-11-14 22:13:20 UTC
        assert_eq!(format_day(1_700_000_000), "2023-11-14");
        assert_eq!(format_date(1_700_000_000), "2023-11-14 22:13 UTC");
        // Leap day 2024-02-29 00:00:00 UTC
        assert_eq!(format_day(1_709_164_800), "2024-02-29");
        // Leap day 2000-02-29 (divisible-by-400 century year)
        assert_eq!(format_day(951_782_400), "2000-02-29");
        // 1900 was NOT a leap year (divisible by 100, not by 400)
        assert_eq!(format_day(-2_203_977_600), "1900-02-28");
        assert_eq!(format_day(-2_203_891_200), "1900-03-01");
        // Negative timestamps (pre-epoch)
        assert_eq!(format_day(-1), "1969-12-31");
        assert_eq!(format_date(-1), "1969-12-31 23:59 UTC");
        assert_eq!(format_day(-86_400), "1969-12-31");
    }

    fn card_with_description(description: &str) -> MaterialCard {
        MaterialCard {
            material: Material {
                id: 1,
                title: "Prompt <b>pack</b>".into(),
                description: description.into(),
                version: None,
                status_id: None,
                is_published: true,
                published_at: Some(0),
                downloads: 0,
                search_index: String::new(),
                created_at: 0,
                updated_at: 0,
            },
            status_name: None,
            status_icon: None,
            category_names: vec![],
            tag_names: vec![],
            files: vec![],
        }
    }

    #[test]
    fn material_card_description_is_expandable_blockquote_and_escaped() {
        let locales = Locales::load_embedded().expect("locales load");
        let r = Renderer::new(&locales, "en");
        let text = r.material_card(&card_with_description(
            "Line1 <script>alert(1)</script>\nLine2",
        ));
        assert!(
            text.contains("<blockquote expandable>"),
            "description collapses into an expandable quote: {text}"
        );
        assert!(text.contains("</blockquote>"));
        assert!(
            text.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
            "description HTML-escaped: {text}"
        );
        assert!(
            !text.contains("<script>"),
            "raw HTML from user content must not survive: {text}"
        );
        assert!(
            text.contains("<b>Prompt &lt;b&gt;pack&lt;/b&gt;</b>"),
            "title escaped: {text}"
        );
    }

    #[test]
    fn material_card_without_description_has_no_blockquote() {
        let locales = Locales::load_embedded().expect("locales load");
        let r = Renderer::new(&locales, "en");
        let text = r.material_card(&card_with_description("   "));
        assert!(
            !text.contains("<blockquote"),
            "empty description omitted: {text}"
        );
    }
}
