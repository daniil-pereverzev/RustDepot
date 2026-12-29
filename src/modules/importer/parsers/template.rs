//! Deterministic template parser: extracts [`ParsedMeta`] from structured
//! post text without any network access or API keys.
//!
//! Supported shape (any field order, any subset, RU/UK/EN aliases):
//!
//! ```text
//! Название: Переезд в новый чат
//! Категория: Продуктивность
//! Модели: ChatGPT, Claude, Gemini
//! Описание: Перенос контекста между диалогами
//! Использование: Отправить в существующий диалог
//! Язык: RU
//! Статус: Работает
//! ```
//!
//! Rules:
//! - a field starts at a line whose prefix (before the first `:`, `：`,
//!   ` - ` or ` — `) matches a known alias after normalization
//!   (case-insensitive, emphasis/emoji/bullets stripped);
//! - following lines belong to the current field until the next field
//!   (multiline values); list fields split on newlines/commas/semicolons;
//! - text before the first field (preamble) becomes the description when no
//!   explicit description field exists;
//! - missing fields stay `None`/empty — values are never invented.

use crate::domain::importer::ParsedMeta;
use crate::modules::importer::parsers::{
    AliasMap, FieldId, clean_multiline, join_single_line, normalize_alias, normalize_language,
    split_list,
};

/// The deterministic parser. Constructed with the effective alias map
/// (built-ins merged with admin overrides).
pub struct TemplateParser {
    aliases: AliasMap,
}

impl Default for TemplateParser {
    fn default() -> Self {
        Self::new(AliasMap::default())
    }
}

impl TemplateParser {
    pub fn new(aliases: AliasMap) -> Self {
        Self { aliases }
    }

    /// Parse post text into the unified metadata format.
    pub fn parse(&self, text: &str) -> ParsedMeta {
        let mut fields: Vec<(FieldId, String)> = Vec::new();
        let mut preamble: Vec<&str> = Vec::new();
        let mut current: Option<usize> = None;

        for line in text.lines() {
            if let Some((field, value)) = self.match_field_line(line) {
                fields.push((field, value));
                current = Some(fields.len() - 1);
                continue;
            }
            match current {
                Some(idx) => {
                    fields[idx].1.push('\n');
                    fields[idx].1.push_str(line);
                }
                None => preamble.push(line),
            }
        }

        self.build_meta(&fields, &preamble)
    }

