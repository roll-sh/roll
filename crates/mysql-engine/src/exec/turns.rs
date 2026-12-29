//! Calls that take long in the middle of a row.
//!
//! A statement gives its thread to others between batches ([`super::Cx::step`]). One call of a function
//! can't: `JSON_OVERLAPS` of two large documents goes on for minutes and has nowhere to wait. So after
//! [`HOLD`] it hands the worker thread's other work to another thread, and goes on while it is its turn on the
//! node's cores (`budget::cores`): there others wait too, whatever they do. It keeps a thread of
//! the runtime's pool while it waits, so that there is a bound on those. A statement that finds it reached
//! begins again when it can ([`super::place`]), and waits for a place of its own without a thread. One that
//! had a long call once asks for such a place before each batch ([`place`]).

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
/// Statements that have a place, beside those.
const PLACES: usize = 16;
const PLACES_NODE: usize = 64;

/// How many wait for a turn, of a database's or of a node's.
pub struct Turns {
    waiting: AtomicUsize,
    places: Arc<Semaphore>,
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
        Turns { waiting: AtomicUsize::new(0), places: Arc::new(Semaphore::new(places)) }
    }

    pub fn of_node() -> Turns {
        Turns::of(PLACES_NODE)
    }
}

/// One more that waits, until it is dropped.
struct Waits<'a>(&'a Turns);

impl<'a> Waits<'a> {
    fn new(t: &'a Turns, most: usize) -> Result<Waits<'a>> {
        let waits = Waits(t);
        if t.waiting.fetch_add(1, Relaxed) >= most {
            return Err(Error::new(1041, "Out of resources: too many statements are in long function calls at once"));
        }
        Ok(waits)
    }
}

impl Drop for Waits<'_> {
    fn drop(&mut self) {
        self.0.waiting.fetch_sub(1, Relaxed);
    }
}

/// Off the worker threads: go on, or wait until it's this statement's turn on a core again. An error when it ends
/// first, or when too many wait.
pub fn next(database: &Turns, node: &Turns, killer: &Killer) -> Result<()> {
    let Some(runs) = killer.runs() else { return Ok(()) };
    let again = killer.place().can_begin_again();
    let mut waits = None;
    runs.go_on(|| {
        if waits.is_none() && !killer.place().is_placed() {
            let of = |t, most, more| Waits::new(t, most * if again { 1 } else { more });
            waits = Some(of(database, WAITING, MORE).and_then(|d| Ok((d, of(node, WAITING_NODE, MORE_NODE)?))).inspect_err(|_| killer.place().crowded())?);
        }
        killer.listen()
    })
}

/// Of a call that isn't worth an error: with too many waiting, a statement that can't begin again goes on without a turn.
pub fn or_without(turn: Result<()>, killer: &Killer) -> Result<()> {
    match turn {
        Err(e) if e.code == 1041 && !killer.place().can_begin_again() => {
            hand_on();
            Ok(())
        }
        turn => turn,
    }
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
        let (Ok(_a), Ok(_b)) = (Waits::new(database, WAITING), Waits::new(node, WAITING_NODE)) else { return Ok(false) };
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
            std::thread::spawn(move || next(&a, &node, &killer).unwrap_err().code)
        }).collect();
        // Three find no place, whichever they are; the others wait until they are told.
        while calls.iter().filter(|c| c.is_finished()).count() < 3 {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(a.waiting.load(Relaxed), WAITING * MORE);
        // A short one goes on all the same.
        let short = Killer::default();
        short.computes(cores.runs(&who));
        assert!(!short.place().can_begin_again());
        assert_eq!(next(&a, &node, &short).unwrap_err().code, 1041);
        or_without(next(&a, &node, &short), &short).unwrap();
        killers.iter().for_each(Killer::kill_query);
        let mut ended: Vec<u16> = calls.into_iter().map(|c| c.join().unwrap()).collect();
        ended.sort_unstable();
        assert_eq!((ended.iter().filter(|c| **c == 1041).count(), ended.last()), (3, Some(&1317)), "{ended:?}");
        assert_eq!((a.waiting.load(Relaxed), node.waiting.load(Relaxed)), (0, 0));
    }
}
