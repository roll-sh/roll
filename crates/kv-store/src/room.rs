//! The memory that open transactions take, counted in the part of the node's that their database may have
//! (crate `budget`), as they take it.

use budget::{Full, Hold};
use std::sync::Arc;

/// An empty hold of the database's part: whoever opened it knows whose it is.
pub type Room = Arc<dyn Fn() -> Hold + Send + Sync>;

/// It is taken in steps of so much, so that most rows cost no look at the budget.
const STEP: usize = 64 << 10;

/// What one of them takes. Nothing is held for nothing.
#[derive(Default)]
pub struct Counted(Option<Hold>);

impl Counted {
    /// It takes `bytes` now. `true`: little is left for the database. An error if there is no room, and
    /// what was held is held still.
    pub fn grow(&mut self, room: Option<&Room>, bytes: usize) -> Result<bool, Full> {
        let Some(room) = room else { return Ok(false) };
        let hold = self.0.get_or_insert_with(|| room());
        let has = hold.size();
        if bytes <= has {
            return Ok(false);
        }
        if hold.grow(bytes.next_multiple_of(STEP) - has).is_ok() {
            return Ok(hold.is_short());
        }
        hold.grow(bytes - has).map(|()| true)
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
