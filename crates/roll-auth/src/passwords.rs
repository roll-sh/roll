//! Passwords are checked a few at a time.
//!
//! A hash of a password takes 19 MiB and some hundredths of a second on purpose (`roll_crypto::password`), so whoever may have one
//! checked waits for a turn: [`CHECKS`] run at once in the whole process, storage's console's and protected apps' together. One of
//! the turns is never a stranger's: people who are signed in already don't wait behind those who aren't. And one address has a few
//! places in the line and no more, so nobody fills it for the others. (Storage's sign-ins all run
//! on the node that has its metadata, so one line is the whole fleet's there. roll accounts' email codes aren't in it: they are
//! limited before they are hashed.)

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::{Semaphore, SemaphorePermit};

/// How many run at once.
pub const CHECKS: usize = 3;
/// How many strangers, and how many others, may wait for a turn.
pub const WAITING: usize = 32;
/// How long.
pub const WAIT: Duration = Duration::from_secs(5);

/// How many strangers of one address may be in the line, those whose turn it is among them.
pub const OF_ONE: usize = 4;

/// Whose password it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Who {
    /// Somebody who signs in, and from where, if that is to be counted.
    Stranger(Option<IpAddr>),
    /// Somebody who is known: signed in, or by the password that was just right.
    Known,
}

/// Too many wait, or it took too long: nothing was hashed. To be answered with a 429 and [`RETRY_AFTER_S`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Busy;

pub const RETRY_AFTER_S: u32 = 5;

/// Turns of one kind of check.
pub struct Line {
    turns: Semaphore,
    /// Strangers need one of these too.
    strangers: Semaphore,
    waiting: [AtomicUsize; 2],
    /// How many of a kind may wait, and how long.
    most: usize,
    wait: Duration,
    /// Strangers in the line, by where they come from, and how many of one place may be.
    from: Mutex<BTreeMap<IpAddr, usize>>,
    of_one: usize,
}

static LINE: Line = Line::new(CHECKS, CHECKS - 1, WAITING, WAIT, OF_ONE);

/// Where somebody comes from, to be counted: an address, or an IPv6 one's /64, which is one customer's. `None` for an address inside
/// a network: there may be a proxy, and everybody behind it.
fn place(ip: IpAddr) -> Option<IpAddr> {
    match ip.to_canonical() {
        IpAddr::V4(a) => (!a.is_loopback() && !a.is_private() && !a.is_link_local() && !a.is_unspecified()).then_some(IpAddr::V4(a)),
        IpAddr::V6(a) => (!a.is_loopback() && !a.is_unique_local() && !a.is_unicast_link_local() && !a.is_unspecified()).then(|| IpAddr::V6((u128::from(a) >> 64 << 64).into())),
    }
}

/// One of a place's strangers in the line, until its work is done.
struct Of {
    line: &'static Line,
    from: IpAddr,
}

impl Drop for Of {
    fn drop(&mut self) {
        let mut from = self.line.from.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = from.get_mut(&self.from) {
            *n -= 1;
            if *n == 0 {
                from.remove(&self.from);
            }
        }
    }
}

/// One place among those that wait.
struct Place<'a>(&'a AtomicUsize);

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Line {
    /// `checks` run at once, of which strangers have `strangers`; `most` of either kind wait, for `wait`; of one address, `of_one`
    /// strangers are in the line at once.
    pub const fn new(checks: usize, strangers: usize, most: usize, wait: Duration, of_one: usize) -> Self {
        Self { turns: Semaphore::const_new(checks), strangers: Semaphore::const_new(strangers), waiting: [const { AtomicUsize::new(0) }; 2], most, wait, from: Mutex::new(BTreeMap::new()), of_one }
    }

    /// Count a stranger from `ip` in, before anything else: `Busy` if there are as many of that place as may be.
    fn of(&'static self, ip: IpAddr) -> Result<Option<Of>, Busy> {
        let Some(place) = place(ip) else { return Ok(None) };
        let mut from = self.from.lock().unwrap_or_else(|e| e.into_inner());
        let n = from.get(&place).copied().unwrap_or(0);
        if n >= self.of_one {
            return Err(Busy);
        }
        from.insert(place, n + 1);
        Ok(Some(Of { line: self, from: place }))
    }

    async fn turn(&self, who: Who) -> Result<(Option<SemaphorePermit<'_>>, SemaphorePermit<'_>), Busy> {
        let stranger = matches!(who, Who::Stranger(_));
        let at_once = || {
            let s = if stranger { Some(self.strangers.try_acquire().ok()?) } else { None };
            Some((s, self.turns.try_acquire().ok()?))
        };
        if let Some(turn) = at_once() {
            return Ok(turn);
        }
        let waiting = &self.waiting[usize::from(stranger)];
        let place = Place(waiting);
        if waiting.fetch_add(1, Ordering::SeqCst) >= self.most {
            return Err(Busy);
        }
        let turn = tokio::time::timeout(self.wait, async {
            let s = if stranger { Some(self.strangers.acquire().await.map_err(|_| Busy)?) } else { None };
            Ok((s, self.turns.acquire().await.map_err(|_| Busy)?))
        });
        let turn = turn.await.unwrap_or(Err(Busy));
        drop(place);
        turn
    }

    /// Run `f`, which hashes, on the blocking pool once it's its turn.
    pub async fn run<T: Send + 'static>(&'static self, who: Who, f: impl FnOnce() -> T + Send + 'static) -> Result<T, Busy> {
        let of = match who {
            Who::Stranger(Some(ip)) => self.of(ip)?,
            _ => None,
        };
        let turn = self.turn(who).await?;
        // The turn goes along: a caller who goes away doesn't end the work, nor the turn before it.
        tokio::task::spawn_blocking(move || {
            let out = f();
            drop((turn, of));
            out
        })
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "checking a password failed");
            Busy
        })
    }
}

