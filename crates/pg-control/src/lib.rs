//! Serverless Postgres control plane.
//!
//! Projects own branches; each branch has a data directory and a read-write endpoint whose
//! compute is started on the first connection, resized live by CPU load, and stopped when idle.

pub mod api;
pub mod cluster;
pub mod compute;
pub mod config;
pub mod control;
pub mod driver;
pub mod engine;
mod forks;
pub mod history;
pub mod ids;
mod insights;
pub mod reconciler;
pub mod roles;
mod schema;
pub mod store;
pub mod subscriptions;

pub use config::Config;
pub use control::{Control, DecoyLogin, DecoyRole, Egress, SqlAs};
