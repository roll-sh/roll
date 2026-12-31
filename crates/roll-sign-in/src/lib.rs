//! Connections that haven't signed in yet: how long each has, and how many a listener lets wait at
//! once. A place is given back as soon as the client has signed in (or the connection ends), so
//! neither limit concerns clients that have.

use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasher, RandomState};
use std::net::{IpAddr, Ipv6Addr};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until, timeout_at};
use tracing::warn;

/// How many places a listener has. When a node leaves, its clients come back over some seconds, and then some hundred wait at once
/// even if thousands do (measured). When one dies, all come back in one moment.
pub const PLACES: usize = 1_000;
/// For products whose clients are many behind one address: poolers and large applications.
pub const MANY: usize = 2_000;

/// For so many answers a client's time stands still. A sign-in needs a few; who asks again and again has only its time.
pub const ANSWERS: u32 = 10;
/// How often a node says that it's closing connections to make room.
const TELL_EVERY: Duration = Duration::from_secs(60);

/// The connections of a listener that are signing in.
pub struct SignIns {
    /// Whose they are, for the log.
    what: String,
    places: usize,
    waiting: Mutex<Waiting>,
}

#[derive(Default)]
struct Waiting {
    all: usize,
    /// Each address's. A connection ends when its sender here is dropped.
    by: HashMap<IpAddr, BTreeMap<u64, watch::Sender<()>>>,
    /// The next one's number.
    next: u64,
    /// Closed to make room since `told`, when that was last logged.
    closed: u64,
    told: Option<Instant>,
    dice: RandomState,
}

/// A connection's place and time to sign in; dropping it gives the place back.
pub struct SigningIn {
    until: Instant,
    at: Arc<SignIns>,
    who: IpAddr,
    id: u64,
    place: watch::Receiver<()>,
}

/// Who an address counts as: an IPv6 host usually has a whole /64 to itself.
pub fn who(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from_bits(v6.to_bits() >> 64 << 64)),
        v4 => v4,
    }
}

impl SignIns {
    pub fn new(what: impl Into<String>, places: usize) -> Arc<Self> {
        Arc::new(SignIns { what: what.into(), places, waiting: Mutex::default() })
    }

    /// A place for a connection from `ip`, with `time` to sign in. When all are taken, a connection
    /// of the address that holds the most makes room: a crowd from a few addresses only pushes out
    /// its own.
    ///
    /// Which one is chance, the only rule of five with which everybody got in, in twelve cases (simulated, an address each):
    /// - the oldest: it's nearly signed in. Nobody got in while more came in a login's time than there are places.
    /// - the oldest (or any) once it had 1 s, else the newcomer: the same as soon as handshakes were slow.
    /// - the oldest once it had 5 s, else the newcomer: a crowd that never signs in has them too, and kept others out.
    pub fn enter(self: &Arc<Self>, ip: IpAddr, time: Duration) -> SigningIn {
        let who = who(ip);
        let mut w = self.lock();
        if w.all >= self.places {
            w.make_room(&self.what);
        }
        let id = w.next;
        w.next += 1;
        let (held, place) = watch::channel(());
        w.all += 1;
        w.by.entry(who).or_default().insert(id, held);
        SigningIn { until: Instant::now() + time, at: self.clone(), who, id, place }
    }

