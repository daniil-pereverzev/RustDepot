//! Optional module subsystem (AGENTS.md §5.10).
//!
//! RustDepot core stays a modular monolith; optional features (the Importer
//! being the first) live behind a uniform lifecycle contract so they can be
//! enabled, disabled, diagnosed and stopped without destabilizing the bot.
//!
//! Rules:
//! - modules are compiled in statically (no dynamic library loading);
//! - a module may depend on `services`, `database`, `domain`, `config` and
//!   external client crates, but never on `bot::handlers` (the bot layer
//!   depends on `modules`, not the other way around);
//! - SQL stays in `database::repositories`, catalog business rules stay in
//!   `services`; a module orchestrates them;
//! - a failing or panicking module must never take the bot down: the manager
//!   isolates errors and records them for the admin panel.

pub mod manager;
pub mod registry;

#[cfg(feature = "importer")]
pub mod importer;

use std::any::Any;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use sqlx::SqlitePool;
use telers::Bot;

use crate::config::Config;
use crate::error::Result;

/// Boxed future used by the object-safe [`Module`] contract.
pub type ModuleFuture<'a> = Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;

/// Lifecycle state of a module. Persisted enablement is separate: a module
/// can be enabled (wanted) while being `Failed` (could not start).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleState {
    /// Not running; no tasks, no clients, no scheduled runs.
    Disabled,
    /// `start()` is in progress.
    Starting,
    /// Started and waiting (no active work right now).
    Idle,
    /// Started with active work (e.g. an import run in progress).
    Running,
    /// `stop()` is in progress.
    Stopping,
    /// Start or runtime failure; see `last_error`.
    Failed,
}

impl ModuleState {
    pub fn as_str(self) -> &'static str {
        match self {
            ModuleState::Disabled => "disabled",
            ModuleState::Starting => "starting",
            ModuleState::Idle => "idle",
            ModuleState::Running => "running",
            ModuleState::Stopping => "stopping",
            ModuleState::Failed => "failed",
        }
    }

    /// States in which the module holds resources and must not be started again.
    pub fn is_active(self) -> bool {
        matches!(
            self,
            ModuleState::Starting | ModuleState::Idle | ModuleState::Running
        )
    }
}

/// Static description of a module, shown in the admin panel.
#[derive(Debug, Clone, Copy)]
pub struct ModuleDescriptor {
    /// Stable identifier, e.g. `importer`. Used in settings keys and callbacks.
    pub id: &'static str,
    /// Localization key of the display name.
    pub name_key: &'static str,
    /// Localization key of the description.
    pub description_key: &'static str,
    /// Whether managing this module requires the owner role.
    pub owner_only: bool,
}

/// Everything a module receives when it is started.
#[derive(Clone)]
pub struct ModuleContext {
    pub pool: SqlitePool,
    pub config: Arc<Config>,
    /// Bot API client. Modules that must produce bot-usable `file_id` values
    /// (e.g. re-uploading imported attachments) use this; it is never used to
    /// bypass module authorization rules.
    pub bot: Bot,
}

/// A renderable snapshot of one module for the admin panel.
#[derive(Debug, Clone)]
pub struct ModuleStatus {
    pub descriptor: ModuleDescriptor,
    pub state: ModuleState,
    /// Persisted desired state (survives restarts).
    pub enabled: bool,
    pub last_error: Option<String>,
    /// Free-form key/value diagnostics (localization key, rendered value).
    pub diagnostics: Vec<(String, String)>,
}

/// The uniform lifecycle contract every optional module implements.
///
/// Contract for implementors:
/// - `start` is idempotent: calling it while active must be a no-op, never a
///   source of duplicate background tasks. The manager also guards this.
/// - `start` moves the state `Disabled/Failed → Starting → Idle/Running` and,
///   on failure, leaves the state `Failed` with a human-readable `last_error`.
/// - `stop` moves any state to `Stopping → Disabled` and must release
///   everything the module owns: background tasks, network clients, scheduled
///   runs, in-flight work (via cancellation). Settings and progress persist.
/// - `state`, `last_error` and `diagnostics` must be cheap and lock-safe:
///   they are called from request handlers.
pub trait Module: Send + Sync {
    fn descriptor(&self) -> ModuleDescriptor;
    fn state(&self) -> ModuleState;

    /// Module-specific error details (e.g. a revoked session), if any.
    fn last_error(&self) -> Option<String> {
        None
    }

    /// Cheap key/value diagnostics for the admin panel.
    fn diagnostics(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    fn start<'a>(&'a self, ctx: &'a ModuleContext) -> ModuleFuture<'a>;
    fn stop<'a>(&'a self) -> ModuleFuture<'a>;

    /// Downcast support for typed access by the admin/services layer.
    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync>;
}
