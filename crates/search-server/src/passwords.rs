//! What checking the password of a caller who isn't known yet may cost the node.
//!
//! A password's hash is made to be slow: some milliseconds, and up to a second for the dearest a cluster's owner may store. So a
//! check that has to make one ([`search_es::xpack::security::costs_a_hash`]: a password that was right before doesn't) waits for one
//! of [`SLOTS`], taken by turns between clusters, and runs with its thread taken out of the reactor. What the refused ones of an
//! address have cost is counted, and past [`MOST`] a [`WINDOW`] that address is refused without a hash.
//!
//! The line is long on purpose: a cluster that just woke has every client of its own in it with the same right password, which is
//! hashed once and lets the rest through.

use crate::allow::{Origin, canonical};
use crate::limits::{FairPermit, FairScheduler};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Checks that run at once.
const SLOTS: usize = 2;
/// Checks of one cluster that may wait…
const WAITING: usize = 1024;
/// …and how long.
const WAIT: Duration = Duration::from_secs(5);
const WINDOW: Duration = Duration::from_secs(60);
/// What the refused checks of one address may cost in a window…
const MOST: Duration = Duration::from_secs(2);
/// …of which one counts as this at the most: a dear hash isn't used up by one mistake.
const ONE: Duration = Duration::from_millis(500);
/// Addresses remembered.
const ADDRESSES: usize = 10_000;

struct Spent {
    since: Instant,
    cost: Duration,
}

pub struct Passwords {
    slots: Arc<FairScheduler>,
    spent: Mutex<HashMap<IpAddr, Spent>>,
}

/// Come back after so many seconds.
#[derive(Debug, PartialEq, Eq)]
pub struct Later(pub u64);

/// A check whose turn it is.
pub struct Check<'a> {
    of: &'a Passwords,
    origin: Origin,
    since: Instant,
    _slot: FairPermit,
}

/// Whose cost is counted together: an address, or an IPv6 one's /64, all of which one host has.
fn address(origin: Origin) -> Option<IpAddr> {
    let Origin::Client(ip) = origin else { return None };
    Some(match canonical(ip) {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from_bits(v6.to_bits() >> 64 << 64)),
        v4 => v4,
    })
}

impl Default for Passwords {
    fn default() -> Self {
        Passwords { slots: FairScheduler::new(SLOTS), spent: Mutex::default() }
    }
}

impl Passwords {
    /// Whether a password from `origin` may still be checked.
    pub fn may(&self, origin: Origin) -> Result<(), Later> {
        let Some(a) = address(origin) else { return Ok(()) };
        match self.spent.lock().get(&a) {
            Some(s) if s.cost >= MOST && s.since.elapsed() < WINDOW => Err(Later(WINDOW.saturating_sub(s.since.elapsed()).as_secs() + 1)),
            _ => Ok(()),
        }
    }

    async fn slot(&self, cluster: &Arc<str>) -> Result<FairPermit, Later> {
        if self.slots.waiting_of(cluster) >= WAITING {
            return Err(Later(1));
        }
        tokio::time::timeout(WAIT, self.slots.acquire(cluster)).await.map_err(|_| Later(1))
    }

    /// Waits for the turn of a check of a password of `cluster`'s.
    pub async fn check(&self, cluster: &Arc<str>, origin: Origin) -> Result<Check<'_>, Later> {
        self.may(origin)?;
        let slot = self.slot(cluster).await?;
        // (Those of the address before it may have been refused meanwhile.)
        self.may(origin)?;
        Ok(Check { of: self, origin, since: Instant::now(), _slot: slot })
    }

    fn count(&self, origin: Origin, cost: Duration) {
        let Some(a) = address(origin) else { return };
        let mut all = self.spent.lock();
        budget::counts::room(&mut all, &a, ADDRESSES, |s| (s.since.elapsed() < WINDOW).then_some(s.cost.as_micros() as u64));
        let s = all.entry(a).or_insert_with(|| Spent { since: Instant::now(), cost: Duration::ZERO });
        if s.since.elapsed() >= WINDOW {
            *s = Spent { since: Instant::now(), cost: Duration::ZERO };
        }
        s.cost += cost.min(ONE);
    }
}

