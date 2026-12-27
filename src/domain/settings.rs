//! Instance settings: known keys, defaults and typed access helpers.
//! Values are stored in the `settings` table as TEXT.

/// Settings keys. Kept as constants to avoid typos across the codebase.
pub mod keys {
    pub const BOT_NAME: &str = "bot_name";
    pub const BOT_DESCRIPTION: &str = "bot_description";
    /// Telegram file_id of the banner photo (sent with /start).
    pub const BANNER_FILE_ID: &str = "banner_file_id";
    /// Banner media kind: "photo" (default) — extensible.
    pub const BANNER_KIND: &str = "banner_kind";
    /// Instance default locale (en/uk/ru).
    pub const DEFAULT_LOCALE: &str = "default_locale";
    /// Items per page in lists (materials, categories, search results).
    pub const PAGE_SIZE: &str = "page_size";
    /// Name of the imported custom emoji sticker set (short name).
    pub const EMOJI_PACK: &str = "emoji_pack";
    /// JSON object of enabled user sections, e.g. {"search":true,"latest":true}.
    pub const SECTIONS: &str = "sections";
}

pub const DEFAULT_BOT_NAME: &str = "RustDepot";
pub const DEFAULT_PAGE_SIZE: i64 = 8;
pub const MAX_PAGE_SIZE: i64 = 50;

/// Default values applied by the idempotent seed at startup.
pub fn defaults() -> Vec<(&'static str, String)> {
    vec![
        (keys::BOT_NAME, DEFAULT_BOT_NAME.to_string()),
        (keys::BOT_DESCRIPTION, String::new()),
        (keys::BANNER_FILE_ID, String::new()),
        (keys::BANNER_KIND, "photo".to_string()),
        (keys::DEFAULT_LOCALE, "en".to_string()),
        (keys::PAGE_SIZE, DEFAULT_PAGE_SIZE.to_string()),
        (keys::EMOJI_PACK, String::new()),
        (
            keys::SECTIONS,
            r#"{"search":true,"latest":true,"language":true}"#.to_string(),
        ),
    ]
}

/// Which user-facing sections are enabled (main menu buttons).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Sections {
    #[serde(default = "default_true")]
    pub search: bool,
    #[serde(default = "default_true")]
    pub latest: bool,
    #[serde(default = "default_true")]
    pub language: bool,
}

fn default_true() -> bool {
    true
}

impl Default for Sections {
    fn default() -> Self {
        Self {
            search: true,
            latest: true,
            language: true,
        }
    }
}

impl Sections {
    pub fn from_json(raw: &str) -> Self {
        serde_json::from_str(raw).unwrap_or_default()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }
}
