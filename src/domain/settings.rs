//! Values are stored in the `settings` table as TEXT.

/// Settings keys. Kept as constants to avoid typos across the codebase.
pub mod keys {
    pub const BOT_NAME: &str = "bot_name";
    /// Legacy instance-wide description, migrated once into the default
    /// locale's `menu.default_description` override.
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
    /// Use Telegram Rich Messages for user-facing navigation when available.
    pub const RICH_MENU_ENABLED: &str = "rich_menu_enabled";
    /// Show the bot name below the main-menu banner.
    pub const MENU_TITLE_ENABLED: &str = "menu_title_enabled";
    /// Use the bundled standard banners when no admin banner overrides them.
    pub const BRANDING_ENABLED: &str = "branding_enabled";

    // ----- importer module settings (validated in services::importer) -----
    /// Master switch for the AI parser (additionally requires MISTRAL_API_KEY
    /// and per-source owner consent `allow_ai`).
    pub const IMPORTER_AI_ENABLED: &str = "importer.ai_enabled";
    /// Mistral model name used for AI parsing.
    pub const IMPORTER_AI_MODEL: &str = "importer.ai_model";
    /// Daily AI budget in USD cents (estimated cost, see docs/importer.md).
    pub const IMPORTER_AI_DAILY_BUDGET_CENTS: &str = "importer.ai_daily_budget_cents";
    /// Hard cap of AI requests per UTC day.
    pub const IMPORTER_AI_MAX_REQUESTS_PER_DAY: &str = "importer.ai_max_requests_per_day";
    /// JSON object overriding template field aliases; empty = built-in defaults.
    pub const IMPORTER_TEMPLATE_ALIASES: &str = "importer.template_aliases";
    /// Chat id the bot re-uploads imported files to in order to obtain
    /// bot-scoped file_id values; empty = the owner's private chat.
    pub const IMPORTER_STORAGE_CHAT_ID: &str = "importer.storage_chat_id";
    /// Maximum size of one downloaded attachment in bytes.
    pub const IMPORTER_MAX_FILE_BYTES: &str = "importer.max_file_bytes";
    /// Estimated AI input price, USD cents per 1M tokens (cost accounting only).
    pub const IMPORTER_AI_PRICE_INPUT_CENTS_PER_MTOK: &str =
        "importer.ai_price_input_cents_per_mtok";
    /// Estimated AI output price, USD cents per 1M tokens (cost accounting only).
    pub const IMPORTER_AI_PRICE_OUTPUT_CENTS_PER_MTOK: &str =
        "importer.ai_price_output_cents_per_mtok";
    /// Publish imported materials automatically when they pass every safety
    /// check (default on; materials with rejected attachments always stay
    /// unpublished drafts for admin review).
    pub const IMPORTER_AUTO_PUBLISH: &str = "importer.auto_publish";
}

/// Settings key holding the persisted desired state of an optional module
/// (`1` = enabled, `0`/absent = disabled). See `modules::manager`.
pub fn module_enabled_key(module_id: &str) -> String {
    format!("module.{module_id}.enabled")
}

/// Module ids are stable slugs used in settings keys and callback data.
pub fn valid_module_id(module_id: &str) -> bool {
    !module_id.is_empty()
        && module_id.len() <= 32
        && module_id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

pub const DEFAULT_BOT_NAME: &str = "RustDepot";
pub const DEFAULT_PAGE_SIZE: i64 = 8;
pub const MAX_PAGE_SIZE: i64 = 50;

/// Boolean settings exposed as admin toggles. Greeting/footer content and
/// enablement are localized separately through `services::localization`.
pub const TOGGLE_KEYS: [&str; 3] = [
    keys::RICH_MENU_ENABLED,
    keys::BRANDING_ENABLED,
    keys::MENU_TITLE_ENABLED,
];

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
        (keys::MENU_TITLE_ENABLED, "0".to_string()),
        (keys::RICH_MENU_ENABLED, "1".to_string()),
        (keys::BRANDING_ENABLED, "1".to_string()),
        // Importer defaults (module itself stays disabled until enabled).
        (keys::IMPORTER_AI_ENABLED, "0".to_string()),
        (keys::IMPORTER_AI_MODEL, "mistral-small-latest".to_string()),
        (keys::IMPORTER_AI_DAILY_BUDGET_CENTS, "100".to_string()),
        (keys::IMPORTER_AI_MAX_REQUESTS_PER_DAY, "200".to_string()),
        (keys::IMPORTER_TEMPLATE_ALIASES, String::new()),
        (keys::IMPORTER_STORAGE_CHAT_ID, String::new()),
        (
            keys::IMPORTER_MAX_FILE_BYTES,
            (20 * 1024 * 1024).to_string(),
        ),
        // Approximate mistral-small list prices; admins can adjust them to
        // their actual plan. Used only for budget estimates, never billed.
        (
            keys::IMPORTER_AI_PRICE_INPUT_CENTS_PER_MTOK,
            "10".to_string(),
        ),
        (
            keys::IMPORTER_AI_PRICE_OUTPUT_CENTS_PER_MTOK,
            "30".to_string(),
        ),
        // Auto-publish clean imports by default; the owner can turn it off in
        // the importer overview. Materials with rejected attachments always
        // stay drafts regardless of this flag.
        (keys::IMPORTER_AUTO_PUBLISH, "1".to_string()),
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
