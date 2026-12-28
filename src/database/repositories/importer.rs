//! Importer repositories: SQL only. Business rules live in `services` and
//! `modules::importer`. Every function takes a connection so callers can
//! compose several calls inside one transaction.

use sqlx::SqliteConnection;

use crate::domain::importer::{
    AiUsage, ImportItem, ImportItemFile, ImportRun, ImportSource, ItemStatus, RunCounters,
    RunStatus, RunTrigger, SourceSettings,
};
use crate::domain::now_unix;
use crate::error::{AppError, Result};

pub struct SourceRepo;

/// Input for creating a source.
#[derive(Debug, Clone)]
pub struct NewSource<'a> {
    pub kind: &'a str,
    pub chat_id: i64,
    pub chat_title: &'a str,
    pub chat_username: Option<&'a str>,
    pub topic_id: Option<i64>,
    pub topic_title: &'a str,
}

impl SourceRepo {
    pub async fn create(conn: &mut SqliteConnection, new: NewSource<'_>) -> Result<ImportSource> {
        let now = now_unix();
        let id = sqlx::query_scalar::<_, i64>(
            "INSERT INTO import_sources \
             (kind, chat_id, chat_title, chat_username, topic_id, topic_title, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7) \
             ON CONFLICT (kind, chat_id, COALESCE(topic_id, -1)) DO NOTHING \
             RETURNING id",
        )
        .bind(new.kind)
        .bind(new.chat_id)
        .bind(new.chat_title)
        .bind(new.chat_username)
        .bind(new.topic_id)
        .bind(new.topic_title)
        .bind(now)
        .fetch_optional(&mut *conn)
        .await?;
        match id {
            Some(id) => Self::require(conn, id).await,
            None => Err(AppError::conflict("this source is already configured")),
        }
    }

    pub async fn get(conn: &mut SqliteConnection, id: i64) -> Result<Option<ImportSource>> {
        Ok(
            sqlx::query_as::<_, ImportSource>("SELECT * FROM import_sources WHERE id = ?1")
                .bind(id)
                .fetch_optional(&mut *conn)
                .await?,
        )
    }

    pub async fn require(conn: &mut SqliteConnection, id: i64) -> Result<ImportSource> {
        Self::get(conn, id)
            .await?
            .ok_or_else(|| AppError::not_found(format!("import source {id}")))
    }

    /// All sources, optionally only enabled ones (scheduler).
    pub async fn list(
        conn: &mut SqliteConnection,
        enabled_only: bool,
    ) -> Result<Vec<ImportSource>> {
        let rows = if enabled_only {
            sqlx::query_as::<_, ImportSource>(
                "SELECT * FROM import_sources WHERE enabled = 1 ORDER BY id",
            )
            .fetch_all(&mut *conn)
            .await?
        } else {
            sqlx::query_as::<_, ImportSource>("SELECT * FROM import_sources ORDER BY id")
                .fetch_all(&mut *conn)
                .await?
        };
        Ok(rows)
    }

    pub async fn count(conn: &mut SqliteConnection) -> Result<i64> {
        Ok(sqlx::query_scalar("SELECT COUNT(*) FROM import_sources")
            .fetch_one(&mut *conn)
            .await?)
    }

    pub async fn list_page(
        conn: &mut SqliteConnection,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<ImportSource>> {
        Ok(sqlx::query_as::<_, ImportSource>(
            "SELECT * FROM import_sources ORDER BY id LIMIT ?1 OFFSET ?2",
        )
        .bind(limit)
        .bind(offset)
        .fetch_all(&mut *conn)
        .await?)
    }

    /// Write the mutable settings of a source as one unit.
    pub async fn update_settings(
        conn: &mut SqliteConnection,
        id: i64,
        settings: &SourceSettings,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE import_sources SET parser_mode = ?2, schedule_kind = ?3, schedule_value = ?4, \
             enabled = ?5, allow_ai = ?6, fallback_category_id = ?7, updated_at = ?8 \
             WHERE id = ?1",
        )
        .bind(id)
        .bind(settings.parser_mode.as_str())
        .bind(match settings.schedule {
            crate::domain::importer::ScheduleValue::Manual => "manual",
            crate::domain::importer::ScheduleValue::Interval(_) => "interval",
            crate::domain::importer::ScheduleValue::Daily(_) => "daily",
        })
        .bind(settings.schedule.raw_value())
        .bind(settings.enabled)
        .bind(settings.allow_ai)
        .bind(settings.fallback_category_id)
        .bind(now_unix())
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// Advance the high-water mark and sync timestamp after processed messages.
    pub async fn set_progress(
        conn: &mut SqliteConnection,
        id: i64,
        last_message_id: i64,
        last_sync_at: i64,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE import_sources SET last_message_id = MAX(last_message_id, ?2), \
             last_sync_at = ?3, updated_at = ?3 WHERE id = ?1",
        )
        .bind(id)
        .bind(last_message_id)
        .bind(last_sync_at)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    pub async fn delete(conn: &mut SqliteConnection, id: i64) -> Result<()> {
        sqlx::query("DELETE FROM import_sources WHERE id = ?1")
            .bind(id)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }
}

pub struct ItemRepo;

/// Input for recording one processed attachment of an item.
#[derive(Debug, Clone)]
pub struct NewItemFile<'a> {
    pub file_name: Option<&'a str>,
    pub mime_type: Option<&'a str>,
    pub size_bytes: Option<i64>,
    pub sha256: &'a str,
    pub kind: &'a str,
    /// `ok` or `rejected:<reason>`.
    pub safety: &'a str,
}

