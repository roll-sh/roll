//! A statement's place in the memory that its database's statements share.
//!
//! It takes memory as it goes. When there is none left and it could begin again, having sent nothing and done nothing
//! that shows, it does: it goes back to its text, gives back all it holds, its tree too, waits in the budget's queue for
//! a larger place that is kept for it, and is parsed and runs in that ([`crate::session::Anew`]). So nobody waits for
//! memory while they hold some, and whoever fits by themselves is served however many come at once. What has no text of
//! its own (SET, DO, a procedure's statements) goes back to where it began and keeps its tree. One that can't begin again
//! waits a while where it is, off the worker threads. Who waits, for how much, and who goes when they wait for each other is
//! [`budget::line`]'s.

use super::turns::{self, Placed, Turns};
use crate::api::Killer;
use budget::{Full, Hold};
use mysql_types::Result;
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

/// So long a statement waits for one place, and for all it needs, to be parsed and to run; and one whose transaction has locks,
/// for which others may wait who have the memory. In the middle of its work it waits a third of the first.
pub const LONG: Duration = Duration::from_secs(30);
const IN_ALL: Duration = Duration::from_secs(40);
pub const BRIEF: Duration = Duration::from_secs(2);
/// For places such a one waits so long in all the statements of its transaction that came with locks.
const BRIEF_IN_ALL: Duration = Duration::from_secs(10);
/// But for one place no longer than this when somebody wants a lock of its own: who has the memory may be waiting for just that,
/// and whoever else wants it waits as long. (With two seconds, or three since somebody ahead last got a place, fewer got through.
/// Whoever has only read, or has only a lock of GET_LOCK, waits as if nobody wanted it: of twenty such transactions with an ALTER
/// behind them none is refused, and with one second a third were.)
pub const WANTED: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct Place {
    /// What was kept for it and it hasn't taken yet.
    kept: Mutex<Option<Kept>>,
    /// What it holds, in all of its budgets.
    has: AtomicUsize,
    /// What the store holds for its changes and locks. (It gives that back itself, when they go.)
    drawn: AtomicUsize,
    /// What the programs take that it runs, and took when there was no room. They are counted for everybody.
    uses: AtomicUsize,
    used: AtomicUsize,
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
    /// So many milliseconds the statement has waited for a larger place, in all: to be parsed, and to run, maybe more than once.
    waited: AtomicU64,
    /// The same of all statements of its transaction since that has locks.
    waited_with_locks: AtomicU64,
    /// And in the middle of its work.
    waited_midway: AtomicU64,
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
        // In this order: whoever looks between the two mustn't think that it stays.
        let n = self.hold.size();
        self.hold.shrink_to(0);
        self.all.fetch_sub(n, Relaxed);
    }
}

impl Place {
    /// A statement begins, or begins again.
    pub fn begin(&self, brief: bool, all: &All) {
        self.all.get_or_init(|| all.clone());
        self.taken.store(true, Relaxed);
        self.wanted.store(0, Relaxed);
        self.again.store(true, Relaxed);
        self.is_brief(brief);
        self.crowded.store(false, Relaxed);
    }

    /// From here on what it did shows.
    pub fn no_way_back(&self) {
        self.again.store(false, Relaxed);
    }

    /// It waits where it is, with what it has taken: what is kept for it beside that is for others. (It was given twice what it
    /// had wanted, and many who wait would keep all of the memory from each other.)
    pub fn keeps_no_more(&self) {
        *self.kept.lock().unwrap() = None;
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
        self.waited.store(0, Relaxed);
        self.waited_midway.store(0, Relaxed);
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
        self.wanted().map(|n| n + self.used.load(Relaxed)).or(crowded).filter(|_| self.can_begin_again())
    }

