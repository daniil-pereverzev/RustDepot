//! Shared application state for handlers + a small per-user rate limiter.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use sqlx::SqlitePool;

use crate::config::Config;
use crate::localization::Locales;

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
    pub limiter: Arc<RateLimiter>,
}

impl AppState {
    pub fn new(pool: SqlitePool, config: Config, locales: Locales) -> Self {
        Self {
            pool,
            config: Arc::new(config),
            locales: Arc::new(locales),
            emoji_enabled: Arc::new(AtomicBool::new(true)),
            limiter: Arc::new(RateLimiter::new(40, 15)),
        }
    }

    pub fn icons_enabled(&self) -> bool {
        self.emoji_enabled.load(Ordering::Relaxed)
    }

    /// Disable custom emoji icons process-wide (telegram rejected them).
    pub fn disable_icons(&self) {
        self.emoji_enabled.store(false, Ordering::Relaxed);
        tracing::warn!("custom emoji disabled: telegram rejected icon_custom_emoji_id");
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
