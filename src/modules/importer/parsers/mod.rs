//! Parsers: extract unified [`ParsedMeta`] from source post text.
//!
//! Two implementations share this module's helpers and the single result
//! format (AGENTS.md §5 single-system rule applied to import parsing):
//! - [`template::TemplateParser`]: deterministic, local, no network;
//! - the AI parser (feature `importer-ai`, added with the provider stage):
//!   external AI provider behind the `providers::AiProvider` trait, only
//!   with explicit consent.
//!
//! Field-name aliases are admin-configurable through the
//! `importer.template_aliases` setting (JSON object field → [aliases]).

// The AI parser itself only depends on the provider trait (no HTTP), so it
// is always compiled with the importer; the `importer-ai` feature gates the
// Mistral HTTP provider in `providers::mistral`.
pub mod ai;
pub mod template;
use std::collections::HashMap;

use crate::domain::importer::ParsedMeta;

/// Canonical template fields. Stored in settings JSON by [`FieldId::as_str`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldId {
    Title,
    Category,
    Models,
    Providers,
    Description,
    Usage,
    Language,
    Status,
    Version,
    Tags,
}

impl FieldId {
    pub const ALL: [FieldId; 10] = [
        FieldId::Title,
        FieldId::Category,
        FieldId::Models,
        FieldId::Providers,
        FieldId::Description,
        FieldId::Usage,
        FieldId::Language,
        FieldId::Status,
        FieldId::Version,
        FieldId::Tags,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            FieldId::Title => "title",
            FieldId::Category => "category",
            FieldId::Models => "models",
            FieldId::Providers => "providers",
            FieldId::Description => "description",
            FieldId::Usage => "usage",
            FieldId::Language => "language",
            FieldId::Status => "status",
            FieldId::Version => "version",
            FieldId::Tags => "tags",
        }
    }

    pub fn from_key(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.as_str() == raw)
    }

    /// Fields whose values are lists rather than free text.
    pub fn is_list(self) -> bool {
        matches!(
            self,
            FieldId::Category | FieldId::Models | FieldId::Providers | FieldId::Tags
        )
    }
}

/// Built-in field aliases (lowercase; matching is case-insensitive Unicode).
/// RU/UK/EN variants plus common alternatives.
pub fn builtin_aliases() -> HashMap<FieldId, Vec<String>> {
    let mut map = HashMap::new();
    let mut add = |field: FieldId, aliases: &[&str]| {
        map.insert(
            field,
            aliases.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
        );
    };
    add(
        FieldId::Title,
        &["название", "назва", "title", "name", "имя"],
    );
    add(
        FieldId::Category,
        &[
            "категория",
            "категории",
            "категорія",
            "категорії",
            "category",
            "categories",
        ],
    );
    add(
        FieldId::Models,
        &["модели", "модель", "моделі", "models", "model"],
    );
    add(
        FieldId::Providers,
        &[
            "провайдеры",
            "провайдер",
            "провайдери",
            "providers",
            "provider",
        ],
    );
    add(
        FieldId::Description,
        &["описание", "опис", "description", "about"],
    );
    add(
        FieldId::Usage,
        &[
            "использование",
            "применение",
            "використання",
            "usage",
            "use",
        ],
    );
    add(FieldId::Language, &["язык", "мова", "language", "lang"]);
    add(FieldId::Status, &["статус", "стан", "status", "state"]);
    add(FieldId::Version, &["версия", "версія", "version"]);
    add(
        FieldId::Tags,
        &["теги", "тег", "тегі", "tags", "tag", "хештеги", "hashtags"],
    );
    map
}

/// Validated alias configuration: canonical field → accepted aliases.
/// Custom aliases replace the built-ins of the same field; fields absent
/// from the custom map keep their built-in aliases.
#[derive(Debug, Clone)]
pub struct AliasMap {
    map: HashMap<FieldId, Vec<String>>,
}

impl Default for AliasMap {
    fn default() -> Self {
        Self {
            map: builtin_aliases(),
        }
    }
}

