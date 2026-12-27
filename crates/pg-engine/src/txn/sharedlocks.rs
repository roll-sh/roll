//! Locks on the cluster's shared objects (LockSharedObject: roles, databases, tablespaces,
//! subscriptions) across databases, each of which has a lock manager of its own.
//!
//! A weak lock (up to RowExclusive: an object a transaction makes refers to the role) goes to the
//! transaction's own database's manager alone: weak ones never conflict. A strong one (DROP ROLE)
//! goes to that of every open database, in the order of their oids, and to that of a database
//! opened while it is held before anyone connects to it (`SharedLocks::opened`): the way
//! PostgreSQL's fast-path relation locks work. So it waits for the weak ones of any database, and
//! they for it, each in one queue. While it waits in one database it holds the lock in no other; a
//! deadlock through several databases' locks is found by `deadlock`.
//!
//! A transaction whose database stopped with it prepared, or perhaps prepared (a sync failed), has no locks: they went
//! with the database's memory. What it held on shared objects is listed (`Kept`) until the database is open again and
//! it holds them, or isn't there. Who wants one of those doesn't wait, for nobody could see for what: it opens that database.

use super::locks::{self, LockMode, WaitPolicy, Waits};
use super::{Database, TxnState};
use crate::error::{Error, Result, code};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

/// The open databases, and their strong locks on shared objects.
#[derive(Default)]
pub struct SharedLocks {
    next: AtomicU64,
    all: Mutex<All>,
}

#[derive(Default)]
struct All {
    dbs: Vec<Weak<Database>>,
    held: Vec<Arc<Held>>,
    kept: Vec<KeptLock>,
    /// How many times `kept` was added to.
    keeps: u64,
}

struct KeptLock {
    id: u64,
    /// The database that stopped.
    db: u32,
    key: Vec<u8>,
    mode: LockMode,
}

impl All {
    /// The open databases, in the order of their oids.
    fn dbs(&mut self) -> Vec<Arc<Database>> {
        self.dbs.retain(|d| d.strong_count() > 0);
        let mut dbs: Vec<Arc<Database>> = self.dbs.iter().filter_map(Weak::upgrade).collect();
        dbs.sort_by_key(|d| d.oid);
        dbs
    }
}

struct Held {
    /// Its owner in the other databases' managers. (A transaction's id is its database's own.)
    owner: u64,
    key: Vec<u8>,
    mode: LockMode,
    /// Whose request it is, for the deadlock check: the session's, or `owner` once prepared.
    proc: AtomicU64,
    /// Taken in every open database: one opened from now on gets it too.
    whole: AtomicBool,
    dbs: Mutex<Vec<Weak<Database>>>,
}

/// What a transaction whose database has stopped held on shared objects (`TxnState::keep_shared`), until this drops.
pub struct Kept {
    all: Arc<SharedLocks>,
    id: u64,
}

impl Drop for Kept {
    fn drop(&mut self) {
        self.all.all.lock().kept.retain(|k| k.id != self.id);
    }
}

/// A strong lock on a shared object in the other databases, held until this drops.
pub struct SharedHold {
    all: Arc<SharedLocks>,
    held: Arc<Held>,
    /// The subtransaction depth that took it.
    pub depth: usize,
}

/// Whether lock owner `owner` is a transaction's in another database's manager.
pub fn elsewhere(owner: u64) -> bool {
    owner >> 62 == 1
}

/// Whether `mode` conflicts with itself or a stronger one only.
fn strong(mode: LockMode) -> bool {
    mode >= LockMode::ShareUpdateExclusive
}

impl Held {
    fn has(&self, db: &Arc<Database>) -> bool {
        self.dbs.lock().iter().any(|d| std::ptr::eq(d.as_ptr(), Arc::as_ptr(db)))
    }

    /// Release it in every database that has it.
    fn let_go(&self) {
        for db in std::mem::take(&mut *self.dbs.lock()).iter().filter_map(Weak::upgrade) {
            db.locks.release(&self.key, self.owner, self.mode);
        }
    }

    /// Take it in `db`, if nothing there is in the way (for longer than `wait`).
    fn take_now(&self, db: &Arc<Database>, wait: Option<Duration>) {
        let none = AtomicBool::new(false);
        let mut waits = Waits::new(if wait.is_some() { WaitPolicy::Block } else { WaitPolicy::NoWait }, &none);
        waits.lock_timeout = wait;
        match db.locks.acquire(&self.key, self.owner, self.proc.load(Ordering::Acquire), self.mode, &waits, &String::new) {
            Ok(_) => self.dbs.lock().push(Arc::downgrade(db)),
            Err(e) => tracing::warn!(database = %db.name, error = %e, "a lock on a role isn't held there"),
        }
    }
}

