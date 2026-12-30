//! Calls that take long in the middle of a row.
//!
//! A statement gives its thread to others between batches ([`super::Cx::step`]). One call of a function
//! can't: `JSON_OVERLAPS` of two large documents goes on for minutes and has nowhere to wait. So after
//! [`HOLD`] it hands the worker thread's other work to another thread, and goes on while it is its turn on the
//! node's cores (`budget::cores`): there others wait too, whatever they do. It keeps a thread of
//! the runtime's pool while it waits, so that there is a bound on those. A statement that finds it reached
//! begins again when it can ([`super::place`]), and waits for a place of its own without a thread. One that
//! had a long call once asks for such a place before its functions are computed ([`place`]), and gives it back whenever it waits
//! for anything, or lets others have the thread: sixteen that sleep would keep everybody else's calls waiting.

use crate::api::Killer;
use budget::Who;
use mysql_types::{Error, Result};
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Mutex;
use tokio::sync::oneshot;

/// So long a call has its worker for itself.
pub const HOLD: Duration = Duration::from_millis(20);
/// Calls of one database that may wait for one, and all of a node's. The runtime has 512 such threads,
/// which files and sorts need too.
const WAITING: usize = 32;
const WAITING_NODE: usize = 128;
/// One that can't begin again finds a thread when there are so many times as many.
const MORE: usize = 3;
const MORE_NODE: usize = 2;
/// Those whose call isn't worth an error, of a database or of all, counted by themselves: they never take a thread that a
/// long one would have an error without. With so many waiting the next one computes at once. (250 connections in calls of a
/// megabyte were as fast with 64, 128 and 256 of them.)
const SHORT: usize = 64;
/// Statements that have a place, beside those.
const PLACES: usize = 16;
const PLACES_NODE: usize = 64;
/// Of a node's, so many are for owners who have fewer than so many: one call may take minutes, and nobody can have all in such calls.
const KEPT: usize = 16;
const FEW: usize = 2;
/// The same of the calls that may wait without a place, one in four of each limit.
const KEPT_WAITING: usize = 4;
const FEW_WAITING: usize = 8;

/// Places for so many statements. The next one goes to the owner who has the fewest, of theirs to the database that has the fewest, and
/// there to who came first: however many databases somebody has, another owner's statement doesn't wait behind all of theirs. (As
/// with the cores. But a place there is had for milliseconds and counted by time, and one here for as long as a call takes.)
struct Places(Mutex<Given>);

struct Given {
    free: usize,
    /// The last so many are for those who have [`FEW`].
    kept: usize,
    came: u64,
    /// So many wait. (Some may have gone meanwhile.)
    wait: usize,
    /// Those who have one or wait for one.
    owners: HashMap<Arc<str>, Owner>,
    /// Those of them who wait: how many they have, and when the first of theirs came. (As many may wait as a node has connections, so
    /// nobody goes through all of them.)
    next: BTreeSet<(usize, u64, Arc<str>)>,
}

#[derive(Default)]
struct Owner {
    has: usize,
    /// Those that have one or wait for one.
    databases: HashMap<Arc<str>, Database>,
    /// Those of them that wait, as the owners do; and by who came first alone.
    next: BTreeSet<(usize, u64, Arc<str>)>,
    came: BTreeSet<u64>,
}

#[derive(Default)]
struct Database {
    has: usize,
    wait: VecDeque<(u64, oneshot::Sender<OnePlace>)>,
}

/// One of them, until it is dropped: also on its way to somebody who has gone.
struct OnePlace {
    of: Option<Arc<Places>>,
    who: Who,
}

impl Drop for OnePlace {
    fn drop(&mut self) {
        let Some(of) = self.of.take() else { return };
        let mut g = of.0.lock().unwrap();
        g.free += 1;
        g.change(&self.who, |owner, database| {
            *owner -= 1;
            database.has -= 1;
        });
        g.hand_out(&of);
    }
}

