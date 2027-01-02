//! Places for what a node does at once, and the line for them.
//!
//! - [`Places`]: so many in all, so many for one caller, and the last ones only for callers who have none. Whoever finds none waits in
//!   line; it goes on in the order they came, past those whose caller has as many as it may. Of those to plan in, one is never for what's
//!   known to take long.
//! - [`Work`]: a place to compute, on every processor but one. It's held only while there's something to compute: never while waiting for the
//!   client, the database or memory.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::Poll;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::Instant;

/// Requests of a read that start at once (refs, negotiation), of them one address's, and those for addresses that have none. They take
/// milliseconds.
const ASKS: (usize, usize, usize) = (8, 6, 2);
/// Requests that have long lists looked up, of them one caller's, and those for callers who have none.
pub(crate) const LOOKUPS: (usize, usize, usize) = (4, 2, 1);
/// Packs sent at once. One holds up to about 25 MiB: 400 MiB for all of them, within the memory budget.
const SENDS: usize = 16;
/// Of them one caller's: more clones of one build wait for each other.
const SENDS_EACH: usize = 8;
/// The last ones go only to callers who have none: whoever pulls once finds one, however many others clone.
const SENDS_FIRST: usize = 6;
/// Those who came without a token, together.
const SENDS_UNSIGNED: usize = 12;
/// Those of them whose address isn't known count as one caller, who has as many as there are besides the last ones.
const SENDS_UNKNOWN: usize = SENDS - SENDS_FIRST;
/// Packs unpacked at once as they arrive, of them one caller's, and those for callers who have none. Each has a thread for as long as its
/// client takes to send it.
pub(crate) const RECEIVES: (usize, usize, usize) = (64, 16, 16);
/// Requests passed on to another node, of them one address's, and those for addresses that have none.
const PASSES: (usize, usize, usize) = (64, 32, 16);
/// Packs planned at once, of them one caller's, and those whose caller isn't known. Planning mostly waits for the database, so it's no
/// [`Work`].
const PLANS: (usize, usize, usize) = (4, 2, 3);
/// Of them those of all who came without a token, together.
const PLANS_UNSIGNED: usize = 3;
/// Of all of them, and of those of all without a token: never for plans that are known to take long.
const PLANS_SHORT: usize = 1;
/// Waiting for one kind of place, of them one caller's, and besides those so many callers who have no place yet and aren't in line: as
/// with the places, there's some room kept for them. (Of those who wait to send, look up or pass on each has a thread.)
const LINE: (usize, usize, usize) = (48, 16, 16);
/// The same for lookups, which are short, and for what's passed on.
const LINE_LOOKUPS: (usize, usize, usize) = (24, 16, 8);
const LINE_PASSES: (usize, usize, usize) = (16, 16, 8);
/// The same for pushes, which wait without a thread.
const LINE_RECEIVES: (usize, usize, usize) = (256, 32, 32);
/// A pull stands in line as if it had come this much earlier: past the clones that came just before it, but not past them for good.
pub(crate) const AHEAD: Duration = Duration::from_secs(5);
/// How long one computes before whoever waits for the processor has a turn.
const TURN: Duration = Duration::from_millis(5);
/// Whoever waits this long for one goes before those who had less.
const PATIENT: Duration = Duration::from_secs(1);

/// Everything a node's git server has places for.
pub struct Gate {
    pub asks: Places,
    pub lookups: Places,
    pub sends: Places,
    pub receives: Places,
    pub passes: Places,
    pub plans: Places,
    closed: AtomicBool,
    work: Arc<Desks>,
}

impl Gate {
    pub(crate) fn new() -> Gate {
        // One less than there are: landings and pages need one too.
        let processors = std::thread::available_parallelism().map_or(1, |n| (n.get() - 1).max(1));
        Gate {
            asks: Places::new(ASKS.0, ASKS.2),
            lookups: Places(Arc::new(Inner { line: LINE_LOOKUPS, ..Inner::new(LOOKUPS.0, LOOKUPS.2) })),
            sends: Places(Arc::new(Inner { unsigned: SENDS_UNSIGNED, ..Inner::new(SENDS, SENDS_FIRST) })),
            receives: Places(Arc::new(Inner { line: LINE_RECEIVES, ..Inner::new(RECEIVES.0, RECEIVES.2) })),
            passes: Places(Arc::new(Inner { line: LINE_PASSES, ..Inner::new(PASSES.0, PASSES.2) })),
            plans: Places(Arc::new(Inner { unsigned: PLANS_UNSIGNED, short: PLANS_SHORT, ..Inner::new(PLANS.0, 0) })),
            closed: AtomicBool::new(false),
            work: Desks::new(processors),
        }
    }