    /// It failed for want of what others have, in the middle of a statement that can't begin again: how much it lacks.
    pub fn lacks(&self) -> Option<usize> {
        self.wanted().filter(|_| self.is_taken() && !self.can_begin_again()).map(|n| n.saturating_sub(self.holds()))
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

    /// And with that what the store holds for it.
    pub fn holds(&self) -> usize {
        self.has() + self.drawn.load(Relaxed)
    }

    /// Its transaction has locks: it doesn't wait for long.
    pub fn is_brief(&self, brief: bool) {
        self.brief.store(brief, Relaxed);
        if !brief {
            self.waited_with_locks.store(0, Relaxed);
        }
    }

    /// How long it may wait for a place.
    pub fn patience(&self) -> Duration {
        if self.brief.load(Relaxed) { BRIEF } else { LONG }
    }

    /// The same, if so much is left after what it has waited for the places before this one.
    pub fn patience_left(&self) -> Duration {
        let (one, all, waited) = if self.has_locks() { (BRIEF_IN_ALL, BRIEF_IN_ALL, &self.waited_with_locks) } else { (LONG, IN_ALL, &self.waited) };
        all.saturating_sub(Duration::from_millis(waited.load(Relaxed))).min(one)
    }

    /// Its transaction has some from before this statement ([`Place::is_brief`]).
    pub fn has_locks(&self) -> bool {
        self.brief.load(Relaxed)
    }

    fn in_all(&self) -> Duration {
        if self.brief.load(Relaxed) { BRIEF } else { IN_ALL }
    }

    /// How long it may wait in the middle of its work now: a third of that, and as long as for places in all.
    pub fn patience_midway(&self) -> Duration {
        self.in_all().saturating_sub(Duration::from_millis(self.waited_midway.load(Relaxed))).min(self.patience() / 3)
    }

    pub fn has_waited_midway(&self, long: Duration) {
        self.waited_midway.fetch_add(long.as_millis() as u64, Relaxed);
    }

    pub fn has_waited(&self, long: Duration) {
        self.waited.fetch_add(long.as_millis() as u64, Relaxed);
        if self.has_locks() {
            self.waited_with_locks.fetch_add(long.as_millis() as u64, Relaxed);
        }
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
        let wanted = self.holds() + n;
        // Nobody passes those who wait, or they would wait for ever.
        if kept.is_none() && self.can_begin_again() && hold.goes_past(wanted) {
            self.refused(wanted);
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
            self.refused(wanted);
            return Err(full);
        }
        if let Some(part) = part {
            hold.join(part);
        }
        self.wanted.store(0, Relaxed);
        Ok(())
    }

    fn refused(&self, wanted: usize) {
        self.used.store(self.uses.load(Relaxed), Relaxed);
        self.wanted.store(wanted, Relaxed);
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

    /// `n` of what it holds is no statement's any more.
    pub fn hands_on(&self, n: usize, all: &All) {
        all.fetch_sub(n, Relaxed);
        self.has.fetch_sub(n, Relaxed);
    }

    /// It runs a program that takes so much, which isn't counted as the statement's: it begins again only where there is room
    /// for both.
    pub fn uses(&self, n: usize) {
        self.uses.fetch_add(n, Relaxed);
    }

    pub fn uses_no_more(&self, n: usize) {
        self.uses.fetch_sub(n, Relaxed);
    }
}

fn count(all: Option<&All>, f: impl Fn(&AtomicUsize) -> usize) {
    if let Some(a) = all {
        f(a);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Its locks are held all along, so what the statements of a transaction wait counts together.
    #[test]
    fn a_transaction_with_locks_waits_ten_seconds_for_places_in_all() {
        let (place, all, s) = (Place::default(), All::default(), Duration::from_secs);
        place.begin(false, &all);
        assert_eq!(place.patience_left(), s(30));
        place.has_waited(s(25));
        assert_eq!(place.patience_left(), s(15));
        // What it waited before it had locks doesn't count.
        for (left, waits) in [(10, 4), (6, 5), (1, 3), (0, 0)] {
            place.over();
            place.begin(true, &all);
            assert_eq!(place.patience_left(), s(left));
            place.has_waited(s(waits));
        }
        // The next transaction.
        place.over();
        place.begin(false, &all);
        assert_eq!(place.patience_left(), s(30));
        place.begin(true, &all);
        assert_eq!(place.patience_left(), s(10));
    }
}
