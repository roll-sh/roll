//! Connections that haven't signed in yet: how long each has, and how many a node lets wait at
//! once. A place is given back as soon as the connection has its stream (or ends), so neither
//! limit concerns clients that are signed in.

use crate::Config;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{Instant, timeout_at};
use tracing::warn;

/// The largest request before a connection has signed in: Apache Kafka's default
/// `sasl.server.max.receive.size`.
pub const MAX_FRAME: usize = 512 * 1024;

/// How often a node says that it's closing connections to make room.
const TELL_EVERY: Duration = Duration::from_secs(60);

/// The connections of a node that are signing in.
#[derive(Default)]
pub struct SignIns(Mutex<Waiting>);

#[derive(Default)]
struct Waiting {
    all: usize,
    /// Each address's, the oldest first. A connection ends when its sender here is dropped.
    by: HashMap<IpAddr, BTreeMap<u64, watch::Sender<()>>>,
    /// The next one's number.
    next: u64,
    /// Closed to make room since `told`, when that was last logged.
    closed: u64,
    told: Option<Instant>,
}

/// A connection's place and time to sign in; dropping it gives the place back.
pub(crate) struct SigningIn {
    until: Instant,
    at: Arc<SignIns>,
    who: IpAddr,
    id: u64,
    place: watch::Receiver<()>,
}

/// Who an address counts as: an IPv6 host usually has a whole /64 to itself.
pub(crate) fn who(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from_bits(v6.to_bits() >> 64 << 64)),
        v4 => v4,
    }
}

impl SignIns {
    /// A place for a connection from `ip`, with `time` to sign in. When all are taken, the oldest
    /// connection of the address that holds the most makes room: a crowd from a few addresses
    /// only pushes out its own.
    pub(crate) fn enter(self: &Arc<Self>, config: &Config, ip: IpAddr, time: Duration) -> SigningIn {
        let who = who(ip);
        let mut w = self.lock();
        if w.all >= config.sign_in_places {
            w.make_room();
        }
        let id = w.next;
        w.next += 1;
        w.all += 1;
        let (held, place) = watch::channel(());
        w.by.entry(who).or_default().insert(id, held);
        SigningIn { until: Instant::now() + time, at: self.clone(), who, id, place }
    }

    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Waiting {
    fn make_room(&mut self) {
        // Of several with as many, the one that has waited longest.
        let most = self.by.iter().filter_map(|(who, held)| Some((held.len(), Reverse(*held.keys().next()?), *who))).max();
        let Some((_, Reverse(id), who)) = most else { return };
        self.leave(who, id);
        self.closed += 1;
        if self.told.is_none_or(|t| t.elapsed() >= TELL_EVERY) {
            warn!(closed = self.closed, waiting = self.all, addresses = self.by.len(), "kafka: too many connections are signing in; closing the oldest of the address with the most");
            self.closed = 0;
            self.told = Some(Instant::now());
        }
    }

    fn leave(&mut self, who: IpAddr, id: u64) {
        let Some(held) = self.by.get_mut(&who) else { return };
        if held.remove(&id).is_some() {
            self.all -= 1;
        }
        if held.is_empty() {
            self.by.remove(&who);
        }
    }
}

impl SigningIn {
    /// `f`'s answer, or `None` once the time is over or the place is another's.
    pub(crate) async fn during<F: Future>(&self, f: F) -> Option<F::Output> {
        let mut place = self.place.clone();
        tokio::select! {
            biased;
            r = timeout_at(self.until, f) => r.ok(),
            _ = place.changed() => None,
        }
    }
}

impl Drop for SigningIn {
    fn drop(&mut self) {
        self.at.lock().leave(self.who, self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Places for `n`, and a way in.
    fn places(n: usize) -> (Arc<SignIns>, impl Fn(&str) -> SigningIn) {
        let config = Config { sign_in_places: n, ..Config::local(Default::default()) };
        let at = Arc::new(SignIns::default());
        let enter = at.clone();
        (at, move |ip| enter.enter(&config, ip.parse().unwrap(), Duration::from_secs(60)))
    }

    fn closed(c: &SigningIn) -> bool {
        c.place.has_changed().is_err()
    }

    #[test]
    fn a_crowd_only_pushes_out_its_own() {
        let (at, enter) = places(10);
        let honest = [enter("198.51.100.7"), enter("198.51.100.8")];
        // One network, whichever of its addresses it uses.
        let mut crowd: Vec<_> = (1..=8).map(|i| enter(&format!("2001:db8::{i}"))).collect();
        assert!(!crowd.iter().chain(&honest).any(closed), "there's a place for each");

        let newcomer = enter("198.51.100.9");
        assert_eq!(crowd.iter().map(closed).collect::<Vec<_>>(), [true, false, false, false, false, false, false, false]);
        crowd.extend((1..=50).map(|i| enter(&format!("2001:db8::{i}"))));
        assert_eq!(crowd.iter().filter(|c| !closed(c)).count(), 7);
        assert!(!crowd[51..].iter().any(closed), "its newest are the ones left");
        assert!(!closed(&newcomer) && !honest.iter().any(closed));
        assert_eq!(at.lock().all, 10);

        drop((crowd, honest, newcomer));
        let w = at.lock();
        assert_eq!((w.all, w.by.len()), (0, 0), "every place is given back, once");
    }

    #[test]
    fn of_as_many_the_one_that_waited_longest_goes() {
        let (_, enter) = places(4);
        let held = ["192.0.2.1", "192.0.2.2", "192.0.2.2", "::ffff:192.0.2.1"].map(&enter);
        let _next = enter("192.0.2.3");
        assert_eq!(held.each_ref().map(closed), [true, false, false, false]);
        let _next = enter("192.0.2.4");
        assert_eq!(held.each_ref().map(closed), [true, true, false, false]);
    }
}
