//! Clients that are logging in, whom nobody knows yet: how many at once, and from how many places.
//!
//! One network has a share, and waits for its own when it uses that up: a pool behind one address that
//! opens hundreds of connections gets them all, a few at a time. When all places are taken the
//! oldest login goes: an honest one is over in milliseconds, so it is somebody's who says nothing.

use parking_lot::Mutex;
use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::sync::{Arc, Weak};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

pub(crate) struct Logins {
    most: usize,
    each: usize,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// By when they came.
    all: BTreeMap<u64, CancellationToken>,
    next: u64,
    /// The shares of the networks that are here.
    shares: HashMap<IpAddr, Weak<Semaphore>>,
}

/// A login's place, until it is dropped.
pub(crate) struct Login<'l> {
    of: &'l Logins,
    n: u64,
    network: IpAddr,
    share: Arc<Semaphore>,
    turn: Option<OwnedSemaphorePermit>,
    /// It has to go: somebody newer needs the place.
    pub out: CancellationToken,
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
        Logins { most: most.max(1), each: each.max(1), state: Mutex::default() }
    }

    pub fn enter(&self, from: IpAddr) -> Login<'_> {
        let network = network(from);
        let mut s = self.state.lock();
        while s.all.len() >= self.most {
            let Some((_, oldest)) = s.all.pop_first() else { break };
            oldest.cancel();
        }
        let (n, out) = (s.next, CancellationToken::new());
        s.next += 1;
        s.all.insert(n, out.clone());
        let share = s.shares.get(&network).and_then(Weak::upgrade).unwrap_or_else(|| {
            let share = Arc::new(Semaphore::new(self.each));
            s.shares.insert(network, Arc::downgrade(&share));
            share
        });
        drop(s);
        Login { of: self, n, network, share, turn: None, out }
    }
}

impl Login<'_> {
    /// Wait until its network has a place in its share.
    pub async fn turn(&mut self) {
        self.turn = self.share.clone().acquire_owned().await.ok();
    }
}

impl Drop for Login<'_> {
    fn drop(&mut self) {
        let mut s = self.of.state.lock();
        s.all.remove(&self.n);
        // The permit holds the share too.
        self.turn = None;
        if Arc::strong_count(&self.share) == 1 {
            s.shares.remove(&self.network);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn a_network_waits_for_its_share_and_the_oldest_makes_room() {
        let l = Logins::new(3, 1);
        let mut a = l.enter("2001:db8:1:1::1".parse().unwrap());
        a.turn().await;
        let mut b = l.enter("2001:db8:1:1:ffff::2".parse().unwrap());
        assert!(tokio::time::timeout(Duration::from_millis(20), b.turn()).await.is_err());
        let mut c = l.enter("2001:db8:1:2::1".parse().unwrap());
        c.turn().await;
        let mut d = l.enter("::ffff:198.51.100.7".parse().unwrap());
        d.turn().await;
        assert!(a.out.is_cancelled() && !b.out.is_cancelled());
        drop(a);
        b.turn().await;
        drop((b, c, d));
        let s = l.state.lock();
        assert!(s.all.is_empty() && s.shares.is_empty());
    }
}
