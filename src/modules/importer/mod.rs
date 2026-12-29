//! Importer module: imports catalog materials from external sources
//! (first: Telegram via a dedicated MTProto user client) through a unified
//! pipeline of sources → parsers → providers → attachments → storage.
//!
//! The module is disabled by default (persisted flag `module.importer.enabled`
//! absent) and costs nothing at runtime while disabled: no tasks, no clients,
//! no scheduled runs. See `docs/importer.md` for the full guide.
//!
//! Lifecycle:
//! - `start` is idempotent (the manager also guards it): it recovers runs
//!   left `running` by a crash, builds the uploader/AI provider/source
//!   client, spawns exactly one scheduler plus a run controller, and
//!   launches `startup` runs for enabled sources with unprocessed items
//!   (automatic resume after a restart);
//! - `stop` cancels the scheduler, cancels every in-flight run (grace period,
//!   then abort), and drops the source client — which aborts the MTProto
//!   runner and flushes the session. Settings and progress persist;
//! - a missing Telegram configuration does NOT fail the module (the admin
//!   can configure sources first); a revoked session or network failure at
//!   connect time does (state `Failed` with a recorded reason).
//!
//! Imported originals additionally keep a local reserve copy under
//! `DATA_DIR/importer/files` (see `backup.rs`); Telegram stays the only
//! delivery mechanism.

use std::any::Any;
use std::sync::{Arc, Mutex};

use sqlx::SqlitePool;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::config::Config;
use crate::database::repositories::importer::{ItemRepo, RunRepo, SourceRepo};
use crate::domain::importer::RunTrigger;
use crate::error::{AppError, Result};
use crate::modules::{Module, ModuleContext, ModuleDescriptor, ModuleFuture, ModuleState};

pub mod attachments;
#[cfg(feature = "importer-telegram")]
pub mod auth_cli;
pub mod backup;
pub mod parsers;
pub mod pipeline;
pub mod providers;
pub mod runner;
pub mod scheduler;
pub mod sources;
pub mod uploader;

use backup::LocalBackup;
use pipeline::{MAX_ITEM_ATTEMPTS, Pipeline};
use runner::{RunController, RunRegistry};
use scheduler::Scheduler;
use sources::ImportSource as SourceClient;

/// Everything the running module owns. Dropping it releases all tasks and
/// clients (the scheduler handle is aborted explicitly in `stop`).
struct Runtime {
    controller: Arc<RunController>,
    scheduler_cancel: CancellationToken,
    scheduler_handle: JoinHandle<()>,
    /// Connected source client(s); `None` when Telegram is not configured.
    source: Option<Arc<dyn SourceClient>>,
    telegram_status: &'static str,
    ai_status: &'static str,
}

/// The Importer module. Cloneable handle: the manager, the admin handlers and
/// the services layer all share one instance.
pub struct ImporterModule {
    pool: SqlitePool,
    config: Arc<Config>,
    state: Mutex<ModuleState>,
    last_error: Mutex<Option<String>>,
    runtime: Mutex<Option<Runtime>>,
}

impl ImporterModule {
    pub fn new(pool: SqlitePool, config: &Config) -> Arc<Self> {
        Arc::new(Self {
            pool,
            config: Arc::new(config.clone()),
            state: Mutex::new(ModuleState::Disabled),
            last_error: Mutex::new(None),
            runtime: Mutex::new(None),
        })
    }

