//! Clients that are logging in, whom nobody knows yet: how many at once, and from how many places.
//!
//! One network has a share, and waits for its own when it uses that up: a pool behind one address that
//! opens hundreds of connections gets them all, a few at a time. When all places are taken the
//! oldest login goes: an honest one is over in milliseconds, so it is somebody's who says nothing.
//!
//! **Whose turn it is to have a user looked up** ([`Logins::strangers_turn`], [`Logins::customers_turn`]). That is asked of the catalog, which has
//! few connections for it, and each question keeps a thread. Those whose password nobody has checked yet have a line of their own, so
//! that a session which wakes never stands behind them; in it each network has one place, so that who asks from many connections isn't
//! asked for sooner. In the customers' line each database has one.

use parking_lot::Mutex;
use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, SemaphorePermit};
use tokio_util::sync::CancellationToken;

/// What all logins together may send that is longer than [`SHORT`], in KB. One that finds no room is refused.
const LONG_KB: usize = 16 << 10;
/// A login's packets have a few hundred bytes. Up to so many they are not counted: every place may have them.
pub(crate) const SHORT: usize = 4 << 10;

/// For each place as many clients may wait, all networks' together. One network's are at most as many
/// as there are places.
const WAIT: usize = 8;

pub(crate) struct Logins {
    most: usize,
    each: usize,
    state: Mutex<State>,
    long: Semaphore,
    /// Whose turn it is among strangers, and among those who are logged in.
    strangers: Semaphore,
    customers: Semaphore,
}

#[derive(Default)]
struct State {
    /// Those at work, by when they began.
    active: BTreeMap<u64, CancellationToken>,
    next: u64,
    waiting: usize,
    networks: HashMap<IpAddr, Network>,
}

struct Network {
    share: Arc<Semaphore>,
    /// Its clients, at work or waiting.
    here: usize,
    /// One of them at a time stands in line for a look at the users.
    asks: Arc<Semaphore>,
}

/// Somebody's turn to have users looked up, until it is dropped.
pub(crate) struct Turn<'l> {
    _all: SemaphorePermit<'l>,
    _mine: OwnedSemaphorePermit,
    _here: Option<Here<'l>>,
}

/// A login's place, until it is dropped.
pub(crate) struct Login<'l> {
    n: u64,
    /// It has to go: somebody newer needs the place.
    pub out: CancellationToken,
    here: Here<'l>,
    _turn: OwnedSemaphorePermit,
}

/// A client of a network.
struct Here<'l> {
    of: &'l Logins,
    network: IpAddr,
    waits: bool,
}

/// Who has one IPv6 address has the 2^64 around it.
fn network(from: IpAddr) -> IpAddr {
    match from.to_canonical() {
        IpAddr::V6(a) => IpAddr::V6((u128::from(a) >> 64 << 64).into()),
        v4 => v4,
    }
}

impl Logins {
    pub fn new(most: usize, each: usize) -> Logins {
        Logins { most: most.max(1), each: each.max(1), state: Mutex::default(), long: Semaphore::new(LONG_KB), strangers: Semaphore::new(1), customers: Semaphore::new(1) }
    }

    /// `n` lookups at a time for customers, instead of one.
    pub fn with_lookups(mut self, n: usize) -> Logins {
        self.customers = Semaphore::new(n.max(1));
        self
    }

    fn here(&self, from: IpAddr) -> (Here<'_>, Arc<Semaphore>, Arc<Semaphore>, usize) {
        let network = network(from);
        let mut s = self.state.lock();
        let one = || Arc::new(Semaphore::new(1));
        let n = s.networks.entry(network).or_insert_with(|| Network { share: Arc::new(Semaphore::new(self.each)), here: 0, asks: one() });
        n.here += 1;
        let (share, asks, others) = (n.share.clone(), n.asks.clone(), n.here - 1);
        drop(s);
        (Here { of: self, network, waits: false }, share, asks, others)
    }

    /// For somebody at `from` whose password isn't checked yet.
    pub async fn strangers_turn(&self, from: IpAddr) -> Turn<'_> {
        let (here, _, asks, _) = self.here(from);
        let mine = asks.acquire_owned().await.expect("nobody closes it");
        Turn { _all: self.strangers.acquire().await.expect("nobody closes it"), _mine: mine, _here: Some(here) }
    }

    /// For a session of a database that somebody logged in to; `its` is that database's.
    pub async fn customers_turn(&self, its: Arc<Semaphore>) -> Turn<'_> {
        let mine = its.acquire_owned().await.expect("nobody closes it");
        Turn { _all: self.customers.acquire().await.expect("nobody closes it"), _mine: mine, _here: None }
    }

    /// A place, once the network has one in its share. `None`: too many wait already.
    pub async fn enter(&self, from: IpAddr) -> Option<Login<'_>> {
        let (mut here, share, _, others) = self.here(from);
        let turn = match share.clone().try_acquire_owned() {
            Ok(turn) => turn,
            Err(_) => {
                here.waits = {
                    let mut s = self.state.lock();
                    let room = others < self.most && s.waiting < WAIT * self.most;
                    s.waiting += room as usize;
                    room
                };
                if !here.waits {
                    return None;
                }
                let turn = share.acquire_owned().await.ok()?;
                here.waits = false;
                self.state.lock().waiting -= 1;
                turn
            }
        };
        let mut s = self.state.lock();
        while s.active.len() >= self.most {
            let Some((_, oldest)) = s.active.pop_first() else { break };
            oldest.cancel();
        }
        let (n, out) = (s.next, CancellationToken::new());
        s.next += 1;
        s.active.insert(n, out.clone());
        drop(s);
        Some(Login { n, out, here, _turn: turn })
    }
}

