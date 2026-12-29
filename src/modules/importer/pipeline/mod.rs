//! The import pipeline: source messages → parsed metadata → safe attachments
//! → catalog drafts, with deduplication, restart resume and run accounting.
//!
//! Single pipeline for every parser (AGENTS.md §5 single-system rule): both
//! the template and the AI parser produce [`ParsedMeta`] and everything after
//! parsing is shared. Catalog business rules (validation, search index,
//! audit) are reused through `services::materials`, never duplicated here.
//!
//! Guarantees:
//! - idempotency: `UNIQUE(source_id, source_message_id)` plus terminal-status
//!   checks mean a re-import never creates a duplicate material;
//! - restart resume: item rows are written before processing and the fetch
//!   window restarts at the oldest unprocessed message, so a crash loses no
//!   progress and repeats no completed work;
//! - atomicity: the draft, the item status rows and the high-water mark of
//!   one message group commit in a single transaction;
//! - albums: messages sharing a `grouped_id` are processed as ONE logical
//!   post (one material, files of all members) once the group is complete;
//! - source edits never overwrite the catalog: an imported item whose source
//!   text changed is flagged `source_edited` and left untouched;
//! - AI consent: the AI parser runs only when the source allows it, the
//!   instance enables it, a provider is configured and the daily budget
//!   allows it; Auto mode never calls AI after a complete template result.
//! - cataloging: missing metadata never skips a material. Neutral titles,
//!   empty descriptions, the "Not tested" status and the "Other" category
//!   (or newly created entries reusing the existing hierarchy) fill the
//!   gaps; AI output never rewrites source content — drafts keep the
//!   original post text verbatim for admin review, and imports always stay
//!   unpublished.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use sqlx::{Acquire, SqlitePool};
use tokio_util::sync::CancellationToken;

use crate::database::repositories::importer::{ItemRepo, RunRepo, SourceRepo};
use crate::domain::importer::{
    DESCRIPTION_MAX_CHARS, ImportSource as SourceRow, ItemStatus, RunCounters, RunStatus,
    RunTrigger, TAG_MAX_CHARS, TITLE_MAX_CHARS, VERSION_MAX_CHARS, cap_chars, neutral_title,
};
use crate::domain::now_unix;
use crate::error::{AppError, Result};
use crate::modules::importer::attachments::{
    AttachmentLimits, AttachmentUploader, AttachmentVerdict, inspect_attachment, sha256_hex,
};
use crate::modules::importer::providers::AiProvider;
use crate::modules::importer::sources::{
    FetchRequest, ImportSource as SourceClient, SourceError, SourceMessage,
};
use crate::services::importer::ImporterSettings;
use crate::services::materials::{DraftFile, MAX_TAGS_PER_MATERIAL, MaterialDraft};

/// Maximum processing attempts per message before it is left failed.
pub const MAX_ITEM_ATTEMPTS: i64 = 3;
/// Messages fetched per batch.
pub const FETCH_BATCH: usize = 50;
/// Maximum length of one FloodWait sleep slice; the FULL requested wait is
/// slept in cancel-aware slices of at most this length before retrying.
pub const MAX_FLOOD_SLEEP: Duration = Duration::from_secs(60);
/// Maximum FloodWait retries per single source call.
pub const MAX_FLOOD_RETRIES: u32 = 5;

mod group;
mod parse;
mod util;

use group::*;
use parse::*;
use util::*;

/// The outcome of one import run, persisted to `import_runs`.
#[derive(Debug, Clone)]
pub struct RunSummary {
    pub run_id: i64,
    pub status: RunStatus,
    pub counters: RunCounters,
    pub error: String,
}

/// Internal run result before the run row id is attached.
struct RunResult {
    status: RunStatus,
    counters: RunCounters,
    error: String,
}

impl RunResult {
    fn failed(error: impl Into<String>) -> Self {
        Self {
            status: RunStatus::Failed,
            counters: RunCounters::default(),
            error: error.into(),
        }
    }

    fn cancelled(counters: RunCounters) -> Self {
        Self {
            status: RunStatus::Cancelled,
            counters,
            error: "cancelled".to_string(),
        }
    }
}

