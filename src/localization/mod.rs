//! Central localization with admin overrides.
//!
//! Lookup order: locale override from the database → embedded locale JSON →
//! English override/JSON → key name. Instance-default locale selection stays
//! in `services::settings::locale_for`; this module only resolves strings.

use std::collections::HashMap;
use std::sync::RwLock;

use crate::error::{AppError, Result};

#[derive(Debug, Default)]
struct Overrides {
    maps: RwLock<HashMap<String, HashMap<String, String>>>,
}

impl Overrides {
    fn get(&self, locale: &str, key: &str) -> Option<String> {
        self.maps
            .read()
            .unwrap_or_else(|err| err.into_inner())
            .get(locale)
            .and_then(|map| map.get(key))
            .cloned()
    }

    fn set(&self, locale: &str, key: &str, value: String) {
        self.maps
            .write()
            .unwrap_or_else(|err| err.into_inner())
            .entry(locale.to_string())
            .or_default()
            .insert(key.to_string(), value);
    }

    fn clear(&self, locale: &str, key: &str) {
        if let Some(map) = self
            .maps
            .write()
            .unwrap_or_else(|err| err.into_inner())
            .get_mut(locale)
        {
            map.remove(key);
        }
    }
}

#[derive(Debug)]
pub struct Locales {
    maps: HashMap<String, HashMap<String, String>>,
    overrides: Overrides,
}

impl Locales {
    /// Load the embedded locale files.
    pub fn load_embedded() -> Result<Self> {
        let mut maps = HashMap::new();
        for (code, raw) in [
            ("en", include_str!("../../locales/en.json")),
            ("uk", include_str!("../../locales/uk.json")),
            ("ru", include_str!("../../locales/ru.json")),
        ] {
            let map: HashMap<String, String> = serde_json::from_str(raw)
                .map_err(|e| AppError::Internal(format!("locale {code}: {e}")))?;
            maps.insert(code.to_string(), map);
        }
        Ok(Self {
            maps,
            overrides: Overrides::default(),
        })
    }

    /// Raw lookup with admin overrides, embedded-locale fallback, English,
    /// then the key itself. The owned return value keeps RwLock guards short.
    pub fn get(&self, locale: &str, key: &str) -> String {
        if let Some(value) = self.overrides.get(locale, key) {
            return value;
        }
        if let Some(value) = self.maps.get(locale).and_then(|map| map.get(key)).cloned() {
            return value;
        }
        if let Some(value) = self.overrides.get("en", key) {
            return value;
        }
        self.maps
            .get("en")
            .and_then(|map| map.get(key))
            .cloned()
            .unwrap_or_else(|| key.to_string())
    }

    /// Translate with `{placeholder}` substitution.
    /// Values are inserted as-is: callers must HTML-escape user content
    /// before passing it here.
    pub fn t(&self, locale: &str, key: &str, args: &[(&str, &str)]) -> String {
        let mut text = self.get(locale, key);
        for (name, value) in args {
            text = text.replace(&format!("{{{name}}}"), value);
        }
        text
    }

    /// Translate without arguments.
    pub fn text(&self, locale: &str, key: &str) -> String {
        self.get(locale, key)
    }

    /// All keys of an embedded locale (used by tests).
    pub fn keys(&self, locale: &str) -> Vec<&str> {
        self.maps
            .get(locale)
            .map(|m| m.keys().map(String::as_str).collect())
            .unwrap_or_default()
    }

    /// Update the in-memory override after the database write succeeds.
    pub fn set_override(&self, locale: &str, key: &str, value: String) {
        self.overrides.set(locale, key, value);
    }

    /// Remove an in-memory override after the database delete succeeds.
    pub fn clear_override(&self, locale: &str, key: &str) {
        self.overrides.clear(locale, key);
    }

    pub fn has_override(&self, locale: &str, key: &str) -> bool {
        self.overrides.get(locale, key).is_some()
    }

    /// Replace all overrides from persistent storage during startup.
    pub fn replace_overrides(&self, values: Vec<(String, String, String)>) {
        let mut maps = self
            .overrides
            .maps
            .write()
            .unwrap_or_else(|err| err.into_inner());
        maps.clear();
        for (locale, key, value) in values {
            maps.entry(locale).or_default().insert(key, value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_chain_works() {
        let locales = Locales::load_embedded().expect("locales load");
        assert!(!locales.get("en", "common.back").is_empty());
        assert_eq!(
            locales.get("de", "common.back"),
            locales.get("en", "common.back")
        );
        assert_eq!(locales.get("en", "no.such.key"), "no.such.key");
    }

    #[test]
    fn overrides_are_per_locale_and_removable() {
        let locales = Locales::load_embedded().expect("locales load");
        let default = locales.get("ru", "menu.default_description");
        locales.set_override(
            "ru",
            "menu.default_description",
            "Русское приветствие".into(),
        );
        locales.set_override(
            "uk",
            "menu.default_description",
            "Українське привітання".into(),
        );
        assert_eq!(
            locales.get("ru", "menu.default_description"),
            "Русское приветствие"
        );
        assert_eq!(
            locales.get("uk", "menu.default_description"),
            "Українське привітання"
        );
        assert_ne!(
            locales.get("en", "menu.default_description"),
            "Русское приветствие"
        );
        locales.clear_override("ru", "menu.default_description");
        assert_eq!(locales.get("ru", "menu.default_description"), default);
    }

    #[test]
    fn placeholder_substitution() {
        let locales = Locales::load_embedded().expect("locales load");
        let out = locales.t("en", "common.page", &[("current", "2"), ("total", "5")]);
        assert!(out.contains('2') && out.contains('5'));
        assert!(!out.contains("{current}"));
    }

    #[test]
    fn locales_have_same_keys() {
        let locales = Locales::load_embedded().expect("locales load");
        let en: std::collections::HashSet<&str> = locales.keys("en").into_iter().collect();
        for locale in ["uk", "ru"] {
            let other: std::collections::HashSet<&str> = locales.keys(locale).into_iter().collect();
            assert_eq!(en, other, "locale {locale} key set differs from en");
        }
    }
}
