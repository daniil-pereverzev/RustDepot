//! Module manager: registration, persisted enablement, lifecycle orchestration
//! and error isolation (AGENTS.md §5.10).
//!
//! Guarantees:
//! - enable/disable of one module is serialized per module (a double click or
//!   two concurrent admins can never start a module twice);
//! - a module that fails or panics on start/stop is recorded as `Failed` and
//!   never prevents other modules or the bot itself from running;
//! - `stop_all` runs on shutdown regardless of persisted flags, so no module
//!   task outlives the bot;
//! - the persisted flag (`settings` key `module.<id>.enabled`) is the desired
//!   state and survives restarts; absence means disabled (opt-in by default).

use std::any::Any;
use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, RwLock};

use futures::FutureExt;
use sqlx::SqlitePool;

use crate::error::{AppError, Result};
use crate::modules::{Module, ModuleContext, ModuleState, ModuleStatus};
use crate::services;

pub struct ModuleManager {
    pool: SqlitePool,
    modules: RwLock<Vec<Arc<dyn Module>>>,
    /// Per-module lifecycle serialization (enable/disable/start/stop).
    lifecycle_locks: Mutex<HashMap<&'static str, Arc<tokio::sync::Mutex<()>>>>,
    /// Errors recorded by the manager itself (start/stop failures, panics).
    errors: RwLock<HashMap<&'static str, String>>,
}

impl ModuleManager {
    pub fn new(pool: SqlitePool) -> Self {
        Self {
            pool,
            modules: RwLock::new(Vec::new()),
            lifecycle_locks: Mutex::new(HashMap::new()),
            errors: RwLock::new(HashMap::new()),
        }
    }

    /// Register a module. Registration order is the display order.
    pub fn register(&self, module: Arc<dyn Module>) {
        let id = module.descriptor().id;
        let mut modules = self.modules.write().unwrap_or_else(|err| err.into_inner());
        if modules.iter().any(|m| m.descriptor().id == id) {
            tracing::warn!(module = id, "duplicate module registration ignored");
            return;
        }
        modules.push(module);
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn Module>> {
        self.modules
            .read()
            .unwrap_or_else(|err| err.into_inner())
            .iter()
            .find(|m| m.descriptor().id == id)
            .cloned()
    }

    /// Typed access to a registered module (admin/services layer).
    pub fn get_typed<T: Send + Sync + 'static>(&self, id: &str) -> Option<Arc<T>> {
        self.get(id).and_then(|m| m.into_any().downcast::<T>().ok())
    }

