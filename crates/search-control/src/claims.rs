//! The claim a delete, a restore or a purge has on a cluster, and a branch on itself while it's
//! being made, for as long as it clears and writes storage.
//!
//! Another node may take a claim over once it's [`SearchConfig::claim_ttl`](crate::SearchConfig)
//! old, since the node that made it may have died. One that only hangs must have stopped by then:
//! after a second restore under the same name the storage there is a live cluster's, and after a
//! purge it may be somebody else's. So the claim is renewed while the work runs, in a write that
//! checks it's still ours. When it isn't, or no renewal worked for a third of the time, the work is
//! dropped. A node that stood still as a whole may wake up in the middle of a step, before any
//! timer: every step that deletes or writes an object asks [`Held::still`] right before it does.
//!
//! Whoever lost its claim clears nothing. Who took it over does: a restore before it copies, a
//! purge anyway. The row reserves the name until then, and
//! [`Control::clear_left_names`](crate::Control::clear_left_names) frees the ones nobody came for;
//! [`Control::sweep_hidden`](crate::Control::sweep_hidden) settles a branch that wasn't finished and
//! a delete that broke off before it counted.
//!
//! Work that was dropped, or stopped in the middle because it hung, may still have a write or a
//! delete on its way. So nobody lets go of that claim: it lapses, and the name is cleared and freed
//! only then ([`Held::let_go`]).

use crate::store::Store;
use search_store::Still;
use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

/// The claim was taken over, or may be soon.
#[derive(Debug, thiserror::Error)]
#[error("it hung for too long and was given up")]
pub(crate) struct Lapsed;

/// A moment by both clocks: the one that can't be set back but may stand still while the machine
/// does, and the one on the wall.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Moment {
    awake: Duration,
    wall: Duration,
}

impl Moment {
    /// How long ago `earlier` was, by the clock that says more.
    fn since(self, earlier: Moment) -> Duration {
        self.awake.saturating_sub(earlier.awake).max(self.wall.saturating_sub(earlier.wall))
    }

    /// Unix seconds.
    pub(crate) fn unix(self) -> i64 {
        self.wall.as_secs() as i64
    }
}

/// The clocks claims go by: the machine's, or in tests a pair moved by hand.
#[derive(Clone, Debug, Default)]
pub struct Clock(Option<Arc<watch::Sender<Hands>>>);

#[derive(Debug, Default)]
struct Hands {
    now: Moment,
    /// The timers that run ([`Clock::timer`]) and when each is due, by [`Moment::awake`].
    timers: BTreeMap<u64, Duration>,
    next: u64,
}

impl Clock {
    /// Clocks that only move by [`Self::pass`], from the time it is.
    pub fn by_hand() -> Self {
        Self(Some(Arc::new(watch::Sender::new(Hands { now: Self::default().now(), ..Default::default() }))))
    }

    pub fn now(&self) -> Moment {
        static START: LazyLock<Instant> = LazyLock::new(Instant::now);
        match &self.0 {
            Some(hands) => hands.borrow().now,
            None => Moment { awake: START.elapsed(), wall: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default() },
        }
    }

    /// Moves clocks made by [`Self::by_hand`]. Returns once every timer that came due has done its
    /// round and waits for a later moment, or has ended.
    pub async fn pass(&self, by: Duration) {
        self.jump(by, by);
        if let Some(hands) = &self.0 {
            let _ = hands.subscribe().wait_for(|h| h.timers.values().all(|due| *due > h.now.awake)).await;
        }
    }

    /// Moves each of the two clocks by its own time, and waits for nothing.
    fn jump(&self, awake: Duration, wall: Duration) {
        if let Some(hands) = &self.0 {
            hands.send_modify(|h| h.now = Moment { awake: h.now.awake + awake, wall: h.now.wall + wall });
        }
    }

    fn timer(&self) -> Timer {
        let mut id = 0;
        if let Some(hands) = &self.0 {
            hands.send_modify(|h| {
                (id, h.next) = (h.next, h.next + 1);
                h.timers.insert(id, h.now.awake + Duration::from_nanos(1));
            });
        }
        Timer { clock: self.clone(), id }
    }
}

struct Timer {
    clock: Clock,
    id: u64,
}