/// The pipeline. Constructed by the module at start; tests construct it
/// directly with mock sources, uploaders and AI providers.
pub struct Pipeline {
    pool: SqlitePool,
    /// Actor recorded in the audit log for imported materials (the owner).
    owner_id: i64,
    sources: HashMap<String, Arc<dyn SourceClient>>,
    uploader: Arc<dyn AttachmentUploader>,
    ai_provider: Option<Arc<dyn AiProvider>>,
    max_attempts: i64,
    fetch_batch: usize,
}

impl Pipeline {
    pub fn new(
        pool: SqlitePool,
        owner_id: i64,
        uploader: Arc<dyn AttachmentUploader>,
        ai_provider: Option<Arc<dyn AiProvider>>,
    ) -> Self {
        Self {
            pool,
            owner_id,
            sources: HashMap::new(),
            uploader,
            ai_provider,
            max_attempts: MAX_ITEM_ATTEMPTS,
            fetch_batch: FETCH_BATCH,
        }
    }

    /// Register a source implementation under its kind id (e.g. `telegram`).
    pub fn with_source(mut self, kind: &str, source: Arc<dyn SourceClient>) -> Self {
        self.sources.insert(kind.to_string(), source);
        self
    }

    /// Test hook: smaller batches exercise the album buffer boundary logic.
    pub fn with_fetch_batch(mut self, batch: usize) -> Self {
        self.fetch_batch = batch.max(1);
        self
    }

    /// The pool (used by the runner's panic cleanup for stale run rows).
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    fn source_client(&self, kind: &str) -> Result<Arc<dyn SourceClient>> {
        self.sources
            .get(kind)
            .cloned()
            .ok_or_else(|| AppError::conflict(format!("source kind '{kind}' is not available")))
    }

    /// Execute one import run for a source. Errors are captured in the
    /// returned summary and the run row; this never panics and never leaves
    /// the run row in `running` state.
    pub async fn run_source(
        &self,
        source_id: i64,
        trigger: RunTrigger,
        cancel: &CancellationToken,
    ) -> RunSummary {
        let mut conn = match self.pool.acquire().await {
            Ok(conn) => conn,
            Err(err) => {
                return RunSummary {
                    run_id: 0,
                    status: RunStatus::Failed,
                    counters: RunCounters::default(),
                    error: format!("db: {err}"),
                };
            }
        };
        let source = match SourceRepo::get(&mut conn, source_id).await {
            Ok(Some(source)) => source,
            Ok(None) => {
                return RunSummary {
                    run_id: 0,
                    status: RunStatus::Failed,
                    counters: RunCounters::default(),
                    error: format!("source {source_id} not found"),
                };
            }
            Err(err) => {
                return RunSummary {
                    run_id: 0,
                    status: RunStatus::Failed,
                    counters: RunCounters::default(),
                    error: format!("db: {err}"),
                };
            }
        };
        // Scheduled runs only ever touch enabled sources; a manual run is an
        // explicit admin action and works on any existing source.
        if !source.enabled && !matches!(trigger, RunTrigger::Manual) {
            return RunSummary {
                run_id: 0,
                status: RunStatus::Cancelled,
                counters: RunCounters::default(),
                error: "source is disabled".to_string(),
            };
        }
        let settings = match ImporterSettings::load(&self.pool).await {
            Ok(settings) => settings,
            Err(err) => {
                return RunSummary {
                    run_id: 0,
                    status: RunStatus::Failed,
                    counters: RunCounters::default(),
                    error: format!("settings: {err}"),
                };
            }
        };
        let run = match RunRepo::start(&mut conn, source_id, trigger).await {
            Ok(run) => run,
            Err(err) => {
                return RunSummary {
                    run_id: 0,
                    status: RunStatus::Failed,
                    counters: RunCounters::default(),
                    error: format!("db: {err}"),
                };
            }
        };
        drop(conn);

        let result = self.execute_run(&source, &settings, cancel).await;

        let summary = RunSummary {
            run_id: run.id,
            status: result.status,
            counters: result.counters,
            error: result.error,
        };
        if let Ok(mut conn) = self.pool.acquire().await
            && let Err(err) = RunRepo::finish(
                &mut conn,
                run.id,
                summary.status,
                summary.counters,
                &summary.error,
            )
            .await
        {
            tracing::warn!(%err, run_id = run.id, "failed to finish import run row");
        }
        tracing::info!(
            run_id = run.id,
            source_id,
            status = summary.status.as_str(),
            fetched = summary.counters.fetched,
            imported = summary.counters.imported,
            skipped = summary.counters.skipped,
            failed = summary.counters.failed,
            already_done = summary.counters.already_done,
            "import run finished"
        );
        crate::services::audit::log_lossy(
            &self.pool,
            self.owner_id,
            "importer.run",
            &source_id.to_string(),
            summary.status.as_str(),
            &format!(
                "fetched={} imported={} skipped={} failed={} already_done={}",
                summary.counters.fetched,
                summary.counters.imported,
                summary.counters.skipped,
                summary.counters.failed,
                summary.counters.already_done
            ),
        )
        .await;
        summary
    }

