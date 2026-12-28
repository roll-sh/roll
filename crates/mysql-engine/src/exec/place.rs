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
use budget::{Full, Hold, Stays};
use mysql_types::Result;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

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
    /// So many milliseconds the statement has waited for a larger place, in all: to be parsed, and to run, maybe more than once.
    waited: AtomicU64,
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
/// locked, only the time ends it.) The same holds for all databases of an owner and of the node, which may be what is full:
/// there the budget counts those who wait ([`Stays`]).
///
/// Those who have to do something once more for it, as binding, do that one after the other: all at once each would get a
/// part, and none enough.
#[derive(Default)]
pub struct Stuck(Mutex<Line>, pub Crowd);

#[derive(Default)]
struct Line {
    holds: usize,
    /// In the order they came: a number for each, and what it lacks as far as it knows.
    line: VecDeque<(u64, usize)>,
    came: u64,
    /// Whose turn it is, and the place of its statement: that may wait for something else in the middle of its turn.
    turn: Option<(u64, usize)>,
}

/// One of them, or not yet: what it holds of that, and its number in the line.
pub struct Waits<'a> {
    of: &'a Stuck,
    holds: usize,
    number: Option<u64>,
    /// Since when it has seemed that nobody in its database could help.
    alone: Option<Instant>,
    /// The same in the budget, of which other databases have parts.
    stays: Option<Stays>,
    crowd: Option<InCrowd<'a>>,
}

/// Everybody of a database who waits for memory, in the order they came: those who wait where they are, with what they have, and
/// those in the budget's queue, who keep their text.
///
/// What they hold together may be what the first one lacks. Then nobody gets on, however long they wait, and all would be
/// refused at the same moment. So the last one goes, and a moment later the next one, until there is room for the first.
/// Only if it helps that one: when it's others who have the memory, everybody waits as long as they may.
#[derive(Default)]
pub struct Crowd(Mutex<Crowded>);

#[derive(Default)]
struct Crowded {
    all: VecDeque<Member>,
    came: u64,
    /// Since when nobody has got on for that reason, and when the next one may go.
    still: Option<Instant>,
    next: Option<Instant>,
}

struct Member {
    number: u64,
    holds: usize,
    needs: usize,
    /// It is trying once more.
    tries: bool,
}

/// One of them, until it's dropped.
pub struct InCrowd<'a> {
    of: &'a Crowd,
    number: u64,
    goes: bool,
}

/// Between two who go: whoever has room then sees it.
pub const NEXT: Duration = Duration::from_millis(100);

impl Crowd {
    pub fn join(&self) -> InCrowd<'_> {
        let mut c = self.0.lock().unwrap();
        c.came += 1;
        let number = c.came;
        c.all.push_back(Member { number, holds: 0, needs: 0, tries: false });
        InCrowd { of: self, number, goes: false }
    }

    /// What all of them hold.
    pub fn holds(&self) -> usize {
        self.0.lock().unwrap().all.iter().map(|m| m.holds).sum()
    }
}

impl InCrowd<'_> {
    /// It is the last one, and has to go. It holds `holds` and needs `needs` more in `room`, of which all `statements` of the
    /// database have so much, and may wait for `patience`.
    pub fn is_to_go(&mut self, holds: usize, needs: usize, room: &Hold, statements: usize, patience: Duration) -> bool {
        let (first, waiting) = {
            let mut c = self.of.0.lock().unwrap();
            let Some(me) = c.all.iter_mut().find(|m| m.number == self.number) else { return false };
            (me.holds, me.needs, me.tries) = (holds, needs, false);
            let first = c.all.front().map_or((0, 0), |f| (f.holds, f.needs));
            if c.all.len() < 2 || c.all.back().is_none_or(|l| l.number != self.number) || c.all.iter().any(|m| m.tries) {
                return false;
            }
            (first, c.all.iter().map(|m| m.holds).sum::<usize>())
        };
        // (Asked without the lock, as in `is_its_turn`.) What there is for the first one when all who don't wait are gone, and when
        // all are but itself.
        let (now, then) = (room.could_have(statements.saturating_sub(waiting)), room.could_have(statements.saturating_sub(first.0)));
        let (most, held) = room.of_database();
        // Nobody outside can help when it is the database's own part that is full.
        let own = most.saturating_sub(held.saturating_sub(statements.saturating_sub(waiting))) < first.1;
        let mut c = self.of.0.lock().unwrap();
        if now >= first.1 || then < first.1 {
            c.still = None;
            return false;
        }
        let at = Instant::now();
        if at < *c.still.get_or_insert(at) + if own { UNSURE } else { patience / 12 } || c.next.is_some_and(|n| at < n) {
            return false;
        }
        c.next = Some(at + NEXT);
        self.goes = true;
        true
    }

    fn tries(&self) {
        let mut c = self.of.0.lock().unwrap();
        c.still = None;
        c.all.iter_mut().filter(|m| m.number == self.number).for_each(|m| m.tries = true);
    }
}

