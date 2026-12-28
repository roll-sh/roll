//! A statement's place in the memory that its database's statements share.
//!
//! It takes memory as it goes. When there is none left and it could begin again, having sent nothing and done nothing
//! that shows, it does: it goes back to its text, gives back all it holds, its tree too, waits in the budget's queue for
//! a larger place that is kept for it, and is parsed and runs in that ([`crate::session::Anew`]). So nobody waits for
//! memory while they hold some, and whoever fits by themselves is served however many come at once. What has no text of
//! its own (SET, DO, a procedure's statements) goes back to where it began and keeps its tree. One that can't begin again
//! waits a while where it is, off the worker threads.

use super::turns::{self, Placed, Turns};
use crate::api::Killer;
use budget::{Full, Hold};
use mysql_types::Result;
use std::sync::{Arc, Mutex, OnceLock};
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
    /// What the store holds for its changes and locks. (It gives that back itself, when they go.)
    drawn: AtomicUsize,
    /// A statement is in it.
    taken: AtomicBool,
    all: OnceLock<All>,
    /// What it would have held when there was no room; 0 as long as there was.
    wanted: AtomicUsize,
    /// It can begin again.
    again: AtomicBool,
    brief: AtomicBool,
    /// It has function calls that take long; it found no thread to wait on in one; and its place among those who do
    /// ([`turns::place`]).
    long: AtomicBool,
    crowded: AtomicBool,
    turn: Mutex<Option<Placed>>,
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

/// What a database's statements hold who wait for more where they are, keeping what they have.
///
/// They never all wait for each other: one waits as long as those who don't hold enough of what it lacks. Whoever would be
/// the last is refused, and gives back what it has. It is asked again and again, as what is lacking turns out to be more,
/// and those who could help are over. (A lock isn't seen here: if who has the memory waits for a row that one of these has
/// locked, only the time ends it.)
#[derive(Default)]
pub struct Stuck(Mutex<usize>);

/// One of them, or not yet.
pub struct Waits<'a>(&'a Stuck, usize);

impl Stuck {
    pub fn nobody(&self) -> Waits<'_> {
        Waits(self, 0)
    }
}

impl Waits<'_> {
    /// Whether `place` may wait (on) for `lacks` bytes more, of which `free` are there, beside all `statements`.
    pub fn may(&mut self, place: &Place, lacks: usize, free: usize, statements: &All) -> bool {
        if self.1 > 0 {
            return true;
        }
        let mut waiting = self.0.0.lock().unwrap();
        *waiting -= std::mem::take(&mut self.1);
        let has = place.has();
        if statements.load(Relaxed).saturating_sub(*waiting + has) + free < lacks {
            return false;
        }
        *waiting += has;
        self.1 = has;
        true
    }
}

impl Drop for Waits<'_> {
    fn drop(&mut self) {
        *self.0.0.lock().unwrap() -= self.1;
    }
}

impl Place {
    /// A statement begins, or begins again.
    pub fn begin(&self, brief: bool, all: &All) {
        self.all.get_or_init(|| all.clone());
        self.taken.store(true, Relaxed);
        self.wanted.store(0, Relaxed);
        self.again.store(true, Relaxed);
        self.brief.store(brief, Relaxed);
        self.crowded.store(false, Relaxed);
    }

    /// From here on what it did shows.
    pub fn no_way_back(&self) {
        self.again.store(false, Relaxed);
    }

    /// Everything that it has goes back.
    pub fn end(&self) {
        self.no_way_back();
        *self.kept.lock().unwrap() = None;
        let drawn = self.drawn.swap(0, Relaxed);
        count(self.all.get(), |a| a.fetch_sub(drawn, Relaxed));
        self.rest();
    }

    /// The statement is over.
    pub fn over(&self) {
        self.taken.store(false, Relaxed);
        self.end();
        self.long.store(false, Relaxed);
    }

