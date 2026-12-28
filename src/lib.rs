//! RustDepot library crate: all application logic lives here so integration
//! tests can exercise it. The binary in `main.rs` is a thin wrapper.

pub mod bot;
pub mod config;
pub mod database;
pub mod domain;
pub mod error;
pub mod localization;
pub mod modules;
pub mod services;
