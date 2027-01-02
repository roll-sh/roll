//! roll's Postgres-compatible database engine. See DESIGN.md.

// Row tuples and executor entry points carry many parts by nature.
#![allow(clippy::type_complexity, clippy::too_many_arguments)]

pub mod auth;
pub mod autovacuum;
pub mod catalog;
pub mod engine;
pub mod ext;
pub mod error;
pub mod error_location;
pub mod hba;
pub mod exec;
pub mod largeobj;
pub mod lastnet;
pub mod notify;
pub mod plpgsql;
pub mod published;
pub mod remote;
pub mod repl;
pub mod server;
pub mod scoped;
pub mod server_files;
pub mod sysconf;
pub mod log;
pub mod lru;
pub mod configuration;
pub mod counter;
pub mod server_programs;
pub mod session;
pub mod sort;
pub mod sql;
pub mod stack;
pub mod storage;
pub mod txn;
pub mod types;

pub use error::{Error, Result};