impl SharedLocks {
    fn hold(self: &Arc<Self>, key: &[u8], mode: LockMode, proc: u64, depth: usize) -> SharedHold {
        // (Neither a transaction's id nor a session's owner, which has the highest bit.)
        let owner = 1 << 62 | self.next.fetch_add(1, Ordering::Relaxed);
        let held = Arc::new(Held {
            owner,
            key: key.to_vec(),
            mode,
            proc: AtomicU64::new(proc),
            whole: AtomicBool::new(false),
            dbs: Mutex::new(Vec::new()),
        });
        self.all.lock().held.push(held.clone());
        SharedHold { all: self.clone(), held, depth }
    }

    /// The databases a lock may be waited for in.
    pub fn databases(&self) -> Vec<Arc<Database>> {
        self.all.lock().dbs()
    }

    /// Lock shared object `key` in `mode` for `txn` until it ends. `open`: opens a database that has stopped, whose
    /// transactions have their locks again then.
    pub fn lock(self: &Arc<Self>, txn: &mut TxnState, key: &[u8], mode: LockMode, open: &dyn Fn(u32) -> Result<()>) -> Result<()> {
        if txn.holds_lock_mode(key, mode) {
            return Ok(());
        }
        let mut opened = None;
        loop {
            let (kept, keeps) = {
                let all = self.all.lock();
                (all.kept.iter().find(|k| k.key == key && k.mode.conflicts_with(mode)).map(|k| k.db), all.keeps)
            };
            if let Some(db) = kept {
                let again = opened == Some((db, keeps));
                opened = Some((db, keeps));
                if let Some(why) = open(db).err().map(|e| e.message.clone()).or(again.then(|| "it still isn't known".into())) {
                    return Err(Error::new(code::OBJECT_NOT_IN_PREREQUISITE_STATE, "a transaction that may be prepared holds a lock on this object")
                        .detail(format!("Whether it is prepared shows once its database is open again, which failed: {why}"))
                        .hint("Try again once one can connect to that database."));
                }
                continue;
            }
            let hold = self.take(txn, key, mode)?;
            // (What it waited for may have gone with its database, prepared all the same.)
            if self.all.lock().keeps == keeps {
                txn.shared_holds.extend(hold);
                break;
            }
            drop(hold);
            txn.unlock(key, mode);
        }
        // (What the ones waited for committed.)
        if strong(mode) { txn.accept_catalog() } else { Ok(()) }
    }

    fn take(self: &Arc<Self>, txn: &mut TxnState, key: &[u8], mode: LockMode) -> Result<Option<SharedHold>> {
        let what = || "a shared object".to_string();
        if !strong(mode) {
            txn.lock(key, mode, WaitPolicy::Block, &what)?;
            return Ok(None);
        }
        let hold = self.hold(key, mode, txn.lock_proc(), txn.depth());
        let (h, me) = (&hold.held, txn.db.clone());
        let mut own = false;
        // In one database `db`, waiting or only if it is free: whether it is held now.
        let take = |txn: &mut TxnState, own: &mut bool, db: &Arc<Database>, policy: WaitPolicy| -> Result<bool> {
            if Arc::ptr_eq(db, &me) {
                *own = txn.lock(key, mode, policy, &what)?;
                return Ok(*own);
            }
            let got = db.locks.acquire(key, h.owner, txn.lock_proc(), mode, &txn.waits(policy), &what)?;
            if got {
                h.dbs.lock().push(Arc::downgrade(db));
            }
            Ok(got)
        };
        for round in 0.. {
            // (The others' closing isn't held up by the wait in one.)
            let missing: Vec<Weak<Database>> = {
                let mut all = self.all.lock();
                let dbs = all.dbs();
                let missing = dbs.iter().filter(|d| if Arc::ptr_eq(d, &me) { !own } else { !h.has(d) }).map(Arc::downgrade).collect::<Vec<_>>();
                // (One opened from now on finds it `whole`.)
                h.whole.store(missing.is_empty(), Ordering::Release);
                missing
            };
            if missing.is_empty() {
                break;
            }
            for db in missing.iter().filter_map(Weak::upgrade) {
                if take(txn, &mut own, &db, WaitPolicy::SkipLocked)? {
                    continue;
                }
                // It waits there holding it nowhere else, as in PostgreSQL's one queue: who has a weak lock it
                // waits for may go on to a strong one, ahead of it, and would find it in its way in the others.
                // (Twice: weak ones that come and go could keep it from having all at one time.)
                if round < 2 {
                    h.let_go();
                    if std::mem::take(&mut own) {
                        txn.unlock(key, mode);
                    }
                }
                take(txn, &mut own, &db, WaitPolicy::Block)?;
                break;
            }
        }
        if !own {
            txn.lock(key, mode, WaitPolicy::Block, &what)?;
        }
        Ok(Some(hold))
    }