    async fn execute_run(
        &self,
        source: &SourceRow,
        settings: &ImporterSettings,
        cancel: &CancellationToken,
    ) -> RunResult {
        let mut counters = RunCounters::default();
        let client = match self.source_client(&source.kind) {
            Ok(client) => client,
            Err(err) => return RunResult::failed(err.to_string()),
        };
        // Access check first: a revoked session or lost membership fails the
        // run immediately with a clear, recorded reason.
        if let Err(err) = flood_retry(cancel, || {
            client.check_access(source.chat_id, source.topic_id, cancel)
        })
        .await
        {
            return if matches!(err, SourceError::Cancelled) {
                RunResult::cancelled(counters)
            } else {
                RunResult {
                    status: RunStatus::Failed,
                    counters,
                    error: err.to_string(),
                }
            };
        }

        // Fetch window: restart at the oldest unprocessed message when one
        // exists, otherwise continue at the high-water mark. Messages fetched
        // but never row-written (crash between fetch and the group transaction)
        // are covered because the window never starts above the high-water mark.
        let mut after_id = {
            let mut conn = match self.pool.acquire().await {
                Ok(conn) => conn,
                Err(err) => return RunResult::failed(format!("db: {err}")),
            };
            match ItemRepo::min_unprocessed_message_id(&mut conn, source.id, self.max_attempts)
                .await
            {
                Ok(Some(id)) => id.saturating_sub(1).min(source.last_message_id),
                Ok(None) => source.last_message_id,
                Err(err) => return RunResult::failed(format!("db: {err}")),
            }
        };

        let limits = AttachmentLimits {
            max_file_bytes: settings.max_file_bytes.max(0) as u64,
            ..AttachmentLimits::default()
        };
        let storage_chat = settings.storage_chat_id.unwrap_or(self.owner_id);
        let ctx = GroupCtx {
            source,
            settings,
            client: &client,
            limits: &limits,
            storage_chat,
            cancel,
        };
        let mut buffer: Vec<SourceMessage> = Vec::new();

        loop {
            if cancel.is_cancelled() {
                return RunResult::cancelled(counters);
            }
            let request = FetchRequest {
                chat_id: source.chat_id,
                topic_id: source.topic_id,
                after_id,
                limit: self.fetch_batch,
            };
            let batch = match flood_retry(cancel, || client.fetch_messages(request, cancel)).await {
                Ok(batch) => batch,
                Err(err) => {
                    return if matches!(err, SourceError::Cancelled) {
                        RunResult::cancelled(counters)
                    } else {
                        RunResult {
                            status: RunStatus::Failed,
                            counters,
                            error: err.to_string(),
                        }
                    };
                }
            };
            // End-of-history comes from the source's explicit `has_more`,
            // never from the number of MATCHING messages (a topic filter can
            // match few of many scanned). A batch that does not advance the
            // scan position is treated as exhaustion so a faulty source
            // cannot spin the loop forever.
            let end_of_history = !batch.has_more || batch.max_scanned_id <= after_id;
            tracing::debug!(
                source_id = source.id,
                after_id,
                matching = batch.messages.len(),
                max_scanned_id = batch.max_scanned_id,
                has_more = batch.has_more,
                end_of_history,
                "import fetch batch received"
            );
            buffer.extend(batch.messages);
            for group in drain_groups(&mut buffer, end_of_history) {
                if cancel.is_cancelled() {
                    return RunResult::cancelled(counters);
                }
                counters.fetched += group.len() as i64;
                let first_id = group.first().map(|m| m.id).unwrap_or(0);
                match self.process_group(&ctx, group).await {
                    GroupOutcome::Imported => counters.imported += 1,
                    GroupOutcome::Skipped => counters.skipped += 1,
                    GroupOutcome::Failed { registered } => {
                        counters.failed += 1;
                        if !registered {
                            // No item rows exist for this group. Continuing
                            // could let a LATER group commit its own
                            // high-water advance past this message (group
                            // writes are unconditional), and with no row the
                            // min_unprocessed window could never recover it:
                            // permanent silent loss. Abort the run instead;
                            // the next run re-fetches from the last safe
                            // high-water mark.
                            return RunResult::failed(format!(
                                "db error before group registration (message {first_id})"
                            ));
                        }
                    }
                    GroupOutcome::AlreadyDone => counters.already_done += 1,
                    GroupOutcome::Deferred(reason) => {
                        // Parsing is impossible right now for a reason that is
                        // not a property of the message content (AI consent,
                        // configuration, daily budget). The group's rows stay
                        // pending and the high-water mark does not advance
                        // past them, so the next run retries automatically
                        // (the daily budget resets, or the admin fixes the
                        // configuration). Pause the run instead of terminally
                        // skipping publications.
                        return RunResult {
                            status: RunStatus::Cancelled,
                            counters,
                            error: format!("paused: {reason}; items left pending for the next run"),
                        };
                    }
                    GroupOutcome::Cancelled => return RunResult::cancelled(counters),
                }
            }
            // Advance the high-water mark past everything scanned in this
            // batch (including non-matching messages) so the next run does
            // not re-scan a dormant topic's entire history. Safety: every
            // drained group either left item rows (registered, reachable
            // through the min_unprocessed window) or aborted the run above,
            // and the buffer is empty (no fetched message is still waiting
            // unregistered in the album buffer).
            if buffer.is_empty()
                && batch.max_scanned_id > after_id
                && let Ok(mut conn) = self.pool.acquire().await
                && let Err(err) =
                    SourceRepo::set_progress(&mut conn, source.id, batch.max_scanned_id, now_unix())
                        .await
            {
                tracing::warn!(%err, source_id = source.id, "failed to advance import high-water mark");
            }
            if end_of_history {
                break;
            }
            after_id = batch.max_scanned_id;
        }

        RunResult {
            status: RunStatus::Ok,
            counters,
            error: String::new(),
        }
    }