    pub fn id() -> &'static str {
        "importer"
    }

    fn set_state(&self, state: ModuleState) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = state;
    }

    fn set_error(&self, error: Option<String>) {
        *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = error;
    }

    fn base_state(&self) -> ModuleState {
        *self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Pool access for the services layer (source CRUD, stats).
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub fn config(&self) -> &Arc<Config> {
        &self.config
    }

    /// The run controller of the running module (admin manual runs).
    pub fn controller(&self) -> Option<Arc<RunController>> {
        self.runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|rt| rt.controller.clone())
    }

    /// The connected source client (admin source wizard), when available.
    pub fn source_client(&self) -> Option<Arc<dyn SourceClient>> {
        self.runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|rt| rt.source.clone())
    }

    /// Source ids with an in-flight run.
    pub fn running_sources(&self) -> Vec<i64> {
        self.controller()
            .map(|c| c.registry().running_sources())
            .unwrap_or_default()
    }

    /// Start a manual import run for one source (admin action).
    pub fn start_run(&self, source_id: i64) -> Result<()> {
        let controller = self
            .controller()
            .ok_or_else(|| AppError::conflict("importer module is not running"))?;
        controller.start_run(source_id, RunTrigger::Manual)
    }

    /// Stop the in-flight run of one source (admin action).
    pub async fn stop_run(&self, source_id: i64) -> bool {
        match self.controller() {
            Some(controller) => controller.stop_run(source_id).await,
            None => false,
        }
    }

    /// Build the AI provider when the feature and the key are present.
    #[cfg(feature = "importer-ai")]
    fn build_ai_provider(&self) -> Option<Arc<dyn providers::AiProvider>> {
        self.config.mistral_api_key.clone().map(|key| {
            Arc::new(providers::mistral::MistralProvider::new(key))
                as Arc<dyn providers::AiProvider>
        })
    }

    #[cfg(not(feature = "importer-ai"))]
    fn build_ai_provider(&self) -> Option<Arc<dyn providers::AiProvider>> {
        None
    }

    /// Connect the Telegram MTProto source when the feature is compiled in.
    /// `Ok(None)` means "not configured" (not an error).
    #[cfg(feature = "importer-telegram")]
    async fn connect_telegram(
        &self,
    ) -> std::result::Result<Option<Arc<dyn SourceClient>>, sources::SourceError> {
        match sources::telegram::TelegramSource::connect(&self.config).await {
            Ok(source) => Ok(Some(Arc::new(source))),
            Err(sources::SourceError::NotConfigured) => Ok(None),
            Err(err) => Err(err),
        }
    }

    #[cfg(not(feature = "importer-telegram"))]
    async fn connect_telegram(
        &self,
    ) -> std::result::Result<Option<Arc<dyn SourceClient>>, sources::SourceError> {
        Ok(None)
    }
}

impl Module for ImporterModule {
    fn descriptor(&self) -> ModuleDescriptor {
        ModuleDescriptor {
            id: Self::id(),
            name_key: "admin.modules.importer",
            description_key: "admin.modules.importer_desc",
            owner_only: true,
        }
    }

    fn state(&self) -> ModuleState {
        let base = self.base_state();
        if base == ModuleState::Idle
            && let Some(controller) = self.controller()
            && controller.registry().active_count() > 0
        {
            return ModuleState::Running;
        }
        base
    }