    /// Nobody begins to wait in line any more, and whoever does is refused now: this node stops. (But for plans: as a rule their answer has
    /// begun, and no other node could go on with it.)
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        [&self.asks, &self.lookups, &self.sends, &self.receives, &self.passes].into_iter().for_each(Places::close);
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub(crate) fn work(&self) -> Work {
        Work { desks: self.work.clone(), had: Duration::ZERO, held: None }
    }
}

/// Who asks, in a request's extensions. Set only by the host, never from the wire.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Who {
    /// Whose token it came with.
    Token(Arc<str>),
    /// It came without one.
    Address(Arc<str>),
    Unknown,
}

/// A read that has a place to start, in its extensions.
#[derive(Clone)]
pub struct Asked {
    /// How long it may wait in line, for whatever it's for.
    pub until: Instant,
    place: Arc<Mutex<Option<Place>>>,
}

impl Asked {
    /// `None`: it found no place in time. (While the node stops it goes on without one, to whichever node has the repo next.)
    pub async fn new(gate: &Gate, who: &Who, wait: Duration) -> Option<Asked> {
        let until = Instant::now() + wait;
        let place = gate.asks.enter(who, ASKS.1, until).await;
        (place.is_some() || gate.is_closed()).then(|| Asked { until, place: Arc::new(Mutex::new(place)) })
    }

    /// It has started: somebody else may.
    pub fn started(&self) {
        let place = self.place.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(place);
    }

    /// Another node answers it: `false` if there are too many of those.
    pub async fn passed_on(&self, gate: &Gate, who: &Who) -> bool {
        self.started();
        let place = gate.passes.enter(who, PASSES.1, self.until).await;
        let found = place.is_some();
        *self.place.lock().unwrap_or_else(|e| e.into_inner()) = place;
        found
    }
}

/// In a fetch's extensions: what its host does once its pack is planned. Everything after that reads only what can't change.
#[derive(Clone)]
pub struct Planned(pub Arc<dyn Fn() + Send + Sync>);

/// So many places, and the line for them.
#[derive(Clone)]
pub struct Places(Arc<Inner>);

struct Inner {
    total: usize,
    /// Of them the last ones, for callers who have none.
    first: usize,
    /// Of them those of all who came without a token.
    unsigned: usize,
    /// Of both, those that aren't for what takes long.
    short: usize,
    /// Who may wait: [`LINE`].
    line: (usize, usize, usize),
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    taken: usize,
    unsigned: usize,
    by: HashMap<Who, usize>,
    /// Those that are taken, in the order they were.
    places: Vec<Taken>,
    line: VecDeque<Next>,
    came: u64,
    closed: bool,
}

struct Taken {
    id: u64,
    who: Who,
    /// What's done in it takes long ([`Place::is_long`]): the later that was known, the higher.
    long: Option<u64>,
    /// It was had for so long that others may want it back too ([`Place::was_long_enough`]).
    enough: bool,
    /// Whom in line it's given up for ([`Place::gives_way`]).
    goes_to: Option<u64>,
}

struct Next {
    id: u64,
    asked: Instant,
    /// When it came, or as if it had come then.
    since: Instant,
    who: Who,
    most: usize,
    /// It's known to take long.
    long: bool,
    tell: oneshot::Sender<Place>,
}

/// One place, given to the next in line when dropped.
pub struct Place {
    of: Arc<Inner>,
    id: u64,
}

/// Which place it is, for whoever may take it over.
pub(crate) struct Which(Weak<Inner>, u64);

impl State {
    fn take(&mut self, who: &Who, long: bool) -> u64 {
        self.taken += 1;
        self.unsigned += who.is_unsigned() as usize;
        *self.by.entry(who.clone()).or_default() += 1;
        self.came += 1;
        self.places.push(Taken { id: self.came, who: who.clone(), long: long.then_some(self.came), enough: false, goes_to: None });
        self.came
    }

    fn leave(&mut self, who: &Who) {
        self.taken -= 1;
        self.unsigned -= who.is_unsigned() as usize;
        if let Some(n) = self.by.get_mut(who) {
            *n -= 1;
            if *n == 0 {
                self.by.remove(who);
            }
        }
    }
}

impl Who {
    fn is_unsigned(&self) -> bool {
        !matches!(self, Who::Token(_))
    }
}

impl Inner {
    fn new(total: usize, first: usize) -> Inner {
        Inner { total, first, unsigned: total, short: 0, line: LINE, state: Mutex::default() }
    }

