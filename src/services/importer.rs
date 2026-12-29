//! Importer services: business rules for module settings, AI budget
//! accounting and (later stages) source management. No Telegram types, no
//! HTML. SQL stays in `database::repositories::importer` / `settings`.
//!
//! Authorization (AGENTS.md §5.5): functions that manage the user session or
//! external providers require the owner role, checked here in the service
//! layer in addition to the handler-level checks.

use sqlx::{Acquire, SqlitePool};

use crate::database::repositories::importer::UsageRepo;
use crate::database::repositories::settings::SettingsRepo;
use crate::domain::importer::{AiUsage, day_key};
use crate::domain::now_unix;
use crate::domain::settings::keys;
use crate::error::{AppError, Result};

/// Defaults mirrored from `domain::settings::defaults()` for robust reads.
pub const DEFAULT_AI_MODEL: &str = "mistral-small-latest";
pub const DEFAULT_AI_DAILY_BUDGET_CENTS: i64 = 100;
pub const DEFAULT_AI_MAX_REQUESTS_PER_DAY: i64 = 200;
pub const DEFAULT_MAX_FILE_BYTES: i64 = 20 * 1024 * 1024;
pub const DEFAULT_PRICE_INPUT_CENTS_PER_MTOK: i64 = 10;
pub const DEFAULT_PRICE_OUTPUT_CENTS_PER_MTOK: i64 = 30;

/// Hard bounds for admin-provided values.
pub const MAX_AI_BUDGET_CENTS: i64 = 1_000_000; // $10 000/day absolute ceiling
pub const MAX_AI_REQUESTS_PER_DAY: i64 = 10_000;
pub const MIN_MAX_FILE_BYTES: i64 = 1024;
pub const MAX_MAX_FILE_BYTES: i64 = 50 * 1024 * 1024; // Bot API upload limit

/// Effective importer settings, loaded from the `settings` table.
#[derive(Debug, Clone)]
pub struct ImporterSettings {
    pub ai_enabled: bool,
    pub ai_model: String,
    pub ai_daily_budget_cents: i64,
    pub ai_max_requests_per_day: i64,
    /// Raw JSON of custom template aliases (empty = built-in defaults).
    pub template_aliases_json: String,
    /// Chat id for file re-uploads; None = the owner's private chat.
    pub storage_chat_id: Option<i64>,
    pub max_file_bytes: i64,
    pub price_input_cents_per_mtok: i64,
    pub price_output_cents_per_mtok: i64,
    /// Instance default locale, used to localize importer-generated
    /// fallback names (neutral titles, "Other" category, "Not tested").
    pub default_locale: String,
    /// Publish imported materials automatically when they pass every safety
    /// check. Absent setting = ON (the seeded default); materials with
    /// rejected attachments always stay unpublished drafts for review.
    pub auto_publish: bool,
}

