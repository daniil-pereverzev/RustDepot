//! Keyboards for per-locale greeting/footer administration.
//!
//! This is part of the single keyboard system: callbacks still use the shared
//! codec and every button is constructed by `Kb`.

use telers::types::InlineKeyboardMarkup;
use telers::utils::keyboard::InlineKeyboardBuilder;

use super::{Kb, cb};
use crate::config::SUPPORTED_LOCALES;
use crate::services::localization as service;

impl Kb<'_> {
    pub fn admin_localization(&self) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        for locale in SUPPORTED_LOCALES {
            builder = builder.row([self.plain(
                format!("🌐 {}", locale.to_uppercase()),
                cb("a_loc", &[locale]),
            )]);
        }
        builder = builder.row([self.back_button(cb("a_settings", &[]))]);
        builder.as_markup()
    }

    pub fn admin_localization_locale(&self, locale: &str) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        builder = builder.row([self.plain(
            self.r.t("admin.edit_greeting"),
            cb("a_loc", &[locale, "ge"]),
        )]);
        builder = builder.row([
            self.plain(
                self.r.t("admin.preview_greeting"),
                cb("a_loc", &[locale, "gp"]),
            ),
            self.plain(
                self.toggle_label("admin.toggle_greeting", locale, service::GREETING_ENABLED),
                cb("a_loc", &[locale, "gt"]),
            ),
        ]);
        builder = builder.row([self.button(
            self.r.t("admin.reset_greeting"),
            cb("a_loc", &[locale, "gr"]),
            None,
            Some("danger"),
        )]);
        builder =
            builder.row([self.plain(self.r.t("admin.edit_footer"), cb("a_loc", &[locale, "ff"]))]);
        builder = builder.row([
            self.plain(
                self.r.t("admin.preview_footer"),
                cb("a_loc", &[locale, "fp"]),
            ),
            self.plain(
                self.toggle_label("admin.toggle_footer", locale, service::FOOTER_ENABLED),
                cb("a_loc", &[locale, "ft"]),
            ),
        ]);
        builder = builder.row([self.button(
            self.r.t("admin.reset_footer"),
            cb("a_loc", &[locale, "fr"]),
            None,
            Some("danger"),
        )]);
        builder = builder.row([self.back_button(cb("a_loc", &[]))]);
        builder.as_markup()
    }

    pub fn admin_localization_fields(&self, locale: &str) -> InlineKeyboardMarkup {
        let mut builder = InlineKeyboardBuilder::new();
        for (code, _key, label_key) in service::FOOTER_FIELDS {
            builder =
                builder.row([self.plain(self.r.t(label_key), cb("a_loc", &[locale, "fe", code]))]);
        }
        builder = builder.row([self.back_button(cb("a_loc", &[locale]))]);
        builder.as_markup()
    }

    fn toggle_label(&self, label_key: &str, locale: &str, value_key: &str) -> String {
        let enabled = self.r.locales.text(locale, value_key) == "1";
        let value = self.r.t(if enabled {
            "common.enabled"
        } else {
            "common.disabled"
        });
        self.r.tf(label_key, &[("value", &value)])
    }
}