    /// What transaction `owner` of `db`, whose store has stopped, holds on shared objects.
    fn keep(self: &Arc<Self>, db: &Database, owner: u64) -> Option<Kept> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let locks = db.locks.held_by(owner).into_iter().filter(|(k, _)| locks::is_shared_object(k));
        let mut locks = locks.map(|(key, mode)| KeptLock { id, db: db.oid, key, mode }).peekable();
        locks.peek()?;
        let mut all = self.all.lock();
        all.kept.extend(locks);
        all.keeps += 1;
        Some(Kept { all: self.clone(), id })
    }

    /// `db` was just opened: it gets the strong locks held now, then `publish` lets others have it.
    pub fn opened(self: &Arc<Self>, db: &Arc<Database>, publish: impl FnOnce()) {
        let _ = db.locks.across.set(Arc::downgrade(self));
        let mut all = self.all.lock();
        for h in all.held.iter().filter(|h| h.whole.load(Ordering::Acquire)) {
            h.take_now(db, None);
        }
        all.dbs.push(Arc::downgrade(db));
        publish();
    }

    /// The strong locks on shared objects among `keys`, those of a prepared transaction of `db` found
    /// at its opening: held in the other databases again.
    pub fn recovered(self: &Arc<Self>, db: &Database, keys: impl Iterator<Item = (Vec<u8>, LockMode)>) -> Vec<SharedHold> {
        let others: Vec<_> = self.all.lock().dbs().into_iter().filter(|d| d.oid != db.oid).collect();
        keys.filter(|(k, m)| strong(*m) && locks::is_shared_object(k))
            .map(|(k, m)| {
                let hold = self.hold(&k, m, 0, 0);
                hold.prepared();
                // (Somebody who waited as `db` stopped may have it, and lets it go at once: `lock`.)
                others.iter().for_each(|d| hold.held.take_now(d, Some(Duration::from_millis(500))));
                hold.held.whole.store(true, Ordering::Release);
                hold
            })
            .collect()
    }

    /// Whether backend `proc`, which waits for a lock, waits for itself through locks of several
    /// databases: "deadlock detected". (deadlock.c's search over all their tables, each locked in
    /// turn so that what is seen is so at one time; a cycle through a queue's order is one here too.)
    pub fn deadlock(&self, proc: u64) -> Option<Error> {
        let dbs = {
            let mut all = self.all.lock();
            if all.held.is_empty() {
                return None;
            }
            all.dbs()
        };
        locks::deadlock_across(&dbs.iter().map(|d| &d.locks).collect::<Vec<_>>(), proc)
    }
}

impl TxnState {
    /// Its database has stopped and it goes, but may be prepared: what it holds on shared objects, for who wants them. (Its
    /// locks go after this: who waits for one looks there next.)
    pub fn keep_shared(&self) -> Option<Kept> {
        self.db.locks.across.get().and_then(Weak::upgrade)?.keep(&self.db, self.id)
    }
}

impl SharedHold {
    /// Its transaction is prepared: it belongs to no session.
    pub fn prepared(&self) {
        let h = &self.held;
        h.proc.store(h.owner, Ordering::Release);
        for db in h.dbs.lock().iter().filter_map(Weak::upgrade) {
            db.locks.transfer(h.owner, h.owner);
        }
    }
}

impl Drop for SharedHold {
    fn drop(&mut self) {
        // (First out of the list: a database opened from now on doesn't get it.)
        self.all.all.lock().held.retain(|h| !Arc::ptr_eq(h, &self.held));
        let h = &self.held;
        let prepared = h.proc.load(Ordering::Acquire) == h.owner;
        for db in std::mem::take(&mut *h.dbs.lock()).iter().filter_map(Weak::upgrade) {
            db.locks.release(&h.key, h.owner, h.mode);
            if prepared {
                db.locks.forget_prepared(h.owner);
            }
        }
    }
}