impl Given {
    /// `f` changes how many its owner has, and its database. Both are where they belong among those who wait afterwards, and nothing is
    /// kept of who has none and waits for none.
    fn change<T>(&mut self, who: &Who, f: impl FnOnce(&mut usize, &mut Database) -> T) -> T {
        let Given { owners, next, .. } = self;
        let owner = owners.entry(who.owner.clone()).or_default();
        if let Some(came) = owner.came.first() {
            next.remove(&(owner.has, *came, who.owner.clone()));
        }
        let database = owner.databases.entry(who.database.clone()).or_default();
        if let Some((came, _)) = database.wait.front() {
            owner.next.remove(&(database.has, *came, who.database.clone()));
            owner.came.remove(came);
        }
        let done = f(&mut owner.has, database);
        if let Some((came, _)) = database.wait.front() {
            owner.next.insert((database.has, *came, who.database.clone()));
            owner.came.insert(*came);
        } else if database.has == 0 {
            owner.databases.remove(&who.database);
        }
        if let Some(came) = owner.came.first() {
            next.insert((owner.has, *came, who.owner.clone()));
        } else if owner.databases.is_empty() {
            owners.remove(&who.owner);
        }
        done
    }

    /// Whose the next one is.
    fn next(&self) -> Option<Who> {
        // (If the owner who has the fewest has too many for the last ones, so has everybody.)
        let (has, _, owner) = self.next.first()?;
        if self.free <= self.kept && *has >= FEW {
            return None;
        }
        let (_, _, database) = self.owners[owner].next.first()?;
        Some(Who { owner: owner.clone(), database: database.clone(), percent: 100, beyond: 0 })
    }

    fn hand_out(&mut self, of: &Arc<Places>) {
        while self.free > 0
            && let Some(who) = self.next()
        {
            self.wait -= 1;
            let has_it = self.change(&who, |owner, database| {
                let (_, told) = database.wait.pop_front().expect("just seen");
                // (Whoever waits no longer isn't there to take it.)
                if let Err(mut place) = told.send(OnePlace { of: Some(of.clone()), who: who.clone() }) {
                    place.of = None;
                    return false;
                }
                *owner += 1;
                database.has += 1;
                true
            });
            self.free -= has_it as usize;
        }
    }
}

impl Places {
    fn new(free: usize, kept: usize) -> Arc<Places> {
        Arc::new(Places(Mutex::new(Given { free, kept, came: 0, wait: 0, owners: HashMap::new(), next: BTreeSet::new() })))
    }

    async fn one(self: &Arc<Self>, who: &Who) -> OnePlace {
        let (told, hears) = oneshot::channel();
        {
            let mut g = self.0.lock().unwrap();
            (g.came, g.wait) = (g.came + 1, g.wait + 1);
            let came = g.came;
            g.change(who, |_, database| database.wait.push_back((came, told)));
            g.hand_out(self);
        }
        hears.await.expect("whoever gives one back tells the next")
    }

    #[cfg(test)]
    fn free(&self) -> usize {
        self.0.lock().unwrap().free
    }
}

/// How many wait on a thread, in all and by owner.
#[derive(Default)]
struct Count(Mutex<(usize, HashMap<Arc<str>, usize>)>);

impl Count {
    /// One more of `owner`, if there are fewer than `most`: and of those the last quarter is for owners who have few, if `keeps`.
    fn one_more(&self, owner: &Arc<str>, most: usize, keeps: bool) -> bool {
        let mut c = self.0.lock().unwrap();
        let (all, own) = (c.0, c.1.get(owner).copied().unwrap_or(0));
        let there_is = all < most && (!keeps || own < FEW_WAITING || all < most - most / KEPT_WAITING);
        if there_is {
            c.0 += 1;
            *c.1.entry(owner.clone()).or_default() += 1;
        }
        there_is
    }

    fn one_less(&self, owner: &Arc<str>) {
        let mut c = self.0.lock().unwrap();
        c.0 -= 1;
        let own = c.1.get_mut(owner).expect("it was counted");
        *own -= 1;
        if *own == 0 {
            c.1.remove(owner);
        }
    }

    fn all(&self) -> usize {
        self.0.lock().unwrap().0
    }

    #[cfg(test)]
    fn are(&self, n: usize) {
        *self.0.lock().unwrap() = (n, [("others".into(), n)].into());
    }
}

/// How many wait for a turn, of a database's or of a node's.
pub struct Turns {
    waiting: Count,
    short: Count,
    /// A node's keeps some for owners who have few.
    keeps: bool,
    places: Arc<Places>,
    /// Who waits for memory and keeps what they have. (Of a database.)
    pub line: budget::line::Line,
}

/// A database's.
impl Default for Turns {
    fn default() -> Turns {
        Turns::of(PLACES, 0)
    }
}

