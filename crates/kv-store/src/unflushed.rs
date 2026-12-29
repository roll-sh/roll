//! The memory that commits take until they are in tables: counted for the node, their owner and their database (crate
//! `budget`), and taken before a commit is made.
//!
//! - **Where a transaction waits**: before its first lock or change, when nobody waits for it, as long as storage is behind
//!   and up to [`BEFORE`]. That slows down whoever writes faster than storage takes it. At its commit it has locks: it waits
//!   for [`AT_COMMIT`] and is refused then ([`Error::NotCommitted`]). Nothing was appended until there.
//! - **The log** has a bound of its own on what isn't stored (`max_pending_bytes`): that is waited for at the same two
//!   places, at the commit for [`FOR_THE_LOG`] ([`Error::Behind`]). Once a commit is in the log it waits until it's stored
//!   or the database is lost, and nobody says that it was rolled back.
//! - **What it waits for** is a flush, which needs neither locks nor room here: what a flush adds itself is counted without
//!   being asked for.
//! - **Who can fill it**: an owner has at most a quarter. Three of them, whose tables storage doesn't take, leave a quarter
//!   for those who hold next to nothing; and next to nothing doesn't stand behind anybody's large commit.

use crate::db::DbInner;
use crate::*;
use budget::{Budget, Hold, Share, Who};
use hashbrown::HashSet;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

/// As long as a statement whose transaction has locks waits for memory elsewhere.
const AT_COMMIT: Duration = Duration::from_secs(2);
/// And so long for the log, which is all databases' together.
pub const FOR_THE_LOG: Duration = Duration::from_secs(10);
const BEFORE: Duration = Duration::from_secs(10);
/// How often whoever waits looks for something else to write out.
const LOOKS: Duration = Duration::from_millis(100);

pub fn budget(o: &StoreOptions) -> Arc<Budget> {
    let node = o.memtables_bytes.saturating_mul(2).max(64);
    let owner = node / 4;
    let share = Share { node, owner, database: owner.min(o.memtable_bytes.saturating_mul(4)).max(1) };
    Budget::of_parts(share, next_to_nothing(share))
}

fn next_to_nothing(share: Share) -> usize {
    share.owner.div_ceil(16)
}

impl DbInner {
    /// Room for a commit of about `bytes`, in the order they come.
    pub async fn room_to_commit(self: &Arc<Self>, bytes: usize) -> Result<Hold> {
        // One that is larger than all its database may have comes when there is nothing else.
        let bytes = bytes.min(self.store.unflushed.share().database);
        let until = Instant::now() + AT_COMMIT;
        loop {
            let who = self.whose();
            // (On the heap: a commit's future is part of every statement's.)
            let mut got = Box::pin(self.store.unflushed.wait(&who, bytes, until));
            let mut pause = Duration::ZERO;
            let got = loop {
                tokio::select! {
                    biased;
                    got = &mut got => break got,
                    () = self.closing() => return Err(self.gone_error()),
                    () = tokio::time::sleep(pause) => {}
                }
                self.make_room(&who);
                pause = LOOKS;
            };
            match got {
                // Too many wait already.
                Err(_) if Instant::now() + LOOKS < until => tokio::time::sleep(LOOKS).await,
                got => return got.map_err(Error::NotCommitted),
            }
        }
    }

    /// A transaction that nobody waits for is about to lock or change something. It goes on when there is room enough, or for
    /// a small commit and this database has nothing itself that could be written out; or after a while: its commit is told.
    pub async fn room_to_begin(self: &Arc<Self>) -> Result<()> {
        let (all, who) = (&self.store.unflushed, self.whose());
        let fits = || {
            let left = all.left(&who);
            left >= all.share().database / 4 || left >= next_to_nothing(all.share()) && self.unflushed() == 0
        };
        if fits() && self.log_has_room() {
            return Ok(());
        }
        let waits = async {
            for n in 0.. {
                // (If only the log is behind, a flush would be more for storage to take.)
                if n % 10 == 0 && !fits() {
                    self.make_room(&who);
                }
                tokio::time::sleep(LOOKS / 10).await;
                if fits() && self.log_has_room() {
                    break;
                }
            }
        };
        let waits = Box::pin(tokio::time::timeout(BEFORE, waits));
        tokio::select! {
            _ = waits => Ok(()),
            () = self.closing() => Err(self.gone_error()),
        }
    }

    fn make_room(self: &Arc<Self>, who: &Who) {
        if self.unflushed() > 0 {
            self.flush_in_background();
        }
        self.store.write_out(Some(&who.owner));
    }

    /// Another database is written out when the node has much in memory, or this one's owner has.
    pub fn others_flush(self: &Arc<Self>) {
        let (all, who) = (&self.store.unflushed, self.whose());
        let worth = all.share().database / 4;
        let owner = (all.left(&who) < worth).then_some(&who.owner);
        if owner.is_some() || all.held() > self.store.options.memtables_bytes {
            // (One that has much itself needn't be looked for.)
            if self.unflushed() >= worth {
                self.flush_in_background();
            }
            self.store.write_out(owner);
        }
    }
}

/// Owners who need another of their databases written out.
#[derive(Default)]
pub struct Short {
    owners: HashSet<Arc<str>>,
    looked: Option<Instant>,
    /// Somebody asked since then, and will be served.
    due: bool,
}

impl Store {
    /// Somebody else's memory is to be written out: of `owner`, and of anybody when the node has much. Many may wait and ask
    /// for it: the databases are looked through once in a while for all of them.
    fn write_out(self: &Arc<Self>, owner: Option<&Arc<str>>) {
        {
            let mut s = self.short.lock();
            s.owners.extend(owner.cloned());
            let wait = s.looked.map_or(Duration::ZERO, |t| LOOKS.saturating_sub(t.elapsed()));
            if !wait.is_zero() {
                // Whoever asked may not come again: a commit asks once.
                if !std::mem::replace(&mut s.due, true) {
                    let store = Arc::downgrade(self);
                    tokio::spawn(async move {
                        tokio::time::sleep(wait).await;
                        if let Some(store) = store.upgrade() {
                            store.look();
                        }
                    });
                }
                return;
            }
        }
        self.look();
    }

    fn look(&self) {
        let owners = {
            let mut s = self.short.lock();
            (s.due, s.looked) = (false, Some(Instant::now()));
            std::mem::take(&mut s.owners)
        };
        self.flush_largest(&owners, self.unflushed.held().saturating_sub(self.options.memtables_bytes));
    }
}
