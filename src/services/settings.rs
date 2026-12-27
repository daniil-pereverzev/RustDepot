//! Typed access to instance settings.

use sqlx::SqlitePool;

use crate::config::SUPPORTED_LOCALES;
use crate::database::repositories::settings::SettingsRepo;
use crate::domain::User;
use crate::domain::settings::{DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE, Sections, keys};
use crate::error::{AppError, Result};

/// Snapshot of the settings used by rendering.
#[derive(Debug, Clone)]
pub struct SettingsView {
    pub bot_name: String,
    pub bot_description: String,
    pub banner_file_id: Option<String>,
    pub banner_kind: String,
    pub default_locale: String,
    pub page_size: i64,
    pub emoji_pack: Option<String>,
    pub sections: Sections,
}

pub async fn view(pool: &SqlitePool) -> Result<SettingsView> {
    let mut conn = pool.acquire().await?;
    let all = SettingsRepo::all(&mut conn).await?;
    let get = |key: &str| all.get(key).cloned();

    let page_size = get(keys::PAGE_SIZE)
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(DEFAULT_PAGE_SIZE)
        .clamp(1, MAX_PAGE_SIZE);

    let banner_file_id = get(keys::BANNER_FILE_ID).filter(|v| !v.is_empty());
    let emoji_pack = get(keys::EMOJI_PACK).filter(|v| !v.is_empty());

    Ok(SettingsView {
        bot_name: get(keys::BOT_NAME).unwrap_or_else(|| keys::BOT_NAME.to_string()),
        bot_description: get(keys::BOT_DESCRIPTION).unwrap_or_default(),
        banner_file_id,
        banner_kind: get(keys::BANNER_KIND).unwrap_or_else(|| "photo".to_string()),
        default_locale: get(keys::DEFAULT_LOCALE).unwrap_or_else(|| "en".to_string()),
        page_size,
        emoji_pack,
        sections: Sections::from_json(&get(keys::SECTIONS).unwrap_or_default()),
    })
}

/// Effective locale for a user: their choice, else the instance default.
pub async fn locale_for(pool: &SqlitePool, user: Option<&User>) -> Result<String> {
    if let Some(locale) = user.and_then(|u| u.locale.as_deref())
        && SUPPORTED_LOCALES.contains(&locale)
    {
        return Ok(locale.to_string());
    }
    let mut conn = pool.acquire().await?;
    let default = SettingsRepo::get_or(&mut conn, keys::DEFAULT_LOCALE, "en").await?;
    Ok(crate::config::normalize_locale(&default).unwrap_or_else(|| "en".to_string()))
}

/// Validate and store a single setting. Unknown keys are rejected.
pub async fn set(pool: &SqlitePool, key: &str, value: &str) -> Result<()> {
    match key {
        keys::BOT_NAME => {
            let trimmed = value.trim();
            if trimmed.is_empty() || trimmed.chars().count() > 100 {
                return Err(AppError::validation("bot name must be 1..=100 characters"));
            }
        }
        keys::BOT_DESCRIPTION => {
            if value.chars().count() > 500 {
                return Err(AppError::validation("description is too long (max 500)"));
            }
        }
        keys::PAGE_SIZE => {
            let parsed = value
                .parse::<i64>()
                .map_err(|_| AppError::validation("page size must be a number"))?;
            if !(1..=MAX_PAGE_SIZE).contains(&parsed) {
                return Err(AppError::validation(format!(
                    "page size must be 1..={MAX_PAGE_SIZE}"
                )));
            }
        }
        keys::DEFAULT_LOCALE => {
            if crate::config::normalize_locale(value).is_none() {
                return Err(AppError::validation("unsupported locale"));
            }
        }
        keys::SECTIONS => {
            let _: Sections = serde_json::from_str(value)
                .map_err(|_| AppError::validation("sections must be valid JSON"))?;
        }
        keys::BANNER_FILE_ID | keys::BANNER_KIND | keys::EMOJI_PACK => {}
        other => {
            return Err(AppError::validation(format!(
                "unknown setting key: {other}"
            )));
        }
    }
    let mut conn = pool.acquire().await?;
    SettingsRepo::set(&mut conn, key, value).await
}

pub async fn set_page_size(pool: &SqlitePool, page_size: i64) -> Result<()> {
    set(pool, keys::PAGE_SIZE, &page_size.to_string()).await
}
