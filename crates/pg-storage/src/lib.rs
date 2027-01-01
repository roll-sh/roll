//! Bottomless storage for Postgres: object storage is the source of truth, local disk is a cache.

pub mod container_credentials;
pub mod lsn;
pub mod objects;
#[doc(hidden)]
pub mod pages;
pub mod receiver;
pub mod repl;

pub use lsn::Lsn;
pub use objects::{Highest, ObjectVersion, Objects, Passing, StorageConfig};