impl ImporterSettings {
    pub async fn load(pool: &SqlitePool) -> Result<Self> {
        let mut conn = pool.acquire().await?;
        let all = SettingsRepo::all(&mut conn).await?;
        let get = |key: &str| all.get(key).cloned();
        let flag = |key: &str| get(key).as_deref() == Some("1");
        let num = |key: &str, default: i64| {
            get(key)
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(default)
        };
        let storage_chat_id = get(keys::IMPORTER_STORAGE_CHAT_ID)
            .and_then(|v| v.trim().parse::<i64>().ok())
            .filter(|id| *id != 0);
        Ok(Self {
            ai_enabled: flag(keys::IMPORTER_AI_ENABLED),
            ai_model: get(keys::IMPORTER_AI_MODEL)
                .filter(|m| !m.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_AI_MODEL.to_string()),
            ai_daily_budget_cents: num(
                keys::IMPORTER_AI_DAILY_BUDGET_CENTS,
                DEFAULT_AI_DAILY_BUDGET_CENTS,
            )
            .clamp(0, MAX_AI_BUDGET_CENTS),
            ai_max_requests_per_day: num(
                keys::IMPORTER_AI_MAX_REQUESTS_PER_DAY,
                DEFAULT_AI_MAX_REQUESTS_PER_DAY,
            )
            .clamp(0, MAX_AI_REQUESTS_PER_DAY),
            template_aliases_json: get(keys::IMPORTER_TEMPLATE_ALIASES).unwrap_or_default(),
            storage_chat_id,
            max_file_bytes: num(keys::IMPORTER_MAX_FILE_BYTES, DEFAULT_MAX_FILE_BYTES)
                .clamp(MIN_MAX_FILE_BYTES, MAX_MAX_FILE_BYTES),
            price_input_cents_per_mtok: num(
                keys::IMPORTER_AI_PRICE_INPUT_CENTS_PER_MTOK,
                DEFAULT_PRICE_INPUT_CENTS_PER_MTOK,
            )
            .max(0),
            price_output_cents_per_mtok: num(
                keys::IMPORTER_AI_PRICE_OUTPUT_CENTS_PER_MTOK,
                DEFAULT_PRICE_OUTPUT_CENTS_PER_MTOK,
            )
            .max(0),
            default_locale: get(keys::DEFAULT_LOCALE).unwrap_or_else(|| "en".to_string()),
            // Default ON when the key is absent (pre-feature databases); the
            // seed writes "1" explicitly, the admin toggle writes "0"/"1".
            auto_publish: get(keys::IMPORTER_AUTO_PUBLISH)
                .map(|v| v == "1")
                .unwrap_or(true),
        })
    }

    /// Estimated cost in USD cents of one AI request with the given token
    /// usage. Approximation for budget enforcement only (see docs/importer.md).
    pub fn estimate_cost_cents(&self, prompt_tokens: i64, completion_tokens: i64) -> i64 {
        let input = prompt_tokens.saturating_mul(self.price_input_cents_per_mtok) / 1_000_000;
        let output = completion_tokens.saturating_mul(self.price_output_cents_per_mtok) / 1_000_000;
        input.saturating_add(output)
    }
}

async fn set_setting(pool: &SqlitePool, key: &str, value: &str) -> Result<()> {
    let mut conn = pool.acquire().await?;
    SettingsRepo::set(&mut conn, key, value).await
}

/// Enable/disable the AI parser. Owner-only (external provider management).
pub async fn set_ai_enabled(pool: &SqlitePool, actor_id: i64, enabled: bool) -> Result<()> {
    crate::services::admins::require_owner(pool, actor_id).await?;
    set_setting(
        pool,
        keys::IMPORTER_AI_ENABLED,
        if enabled { "1" } else { "0" },
    )
    .await?;
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "importer.ai_enabled",
        if enabled { "1" } else { "0" },
        "ok",
        "",
    )
    .await;
    Ok(())
}

/// Set the AI model name. Owner-only. Validated: 1..=64 chars, no whitespace.
pub async fn set_ai_model(pool: &SqlitePool, actor_id: i64, model: &str) -> Result<()> {
    crate::services::admins::require_owner(pool, actor_id).await?;
    let trimmed = model.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > 64
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(AppError::validation(
            "model must be 1..=64 non-whitespace characters",
        ));
    }
    set_setting(pool, keys::IMPORTER_AI_MODEL, trimmed).await?;
    crate::services::audit::log_lossy(pool, actor_id, "importer.ai_model", trimmed, "ok", "").await;
    Ok(())
}

/// Set the daily AI budget (USD cents). Owner-only.
pub async fn set_ai_daily_budget_cents(pool: &SqlitePool, actor_id: i64, cents: i64) -> Result<()> {
    crate::services::admins::require_owner(pool, actor_id).await?;
    if !(0..=MAX_AI_BUDGET_CENTS).contains(&cents) {
        return Err(AppError::validation(format!(
            "budget must be 0..={MAX_AI_BUDGET_CENTS} cents"
        )));
    }
    set_setting(
        pool,
        keys::IMPORTER_AI_DAILY_BUDGET_CENTS,
        &cents.to_string(),
    )
    .await?;
    Ok(())
}

