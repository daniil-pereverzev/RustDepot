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

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use sqlx::{Acquire, SqliteConnection, SqlitePool};
use tokio_util::sync::CancellationToken;

use crate::database::repositories::categories::CategoryRepo;
use crate::database::repositories::importer::{ItemRepo, NewItemFile, RunRepo, SourceRepo};
use crate::database::repositories::statuses::StatusRepo;
use crate::domain::importer::{
    ImportSource as SourceRow, ItemStatus, ParsedMeta, RunCounters, RunStatus, RunTrigger,
    eq_ignore_case,
};
use crate::domain::now_unix;
use crate::error::{AppError, Result};
use crate::modules::importer::attachments::{
    AttachmentLimits, AttachmentUploader, AttachmentVerdict, MAX_ATTACHMENTS_PER_MESSAGE,
    inspect_attachment, sha256_hex,
};
use crate::modules::importer::parsers::AliasMap;
use crate::modules::importer::parsers::ai::AiParser;
use crate::modules::importer::parsers::template::TemplateParser;
use crate::modules::importer::providers::{AiError, AiProvider};
use crate::modules::importer::sources::{
    FetchRequest, ImportSource as SourceClient, SourceError, SourceMessage,
};
use crate::services::importer::{ImporterSettings, check_ai_budget, record_ai_usage};
use crate::services::materials::{DraftFile, MaterialDraft};

/// Maximum processing attempts per message before it is left failed.
pub const MAX_ITEM_ATTEMPTS: i64 = 3;
/// Messages fetched per batch.
pub const FETCH_BATCH: usize = 50;
/// FloodWait sleep cap per wait; longer waits are retried in slices.
pub const MAX_FLOOD_SLEEP: Duration = Duration::from_secs(60);
/// Maximum FloodWait retries per single source call.
pub const MAX_FLOOD_RETRIES: u32 = 5;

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

/// An owned attachment processing record (written to `import_item_files`).
struct FileRecord {
    file_name: Option<String>,
    mime_type: Option<String>,
    size_bytes: Option<i64>,
    sha256: String,
    kind: String,
    safety: String,
}

impl FileRecord {
    fn as_new(&self) -> NewItemFile<'_> {
        NewItemFile {
            file_name: self.file_name.as_deref(),
            mime_type: self.mime_type.as_deref(),
            size_bytes: self.size_bytes,
            sha256: &self.sha256,
            kind: &self.kind,
            safety: &self.safety,
        }
    }
}

/// Item row ids of one group: (source message id, item id) per member.
struct GroupRows {
    members: Vec<(i64, i64)>,
    primary_message_id: i64,
    primary_item_id: i64,
}

impl GroupRows {
    fn item_id_of(&self, message_id: i64) -> i64 {
        self.members
            .iter()
            .find(|(mid, _)| *mid == message_id)
            .map(|(_, iid)| *iid)
            .unwrap_or(self.primary_item_id)
    }
}

