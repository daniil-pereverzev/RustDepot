//! Group-level persistence of the import pipeline: item registration,
//! terminal group writes, eager attachment file records and the group
//! commit. The `impl Pipeline` block here is part of the pipeline (split
//! by responsibility, AGENTS.md file-size rule).

use std::collections::HashMap;
use std::sync::Arc;

use sqlx::{Acquire, SqliteConnection};
use tokio_util::sync::CancellationToken;

use super::{GroupOutcome, Pipeline};
use crate::database::repositories::importer::{ItemRepo, NewItemFile, SourceRepo};
use crate::domain::importer::ImportSource as SourceRow;
use crate::domain::now_unix;
use crate::error::Result;
use crate::modules::importer::attachments::AttachmentLimits;
use crate::modules::importer::sources::{ImportSource as SourceClient, SourceMessage};
use crate::services::importer::ImporterSettings;

pub(crate) struct FileRecord {
    pub(crate) source_message_id: i64,
    pub(crate) attachment_index: i64,
    pub(crate) file_name: Option<String>,
    pub(crate) mime_type: Option<String>,
    pub(crate) size_bytes: Option<i64>,
    pub(crate) sha256: String,
    pub(crate) kind: String,
    pub(crate) safety: String,
    pub(crate) file_id: Option<String>,
    pub(crate) file_unique_id: Option<String>,
}

impl FileRecord {
    pub(crate) fn as_new(&self) -> NewItemFile<'_> {
        NewItemFile {
            source_message_id: self.source_message_id,
            attachment_index: self.attachment_index,
            file_name: self.file_name.as_deref(),
            mime_type: self.mime_type.as_deref(),
            size_bytes: self.size_bytes,
            sha256: &self.sha256,
            kind: &self.kind,
            safety: &self.safety,
            file_id: self.file_id.as_deref(),
            file_unique_id: self.file_unique_id.as_deref(),
        }
    }
}

/// Item row ids of one group: (source message id, item id) per member.
pub(crate) struct GroupRows {
    pub(crate) members: Vec<(i64, i64)>,
    pub(crate) primary_message_id: i64,
    pub(crate) primary_item_id: i64,
}

impl GroupRows {
    pub(crate) fn item_id_of(&self, message_id: i64) -> i64 {
        self.members
            .iter()
            .find(|(mid, _)| *mid == message_id)
            .map(|(_, iid)| *iid)
            .unwrap_or(self.primary_item_id)
    }
}

/// Everything one group processing needs, bundled to keep signatures small.
pub(crate) struct GroupCtx<'a> {
    pub(crate) source: &'a SourceRow,
    pub(crate) settings: &'a ImporterSettings,
    pub(crate) client: &'a Arc<dyn SourceClient>,
    pub(crate) limits: &'a AttachmentLimits,
    pub(crate) storage_chat: i64,
    pub(crate) cancel: &'a CancellationToken,
}

/// The pipeline. Constructed by the module at start; tests construct it
/// directly with mock sources, uploaders and AI providers.
impl Pipeline {
    pub(crate) async fn load_file_records(
        &self,
        item_id: i64,
    ) -> HashMap<(i64, i64), crate::domain::importer::ImportItemFile> {
        let mut map = HashMap::new();
        if let Ok(mut conn) = self.pool.acquire().await
            && let Ok(files) = ItemRepo::list_files(&mut conn, item_id).await
        {
            for file in files {
                map.insert((file.source_message_id, file.attachment_index), file);
            }
        }
        map
    }

    /// Persist one attachment record in its own transaction (eager write so
    /// a crash before the group commit leaves the upload reference behind).
    pub(crate) async fn persist_file_record(&self, item_id: i64, record: &FileRecord) -> bool {
        let Ok(mut conn) = self.pool.acquire().await else {
            return false;
        };
        ItemRepo::upsert_file(&mut conn, item_id, record.as_new())
            .await
            .is_ok()
    }

    /// Insert pending rows for every group member (idempotent). Returns the
    /// message→item id mapping.
    pub(crate) async fn register_group(
        &self,
        source_id: i64,
        group: &[SourceMessage],
        content_hash: &str,
    ) -> Option<GroupRows> {
        let primary_pos = group
            .iter()
            .position(|m| !m.text.trim().is_empty())
            .unwrap_or(0);
        let primary_message_id = group[primary_pos].id;
        let mut conn = self.pool.acquire().await.ok()?;
        let mut tx = conn.begin().await.ok()?;
        let mut members = Vec::with_capacity(group.len());
        for message in group {
            let (item, _) = ItemRepo::get_or_create_pending(
                &mut tx,
                source_id,
                message.id,
                message.date,
                content_hash,
                message.grouped_id,
            )
            .await
            .ok()?;
            members.push((message.id, item.id));
        }
        tx.commit().await.ok()?;
        let primary_item_id = members
            .iter()
            .find(|(mid, _)| *mid == primary_message_id)
            .map(|(_, iid)| *iid)?;
        Some(GroupRows {
            members,
            primary_message_id,
            primary_item_id,
        })
    }

    /// Whether the fetched group covers every known member of its album.
    /// Guards the edit-reimport path: a PARTIAL album re-fetch (e.g. a
    /// raw-scan boundary at end of history) produces a different group hash
    /// and must never be mistaken for a source edit — reprocessing a subset
    /// would create a duplicate material. Returns false on any DB error
    /// (conservative: no reimport).
    pub(crate) async fn album_group_complete(
        &self,
        source_id: i64,
        grouped_id: i64,
        group: &[SourceMessage],
    ) -> bool {
        let Ok(mut conn) = self.pool.acquire().await else {
            return false;
        };
        let Ok(members) = ItemRepo::list_album_members(&mut conn, source_id, grouped_id).await
        else {
            return false;
        };
        members
            .iter()
            .all(|m| group.iter().any(|g| g.id == m.source_message_id))
    }

