//! roll mysql's engine: catalog, binder, planner, executor, DDL, information_schema
//! (docs/databases/README.md).
//!
//! ```text
//!   Session::execute(text, sink)
//!     mysql-parser ─▶ bind (names, types, privileges) ─▶ plan (indexes, joins) ─▶ exec ─▶ Sink
//!                          │ catalog                        │ statistics            │ kv-store
//! ```
//!
//! An [`Engine`] is one open database server of a tenant's: all of its schemas. A [`Session`] is one
//! connection. Behaviour comes from the reference manual and from asking a real 8.4.13 server.

#[cfg(test)]
extern crate self as mysql_engine;

#[cfg(test)]
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

mod access;
mod alter;
mod api;
mod bind;
mod bounds;
mod catalog;
mod ddl;
mod definitions;
mod digits;
mod dml;
mod engine;
mod error;
mod exec;
mod explain;
mod family;
#[cfg(test)]
mod formats;
mod fulltext;
mod info;
mod json;
mod kept;
mod listed;
mod load;
mod names;
mod old;
mod online;
mod partitions;
mod processes;
mod plan;
mod planner;
mod programs;
mod rows;
mod session;
mod show;
mod statement;
mod status;
mod table_locks;
mod temporary;
mod typing;
mod upkeep;
mod userlocks;
mod vars;
mod views;
mod walk;

pub use access::account::{Before, Directory, LoginRecord, Managed, ROLL, Verifier};
pub use api::{
    Access, Asleep, Awake, Change, ClientOptions, Column, ColumnFlags, Done, Killer, Login, Param, Prepared, Sink, Status, Sure,
};
#[cfg(debug_assertions)]
#[doc(hidden)]
pub use bounds::DOUBLES;
pub use engine::{Engine, Options};
pub use exec::work::{Work, WorkOptions};
pub use kept::Room;
pub use processes::{Process, Sleepers};
pub use session::Session;

/// What `SELECT VERSION()` and the handshake say.
pub const VERSION: &str = "8.4.13";

/// What a statement waits for, as the process list says it, where that is counted by itself too ([`budget::cores::Took`]).
const MEMORY: &str = "Waiting for memory";
const TURN: &str = "Waiting for its turn";