    /// Whether `who` can go on with what takes `long` or doesn't, if `given` were given back before.
    fn has_room(&self, st: &State, who: &Who, most: usize, long: bool, given: Option<&Taken>) -> bool {
        let whose = given.map(|p| &p.who);
        let taken = st.taken - whose.is_some() as usize;
        if long && self.short > 0 {
            let longs = |unsigned: bool| st.places.iter().filter(|p| p.long.is_some() && Some(p.id) != given.map(|g| g.id) && (p.who.is_unsigned() || !unsigned)).count();
            if longs(false) + self.short >= self.total || who.is_unsigned() && longs(true) + self.short >= self.unsigned {
                return false;
            }
        }
        if who.is_unsigned() && st.unsigned - whose.is_some_and(Who::is_unsigned) as usize >= self.unsigned {
            return false;
        }
        match st.by.get(who).copied().unwrap_or(0) - (whose == Some(who)) as usize {
            0 => taken < self.total && most > 0,
            has => taken < self.total - self.first && has < most,
        }
    }

    /// Whether there's room for `who` in line.
    fn may_wait(&self, st: &State, who: &Who) -> bool {
        let (all, each, first) = self.line;
        let theirs = st.line.iter().filter(|n| n.who == *who).count();
        if theirs == 0 && !st.by.contains_key(who) {
            return st.line.len() < all + first;
        }
        st.line.len() < all && theirs < each
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whoever can go on now does, `first` before the others.
    fn next(self: &Arc<Self>, mut first: Option<u64>) {
        loop {
            let (next, id) = {
                let mut st = self.lock();
                let can = |n: &Next| self.has_room(&st, &n.who, n.most, n.long, None);
                let first = first.take().and_then(|id| st.line.iter().position(|n| n.id == id && can(n)));
                let Some(i) = first.or_else(|| st.line.iter().position(can)) else { return };
                let next = st.line.remove(i).expect("in line");
                let id = st.take(&next.who, next.long);
                (next, id)
            };
            // (If it left meanwhile, its place comes back here and is given on.)
            let _ = next.tell.send(Place { of: self.clone(), id });
        }
    }
}

impl Places {
    /// `total` places, the last `first` of them for callers who have none.
    pub fn new(total: usize, first: usize) -> Places {
        Places(Arc::new(Inner::new(total, first)))
    }

    /// A place for `who`, who may have `most`, waiting for it until `until`. `None`: there was none, or too many wait already.
    pub async fn enter(&self, who: &Who, most: usize, until: Instant) -> Option<Place> {
        self.stand(who, most, until, Duration::ZERO, false).await
    }

    /// The same, for what's known to take `long` or isn't.
    pub(crate) async fn enter_for(&self, who: &Who, most: usize, until: Instant, long: bool) -> Option<Place> {
        self.stand(who, most, until, Duration::ZERO, long).await
    }

    /// The same, in line as if it had come `ahead` earlier.
    pub async fn enter_ahead(&self, who: &Who, most: usize, until: Instant, ahead: Duration) -> Option<Place> {
        self.stand(who, most, until, ahead, false).await
    }

    async fn stand(&self, who: &Who, most: usize, until: Instant, ahead: Duration, long: bool) -> Option<Place> {
        let (id, told) = {
            let mut st = self.0.lock();
            // (Nobody who could go on is in line: a place that comes free is given on at once.)
            if self.0.has_room(&st, who, most, long, None) {
                let id = st.take(who, long);
                return Some(Place { of: self.0.clone(), id });
            }
            if st.closed || !self.0.may_wait(&st, who) {
                return None;
            }
            st.came += 1;
            let (id, (tell, told)) = (st.came, oneshot::channel());
            let now = Instant::now();
            let since = now.checked_sub(ahead).unwrap_or(now);
            let at = st.line.partition_point(|n| n.since <= since);
            st.line.insert(at, Next { id, asked: now, since, who: who.clone(), most, long, tell });
            (id, told)
        };
        let _leaves = Leaves(&self.0, id);
        tokio::time::timeout_at(until, told).await.ok()?.ok()
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.0.lock().closed
    }

    pub(crate) fn close(&self) {
        let line = {
            let mut st = self.0.lock();
            st.closed = true;
            std::mem::take(&mut st.line)
        };
        drop(line);
    }

    /// How many are taken, and how many wait.
    pub fn count(&self) -> (usize, usize) {
        let st = self.0.lock();
        (st.taken, st.line.len())
    }

