//! Give concurrent writers a chance to share a partial WAL page before the
//! group leader writes it. Only the leader yields, with the commit mutex free.
//! It still chooses the file and sync coverage together, after taking it again.

use super::{CommitState, Store};
use parking_lot::MutexGuard;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// A top-level XID in this database that hasn't appended yet. Commits from
/// outside the transaction layer register on entry to group commit instead.
pub(crate) struct Writer {
    _live: Arc<()>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) enum CommitDelay {
    /// No timed sleep. Yield to runnable writers on a busy store.
    #[default]
    Auto,
    /// An explicit commit_delay, including zero to disable grouping waits.
    Set { micros: u32, siblings: u32 },
}

impl CommitDelay {
    pub(super) const OFF: Self = Self::Set { micros: 0, siblings: 0 };
}

const GROUP: usize = 8;

impl Store {
    pub(crate) fn writer(&self) -> Option<Writer> {
        self.opts.sync.then(|| Writer {
            _live: self.writers.clone(),
        })
    }

    fn writer_count(&self) -> usize {
        // One reference held by this store, one per live Writer. Just a
        // scheduling hint: no correctness decision depends on this count.
        Arc::strong_count(&self.writers) - 1
    }

    fn gather(&self, delay: CommitDelay, last_sync: Duration, group: usize, bytes: usize) -> Option<Duration> {
        if group == 0 {
            return None;
        }
        let writers = self.writer_count();
        match delay {
            // Like XLogFlush, count other active transactions, including
            // siblings waiting for this leader. Only an explicit delay sleeps.
            CommitDelay::Set { micros, siblings } => {
                (micros > 0 && writers + group > siblings as usize).then_some(Duration::from_micros(micros as u64))
            }
            // Require a second group's worth of actual writers. Neither readers
            // nor writers already served by the last sync count towards it.
            CommitDelay::Auto => {
                (writers >= GROUP && (2..GROUP).contains(&group) && bytes < 4096 && !last_sync.is_zero())
                    .then_some(last_sync.min(Duration::from_micros(120)))
            }
        }
    }

    pub(super) fn gather_for_sync(&self, c: &mut MutexGuard<'_, CommitState>, delay: CommitDelay, last_sync: Duration) {
        let (group, bytes) = c.wal.pending_group();
        let Some(limit) = self.gather(delay, last_sync, group, bytes) else {
            return;
        };
        let until = Instant::now() + limit;
        let start = self.assigned.load(Ordering::Relaxed);
        MutexGuard::unlocked(c, || {
            if delay != CommitDelay::Auto {
                std::thread::sleep(limit);
                return;
            }
            // Timed sleeps of a few microseconds routinely overrun a fast
            // fdatasync. Offer a bounded number of scheduling opportunities
            // instead. No more once we have a group or the last writer left.
            let target = start.saturating_add((GROUP - group) as u64);
            for _ in 0..GROUP {
                if self.writer_count() == 0
                    || self.assigned.load(Ordering::Relaxed) >= target
                    || self.closed.load(Ordering::Acquire)
                    || Instant::now() >= until
                {
                    break;
                }
                std::thread::yield_now();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::StoreOptions;
    use crate::txn::{Database, Isolation};

    #[test]
    fn only_outstanding_writers_can_extend_a_group() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(
            dir.path(),
            StoreOptions {
                background: false,
                ..Default::default()
            },
        )
        .unwrap();
        let db = Database::open("test", 1, s.clone(), "postgres").unwrap();
        let _readers: Vec<_> = (0..32).map(|_| s.pin_visible_in(&s.pin_slot())).collect();
        let sync = Duration::from_micros(17);
        let auto = || s.gather(CommitDelay::Auto, sync, 2, 128);
        assert_eq!(auto(), None);
        let begin = || db.begin(Isolation::ReadCommitted, false, Default::default());
        let mut txns: Vec<_> = (0..GROUP).map(|_| begin()).collect();
        for t in &mut txns {
            t.xid();
            t.xid();
        }
        assert_eq!(auto(), Some(sync));
        assert_eq!(
            s.gather(CommitDelay::Auto, Duration::from_secs(1), 2, 128),
            Some(Duration::from_micros(120))
        );
        assert_eq!(s.gather(CommitDelay::Auto, Duration::ZERO, 2, 128), None);
        assert_eq!(s.gather(CommitDelay::Auto, sync, 1, 128), None);
        assert_eq!(s.gather(CommitDelay::Auto, sync, GROUP, 128), None);
        assert_eq!(s.gather(CommitDelay::Auto, sync, 2, 4096), None);
        assert_eq!(s.gather(CommitDelay::OFF, sync, 2, 128), None);
        txns.pop().unwrap().rollback();
        assert_eq!(auto(), None);
        let explicit = CommitDelay::Set {
            micros: 2000,
            siblings: 7,
        };
        assert_eq!(s.gather(explicit, sync, 1, 64), Some(Duration::from_micros(2000)));
        txns.pop().unwrap().commit().unwrap();
        assert_eq!(s.gather(explicit, sync, 1, 64), None);
        drop(txns);
        assert_eq!(s.writer_count(), 0);
    }

    #[test]
    fn pending_async_commit_is_not_a_synchronous_sibling() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(
            dir.path(),
            StoreOptions {
                background: false,
                ..Default::default()
            },
        )
        .unwrap();
        let first = s
            .commit_async(vec![(b"async".to_vec(), None)], |_, _| Ok(()), 60_000)
            .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let leader = s.sync_lock.lock();
            let join = scope.spawn(|| {
                s.commit_grouped(
                    vec![(b"sync".to_vec(), None)],
                    |_, _| Ok(()),
                    |ts| tx.send(ts).unwrap(),
                    |_| {},
                )
            });
            let ts = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let c = s.commit.lock();
            assert_eq!(c.wal.pending_group().0, 1);
            assert_eq!(s.writer_count(), 0);
            assert_eq!(s.visible_ts(), first);
            assert!(s.durable_ts() < first);
            drop(c);
            drop(leader);
            s.wake_durable();
            assert_eq!(join.join().unwrap().unwrap(), ts);
            assert_eq!(s.durable_ts(), ts);
        });
    }

    #[test]
    fn explicit_commit_delay_with_zero_siblings() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(
            dir.path(),
            StoreOptions {
                background: false,
                ..Default::default()
            },
        )
        .unwrap();
        let start = s.visible_ts();
        let delay = CommitDelay::Set {
            micros: 10_000,
            siblings: 0,
        };
        let then = Instant::now();
        let ts = s
            .commit_in_group(
                s.writer(),
                delay,
                vec![(b"key".to_vec(), None)],
                |_, _| Ok(()),
                |_| {},
                |_| {},
            )
            .unwrap();
        assert!(then.elapsed() >= Duration::from_micros(10_000));
        assert_eq!(ts, start + 1);
        assert_eq!(s.durable_ts(), ts);
        assert_eq!(s.writer_count(), 0);
    }
}
