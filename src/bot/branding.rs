//! Bundled brand banners and their Telegram photo sources.
//!
//! The PNGs in `assets/banners/` are optimized derivatives of the original
//! artwork in `docs/assets/banners/`. They are embedded in the executable so
//! prebuilt binaries need no asset directory or external file host. Telegram
//! file ids are obtained lazily from real upload responses and cached by
//! `services::assets`; no identifier is invented here.

use telers::types::InputFile;

/// One embedded banner. `key` matches the default category name where
/// applicable; `PromptDepot` is the main-menu artwork.
#[derive(Clone, Copy)]
pub struct BrandAsset {
    pub key: &'static str,
    pub file_name: &'static str,
    pub bytes: &'static [u8],
}

impl BrandAsset {
    const fn new(key: &'static str, file_name: &'static str, bytes: &'static [u8]) -> Self {
        Self {
            key,
            file_name,
            bytes,
        }
    }

    /// Stable cache namespace for this exact binary content. FNV-1a is used
    /// only as a cache validator, never as a Telegram identifier or for
    /// security. Changing the artwork changes the key and forces re-upload.
    pub fn cache_key(&self) -> String {
        let mut hash = 0xcbf29ce484222325_u64;
        for byte in self.bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        format!("asset.banner.{}.{hash:016x}", self.key)
    }

    /// Bot-scoped persistent key. Telegram file ids are not portable between
    /// bots, so a copied database must never reuse another bot's cached id.
    pub fn cache_key_for(&self, bot_id: &str) -> String {
        format!("bot.{bot_id}.{}", self.cache_key())
    }
}

impl std::fmt::Debug for BrandAsset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrandAsset")
            .field("key", &self.key)
            .field("file_name", &self.file_name)
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

macro_rules! banner {
    ($name:ident, $key:literal) => {
        pub static $name: BrandAsset = BrandAsset::new(
            $key,
            concat!($key, ".png"),
            include_bytes!(concat!("../../assets/banners/", $key, ".png")),
        );
    };
}

banner!(PROMPT_DEPOT, "PromptDepot");
banner!(CHATGPT, "ChatGPT");
banner!(CLAUDE, "Claude");
banner!(GEMINI, "Gemini");
banner!(GLM, "GLM");
banner!(DEEPSEEK, "DeepSeek");
banner!(QWEN, "Qwen");
banner!(MISTRAL, "Mistral");
banner!(GROK, "Grok");
banner!(KIMI, "Kimi");
banner!(LLAMA, "Llama");

/// Every embedded category banner, in default catalog order.
pub static CATEGORY_ASSETS: [&BrandAsset; 10] = [
    &CHATGPT, &CLAUDE, &GEMINI, &GLM, &DEEPSEEK, &QWEN, &MISTRAL, &GROK, &KIMI, &LLAMA,
];

/// Main-menu artwork.
pub fn main_menu_asset() -> &'static BrandAsset {
    &PROMPT_DEPOT
}

/// Find standard artwork for a default category name. Custom categories and
/// renamed categories simply return `None` and use the instance fallback.
pub fn for_category(name: &str) -> Option<&'static BrandAsset> {
    CATEGORY_ASSETS
        .iter()
        .copied()
        .find(|asset| asset.key.eq_ignore_ascii_case(name.trim()))
}

/// Photo content used by classic and rich navigation alike.
#[derive(Clone, Debug)]
pub enum PhotoSource {
    /// An existing Telegram file id (administrator upload or cached asset).
    FileId(String),
    /// Embedded artwork uploaded lazily on first use.
    Bundled(&'static BrandAsset),
}

impl PhotoSource {
    pub fn input_file(&self) -> InputFile {
        match self {
            Self::FileId(file_id) => InputFile::id(file_id.clone()),
            Self::Bundled(asset) => InputFile::buffered_with_name(asset.bytes, asset.file_name),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_default_category_assets_are_embedded() {
        assert_eq!(CATEGORY_ASSETS.len(), 10);
        for asset in CATEGORY_ASSETS {
            assert!(
                asset.bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                "{}",
                asset.key
            );
            assert!(asset.bytes.len() > 10_000, "{}", asset.key);
            assert!(asset.cache_key().starts_with("asset.banner."));
        }
        assert!(main_menu_asset().bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    }

    #[test]
    fn category_lookup_is_case_insensitive_and_has_no_invented_fallback() {
        assert_eq!(for_category("claude").map(|a| a.key), Some("Claude"));
        assert_eq!(for_category(" ChatGPT ").map(|a| a.key), Some("ChatGPT"));
        assert!(for_category("Other models").is_none());
        assert!(for_category("Custom").is_none());
    }

    #[test]
    fn cache_key_depends_on_content() {
        let key = CHATGPT.cache_key();
        assert_eq!(key, CHATGPT.cache_key());
        assert_ne!(key, CLAUDE.cache_key());
        assert_ne!(
            CHATGPT.cache_key_for("123456"),
            CHATGPT.cache_key_for("654321"),
            "file id caches must be isolated by bot id"
        );
        assert!(CHATGPT.cache_key_for("123456").starts_with("bot.123456."));
    }
}