/// Set the daily AI request cap. Owner-only.
pub async fn set_ai_max_requests_per_day(
    pool: &SqlitePool,
    actor_id: i64,
    requests: i64,
) -> Result<()> {
    crate::services::admins::require_owner(pool, actor_id).await?;
    if !(0..=MAX_AI_REQUESTS_PER_DAY).contains(&requests) {
        return Err(AppError::validation(format!(
            "requests must be 0..={MAX_AI_REQUESTS_PER_DAY}"
        )));
    }
    set_setting(
        pool,
        keys::IMPORTER_AI_MAX_REQUESTS_PER_DAY,
        &requests.to_string(),
    )
    .await?;
    Ok(())
}

/// Enable/disable auto-publication of clean imported materials. Owner-only.
/// Materials with rejected attachments always stay drafts regardless.
pub async fn set_auto_publish(pool: &SqlitePool, actor_id: i64, enabled: bool) -> Result<()> {
    crate::services::admins::require_owner(pool, actor_id).await?;
    set_setting(
        pool,
        keys::IMPORTER_AUTO_PUBLISH,
        if enabled { "1" } else { "0" },
    )
    .await?;
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "importer.auto_publish",
        if enabled { "1" } else { "0" },
        "ok",
        "",
    )
    .await;
    Ok(())
}

/// Set the storage chat for file re-uploads. Owner-only. None clears it
/// (falls back to the owner's private chat). Zero is rejected.
pub async fn set_storage_chat_id(
    pool: &SqlitePool,
    actor_id: i64,
    chat_id: Option<i64>,
) -> Result<()> {
    crate::services::admins::require_owner(pool, actor_id).await?;
    if chat_id == Some(0) {
        return Err(AppError::validation("storage chat id must be non-zero"));
    }
    let value = chat_id.map(|id| id.to_string()).unwrap_or_default();
    set_setting(pool, keys::IMPORTER_STORAGE_CHAT_ID, &value).await?;
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "importer.storage_chat_id",
        if value.is_empty() { "default" } else { &value },
        "ok",
        "",
    )
    .await;
    Ok(())
}

/// Set the maximum attachment size. Owner-only.
pub async fn set_max_file_bytes(pool: &SqlitePool, actor_id: i64, bytes: i64) -> Result<()> {
    crate::services::admins::require_owner(pool, actor_id).await?;
    if !(MIN_MAX_FILE_BYTES..=MAX_MAX_FILE_BYTES).contains(&bytes) {
        return Err(AppError::validation(format!(
            "max file bytes must be {MIN_MAX_FILE_BYTES}..={MAX_MAX_FILE_BYTES}"
        )));
    }
    set_setting(pool, keys::IMPORTER_MAX_FILE_BYTES, &bytes.to_string()).await?;
    Ok(())
}

/// Replace the custom template alias map. Content managers may do this
/// (parser configuration, not an external provider). `json` is validated by
/// `AliasMap::from_settings_json`; pass None/empty to reset to built-ins.
pub async fn set_template_aliases(
    pool: &SqlitePool,
    actor_id: i64,
    json: Option<&str>,
) -> Result<()> {
    crate::services::admins::require_content_manager(pool, actor_id).await?;
    let value = json.unwrap_or("").trim();
    // Validate before storing; the parser uses the same constructor.
    crate::modules::importer::parsers::AliasMap::from_settings_json(Some(value))
        .map_err(AppError::validation)?;
    set_setting(pool, keys::IMPORTER_TEMPLATE_ALIASES, value).await?;
    crate::services::audit::log_lossy(pool, actor_id, "importer.template_aliases", "", "ok", "")
        .await;
    Ok(())
}

/// Today's AI usage row (UTC day), if any.
pub async fn ai_usage_today(pool: &SqlitePool) -> Result<Option<AiUsage>> {
    let mut conn = pool.acquire().await?;
    UsageRepo::get_day(&mut conn, &day_key(now_unix())).await
}

