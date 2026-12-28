//! THE keyboard system (single system, AGENTS.md §5.2).
//! All inline keyboards are built here. Custom emoji icons and colored button
//! styles are applied only here, with a plain fallback when icons are disabled.

#[cfg(feature = "importer")]
pub(crate) mod importer;
mod localization;

use telers::types::{InlineKeyboardButton, InlineKeyboardMarkup};
use telers::utils::keyboard::InlineKeyboardBuilder;

use crate::bot::callback::pack;
use crate::bot::rendering::{Renderer, truncate};
use crate::domain::{Category, CustomEmoji, Material, Status};
use crate::localization::Locales;
use crate::services::catalog::Page;
use crate::services::emoji::DesignIcon;
use crate::services::materials::MaterialFull;
use crate::services::settings::SettingsView;

/// Pack a callback, falling back to a no-op on error (args are always small
/// numbers/short strings by construction, so this should never trigger).
pub fn cb(action: &str, args: &[&str]) -> String {
    match pack(action, args) {
        Ok(data) => data,
        Err(err) => {
            tracing::warn!(%err, action, "callback pack failed; using noop");
            "rd.noop".to_string()
        }
    }
}

/// Material card context encoded in one callback arg:
/// `c<category_id>_<subs_page>_<mats_page>` | `l<page>` (latest) |
/// `s<page>` (search) | `m` (menu).
pub fn ctx_category(category_id: i64, subs_page: u32, mats_page: u32) -> String {
    format!("c{category_id}_{subs_page}_{mats_page}")
}
pub fn ctx_latest(page: u32) -> String {
    format!("l{page}")
}
pub fn ctx_search(page: u32) -> String {
    format!("s{page}")
}
pub const CTX_MENU: &str = "m";

/// Main menu layout: two columns and its own page size, deliberately
/// independent of the general `page_size` setting. The capacity fits the
/// eleven seeded root categories (ten models + "Other models") on one page
/// with a spare slot; the pager is rendered only when an admin adds more
/// root categories than fit (see `pager`).
pub const MAIN_MENU_COLUMNS: usize = 2;
pub const MAIN_MENU_PAGE_SIZE: i64 = 12;

/// Icon grids (emoji registry list and icon picker): four buttons per row.
pub const EMOJI_GRID_COLUMNS: usize = 4;

/// Button caption for a registry emoji: the admin label when set, otherwise
/// the 1-based registry number, so entries that share the same fallback
/// Unicode emoji stay distinguishable. The real icon travels separately via
/// `icon_custom_emoji_id`.
fn emoji_caption(item: &CustomEmoji, index: usize) -> String {
    if item.label.is_empty() {
        let position = if item
            .set_name
            .eq_ignore_ascii_case(crate::services::emoji::DESIGN_PACK)
            && item.position >= 0
        {
            item.position as usize
        } else {
            index
        };
        format!("#{}", position + 1)
    } else {
        truncate(&item.label, 20)
    }
}

/// An icon-bearing keyboard button keeps its Unicode label until serialization.
/// Rich buttons reuse the prefix as alternative text, and classic buttons omit
/// it only when sending `icon_custom_emoji_id`.
pub(super) fn custom_button_label(text: &str) -> (&str, &str) {
    const FALLBACKS: &[&str] = &[
        "⬅️", "◀️", "▶️", "✅", "❌", "🕘", "🌐", "📁", "⚙️", "📊", "🗑", "🏷",
    ];
    match text.split_once(' ') {
        Some((prefix, label)) if FALLBACKS.contains(&prefix) && !label.is_empty() => {
            (prefix, label)
        }
        _ => ("▪", text),
    }
}

pub struct Kb<'a> {
    pub r: Renderer<'a>,
    pub icons: bool,
    design_icons: Option<&'a std::sync::RwLock<Vec<String>>>,
}

impl<'a> Kb<'a> {
    pub fn new(locales: &'a Locales, locale: &'a str, icons: bool) -> Self {
        Self {
            r: Renderer::new(locales, locale),
            icons,
            design_icons: None,
        }
    }

    pub fn with_design_icons(mut self, icons: &'a std::sync::RwLock<Vec<String>>) -> Self {
        self.design_icons = Some(icons);
        self
    }

    fn labeled(&self, key: &str, callback: String) -> InlineKeyboardButton {
        use DesignIcon::*;
        let mut text = self.r.t(key);
        let icon = match key {
            "common.back" | "common.prev" => Back,
            "common.next" => Next,
            "common.confirm" => Confirm,
            "common.cancel" => Cancel,
            "menu.latest" => Latest,
            "menu.language" | "admin.localization" => Language,
            "admin.categories" => Categories,
            "admin.settings" => Settings,
            "admin.stats" => Information,
            "admin.delete" | "admin.remove_admin" => Warning,
            _ => return self.plain(text, callback),
        };
        if self.icons
            && let Some(icons) = self.design_icons
        {
            let icons = icons.read().unwrap_or_else(|error| error.into_inner());
            if let Some(id) = icon.id(&icons) {
                match key {
                    "common.prev" => text = format!("{text} {}", self.r.t("common.prev_page")),
                    "common.next" => text = format!("{text} {}", self.r.t("common.next_page")),
                    _ => {}
                }
                return self.button(text, callback, Some(id), None);
            }
        }
        self.plain(text, callback)
    }

    fn button(
        &self,
        text: String,
        callback: String,
        icon: Option<&str>,
        style: Option<&str>,
    ) -> InlineKeyboardButton {
        let mut b = InlineKeyboardButton::new(text).callback_data(callback);
        if self.icons
            && let Some(icon) = icon
        {
            b = b.icon_custom_emoji_id(icon);
        }
        if let Some(style) = style {
            b = b.style(style);
        }
        b
    }

