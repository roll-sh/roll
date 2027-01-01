//! What planning a fetch may take: memory, which counts against git's own as it grows, lookups, and time.

use crate::backend::{GitError, GitResult};
use crate::budget::{BudgetError, Lease};
use crate::places::Place;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// How much one plan may take.
#[derive(Clone, Copy, Debug)]
pub struct Most {
    /// Rows it looks at: commits, folders, and files whose size it asks for.
    pub rows: u64,
    /// Its own time: what it waits for memory or for its turn at the database isn't counted.
    pub time: Duration,
    /// Once it has been under way for this long it counts as one that takes long, whatever it has to read ([`Cost::is_long`]): it may
    /// have to give way to what isn't known to, once that has waited for a place for `patience` ([`Place::gives_way`]).
    pub long: Duration,
    /// And after so much of its own time to others too.
    pub contended: Duration,
    pub patience: Duration,
}

impl Default for Most {
    /// Enough for whole clones of a million commits beside each other.
    fn default() -> Most {
        Most { rows: 20_000_000, time: Duration::from_secs(1800), long: Duration::from_secs(20), contended: Duration::from_secs(180), patience: Duration::from_secs(10) }
    }
}

/// Memory is counted in steps of this size.
const STEP: u64 = 1 << 20;

/// One plan's. Whatever it holds is given back when it's dropped.
pub struct Cost {
    most: Most,
    lease: Option<Lease>,
    place: Option<Place>,
    long: AtomicBool,
    /// It takes long wherever it's made ([`Cost::is_long`]).
    large: Arc<AtomicBool>,
    /// The client has nothing yet.
    whole: bool,
    began: Instant,
    waited: Arc<AtomicU64>,
    rows: AtomicU64,
    /// Of the commits that were read, and of the rest.
    holds: [AtomicU64; 2],
    charged: AtomicU64,
    /// The most it held so far.
    peak: AtomicU64,
}

/// What a plan took: rows looked at, the most bytes held, and its own time.
#[derive(Clone, Copy, Debug)]
pub struct Took {
    pub rows: u64,
    pub bytes: u64,
    pub time: Duration,
}

/// What a plan holds, by kind.
#[derive(Clone, Copy)]
pub enum Holds {
    Commits(u64),
    Rest(u64),
}

/// What to ask for instead of a fetch that takes long. `whole`: the client has nothing yet.
fn less(whole: bool) -> &'static str {
    if whole { "ask for less (git clone --filter=blob:none, or --depth=<n>)" } else { "ask for less (git fetch --depth=<n>)" }
}

/// A fetch that takes long has to come again: others need its place, or it found none.
pub(crate) fn come_again(whole: bool) -> GitError {
    GitError::Unavailable(format!("the git server is busy, and planning this fetch takes long: try again later, or {}", less(whole)))
}

impl Cost {
    /// `whole`: the client has nothing yet.
    pub(crate) fn new(most: Most, lease: Lease, place: Place, whole: bool) -> Cost {
        Cost { most, lease: Some(lease), place: Some(place), whole, ..Cost::unlimited() }
    }

    /// For a plan that isn't made for a client.
    pub fn unlimited() -> Cost {
        let most = Most { rows: u64::MAX, time: Duration::MAX, long: Duration::MAX, contended: Duration::MAX, patience: Duration::MAX };
        Cost { most, lease: None, place: None, long: AtomicBool::new(false), large: Arc::default(), whole: true, began: Instant::now(), waited: Arc::default(), rows: AtomicU64::new(0), holds: Default::default(), charged: AtomicU64::new(0), peak: AtomicU64::new(0) }
    }

    pub fn took(&self) -> Took {
        let time = self.began.elapsed().saturating_sub(Duration::from_nanos(self.waited.load(Relaxed)));
        Took { rows: self.rows.load(Relaxed), bytes: self.peak.load(Relaxed), time }
    }

    /// Nanoseconds that aren't the plan's own: whoever lets it wait adds them here.
    pub fn waited(&self) -> &Arc<AtomicU64> {
        &self.waited
    }

    /// It takes long, for what it has to read: that's known when the same is asked for again.
    pub fn is_long(&self) {
        self.large.store(true, Relaxed);
        self.takes_long();
    }

    /// Whether it is, also once this is gone.
    pub(crate) fn large(&self) -> Arc<AtomicBool> {
        self.large.clone()
    }

    /// Its place and its memory may have to be given back for others.
    fn takes_long(&self) {
        if self.long.swap(true, Relaxed) {
            return;
        }
        self.place.iter().for_each(Place::is_long);
        self.lease.iter().for_each(|l| l.is_long(true));
    }

