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
use mysql_types::{Error, Result};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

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

/// How many wait for a turn, of a database's or of a node's.
pub struct Turns {
    waiting: AtomicUsize,
    short: AtomicUsize,
    places: Arc<Semaphore>,
    /// Who waits for memory and keeps what they have. (Of a database.)
    pub line: budget::line::Line,
}

/// A database's.
impl Default for Turns {
    fn default() -> Turns {
        Turns::of(PLACES)
    }
}

/// A statement's place in both. Its calls find a thread to wait on.
pub struct Placed(#[expect(dead_code, reason = "given back when it is dropped")] [OwnedSemaphorePermit; 2]);

/// The next place for a statement, first come, first served; `None` when it takes too long.
pub async fn place(database: &Turns, node: &Turns, most: Duration) -> Option<Placed> {
    let both = async { Some(Placed([database.places.clone().acquire_owned().await.ok()?, node.places.clone().acquire_owned().await.ok()?])) };
    tokio::time::timeout(most, both).await.ok()?
}

impl Turns {
    fn of(places: usize) -> Turns {
        Turns { waiting: AtomicUsize::new(0), short: AtomicUsize::new(0), places: Arc::new(Semaphore::new(places)), line: Default::default() }
    }

    pub fn of_node() -> Turns {
        Turns::of(PLACES_NODE)
    }
}

/// One more that waits, until it is dropped.
struct Waits<'a>(&'a AtomicUsize);

impl<'a> Waits<'a> {
    fn new(count: &'a AtomicUsize, most: usize) -> Result<Waits<'a>> {
        let waits = Waits(count);
        if count.fetch_add(1, Relaxed) >= most {
            return Err(Error::new(1041, "Out of resources: too many statements are in long function calls at once"));
        }
        Ok(waits)
    }
}

impl Drop for Waits<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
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
            let (d, n) = (Waits::new(of_database, most), Waits::new(of_node, most_node));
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
        let (Ok(_a), Ok(_b)) = (Waits::new(&database.waiting, WAITING), Waits::new(&node.waiting, WAITING_NODE)) else { return Ok(false) };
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
        assert_eq!(a.waiting.load(Relaxed), WAITING * MORE);
        killers.iter().for_each(Killer::kill_query);
        let mut ended: Vec<u16> = calls.into_iter().map(|c| c.join().unwrap()).collect();
        ended.sort_unstable();
        assert_eq!((ended.iter().filter(|c| **c == 1041).count(), ended.last()), (3, Some(&1317)), "{ended:?}");
        assert_eq!((a.waiting.load(Relaxed), node.waiting.load(Relaxed)), (0, 0));
    }

    /// One database's short calls, as many as come, leave another's long one its thread.
    #[test]
    fn short_calls_take_no_thread_from_a_long_one() {
        let (node, a, b) = (Arc::new(Turns::of_node()), Arc::new(Turns::default()), Arc::new(Turns::default()));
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
            if i >= SHORT {
                assert_eq!(next(&a, &node, killer).unwrap_err().code, 1041);
                continue;
            }
            calls.push(std::thread::spawn({
                let (killer, a, node) = (killer.clone(), a.clone(), node.clone());
                move || ends(&a, &node, &killer)
            }));
            while node.short.load(Relaxed) <= i {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let long = of("b", false);
        let call = std::thread::spawn({
            let (long, b, node) = (long.clone(), b.clone(), node.clone());
            move || next(&b, &node, &long).map_err(|e| e.code)
        });
        while b.waiting.load(Relaxed) == 0 && !call.is_finished() {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!((node.short.load(Relaxed), node.waiting.load(Relaxed)), (SHORT, 1));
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
        turns.waiting.store(WAITING * MORE, Relaxed);
        turns.short.store(SHORT, Relaxed);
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

    /// A turn goes back whenever its statement waits. Who has waited for one in vain goes on without until it next waits, or it would wait
    /// before each row.
    #[tokio::test]
    async fn a_turn_goes_back_with_the_place_and_is_waited_for_once() {
        let (database, node, killer) = (Turns::default(), Turns::of_node(), Killer::default());
        killer.computes(budget::cores::Cores::new(1).runs(&budget::Who::new("a", "a")));
        // (Its transaction has locks: it waits for 2 s.)
        killer.place().begin(true, &Default::default());
        killer.place().long();
        let take = async || killer.place().take_turn(&database, &node, &killer).await.unwrap();
        assert!(take().await && killer.place().is_placed());
        assert_eq!((database.places.available_permits(), node.places.available_permits()), (PLACES - 1, PLACES_NODE - 1));
        killer.runs().unwrap().waits(|| assert_eq!(database.places.available_permits(), PLACES));
        assert!(!killer.place().is_placed());
        let others = database.places.clone().acquire_many_owned(PLACES as u32).await.unwrap();
        for waits in [true, false, false] {
            let began = Instant::now();
            assert!(!take().await);
            assert_eq!(began.elapsed() > Duration::from_secs(1), waits);
        }
        drop(others);
        assert!(!take().await);
        killer.runs().unwrap().waits(|| ());
        assert!(take().await);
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
        turns.waiting.store(WAITING * MORE, Relaxed);
        turns.short.store(SHORT, Relaxed);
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