    fn plain(&self, text: String, callback: String) -> InlineKeyboardButton {
        self.button(text, callback, None, None)
    }

    /// Category button label: custom icon when available, standard emoji otherwise.
    fn category_button(&self, category: &Category, callback: String) -> InlineKeyboardButton {
        let label = format!("📁 {}", truncate(&category.name, 40));
        self.button(label, callback, category.icon_emoji_id.as_deref(), None)
    }

    fn status_button(&self, status: &Status, callback: String) -> InlineKeyboardButton {
        let label = format!("🏷 {}", truncate(&status.name, 40));
        self.button(label, callback, status.icon_emoji_id.as_deref(), None)
    }

    fn material_button(
        &self,
        material: &Material,
        callback: String,
        mark: Option<&str>,
    ) -> InlineKeyboardButton {
        let title = truncate(&material.title, 40);
        let text = match mark {
            Some(mark) => format!("{mark} {title}"),
            None => format!("📄 {title}"),
        };
        self.plain(text, callback)
    }

    /// Pagination row: prev / "current/total" / next. `mk` builds the callback
    /// for a target page number.
    fn pager(&self, page: &Page, mk: impl Fn(u32) -> String) -> Vec<InlineKeyboardButton> {
        let mut row = Vec::new();
        if page.has_prev() {
            row.push(self.labeled("common.prev", mk(page.number - 1)));
        }
        if page.total_pages() > 1 {
            row.push(self.plain(self.r.page_label(page), "rd.noop".to_string()));
        }
        if page.has_next() {
            row.push(self.labeled("common.next", mk(page.number.saturating_add(1))));
        }
        row
    }

    fn back_button(&self, callback: String) -> InlineKeyboardButton {
        self.labeled("common.back", callback)
    }

    // ----- user keyboards -----

