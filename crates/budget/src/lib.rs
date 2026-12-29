//! What a node gives away, and to whom. Everything that a client or a worker can make rolld hold (memory, requests, sockets,
//! streams, processes) is counted against one [`Budget`] of its kind for as long as it's held, by a [`Hold`]. A budget has three
//! bounds: for the node, for one owner's databases together and for one database. And the more an owner holds, the less of the
//! node is open to them: its last quarter only to those who hold next to nothing, so that a few owners who take all they can
//! don't keep the others out (docs/databases/README.md, "What a node gives away").

pub mod cores;
pub mod line;

use parking_lot::Mutex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use tokio::sync::oneshot;
use tokio::time::Instant;

/// So many wait for a budget at a time. More are refused at once.
const WAITING: usize = 1000;
/// And so many of one owner's.
const WAITING_EACH: usize = 200;

/// For whom something is held.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Who {
    /// Whoever pays for the database. Databases whose owner isn't known are each their own.
    pub owner: Arc<str>,
    pub database: Arc<str>,
    /// How much of what one owner may have is theirs, in percent: their plan's. It is never less than
    /// one database may have: what fits a database fits for everybody.
    pub percent: u8,
}

impl Who {
    pub fn new(owner: &str, database: &str) -> Self {
        Who { owner: owner.into(), database: database.into(), percent: 100 }
    }

    pub fn with_percent(self, percent: u8) -> Self {
        Who { percent: percent.min(100), ..self }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Share {
    pub node: usize,
    /// One owner's databases together.
    pub owner: usize,
    pub database: usize,
}

pub struct Budget {
    share: Share,
    /// What holds next to nothing. (See `part`.)
    small: usize,
    /// What any database may have, whatever its owner's plan.
    least: usize,
    /// So many wait at a time, and so many of one owner's. More are refused at once.
    waiting: (usize, usize),
    /// All of it is one database's: whoever waits stands behind the first.
    one: bool,
    held: Mutex<Held>,
}

#[derive(Default)]
struct Held {
    all: Counts,
    /// What of that those hold who wait for more and keep what they have: [`Stays`].
    stay: Counts,
    /// How many of each database are [`Stays`], whether they wait just now or try once more.
    middle: HashMap<Arc<str>, usize>,
    /// In the order they came.
    waiting: VecDeque<Waiting>,
}

/// Nothing is kept for who holds nothing.
#[derive(Default)]
struct Counts {
    node: usize,
    owners: HashMap<Arc<str>, usize>,
    databases: HashMap<Arc<str>, usize>,
}

struct Waiting {
    who: Who,
    n: usize,
    to: oneshot::Sender<Hold>,
    /// A statement's place: behind those of its database who are [`Stays`].
    place: bool,
}

/// A bound was reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Full {
    #[error("this node is busy: try again in a moment")]
    Node,
    #[error("this account's databases have too much in progress at once")]
    Owner,
    #[error("this database has too much in progress at once")]
    Database,
}

impl Counts {
    fn count(&mut self, who: &Who, n: usize) {
        if n > 0 {
            self.node += n;
            *self.owners.entry(who.owner.clone()).or_default() += n;
            *self.databases.entry(who.database.clone()).or_default() += n;
        }
    }

    fn of(&self, who: &Who) -> (usize, usize) {
        (self.owners.get(&who.owner).copied().unwrap_or(0), self.databases.get(&who.database).copied().unwrap_or(0))
    }

    fn uncount(&mut self, who: &Who, n: usize) {
        if n == 0 {
            return;
        }
        self.node -= n;
        for (of, key) in [(&mut self.owners, &who.owner), (&mut self.databases, &who.database)] {
            if let Some(held) = of.get_mut(key) {
                *held -= n;
                if *held == 0 {
                    of.remove(key);
                    // Many at a time leave no room behind that nobody needs.
                    if of.capacity() > 64 && of.len() < of.capacity() / 8 {
                        of.shrink_to(of.len() * 2);
                    }
                }
            }
        }
    }
}

impl Budget {
    pub fn new(share: Share) -> Arc<Self> {
        Self::of_parts(share, share.owner / 256)
    }