impl AliasMap {
    /// Build from the raw settings JSON (empty/None = built-in defaults).
    /// Unknown fields, invalid aliases or malformed JSON are rejected so the
    /// admin gets a validation error instead of a silently broken parser.
    /// Aliases keep their original casing for display; comparison is
    /// normalized (see [`normalize_alias`]).
    pub fn from_settings_json(raw: Option<&str>) -> Result<Self, String> {
        let Some(raw) = raw.map(str::trim).filter(|r| !r.is_empty()) else {
            return Ok(Self::default());
        };
        let parsed: HashMap<String, Vec<String>> =
            serde_json::from_str(raw).map_err(|e| format!("aliases must be valid JSON: {e}"))?;
        let mut map = builtin_aliases();
        for (field, aliases) in parsed {
            let field =
                FieldId::from_key(&field).ok_or_else(|| format!("unknown field: {field}"))?;
            let mut validated: Vec<String> = Vec::new();
            for alias in aliases {
                validate_alias(&alias)?;
                let stored = alias.trim().to_string();
                if !validated
                    .iter()
                    .any(|existing| normalize_alias(existing) == normalize_alias(&stored))
                {
                    validated.push(stored);
                }
            }
            if validated.is_empty() {
                return Err(format!("field {} needs at least one alias", field.as_str()));
            }
            map.insert(field, validated);
        }
        Ok(Self { map })
    }

    /// Serialize the custom (non-builtin) part back to settings JSON.
    /// Returns None when nothing is customized (setting should be cleared).
    pub fn custom_json(&self) -> Option<String> {
        let builtin = builtin_aliases();
        let mut custom = serde_json::Map::new();
        for (field, aliases) in &self.map {
            let identical = builtin.get(field).is_some_and(|built| {
                built.len() == aliases.len()
                    && built
                        .iter()
                        .zip(aliases.iter())
                        .all(|(a, b)| normalize_alias(a) == normalize_alias(b))
            });
            if identical {
                continue;
            }
            custom.insert(field.as_str().to_string(), serde_json::json!(aliases));
        }
        if custom.is_empty() {
            None
        } else {
            Some(serde_json::Value::Object(custom).to_string())
        }
    }

    /// Look up which field a candidate alias belongs to. The candidate is
    /// normalized (case-insensitive, emphasis/emoji stripped).
    pub fn field_for(&self, candidate: &str) -> Option<FieldId> {
        let candidate = normalize_alias(candidate);
        if candidate.is_empty() {
            return None;
        }
        self.map
            .iter()
            .find(|(_, aliases)| aliases.iter().any(|a| normalize_alias(a) == candidate))
            .map(|(field, _)| *field)
    }

    pub fn aliases_of(&self, field: FieldId) -> &[String] {
        self.map.get(&field).map(Vec::as_slice).unwrap_or(&[])
    }
}

/// Alias rules: 1..=40 chars, no line breaks or field separators.
pub fn validate_alias(alias: &str) -> Result<(), String> {
    let trimmed = alias.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 40 {
        return Err("alias must be 1..=40 characters".to_string());
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, ':' | '：' | '\n' | '\r'))
    {
        return Err("alias must not contain ':' or line breaks".to_string());
    }
    Ok(())
}

/// Normalize an alias or candidate for comparison: Unicode lowercase,
/// trimmed, emphasis/bullet characters stripped from both ends.
pub fn normalize_alias(raw: &str) -> String {
    raw.trim()
        .trim_matches(['*', '_', '`', '~', '#', '>', ' ', '\t'])
        .trim_start_matches(|c: char| !c.is_alphabetic())
        .to_lowercase()
        .trim_end()
        .to_string()
}

/// Split a list field value into items: newlines, commas and semicolons are
/// separators; leading bullets are stripped; items are deduped
/// case-insensitively. Empty items are dropped. Nothing is invented.
pub fn split_list(value: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in value.split([',', ';', '，', '；', '\n']) {
        let item = part
            .trim()
            .trim_start_matches(['-', '•', '*', '·', ' ', '\t'])
            .trim()
            .trim_end_matches(['.', ' ', '\t'])
            .trim();
        if item.is_empty() {
            continue;
        }
        if !out
            .iter()
            .any(|existing| crate::domain::importer::eq_ignore_case(existing, item))
        {
            out.push(item.to_string());
        }
    }
    out
}

/// Normalize a declared language to a locale code (en/uk/ru). Full language
/// names in RU/UK/EN are accepted; anything unrecognized returns None
/// (never guessed).
pub fn normalize_language(raw: &str) -> Option<String> {
    let lowered = raw.trim().to_lowercase();
    let lowered = lowered.trim_end_matches(['.', '!', ' ']).to_string();
    match lowered.as_str() {
        "ru" | "rus" | "russian" | "русский" | "русская" | "ру" => {
            Some("ru".to_string())
        }
        "uk" | "ua" | "ukrainian" | "українська" | "украинский" | "українська мова" | "укр" => {
            Some("uk".to_string())
        }
        "en" | "eng" | "english" | "английский" | "англійська" | "en-us" | "en-gb" => {
            Some("en".to_string())
        }
        other => crate::config::normalize_locale(other),
    }
}

