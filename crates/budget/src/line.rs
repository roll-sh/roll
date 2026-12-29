//! Who of a database's statements waits for more memory, how much each asks for, and who goes when they wait for each other.
//!
//! 1. **How much.** A statement asks for twice what it was refused; on the second try for three quarters of what its database
//!    may have, but for no more than seven eighths of what could be free now beside what others hold, if that is at least twice
//!    what it was refused. (All of it would never be free again: whoever comes then waits behind it, and keeps their text.)
//!    If it was refused more than all of that: for just this and a little more ([`Line::asks`]).
//! 2. **The queue.** Who can begin again gives everything back but the text, and waits in the budget's queue, in order.
//! 3. **In the middle.** Who can't begin again gives back only the last step, keeps the rest, and tries when there is room for
//!    what it lacks: one at a time, the first that fits.
//! 4. **The middle comes first.** As long as somebody of a database stands in the middle, waiting or trying, no statement of it in
//!    the queue gets a place: it would take the room that comes free, and soon stand in the middle too. Whoever has to wait for
//!    something else than memory leaves the middle for so long ([`InMiddle::leaves`]). Commands that are still coming in wait in
//!    the same queue, and not for this.
//! 5. **Who goes.** In the middle, whoever was refused and can't be helped by those of its database who don't wait goes at once,
//!    if somebody else in the middle doesn't fit now and would with the others gone. Or it waits: other databases may give
//!    something back.
//! 6. **In the queue** the last one goes, after [`STILL`] and then every [`NEXT`], when only the texts of those who wait there are
//!    in the way of the first. (As many are answered without that, but in twice the time.)
//!    Whose transaction has locks goes when somebody of the database waits for a lock and nobody of the queue has got a place for
//!    [`MOVES`]: who has the memory may be waiting for just these locks. As long as places are given, or nobody waits for a lock, it's
//!    only not their turn yet ([`InQueue::stands`]).
//! 7. **Several databases.** Who would close a circle over databases goes at once ([`Stays`]).
//!
//! How long each may wait is their own business, and what they hear. `tests/waiting.rs` tries the rule in virtual time, on what
//! was measured: whoever changes it sees there first where it gets worse. A pause before 5, however short, is one such change:
//! as long as somebody tries it looks as if help were coming, and nobody ever goes.
//!
//! Row locks aren't seen here. If who has the memory waits for a row that somebody in the middle has locked, only the time ends
//! that, and whoever wants such a row waits so much longer.

use crate::{Hold, InUse, Stays};
use parking_lot::Mutex;
use std::time::{Duration, Instant};

/// The least that is asked for.
pub const LEAST: usize = 2 << 20;
/// So long only the texts of those in the queue have to be in the way before the last one goes, and between two who go.
pub const STILL: Duration = Duration::from_millis(500);
pub const NEXT: Duration = Duration::from_millis(100);
/// So long after the last place that was given the queue stands, for those who have locks that somebody may want.
pub const MOVES: Duration = Duration::from_secs(3);

/// Those of one database who wait.
#[derive(Default)]
pub struct Line(Mutex<Waiting>);

#[derive(Default)]
struct Waiting {
    came: u64,
    /// In the order they try.
    middle: Vec<Middle>,
    queue: Vec<Queued>,
    /// Whose turn in the middle it is, and which statement's: that may wait for something else in the middle of its turn.
    turn: Option<(u64, usize)>,
    /// Since when only texts are in the way of the queue's first, and when the next one may go.
    still: Option<Instant>,
    next: Option<Instant>,
    /// When somebody of the queue last got a place.
    given: Option<Instant>,
}

struct Middle {
    number: u64,
    has: usize,
    lacks: usize,
    /// It doesn't as long as it tries.
    waits: bool,
}

struct Queued {
    number: u64,
    /// What it keeps, and what it asks for.
    text: usize,
    asks: usize,
}

/// What a statement was refused, and what it is about to ask for.
#[derive(Clone, Copy, Debug)]
pub struct Refused {
    /// Beside what it keeps.
    pub wanted: usize,
    /// It keeps so much: its text.
    pub text: usize,
    /// The first time, or once more.
    pub again: bool,
    /// What there would be for it if all of its database's statements were gone.
    pub all: usize,
    /// What is kept to spare and in use now: it comes back later.
    pub in_use: InUse,
}

