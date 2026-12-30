//! The memory that open transactions take, counted in the part of the node's that their database may have
//! (crate `budget`), as they take it.

use budget::{Full, Hold};
use futures::future::BoxFuture;
use std::sync::Arc;

/// An empty hold of the database's part: whoever opened it knows whose it is.
pub type Room = Arc<dyn Fn() -> Hold + Send + Sync>;

/// How a transaction's holds grow by so much, when its statement has a say in that: it may have memory kept for it.
#[derive(Clone)]
pub struct Grow(pub Arc<Grows>);

type Grows = dyn Fn(&mut Hold, usize) -> Result<(), Full> + Send + Sync;

impl std::fmt::Debug for Grow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Grow")
    }
}

/// Room for so many bytes of rows that are read, for as long as what it answers is there.
#[derive(Clone)]
pub struct Reads(pub Arc<Asks>);

type Asks = dyn Fn(usize) -> Result<Box<dyn Send + Sync>, Box<dyn std::error::Error + Send + Sync>> + Send + Sync;

impl std::fmt::Debug for Reads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Reads")
    }
}

/// Whether the statement that waits for a lock is to end: what this gives is there once it is, and is what it ends with.
#[derive(Clone)]
pub struct Ends(pub Arc<dyn Fn() -> BoxFuture<'static, Box<dyn std::error::Error + Send + Sync>> + Send + Sync>);

impl std::fmt::Debug for Ends {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ends")
    }
}

/// Whether somebody waits for what the transaction's session has besides its locks here: the names of its tables, for one.
#[derive(Clone)]
pub struct Wanted(pub Arc<dyn Fn() -> bool + Send + Sync>);

impl std::fmt::Debug for Wanted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Wanted")
    }
}

/// Does what the transaction has to do on a thread beside its statement's, once and there, and counts it: that is its owner's
/// time too.
#[derive(Clone)]
pub struct Aside(pub Arc<Does>);

type Does = dyn Fn(&mut dyn FnMut()) + Send + Sync;

impl std::fmt::Debug for Aside {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Aside")
    }
}

/// It is taken in steps of so much, so that most rows cost no look at the budget.
const STEP: usize = 64 << 10;

/// What one of them takes. Nothing is held for nothing.
#[derive(Default)]
pub struct Counted(Option<Hold>);

impl Counted {
    /// It takes `bytes` now. `true`: little is left for the database. An error if there is no room, and
    /// what was held is held still.
    pub fn grow(&mut self, room: Option<&Room>, by: Option<&Grow>, bytes: usize) -> Result<bool, Full> {
        let Some(room) = room else { return Ok(false) };
        let hold = self.0.get_or_insert_with(|| room());
        let has = hold.size();
        let more = |hold: &mut Hold, n: usize| match by {
            Some(g) => (g.0)(hold, n),
            None => hold.grow(n),
        };
        if bytes <= has {
            return Ok(false);
        }
        if more(hold, bytes.next_multiple_of(STEP) - has).is_ok() {
            return Ok(hold.is_short());
        }
        more(hold, bytes - has).map(|()| true)
    }

    /// It takes no more than `bytes` any more.
    pub fn shrink(&mut self, bytes: usize) {
        match &mut self.0 {
            Some(_) if bytes == 0 => self.0 = None,
            Some(h) if h.size() > bytes + 2 * STEP => h.shrink_to(bytes.next_multiple_of(STEP)),
            _ => {}
        }
    }
}