    /// Process one logical post (a single message or a complete album group).
    async fn process_group(&self, ctx: &GroupCtx<'_>, group: Vec<SourceMessage>) -> GroupOutcome {
        let primary_pos = group
            .iter()
            .position(|m| !m.text.trim().is_empty())
            .unwrap_or(0);
        let primary = &group[primary_pos];
        let content_hash = group_content_hash(&group, primary_pos);
        let max_id = group.iter().map(|m| m.id).max().unwrap_or(primary.id);

        // Gate on the primary row: terminal states mean this group was already
        // handled and must never be processed into a second material.
        let primary_item = {
            let mut conn = match self.pool.acquire().await {
                Ok(conn) => conn,
                Err(_) => return GroupOutcome::Failed { registered: false },
            };
            match ItemRepo::get_by_message(&mut conn, ctx.source.id, primary.id).await {
                Ok(item) => item,
                Err(_) => return GroupOutcome::Failed { registered: false },
            }
        };
        if let Some(item) = &primary_item {
            match item.status() {
                ItemStatus::Imported => {
                    if item.content_sha256 != content_hash {
                        // Source edited after import: flag it, never touch the
                        // (possibly hand-edited) catalog material.
                        tracing::debug!(
                            source_id = ctx.source.id,
                            message_id = primary.id,
                            item_id = item.id,
                            "already imported; source content changed (flagged source_edited)"
                        );
                        if let Ok(mut conn) = self.pool.acquire().await
                            && let Err(err) =
                                ItemRepo::note_source_edit(&mut conn, item.id, &content_hash).await
                        {
                            tracing::warn!(%err, item_id = item.id, "failed to note source edit");
                        }
                    } else {
                        tracing::debug!(
                            source_id = ctx.source.id,
                            message_id = primary.id,
                            item_id = item.id,
                            "group skipped before parse: already imported"
                        );
                    }
                    return GroupOutcome::AlreadyDone;
                }
                ItemStatus::Skipped => {
                    tracing::debug!(
                        source_id = ctx.source.id,
                        message_id = primary.id,
                        item_id = item.id,
                        reason = %item.error,
                        "group skipped before parse: previously skipped"
                    );
                    return GroupOutcome::AlreadyDone;
                }
                ItemStatus::Failed if item.attempts >= self.max_attempts => {
                    tracing::debug!(
                        source_id = ctx.source.id,
                        message_id = primary.id,
                        item_id = item.id,
                        attempts = item.attempts,
                        "group skipped before parse: max attempts exhausted"
                    );
                    return GroupOutcome::AlreadyDone;
                }
                ItemStatus::Pending | ItemStatus::Failed => {}
            }
        }

        // Register every member as pending up-front (one transaction) so a
        // crash mid-group resumes from the lowest member id and re-fetches
        // the whole album.
        let rows = match self
            .register_group(ctx.source.id, &group, &content_hash)
            .await
        {
            Some(rows) => rows,
            None => return GroupOutcome::Failed { registered: false },
        };

        // Album integrity guard: when any member of this album already
        // produced a material, this group must never be processed into a
        // second one — even when only a subset of the members was reset for
        // a retry (a lone member reprocessed on its own would create a
        // duplicate material from a subset of the album) or when a late
        // member of an already-imported album arrives after the high-water
        // mark. material_id stays set when a row is reset manually, so it is
        // checked as well. Runs after registration so freshly seen members
        // are covered too.
        if let Some(grouped_id) = primary.grouped_id {
            let mut conn = match self.pool.acquire().await {
                Ok(conn) => conn,
                Err(_) => return GroupOutcome::Failed { registered: true },
            };
            match ItemRepo::list_album_members(&mut conn, ctx.source.id, grouped_id).await {
                Ok(members) => {
                    if members
                        .iter()
                        .any(|m| m.status() == ItemStatus::Imported || m.material_id.is_some())
                    {
                        // The album already produced its material. Any member
                        // still pending (reset subset or late arrival) is
                        // terminally merged into that material — mark it so
                        // every later run does not re-fetch and re-hit this
                        // guard forever.
                        for member in members.iter().filter(|m| m.status() == ItemStatus::Pending) {
                            if let Err(err) = ItemRepo::set_skipped(
                                &mut conn,
                                member.id,
                                "album_merged",
                                &member.content_sha256,
                            )
                            .await
                            {
                                tracing::warn!(%err, item_id = member.id, "failed to mark album member merged");
                            }
                        }
                        tracing::debug!(
                            source_id = ctx.source.id,
                            message_id = primary.id,
                            grouped_id,
                            "group skipped before parse: album already produced a material"
                        );
                        return GroupOutcome::AlreadyDone;
                    }
                }
                Err(_) => return GroupOutcome::Failed { registered: true },
            }
        }

        // Protected content (the source marks the message noforwards: the
        // chat restricts saving/forwarding) must never be re-uploaded or
        // redistributed through the catalog. Skip the whole group before any
        // download or upload happens; the reason stays visible for the admin.
        if group.iter().any(|m| m.protected) {
            tracing::debug!(
                source_id = ctx.source.id,
                message_id = primary.id,
                "group skipped: protected_content"
            );
            return self
                .skip_group(
                    ctx,
                    &group,
                    &rows,
                    max_id,
                    &content_hash,
                    "protected_content",
                )
                .await;
        }

        // A group with no text and no attachments carries nothing to
        // catalog; everything else is importable (neutral defaults fill
        // missing metadata at draft time — absence is never a skip reason).
        let has_content = group.iter().any(|m| !m.text.trim().is_empty())
            || group.iter().any(|m| !m.attachments.is_empty());
        if !has_content {
            tracing::debug!(
                source_id = ctx.source.id,
                message_id = primary.id,
                "group skipped: empty_content"
            );
            return self
                .skip_group(ctx, &group, &rows, max_id, &content_hash, "empty_content")
                .await;
        }

        // ---- attachments: download, inspect, upload (network, outside tx) ----
        // Previous file records (left by a crashed or failed attempt) are
        // loaded once; when the group content is provably unchanged, already
        // uploaded bot file references are reused instead of re-uploading
        // duplicates into the storage chat.
        let previous_files = self.load_file_records(rows.primary_item_id).await;
        let content_unchanged = primary_item
            .as_ref()
            .is_some_and(|item| item.content_sha256 == content_hash);
        let mut draft_files: Vec<DraftFile> = Vec::new();
        let mut extracted_texts: Vec<String> = Vec::new();
        let mut extracted_total_bytes: usize = 0;
        let mut attachment_count = 0usize;
        for message in &group {
            for (index, meta) in message.attachments.iter().enumerate() {
                if ctx.cancel.is_cancelled() {
                    return GroupOutcome::Cancelled;
                }
                attachment_count += 1;
                if attachment_count > ctx.limits.max_attachments {
                    let record = FileRecord {
                        source_message_id: message.id,
                        attachment_index: index as i64,
                        file_name: meta.file_name.clone(),
                        mime_type: meta.mime_type.clone(),
                        size_bytes: meta.size_bytes.map(|s| s as i64),
                        sha256: sha256_hex(b"too-many-files"),
                        kind: meta.kind.clone(),
                        safety: "rejected:too_many_files".to_string(),
                        file_id: None,
                        file_unique_id: None,
                    };
                    if !self
                        .persist_file_record(rows.primary_item_id, &record)
                        .await
                    {
                        return GroupOutcome::Failed { registered: true };
                    }
                    continue;
                }
                // Reuse an uploaded reference when the content is unchanged:
                // no download, no duplicate upload, no duplicate storage
                // message. The recorded size must still fit the CURRENT
                // limits (an admin may have lowered max_file_bytes between
                // attempts); the group hash covers attachment metadata, so a
                // source media replaced with identical name+mime+size would
                // still reuse the old reference (documented limitation).
                if content_unchanged
                    && let Some(prev) = previous_files.get(&(message.id, index as i64))
                    && let (Some(file_id), Some(file_unique_id)) =
                        (&prev.file_id, &prev.file_unique_id)
                    && prev
                        .size_bytes
                        .is_none_or(|size| size >= 0 && size as u64 <= ctx.limits.max_file_bytes)
                {
                    draft_files.push(DraftFile {
                        file_id: file_id.clone(),
                        file_unique_id: file_unique_id.clone(),
                        file_name: prev.file_name.clone(),
                        mime_type: prev.mime_type.clone(),
                        size_bytes: prev.size_bytes,
                        kind: prev.kind.clone(),
                    });
                    continue;
                }
                let bytes = match flood_retry(ctx.cancel, || {
                    ctx.client.download(
                        ctx.source.chat_id,
                        message.id,
                        index,
                        ctx.limits.max_file_bytes,
                        ctx.cancel,
                    )
                })
                .await
                {
                    Ok(bytes) => bytes,
                    Err(SourceError::TooLarge) => {
                        // The bytes never arrived; hash the descriptor so the
                        // record stays deterministic without them.
                        let descriptor = format!(
                            "{:?}|{:?}|{:?}",
                            meta.file_name, meta.mime_type, meta.size_bytes
                        );
                        let record = FileRecord {
                            source_message_id: message.id,
                            attachment_index: index as i64,
                            file_name: meta.file_name.clone(),
                            mime_type: meta.mime_type.clone(),
                            size_bytes: meta.size_bytes.map(|s| s as i64),
                            sha256: sha256_hex(descriptor.as_bytes()),
                            kind: meta.kind.clone(),
                            safety: "rejected:too_large".to_string(),
                            file_id: None,
                            file_unique_id: None,
                        };
                        if !self
                            .persist_file_record(rows.primary_item_id, &record)
                            .await
                        {
                            return GroupOutcome::Failed { registered: true };
                        }
                        continue;
                    }
                    Err(SourceError::Cancelled) => return GroupOutcome::Cancelled,
                    Err(err) => {
                        return self
                            .fail_group(ctx, &group, &rows, max_id, &content_hash, &err.to_string())
                            .await;
                    }
                };
                let processed = inspect_attachment(meta, &bytes, ctx.limits);
                let size_bytes = processed.size_bytes;
                // TXT/MD text feeds the deterministic template parser only,
                // capped by the TOTAL extraction budget (a group of many text
                // files must not grow the parser input without bound).
                if let AttachmentVerdict::AcceptText(text) = &processed.verdict {
                    push_extracted_text(
                        &mut extracted_texts,
                        &mut extracted_total_bytes,
                        text,
                        ctx.limits.max_total_text_bytes,
                    );
                }
                let mut file_id: Option<String> = None;
                let mut file_unique_id: Option<String> = None;
                match &processed.verdict {
                    AttachmentVerdict::Reject(_) => {}
                    // Every accepted attachment — TXT/MD included — is
                    // re-uploaded with its ORIGINAL bytes unchanged and added
                    // to the material's files; the text extraction above only
                    // feeds the template parser and never alters the file.
                    AttachmentVerdict::AcceptText(_)
                    | AttachmentVerdict::AcceptBinary
                    | AttachmentVerdict::AcceptZip => {
                        let uploaded = match self
                            .uploader
                            .upload(ctx.storage_chat, meta, &bytes, ctx.cancel)
                            .await
                        {
                            Ok(uploaded) => uploaded,
                            Err(_) => {
                                if ctx.cancel.is_cancelled() {
                                    return GroupOutcome::Cancelled;
                                }
                                return self
                                    .fail_group(
                                        ctx,
                                        &group,
                                        &rows,
                                        max_id,
                                        &content_hash,
                                        "upload failed",
                                    )
                                    .await;
                            }
                        };
                        file_id = Some(uploaded.file_id.clone());
                        file_unique_id = Some(uploaded.file_unique_id.clone());
                        draft_files.push(DraftFile {
                            file_id: uploaded.file_id,
                            file_unique_id: uploaded.file_unique_id,
                            file_name: meta.file_name.clone(),
                            mime_type: meta.mime_type.clone(),
                            size_bytes: Some(size_bytes as i64),
                            kind: meta.kind.clone(),
                        });
                    }
                }
                let record = FileRecord {
                    source_message_id: message.id,
                    attachment_index: index as i64,
                    file_name: meta.file_name.clone(),
                    mime_type: meta.mime_type.clone(),
                    size_bytes: Some(size_bytes as i64),
                    sha256: processed.sha256.clone(),
                    kind: meta.kind.clone(),
                    safety: processed.safety_str(),
                    file_id,
                    file_unique_id,
                };
                // Eager persist in its own transaction: a crash before the
                // group commit still leaves the upload reference for reuse.
                if !self
                    .persist_file_record(rows.primary_item_id, &record)
                    .await
                {
                    return self
                        .fail_group(
                            ctx,
                            &group,
                            &rows,
                            max_id,
                            &content_hash,
                            "file record persist failed",
                        )
                        .await;
                }
            }
        }

        // ---- parsing ----
        let (meta, origin) = match self.parse_group(ctx, primary, &extracted_texts).await {
            ParseOutcome::Meta(meta, origin) => (meta, origin),
            ParseOutcome::Defer(reason) => {
                tracing::debug!(
                    source_id = ctx.source.id,
                    message_id = primary.id,
                    reason = %reason,
                    "group deferred: leaving pending"
                );
                self.defer_group(&group, &rows, &reason).await;
                return GroupOutcome::Deferred(reason);
            }
            ParseOutcome::Failed(err) => {
                tracing::debug!(
                    source_id = ctx.source.id,
                    message_id = primary.id,
                    error = %err,
                    "group failed during parse"
                );
                return self
                    .fail_group(ctx, &group, &rows, max_id, &content_hash, &err)
                    .await;
            }
            ParseOutcome::Cancelled => return GroupOutcome::Cancelled,
        };

        // ---- draft assembly: neutral defaults fill every gap ----
        // Missing title/description/status/category never skips a material:
        // the importer catalogs unstructured content, it does not filter it.
        let original_text = original_group_text(&group);
        let file_names: Vec<String> = group
            .iter()
            .flat_map(|m| m.attachments.iter())
            .filter_map(|a| a.file_name.clone())
            .collect();
        let locale = ctx.settings.default_locale.as_str();
        let title = meta
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(|t| cap_chars(t, TITLE_MAX_CHARS))
            .unwrap_or_else(|| neutral_title(&original_text, &file_names, locale));
        let description = match origin {
            // Template extraction is verbatim field content (for
            // unstructured posts the preamble IS the original text); a post
            // with fields but no description keeps an empty description.
            MetaOrigin::Template => meta
                .composed_description()
                .map(|d| cap_chars(d.trim(), DESCRIPTION_MAX_CHARS)),
            // AI output never rewrites source content: the draft keeps the
            // original post text verbatim for admin review.
            MetaOrigin::Ai => {
                let text = original_text.trim();
                (!text.is_empty()).then(|| cap_chars(text, DESCRIPTION_MAX_CHARS))
            }
        };
        let tags: Vec<String> = meta
            .tags
            .iter()
            .take(MAX_TAGS_PER_MATERIAL)
            .map(|t| cap_chars(t.trim(), TAG_MAX_CHARS))
            .filter(|t| !t.is_empty())
            .collect();
        let version = meta
            .version
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(|v| cap_chars(v, VERSION_MAX_CHARS));

        // ---- atomic commit: catalog resolution + draft + item rows + mark ----
        // Last cancellation checkpoint before any write: a cancelled run
        // never commits a group (rows stay pending for the next run).
        if ctx.cancel.is_cancelled() {
            return GroupOutcome::Cancelled;
        }
        let requests = meta.category_requests();
        let mut conn = match self.pool.acquire().await {
            Ok(conn) => conn,
            Err(_) => return GroupOutcome::Failed { registered: true },
        };
        let mut tx = match conn.begin().await {
            Ok(tx) => tx,
            Err(_) => return GroupOutcome::Failed { registered: true },
        };
        // Category resolution runs INSIDE the transaction: missing catalog
        // entries are created atomically with the draft (a rolled-back
        // group leaves no orphan categories).
        let category_ids = match crate::services::categories::resolve_import_categories(
            &mut tx,
            &requests,
            ctx.source.fallback_category_id,
            locale,
        )
        .await
        {
            Ok(ids) => ids,
            Err(AppError::Validation(msg)) => {
                let _ = tx.rollback().await;
                return self
                    .skip_group(
                        ctx,
                        &group,
                        &rows,
                        max_id,
                        &content_hash,
                        &format!("invalid_metadata:{msg}"),
                    )
                    .await;
            }
            Err(_) => {
                let _ = tx.rollback().await;
                return GroupOutcome::Failed { registered: true };
            }
        };
        let status_id = match crate::services::statuses::resolve_import_status(
            &mut tx,
            meta.declared_status.as_deref(),
            locale,
        )
        .await
        {
            Ok(id) => id,
            Err(_) => {
                let _ = tx.rollback().await;
                return GroupOutcome::Failed { registered: true };
            }
        };
        let draft = MaterialDraft {
            category_ids,
            files: draft_files,
            title: Some(title),
            description,
            version,
            status_id,
            tags,
        };
        let material =
            match crate::services::materials::create_in_tx(&mut tx, self.owner_id, &draft).await {
                Ok(material) => material,
                Err(AppError::Validation(msg)) => {
                    let _ = tx.rollback().await;
                    return self
                        .skip_group(
                            ctx,
                            &group,
                            &rows,
                            max_id,
                            &content_hash,
                            &format!("invalid_metadata:{msg}"),
                        )
                        .await;
                }
                Err(_) => {
                    let _ = tx.rollback().await;
                    return GroupOutcome::Failed { registered: true };
                }
            };
        let write_result = write_imported_rows(
            &mut tx,
            ctx.source.id,
            &group,
            &rows,
            material.id,
            &content_hash,
            max_id,
        )
        .await;
        if write_result.is_err() || tx.commit().await.is_err() {
            return GroupOutcome::Failed { registered: true };
        }
        drop(conn);
        tracing::debug!(
            source_id = ctx.source.id,
            message_id = primary.id,
            material_id = material.id,
            group_len = group.len(),
            "group imported"
        );
        crate::services::audit::log_lossy(
            &self.pool,
            self.owner_id,
            "importer.material_imported",
            &material.id.to_string(),
            "ok",
            &format!("source={} message={}", ctx.source.id, primary.id),
        )
        .await;
        GroupOutcome::Imported
    }
}

/// Result of processing one message group.
pub(crate) enum GroupOutcome {
    Imported,
    Skipped,
    /// `registered` tells whether the group's item rows exist: failures
    /// before registration leave no rows, so the high-water mark must not
    /// advance past them (the min_unprocessed window could not recover them).
    Failed {
        registered: bool,
    },
    AlreadyDone,
    /// Parsing is impossible right now for a non-content reason (AI consent,
    /// configuration, daily budget). Rows stay pending; the run pauses and
    /// the next run retries the group automatically.
    Deferred(String),
    Cancelled,
}