    pub fn ids(&self) -> Vec<&'static str> {
        self.modules
            .read()
            .unwrap_or_else(|err| err.into_inner())
            .iter()
            .map(|m| m.descriptor().id)
            .collect()
    }

    fn lifecycle_lock(&self, id: &'static str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self
            .lifecycle_locks
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        locks
            .entry(id)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    fn record_error(&self, id: &'static str, message: String) {
        self.errors
            .write()
            .unwrap_or_else(|err| err.into_inner())
            .insert(id, message);
    }

    fn clear_error(&self, id: &'static str) {
        self.errors
            .write()
            .unwrap_or_else(|err| err.into_inner())
            .remove(id);
    }

    fn manager_error(&self, id: &str) -> Option<String> {
        self.errors
            .read()
            .unwrap_or_else(|err| err.into_inner())
            .get(id)
            .cloned()
    }

    /// Persisted desired state of a module (absent setting = disabled).
    pub async fn is_enabled(&self, id: &str) -> bool {
        services::settings::module_enabled(&self.pool, id).await
    }

    /// Enable a module: persist the desired state, then start it.
    ///
    /// The flag write and the lifecycle transition happen under ONE hold of
    /// the per-module lock, so a concurrent enable/disable can never leave
    /// the persisted flag diverging from the actual module state.
    /// Starting an already-active module is a no-op (no duplicate tasks).
    /// A start failure is returned to the caller AND recorded; the persisted
    /// flag stays enabled so a restart retries (the admin sees `Failed`).
    pub async fn enable(&self, id: &str, ctx: &ModuleContext) -> Result<()> {
        let module = self
            .get(id)
            .ok_or_else(|| AppError::not_found(format!("module {id}")))?;
        let module_id = module.descriptor().id;
        let lock = self.lifecycle_lock(module_id);
        let _guard = lock.lock().await;
        services::settings::set_module_enabled(&self.pool, module_id, true).await?;
        self.start_locked(module, ctx).await
    }

    /// Disable a module: persist the desired state, then stop it — both
    /// under one hold of the per-module lock (see [`Self::enable`]).
    /// Settings and progress are kept; only runtime resources are released.
    pub async fn disable(&self, id: &str) -> Result<()> {
        let module = self
            .get(id)
            .ok_or_else(|| AppError::not_found(format!("module {id}")))?;
        let module_id = module.descriptor().id;
        let lock = self.lifecycle_lock(module_id);
        let _guard = lock.lock().await;
        services::settings::set_module_enabled(&self.pool, module_id, false).await?;
        self.stop_locked(module).await
    }

    /// Start every module whose persisted flag is enabled. Errors are
    /// isolated: one failing module never blocks the others or the bot.
    /// The flag is re-checked INSIDE the per-module lock so a concurrent
    /// disable cannot be overtaken by an autostart.
    pub async fn start_all(&self, ctx: &ModuleContext) {
        let modules: Vec<Arc<dyn Module>> = self
            .modules
            .read()
            .unwrap_or_else(|err| err.into_inner())
            .clone();
        for module in modules {
            let id = module.descriptor().id;
            let lock = self.lifecycle_lock(id);
            let _guard = lock.lock().await;
            if !self.is_enabled(id).await {
                continue;
            }
            if let Err(err) = self.start_locked(module, ctx).await {
                tracing::error!(module = id, %err, "module autostart failed; continuing");
            }
        }
    }

    /// Stop every active module (shutdown path). Persisted flags are left
    /// untouched so the next boot restores the desired state.
    pub async fn stop_all(&self) {
        let modules: Vec<Arc<dyn Module>> = self
            .modules
            .read()
            .unwrap_or_else(|err| err.into_inner())
            .clone();
        for module in modules {
            let id = module.descriptor().id;
            let lock = self.lifecycle_lock(id);
            let _guard = lock.lock().await;
            if let Err(err) = self.stop_locked(module).await {
                tracing::error!(module = id, %err, "module stop failed during shutdown");
            }
        }
    }

    /// Start one module. The caller MUST hold the per-module lifecycle lock.
    async fn start_locked(&self, module: Arc<dyn Module>, ctx: &ModuleContext) -> Result<()> {
        let id = module.descriptor().id;
        if module.state().is_active() {
            // Already running: never start twice (no duplicate tasks/clients).
            return Ok(());
        }
        tracing::info!(module = id, "starting module");
        let outcome = AssertUnwindSafe(module.start(ctx)).catch_unwind().await;
        self.finish_lifecycle(id, outcome, "start")
    }

    /// Stop one module. The caller MUST hold the per-module lifecycle lock.
    async fn stop_locked(&self, module: Arc<dyn Module>) -> Result<()> {
        let id = module.descriptor().id;
        if module.state() == ModuleState::Disabled {
            return Ok(());
        }
        tracing::info!(module = id, "stopping module");
        let outcome = AssertUnwindSafe(module.stop()).catch_unwind().await;
        self.finish_lifecycle(id, outcome, "stop")
    }

    /// Convert a caught lifecycle outcome into a result, recording failures.
    fn finish_lifecycle(
        &self,
        id: &'static str,
        outcome: std::result::Result<Result<()>, Box<dyn Any + Send>>,
        op: &str,
    ) -> Result<()> {
        match outcome {
            Ok(Ok(())) => {
                self.clear_error(id);
                Ok(())
            }
            Ok(Err(err)) => {
                tracing::error!(module = id, %err, "module {op} failed");
                self.record_error(id, err.to_string());
                Err(err)
            }
            Err(panic) => {
                let message = panic_message(panic);
                tracing::error!(module = id, %message, "module panicked during {op}");
                self.record_error(id, format!("panic during {op}: {message}"));
                Err(AppError::Internal(format!(
                    "module {id} panicked during {op}: {message}"
                )))
            }
        }
    }

    /// Snapshot of all registered modules for the admin panel.
    pub async fn statuses(&self) -> Vec<ModuleStatus> {
        let modules: Vec<Arc<dyn Module>> = self
            .modules
            .read()
            .unwrap_or_else(|err| err.into_inner())
            .clone();
        let mut out = Vec::with_capacity(modules.len());
        for module in modules {
            let id = module.descriptor().id;
            let enabled = self.is_enabled(id).await;
            let last_error = module.last_error().or_else(|| self.manager_error(id));
            out.push(ModuleStatus {
                descriptor: module.descriptor(),
                state: module.state(),
                enabled,
                last_error,
                diagnostics: module.diagnostics(),
            });
        }
        out
    }
}

