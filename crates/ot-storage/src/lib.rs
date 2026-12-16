//! Local SQLite persistence, backup/restore, OPML support, and FreeTube `.db` migration.

pub mod error;
pub mod nedb_import;
pub mod opml;
pub mod schema;
pub mod store;

pub use error::{Result, StorageError};
pub use store::{OpenTubeBackup, OpenTubeStore};