    /// Who has how many.
    pub fn callers(&self) -> Vec<(Who, usize)> {
        self.0.lock().by.iter().map(|(who, n)| (who.clone(), *n)).collect()
    }
}

impl Place {
    /// Whether somebody in line could go on if this one were given back.
    pub fn is_wanted(&self) -> bool {
        let st = self.of.lock();
        let Some(mine) = st.places.iter().find(|p| p.id == self.id) else { return false };
        st.line.iter().any(|n| self.of.has_room(&st, &n.who, n.most, n.long, Some(mine)))
    }

    /// What's done in it takes long: it may have to be given back for others.
    pub(crate) fn is_long(&self) {
        let mut st = self.of.lock();
        let last = st.came + 1;
        if let Some(p) = st.places.iter_mut().find(|p| p.id == self.id && p.long.is_none()) {
            p.long = Some(last);
            st.came = last;
        }
    }

    /// It was had for long enough: from now on it may go to any caller who comes first.
    pub(crate) fn was_long_enough(&self) {
        self.is_long();
        if let Some(p) = self.of.lock().places.iter_mut().find(|p| p.id == self.id) {
            p.enough = true;
        }
    }

    /// Whether this is the one to give back for somebody who has stood in line for `patience`: they get it then. One is given back at a
    /// time.
    ///
    /// - For what isn't known to take long, if it could go on in more places than one and what's done in all of those does: the one of
    ///   which that was known last, of a caller without a token if there is one. So what has gone on longest is done in the end, whoever
    ///   comes.
    /// - For a caller who has no place, the first that was taken of those that were had for long enough: of a caller with a token one they have besides
    ///   another, for anybody, and of one without theirs, for those who have a token.
    pub(crate) fn gives_way(&self, patience: Duration) -> bool {
        let mut st = self.of.lock();
        if st.places.iter().any(|p| p.goes_to.is_some()) {
            return false;
        }
        let could = |n: &Next, p: &Taken| self.of.has_room(&st, &n.who, n.most, n.long, Some(p));
        let waits = || st.line.iter().filter(|n| n.asked.elapsed() >= patience);
        let last = |n: &Next| {
            let places: Vec<&Taken> = st.places.iter().filter(|p| could(n, p)).collect();
            let last = places.iter().max_by_key(|p| (p.who.is_unsigned(), p.long))?;
            (places.len() > 1 && places.iter().all(|p| p.long.is_some())).then_some((last.id, n.id))
        };
        let first = |p: &Taken| {
            let more = !p.who.is_unsigned() && st.by.get(&p.who).is_some_and(|n| *n > 1);
            let may = |n: &&Next| (more || p.who.is_unsigned() && !n.who.is_unsigned()) && !st.by.contains_key(&n.who) && could(n, p);
            waits().find(may).map(|n| (p.id, n.id))
        };
        let given = waits().filter(|n| !n.long).find_map(last).or_else(|| st.places.iter().filter(|p| p.enough).find_map(first));
        let Some((_, to)) = given.filter(|(id, _)| *id == self.id) else { return false };
        if let Some(p) = st.places.iter_mut().find(|p| p.id == self.id) {
            p.goes_to = Some(to);
        }
        true
    }

    pub(crate) fn which(&self) -> Which {
        Which(Arc::downgrade(&self.of), self.id)
    }
}

impl Which {
    /// What's done in this place is for `who` too. If only strangers had it so far, it's `who`'s from here on: it counts as theirs, also
    /// beside one they have already, and stays so when they leave.
    pub(crate) fn is_for(&self, who: &Who) {
        let Some(of) = self.0.upgrade() else { return };
        {
            let mut st = of.lock();
            let Some(i) = st.places.iter().position(|p| p.id == self.1) else { return };
            if who.is_unsigned() || !st.places[i].who.is_unsigned() {
                return;
            }
            let before = std::mem::replace(&mut st.places[i].who, who.clone());
            st.leave(&before);
            st.taken += 1;
            *st.by.entry(who.clone()).or_default() += 1;
        }
        // (A stranger may have room now.)
        of.next(None);
    }
}

/// Out of the line, whichever way the wait ends.
struct Leaves<'a>(&'a Arc<Inner>, u64);

impl Drop for Leaves<'_> {
    fn drop(&mut self) {
        let left = {
            let mut st = self.0.lock();
            st.line.iter().position(|n| n.id == self.1).and_then(|i| st.line.remove(i))
        };
        drop(left);
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let goes_to = {
            let mut st = self.of.lock();
            st.places.iter().position(|p| p.id == self.id).and_then(|i| {
                let mine = st.places.remove(i);
                st.leave(&mine.who);
                mine.goes_to
            })
        };
        self.of.next(goes_to);
    }
}