impl Drop for InCrowd<'_> {
    fn drop(&mut self) {
        let mut c = self.of.0.lock().unwrap();
        c.all.retain(|m| m.number != self.number);
        // Somebody got on, or has no time left.
        if !self.goes {
            c.still = None;
        }
    }
}

/// So long it may seem so. What is held and what statements hold of that aren't counted at one moment: a place that is given to
/// somebody in the queue is held, and only theirs when they wake up.
const UNSURE: Duration = Duration::from_millis(500);

impl Stuck {
    pub fn nobody(&self) -> Waits<'_> {
        Waits { of: self, holds: 0, number: None, alone: None, stays: None, crowd: None }
    }
}

impl Waits<'_> {
    /// Whether `place` may wait (on) for `lacks` bytes more in `room`, beside all `statements` of its database.
    pub fn may(&mut self, place: &Place, lacks: usize, room: &Hold, statements: &All) -> bool {
        let has = place.holds();
        {
            let mut all = self.of.0.lock().unwrap();
            all.holds -= std::mem::take(&mut self.holds);
            // (What is free of the node or for the owner is another question: what is full there others may give back.)
            let (most, held) = room.of_database();
            if statements.load(Relaxed).saturating_sub(all.holds + has) + most.saturating_sub(held) >= lacks {
                all.holds += has;
                (self.holds, self.alone) = (has, None);
            } else if self.alone.get_or_insert_with(Instant::now).elapsed() >= UNSURE {
                return false;
            }
        }
        self.stays.get_or_insert_with(|| room.stays()).may(has, lacks)
            && !self.crowd.get_or_insert_with(|| self.of.1.join()).is_to_go(has, lacks, room, statements.load(Relaxed), place.patience())
    }

    /// It found no room (once more), though what it lacked may have been there: then it goes to the end of the line, or nobody
    /// behind it would ever try. It has the turn no longer.
    pub fn was_refused(&mut self, though_it_fits: bool) {
        let mut all = self.of.0.lock().unwrap();
        let Some(me) = self.number else { return };
        all.turn.take_if(|t| t.0 == me);
        if though_it_fits && let Some(at) = all.line.iter().position(|w| w.0 == me) && let Some(it) = all.line.remove(at) {
            all.line.push_back(it);
        }
    }

    /// Whether it is its turn to try once more: nobody else does, and of those who came before there is room for nobody
    /// (`fits`, by what one lacks). It has the turn until it [`Waits::was_refused`] or is dropped, and doesn't wait meanwhile.
    pub fn is_its_turn(&mut self, place: &Place, lacks: usize, fits: impl Fn(usize) -> bool) -> bool {
        let its = std::ptr::from_ref(place).addr();
        let (me, turn, least_before) = {
            let mut all = self.of.0.lock().unwrap();
            let me = *self.number.get_or_insert_with(|| {
                all.came += 1;
                let me = all.came;
                all.line.push_back((me, lacks));
                me
            });
            all.line.iter_mut().filter(|w| w.0 == me).for_each(|w| w.1 = lacks);
            all.turn.take_if(|t| t.0 == me);
            (me, all.turn, all.line.iter().take_while(|w| w.0 != me).map(|w| w.1).min())
        };
        // (Asked without the lock, and no more than twice: whoever keeps what can go is asked for it in turn.)
        let may = match turn {
            Some((_, whose)) => whose == its && fits(lacks),
            None => fits(lacks) && !least_before.is_some_and(fits),
        };
        let mut all = self.of.0.lock().unwrap();
        // Somebody else may have it by now.
        if !may || all.turn.is_some_and(|(_, whose)| whose != its) {
            return false;
        }
        all.turn.get_or_insert((me, its));
        all.holds -= std::mem::take(&mut self.holds);
        drop(all);
        self.alone = None;
        self.stays.iter_mut().for_each(Stays::go_on);
        self.crowd.iter().for_each(InCrowd::tries);
        true
    }
}

