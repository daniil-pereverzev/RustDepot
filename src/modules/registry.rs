//! Registry: builds the module manager with all compiled-in modules.
//!
//! Modules are registered statically (no dynamic loading). Modules whose
//! Cargo feature is disabled are simply absent from the registry; the admin
//! panel renders only what is compiled in.

use std::sync::Arc;

use sqlx::SqlitePool;

use crate::config::Config;
use crate::modules::manager::ModuleManager;

/// Build the manager and register every compiled-in module.
pub fn build(pool: SqlitePool, config: &Config) -> Arc<ModuleManager> {
    let manager = Arc::new(ModuleManager::new(pool.clone()));
    register_builtin(&manager, &pool, config);
    manager
}

fn register_builtin(manager: &Arc<ModuleManager>, pool: &SqlitePool, config: &Config) {
    #[cfg(feature = "importer")]
    {
        let importer = crate::modules::importer::ImporterModule::new(pool.clone(), config);
        manager.register(importer);
    }
    #[cfg(not(feature = "importer"))]
    {
        let _ = (manager, pool, config);
    }
}
