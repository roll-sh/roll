//! Places for what a node does at once, and the line for them.
//!
//! - [`Places`]: so many in all, so many for one caller, and the last ones only for callers who have none. Whoever finds none waits in
//!   line; it goes on in the order they came, past those whose caller has as many as it may.
//! - [`Work`]: a place to compute, on every processor but one. It's held only while there's something to compute: never while waiting for the
//!   client, the database or memory.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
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
/// Requests passed on to another node, of them one address's, and those for addresses that have none.
const PASSES: (usize, usize, usize) = (64, 32, 16);
/// Packs planned at once, of them one caller's, and those whose caller isn't known. Planning mostly waits for the database, so it's no
/// [`Work`].
const PLANS: (usize, usize, usize) = (4, 2, 3);
/// Waiting for one kind of place, and of them one caller's. (Each has a thread.)
const LINE: (usize, usize) = (64, 16);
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
            lookups: Places::new(LOOKUPS.0, LOOKUPS.2),
            sends: Places(Arc::new(Inner { unsigned: SENDS_UNSIGNED, ..Inner::new(SENDS, SENDS_FIRST) })),
            passes: Places::new(PASSES.0, PASSES.2),
            plans: Places::new(PLANS.0, 0),
            closed: AtomicBool::new(false),
            work: Desks::new(processors),
        }
    }

    /// Nobody begins to wait in line any more, and whoever does is refused now: this node stops.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        [&self.asks, &self.lookups, &self.sends, &self.passes].into_iter().for_each(Places::close);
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
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    taken: usize,
    unsigned: usize,
    by: HashMap<Who, usize>,
    line: VecDeque<Next>,
    came: u64,
    closed: bool,
}

struct Next {
    id: u64,
    /// When it came, or as if it had come then.
    since: Instant,
    who: Who,
    most: usize,
    tell: oneshot::Sender<Place>,
}

/// One place, given to the next in line when dropped.
pub struct Place {
    of: Arc<Inner>,
    who: Who,
}

impl State {
    fn take(&mut self, who: &Who) {
        self.taken += 1;
        self.unsigned += who.is_unsigned() as usize;
        *self.by.entry(who.clone()).or_default() += 1;
    }
}

impl Who {
    fn is_unsigned(&self) -> bool {
        !matches!(self, Who::Token(_))
    }
}

impl Inner {
    fn new(total: usize, first: usize) -> Inner {
        Inner { total, first, unsigned: total, state: Mutex::default() }
    }

    /// Whether `who` can go on, if `whose` gave one place back before.
    fn has_room(&self, st: &State, who: &Who, most: usize, whose: Option<&Who>) -> bool {
        let taken = st.taken - whose.is_some() as usize;
        if who.is_unsigned() && st.unsigned - whose.is_some_and(Who::is_unsigned) as usize >= self.unsigned {
            return false;
        }
        match st.by.get(who).copied().unwrap_or(0) - (whose == Some(who)) as usize {
            0 => taken < self.total && most > 0,
            has => taken < self.total - self.first && has < most,
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whoever can go on now does.
    fn next(self: &Arc<Self>) {
        loop {
            let next = {
                let mut st = self.lock();
                let Some(i) = st.line.iter().position(|n| self.has_room(&st, &n.who, n.most, None)) else { return };
                let next = st.line.remove(i).expect("in line");
                st.take(&next.who);
                next
            };
            // (If it left meanwhile, its place comes back here and is given on.)
            let _ = next.tell.send(Place { of: self.clone(), who: next.who });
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
        self.enter_ahead(who, most, until, Duration::ZERO).await
    }

    /// The same, in line as if it had come `ahead` earlier.
    pub async fn enter_ahead(&self, who: &Who, most: usize, until: Instant, ahead: Duration) -> Option<Place> {
        let (id, told) = {
            let mut st = self.0.lock();
            // (Nobody who could go on is in line: a place that comes free is given on at once.)
            if self.0.has_room(&st, who, most, None) {
                st.take(who);
                return Some(Place { of: self.0.clone(), who: who.clone() });
            }
            if st.closed || st.line.len() >= LINE.0 || st.line.iter().filter(|n| n.who == *who).count() >= LINE.1 {
                return None;
            }
            st.came += 1;
            let (id, (tell, told)) = (st.came, oneshot::channel());
            let now = Instant::now();
            let since = now.checked_sub(ahead).unwrap_or(now);
            let at = st.line.partition_point(|n| n.since <= since);
            st.line.insert(at, Next { id, since, who: who.clone(), most, tell });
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
        st.line.iter().any(|n| self.of.has_room(&st, &n.who, n.most, Some(&self.who)))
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
        {
            let mut st = self.of.lock();
            st.taken -= 1;
            st.unsigned -= self.who.is_unsigned() as usize;
            if let Some(n) = st.by.get_mut(&self.who) {
                *n -= 1;
                if *n == 0 {
                    st.by.remove(&self.who);
                }
            }
        }
        self.of.next();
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
