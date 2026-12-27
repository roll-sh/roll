//! A statement's place in the memory that its database's statements share.
//!
//! It takes memory as it goes. When there is none left and it could begin again, having sent nothing and done nothing
//! that shows, it does: it goes back to where it began, gives back all it holds, waits in the budget's queue for a
//! larger place that is kept for it, and runs in that ([`crate::session::Session`], `start_over`). So nobody waits for
//! memory while they hold some, and whoever fits by themselves is served however many come at once. One that can't
//! begin again waits a while where it is, off the worker threads.

use budget::{Full, Hold};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

/// The least that is waited for.
pub const LEAST: usize = 2 << 20;
/// So long a statement waits for its place; and one whose transaction has locks, for which others may wait who have
/// the memory.
pub const LONG: Duration = Duration::from_secs(30);
pub const BRIEF: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct Place {
    /// What was kept for it and it hasn't taken yet.
    kept: Mutex<Option<Kept>>,
    /// What it holds, in all of its budgets.
    has: AtomicUsize,
    /// What it would have held when there was no room; 0 as long as there was.
    wanted: AtomicUsize,
    /// It can begin again.
    again: AtomicBool,
    brief: AtomicBool,
}

/// What a database's statements hold of the memory, and what is kept for them. The rest that is held stays however
/// long one waits: sessions' variables, transactions' changes.
pub type All = Arc<AtomicUsize>;

struct Kept {
    hold: Hold,
    all: All,
}

/// A statement that is cancelled ends without a word.
impl Drop for Kept {
    fn drop(&mut self) {
        self.all.fetch_sub(self.hold.size(), Relaxed);
    }
}

impl Place {
    /// A statement begins, or begins again.
    pub fn begin(&self, brief: bool) {
        self.wanted.store(0, Relaxed);
        self.again.store(true, Relaxed);
        self.brief.store(brief, Relaxed);
    }

    /// From here on what it did shows.
    pub fn no_way_back(&self) {
        self.again.store(false, Relaxed);
    }

    pub fn end(&self) {
        self.no_way_back();
        *self.kept.lock().unwrap() = None;
    }

    pub fn keep(&self, hold: Hold, all: &All) {
        all.fetch_add(hold.size(), Relaxed);
        *self.kept.lock().unwrap() = Some(Kept { hold, all: all.clone() });
    }

    pub fn can_begin_again(&self) -> bool {
        self.again.load(Relaxed)
    }

    /// What it would have held, if that is why it failed.
    pub fn wanted(&self) -> Option<usize> {
        Some(self.wanted.load(Relaxed)).filter(|n| *n > 0)
    }

    /// How long it may wait for a place.
    pub fn patience(&self) -> Duration {
        if self.brief.load(Relaxed) { BRIEF } else { LONG }
    }

    /// `n` more in `hold`: of what is kept, and then of what everybody has.
    pub fn grow(&self, hold: &mut Hold, n: usize, all: Option<&All>) -> Result<(), Full> {
        let mut kept = self.kept.lock().unwrap();
        let has = self.has.load(Relaxed);
        // Nobody passes those who wait, or they would wait for ever.
        if kept.is_none() && self.can_begin_again() && hold.goes_past(has + n) {
            self.wanted.store(has + n, Relaxed);
            return Err(Full::Database);
        }
        let part = kept.as_mut().map(|k| k.hold.split(n));
        let got = part.as_ref().map_or(0, Hold::size);
        let more = n - got;
        // Before it is taken: who looks between the two mustn't think that it stays.
        count(all, |a| a.fetch_add(more, Relaxed));
        if more > 0 && let Err(full) = hold.grow(more) {
            count(all, |a| a.fetch_sub(more, Relaxed));
            if let (Some(k), Some(part)) = (&mut *kept, part) {
                k.hold.join(part);
            }
            self.wanted.store(has + n, Relaxed);
            return Err(full);
        }
        if let Some(part) = part {
            hold.join(part);
        }
        self.has.fetch_add(n, Relaxed);
        self.wanted.store(0, Relaxed);
        Ok(())
    }

    /// `n` of `hold` aren't needed any more: they stay the statement's when a place was kept for it.
    pub fn give(&self, hold: &mut Hold, n: usize, all: Option<&All>) {
        let left = hold.size() - n;
        match &mut *self.kept.lock().unwrap() {
            Some(k) => k.hold.join(hold.split(n)),
            None => {
                hold.shrink_to(left);
                count(all, |a| a.fetch_sub(n, Relaxed));
            }
        }
        self.has.fetch_sub(n, Relaxed);
    }
}

fn count(all: Option<&All>, f: impl Fn(&AtomicUsize) -> usize) {
    if let Some(a) = all {
        f(a);
    }
}
