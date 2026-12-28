//! Persistent per-locale overrides for greeting and footer content.
//!
//! This extends the existing localization fallback; it is not a second locale
//! system. Embedded JSON remains the default and the source for restoration.

use sqlx::SqlitePool;

use crate::config::SUPPORTED_LOCALES;
use crate::database::repositories::settings::SettingsRepo;
use crate::domain::settings::keys as setting_keys;
use crate::error::{AppError, Result};

pub const GREETING: &str = "menu.default_description";
pub const GREETING_ENABLED: &str = "menu.greeting_enabled";
pub const FOOTER_ENABLED: &str = "footer.enabled";
pub const FOOTER_HOSTED_BY: &str = "footer.hosted_by";
pub const FOOTER_DEVELOPED_BY: &str = "footer.developed_by";
pub const FOOTER_POWERED_BY: &str = "footer.powered_by";
pub const FOOTER_HOSTING_NAME: &str = "footer.hosting_name";
pub const FOOTER_HOSTING_URL: &str = "footer.hosting_url";
pub const FOOTER_DEVELOPER_NAME: &str = "footer.developer_name";
pub const FOOTER_DEVELOPER_URL: &str = "footer.developer_url";
pub const FOOTER_PROJECT_NAME: &str = "footer.project_name";
pub const FOOTER_PROJECT_URL: &str = "footer.project_url";

pub const FOOTER_LABEL_KEYS: [&str; 3] = [FOOTER_HOSTED_BY, FOOTER_DEVELOPED_BY, FOOTER_POWERED_BY];
pub const FOOTER_LINK_KEYS: [&str; 6] = [
    FOOTER_HOSTING_NAME,
    FOOTER_HOSTING_URL,
    FOOTER_DEVELOPER_NAME,
    FOOTER_DEVELOPER_URL,
    FOOTER_PROJECT_NAME,
    FOOTER_PROJECT_URL,
];
pub const FOOTER_CONTENT_KEYS: [&str; 9] = [
    FOOTER_HOSTED_BY,
    FOOTER_DEVELOPED_BY,
    FOOTER_POWERED_BY,
    FOOTER_HOSTING_NAME,
    FOOTER_HOSTING_URL,
    FOOTER_DEVELOPER_NAME,
    FOOTER_DEVELOPER_URL,
    FOOTER_PROJECT_NAME,
    FOOTER_PROJECT_URL,
];
/// Callback code, storage key and label key for each editable footer field.
/// Sharing this table keeps keyboard callbacks and dialog validation aligned.
pub const FOOTER_FIELDS: [(&str, &str, &str); 9] = [
    ("hb", FOOTER_HOSTED_BY, "admin.field_hosted_by"),
    ("db", FOOTER_DEVELOPED_BY, "admin.field_developed_by"),
    ("pb", FOOTER_POWERED_BY, "admin.field_powered_by"),
    ("hn", FOOTER_HOSTING_NAME, "admin.field_hosting_name"),
    ("hu", FOOTER_HOSTING_URL, "admin.field_hosting_url"),
    ("dn", FOOTER_DEVELOPER_NAME, "admin.field_developer_name"),
    ("du", FOOTER_DEVELOPER_URL, "admin.field_developer_url"),
    ("pn", FOOTER_PROJECT_NAME, "admin.field_project_name"),
    ("pu", FOOTER_PROJECT_URL, "admin.field_project_url"),
];
pub const OVERRIDABLE_KEYS: [&str; 12] = [
    GREETING,
    GREETING_ENABLED,
    FOOTER_ENABLED,
    FOOTER_HOSTED_BY,
    FOOTER_DEVELOPED_BY,
    FOOTER_POWERED_BY,
    FOOTER_HOSTING_NAME,
    FOOTER_HOSTING_URL,
    FOOTER_DEVELOPER_NAME,
    FOOTER_DEVELOPER_URL,
    FOOTER_PROJECT_NAME,
    FOOTER_PROJECT_URL,
];

const STORAGE_PREFIX: &str = "locale.";
const LEGACY_MIGRATION_MARKER: &str = "localization_i18n_v1";

fn storage_key(locale: &str, key: &str) -> String {
    format!("{STORAGE_PREFIX}{locale}.{key}")
}

fn validate_locale_key(locale: &str, key: &str) -> Result<()> {
    if !SUPPORTED_LOCALES.contains(&locale) {
        return Err(AppError::validation("unsupported locale"));
    }
    if !OVERRIDABLE_KEYS.contains(&key) {
        return Err(AppError::validation("key is not localized-editable"));
    }
    Ok(())
}

/// Shared HTTP(S) validation for admin storage and both footer renderers.
/// Empty values are handled by the caller because an optional link may be
/// cleared, but a prefix without a host is never valid.
pub fn valid_url(value: &str) -> bool {
    if value.is_empty() || value.len() > 300 {
        return false;
    }
    let Some(rest) = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
    else {
        return false;
    };
    if value.chars().any(|ch| {
        ch.is_whitespace() || ch.is_control() || matches!(ch, '\'' | '"' | '<' | '>' | '\\')
    }) {
        return false;
    }
    // Check the raw authority as well as parsing with `url`: the URL crate
    // normalizes some malformed special-URL slash forms that we must reject.
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_and_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if authority.is_empty() || host_and_port.is_empty() {
        return false;
    }
    let Ok(parsed) = url::Url::parse(value) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    parsed
        .host_str()
        .is_some_and(|host| !host.is_empty() && host.chars().any(|ch| ch.is_alphanumeric()))
}