    /// One that is given away in parts of about this size: an owner with one of them holds next to nothing.
    pub fn of_parts(share: Share, part: usize) -> Arc<Self> {
        Self::make(share, part, share.database, (WAITING, WAITING_EACH))
    }

    /// The same for one database alone, for which `waiting` may wait at a time.
    pub fn of_one(size: usize, waiting: usize) -> Arc<Self> {
        let share = Share { node: size, owner: size, database: size };
        Arc::new(Budget { share, small: 1, least: size, waiting: (waiting, waiting), one: true, held: Mutex::default() })
    }

    /// One in which an owner's percentage counts for each of their databases too, but no database has less
    /// than `least`: what the largest thing takes that everybody may ask for.
    pub fn for_plans(share: Share, least: usize) -> Arc<Self> {
        Self::make(share, share.owner / 256, least.min(share.database), (WAITING, WAITING_EACH))
    }

    fn make(share: Share, small: usize, least: usize, waiting: (usize, usize)) -> Arc<Self> {
        Arc::new(Budget { share, small: small.max(1), least, waiting, one: false, held: Mutex::default() })
    }

    /// `n` of it, now or not at all.
    pub fn take(self: &Arc<Self>, who: &Who, n: usize) -> Result<Hold, Full> {
        self.add(&mut self.held.lock(), who, n)?;
        Ok(self.hold(who, n))
    }

    /// `n` of it, as soon as there is so much, but no later than `until`. Those of the same owner or database get it in the order
    /// they asked in; only who asks for next to nothing doesn't stand behind the others.
    pub async fn wait(self: &Arc<Self>, who: &Who, n: usize, until: Instant) -> Result<Hold, Full> {
        self.wait_as(who, n, until, false).await
    }

    async fn wait_as(self: &Arc<Self>, who: &Who, n: usize, until: Instant, place: bool) -> Result<Hold, Full> {
        let mut got = {
            let mut h = self.held.lock();
            let first = !place || !h.middle.contains_key(&who.database);
            if first && (h.waiting.is_empty() || n <= self.small) && self.add(&mut h, who, n).is_ok() {
                return Ok(self.hold(who, n));
            }
            let (to, got) = oneshot::channel();
            let (all, each) = self.waiting;
            if self.one && h.waiting.len() >= all {
                h.waiting.retain(|w| !w.to.is_closed());
            }
            let theirs = || h.waiting.iter().filter(|w| w.who.owner == who.owner && !w.to.is_closed()).count();
            // (Who doesn't get in line mustn't cost a walk along it.)
            if h.waiting.len() >= all || until <= Instant::now() || theirs() >= each {
                return self.add(&mut h, who, n).map(|()| self.hold(who, n));
            }
            h.waiting.push_back(Waiting { who: who.clone(), n, to, place });
            InLine { of: self, got, waits: true }
        };
        self.grant();
        match tokio::time::timeout_at(until, &mut got.got).await {
            Ok(Ok(hold)) => {
                got.waits = false;
                Ok(hold)
            }
            _ => {
                drop(got);
                self.take(who, n)
            }
        }
    }

    /// Nothing yet: a hold that is to grow.
    pub fn nothing(self: &Arc<Self>, who: &Who) -> Hold {
        self.hold(who, 0)
    }

    /// How much more there is for them now.
    pub fn left(&self, who: &Who) -> usize {
        let h = self.held.lock();
        let (owner, database) = h.all.of(who);
        let node = self.part(owner.saturating_add(self.small)).saturating_sub(h.all.node);
        let (its, owners) = self.bounds(who);
        node.min(owners.saturating_sub(owner)).min(its.saturating_sub(database))
    }