/// Budget gate evaluated BEFORE every AI request. Unlike a plain read-check,
/// this RESERVES the request slot atomically (single upsert guarded by both
/// daily caps), so concurrent runs cannot pass the gate simultaneously and
/// overshoot the budget. The cost cap is evaluated on the accumulated token
/// totals, which keeps the estimate accurate to under one cent per day.
/// Returns the machine-readable reason when the request must not be sent.
pub async fn reserve_ai_request(pool: &SqlitePool, settings: &ImporterSettings) -> Result<()> {
    if !settings.ai_enabled {
        return Err(AppError::forbidden("ai_disabled"));
    }
    if settings.ai_max_requests_per_day <= 0 {
        return Err(AppError::forbidden("ai_request_cap_reached"));
    }
    if settings.ai_daily_budget_cents <= 0 {
        return Err(AppError::forbidden("ai_budget_exhausted"));
    }
    let day = day_key(now_unix());
    let mut conn = pool.acquire().await?;
    let reserved = UsageRepo::reserve_request(
        &mut conn,
        &day,
        settings.ai_max_requests_per_day,
        settings.price_input_cents_per_mtok,
        settings.price_output_cents_per_mtok,
        settings.ai_daily_budget_cents,
    )
    .await?;
    if reserved == 0 {
        // A cap is reached; read the row back to report the exact reason.
        let usage = UsageRepo::get_day(&mut conn, &day).await?;
        let reason = match usage {
            Some(usage) if usage.requests >= settings.ai_max_requests_per_day => {
                "ai_request_cap_reached"
            }
            _ => "ai_budget_exhausted",
        };
        return Err(AppError::forbidden(reason));
    }
    Ok(())
}

/// Record one completed AI request's token usage (the request slot itself
/// was already counted by [`reserve_ai_request`], so error paths cannot lose
/// the count). The day's estimated cost is recomputed from the accumulated
/// totals inside the same upsert.
pub async fn record_ai_usage(
    pool: &SqlitePool,
    settings: &ImporterSettings,
    prompt_tokens: i64,
    completion_tokens: i64,
) -> Result<()> {
    let mut conn = pool.acquire().await?;
    UsageRepo::record_tokens(
        &mut conn,
        &day_key(now_unix()),
        prompt_tokens,
        completion_tokens,
        settings.price_input_cents_per_mtok,
        settings.price_output_cents_per_mtok,
    )
    .await
}

// ----- source management (owner-only writes; reads use repositories) -----

use crate::database::repositories::importer::{NewSource, SourceRepo};
use crate::domain::importer::{ImportSource, SourceSettings};

/// Create an import source. Owner-only: sources define what the dedicated
/// Telegram account reads. The chat/topic must be reachable — the handler
/// verifies access before calling this.
pub async fn create_source(
    pool: &SqlitePool,
    actor_id: i64,
    new: NewSource<'_>,
) -> Result<ImportSource> {
    crate::services::admins::require_owner(pool, actor_id).await?;
    let mut conn = pool.acquire().await?;
    let source = SourceRepo::create(&mut conn, new).await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "importer.source_create",
        &source.id.to_string(),
        "ok",
        &source.display_name(),
    )
    .await;
    Ok(source)
}

/// Delete an import source (progress rows cascade). Owner-only.
pub async fn delete_source(pool: &SqlitePool, actor_id: i64, source_id: i64) -> Result<()> {
    crate::services::admins::require_owner(pool, actor_id).await?;
    let mut conn = pool.acquire().await?;
    let source = SourceRepo::require(&mut conn, source_id).await?;
    SourceRepo::delete(&mut conn, source_id).await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "importer.source_delete",
        &source_id.to_string(),
        "ok",
        &source.display_name(),
    )
    .await;
    Ok(())
}

/// Write the mutable settings of a source as one unit. Owner-only. The
/// schedule value is validated before anything is stored.
pub async fn update_source_settings(
    pool: &SqlitePool,
    actor_id: i64,
    source_id: i64,
    settings: &SourceSettings,
) -> Result<()> {
    crate::services::admins::require_owner(pool, actor_id).await?;
    let mut conn = pool.acquire().await?;
    SourceRepo::require(&mut conn, source_id).await?;
    SourceRepo::update_settings(&mut conn, source_id, settings).await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "importer.source_settings",
        &source_id.to_string(),
        "ok",
        "",
    )
    .await;
    Ok(())
}