/// A statement's place in both. Its calls find a thread to wait on.
pub struct Placed(#[expect(dead_code, reason = "given back when it is dropped")] [OnePlace; 2]);

/// The next place for a statement of `who`; `None` when it takes too long. (Whoever has one of the database's while they wait for the
/// node's holds up nobody for long: those who have both give them back with every pause.)
pub async fn place(database: &Turns, node: &Turns, who: &Who, most: Duration) -> Option<Placed> {
    let both = async { Placed([database.places.one(who).await, node.places.one(who).await]) };
    tokio::time::timeout(most, both).await.ok()
}

impl Turns {
    fn of(places: usize, kept: usize) -> Turns {
        Turns { waiting: Count::default(), short: Count::default(), keeps: kept > 0, places: Places::new(places, kept), line: Default::default() }
    }

    pub fn of_node() -> Turns {
        Turns::of(PLACES_NODE, KEPT)
    }

    /// Whether there is much room for calls without a place, too: in a database if there are fewer than a third of the most, on a node
    /// than a quarter.
    pub fn has_room(&self) -> bool {
        self.waiting.all() < if self.keeps { WAITING_NODE / 2 } else { WAITING }
    }

    /// Whether somebody waits for a place.
    pub fn wanted(&self) -> bool {
        self.places.0.lock().unwrap().wait > 0
    }
}

/// One more that waits, until it is dropped.
struct Waits<'a>(&'a Count, &'a Arc<str>);

impl<'a> Waits<'a> {
    fn new(turns: &Turns, count: &'a Count, owner: &'a Arc<str>, most: usize) -> Result<Waits<'a>> {
        if !count.one_more(owner, most, turns.keeps) {
            return Err(Error::new(1041, "Out of resources: too many statements are in long function calls at once"));
        }
        Ok(Waits(count, owner))
    }
}

impl Drop for Waits<'_> {
    fn drop(&mut self) {
        self.0.one_less(self.1);
    }
}

/// Off the worker threads: go on, or wait until it's this statement's turn on a core again. An error when it ends
/// first, or when too many wait.
pub fn next(database: &Turns, node: &Turns, killer: &Killer) -> Result<()> {
    let Some(runs) = killer.runs() else { return Ok(()) };
    let place = killer.place();
    let ((of_database, most), (of_node, most_node)) = if place.is_without() {
        ((&database.short, SHORT), (&node.short, SHORT))
    } else {
        let (more, more_node) = if place.can_begin_again() { (1, 1) } else { (MORE, MORE_NODE) };
        ((&database.waiting, WAITING * more), (&node.waiting, WAITING_NODE * more_node))
    };
    let mut waits = None;
    runs.go_on(|| {
        if waits.is_none() && !killer.place().is_placed() {
            let owner = &runs.who().owner;
            let (d, n) = (Waits::new(database, of_database, owner, most), Waits::new(node, of_node, owner, most_node));
            waits = Some(d.and_then(|d| Ok((d, n?))).inspect_err(|_| killer.place().crowded())?);
        }
        killer.listen()
    })
}

/// What comes now is one long piece without anywhere to ask (a long text and what is made of it): whatever else this
/// worker has to do goes on on another thread, until the statement next waits.
pub fn hand_on() {
    if tokio::runtime::Handle::try_current().is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread) {
        // (For the other thread to begin: without it this one would take the work back.)
        tokio::task::block_in_place(|| std::thread::sleep(Duration::from_micros(50)));
    }
}