/// Join multiline single-value fields (title/status/version) with spaces.
pub fn join_single_line(value: &str) -> String {
    value
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

/// Trimmed multiline text value (paragraph breaks preserved).
pub fn clean_multiline(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Helper for tests and the AI parser: build an empty meta.
pub fn empty_meta() -> ParsedMeta {
    ParsedMeta::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_id_roundtrip() {
        for field in FieldId::ALL {
            assert_eq!(FieldId::from_key(field.as_str()), Some(field));
        }
        assert_eq!(FieldId::from_key("nope"), None);
        assert!(FieldId::Category.is_list());
        assert!(!FieldId::Title.is_list());
    }

    #[test]
    fn alias_map_defaults_cover_ru_uk_en() {
        let map = AliasMap::default();
        assert_eq!(map.field_for("название"), Some(FieldId::Title));
        assert_eq!(map.field_for("НАЗВАНИЕ"), Some(FieldId::Title));
        assert_eq!(map.field_for("назва"), Some(FieldId::Title));
        assert_eq!(map.field_for("title"), Some(FieldId::Title));
        assert_eq!(map.field_for("категорія"), Some(FieldId::Category));
        assert_eq!(map.field_for("моделі"), Some(FieldId::Models));
        assert_eq!(map.field_for("описание"), Some(FieldId::Description));
        assert_eq!(map.field_for("використання"), Some(FieldId::Usage));
        assert_eq!(map.field_for("статус"), Some(FieldId::Status));
        assert_eq!(map.field_for("версія"), Some(FieldId::Version));
        assert_eq!(map.field_for("теги"), Some(FieldId::Tags));
        assert_eq!(map.field_for("мова"), Some(FieldId::Language));
        assert_eq!(map.field_for("random"), None);
    }

    #[test]
    fn alias_map_custom_replaces_builtin_per_field() {
        let json = r#"{"title": ["Наименование", "Title"]}"#;
        let map = AliasMap::from_settings_json(Some(json)).unwrap();
        assert_eq!(map.field_for("наименование"), Some(FieldId::Title));
        assert_eq!(map.field_for("title"), Some(FieldId::Title));
        // Built-in Russian alias of the customized field is replaced.
        assert_eq!(map.field_for("название"), None);
        // Other fields keep their built-ins.
        assert_eq!(map.field_for("статус"), Some(FieldId::Status));
        // Roundtrip: only the customized field is serialized back.
        let custom = map.custom_json().unwrap();
        assert!(custom.contains("Наименование"));
        assert!(!custom.contains("статус"));
    }

    #[test]
    fn alias_map_rejects_invalid_input() {
        assert!(AliasMap::from_settings_json(Some("not json")).is_err());
        assert!(AliasMap::from_settings_json(Some(r#"{"nope": ["a"]}"#)).is_err());
        assert!(AliasMap::from_settings_json(Some(r#"{"title": []}"#)).is_err());
        assert!(AliasMap::from_settings_json(Some(r#"{"title": ["a:b"]}"#)).is_err());
        assert!(AliasMap::from_settings_json(Some(r#"{"title": [""}"#)).is_err());
        assert!(AliasMap::from_settings_json(Some("")).is_ok());
        assert!(AliasMap::from_settings_json(None).is_ok());
    }

    #[test]
    fn normalize_alias_strips_emphasis_and_emoji() {
        assert_eq!(normalize_alias("**Название**"), "название");
        assert_eq!(normalize_alias("📌 Название"), "название");
        assert_eq!(normalize_alias("  Title  "), "title");
        assert_eq!(normalize_alias("1. Название"), "название");
    }

    #[test]
    fn split_list_handles_separators_bullets_dedup() {
        assert_eq!(
            split_list("ChatGPT, Claude; Gemini\n- Mistral\n• Mistral\n  \nKimi."),
            vec!["ChatGPT", "Claude", "Gemini", "Mistral", "Kimi"]
        );
        assert_eq!(split_list("Claude, claude, CLAUDE"), vec!["Claude"]);
        assert!(split_list(" , ; \n ").is_empty());
    }

    #[test]
    fn normalize_language_variants() {
        assert_eq!(normalize_language("RU").as_deref(), Some("ru"));
        assert_eq!(normalize_language("Russian").as_deref(), Some("ru"));
        assert_eq!(normalize_language("Русский").as_deref(), Some("ru"));
        assert_eq!(normalize_language("ua").as_deref(), Some("uk"));
        assert_eq!(normalize_language("Українська").as_deref(), Some("uk"));
        assert_eq!(normalize_language("EN").as_deref(), Some("en"));
        assert_eq!(normalize_language("English.").as_deref(), Some("en"));
        assert_eq!(normalize_language("de"), None);
        assert_eq!(normalize_language(""), None);
    }
}