/// Load one source (read helper for handlers).
pub async fn get_source(pool: &SqlitePool, source_id: i64) -> Result<ImportSource> {
    let mut conn = pool.acquire().await?;
    SourceRepo::require(&mut conn, source_id).await
}

/// Load one import run (read helper for handlers).
pub async fn get_run(pool: &SqlitePool, run_id: i64) -> Result<ImportRun> {
    let mut conn = pool.acquire().await?;
    RunRepo::require(&mut conn, run_id).await
}

// ----- paged reads for the admin screens (handlers stay thin, AGENTS.md §3)
//
// The clamped [`Page`] is computed BEFORE the query so the SQL offset always
// matches the page actually rendered (callback page numbers are untrusted).

use crate::database::repositories::importer::{ItemRepo, RunRepo};
use crate::domain::importer::{ImportItem, ImportRun, ItemStatus, ParserMode, ScheduleValue};
use crate::services::catalog::Page;

/// One page of sources plus the clamped page descriptor.
pub async fn list_sources_page(
    pool: &SqlitePool,
    page_number: u32,
    per_page: i64,
) -> Result<(Vec<ImportSource>, Page)> {
    let mut conn = pool.acquire().await?;
    let total = SourceRepo::count(&mut conn).await?;
    let page = Page::new(page_number, per_page, total);
    let sources = SourceRepo::list_page(&mut conn, page.per_page, page.offset()).await?;
    Ok((sources, page))
}

/// One page of run history of a source plus the clamped page descriptor.
pub async fn list_runs_page(
    pool: &SqlitePool,
    source_id: i64,
    page_number: u32,
    per_page: i64,
) -> Result<(Vec<ImportRun>, Page)> {
    let mut conn = pool.acquire().await?;
    let total = RunRepo::count(&mut conn, Some(source_id)).await?;
    let page = Page::new(page_number, per_page, total);
    let runs =
        RunRepo::list_recent(&mut conn, Some(source_id), page.per_page, page.offset()).await?;
    Ok((runs, page))
}

/// One page of imported items of a source plus the clamped page descriptor.
pub async fn list_imported_items_page(
    pool: &SqlitePool,
    source_id: i64,
    page_number: u32,
    per_page: i64,
) -> Result<(Vec<ImportItem>, Page)> {
    let mut conn = pool.acquire().await?;
    let total = ItemRepo::count_by_status(&mut conn, Some(source_id), ItemStatus::Imported).await?;
    let page = Page::new(page_number, per_page, total);
    let items = ItemRepo::list_by_status(
        &mut conn,
        Some(source_id),
        ItemStatus::Imported,
        page.per_page,
        page.offset(),
    )
    .await?;
    Ok((items, page))
}

/// One page of items with notes/errors of a source plus the clamped page.
pub async fn list_note_items_page(
    pool: &SqlitePool,
    source_id: i64,
    page_number: u32,
    per_page: i64,
) -> Result<(Vec<ImportItem>, Page)> {
    let mut conn = pool.acquire().await?;
    let total = ItemRepo::count_with_notes(&mut conn, Some(source_id)).await?;
    let page = Page::new(page_number, per_page, total);
    let items =
        ItemRepo::list_with_notes(&mut conn, Some(source_id), page.per_page, page.offset()).await?;
    Ok((items, page))
}

/// Aggregate counters for the admin stats screen.
#[derive(Debug, Clone, Copy)]
pub struct ImporterStats {
    pub sources: i64,
    pub runs: i64,
    pub pending: i64,
    pub imported: i64,
    pub skipped: i64,
    pub failed: i64,
}

