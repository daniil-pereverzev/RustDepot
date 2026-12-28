//! Environment configuration. The bot is configured exclusively through
//! environment variables (optionally via a `.env` file in development).

use std::path::PathBuf;

use crate::error::{AppError, Result};

/// Supported interface locales.
pub const SUPPORTED_LOCALES: [&str; 3] = ["en", "uk", "ru"];

#[derive(Clone)]
pub struct Config {
    /// Telegram bot token. Secret: never logged, never included in errors.
    pub bot_token: String,
    /// Telegram user id of the instance owner (immutable through the panel).
    pub owner_id: i64,
    /// Directory holding the SQLite database and other persistent data.
    pub data_dir: PathBuf,
    /// Instance-default locale (en/uk/ru).
    pub default_locale: String,
    /// MTProto application id for the importer's optional user client
    /// (TELEGRAM_API_ID). Not a secret on its own (it is paired with the
    /// secret api hash), so it stays visible in redacted Debug output.
    pub telegram_api_id: Option<i32>,
    /// MTProto application hash (TELEGRAM_API_HASH). Secret.
    pub telegram_api_hash: Option<String>,
    /// Mistral API key for the optional AI parser (MISTRAL_API_KEY). Secret.
    pub mistral_api_key: Option<String>,
}

impl std::fmt::Debug for Config {
    /// Redacted debug output: secrets never appear in logs, even through
    /// accidental `{:?}` formatting (AGENTS.md §7).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("bot_token", &"<redacted>")
            .field("owner_id", &self.owner_id)
            .field("data_dir", &self.data_dir)
            .field("default_locale", &self.default_locale)
            .field("telegram_api_id", &self.telegram_api_id)
            .field(
                "telegram_api_hash",
                &self.telegram_api_hash.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "mistral_api_key",
                &self.mistral_api_key.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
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

        // Optional importer secrets. Absent or EMPTY = the corresponding
        // capability is unavailable; existing installations (and panels that
        // export unfilled optional variables as empty strings) need no new
        // variables.
        let telegram_api_id = parse_optional_api_id(std::env::var("TELEGRAM_API_ID").ok())?;
        let telegram_api_hash = optional_secret(std::env::var("TELEGRAM_API_HASH").ok());
        let mistral_api_key = optional_secret(std::env::var("MISTRAL_API_KEY").ok());

        Ok(Self {
            bot_token,
            owner_id,
            data_dir,
            default_locale,
            telegram_api_id,
            telegram_api_hash,
            mistral_api_key,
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

/// Trimmed optional secret: absent or blank means "not configured".
fn optional_secret(raw: Option<String>) -> Option<String> {
    raw.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// Optional numeric Telegram api id: absent/blank = None, non-numeric = error.
fn parse_optional_api_id(raw: Option<String>) -> Result<Option<i32>> {
    match raw {
        Some(raw) if !raw.trim().is_empty() => raw
            .trim()
            .parse::<i32>()
            .map(Some)
            .map_err(|_| AppError::Config("TELEGRAM_API_ID must be a numeric app id".into())),
        _ => Ok(None),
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

    #[test]
    fn debug_output_redacts_secrets() {
        let config = Config {
            bot_token: "123456:super-secret-token".to_string(),
            owner_id: 1,
            data_dir: PathBuf::from("./data"),
            default_locale: "en".to_string(),
            telegram_api_id: Some(12345),
            telegram_api_hash: Some("super-secret-hash".to_string()),
            mistral_api_key: Some("super-secret-key".to_string()),
        };
        let debug = format!("{config:?}");
        assert!(!debug.contains("super-secret-token"));
        assert!(!debug.contains("super-secret-hash"));
        assert!(!debug.contains("super-secret-key"));
        assert!(debug.contains("<redacted>"));
        assert!(debug.contains("12345"), "non-secret api id stays visible");
    }

    #[test]
    fn empty_optional_env_means_not_configured() {
        // Panels export unfilled optional variables as empty strings; that
        // must never break startup of existing installations.
        assert_eq!(parse_optional_api_id(None).unwrap(), None);
        assert_eq!(parse_optional_api_id(Some("".to_string())).unwrap(), None);
        assert_eq!(
            parse_optional_api_id(Some("   ".to_string())).unwrap(),
            None
        );
        assert_eq!(
            parse_optional_api_id(Some("12345".to_string())).unwrap(),
            Some(12345)
        );
        assert!(parse_optional_api_id(Some("abc".to_string())).is_err());
        assert_eq!(optional_secret(None), None);
        assert_eq!(optional_secret(Some("".to_string())), None);
        assert_eq!(optional_secret(Some("  ".to_string())), None);
        assert_eq!(
            optional_secret(Some(" key ".to_string())),
            Some("key".to_string())
        );
    }
}