    /// How many are signing in.
    pub fn waiting(&self) -> usize {
        self.lock().all
    }

    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Waiting {
    fn make_room(&mut self, what: &str) {
        let Some(most) = self.by.values().map(BTreeMap::len).max() else { return };
        let any = |of: usize, throw: u8| (self.dice.hash_one((self.next, throw)) % of as u64) as usize;
        let with_most = || self.by.iter().filter(|(_, held)| held.len() == most);
        let Some((who, held)) = with_most().nth(any(with_most().count(), 0)) else { return };
        let Some((who, id)) = held.keys().nth(any(most, 1)).map(|id| (*who, *id)) else { return };
        self.leave(who, id);
        self.closed += 1;
        if self.told.is_none_or(|t| t.elapsed() >= TELL_EVERY) {
            warn!(what, closed = self.closed, waiting = self.all, addresses = self.by.len(), "too many connections are signing in; closing one of the address with the most");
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
    pub async fn during<F: Future>(&self, f: F) -> Option<F::Output> {
        let mut place = self.place.clone();
        tokio::select! {
            biased;
            r = timeout_at(self.until, f) => r.ok(),
            _ = tokio::task::unconstrained(place.changed()) => None,
        }
    }
}

/// A connection's place for as long as it needs it, held by whoever carries the connection and given back by whoever signs its client in.
#[derive(Clone)]
pub struct Place(Arc<Placed>);

struct Placed {
    stands: Mutex<Stands>,
    /// When its time is over; `None` while the client waits for us.
    until: watch::Sender<Option<Instant>>,
    /// How many [`WaitsForUs`] there are, and what was left of its time at the first.
    waits: Mutex<(u32, Duration)>,
    /// Of [`ANSWERS`].
    answers: AtomicU32,
}

/// While it lives, the client waits for us and its time stands still ([`Place::waits_for_us`]).
pub struct WaitsForUs(Option<Place>);

impl Drop for WaitsForUs {
    fn drop(&mut self) {
        let Some(place) = &self.0 else { return };
        let mut waits = place.0.waits.lock().unwrap_or_else(PoisonError::into_inner);
        waits.0 -= 1;
        if waits.0 == 0 {
            place.0.until.send_replace(Some(Instant::now() + waits.1));
        }
    }
}

/// How a connection stands with its place.
enum Stands {
    Waits(SigningIn),
    SignedIn,
    Lost,
}

impl From<SigningIn> for Place {
    fn from(s: SigningIn) -> Self {
        let until = watch::Sender::new(Some(s.until));
        Place(Arc::new(Placed { stands: Mutex::new(Stands::Waits(s)), until, waits: Mutex::default(), answers: AtomicU32::new(0) }))
    }
}

impl Place {
    fn lock(&self) -> MutexGuard<'_, Stands> {
        self.0.stands.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The client has said what it had to and waits for an answer (its database is loading, moving, its password is being
    /// checked): that isn't its time, for the first [`ANSWERS`]. (Its place can still be lost to another.)
    pub fn waits_for_us(&self) -> WaitsForUs {
        if self.0.answers.fetch_add(1, Ordering::Relaxed) >= ANSWERS {
            return WaitsForUs(None);
        }
        let mut waits = self.0.waits.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(until) = self.0.until.send_replace(None) {
            waits.1 = until.saturating_duration_since(Instant::now());
        }
        waits.0 += 1;
        WaitsForUs(Some(self.clone()))
    }

    /// The client has signed in, or is somebody else's to sign in now: neither limit concerns it any more.
    pub fn signed_in(&self) {
        self.now(Stands::SignedIn);
    }

    /// Whether [`Self::lost`] has returned: what is left of the connection ends with it.
    pub fn is_lost(&self) -> bool {
        matches!(*self.lock(), Stands::Lost)
    }

    /// Returns when the time is over or the place is another's (then it's given back); never once the client has signed in.
    pub async fn lost(&self) {
        // (Whatever its connection does in the same task: one that always has something to do would leave nothing of tokio's budget
        // for a clock.)
        tokio::task::unconstrained(async {
            let waits = match &*self.lock() {
                Stands::Waits(s) => Some(s.place.clone()),
                _ => None,
            };
            if let Some(mut place) = waits {
                let mut clock = self.0.until.subscribe();
                loop {
                    let until = *clock.borrow_and_update();
                    let over = async {
                        match until {
                            Some(t) => sleep_until(t).await,
                            None => std::future::pending().await,
                        }
                    };
                    tokio::select! {
                        biased;
                        _ = place.changed() => break,
                        _ = clock.changed() => {}
                        () = over => break,
                    }
                }
                self.now(Stands::Lost);
            }
            if !self.is_lost() {
                std::future::pending().await
            }
        })
        .await
    }

    /// The first to say how it ends decides.
    fn now(&self, how: Stands) {
        let mut stands = self.lock();
        if matches!(*stands, Stands::Waits(_)) {
            let its = std::mem::replace(&mut *stands, how);
            drop(stands);
            drop(its);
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
        let at = SignIns::new("test", n);
        let enter = at.clone();
        (at, move |ip| enter.enter(ip.parse().unwrap(), Duration::from_secs(60)))
    }

    fn closed(c: &SigningIn) -> bool {
        c.place.has_changed().is_err()
    }

    #[test]
    fn a_crowd_only_pushes_out_its_own() {
        assert_eq!(who("::ffff:192.0.2.1".parse().unwrap()), IpAddr::from([192, 0, 2, 1]));
        let (at, enter) = places(10);
        let honest = [enter("198.51.100.7"), enter("198.51.100.8")];
        // One network, whichever of its addresses it uses.
        let mut crowd: Vec<_> = (1..=8).map(|i| enter(&format!("2001:db8::{i}"))).collect();
        assert!(!crowd.iter().chain(&honest).any(closed), "there's a place for each");

        let newcomer = enter("198.51.100.9");
        assert_eq!(crowd.iter().filter(|c| closed(c)).count(), 1);
        crowd.extend((1..=50).map(|i| enter(&format!("2001:db8::{i}"))));
        assert_eq!(crowd.iter().filter(|c| !closed(c)).count(), 7);
        assert!(!closed(&newcomer) && !honest.iter().any(closed));
        assert_eq!(at.lock().all, 10);

        drop((crowd, honest, newcomer));
        let w = at.lock();
        assert_eq!((w.all, w.by.len()), (0, 0), "every place is given back, once");
    }

    /// `clients` come over three seconds, beside `crowd` that never sign in; each has an address of its own, needs 200 ms, and tries again
    /// after a second. Whether all clients get in.
    async fn all_get_in(clients: u32, crowd: u32) -> bool {
        let at = SignIns::new("test", 100);
        let mut never = tokio::task::JoinSet::new();
        for i in 0..crowd {
            let at = at.clone();
            never.spawn(async move {
                tokio::time::sleep(Duration::from_secs(1).mul_f64(i as f64 / crowd as f64)).await;
                loop {
                    Place::from(at.enter(IpAddr::V4((0x0b00_0000 + i).into()), Duration::from_secs(30))).lost().await;
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            });
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
        let mut all = tokio::task::JoinSet::new();
        for i in 0..clients {
            let at = at.clone();
            all.spawn(async move {
                tokio::time::sleep(Duration::from_secs(3).mul_f64(i as f64 / clients as f64)).await;
                let signs_in = || tokio::time::sleep(Duration::from_millis(200));
                while at.enter(IpAddr::V4((0x0a00_0000 + i).into()), Duration::from_secs(30)).during(signs_in()).await.is_none() {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            });
        }
        tokio::time::timeout(Duration::from_secs(120), all.join_all()).await.is_ok()
    }

    /// If the oldest made room, nobody would get in: twice as many come in the time of a sign-in as there are places, and the first try
    /// again before the last have come.
    #[tokio::test(start_paused = true)]
    async fn a_rush_that_goes_on_lets_everybody_in() {
        assert!(all_get_in(3_000, 0).await);
    }

    /// If those that came first had some seconds for sure, a crowd would have them.
    #[tokio::test(start_paused = true)]
    async fn a_crowd_with_many_addresses_keeps_nobody_out() {
        assert!(all_get_in(50, 1_000).await);
    }

    #[tokio::test(start_paused = true)]
    async fn a_place_is_lost_until_its_client_has_signed_in() {
        let (at, enter) = places(1);
        let began = Instant::now();
        let place = |ip| Place::from(enter(ip));
        // Its time is over.
        place("192.0.2.1").lost().await;
        assert_eq!(began.elapsed().as_secs(), 60);
        // Another needs it.
        let first = place("192.0.2.1");
        let next = place("192.0.2.2");
        first.lost().await;
        assert_eq!(began.elapsed().as_secs(), 60);
        // Signed in, also while somebody waits for the other thing: it's given back at once, and nothing is lost any more.
        let waits = tokio::spawn({
            let place = next.clone();
            async move { place.lost().await }
        });
        tokio::task::yield_now().await;
        next.signed_in();
        assert_eq!(at.waiting(), 0);
        assert!(tokio::time::timeout(Duration::from_secs(600), waits).await.is_err());
        next.signed_in();
        // Whoever waits for it, everybody learns that it's lost, also when the client signs in after all.
        let place = place("192.0.2.9");
        tokio::join!(place.lost(), place.lost());
        place.signed_in();
        assert!(place.is_lost() && !next.is_lost() && at.waiting() == 0);
    }

    /// A connection that always has something to do loses its place all the same.
    #[tokio::test]
    async fn a_busy_connection_ends_too() {
        let (_, enter) = places(1);
        let busy = || async {
            loop {
                tokio::task::consume_budget().await;
            }
        };
        let soon = Duration::from_secs(5);
        let ends = |place: Place| async move {
            tokio::select! {
                biased;
                () = busy() => {}
                () = place.lost() => {}
            }
        };
        let at = SignIns::new("test", 1);
        let place = at.enter("192.0.2.1".parse().unwrap(), Duration::from_millis(100)).into();
        tokio::time::timeout(soon, ends(place)).await.expect("its time is over");
        let place = enter("192.0.2.1");
        let _next = enter("192.0.2.2");
        tokio::time::timeout(soon, ends(place.into())).await.expect("another needs it");
        let place = enter("192.0.2.3");
        let _next = enter("192.0.2.4");
        assert!(tokio::time::timeout(soon, place.during(busy())).await.expect("another needs it").is_none());
    }

    /// However long an answer of ours takes, the client has as much time left as before.
    #[tokio::test(start_paused = true)]
    async fn only_the_clients_own_time_counts() {
        let (_, enter) = places(1);
        let began = Instant::now();
        let place = Place::from(enter("192.0.2.1"));
        let ours = async {
            tokio::time::sleep(Duration::from_secs(50)).await;
            for _ in 0..2 {
                let (waits, _still) = (place.waits_for_us(), place.waits_for_us());
                tokio::time::sleep(Duration::from_secs(100)).await;
                drop(waits);
                tokio::time::sleep(Duration::from_secs(200)).await;
            }
        };
        tokio::join!(place.lost(), ours);
        assert_eq!(began.elapsed().as_secs(), 50 + 600 + 10);
        // Nor does it get more time by asking for more.
        let place = Place::from(enter("192.0.2.1"));
        let asks = async {
            loop {
                let _waits = place.waits_for_us();
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        };
        tokio::select! {
            () = place.lost() => {}
            () = asks => {}
        }
        assert_eq!(began.elapsed().as_secs(), 660 + 10 + 60);
        // Somebody who needs the place doesn't wait for that.
        let place = Place::from(enter("192.0.2.1"));
        let _waits = place.waits_for_us();
        let _next = enter("192.0.2.2");
        place.lost().await;
        assert_eq!(began.elapsed().as_secs(), 730);
    }
}
