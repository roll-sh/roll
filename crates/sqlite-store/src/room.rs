//! The memory that commits take until they are in layers, counted for the node, for whoever pays and for their database (crate
//! `budget`).
//!
//! - **Where a writer waits**: for a little of it before its transaction, and for what its commit takes before that is in the log.
//!   Refused there it's as if it had never been ([`Error::Busy`]).
//! - **What it waits for** is a flush, which asks for nothing here: its own database's, and where others fill the node or what their
//!   owner has, those that hold most. They don't wait until they have enough for a layer then.
//! - **An open** counts what it replays, and is never refused: whoever wants to read needn't wait because others write. Nobody writes it
//!   out before it's through.
//! - Not counted is what only old snapshots of an open database still keep: commits that are in layers by now.

use crate::db::Core;
use crate::{Error, Result, Store, StoreConfig, merge};
use budget::{Budget, Hold, Share, Who};
use std::collections::HashSet;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::time::Instant;

/// One database may have as many times `flush_bytes`: a flush that takes long holds nobody up before that.
const DATABASE: usize = 16;
/// And however small its owner's plan, this many times.
const LEAST: usize = 4;
/// What a transaction begins with, and has for as long as it's open, whatever its client does meanwhile: little, as nobody can write
/// that out.
const LITTLE: usize = 16 << 10;
/// How often whoever waits looks for something to write out.
const LOOKS: Duration = Duration::from_millis(100);

pub(crate) fn budget(cfg: &StoreConfig) -> Arc<Budget> {
    let owner = (cfg.unflushed_bytes / 2).max(1);
    let share = Share { node: cfg.unflushed_bytes.max(1), owner, database: owner.min(DATABASE * cfg.flush_bytes).max(1) };
    Budget::for_plans(share, LEAST * cfg.flush_bytes)
}

/// Owners who wait, and when the databases were last looked through for them.
#[derive(Default)]
pub(crate) struct Short {
    owners: HashSet<Arc<str>>,
    /// The most that one of them waits for.
    most: usize,
    looked: Option<Instant>,
    /// Somebody looks again when that's long enough ago.
    later: bool,
}

impl Store {
    /// Write out those that hold most: of each of the owners who wait, and of anybody until `n` more would leave the node half
    /// empty, which is as far as somebody who holds much may fill it. False if that was done just now.
    fn write_out(&self, owner: &Arc<str>, n: usize) -> bool {
        let (owners, n) = {
            let mut s = self.short.lock();
            s.owners.insert(owner.clone());
            s.most = s.most.max(n);
            if s.looked.is_some_and(|t| t.elapsed() < LOOKS) {
                // (Whoever waits comes again.)
                return false;
            }
            s.looked = Some(Instant::now());
            (std::mem::take(&mut s.owners), std::mem::take(&mut s.most))
        };
        let open: Vec<Arc<Core>> = self.open.lock().values().filter_map(Weak::upgrade).collect();
        // (Not one that is at it: what it has may hang, and others give back theirs then.)
        let mut of: Vec<_> = open.into_iter().map(|c| (c.held(), c)).filter(|(n, c)| *n > 0 && !c.flushing.load(SeqCst)).collect();
        of.sort_unstable_by_key(|(n, _)| std::cmp::Reverse(*n));
        let much = (self.unflushed.held() + n).saturating_sub(self.unflushed.share().node / 2);
        let (mut served, mut had) = (HashSet::new(), 0);
        for (n, core) in of {
            let owner = core.who.lock().owner.clone();
            if had < much || owners.contains(&owner) && !served.contains(&owner) {
                had += n;
                served.insert(owner);
                merge::write_out_soon(&core);
            }
        }
        true
    }

    /// After a commit of `owner`'s: what the node has much of is written out before anybody waits for it. If others looked just now it's
    /// done a little later, as there may be no commit after this one.
    fn filled(self: &Arc<Self>, owner: Arc<str>) {
        if self.unflushed.held() <= self.unflushed.share().node / 2 || self.write_out(&owner, 0) || std::mem::replace(&mut self.short.lock().later, true) {
            return;
        }
        let store = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(LOOKS).await;
            if let Some(store) = store.upgrade() {
                store.short.lock().later = false;
                store.filled(owner);
            }
        });
    }
}

impl Core {
    /// How much is counted for it.
    pub fn held(&self) -> usize {
        self.room.lock().size()
    }

    /// Count what it has in memory now. `taken`: what its writer waited for.
    pub fn count(&self, in_memory: usize, taken: Option<Hold>) {
        let mut room = self.room.lock();
        if let Some(taken) = taken {
            room.join(taken);
        }
        match in_memory.checked_sub(room.size()) {
            Some(more) => room.must_grow(more),
            None => room.shrink_to(in_memory),
        }
    }

    /// It's somebody else's from now on, or their plan is another.
    pub fn counts_for(&self, who: Who) {
        let mut room = self.room.lock();
        let mut new = self.store.unflushed.nothing(&who);
        new.must_grow(room.size());
        (*room, *self.who.lock()) = (new, who);
    }

    /// As much as a transaction begins with.
    pub async fn a_little(self: &Arc<Self>, until: Instant) -> Result<Hold> {
        let who = self.who.lock().clone();
        let n = LITTLE.min(self.store.cfg.flush_bytes / 16).max(1);
        self.waits(Box::pin(self.store.unflushed.wait(&who, n, until)), &who, n).await
    }

    /// `has` and as much more as makes it `n`.
    pub async fn enough(self: &Arc<Self>, mut has: Hold, n: usize, until: Instant) -> Result<Hold> {
        // (One commit larger than all its database may have comes when there is nothing else.)
        let (most, _) = has.of_database();
        if let Some(more) = n.min(most).checked_sub(has.size()).filter(|m| *m > 0) {
            let who = self.who.lock().clone();
            let got = self.waits(Box::pin(has.wait_more(more, until)), &who, more).await;
            match got {
                Ok(got) => has.join(got),
                // It's closing: this one may finish, and then all of it is written out.
                Err(Error::Closed) => has.must_grow(more),
                Err(e) => return Err(e),
            }
        }
        Ok(has)
    }

    async fn waits(self: &Arc<Self>, mut got: impl Future<Output = Result<Hold, budget::Full>> + Unpin, who: &Who, n: usize) -> Result<Hold> {
        let mut pause = Duration::ZERO;
        loop {
            let relief = self.relief.notified();
            self.usable()?;
            tokio::select! {
                biased;
                got = &mut got => return got.map_err(|_| Error::Busy),
                () = relief => {}
                () = tokio::time::sleep(pause) => {
                    if self.held() > 0 {
                        merge::write_out_soon(self);
                    }
                    self.store.write_out(&who.owner, n);
                    pause = LOOKS;
                }
            }
        }
    }

    /// After a commit ([`Store::filled`]).
    pub fn filled(&self) {
        // (Not within the call: it asks whose each database is, this one too.)
        let owner = self.who.lock().owner.clone();
        self.store.filled(owner);
    }
}
