//! Domain models: pure data, no SQL, no Telegram types, no I/O.

pub mod importer;
mod models;
pub mod settings;

pub use models::*;
