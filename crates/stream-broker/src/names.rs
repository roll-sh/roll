//! How the name of a key is looked up, and how often. A yes is never kept: whoever signs in or asks over HTTP has their key read from
//! the catalog each time, so one that is deleted ends at once.

use crate::auth;
use crate::broker::Broker;
use crate::sign_in::who;
use crate::store::Credential;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError};
use tokio::time::Instant;

/// A name nobody has isn't looked up again for so long. (A key made meanwhile has another: they are random.) As long as a [`WINDOW`]:
/// whoever goes on with a deleted key counts as one name.
const UNKNOWN: Duration = WINDOW;
/// Whoever's name was good goes past the line for so long.
const GOOD: Duration = Duration::from_secs(3600);
/// So many different names that nobody has, an address may ask for in a [`WINDOW`].
const STRANGE: u32 = 60;
const WINDOW: Duration = Duration::from_secs(60);
/// Lookups at once of names that aren't known as good: the node's, and an address'.
const AT_ONCE: usize = 4;
const AT_ONCE_EACH: usize = 20;
/// So many wait for the node's, and so many of an address for its own.
const WAIT: usize = 200;
const WAIT_EACH: usize = 1000;
/// For so long at most.
const WAITS: Duration = Duration::from_secs(5);
/// The most entries of each table.
const ENTRIES: usize = 10_000;

/// Why a key wasn't looked up. It may well be good.
#[derive(Debug)]
pub enum NotAsked {
    /// Too many are, or this address asked for too many that nobody has.
    Busy,
    /// The catalog can't be asked.
    Failed(anyhow::Error),
}

pub(crate) struct Names {
    known: Mutex<Known>,
    line: Arc<Semaphore>,
    waiting: Semaphore,
}

#[derive(Default)]
struct Known {
    /// Until when.
    unknown: HashMap<String, Instant>,
    good: HashMap<String, Instant>,
    by: HashMap<IpAddr, Address>,
}

struct Address {
    since: Instant,
    strange: u32,
    line: Arc<Semaphore>,
    waiting: Arc<Semaphore>,
}

/// What is known of a name before it's looked up.
enum Is {
    Good,
    Unknown,
    TooMany,
    /// It has to wait for its turn, its address' first.
    New(Arc<Semaphore>, Arc<Semaphore>),
}

impl Default for Names {
    fn default() -> Self {
        Self { known: Mutex::default(), line: Arc::new(Semaphore::new(AT_ONCE)), waiting: Semaphore::new(WAIT) }
    }
}

