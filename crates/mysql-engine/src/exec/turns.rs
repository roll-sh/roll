//! Calls that take long in the middle of a row.
//!
//! A statement gives its thread to others between batches ([`super::Cx::step`]). One call of a function
//! can't: `JSON_OVERLAPS` of two large documents goes on for minutes and has nowhere to wait. So after
//! [`HOLD`] it hands the worker thread's other work to another thread, and goes on in turns: only so many
//! such calls run at once, for a database and for the node, and the others wait. They keep a thread of
//! the runtime's pool while they do, so that there is a bound on those as well. A statement that finds it reached
//! begins again when it can ([`super::place`]), and waits for a place of its own without a thread. One that
//! had a long call once asks for such a place before each batch ([`place`]).

use crate::api::Killer;
use mysql_types::{Error, Result};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// So long a call has its worker for itself.
pub const HOLD: Duration = Duration::from_millis(20);
/// A turn runs out by itself: nobody has to say that a call is over. It is renewed each [`HOLD`].
const TURN: Duration = Duration::from_millis(60);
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

/// Who has a turn, of a database's or of a node's, and how many wait for one.
pub struct Turns {
    running: Mutex<Vec<(usize, Instant)>>,
    waiting: AtomicUsize,
    places: Arc<Semaphore>,
    /// Who waits for memory and keeps what they have. (Of a database.)
    pub stuck: super::place::Stuck,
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
        Turns { running: Mutex::default(), waiting: AtomicUsize::new(0), places: Arc::new(Semaphore::new(places)), stuck: Default::default() }
    }

    pub fn of_node() -> Turns {
        Turns::of(PLACES_NODE)
    }

    /// A turn for `who`, or when it is worth asking again. Only `most` have one at a time.
    fn take(&self, who: usize, most: usize) -> Result<(), Instant> {
        let now = Instant::now();
        let mut running = self.running.lock().unwrap();
        running.retain(|(w, until)| *w != who && *until > now);
        if running.len() < most {
            running.push((who, now + TURN));
            return Ok(());
        }
        Err(running.iter().map(|r| r.1).min().unwrap_or(now))
    }

    fn give(&self, who: usize) {
        self.running.lock().unwrap().retain(|r| r.0 != who);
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

/// Wait for the next turn of the call `who`, off the worker threads. An error when the statement ends
/// first, or when too many wait.
pub fn next(who: usize, database: &Turns, node: &Turns, killer: &Killer) -> Result<()> {
    let processors = std::thread::available_parallelism().map_or(2, |n| n.get());
    let most = (processors / 2).max(1);
    let one = || -> Result<(), Instant> {
        database.take(who, most)?;
        node.take(who, processors).inspect_err(|_| database.give(who))
    };
    // Whoever has one and others wait lets them go first.
    let others = database.waiting.load(Relaxed) + node.waiting.load(Relaxed) > 0;
    if others {
        database.give(who);
        node.give(who);
    } else if one().is_ok() {
        return Ok(());
    }
    let again = killer.place().can_begin_again();
    let _waits = match killer.place().is_placed() {
        true => None,
        false => Some(Waits::new(database, WAITING * if again { 1 } else { MORE }).and_then(|d| Ok((d, Waits::new(node, WAITING_NODE * if again { 1 } else { MORE_NODE })?))).inspect_err(|_| killer.place().crowded())?),
    };
    let mut pause = Duration::from_millis(2);
    loop {
        std::thread::sleep(pause);
        killer.listen()?;
        match one() {
            Ok(()) => return Ok(()),
            Err(at) => pause = at.saturating_duration_since(Instant::now()).clamp(Duration::from_millis(1), Duration::from_millis(10)),
        }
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
        while began.elapsed() < most {
            std::thread::sleep(Duration::from_millis(5));
            killer.listen()?;
            if got() {
                return Ok(true);
            }
        }
        Ok(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_database_has_half_the_processors_and_its_calls_take_turns() {
        let (node, a, b) = (Turns::default(), Turns::default(), Turns::default());
        let killer = Killer::default();
        let most = (std::thread::available_parallelism().unwrap().get() / 2).max(1);
        a.running.lock().unwrap().extend((0..most).map(|who| (who, Instant::now() + Duration::from_secs(60))));
        assert!(a.take(99, most).is_err(), "one more of the same database");
        assert!(b.take(100, most).is_ok(), "another database has its own");
        // One that nobody renews runs out, and the next has it.
        a.running.lock().unwrap()[0].1 = Instant::now() + Duration::from_millis(30);
        next(99, &a, &node, &killer).unwrap();
        assert!(a.running.lock().unwrap().iter().any(|r| r.0 == 99));
        assert_eq!((a.waiting.load(Relaxed), node.waiting.load(Relaxed)), (0, 0));
    }

    #[test]
    fn a_waiting_call_ends_with_its_statement_and_not_too_many_wait() {
        let (node, a) = (Arc::new(Turns::default()), Arc::new(Turns::default()));
        let far = Instant::now() + Duration::from_secs(60);
        a.running.lock().unwrap().extend((1000..1064).map(|w| (w, far)));
        let killer = Killer::default();
        let calls: Vec<_> = (0..WAITING * MORE + 3).map(|who| {
            let (node, a, killer) = (node.clone(), a.clone(), killer.clone());
            std::thread::spawn(move || next(who, &a, &node, &killer).unwrap_err().code)
        }).collect();
        // Three find no place, whichever they are; the others wait until they are told.
        while calls.iter().filter(|c| c.is_finished()).count() < 3 {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(a.waiting.load(Relaxed), WAITING * MORE);
        killer.kill_query();
        let mut ended: Vec<u16> = calls.into_iter().map(|c| c.join().unwrap()).collect();
        ended.sort_unstable();
        assert_eq!((ended.iter().filter(|c| **c == 1041).count(), ended.last()), (3, Some(&1317)), "{ended:?}");
    }
}