/// Everything one group processing needs, bundled to keep signatures small.
struct GroupCtx<'a> {
    source: &'a SourceRow,
    settings: &'a ImporterSettings,
    client: &'a Arc<dyn SourceClient>,
    limits: &'a AttachmentLimits,
    storage_chat: i64,
    cancel: &'a CancellationToken,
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
        crate::services::audit::log_lossy(
            &self.pool,
            self.owner_id,
            "importer.run",
            &source_id.to_string(),
            summary.status.as_str(),
            &format!(
                "fetched={} imported={} skipped={} failed={}",
                summary.counters.fetched,
                summary.counters.imported,
                summary.counters.skipped,
                summary.counters.failed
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
            let fetched = match flood_retry(cancel, || client.fetch_messages(request, cancel)).await
            {
                Ok(messages) => messages,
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
            let end_of_history = fetched.is_empty() || fetched.len() < self.fetch_batch;
            let last_id = fetched.iter().map(|m| m.id).max().unwrap_or(after_id);
            buffer.extend(fetched);
            for group in drain_groups(&mut buffer, end_of_history) {
                if cancel.is_cancelled() {
                    return RunResult::cancelled(counters);
                }
                counters.fetched += group.len() as i64;
                match self.process_group(&ctx, group).await {
                    GroupOutcome::Imported => counters.imported += 1,
                    GroupOutcome::Skipped => counters.skipped += 1,
                    GroupOutcome::Failed => counters.failed += 1,
                    GroupOutcome::AlreadyDone => {}
                    GroupOutcome::Cancelled => return RunResult::cancelled(counters),
                }
            }
            if end_of_history {
                break;
            }
            after_id = last_id;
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
                Err(_) => return GroupOutcome::Failed,
            };
            match ItemRepo::get_by_message(&mut conn, ctx.source.id, primary.id).await {
                Ok(item) => item,
                Err(_) => return GroupOutcome::Failed,
            }
        };
        if let Some(item) = &primary_item {
            match item.status() {
                ItemStatus::Imported => {
                    if item.content_sha256 != content_hash {
                        // Source edited after import: flag it, never touch the
                        // (possibly hand-edited) catalog material.
                        if let Ok(mut conn) = self.pool.acquire().await
                            && let Err(err) =
                                ItemRepo::note_source_edit(&mut conn, item.id, &content_hash).await
                        {
                            tracing::warn!(%err, item_id = item.id, "failed to note source edit");
                        }
                    }
                    return GroupOutcome::AlreadyDone;
                }
                ItemStatus::Skipped => return GroupOutcome::AlreadyDone,
                ItemStatus::Failed if item.attempts >= self.max_attempts => {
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
            None => return GroupOutcome::Failed,
        };

        // ---- attachments: download, inspect, upload (network, outside tx) ----
        let mut file_records: Vec<FileRecord> = Vec::new();
        let mut draft_files: Vec<DraftFile> = Vec::new();
        let mut extracted_texts: Vec<String> = Vec::new();
        let mut attachment_count = 0usize;
        for message in &group {
            for (index, meta) in message.attachments.iter().enumerate() {
                if ctx.cancel.is_cancelled() {
                    return GroupOutcome::Cancelled;
                }
                attachment_count += 1;
                if attachment_count > MAX_ATTACHMENTS_PER_MESSAGE {
                    file_records.push(FileRecord {
                        file_name: meta.file_name.clone(),
                        mime_type: meta.mime_type.clone(),
                        size_bytes: meta.size_bytes.map(|s| s as i64),
                        sha256: sha256_hex(b"too-many-files"),
                        kind: meta.kind.clone(),
                        safety: "rejected:too_many_files".to_string(),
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
                        file_records.push(FileRecord {
                            file_name: meta.file_name.clone(),
                            mime_type: meta.mime_type.clone(),
                            size_bytes: meta.size_bytes.map(|s| s as i64),
                            sha256: sha256_hex(descriptor.as_bytes()),
                            kind: meta.kind.clone(),
                            safety: "rejected:too_large".to_string(),
                        });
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
                let safety = processed.safety_str();
                let size_bytes = processed.size_bytes;
                let sha256 = processed.sha256.clone();
                file_records.push(FileRecord {
                    file_name: meta.file_name.clone(),
                    mime_type: meta.mime_type.clone(),
                    size_bytes: Some(size_bytes as i64),
                    sha256,
                    kind: meta.kind.clone(),
                    safety,
                });
                match &processed.verdict {
                    AttachmentVerdict::AcceptText(text) => {
                        if !text.is_empty() {
                            extracted_texts.push(text.clone());
                        }
                    }
                    AttachmentVerdict::AcceptBinary | AttachmentVerdict::AcceptZip => {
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
                        draft_files.push(DraftFile {
                            file_id: uploaded.file_id,
                            file_unique_id: uploaded.file_unique_id,
                            file_name: meta.file_name.clone(),
                            mime_type: meta.mime_type.clone(),
                            size_bytes: Some(size_bytes as i64),
                            kind: meta.kind.clone(),
                        });
                    }
                    AttachmentVerdict::Reject(_) => {}
                }
            }
        }

        // ---- parsing ----
        let meta = match self.parse_group(ctx, primary, &extracted_texts).await {
            ParseOutcome::Meta(meta) => meta,
            ParseOutcome::Unavailable(reason) => {
                return self
                    .skip_group(ctx, &group, &rows, max_id, &content_hash, &reason)
                    .await;
            }
            ParseOutcome::Failed(err) => {
                return self
                    .fail_group(ctx, &group, &rows, max_id, &content_hash, &err)
                    .await;
            }
            ParseOutcome::Cancelled => return GroupOutcome::Cancelled,
        };
        if !meta.is_importable() {
            return self
                .skip_group(
                    ctx,
                    &group,
                    &rows,
                    max_id,
                    &content_hash,
                    "incomplete_metadata",
                )
                .await;
        }

        // ---- category / status resolution against the existing catalog ----
        let (category_ids, status_id) = {
            let mut conn = match self.pool.acquire().await {
                Ok(conn) => conn,
                Err(_) => return GroupOutcome::Failed,
            };
            let categories = match CategoryRepo::list_all(&mut conn).await {
                Ok(categories) => categories,
                Err(_) => return GroupOutcome::Failed,
            };
            let mut ids: Vec<i64> = Vec::new();
            for name in meta.category_names() {
                if let Some(category) = categories.iter().find(|c| eq_ignore_case(&c.name, &name))
                    && !ids.contains(&category.id)
                {
                    ids.push(category.id);
                }
            }
            if ids.is_empty() {
                if let Some(fallback) = ctx.source.fallback_category_id {
                    ids.push(fallback);
                } else {
                    return self
                        .skip_group(
                            ctx,
                            &group,
                            &rows,
                            max_id,
                            &content_hash,
                            "no_category_match",
                        )
                        .await;
                }
            }
            let status_id = match &meta.declared_status {
                Some(declared) => match StatusRepo::list(&mut conn).await {
                    Ok(statuses) => statuses
                        .iter()
                        .find(|s| eq_ignore_case(&s.name, declared))
                        .map(|s| s.id),
                    Err(_) => None,
                },
                None => None,
            };
            (ids, status_id)
        };

        // ---- atomic commit: draft + item rows + high-water mark ----
        // Last cancellation checkpoint before any write: a cancelled run
        // never commits a group (rows stay pending for the next run).
        if ctx.cancel.is_cancelled() {
            return GroupOutcome::Cancelled;
        }
        let draft = MaterialDraft {
            category_ids,
            files: draft_files,
            title: meta.title.clone(),
            description: meta.composed_description(),
            version: meta.version.clone(),
            status_id,
            tags: meta.tags.clone(),
        };
        let mut conn = match self.pool.acquire().await {
            Ok(conn) => conn,
            Err(_) => return GroupOutcome::Failed,
        };
        let mut tx = match conn.begin().await {
            Ok(tx) => tx,
            Err(_) => return GroupOutcome::Failed,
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
                    return GroupOutcome::Failed;
                }
            };
        let write_result = write_imported_rows(
            &mut tx,
            ctx.source.id,
            &group,
            &rows,
            primary.id,
            material.id,
            &content_hash,
            &file_records,
            max_id,
        )
        .await;
        if write_result.is_err() || tx.commit().await.is_err() {
            return GroupOutcome::Failed;
        }
        drop(conn);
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

    /// Insert pending rows for every group member (idempotent). Returns the
    /// message→item id mapping.
    async fn register_group(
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

    /// Mark every member of a group failed (retryable) and advance the
    /// high-water mark; retries are driven by the unprocessed-item window.
    async fn fail_group(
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
            Err(_) => return GroupOutcome::Failed,
        };
        let mut tx = match conn.begin().await {
            Ok(tx) => tx,
            Err(_) => return GroupOutcome::Failed,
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
            return GroupOutcome::Failed;
        }
        GroupOutcome::Failed
    }

    /// Mark a group skipped with a machine-readable reason (terminal).
    async fn skip_group(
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
            Err(_) => return GroupOutcome::Failed,
        };
        let mut tx = match conn.begin().await {
            Ok(tx) => tx,
            Err(_) => return GroupOutcome::Failed,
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
            return GroupOutcome::Failed;
        }
        GroupOutcome::Skipped
    }

    /// Run the configured parser mode for one group. AI is only ever called
    /// with the post text (never attachment contents) and only with consent.
    async fn parse_group(
        &self,
        ctx: &GroupCtx<'_>,
        primary: &SourceMessage,
        extracted_texts: &[String],
    ) -> ParseOutcome {
        let alias_map = AliasMap::from_settings_json(Some(&ctx.settings.template_aliases_json))
            .unwrap_or_default();
        let template = TemplateParser::new(alias_map);
        // Extracted TXT/MD text feeds the deterministic template parser only.
        let mut template_input = primary.text.clone();
        for text in extracted_texts {
            template_input.push_str("\n\n");
            template_input.push_str(text);
        }
        let ai_consented =
            ctx.source.allow_ai && ctx.settings.ai_enabled && self.ai_provider.is_some();

        match ctx.source.parser_mode() {
            crate::domain::importer::ParserMode::Template => {
                ParseOutcome::Meta(Box::new(template.parse(&template_input)))
            }
            crate::domain::importer::ParserMode::Ai => {
                if !ai_consented {
                    return ParseOutcome::Unavailable("ai_not_consented".to_string());
                }
                self.run_ai(ctx, &primary.text).await
            }
            crate::domain::importer::ParserMode::Auto => {
                let meta = template.parse(&template_input);
                if meta.is_complete() {
                    // Template succeeded: NO AI request is made.
                    return ParseOutcome::Meta(Box::new(meta));
                }
                if !ai_consented {
                    return ParseOutcome::Meta(Box::new(meta));
                }
                match self.run_ai(ctx, &primary.text).await {
                    ParseOutcome::Meta(ai_meta) if ai_meta.is_importable() => {
                        ParseOutcome::Meta(ai_meta)
                    }
                    ParseOutcome::Meta(_) | ParseOutcome::Unavailable(_) => {
                        ParseOutcome::Meta(Box::new(meta))
                    }
                    ParseOutcome::Failed(err) => {
                        // AI unavailable mid-run: the template result still
                        // stands (the bot and the template parser keep working).
                        tracing::warn!(%err, "ai parse failed in auto mode; using template result");
                        ParseOutcome::Meta(Box::new(meta))
                    }
                    ParseOutcome::Cancelled => ParseOutcome::Cancelled,
                }
            }
        }
    }

    /// One AI parse with budget gate and usage accounting. The model receives
    /// only the post text — never attachment contents, never secrets.
    async fn run_ai(&self, ctx: &GroupCtx<'_>, text: &str) -> ParseOutcome {
        let Some(provider) = &self.ai_provider else {
            return ParseOutcome::Unavailable("ai_not_configured".to_string());
        };
        if let Err(err) = check_ai_budget(&self.pool, ctx.settings).await {
            let reason = match err {
                AppError::Forbidden(reason) => reason,
                _ => "ai_budget_check_failed".to_string(),
            };
            return ParseOutcome::Unavailable(reason);
        }
        let parser = AiParser::new(provider.as_ref(), ctx.settings.ai_model.clone());
        match parser.parse_with_usage(text, ctx.cancel).await {
            Ok(outcome) => {
                if let Err(err) = record_ai_usage(
                    &self.pool,
                    ctx.settings,
                    outcome.prompt_tokens,
                    outcome.completion_tokens,
                )
                .await
                {
                    tracing::warn!(%err, "failed to record ai usage");
                }
                ParseOutcome::Meta(Box::new(outcome.meta))
            }
            Err(AiError::Cancelled) => ParseOutcome::Cancelled,
            Err(err) => ParseOutcome::Failed(format!("ai: {err}")),
        }
    }
}

/// Result of processing one message group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GroupOutcome {
    Imported,
    Skipped,
    Failed,
    AlreadyDone,
    Cancelled,
}

/// Result of the parsing phase of one group.
enum ParseOutcome {
    /// Boxed to keep the enum small (ParsedMeta is large).
    Meta(Box<ParsedMeta>),
    /// Parser unavailable (no consent/configuration/budget): skip terminally.
    Unavailable(String),
    /// Retryable parser failure.
    Failed(String),
    Cancelled,
}

/// Write the terminal rows of a successfully imported group inside the
/// caller's transaction: primary imported, album members merged, file
/// records, high-water mark.
#[allow(clippy::too_many_arguments)]
async fn write_imported_rows(
    conn: &mut SqliteConnection,
    source_id: i64,
    group: &[SourceMessage],
    rows: &GroupRows,
    primary_message_id: i64,
    material_id: i64,
    content_hash: &str,
    file_records: &[FileRecord],
    max_id: i64,
) -> Result<()> {
    ItemRepo::set_imported(conn, rows.primary_item_id, material_id, content_hash).await?;
    for message in group {
        if message.id == primary_message_id {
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
    for record in file_records {
        ItemRepo::add_file(conn, rows.primary_item_id, record.as_new()).await?;
    }
    SourceRepo::set_progress(conn, source_id, max_id, now_unix()).await?;
    Ok(())
}

/// SHA-256 over the primary text plus every member's attachment metadata.
/// Attachment *bytes* are hashed per file during inspection; this hash
/// detects text and attachment-list edits cheaply.
fn group_content_hash(group: &[SourceMessage], primary_pos: usize) -> String {
    let mut input = String::new();
    input.push_str(&group[primary_pos].text);
    for message in group {
        input.push_str(&format!("\u{1f}{}", message.id));
        for meta in &message.attachments {
            input.push_str(&format!(
                "\u{1e}{:?}|{:?}|{:?}|{}",
                meta.file_name, meta.mime_type, meta.size_bytes, meta.kind
            ));
        }
    }
    sha256_hex(input.as_bytes())
}

/// Split the buffer into complete message groups, retaining a trailing open
/// album group unless `end_of_history` is set.
///
/// A group is a maximal run of messages sharing one `grouped_id`; messages
/// without a `grouped_id` are single-message groups. An album group at the
/// tail of the buffer may still gain members in the next fetch, so it stays
/// buffered until a different group follows or history ends.
fn drain_groups(buffer: &mut Vec<SourceMessage>, end_of_history: bool) -> Vec<Vec<SourceMessage>> {
    let mut groups: Vec<Vec<SourceMessage>> = Vec::new();
    let mut current: Vec<SourceMessage> = Vec::new();
    for message in buffer.drain(..) {
        let starts_new = match current.last() {
            None => false,
            Some(last) => last.grouped_id != message.grouped_id || message.grouped_id.is_none(),
        };
        if starts_new {
            groups.push(std::mem::take(&mut current));
        }
        current.push(message);
    }
    let keep_open = !end_of_history && current.last().is_some_and(|m| m.grouped_id.is_some());
    if !current.is_empty() {
        if keep_open {
            *buffer = current;
        } else {
            groups.push(current);
        }
    }
    groups
}

/// Run one source call, honouring FloodWait with bounded, cancel-aware
/// backoff. Other errors return immediately.
async fn flood_retry<T, F, Fut>(
    cancel: &CancellationToken,
    mut call: F,
) -> std::result::Result<T, SourceError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::result::Result<T, SourceError>>,
{
    let mut retries = 0u32;
    loop {
        match call().await {
            Err(SourceError::FloodWait(seconds)) if retries < MAX_FLOOD_RETRIES => {
                retries += 1;
                let sleep = Duration::from_secs(seconds.max(1)).min(MAX_FLOOD_SLEEP);
                tokio::select! {
                    () = tokio::time::sleep(sleep) => {}
                    () = cancel.cancelled() => return Err(SourceError::Cancelled),
                }
            }
            other => return other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::importer::sources::SourceAttachment;

    fn message(id: i64, text: &str, grouped_id: Option<i64>) -> SourceMessage {
        SourceMessage {
            id,
            date: 1_700_000_000 + id,
            text: text.to_string(),
            attachments: Vec::new(),
            grouped_id,
            topic_id: None,
        }
    }

    fn with_attachment(id: i64, grouped_id: Option<i64>, name: &str) -> SourceMessage {
        let mut m = message(id, "", grouped_id);
        m.attachments.push(SourceAttachment {
            file_name: Some(name.to_string()),
            mime_type: Some("application/octet-stream".to_string()),
            size_bytes: Some(3),
            kind: "document".to_string(),
        });
        m
    }

    #[test]
    fn drain_singles_immediately() {
        let mut buffer = vec![message(1, "a", None), message(2, "b", None)];
        let groups = drain_groups(&mut buffer, false);
        assert_eq!(groups.len(), 2);
        assert!(buffer.is_empty());
    }

    #[test]
    fn drain_holds_trailing_open_album() {
        let mut buffer = vec![
            message(1, "a", None),
            with_attachment(2, Some(7), "x.bin"),
            with_attachment(3, Some(7), "y.bin"),
        ];
        let groups = drain_groups(&mut buffer, false);
        assert_eq!(groups.len(), 1, "only the single is complete");
        assert_eq!(groups[0].len(), 1);
        assert_eq!(buffer.len(), 2, "open album stays buffered");

        // Next batch continues the album, then a different message closes it.
        buffer.push(with_attachment(4, Some(7), "z.bin"));
        buffer.push(message(5, "b", None));
        let groups = drain_groups(&mut buffer, false);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].len(), 3, "album merged across batches");
        assert_eq!(groups[1].len(), 1);
        assert!(buffer.is_empty());
    }

    #[test]
    fn drain_flushes_open_album_at_end_of_history() {
        let mut buffer = vec![with_attachment(2, Some(7), "x.bin")];
        let groups = drain_groups(&mut buffer, true);
        assert_eq!(groups.len(), 1);
        assert!(buffer.is_empty());
    }

    #[test]
    fn drain_distinguishes_consecutive_albums() {
        let mut buffer = vec![
            with_attachment(1, Some(7), "a.bin"),
            with_attachment(2, Some(8), "b.bin"),
        ];
        let groups = drain_groups(&mut buffer, true);
        assert_eq!(
            groups.len(),
            2,
            "different grouped_ids are different albums"
        );
    }

    #[test]
    fn content_hash_changes_with_text_and_attachments() {
        let group = vec![message(1, "hello", None)];
        let hash_a = group_content_hash(&group, 0);
        let group_b = vec![message(1, "hello!", None)];
        assert_ne!(hash_a, group_content_hash(&group_b, 0));
        let group_c = vec![with_attachment(1, None, "a.bin")];
        assert_ne!(hash_a, group_content_hash(&group_c, 0));
        // Stable for identical input.
        assert_eq!(hash_a, group_content_hash(&group, 0));
    }
}
