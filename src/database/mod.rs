//! Database bootstrap: connection pool (WAL, busy timeout, foreign keys),
//! migrations and idempotent seed data.

pub mod repositories;

use std::path::Path;
use std::time::Duration;

use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

use crate::config::Config;
use crate::domain::{now_unix, settings};
use crate::error::Result;

/// Open (or create) a pool for the database file at `path`.
///
/// Pragmas: WAL journal mode, 5 s busy timeout, foreign keys ON.
/// The pool is deliberately small: SQLite permits one writer at a time and
/// WAL allows concurrent readers.
pub async fn connect_path(path: &Path) -> Result<SqlitePool> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| crate::error::AppError::Config(format!("cannot create data dir: {e}")))?;
    }
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5))
        .foreign_keys(true);

    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .acquire_timeout(Duration::from_secs(10))
        .connect_with(options)
        .await?;
    Ok(pool)
}

/// Build the pool from the application configuration.
pub async fn init_pool(config: &Config) -> Result<SqlitePool> {
    config.ensure_data_dir()?;
    connect_path(&config.db_path()).await
}

/// Apply all migrations embedded from `migrations/`.
pub async fn migrate(pool: &SqlitePool) -> Result<()> {
    sqlx::migrate!("./migrations").run(pool).await?;
    Ok(())
}

/// Idempotent seed: default settings, default categories/statuses (once,
/// marked by a settings flag) and the owner from `OWNER_ID` (every start).
pub async fn seed(pool: &SqlitePool, config: &Config) -> Result<()> {
    let now = now_unix();
    let mut tx = pool.begin().await?;

    // Instance default locale comes from the environment on first seed. It
    // must be inserted before defaults, otherwise the default `en` row wins
    // the conflict and a configured ru/uk locale is silently ignored.
    sqlx::query("INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3) ON CONFLICT (key) DO NOTHING")
        .bind(settings::keys::DEFAULT_LOCALE)
        .bind(&config.default_locale)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    // Settings defaults (never overwrite existing values).
    for (key, value) in settings::defaults() {
        sqlx::query("INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3) ON CONFLICT (key) DO NOTHING")
            .bind(key)
            .bind(value)
            .bind(now)
            .execute(&mut *tx)
            .await?;
    }

    // One-time content seed, guarded by a marker so admin deletions and
    // locale changes never cause duplicates.
    let marker: Option<String> =
        sqlx::query_scalar("SELECT value FROM settings WHERE key = 'seeded_content_v1'")
            .fetch_optional(&mut *tx)
            .await?;

    if marker.is_none() {
        seed_statuses(&mut tx, &config.default_locale, now).await?;
        seed_categories(&mut tx, &config.default_locale, now).await?;
        sqlx::query(
            "INSERT INTO settings (key, value, updated_at) VALUES ('seeded_content_v1', '1', ?1)",
        )
        .bind(now)
        .execute(&mut *tx)
        .await?;
    }

    // Owner from the environment is authoritative on every start.
    // Changing OWNER_ID transfers ownership: any previous owner is demoted
    // to administrator (documented behavior).
    sqlx::query("UPDATE users SET role = 'admin' WHERE role = 'owner' AND id != ?1")
        .bind(config.owner_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO users (id, role, created_at, last_seen_at) VALUES (?1, 'owner', ?2, ?2) \
         ON CONFLICT (id) DO UPDATE SET role = 'owner'",
    )
    .bind(config.owner_id)
    .bind(now)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(())
}

async fn seed_statuses(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    locale: &str,
    now: i64,
) -> Result<()> {
    // (en, ru, uk) names for the five initial verification statuses.
    let names: [(&str, &str, &str); 5] = [
        ("Tested", "Протестировано", "Протестовано"),
        ("Partially works", "Частично работает", "Частково працює"),
        ("Not tested", "Не протестировано", "Не тестовано"),
        ("Broken", "Не работает", "Не працює"),
        ("Outdated", "Устарело", "Застаріло"),
    ];
    for (idx, (en, ru, uk)) in names.iter().enumerate() {
        let name = match locale {
            "ru" => *ru,
            "uk" => *uk,
            _ => *en,
        };
        sqlx::query(
            "INSERT INTO statuses (name, position, created_at) VALUES (?1, ?2, ?3) \
             ON CONFLICT (name) DO NOTHING",
        )
        .bind(name)
        .bind((idx as i64 + 1) * 10)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

async fn seed_categories(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    locale: &str,
    now: i64,
) -> Result<()> {
    let other = match locale {
        "ru" => "Другие модели",
        "uk" => "Інші моделі",
        _ => "Other models",
    };
    let names: Vec<&str> = vec![
        "ChatGPT", "Claude", "Gemini", "GLM", "DeepSeek", "Qwen", "Mistral", "Grok", "Kimi",
        "Llama", other,
    ];
    for (idx, name) in names.iter().enumerate() {
        sqlx::query(
            "INSERT INTO categories (name, position, created_at, updated_at) VALUES (?1, ?2, ?3, ?3) \
             ON CONFLICT DO NOTHING",
        )
        .bind(name)
        .bind((idx as i64 + 1) * 10)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}