impl ItemRepo {
    /// Insert a pending item unless (source, message) was already seen.
    /// Returns the row and whether it was just created.
    pub async fn get_or_create_pending(
        conn: &mut SqliteConnection,
        source_id: i64,
        source_message_id: i64,
        message_date: i64,
        content_sha256: &str,
    ) -> Result<(ImportItem, bool)> {
        let inserted = sqlx::query(
            "INSERT INTO import_items \
             (source_id, source_message_id, message_date, content_sha256, status, created_at) \
             VALUES (?1, ?2, ?3, ?4, 'pending', ?5) \
             ON CONFLICT (source_id, source_message_id) DO NOTHING",
        )
        .bind(source_id)
        .bind(source_message_id)
        .bind(message_date)
        .bind(content_sha256)
        .bind(now_unix())
        .execute(&mut *conn)
        .await?
        .rows_affected()
            > 0;
        let item = Self::require_by_message(conn, source_id, source_message_id).await?;
        Ok((item, inserted))
    }

    pub async fn get_by_message(
        conn: &mut SqliteConnection,
        source_id: i64,
        source_message_id: i64,
    ) -> Result<Option<ImportItem>> {
        Ok(sqlx::query_as::<_, ImportItem>(
            "SELECT * FROM import_items WHERE source_id = ?1 AND source_message_id = ?2",
        )
        .bind(source_id)
        .bind(source_message_id)
        .fetch_optional(&mut *conn)
        .await?)
    }

    pub async fn require_by_message(
        conn: &mut SqliteConnection,
        source_id: i64,
        source_message_id: i64,
    ) -> Result<ImportItem> {
        Self::get_by_message(conn, source_id, source_message_id)
            .await?
            .ok_or_else(|| {
                AppError::not_found(format!("import item {source_id}/{source_message_id}"))
            })
    }

    pub async fn get(conn: &mut SqliteConnection, id: i64) -> Result<Option<ImportItem>> {
        Ok(
            sqlx::query_as::<_, ImportItem>("SELECT * FROM import_items WHERE id = ?1")
                .bind(id)
                .fetch_optional(&mut *conn)
                .await?,
        )
    }

    pub async fn require(conn: &mut SqliteConnection, id: i64) -> Result<ImportItem> {
        Self::get(conn, id)
            .await?
            .ok_or_else(|| AppError::not_found(format!("import item {id}")))
    }