/// Run `f`, which hashes one password, on the blocking pool once it's its turn.
pub async fn run<T: Send + 'static>(who: Who, f: impl FnOnce() -> T + Send + 'static) -> Result<T, Busy> {
    LINE.run(who, f).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Condvar};

    fn line() -> &'static Line {
        Box::leak(Box::new(Line::new(CHECKS, CHECKS - 1, WAITING, WAIT, OF_ONE)))
    }

    /// Work that says how much of it runs at once, and goes on until it's let go.
    #[derive(Default)]
    struct Work {
        now: AtomicUsize,
        most: AtomicUsize,
        done: AtomicUsize,
        go: (Mutex<bool>, Condvar),
    }

    impl Work {
        fn one(self: &Arc<Self>) -> impl FnOnce() + Send + 'static {
            let w = self.clone();
            move || {
                w.most.fetch_max(w.now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                let mut go = w.go.0.lock().unwrap();
                while !*go {
                    go = w.go.1.wait(go).unwrap();
                }
                drop(go);
                w.now.fetch_sub(1, Ordering::SeqCst);
                w.done.fetch_add(1, Ordering::SeqCst);
            }
        }

        fn let_go(&self) {
            *self.go.0.lock().unwrap() = true;
            self.go.1.notify_all();
        }

        async fn runs(&self, n: usize) {
            while self.now.load(Ordering::SeqCst) != n {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_few_run_at_a_time() {
        let (line, work) = (line(), Arc::new(Work::default()));
        let strangers: Vec<_> = (0..300).map(|_| tokio::spawn(line.run(Who::Stranger(None), work.one()))).collect();
        work.runs(CHECKS - 1).await;
        // Those past the ones that wait are refused at once, however long the others take.
        while strangers.iter().filter(|s| s.is_finished()).count() < 300 - (CHECKS - 1) - WAITING {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // Somebody who is known has a turn all the same.
        let known = tokio::spawn(line.run(Who::Known, work.one()));
        work.runs(CHECKS).await;
        work.let_go();
        known.await.unwrap().unwrap();
        let mut ran = 0;
        for s in strangers {
            ran += usize::from(s.await.unwrap().is_ok());
        }
        assert_eq!((ran, work.most.load(Ordering::SeqCst)), (CHECKS - 1 + WAITING, CHECKS));
        assert!(line.waiting.iter().all(|w| w.load(Ordering::SeqCst) == 0));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn nobody_waits_for_long_and_who_goes_away_keeps_the_turn_until_its_work_is_done() {
        let (line, work) = (line(), Arc::new(Work::default()));
        let gone: Vec<_> = (0..CHECKS).map(|_| tokio::spawn(line.run(Who::Known, work.one()))).collect();
        work.runs(CHECKS).await;
        gone.iter().for_each(|g| g.abort());
        let began = std::time::Instant::now();
        assert_eq!(line.run(Who::Known, || ()).await, Err(Busy), "their work still runs");
        assert!((WAIT..WAIT * 3).contains(&began.elapsed()), "{:?}", began.elapsed());
        work.let_go();
        assert_eq!(line.run(Who::Known, || 7).await, Ok(7));
        // (The first of them to end gave its turn; the others may take a moment more.)
        while work.done.load(Ordering::SeqCst) < CHECKS {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn one_address_has_a_few_places_and_no_more() {
        let (line, work) = (line(), Arc::new(Work::default()));
        let from = |ip: &str| Who::Stranger(Some(ip.parse().unwrap()));
        // A /64 is one, and so is an IPv4 address however it's written.
        let theirs: Vec<_> = (0..100).map(|n| tokio::spawn(line.run(from(&format!("2001:db8:1:2:{n:x}::7")), work.one()))).collect();
        while theirs.iter().filter(|s| s.is_finished()).count() < 100 - OF_ONE {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let others = ["203.0.113.5", "2001:db8:1:3::7", "198.51.100.9"].map(|ip| tokio::spawn(line.run(from(ip), work.one())));
        // Behind a proxy of one's own they all have the same: that isn't counted.
        let inside: Vec<_> = (0..10).map(|_| tokio::spawn(line.run(from("10.0.0.7"), work.one()))).collect();
        // All but the first two wait now.
        while line.waiting[1].load(Ordering::SeqCst) < OF_ONE + others.len() + inside.len() - (CHECKS - 1) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(line.from.lock().unwrap().len(), 4);
        work.let_go();
        let mut ran = 0;
        for s in theirs {
            ran += usize::from(s.await.unwrap().is_ok());
        }
        assert_eq!(ran, OF_ONE);
        for s in others.into_iter().chain(inside) {
            s.await.unwrap().unwrap();
        }
        assert!(line.from.lock().unwrap().is_empty());
        for _ in 0..2 * OF_ONE {
            assert_eq!(line.run(from("::ffff:203.0.113.5"), || 7).await, Ok(7), "one after another as often as it likes");
        }
    }
}