    fn last_error(&self) -> Option<String> {
        self.last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn diagnostics(&self) -> Vec<(String, String)> {
        let runtime = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        // NOTE: do not call self.state()/self.controller() here — they lock
        // `runtime` again and would deadlock.
        let base = self.base_state();
        let active_runs = runtime
            .as_ref()
            .map(|rt| rt.controller.registry().active_count())
            .unwrap_or(0);
        let state = if base == ModuleState::Idle && active_runs > 0 {
            ModuleState::Running
        } else {
            base
        };
        let mut out = vec![
            (
                "importer.diag.state".to_string(),
                state.as_str().to_string(),
            ),
            (
                "importer.diag.active_runs".to_string(),
                active_runs.to_string(),
            ),
            (
                "importer.diag.scheduler".to_string(),
                if runtime.is_some() {
                    "running"
                } else {
                    "stopped"
                }
                .to_string(),
            ),
        ];
        if let Some(rt) = runtime.as_ref() {
            out.push((
                "importer.diag.telegram".to_string(),
                rt.telegram_status.to_string(),
            ));
            out.push(("importer.diag.ai".to_string(), rt.ai_status.to_string()));
        }
        out
    }

    fn start<'a>(&'a self, ctx: &'a ModuleContext) -> ModuleFuture<'a> {
        Box::pin(async move {
            if self.base_state().is_active() {
                return Ok(()); // idempotent: never start twice
            }
            self.set_state(ModuleState::Starting);
            self.set_error(None);

            // Crash recovery: runs left 'running' by a previous process.
            match self.pool.acquire().await {
                Ok(mut conn) => match RunRepo::fail_stale_running(&mut conn).await {
                    Ok(count) if count > 0 => {
                        tracing::warn!(count, "marked stale import runs as interrupted");
                    }
                    Ok(_) => {}
                    Err(err) => {
                        tracing::warn!(%err, "stale run recovery failed");
                    }
                },
                Err(err) => {
                    tracing::warn!(%err, "stale run recovery skipped");
                }
            }

            // Source client: missing configuration is not a failure.
            let (source, telegram_status) = match self.connect_telegram().await {
                Ok(Some(source)) => (Some(source), "connected"),
                Ok(None) => {
                    #[cfg(feature = "importer-telegram")]
                    let status = "not_configured";
                    #[cfg(not(feature = "importer-telegram"))]
                    let status = "not_compiled";
                    (None, status)
                }
                Err(err) => {
                    let message = err.to_string();
                    self.set_error(Some(message.clone()));
                    self.set_state(ModuleState::Failed);
                    return Err(AppError::Internal(format!(
                        "importer telegram connect failed: {message}"
                    )));
                }
            };

            let ai_provider = self.build_ai_provider();
            let ai_status = if ai_provider.is_some() {
                "configured"
            } else {
                "not_configured"
            };

            let uploader = Arc::new(uploader::TelersUploader::new(Arc::new(ctx.bot.clone())));
            let mut pipeline = Pipeline::new(
                self.pool.clone(),
                self.config.owner_id,
                uploader,
                ai_provider,
            )
            // Local reserve copies of imported originals under
            // DATA_DIR/importer/files (Telegram stays the only delivery).
            .with_backup(LocalBackup::new(&self.config.data_dir));
            if let Some(source) = &source {
                pipeline = pipeline.with_source(source.kind(), source.clone());
            }
            let controller = Arc::new(RunController::new(
                Arc::new(pipeline),
                Arc::new(RunRegistry::new(runner::DEFAULT_MAX_CONCURRENT_RUNS)),
            ));
            let scheduler_cancel = CancellationToken::new();
            let scheduler_handle = Scheduler::new(
                self.pool.clone(),
                controller.clone(),
                scheduler_cancel.clone(),
            )
            .spawn();

            *self.runtime.lock().unwrap_or_else(|e| e.into_inner()) = Some(Runtime {
                controller: controller.clone(),
                scheduler_cancel,
                scheduler_handle,
                source,
                telegram_status,
                ai_status,
            });
            self.set_state(ModuleState::Idle);

            // Automatic resume (RunTrigger::Startup): enabled sources with
            // unprocessed items (pending, or failed with attempts left)
            // continue right away instead of waiting for a manual or
            // scheduled trigger after a restart.
            match self.pool.acquire().await {
                Ok(mut conn) => {
                    let sources = SourceRepo::list(&mut conn, true).await.unwrap_or_default();
                    for source in sources {
                        let unprocessed = ItemRepo::min_unprocessed_message_id(
                            &mut conn,
                            source.id,
                            MAX_ITEM_ATTEMPTS,
                        )
                        .await
                        .ok()
                        .flatten();
                        if unprocessed.is_some()
                            && let Err(err) = controller.start_run(source.id, RunTrigger::Startup)
                        {
                            tracing::warn!(
                                source_id = source.id,
                                %err,
                                "startup import launch failed"
                            );
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(%err, "startup resume check skipped");
                }
            }

            tracing::info!(
                telegram = telegram_status,
                ai = ai_status,
                "importer module started"
            );
            Ok(())
        })
    }

    fn stop<'a>(&'a self) -> ModuleFuture<'a> {
        Box::pin(async move {
            if self.base_state() == ModuleState::Disabled {
                return Ok(());
            }
            self.set_state(ModuleState::Stopping);
            let runtime = self
                .runtime
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(mut runtime) = runtime {
                // 1. No new scheduled runs: cancel, abort and WAIT for the
                //    scheduler task to actually terminate, so no scheduled
                //    start can land after stop_all has drained the registry.
                runtime.scheduler_cancel.cancel();
                runtime.scheduler_handle.abort();
                let _ = (&mut runtime.scheduler_handle).await;
                // 2. Cancel in-flight runs (grace, then abort; stop_all waits
                //    for each task's actual termination).
                let stopped = runtime.controller.stop_all().await;
                if stopped > 0 {
                    tracing::info!(stopped, "importer runs cancelled by module stop");
                }
                // 3. Dropping the runtime drops the source client: the
                //    MTProto runner aborts and the session flushes.
                drop(runtime);
            }
            self.set_state(ModuleState::Disabled);
            tracing::info!("importer module stopped");
            Ok(())
        })
    }

    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }
}

/// Fallible constructor helper for the services layer.
pub fn require_started(module: &ImporterModule) -> Result<()> {
    if module.state().is_active() {
        Ok(())
    } else {
        Err(AppError::conflict("importer module is not running"))
    }
}
