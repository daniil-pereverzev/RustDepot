//! Shared application state for handlers + a small per-user rate limiter.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use sqlx::SqlitePool;

use crate::config::Config;
use crate::localization::Locales;
use crate::modules::manager::ModuleManager;

type AssetLock = Arc<tokio::sync::Mutex<()>>;
type AssetLocks = Arc<Mutex<HashMap<&'static str, AssetLock>>>;

/// Fixed-window per-user rate limiter (in-memory; resets on restart, which is
/// acceptable for abuse protection).
pub struct RateLimiter {
    windows: Mutex<HashMap<i64, Window>>,
    limit: u32,
    window_secs: i64,
}

struct Window {
    start: i64,
    count: u32,
}

impl RateLimiter {
    pub fn new(limit: u32, window_secs: i64) -> Self {
        Self {
            windows: Mutex::new(HashMap::new()),
            limit,
            window_secs,
        }
    }

    /// Record an action; returns false when the user exceeded the limit.
    pub fn allow(&self, user_id: i64) -> bool {
        let now = crate::domain::now_unix();
        let mut windows = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        // Bound memory: drop expired windows when the map grows large.
        if windows.len() > 10_000 {
            windows.retain(|_, w| now - w.start < self.window_secs);
        }
        let entry = windows.entry(user_id).or_insert(Window {
            start: now,
            count: 0,
        });
        if now - entry.start >= self.window_secs {
            entry.start = now;
            entry.count = 0;
        }
        entry.count += 1;
        entry.count <= self.limit
    }
}

#[derive(Clone)]
pub struct AppState {
    pub pool: SqlitePool,
    pub config: Arc<Config>,
    pub locales: Arc<Locales>,
    /// When false, keyboards are built without custom emoji icons
    /// (fallback after telegram rejected them, or no pack imported).
    pub emoji_enabled: Arc<AtomicBool>,
    /// Process-wide rich-message fallback after Telegram rejects a rich request.
    pub rich_messages_enabled: Arc<AtomicBool>,
    /// Per-asset upload locks: one flood-limited banner must not block others.
    asset_upload_locks: AssetLocks,
    /// Serializes localization DB mutations with their in-memory mirror.
    pub localization_lock: Arc<tokio::sync::Mutex<()>>,
    pub(super) design_icons: Arc<std::sync::RwLock<Vec<String>>>,
    design_icons_refresh: Arc<tokio::sync::Mutex<()>>,
    pub limiter: Arc<RateLimiter>,
    /// Optional module subsystem (lifecycle, persisted enablement).
    pub modules: Arc<ModuleManager>,
    /// Bounded cache of the last edited payload hash per `(chat_id, message_id)`
    /// so repeated identical callbacks skip the HTTP request and avoid telers
    /// logging `TelegramBadRequest: message is not modified` as ERROR.
    last_edit_hashes: Arc<Mutex<HashMap<(i64, i64), u64>>>,
}

