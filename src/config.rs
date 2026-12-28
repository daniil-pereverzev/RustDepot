//! Environment configuration. The bot is configured exclusively through
//! environment variables (optionally via a `.env` file in development).

use std::path::PathBuf;

use crate::error::{AppError, Result};

/// Supported interface locales.
pub const SUPPORTED_LOCALES: [&str; 3] = ["en", "uk", "ru"];

#[derive(Debug, Clone)]
pub struct Config {
    /// Telegram bot token. Secret: never logged, never included in errors.
    pub bot_token: String,
    /// Telegram user id of the instance owner (immutable through the panel).
    pub owner_id: i64,
    /// Directory holding the SQLite database and other persistent data.
    pub data_dir: PathBuf,
    /// Instance-default locale (en/uk/ru).
    pub default_locale: String,
}

impl Config {
    /// Load configuration from the environment.
    ///
    /// Required: `BOT_TOKEN`, `OWNER_ID`.
    /// Optional: `DATA_DIR` (default `./data`), `DEFAULT_LOCALE` (default `en`),
    /// `RUST_LOG` (consumed by tracing directly, default `info`).
    pub fn from_env() -> Result<Self> {
        // Load .env if present; ignore errors (file is optional).
        let _ = dotenvy::dotenv();

        let bot_token = std::env::var("BOT_TOKEN")
            .map_err(|_| AppError::Config("BOT_TOKEN is not set".into()))?;
        let valid_format = bot_token
            .split_once(':')
            .map(|(id, secret)| {
                !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) && !secret.is_empty()
            })
            .unwrap_or(false);
        if !valid_format {
            return Err(AppError::Config(
                "BOT_TOKEN looks invalid (expected format `<numeric-id>:<secret>`)".into(),
            ));
        }

        let owner_raw = std::env::var("OWNER_ID")
            .map_err(|_| AppError::Config("OWNER_ID is not set".into()))?;
        let owner_id: i64 = owner_raw
            .trim()
            .parse()
            .map_err(|_| AppError::Config("OWNER_ID must be a numeric telegram user id".into()))?;
        if owner_id <= 0 {
            return Err(AppError::Config("OWNER_ID must be positive".into()));
        }

        let data_dir = std::env::var("DATA_DIR").unwrap_or_else(|_| "./data".into());
        let data_dir = PathBuf::from(data_dir);

        let default_locale = std::env::var("DEFAULT_LOCALE").unwrap_or_else(|_| "en".into());
        let default_locale = normalize_locale(&default_locale).ok_or_else(|| {
            AppError::Config(format!(
                "DEFAULT_LOCALE must be one of: {}",
                SUPPORTED_LOCALES.join(", ")
            ))
        })?;

        Ok(Self {
            bot_token,
            owner_id,
            data_dir,
            default_locale,
        })
    }

    /// Numeric Telegram bot id from the token. This non-secret value scopes
    /// cached `file_id` values, which Telegram binds to one specific bot.
    pub fn bot_id(&self) -> &str {
        self.bot_token
            .split_once(':')
            .map(|(id, _)| id)
            .unwrap_or("unknown")
    }

    /// Path of the SQLite database file inside [`Self::data_dir`].
    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("rustdepot.db")
    }

    /// Ensure the data directory exists.
    pub fn ensure_data_dir(&self) -> Result<()> {
        std::fs::create_dir_all(&self.data_dir)
            .map_err(|e| AppError::Config(format!("cannot create DATA_DIR: {e}")))
    }
}

/// Normalize a locale string to a supported locale code.
/// Accepts common variants (`en-US`, `ru_RU`, `UK`, ...). Returns `None` when
/// the locale is not supported.
pub fn normalize_locale(raw: &str) -> Option<String> {
    let lowered = raw.trim().to_ascii_lowercase();
    let base = lowered.split(['-', '_']).next().unwrap_or(lowered.as_str());
    match base {
        "en" => Some("en".into()),
        "uk" | "ua" => Some("uk".into()),
        "ru" => Some("ru".into()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_locale_accepts_variants() {
        assert_eq!(normalize_locale("en").as_deref(), Some("en"));
        assert_eq!(normalize_locale("EN-us").as_deref(), Some("en"));
        assert_eq!(normalize_locale("uk").as_deref(), Some("uk"));
        assert_eq!(normalize_locale("ua").as_deref(), Some("uk"));
        assert_eq!(normalize_locale("ru_RU").as_deref(), Some("ru"));
        assert_eq!(normalize_locale("de"), None);
        assert_eq!(normalize_locale(""), None);
    }
}