    /// After a lookup of `rows`: it may take no more, or whoever waited for it has gone, and then it ends here.
    pub async fn step(&self, rows: u64, holds: Holds) -> GitResult<()> {
        let looked = self.rows.fetch_add(rows, Relaxed) + rows;
        if looked > self.most.rows {
            return Err(GitError::Invalid(format!("planning this fetch looks at more than {} commits, folders and files: {}", self.most.rows, less(self.whole))));
        }
        self.hold(holds).await?;
        let own = self.took().time;
        if own > self.most.time {
            return Err(GitError::Invalid(format!("planning this fetch takes too long: {}", less(self.whole))));
        }
        // (However much of that it waited for the database: its place is taken for as long.)
        if self.began.elapsed() > self.most.long {
            self.takes_long();
        }
        if own > self.most.contended {
            self.place.iter().for_each(Place::was_long_enough);
        }
        let gives_way = || self.place.as_ref().is_some_and(|p| p.gives_way(self.most.patience)) || self.lease.as_ref().is_some_and(Lease::is_cancelled);
        if self.long.load(Relaxed) && gives_way() {
            return Err(come_again(self.whole));
        }
        tokio::task::yield_now().await;
        Ok(())
    }

    /// It holds so much of this kind now.
    pub async fn hold(&self, holds: Holds) -> GitResult<()> {
        let (kind, bytes) = match holds {
            Holds::Commits(n) => (0, n),
            Holds::Rest(n) => (1, n),
        };
        self.holds[kind].store(bytes, Relaxed);
        let all = self.holds.iter().map(|h| h.load(Relaxed)).sum::<u64>().div_ceil(STEP) * STEP;
        self.peak.fetch_max(all, Relaxed);
        let Some(lease) = &self.lease else { return Ok(()) };
        let charged = self.charged.swap(all, Relaxed);
        if all > charged {
            let began = Instant::now();
            let room = lease.charge(all - charged).await;
            self.waited.fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
            room.map_err(|e| match e {
                BudgetError::TooLarge(n) => GitError::Invalid(format!("planning this fetch needs more than {n} bytes of the server's memory: {}", less(self.whole))),
                BudgetError::Busy => GitError::Unavailable(e.to_string()),
            })?;
        } else {
            lease.release(charged - all);
        }
        Ok(())
    }

    /// The plan is made: its place is somebody else's, and what it was made with is gone but for `bytes`.
    pub(crate) async fn done(mut self, bytes: u64) -> GitResult<Cost> {
        self.hold(Holds::Commits(0)).await?;
        self.hold(Holds::Rest(bytes)).await?;
        self.lease.iter().for_each(|l| l.is_long(false));
        self.place = None;
        Ok(self)
    }
}

/// About what a set of so many places takes.
pub fn set_bytes<T>(places: usize) -> u64 {
    (places as u64 * 8 / 7) * (size_of::<T>() as u64 + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::MemoryBudget;
    use crate::places::{Places, Who};

    /// A plan's memory is counted as it grows and shrinks; it ends past its rows, its memory and its time, and what it waited isn't its own.
    #[tokio::test]
    async fn a_plan_takes_so_much_and_no_more() {
        let budget = MemoryBudget::new(8 << 20, 6 << 20, Duration::from_millis(10));
        let places = Places::new(1, 0);
        let soon = || tokio::time::Instant::now() + Duration::from_secs(5);
        let place = async |who: &Who| places.enter(who, 1, soon()).await.unwrap();
        let most = Most { rows: 100, time: Duration::from_secs(60), long: Duration::ZERO, contended: Duration::ZERO, patience: Duration::ZERO };
        let says = |r: GitResult<()>| r.err().map(|e| e.to_string()).unwrap_or_default();
        let (token, stranger) = (Who::Token("a".into()), Who::Address("b".into()));

        let cost = Cost::new(most, budget.lease(), place(&token).await, true);
        cost.step(60, Holds::Commits(3 << 20)).await.unwrap();
        cost.step(40, Holds::Rest(1)).await.unwrap();
        assert_eq!(budget.used(), 4 << 20);
        assert!(says(cost.step(0, Holds::Rest(5 << 20)).await).contains("memory"));
        assert!(says(cost.step(1, Holds::Rest(0)).await).contains("more than 100"));
        drop(cost);
        assert_eq!((budget.used(), places.count()), (0, (0, 0)));

        let cost = Cost::new(Most { time: Duration::from_millis(30), ..most }, budget.lease(), place(&token).await, true);
        tokio::time::sleep(Duration::from_millis(50)).await;
        cost.waited().store(40_000_000, Relaxed);
        cost.step(1, Holds::Rest(0)).await.unwrap();
        cost.waited().store(0, Relaxed);
        assert!(says(cost.step(1, Holds::Rest(0)).await).contains("too long"));
        drop(cost);

        // Somebody waits for its place: one with a token keeps it, and one without doesn't.
        for (who, gives_way) in [(token, false), (stranger, true)] {
            let cost = Cost::new(most, budget.lease(), place(&who).await, true);
            cost.step(1, Holds::Rest(0)).await.unwrap();
            let next = tokio::spawn({
                let (places, until) = (places.clone(), soon());
                async move { places.enter(&Who::Token("c".into()), 1, until).await.is_some() }
            });
            while places.count().1 == 0 {
                tokio::task::yield_now().await;
            }
            assert_eq!(says(cost.step(1, Holds::Rest(0)).await).contains("busy"), gives_way);
            assert!(!cost.large().load(Relaxed), "for its time alone");
            drop(cost.done(1).await.unwrap());
            assert!(next.await.unwrap());
        }
    }
}