impl Line {
    /// Somebody who may have to wait in the middle. They stand in the line from [`InMiddle::may`] on.
    pub fn middle(&self) -> InMiddle<'_> {
        InMiddle { line: self, number: None, stays: None }
    }

    /// Somebody in the queue with their `text`, who asks for so much there: from before they do until what they got is counted as
    /// theirs.
    pub fn queue(&self, text: usize, asks: usize) -> InQueue<'_> {
        let mut l = self.0.lock();
        l.came += 1;
        let number = l.came;
        l.queue.push(Queued { number, text, asks });
        InQueue { line: self, number }
    }

    /// How much to ask for. `statements`: what all of the database's hold.
    pub fn asks(&self, r: Refused, room: &Hold, statements: usize) -> usize {
        let (middle, texts) = {
            let l = self.0.lock();
            (l.middle.iter().filter(|m| m.waits).map(|m| m.has).sum::<usize>(), l.queue.iter().map(|q| q.text).sum::<usize>())
        };
        let but_an_eighth = |n: usize| n - n / 8;
        let could = but_an_eighth(r.all.saturating_sub(r.in_use.database).min(room.could_have(statements.saturating_sub(r.text + middle + texts), r.in_use)));
        // Less wouldn't do, probably: rather wait until others are gone than get stuck in the middle with it. (Those who wait
        // already keep their texts.)
        let could = if could / 2 >= r.wanted { could } else { but_an_eighth(r.all.saturating_sub(r.in_use.database + texts)) };
        let most = could.min(room.of_database().0 / 4 * 3);
        let n = if r.again { most } else { r.wanted.saturating_mul(2).max(LEAST).min(most) };
        if n > r.wanted {
            return n;
        }
        // Not all there is: whoever waits behind it keeps their text, and a session that is over some bytes. All there was a moment
        // ago may never be there again.
        let could = if could > r.wanted { could } else { r.all };
        r.wanted + (could.saturating_sub(r.wanted) / 2).min(LEAST)
    }
}

/// One of those in the middle, or not yet.
pub struct InMiddle<'a> {
    line: &'a Line,
    number: Option<u64>,
    /// The same for the databases of the owner and of the node.
    stays: Option<Stays>,
}