    pub fn share(&self) -> Share {
        self.share
    }

    /// How much is held now, of the whole node.
    pub fn held(&self) -> usize {
        self.held.lock().all.node
    }

    fn hold(self: &Arc<Self>, who: &Who, n: usize) -> Hold {
        Hold { budget: self.clone(), who: who.clone(), n, and: None }
    }

    /// What this database may have, and all of its owner's.
    fn bounds(&self, who: &Who) -> (usize, usize) {
        let part = |n: usize| (n as u128 * who.percent as u128 / 100) as usize;
        let database = part(self.share.database).max(self.least);
        (database, part(self.share.owner).max(database.min(self.share.owner)))
    }

    /// How far the node may be filled by an owner who holds so much then.
    fn part(&self, owner: usize) -> usize {
        let node = self.share.node;
        let part = if owner <= self.small {
            node
        } else if owner <= self.small.saturating_mul(16) {
            node / 4 * 3 + node % 4
        } else {
            node / 2
        };
        // (Shares so large that nothing is left for others leave nothing.)
        part.max(self.share.owner.min(node))
    }

    fn add(&self, h: &mut Held, who: &Who, n: usize) -> Result<(), Full> {
        self.allows(&h.all, who, n)?;
        h.all.count(who, n);
        Ok(())
    }

    /// Whether `n` more would be within the bounds, if `h` were what is held.
    fn allows(&self, h: &Counts, who: &Who, n: usize) -> Result<(), Full> {
        let (owner, database) = h.of(who);
        self.within((h.node, owner, database), who, n)
    }

    /// The same of what the node, their owner and their database hold.
    fn within(&self, (node, owner, database): (usize, usize, usize), who: &Who, n: usize) -> Result<(), Full> {
        let sum = |held: usize| held.checked_add(n);
        let (its, owners) = self.bounds(who);
        if sum(database).is_none_or(|n| n > its) {
            return Err(Full::Database);
        }
        let Some(owner) = sum(owner).filter(|n| *n <= owners) else { return Err(Full::Owner) };
        if sum(node).is_none_or(|n| n > self.part(owner)) {
            return Err(Full::Node);
        }
        Ok(())
    }

    /// Give those who wait what is free. Nobody gets something that one before them waits for: of the same database or owner, or
    /// one to whom at least as much of the node is open. Nor does a statement get a place
    /// while somebody of its database waits with what they have; whoever stands behind it doesn't wait for that.
    fn grant(self: &Arc<Self>) {
        let mut granted = vec![];
        {
            let mut h = self.held.lock();
            if h.waiting.is_empty() {
                return;
            }
            // (Many of one database may wait, and all may give up at once: only the first is looked at.)
            while self.one && let Some(w) = h.waiting.pop_front() {
                if w.to.is_closed() {
                    continue;
                }
                if self.add(&mut h, &w.who, w.n).is_err() {
                    h.waiting.push_front(w);
                    break;
                }
                granted.push((w.to, self.hold(&w.who, w.n)));
            }
            let (mut owners, mut databases, mut node) = (HashSet::new(), HashSet::new(), None);
            let all = if self.one { VecDeque::new() } else { std::mem::take(&mut h.waiting) };
            for w in all {
                if w.to.is_closed() {
                    continue;
                }
                if w.place && h.middle.contains_key(&w.who.database) {
                    h.waiting.push_back(w);
                    continue;
                }
                let part = self.part(h.all.of(&w.who).0.saturating_add(w.n));
                if w.n <= self.small || !(owners.contains(&w.who.owner) || databases.contains(&w.who.database) || node.is_some_and(|before| before >= part)) {
                    match self.add(&mut h, &w.who, w.n) {
                        Ok(()) => {
                            granted.push((w.to, self.hold(&w.who, w.n)));
                            continue;
                        }
                        Err(Full::Database) => _ = databases.insert(w.who.database.clone()),
                        Err(Full::Owner) => _ = owners.insert(w.who.owner.clone()),
                        Err(Full::Node) => node = node.max(Some(part)),
                    }
                }
                h.waiting.push_back(w);
            }
        }
        for (to, hold) in granted {
            // (One that has just gone gives it back here.)
            let _ = to.send(hold);
        }
    }