impl Timer {
    async fn sleep(&self, time: Duration) {
        let Some(hands) = &self.clock.0 else { return tokio::time::sleep(time).await };
        let mut due = Duration::ZERO;
        hands.send_modify(|h| {
            due = h.now.awake + time;
            h.timers.insert(self.id, due);
        });
        let _ = hands.subscribe().wait_for(|h| h.now.awake >= due).await;
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        if let Some(hands) = &self.clock.0 {
            hands.send_modify(|h| {
                h.timers.remove(&self.id);
            });
        }
    }
}

pub(crate) struct Held<'a> {
    store: &'a Store,
    clock: &'a Clock,
    pub id: &'a str,
    claim: &'a str,
    ttl: Duration,
    /// When a renewal last worked: before its write was sent. `None` once the claim is lost.
    renewed: Arc<parking_lot::Mutex<Option<Moment>>>,
    /// Whether work under it was given up in the middle.
    hung: AtomicBool,
}

impl<'a> Held<'a> {
    /// The claim `claim` on cluster `id`, asked for at `since`: before the write that made it.
    pub fn new(store: &'a Store, clock: &'a Clock, id: &'a str, claim: &'a str, ttl: Duration, since: Moment) -> Self {
        Self { store, clock, id, claim, ttl, renewed: Arc::new(parking_lot::Mutex::new(Some(since))), hung: AtomicBool::new(false) }
    }

    /// Whether the claim can't have been taken over yet, for the steps of the work.
    pub fn still(&self) -> Still {
        let (renewed, clock, most) = (self.renewed.clone(), self.clock.clone(), self.ttl / 3);
        Arc::new(move || match *renewed.lock() {
            Some(at) if clock.now().since(at) < most => Ok(()),
            _ => Err(Lapsed.into()),
        })
    }

    /// Renews the claim; `false` when it's somebody else's now, or the cluster is gone.
    pub async fn renew(&self) -> anyhow::Result<bool> {
        let since = self.clock.now();
        let ours = self.store.renew_claim(self.id, self.claim, since.unix()).await?;
        *self.renewed.lock() = ours.then_some(since);
        Ok(ours)
    }

    /// Runs `work` while the claim is ours, and drops it as soon as it isn't.
    pub async fn run<T>(&self, work: impl Future<Output = anyhow::Result<T>>) -> anyhow::Result<T> {
        let still = self.still();
        let timer = self.clock.timer();
        let lapses = async {
            loop {
                timer.sleep(self.ttl / 15).await;
                if let Err(e) = self.renew().await {
                    tracing::warn!(cluster = self.id, error = %e, "renewing a claim on a search cluster failed; tried again");
                }
                if still().is_err() {
                    return;
                }
            }
        };
        let r = tokio::select! {
            biased;
            () = lapses => Err(Lapsed.into()),
            r = work => r,
        };
        if r.as_ref().is_err_and(|e| e.is::<Lapsed>()) {
            self.hung.store(true, Relaxed);
        }
        r
    }

    /// Deletes the storage under `name`, if the claim is still ours.
    pub async fn clear(&self, data: &search_store::Store, name: &str) -> anyhow::Result<()> {
        if !self.renew().await? {
            return Err(Lapsed.into());
        }
        self.run(data.delete_cluster_while(name, &self.still())).await
    }

