//! Importer module: imports catalog materials from external sources
//! (first: Telegram via a dedicated MTProto user client) through a unified
//! pipeline of sources → parsers → providers → attachments → storage.
//!
//! The module is disabled by default (persisted flag `module.importer.enabled`
//! absent) and costs nothing at runtime while disabled: no tasks, no clients,
//! no scheduled runs. See `docs/importer.md` for the full guide.

use std::any::Any;
use std::sync::{Arc, Mutex};

use sqlx::SqlitePool;

use crate::config::Config;
use crate::error::Result;
use crate::modules::{Module, ModuleContext, ModuleDescriptor, ModuleFuture, ModuleState};

pub mod attachments;
#[cfg(feature = "importer-telegram")]
pub mod auth_cli;
pub mod parsers;
pub mod providers;
pub mod sources;

/// The Importer module. Cloneable handle: the manager, the admin handlers and
/// the services layer all share one instance.
pub struct ImporterModule {
    pool: SqlitePool,
    config: Arc<Config>,
    state: Mutex<ModuleState>,
    last_error: Mutex<Option<String>>,
}

impl ImporterModule {
    pub fn new(pool: SqlitePool, config: &Config) -> Arc<Self> {
        Arc::new(Self {
            pool,
            config: Arc::new(config.clone()),
            state: Mutex::new(ModuleState::Disabled),
            last_error: Mutex::new(None),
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

    /// Pool access for the services layer (source CRUD, stats).
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub fn config(&self) -> &Arc<Config> {
        &self.config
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
        *self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn last_error(&self) -> Option<String> {
        self.last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn start<'a>(&'a self, _ctx: &'a ModuleContext) -> ModuleFuture<'a> {
        Box::pin(async move {
            self.set_state(ModuleState::Starting);
            // Sources, parsers, scheduler and clients are wired in the
            // importer stages; the lifecycle itself is already fully valid:
            // enabling starts nothing duplicate, disabling releases all.
            self.set_error(None);
            self.set_state(ModuleState::Idle);
            tracing::info!("importer module started");
            Ok(())
        })
    }

    fn stop<'a>(&'a self) -> ModuleFuture<'a> {
        Box::pin(async move {
            self.set_state(ModuleState::Stopping);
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
        Err(crate::error::AppError::conflict(
            "importer module is not running",
        ))
    }
}