    fn give_back(self: &Arc<Self>, who: &Who, n: usize) {
        if n == 0 {
            return;
        }
        self.held.lock().all.uncount(who, n);
        self.grant();
    }
}

/// A place in the queue. Who gives up leaves it at once: others stand behind it, or find it full.
struct InLine<'a> {
    of: &'a Arc<Budget>,
    got: oneshot::Receiver<Hold>,
    waits: bool,
}

impl Drop for InLine<'_> {
    fn drop(&mut self) {
        if self.waits {
            self.got.close();
            self.of.grant();
        }
    }
}

/// Somebody who waits for more of a budget and keeps what they have, from [`Stays::may`] on until they don't.
///
/// Those of several databases never all wait for each other, whosever they are. (In one database [`line`] sees to it.) One may wait
/// only if what they lack would be within the bounds once everybody was gone who doesn't wait like that, and all of their own
/// database. Of those who stood in a circle one would have come last, and seen that only the others in it could help: that one
/// is refused, and gives back what they have. (Who doesn't wait here can
/// stay for long, or wait for something else that one of these has. What sessions and open transactions keep isn't seen
/// across databases. Only the time ends such a wait.)
pub struct Stays {
    budget: Arc<Budget>,
    who: Who,
    n: usize,
}

impl Stays {
    /// Whether they may wait (on) for `lacks` more, holding `has`. It is to be asked again and again: those who could help may
    /// begin to wait themselves.
    pub fn may(&mut self, has: usize, lacks: usize) -> bool {
        // One lock for both, or two who ask at one moment wouldn't see each other.
        let mut h = self.budget.held.lock();
        h.stay.uncount(&self.who, std::mem::take(&mut self.n));
        let (owner, database) = h.stay.of(&self.who);
        let others = (h.stay.node - database, owner - database, 0);
        let may = has.checked_add(lacks).is_some_and(|n| self.budget.within(others, &self.who, n).is_ok());
        if may {
            self.n = has;
            h.stay.count(&self.who, has);
        }
        may
    }

    /// They go on, for now at least.
    pub fn go_on(&mut self) {
        if self.n > 0 {
            self.budget.held.lock().stay.uncount(&self.who, std::mem::take(&mut self.n));
        }
    }
}

impl Drop for Stays {
    fn drop(&mut self) {
        self.go_on();
        let last = {
            let mut h = self.budget.held.lock();
            let n = h.middle.get_mut(&self.who.database).expect("counted since it was made");
            *n -= 1;
            *n == 0 && h.middle.remove(&self.who.database).is_some()
        };
        // Those in the queue had to wait for it.
        if last {
            self.budget.grant();
        }
    }
}

/// What is held of a budget, until it's dropped.
pub struct Hold {
    budget: Arc<Budget>,
    who: Who,
    n: usize,
    /// More, of another budget: what was joined to it.
    and: Option<Box<Hold>>,
}

impl Hold {
    /// Less than a quarter of what one database may have is left for this one.
    pub fn is_short(&self) -> bool {
        self.budget.left(&self.who) < self.budget.bounds(&self.who).0 / 4
    }

    /// So much of the same budget for the same database, as a hold of its own: [`Budget::wait`].
    pub async fn wait_more(&self, n: usize, until: Instant) -> Result<Hold, Full> {
        self.budget.wait(&self.who, n, until).await
    }

    /// The same for a statement that is to begin again and keeps next to nothing: it lets those of its database go first who wait
    /// with what they have ([`Stays`]).
    pub async fn wait_for_place(&self, n: usize, until: Instant) -> Result<Hold, Full> {
        self.budget.wait_as(&self.who, n, until, true).await
    }