    /// Reset every existing row of a group whose source content changed after
    /// import, so the group is reprocessed into a NEW draft version (the
    /// previous material is never touched). One transaction: a partial reset
    /// would leave the album half-reset. Returns false on any database error.
    pub(crate) async fn reset_group_for_reimport(
        &self,
        source_id: i64,
        group: &[SourceMessage],
    ) -> bool {
        let Ok(mut conn) = self.pool.acquire().await else {
            return false;
        };
        let Ok(mut tx) = conn.begin().await else {
            return false;
        };
        for message in group {
            let item = match ItemRepo::get_by_message(&mut tx, source_id, message.id).await {
                Ok(item) => item,
                Err(_) => {
                    let _ = tx.rollback().await;
                    return false;
                }
            };
            if let Some(item) = item {
                // Drop the previous version's file records: the reimport must
                // build the new version from the CURRENT source state, never
                // reuse stale upload references (a retry of the new version
                // still reuses the records it writes itself).
                if let Err(err) = ItemRepo::clear_files(&mut tx, item.id).await {
                    tracing::warn!(%err, item_id = item.id, "failed to clear old file records");
                    let _ = tx.rollback().await;
                    return false;
                }
                if let Err(err) = ItemRepo::reset_for_reimport(&mut tx, item.id).await {
                    tracing::warn!(%err, item_id = item.id, "failed to reset item for reimport");
                    let _ = tx.rollback().await;
                    return false;
                }
            }
        }
        tx.commit().await.is_ok()
    }

    /// Record a non-content deferral reason on every pending member so the
    /// admin can see why the group is waiting (rows stay `pending` and
    /// retry automatically on the next run).
    pub(crate) async fn defer_group(
        &self,
        group: &[SourceMessage],
        rows: &GroupRows,
        reason: &str,
    ) {
        let Ok(mut conn) = self.pool.acquire().await else {
            return;
        };
        let note = format!("deferred:{reason}");
        for message in group {
            if let Err(err) =
                ItemRepo::set_deferred(&mut conn, rows.item_id_of(message.id), &note).await
            {
                tracing::warn!(%err, message_id = message.id, "failed to record deferred reason");
            }
        }
    }

    /// Mark every member of a group failed (retryable) and advance the
    /// high-water mark; retries are driven by the unprocessed-item window.
    pub(crate) async fn fail_group(
        &self,
        ctx: &GroupCtx<'_>,
        group: &[SourceMessage],
        rows: &GroupRows,
        max_id: i64,
        content_hash: &str,
        error: &str,
    ) -> GroupOutcome {
        let mut conn = match self.pool.acquire().await {
            Ok(conn) => conn,
            Err(_) => return GroupOutcome::Failed { registered: true },
        };
        let mut tx = match conn.begin().await {
            Ok(tx) => tx,
            Err(_) => return GroupOutcome::Failed { registered: true },
        };
        let result = async {
            for message in group {
                ItemRepo::set_failed(&mut tx, rows.item_id_of(message.id), error, content_hash)
                    .await?;
            }
            SourceRepo::set_progress(&mut tx, ctx.source.id, max_id, now_unix()).await?;
            Result::Ok(())
        }
        .await;
        if result.is_err() || tx.commit().await.is_err() {
            return GroupOutcome::Failed { registered: true };
        }
        GroupOutcome::Failed { registered: true }
    }

    /// Mark a group skipped with a machine-readable reason (terminal).
    pub(crate) async fn skip_group(
        &self,
        ctx: &GroupCtx<'_>,
        group: &[SourceMessage],
        rows: &GroupRows,
        max_id: i64,
        content_hash: &str,
        reason: &str,
    ) -> GroupOutcome {
        let mut conn = match self.pool.acquire().await {
            Ok(conn) => conn,
            Err(_) => return GroupOutcome::Failed { registered: true },
        };
        let mut tx = match conn.begin().await {
            Ok(tx) => tx,
            Err(_) => return GroupOutcome::Failed { registered: true },
        };
        let result = async {
            for message in group {
                let item_id = rows.item_id_of(message.id);
                let reason = if message.id == rows.primary_message_id {
                    reason
                } else {
                    "album_merged"
                };
                ItemRepo::set_skipped(&mut tx, item_id, reason, content_hash).await?;
            }
            SourceRepo::set_progress(&mut tx, ctx.source.id, max_id, now_unix()).await?;
            Result::Ok(())
        }
        .await;
        if result.is_err() || tx.commit().await.is_err() {
            return GroupOutcome::Failed { registered: true };
        }
        GroupOutcome::Skipped
    }
}

/// Write the terminal rows of a successfully imported group inside the
/// caller's transaction: primary imported, album members merged, high-water
/// mark. File records are NOT written here: they were persisted eagerly per
/// attachment (with the uploaded bot file references) before this commit.
pub(crate) async fn write_imported_rows(
    conn: &mut SqliteConnection,
    source_id: i64,
    group: &[SourceMessage],
    rows: &GroupRows,
    material_id: i64,
    content_hash: &str,
    max_id: i64,
) -> Result<()> {
    ItemRepo::set_imported(conn, rows.primary_item_id, material_id, content_hash).await?;
    for message in group {
        if message.id == rows.primary_message_id {
            continue;
        }
        ItemRepo::set_skipped(
            conn,
            rows.item_id_of(message.id),
            "album_merged",
            content_hash,
        )
        .await?;
    }
    SourceRepo::set_progress(conn, source_id, max_id, now_unix()).await?;
    Ok(())
}