/// Validate a value before it is shown in the admin dialog. HTML formatting
/// itself is validated by the bot rendering layer, which owns the tag parser.
pub fn validate_value(locale: &str, key: &str, value: &str) -> Result<()> {
    validate_locale_key(locale, key)?;
    if matches!(key, GREETING_ENABLED | FOOTER_ENABLED) {
        if !matches!(value, "0" | "1") {
            return Err(AppError::validation("toggle value must be 0 or 1"));
        }
        return Ok(());
    }
    if value.contains("&nbsp;") {
        return Err(AppError::validation(
            "&nbsp; is not supported; use a regular space",
        ));
    }
    if key.ends_with("_url") {
        let trimmed = value.trim();
        if (!value.is_empty() && trimmed.is_empty()) || (!trimmed.is_empty() && !valid_url(trimmed))
        {
            return Err(AppError::validation(
                "URL must be empty or a valid HTTP(S) URL",
            ));
        }
        return Ok(());
    }
    if key == GREETING {
        if value.chars().count() > 4000 {
            return Err(AppError::validation("greeting is too long (max 4000)"));
        }
        return Ok(());
    }
    let trimmed = value.trim();
    let max = if key.ends_with("_name") { 60 } else { 120 };
    if trimmed.is_empty() || trimmed.chars().count() > max {
        return Err(AppError::validation(format!(
            "localized text must be 1..={max} characters"
        )));
    }
    Ok(())
}

/// Validate and store an override, returning the canonical value that must
/// also be written to the in-memory locale mirror.
pub async fn set_override(
    pool: &SqlitePool,
    locale: &str,
    key: &str,
    value: &str,
) -> Result<String> {
    validate_value(locale, key, value)?;
    let stored = if key.ends_with("_url") {
        value.trim()
    } else {
        value
    };
    let mut conn = pool.acquire().await?;
    SettingsRepo::set(&mut conn, &storage_key(locale, key), stored).await?;
    Ok(stored.to_string())
}

pub async fn reset_override(pool: &SqlitePool, locale: &str, key: &str) -> Result<()> {
    validate_locale_key(locale, key)?;
    let mut conn = pool.acquire().await?;
    SettingsRepo::delete(&mut conn, &storage_key(locale, key)).await
}

/// Reset several keys atomically (used for "restore footer defaults").
pub async fn reset_many(pool: &SqlitePool, locale: &str, keys: &[&str]) -> Result<()> {
    for key in keys {
        validate_locale_key(locale, key)?;
    }
    let mut tx = pool.begin().await?;
    for key in keys {
        SettingsRepo::delete(&mut tx, &storage_key(locale, key)).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Load valid overrides for `Locales::replace_overrides` at startup. Legacy
/// URL whitespace is canonicalized in both SQLite and the returned memory
/// values; invalid rows are skipped so the embedded default remains active.
pub async fn load_overrides(pool: &SqlitePool) -> Result<Vec<(String, String, String)>> {
    let mut conn = pool.acquire().await?;
    let all = SettingsRepo::all(&mut conn).await?;
    let mut values = Vec::new();
    for (storage_key, value) in all {
        let Some(rest) = storage_key.strip_prefix(STORAGE_PREFIX) else {
            continue;
        };
        let Some((locale, key)) = rest.split_once('.') else {
            continue;
        };
        if validate_locale_key(locale, key).is_err() {
            continue;
        }
        // Validate the original row before trimming so a nonempty
        // whitespace-only legacy URL is rejected rather than converted into an
        // explicit empty override that suppresses the embedded default.
        if let Err(err) = validate_value(locale, key, &value) {
            tracing::warn!(locale, key, error = %err, "ignoring invalid localization override");
            continue;
        }
        let canonical = if key.ends_with("_url") {
            value.trim()
        } else {
            value.as_str()
        };
        if canonical != value.as_str() {
            SettingsRepo::set(&mut conn, &storage_key, canonical).await?;
        }
        values.push((locale.to_string(), key.to_string(), canonical.to_string()));
    }
    Ok(values)
}

/// One-time, idempotent migration of the legacy instance-wide description.
/// It becomes an override only for the instance default locale; other
/// languages receive their embedded localized defaults.
pub async fn migrate_legacy_description(pool: &SqlitePool) -> Result<()> {
    let mut tx = pool.begin().await?;
    if SettingsRepo::get(&mut tx, LEGACY_MIGRATION_MARKER)
        .await?
        .is_some()
    {
        return Ok(());
    }
    let raw_locale = SettingsRepo::get_or(&mut tx, setting_keys::DEFAULT_LOCALE, "en").await?;
    let locale = crate::config::normalize_locale(&raw_locale).unwrap_or_else(|| "en".to_string());
    let legacy = SettingsRepo::get(&mut tx, setting_keys::BOT_DESCRIPTION)
        .await?
        .unwrap_or_default();
    let override_key = storage_key(&locale, GREETING);
    // Preservation policy: an existing per-locale choice always wins over the
    // legacy instance-wide description. The marker makes this idempotent.
    if !legacy.trim().is_empty() && SettingsRepo::get(&mut tx, &override_key).await?.is_none() {
        SettingsRepo::set(&mut tx, &override_key, &legacy).await?;
    }
    SettingsRepo::set(&mut tx, LEGACY_MIGRATION_MARKER, "1").await?;
    tx.commit().await?;
    Ok(())
}