    /// One that is to hold `n` in all would go past somebody of the same database or owner who waits. (Never for next
    /// to nothing.)
    pub fn goes_past(&self, n: usize) -> bool {
        n > self.budget.small && self.budget.held.lock().waiting.iter().any(|w| !w.to.is_closed() && (w.who.database == self.who.database || w.who.owner == self.who.owner))
    }

    /// Whether [`Hold::grow`] by so much would be allowed now. (What is [`Hold::left`] is no promise: more of the node is open to
    /// who asks for little.)
    pub fn fits(&self, n: usize) -> bool {
        self.budget.allows(&self.budget.held.lock().all, &self.who, n).is_ok()
    }

    /// How much more this one's database could have now if `goes` of what it holds went back.
    pub fn could_have(&self, goes: usize) -> usize {
        let b = &self.budget;
        let (its, owners) = b.bounds(&self.who);
        let h = b.held.lock();
        let (owner, database) = h.all.of(&self.who);
        let [node, owner, database] = [h.all.node, owner, database].map(|held| held.saturating_sub(goes));
        // Who holds little then may fill more of the node.
        let node = [b.small, b.small.saturating_mul(16), usize::MAX].map(|holds| b.part(holds).saturating_sub(node).min(holds.saturating_sub(owner)));
        node.into_iter().max().unwrap_or(0).min(owners.saturating_sub(owner)).min(its.saturating_sub(database))
    }

    /// How many of this one's database are in the queue for a place.
    pub fn in_queue(&self) -> usize {
        self.budget.held.lock().waiting.iter().filter(|w| w.place && w.who.database == self.who.database && !w.to.is_closed()).count()
    }

    /// For one who has to wait for more and keep what they have. Until it is dropped no statement of the same database
    /// that stands in the queue gets a place.
    pub fn stays(&self) -> Stays {
        *self.budget.held.lock().middle.entry(self.who.database.clone()).or_default() += 1;
        Stays { budget: self.budget.clone(), who: self.who.clone(), n: 0 }
    }

    /// [`Budget::left`] of whose this is.
    pub fn left(&self) -> usize {
        self.budget.left(&self.who)
    }

    /// The most that this one's database may hold in all, and what it holds now.
    pub fn of_database(&self) -> (usize, usize) {
        let (database, owner) = self.budget.bounds(&self.who);
        (database.min(owner), self.budget.held.lock().all.of(&self.who).1)
    }

    pub fn size(&self) -> usize {
        self.n + self.and.as_ref().map_or(0, |a| a.size())
    }

    pub fn grow(&mut self, n: usize) -> Result<(), Full> {
        self.budget.add(&mut self.budget.held.lock(), &self.who, n)?;
        self.n += n;
        Ok(())
    }

    /// Count `n` more that are there already, over the bounds if it must be: the next who asks is refused.
    pub fn must_grow(&mut self, n: usize) {
        self.budget.held.lock().all.count(&self.who, n);
        self.n += n;
    }

    /// Give back all but `n`.
    pub fn shrink_to(&mut self, n: usize) {
        let own = self.n.min(n);
        if let Some(and) = &mut self.and {
            and.shrink_to(n - own);
            if and.size() == 0 {
                self.and = None;
            }
        }
        self.budget.give_back(&self.who, self.n - own);
        self.n = own;
    }

    /// Part of it, up to `n`, as a hold of its own.
    pub fn split(&mut self, n: usize) -> Hold {
        let own = n.min(self.n);
        self.n -= own;
        let mut part = self.budget.hold(&self.who, own);
        if let Some(and) = self.and.as_mut().filter(|_| own < n) {
            part.join(and.split(n - own));
        }
        part
    }