pub async fn stats_snapshot(pool: &SqlitePool) -> Result<ImporterStats> {
    let mut conn = pool.acquire().await?;
    let sources = SourceRepo::count(&mut conn).await?;
    let runs = RunRepo::count(&mut conn, None).await?;
    let pending = ItemRepo::count_by_status(&mut conn, None, ItemStatus::Pending).await?;
    let imported = ItemRepo::count_by_status(&mut conn, None, ItemStatus::Imported).await?;
    let skipped = ItemRepo::count_by_status(&mut conn, None, ItemStatus::Skipped).await?;
    let failed = ItemRepo::count_by_status(&mut conn, None, ItemStatus::Failed).await?;
    Ok(ImporterStats {
        sources,
        runs,
        pending,
        imported,
        skipped,
        failed,
    })
}

// ----- atomic single-setting mutations (no read-modify-write races) -----

/// Set the parser mode of a source. Owner-only.
pub async fn set_source_parser_mode(
    pool: &SqlitePool,
    actor_id: i64,
    source_id: i64,
    mode: ParserMode,
) -> Result<()> {
    crate::services::admins::require_owner(pool, actor_id).await?;
    let mut conn = pool.acquire().await?;
    SourceRepo::require(&mut conn, source_id).await?;
    SourceRepo::set_parser_mode(&mut conn, source_id, mode.as_str()).await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "importer.source_mode",
        &source_id.to_string(),
        mode.as_str(),
        "",
    )
    .await;
    Ok(())
}

/// Set the schedule of a source. Owner-only. The value was validated by
/// `ScheduleValue::parse` before this is called.
pub async fn set_source_schedule(
    pool: &SqlitePool,
    actor_id: i64,
    source_id: i64,
    schedule: ScheduleValue,
) -> Result<()> {
    crate::services::admins::require_owner(pool, actor_id).await?;
    let kind = match schedule {
        ScheduleValue::Manual => "manual",
        ScheduleValue::Interval(_) => "interval",
        ScheduleValue::Daily(_) => "daily",
    };
    let mut conn = pool.acquire().await?;
    SourceRepo::require(&mut conn, source_id).await?;
    SourceRepo::set_schedule(&mut conn, source_id, kind, &schedule.raw_value()).await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "importer.source_schedule",
        &source_id.to_string(),
        "ok",
        "",
    )
    .await;
    Ok(())
}

/// Bulk-reset skipped items of a source back to `pending` so the next run
/// reprocesses them under the current parser mode/categories while preserving
/// all already-imported materials and album integrity. Owner-only.
pub async fn retry_skipped_items(pool: &SqlitePool, actor_id: i64, source_id: i64) -> Result<u64> {
    crate::services::admins::require_owner(pool, actor_id).await?;
    let mut conn = pool.acquire().await?;
    SourceRepo::require(&mut conn, source_id).await?;
    let count = ItemRepo::reset_skipped_by_source(&mut conn, source_id).await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "importer.retry_skipped",
        &source_id.to_string(),
        "ok",
        &format!("reset={count}"),
    )
    .await;
    Ok(count)
}

/// Reset a source's scan position (`last_message_id = 0`) so the next run
/// rescans history from the beginning while preserving `import_items` and
/// deduplication. Owner-only.
pub async fn reset_source_progress(pool: &SqlitePool, actor_id: i64, source_id: i64) -> Result<()> {
    crate::services::admins::require_owner(pool, actor_id).await?;
    let mut conn = pool.acquire().await?;
    SourceRepo::require(&mut conn, source_id).await?;
    SourceRepo::reset_progress(&mut conn, source_id).await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "importer.source_rescan",
        &source_id.to_string(),
        "ok",
        "last_message_id=0",
    )
    .await;
    Ok(())
}

/// Toggle `enabled` of a source atomically; returns the new value. Owner-only.
pub async fn toggle_source_enabled(
    pool: &SqlitePool,
    actor_id: i64,
    source_id: i64,
) -> Result<bool> {
    crate::services::admins::require_owner(pool, actor_id).await?;
    let mut conn = pool.acquire().await?;
    SourceRepo::require(&mut conn, source_id).await?;
    let enabled = SourceRepo::toggle_enabled(&mut conn, source_id).await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "importer.source_enabled",
        &source_id.to_string(),
        if enabled { "on" } else { "off" },
        "",
    )
    .await;
    Ok(enabled)
}