/// How many packs of `who`'s are planned at once.
pub(crate) fn plans_of(who: &Who) -> usize {
    if *who == Who::Unknown { PLANS.2 } else { PLANS.1 }
}

/// How many packs of `who`'s are sent at once.
pub(crate) fn sends_of(who: &Who) -> usize {
    if *who == Who::Unknown { SENDS_UNKNOWN } else { SENDS_EACH }
}

/// The places to compute, and who waits for one.
pub(crate) struct Desks {
    state: Mutex<Computing>,
}

struct Computing {
    free: usize,
    came: u64,
    line: Vec<Waits>,
}

struct Waits {
    id: u64,
    /// How long it computed so far.
    had: Duration,
    since: Instant,
    tell: oneshot::Sender<Desk>,
}

/// One place to compute, given on when dropped.
struct Desk(Arc<Desks>);

impl Desks {
    fn new(places: usize) -> Arc<Desks> {
        Arc::new(Desks { state: Mutex::new(Computing { free: places, came: 0, line: Vec::new() }) })
    }

    fn lock(&self) -> MutexGuard<'_, Computing> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Drop for Desk {
    /// Whoever had the least so far goes on, so that a small fetch is through before the large ones; but nobody waits for long.
    fn drop(&mut self) {
        let next = {
            let mut st = self.0.lock();
            let next = (0..st.line.len()).min_by_key(|&i| (st.line[i].since.elapsed() < PATIENT, if st.line[i].since.elapsed() < PATIENT { st.line[i].had } else { Duration::ZERO }, st.line[i].id));
            match next {
                Some(i) => st.line.remove(i),
                None => {
                    st.free += 1;
                    return;
                }
            }
        };
        // (If it left meanwhile, its place comes back here and is given on.)
        let _ = next.tell.send(Desk(self.0.clone()));
    }
}

/// A place at a processor, for as long as there's something to compute.
pub struct Work {
    desks: Arc<Desks>,
    had: Duration,
    held: Option<(Desk, Instant)>,
}

