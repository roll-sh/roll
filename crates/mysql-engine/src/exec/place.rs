//! A statement's place in the memory that its database's statements share.
//!
//! It takes memory as it goes. When there is none left and it could begin again, having sent nothing and done nothing
//! that shows, it does: it goes back to where it began, gives back all it holds, waits in the budget's queue for a
//! larger place that is kept for it, and runs in that ([`crate::session::Session`], `begin_again`). So nobody waits for
//! memory while they hold some, and whoever fits by themselves is served however many come at once. One that can't
//! begin again waits a while where it is, off the worker threads.

use budget::{Full, Hold};
use std::sync::Mutex;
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
    kept: Mutex<Option<Hold>>,
    /// What it holds, in all of its budgets.
    has: AtomicUsize,
    /// What it would have held when there was no room; 0 as long as there was.
    wanted: AtomicUsize,
    /// It can begin again.
    again: AtomicBool,
    brief: AtomicBool,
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

    pub fn keep(&self, hold: Hold) {
        *self.kept.lock().unwrap() = Some(hold);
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
    pub fn grow(&self, hold: &mut Hold, n: usize) -> Result<(), Full> {
        let mut kept = self.kept.lock().unwrap();
        let has = self.has.load(Relaxed);
        let got = match &mut *kept {
            Some(k) => {
                let part = k.split(n);
                let got = part.size();
                hold.join(part);
                got
            }
            // Nobody passes those who wait, or they would wait for ever.
            None if self.can_begin_again() && hold.goes_past(has + n) => {
                self.wanted.store(has + n, Relaxed);
                return Err(Full::Database);
            }
            None => 0,
        };
        if got < n && let Err(full) = hold.grow(n - got) {
            if let Some(k) = &mut *kept {
                k.join(hold.split(got));
            }
            self.wanted.store(has + n, Relaxed);
            return Err(full);
        }
        self.has.fetch_add(n, Relaxed);
        self.wanted.store(0, Relaxed);
        Ok(())
    }

    /// `n` of `hold` aren't needed any more: they stay the statement's when a place was kept for it.
    pub fn give(&self, hold: &mut Hold, n: usize) {
        let left = hold.size() - n;
        match &mut *self.kept.lock().unwrap() {
            Some(k) => k.join(hold.split(n)),
            None => hold.shrink_to(left),
        }
        self.has.fetch_sub(n, Relaxed);
    }
}