impl Names {
    fn lock(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is(&self, name: &str, from: IpAddr) -> Is {
        let (now, mut k) = (Instant::now(), self.lock());
        if k.good.get(name).is_some_and(|until| *until > now) {
            return Is::Good;
        }
        if k.unknown.get(name).is_some_and(|until| *until > now) {
            return Is::Unknown;
        }
        let a = k.address(from, now);
        if a.strange >= STRANGE { Is::TooMany } else { Is::New(a.line.clone(), a.waiting.clone()) }
    }

    /// What the catalog said.
    fn heard(&self, name: &str, from: IpAddr, good: bool) {
        let (now, mut k) = (Instant::now(), self.lock());
        if good {
            // (Every request comes here: written again now and then.)
            if k.good.get(name).is_none_or(|until| *until < now + GOOD * 9 / 10) {
                room(&mut k.good, |until| *until > now);
                k.good.insert(name.into(), now + GOOD);
            }
            return;
        }
        k.good.remove(name);
        room(&mut k.unknown, |until| *until > now);
        // (Several may have looked it up at once: it counts for the first.)
        if k.unknown.insert(name.into(), now + UNKNOWN).is_none_or(|until| until <= now) {
            k.address(from, now).strange += 1;
        }
    }
}

impl Known {
    fn address(&mut self, from: IpAddr, now: Instant) -> &mut Address {
        let from = who(from);
        // (Those whose names are being looked up stay, as those do that asked for the most.)
        let busy = |a: &Address| Arc::strong_count(&a.line) > 1 || Arc::strong_count(&a.waiting) > 1;
        budget::counts::room(&mut self.by, &from, ENTRIES, |a| if busy(a) { Some(u64::MAX) } else { (now - a.since < WINDOW).then_some(a.strange as u64) });
        let new = || Address { since: now, strange: 0, line: Arc::new(Semaphore::new(AT_ONCE_EACH)), waiting: Arc::new(Semaphore::new(WAIT_EACH)) };
        let a = self.by.entry(from).or_insert_with(new);
        if now - a.since >= WINDOW {
            (a.since, a.strange) = (now, 0);
        }
        a
    }
}

/// Room for one more name: what is over goes first, and if that isn't enough all of it. (They are looked up again then.)
fn room<K: std::hash::Hash + Eq, V>(m: &mut HashMap<K, V>, lasts: impl Fn(&V) -> bool) {
    if m.len() >= ENTRIES {
        m.retain(|_, v| lasts(v));
        if m.len() >= ENTRIES {
            m.clear();
        }
    }
}

/// A turn in `line`, unless too many wait for one already.
async fn turn(line: &Arc<Semaphore>, waiting: &Semaphore, until: Instant) -> Option<OwnedSemaphorePermit> {
    match line.clone().try_acquire_owned() {
        Ok(p) => return Some(p),
        Err(TryAcquireError::Closed) => return None,
        Err(TryAcquireError::NoPermits) => {}
    }
    let _waits = waiting.try_acquire().ok()?;
    tokio::time::timeout_at(until, line.clone().acquire_owned()).await.ok()?.ok()
}

impl Broker {
    /// The key `username` names, for somebody at `from` who isn't known yet ([`Broker::credential`] is for one who is).
    pub async fn credential_from(&self, username: &str, from: IpAddr) -> Result<Option<Credential>, NotAsked> {
        if !auth::is_key_name(username) {
            return Ok(None);
        }
        let names = &self.names;
        // One that is known is looked up as every request's key is.
        let known = || {
            let found = self.credential(username).map_err(NotAsked::Failed)?;
            names.heard(username, from, found.is_some());
            Ok(found)
        };
        let (line, waiting) = match names.is(username, from) {
            Is::Good => return known(),
            Is::Unknown => return Ok(None),
            Is::TooMany => return Err(NotAsked::Busy),
            Is::New(line, waiting) => (line, waiting),
        };
        let until = Instant::now() + WAITS;
        let of_address = turn(&line, &waiting, until).await.ok_or(NotAsked::Busy)?;
        let of_node = turn(&names.line, &names.waiting, until).await.ok_or(NotAsked::Busy)?;
        // Others were before it meanwhile.
        match names.is(username, from) {
            Is::Good => return known(),
            Is::Unknown => return Ok(None),
            Is::TooMany => return Err(NotAsked::Busy),
            Is::New(..) => {}
        }
        let (store, name) = (self.store.clone(), username.to_string());
        let found = crate::fleet::blocking(move || {
            // (Whoever asked may leave: the lookup goes on, and has its places until it's done.)
            let _places = (of_address, of_node);
            store.credential(&name)
        });
        let found = found.await.map_err(NotAsked::Failed)?;
        names.heard(username, from, found.is_some());
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn new(n: &Names, name: &str, from: &str) -> bool {
        matches!(n.is(name, ip(from)), Is::New(..))
    }

    #[tokio::test(start_paused = true)]
    async fn a_name_nobody_has_is_remembered_and_counted_once() {
        let n = Names::default();
        for i in 0..STRANGE {
            assert!(new(&n, &format!("a{i}"), "2001:db8::1"));
            n.heard(&format!("a{i}"), ip("2001:db8::1"), false);
            // Again and again: not asked, not counted.
            assert!((0..5).all(|_| matches!(n.is(&format!("a{i}"), ip("2001:db8::1")), Is::Unknown)));
        }
        // The whole /64, and nobody else.
        assert!(matches!(n.is("b", ip("2001:db8::ffff")), Is::TooMany));
        assert!(new(&n, "b", "2001:db8:0:1::1") && new(&n, "b", "192.0.2.1"));
        // Whoever was good goes on there.
        n.heard("good", ip("2001:db8::2"), true);
        assert!(matches!(n.is("good", ip("2001:db8::1")), Is::Good));
        tokio::time::advance(WINDOW).await;
        assert!(new(&n, "a0", "192.0.2.1") && new(&n, "b", "2001:db8::1"));
        // One that is gone isn't good any more.
        n.heard("good", ip("192.0.2.1"), false);
        assert!(matches!(n.is("good", ip("192.0.2.1")), Is::Unknown));
    }

    /// Clients that never stop trying with deleted keys lock nobody out: twenty at once with each of two, for two minutes.
    #[tokio::test(start_paused = true)]
    async fn a_deleted_key_that_is_tried_for_ever_counts_once() {
        let (n, mut asked) = (Names::default(), 0);
        for i in 0..1200 {
            for key in ["gone", "gone too"] {
                let all = (0..20).filter(|_| new(&n, key, "192.0.2.1")).count();
                asked += all;
                (0..all).for_each(|_| n.heard(key, ip("192.0.2.1"), false));
            }
            assert!(new(&n, &format!("a new one {i}"), "192.0.2.1"), "after {i} tenths of a second");
            assert!(n.lock().address(ip("192.0.2.1"), Instant::now()).strange <= 2);
            tokio::time::advance(Duration::from_millis(100)).await;
        }
        // (All of a moment here. The node's line lets four through.)
        assert_eq!(asked, 2 * 2 * 20);
    }

    #[tokio::test(start_paused = true)]
    async fn tables_are_bounded() {
        let n = Names::default();
        for i in 0..3 * ENTRIES as u128 {
            let from = IpAddr::V6(std::net::Ipv6Addr::from_bits(i << 64));
            assert!(matches!(n.is(&format!("x{i}"), from), Is::New(..)));
            n.heard(&format!("x{i}"), from, i % 2 == 0);
        }
        let k = n.lock();
        assert!(k.unknown.len() <= ENTRIES && k.good.len() <= ENTRIES && k.by.len() <= ENTRIES);
    }

    #[tokio::test(start_paused = true)]
    async fn a_line_has_an_end() {
        let (line, waiting) = (Arc::new(Semaphore::new(2)), Semaphore::new(3));
        let until = Instant::now() + WAITS;
        let held = [turn(&line, &waiting, until).await.unwrap(), turn(&line, &waiting, until).await.unwrap()];
        let (at, began) = (async || turn(&line, &waiting, until).await.is_some(), Instant::now());
        let (a, b, c, d) = tokio::join!(at(), at(), at(), async { tokio::task::yield_now().await; let r = at().await; (r, began.elapsed()) });
        assert_eq!((a, b, c), (false, false, false));
        assert_eq!(d, (false, Duration::ZERO), "one too many is told at once");
        assert_eq!(began.elapsed(), WAITS);
        drop(held);
        assert!(turn(&line, &waiting, Instant::now() + WAITS).await.is_some());
    }
}
