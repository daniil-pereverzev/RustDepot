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

    /// Reset the scan position to 0 so the next run rescans history from
    /// the beginning while preserving all `import_items` rows (deduplication
    /// and manual edits remain intact).
    pub async fn reset_progress(conn: &mut SqliteConnection, id: i64) -> Result<()> {
        sqlx::query("UPDATE import_sources SET last_message_id = 0, updated_at = ?2 WHERE id = ?1")
            .bind(id)
            .bind(now_unix())
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// Atomic single-column updates: concurrent admin actions on different
    /// settings can never overwrite each other (no read-modify-write).
    pub async fn set_parser_mode(conn: &mut SqliteConnection, id: i64, mode: &str) -> Result<()> {
        sqlx::query("UPDATE import_sources SET parser_mode = ?2, updated_at = ?3 WHERE id = ?1")
            .bind(id)
            .bind(mode)
            .bind(now_unix())
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    pub async fn set_schedule(
        conn: &mut SqliteConnection,
        id: i64,
        kind: &str,
        value: &str,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE import_sources SET schedule_kind = ?2, schedule_value = ?3, updated_at = ?4 \
             WHERE id = ?1",
        )
        .bind(id)
        .bind(kind)
        .bind(value)
        .bind(now_unix())
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// Toggle `enabled` in SQL and return the new value.
    pub async fn toggle_enabled(conn: &mut SqliteConnection, id: i64) -> Result<bool> {
        Ok(sqlx::query_scalar::<_, bool>(
            "UPDATE import_sources SET enabled = NOT enabled, updated_at = ?2 WHERE id = ?1 \
             RETURNING enabled",
        )
        .bind(id)
        .bind(now_unix())
        .fetch_one(&mut *conn)
        .await?)
    }

    /// Toggle `allow_ai` in SQL and return the new value.
    pub async fn toggle_allow_ai(conn: &mut SqliteConnection, id: i64) -> Result<bool> {
        Ok(sqlx::query_scalar::<_, bool>(
            "UPDATE import_sources SET allow_ai = NOT allow_ai, updated_at = ?2 WHERE id = ?1 \
             RETURNING allow_ai",
        )
        .bind(id)
        .bind(now_unix())
        .fetch_one(&mut *conn)
        .await?)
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
    /// Source message the attachment belonged to (album members included).
    pub source_message_id: i64,
    /// Attachment position within that message.
    pub attachment_index: i64,
    pub file_name: Option<&'a str>,
    pub mime_type: Option<&'a str>,
    pub size_bytes: Option<i64>,
    pub sha256: &'a str,
    pub kind: &'a str,
    /// `ok` or `rejected:<reason>`.
    pub safety: &'a str,
    /// Bot-scoped references after a successful re-upload; stored eagerly so
    /// a retry after a crash reuses them instead of uploading duplicates.
    pub file_id: Option<&'a str>,
    pub file_unique_id: Option<&'a str>,
}

impl ItemRepo {
    /// Insert a pending item unless (source, message) was already seen.
    /// Returns the row and whether it was just created. `grouped_id` is the
    /// source album id (None for single messages); rows written before
    /// migration 0006 get it backfilled on first sight so album integrity
    /// holds for legacy data too.
    pub async fn get_or_create_pending(
        conn: &mut SqliteConnection,
        source_id: i64,
        source_message_id: i64,
        message_date: i64,
        content_sha256: &str,
        grouped_id: Option<i64>,
    ) -> Result<(ImportItem, bool)> {
        let inserted = sqlx::query(
            "INSERT INTO import_items \
             (source_id, source_message_id, message_date, content_sha256, status, created_at, grouped_id) \
             VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?6) \
             ON CONFLICT (source_id, source_message_id) DO NOTHING",
        )
        .bind(source_id)
        .bind(source_message_id)
        .bind(message_date)
        .bind(content_sha256)
        .bind(now_unix())
        .bind(grouped_id)
        .execute(&mut *conn)
        .await?
        .rows_affected()
            > 0;
        let mut item = Self::require_by_message(conn, source_id, source_message_id).await?;
        if item.grouped_id.is_none() && grouped_id.is_some() {
            sqlx::query(
                "UPDATE import_items SET grouped_id = ?2 WHERE id = ?1 AND grouped_id IS NULL",
            )
            .bind(item.id)
            .bind(grouped_id)
            .execute(&mut *conn)
            .await?;
            item.grouped_id = grouped_id;
        }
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

    /// Record a non-content deferral reason on a pending row without altering
    /// its `pending` status or attempt counter, so the admin can inspect
    /// deferred items and the next run retries them automatically.
    pub async fn set_deferred(
        conn: &mut SqliteConnection,
        item_id: i64,
        reason: &str,
    ) -> Result<()> {
        sqlx::query("UPDATE import_items SET error = ?2 WHERE id = ?1 AND status = 'pending'")
            .bind(item_id)
            .bind(reason)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// Reset a failed/skipped item to pending for an explicit admin retry.
    /// Attempts are cleared so the retry gets the full attempt budget.
    pub async fn reset_to_pending(conn: &mut SqliteConnection, item_id: i64) -> Result<()> {
        sqlx::query(
            "UPDATE import_items SET status = 'pending', error = '', attempts = 0, \
             processed_at = NULL WHERE id = ?1",
        )
        .bind(item_id)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// Bulk-reset skipped items of a source back to `pending` so a new parser
    /// mode (e.g. switching Template -> AI) or updated categories can reprocess
    /// them. Albums containing any imported or material-linked member are
    /// excluded intact so live materials are never duplicated or touched.
    pub async fn reset_skipped_by_source(
        conn: &mut SqliteConnection,
        source_id: i64,
    ) -> Result<u64> {
        let affected = sqlx::query(
            "UPDATE import_items \
             SET status = 'pending', error = '', attempts = 0, processed_at = NULL \
             WHERE source_id = ?1 \
               AND status = 'skipped' \
               AND material_id IS NULL \
               AND (grouped_id IS NULL OR grouped_id NOT IN ( \
                   SELECT grouped_id FROM import_items \
                   WHERE source_id = ?1 \
                     AND grouped_id IS NOT NULL \
                     AND (status = 'imported' OR material_id IS NOT NULL) \
               ))",
        )
        .bind(source_id)
        .execute(&mut *conn)
        .await?
        .rows_affected();
        Ok(affected)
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

    /// All items of one source album (same grouped_id), oldest message first.
    /// Album members are one logical post: retries and guards operate on the
    /// whole set, never on a single member.
    pub async fn list_album_members(
        conn: &mut SqliteConnection,
        source_id: i64,
        grouped_id: i64,
    ) -> Result<Vec<ImportItem>> {
        Ok(sqlx::query_as::<_, ImportItem>(
            "SELECT * FROM import_items WHERE source_id = ?1 AND grouped_id = ?2 \
             ORDER BY source_message_id",
        )
        .bind(source_id)
        .bind(grouped_id)
        .fetch_all(&mut *conn)
        .await?)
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

    /// Insert or update the processing record of one attachment, keyed by
    /// (item, source message, attachment index). Written eagerly (outside the
    /// group transaction) so a crash between upload and group commit leaves
    /// the uploaded `file_id` available for reuse on retry.
    pub async fn upsert_file(
        conn: &mut SqliteConnection,
        item_id: i64,
        file: NewItemFile<'_>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO import_item_files \
             (item_id, source_message_id, attachment_index, file_name, mime_type, size_bytes, \
              sha256, kind, safety, file_id, file_unique_id, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12) \
             ON CONFLICT (item_id, source_message_id, attachment_index) DO UPDATE SET \
                 file_name = excluded.file_name, \
                 mime_type = excluded.mime_type, \
                 size_bytes = excluded.size_bytes, \
                 sha256 = excluded.sha256, \
                 kind = excluded.kind, \
                 safety = excluded.safety, \
                 file_id = excluded.file_id, \
                 file_unique_id = excluded.file_unique_id",
        )
        .bind(item_id)
        .bind(file.source_message_id)
        .bind(file.attachment_index)
        .bind(file.file_name)
        .bind(file.mime_type)
        .bind(file.size_bytes)
        .bind(file.sha256)
        .bind(file.kind)
        .bind(file.safety)
        .bind(file.file_id)
        .bind(file.file_unique_id)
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

    /// Reset an imported item whose source message changed so the group is
    /// reprocessed into a NEW draft material (a new version): the row goes
    /// back to `pending`, the link to the previous material is cleared (the
    /// previous material itself is never touched and stays in the catalog),
    /// and the attempt budget is refreshed. The `source_edited` note stays
    /// visible until the reprocessing overwrites it.
    pub async fn reset_for_reimport(conn: &mut SqliteConnection, item_id: i64) -> Result<()> {
        sqlx::query(
            "UPDATE import_items SET status = 'pending', material_id = NULL, \
             error = 'source_edited', attempts = 0, processed_at = NULL WHERE id = ?1",
        )
        .bind(item_id)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// Mark an item as a cross-source duplicate: no new material was created;
    /// the row links to the EXISTING material with identical content so the
    /// admin can open it from the items screen.
    pub async fn set_duplicate(
        conn: &mut SqliteConnection,
        item_id: i64,
        content_sha256: &str,
        existing_material_id: i64,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE import_items SET status = 'skipped', error = 'duplicate_content', \
             material_id = ?3, content_sha256 = ?2, attempts = attempts + 1, processed_at = ?4 \
             WHERE id = ?1",
        )
        .bind(item_id)
        .bind(content_sha256)
        .bind(existing_material_id)
        .bind(now_unix())
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// Items whose processing left a note/error or that are still pending
    /// (deferred queue), newest first.
    pub async fn list_with_notes(
        conn: &mut SqliteConnection,
        source_id: Option<i64>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<ImportItem>> {
        let rows = match source_id {
            Some(source_id) => {
                sqlx::query_as::<_, ImportItem>(
                    "SELECT * FROM import_items \
                     WHERE source_id = ?1 AND (error != '' OR status = 'pending') \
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
                    "SELECT * FROM import_items \
                     WHERE error != '' OR status = 'pending' \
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

    /// Count of items with a non-empty note/error or still pending (deferred).
    pub async fn count_with_notes(
        conn: &mut SqliteConnection,
        source_id: Option<i64>,
    ) -> Result<i64> {
        Ok(match source_id {
            Some(source_id) => {
                sqlx::query_scalar(
                    "SELECT COUNT(*) FROM import_items \
                     WHERE source_id = ?1 AND (error != '' OR status = 'pending')",
                )
                .bind(source_id)
                .fetch_one(&mut *conn)
                .await?
            }
            None => {
                sqlx::query_scalar(
                    "SELECT COUNT(*) FROM import_items WHERE error != '' OR status = 'pending'",
                )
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

    /// Crash/panic cleanup: runs still marked running for one source whose
    /// in-process task has ended are marked failed. Safe because the run
    /// registry guarantees no other run of the same source exists then.
    pub async fn fail_running_for_source(
        conn: &mut SqliteConnection,
        source_id: i64,
        error: &str,
    ) -> Result<u64> {
        Ok(sqlx::query(
            "UPDATE import_runs SET status = 'failed', finished_at = ?1, error = ?2 \
             WHERE source_id = ?3 AND status = 'running'",
        )
        .bind(now_unix())
        .bind(error)
        .bind(source_id)
        .execute(&mut *conn)
        .await?
        .rows_affected())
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

    /// Atomically reserve one AI request slot for the UTC day. The request
    /// counter is incremented only when both daily caps still allow another
    /// request, so concurrent runs cannot pass the gate simultaneously and
    /// overshoot the budget. Returns the number of rows written:
    /// 1 = reserved, 0 = a cap is reached (caller reads the row back for the
    /// exact reason). The cost gate derives the estimated cost from the
    /// accumulated token TOTALS (one division on the totals) so many small
    /// requests cannot round their cost down to zero; REAL arithmetic avoids
    /// integer overflow on admin-provided prices.
    pub async fn reserve_request(
        conn: &mut SqliteConnection,
        day: &str,
        max_requests: i64,
        price_input_cents_per_mtok: i64,
        price_output_cents_per_mtok: i64,
        daily_budget_cents: i64,
    ) -> Result<u64> {
        Ok(sqlx::query(
            "INSERT INTO import_ai_usage (day, requests, prompt_tokens, completion_tokens, cost_cents) \
             VALUES (?1, 1, 0, 0, 0) \
             ON CONFLICT (day) DO UPDATE SET requests = requests + 1 \
             WHERE requests < ?2 \
               AND (prompt_tokens * 1.0 * ?3 + completion_tokens * 1.0 * ?4) / 1000000.0 < ?5",
        )
        .bind(day)
        .bind(max_requests)
        .bind(price_input_cents_per_mtok)
        .bind(price_output_cents_per_mtok)
        .bind(daily_budget_cents)
        .execute(&mut *conn)
        .await?
        .rows_affected())
    }

    /// Record the token usage of an already-reserved request and recompute
    /// the day's estimated cost from the accumulated totals (accurate to
    /// under one cent per day, unlike per-request rounding).
    pub async fn record_tokens(
        conn: &mut SqliteConnection,
        day: &str,
        prompt_tokens: i64,
        completion_tokens: i64,
        price_input_cents_per_mtok: i64,
        price_output_cents_per_mtok: i64,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO import_ai_usage (day, requests, prompt_tokens, completion_tokens, cost_cents) \
             VALUES (?1, 0, ?2, ?3, 0) \
             ON CONFLICT (day) DO UPDATE SET \
                 prompt_tokens = prompt_tokens + excluded.prompt_tokens, \
                 completion_tokens = completion_tokens + excluded.completion_tokens, \
                 cost_cents = CAST(((prompt_tokens + excluded.prompt_tokens) * 1.0 * ?4 \
                     + (completion_tokens + excluded.completion_tokens) * 1.0 * ?5) / 1000000.0 AS INTEGER)",
        )
        .bind(day)
        .bind(prompt_tokens)
        .bind(completion_tokens)
        .bind(price_input_cents_per_mtok)
        .bind(price_output_cents_per_mtok)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }
}