    /// Try to match a line as a field header. Returns the field and the
    /// initial (rest-of-line) value.
    fn match_field_line(&self, line: &str) -> Option<(FieldId, String)> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        // Emphasis-wrapped label first: "**Название:** value", "__Title:__ v".
        // Handled explicitly so value text keeps its own markdown untouched.
        for marker in ["**", "__", "`", "*", "_"] {
            let Some(after_open) = trimmed.strip_prefix(marker) else {
                continue;
            };
            let Some(close) = after_open.find(marker) else {
                continue;
            };
            let label = after_open[..close].trim_end_matches([':', '：']).trim();
            if label.is_empty() {
                continue;
            }
            let raw = after_open[close + marker.len()..].trim_start();
            // Residual closing markers of nested emphasis are stripped only
            // when a separator colon follows them, so value markdown like
            // "*важный*" stays intact.
            let run = raw
                .as_bytes()
                .iter()
                .take_while(|b| matches!(b, b'*' | b'_' | b'`'))
                .count();
            let raw = if run > 0 && raw[run..].starts_with([':', '：']) {
                &raw[run..]
            } else {
                raw
            };
            let value = raw
                .strip_prefix(':')
                .or_else(|| raw.strip_prefix('：'))
                .unwrap_or(raw)
                .trim();
            if let Some(field) = self.aliases.field_for(label) {
                return Some((field, value.to_string()));
            }
        }
        // Candidate prefixes, longest separator first: fullwidth colon,
        // colon, then spaced dashes.
        for separator in [":", "：", " - ", " — ", " – "] {
            let Some((prefix, rest)) = trimmed.split_once(separator) else {
                continue;
            };
            let candidate = normalize_alias(prefix);
            if candidate.is_empty() {
                continue;
            }
            if let Some(field) = self.aliases.field_for(&candidate) {
                return Some((field, rest.trim().to_string()));
            }
        }
        // Header-only line ("Название:" with the value on following lines).
        let without_trailing = trimmed.trim_end_matches([':', '：']);
        if without_trailing.len() != trimmed.len() {
            let candidate = normalize_alias(without_trailing);
            if !candidate.is_empty()
                && let Some(field) = self.aliases.field_for(&candidate)
            {
                return Some((field, String::new()));
            }
        }
        None
    }

    fn build_meta(&self, fields: &[(FieldId, String)], preamble: &[&str]) -> ParsedMeta {
        let mut meta = ParsedMeta::default();
        let mut has_description = false;

        for (field, value) in fields {
            match field {
                FieldId::Title => {
                    if meta.title.is_none() {
                        let joined = join_single_line(value);
                        if !joined.is_empty() {
                            meta.title = Some(joined);
                        }
                    }
                }
                FieldId::Category => meta.categories.extend(split_list(value)),
                FieldId::Models => meta.models.extend(split_list(value)),
                FieldId::Providers => meta.providers.extend(split_list(value)),
                FieldId::Description => {
                    has_description = true;
                    if let Some(text) = clean_multiline(value) {
                        meta.description = Some(text);
                    }
                }
                FieldId::Usage => {
                    if let Some(text) = clean_multiline(value) {
                        meta.usage = Some(text);
                    }
                }
                FieldId::Language => {
                    let joined = join_single_line(value);
                    meta.language = normalize_language(&joined);
                }
                FieldId::Status => {
                    let joined = join_single_line(value);
                    if !joined.is_empty() {
                        meta.declared_status = Some(joined);
                    }
                }
                FieldId::Version => {
                    let joined = join_single_line(value);
                    if !joined.is_empty() {
                        meta.version = Some(joined);
                    }
                }
                FieldId::Tags => meta.tags.extend(split_list(value)),
            }
        }

        // Dedup list fields case-insensitively (a post may repeat a field).
        meta.categories = dedup(meta.categories);
        meta.models = dedup(meta.models);
        meta.providers = dedup(meta.providers);
        meta.tags = dedup(meta.tags);

        // Preamble becomes the description only when no explicit description
        // field was present (real content, never invented).
        if !has_description && meta.description.is_none() {
            let preamble_text = preamble.join("\n");
            meta.description = clean_multiline(&preamble_text);
        }

        meta
    }
}

