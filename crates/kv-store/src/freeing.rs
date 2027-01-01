//! Room for a database that may not grow ([`crate::Db::may_grow`]) and whose clients deleted rows.
//!
//! A deletion is a row of its own, newer than what it deletes: only the merge that brings both together makes the database
//! smaller, and that comes with what is written, which is nothing any more. So while the database is full its memory is written out
//! and the tables with deletions in them are merged ahead of time, down to where the rows are that they delete.
//!
//! Of large values, which lie in objects of their own, what is still used moves to others, so that those go that are mostly unused.
//!
//! **It is done where it's worth it**: where it frees at least one part in [`WORTH`] of what it writes anew. Less than that adds up until
//! it is, over any number of statements; also when the database is opened on another node: once somebody is refused there, its upper
//! tables are read, to see what is deleted in them. (A node knows that of each table it wrote or read: [`crate::cache::Cache`].) Deletions that an open snapshot doesn't see yet don't count before it ends.
//!
//! **Nobody can keep a node at it.** One is done at a time, beside the merges that are due by themselves, and accounts take turns:
//! after each merge the next one in line goes on. An account has at most [`crate::StoreOptions::freeing_bytes`] written anew like that,
//! for all of its databases on the node together, and as much more in an hour as time goes by. (What is replaced by that stays as
//! history, which counts too.)

use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, SemaphorePermit};

/// Of so many bytes that are written anew at least one goes.
pub const WORTH: u64 = 50;
const HOUR: f64 = 3600.0;

pub struct Freeing {
    /// An account's.
    most: u64,
    /// By all of them, since the process began.
    all: AtomicU64,
    accounts: Mutex<HashMap<Arc<str>, Account>>,
    node: Semaphore,
}

struct Account {
    /// One of its databases stands in the node's line.
    one: Arc<Semaphore>,
    written: u64,
    /// When that was said.
    at: Instant,
    /// Somebody was told that it has no more.
    told: bool,
}

/// It is this database's turn until this is dropped.
pub struct Turn<'a> {
    node: Option<SemaphorePermit<'a>>,
    _account: OwnedSemaphorePermit,
}

impl Turn<'_> {
    /// It takes long: the node's turn is the next account's. This one has no other for as long.
    pub fn step_aside(&mut self) {
        self.node = None;
    }
}

impl Account {
    /// What counts of it now.
    fn written(&self, most: u64) -> u64 {
        self.written.saturating_sub((self.at.elapsed().as_secs_f64() * most as f64 / HOUR) as u64)
    }
}

impl Freeing {
    pub fn new(most: u64) -> Self {
        Self { most, all: AtomicU64::new(0), accounts: Mutex::default(), node: Semaphore::new(1) }
    }

    pub fn all(&self) -> u64 {
        self.all.load(Relaxed)
    }

    fn of<T>(&self, account: &Arc<str>, f: impl FnOnce(&mut Account) -> T) -> T {
        let mut all = self.accounts.lock();
        // (Nobody is remembered who has all of it again.)
        all.retain(|a, x| a == account || x.written(self.most) > 0 || x.one.available_permits() == 0);
        f(all.entry(account.clone()).or_insert_with(|| Account { one: Arc::new(Semaphore::new(1)), written: 0, at: Instant::now(), told: false }))
    }

    /// In the order they came, and of each account one.
    pub async fn turn(&self, account: &Arc<str>) -> Turn<'_> {
        let one = self.of(account, |a| a.one.clone());
        let _account = one.acquire_owned().await.expect("never closed");
        Turn { node: Some(self.node.acquire().await.expect("never closed")), _account }
    }

    /// Whether the account may have `bytes` written anew.
    pub fn may(&self, account: &Arc<str>, bytes: u64) -> bool {
        self.of(account, |a| {
            let written = a.written(self.most);
            // (One merge may be larger than all of it: that is for who has written nothing.)
            let may = written == 0 || written.saturating_add(bytes) <= self.most;
            if !may && !a.told {
                a.told = true;
                let minutes = written.saturating_add(bytes).saturating_sub(self.most).min(written).saturating_mul(60) / self.most.max(1) + 1;
                tracing::info!(account = &**account, minutes, "a full account's deletions aren't merged ahead of time for now: it had as much written anew for that as it may");
            }
            may
        })
    }

    /// It wasn't written after all.
    pub fn give_back(&self, account: &Arc<str>, bytes: u64) {
        self.all.fetch_sub(bytes, Relaxed);
        self.of(account, |a| a.written = a.written.saturating_sub(bytes));
    }

    /// Said before it begins: what is under way counts.
    pub fn writes(&self, account: &Arc<str>, bytes: u64) {
        self.all.fetch_add(bytes, Relaxed);
        self.of(account, |a| (a.written, a.at, a.told) = (a.written(self.most).saturating_add(bytes), Instant::now(), false));
    }
}