/// The same line for the passwords that `cluster`'s requests hash themselves: whoever sends those is known.
pub struct OfCluster {
    pub all: Arc<Passwords>,
    pub cluster: Arc<str>,
}

impl search_es::xpack::security::turns::Turns for OfCluster {
    fn turn(&self) -> std::pin::Pin<Box<dyn Future<Output = search_es::xpack::security::turns::Turn> + Send + '_>> {
        Box::pin(async move {
            match self.all.slot(&self.cluster).await {
                Ok(slot) => Ok(Box::new(slot) as _),
                Err(Later(s)) => Err(s),
            }
        })
    }
}

impl Check<'_> {
    /// Runs `f`, which hashes, with this thread's other work handed to another.
    pub fn run<T>(&self, f: impl FnOnce() -> T) -> T {
        match tokio::runtime::Handle::try_current() {
            Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(f),
            _ => f(),
        }
    }

    /// The caller was refused: what it cost is its address's.
    pub fn refused(self) {
        self.of.count(self.origin, self.since.elapsed());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from(ip: &str) -> Origin {
        Origin::Client(ip.parse().unwrap())
    }

    #[tokio::test]
    async fn an_address_waits_once_its_refusals_have_cost_enough() {
        let p = Passwords::default();
        let c: Arc<str> = "c".into();
        for _ in 0..4 {
            let mut check = p.check(&c, from("192.0.2.1")).await.unwrap_or_else(|l| panic!("{l:?}"));
            check.since = Instant::now().checked_sub(Duration::from_secs(9)).unwrap();
            check.refused();
        }
        assert!(p.check(&c, from("192.0.2.1")).await.is_err_and(|l| (1..=60).contains(&l.0)));
        assert!(p.may(from("::ffff:192.0.2.1")).is_err(), "the same address");
        // Nobody else does, nor does roll itself.
        assert!(p.check(&c, from("192.0.2.2")).await.is_ok() && p.check(&c, Origin::Internal).await.is_ok());
        // Of IPv6 a whole /64 is one.
        for i in 0..4 {
            p.count(from(&format!("2001:db8::{i}")), ONE);
        }
        assert!(p.may(from("2001:db8::ffff")).is_err() && p.may(from("2001:db8:0:1::1")).is_ok());
    }

    #[tokio::test]
    async fn few_checks_run_and_clusters_take_turns() {
        let p = Arc::new(Passwords::default());
        let (a, b): (Arc<str>, Arc<str>) = ("a".into(), "b".into());
        let wait = |c: &Arc<str>| {
            let (p, c) = (p.clone(), c.clone());
            tokio::spawn(async move { p.check(&c, from("192.0.2.1")).await.map(drop) })
        };
        let mut running = Vec::new();
        for _ in 0..SLOTS {
            running.push(p.check(&a, from("192.0.2.1")).await.unwrap_or_else(|l| panic!("{l:?}")));
        }
        let waits: Vec<_> = (0..WAITING).map(|_| wait(&a)).collect();
        while p.slots.waiting() < WAITING {
            tokio::task::yield_now().await;
        }
        assert_eq!(wait(&a).await.unwrap(), Err(Later(1)), "the cluster's line is full");
        // Another cluster's caller comes after one of them, not after all.
        let other = wait(&b);
        while p.slots.waiting() <= WAITING {
            tokio::task::yield_now().await;
        }
        drop(running);
        assert_eq!(other.await.unwrap(), Ok(()));
        for w in waits {
            assert_eq!(w.await.unwrap(), Ok(()));
        }
        // What a request hashes itself waits in the same line.
        let inside = OfCluster { all: p.clone(), cluster: b.clone() };
        let both = (p.check(&a, Origin::Internal).await, search_es::xpack::security::turns::Turns::turn(&inside).await);
        assert!(both.0.is_ok() && both.1.is_ok() && p.slots.running() == SLOTS);
        drop(both);
        assert_eq!(p.slots.running(), 0);
        // Nobody waits for long.
        for _ in 0..SLOTS {
            std::mem::forget(p.slots.acquire(&a).await);
        }
        assert_eq!(wait(&b).await.unwrap(), Err(Later(1)));
    }
}