fn panic_message(panic: Box<dyn Any + Send>) -> String {
    if let Some(s) = panic.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = panic.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::{ModuleDescriptor, ModuleFuture};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct TestModule {
        id: &'static str,
        state: Mutex<ModuleState>,
        starts: AtomicUsize,
        stops: AtomicUsize,
        fail_start: AtomicBool,
        panic_start: AtomicBool,
        /// Test hook: start blocks on this notify after entering Starting.
        block_start: Mutex<Option<Arc<tokio::sync::Notify>>>,
        error: Mutex<Option<String>>,
    }

    impl TestModule {
        fn new(id: &'static str) -> Self {
            Self {
                id,
                state: Mutex::new(ModuleState::Disabled),
                starts: AtomicUsize::new(0),
                stops: AtomicUsize::new(0),
                fail_start: AtomicBool::new(false),
                panic_start: AtomicBool::new(false),
                block_start: Mutex::new(None),
                error: Mutex::new(None),
            }
        }

        fn set_state(&self, state: ModuleState) {
            *self.state.lock().unwrap_or_else(|e| e.into_inner()) = state;
        }
    }

    impl Module for TestModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: self.id,
                name_key: "admin.modules.test",
                description_key: "admin.modules.test_desc",
                owner_only: false,
            }
        }

        fn state(&self) -> ModuleState {
            *self.state.lock().unwrap_or_else(|e| e.into_inner())
        }

        fn last_error(&self) -> Option<String> {
            self.error.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }

        fn start<'a>(&'a self, _ctx: &'a ModuleContext) -> ModuleFuture<'a> {
            Box::pin(async move {
                self.set_state(ModuleState::Starting);
                self.starts.fetch_add(1, Ordering::SeqCst);
                let block = self.block_start.lock().unwrap().clone();
                if let Some(notify) = block {
                    notify.notified().await;
                }
                if self.panic_start.load(Ordering::SeqCst) {
                    panic!("boom");
                }
                if self.fail_start.load(Ordering::SeqCst) {
                    self.set_state(ModuleState::Failed);
                    *self.error.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some("start failed".to_string());
                    return Err(AppError::Internal("start failed".to_string()));
                }
                self.set_state(ModuleState::Idle);
                Ok(())
            })
        }

        fn stop<'a>(&'a self) -> ModuleFuture<'a> {
            Box::pin(async move {
                self.set_state(ModuleState::Stopping);
                self.stops.fetch_add(1, Ordering::SeqCst);
                self.set_state(ModuleState::Disabled);
                Ok(())
            })
        }

        fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
            self
        }
    }

    async fn setup() -> (tempfile::TempDir, SqlitePool, crate::config::Config) {
        let dir = tempfile::tempdir().expect("tempdir");
        let pool = crate::database::connect_path(&dir.path().join("test.db"))
            .await
            .expect("pool");
        crate::database::migrate(&pool).await.expect("migrate");
        let config = crate::config::Config {
            bot_token: "123456:test-token".to_string(),
            owner_id: 4242,
            data_dir: dir.path().to_path_buf(),
            default_locale: "en".to_string(),
            telegram_api_id: None,
            telegram_api_hash: None,
            mistral_api_key: None,
        };
        crate::database::seed(&pool, &config).await.expect("seed");
        (dir, pool, config)
    }

    fn ctx(pool: &SqlitePool, config: &crate::config::Config) -> ModuleContext {
        ModuleContext {
            pool: pool.clone(),
            config: Arc::new(config.clone()),
            bot: telers::Bot::new(config.bot_token.clone()),
        }
    }

    #[tokio::test]
    async fn enable_starts_module_and_persists_flag() {
        let (_dir, pool, config) = setup().await;
        let manager = ModuleManager::new(pool.clone());
        let module = Arc::new(TestModule::new("test"));
        manager.register(module.clone());

        manager.enable("test", &ctx(&pool, &config)).await.unwrap();
        assert_eq!(module.starts.load(Ordering::SeqCst), 1);
        assert_eq!(module.state(), ModuleState::Idle);
        assert!(manager.is_enabled("test").await);

        // The flag survives a manager re-creation (restart).
        let restarted = ModuleManager::new(pool.clone());
        assert!(restarted.is_enabled("test").await);
    }

    #[tokio::test]
    async fn repeated_enable_never_starts_twice() {
        let (_dir, pool, config) = setup().await;
        let manager = ModuleManager::new(pool.clone());
        let module = Arc::new(TestModule::new("test"));
        manager.register(module.clone());
        let ctx = ctx(&pool, &config);

        manager.enable("test", &ctx).await.unwrap();
        manager.enable("test", &ctx).await.unwrap();
        // Concurrent enables are serialized by the per-module lock.
        let (r1, r2) = tokio::join!(manager.enable("test", &ctx), manager.enable("test", &ctx));
        r1.unwrap();
        r2.unwrap();
        assert_eq!(module.starts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn disable_stops_module_and_clears_flag() {
        let (_dir, pool, config) = setup().await;
        let manager = ModuleManager::new(pool.clone());
        let module = Arc::new(TestModule::new("test"));
        manager.register(module.clone());

        manager.enable("test", &ctx(&pool, &config)).await.unwrap();
        manager.disable("test").await.unwrap();
        assert_eq!(module.stops.load(Ordering::SeqCst), 1);
        assert_eq!(module.state(), ModuleState::Disabled);
        assert!(!manager.is_enabled("test").await);

        // Disabling an already-disabled module is a no-op.
        manager.disable("test").await.unwrap();
        assert_eq!(module.stops.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn start_all_only_starts_enabled_modules() {
        let (_dir, pool, config) = setup().await;
        let manager = ModuleManager::new(pool.clone());
        let a = Arc::new(TestModule::new("aaa"));
        let b = Arc::new(TestModule::new("bbb"));
        manager.register(a.clone());
        manager.register(b.clone());
        services::settings::set_module_enabled(&pool, "aaa", true)
            .await
            .unwrap();

        manager.start_all(&ctx(&pool, &config)).await;
        assert_eq!(a.starts.load(Ordering::SeqCst), 1);
        assert_eq!(b.starts.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn failing_module_is_isolated() {
        let (_dir, pool, config) = setup().await;
        let manager = ModuleManager::new(pool.clone());
        let bad = Arc::new(TestModule::new("bad"));
        bad.fail_start.store(true, Ordering::SeqCst);
        let good = Arc::new(TestModule::new("good"));
        manager.register(bad.clone());
        manager.register(good.clone());
        services::settings::set_module_enabled(&pool, "bad", true)
            .await
            .unwrap();
        services::settings::set_module_enabled(&pool, "good", true)
            .await
            .unwrap();

        manager.start_all(&ctx(&pool, &config)).await;
        assert_eq!(bad.state(), ModuleState::Failed);
        assert_eq!(good.state(), ModuleState::Idle);

        let statuses = manager.statuses().await;
        let bad_status = statuses.iter().find(|s| s.descriptor.id == "bad").unwrap();
        assert!(bad_status.enabled, "desired state stays enabled");
        assert!(bad_status.last_error.is_some());
        let good_status = statuses.iter().find(|s| s.descriptor.id == "good").unwrap();
        assert!(good_status.last_error.is_none());
    }

    #[tokio::test]
    async fn panicking_module_is_isolated() {
        let (_dir, pool, config) = setup().await;
        let manager = ModuleManager::new(pool.clone());
        let bad = Arc::new(TestModule::new("bad"));
        bad.panic_start.store(true, Ordering::SeqCst);
        manager.register(bad.clone());

        let err = manager
            .enable("bad", &ctx(&pool, &config))
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Internal(_)));
        let statuses = manager.statuses().await;
        assert!(
            statuses[0]
                .last_error
                .as_deref()
                .unwrap_or("")
                .contains("panic")
        );
        // The manager stays usable afterwards.
        assert!(manager.get("bad").is_some());
    }

    #[tokio::test]
    async fn stop_all_stops_everything_and_preserves_flags() {
        let (_dir, pool, config) = setup().await;
        let manager = ModuleManager::new(pool.clone());
        let a = Arc::new(TestModule::new("aaa"));
        manager.register(a.clone());
        let ctx = ctx(&pool, &config);

        manager.enable("aaa", &ctx).await.unwrap();
        manager.stop_all().await;
        assert_eq!(a.state(), ModuleState::Disabled);
        assert_eq!(a.stops.load(Ordering::SeqCst), 1);
        assert!(
            manager.is_enabled("aaa").await,
            "flag preserved for next boot"
        );

        // Next boot restarts the module from the persisted flag.
        manager.start_all(&ctx).await;
        assert_eq!(a.starts.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn unknown_module_is_not_found() {
        let (_dir, pool, config) = setup().await;
        let manager = ModuleManager::new(pool.clone());
        let err = manager
            .enable("nope", &ctx(&pool, &config))
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::NotFound(_)));
        assert!(manager.disable("nope").await.is_err());
    }

    #[tokio::test]
    async fn typed_downcast_works() {
        let (_dir, pool, _config) = setup().await;
        let manager = ModuleManager::new(pool.clone());
        manager.register(Arc::new(TestModule::new("test")));
        let typed = manager.get_typed::<TestModule>("test");
        assert!(typed.is_some());
        assert_eq!(typed.unwrap().id, "test");
        assert!(manager.get_typed::<TestModule>("missing").is_none());
    }

    #[test]
    fn module_state_helpers() {
        assert!(ModuleState::Starting.is_active());
        assert!(ModuleState::Idle.is_active());
        assert!(ModuleState::Running.is_active());
        assert!(!ModuleState::Disabled.is_active());
        assert!(!ModuleState::Failed.is_active());
        assert!(!ModuleState::Stopping.is_active());
        assert_eq!(ModuleState::Failed.as_str(), "failed");
        let raw = serde_json::to_string(&ModuleState::Running).unwrap();
        assert_eq!(raw, "\"running\"");
        assert_eq!(
            serde_json::from_str::<ModuleState>("\"idle\"").unwrap(),
            ModuleState::Idle
        );
    }

    /// F5 regression: the persisted enablement flag and the actual lifecycle
    /// transition must change atomically under the per-module lock. While an
    /// enable holds the lock inside a blocked start, a concurrent disable
    /// must not be able to flip the persisted flag (the old code wrote the
    /// flag before taking the lock, so the flag could say "disabled" while
    /// the module was starting — and the reverse interleaving could leave
    /// the flag enabled with the module stopped).
    #[tokio::test]
    async fn concurrent_enable_disable_keeps_flag_and_state_consistent() {
        let (_dir, pool, config) = setup().await;
        let manager = Arc::new(ModuleManager::new(pool.clone()));
        let module = Arc::new(TestModule::new("test"));
        let notify = Arc::new(tokio::sync::Notify::new());
        *module.block_start.lock().unwrap() = Some(notify.clone());
        manager.register(module.clone());

        // Enable: writes the flag and starts the module under one lock hold;
        // start blocks until the test releases it.
        let m1 = manager.clone();
        let ctx1 = ctx(&pool, &config);
        let enable = tokio::spawn(async move { m1.enable("test", &ctx1).await });
        for _ in 0..100 {
            if module.state() == ModuleState::Starting {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(module.state(), ModuleState::Starting);

        // Disable runs concurrently: it must block on the lock BEFORE
        // touching the persisted flag.
        let m2 = manager.clone();
        let disable = tokio::spawn(async move { m2.disable("test").await });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            manager.is_enabled("test").await,
            "persisted flag must not diverge while the lifecycle lock is held"
        );

        // Release the start; both operations complete in lock order and the
        // final flag agrees with the final state.
        notify.notify_one();
        enable.await.unwrap().unwrap();
        disable.await.unwrap().unwrap();
        assert!(!manager.is_enabled("test").await);
        assert_eq!(module.state(), ModuleState::Disabled);
        assert_eq!(module.starts.load(Ordering::SeqCst), 1);
        assert_eq!(module.stops.load(Ordering::SeqCst), 1);
    }
}