impl InMiddle<'_> {
    /// Whether it may wait (on) for `lacks` more in `room`, holding `has` of what all `statements` of its database hold. To be
    /// asked again and again: what it lacks may turn out to be more, and those who could help may begin to wait themselves.
    pub fn may(&mut self, has: usize, lacks: usize, room: &Hold, statements: usize) -> bool {
        let in_use = room.spare_in_use();
        let (others, on_their_way) = {
            let mut l = self.line.0.lock();
            let number = self.number(&mut l, lacks);
            let me = l.middle.iter_mut().find(|m| m.number == number).expect("in the line until it is dropped");
            // (It isn't counted before it's sure that it stays. So of two who ask at one moment at most one sees the other, and at
            // most one goes.)
            (me.has, me.lacks, me.waits) = (has, lacks, false);
            let others: Vec<(usize, usize)> = l.middle.iter().filter(|m| m.waits).map(|m| (m.has, m.lacks)).collect();
            // A place that was just given to somebody in the queue is held, and theirs only when they wake up.
            (others, l.queue.len() > room.in_queue())
        };
        let wait: usize = others.iter().map(|o| o.0).sum();
        // (The budget is asked without the lock: whoever keeps what can go is asked for it in turn.)
        // (What of the spare is in use may be by those who wait, and stays as long as they do. It is little, but what one lacks is
        // seldom much more than there is.)
        let fits = |goes: usize, lacks: usize| room.could_have(goes, in_use) >= lacks;
        let helped = fits(statements.saturating_sub(wait + has), lacks);
        // (Nobody has to go for one who has room enough already, and will see it.)
        if !helped && !on_their_way && others.iter().any(|(has, lacks)| !fits(0, *lacks) && fits(statements.saturating_sub(*has), *lacks)) {
            return false;
        }
        if !self.stays.get_or_insert_with(|| room.stays()).may(has, lacks, in_use.database) {
            return false;
        }
        let mut l = self.line.0.lock();
        l.middle.iter_mut().filter(|m| Some(m.number) == self.number).for_each(|m| m.waits = true);
        true
    }

    fn number(&mut self, l: &mut Waiting, lacks: usize) -> u64 {
        *self.number.get_or_insert_with(|| {
            l.came += 1;
            l.middle.push(Middle { number: l.came, has: 0, lacks, waits: false });
            l.came
        })
    }

    /// It has something else to wait for, a table's lock say: nobody is to wait for it meanwhile. It is among the last when it comes
    /// back.
    pub fn leaves(&mut self) {
        self.stays = None;
        if let Some(me) = self.number.take() {
            let mut l = self.line.0.lock();
            l.middle.retain(|m| m.number != me);
            l.turn.take_if(|t| t.0 == me);
        }
    }

    /// It found no room (once more), though what it lacked may have been there: then it goes to the end of the line, or nobody
    /// behind it would ever try. It has the turn no longer.
    pub fn was_refused(&mut self, though_it_fits: bool) {
        let mut l = self.line.0.lock();
        let Some(me) = self.number else { return };
        l.turn.take_if(|t| t.0 == me);
        if though_it_fits && let Some(at) = l.middle.iter().position(|m| m.number == me) {
            let it = l.middle.remove(at);
            l.middle.push(it);
        }
    }

    /// Whether it is its turn to try once more: nobody else does, and of those who came before there is room for nobody
    /// (`fits`, by what one lacks). It has the turn until it [`InMiddle::was_refused`] or is dropped, and doesn't wait meanwhile.
    /// `statement` tells it from others.
    pub fn is_its_turn(&mut self, statement: usize, lacks: usize, fits: impl Fn(usize) -> bool) -> bool {
        let (me, turn, least_before) = {
            let mut l = self.line.0.lock();
            let me = self.number(&mut l, lacks);
            l.middle.iter_mut().filter(|m| m.number == me).for_each(|m| m.lacks = lacks);
            l.turn.take_if(|t| t.0 == me);
            (me, l.turn, l.middle.iter().take_while(|m| m.number != me).map(|m| m.lacks).min())
        };
        // (Asked without the lock, as above, and no more than twice.)
        let may = match turn {
            Some((_, whose)) => whose == statement && fits(lacks),
            None => fits(lacks) && !least_before.is_some_and(fits),
        };
        let mut l = self.line.0.lock();
        // Somebody else may have it by now.
        if !may || l.turn.is_some_and(|(_, whose)| whose != statement) {
            return false;
        }
        l.turn.get_or_insert((me, statement));
        l.middle.iter_mut().filter(|m| m.number == me).for_each(|m| m.waits = false);
        drop(l);
        self.stays.iter_mut().for_each(Stays::go_on);
        true
    }
}

impl Drop for InMiddle<'_> {
    fn drop(&mut self) {
        self.leaves();
    }
}

/// One of those in the queue, until it's dropped.
pub struct InQueue<'a> {
    line: &'a Line,
    number: u64,
}

impl InQueue<'_> {
    /// Whether it is to go: it is the last, and only the texts of those who wait here are in the way of the first.
    pub fn goes(&self, room: &Hold, statements: usize, now: Instant) -> bool {
        let in_use = room.spare_in_use().database;
        let mut l = self.line.0.lock();
        if l.queue.len() < 2 || l.queue.last().is_none_or(|q| q.number != self.number) {
            return false;
        }
        let (most, held) = room.of_database();
        // What there is for statements: the rest is sessions' and transactions', or definitions in use.
        let all = most.saturating_sub(held.saturating_sub(statements) + in_use);
        let (first, texts) = (&l.queue[0], l.queue.iter().map(|q| q.text).sum::<usize>());
        if all.saturating_sub(texts) >= first.asks || all.saturating_sub(first.text) < first.asks {
            l.still = None;
            return false;
        }
        if now < *l.still.get_or_insert(now) + STILL || l.next.is_some_and(|n| now < n) {
            return false;
        }
        l.next = Some(now + NEXT);
        true
    }

    /// It has its place.
    pub fn got(&self, now: Instant) {
        self.line.0.lock().given = Some(now);
    }

    /// Whether nobody has got a place for [`MOVES`], neither before it came, at `since`, nor after.
    pub fn stands(&self, since: Instant, now: Instant) -> bool {
        let last = self.line.0.lock().given.map_or(since, |given| given.max(since));
        now.saturating_duration_since(last) > MOVES
    }
}