impl Work {
    /// Before computing. Others have a turn first if this one had it for a while.
    pub async fn on(&mut self) {
        if self.held.as_ref().is_some_and(|(_, since)| since.elapsed() < TURN) {
            return;
        }
        self.rest();
        let (id, told) = {
            let mut st = self.desks.lock();
            if st.free > 0 {
                st.free -= 1;
                drop(st);
                self.held = Some((Desk(self.desks.clone()), Instant::now()));
                return;
            }
            st.came += 1;
            let (id, (tell, told)) = (st.came, oneshot::channel());
            st.line.push(Waits { id, had: self.had, since: Instant::now(), tell });
            (id, told)
        };
        struct Leaves<'a>(&'a Desks, u64);
        impl Drop for Leaves<'_> {
            fn drop(&mut self) {
                let left = {
                    let mut st = self.0.lock();
                    st.line.iter().position(|w| w.id == self.1).map(|i| st.line.remove(i))
                };
                drop(left);
            }
        }
        let _leaves = Leaves(&self.desks, id);
        let desk = told.await.expect("whoever leaves the line does it above");
        self.held = Some((desk, Instant::now()));
    }

    /// Whether there's a place at once: it's this one's then.
    pub fn on_now(&mut self) -> bool {
        if self.held.is_none() {
            let mut st = self.desks.lock();
            if st.free == 0 {
                return false;
            }
            st.free -= 1;
            drop(st);
            self.held = Some((Desk(self.desks.clone()), Instant::now()));
        }
        true
    }

    pub fn rest(&mut self) {
        if let Some((_, since)) = &self.held {
            self.had += since.elapsed();
        }
        self.held = None;
    }

    /// `f`, without the place unless it's ready at once. (Not for what blocks its thread: [`rest`](Self::rest) before that.)
    pub async fn waits<T>(&mut self, f: impl Future<Output = T>) -> T {
        let mut f = std::pin::pin!(f);
        if let Poll::Ready(v) = futures::poll!(f.as_mut()) {
            return v;
        }
        self.rest();
        f.await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn who(s: &str) -> Who {
        Who::Token(s.into())
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    /// In the order they came, but past those who have as many as they may; and whoever leaves the line holds nobody up.
    #[tokio::test]
    async fn the_line_goes_in_order_and_past_who_has_enough() {
        let p = Places::new(3, 0);
        let enter = |name: &'static str| {
            let p = p.clone();
            tokio::spawn(async move { p.enter(&who(name), 2, soon()).await })
        };
        let in_line = async |n: usize| while p.count().1 != n { tokio::task::yield_now().await };
        let mut a = vec![p.enter(&who("a"), 2, soon()).await.unwrap(), p.enter(&who("a"), 2, soon()).await.unwrap()];
        let a3 = enter("a");
        in_line(1).await;
        let b = p.enter(&who("b"), 2, soon()).await.expect("a's are enough, and there's one left");
        let gone = enter("c");
        in_line(2).await;
        let c = enter("c");
        in_line(3).await;
        gone.abort();
        in_line(2).await;
        drop(b);
        let c = c.await.unwrap().expect("past a, who has two");
        assert!(!a3.is_finished());
        a.pop();
        let a3 = a3.await.unwrap().expect("one of a's came free");
        assert_eq!(p.count(), (3, 0));
        drop((a, a3, c));
        assert_eq!((p.count(), p.callers().len()), ((0, 0), 0));
    }

    /// Thirty people who come while others have every place find room in line, and a place each after that, for a clone as for a long
    /// lookup. Whoever is in line already has no more than the rest of it.
    #[tokio::test]
    async fn a_burst_of_newcomers_has_room() {
        let gate = Gate::new();
        for p in [&gate.sends, &gate.lookups] {
            let mut others = Vec::new();
            while let Some(place) = p.enter(&who(&format!("other {}", others.len())), 1, Instant::now()).await {
                others.push(place);
            }
            let mut all = Vec::new();
            for i in 0..30 {
                all.push(in_line(p, who(&format!("p{i}"))).await);
            }
            assert!(p.enter(&who("p1"), 2, Instant::now()).await.is_none());
            drop(others);
            for next in all {
                assert!(next.await.unwrap().is_some());
            }
            assert_eq!(p.count(), (0, 0));
        }
    }

    /// A pull goes past the clones that came just before it, and not past one that has waited longer.
    #[tokio::test]
    async fn a_pull_goes_past_clones_that_just_came() {
        let p = Places::new(1, 0);
        let held = p.enter(&who("a"), 1, soon()).await.unwrap();
        let (tell, mut told) = tokio::sync::mpsc::unbounded_channel();
        let enter = |name: &'static str, ahead: u64| {
            let (p, tell) = (p.clone(), tell.clone());
            tokio::spawn(async move {
                let until = Instant::now() + Duration::from_secs(60);
                let place = p.enter_ahead(&who(name), 1, until, Duration::from_secs(ahead)).await;
                tell.send(name).unwrap();
                drop(place);
            })
        };
        for (n, (name, ahead)) in [("early", 0), ("clone", 0), ("pull", 2), ("next", 2)].into_iter().enumerate() {
            enter(name, ahead);
            while p.count().1 != n + 1 {
                tokio::task::yield_now().await;
            }
            tokio::time::sleep(Duration::from_millis(if n == 0 { 2_100 } else { 1 })).await;
        }
        drop(held);
        let mut order = Vec::new();
        for _ in 0..4 {
            order.push(told.recv().await.unwrap());
        }
        assert_eq!(order, ["early", "pull", "next", "clone"]);
    }

    /// The last places are for callers who have none, however many the others would like.
    #[tokio::test]
    async fn the_last_places_are_for_who_has_none() {
        let p = Places::new(5, 2);
        let now = || Instant::now() + Duration::from_millis(20);
        let mut has = Vec::new();
        for name in ["a", "a", "b"] {
            has.push(p.enter(&who(name), 3, now()).await.unwrap());
        }
        assert!(p.enter(&who("a"), 3, now()).await.is_none() && p.enter(&who("b"), 3, now()).await.is_none());
        has.push(p.enter(&who("c"), 3, now()).await.expect("the first of its own"));
        let waits = tokio::spawn({
            let p = p.clone();
            async move { p.enter(&who("b"), 3, soon()).await }
        });
        while p.count().1 == 0 {
            tokio::task::yield_now().await;
        }
        assert!(!has[0].is_wanted(), "four are taken: one less is still one too many");
        has.push(p.enter(&who("d"), 3, now()).await.unwrap());
        has.truncate(3);
        assert!(!waits.is_finished() && has[0].is_wanted());
        has.remove(0);
        assert!(waits.await.unwrap().is_some());

        // Whoever came without a token has some of them at most, all together.
        let p = Places(Arc::new(Inner { unsigned: 2, ..Inner::new(4, 0) }));
        let address = |n: usize| Who::Address(n.to_string().into());
        let has = [p.enter(&address(1), 3, now()).await.unwrap(), p.enter(&address(2), 3, now()).await.unwrap()];
        assert!(p.enter(&address(3), 3, now()).await.is_none() && p.enter(&Who::Unknown, 3, now()).await.is_none());
        assert!(p.enter(&who("a"), 3, now()).await.is_some());
        drop(has);
        assert!(p.enter(&address(3), 3, now()).await.is_some());
    }

    /// Waits in line, and is there when this returns.
    async fn in_line(p: &Places, who: Who) -> tokio::task::JoinHandle<Option<Place>> {
        in_line_for(p, who, false).await
    }

    async fn in_line_for(p: &Places, who: Who, long: bool) -> tokio::task::JoinHandle<Option<Place>> {
        let before = p.count().1;
        let next = tokio::spawn({
            let p = p.clone();
            async move { p.enter_for(&who, 2, soon(), long).await }
        });
        while p.count().1 == before {
            tokio::task::yield_now().await;
        }
        next
    }

    /// For whoever has waited a while, the first of those that were had for long is given back: a stranger's for somebody with a token, a
    /// second one of somebody's for anybody, and never the only one that a token has.
    #[tokio::test]
    async fn one_gives_way() {
        let p = Places::new(4, 0);
        let gives = |has: &[Place]| has.iter().map(|h| h.gives_way(Duration::ZERO)).collect::<Vec<_>>();
        let address = |n: usize| Who::Address(n.to_string().into());
        let mut has = Vec::new();
        for who in [who("a"), address(1), address(2), address(2)] {
            has.push(p.enter(&who, 2, soon()).await.unwrap());
        }
        has.iter().for_each(Place::was_long_enough);
        let stranger = in_line_for(&p, address(3), true).await;
        assert_eq!(gives(&has), [false; 4], "strangers wait for each other");
        let b = in_line_for(&p, who("b"), true).await;
        assert!(!has[1].gives_way(Duration::from_secs(5)), "only just come");
        assert_eq!(gives(&has), [false, true, false, false]);
        // It's for b, though the stranger came first.
        has.remove(1);
        let _b = b.await.unwrap().unwrap();
        assert_eq!(p.count(), (4, 1));
        let second = in_line_for(&p, who("a"), true).await;
        assert_eq!(gives(&has), [false; 3], "a has one already");
        second.abort();
        let _ = second.await;
        has.remove(1);
        let _stranger = stranger.await.unwrap().unwrap();
        // Two of one with a token: one of them is anybody's.
        has.remove(1);
        has.push(p.enter(&who("a"), 2, soon()).await.unwrap());
        let next = in_line_for(&p, address(4), true).await;
        assert_eq!(gives(&has), [true, false]);
        has.remove(0);
        assert!(next.await.unwrap().is_some());
    }

    /// What's known to take long leaves a place to others, with and without a token. If it was known too late, the last of them gives its
    /// place back once somebody has waited, one at a time, and the first keeps its own.
    #[tokio::test]
    async fn a_place_is_never_for_what_takes_long() {
        let plans = || Places(Arc::new(Inner { unsigned: 3, short: 1, ..Inner::new(4, 0) }));
        let address = |n: usize| Who::Address(n.to_string().into());
        let p = plans();
        let long = async |who: Who| p.enter_for(&who, 2, Instant::now(), true).await;
        let mut has = vec![long(address(1)).await.unwrap(), long(address(2)).await.unwrap()];
        assert!(long(address(3)).await.is_none(), "a stranger's");
        has.push(long(who("a")).await.unwrap());
        assert!(long(who("b")).await.is_none(), "anybody's");
        drop(p.enter(&address(3), 2, Instant::now()).await.expect("for a stranger"));
        drop(p.enter(&who("b"), 2, Instant::now()).await.expect("for one with a token"));

        // (A stranger's goes first, whichever was known last.)
        for (longs, short) in [([who("a"), address(1), who("b"), who("c")], who("d")), ([address(1), address(2), who("a"), who("b")], address(4))] {
            let p = plans();
            let mut has = Vec::new();
            for who in &longs {
                has.push(p.enter(who, 2, Instant::now()).await.unwrap());
            }
            has.iter().for_each(Place::is_long);
            let _next = in_line(&p, short).await;
            assert_eq!(has.iter().map(|h| h.gives_way(Duration::ZERO)).collect::<Vec<_>>(), [false, true, false, false]);
        }

        for (longs, short) in [([who("a"), who("b"), who("c"), address(1)], who("d")), ([who("a"), address(1), address(2), address(3)], address(4)), ([who("b"), who("a"), who("c"), who("a")], who("a"))] {
            let p = plans();
            let mut has = Vec::new();
            for who in &longs {
                has.push(p.enter(who, 2, Instant::now()).await.unwrap());
            }
            has.iter().take(3).for_each(Place::is_long);
            let first = in_line(&p, short.clone()).await;
            let gives = |has: &[Place]| has.iter().map(|h| h.gives_way(Duration::ZERO)).collect::<Vec<_>>();
            if short != who("a") {
                assert_eq!(gives(&has), [false; 4], "the last will be done soon");
            }
            has[3].is_long();
            assert!(!has[3].gives_way(Duration::from_secs(5)), "only just come");
            let second = in_line(&p, short.clone()).await;
            assert_eq!(gives(&has), [false, false, false, true]);
            assert_eq!(gives(&has), [false; 4], "one at a time");
            has.pop();
            let _first = first.await.unwrap().unwrap();
            assert_eq!(gives(&has), [false; 3], "a place is had by what doesn't take long");
            second.abort();
        }
    }

    /// Who joins with a token takes a stranger's place over, and it stays theirs: it's no stranger's any more, and it's the one they keep.
    #[tokio::test]
    async fn a_place_goes_over_to_a_token() {
        let p = Places(Arc::new(Inner { unsigned: 1, ..Inner::new(2, 0) }));
        let stranger = |n: usize| Who::Address(n.to_string().into());
        let has = p.enter(&stranger(1), 2, soon()).await.unwrap();
        has.was_long_enough();
        let next = in_line(&p, stranger(2)).await;
        has.which().is_for(&stranger(3));
        assert_eq!(p.callers(), [(stranger(1), 1)]);
        has.which().is_for(&who("a"));
        let next = next.await.unwrap().expect("a stranger's again");
        has.which().is_for(&who("b"));
        let b = in_line(&p, who("b")).await;
        assert!(!has.gives_way(Duration::ZERO));
        drop(next);
        let b = b.await.unwrap().unwrap();
        let mut callers = p.callers();
        callers.sort_by_key(|(who, _)| format!("{who:?}"));
        assert_eq!(callers, [(who("a"), 1), (who("b"), 1)]);
        drop((has, b));
        assert_eq!((p.count(), p.callers().len()), ((0, 0), 0));
    }

    /// The wait ends in time, and at once when the line is closed.
    #[tokio::test]
    async fn the_line_ends() {
        let p = Places::new(1, 0);
        let has = p.enter(&Who::Unknown, 1, soon()).await.unwrap();
        let began = Instant::now();
        assert!(p.enter(&who("a"), 1, began + Duration::from_millis(100)).await.is_none());
        assert!(began.elapsed() >= Duration::from_millis(100));
        let waits = tokio::spawn({
            let p = p.clone();
            async move { p.enter(&who("a"), 1, soon()).await.is_none() }
        });
        while p.count().1 == 0 {
            tokio::task::yield_now().await;
        }
        p.close();
        assert!(waits.await.unwrap());
        assert!(p.enter(&who("a"), 1, soon()).await.is_none(), "closed");
        let gate = Gate { asks: p.clone(), ..Gate::new() };
        assert!(Asked::new(&gate, &who("a"), Duration::ZERO).await.is_none());
        gate.close();
        assert!(Asked::new(&gate, &who("a"), Duration::ZERO).await.is_some(), "the node stops: another one answers");
        drop(has);
        assert!(p.enter(&who("a"), 1, soon()).await.is_some(), "without a wait it still goes on");
    }

    /// A place to compute is given back while its holder waits and after a turn, and goes to whoever had the least.
    #[tokio::test]
    async fn work_is_held_only_while_there_is_some() {
        let gate = Gate { work: Desks::new(1), ..Gate::new() };
        let free = || gate.work.lock().free;
        let mut a = gate.work();
        a.on().await;
        a.waits(async { assert_eq!(free(), 0) }).await;
        assert_eq!(free(), 0, "it didn't have to wait");
        a.waits(async { tokio::time::sleep(Duration::from_millis(1)).await; assert_eq!(free(), 1) }).await;

        a.on().await;
        let order = Arc::new(Mutex::new(Vec::new()));
        let others: Vec<_> = [30, 10, 20]
            .map(|had| {
                let (mut w, order) = (Work { had: Duration::from_millis(had), ..gate.work() }, order.clone());
                tokio::spawn(async move { w.on().await; order.lock().unwrap().push(had) })
            })
            .into();
        while gate.work.lock().line.len() < 3 {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(TURN * 3).await;
        a.on().await;
        a.rest();
        for o in others {
            o.await.unwrap();
        }
        assert_eq!(order.lock().unwrap()[0], 10);
        assert!(gate.work.lock().line.is_empty() && a.had >= TURN * 3);
    }
}