fn dedup(items: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in items {
        if !out
            .iter()
            .any(|existing| crate::domain::importer::eq_ignore_case(existing, &item))
        {
            out.push(item);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> ParsedMeta {
        TemplateParser::default().parse(text)
    }

    #[test]
    fn parses_the_reference_example() {
        let meta = parse(
            "Название: Переезд в новый чат\n\
             Категория: Продуктивность\n\
             Модели: ChatGPT, Claude, Gemini\n\
             Описание: Перенос контекста между диалогами\n\
             Использование: Отправить в существующий диалог\n\
             Язык: RU\n\
             Статус: Работает",
        );
        assert_eq!(meta.title.as_deref(), Some("Переезд в новый чат"));
        assert_eq!(meta.categories, vec!["Продуктивность"]);
        assert_eq!(meta.models, vec!["ChatGPT", "Claude", "Gemini"]);
        assert_eq!(
            meta.description.as_deref(),
            Some("Перенос контекста между диалогами")
        );
        assert_eq!(
            meta.usage.as_deref(),
            Some("Отправить в существующий диалог")
        );
        assert_eq!(meta.language.as_deref(), Some("ru"));
        assert_eq!(meta.declared_status.as_deref(), Some("Работает"));
        assert!(meta.is_complete());
        assert!(meta.has_catalog_data());
    }

    #[test]
    fn supports_uk_and_en_aliases_and_field_order() {
        let meta = parse(
            "Status: Works\n\
             Models: Claude\n\
             Title: Context transfer\n\
             Description: Move context between dialogs\n\
             Language: EN\n\
             Category: Productivity",
        );
        assert_eq!(meta.title.as_deref(), Some("Context transfer"));
        assert_eq!(meta.declared_status.as_deref(), Some("Works"));
        assert_eq!(meta.models, vec!["Claude"]);
        assert_eq!(meta.language.as_deref(), Some("en"));
        assert_eq!(meta.categories, vec!["Productivity"]);

        let uk = parse(
            "Назва: Перенесення контексту\n\
             Категорія: Продуктивність\n\
             Моделі: Claude, ChatGPT\n\
             Опис: Перенесення контексту між діалогами\n\
             Мова: UK\n\
             Стан: Працює",
        );
        assert_eq!(uk.title.as_deref(), Some("Перенесення контексту"));
        assert_eq!(uk.categories, vec!["Продуктивність"]);
        assert_eq!(uk.models, vec!["Claude", "ChatGPT"]);
        assert_eq!(uk.language.as_deref(), Some("uk"));
        assert_eq!(uk.declared_status.as_deref(), Some("Працює"));
        // "Опис" is a built-in alias of the description field.
        assert_eq!(
            uk.description.as_deref(),
            Some("Перенесення контексту між діалогами")
        );
    }

    #[test]
    fn supports_multiline_values_and_optional_fields() {
        let meta = parse(
            "Название: Многострочный\n\
             Описание: Первая строка\n\
             вторая строка\n\
             \n\
             четвёртая строка\n\
             Статус: Работает",
        );
        assert_eq!(meta.title.as_deref(), Some("Многострочный"));
        assert_eq!(
            meta.description.as_deref(),
            Some("Первая строка\nвторая строка\n\nчетвёртая строка")
        );
        assert_eq!(meta.declared_status.as_deref(), Some("Работает"));
        assert!(meta.models.is_empty());
        assert!(meta.tags.is_empty());
        assert_eq!(meta.language, None);
        assert_eq!(meta.version, None);
    }

    #[test]
    fn supports_header_only_fields_and_markdown_emphasis() {
        let meta = parse(
            "**Название:** Жирный заголовок\n\
             __Описание:__\n\
             Текст на следующей строке\n\
             📌 Статус: Работает ✅",
        );
        assert_eq!(meta.title.as_deref(), Some("Жирный заголовок"));
        assert_eq!(
            meta.description.as_deref(),
            Some("Текст на следующей строке")
        );
        assert_eq!(meta.declared_status.as_deref(), Some("Работает ✅"));
    }

    #[test]
    fn supports_dash_separators_and_fullwidth_colon() {
        let meta = parse(
            "Название - Тест через дефис\n\
             Описание — Тест через тире\n\
             Статус：Полноширинная двоеточие",
        );
        assert_eq!(meta.title.as_deref(), Some("Тест через дефис"));
        assert_eq!(meta.description.as_deref(), Some("Тест через тире"));
        assert_eq!(
            meta.declared_status.as_deref(),
            Some("Полноширинная двоеточие")
        );
    }

    #[test]
    fn preamble_becomes_description_only_without_explicit_field() {
        let meta = parse("Свободный текст поста\nс второй строкой\nСтатус: Работает");
        assert_eq!(
            meta.description.as_deref(),
            Some("Свободный текст поста\nс второй строкой")
        );

        let meta = parse("Преамбула\nОписание: Явное описание\nСтатус: Работает");
        assert_eq!(meta.description.as_deref(), Some("Явное описание"));
    }

    #[test]
    fn continuation_lines_with_colons_are_not_new_fields() {
        let meta = parse(
            "Описание: Первая\n\
             Неизвестное поле: это продолжение описания\n\
             Время: 12:00 тоже продолжение",
        );
        assert_eq!(
            meta.description.as_deref(),
            Some(
                "Первая\nНеизвестное поле: это продолжение описания\nВремя: 12:00 тоже продолжение"
            )
        );
    }

    #[test]
    fn unicode_and_emoji_are_preserved() {
        let meta = parse(
            "Название: 🔥 Горячая новинка 🎉\n\
             Модели: ChatGPT 🇺🇸, Claude\n\
             Описание: Эмодзи 😀 и юникод — сохраняются\n\
             Теги: #ai, #новинка, #ai",
        );
        assert_eq!(meta.title.as_deref(), Some("🔥 Горячая новинка 🎉"));
        assert_eq!(meta.models, vec!["ChatGPT 🇺🇸", "Claude"]);
        assert_eq!(
            meta.description.as_deref(),
            Some("Эмодзи 😀 и юникод — сохраняются")
        );
        assert_eq!(meta.tags, vec!["#ai", "#новинка"]);
    }

    #[test]
    fn multiple_categories_and_repeated_fields_dedup() {
        let meta = parse(
            "Категория: Продуктивность, Автоматизация\n\
             Категория: продуктивность\n\
             Модели: ChatGPT\n\
             Модели: Claude, ChatGPT",
        );
        assert_eq!(meta.categories, vec!["Продуктивность", "Автоматизация"]);
        assert_eq!(meta.models, vec!["ChatGPT", "Claude"]);
    }

    #[test]
    fn missing_values_are_never_invented() {
        let meta = parse("Статус: Работает");
        assert_eq!(meta.title, None);
        assert_eq!(meta.description, None);
        assert!(meta.categories.is_empty());
        assert!(!meta.is_complete());
        // Only the declared status was extracted; the pipeline fills neutral
        // defaults for everything else at draft time (never a skip).
        assert!(meta.has_catalog_data());
        assert!(meta.category_names().is_empty());

        let meta = parse("");
        assert_eq!(meta, ParsedMeta::default());
        assert!(!meta.has_catalog_data());
    }

    #[test]
    fn custom_aliases_replace_builtin() {
        let map = AliasMap::from_settings_json(Some(r#"{"title": ["Наименование"]}"#)).unwrap();
        let parser = TemplateParser::new(map);
        let meta = parser.parse("Наименование: Кастомное\nОписание: Д");
        assert_eq!(meta.title.as_deref(), Some("Кастомное"));

        // The replaced built-in alias no longer starts a field; such a line
        // continues the current field (documented behavior) or is preamble.
        let meta = parser.parse("Название: Бывший алиас");
        assert_eq!(meta.title, None);
        assert_eq!(meta.description.as_deref(), Some("Название: Бывший алиас"));
    }

    #[test]
    fn version_and_tags_and_providers_fields() {
        let meta = parse(
            "Название: V\n\
             Версия: 1.2.3\n\
             Провайдеры: OpenAI, Anthropic\n\
             Теги: tag1; tag2\n\
             Описание: D",
        );
        assert_eq!(meta.version.as_deref(), Some("1.2.3"));
        assert_eq!(meta.providers, vec!["OpenAI", "Anthropic"]);
        assert_eq!(meta.tags, vec!["tag1", "tag2"]);
        assert!(meta.is_complete(), "providers count as category names");
    }

    #[test]
    fn value_markdown_is_preserved() {
        // Only the label wrapper is stripped; value formatting stays intact.
        let meta = parse("**Название:** *Важный* заголовок\nОписание: текст с **жирным** внутри");
        assert_eq!(meta.title.as_deref(), Some("*Важный* заголовок"));
        assert_eq!(
            meta.description.as_deref(),
            Some("текст с **жирным** внутри")
        );
    }

    #[test]
    fn nested_emphasis_label() {
        let meta = parse("***Название***: Тройной\nОписание: D");
        assert_eq!(meta.title.as_deref(), Some("Тройной"));
    }

    #[test]
    fn cyrillic_case_insensitive_dedup() {
        let meta =
            parse("Модели: Claude, CLAUDE, claude\nКатегория: Продуктивность, ПРОДУКТИВНОСТЬ");
        assert_eq!(meta.models, vec!["Claude"]);
        assert_eq!(meta.categories, vec!["Продуктивность"]);
    }

    #[test]
    fn unknown_lines_continue_current_field() {
        let meta = parse("Описание: Начало\nСовсем другой текст: без алиаса\nСтатус: Ок");
        assert_eq!(
            meta.description.as_deref(),
            Some("Начало\nСовсем другой текст: без алиаса")
        );
        assert_eq!(meta.declared_status.as_deref(), Some("Ок"));
    }
}
