//! What is free of the node's memory. A budget's own bounds are what its holders may have at most; on a small node, or beside others
//! who take much, there may be less. Budgets that are given a [`Free`] ([`crate::Budget::beside`]) give away no more than that, all of them together.
//!
//! It is asked when somebody wants memory, and not more often than every [`KNOWN`]: while nobody does, nothing happens here.

use parking_lot::Mutex;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

/// So long an answer is good. What is given away and comes back meanwhile is taken off and added.
const KNOWN: Duration = Duration::from_millis(100);

pub struct Free {
    ask: Box<dyn Fn() -> Option<usize> + Send + Sync>,
    known: Mutex<Known>,
}

#[derive(Default)]
struct Known {
    at: Option<Instant>,
    /// `None`: nobody can say.
    free: Option<usize>,
    /// Given away since, less what came back.
    given: isize,
}

impl Free {
    /// `ask`: how many bytes may be taken now, beside what has to stay free. `None` where the system doesn't say.
    pub fn new(ask: impl Fn() -> Option<usize> + Send + Sync + 'static) -> Arc<Free> {
        Arc::new(Free { ask: Box::new(ask), known: Mutex::default() })
    }

    /// How much more may be given away now.
    pub fn more(&self) -> usize {
        let mut k = self.known.lock();
        let now = Instant::now();
        if k.at.is_none_or(|at| now >= at + KNOWN) {
            *k = Known { at: Some(now), free: (self.ask)(), given: 0 };
        }
        k.free.map_or(usize::MAX, |free| free.saturating_add_signed(-k.given))
    }

    pub(crate) fn goes(&self, n: usize) {
        self.known.lock().given += n as isize;
    }

    pub(crate) fn comes_back(&self, n: usize) {
        self.known.lock().given -= n as isize;
    }
}