impl Drop for Waits<'_> {
    fn drop(&mut self) {
        let mut all = self.of.0.lock().unwrap();
        all.holds -= self.holds;
        if let Some(me) = self.number {
            all.line.retain(|w| w.0 != me);
            all.turn.take_if(|t| t.0 == me);
        }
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
    }

    /// How long it may wait for a place.
    pub fn patience(&self) -> Duration {
        if self.brief.load(Relaxed) { BRIEF } else { LONG }
    }

    /// The same, less what it has waited already for the places before this one.
    pub fn patience_left(&self) -> Duration {
        self.patience().saturating_sub(Duration::from_millis(self.waited.load(Relaxed)))
    }

    pub fn has_waited(&self, long: Duration) {
        self.waited.fetch_add(long.as_millis() as u64, Relaxed);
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A place that was just given to somebody in the queue is held, and no statement's yet.
    #[test]
    fn who_seems_to_be_alone_asks_for_a_while_before_it_is_refused() {
        let all = budget::Budget::new(budget::Share { node: 800, owner: 400, database: 300 });
        let mut room = all.nothing(&budget::Who::new("a", "a"));
        room.must_grow(290);
        let (stuck, place, statements) = (Stuck::default(), Place::default(), All::default());
        let mut waits = stuck.nobody();
        assert!(waits.may(&place, 50, &room, &statements));
        statements.store(290, Relaxed);
        assert!(waits.may(&place, 50, &room, &statements));
        // Nobody's statement has it, and that stays so.
        statements.store(0, Relaxed);
        assert!(waits.may(&place, 50, &room, &statements));
        std::thread::sleep(UNSURE);
        assert!(!waits.may(&place, 50, &room, &statements));
        // It is more than there will be room for with everybody gone.
        statements.store(290, Relaxed);
        assert!(!waits.may(&place, 301, &room, &statements) && waits.may(&place, 300, &room, &statements));
    }

    #[test]
    fn those_who_wait_try_one_after_the_other_in_the_order_they_came() {
        let (stuck, places) = (Stuck::default(), [(); 4].map(|()| Place::default()));
        let [mut a, mut b, mut c, mut again] = [(); 4].map(|()| stuck.nobody());
        // Nobody has room for what they lack: they stand in the line.
        assert!(!a.is_its_turn(&places[0], 50, |n| n <= 10) && !b.is_its_turn(&places[1], 30, |n| n <= 10) && !c.is_its_turn(&places[2], 30, |n| n <= 10));
        // The first lacks more than there is, and holds up nobody who would fit. The one who came later waits.
        assert!(!c.is_its_turn(&places[2], 30, |n| n <= 40));
        assert!(b.is_its_turn(&places[1], 30, |n| n <= 40));
        // While that one tries nobody else does, but its own statement, which may wait in the middle of it.
        assert!(!a.is_its_turn(&places[0], 50, |n| n <= 90) && !c.is_its_turn(&places[2], 30, |n| n <= 90));
        assert!(again.is_its_turn(&places[1], 5, |n| n <= 90));
        drop(again);
        // It was refused once more, as it lacks more than it knew, and asks again: whoever came first is next.
        b.was_refused(false);
        assert!(!b.is_its_turn(&places[1], 60, |n| n <= 90));
        assert!(a.is_its_turn(&places[0], 50, |n| n <= 90));
        // That one is refused though there seems to be room for it: the others try before it does again.
        a.was_refused(true);
        assert!(!a.is_its_turn(&places[0], 50, |n| n <= 90));
        assert!(b.is_its_turn(&places[1], 60, |n| n <= 90));
        b.was_refused(true);
        assert!(!a.is_its_turn(&places[0], 50, |n| n <= 90) && c.is_its_turn(&places[2], 30, |n| n <= 90));
        c.was_refused(false);
        // Who is through, refused or killed leaves the line, whether it had the turn or not.
        drop(a);
        drop(b);
        assert!(c.is_its_turn(&places[2], 30, |n| n <= 40));
        drop(c);
        let all = stuck.0.lock().unwrap();
        assert!(all.line.is_empty() && all.turn.is_none() && all.holds == 0);
    }
}