/// Ask `got` now and then, off the worker threads, for at most `most`. Whether it was so: `false` at once where there
/// is no other thread to hand the work to, or when too many wait already.
pub fn until(database: &Turns, node: &Turns, killer: &Killer, most: Duration, mut got: impl FnMut() -> bool) -> Result<bool> {
    if !tokio::runtime::Handle::try_current().is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread) {
        return Ok(false);
    }
    tokio::task::block_in_place(|| {
        let owner = killer.runs().map_or_else(|| "".into(), |r| r.who().owner.clone());
        let (Ok(_a), Ok(_b)) = (Waits::new(database, &database.waiting, &owner, WAITING), Waits::new(node, &node.waiting, &owner, WAITING_NODE)) else { return Ok(false) };
        let began = Instant::now();
        let mut wait = || {
            while began.elapsed() < most {
                std::thread::sleep(Duration::from_millis(5));
                killer.listen()?;
                if got() {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        // (Meanwhile the core is somebody else's.)
        match killer.runs() {
            Some(runs) => runs.waits(wait),
            None => wait(),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering::Relaxed;

    /// The error it ends with. (Who is killed may be let through first, and hears of it when it asks again.)
    fn ends(database: &Turns, node: &Turns, killer: &Killer) -> u16 {
        loop {
            if let Err(e) = next(database, node, killer) {
                return e.code;
            }
        }
    }

    #[test]
    fn a_waiting_call_ends_with_its_statement_and_not_too_many_wait() {
        let (node, a) = (Arc::new(Turns::default()), Arc::new(Turns::default()));
        let (cores, who) = (budget::cores::Cores::new(1), budget::Who::new("a", "a"));
        // Somebody has the only core.
        let first = Killer::default();
        first.computes(cores.runs(&who));
        next(&a, &node, &first).unwrap();
        let killers: Vec<Killer> = (0..WAITING * MORE + 3).map(|_| Killer::default()).collect();
        let calls: Vec<_> = killers.iter().map(|killer| {
            killer.computes(cores.runs(&who));
            let (node, a, killer) = (node.clone(), a.clone(), killer.clone());
            std::thread::spawn(move || ends(&a, &node, &killer))
        }).collect();
        // Three find no place, whichever they are; the others wait until they are told.
        while calls.iter().filter(|c| c.is_finished()).count() < 3 {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(a.waiting.all(), WAITING * MORE);
        killers.iter().for_each(Killer::kill_query);
        let mut ended: Vec<u16> = calls.into_iter().map(|c| c.join().unwrap()).collect();
        ended.sort_unstable();
        assert_eq!((ended.iter().filter(|c| **c == 1041).count(), ended.last()), (3, Some(&1317)), "{ended:?}");
        assert_eq!((a.waiting.all(), node.waiting.all()), (0, 0));
    }

    /// One database's short calls, as many as come, leave another's long one its thread.
    #[test]
    fn short_calls_take_no_thread_from_a_long_one() {
        let (node, a, b) = (Arc::new(Turns::of_node()), Arc::new(Turns::default()), Arc::new(Turns::default()));
        // (Some of the node's are kept for other owners.)
        let most = SHORT - SHORT / KEPT_WAITING;
        let cores = budget::cores::Cores::new(1);
        let of = |who: &str, short: bool| {
            let killer = Killer::default();
            killer.computes(cores.runs(&budget::Who::new(who, who)));
            killer.place().is_short(short);
            assert_eq!(killer.place().goes_without(), short);
            killer
        };
        let first = of("c", false);
        next(&a, &node, &first).unwrap();
        let short: Vec<Killer> = (0..WAITING_NODE * MORE_NODE).map(|_| of("a", true)).collect();
        let mut calls = vec![];
        for (i, killer) in short.iter().enumerate() {
            if i >= most {
                assert_eq!(next(&a, &node, killer).unwrap_err().code, 1041);
                continue;
            }
            calls.push(std::thread::spawn({
                let (killer, a, node) = (killer.clone(), a.clone(), node.clone());
                move || ends(&a, &node, &killer)
            }));
            while node.short.all() <= i {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let long = of("b", false);
        let call = std::thread::spawn({
            let (long, b, node) = (long.clone(), b.clone(), node.clone());
            move || next(&b, &node, &long).map_err(|e| e.code)
        });
        while b.waiting.all() == 0 && !call.is_finished() {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!((node.short.all(), node.waiting.all()), (most, 1));
        short.iter().for_each(Killer::kill_query);
        assert!(calls.into_iter().all(|c| c.join().unwrap() == 1317));
        // Its place goes to the long one.
        drop(first);
        assert_eq!(call.join().unwrap(), Ok(()));
    }

    /// One that began with room and takes longer than [`HOLD`] is as short as before: that there is none by then is no error either.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_short_call_that_takes_longer_is_no_error_when_too_many_wait() {
        use crate::exec::work::{Budget, Evaluation, Work, WorkOptions};
        use mysql_types::Host;
        let dir = tempfile::tempdir().unwrap();
        let work = Work::new(WorkOptions::new(dir.path())).unwrap();
        let (cores, who) = (budget::cores::Cores::new(1), budget::Who::new("a", "a"));
        let (turns, killer) = (Arc::new(Turns::default()), Killer::default());
        killer.computes(cores.runs(&who));
        let call = Evaluation::new(Budget::new(work, None), killer.clone(), turns.clone());
        killer.place().begin(true, &Default::default());
        // It waits for its turn for longer than a short call takes.
        let before = Killer::default();
        before.computes(cores.runs(&budget::Who::new("b", "b")));
        next(&Turns::default(), &Turns::default(), &before).unwrap();
        let goes = std::thread::spawn(move || {
            std::thread::sleep(super::super::work::SHORT_CALL + HOLD);
            drop(before);
        });
        call.aside_if_there_is_room().unwrap();
        goes.join().unwrap();
        // Others come, and one of them has the core.
        turns.waiting.are(WAITING * MORE);
        turns.short.are(SHORT);
        let other = Killer::default();
        other.computes(cores.runs(&budget::Who::new("b", "b")));
        let waits = std::thread::spawn({
            let other = other.clone();
            move || next(&Turns::default(), &Turns::default(), &other)
        });
        while !cores.wanted() {
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(HOLD + Duration::from_millis(5));
        call.tick().unwrap();
        waits.join().unwrap().unwrap();
        // After a second of work it isn't a short one any more.
        std::thread::sleep(super::super::work::SHORT_CALL + HOLD);
        killer.place().is_short(false);
        assert_eq!(call.tick().unwrap_err().code, 1041);
    }

    /// The next place is the owner's who has the fewest, however many of another's came before; and nothing is kept of who has gone.
    #[tokio::test]
    async fn the_next_place_goes_to_who_has_the_fewest() {
        let (places, order) = (Places::new(2, 0), Arc::new(Mutex::new(vec![])));
        let settles = async || for _ in 0..5 { tokio::task::yield_now().await };
        let come = |owner: &'static str| {
            let (places, order) = (places.clone(), order.clone());
            tokio::spawn(async move {
                let place = places.one(&Who::new(owner, owner)).await;
                order.lock().unwrap().push(owner);
                place
            })
        };
        let (first, second) = (come("a").await.unwrap(), come("a").await.unwrap());
        order.lock().unwrap().clear();
        let mut wait = vec![];
        for owner in ["a", "a", "a", "b"] {
            wait.push(come(owner));
            settles().await;
        }
        // (One who waits goes.)
        wait.remove(0).abort();
        drop(first);
        settles().await;
        assert_eq!(*order.lock().unwrap(), ["b"]);
        drop(second);
        settles().await;
        assert_eq!(*order.lock().unwrap(), ["b", "a"]);
        // One is given to somebody who goes before they know of it.
        let c = Who::new("c", "c");
        let mut goes = Box::pin(places.one(&c));
        assert!(tokio::time::timeout(Duration::ZERO, &mut goes).await.is_err());
        drop(wait.pop().unwrap().await.unwrap());
        drop(goes);
        settles().await;
        assert_eq!(*order.lock().unwrap(), ["b", "a", "a"]);
        for w in wait {
            drop(w.await.unwrap());
        }
        let g = places.0.lock().unwrap();
        assert_eq!((g.free, g.owners.len()), (2, 0));
    }

    /// Whoever is chosen is who would be if all were looked at; and with as many as a node has connections it's found at once. (When all of
    /// them were looked at, each place given back took a millisecond.)
    #[test]
    fn the_next_one_is_found_among_many() {
        // (Not as a task of tokio's, which is told to wait after so many answers, whatever is there.)
        let places = Places::new(6, 2);
        let mut seed = 7u64;
        let mut any = |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % n
        };
        let whos: Vec<Who> = (0..20).map(|i| Who::new(&format!("o{}", i % 7), &format!("d{i}"))).collect();
        let (mut waits, mut has) = (vec![], vec![]);
        for _ in 0..5_000 {
            match any(5) {
                0 | 1 => waits.push(Box::pin(places.one(&whos[any(whos.len())]))),
                2 if !waits.is_empty() => drop(waits.swap_remove(any(waits.len()))),
                _ if !has.is_empty() => drop(has.swap_remove(any(has.len()))),
                _ => {}
            }
            waits.retain_mut(|w| match futures::FutureExt::now_or_never(w.as_mut()) {
                Some(place) => {
                    has.push(place);
                    false
                }
                None => true,
            });
            let g = places.0.lock().unwrap();
            let longest = |o: &Owner| o.databases.values().filter_map(|d| d.wait.front().map(|w| w.0)).min();
            let owner = g.owners.iter().filter(|(_, o)| g.free > g.kept || o.has < FEW).filter_map(|(n, o)| longest(o).map(|came| (o.has, came, n))).min();
            let who = owner.map(|(_, _, n)| {
                let (_, _, d) = g.owners[n].databases.iter().filter_map(|(d, of)| of.wait.front().map(|w| (of.has, w.0, d))).min().unwrap();
                (n.clone(), d.clone())
            });
            assert_eq!(g.next().map(|w| (w.owner, w.database)), who);
            assert_eq!(g.free + has.len(), 6);
        }
        drop((waits, has));
        assert_eq!(places.0.lock().unwrap().owners.len(), 0);

        let places = Places::new(1, 0);
        let mut has = futures::FutureExt::now_or_never(places.one(&whos[0]));
        let many: Vec<Who> = (0..20_000).map(|i| Who::new(&format!("o{i}"), "d")).collect();
        let mut waits: Vec<_> = many.iter().map(|w| Box::pin(places.one(w))).collect();
        assert!(waits.iter_mut().all(|w| futures::FutureExt::now_or_never(w.as_mut()).is_none()));
        let began = Instant::now();
        for w in waits.iter_mut().take(2_000) {
            drop(has.take());
            has = Some(futures::FutureExt::now_or_never(w.as_mut()).expect("first come"));
        }
        assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());

        // One owner's thousands of databases came first. Those of other owners, one each, have the next places all the same.
        let places = Places::new(PLACES_NODE, KEPT);
        let one = |w: &Who| {
            let (places, w) = (places.clone(), w.clone());
            Box::pin(async move { places.one(&w).await })
        };
        let mut large: Vec<_> = (0..5_000).map(|i| one(&Who::new("large", &format!("d{i}")))).collect();
        let mut has: Vec<_> = large.iter_mut().filter_map(|w| futures::FutureExt::now_or_never(w.as_mut())).collect();
        assert_eq!(has.len(), PLACES_NODE - KEPT);
        let mut others: Vec<_> = (0..40).map(|i| one(&Who::new(&format!("o{i}"), "d"))).collect();
        let mut theirs: Vec<_> = others.iter_mut().filter_map(|w| futures::FutureExt::now_or_never(w.as_mut())).collect();
        assert_eq!(theirs.len(), KEPT);
        for w in others.iter_mut().skip(KEPT) {
            drop(has.pop());
            theirs.push(futures::FutureExt::now_or_never(w.as_mut()).expect("before any of the large one's"));
        }
    }

    /// Of an owner's databases the one that has the fewest is next, however long another's have waited.
    #[tokio::test]
    async fn of_an_owners_databases_the_one_with_the_fewest_is_next() {
        let places = Places::new(2, 0);
        let (large, small) = (Who::new("a", "large"), Who::new("a", "small"));
        let (first, second) = (places.one(&large).await, places.one(&large).await);
        let (mut l, mut s) = (Box::pin(places.one(&large)), Box::pin(places.one(&small)));
        for f in [&mut l, &mut s] {
            assert!(tokio::time::timeout(Duration::ZERO, f).await.is_err());
        }
        drop(first);
        let has = tokio::time::timeout(Duration::from_secs(1), &mut s).await.unwrap();
        assert!(tokio::time::timeout(Duration::ZERO, &mut l).await.is_err());
        drop((second, has));
        drop(l.await);
        drop(s);
        let g = places.0.lock().unwrap();
        assert_eq!((g.free, g.wait, g.owners.len()), (2, 0, 0));
    }

    /// One owner can't have all of a node's, nor of the threads for calls without: who has few finds one.
    #[tokio::test]
    async fn the_last_ones_are_kept_for_owners_who_have_few() {
        let node = Turns::of_node();
        let one = async |owner: &str| tokio::time::timeout(Duration::from_millis(20), node.places.one(&Who::new(owner, owner))).await.ok();
        let (mut a, mut b) = (vec![], vec![]);
        while let Some(place) = one("a").await {
            a.push(place);
        }
        assert_eq!((a.len(), node.wanted()), (PLACES_NODE - KEPT, true));
        while let Some(place) = one("b").await {
            b.push(place);
        }
        assert_eq!(b.len(), FEW);
        drop((a, b));
        let (x, y): (Arc<str>, Arc<str>) = ("x".into(), "y".into());
        let as_many = |owner: &Arc<str>| (0..).take_while(|_| node.waiting.one_more(owner, 128, true)).count();
        assert_eq!((as_many(&x), as_many(&y)), (96, FEW_WAITING));
        (0..96).for_each(|_| node.waiting.one_less(&x));
        assert_eq!(node.waiting.all(), FEW_WAITING);
    }

    /// A hundred and sixty statements in ten databases of one owner who only compute, without an end, and one of another owner's: that one
    /// has a turn between their pieces. If they kept theirs until they are through, it would wait for as long as it may.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn who_computes_without_an_end_leaves_turns_to_others() {
        let (cores, node) = (budget::cores::Cores::new(2), Arc::new(Turns::of_node()));
        // (If nobody ever paused, nothing else would run here either: they stop by themselves.)
        let over = Arc::new(std::sync::atomic::AtomicBool::new(false));
        std::thread::spawn({
            let over = over.clone();
            move || {
                std::thread::sleep(Duration::from_secs(10));
                over.store(true, Relaxed);
            }
        });
        // Computes in pieces of 2 ms, and says how long it waited for a turn at most.
        let statement = |owner: &str, database: &Arc<Turns>, pieces: usize| {
            let (killer, database, node, over) = (Killer::default(), database.clone(), node.clone(), over.clone());
            let runs = cores.runs(&budget::Who::new(owner, owner));
            killer.computes(runs.clone());
            killer.place().begin(false, &Default::default());
            killer.place().long();
            async move {
                let mut longest = Duration::ZERO;
                let work = Box::pin(async {
                    for _ in 0..pieces {
                        if pieces == usize::MAX && over.load(Relaxed) {
                            return;
                        }
                        let began = Instant::now();
                        killer.place().take_turn(&database, &node, &killer).await.unwrap();
                        longest = longest.max(began.elapsed());
                        // (As a long call does, it leaves the worker to others.)
                        tokio::task::block_in_place(|| std::thread::sleep(Duration::from_millis(2)));
                    }
                });
                budget::cores::Timed::new(&runs, None, work).await;
                longest
            }
        };
        let (began, mut others) = (Instant::now(), vec![]);
        for _ in 0..10 {
            let database = Arc::new(Turns::default());
            others.extend((0..16).map(|_| tokio::spawn(statement("a", &database, usize::MAX))));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        let longest = tokio::time::timeout(Duration::from_secs(20), statement("b", &Default::default(), 50)).await;
        let whole = began.elapsed();
        others.iter().for_each(|o| o.abort());
        assert!(longest.as_ref().is_ok_and(|l| *l < Duration::from_secs(1)), "{longest:?}");
        assert!(whole < Duration::from_secs(8), "nothing else ran for {whole:?}");
    }

    /// A turn goes back whenever its statement waits. Who has waited for one in vain goes on without until it next waits, or it would
    /// wait before each row. But who has had one waits on while many are without: they might hear 1041 for having given it back.
    #[tokio::test(start_paused = true)]
    async fn a_turn_goes_back_with_the_place_and_is_waited_for_once() {
        let (database, node, cores) = (Turns::default(), Turns::of_node(), budget::cores::Cores::new(1));
        let statement = || {
            let killer = Killer::default();
            killer.computes(cores.runs(&budget::Who::new("a", "a")));
            // (Its transaction has locks: it waits for 2 s.)
            killer.place().begin(true, &Default::default());
            killer.place().long();
            killer
        };
        let take = async |killer: &Killer| killer.place().take_turn(&database, &node, killer).await.unwrap();
        let (had, never) = (statement(), statement());
        assert!(take(&had).await && had.place().is_placed());
        assert_eq!((database.places.free(), node.places.free()), (PLACES - 1, PLACES_NODE - 1));
        had.runs().unwrap().waits(|| assert_eq!(database.places.free(), PLACES));
        assert!(!had.place().is_placed());
        let mut others = vec![];
        for _ in 0..PLACES {
            others.push(database.places.one(&Who::new("a", "a")).await);
        }
        for waits in [true, false, false] {
            let began = tokio::time::Instant::now();
            assert!(!take(&never).await);
            assert_eq!(began.elapsed() > Duration::from_secs(1), waits);
        }
        database.waiting.are(WAITING);
        {
            let mut next = std::pin::pin!(take(&had));
            assert!(tokio::time::timeout(Duration::from_secs(600), &mut next).await.is_err());
            database.waiting.are(0);
            assert!(!next.await);
        }
        had.runs().unwrap().waits(|| ());
        drop(others);
        assert!(take(&had).await);
        assert!(!take(&never).await);
        never.runs().unwrap().waits(|| ());
        assert!(take(&never).await);
    }

    /// A statement with locks that has had a turn waits on while many are without one. It keeps its place in the line: the next
    /// turn is its own, and not that of one who came a second later.
    #[tokio::test(start_paused = true)]
    async fn who_waits_on_keeps_their_place_in_the_line() {
        let (database, node, cores) = (Arc::new(Turns::default()), Arc::new(Turns::of_node()), budget::cores::Cores::new(1));
        let statement = |locks: bool| {
            let killer = Killer::default();
            killer.computes(cores.runs(&budget::Who::new("a", "a")));
            killer.place().begin(locks, &Default::default());
            killer.place().long();
            killer
        };
        let first = statement(true);
        assert!(first.place().take_turn(&database, &node, &first).await.unwrap());
        first.runs().unwrap().waits(|| ());
        let mut others = vec![];
        for _ in 0..PLACES {
            others.push(database.places.one(&Who::new("a", "a")).await);
        }
        database.waiting.are(WAITING);
        let order = Arc::new(Mutex::new(vec![]));
        let come = |what: &'static str, killer: Killer| {
            let (database, node, order) = (database.clone(), node.clone(), order.clone());
            tokio::spawn(async move {
                let has = killer.place().take_turn(&database, &node, &killer).await.unwrap();
                order.lock().unwrap().push((what, has));
                // (It keeps it: the next one goes to who is next.)
                std::future::pending::<()>().await;
            })
        };
        let a = come("came first, with locks", first);
        tokio::time::sleep(Duration::from_secs(1)).await;
        let b = come("came a second later", statement(false));
        // The first one's two seconds are over once, and nobody else's thirty.
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(order.lock().unwrap().is_empty());
        others.pop();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let got = order.lock().unwrap().clone();
        a.abort();
        b.abort();
        assert_eq!(got, [("came first, with locks", true)]);
    }

    /// With no room for one more, a call of some milliseconds goes on without a turn, and so do its checks. A long one ends its statement.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_short_call_is_no_error_when_too_many_wait() {
        use crate::exec::work::{Budget, Evaluation, Work, WorkOptions};
        use mysql_types::Host;
        let dir = tempfile::tempdir().unwrap();
        let work = Work::new(WorkOptions::new(dir.path())).unwrap();
        let (cores, who) = (budget::cores::Cores::new(1), budget::Who::new("a", "a"));
        let first = Killer::default();
        first.computes(cores.runs(&who));
        next(&Turns::default(), &Turns::default(), &first).unwrap();
        let (turns, killer) = (Arc::new(Turns::default()), Killer::default());
        turns.waiting.are(WAITING * MORE);
        turns.short.are(SHORT);
        killer.computes(cores.runs(&who));
        let call = Evaluation::new(Budget::new(work, None), killer.clone(), turns);
        // One that can wait begins again, and waits for a turn. When it had none it goes on.
        killer.place().begin(false, &Default::default());
        assert_eq!(call.aside_if_there_is_room().unwrap_err().code, 1041);
        assert_eq!(call.aside_if_there_is_room().unwrap_err().code, 1041, "nobody began again for the first");
        killer.place().begins_anew(false);
        call.aside_if_there_is_room().unwrap();
        assert!(killer.place().is_without());
        killer.place().over();
        // Nor one that has begun again for memory as often as it may.
        killer.place().begins_anew(true);
        killer.place().begin(false, &Default::default());
        call.aside_if_there_is_room().unwrap();
        killer.place().over();
        // Not one whose transaction has locks.
        killer.place().begin(true, &Default::default());
        let later = || std::thread::sleep(HOLD + Duration::from_millis(5));
        for _ in 0..2 {
            call.aside_if_there_is_room().unwrap();
            later();
            call.tick().unwrap();
        }
        assert_eq!(call.aside().unwrap_err().code, 1041);
        assert!(!killer.place().goes_without());
        later();
        assert_eq!(call.tick().unwrap_err().code, 1041);
    }
}