    pub async fn set_imported(
        conn: &mut SqliteConnection,
        item_id: i64,
        material_id: i64,
        content_sha256: &str,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE import_items SET status = 'imported', material_id = ?2, content_sha256 = ?3, \
             error = '', attempts = attempts + 1, processed_at = ?4 WHERE id = ?1",
        )
        .bind(item_id)
        .bind(material_id)
        .bind(content_sha256)
        .bind(now_unix())
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    pub async fn set_skipped(
        conn: &mut SqliteConnection,
        item_id: i64,
        reason: &str,
        content_sha256: &str,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE import_items SET status = 'skipped', error = ?2, content_sha256 = ?3, \
             attempts = attempts + 1, processed_at = ?4 WHERE id = ?1",
        )
        .bind(item_id)
        .bind(reason)
        .bind(content_sha256)
        .bind(now_unix())
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    pub async fn set_failed(
        conn: &mut SqliteConnection,
        item_id: i64,
        error: &str,
        content_sha256: &str,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE import_items SET status = 'failed', error = ?2, content_sha256 = ?3, \
             attempts = attempts + 1, processed_at = ?4 WHERE id = ?1",
        )
        .bind(item_id)
        .bind(error)
        .bind(content_sha256)
        .bind(now_unix())
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// Reset a failed/skipped item to pending for an explicit admin retry.
    pub async fn reset_to_pending(conn: &mut SqliteConnection, item_id: i64) -> Result<()> {
        sqlx::query(
            "UPDATE import_items SET status = 'pending', error = '', processed_at = NULL \
             WHERE id = ?1",
        )
        .bind(item_id)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// Oldest message id that still needs processing (pending or failed with
    /// attempts left). The fetch window starts here so restarts resume
    /// without losing progress.
    pub async fn min_unprocessed_message_id(
        conn: &mut SqliteConnection,
        source_id: i64,
        max_attempts: i64,
    ) -> Result<Option<i64>> {
        Ok(sqlx::query_scalar(
            "SELECT MIN(source_message_id) FROM import_items \
             WHERE source_id = ?1 AND (status = 'pending' OR (status = 'failed' AND attempts < ?2))",
        )
        .bind(source_id)
        .bind(max_attempts)
        .fetch_one(&mut *conn)
        .await?)
    }

    pub async fn list_by_source(
        conn: &mut SqliteConnection,
        source_id: i64,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<ImportItem>> {
        Ok(sqlx::query_as::<_, ImportItem>(
            "SELECT * FROM import_items WHERE source_id = ?1 ORDER BY source_message_id DESC \
             LIMIT ?2 OFFSET ?3",
        )
        .bind(source_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(&mut *conn)
        .await?)
    }

    pub async fn count_by_source(conn: &mut SqliteConnection, source_id: i64) -> Result<i64> {
        Ok(
            sqlx::query_scalar("SELECT COUNT(*) FROM import_items WHERE source_id = ?1")
                .bind(source_id)
                .fetch_one(&mut *conn)
                .await?,
        )
    }

    pub async fn list_by_status(
        conn: &mut SqliteConnection,
        source_id: Option<i64>,
        status: ItemStatus,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<ImportItem>> {
        let rows = match source_id {
            Some(source_id) => {
                sqlx::query_as::<_, ImportItem>(
                    "SELECT * FROM import_items WHERE source_id = ?1 AND status = ?2 \
                     ORDER BY id DESC LIMIT ?3 OFFSET ?4",
                )
                .bind(source_id)
                .bind(status.as_str())
                .bind(limit)
                .bind(offset)
                .fetch_all(&mut *conn)
                .await?
            }
            None => {
                sqlx::query_as::<_, ImportItem>(
                    "SELECT * FROM import_items WHERE status = ?1 \
                     ORDER BY id DESC LIMIT ?2 OFFSET ?3",
                )
                .bind(status.as_str())
                .bind(limit)
                .bind(offset)
                .fetch_all(&mut *conn)
                .await?
            }
        };
        Ok(rows)
    }

    pub async fn count_by_status(
        conn: &mut SqliteConnection,
        source_id: Option<i64>,
        status: ItemStatus,
    ) -> Result<i64> {
        Ok(match source_id {
            Some(source_id) => {
                sqlx::query_scalar(
                    "SELECT COUNT(*) FROM import_items WHERE source_id = ?1 AND status = ?2",
                )
                .bind(source_id)
                .bind(status.as_str())
                .fetch_one(&mut *conn)
                .await?
            }
            None => {
                sqlx::query_scalar("SELECT COUNT(*) FROM import_items WHERE status = ?1")
                    .bind(status.as_str())
                    .fetch_one(&mut *conn)
                    .await?
            }
        })
    }

    /// Status counters of one source for the admin stats view.
    pub async fn status_counts(
        conn: &mut SqliteConnection,
        source_id: i64,
    ) -> Result<Vec<(String, i64)>> {
        Ok(sqlx::query_as(
            "SELECT status, COUNT(*) FROM import_items WHERE source_id = ?1 GROUP BY status",
        )
        .bind(source_id)
        .fetch_all(&mut *conn)
        .await?)
    }

    pub async fn add_file(
        conn: &mut SqliteConnection,
        item_id: i64,
        file: NewItemFile<'_>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO import_item_files \
             (item_id, file_name, mime_type, size_bytes, sha256, kind, safety, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .bind(item_id)
        .bind(file.file_name)
        .bind(file.mime_type)
        .bind(file.size_bytes)
        .bind(file.sha256)
        .bind(file.kind)
        .bind(file.safety)
        .bind(now_unix())
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    pub async fn list_files(
        conn: &mut SqliteConnection,
        item_id: i64,
    ) -> Result<Vec<ImportItemFile>> {
        Ok(sqlx::query_as::<_, ImportItemFile>(
            "SELECT * FROM import_item_files WHERE item_id = ?1 ORDER BY id",
        )
        .bind(item_id)
        .fetch_all(&mut *conn)
        .await?)
    }

    /// Remove previous file records before reprocessing an edited message.
    pub async fn clear_files(conn: &mut SqliteConnection, item_id: i64) -> Result<()> {
        sqlx::query("DELETE FROM import_item_files WHERE item_id = ?1")
            .bind(item_id)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// Record that the source message changed after it was imported. The
    /// item keeps its `imported` status and material link; only the hash and
    /// a note are updated, so a re-import never touches the (possibly
    /// hand-edited) catalog material.
    pub async fn note_source_edit(
        conn: &mut SqliteConnection,
        item_id: i64,
        new_sha256: &str,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE import_items SET content_sha256 = ?2, error = 'source_edited' \
             WHERE id = ?1 AND status = 'imported'",
        )
        .bind(item_id)
        .bind(new_sha256)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// Items whose processing left a note or error (admin review queue),
    /// newest first.
    pub async fn list_with_notes(
        conn: &mut SqliteConnection,
        source_id: Option<i64>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<ImportItem>> {
        let rows = match source_id {
            Some(source_id) => {
                sqlx::query_as::<_, ImportItem>(
                    "SELECT * FROM import_items WHERE source_id = ?1 AND error != '' \
                     ORDER BY id DESC LIMIT ?2 OFFSET ?3",
                )
                .bind(source_id)
                .bind(limit)
                .bind(offset)
                .fetch_all(&mut *conn)
                .await?
            }
            None => {
                sqlx::query_as::<_, ImportItem>(
                    "SELECT * FROM import_items WHERE error != '' \
                     ORDER BY id DESC LIMIT ?1 OFFSET ?2",
                )
                .bind(limit)
                .bind(offset)
                .fetch_all(&mut *conn)
                .await?
            }
        };
        Ok(rows)
    }

    /// Count of items with a non-empty note/error.
    pub async fn count_with_notes(
        conn: &mut SqliteConnection,
        source_id: Option<i64>,
    ) -> Result<i64> {
        Ok(match source_id {
            Some(source_id) => {
                sqlx::query_scalar(
                    "SELECT COUNT(*) FROM import_items WHERE source_id = ?1 AND error != ''",
                )
                .bind(source_id)
                .fetch_one(&mut *conn)
                .await?
            }
            None => {
                sqlx::query_scalar("SELECT COUNT(*) FROM import_items WHERE error != ''")
                    .fetch_one(&mut *conn)
                    .await?
            }
        })
    }
}

pub struct RunRepo;

impl RunRepo {
    pub async fn start(
        conn: &mut SqliteConnection,
        source_id: i64,
        trigger: RunTrigger,
    ) -> Result<ImportRun> {
        let now = now_unix();
        let id = sqlx::query_scalar::<_, i64>(
            "INSERT INTO import_runs (source_id, trigger_kind, status, started_at) \
             VALUES (?1, ?2, 'running', ?3) RETURNING id",
        )
        .bind(source_id)
        .bind(trigger.as_str())
        .bind(now)
        .fetch_one(&mut *conn)
        .await?;
        Self::require(conn, id).await
    }

    pub async fn get(conn: &mut SqliteConnection, id: i64) -> Result<Option<ImportRun>> {
        Ok(
            sqlx::query_as::<_, ImportRun>("SELECT * FROM import_runs WHERE id = ?1")
                .bind(id)
                .fetch_optional(&mut *conn)
                .await?,
        )
    }

    pub async fn require(conn: &mut SqliteConnection, id: i64) -> Result<ImportRun> {
        Self::get(conn, id)
            .await?
            .ok_or_else(|| AppError::not_found(format!("import run {id}")))
    }

    pub async fn finish(
        conn: &mut SqliteConnection,
        run_id: i64,
        status: RunStatus,
        counters: RunCounters,
        error: &str,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE import_runs SET status = ?2, finished_at = ?3, fetched = ?4, imported = ?5, \
             skipped = ?6, failed = ?7, error = ?8 WHERE id = ?1",
        )
        .bind(run_id)
        .bind(status.as_str())
        .bind(now_unix())
        .bind(counters.fetched)
        .bind(counters.imported)
        .bind(counters.skipped)
        .bind(counters.failed)
        .bind(error)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// Crash recovery: runs still marked running when the module starts again
    /// belonged to a previous process and are marked as interrupted.
    pub async fn fail_stale_running(conn: &mut SqliteConnection) -> Result<u64> {
        Ok(sqlx::query(
            "UPDATE import_runs SET status = 'failed', finished_at = ?1, \
             error = 'interrupted: process restarted' WHERE status = 'running'",
        )
        .bind(now_unix())
        .execute(&mut *conn)
        .await?
        .rows_affected())
    }

    pub async fn list_recent(
        conn: &mut SqliteConnection,
        source_id: Option<i64>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<ImportRun>> {
        let rows = match source_id {
            Some(source_id) => {
                sqlx::query_as::<_, ImportRun>(
                    "SELECT * FROM import_runs WHERE source_id = ?1 ORDER BY id DESC \
                     LIMIT ?2 OFFSET ?3",
                )
                .bind(source_id)
                .bind(limit)
                .bind(offset)
                .fetch_all(&mut *conn)
                .await?
            }
            None => {
                sqlx::query_as::<_, ImportRun>(
                    "SELECT * FROM import_runs ORDER BY id DESC LIMIT ?1 OFFSET ?2",
                )
                .bind(limit)
                .bind(offset)
                .fetch_all(&mut *conn)
                .await?
            }
        };
        Ok(rows)
    }

    pub async fn count(conn: &mut SqliteConnection, source_id: Option<i64>) -> Result<i64> {
        Ok(match source_id {
            Some(source_id) => {
                sqlx::query_scalar("SELECT COUNT(*) FROM import_runs WHERE source_id = ?1")
                    .bind(source_id)
                    .fetch_one(&mut *conn)
                    .await?
            }
            None => {
                sqlx::query_scalar("SELECT COUNT(*) FROM import_runs")
                    .fetch_one(&mut *conn)
                    .await?
            }
        })
    }

    /// Finish timestamp of the most recent finished run of a source
    /// (scheduler basis for interval schedules).
    pub async fn last_finished_at(
        conn: &mut SqliteConnection,
        source_id: i64,
    ) -> Result<Option<i64>> {
        Ok(sqlx::query_scalar(
            "SELECT MAX(finished_at) FROM import_runs \
             WHERE source_id = ?1 AND status != 'running'",
        )
        .bind(source_id)
        .fetch_one(&mut *conn)
        .await?)
    }

    /// Whether a run of this source is currently marked running (overlap
    /// guard at the database level, in addition to the in-process registry).
    pub async fn has_running(conn: &mut SqliteConnection, source_id: i64) -> Result<bool> {
        Ok(sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM import_runs WHERE source_id = ?1 AND status = 'running'",
        )
        .bind(source_id)
        .fetch_one(&mut *conn)
        .await?
            > 0)
    }
}

pub struct UsageRepo;

impl UsageRepo {
    pub async fn get_day(conn: &mut SqliteConnection, day: &str) -> Result<Option<AiUsage>> {
        Ok(
            sqlx::query_as::<_, AiUsage>("SELECT * FROM import_ai_usage WHERE day = ?1")
                .bind(day)
                .fetch_optional(&mut *conn)
                .await?,
        )
    }

    /// Increment the daily counters (upsert).
    pub async fn add(
        conn: &mut SqliteConnection,
        day: &str,
        requests: i64,
        prompt_tokens: i64,
        completion_tokens: i64,
        cost_cents: i64,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO import_ai_usage (day, requests, prompt_tokens, completion_tokens, cost_cents) \
             VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT (day) DO UPDATE SET \
                 requests = requests + excluded.requests, \
                 prompt_tokens = prompt_tokens + excluded.prompt_tokens, \
                 completion_tokens = completion_tokens + excluded.completion_tokens, \
                 cost_cents = cost_cents + excluded.cost_cents",
        )
        .bind(day)
        .bind(requests)
        .bind(prompt_tokens)
        .bind(completion_tokens)
        .bind(cost_cents)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }
}
