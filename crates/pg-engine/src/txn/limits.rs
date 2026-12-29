//! What a transaction's waits are bounded by: its session's lock_timeout, deadlock_timeout and transaction_timeout, as
//! they are now. PostgreSQL reads its variables at each wait, so a change inside a statement (a function's SET, set_config,
//! an exception block's undo) counts from the next lock on. The transaction and its session's `Settings` share one
//! `Limits`, which every assignment writes.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub struct Limits {
    /// lock_timeout, deadlock_timeout and transaction_timeout (ms; 0: none).
    lock: AtomicU64,
    deadlock: AtomicU64,
    transaction: AtomicU64,
    /// When transaction_timeout's clock, if it runs, is over (ns from `epoch`; 0: it doesn't run).
    over: AtomicU64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits::new(0, 1000, 0)
    }
}

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

fn now() -> u64 {
    epoch().elapsed().as_nanos() as u64
}

impl Limits {
    /// Of the settings' values (ms), the clock not running.
    pub fn new(lock: i64, deadlock: i64, transaction: i64) -> Limits {
        let l = Limits { lock: AtomicU64::new(0), deadlock: AtomicU64::new(0), transaction: AtomicU64::new(0), over: AtomicU64::new(0) };
        l.set_lock_timeout(lock);
        l.set_deadlock_timeout(deadlock);
        l.set_transaction_timeout(transaction, false);
        l
    }

    pub fn set_lock_timeout(&self, ms: i64) {
        self.lock.store(ms.max(0) as u64, Relaxed);
    }

    pub fn set_deadlock_timeout(&self, ms: i64) {
        self.deadlock.store(ms.max(1) as u64, Relaxed);
    }

    /// `running`: the transaction is in progress, neither ending nor undoing a subtransaction (assign_transaction_timeout's
    /// IsTransactionState): the clock starts unless it runs already, whatever its length then was, and 0 stops it.
    pub fn set_transaction_timeout(&self, ms: i64, running: bool) {
        self.transaction.store(ms.max(0) as u64, Relaxed);
        if !running {
        } else if ms <= 0 {
            self.stop();
        } else if self.over.load(Relaxed) <= now() {
            self.start();
        }
    }

    /// StartTransaction: transaction_timeout runs from here.
    pub fn start(&self) {
        let ms = self.transaction.load(Relaxed);
        self.over.store(if ms == 0 { 0 } else { now().saturating_add(ms.saturating_mul(1_000_000)).max(1) }, Relaxed);
    }

    /// The transaction ended, or an error reached its session (PostgresMain's disable_all_timeouts): the clock stops.
    pub fn stop(&self) {
        self.over.store(0, Relaxed);
    }

    pub fn lock_timeout(&self) -> Option<Duration> {
        Some(self.lock.load(Relaxed)).filter(|ms| *ms > 0).map(Duration::from_millis)
    }

    /// How long a lock wait lasts before it looks for a deadlock.
    pub fn deadlock_timeout(&self) -> Duration {
        Duration::from_millis(self.deadlock.load(Relaxed))
    }

    /// When the transaction times out. (One whose clock runs while the setting is 0, as a savepoint's undo leaves it, doesn't.)
    #[inline]
    pub fn deadline(&self) -> Option<Instant> {
        if self.transaction.load(Relaxed) == 0 {
            return None;
        }
        Some(self.over.load(Relaxed)).filter(|o| *o > 0).map(|o| epoch() + Duration::from_nanos(o))
    }
}
