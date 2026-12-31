//! Every error that goes to a client passes here, and those that say something about the node are counted: whoever
//! runs it hears of them by a metric (docs/databases/README.md, "What to watch"), not from customers. What a client raised itself
//! isn't one of them: `SIGNAL … SET MYSQL_ERRNO = 1105` would wake somebody.

use crate::engine::SqlError;
use mysql_proto::{Writer, response};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static NO_PLACE: AtomicU64 = AtomicU64::new(0);
static NO_MEMORY: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);

/// How often clients of this process were told so, since it started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Told {
    /// 1040: too many connections, of the database, its owner or the node, or too many logins at once.
    pub no_place: u64,
    /// 1041: no memory for a statement.
    pub no_memory: u64,
    /// 1105 and 1030: roll's own fault. The database or its users couldn't be read just now, storage failed under a statement, or what
    /// should never happen did.
    pub failed: u64,
}

pub fn told_so_far() -> Told {
    Told { no_place: NO_PLACE.load(Relaxed), no_memory: NO_MEMORY.load(Relaxed), failed: FAILED.load(Relaxed) }
}

/// `state`: whether the client is far enough to understand one.
pub(crate) fn tell(w: &mut Writer, e: &SqlError, state: bool) {
    match e.code {
        _ if e.own => {}
        1040 => _ = NO_PLACE.fetch_add(1, Relaxed),
        1041 => _ = NO_MEMORY.fetch_add(1, Relaxed),
        1030 | 1105 => _ = FAILED.fetch_add(1, Relaxed),
        _ => {}
    }
    w.packet(|o| response::error(o, e.code, state.then_some(&*e.state), &e.message));
}
