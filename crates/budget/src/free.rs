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

struct Known {
    /// When it was asked last, and whether somebody is asking now.
    at: Instant,
    asks: bool,
    /// `None`: nobody can say.
    free: Option<usize>,
    /// Given away since, less what came back.
    given: isize,
}

impl Free {
    /// `ask`: how many bytes may be taken now, beside what has to stay free. `None` where the system doesn't say.
    pub fn new(ask: impl Fn() -> Option<usize> + Send + Sync + 'static) -> Arc<Free> {
        let free = ask();
        Arc::new(Free { ask: Box::new(ask), known: Mutex::new(Known { at: Instant::now(), asks: false, free, given: 0 }) })
    }

    /// How much more may be given away now, as far as is known.
    pub fn more(&self) -> usize {
        let k = self.known.lock();
        k.free.map_or(usize::MAX, |free| free.saturating_add_signed(-k.given))
    }

    /// Ask anew if the answer is old. That takes a millisecond or two: not for who holds a lock. One asks, and the others go by what was known.
    pub fn look(&self) {
        let before = {
            let mut k = self.known.lock();
            if k.asks || Instant::now() < k.at + KNOWN {
                return;
            }
            k.asks = true;
            k.given
        };
        let free = (self.ask)();
        let mut k = self.known.lock();
        // (What was given away while it was asked may be in the answer, or not.)
        *k = Known { at: Instant::now(), asks: false, free, given: k.given - before };
    }

    pub(crate) fn goes(&self, n: usize) {
        self.known.lock().given += n as isize;
    }

    pub(crate) fn comes_back(&self, n: usize) {
        self.known.lock().given -= n as isize;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// Whoever wants memory while somebody asks doesn't wait for the answer, and what they get is taken off it.
    #[test]
    fn what_is_given_away_while_it_is_asked_stays_counted() {
        let (answers, answer) = mpsc::channel();
        let answer = Mutex::new(answer);
        answers.send(100).unwrap();
        let free = Free::new(move || answer.lock().recv().ok());
        free.goes(30);
        free.look();
        assert_eq!(free.more(), 70, "the answer isn't old");
        std::thread::sleep(KNOWN);
        let asks = std::thread::spawn({
            let free = free.clone();
            move || free.look()
        });
        while !free.known.lock().asks {
            std::thread::yield_now();
        }
        free.look();
        free.goes(20);
        assert_eq!(free.more(), 50);
        answers.send(90).unwrap();
        asks.join().unwrap();
        assert_eq!(free.more(), 70, "90 when it was asked, and 20 since");
    }
}