    pub fn is_taken(&self) -> bool {
        self.taken.load(Relaxed)
    }

    pub fn long(&self) {
        self.long.store(true, Relaxed);
    }

    pub fn crowded(&self) {
        self.crowded.store(true, Relaxed);
    }

    /// It failed (1041) for want of what others have, and nothing of it shows: how much memory it wanted, 0 if it was
    /// only a turn for its long calls.
    pub fn begins_again(&self) -> Option<usize> {
        let crowded = self.crowded.load(Relaxed).then_some(0);
        self.wanted().or(crowded).filter(|_| self.can_begin_again())
    }

    /// It failed for want of what others have, in the middle of a statement that can't begin again: how much it lacks.
    pub fn lacks(&self) -> Option<usize> {
        self.wanted().filter(|_| self.is_taken() && !self.can_begin_again()).map(|n| n.saturating_sub(self.has()))
    }

    pub fn is_placed(&self) -> bool {
        self.turn.lock().unwrap().is_some()
    }

    pub fn is_long(&self) -> bool {
        self.long.load(Relaxed)
    }

    /// It isn't about to call anything: it waits for its client, or a lock.
    pub fn rest(&self) {
        if self.is_long() {
            *self.turn.lock().unwrap() = None;
        }
    }

    /// Before a batch of one that has long calls: a place among them. Without one it goes on as others do.
    #[cold]
    pub async fn take_turn(&self, database: &Turns, node: &Turns, killer: &Killer) -> Result<bool> {
        if !self.is_placed() {
            let placed = killer.wait("Waiting for its turn", std::pin::pin!(turns::place(database, node, self.patience()))).await?;
            *self.turn.lock().unwrap() = placed;
        }
        Ok(self.is_placed())
    }

    pub fn keep(&self, hold: Hold, all: &All) {
        all.fetch_add(hold.size(), Relaxed);
        *self.kept.lock().unwrap() = Some(Kept { hold, all: all.clone() });
    }

    pub fn can_begin_again(&self) -> bool {
        self.again.load(Relaxed)
    }

    fn wanted(&self) -> Option<usize> {
        Some(self.wanted.load(Relaxed)).filter(|n| *n > 0)
    }

    /// What it holds now.
    pub fn has(&self) -> usize {
        self.has.load(Relaxed)
    }

    /// Its transaction has locks: it doesn't wait for long.
    pub fn is_brief(&self, brief: bool) {
        self.brief.store(brief, Relaxed);
    }

    /// How long it may wait for a place.
    pub fn patience(&self) -> Duration {
        if self.brief.load(Relaxed) { BRIEF } else { LONG }
    }

    /// `n` more in `hold`: of what is kept, and then of what everybody has.
    pub fn grow(&self, hold: &mut Hold, n: usize, all: Option<&All>) -> std::result::Result<(), Full> {
        self.take(hold, n, all).inspect(|()| _ = self.has.fetch_add(n, Relaxed))
    }

    /// The same for the store, which keeps the statement's changes and locks.
    pub fn draw(&self, hold: &mut Hold, n: usize) -> std::result::Result<(), Full> {
        if !self.taken.load(Relaxed) {
            return hold.grow(n);
        }
        self.take(hold, n, self.all.get()).inspect(|()| _ = self.drawn.fetch_add(n, Relaxed))
    }

    fn take(&self, hold: &mut Hold, n: usize, all: Option<&All>) -> std::result::Result<(), Full> {
        let mut kept = self.kept.lock().unwrap();
        let wanted = self.has.load(Relaxed) + self.drawn.load(Relaxed) + n;
        // Nobody passes those who wait, or they would wait for ever.
        if kept.is_none() && self.can_begin_again() && hold.goes_past(wanted) {
            self.wanted.store(wanted, Relaxed);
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
            self.wanted.store(wanted, Relaxed);
            return Err(full);
        }
        if let Some(part) = part {
            hold.join(part);
        }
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