    /// Gives the claim up, and frees the name it reserved when that is `cleared`. After work that
    /// hung it's left to lapse: what is still on its way must not meet somebody new under the name.
    pub async fn let_go(&self, cleared: bool) {
        let r = match cleared {
            true => self.store.release_claim(self.id, self.claim).await,
            false if self.hung.load(Relaxed) => return,
            false => self.store.drop_claim(self.id, self.claim).await,
        };
        if let Err(e) = r {
            tracing::warn!(cluster = self.id, error = %e, "releasing a claim on a deleted search cluster failed; it lapses");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::now;
    use crate::store::{Caps, Claim};

    const TTL: Duration = Duration::from_secs(15 * 60);

    fn minutes(n: u64) -> Duration {
        Duration::from_secs(60 * n)
    }

    /// Deleted cluster `srch_h`, claimed as `mine` just now.
    async fn claimed() -> Store {
        let store = Store::memory().unwrap();
        store.insert(&crate::store::tests::cluster("srch_h", "held"), Caps::NONE).await.unwrap();
        assert!(store.hide("srch_h", "delete", None, now(), true).await.unwrap());
        assert!(store.mark_deleted("srch_h", "deleted_srch_h_x", "delete", now(), now() + 3600).await.unwrap());
        store.release_claim("srch_h", "delete").await.unwrap();
        assert!(matches!(store.claim_deleted("srch_h", "mine", Some("held"), now(), 0).await.unwrap(), Claim::Claimed { .. }));
        store
    }

    /// It holds while it's renewed, stops by itself when it can't be, and is never held again once
    /// somebody else has it. By clocks moved by hand: no test machine's own pauses count.
    #[tokio::test]
    async fn a_claim_is_held_only_while_it_is_renewed() {
        let (store, clock) = (claimed().await, Clock::by_hand());
        let held = Held::new(&store, &clock, "srch_h", "mine", TTL, clock.now());
        let still = held.still();
        // Longer than its time, renewed every minute.
        let work = async {
            for _ in 0..20 {
                clock.pass(minutes(1)).await;
                still()?;
            }
            Ok(())
        };
        held.run(work).await.unwrap();
        let stale = clock.now().unix() - 60;
        assert_eq!(store.claim_deleted("srch_h", "theirs", None, now(), stale).await.unwrap(), Claim::Busy, "the row says so too");
        // A third of its time without a renewal: the next step stops, whatever the timer did.
        clock.jump(minutes(4), minutes(4));
        still().unwrap();
        clock.jump(minutes(1), minutes(1));
        assert!(still().unwrap_err().is::<Lapsed>());
        // Nobody took it, so it's ours again.
        assert!(held.renew().await.unwrap());
        still().unwrap();
        // Either clock is enough: one stands still with the machine, the other can be set.
        clock.jump(Duration::ZERO, minutes(5));
        assert!(still().is_err());
        assert!(held.renew().await.unwrap());
        clock.jump(minutes(5), Duration::ZERO);
        assert!(still().is_err());

        assert!(held.renew().await.unwrap());
        assert!(matches!(store.claim_deleted("srch_h", "theirs", None, now(), i64::MAX).await.unwrap(), Claim::Claimed { .. }));
        // It notices at the next renewal, while the work goes on for ever.
        let work = async {
            clock.pass(minutes(1)).await;
            std::future::pending::<anyhow::Result<()>>().await
        };
        assert!(held.run(work).await.unwrap_err().is::<Lapsed>());
        assert!(still().is_err() && !held.renew().await.unwrap());
        store.release_claim("srch_h", "mine").await.unwrap();
        assert_eq!(store.claim_deleted("srch_h", "third", None, now(), 0).await.unwrap(), Claim::Busy, "theirs is untouched");
    }

    /// A claim whose work hung isn't let go: a write of it may still arrive, so nobody clears or
    /// frees the name before it lapsed. Any other failure lets the next one try at once.
    #[tokio::test]
    async fn a_name_waits_for_what_a_hung_worker_still_sends() {
        for hung in [false, true] {
            let (store, clock) = (claimed().await, Clock::by_hand());
            let held = Held::new(&store, &clock, "srch_h", "mine", TTL, clock.now());
            let left = async || store.left_names(clock.now().unix() - TTL.as_secs() as i64).await.unwrap();
            let work = async {
                if hung {
                    clock.jump(minutes(5), minutes(5));
                }
                held.still()()?;
                Err::<(), _>(anyhow::anyhow!("storage is down"))
            };
            assert_eq!(held.run(work).await.unwrap_err().is::<Lapsed>(), hung);
            // A purge goes on to the next name, which renews it.
            assert!(held.renew().await.unwrap());
            held.let_go(false).await;
            assert_eq!(left().await.len(), usize::from(!hung));
            clock.jump(minutes(14), minutes(14));
            assert_eq!(left().await.len(), usize::from(!hung));
            clock.jump(minutes(2), minutes(2));
            assert_eq!(left().await, ["srch_h"]);
        }
    }

    /// The machine's own clocks run the renewals. The one test that waits for real: it takes 4
    /// seconds, and a machine may stand still for 16 more.
    #[tokio::test]
    async fn a_claim_is_renewed_by_the_machines_clock() {
        let (store, clock) = (claimed().await, Clock::default());
        let since = clock.now();
        let held = Held::new(&store, &clock, "srch_h", "mine", Duration::from_secs(60), since);
        let work = async {
            while *held.renewed.lock() == Some(since) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Ok(())
        };
        held.run(work).await.unwrap();
        let took = clock.now().since(since);
        assert!(took >= Duration::from_secs(4), "{took:?}");
        held.still()().unwrap();
    }
}
