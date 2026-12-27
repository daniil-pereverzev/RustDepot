//! Localization: embedded JSON locales with fallback
//! (user locale -> instance default -> en -> key name).
//!
//! Locale files live in `locales/{en,uk,ru}.json` as flat objects
//! `"key": "text"` with `{placeholder}` interpolation.

use std::collections::HashMap;

use crate::error::{AppError, Result};

#[derive(Debug)]
pub struct Locales {
    maps: HashMap<String, HashMap<String, String>>,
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
        Ok(Self { maps })
    }

    /// Raw lookup with fallback to English, then to the key itself.
    pub fn get<'a>(&'a self, locale: &str, key: &'a str) -> &'a str {
        self.maps
            .get(locale)
            .and_then(|m| m.get(key))
            .or_else(|| self.maps.get("en").and_then(|m| m.get(key)))
            .map(String::as_str)
            .unwrap_or(key)
    }

    /// Translate with `{placeholder}` substitution.
    /// Values are inserted as-is: callers must HTML-escape user content
    /// before passing it here.
    pub fn t(&self, locale: &str, key: &str, args: &[(&str, &str)]) -> String {
        let mut text = self.get(locale, key).to_string();
        for (name, value) in args {
            text = text.replace(&format!("{{{name}}}"), value);
        }
        text
    }

    /// Translate without arguments.
    pub fn text(&self, locale: &str, key: &str) -> String {
        self.get(locale, key).to_string()
    }

    /// All keys of a locale (used by tests).
    pub fn keys(&self, locale: &str) -> Vec<&str> {
        self.maps
            .get(locale)
            .map(|m| m.keys().map(String::as_str).collect())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_chain_works() {
        let locales = Locales::load_embedded().expect("locales load");
        // Existing key resolves.
        assert!(!locales.get("en", "common.back").is_empty());
        // Unknown locale falls back to en.
        assert_eq!(
            locales.get("de", "common.back"),
            locales.get("en", "common.back")
        );
        // Unknown key returns the key itself (visible in tests/UI).
        assert_eq!(locales.get("en", "no.such.key"), "no.such.key");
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
            let missing: Vec<&&str> = en.difference(&other).collect();
            assert!(
                missing.is_empty(),
                "locale {locale} misses keys: {missing:?}"
            );
        }
    }
}
