//! Repositories: SQL data access only. Business rules live in `services`.
//! Every function takes a connection so the service layer can compose
//! several calls inside one transaction.

pub mod audit;
pub mod categories;
pub mod dialogs;
pub mod emoji;
pub mod importer;
pub mod materials;
pub mod settings;
pub mod stats;
pub mod statuses;
pub mod users;