impl<'l> Login<'l> {
    /// Room for a packet of `bytes`, while what comes back is kept. `None`: others have all there is.
    pub fn room(&self, bytes: usize) -> Option<Option<SemaphorePermit<'l>>> {
        match bytes {
            0..=SHORT => Some(None),
            _ => self.here.of.long.try_acquire_many(bytes.div_ceil(1 << 10) as u32).ok().map(Some),
        }
    }
}

impl Drop for Login<'_> {
    fn drop(&mut self) {
        self.here.of.state.lock().active.remove(&self.n);
    }
}

impl Drop for Here<'_> {
    fn drop(&mut self) {
        let mut s = self.of.state.lock();
        s.waiting -= self.waits as usize;
        if let Some(n) = s.networks.get_mut(&self.network) {
            n.here -= 1;
            if n.here == 0 {
                s.networks.remove(&self.network);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn a_network_waits_for_its_share_and_the_oldest_makes_room() {
        let l = Logins::new(2, 1);
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let a = l.enter(ip("2001:db8:1:1::1")).await.unwrap();
        let (b, _) = tokio::join!(tokio::time::timeout(Duration::from_millis(20), l.enter(ip("2001:db8:1:1:ffff::2"))), async {
            tokio::task::yield_now().await;
            // One works and one waits: as many as there are places.
            assert!(l.enter(ip("2001:db8:1:1::3")).await.is_none());
        });
        assert!(b.is_err());
        let c = l.enter(ip("2001:db8:1:2::1")).await.unwrap();
        assert!(!a.out.is_cancelled());
        let d = l.enter(ip("::ffff:198.51.100.7")).await.unwrap();
        assert!(a.out.is_cancelled() && !c.out.is_cancelled());
        drop(a);
        let e = l.enter(ip("2001:db8:1:1::4")).await.unwrap();
        assert!(c.out.is_cancelled() && !d.out.is_cancelled());
        drop((c, d, e));
        let s = l.state.lock();
        assert!(s.active.is_empty() && s.networks.is_empty() && s.waiting == 0);
    }

    /// Who asks from many connections has one place in the line, and customers don't stand in it.
    #[tokio::test]
    async fn a_stranger_waits_for_as_many_as_there_are_networks() {
        let l = Arc::new(Logins::new(64, 64));
        let ip = |n: u8| IpAddr::from([198, 51, 100, n]);
        let first = l.strangers_turn(ip(1)).await;
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut all = Vec::new();
        for from in [1, 1, 1, 1, 2, 1, 3] {
            let (l, order) = (l.clone(), order.clone());
            all.push(tokio::spawn(async move {
                let _turn = l.strangers_turn(ip(from)).await;
                order.lock().push(from);
                tokio::task::yield_now().await;
            }));
            tokio::task::yield_now().await;
        }
        // Nobody's turn yet; a customer's it is at once, though each of a database's waits for the one before.
        let its = Arc::new(Semaphore::new(1));
        drop(tokio::time::timeout(Duration::from_secs(1), l.customers_turn(its)).await.expect("nobody is before it"));
        assert!(order.lock().is_empty());
        drop(first);
        for t in all {
            t.await.unwrap();
        }
        let order = order.lock();
        let at = |n: u8| order.iter().position(|o| *o == n).unwrap();
        assert!(at(2) <= 2 && at(3) <= 3, "{order:?}");
        assert!(l.state.lock().networks.is_empty());
    }

    #[tokio::test]
    async fn long_packets_have_one_bound_together() {
        let l = Logins::new(8, 8);
        let ip = "198.51.100.7".parse().unwrap();
        let (a, b) = (l.enter(ip).await.unwrap(), l.enter(ip).await.unwrap());
        let all = a.room(LONG_KB << 10).unwrap();
        assert!(all.is_some() && b.room(SHORT + 1).is_none() && b.room(SHORT).unwrap().is_none());
        drop(all);
        assert!(b.room(SHORT + 1).is_some());
    }
}