/// Toggle `allow_ai` of a source atomically; returns the new value. Owner-only
/// (AI consent is an external-provider decision).
pub async fn toggle_source_allow_ai(
    pool: &SqlitePool,
    actor_id: i64,
    source_id: i64,
) -> Result<bool> {
    crate::services::admins::require_owner(pool, actor_id).await?;
    let mut conn = pool.acquire().await?;
    SourceRepo::require(&mut conn, source_id).await?;
    let allow_ai = SourceRepo::toggle_allow_ai(&mut conn, source_id).await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "importer.source_allow_ai",
        &source_id.to_string(),
        if allow_ai { "on" } else { "off" },
        "",
    )
    .await;
    Ok(allow_ai)
}

/// Reset one item to pending so the next run reprocesses it (explicit admin
/// retry). Owner-only. Album integrity: an album is ONE logical post, so
/// retrying any member resets the WHOLE album (a lone member reprocessed on
/// its own could create a duplicate material from a subset of the album).
/// The retry is refused when any album member is imported and linked to a
/// live material — delete the material first if a re-import is intended.
/// Legacy rows without a stored album id that carry the "album_merged" note
/// are refused as well: without the group id the album cannot be
/// reassembled safely.
pub async fn retry_item(pool: &SqlitePool, actor_id: i64, item_id: i64) -> Result<()> {
    crate::services::admins::require_owner(pool, actor_id).await?;
    let mut conn = pool.acquire().await?;
    let item = ItemRepo::require(&mut conn, item_id).await?;
    let targets = match item.grouped_id {
        Some(grouped_id) => {
            ItemRepo::list_album_members(&mut conn, item.source_id, grouped_id).await?
        }
        None => {
            if item.error == "album_merged" {
                return Err(AppError::conflict(
                    "item was merged into an album; retry the album primary or delete the material and re-import",
                ));
            }
            vec![item.clone()]
        }
    };
    if targets
        .iter()
        .any(|t| t.status() == ItemStatus::Imported && t.material_id.is_some())
    {
        return Err(AppError::conflict(
            "item is imported and linked to a live material; delete the material first",
        ));
    }
    if targets.iter().all(|t| t.status() == ItemStatus::Pending) {
        return Err(AppError::conflict("item is already pending"));
    }
    // The whole album resets in ONE transaction (AGENTS.md §9): a partial
    // reset would leave the album half-retryable.
    let mut tx = conn.begin().await?;
    for target in &targets {
        ItemRepo::reset_to_pending(&mut tx, target.id).await?;
    }
    tx.commit().await?;
    drop(conn);
    crate::services::audit::log_lossy(
        pool,
        actor_id,
        "importer.item_retry",
        &item_id.to_string(),
        "ok",
        &format!("album_members_reset={}", targets.len()),
    )
    .await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cost_estimation_uses_configured_prices() {
        let settings = ImporterSettings {
            ai_enabled: true,
            ai_model: DEFAULT_AI_MODEL.to_string(),
            ai_daily_budget_cents: 100,
            ai_max_requests_per_day: 200,
            template_aliases_json: String::new(),
            storage_chat_id: None,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            price_input_cents_per_mtok: 10,
            price_output_cents_per_mtok: 30,
            default_locale: "en".to_string(),
            auto_publish: true,
        };
        // 1M input tokens = 10 cents; 1M output = 30 cents.
        assert_eq!(settings.estimate_cost_cents(1_000_000, 0), 10);
        assert_eq!(settings.estimate_cost_cents(0, 1_000_000), 30);
        assert_eq!(settings.estimate_cost_cents(500_000, 500_000), 5 + 15);
        assert_eq!(settings.estimate_cost_cents(0, 0), 0);
        // Small usages round down to whole cents (conservative estimate).
        assert_eq!(settings.estimate_cost_cents(1000, 1000), 0);
    }
}
