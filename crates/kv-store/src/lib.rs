//! A multi-version key-value store on object storage with InnoDB's locking, for roll mysql
//! (docs/databases/README.md).
//!
//! - One [`Store`] a process, over the node's [`tenant_log::Log`]. A [`Db`] is one open
//!   database: this node is its only owner, so locks live in memory. Open databases have no
//!   task or timer unless a transaction is open or something is being written out.
//! - A [`Tx`] reads a snapshot, or the newest rows with locks, and keeps its changes to itself
//!   until [`Tx::commit`] returns: then they are in object storage. Plain reads see commits that
//!   are, and those their own transaction was let to by a lock. A transaction that depends on a
//!   commit still on its way is only answered at its end ([`Tx::commit`], [`Tx::rollback`],
//!   [`Error::Deadlock`]) when that is stored.
//! - Every future may be dropped at any await (KILL QUERY): the transaction stays usable, and
//!   the statement is undone with [`Tx::rollback_to`]. A dropped [`Tx`] is rolled back.
//!
//! How a statement uses it:
//!
//! ```text
//! let sp = tx.statement();                       a new snapshot at READ COMMITTED
//! tx.lock_table(t, TableLock::IntentionExclusive).await?;
//! match tx.insert(&primary, key, row, lock).await? { Yes, Duplicate(old) => 1062 }
//! on an error: tx.rollback_to(sp)                (after Deadlock or Ended there is no transaction)
//! ```

mod api;
mod cache;
mod codec;
mod db;
#[cfg(test)]
mod formats;
mod freeing;
mod locks;
mod mem;
mod merge;
mod room;
mod table;
mod tree;
mod tx;
mod unflushed;
mod work;
mod writes;

pub use api::*;
pub use codec::Pieces;
pub use cache::CacheStats;
pub use room::{Aside, Ends, Grow, Reads, Wanted};
pub use db::{Counter, Db, Deleted, Store, StoreStats};
pub use tx::{Cursor, InUse, LockCursor, Tx};

use bytes::Bytes;
use std::sync::Arc;
use std::time::Duration;
