use sqlx::SqlitePool;

use crate::config::SUPPORTED_LOCALES;
use crate::database::repositories::settings::SettingsRepo;
use crate::domain::User;
use crate::domain::settings::{
    DEFAULT_BOT_NAME, DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE, Sections, TOGGLE_KEYS, keys,
};
use crate::error::{AppError, Result};

/// Snapshot of the settings used by rendering.
#[derive(Debug, Clone)]
pub struct SettingsView {
    pub bot_name: String,
    pub banner_file_id: Option<String>,
    pub banner_kind: String,
    pub default_locale: String,
    pub page_size: i64,
    pub emoji_pack: Option<String>,
    pub sections: Sections,
    pub rich_menu_enabled: bool,
    pub menu_title_enabled: bool,
    pub branding_enabled: bool,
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
    let enabled = |key: &str| {
        get(key)
            .map(|value| matches!(value.as_str(), "1" | "true" | "yes" | "on"))
            .unwrap_or(true)
    };

    Ok(SettingsView {
        bot_name: get(keys::BOT_NAME).unwrap_or_else(|| DEFAULT_BOT_NAME.to_string()),
        banner_file_id,
        banner_kind: get(keys::BANNER_KIND).unwrap_or_else(|| "photo".to_string()),
        default_locale: get(keys::DEFAULT_LOCALE).unwrap_or_else(|| "en".to_string()),
        page_size,
        emoji_pack,
        sections: Sections::from_json(&get(keys::SECTIONS).unwrap_or_default()),
        rich_menu_enabled: enabled(keys::RICH_MENU_ENABLED),
        menu_title_enabled: enabled(keys::MENU_TITLE_ENABLED),
        branding_enabled: enabled(keys::BRANDING_ENABLED),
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
            // Kept for the one-time legacy migration and old callers. New
            // editing happens through per-locale localization overrides.
            if value.chars().count() > 4000 {
                return Err(AppError::validation("description is too long (max 4000)"));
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
        key if TOGGLE_KEYS.contains(&key) => {
            if !matches!(value, "0" | "1") {
                return Err(AppError::validation("toggle value must be 0 or 1"));
            }
        }
        keys::BANNER_FILE_ID | keys::BANNER_KIND | keys::EMOJI_PACK => {}
        other => {
            return Err(AppError::validation(format!(
                "unknown setting key: {other}"
            )));
        }
    }
    let stored_value = if key == keys::DEFAULT_LOCALE {
        crate::config::normalize_locale(value)
            .ok_or_else(|| AppError::validation("unsupported locale"))?
    } else {
        value.to_string()
    };
    let mut conn = pool.acquire().await?;
    SettingsRepo::set(&mut conn, key, &stored_value).await
}

pub async fn set_page_size(pool: &SqlitePool, page_size: i64) -> Result<()> {
    set(pool, keys::PAGE_SIZE, &page_size.to_string()).await
}

/// Persisted desired state of an optional module (absent = disabled).
/// Module flags are written by the module manager, not through the generic
/// admin settings editor, so they bypass the unknown-key rejection above.
pub async fn module_enabled(pool: &SqlitePool, module_id: &str) -> bool {
    if !crate::domain::settings::valid_module_id(module_id) {
        return false;
    }
    let mut conn = match pool.acquire().await {
        Ok(conn) => conn,
        Err(err) => {
            tracing::error!(%err, module = module_id, "cannot read module flag");
            return false;
        }
    };
    SettingsRepo::get(
        &mut conn,
        &crate::domain::settings::module_enabled_key(module_id),
    )
    .await
    .map(|value| value.as_deref() == Some("1"))
    .unwrap_or(false)
}

/// Persist the desired state of an optional module.
pub async fn set_module_enabled(pool: &SqlitePool, module_id: &str, enabled: bool) -> Result<()> {
    if !crate::domain::settings::valid_module_id(module_id) {
        return Err(AppError::validation(format!(
            "invalid module id: {module_id}"
        )));
    }
    let mut conn = pool.acquire().await?;
    SettingsRepo::set(
        &mut conn,
        &crate::domain::settings::module_enabled_key(module_id),
        if enabled { "1" } else { "0" },
    )
    .await
}
