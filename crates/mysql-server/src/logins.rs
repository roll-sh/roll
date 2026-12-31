//! Clients that are logging in, whom nobody knows yet: how many at once, and from how many places.
//!
//! One network has a share, and waits for its own when it uses that up: a pool behind one address that
//! opens hundreds of connections gets them all, a few at a time. When all places are taken the
//! oldest login goes: an honest one is over in milliseconds, so it is somebody's who says nothing.
//!
//! **Whose user is looked up** ([`Logins::stranger`]): each network has one place among those whose password nobody has checked
//! yet, so that who asks from many connections isn't asked for sooner.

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
    /// One of them at a time has a user looked up.
    asks: Arc<Semaphore>,
}

/// The one of a network whose user is looked up, until it is dropped: that may be later than its client leaves.
pub(crate) struct Stranger {
    of: Arc<Logins>,
    network: IpAddr,
    _one: OwnedSemaphorePermit,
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
        Logins { most: most.max(1), each: each.max(1), state: Mutex::default(), long: Semaphore::new(LONG_KB) }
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
    pub async fn stranger(self: &Arc<Self>, from: IpAddr) -> Stranger {
        let (here, _, asks, _) = self.here(from);
        let one = asks.acquire_owned().await.expect("nobody closes it");
        // (`here` counts until this does.)
        if let Some(n) = self.state.lock().networks.get_mut(&here.network) {
            n.here += 1;
        }
        Stranger { of: self.clone(), network: here.network, _one: one }
    }

    /// One less of this network.
    fn leaves(&self, network: IpAddr, waits: bool) {
        let mut s = self.state.lock();
        s.waiting -= waits as usize;
        if let Some(n) = s.networks.get_mut(&network) {
            n.here -= 1;
            if n.here == 0 {
                s.networks.remove(&network);
            }
        }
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
        self.of.leaves(self.network, self.waits);
    }
}

impl Drop for Stranger {
    fn drop(&mut self) {
        self.of.leaves(self.network, false);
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

    /// Who asks from many connections has one place among strangers.
    #[tokio::test]
    async fn a_network_has_one_user_looked_up_at_a_time() {
        let l = Arc::new(Logins::new(64, 64));
        let ip = |n: u8| IpAddr::from([198, 51, 100, n]);
        let soon = |n| tokio::time::timeout(Duration::from_millis(50), l.stranger(ip(n)));
        let first = l.stranger(ip(1)).await;
        assert!(soon(1).await.is_err() && soon(2).await.is_ok());
        drop(first);
        assert!(soon(1).await.is_ok());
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