    /// Two become one.
    pub fn join(&mut self, mut other: Hold) {
        if let Some(and) = other.and.take() {
            self.join(*and);
        }
        if Arc::ptr_eq(&self.budget, &other.budget) && self.who == other.who {
            self.n += std::mem::take(&mut other.n);
        } else if other.n > 0 {
            match &mut self.and {
                Some(and) => and.join(other),
                none => *none = Some(Box::new(other)),
            }
        }
    }
}

impl std::fmt::Debug for Hold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Hold({})", self.size())
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.budget.give_back(&self.who, self.n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn nothing_is_left(b: &Budget) -> bool {
        let h = b.held.lock();
        [&h.all, &h.stay].iter().all(|c| c.node == 0 && c.owners.is_empty() && c.databases.is_empty()) && h.middle.is_empty() && h.waiting.is_empty()
    }

    #[tokio::test(start_paused = true)]
    async fn who_gives_up_leaves_the_queue() {
        let (b, who) = (Budget::of_one(100, 10), Who::new("a", "a"));
        let first = b.take(&who, 60).unwrap();
        let wait = |n, seconds| {
            let (b, who) = (b.clone(), who.clone());
            tokio::spawn(async move { b.wait(&who, n, Instant::now() + Duration::from_secs(seconds)).await.map(|h| (h, Instant::now())) })
        };
        let began = Instant::now();
        // Ten ask for more than is left, and nobody else gets in line.
        let many: Vec<_> = (0..9).map(|_| wait(50, 1)).chain([wait(50, 100)]).collect();
        tokio::task::yield_now().await;
        assert!(wait(50, 100).await.unwrap().is_err());
        tokio::time::sleep(Duration::from_secs(2)).await;
        // Nine have given up. What fits stands behind the one that is left, until it goes too: by itself or because nobody asks any more.
        let small = wait(30, 100);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!small.is_finished());
        many[9].abort();
        assert_eq!(small.await.unwrap().unwrap().1 - began, Duration::from_secs(4));
        drop(first);
        assert!(nothing_is_left(&b));
    }

    #[tokio::test]
    async fn nobody_takes_what_others_need() {
        let small = Budget::new(Share { node: 200, owner: 40, database: 5 });
        let part = |percent, database: &str| Who::new("o", database).with_percent(percent);
        let _held = (small.take(&part(25, "a"), 5).unwrap(), small.take(&part(25, "b"), 5).unwrap());
        assert_eq!(small.take(&part(25, "c"), 1).unwrap_err(), Full::Owner, "a quarter of 40 is taken");
        assert!(small.take(&part(100, "c"), 5).is_ok());
        assert!(Budget::new(Share { node: 200, owner: 40, database: 5 }).take(&part(1, "a"), 5).is_ok(), "one database's worth is everybody's");

        let b = Budget::new(Share { node: 20, owner: 6, database: 4 });
        let (a1, a2, c) = (Who::new("a", "1"), Who::new("a", "2"), Who::new("c", "3"));
        let mut one = b.take(&a1, 3).unwrap();
        assert_eq!(b.take(&a1, 2).unwrap_err(), Full::Database);
        let two = b.take(&a2, 3).unwrap();
        assert_eq!(one.grow(1).unwrap_err(), Full::Owner);
        let mut three = b.take(&c, 4).unwrap();
        // One that waits gets it as soon as it's there, or gives up in time.
        let until = Instant::now() + Duration::from_millis(50);
        assert_eq!(b.wait(&a1, 1, until).await.unwrap_err(), Full::Owner);
        let (got, ()) = tokio::join!(b.wait(&a1, 1, Instant::now() + Duration::from_secs(5)), async { drop(two) });
        one.join(got.unwrap());
        // Holds of two budgets are one, and each part goes back to where it's from.
        let other = Budget::new(Share { node: 9, owner: 9, database: 9 });
        three.join(other.take(&c, 5).unwrap());
        let part = three.split(6);
        assert_eq!((three.size(), part.size(), b.held(), other.held()), (3, 6, 8, 5));
        three.shrink_to(1);
        assert_eq!((three.size(), b.held(), other.held()), (1, 8, 3));
        drop((one, part, three));
        assert!(nothing_is_left(&b) && nothing_is_left(&other));
        // What is there already is counted, and nobody gets more until it's gone.
        let mut all = b.nothing(&a1);
        assert_eq!((b.left(&a1), all.size()), (4, 0));
        all.must_grow(9);
        assert_eq!((b.left(&a1), b.left(&c), b.take(&a2, 1).unwrap_err()), (0, 4, Full::Owner));
        all.shrink_to(1);
        assert_eq!(b.left(&a1), 3);
        drop(all);
        assert!(nothing_is_left(&b));
    }

    /// A plan's part counts for each database, down to what everybody has.
    #[test]
    fn a_smaller_plan_has_less_for_one_database_too() {
        let b = Budget::for_plans(Share { node: 1000, owner: 200, database: 200 }, 30);
        for (percent, most) in [(100, 200), (50, 100), (25, 50), (5, 30)] {
            let who = Who::new("o", "d").with_percent(percent);
            assert_eq!(b.left(&who), most);
            assert!(b.take(&who, most).is_ok() && b.take(&who, most + 1).is_err());
            let half = b.take(&who, most / 2).unwrap();
            assert!(!half.is_short() && b.take(&Who::new("o", "e").with_percent(percent), most).is_err());
        }
    }

    /// One owner can't have the whole queue.
    #[tokio::test(start_paused = true)]
    async fn an_owner_waits_in_a_part_of_the_queue() {
        let b = Budget::of_parts(Share { node: 100, owner: 10, database: 10 }, 1);
        let (one, other) = (Who::new("one", "1"), Who::new("other", "2"));
        let _held = (b.take(&one, 10).unwrap(), b.take(&other, 10).unwrap());
        let until = Instant::now() + Duration::from_millis(300);
        let ask = |who: &Who, n: usize| { let (b, who) = (b.clone(), who.clone()); async move { b.wait(&who, n, until).await.map(drop) } };
        let mut all: Vec<_> = (0..WAITING_EACH + 50).map(|_| tokio::spawn(ask(&one, 5))).collect();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(all.iter().filter(|t| t.is_finished()).count(), 50, "refused at once");
        all.push(tokio::spawn(ask(&other, 5)));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!all.last().unwrap().is_finished(), "another waits");
        futures_done(all).await;
        assert_eq!(b.held(), 20);
    }

    async fn futures_done(all: Vec<tokio::task::JoinHandle<Result<(), Full>>>) {
        for t in all {
            assert!(t.await.unwrap().is_err());
        }
    }

    #[tokio::test]
    async fn they_get_it_in_order() {
        let b = Budget::of_parts(Share { node: 200, owner: 50, database: 40 }, 1);
        let (a, other) = (Who::new("a", "1"), Who::new("b", "2"));
        let first = b.take(&a, 30).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        let order = Mutex::new(vec![]);
        let one = |name, n| {
            let (b, a, order) = (&b, &a, &order);
            async move {
                let h = b.wait(a, n, until).await.unwrap();
                order.lock().push(name);
                tokio::time::sleep(Duration::from_millis(20)).await;
                drop(h);
            }
        };
        let gone = tokio::time::timeout(Duration::from_millis(20), b.wait(&a, 40, until));
        assert!(gone.await.is_err());
        tokio::join!(biased; one("large", 40), one("fits, but came later", 10), one("next to nothing", 1), async {
            // Another owner doesn't stand behind them.
            drop(b.wait(&other, 40, until).await.unwrap());
            order.lock().push("other");
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop(first);
        });
        assert_eq!(*order.lock(), ["next to nothing", "other", "large", "fits, but came later"]);
        assert!(nothing_is_left(&b));
    }

    /// Who holds something asks for more in its own name, and sees that somebody waits.
    #[tokio::test(start_paused = true)]
    async fn a_hold_waits_for_more() {
        let b = Budget::new(Share { node: 1000, owner: 1000, database: 100 });
        let (a, other) = (Who::new("o", "a"), Who::new("p", "c"));
        let first = b.take(&a, 80).unwrap();
        assert_eq!((first.of_database(), first.goes_past(50)), ((100, 80), false));
        let nothing = b.nothing(&a);
        let waits = tokio::spawn(async move { nothing.wait_more(60, Instant::now() + Duration::from_secs(5)).await.map(|h| h.size()) });
        tokio::task::yield_now().await;
        assert!(first.goes_past(90) && !first.goes_past(1) && !b.nothing(&other).goes_past(90));
        drop(first);
        assert_eq!(waits.await.unwrap(), Ok(60));
    }

    /// Three owners on a node of which each may have half.
    #[test]
    fn those_who_wait_and_keep_what_they_have_never_stand_in_a_circle() {
        let all = Budget::new(Share { node: 800, owner: 400, database: 300 });
        let of = |owner: &str, db: &str| all.nothing(&Who::new(owner, db));
        let (a, a2, b, c) = (of("a", "1"), of("a", "2"), of("b", "3"), of("c", "4"));
        let (mut wa, mut wa2, mut wb, mut wc) = (a.stays(), a2.stays(), b.stays(), c.stays());
        // 400 of the node are open to each. Whoever else holds something isn't asked: they will be gone.
        assert!(wa.may(200, 100));
        assert!(!wb.may(150, 60), "200, 150 and 60 are more than 400, and both would wait");
        assert!(wb.may(150, 50));
        assert!(!wc.may(40, 20) && wc.may(40, 10));
        // The first turns out to lack more, now that the others wait too: there is nobody left who could help.
        assert!(!wa.may(200, 20) && wa.may(200, 10));
        wb.go_on();
        assert!(wa.may(200, 100));
        // One owner's databases, and a database alone.
        drop((wb, wc));
        assert!(!wa2.may(150, 60) && wa2.may(150, 50));
        drop(wa2);
        assert!(!wa.may(250, 60) && wa.may(250, 50));
        drop(wa);
        assert!(nothing_is_left(&all));
    }

    /// What a database could have beside others is what it would be given then, and not a byte more.
    #[test]
    fn what_could_be_had_is_as_much_as_there_would_be() {
        let all = Budget::of_parts(Share { node: 1000, owner: 400, database: 300 }, 10);
        for others in [0, 550, 650, 720, 900, 995, 1000] {
            for (own, goes) in [(0, 0), (5, 0), (5, 5), (100, 0), (100, 60), (290, 290)] {
                let (mut of_others, mut mine) = (all.nothing(&Who::new("others", "others")), all.nothing(&Who::new("a", "a")));
                of_others.must_grow(others);
                mine.must_grow(own);
                let could = mine.could_have(goes);
                mine.shrink_to(own - goes);
                assert!(could == 0 || mine.fits(could), "{others} {own} {goes}: {could}");
                assert!(!mine.fits(could + 1), "{others} {own} {goes}: {could}");
            }
        }
    }

    /// Somebody who holds little may fill more of the node than with what they ask for: `fits` says what `grow` will.
    #[test]
    fn what_is_left_is_no_promise_and_what_fits_is() {
        let b = Budget::new(Share { node: 1 << 30, owner: 256 << 20, database: 256 << 20 });
        let mut others = Vec::new();
        for owner in ["b", "c", "d"] {
            let mut h = b.nothing(&Who::new(owner, owner));
            h.must_grow(205 << 20);
            others.push(h);
        }
        let mut mine = b.nothing(&Who::new("a", "a"));
        let n = 100 << 20;
        assert!(mine.left() >= n && !mine.fits(n) && mine.grow(n) == Err(Full::Node), "{}", mine.left() >> 20);
        others.pop();
        assert!(mine.fits(n) && mine.grow(n).is_ok());
    }
}
