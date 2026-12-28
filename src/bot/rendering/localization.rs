//! Admin localization screens and the classic-HTML footer fallback.

use crate::bot::rendering::{Renderer, escape_html, rich};
use crate::config::SUPPORTED_LOCALES;
use crate::services::localization as service;

pub const SPONSOR_FALLBACK: &str = "⚡";

#[derive(Clone)]
pub struct Footer {
    pub(super) lines: [FooterLine; 2],
}

#[derive(Clone)]
pub(super) struct FooterLine {
    pub label: String,
    pub separator: &'static str,
    pub name: String,
    pub url: String,
}

impl Footer {
    pub fn html(&self, sponsor_icon: Option<&str>) -> String {
        let bolt = sponsor_icon.map_or_else(
            || SPONSOR_FALLBACK.to_owned(),
            |id| format!("<tg-emoji emoji-id=\"{id}\">{SPONSOR_FALLBACK}</tg-emoji>"),
        );
        let [sponsor, developer] = &self.lines;
        format!("{bolt} {}\n{}", sponsor.html(), developer.html())
    }
}

impl FooterLine {
    fn html(&self) -> String {
        let label = inline_html(&self.label, rich::validate_inline);
        let name = inline_html(&self.name, rich::validate_inline_no_links);
        if rich::valid_link(&self.url) {
            let url = escape_html(&self.url);
            format!("{label}{}<a href=\"{url}\">{name}</a>", self.separator)
        } else {
            format!("{label}{}{name}", self.separator)
        }
    }
}

fn inline_html(value: &str, validate: fn(&str) -> bool) -> String {
    if validate(value) {
        value.to_string()
    } else {
        escape_html(value)
    }
}

impl Renderer<'_> {
    fn override_status(&self, locale: &str, keys: &[&str]) -> String {
        let customized = keys
            .iter()
            .any(|key| self.locales.has_override(locale, key));
        self.t(if customized {
            "admin.status_custom"
        } else {
            "admin.status_default"
        })
    }

    fn locale_lines(&self, locale: &str) -> String {
        let locale = locale.to_uppercase();
        let greeting = self.override_status(
            &locale.to_lowercase(),
            &[service::GREETING, service::GREETING_ENABLED],
        );
        let mut footer_keys = vec![service::FOOTER_ENABLED];
        footer_keys.extend(service::FOOTER_CONTENT_KEYS);
        let footer = self.override_status(&locale.to_lowercase(), &footer_keys);
        format!(
            "{}\n{}",
            self.tf(
                "admin.locale_greeting",
                &[("locale", &locale), ("status", &greeting)]
            ),
            self.tf(
                "admin.locale_footer",
                &[("locale", &locale), ("status", &footer)]
            )
        )
    }

    pub fn localization_view(&self) -> String {
        let mut text = self.t("admin.localization_title");
        for locale in SUPPORTED_LOCALES {
            text.push_str("\n\n");
            text.push_str(&self.locale_lines(locale));
        }
        text
    }

    pub fn localization_locale_view(&self, locale: &str) -> String {
        format!(
            "{}\n\n{}",
            self.t("admin.localization_title"),
            self.locale_lines(locale)
        )
    }

    pub fn footer_fields_view(&self, locale: &str) -> String {
        self.tf(
            "admin.footer_fields_title",
            &[("locale", &locale.to_uppercase())],
        )
    }

    /// Read the same localized credits once for rich and classic delivery.
    pub fn footer_view(&self) -> Option<Footer> {
        if self.locales.text(self.locale, service::FOOTER_ENABLED) != "1" {
            return None;
        }
        let value = |key: &str| self.locales.text(self.locale, key);
        Some(Footer {
            lines: [
                FooterLine {
                    label: value(service::FOOTER_HOSTED_BY)
                        .trim_start_matches("⚡ ")
                        .into(),
                    separator: " · ",
                    name: value(service::FOOTER_HOSTING_NAME),
                    url: value(service::FOOTER_HOSTING_URL),
                },
                FooterLine {
                    label: value(service::FOOTER_DEVELOPED_BY),
                    separator: " ",
                    name: value(service::FOOTER_DEVELOPER_NAME),
                    url: value(service::FOOTER_DEVELOPER_URL),
                },
            ],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::settings::Sections;
    use crate::localization::Locales;
    use crate::services::settings::SettingsView;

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

    #[test]
    fn classic_rendering_escapes_invalid_formatting_without_double_escaping_entities() {
        let locales = Locales::load_embedded().unwrap();
        let renderer = Renderer::new(&locales, "en");
        locales.set_override("en", service::GREETING, "Raw & <b>bold</b>".to_string());
        let invalid = renderer.main_menu(&settings());
        assert!(invalid.contains("Raw &amp; &lt;b&gt;bold&lt;/b&gt;"));

        locales.set_override(
            "en",
            service::GREETING,
            "<b>Bold</b> &amp; more".to_string(),
        );
        let valid = renderer.main_menu(&settings());
        assert!(valid.contains("<b>Bold</b> &amp; more"));
        assert!(!valid.contains("&amp;amp;"));

        locales.set_override("en", service::FOOTER_HOSTED_BY, "A &amp; B".to_string());
        let footer = renderer.footer_view().expect("classic footer").html(None);
        assert!(footer.contains("A &amp; B"));
        assert!(!footer.contains("A &amp;amp; B"));

        locales.set_override(
            "en",
            service::FOOTER_HOSTING_NAME,
            "<a href=\"https://inner.example\">Foxter</a>".to_string(),
        );
        let footer = renderer.footer_view().expect("classic footer").html(None);
        let hosting_line = footer.lines().next().expect("hosting line");
        assert_eq!(hosting_line.matches("<a href=").count(), 1);
        assert!(hosting_line.contains("&lt;a href="));
    }
}