impl AppState {
    pub fn new(pool: SqlitePool, config: Config, locales: Locales) -> Self {
        let modules = crate::modules::registry::build(pool.clone(), &config);
        Self {
            pool,
            config: Arc::new(config),
            locales: Arc::new(locales),
            emoji_enabled: Arc::new(AtomicBool::new(true)),
            rich_messages_enabled: Arc::new(AtomicBool::new(true)),
            asset_upload_locks: Arc::new(Mutex::new(HashMap::new())),
            localization_lock: Arc::new(tokio::sync::Mutex::new(())),
            design_icons: Default::default(),
            design_icons_refresh: Default::default(),
            limiter: Arc::new(RateLimiter::new(40, 15)),
            modules,
            last_edit_hashes: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn last_edit_hash(&self, chat_id: i64, message_id: i64) -> Option<u64> {
        self.last_edit_hashes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(chat_id, message_id))
            .copied()
    }

    pub fn store_edit_hash(&self, chat_id: i64, message_id: i64, hash: u64) {
        let mut map = self
            .last_edit_hashes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if map.len() >= 512 {
            map.clear();
        }
        map.insert((chat_id, message_id), hash);
    }

    pub async fn refresh_design_icons(&self) -> crate::error::Result<bool> {
        let _guard = self.design_icons_refresh.lock().await;
        let icons = crate::services::emoji::initialize_design_icons(&self.pool).await?;
        let available = !icons.is_empty();
        *self
            .design_icons
            .write()
            .unwrap_or_else(|error| error.into_inner()) = icons;
        Ok(available)
    }

    /// Load persistent per-locale overrides after the database seed/migration.
    pub async fn initialize_localization(&self) -> crate::error::Result<()> {
        let _guard = self.localization_lock.lock().await;
        crate::services::localization::migrate_legacy_description(&self.pool).await?;
        let overrides = crate::services::localization::load_overrides(&self.pool).await?;
        self.locales.replace_overrides(overrides);
        Ok(())
    }

    /// Write a localization override and update its memory mirror in the same
    /// serialized critical section. The returned DB value is canonicalized.
    pub async fn set_localization_override(
        &self,
        locale: &str,
        key: &str,
        value: &str,
    ) -> crate::error::Result<()> {
        let _guard = self.localization_lock.lock().await;
        let stored =
            crate::services::localization::set_override(&self.pool, locale, key, value).await?;
        self.locales.set_override(locale, key, stored);
        Ok(())
    }

    pub async fn reset_localization_overrides(
        &self,
        locale: &str,
        keys: &[&str],
    ) -> crate::error::Result<()> {
        let _guard = self.localization_lock.lock().await;
        crate::services::localization::reset_many(&self.pool, locale, keys).await?;
        for key in keys {
            self.locales.clear_override(locale, key);
        }
        Ok(())
    }

    pub async fn toggle_localization_override(
        &self,
        locale: &str,
        key: &str,
    ) -> crate::error::Result<String> {
        let _guard = self.localization_lock.lock().await;
        let value = if self.locales.text(locale, key) == "1" {
            "0"
        } else {
            "1"
        };
        let stored =
            crate::services::localization::set_override(&self.pool, locale, key, value).await?;
        self.locales.set_override(locale, key, stored.clone());
        Ok(stored)
    }

    pub fn asset_upload_lock(&self, asset_key: &'static str) -> AssetLock {
        let mut locks = self
            .asset_upload_locks
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        locks
            .entry(asset_key)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    pub fn icons_enabled(&self) -> bool {
        self.emoji_enabled.load(Ordering::Relaxed)
    }

    /// Disable custom emoji icons process-wide (telegram rejected them).
    pub fn disable_icons(&self) {
        self.emoji_enabled.store(false, Ordering::Relaxed);
        tracing::warn!("custom emoji disabled: telegram rejected icon_custom_emoji_id");
    }

    pub fn rich_messages_enabled(&self) -> bool {
        self.rich_messages_enabled.load(Ordering::Relaxed)
    }

    /// Disable rich messages process-wide after a rejected rich API request.
    /// The setting remains persistent; this flag is a conservative runtime
    /// fallback and resets on restart, like the custom-emoji fallback.
    pub fn disable_rich_messages(&self) {
        self.rich_messages_enabled.store(false, Ordering::Relaxed);
        tracing::warn!("rich messages disabled for this process: telegram rejected a rich request");
    }

    /// Apply an explicit admin toggle to the runtime fallback flag as well as
    /// the persistent setting. A rejected request can still disable it again.
    pub fn set_rich_messages_runtime(&self, enabled: bool) {
        self.rich_messages_enabled.store(enabled, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limiter_blocks_after_limit() {
        let limiter = RateLimiter::new(3, 60);
        assert!(limiter.allow(1));
        assert!(limiter.allow(1));
        assert!(limiter.allow(1));
        assert!(!limiter.allow(1), "fourth request in window is blocked");
        assert!(limiter.allow(2), "other users are unaffected");
    }

    #[test]
    fn rate_limiter_window_resets() {
        // A zero-second window resets on every check.
        let limiter = RateLimiter::new(1, 0);
        assert!(limiter.allow(1));
        assert!(limiter.allow(1));
    }
}