    pub fn main_menu(
        &self,
        settings: &SettingsView,
        categories: &[Category],
        page: &Page,
    ) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        let buttons: Vec<InlineKeyboardButton> = categories
            .iter()
            .map(|category| {
                let id = category.id.to_string();
                self.category_button(category, cb("cat", &[&id, "0", "0"]))
            })
            .collect();
        for row in buttons.chunks(MAIN_MENU_COLUMNS) {
            builder = builder.row(row.to_vec());
        }
        let pager: Vec<InlineKeyboardButton> = self.pager(page, |p| cb("menu", &[&p.to_string()]));
        if !pager.is_empty() {
            builder = builder.row(pager);
        }
        let mut sections = Vec::new();
        if settings.sections.search {
            sections.push(self.plain(self.r.t("menu.search"), cb("search", &[])));
        }
        if settings.sections.latest {
            sections.push(self.labeled("menu.latest", cb("latest", &["0"])));
        }
        if !sections.is_empty() {
            builder = builder.row(sections);
        }
        if settings.sections.language {
            builder = builder.row([self.labeled("menu.language", cb("lang", &[]))]);
        }
        builder.as_markup()
    }

    pub fn category_view(
        &self,
        category: &Category,
        subs: &[Category],
        subs_page: &Page,
        mats: &[Material],
        mats_page: &Page,
    ) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        let cat_id = category.id.to_string();
        let sp = subs_page.number.to_string();
        let mp = mats_page.number.to_string();
        for sub in subs {
            let id = sub.id.to_string();
            builder = builder.row([self.category_button(sub, cb("cat", &[&id, "0", "0"]))]);
        }
        let subs_pager: Vec<InlineKeyboardButton> =
            self.pager(subs_page, |p| cb("cat", &[&cat_id, &p.to_string(), &mp]));
        if !subs_pager.is_empty() {
            builder = builder.row(subs_pager);
        }
        for material in mats {
            let id = material.id.to_string();
            let ctx = ctx_category(category.id, subs_page.number, mats_page.number);
            builder = builder.row([self.material_button(material, cb("mat", &[&id, &ctx]), None)]);
        }
        let mats_pager: Vec<InlineKeyboardButton> =
            self.pager(mats_page, |p| cb("catm", &[&cat_id, &sp, &p.to_string()]));
        if !mats_pager.is_empty() {
            builder = builder.row(mats_pager);
        }
        // Back: to parent category, or to the main menu for root categories.
        let back = match category.parent_id {
            Some(parent) => cb("cat", &[&parent.to_string(), "0", "0"]),
            None => cb("menu", &["0"]),
        };
        builder = builder.row([self.back_button(back)]);
        builder.as_markup()
    }

    pub fn material_card(
        &self,
        card: &crate::domain::MaterialCard,
        ctx: &str,
    ) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        let material_id = card.material.id.to_string();
        if card.files.is_empty() {
            // No file buttons; the card text already says so.
        } else {
            for (idx, file) in card.files.iter().enumerate() {
                let file_id = file.id.to_string();
                let label = match file.file_name.as_deref() {
                    Some(name) if !name.trim().is_empty() => truncate(name, 36),
                    _ => self.r.tf("mat.file_n", &[("n", &(idx + 1).to_string())]),
                };
                builder = builder.row([self.button(
                    format!("📥 {label}"),
                    cb("file", &[&material_id, &file_id]),
                    None,
                    Some("primary"),
                )]);
            }
        }
        builder = builder.row([self.back_button(self.back_for_ctx(ctx))]);
        builder.as_markup()
    }

    /// Rebuild the "back" callback for a material card context.
    pub fn back_for_ctx(&self, ctx: &str) -> String {
        let (kind, rest) = ctx.split_at(
            ctx.char_indices()
                .nth(1)
                .map(|(i, _)| i)
                .unwrap_or(ctx.len()),
        );
        match kind {
            "c" => {
                // c<id>_<subs_page>_<mats_page>
                let mut parts = rest.split('_');
                let id = parts.next().and_then(|p| p.parse::<i64>().ok());
                let sp = parts.next().unwrap_or("0");
                let mp = parts.next().unwrap_or("0");
                match id {
                    Some(id) => cb("cat", &[&id.to_string(), sp, mp]),
                    None => cb("menu", &["0"]),
                }
            }
            "l" => cb("latest", &[rest]),
            "s" => cb("spage", &[rest]),
            _ => cb("menu", &["0"]),
        }
    }

    /// A keyboard with only a back button.
    pub fn back_only(&self, callback: String) -> InlineKeyboardMarkup {
        InlineKeyboardBuilder::new()
            .row([self.back_button(callback)])
            .as_markup()
    }

    pub fn search_results(&self, materials: &[Material], page: &Page) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        for material in materials {
            let id = material.id.to_string();
            let ctx = ctx_search(page.number);
            builder = builder.row([self.material_button(material, cb("mat", &[&id, &ctx]), None)]);
        }
        let pager: Vec<InlineKeyboardButton> = self.pager(page, |p| cb("spage", &[&p.to_string()]));
        if !pager.is_empty() {
            builder = builder.row(pager);
        }
        builder = builder.row([self.back_button(cb("menu", &["0"]))]);
        builder.as_markup()
    }

    pub fn latest(&self, materials: &[Material], page: &Page) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        for material in materials {
            let id = material.id.to_string();
            let ctx = ctx_latest(page.number);
            builder = builder.row([self.material_button(material, cb("mat", &[&id, &ctx]), None)]);
        }
        let pager: Vec<InlineKeyboardButton> =
            self.pager(page, |p| cb("latest", &[&p.to_string()]));
        if !pager.is_empty() {
            builder = builder.row(pager);
        }
        builder = builder.row([self.back_button(cb("menu", &["0"]))]);
        builder.as_markup()
    }

    pub fn language(&self, current: &str) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        for code in ["en", "uk", "ru"] {
            let label = self.r.t(&format!("menu.lang_{code}"));
            let mark = if code == current { "✓ " } else { "" };
            builder = builder.row([self.plain(format!("{mark}{label}"), cb("lang_set", &[code]))]);
        }
        builder = builder.row([self.back_button(cb("menu", &["0"]))]);
        builder.as_markup()
    }

    // ----- admin keyboards -----

    pub fn admin_menu(&self, is_owner: bool) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        builder = builder.row([self.plain(self.r.t("admin.add_material"), cb("a_mnew", &[]))]);
        builder = builder.row([
            self.plain(self.r.t("admin.materials"), cb("a_mats", &["0"])),
            self.labeled("admin.categories", cb("a_cats", &[])),
        ]);
        builder = builder.row([
            self.plain(self.r.t("admin.statuses"), cb("a_statuses", &[])),
            self.plain(self.r.t("admin.emoji"), cb("a_emoji", &[])),
        ]);
        if is_owner {
            builder = builder.row([self.plain(self.r.t("admin.admins"), cb("a_admins", &[]))]);
        }
        #[cfg(feature = "importer")]
        if is_owner {
            builder = builder.row([self.labeled("admin.modules", cb("a_mods", &[]))]);
        }
        builder = builder.row([
            self.labeled("admin.stats", cb("a_stats", &[])),
            self.plain(self.r.t("admin.audit"), cb("a_audit", &["0"])),
        ]);
        builder = builder.row([self.labeled("admin.settings", cb("a_settings", &[]))]);
        builder = builder.row([self.plain(self.r.t("admin.user_menu"), cb("menu", &["0"]))]);
        builder.as_markup()
    }

    pub fn admin_materials(&self, materials: &[Material], page: &Page) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        for material in materials {
            let id = material.id.to_string();
            let mark = if material.is_published {
                self.r.t("admin.published_mark")
            } else {
                self.r.t("admin.draft_mark")
            };
            builder =
                builder.row([self.material_button(material, cb("a_mat", &[&id]), Some(&mark))]);
        }
        let pager: Vec<InlineKeyboardButton> =
            self.pager(page, |p| cb("a_mats", &[&p.to_string()]));
        if !pager.is_empty() {
            builder = builder.row(pager);
        }
        builder = builder.row([
            self.plain(self.r.t("admin.add_material"), cb("a_mnew", &[])),
            self.back_button(cb("a_menu", &[])),
        ]);
        builder.as_markup()
    }

    pub fn admin_material_card(&self, full: &MaterialFull) -> InlineKeyboardMarkup {
        let id = full.material.id.to_string();
        let mut builder = InlineKeyboardBuilder::new();
        builder = builder.row([
            self.plain(self.r.t("admin.edit_title"), cb("a_medit", &[&id, "title"])),
            self.plain(
                self.r.t("admin.edit_description"),
                cb("a_medit", &[&id, "description"]),
            ),
        ]);
        builder = builder.row([
            self.plain(
                self.r.t("admin.edit_version"),
                cb("a_medit", &[&id, "version"]),
            ),
            self.plain(self.r.t("admin.edit_tags"), cb("a_medit", &[&id, "tags"])),
        ]);
        builder = builder.row([
            self.plain(self.r.t("admin.edit_categories"), cb("a_mpickcats", &[&id])),
            self.plain(self.r.t("admin.edit_status"), cb("a_mpickstatus", &[&id])),
        ]);
        builder = builder.row([self.plain(
            self.r.t("admin.edit_link_status"),
            cb("a_mlinkstatus", &[&id]),
        )]);
        for file in &full.files {
            let file_id = file.id.to_string();
            let name = file
                .file_name
                .as_deref()
                .map(|n| truncate(n, 24))
                .unwrap_or_else(|| format!("#{}", file.id));
            builder = builder.row([
                self.plain(
                    self.r.t("admin.replace_file"),
                    cb("a_mfile_rep", &[&id, &file_id]),
                ),
                self.plain(
                    self.r.tf("admin.del_file", &[("name", &name)]),
                    cb("a_mfile_del", &[&id, &file_id]),
                ),
            ]);
        }
        builder = builder.row([self.plain(self.r.t("admin.add_file"), cb("a_mfile_add", &[&id]))]);
        if full.material.is_published {
            builder = builder.row([self.button(
                self.r.t("admin.hide"),
                cb("a_mhide", &[&id]),
                None,
                Some("primary"),
            )]);
        } else {
            builder = builder.row([self.button(
                self.r.t("admin.publish"),
                cb("a_mpub", &[&id]),
                None,
                Some("success"),
            )]);
        }
        builder = builder.row([
            self.labeled("admin.delete", cb("a_mdel", &[&id]))
                .style("danger"),
            self.back_button(cb("a_mats", &["0"])),
        ]);
        builder.as_markup()
    }

    /// Generic confirmation keyboard with independent yes/no arguments.
    pub fn confirm(
        &self,
        yes_action: &str,
        yes_args: &[&str],
        no_action: &str,
        no_args: &[&str],
    ) -> InlineKeyboardMarkup {
        InlineKeyboardBuilder::new()
            .row([self
                .labeled("common.confirm", cb(yes_action, yes_args))
                .style("success")])
            .row([self
                .labeled("common.cancel", cb(no_action, no_args))
                .style("danger")])
            .as_markup()
    }

    pub fn admin_categories(
        &self,
        views: &[crate::domain::CategoryAdminView],
        names: &std::collections::HashMap<i64, String>,
    ) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        for view in views {
            let id = view.id.to_string();
            let prefix = match view.parent_id.and_then(|p| names.get(&p)) {
                Some(parent) => format!("↳ {parent} / "),
                None => String::new(),
            };
            let name = truncate(&view.name, 30);
            let label = if view.is_hidden {
                format!("📁 {} {prefix}{name}", self.r.t("admin.hidden_mark"))
            } else {
                format!("📁 {prefix}{name}")
            };
            builder = builder.row([self.button(
                label,
                cb("a_cat", &[&id]),
                view.icon_emoji_id.as_deref(),
                None,
            )]);
        }
        builder = builder.row([
            self.plain(self.r.t("admin.add_category"), cb("a_cnew", &[])),
            self.back_button(cb("a_menu", &[])),
        ]);
        builder.as_markup()
    }

    pub fn admin_category_card(
        &self,
        view: &crate::domain::CategoryAdminView,
    ) -> InlineKeyboardMarkup {
        let id = view.id.to_string();
        let mut builder = InlineKeyboardBuilder::new();
        builder = builder.row([
            self.plain(self.r.t("admin.edit_name"), cb("a_cedit", &[&id, "name"])),
            self.plain(
                self.r.t("admin.edit_description"),
                cb("a_cedit", &[&id, "description"]),
            ),
        ]);
        builder = builder.row([
            self.plain(self.r.t("admin.edit_parent"), cb("a_cparent", &[&id])),
            self.plain(self.r.t("admin.set_icon"), cb("a_cicon", &[&id])),
        ]);
        let banner_label = if view.banner_file_id.is_some() {
            self.r.t("admin.category_banner_replace")
        } else {
            self.r.t("admin.category_banner_upload")
        };
        builder = builder.row([self.plain(banner_label, cb("a_cbanner", &[&id]))]);
        if view.banner_file_id.is_some() {
            builder = builder.row([self.plain(
                self.r.t("admin.category_banner_clear"),
                cb("a_cbanner_clear", &[&id]),
            )]);
        }
        builder = builder.row([
            self.plain(self.r.t("admin.move_up"), cb("a_cup", &[&id])),
            self.plain(self.r.t("admin.move_down"), cb("a_cdown", &[&id])),
        ]);
        builder =
            builder.row([self.plain(self.r.t("admin.add_subcategory"), cb("a_cnewsub", &[&id]))]);
        if view.is_hidden {
            builder = builder.row([self.plain(self.r.t("admin.show_cat"), cb("a_cshow", &[&id]))]);
        } else {
            builder = builder.row([self.plain(self.r.t("admin.hide_cat"), cb("a_chide", &[&id]))]);
        }
        builder = builder.row([
            self.labeled("admin.delete", cb("a_cdel", &[&id]))
                .style("danger"),
            self.back_button(cb("a_cats", &[])),
        ]);
        builder.as_markup()
    }

    pub fn parent_picker(&self, categories: &[Category], category_id: i64) -> InlineKeyboardMarkup {
        let id = category_id.to_string();
        let mut builder = InlineKeyboardBuilder::new();
        builder = builder.row([self.plain(
            self.r.t("admin.root_parent"),
            cb("a_csetparent", &[&id, "0"]),
        )]);
        for category in categories {
            if category.id == category_id {
                continue;
            }
            let cid = category.id.to_string();
            builder =
                builder.row([self.category_button(category, cb("a_csetparent", &[&id, &cid]))]);
        }
        builder = builder.row([self.back_button(cb("a_cat", &[&id]))]);
        builder.as_markup()
    }

    pub fn admin_statuses(&self, statuses: &[Status]) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        for status in statuses {
            let id = status.id.to_string();
            builder = builder.row([self.status_button(status, cb("a_status", &[&id]))]);
        }
        builder = builder.row([
            self.plain(self.r.t("admin.add_status"), cb("a_snew", &[])),
            self.back_button(cb("a_menu", &[])),
        ]);
        builder.as_markup()
    }

    pub fn admin_status_card(&self, status: &Status) -> InlineKeyboardMarkup {
        let id = status.id.to_string();
        InlineKeyboardBuilder::new()
            .row([self.plain(self.r.t("admin.rename"), cb("a_srename", &[&id]))])
            .row([self.plain(self.r.t("admin.set_icon"), cb("a_sicon", &[&id]))])
            .row([
                self.plain(self.r.t("admin.move_up"), cb("a_sup", &[&id])),
                self.plain(self.r.t("admin.move_down"), cb("a_sdown", &[&id])),
            ])
            .row([
                self.labeled("admin.delete", cb("a_sdel", &[&id]))
                    .style("danger"),
                self.back_button(cb("a_statuses", &[])),
            ])
            .as_markup()
    }

    /// List of a material's category links with their status overrides.
    /// `rows` are (category_id, category_name, override_label).
    pub fn material_link_status_list(
        &self,
        material_id: i64,
        rows: &[(i64, String, String)],
    ) -> InlineKeyboardMarkup {
        let mid = material_id.to_string();
        let mut builder = InlineKeyboardBuilder::new();
        for (category_id, name, label) in rows {
            let cid = category_id.to_string();
            builder = builder.row([self.plain(
                format!("📁 {} — {}", truncate(name, 24), truncate(label, 24)),
                cb("a_mlinks", &[&mid, &cid]),
            )]);
        }
        builder = builder.row([self.back_button(cb("a_mat", &[&mid]))]);
        builder.as_markup()
    }

    /// Status picker for a single material-category link (per-link override).
    pub fn link_status_picker(
        &self,
        statuses: &[Status],
        material_id: i64,
        category_id: i64,
    ) -> InlineKeyboardMarkup {
        let mid = material_id.to_string();
        let cid = category_id.to_string();
        let mut builder = InlineKeyboardBuilder::new();
        for status in statuses {
            let id = status.id.to_string();
            builder = builder
                .row([self.status_button(status, cb("a_msetlinkstatus", &[&mid, &cid, &id]))]);
        }
        builder = builder.row([self.plain(
            self.r.t("dialog.material.no_status"),
            cb("a_msetlinkstatus", &[&mid, &cid, "0"]),
        )]);
        builder = builder.row([self.back_button(cb("a_mlinkstatus", &[&mid]))]);
        builder.as_markup()
    }

    /// Status picker for the material wizard (action `a_mstatus`).
    pub fn wizard_status_picker(&self, statuses: &[Status]) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        for status in statuses {
            let id = status.id.to_string();
            builder = builder.row([self.status_button(status, cb("a_mstatus", &[&id]))]);
        }
        builder = builder.row([self.plain(
            self.r.t("dialog.material.no_status"),
            cb("a_mstatus", &["0"]),
        )]);
        builder = builder.row([
            self.back_button(cb("a_mback", &[])),
            self.labeled("common.cancel", cb("a_mcancel", &[])),
        ]);
        builder.as_markup()
    }

    /// Status picker for editing an existing material (action `a_msetstatus`).
    pub fn material_status_picker(
        &self,
        statuses: &[Status],
        material_id: i64,
    ) -> InlineKeyboardMarkup {
        let mid = material_id.to_string();
        let mut builder = InlineKeyboardBuilder::new();
        for status in statuses {
            let id = status.id.to_string();
            builder = builder.row([self.status_button(status, cb("a_msetstatus", &[&mid, &id]))]);
        }
        builder = builder.row([self.plain(
            self.r.t("dialog.material.no_status"),
            cb("a_msetstatus", &[&mid, "0"]),
        )]);
        builder = builder.row([self.back_button(cb("a_mat", &[&mid]))]);
        builder.as_markup()
    }

    /// Category toggle picker for the wizard (action `a_mcat`).
    pub fn wizard_category_picker(
        &self,
        categories: &[Category],
        selected: &[i64],
    ) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        for category in categories {
            let id = category.id.to_string();
            let mark = if selected.contains(&category.id) {
                "✓ "
            } else {
                ""
            };
            let name = truncate(&category.name, 36);
            builder = builder.row([self.button(
                format!("📁 {mark}{name}"),
                cb("a_mcat", &[&id]),
                category.icon_emoji_id.as_deref(),
                None,
            )]);
        }
        builder = builder.row([
            self.button(
                self.r.t("common.done"),
                cb("a_mcat_done", &[]),
                None,
                Some("success"),
            ),
            self.labeled("common.cancel", cb("a_mcancel", &[])),
        ]);
        builder.as_markup()
    }

    /// Category toggle picker for editing a material (action `a_msetcat`).
    pub fn material_category_picker(
        &self,
        categories: &[Category],
        material_id: i64,
        selected: &[i64],
    ) -> InlineKeyboardMarkup {
        let mid = material_id.to_string();
        let mut builder = InlineKeyboardBuilder::new();
        for category in categories {
            let id = category.id.to_string();
            let mark = if selected.contains(&category.id) {
                "✓ "
            } else {
                ""
            };
            let name = truncate(&category.name, 36);
            builder = builder.row([self.button(
                format!("📁 {mark}{name}"),
                cb("a_msetcat", &[&mid, &id]),
                category.icon_emoji_id.as_deref(),
                None,
            )]);
        }
        builder = builder.row([
            self.button(
                self.r.t("common.done"),
                cb("a_msetcat_done", &[&mid]),
                None,
                Some("success"),
            ),
            self.back_button(cb("a_mat", &[&mid])),
        ]);
        builder.as_markup()
    }

    /// Wizard navigation for file/text steps.
    pub fn wizard_files_step(&self) -> InlineKeyboardMarkup {
        InlineKeyboardBuilder::new()
            .row([self.button(
                self.r.t("common.done"),
                cb("a_mfiles_done", &[]),
                None,
                Some("success"),
            )])
            .row([
                self.back_button(cb("a_mback", &[])),
                self.labeled("common.cancel", cb("a_mcancel", &[])),
            ])
            .as_markup()
    }

    pub fn wizard_text_step(&self, skippable: bool) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        if skippable {
            builder = builder.row([self.plain(self.r.t("common.skip"), cb("a_mskip", &[]))]);
        }
        builder
            .row([
                self.back_button(cb("a_mback", &[])),
                self.labeled("common.cancel", cb("a_mcancel", &[])),
            ])
            .as_markup()
    }

    pub fn wizard_preview(&self) -> InlineKeyboardMarkup {
        InlineKeyboardBuilder::new()
            .row([self.button(
                self.r.t("dialog.material.publish"),
                cb("a_mconfirm", &[]),
                None,
                Some("success"),
            )])
            .row([
                self.back_button(cb("a_mback", &[])),
                self.labeled("common.cancel", cb("a_mcancel", &[])),
            ])
            .as_markup()
    }

    pub fn admin_emoji_home(&self, count: i64) -> InlineKeyboardMarkup {
        InlineKeyboardBuilder::new()
            .row([self.plain(self.r.t("admin.import_pack"), cb("a_eimport", &[]))])
            .row([self.plain(
                self.r
                    .tf("admin.browse_emoji", &[("count", &count.to_string())]),
                cb("a_elist", &["0"]),
            )])
            .row([self.back_button(cb("a_menu", &[]))])
            .as_markup()
    }

    pub fn admin_emoji_list(
        &self,
        emoji: &[CustomEmoji],
        page: &Page,
        offset: usize,
    ) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        // Real custom emoji icon plus a short caption (label or registry
        // number): entries sharing a fallback Unicode emoji stay distinct.
        let buttons: Vec<InlineKeyboardButton> = emoji
            .iter()
            .enumerate()
            .map(|(idx, item)| {
                let index = (offset + idx).to_string();
                self.button(
                    emoji_caption(item, offset + idx),
                    cb("a_eitem", &[&index]),
                    Some(item.custom_emoji_id.as_str()),
                    None,
                )
            })
            .collect();
        for row in buttons.chunks(EMOJI_GRID_COLUMNS) {
            builder = builder.row(row.to_vec());
        }
        let pager: Vec<InlineKeyboardButton> =
            self.pager(page, |p| cb("a_elist", &[&p.to_string()]));
        if !pager.is_empty() {
            builder = builder.row(pager);
        }
        builder = builder.row([self.back_button(cb("a_emoji", &[]))]);
        builder.as_markup()
    }

    pub fn admin_emoji_item(&self, index: usize) -> InlineKeyboardMarkup {
        let idx = index.to_string();
        InlineKeyboardBuilder::new()
            .row([self.plain(self.r.t("admin.set_label"), cb("a_elabel", &[&idx]))])
            .row([self.plain(
                self.r.t("admin.assign_category"),
                cb("a_eassign_cat", &[&idx]),
            )])
            .row([self.plain(
                self.r.t("admin.assign_status"),
                cb("a_eassign_status", &[&idx]),
            )])
            .row([self.back_button(cb("a_elist", &["0"]))])
            .as_markup()
    }

    /// Icon picker used by the IconPick dialog (paginated, four icons per row).
    /// Each button carries the real `icon_custom_emoji_id` plus a short
    /// caption (label or registry number). Admins can also send a custom
    /// emoji directly in the chat (handled in handlers/dialogs.rs).
    pub fn icon_picker(
        &self,
        emoji: &[CustomEmoji],
        page: &Page,
        offset: usize,
    ) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        let buttons: Vec<InlineKeyboardButton> = emoji
            .iter()
            .enumerate()
            .map(|(idx, item)| {
                let index = (offset + idx).to_string();
                self.button(
                    emoji_caption(item, offset + idx),
                    cb("a_ipick", &[&index]),
                    Some(item.custom_emoji_id.as_str()),
                    None,
                )
            })
            .collect();
        for row in buttons.chunks(EMOJI_GRID_COLUMNS) {
            builder = builder.row(row.to_vec());
        }
        let pager: Vec<InlineKeyboardButton> =
            self.pager(page, |p| cb("a_ipage", &[&p.to_string()]));
        if !pager.is_empty() {
            builder = builder.row(pager);
        }
        builder = builder.row([
            self.plain(self.r.t("dialog.icon_clear"), cb("a_iclear", &[])),
            self.labeled("common.cancel", cb("a_icancel", &[])),
        ]);
        builder.as_markup()
    }

    pub fn assign_category_picker(
        &self,
        categories: &[Category],
        emoji_index: usize,
    ) -> InlineKeyboardMarkup {
        let idx = emoji_index.to_string();
        let mut builder = InlineKeyboardBuilder::new();
        for category in categories {
            let id = category.id.to_string();
            builder = builder
                .row([self.category_button(category, cb("a_eassign_cat_set", &[&idx, &id]))]);
        }
        builder = builder.row([self.back_button(cb("a_eitem", &[&idx]))]);
        builder.as_markup()
    }

    pub fn assign_status_picker(
        &self,
        statuses: &[Status],
        emoji_index: usize,
    ) -> InlineKeyboardMarkup {
        let idx = emoji_index.to_string();
        let mut builder = InlineKeyboardBuilder::new();
        for status in statuses {
            let id = status.id.to_string();
            builder =
                builder.row([self.status_button(status, cb("a_eassign_status_set", &[&idx, &id]))]);
        }
        builder = builder.row([self.back_button(cb("a_eitem", &[&idx]))]);
        builder.as_markup()
    }

    pub fn admin_admins(&self, admins: &[crate::domain::User]) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        for admin in admins {
            let id = admin.id.to_string();
            builder = builder.row([self
                .labeled("admin.remove_admin", cb("a_adel", &[&id]))
                .style("danger")]);
        }
        builder = builder.row([
            self.plain(self.r.t("admin.add_admin"), cb("a_aadd", &[])),
            self.back_button(cb("a_menu", &[])),
        ]);
        builder.as_markup()
    }

    pub fn admin_settings(&self, settings: &SettingsView) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        builder = builder.row([self.plain(
            self.r.tf(
                "admin.set_name",
                &[("value", &truncate(&settings.bot_name, 20))],
            ),
            cb("a_set", &["bot_name"]),
        )]);
        builder = builder.row([self.labeled("admin.localization", cb("a_loc", &[]))]);
        builder = builder.row([self.plain(
            self.r.tf(
                "admin.set_page_size",
                &[("value", &settings.page_size.to_string())],
            ),
            cb("a_set", &["page_size"]),
        )]);
        builder = builder.row([self.plain(
            self.r
                .tf("admin.set_locale", &[("value", &settings.default_locale)]),
            cb("a_set", &["default_locale"]),
        )]);
        builder = builder.row([
            self.plain(self.r.t("admin.upload_banner"), cb("a_banner", &[])),
            self.plain(self.r.t("admin.clear_banner"), cb("a_banner_clear", &[])),
        ]);
        let section_label = |key: &str, enabled: bool| {
            let mark = if enabled {
                self.r.t("common.enabled")
            } else {
                self.r.t("common.disabled")
            };
            format!("{} ({mark})", self.r.t(key))
        };
        builder = builder.row([self.plain(
            section_label("admin.rich_menu", settings.rich_menu_enabled),
            cb("a_toggle", &["rich"]),
        )]);
        builder = builder.row([self.plain(
            section_label("admin.menu_title", settings.menu_title_enabled),
            cb("a_toggle", &["title"]),
        )]);
        builder = builder.row([self.plain(
            section_label("admin.branding", settings.branding_enabled),
            cb("a_toggle", &["branding"]),
        )]);
        builder = builder.row([self.plain(
            section_label("admin.section_search", settings.sections.search),
            cb("a_section", &["search"]),
        )]);
        builder = builder.row([self.plain(
            section_label("admin.section_latest", settings.sections.latest),
            cb("a_section", &["latest"]),
        )]);
        builder = builder.row([self.plain(
            section_label("admin.section_language", settings.sections.language),
            cb("a_section", &["language"]),
        )]);
        builder = builder.row([self.back_button(cb("a_menu", &[]))]);
        builder.as_markup()
    }

    pub fn admin_audit(&self, page: &Page) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        let pager: Vec<InlineKeyboardButton> =
            self.pager(page, |p| cb("a_audit", &[&p.to_string()]));
        if !pager.is_empty() {
            builder = builder.row(pager);
        }
        builder = builder.row([self.back_button(cb("a_menu", &[]))]);
        builder.as_markup()
    }

    pub fn admin_stats(&self) -> InlineKeyboardMarkup {
        InlineKeyboardBuilder::new()
            .row([self.labeled("admin.stats", cb("a_stats", &[]))])
            .row([self.back_button(cb("a_menu", &[]))])
            .as_markup()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::settings::Sections;

    fn locales() -> Locales {
        Locales::load_embedded().expect("embedded locales load")
    }

    fn settings() -> SettingsView {
        SettingsView {
            bot_name: "RustDepot".into(),
            banner_file_id: None,
            banner_kind: "photo".into(),
            default_locale: "en".into(),
            page_size: 8,
            emoji_pack: None,
            sections: Sections::default(),
            rich_menu_enabled: true,
            branding_enabled: true,
            menu_title_enabled: false,
        }
    }

    fn category(id: i64, icon: Option<&str>) -> Category {
        Category {
            id,
            parent_id: None,
            name: format!("Cat{id}"),
            description: String::new(),
            icon_emoji_id: icon.map(str::to_string),
            banner_file_id: None,
            position: id,
            is_hidden: false,
            created_at: 0,
            updated_at: 0,
        }
    }

    fn emoji(id: &str, label: &str) -> CustomEmoji {
        CustomEmoji {
            custom_emoji_id: id.into(),
            set_name: "IconsEmoji_JABA".into(),
            fallback_emoji: Some("📁".into()),
            label: label.into(),
            position: id.trim_start_matches("id").parse::<i64>().unwrap() - 1,
            created_at: 0,
        }
    }

    fn txt(b: &InlineKeyboardButton) -> &str {
        &b.text
    }

    fn all_callbacks(markup: &InlineKeyboardMarkup) -> Vec<String> {
        markup
            .inline_keyboard
            .iter()
            .flatten()
            .filter_map(|b| b.callback_data.as_deref().map(str::to_owned))
            .collect()
    }

    #[test]
    fn main_menu_two_columns_seed_categories_fit_one_page_without_pager() {
        let locales = locales();
        let kb = Kb::new(&locales, "en", true);
        // The seed creates 11 root categories (10 models + "Other models").
        let cats: Vec<Category> = (1..=11)
            .map(|i| category(i, Some(&format!("icon{i}"))))
            .collect();
        let page = Page::new(0, MAIN_MENU_PAGE_SIZE, cats.len() as i64);
        let markup = kb.main_menu(&settings(), &cats, &page);
        let rows = &markup.inline_keyboard;
        // 6 category rows (5x2 + 1x1) + sections row + language row; NO pager.
        assert_eq!(rows.len(), 8, "rows: {rows:?}");
        for row in rows[..5].iter() {
            assert_eq!(row.len(), MAIN_MENU_COLUMNS);
        }
        assert_eq!(rows[5].len(), 1);
        // Real custom emoji icons travel on the buttons; captions stay short.
        assert_eq!(rows[0][0].icon_custom_emoji_id.as_deref(), Some("icon1"));
        assert_eq!(custom_button_label(txt(&rows[0][0])), ("📁", "Cat1"));
        assert_eq!(rows[0][1].icon_custom_emoji_id.as_deref(), Some("icon2"));
        // Sections row: Search | Latest; then the Language row below.
        assert_eq!(rows[6].len(), 2);
        assert_eq!(rows[6][0].callback_data.as_deref(), Some("rd.search"));
        assert_eq!(rows[6][1].callback_data.as_deref(), Some("rd.latest.0"));
        assert_eq!(rows[7][0].callback_data.as_deref(), Some("rd.lang"));
        // Pager hidden while everything fits on one page.
        assert!(
            !all_callbacks(&markup)
                .iter()
                .any(|c| c.starts_with("rd.menu."))
        );
    }

    #[test]
    fn main_menu_pager_appears_only_when_categories_overflow() {
        let locales = locales();
        let kb = Kb::new(&locales, "en", true);
        let cats: Vec<Category> = (1..=12).map(|i| category(i, None)).collect();
        // 13 total root categories, 12 shown on page 0 -> a second page exists.
        let page = Page::new(0, MAIN_MENU_PAGE_SIZE, 13);
        let markup = kb.main_menu(&settings(), &cats, &page);
        let rows = &markup.inline_keyboard;
        assert_eq!(
            rows.len(),
            9,
            "6 category rows + pager + sections + language"
        );
        assert!(
            rows[6]
                .iter()
                .any(|b| b.callback_data.as_deref() == Some("rd.menu.1")),
            "next-page button present: {:?}",
            rows[6]
        );
        // Without an assigned icon the button falls back to plain text.
        assert_eq!(rows[0][0].icon_custom_emoji_id, None);
        assert!(txt(&rows[0][0]).starts_with('📁'));
    }

    #[test]
    fn icon_picker_grid_four_per_row_with_real_ids_and_number_captions() {
        let locales = locales();
        let kb = Kb::new(&locales, "en", true);
        let items: Vec<CustomEmoji> = (194..=200).map(|i| emoji(&format!("id{i}"), "")).collect();
        let page = Page::new(0, 30, items.len() as i64);
        let markup = kb.icon_picker(&items, &page, 0);
        let rows = &markup.inline_keyboard;
        // 4 + 3 icon buttons, then the clear/cancel row; no pager (one page).
        assert_eq!(rows.len(), 3, "rows: {rows:?}");
        assert_eq!(rows[0].len(), EMOJI_GRID_COLUMNS);
        assert_eq!(rows[1].len(), 3);
        for (i, button) in rows.iter().take(2).flatten().enumerate() {
            assert_eq!(
                button.icon_custom_emoji_id.as_deref(),
                Some(format!("id{}", 194 + i).as_str())
            );
            assert_eq!(txt(button), format!("#{}", 194 + i));
            assert_eq!(
                button.callback_data.as_deref(),
                Some(format!("rd.a_ipick.{i}").as_str())
            );
        }
        assert_eq!(rows[2][0].callback_data.as_deref(), Some("rd.a_iclear"));
        assert_eq!(rows[2][1].callback_data.as_deref(), Some("rd.a_icancel"));
    }

    #[test]
    fn icon_picker_uses_label_caption_and_drops_icons_when_disabled() {
        let locales = locales();
        let items = vec![emoji("id1", "Fire"), emoji("id2", "")];
        let page = Page::new(0, 30, 2);

        let kb_on = Kb::new(&locales, "en", true);
        let markup = kb_on.icon_picker(&items, &page, 0);
        assert_eq!(txt(&markup.inline_keyboard[0][0]), "Fire");
        assert_eq!(
            markup.inline_keyboard[0][0].icon_custom_emoji_id.as_deref(),
            Some("id1")
        );
        assert_eq!(txt(&markup.inline_keyboard[0][1]), "#2");

        // Fallback: icons disabled process-wide -> plain buttons, no icon ids.
        let kb_off = Kb::new(&locales, "en", false);
        let markup = kb_off.icon_picker(&items, &page, 0);
        assert!(
            markup.inline_keyboard[0]
                .iter()
                .all(|b| b.icon_custom_emoji_id.is_none())
        );
        assert_eq!(txt(&markup.inline_keyboard[0][0]), "Fire");
    }

    #[test]
    fn admin_emoji_list_shows_real_icons_with_registry_numbers() {
        let locales = locales();
        let kb = Kb::new(&locales, "en", true);
        // Entries sharing the same fallback Unicode emoji must stay distinct.
        let items = vec![emoji("id1", ""), emoji("id2", ""), emoji("id3", "Star")];
        let page = Page::new(0, 30, 3);
        let markup = kb.admin_emoji_list(&items, &page, 0);
        let rows = &markup.inline_keyboard;
        assert_eq!(rows.len(), 2, "one grid row + back row");
        assert_eq!(rows[0].len(), 3);
        assert_eq!(txt(&rows[0][0]), "#1");
        assert_eq!(txt(&rows[0][1]), "#2");
        assert_eq!(txt(&rows[0][2]), "Star");
        for (i, b) in rows[0].iter().enumerate() {
            assert_eq!(
                b.icon_custom_emoji_id.as_deref(),
                Some(format!("id{}", i + 1).as_str())
            );
            assert_eq!(
                b.callback_data.as_deref(),
                Some(format!("rd.a_eitem.{i}").as_str())
            );
        }
        assert_eq!(rows[1][0].callback_data.as_deref(), Some("rd.a_emoji"));

        // Offset keeps captions/callbacks aligned with absolute registry indexes.
        let markup = kb.admin_emoji_list(&items[1..], &page, 1);
        assert_eq!(txt(&markup.inline_keyboard[0][0]), "#2");
        assert_eq!(
            markup.inline_keyboard[0][0].callback_data.as_deref(),
            Some("rd.a_eitem.1")
        );
    }
}
