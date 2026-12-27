//! THE keyboard system (single system, AGENTS.md §5.2).
//! All inline keyboards are built here. Custom emoji icons and colored button
//! styles are applied only here, with a plain fallback when icons are disabled.

use telers::types::{InlineKeyboardButton, InlineKeyboardMarkup};
use telers::utils::keyboard::InlineKeyboardBuilder;

use crate::bot::callback::pack;
use crate::bot::rendering::{Renderer, truncate};
use crate::domain::{Category, CustomEmoji, Material, Status};
use crate::localization::Locales;
use crate::services::catalog::Page;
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

pub struct Kb<'a> {
    pub r: Renderer<'a>,
    pub icons: bool,
}

impl<'a> Kb<'a> {
    pub fn new(locales: &'a Locales, locale: &'a str, icons: bool) -> Self {
        Self {
            r: Renderer::new(locales, locale),
            icons,
        }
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
        let name = truncate(&category.name, 40);
        match (self.icons, category.icon_emoji_id.as_deref()) {
            (true, Some(icon)) => self.button(name, callback, Some(icon), None),
            _ => self.plain(format!("📁 {name}"), callback),
        }
    }

    fn status_button(&self, status: &Status, callback: String) -> InlineKeyboardButton {
        let name = truncate(&status.name, 40);
        match (self.icons, status.icon_emoji_id.as_deref()) {
            (true, Some(icon)) => self.button(name, callback, Some(icon), None),
            _ => self.plain(format!("🏷 {name}"), callback),
        }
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
            row.push(self.plain(self.r.t("common.prev"), mk(page.number - 1)));
        }
        if page.total_pages() > 1 {
            row.push(self.plain(self.r.page_label(page), "rd.noop".to_string()));
        }
        if page.has_next() {
            row.push(self.plain(self.r.t("common.next"), mk(page.number.saturating_add(1))));
        }
        row
    }

    fn back_button(&self, callback: String) -> InlineKeyboardButton {
        self.plain(self.r.t("common.back"), callback)
    }

    // ----- user keyboards -----

    pub fn main_menu(
        &self,
        settings: &SettingsView,
        categories: &[Category],
        page: &Page,
    ) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        for category in categories {
            let id = category.id.to_string();
            builder = builder.row([self.category_button(category, cb("cat", &[&id, "0", "0"]))]);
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
            sections.push(self.plain(self.r.t("menu.latest"), cb("latest", &["0"])));
        }
        if !sections.is_empty() {
            builder = builder.row(sections);
        }
        if settings.sections.language {
            builder = builder.row([self.plain(self.r.t("menu.language"), cb("lang", &[]))]);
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
            self.plain(self.r.t("admin.categories"), cb("a_cats", &[])),
        ]);
        builder = builder.row([
            self.plain(self.r.t("admin.statuses"), cb("a_statuses", &[])),
            self.plain(self.r.t("admin.emoji"), cb("a_emoji", &[])),
        ]);
        if is_owner {
            builder = builder.row([self.plain(self.r.t("admin.admins"), cb("a_admins", &[]))]);
        }
        builder = builder.row([
            self.plain(self.r.t("admin.stats"), cb("a_stats", &[])),
            self.plain(self.r.t("admin.audit"), cb("a_audit", &["0"])),
        ]);
        builder = builder.row([self.plain(self.r.t("admin.settings"), cb("a_settings", &[]))]);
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
            self.button(
                self.r.t("admin.delete"),
                cb("a_mdel", &[&id]),
                None,
                Some("danger"),
            ),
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
            .row([self.button(
                self.r.t("common.confirm"),
                cb(yes_action, yes_args),
                None,
                Some("success"),
            )])
            .row([self.button(
                self.r.t("common.cancel"),
                cb(no_action, no_args),
                None,
                Some("danger"),
            )])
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
            let hidden = if view.is_hidden {
                self.r.t("admin.hidden_mark")
            } else {
                String::new()
            };
            let label = format!("{hidden}📁 {prefix}{}", truncate(&view.name, 30));
            builder = builder.row([self.plain(label, cb("a_cat", &[&id]))]);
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
            self.button(
                self.r.t("admin.delete"),
                cb("a_cdel", &[&id]),
                None,
                Some("danger"),
            ),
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
                self.button(
                    self.r.t("admin.delete"),
                    cb("a_sdel", &[&id]),
                    None,
                    Some("danger"),
                ),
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
            self.plain(self.r.t("common.cancel"), cb("a_mcancel", &[])),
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
            let button = match (self.icons, category.icon_emoji_id.as_deref()) {
                (true, Some(icon)) => self.button(
                    format!("{mark}{name}"),
                    cb("a_mcat", &[&id]),
                    Some(icon),
                    None,
                ),
                _ => self.plain(format!("{mark}📁 {name}"), cb("a_mcat", &[&id])),
            };
            builder = builder.row([button]);
        }
        builder = builder.row([
            self.button(
                self.r.t("common.done"),
                cb("a_mcat_done", &[]),
                None,
                Some("success"),
            ),
            self.plain(self.r.t("common.cancel"), cb("a_mcancel", &[])),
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
            builder = builder
                .row([self.plain(format!("{mark}📁 {name}"), cb("a_msetcat", &[&mid, &id]))]);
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
                self.plain(self.r.t("common.cancel"), cb("a_mcancel", &[])),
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
                self.plain(self.r.t("common.cancel"), cb("a_mcancel", &[])),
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
                self.plain(self.r.t("common.cancel"), cb("a_mcancel", &[])),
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
        for (idx, item) in emoji.iter().enumerate() {
            let index = (offset + idx).to_string();
            let label = if item.label.is_empty() {
                item.fallback_emoji
                    .clone()
                    .unwrap_or_else(|| "❓".to_string())
            } else {
                truncate(&item.label, 30)
            };
            builder = builder.row([self.plain(
                format!("{} {label}", item.fallback_emoji.as_deref().unwrap_or("◻️")),
                cb("a_eitem", &[&index]),
            )]);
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

    /// Icon picker used by the IconPick dialog (paginated).
    pub fn icon_picker(
        &self,
        emoji: &[CustomEmoji],
        page: &Page,
        offset: usize,
    ) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        for (idx, item) in emoji.iter().enumerate() {
            let index = (offset + idx).to_string();
            let label = if item.label.is_empty() {
                item.fallback_emoji
                    .clone()
                    .unwrap_or_else(|| "❓".to_string())
            } else {
                truncate(&item.label, 30)
            };
            builder = builder.row([self.button(
                label,
                cb("a_ipick", &[&index]),
                Some(item.custom_emoji_id.as_str()),
                None,
            )]);
        }
        let pager: Vec<InlineKeyboardButton> =
            self.pager(page, |p| cb("a_ipage", &[&p.to_string()]));
        if !pager.is_empty() {
            builder = builder.row(pager);
        }
        builder = builder.row([
            self.plain(self.r.t("dialog.icon_clear"), cb("a_iclear", &[])),
            self.plain(self.r.t("common.cancel"), cb("a_icancel", &[])),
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
            builder = builder.row([self.button(
                self.r.t("admin.remove_admin"),
                cb("a_adel", &[&id]),
                None,
                Some("danger"),
            )]);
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
        builder = builder.row([self.plain(
            self.r.t("admin.edit_description"),
            cb("a_set", &["bot_description"]),
        )]);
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
            .row([self.plain(self.r.t("admin.stats"), cb("a_stats", &[]))])
            .row([self.back_button(cb("a_menu", &[]))])
            .as_markup()
    }
}
