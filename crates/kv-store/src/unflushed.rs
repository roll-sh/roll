//! The memory that commits take until they are in tables: counted for the node, their owner and their database (crate
//! `budget`), and taken before a commit is made.
//!
//! - **Where a transaction waits**: before its first lock or change, when nobody waits for it, as long as storage is behind
//!   and up to [`BEFORE`]. That slows down whoever writes faster than storage takes it. At its commit it has locks: it waits
//!   for [`AT_COMMIT`], or for [`WANTED`] when somebody waits for one of them, and is refused then ([`Error::NotCommitted`]).
//!   KILL ends it too. Nothing was appended until there.
//! - **The log** has a bound of its own on what isn't stored (`max_pending_bytes`): that is waited for at the same two
//!   places, at the commit for [`FOR_THE_LOG`] ([`Error::Behind`]), or no longer than [`WANTED`] again. Once a commit is in the log it waits until it's stored
//!   or the database is lost, and nobody says that it was rolled back.
//! - **What it waits for** is a flush, which needs neither locks nor room here: what a flush adds itself is counted without
//!   being asked for.
//! - **Who can fill it**: an owner has at most an eighth, and all large commits together three quarters. So three owners whose
//!   tables storage doesn't take leave half of that for the others' large commits. (With a quarter each they left nothing.) The
//!   last quarter is for those who hold next to nothing, who don't stand behind anybody's large commit.

use crate::db::DbInner;
use crate::tx::TxInner;
use crate::*;
use budget::{Budget, Hold, Share, Who};
use hashbrown::HashSet;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

/// So long a commit waits for room, with its locks. (Refused it would have to do all its work again, and nobody gains by that who
/// doesn't want one of them. With 40 owners that commit 8 MB each at once, on a node of 8 GB, the last got theirs after 14 s.)
const AT_COMMIT: Duration = Duration::from_secs(30);
/// But no longer than this, all in all, once somebody waits for one of them or for what else its session has.
const WANTED: Duration = Duration::from_secs(2);
/// And so long for the log, which is all databases' together.
pub const FOR_THE_LOG: Duration = Duration::from_secs(10);
const BEFORE: Duration = Duration::from_secs(10);
/// How often whoever waits looks for something else to write out.
const LOOKS: Duration = Duration::from_millis(100);

pub fn budget(o: &StoreOptions) -> Arc<Budget> {
    let node = o.memtables_bytes.saturating_mul(2).max(64);
    let owner = node / 8;
    let share = Share { node, owner, database: owner.min(o.memtable_bytes.saturating_mul(4)).max(1) };
    Budget::of_parts(share, next_to_nothing(share))
}

fn next_to_nothing(share: Share) -> usize {
    share.owner.div_ceil(16)
}

impl DbInner {
    /// Room for a commit of about `bytes`, in the order they come.
    async fn room(self: &Arc<Self>, bytes: usize, until: Instant) -> Result<Hold> {
        loop {
            let who = self.whose();
            // (On the heap: a commit's future is part of every statement's.)
            let mut got = Box::pin(self.store.unflushed.wait(&who, bytes, until));
            let mut pause = Duration::ZERO;
            let got = loop {
                tokio::select! {
                    biased;
                    got = &mut got => break got,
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

    /// A transaction that nobody waits for is about to lock or change something. It goes on when there is room enough and the log
    /// takes more; or after a while: its commit is told. A database that holds next to nothing goes on when there is room for a
    /// small commit: it isn't who fills either of them.
    pub async fn room_to_begin(self: &Arc<Self>) -> Result<()> {
        let (all, who) = (&self.store.unflushed, self.whose());
        let little = next_to_nothing(all.share());
        let is_small = || self.unflushed() <= little && all.left(&who) >= little;
        let fits = || all.left(&who) >= all.share().database / 4;
        let goes = || is_small() || fits() && self.log_has_room();
        if goes() {
            return Ok(());
        }
        let waits = async {
            for n in 0.. {
                // (If only the log is behind, a flush would be more for storage to take.)
                if n % 10 == 0 && !fits() {
                    self.make_room(&who);
                }
                tokio::time::sleep(LOOKS / 10).await;
                if goes() {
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

    /// This database is written out when half of its part is filled, so that there is room again before the rest is; another one
    /// when the node has much in memory, or this one's owner has.
    pub fn filled(self: &Arc<Self>) {
        let (all, who) = (&self.store.unflushed, self.whose());
        let (few, half) = (all.share().database / 4, all.share().database / 2);
        let owner = (all.left(&who) < few).then_some(&who.owner);
        let short = owner.is_some() || all.held() > self.store.options.memtables_bytes;
        // (One that has much itself needn't be looked for.)
        if self.unflushed() >= if short { few } else { half } {
            self.flush_in_background();
        }
        if short {
            self.store.write_out(owner);
        }
    }
}

/// What a commit waits for that `began` then, with its locks. Nothing of it was appended yet: whoever goes is rolled back.
impl TxInner {
    /// The log takes more.
    pub async fn log_to_commit(&self, began: Instant) -> Result<()> {
        self.or_goes(began, self.db.ready()).await?.ok_or(Error::Behind)
    }

    /// Room for about `bytes`.
    pub async fn room_to_commit(&self, bytes: usize, began: Instant) -> Result<Hold> {
        // One that is larger than all its database may have comes when there is nothing else.
        let bytes = bytes.min(self.db.store.unflushed.share().database);
        match self.or_goes(began, self.db.room(bytes, began + AT_COMMIT)).await? {
            Some(room) => Ok(room),
            // Now or not at all: whose room is lacking is said there.
            None => self.db.store.unflushed.wait(&self.db.whose(), bytes, Instant::now()).await.map_err(Error::NotCommitted),
        }
    }

    /// `None`: somebody waits for what the transaction has, and it isn't to wait any longer. It also goes when its statement ends
    /// or the database does, whatever it waits for.
    async fn or_goes<T>(&self, began: Instant, got: impl Future<Output = Result<T>>) -> Result<Option<T>> {
        let is_wanted = async {
            tokio::time::sleep_until(began + WANTED).await;
            while !self.holds_somebody_up() {
                tokio::time::sleep(LOOKS).await;
            }
        };
        let (got, is_wanted) = (Box::pin(got), Box::pin(is_wanted));
        tokio::select! {
            biased;
            r = got => r.map(Some),
            () = self.db.closing() => Err(self.db.gone_error()),
            why = self.ended() => Err(Error::Statement(why)),
            () = is_wanted => Ok(None),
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