impl Drop for InQueue<'_> {
    fn drop(&mut self) {
        let mut l = self.line.0.lock();
        l.queue.retain(|q| q.number != self.number);
        // Whoever comes then begins to wait anew.
        if l.queue.len() < 2 {
            l.still = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Budget, Share, Who};
    use std::sync::Arc;

    fn node() -> Arc<Budget> {
        Budget::new(Share { node: 800, owner: 400, database: 300 })
    }

    #[test]
    fn those_in_the_middle_try_one_after_the_other_in_the_order_they_came() {
        let line = Line::default();
        let [mut a, mut b, mut c, mut again] = [(); 4].map(|()| line.middle());
        // Nobody has room for what they lack: they stand in the line.
        assert!(!a.is_its_turn(1, 50, |n| n <= 10) && !b.is_its_turn(2, 30, |n| n <= 10) && !c.is_its_turn(3, 30, |n| n <= 10));
        // The first lacks more than there is, and holds up nobody who would fit. The one who came later waits.
        assert!(!c.is_its_turn(3, 30, |n| n <= 40));
        assert!(b.is_its_turn(2, 30, |n| n <= 40));
        // While that one tries nobody else does, but its own statement, which may wait in the middle of it.
        assert!(!a.is_its_turn(1, 50, |n| n <= 90) && !c.is_its_turn(3, 30, |n| n <= 90));
        assert!(again.is_its_turn(2, 5, |n| n <= 90));
        drop(again);
        // It was refused once more, as it lacks more than it knew, and asks again: whoever came first is next.
        b.was_refused(false);
        assert!(!b.is_its_turn(2, 60, |n| n <= 90));
        assert!(a.is_its_turn(1, 50, |n| n <= 90));
        // That one is refused though there seems to be room for it: the others try before it does again.
        a.was_refused(true);
        assert!(!a.is_its_turn(1, 50, |n| n <= 90));
        assert!(b.is_its_turn(2, 60, |n| n <= 90));
        b.was_refused(true);
        assert!(!a.is_its_turn(1, 50, |n| n <= 90) && c.is_its_turn(3, 30, |n| n <= 90));
        c.was_refused(false);
        // Who is through, refused or killed leaves the line, whether it had the turn or not.
        drop((a, b));
        assert!(c.is_its_turn(3, 30, |n| n <= 40));
        drop(c);
        let l = line.0.lock();
        assert!(l.middle.is_empty() && l.turn.is_none());
    }

    /// Two who each have 100 of 300: one needs 150 more, and 100 are free.
    #[tokio::test(start_paused = true)]
    async fn who_cant_be_helped_goes_when_that_helps_another_and_waits_when_it_helps_nobody() {
        let (all, line) = (node(), Line::default());
        let mut has = all.take(&Who::new("a", "a"), 200).unwrap();
        let (mut a, mut b) = (line.middle(), line.middle());
        assert!(a.may(100, 150, &has, 200), "the other one doesn't wait: it will be gone");
        assert!(!b.may(100, 150, &has, 200), "with this one gone there are 200 for the other");
        drop((a, b));
        // Others have so much of the node that neither would fit with the other one gone: both wait, as others may go.
        let others = all.take(&Who::new("b", "b"), 200).unwrap();
        let (mut a, mut b) = (line.middle(), line.middle());
        assert!(a.may(100, 190, &has, 200) && b.may(100, 190, &has, 200));
        drop((a, b, others));
        // Somebody in the queue has just been given a place, and hasn't woken up.
        let (mut a, mut b) = (line.middle(), line.middle());
        assert!(a.may(100, 150, &has, 200));
        let waits = line.queue(1, 50);
        assert!(b.may(100, 150, &has, 200));
        drop((waits, a, b));
        has.shrink_to(0);
        assert_eq!(all.held(), 0);
    }

    /// Nobody of the queue gets a place while somebody of the same database waits in the middle.
    #[tokio::test(start_paused = true)]
    async fn the_middle_comes_before_the_queue() {
        let (all, line) = (node(), Line::default());
        let has = all.take(&Who::new("a", "a"), 100).unwrap();
        let mut a = line.middle();
        assert!(a.may(100, 150, &has, 200));
        let soon = tokio::time::Instant::now() + Duration::from_secs(5);
        let (one, other) = (all.nothing(&Who::new("a", "a")), all.nothing(&Who::new("b", "b")));
        let got = tokio::spawn(async move { one.wait_for_place(50, soon).await.map(|h| (h, tokio::time::Instant::now())) });
        assert!(other.wait_for_place(50, soon).await.is_ok(), "another database's does");
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!got.is_finished());
        // A command that is being read has nothing to do with that, nor is it one of those who wait for a place.
        let command = all.nothing(&Who::new("a", "a"));
        assert!(command.wait_more(50, soon).await.is_ok() && command.in_queue() == 1);
        // Who waits for a lock leaves, and may come back.
        a.leaves();
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert!(got.is_finished() && a.may(100, 150, &has, 200));
        let one = all.nothing(&Who::new("a", "a"));
        let got = tokio::spawn(async move { one.wait_for_place(50, soon).await.map(|h| (h, tokio::time::Instant::now())) });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!got.is_finished());
        drop(a);
        let began = tokio::time::Instant::now();
        assert!(got.await.unwrap().unwrap().1 - began < Duration::from_millis(10));
    }

    /// All that is kept to spare, and in use.
    struct Using;

    impl crate::Spares for Using {
        fn give_up(&self, _: usize) -> usize {
            0
        }
        fn idle(&self) -> usize {
            0
        }
    }

    /// Two with 100 each, of 300, and 20 in use of what is kept to spare: 80 are free, and each lacks 90.
    #[test]
    fn what_both_are_using_comes_back_for_neither() {
        let (node, line) = (node(), Line::default());
        let (used, mut has) = (Arc::new(Using), node.nothing(&Who::new("a", "a")));
        let keeper: Arc<dyn crate::Spares> = used;
        has.keeps_spares(Arc::downgrade(&keeper));
        has.grow(200).unwrap();
        let mut spare = node.nothing(&Who::new("a", "a")).spare();
        spare.grow(20).unwrap();
        let (mut a, mut b) = (line.middle(), line.middle());
        assert!(a.may(100, 90, &has, 200), "the other one doesn't wait yet");
        assert!(!b.may(100, 90, &has, 200), "with this one gone the other has enough");
    }

    /// Two with 1 each, of 300 of which another database has 210, and 20 in use: 68 are free. Neither can help the other.
    #[test]
    fn nobody_goes_for_one_whom_that_doesnt_help() {
        let (node, line) = (node(), Line::default());
        let (used, mut has, mut others) = (Arc::new(Using), node.nothing(&Who::new("a", "a")), node.nothing(&Who::new("b", "b")));
        let keeper: Arc<dyn crate::Spares> = used;
        has.keeps_spares(Arc::downgrade(&keeper));
        has.grow(2).unwrap();
        others.must_grow(210);
        let mut spare = node.nothing(&Who::new("a", "a")).spare();
        spare.grow(20).unwrap();
        for lacks in [60, 75] {
            let (mut a, mut b) = (line.middle(), line.middle());
            assert!(a.may(1, lacks, &has, 2));
            assert!(b.may(1, 80, &has, 2), "the other one lacks {lacks}");
        }
    }

    /// 400 of the node are open to who holds much; two with 50 each, and another database has 150 and uses 100 of what it keeps to
    /// spare: 50 are free, and with one of the two gone the other has enough.
    #[test]
    fn what_another_database_is_using_is_no_room() {
        let (node, line) = (node(), Line::default());
        let (has, mut others) = (node.take(&Who::new("a", "a"), 100).unwrap(), node.take(&Who::new("b", "b"), 150).unwrap());
        let keeper: Arc<dyn crate::Spares> = Arc::new(Using);
        others.keeps_spares(Arc::downgrade(&keeper));
        let mut spare = node.nothing(&Who::new("b", "b")).spare();
        spare.grow(100).unwrap();
        let (mut a, mut b) = (line.middle(), line.middle());
        assert!(a.may(50, 100, &has, 100), "the other one doesn't wait yet");
        assert!(!b.may(50, 180, &has, 100));
        others.shrink_to(0);
    }

    #[test]
    fn nobody_asks_for_more_than_there_could_be() {
        let (all, line) = (Budget::new(Share { node: 512 << 20, owner: 128 << 20, database: 96 << 20 }), Line::default());
        const MB: usize = 1 << 20;
        let (room, mut others) = (all.nothing(&Who::new("a", "a")), all.nothing(&Who::new("b", "b")));
        let asks = |wanted, again, in_use| line.asks(Refused { wanted: wanted * MB, text: 0, again, all: 96 * MB, in_use: InUse { node: in_use, owner: in_use, database: in_use } }, &room, 0) / MB;
        assert_eq!([asks(0, false, 0), asks(5, false, 0), asks(50, false, 0), asks(5, true, 0), asks(80, true, 0)], [2, 10, 72, 72, 82]);
        assert_eq!(asks(5, true, 40 * MB), 49);
        // Sessions keep 36 of the 96: neither all of the rest, nor less than it was refused.
        let beside_sessions = |wanted| line.asks(Refused { wanted: wanted * MB, text: 0, again: true, all: 60 * MB, in_use: InUse::default() }, &room, 0) / MB;
        assert_eq!([beside_sessions(20), beside_sessions(40), beside_sessions(55)], [52, 52, 57]);
        // 256 of the node are open to who holds much, and others have 203.
        others.must_grow(203 * MB);
        assert_eq!([asks(5, true, 0), asks(26, true, 0), asks(40, true, 0)], [46, 72, 72]);
        others.must_grow(100 * MB);
        assert_eq!(asks(5, true, 0), 72, "there is next to nothing now: until they are gone");
    }

    /// Texts of 20 in the way of the first, who asks for 250 of 300.
    #[test]
    fn the_last_of_the_queue_goes_when_only_texts_are_in_the_way() {
        let (all, line) = (node(), Line::default());
        let mut has = all.take(&Who::new("a", "a"), 80).unwrap();
        let q = [(); 4].map(|()| line.queue(20, 250));
        let at = |ms| began() + Duration::from_millis(ms);
        assert!(!q[3].goes(&has, 80, at(0)) && !q[3].goes(&has, 80, at(499)) && !q[2].goes(&has, 80, at(499)));
        assert!(q[3].goes(&has, 80, at(500)));
        let [a, b, c, d] = q;
        drop(d);
        has.shrink_to(60);
        assert!(!c.goes(&has, 60, at(550)) && c.goes(&has, 60, at(600)));
        drop(c);
        has.shrink_to(40);
        assert!(!b.goes(&has, 40, at(800)), "there is room for the first");
        // Sessions' variables: it wouldn't help.
        has.must_grow(60);
        assert!(!b.goes(&has, 40, at(900)) && !b.goes(&has, 40, at(9000)));
        drop((a, b));
    }

    /// Who has locks waits as long as others get their places, and not for one who never comes.
    #[test]
    fn the_queue_stands_when_nobody_has_got_a_place_for_a_while() {
        let line = Line::default();
        let (a, b) = (line.queue(20, 250), line.queue(20, 250));
        let at = |ms| began() + Duration::from_millis(ms);
        assert!(!b.stands(at(0), at(3000)) && b.stands(at(0), at(3001)));
        a.got(at(2900));
        drop(a);
        assert!(!b.stands(at(0), at(5900)) && b.stands(at(0), at(5901)));
        // Who comes later has waited for less long.
        assert!(!line.queue(20, 250).stands(at(5000), at(8000)));
    }

    fn began() -> Instant {
        static BEGAN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        *BEGAN.get_or_init(Instant::now)
    }
}
