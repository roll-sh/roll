//! Two-phase commit (twophase.c): PREPARE TRANSACTION detaches a transaction from its session
//! as a prepared transaction, which keeps its transaction id running, its locks (moved to a
//! dummy backend without a pid, `LockManager::transfer`) and its writes until COMMIT PREPARED
//! or ROLLBACK PREPARED from any session of its database.
//!
//! The registry is the cluster's (gids are unique across databases, pg_prepared_xacts lists
//! all of them), in Postgres's array order. A prepared transaction's state record (its writes,
//! catalog changes, locks, predicate locks) is stored in its database's store under
//! `PREFIX` when it prepares, and removed in the commit of COMMIT PREPARED's writes or by
//! ROLLBACK PREPARED, so it survives a restart or crash: `Database::recover_prepared` rebuilds
//! the transaction from it, its locks taken again before any session can connect.

use super::locks::{LockMode, RowLockMode, WaitPolicy, Waits};
use super::{Database, Isolation, Txn};
use crate::catalog::persist;
use crate::error::{Error, Result, code, internal};
use bytes::Bytes;
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// GIDSIZE: a gid is shorter than this, in bytes.
pub const GIDSIZE: usize = 200;

/// Reserved keyspace (table oid 0) of prepared transactions' state records, by gid.
pub const PREFIX: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 0x20];
const PREFIX_END: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 0x21];

pub fn record_key(gid: &str) -> Vec<u8> {
    let mut k = PREFIX.to_vec();
    k.extend_from_slice(gid.as_bytes());
    k
}

pub fn record_range() -> (&'static [u8], &'static [u8]) {
    (PREFIX, PREFIX_END)
}

/// A prepared transaction as pg_prepared_xact() shows it.
#[derive(Clone, Debug)]
pub struct Info {
    pub xid: u64,
    pub gid: String,
    /// When it prepared (timestamptz microseconds).
    pub prepared_at: i64,
    /// The role that prepared it (GetUserId()).
    pub owner: u32,
    pub db: u32,
    /// New state records need independent evidence they are still pending.
    pub(crate) witnessed: bool,
}

// Fixed length, disjoint from the variable-length GID records. A single
// resurrected state record must never authorize a second finish.
const PENDING: &[u8; 8] = &[0, 0, 0, 0, 0, 0, 0, 0x2c];
const PENDING_END: &[u8; 8] = &[0, 0, 0, 0, 0, 0, 0, 0x2d];

impl Info {
    fn pending_key(&self) -> Vec<u8> {
        [PENDING.as_slice(), &self.xid.to_be_bytes()].concat()
    }

    fn identity(&self) -> Bytes {
        [&self.db.to_le_bytes()[..], &self.prepared_at.to_le_bytes(), self.gid.as_bytes()].concat().into()
    }

    /// Both entries go through the same commit, with logical records if enabled.
    pub(crate) fn records(&self, state: Vec<u8>) -> Vec<crate::storage::wal::Entry> {
        vec![(record_key(&self.gid), Some(state.into())), (self.pending_key(), Some(self.identity()))]
    }

    pub(crate) fn removals(&self) -> impl Iterator<Item = crate::storage::wal::Entry> {
        std::iter::once((record_key(&self.gid), None))
            .chain(self.witnessed.then(|| (self.pending_key(), None)))
    }
}

struct Gxact {
    info: Info,
    /// Marked prepared (gxact->valid): PREPARE finished.
    valid: bool,
    /// Locked by a backend finishing it, or still being prepared (locking_backend).
    busy: bool,
    txn: Option<Txn>,
    shut: Option<Shut>,
    /// The same transaction in the database's instance before (one a failed sync closed), once `txn` is the one read
    /// from its state record: what waits for its locks there waits until the new instance is open (`settled`).
    before: Option<Txn>,
    /// The sync of its PREPARE failed, or of what finished it: whether it is prepared only the next opening of its database
    /// tells. Until then its identifier is taken, and `txn` holds what it held, in the instance that has stopped. (Others
    /// go on: PostgreSQL's whole server stops here.)
    unsure: bool,
}

/// Why a prepared transaction has no `Txn`: its state record, or that of another in its database, can't be read. The
/// database stays shut until the next start, and to every other one the transaction is there, running.
struct Shut {
    /// Its subtransactions' ids, running with its own.
    subs: Vec<u64>,
    why: Error,
    /// ROLLBACK PREPARED: the next open of its database rolls it back unread.
    discard: bool,
}

/// The cluster's prepared transactions (TwoPhaseState).
pub struct TwoPhase {
    /// max_prepared_transactions.
    max: usize,
    list: Mutex<Vec<Gxact>>,
    /// Those of a database that is being opened again that turned out not to be prepared, until it is open (`settled`).
    ended: Mutex<Vec<(u32, Txn)>>,
    /// Held by a ROLLBACK PREPARED of one that can't be read, over the opening of its database that does it.
    discards: Mutex<()>,
    /// Called with a database's oid before its first state record is stored (the engine
    /// records which databases to recover at startup).
    on_prepare: Box<dyn Fn(u32) + Send + Sync>,
}

impl TwoPhase {
    pub fn new(max: usize, on_prepare: impl Fn(u32) + Send + Sync + 'static) -> TwoPhase {
        TwoPhase { max, list: Mutex::new(Vec::new()), ended: Mutex::default(), discards: Mutex::new(()), on_prepare: Box::new(on_prepare) }
    }

    /// A database's own (outside an engine): disabled, as the default setting is.
    pub fn local() -> TwoPhase {
        TwoPhase::new(0, |_| {})
    }

    pub fn max(&self) -> usize {
        self.max
    }

    /// MarkAsPreparing: reserve `info.gid` for a transaction about to prepare.
    pub fn reserve(&self, info: Info) -> Result<()> {
        if info.gid.len() >= GIDSIZE {
            return Err(Error::new(
                code::INVALID_PARAMETER_VALUE,
                format!("transaction identifier \"{}\" is too long", info.gid),
            ));
        }
        if self.max == 0 {
            return Err(Error::new(code::OBJECT_NOT_IN_PREREQUISITE_STATE, "prepared transactions are disabled")
                .hint("Set \"max_prepared_transactions\" to a nonzero value."));
        }
        let mut l = self.list.lock();
        if l.iter().any(|g| g.info.gid == info.gid) {
            return Err(Error::new(
                code::DUPLICATE_OBJECT,
                format!("transaction identifier \"{}\" is already in use", info.gid),
            ));
        }
        if l.len() >= self.max {
            return Err(Error::new(code::OUT_OF_MEMORY, "maximum number of prepared transactions reached")
                .hint(format!("Increase \"max_prepared_transactions\" (currently {}).", self.max)));
        }
        let db = info.db;
        l.push(Gxact { info, valid: false, busy: true, txn: None, shut: None, before: None, unsure: false });
        drop(l);
        (self.on_prepare)(db);
        Ok(())
    }

    /// `txn` for the registry, where it may stay for long: without what it had of the session that tried to finish it.
    /// (`commit_settings`' commit_delay holds every open database: one a failed sync stopped, its own too, never closed, and so
    /// was never opened again.)
    fn at_rest(mut txn: Txn) -> Option<Txn> {
        txn.commit_delay = Default::default();
        Some(txn)
    }

    /// MarkAsPrepared and PostPrepare_Twophase: `gid` is prepared, held by nobody.
    pub fn prepared(&self, gid: &str, txn: Txn) {
        let txn = Self::at_rest(txn);
        let mut l = self.list.lock();
        if let Some(g) = l.iter_mut().find(|g| g.info.gid == gid) {
            (g.valid, g.busy, g.txn) = (true, false, txn);
        }
    }

    /// The prepared transactions' lock owners and the virtual transaction ids they keep.
    pub fn vxids(&self) -> Vec<(u64, crate::txn::procs::Vxid)> {
        self.list.lock().iter().filter_map(|g| g.txn.as_ref().map(|t| (t.id, t.vxid))).collect()
    }

    /// `gid`, claimed by `lock`, can't be made whole again: it stays claimed, its transaction's
    /// locks held, until a restart reads its state record.
    pub fn stuck(&self, gid: &str, txn: Txn) {
        let txn = Self::at_rest(txn);
        let mut l = self.list.lock();
        if let Some(g) = l.iter_mut().find(|g| g.info.gid == gid) {
            g.txn = txn;
        }
    }

    /// See `Gxact::unsure`: `gid`, which was `txn`.
    pub fn unsure(&self, gid: &str, mut txn: Txn) {
        // (As any whose commit failed. If it is prepared, recovery has them run again.)
        txn.ids_failed();
        let txn = Self::at_rest(txn);
        let mut l = self.list.lock();
        if let Some(g) = l.iter_mut().find(|g| g.info.gid == gid) {
            (g.unsure, g.busy, g.txn) = (true, true, txn);
        }
    }

    /// Whether only the next opening of database `db` tells if a transaction of it is prepared.
    pub fn unsettled(&self, db: u32) -> bool {
        self.list.lock().iter().any(|g| g.info.db == db && g.unsure)
    }

    /// RemoveGXact: the entry goes, the last one taking its place.
    pub fn remove(&self, gid: &str) {
        let mut l = self.list.lock();
        if let Some(i) = l.iter().position(|g| g.info.gid == gid) {
            l.swap_remove(i);
        }
    }

    /// LockGXact: take prepared transaction `gid` to finish it, as role `user` (`superuser`:
    /// whether it is one) of database `db`.
    pub fn lock(&self, gid: &str, user: u32, superuser: bool, db: u32) -> Result<(Info, Txn)> {
        let mut l = self.list.lock();
        let Some(g) = l.iter_mut().find(|g| g.valid && g.info.gid == gid) else {
            return Err(Error::new(
                code::UNDEFINED_OBJECT,
                format!("prepared transaction with identifier \"{gid}\" does not exist"),
            ));
        };
        if g.busy {
            return Err(Error::new(
                code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                format!("prepared transaction with identifier \"{gid}\" is busy"),
            ));
        }
        if let Some(s) = &g.shut {
            return Err(s.why.clone());
        }
        if user != g.info.owner && !superuser {
            return Err(Error::new(code::INSUFFICIENT_PRIVILEGE, "permission denied to finish prepared transaction")
                .hint("Must be superuser or the user that prepared the transaction."));
        }
        if db != g.info.db {
            return Err(Error::new(code::FEATURE_NOT_SUPPORTED, "prepared transaction belongs to another database")
                .hint("Connect to the database where the transaction was prepared to finish it."));
        }
        let info = g.info.clone();
        let txn = g.txn.as_ref().ok_or_else(|| internal("prepared transaction without its state"))?;
        g.busy = true;
        let g = if info.witnessed {
            // Keep the transaction and its locks attached until the check
            // succeeds. Disk I/O must not hold the cluster-wide registry.
            let database = txn.db.clone();
            let store = &database.store;
            drop(l);
            let pending = store.get(&info.pending_key(), store.visible_ts());
            l = self.list.lock();
            let g = l.iter_mut().find(|g| g.busy && g.info.gid == gid && g.info.xid == info.xid)
                .ok_or_else(Error::crash_shutdown)?;
            let value = pending.inspect_err(|_| g.busy = false)?;
            if value != Some(info.identity()) {
                // A live prepared transaction cannot have lost its marker.
                // Keep it claimed until restart, never roll it back here.
                drop(l);
                store.fence();
                return Err(invalid_pending("missing or mismatched live prepared transaction witness",
                    &database.name, Some(info.xid), Some(&info.gid)).fatal());
            }
            g
        } else {
            g
        };
        let txn = g.txn.take()
            .ok_or_else(|| internal("prepared transaction without its state"))?;
        Ok((info, txn))
    }

    /// A recovered prepared transaction, as its database opens. (One that was shut stays so until all of them are: `opened`.)
    pub fn recovered(&self, info: Info, mut txn: Txn) {
        let mut l = self.list.lock();
        let Some(g) = l.iter_mut().find(|g| g.info.gid == info.gid) else {
            return l.push(Gxact { info, valid: true, busy: false, txn: Some(txn), shut: None, before: None, unsure: false });
        };
        (g.info, g.valid, g.busy, g.unsure) = (info, true, false, false);
        // What the old one has besides its locks there goes now, before anybody can log in. Its strong locks on shared
        // objects, held in the other databases, are the new one's: somebody may finish that as soon as the database is
        // open, and they must outlast its commit. And its spilled writes, which the state record has: the new instance
        // numbers its transactions from the start again, and the files' directory is named by the number.
        if let Some(t) = &mut g.txn {
            txn.shared_holds = std::mem::take(&mut t.shared_holds);
            t.runs = None;
        }
        let mut old = g.txn.replace(txn);
        // (Its ids run on: they are the new one's.)
        old.iter_mut().for_each(|t| t.leave_ids());
        // (An opening that failed after this one was read left its own, which nobody has seen: that one goes.)
        if g.before.is_none() {
            g.before = old.take();
        }
        drop(l);
        drop(old);
    }

    /// The prepared transactions of `db` are all recovered: it isn't shut any more. One listed that the store has no
    /// record of isn't prepared: it was finished, or its PREPARE lost.
    pub(super) fn opened(&self, db: &Database) {
        let mut l = self.list.lock();
        // (One that couldn't be read, and isn't there now: its ROLLBACK PREPARED was in the WAL though its sync failed. Listed,
        // it couldn't be finished, and kept its identifier and the database from being dropped.)
        let unread: Vec<Gxact> = l.extract_if(.., |g| g.info.db == db.oid && g.shut.is_some() && g.txn.is_none()).collect();
        let ids = unread.iter().flat_map(|g| std::iter::once(g.info.xid).chain(g.shut.iter().flat_map(|s| s.subs.iter().copied())));
        db.xids().finish_all(ids, false);
        l.iter_mut().filter(|g| g.info.db == db.oid).for_each(|g| g.shut = None);
        let gone: Vec<Gxact> =
            l.extract_if(.., |g| g.info.db == db.oid && g.txn.as_ref().is_some_and(|t| t.db.instance != db.instance)).collect();
        // (`ended` before the list goes: `waits_for` would see them in neither.)
        let mut ended = self.ended.lock();
        drop(l);
        for g in gone.iter().filter(|g| !g.unsure) {
            tracing::warn!(database = %db.name, gid = %g.info.gid, xid = g.info.xid, "a prepared transaction has no state record any more");
        }
        // (What it holds on roles it holds until everybody can see what became of it: `settled`. Its spilled writes go now, as
        // in `recovered`.)
        ended.extend(gone.into_iter().flat_map(|g| g.txn.into_iter().chain(g.before)).map(|mut t| {
            t.runs = None;
            (db.oid, t)
        }));
    }

    /// Database `db` is open again, for everybody: its prepared transactions' locks in the instance before go.
    pub fn settled(&self, db: u32) {
        let before: Vec<Txn> = self.list.lock().iter_mut().filter(|g| g.info.db == db).filter_map(|g| g.before.take()).collect();
        let ended: Vec<(u32, Txn)> = self.ended.lock().extract_if(.., |t| t.0 == db).collect();
        drop((before, ended));
    }

    /// How many prepared transactions hold the open database `instance`.
    pub fn holding(&self, instance: u64) -> usize {
        self.list.lock().iter().flat_map(|g| g.txn.iter().chain(&g.before)).filter(|t| t.db.instance == instance).count()
    }

    /// Database `db` can't be opened, for `why`: one of its prepared transactions `all` (with their subtransactions' ids)
    /// can't be read. None of them has its locks or its writes, and all of them stay: listed, their identifiers taken,
    /// their ids running in `xids`. (Others look at the list meanwhile: no entry of theirs leaves it, and no id ends.)
    /// One nobody knew is prepared (`Gxact::unsure`) and that isn't among them isn't: it goes, with what it held. (Nobody would
    /// find out later either: the database isn't opened again before the server is.)
    pub(super) fn shut(&self, db: u32, all: Vec<(Info, Vec<u64>)>, why: &Error, xids: &super::xids::Xids) {
        // Those read before the one that failed.
        let mut read = Vec::new();
        let mut l = self.list.lock();
        for (info, subs) in all {
            xids.recover_running(info.xid, &subs);
            debug_assert_eq!(info.db, db);
            let Some(g) = l.iter_mut().find(|g| g.info.gid == info.gid) else {
                l.push(Gxact { info, valid: true, busy: false, txn: None, shut: Some(Shut { subs, why: why.clone(), discard: false }), before: None, unsure: false });
                continue;
            };
            read.extend(g.txn.take().into_iter().chain(g.before.take()).map(|mut t| {
                t.leave_ids();
                t
            }));
            let discard = g.shut.as_ref().is_some_and(|s| s.discard);
            g.shut = Some(Shut { subs, why: why.clone(), discard });
            // (One nobody knew is prepared is.)
            (g.valid, g.busy, g.unsure) = (true, false, false);
        }
        let gone: Vec<Gxact> = l.extract_if(.., |g| g.info.db == db && g.unsure).collect();
        drop(l);
        // (With those an opening before this one found not to be prepared, and that failed later: `settled` doesn't come.)
        let ended: Vec<(u32, Txn)> = self.ended.lock().extract_if(.., |t| t.0 == db).collect();
        drop((read, gone, ended));
    }

    /// Why nobody can connect to database `db`, if a prepared transaction of it can't be read (and none is to be rolled back
    /// by opening it).
    pub fn why_shut(&self, db: u32) -> Option<Error> {
        let l = self.list.lock();
        let shut: Vec<&Shut> = l.iter().filter(|g| g.info.db == db).filter_map(|g| g.shut.as_ref()).collect();
        shut.first().filter(|_| !shut.iter().any(|s| s.discard)).map(|s| s.why.clone())
    }

    /// ROLLBACK PREPARED `gid` of one whose database is shut: `open` opens that database, which does it. Whether it is gone;
    /// else it is none, or one like any other. For superusers alone: its witness doesn't vouch for the owner its record names.
    pub fn discard(&self, gid: &str, superuser: bool, open: impl FnOnce(u32) -> Result<()>) -> Result<bool> {
        if !self.list.lock().iter().any(|g| g.info.gid == gid && g.shut.is_some()) {
            return Ok(false);
        }
        // (The second of two about the same one looks when the first is through: it finds none.)
        let _one = self.discards.lock();
        let mut l = self.list.lock();
        let Some(g) = l.iter_mut().find(|g| g.info.gid == gid) else { return Ok(false) };
        let (db, xid) = (g.info.db, g.info.xid);
        let Some(s) = g.shut.as_mut() else { return Ok(false) };
        if !superuser {
            return Err(Error::new(code::INSUFFICIENT_PRIVILEGE, "permission denied to finish prepared transaction")
                .detail("It can't be read, nor can its owner be told for certain.")
                .hint("Must be superuser."));
        }
        s.discard = true;
        drop(l);
        let opened = open(db);
        let mut l = self.list.lock();
        let Some(g) = l.iter_mut().find(|g| g.info.gid == gid && g.info.xid == xid) else {
            // (Whether the database is open now, or shut for another one it can't read.)
            return Ok(true);
        };
        // The opening didn't get to it, or could read it: it stays as it is.
        if let Some(s) = g.shut.as_mut() {
            s.discard = false;
        }
        opened.map(|()| false)
    }

    pub(super) fn discarding(&self, gid: &str) -> bool {
        self.list.lock().iter().any(|g| g.info.gid == gid && g.shut.as_ref().is_some_and(|s| s.discard))
    }

    /// Database `db`, shut, was dropped: its prepared transactions are rolled back with it, and those nobody knows are.
    pub fn dropped(&self, db: u32, xids: &super::xids::Xids) {
        let gone: Vec<Gxact> = self.list.lock().extract_if(.., |g| g.info.db == db && (g.shut.is_some() || g.unsure)).collect();
        let ended: Vec<(u32, Txn)> = self.ended.lock().extract_if(.., |t| t.0 == db).collect();
        let ids = gone.iter().flat_map(|g| std::iter::once(g.info.xid).chain(g.shut.iter().flat_map(|s| s.subs.iter().copied())));
        xids.finish_all(ids, false);
        // (With their locks.)
        drop((gone, ended));
    }

    /// pg_prepared_xact(): the prepared ones, in the registry's order.
    pub fn list(&self) -> Vec<Info> {
        self.list.lock().iter().filter(|g| g.valid).map(|g| g.info.clone()).collect()
    }

    /// Database `db` was opened with its prepared transactions: their strong locks on shared objects
    /// are held in the others too.
    pub fn hold_shared(&self, db: &Database, locks: &Arc<super::sharedlocks::SharedLocks>) {
        for g in self.list.lock().iter_mut().filter(|g| g.info.db == db.oid) {
            // (One that has them since before a failed sync closed the database never let them go: `recovered`.)
            if let Some(t) = g.txn.as_mut().filter(|t| t.shared_holds.is_empty()) {
                crate::engine::hold_at(|| format!("prepared shared {}", db.name));
                t.shared_holds = locks.recovered(db, db.locks.held_by(t.id).into_iter());
            }
        }
    }

    /// The prepared transactions of database `db`; `ddl`: only those that made or changed
    /// objects.
    pub fn gids(&self, db: u32, ddl: bool) -> Vec<String> {
        let l = self.list.lock();
        let mut out: Vec<String> = (l.iter())
            .filter(|g| g.info.db == db && (!ddl || g.txn.as_ref().is_none_or(|t| t.changed_catalog().is_some())))
            .map(|g| g.info.gid.clone())
            .collect();
        out.sort();
        out
    }

    /// How many prepared transactions database `db` has (CountOtherDBBackends'
    /// nprepared).
    pub fn in_database(&self, db: u32) -> usize {
        self.list.lock().iter().filter(|g| g.info.db == db).count()
    }

    /// Whether something of database `db` is held until it is open again: a transaction that is or may be prepared, or one an
    /// opening found not to be, which failed before everybody could see that (`opened`, then `settled`).
    pub fn waits_for(&self, db: u32) -> bool {
        self.in_database(db) > 0 || self.ended.lock().iter().any(|t| t.0 == db)
    }

    /// The writes in [start, end) of database `db`'s prepared transactions, by xid.
    pub fn writes_in(&self, db: u32, start: &[u8], end: &[u8]) -> Result<Vec<(u64, BTreeMap<Vec<u8>, Option<Bytes>>)>> {
        let l = self.list.lock();
        let mut out = Vec::new();
        for g in l.iter().filter(|g| g.info.db == db) {
            if let Some(t) = &g.txn {
                let w = t.writes_in(start, end)?;
                if !w.is_empty() {
                    out.push((g.info.xid, w));
                }
            }
        }
        Ok(out)
    }

    /// The server stops: the prepared transactions go from memory (their state records stay).
    pub fn clear(&self) {
        let gone = std::mem::take(&mut *self.list.lock());
        let ended = std::mem::take(&mut *self.ended.lock());
        drop((gone, ended));
    }
}

/// Little-endian length-prefixed encoding of a state record.
#[derive(Default)]
pub struct Enc(pub Vec<u8>);

impl Enc {
    pub fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    pub fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub fn bytes(&mut self, b: &[u8]) {
        self.u64(b.len() as u64);
        self.0.extend_from_slice(b);
    }
    pub fn opt_bytes(&mut self, b: Option<&[u8]>) {
        match b {
            Some(b) => {
                self.u8(1);
                self.bytes(b);
            }
            None => self.u8(0),
        }
    }
}

pub struct Dec<'a> {
    b: &'a [u8],
    at: usize,
}

fn corrupt() -> Error {
    internal("corrupt prepared transaction state")
}

impl<'a> Dec<'a> {
    pub fn new(b: &'a [u8]) -> Dec<'a> {
        Dec { b, at: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(n).ok_or_else(corrupt)?;
        let s = self.b.get(self.at..end).ok_or_else(corrupt)?;
        self.at = end;
        Ok(s)
    }
    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    pub fn bytes(&mut self) -> Result<&'a [u8]> {
        let n = self.u64()? as usize;
        self.take(n)
    }
    pub fn opt_bytes(&mut self) -> Result<Option<&'a [u8]>> {
        Ok(match self.u8()? {
            0 => None,
            _ => Some(self.bytes()?),
        })
    }
    /// Whether it read all of the record.
    pub fn done(&self) -> bool {
        self.at >= self.b.len()
    }
    pub fn str(&mut self) -> Result<String> {
        String::from_utf8(self.bytes()?.to_vec()).map_err(|_| corrupt())
    }
}

const LEGACY: &[u8] = b"R2PC\x01";
const MAGIC: &[u8] = b"R2PC\x02";

fn invalid_pending(why: &str, db: &str, xid: Option<u64>, gid: Option<&str>) -> Error {
    let mut message = format!("{why} in database {db:?}");
    if let Some(xid) = xid {
        message.push_str(&format!(", xid {xid}"));
    }
    if let Some(gid) = gid.filter(|s| s.len() < GIDSIZE && !s.chars().any(char::is_control)) {
        message.push_str(&format!(", GID {gid:?}"));
    }
    Error::new(code::DATA_CORRUPTED, message)
}

fn header(d: &mut Dec<'_>) -> Result<Info> {
    let witnessed = match d.take(MAGIC.len())? {
        MAGIC => true,
        LEGACY => false,
        _ => return Err(corrupt()),
    };
    let info = Info {
        gid: d.str()?,
        xid: d.u64()?,
        prepared_at: d.u64()? as i64,
        owner: d.u32()?,
        db: d.u32()?,
        witnessed,
    };
    if info.gid.len() >= GIDSIZE || info.xid == 0 || info.xid == u64::MAX {
        return Err(corrupt());
    }
    Ok(info)
}

/// What a state record starts with, behind its header: the isolation level, whether read only, and the subtransactions' ids.
fn begun(d: &mut Dec<'_>) -> Result<(Isolation, bool, Vec<u64>)> {
    header(d)?;
    let iso = Isolation::parse(&d.str()?).ok_or_else(corrupt)?;
    let read_only = d.u8()? != 0;
    let subs: Vec<u64> = (0..d.u64()?).map(|_| d.u64()).collect::<Result<_>>()?;
    Ok((iso, read_only, subs))
}

/// `b` as if the transaction had done nothing: its header, its ids, and nothing else.
pub(super) fn emptied(b: &[u8]) -> Result<Vec<u8>> {
    let mut d = Dec::new(b);
    begun(&mut d)?;
    let mut e = Enc(b[..d.at].to_vec());
    // (No writes, locks, rows, keys; no catalog, no serializable state; no new entry ranges.)
    (0..4).for_each(|_| e.u64(0));
    e.u8(0);
    e.u8(0);
    e.u64(0);
    Ok(e.0)
}

/// How far past the id the server starts with one handed out before can be. (The counter is saved ahead by 1,024, but a save
/// that fails is only logged, and ids go on.)
const IDS_AHEAD: u64 = 1 << 24;

/// The ids of the subtransactions of a prepared transaction, from its state record.
///
/// `next`: the id the server hands out next, as far as it knows. They were handed out after the transaction's own. A number far
/// past that is no id but damage, and taken for one it would move the counter of all databases by as much (`recover_running`).
pub(super) fn sub_ids(info: &Info, b: &[u8], next: u64) -> Result<Vec<u64>> {
    let subs = begun(&mut Dec::new(b))?.2;
    let ids = info.xid + 1..next.max(info.xid).saturating_add(IDS_AHEAD);
    if subs.iter().any(|x| !ids.contains(x)) {
        return Err(corrupt());
    }
    Ok(subs)
}

/// Check both directions at one snapshot before taking any lock, marking
/// an xid running or letting the unlogged-table reset rewrite a record.
pub(super) fn verified_records(db: &Database) -> Result<Vec<(Info, Bytes)>> {
    let ts = db.store.visible_ts();
    let mut pending = BTreeMap::new();
    for row in db.store.scan(PENDING, PENDING_END, ts) {
        let (key, value) = row?;
        let gid = value.get(12..).filter(|s| s.len() < GIDSIZE).and_then(|s| std::str::from_utf8(s).ok());
        let xid = u64::from_be_bytes(key[PENDING.len()..].try_into()
            .map_err(|_| invalid_pending("invalid prepared transaction witness key", &db.name, None, gid))?);
        if gid.is_none() {
            return Err(invalid_pending("invalid prepared transaction witness", &db.name, Some(xid), None));
        }
        pending.insert(xid, (value, false));
    }
    let mut records = Vec::new();
    for row in db.store.scan(PREFIX, PREFIX_END, ts) {
        let (key, value) = row?;
        let info = header(&mut Dec::new(&value))?;
        let invalid = |why| invalid_pending(why, &db.name, Some(info.xid), Some(&info.gid));
        if key.strip_prefix(PREFIX) != Some(info.gid.as_bytes()) {
            return Err(invalid("prepared transaction identifier does not match its key"));
        }
        if info.db != db.oid {
            continue; // Copied from a template database.
        }
        if info.witnessed {
            let Some((found, matched)) = pending.get_mut(&info.xid) else {
                // A stale copy of a finished GID. Its outcome cannot be
                // inferred from the absence of the marker.
                tracing::warn!(database = ?db.name, gid = ?info.gid, xid = info.xid,
                    "ignoring prepared transaction record without a pending witness");
                continue;
            };
            if *matched || *found != info.identity() {
                return Err(invalid("mismatched prepared transaction witness"));
            }
            *matched = true;
        } else {
            tracing::warn!(database = ?db.name, gid = ?info.gid, xid = info.xid,
                "legacy prepared transaction has no witness. Verify its outcome before finishing it");
        }
        records.push((info, value));
    }
    // A witness can also be from the template. An unmatched local one
    // means we cannot restore its transaction's locks, so refuse to open.
    for (xid, (value, matched)) in pending {
        if !matched && value.starts_with(&db.oid.to_le_bytes()) {
            let gid = std::str::from_utf8(&value[12..]).ok();
            return Err(invalid_pending("orphan prepared transaction witness", &db.name, Some(xid), gid));
        }
    }
    Ok(records)
}

/// State record `b` without the writes whose keys `drop` picks (None: it has none), the rest
/// as it was. After a crash, unlogged relations are reset before prepared transactions are
/// recovered, and their writes to those relations go with the relations' contents, as in
/// PostgreSQL: COMMIT PREPARED then finds nothing of them to apply.
pub fn without_writes(b: &[u8], drop: impl Fn(&[u8]) -> bool) -> Result<Option<Vec<u8>>> {
    let mut d = Dec::new(b);
    header(&mut d)?;
    d.str()?;
    d.u8()?;
    for _ in 0..d.u64()? {
        d.u64()?;
    }
    let head = d.at;
    let n = d.u64()?;
    let mut kept = Vec::new();
    for _ in 0..n {
        let k = d.bytes()?;
        let v = d.opt_bytes()?;
        if !drop(k) {
            kept.push((k, v));
        }
    }
    if kept.len() as u64 == n {
        return Ok(None);
    }
    let mut e = Enc(b[..head].to_vec());
    e.u64(kept.len() as u64);
    for (k, v) in kept {
        e.bytes(k);
        e.opt_bytes(v);
    }
    e.0.extend_from_slice(&b[d.at..]);
    Ok(Some(e.0))
}

/// Past every key (a key's first bytes are its relation's oid).
const ALL_END: &[u8] = &[0xff; 16];

impl crate::txn::TxnState {
    /// Whether this is a prepared transaction.
    pub fn is_prepared(&self) -> bool {
        self.prepared
    }

    /// It exported snapshots (XactHasExportedSnapshots).
    pub fn has_exported_snapshots(&self) -> bool {
        self.exported
    }

    /// COMMIT PREPARED: its state record goes in the commit of its writes.
    pub(crate) fn remove_state_record(&mut self, info: &Info) {
        for (key, value) in info.removals() {
            self.record(key, value, false);
        }
    }

    /// The checks a commit makes that a prepared transaction's commit mustn't fail on, run
    /// as PREPARE does: PreCommit_CheckForSerializationFailure, and REPEATABLE READ /
    /// SERIALIZABLE's check that no write of it was overtaken by a concurrent commit.
    pub fn prepare_checks(&mut self) -> Result<()> {
        // (A table's rewrite, `storage::rewrite`, goes in with a commit of this process alone.)
        self.rewrite = None;
        // (Compact locks are recorded and moved as the rest: `expand_compact_locks`.)
        self.expand_compact_locks();
        if self.sxact
            && let Err(e) = self.db.ssi.pre_commit(self.id)
        {
            self.ssi_finish(false, 0);
            return Err(e);
        }
        if self.isolation.txn_snapshot() {
            for k in self.writes_in(&[], ALL_END)?.keys().filter(|k| k.as_slice() != super::CATALOG_KEY && !crate::storage::rdel::is_marker(k)) {
                if self.db.overtaken(&self.db.store, k, self.conflict_since(k))? {
                    return Err(Error::new(
                        code::SERIALIZATION_FAILURE,
                        "could not serialize access due to concurrent update",
                    ));
                }
            }
        }
        // Its catalog changes go in with others' committed since (`catmerge`), or it fails here,
        // where the client can run it again. (COMMIT PREPARED still fails on a change committed
        // after this to something it changed under no lock: a function replaced, ALTER ROLE.)
        if let (Some(base), Some(mine)) = (&self.catalog_base_cat, &self.catalog) {
            let cur = self.db.latest_catalog();
            if cur.version != base.version {
                super::catmerge::merge(base, mine, &cur)?;
            }
        }
        if !self.est_undo.is_empty() {
            let mut writes = Vec::new();
            crate::exec::sizing::estkeep::take_rewrites(&self.db, &self.catalog(), &self.est_undo, &mut writes);
            for (key, value) in writes {
                self.record(key, value, false);
            }
        }
        // (Its sequences' new files, current once COMMIT PREPARED writes them.)
        for (key, value) in self.seq_records() {
            self.record(key, value, false);
        }
        if let Some(new) = self.seq_new.get_mut() {
            new.prepared = new.files.keys().copied().collect();
        }
        // (What it left in versions' xmax, kept as its WAL records are at PREPARE.)
        self.flush_state();
        Ok(())
    }

    /// The transaction ids of its subtransactions (they end as it does).
    fn sub_xids(&self) -> Vec<u64> {
        self.sub_committed
            .iter()
            .copied()
            .chain(self.savepoints.iter().flat_map(|sp| sp.committed.iter().copied().chain([sp.xid])))
            .filter(|&x| x != 0)
            .collect()
    }

    /// They end as a failed transaction's do; the rest of it stays.
    fn ids_failed(&mut self) {
        self.finish_xid(false);
    }

    /// It ends without them: they run on.
    fn leave_ids(&mut self) {
        self.xid = 0;
        self.sub_committed.clear();
        for sp in &mut self.savepoints {
            sp.xid = 0;
            sp.committed.clear();
        }
    }

    /// The state record of this transaction prepared as `info` (EndPrepare's state file).
    pub fn prepared_record(&self, info: &Info) -> Result<Vec<u8>> {
        let mut e = Enc::default();
        e.0.extend_from_slice(MAGIC);
        e.bytes(info.gid.as_bytes());
        e.u64(info.xid);
        e.u64(info.prepared_at as u64);
        e.u32(info.owner);
        e.u32(info.db);
        e.bytes(self.isolation.name().as_bytes());
        e.u8(self.read_only as u8);
        let subs = self.sub_xids();
        e.u64(subs.len() as u64);
        subs.iter().for_each(|x| e.u64(*x));
        // (Its spilled writes too.)
        let all = self.writes_in(&[], ALL_END)?;
        let writes: Vec<_> = all.iter().filter(|(k, _)| k.as_slice() != super::CATALOG_KEY).collect();
        e.u64(writes.len() as u64);
        for (k, v) in writes {
            e.bytes(k);
            e.opt_bytes(v.as_deref());
        }
        let held: Vec<_> = self.locks_held.keys().filter(|(k, _)| !(old_build() && super::locks::is_shared_object(k.as_slice()))).collect();
        e.u64(held.len() as u64);
        for (k, m) in held {
            e.bytes(k);
            e.u8(*m as u8);
        }
        let rows = self.db.locks.rows_of(self.id);
        e.u64(rows.len() as u64);
        for (row, mode, modifies) in rows {
            e.bytes(&row);
            e.u8(mode as u8);
            e.u8(modifies as u8);
        }
        let keys = self.db.locks.key_holders_of(self.id);
        e.u64(keys.len() as u64);
        for (k, xid) in keys {
            e.bytes(&k);
            e.u64(xid);
        }
        let json = |v: &serde_json::Map<String, serde_json::Value>| {
            serde_json::to_vec(v).map_err(|e| internal(e.to_string()))
        };
        match (&self.catalog_base_cat, &self.catalog) {
            (Some(base), Some(mine)) if all.contains_key(super::CATALOG_KEY) => {
                e.u8(1);
                e.bytes(&json(&persist::header_fields(base)?)?);
                e.bytes(&json(&persist::header_fields(mine)?)?);
                let changes = persist::record_changes(base, mine)?;
                e.u64(changes.len() as u64);
                for (tag, oid, v) in changes {
                    e.u8(tag);
                    e.u32(oid);
                    e.opt_bytes(v.as_deref());
                }
            }
            _ => e.u8(0),
        }
        let mut predicates = None;
        match self.sxact.then(|| self.db.ssi.prepared_state(self.id)).flatten() {
            Some(p) => {
                e.u8(1);
                e.u64(p.locks.len() as u64);
                for (rel, page, tuple) in &p.locks {
                    e.u32(*rel);
                    e.opt_bytes(page.map(u32::to_le_bytes).as_ref().map(|b| &b[..]));
                    e.opt_bytes(tuple.map(u16::to_le_bytes).as_ref().map(|b| &b[..]));
                }
                e.u64(p.writes.len() as u64);
                for (rel, key) in &p.writes {
                    e.u32(*rel);
                    e.bytes(key);
                }
                predicates = Some(p);
            }
            None => e.u8(0),
        }
        // The indexes it gave new entry ranges, which snapshots older than its COMMIT
        // PREPARED can't read (`IndexSince`): after a restart too. (Last: a record from before
        // they were kept ends before them.)
        let fresh = self.ddl_reads.as_ref().map_or(&[][..], |d| &d.fresh[..]);
        e.u64(fresh.len() as u64);
        fresh.iter().for_each(|&(oid, _)| e.u32(oid));
        // The records its catalog changes started from, so that a conflict with what others
        // commit is one after a restart too. (Likewise last.)
        if let (Some(base), Some(mine)) = (&self.catalog_base_cat, &self.catalog)
            && all.contains_key(super::CATALOG_KEY)
        {
            let was = persist::record_changes(mine, base)?;
            e.u64(was.len() as u64);
            for (tag, oid, v) in was {
                e.u8(tag);
                e.u32(oid);
                e.opt_bytes(v.as_deref());
            }
        }
        // The rest of what SSI knows of it, for after a restart. (Last too.)
        if let Some(p) = predicates {
            e.u64(p.versions.len() as u64);
            for (rel, key, ts) in &p.versions {
                e.u32(*rel);
                e.bytes(key);
                e.u64(*ts);
            }
            e.u64(p.entries.len() as u64);
            for (index, key) in &p.entries {
                e.u32(*index);
                e.bytes(key);
            }
            e.u64(p.ranges.len() as u64);
            for (index, lo, hi) in &p.ranges {
                e.u32(*index);
                e.bytes(lo);
                e.bytes(hi);
            }
            e.u64(p.added_to.len() as u64);
            p.added_to.iter().for_each(|i| e.u32(*i));
        }
        Ok(e.0)
    }

    /// PostPrepare: the transaction belongs to no session any more. Its locks move to its
    /// own dummy backend, its snapshot goes (a prepared transaction holds none), and its
    /// commit later skips the checks `prepare_checks` made.
    pub fn detach_prepared(&mut self) {
        // Release the preparing backend's database list. The finishing
        // backend supplies its own settings.
        self.commit_delay = Default::default();
        self.prepared = true;
        // (Its changes aren't the session's to read any more.)
        self.undo_own_versions(None);
        if let Some(new) = self.seq_new.get_mut() {
            new.files.clear();
            new.undo.clear();
        }
        self.db.locks.transfer(self.id, self.id);
        self.shared_holds.iter().for_each(super::sharedlocks::SharedHold::prepared);
        self.fast_slot = std::sync::OnceLock::from(None);
        self.lock_peer = None;
        if self.sxact {
            self.db.ssi.detach(self.id);
        }
        self._pin = None;
        self.xmin = None;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.limits = Default::default();
        self.deadline = None;
        self.lo_descs.clear();
        drop(std::mem::take(&mut self.journal));
        // (Of what DDL that read the newest rows left, only its new indexes matter now, for
        // COMMIT PREPARED: it runs no statement, its commit checks nothing, and the pins of
        // its rewrites' read times would hold back garbage collection.)
        if let Some(d) = self.ddl_reads.take()
            && !d.fresh.is_empty()
        {
            self.ddl_reads = Some(Box::new(super::DdlReads { fresh: d.fresh, ..Default::default() }));
        }
    }
}

/// What a commit takes from a prepared transaction and its state record doesn't have as it
/// was (`TxnState::kept_prepared`).
pub struct Kept {
    catalog: Option<Arc<crate::catalog::Catalog>>,
    base: Option<u64>,
    base_cat: Option<Arc<crate::catalog::Catalog>>,
    fresh: Vec<(u32, usize)>,
    log: Option<Box<crate::repl::log::TxnLog>>,
}

impl super::TxnState {
    /// Before COMMIT PREPARED: what `restore_prepared` needs should it be refused.
    pub fn kept_prepared(&self) -> Kept {
        Kept {
            catalog: self.catalog.clone(),
            base: self.catalog_base,
            base_cat: self.catalog_base_cat.clone(),
            fresh: self.ddl_reads.as_ref().map_or_else(Vec::new, |d| d.fresh.clone()),
            log: self.log.clone(),
        }
    }

    /// After a commit of this prepared transaction that is known not to be in the WAL: what
    /// the commit took is put back, the writes read from its state record `b`. Its ids are
    /// still running and its locks held.
    pub fn restore_prepared(&mut self, kept: Kept, b: &[u8]) -> Result<()> {
        let mut d = Dec::new(b);
        header(&mut d)?;
        d.str()?;
        d.u8()?;
        for _ in 0..d.u64()? {
            d.u64()?;
        }
        self.runs = None;
        self.writes = Default::default();
        self.journal = Default::default();
        self.buf_bytes = 0;
        for _ in 0..d.u64()? {
            let k = d.bytes()?.to_vec();
            self.record(k, d.opt_bytes()?.map(Bytes::copy_from_slice), false);
            self.maybe_spill()?;
        }
        if kept.catalog.is_some() {
            self.record(super::CATALOG_KEY.to_vec(), Some(Bytes::new()), false);
        }
        (self.catalog, self.catalog_base, self.catalog_base_cat) = (kept.catalog, kept.base, kept.base_cat);
        if !kept.fresh.is_empty() {
            self.ddl_reads = Some(Box::new(super::DdlReads { fresh: kept.fresh, ..Default::default() }));
        }
        self.log = kept.log;
        Ok(())
    }
}

/// RecoverPreparedTransactions: the prepared transaction state record `b` describes, made
/// again on `db` (just opened, before any session): its id running, its writes and catalog
/// changes buffered, its locks and predicate locks held by its dummy backend.
/// The state has already passed the paired checks in `verified_records`.
pub(super) fn recover(db: &Arc<Database>, info: &Info, b: &[u8]) -> Result<Txn> {
    let mut d = Dec::new(b);
    let (iso, read_only, subs) = begun(&mut d)?;
    let mut t = db.begin(iso, read_only, Arc::new(AtomicBool::new(false)));
    t._pin = None;
    t.xid = info.xid;
    t.prepared = true;
    t.wrote = true;
    db.xids().recover_running(info.xid, &subs);
    t.sub_committed = subs;
    let cat = db.catalog();
    let mut class_entries = Vec::new();
    for _ in 0..d.u64()? {
        let k = d.bytes()?.to_vec();
        let v = d.opt_bytes()?.map(Bytes::copy_from_slice);
        // (A row of a table with a unique index by a made operator class.)
        if v.is_some()
            && !cat.opclasses.is_empty()
            && let Some((table, [0, 0, 0, 0, _, ..])) = k.split_first_chunk().map(|(t, rest)| (u32::from_be_bytes(*t), rest))
        {
            class_entries.extend(cat.class_unique_indexes(table).map(|ix| super::locks::excl_entry_key(ix, &k)));
        }
        if let Some(oid) = k.strip_prefix(super::SEQ_PREFIX) {
            t.seq_new.get_mut().get_or_insert_default().prepared.extend(oid.try_into().map(u32::from_be_bytes));
        }
        t.record(k, v, false);
    }
    let id = t.id;
    let none = AtomicBool::new(false);
    let nowait = Waits::new(WaitPolicy::NoWait, &none);
    for _ in 0..d.u64()? {
        let k = d.bytes()?.to_vec();
        let mode = LockMode::from_number(d.u8()? as i32).ok_or_else(corrupt)?;
        db.locks.acquire(&k, id, id, mode, &nowait, &String::new)?;
        let k = super::LockKey::from_vec(k);
        t.lock_journal.push((k.clone(), mode));
        t.locks_held.insert((k, mode), 0);
    }
    db.locks.hold_xact_lock(id, id, id, info.xid);
    t.xact_locks.push(id);
    for _ in 0..d.u64()? {
        let row = d.bytes()?.to_vec();
        let mode = match d.u8()? {
            0 => RowLockMode::KeyShare,
            1 => RowLockMode::Share,
            2 => RowLockMode::NoKeyUpdate,
            _ => RowLockMode::Update,
        };
        let modifies = d.u8()? != 0;
        db.locks.restore_row(&row, id, id, mode, modifies);
        t.row_locks.push((row, 0));
    }
    for _ in 0..d.u64()? {
        let k = d.bytes()?.to_vec();
        let xid = d.u64()?;
        db.locks.set_key_holder(&k, id, super::locks::KeyHolder { holder: id, xid, token: None, row: None, stored: None, row_key: None });
    }
    // (A build that checked those indexes by the values alone took no lock for their entries.)
    for k in class_entries {
        let k = super::LockKey::from_vec(k);
        if !t.locks_held.contains_key(&(k.clone(), LockMode::Exclusive)) {
            db.locks.acquire(k.as_slice(), id, id, LockMode::Exclusive, &nowait, &String::new)?;
            t.lock_journal.push((k.clone(), LockMode::Exclusive));
            t.locks_held.insert((k, LockMode::Exclusive), 0);
        }
    }
    // Its rows' entries in exclusion constraints, which others' checks wait for. (They saw none after a
    // restart: a conflicting row went in.)
    let entries: Vec<super::LockKey> = t.locks_held.keys().map(|(k, _)| k.clone()).filter(|k| super::locks::excl_entry_of(k.as_slice()).is_some()).collect();
    for k in entries {
        let Some((con, row)) = super::locks::excl_entry_of(k.as_slice()) else { continue };
        if let Some((_, Some(stored))) = t.get_latest(row)? {
            let kh = super::locks::KeyHolder { holder: id, xid: info.xid, token: None, row: None, stored: Some(stored), row_key: Some(row.to_vec()) };
            db.locks.add_excl_entry(con, k.as_slice(), row, id, kh);
        }
    }
    db.locks.transfer(id, id);
    let mut ddl = None;
    if d.u8()? != 0 {
        let map = |b: &[u8]| -> Result<serde_json::Map<String, serde_json::Value>> {
            serde_json::from_slice(b).map_err(|_| corrupt())
        };
        let hb = map(d.bytes()?)?;
        let hm = map(d.bytes()?)?;
        ddl = Some((hb, hm, catalog_records(&mut d)?));
    }
    let mut predicates = None;
    if d.u8()? != 0 {
        let mut locks = Vec::new();
        for _ in 0..d.u64()? {
            let rel = d.u32()?;
            let page = d.opt_bytes()?.map(|b| u32::from_le_bytes(b.try_into().unwrap_or([0; 4])));
            let tuple = d.opt_bytes()?.map(|b| u16::from_le_bytes(b.try_into().unwrap_or([0; 2])));
            locks.push((rel, page, tuple));
        }
        let mut writes = Vec::new();
        for _ in 0..d.u64()? {
            let rel = d.u32()?;
            writes.push((rel, d.bytes()?.to_vec()));
        }
        if iso == Isolation::Serializable {
            predicates = Some(super::ssi::Prepared { locks, writes, ..Default::default() });
        }
    }
    if !d.done() {
        let fresh: Vec<(u32, usize)> = (0..d.u64()?).map(|_| Ok((d.u32()?, 0))).collect::<Result<_>>()?;
        if !fresh.is_empty() {
            t.ddl_reads = Some(Box::new(super::DdlReads { fresh, ..Default::default() }));
        }
    }
    if let Some((hb, hm, changes)) = ddl {
        let was = if d.done() { None } else { Some(catalog_records(&mut d)?) };
        let (mut base, mut mine) = super::catmerge::recovered(&db.catalog(), &hb, &hm, changes, was)?;
        base.freeze();
        mine.bump();
        mine.freeze();
        if !old_build() {
            t.needs_roles = mine.roles_since(&base).into_iter().filter(|r| base.roles.contains_key(r) || !mine.roles.contains_key(r)).collect();
        }
        t.catalog_base = Some(base.version);
        t.catalog_base_cat = Some(Arc::new(base));
        t.catalog = Some(Arc::new(mine));
        t.record(super::CATALOG_KEY.to_vec(), Some(Bytes::new()), false);
    }
    if let Some(mut p) = predicates {
        if !d.done() {
            p.versions = (0..d.u64()?).map(|_| Ok((d.u32()?, d.bytes()?.to_vec(), d.u64()?))).collect::<Result<_>>()?;
            p.entries = (0..d.u64()?).map(|_| Ok((d.u32()?, d.bytes()?.to_vec()))).collect::<Result<_>>()?;
            p.ranges = (0..d.u64()?).map(|_| Ok((d.u32()?, d.bytes()?.to_vec(), d.bytes()?.to_vec()))).collect::<Result<_>>()?;
            p.added_to = (0..d.u64()?).map(|_| d.u32()).collect::<Result<_>>()?;
        }
        t.sxact = true;
        t.si_locks = p.locks.clone();
        db.ssi.recover_prepared(id, info.xid, t.read_only, p);
    }
    // (The roles it refers to: locked by the build that prepared it, or by one without these locks.)
    if !old_build() {
        let lo = crate::largeobj::roles_written(&t)?;
        t.needs_roles.extend(lo.into_iter().filter(|r| *r >= crate::catalog::FIRST_USER_OID));
    }
    for r in t.needs_roles.clone() {
        let k = super::LockKey::from_vec(super::locks::object_key(0, crate::catalog::shdepend::ROLE, r, 0));
        if !t.locks_held.contains_key(&(k.clone(), LockMode::AccessShare))
            && db.locks.acquire(k.as_slice(), id, id, LockMode::AccessShare, &nowait, &String::new).is_ok_and(|got| got)
        {
            t.lock_journal.push((k.clone(), LockMode::AccessShare));
            t.locks_held.insert((k, LockMode::AccessShare), 0);
        }
    }
    db.locks.transfer(id, id);
    Ok(t)
}

#[cfg(not(test))]
const fn old_build() -> bool {
    false
}

/// Tests: whether to write and read state records as a build without locks on roles does.
#[cfg(test)]
fn old_build() -> bool {
    tests::OLD_BUILD.get()
}

/// Catalog records of a state record: (tag, oid, the record or None).
#[allow(clippy::type_complexity)]
fn catalog_records(d: &mut Dec<'_>) -> Result<Vec<(u8, u32, Option<Bytes>)>> {
    (0..d.u64()?).map(|_| Ok((d.u8()?, d.u32()?, d.opt_bytes()?.map(Bytes::copy_from_slice)))).collect()
}

/// The database whose next ROLLBACK PREPARED of one that can't be read fails to sync, for tests.
#[cfg(test)]
pub(super) static FAIL_DISCARD: Mutex<String> = Mutex::new(String::new());

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Engine, EngineOptions};
    use crate::session::Session;
    use crate::types::Value;

    thread_local! {
        pub static OLD_BUILD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// Transactions prepared by a build without locks on roles: found at a start they get them, and one
    /// whose role that build dropped is refused.
    #[test]
    fn an_older_builds_references_to_roles_are_locked_or_refused() {
        const REFS: [&str; 7] = [
            "SELECT lo_create(77); ALTER LARGE OBJECT 77 OWNER TO ",
            "SELECT lo_create(77); GRANT SELECT ON LARGE OBJECT 77 TO ",
            "ALTER TABLE t OWNER TO ",
            "GRANT SELECT ON t TO ",
            "CREATE SCHEMA s1 AUTHORIZATION ",
            "ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO ",
            "CREATE POLICY p ON t TO ",
        ];
        let on = |dir: &std::path::Path, old: bool, f: &dyn Fn(&mut Session)| {
            OLD_BUILD.set(old);
            let e = open(dir);
            let mut s = connect(&e, 1);
            f(&mut s);
            drop(s);
            e.shutdown();
            OLD_BUILD.set(false);
        };
        for (sql, gone) in REFS.iter().flat_map(|sql| [(sql, false), (sql, true)]) {
            let dir = tempfile::tempdir().unwrap();
            on(dir.path(), true, &|s| {
                s.query("CREATE TABLE t (i int); CREATE ROLE r").unwrap();
                s.query(&format!("BEGIN; {sql}r; PREPARE TRANSACTION 'p'")).unwrap();
            });
            // (Started again, that build has nothing that holds the DROP off.)
            if gone {
                on(dir.path(), true, &|s| _ = s.query("DROP ROLE r").unwrap());
            }
            on(dir.path(), false, &|s| {
                s.query("SET lock_timeout = '100ms'").unwrap();
                if gone {
                    assert_eq!(code_of(s, "COMMIT PREPARED 'p'"), "40001", "{sql}");
                    assert_eq!(code_of(s, "ROLLBACK PREPARED 'p'"), "", "{sql}");
                } else {
                    assert_eq!(code_of(s, "DROP ROLE r"), "55P03", "{sql}");
                    assert_eq!(code_of(s, "COMMIT PREPARED 'p'"), "", "{sql}");
                    assert_eq!(code_of(s, "DROP ROLE r"), "2BP01", "{sql}");
                }
            });
        }
    }

    /// `hold_for_test` is one for all tests of the process: a test's would undo another's. Who uses it has this.
    static HOLDS_USED: Mutex<()> = Mutex::new(());

    fn open(dir: &std::path::Path) -> Arc<Engine> {
        let settings = vec![("wal_level".into(), "logical".into())];
        Engine::open(EngineOptions { data_dir: dir.into(), max_prepared_transactions: 5, settings, ..Default::default() }).unwrap()
    }

    fn connect(e: &Arc<Engine>, pid: i32) -> Session {
        e.connect(pid, "postgres", "postgres", "t").unwrap()
    }

    /// The last statement's first column, comma-separated.
    fn get(s: &mut Session, sql: &str) -> String {
        let r = s.query(sql).unwrap_or_else(|e| panic!("{sql}: {} {}", e.code, e.message));
        let show = |v: &Value| match v {
            Value::Text(t) => t.to_string(),
            v => v.as_i64().map_or_else(|| format!("{v:?}"), |i| i.to_string()),
        };
        r.last().map_or_else(String::new, |r| r.rows.iter().map(|r| show(&r[0])).collect::<Vec<_>>().join(","))
    }

    fn code_of(s: &mut Session, sql: &str) -> &'static str {
        s.query(sql).err().map_or("", |e| e.code)
    }

    const SETUP: &str = "CREATE TABLE t (i int PRIMARY KEY, v text); INSERT INTO t VALUES (1, 'a'); CREATE SEQUENCE s;
        CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 1'; CREATE ROLE r";
    const PREPARE: &str = "BEGIN; INSERT INTO t VALUES (2, 'b'); UPDATE t SET v = 'c' WHERE i = 1; CREATE TABLE n (i int);
        ALTER SEQUENCE s RESTART 50; SELECT nextval('s'); PREPARE TRANSACTION 'p'";

    /// 'p' is prepared and holds what it held: others don't see its rows, nor get past its locks.
    fn assert_prepared(s: &mut Session, at: &str) {
        assert_eq!(get(s, "SELECT gid FROM pg_prepared_xacts"), "p", "{at}");
        assert_eq!(get(s, "SELECT v FROM t ORDER BY i"), "a", "{at}");
        assert_eq!(get(s, "SELECT last_value FROM s"), "1", "{at}");
        assert_eq!(code_of(s, "SELECT * FROM n"), "42P01", "{at}");
        s.query("SET lock_timeout = 30").unwrap();
        for held in ["UPDATE t SET v = 'x' WHERE i = 1", "INSERT INTO t VALUES (2, 'x')", "SELECT nextval('s')", "ALTER TABLE t ADD x int"] {
            assert_eq!(code_of(s, held), "55P03", "{at}: {held}");
        }
        s.query("RESET lock_timeout").unwrap();
        assert_eq!(code_of(s, "BEGIN; INSERT INTO t VALUES (3, 'x'); PREPARE TRANSACTION 'p'"), "42710", "{at}");
    }

    /// Refused at each step before its record is in the WAL, spilled or not, COMMIT PREPARED
    /// leaves the transaction as it was: finished either way, at once or after a restart.
    #[test]
    fn a_refused_commit_prepared_stays_prepared() {
        for spill in [false, true] {
            let steps: &[&'static str] = match spill {
                false => &["start", "catalog", "check", "checked", "append"],
                true => &["start", "runs", "catalog", "check", "checked"],
            };
            let run = |step: &'static str, finish: &str, restart: bool| {
                let at = format!("{step}, {finish}, spill {spill}, restart {restart}");
                let dir = tempfile::tempdir().unwrap();
                let mut e = open(dir.path());
                let mut s = connect(&e, 1);
                s.query(SETUP).unwrap();
                s.query(PREPARE).unwrap();
                assert_prepared(&mut s, &at);
                crate::storage::REFUSE_AT.set(step);
                let err = s.query("COMMIT PREPARED 'p'").unwrap_err();
                assert_eq!(crate::storage::REFUSE_AT.get(), "", "{at}: the step wasn't reached");
                assert!(err.message.contains("refused at"), "{at}: {}", err.message);
                assert!(err.hint.as_deref().is_some_and(|h| h.contains("still prepared")), "{at}");
                assert_prepared(&mut s, &at);
                if restart {
                    drop(s);
                    e.shutdown();
                    e = open(dir.path());
                    s = connect(&e, 1);
                    assert_prepared(&mut s, &at);
                }
                s.query(&format!("{finish} PREPARED 'p'")).unwrap();
                let (rows, next) = if finish == "COMMIT" { ("c,b", "51") } else { ("a", "1") };
                assert_eq!(get(&mut s, "SELECT v FROM t ORDER BY i"), rows, "{at}");
                assert_eq!(get(&mut s, "SELECT nextval('s')"), next, "{at}");
                assert_eq!(code_of(&mut s, "SELECT * FROM n").is_empty(), finish == "COMMIT", "{at}");
                assert_eq!(get(&mut s, "SELECT count(*) FROM pg_prepared_xacts; SELECT count(*) FROM pg_locks WHERE NOT fastpath AND pid IS NULL"), "0", "{at}");
                s.query("UPDATE t SET v = 'z' WHERE i = 1; INSERT INTO t VALUES (9, 'z')").unwrap();
                drop(s);
                e.shutdown();
            };
            let all = || {
                for &step in steps {
                    for (finish, restart) in [("COMMIT", false), ("ROLLBACK", false), ("COMMIT", true), ("ROLLBACK", true)] {
                        run(step, finish, restart);
                    }
                }
            };
            if spill { crate::storage::with_txn_spill_bytes(1, all) } else { all() }
        }
    }

    /// What another session committed over the same catalog row can't be merged: every try is
    /// refused, also after a restart, the rows are kept, and the other's change stays.
    #[test]
    fn a_catalog_conflict_leaves_the_transaction_prepared() {
        for (mine, theirs, check, want) in [
            ("CREATE OR REPLACE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 2'", "CREATE OR REPLACE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 3'", "SELECT f()", "3"),
            ("ALTER ROLE r SET work_mem = '1MB'", "ALTER ROLE r SET work_mem = '2MB'", "SELECT rolconfig[1] FROM pg_roles WHERE rolname = 'r'", "work_mem=2MB"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut e = open(dir.path());
            let mut s = connect(&e, 1);
            s.query(SETUP).unwrap();
            s.query(&format!("BEGIN; INSERT INTO t VALUES (2, 'b'); {mine}; PREPARE TRANSACTION 'p'")).unwrap();
            s.query(theirs).unwrap();
            for round in 0..4 {
                let err = s.query("COMMIT PREPARED 'p'").unwrap_err();
                assert_eq!(err.code, "40001", "{mine}, try {round}");
                assert!(err.hint.as_deref().is_some_and(|h| h.contains("ROLLBACK PREPARED")), "{mine}");
                assert_eq!(get(&mut s, "SELECT gid FROM pg_prepared_xacts"), "p", "{mine}, try {round}");
                assert_eq!(get(&mut s, "SELECT i FROM t"), "1", "{mine}, try {round}");
                assert_eq!(get(&mut s, check), want, "{mine}, try {round}");
                if round == 1 {
                    drop(s);
                    e.shutdown();
                    e = open(dir.path());
                    s = connect(&e, 1);
                }
            }
            s.query("ROLLBACK PREPARED 'p'").unwrap();
            assert_eq!(get(&mut s, check), want);
            s.query("INSERT INTO t VALUES (2, 'again')").unwrap();
            drop(s);
            e.shutdown();
        }
    }

    /// Whether a commit whose sync failed is in the WAL only recovery knows: the server stops,
    /// and the transaction is then committed or prepared, whole.
    #[test]
    fn a_failed_sync_leaves_the_outcome_to_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let mut s = connect(&e, 1);
        s.query(SETUP).unwrap();
        s.query(PREPARE).unwrap();
        s.state.db.store.fail_next_wal_sync();
        let err = s.query("COMMIT PREPARED 'p'").unwrap_err();
        assert_eq!(err.severity, crate::error::Severity::Fatal);
        assert!(err.hint.as_deref().is_none_or(|h| !h.contains("still prepared")), "{:?}", err.hint);
        assert!(s.query("ROLLBACK PREPARED 'p'").is_err());
        drop(s);
        e.shutdown();
        drop(e);
        let e = open(dir.path());
        let mut s = connect(&e, 1);
        match get(&mut s, "SELECT count(*) FROM pg_prepared_xacts").as_str() {
            "1" => assert_prepared(&mut s, "after recovery"),
            _ => assert_eq!(get(&mut s, "SELECT v FROM t ORDER BY i"), "c,b"),
        }
        drop(s);
        e.shutdown();
    }

    /// A failed sync closes the database, and the next login opens it again: with a prepared transaction, which held the
    /// closed one, nobody could log in to finish it until the server was started again. It is there all the while, for the
    /// other databases too: listed, running, its locks on roles held, also against who waited for one before.
    #[test]
    fn a_database_closed_by_a_failed_sync_opens_again_with_what_is_prepared() {
        use crate::engine::hold_for_test;
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let _holds = HOLDS_USED.lock();
        let mut o = connect(&e, 1);
        o.query("CREATE DATABASE failed").unwrap();
        let login = |pid: i32| e.connect(pid, "failed", "postgres", "t").unwrap_or_else(|e| panic!("login {pid}: {} {}", e.code, e.message));
        let mut s = login(2);
        s.query(SETUP).unwrap();
        s.query("CREATE TABLE other (i int); CREATE ROLE q").unwrap();
        s.query(&PREPARE.replace("PREPARE TRANSACTION", "ALTER TABLE n OWNER TO r; DROP ROLE q; PREPARE TRANSACTION")).unwrap();
        o.query("SET lock_timeout = '50ms'").unwrap();
        let xid = "SELECT transaction::text || pg_xact_status(transaction::text::xid8) FROM pg_prepared_xacts";
        let was = get(&mut o, xid);
        assert!(was.ends_with("in progress"), "{was}");
        let (tell, told) = std::sync::mpsc::channel();
        let engine = e.clone();
        std::thread::spawn(move || tell.send(code_of(&mut connect(&engine, 3), "DROP ROLE r")));
        while get(&mut o, "SELECT count(*) FROM pg_locks WHERE NOT granted") == "0" {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let held = |o: &mut Session, at: &str| {
            assert_eq!(get(o, "SELECT gid FROM pg_prepared_xacts"), "p", "{at}");
            assert_eq!(get(o, xid), was, "{at}");
            for role in ["r", "q"] {
                assert_eq!(code_of(o, &format!("DROP ROLE {role}")), "55P03", "{at}: {role}");
            }
            assert!(told.try_recv().is_err(), "{at}: who waited for the lock goes on");
        };
        held(&mut o, "before");
        for round in 0..2 {
            hold_for_test(Some("reopen prepared"));
            s.state.db.store.fail_next_wal_sync();
            assert_eq!(s.query("INSERT INTO other VALUES (1)").unwrap_err().severity, crate::error::Severity::Fatal);
            held(&mut o, "closed");
            drop(s);
            held(&mut o, "closed, nobody there");
            // (Who was let go before the others can see the new instance would get the role's lock now.)
            hold_for_test(Some("opened failed"));
            let tp = o.state.db.twophase();
            let opened = std::thread::spawn(move || {
                until("recovered", || tp.list.lock()[0].before.is_some());
                std::thread::sleep(std::time::Duration::from_millis(200));
                hold_for_test(None);
            });
            s = login(4 + round);
            opened.join().unwrap();
            held(&mut o, "open again");
            assert_prepared(&mut s, "open again");
        }
        s.query("COMMIT PREPARED 'p'").unwrap();
        assert_eq!(get(&mut s, "SELECT v FROM t ORDER BY i"), "c,b");
        assert_eq!(told.recv_timeout(std::time::Duration::from_secs(20)), Ok("2BP01"));
        assert_eq!(get(&mut o, "SELECT count(*) FROM pg_roles WHERE rolname IN ('r', 'q')"), "1");
        let left = "SELECT count(*) FROM pg_locks WHERE NOT fastpath AND pid IS NULL";
        assert_eq!((get(&mut s, left), get(&mut o, left)), ("0".into(), "0".into()));
        drop((s, o));
        e.shutdown();
    }

    /// Wait for `what`. (Not for a number of threads held: one let go counts until it notices.)
    fn until(what: &str, mut is: impl FnMut() -> bool) {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !is() {
            assert!(std::time::Instant::now() < end, "never: {what}");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// The database of `s` is closed by a failed sync, and `s` is gone.
    fn fail(mut s: Session) {
        // (The engine doesn't open it again before the test is ready for it.)
        crate::engine::hold_for_test(Some("reopen prepared"));
        s.state.db.store.fail_next_wal_sync();
        s.query("CREATE TABLE z ()").unwrap_err();
    }

    /// What to do with database `db`, closed so (`fail`), while who opens it again has let others in but isn't through itself.
    fn while_opening_again<R>(e: &Arc<Engine>, db: &str, f: impl FnOnce() -> R) -> R {
        use crate::engine::hold_for_test;
        std::thread::scope(|t| {
            hold_for_test(Some(&format!("published {db}")));
            let first = t.spawn(|| e.connect(90, db, "postgres", "t").map(drop).map_err(|e| e.message.clone()));
            until("open again", || e.open_to_others(db));
            let r = f();
            hold_for_test(None);
            first.join().unwrap().unwrap();
            r
        })
    }

    /// A prepared DROP ROLE is committed by who logs in before the opening is through: the role's lock holds until then, or
    /// another database's ALTER TABLE .. OWNER TO gives a table to a role that is no more (rv-a375-5). `through`: the same
    /// once the opening is.
    #[test]
    fn a_prepared_drop_role_keeps_its_lock_while_its_database_opens_again() {
        use crate::engine::hold_for_test;
        let _holds = HOLDS_USED.lock();
        for through in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let e = open(dir.path());
            let mut o = connect(&e, 1);
            for sql in ["CREATE DATABASE gives", "CREATE ROLE q", "CREATE TABLE x (i int)", "SET lock_timeout = '100ms'"] {
                o.query(sql).unwrap();
            }
            let mut s = e.connect(2, "gives", "postgres", "t").unwrap();
            s.query("BEGIN; DROP ROLE q; PREPARE TRANSACTION 'p'").unwrap();
            fail(s);
            let (engine, (tell, told)) = (e.clone(), std::sync::mpsc::channel());
            let commit = || {
                // (The commit stops where it is about to be written, and the opening goes on past the old instance's end.)
                hold_for_test(Some("published gives|shared catalog commit"));
                std::thread::spawn(move || tell.send(code_of(&mut engine.connect(3, "gives", "postgres", "t").unwrap(), "COMMIT PREPARED 'p'")));
                until("claimed", || o.state.db.twophase().list.lock()[0].txn.is_none());
                hold_for_test(Some("shared catalog commit"));
                std::thread::sleep(std::time::Duration::from_millis(200));
                let during = code_of(&mut o, "ALTER TABLE x OWNER TO q");
                hold_for_test(None);
                during
            };
            let during = if through {
                hold_for_test(None);
                drop(e.connect(90, "gives", "postgres", "t").unwrap());
                commit()
            } else {
                while_opening_again(&e, "gives", commit)
            };
            assert_eq!((during, told.recv().unwrap()), ("55P03", ""), "after the opening: {through}");
            assert_eq!(code_of(&mut o, "ALTER TABLE x OWNER TO q"), "42704");
            assert_eq!(get(&mut o, "SELECT relowner::regrole::text FROM pg_class WHERE relname = 'x'"), "postgres");
            drop(o);
            e.shutdown();
        }
    }

    /// Transactions of the new instance spill where the prepared one's old writes were: these are gone before (rv-a375-5: they
    /// went after, with the files of somebody who then couldn't commit).
    #[test]
    fn what_spills_as_a_database_opens_again_is_its_own() {
        let _holds = HOLDS_USED.lock();
        // (`own`: the prepared one's own end is what failed to sync, and recovery finds that it did end.)
        [false, true].into_iter().for_each(spills_beside);
    }

    fn spills_beside(own: bool) {
        let dir = tempfile::tempdir().unwrap();
        let e = crate::storage::with_txn_spill_bytes(4096, || open(dir.path()));
        connect(&e, 1).query("CREATE DATABASE spills").unwrap();
        let mut s = e.connect(2, "spills", "postgres", "t").unwrap();
        s.query("CREATE TABLE a (i int, t text)").unwrap();
        s.query("BEGIN; INSERT INTO a SELECT g, repeat('p', 50) FROM generate_series(1, 3000) g; PREPARE TRANSACTION 'p'").unwrap();
        let old = s.state.db.twophase().list.lock()[0].txn.as_ref().unwrap().id;
        if own {
            crate::engine::hold_for_test(Some("reopen prepared"));
            s.state.db.store.fail_next_wal_sync();
            s.query("ROLLBACK PREPARED 'p'").unwrap_err();
            drop(s);
        } else {
            fail(s);
        }
        let mut all = while_opening_again(&e, "spills", || {
            let mut all: Vec<Session> = Vec::new();
            while all.last().is_none_or(|s| s.state.db.next_txn.load(std::sync::atomic::Ordering::Relaxed) <= old) {
                let n = all.len();
                let mut s = e.connect(10 + n as i32, "spills", "postgres", "t").unwrap();
                s.query(&format!("BEGIN; CREATE TABLE b{n} AS SELECT g AS i, repeat('b', 50) AS t FROM generate_series(1, 3000) g")).unwrap();
                all.push(s);
            }
            all
        });
        for (n, s) in all.iter_mut().enumerate() {
            assert_eq!(code_of(s, "COMMIT"), "", "session {n}, own {own}");
            assert_eq!(get(s, &format!("SELECT count(*) FROM b{n}")), "3000");
        }
        assert_eq!(code_of(&mut all[0], "COMMIT PREPARED 'p'"), if own { "42704" } else { "" });
        assert_eq!(get(&mut all[0], "SELECT count(*) FROM a"), if own { "0" } else { "3000" });
        drop(all);
        e.shutdown();
    }

    /// The other databases go on, and `p` stays taken there until the database that knows whether it is prepared is open again.
    /// Another one prepared there (`q`) doesn't keep it from that, and holds in the others what it held. (This test and the
    /// next three are a364's.)
    #[test]
    fn an_identifier_is_taken_until_recovery_knows() {
        for finish in ["PREPARE TRANSACTION", "COMMIT PREPARED", "ROLLBACK PREPARED"] {
            let dir = tempfile::tempdir().unwrap();
            let e = open(dir.path());
            let mut s = connect(&e, 1);
            s.query(SETUP).unwrap();
            s.query("CREATE DATABASE two").unwrap();
            let mut two = e.connect(2, "two", "postgres", "t").unwrap();
            s.query("BEGIN; INSERT INTO t VALUES (7, 'q'); ALTER ROLE r SET work_mem = '1MB'; PREPARE TRANSACTION 'q'").unwrap();
            two.query("SET lock_timeout = 30").unwrap();
            s.query("BEGIN; INSERT INTO t VALUES (2, 'b')").unwrap();
            if finish != "PREPARE TRANSACTION" {
                s.query("PREPARE TRANSACTION 'p'").unwrap();
            }
            s.state.db.store.fail_next_wal_sync();
            let err = s.query(&format!("{finish} 'p'")).unwrap_err();
            assert_eq!(err.severity, crate::error::Severity::Fatal, "{finish}");
            let again = "BEGIN; CREATE TABLE IF NOT EXISTS u (i int); PREPARE TRANSACTION 'p'";
            assert_eq!(code_of(&mut two, again), "42710", "{finish}");
            assert_eq!(code_of(&mut two, "DROP ROLE r"), "55P03", "{finish}");
            drop(s);
            let mut s = connect(&e, 3);
            assert_eq!(code_of(&mut two, "DROP ROLE r"), "55P03", "{finish}");
            s.query("SET lock_timeout = 30").unwrap();
            assert_eq!(code_of(&mut s, "INSERT INTO t VALUES (7, 'x')"), "55P03", "{finish}");
            s.query("COMMIT PREPARED 'q'").unwrap();
            s.query("DELETE FROM t WHERE i = 7").unwrap();
            let left = get(&mut s, "SELECT count(*) FROM pg_prepared_xacts");
            assert_eq!(code_of(&mut two, again), if left == "1" { "42710" } else { "" }, "{finish}");
            if left == "1" {
                s.query("COMMIT PREPARED 'p'").unwrap();
                assert_eq!(get(&mut s, "SELECT v FROM t ORDER BY i"), "a,b", "{finish}");
            } else {
                two.query("ROLLBACK PREPARED 'p'").unwrap();
            }
            assert_eq!(code_of(&mut two, again), "", "{finish}");
            two.query("DROP ROLE r").unwrap();
            drop((s, two));
            e.shutdown();
        }
    }

    /// A cluster with databases `two` and `three`, a session on `two`, and one on `postgres` whose `finish` of 'p', which did
    /// `change`, failed to sync: nobody knows whether 'p' is prepared. The files of `postgres` as they were before `finish`:
    /// `write_back` once it has stopped, and what `finish` wrote never got to the disk. (`HOLDS_USED` is the caller's: the
    /// engine doesn't open the database before `known`.)
    fn uncertain(dir: &std::path::Path, finish: &str, change: &str) -> (Arc<Engine>, Session, Session, Files) {
        let e = open(dir);
        let mut s = connect(&e, 1);
        for sql in [SETUP, "CREATE TABLE tq (i int)", "CREATE ROLE r2", "CREATE DATABASE two", "CREATE DATABASE three"] {
            s.query(sql).unwrap();
        }
        let mut two = e.connect(2, "two", "postgres", "t").unwrap();
        two.query("SET lock_timeout = 30; CREATE TABLE u (i int)").unwrap();
        s.query("BEGIN; INSERT INTO tq VALUES (7); ALTER ROLE r2 SET work_mem = '1MB'; PREPARE TRANSACTION 'q'").unwrap();
        s.query(&format!("BEGIN; INSERT INTO t VALUES (2, 'b'); {change}")).unwrap();
        if finish != "PREPARE TRANSACTION" {
            s.query("PREPARE TRANSACTION 'p'").unwrap();
        }
        s.query("SET lock_timeout = 30").unwrap();
        let before = files(&dir.join("base").join(s.state.db.oid.to_string()));
        crate::engine::hold_for_test(Some("reopen prepared"));
        s.state.db.store.fail_next_wal_sync();
        assert!(s.query(&format!("{finish} 'p'")).is_err(), "{finish}, {change}");
        (e, s, two, before)
    }

    /// The engine finds out about 'p' now, nobody connecting to its database.
    fn known(two: &Session, db: u32) {
        crate::engine::hold_for_test(None);
        let tp = two.state.db.twophase();
        until("found out", || !tp.unsettled(db) && tp.ended.lock().is_empty());
    }

    type Files = Vec<(std::path::PathBuf, Vec<u8>)>;

    fn files(dir: &std::path::Path) -> Files {
        let of = |f: std::fs::DirEntry| if f.path().is_dir() { files(&f.path()) } else { vec![(f.path(), std::fs::read(f.path()).unwrap())] };
        std::fs::read_dir(dir).unwrap().flat_map(|f| of(f.unwrap())).collect()
    }

    fn write_back(dir: &std::path::Path, before: &Files) {
        let mut changed = 0;
        for (path, now) in files(dir) {
            match before.iter().find(|f| f.0 == path) {
                Some((_, was)) if *was != now => {
                    changed += 1;
                    std::fs::write(&path, was).unwrap();
                }
                Some(_) => {}
                None => panic!("{path:?} is new"),
            }
        }
        assert_eq!(changed, 1, "the WAL alone");
    }

    fn prepared(s: &mut Session, gid: &str) -> bool {
        get(s, &format!("SELECT count(*) FROM pg_prepared_xacts WHERE gid = '{gid}'")) == "1"
    }

    /// What finishes 'p', and whether its record never got to the disk.
    const FINISHES: [(&str, bool); 6] = [
        ("PREPARE TRANSACTION", false),
        ("COMMIT PREPARED", false),
        ("ROLLBACK PREPARED", false),
        ("PREPARE TRANSACTION", true),
        ("COMMIT PREPARED", true),
        ("ROLLBACK PREPARED", true),
    ];

    /// What a transaction holds on a role it holds while nobody knows whether it is prepared. Nobody has to connect to its
    /// database for others to get the role, or to see who has it.
    #[test]
    fn a_role_stays_while_what_refers_to_it_is_uncertain() {
        let _holds = HOLDS_USED.lock();
        for (finish, lost) in FINISHES {
            for change in ["ALTER ROLE r SET work_mem = '1MB'", "ALTER TABLE t OWNER TO r", "GRANT SELECT ON t TO r"] {
                let at = format!("{finish}, lost: {lost}, {change}");
                let dir = tempfile::tempdir().unwrap();
                let (e, s, mut two, before) = uncertain(dir.path(), finish, change);
                assert_eq!(code_of(&mut two, "DROP ROLE r"), "55P03", "{at}: its session there");
                let db = s.state.db.oid;
                drop(s);
                assert_eq!(code_of(&mut two, "DROP ROLE r"), "55P03", "{at}: nobody there");
                if lost {
                    write_back(&dir.path().join("base").join(db.to_string()), &before);
                }
                known(&two, db);
                // (`q` is prepared either way, and holds the other.)
                assert_eq!(code_of(&mut two, "DROP ROLE r2"), "55P03", "{at}");
                assert!(prepared(&mut two, "q"), "{at}");
                let p = prepared(&mut two, "p");
                assert_eq!(p, (finish == "PREPARE TRANSACTION") != lost, "{at}");
                assert_eq!(code_of(&mut two, "BEGIN; CREATE TABLE again (i int); PREPARE TRANSACTION 'p'"), if p { "42710" } else { "" }, "{at}");
                if !p {
                    two.query("ROLLBACK PREPARED 'p'").unwrap();
                }
                let refers = !p && finish == "COMMIT PREPARED" && !change.starts_with("ALTER ROLE");
                assert_eq!(code_of(&mut two, "DROP ROLE r"), if p { "55P03" } else if refers { "2BP01" } else { "" }, "{at}");
                let mut s = connect(&e, 4);
                if !p {
                    let rows = if finish == "COMMIT PREPARED" { "2" } else { "1" };
                    assert_eq!(get(&mut s, "SELECT count(*) FROM t"), rows, "{at}: its own row");
                }
                if p {
                    s.query("COMMIT PREPARED 'p'").unwrap();
                    assert_eq!(get(&mut s, "SELECT count(*) FROM t"), "2", "{at}");
                    assert_eq!(get(&mut s, "SELECT count(*) FROM pg_roles WHERE rolname = 'r'"), "1", "{at}");
                }
                s.query("COMMIT PREPARED 'q'").unwrap();
                if p || refers {
                    s.query("ALTER TABLE t OWNER TO postgres").unwrap();
                    s.query("DROP OWNED BY r").unwrap();
                    two.query("DROP ROLE r").unwrap_or_else(|e| panic!("{at}: {}", e.message));
                }
                two.query("DROP ROLE r2").unwrap_or_else(|e| panic!("{at}: {}", e.message));
                let locks = "SELECT count(*) FROM pg_locks WHERE pid IS NULL";
                assert_eq!((get(&mut s, locks), get(&mut two, locks)), ("0".into(), "0".into()), "{at}");
                drop((s, two));
                e.shutdown();
            }
        }
    }

    /// The other way about: the transaction nobody knows of drops the role, and others would refer to it.
    #[test]
    fn a_role_perhaps_dropped_is_not_referred_to() {
        let _holds = HOLDS_USED.lock();
        for (finish, lost) in FINISHES {
            let at = format!("{finish}, lost: {lost}");
            let dir = tempfile::tempdir().unwrap();
            let (e, s, mut two, before) = uncertain(dir.path(), finish, "DROP ROLE r");
            assert_eq!(code_of(&mut two, "GRANT SELECT ON u TO r"), "55P03", "{at}: its session there");
            let db = s.state.db.oid;
            drop(s);
            assert_eq!(code_of(&mut two, "GRANT SELECT ON u TO r"), "55P03", "{at}: nobody there");
            if lost {
                write_back(&dir.path().join("base").join(db.to_string()), &before);
            }
            // (Who waits as it is found out. One that is to be let go has the time that opening the database takes on a busy
            // machine, one that isn't may give up before it is.)
            let stays = matches!((finish, lost), ("PREPARE TRANSACTION", false) | ("COMMIT PREPARED" | "ROLLBACK PREPARED", true));
            let (engine, limit) = (e.clone(), if stays { 600 } else { 120_000 });
            let waiter = std::thread::spawn(move || {
                let mut s = engine.connect(7, "two", "postgres", "t").unwrap();
                s.query(&format!("CREATE TABLE w (i int); SET lock_timeout = {limit}")).unwrap();
                code_of(&mut s, "GRANT SELECT ON w TO r")
            });
            while !waiter.is_finished() && get(&mut two, "SELECT count(*) FROM pg_locks WHERE NOT granted AND pid = 7") == "0" {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            known(&two, db);
            let waited = waiter.join().unwrap();
            let got = code_of(&mut two, "GRANT SELECT ON u TO r");
            let p = prepared(&mut two, "p");
            let gone = get(&mut two, "SELECT count(*) FROM pg_roles WHERE rolname = 'r'") == "0";
            assert_eq!((waited, got, p, gone), match (finish, lost) {
                _ if stays => ("55P03", "55P03", true, false),
                ("COMMIT PREPARED", false) => ("42704", "42704", false, true),
                _ => ("", "", false, false),
            }, "{at}");
            if p {
                connect(&e, 4).query("COMMIT PREPARED 'p'").unwrap();
                assert_eq!(code_of(&mut two, "GRANT SELECT ON u TO r"), "42704", "{at}");
            }
            drop(two);
            e.shutdown();
        }
    }

    /// Who waits already for a transaction as nobody knows any more whether it is prepared isn't let through, nor waits on for
    /// one that isn't; and a database with one that may be prepared is dropped if it isn't.
    #[test]
    fn waiting_for_a_transaction_that_becomes_uncertain() {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let mut s = connect(&e, 1);
        for sql in ["CREATE ROLE r", "CREATE DATABASE two"] {
            s.query(sql).unwrap();
        }
        let mut two = e.connect(2, "two", "postgres", "t").unwrap();
        two.query("CREATE TABLE t (i int); BEGIN; GRANT SELECT ON t TO r").unwrap();
        let (tell, told) = std::sync::mpsc::channel();
        let engine = e.clone();
        std::thread::spawn(move || tell.send(code_of(&mut connect(&engine, 3), "DROP ROLE r")));
        while get(&mut s, "SELECT count(*) FROM pg_locks WHERE NOT granted AND pid = 3") == "0" {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        two.state.db.store.fail_next_wal_sync();
        assert!(two.query("PREPARE TRANSACTION 'p'").is_err());
        drop(two);
        // (Nobody connects to it.)
        let tp = s.state.db.twophase();
        until("'p' is found out about", || tp.list().iter().any(|p| p.gid == "p"));
        assert_eq!(code_of(&mut s, "DROP DATABASE two WITH (FORCE)"), "55006");
        assert!(told.try_recv().is_err(), "who waited is let through");
        let mut two = e.connect(5, "two", "postgres", "t").unwrap();
        two.state.db.store.fail_next_wal_sync();
        assert!(two.query("ROLLBACK PREPARED 'p'").is_err());
        drop(two);
        assert_eq!(told.recv_timeout(std::time::Duration::from_secs(20)), Ok(""));
        s.query("DROP DATABASE two").unwrap();
        drop(s);
        e.shutdown();
    }

    /// A database with one that can't be read stays shut, and all it has is known then: one whose own end failed to sync isn't
    /// prepared, and nobody waits for it, nor for the drop of the database (rv-a375-5: its identifier and its role's lock
    /// stayed until the server was started again).
    #[test]
    fn a_database_that_stays_shut_lets_go_of_what_is_not_prepared() {
        for (finish, listed) in [("ROLLBACK PREPARED", "one"), ("COMMIT PREPARED", "one"), ("PREPARE TRANSACTION", "one,x")] {
            let dir = tempfile::tempdir().unwrap();
            let e = open(dir.path());
            let mut o = connect(&e, 1);
            for sql in ["CREATE DATABASE stays_shut", "CREATE ROLE r", "SET lock_timeout = '100ms'"] {
                o.query(sql).unwrap();
            }
            let mut s = e.connect(2, "stays_shut", "postgres", "t").unwrap();
            for sql in ["CREATE TABLE t (i int)", "CREATE TABLE u (i int)", "BEGIN; INSERT INTO t VALUES (1); PREPARE TRANSACTION 'one'", "BEGIN; ALTER TABLE u OWNER TO r"] {
                s.query(sql).unwrap();
            }
            if finish != "PREPARE TRANSACTION" {
                s.query("PREPARE TRANSACTION 'x'").unwrap();
            }
            let store = s.state.db.store.clone();
            let b = store.get(&record_key("one"), store.visible_ts()).unwrap().unwrap();
            store.commit(vec![(record_key("one"), Some(b.slice(..b.len() - 9)))], |_| Ok(())).unwrap();
            store.fail_next_wal_sync();
            s.query(&format!("{finish} 'x'")).unwrap_err();
            let (tp, db) = (o.state.db.twophase(), s.state.db.oid);
            drop((s, store));
            until("shut", || tp.why_shut(db).is_some());
            assert_eq!(get(&mut o, "SELECT string_agg(gid, ',' ORDER BY gid) FROM pg_prepared_xacts"), listed, "{finish}");
            let again = "BEGIN; CREATE TABLE u (i int); PREPARE TRANSACTION 'x'";
            if listed == "one" {
                assert_eq!((code_of(&mut o, again), code_of(&mut o, "ROLLBACK PREPARED 'x'")), ("", ""), "{finish}");
            } else {
                assert_eq!(code_of(&mut o, again), "42710", "{finish}");
            }
            let from = std::time::Instant::now();
            o.query("DROP DATABASE stays_shut").unwrap();
            assert!(from.elapsed() < std::time::Duration::from_secs(3), "{finish}: {:?}", from.elapsed());
            assert_eq!((code_of(&mut o, again), code_of(&mut o, "ROLLBACK PREPARED 'x'")), ("", ""), "{finish}");
            assert_eq!(code_of(&mut o, "DROP ROLE r"), "", "{finish}");
            assert_eq!(get(&mut o, "SELECT (SELECT count(*) FROM pg_prepared_xacts) + (SELECT count(*) FROM pg_locks WHERE pid IS NULL)"), "0", "{finish}");
            drop(o);
            e.shutdown();
        }
    }

    /// A session's commit_delay counts the transactions of every open database when it commits. What a transaction that goes back
    /// to the registry kept of that kept them all: the one its failed sync stopped wasn't opened again, nor another's
    /// (rv-a375-8b).
    #[test]
    fn a_commit_delay_keeps_no_database_from_opening_again() {
        for finish in ["PREPARE TRANSACTION", "COMMIT PREPARED", "ROLLBACK PREPARED"] {
            let dir = tempfile::tempdir().unwrap();
            let e = open(dir.path());
            let mut o = connect(&e, 1);
            for sql in ["CREATE DATABASE delays", "CREATE ROLE r"] {
                o.query(sql).unwrap();
            }
            let mut s = e.connect(2, "delays", "postgres", "t").unwrap();
            s.query("SET commit_delay = 10; CREATE TABLE u (i int); BEGIN; ALTER TABLE u OWNER TO r").unwrap();
            if finish != "PREPARE TRANSACTION" {
                s.query("PREPARE TRANSACTION 'p'").unwrap();
            }
            s.state.db.store.fail_next_wal_sync();
            s.query(&format!("{finish} 'p'")).unwrap_err();
            let (tp, db) = (o.state.db.twophase(), s.state.db.oid);
            drop(s);
            until(finish, || !tp.waits_for(db) || !tp.unsettled(db) && e.open_to_others("delays"));
            drop(e.connect(3, "delays", "postgres", "t").unwrap());
            drop(o);
            e.shutdown();
        }
        // A refused one goes back too; then another database's sync fails.
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let mut o = connect(&e, 1);
        for sql in ["CREATE DATABASE refuses", "CREATE DATABASE stops"] {
            o.query(sql).unwrap();
        }
        let mut b = e.connect(3, "stops", "postgres", "t").unwrap();
        let mut a = e.connect(2, "refuses", "postgres", "t").unwrap();
        let f = |n: u32| format!("CREATE OR REPLACE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT {n}'");
        a.query(&format!("SET commit_delay = 10; {}; BEGIN; {}; PREPARE TRANSACTION 'p'", f(1), f(2))).unwrap();
        a.query(&f(3)).unwrap();
        assert_eq!(code_of(&mut a, "COMMIT PREPARED 'p'"), "40001");
        b.state.db.store.fail_next_wal_sync();
        b.query("CREATE TABLE z ()").unwrap_err();
        drop(b);
        until("open again", || e.connect(4, "stops", "postgres", "t").is_ok());
        a.query("ROLLBACK PREPARED 'p'").unwrap();
        drop((a, o));
        e.shutdown();
    }

    /// An opening finds that a transaction isn't prepared, and fails before anybody is let in: what the transaction held goes
    /// with the next one, which nobody has to ask for (rv-a375-8b: its role's lock stayed until somebody logged in there).
    #[test]
    fn what_a_failed_opening_found_out_is_settled_by_the_next() {
        use crate::engine::FAIL_OPENINGS;
        let _holds = HOLDS_USED.lock();
        for finish in ["COMMIT PREPARED", "ROLLBACK PREPARED"] {
            let dir = tempfile::tempdir().unwrap();
            let e = open(dir.path());
            let mut o = connect(&e, 1);
            for sql in ["CREATE DATABASE finds_out", "CREATE ROLE r", "SET lock_timeout = '100ms'"] {
                o.query(sql).unwrap();
            }
            let mut s = e.connect(2, "finds_out", "postgres", "t").unwrap();
            s.query("CREATE TABLE u (i int); BEGIN; GRANT SELECT ON u TO r; PREPARE TRANSACTION 'p'").unwrap();
            *FAIL_OPENINGS.lock() = ("finds_out".into(), 0);
            s.state.db.store.fail_next_wal_sync();
            s.query(&format!("{finish} 'p'")).unwrap_err();
            let (tp, db) = (o.state.db.twophase(), s.state.db.oid);
            drop(s);
            until("an opening failed", || FAIL_OPENINGS.lock().1 >= 2);
            assert_eq!(code_of(&mut o, "DROP ROLE r"), "55P03", "{finish}: whether r is in use isn't for others to see yet");
            *FAIL_OPENINGS.lock() = (String::new(), 0);
            until(finish, || !tp.waits_for(db));
            assert_eq!(code_of(&mut o, "DROP ROLE r"), if finish == "COMMIT PREPARED" { "2BP01" } else { "" }, "{finish}");
            drop(o);
            e.shutdown();
        }
    }

    /// ROLLBACK PREPARED of one that can't be read fails to sync, but is in the WAL: the next opening doesn't find it, and it is
    /// gone from the list (rv-a375-8b: it kept its identifier, and the database from being dropped, and couldn't be finished).
    #[test]
    fn an_unreadable_ones_rollback_that_fails_to_sync_is_found_out() {
        let dir = one_unreadable(&[]);
        let e = open(dir.path());
        let mut o = connect(&e, 1);
        *FAIL_DISCARD.lock() = "meet".into();
        assert_ne!(code_of(&mut o, "ROLLBACK PREPARED 'one'"), "");
        until("known", || {
            let _ = o.query("ROLLBACK PREPARED 'one'");
            get(&mut o, "SELECT string_agg(gid, ',') FROM pg_prepared_xacts") == "whole"
        });
        o.query("BEGIN; CREATE TABLE z (i int); PREPARE TRANSACTION 'one'").unwrap();
        o.query("ROLLBACK PREPARED 'one'").unwrap();
        e.connect(5, "meet", "postgres", "t").unwrap().query("ROLLBACK PREPARED 'whole'").unwrap();
        o.query("DROP DATABASE meet").unwrap();
        drop(o);
        e.shutdown();
    }

    /// Openings that fail by another failed sync are tried again by who tried the first, not by one more each (rv-a375-5: 4,697
    /// threads in 45 s).
    #[test]
    fn openings_that_fail_to_sync_too_are_one_threads() {
        use crate::engine::FAIL_OPENINGS;
        let _holds = HOLDS_USED.lock();
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let mut o = connect(&e, 1);
        o.query("CREATE DATABASE fails_again").unwrap();
        let mut s = e.connect(2, "fails_again", "postgres", "t").unwrap();
        s.query("CREATE TABLE t (i int); BEGIN; INSERT INTO t VALUES (1); PREPARE TRANSACTION 'p'").unwrap();
        *FAIL_OPENINGS.lock() = ("fails_again".into(), 0);
        s.state.db.store.fail_next_wal_sync();
        s.query("CREATE TABLE z ()").unwrap_err();
        drop(s);
        until("tried again and again", || FAIL_OPENINGS.lock().1 >= 40);
        // (They sleep 5 ms between: one makes at most 100 in half a second, one more each time would make thousands.)
        let from = FAIL_OPENINGS.lock().1;
        std::thread::sleep(std::time::Duration::from_millis(500));
        let more = FAIL_OPENINGS.lock().1 - from;
        assert!(more <= 110, "{more} openings in half a second");
        FAIL_OPENINGS.lock().0.clear();
        until("open again", || e.open_to_others("fails_again"));
        assert_eq!(get(&mut o, "SELECT gid FROM pg_prepared_xacts"), "p");
        drop(o);
        e.shutdown();
    }

    /// What makes and what drops an object of a kind (`{n}`: a number of its own; `{a|b}`: the one for even numbers, the other
    /// for odd), over what `SETUP` has.
    const KINDS: &[(&str, &str)] = &[
        ("CREATE TABLE a{n} (i int PRIMARY KEY, j int DEFAULT 3 CHECK (j > 0), g int GENERATED ALWAYS AS IDENTITY); CREATE TRIGGER t{n} BEFORE INSERT ON a{n} FOR EACH ROW EXECUTE FUNCTION tf()", "DROP TABLE a{n}"),
        ("CREATE TRIGGER t{n} AFTER INSERT ON x{n} FOR EACH ROW EXECUTE FUNCTION tf()", "DROP TRIGGER t{n} ON x{n}"),
        ("CREATE RULE r{n} AS ON UPDATE TO x{n} DO ALSO NOTHING", "DROP RULE r{n} ON x{n}"),
        ("CREATE TABLE b{n} (i int); CREATE TABLE b1{n} () INHERITS (b{n})", "DROP TABLE b{n} CASCADE"),
        ("DROP TABLE y{n}; ANALYZE x{n}; CREATE TABLE hd{n} (i int); CREATE TRIGGER t BEFORE INSERT ON hd{n} FOR EACH ROW EXECUTE FUNCTION tf(); DROP TRIGGER t ON hd{n}", "DROP TABLE hd{n}; CREATE TABLE y{n} () INHERITS (x{n})"),
        ("CREATE TABLE c{n} (i int, k text) PARTITION BY RANGE (i); CREATE TABLE c1{n} PARTITION OF c{n} FOR VALUES FROM (0) TO (9); CREATE INDEX ON c{n} (i)", "DROP TABLE c{n}"),
        ("CREATE STATISTICS st{n} ON a, b FROM x{n}; ANALYZE x{n}", "DROP STATISTICS st{n}"),
        ("CREATE VIEW v{n} AS SELECT * FROM x{n}; CREATE MATERIALIZED VIEW m{n} AS SELECT 1 AS a", "DROP VIEW v{n}; DROP MATERIALIZED VIEW m{n}"),
        ("CREATE SEQUENCE sq{n}", "DROP SEQUENCE sq{n}"),
        ("CREATE INDEX i{n} ON x{n} (a)", "DROP INDEX i{n}"),
        ("CREATE SCHEMA sc{n}", "DROP SCHEMA sc{n}"),
        ("CREATE DOMAIN d{n} AS int CHECK (VALUE > 0); CREATE TYPE k{n} AS (a int, d d{n})", "DROP TYPE k{n}; DROP DOMAIN d{n}"),
        ("CREATE TYPE e{n} AS ENUM ('a', 'b')", "DROP TYPE e{n}"),
        ("CREATE TYPE g{n} AS RANGE (subtype = float8, multirange_type_name = other.mg{n})", "DROP TYPE g{n}"),
        ("CREATE TYPE _h{n} AS ENUM ('a'); CREATE TYPE h{n} AS ENUM ('a')", "DROP TYPE h{n}; DROP TYPE _h{n}"),
        ("CREATE TYPE u{n}; CREATE FUNCTION uin{n}(cstring) RETURNS u{n} LANGUAGE internal IMMUTABLE STRICT AS 'textin'; CREATE FUNCTION uout{n}(u{n}) RETURNS cstring LANGUAGE internal IMMUTABLE STRICT AS 'textout'; CREATE TYPE u{n} (INPUT = uin{n}, OUTPUT = uout{n}, LIKE = text)", "DROP TYPE u{n} CASCADE"),
        ("CREATE FUNCTION f{n}(int, int) RETURNS bool LANGUAGE sql IMMUTABLE AS 'SELECT $1 < $2'; CREATE OPERATOR <<<{+|-}| (LEFTARG = int, RIGHTARG = int, FUNCTION = f{n})", "DROP OPERATOR <<<{+|-}| (int, int); DROP FUNCTION f{n}(int, int)"),
        ("CREATE OPERATOR FAMILY of{n} USING btree; CREATE OPERATOR CLASS oc{n} FOR TYPE int4 USING btree FAMILY of{n} AS OPERATOR 1 <, OPERATOR 3 =, FUNCTION 1 btint4cmp(int4, int4)", "DROP OPERATOR FAMILY of{n} USING btree CASCADE"),
        ("ALTER OPERATOR FAMILY integer_ops USING btree DROP OPERATOR {1|5} (int4, int2)", "ALTER OPERATOR FAMILY integer_ops USING btree ADD OPERATOR {1 <|5 >} (int4, int2)"),
        ("CREATE CAST (rowt{0|1} AS text) WITH FUNCTION asrow{0|1}(rowt{0|1})", "DROP CAST (rowt{0|1} AS text)"),
        ("CREATE TRANSFORM FOR rowt{0|1} LANGUAGE sql (FROM SQL WITH FUNCTION prsd_lextype(internal))", "DROP TRANSFORM FOR rowt{0|1} LANGUAGE sql"),
        ("CREATE ACCESS METHOD am{n} TYPE TABLE HANDLER heap_tableam_handler; CREATE TABLE amt{n} (i int) USING am{n}", "DROP TABLE amt{n}; DROP ACCESS METHOD am{n}"),
        ("CREATE CONVERSION cv{n} FOR 'LATIN1' TO 'UTF8' FROM iso8859_1_to_utf8", "DROP CONVERSION cv{n}"),
        ("CREATE LANGUAGE la{n} HANDLER plpgsql_call_handler", "DROP LANGUAGE la{n}"),
        ("CREATE FOREIGN DATA WRAPPER fd{n}; CREATE SERVER sv{n} FOREIGN DATA WRAPPER fd{n}; CREATE USER MAPPING FOR CURRENT_USER SERVER sv{n}; CREATE FOREIGN TABLE ft{n} (i int) SERVER sv{n}", "DROP FOREIGN DATA WRAPPER fd{n} CASCADE"),
        ("CREATE TEXT SEARCH TEMPLATE tt{n} (LEXIZE = dsimple_lexize); CREATE TEXT SEARCH DICTIONARY td{n} (TEMPLATE = tt{n}); CREATE TEXT SEARCH PARSER tp{n} (START = prsd_start, GETTOKEN = prsd_nexttoken, END = prsd_end, LEXTYPES = prsd_lextype); CREATE TEXT SEARCH CONFIGURATION tc{n} (PARSER = tp{n})", "DROP TEXT SEARCH CONFIGURATION tc{n}; DROP TEXT SEARCH PARSER tp{n}; DROP TEXT SEARCH DICTIONARY td{n}; DROP TEXT SEARCH TEMPLATE tt{n}"),
        ("CREATE COLLATION co{n} FROM \"C\"", "DROP COLLATION co{n}"),
        ("CREATE POLICY po{n} ON x{n} USING (true)", "DROP POLICY po{n} ON x{n}"),
        ("CREATE PUBLICATION pu{n} FOR TABLE x{n}", "DROP PUBLICATION pu{n}"),
        ("CREATE SUBSCRIPTION su{n} CONNECTION 'dbname=none' PUBLICATION p WITH (connect = false, slot_name = NONE, enabled = false, create_slot = false)", "DROP SUBSCRIPTION su{n}"),
        ("CREATE EVENT TRIGGER et{n} ON sql_drop WHEN TAG IN ('DROP AGGREGATE') EXECUTE FUNCTION ef()", "DROP EVENT TRIGGER et{n}"),
        ("COMMENT ON TABLE x{n} IS 'x'", "COMMENT ON TABLE x{n} IS NULL"),
        ("CREATE ROLE ro{n}", "DROP ROLE ro{n}"),
        ("CREATE EXTENSION {hstore|citext}", "DROP EXTENSION {hstore|citext}"),
        ("ALTER FUNCTION pg_catalog.{lower|upper}(text) OWNER TO r", "ALTER FUNCTION pg_catalog.{lower|upper}(text) OWNER TO postgres"),
        ("CREATE TABLE sp{n} (i int) TABLESPACE spare", "DROP TABLE sp{n}"),
        ("ALTER TABLESPACE {one|two} OWNER TO r", "ALTER TABLESPACE {one|two} OWNER TO postgres"),
        ("GRANT SELECT ON x{n} TO r; ALTER TABLE x{n} ALTER a TYPE bigint", "REVOKE SELECT ON x{n} FROM r; ALTER TABLE x{n} ALTER a TYPE int"),
    ];

    /// Records no statement in a transaction block writes.
    const NOT_IN_A_BLOCK: &[(&str, &str)] = &[
        ("min_mxids", "VACUUM's"),
        ("sub_rels", "a subscription worker's, and CREATE SUBSCRIPTION's with a connection"),
        ("unbuilt_indexes", "an upgrade's"),
        ("bpchar_legacy_keys", "an upgrade's"),
        ("partition_old_order", "an upgrade's"),
        ("ts_removed", "a built-in text search object's DROP, refused"),
    ];

    /// Sets that are only ever put into, and why. Who writes the code that takes an entry out removes the set here, and
    /// gives `KINDS` a statement that does it.
    const FOR_GOOD: &[(&str, &str)] = &[
        ("opmembers_removed", "a built-in family member dropped is gone: ADD makes a new one, with an oid of its own"),
        ("class_has_rules", "relhasrules stays when the last rule is dropped, and nothing here clears it since"),
    ];

    /// Statement `sql` for number `n`.
    fn numbered(sql: &str, n: usize) -> String {
        let mut out = String::new();
        let mut rest = sql;
        while let Some((before, after)) = rest.split_once('{') {
            let (what, after) = after.split_once('}').unwrap();
            out += before;
            match what.split_once('|') {
                Some((even, odd)) => out += if n % 2 == 0 { even } else { odd },
                None => out += &n.to_string(),
            }
            rest = after;
        }
        out + rest
    }

    /// A prepared CREATE and a prepared DROP of an object of every kind, all at once in one database: after a stop, or a crash,
    /// the server starts, others' DDL goes on, and each finishes either way as if nothing had been. Every kind of catalog
    /// record is written by one of them (`persist::tag_names`): a new one needs its line in `KINDS`. (A record in one of the
    /// catalog's sets, `class_has_triggers`, is a key without a value: read as JSON, it kept the server from starting.)
    #[test]
    fn a_prepared_change_of_every_kind_survives_a_restart() {
        let run = |s: &mut Session, sql: &str| {
            for stmt in sql.split("; ") {
                s.query(stmt).unwrap_or_else(|e| panic!("{stmt}: {} {}", e.code, e.message));
            }
        };
        let mut seen: std::collections::BTreeMap<u8, [bool; 2]> = Default::default();
        for (crash, odd) in [(false, 0), (true, 0), (false, 1), (true, 1)] {
            let dir = tempfile::tempdir().unwrap();
            let open = |d: &std::path::Path| Engine::open(EngineOptions { data_dir: d.into(), max_prepared_transactions: 200, settings: vec![("wal_level".into(), "logical".into())], ..Default::default() }).unwrap();
            let e = open(dir.path());
            let mut s = connect(&e, 1);
            run(&mut s, "CREATE ROLE r; CREATE SCHEMA other; CREATE FUNCTION tf() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN new;END'; CREATE FUNCTION ef() RETURNS event_trigger LANGUAGE plpgsql AS 'BEGIN END'");
            run(&mut s, "SET allow_in_place_tablespaces = on; CREATE TABLESPACE one LOCATION ''; CREATE TABLESPACE two LOCATION ''; CREATE TABLESPACE spare LOCATION ''");
            for i in 0..2 {
                run(&mut s, &format!("CREATE TYPE rowt{i} AS (a int); CREATE FUNCTION asrow{i}(rowt{i}) RETURNS text LANGUAGE sql AS 'SELECT 1::text'"));
            }
            for (k, (create, drop)) in KINDS.iter().enumerate() {
                for (n, dropped) in [(2 * k, false), (2 * k + 1, true)] {
                    run(&mut s, &format!("CREATE TABLE x{n} (a int, b int); CREATE TABLE y{n} () INHERITS (x{n}); INSERT INTO x{n} SELECT i, i FROM generate_series(1, 20) i"));
                    if dropped {
                        run(&mut s, &numbered(create, n));
                    }
                    run(&mut s, &format!("BEGIN; {}; PREPARE TRANSACTION 'g{n}'", numbered(if dropped { drop } else { create }, n)));
                }
            }
            {
                let tp = s.state.db.twophase();
                for t in tp.list.lock().iter().filter_map(|t| t.txn.as_ref()) {
                    let (base, mine) = (t.catalog_base_cat.as_ref().unwrap(), t.catalog.as_ref().unwrap());
                    for (tag, oid) in persist::changed_record_keys(base, mine) {
                        seen.entry(tag).or_default()[persist::record_json(mine, tag, oid).unwrap().is_some() as usize] = true;
                    }
                }
            }
            // (A crash: the files as they are now.)
            let copy = tempfile::tempdir().unwrap();
            let at = if crash { copy.path() } else { dir.path() };
            if crash {
                assert!(std::process::Command::new("cp").arg("-r").arg(dir.path().join(".")).arg(at).status().unwrap().success());
            }
            drop(s);
            e.shutdown();
            drop(e);
            let e = open(at);
            let mut s = connect(&e, 1);
            assert_eq!(get(&mut s, "SELECT count(*) FROM pg_prepared_xacts"), (2 * KINDS.len()).to_string());
            run(&mut s, "CREATE TABLE beside (i int PRIMARY KEY); CREATE TRIGGER t BEFORE INSERT ON beside FOR EACH ROW EXECUTE FUNCTION tf(); CREATE TABLE beside2 () INHERITS (beside)");
            for (k, (create, drop)) in KINDS.iter().enumerate() {
                for (n, dropped) in [(2 * k, false), (2 * k + 1, true)] {
                    let commit = (k + n + odd) % 2 == 0;
                    run(&mut s, &format!("{} PREPARED 'g{n}'", if commit { "COMMIT" } else { "ROLLBACK" }));
                    // (There now, or not: what does the opposite goes through.)
                    run(&mut s, &numbered(if commit != dropped { drop } else { create }, n));
                }
            }
            drop(s);
            e.shutdown();
            drop(e);
            let e = open(at);
            let mut s = connect(&e, 1);
            assert_eq!(get(&mut s, "SELECT count(*) FROM pg_prepared_xacts"), "0");
            run(&mut s, "DROP TABLE beside CASCADE");
            drop(s);
            e.shutdown();
        }
        let missed: Vec<_> = persist::tag_names().into_iter().filter(|(tag, name, set)| {
            let [gone, there] = seen.get(tag).copied().unwrap_or_default();
            // (A set's records both ways: put in and taken out.)
            !(NOT_IN_A_BLOCK.iter().any(|x| x.0 == *name) || there && (gone || !set || FOR_GOOD.iter().any(|x| x.0 == *name)))
        }).collect();
        assert!(missed.is_empty(), "no prepared transaction here writes {missed:?}: a line in KINDS each, or in NOT_IN_A_BLOCK");
    }

    /// Every set's record as a state record has it, whatever wrote it: in the base or not, changed or not, and changed by
    /// another since.
    #[test]
    fn sets_records_are_read_back() {
        let none = serde_json::Map::new;
        for (tag, name, _) in persist::tag_names().into_iter().filter(|t| t.2) {
            for (now, was, is) in [(false, false, true), (true, true, false), (false, true, false), (true, false, true)] {
                let mut cur = crate::catalog::Catalog::bootstrap("postgres");
                let v = |b: bool| b.then(Bytes::new);
                persist::apply_record(&mut cur, tag, 77, v(now).as_deref()).unwrap();
                let (base, mine) = crate::txn::catmerge::recovered(&cur, &none(), &none(), vec![(tag, 77, v(is))], Some(vec![(tag, 77, v(was))])).unwrap_or_else(|e| panic!("{name}: {}", e.message));
                for (c, want) in [(&base, was), (&mine, is)] {
                    assert_eq!(persist::record_json(c, tag, 77).unwrap().is_some(), want, "{name} {now} {was} {is}");
                }
            }
        }
    }

    /// A transaction whose state can't be read shuts its own database, whose logins say which it is, and the server starts.
    /// To the others it runs on, over restarts: its ids and its subtransactions', its identifier, and that of another in that
    /// database. Read again, by a build that can, it finishes; and DROP DATABASE takes it along.
    #[test]
    fn an_unreadable_prepared_transaction_shuts_its_database_only() {
        use crate::storage::{Store, StoreOptions};
        let at = |d: &std::path::Path, db: u32| d.join("base").join(db.to_string());
        for way in ["read again", "rolled back", "dropped"] {
            let dir = tempfile::tempdir().unwrap();
            let e = open(dir.path());
            let mut own = connect(&e, 1);
            own.query("CREATE ROLE r").unwrap();
            own.query("CREATE DATABASE d").unwrap();
            let mut s = e.connect(2, "d", "postgres", "t").unwrap();
            s.query("CREATE TABLE t (i int); CREATE TABLE u (i int)").unwrap();
            s.query("BEGIN; INSERT INTO u VALUES (1); PREPARE TRANSACTION 'whole'").unwrap();
            s.query("BEGIN; ALTER TABLE t OWNER TO r").unwrap();
            let xid = get(&mut s, "SELECT pg_current_xact_id()::text");
            s.query("SAVEPOINT a; INSERT INTO t VALUES (1)").unwrap();
            s.query("PREPARE TRANSACTION 'broken'").unwrap();
            let (db, subs) = {
                let tp = s.state.db.twophase();
                let l = tp.list.lock();
                let g = l.iter().find(|g| g.info.gid == "broken").unwrap();
                (g.info.db, g.txn.as_ref().unwrap().sub_xids())
            };
            assert_eq!(subs.len(), 1);
            drop((s, own));
            e.shutdown();
            drop(e);
            let write = |v: Option<Bytes>| {
                let store = Store::open(&at(dir.path(), db), StoreOptions::default()).unwrap();
                let was = store.get(&record_key("broken"), store.visible_ts()).unwrap().unwrap();
                if let Some(v) = v {
                    store.commit(vec![(record_key("broken"), Some(v))], |_| Ok(())).unwrap();
                }
                was
            };
            let good = write(None);
            // Its last catalog record that is an object: no JSON any more.
            let mut bad = good.to_vec();
            let i = bad.windows(2).rposition(|w| w == b"\":").unwrap();
            bad[i + 1] = b'!';
            write(Some(bad.into()));
            for start in 0..2 {
                let e = open(dir.path());
                for _ in 0..2 {
                    let err = e.connect(3, "d", "postgres", "t").err().unwrap();
                    assert!(err.message.starts_with("prepared transaction \"broken\" of database \"d\" can't be read: "), "{}", err.message);
                    assert!(err.hint.is_some() && err.detail.is_some());
                }
                let mut s = connect(&e, 1);
                assert_eq!(get(&mut s, "SELECT gid || ' ' || database FROM pg_prepared_xacts ORDER BY gid"), "broken d,whole d");
                for x in [&xid, &subs[0].to_string()] {
                    assert_eq!(get(&mut s, &format!("SELECT pg_xact_status('{x}')")), "in progress", "start {start}");
                }
                assert_eq!(get(&mut s, &format!("SELECT (pg_snapshot_xmin(pg_current_snapshot()) <= '{xid}')::int, (pg_current_xact_id() > '{}')::int", subs[0])), "1");
                assert!(s.state.db.xids().horizon() <= xid.parse().unwrap());
                s.query("BEGIN; CREATE TABLE x (i int)").unwrap();
                assert_eq!(code_of(&mut s, "PREPARE TRANSACTION 'whole'"), "42710");
                for sql in ["COMMIT PREPARED 'broken'", "COMMIT PREPARED 'whole'"] {
                    let err = s.query(sql).err().unwrap();
                    assert!(err.message.contains("can't be read"), "{sql}: {}", err.message);
                }
                // (It isn't known what the database refers to: no role goes.)
                assert_ne!(code_of(&mut s, "DROP ROLE r"), "");
                s.query("VACUUM").unwrap();
                s.query("CREATE TABLE IF NOT EXISTS beside (i int)").unwrap();
                drop(s);
                e.shutdown();
            }
            if way == "rolled back" {
                let e = open(dir.path());
                let mut s = connect(&e, 1);
                s.query("SET ROLE r").unwrap();
                assert_eq!(code_of(&mut s, "ROLLBACK PREPARED 'broken'"), "42501");
                assert_eq!(code_of(&mut s, "COMMIT PREPARED 'broken'"), "XX001");
                assert!(e.connect(3, "d", "postgres", "t").is_err());
                s.query("RESET ROLE").unwrap();
                s.query("ROLLBACK PREPARED 'broken'").unwrap();
                assert_eq!(get(&mut s, "SELECT gid FROM pg_prepared_xacts"), "whole");
                assert_eq!(get(&mut s, &format!("SELECT pg_xact_status('{xid}')")), "aborted");
                assert_eq!(code_of(&mut s, "COMMIT PREPARED 'whole'"), "0A000");
                drop(s);
                e.shutdown();
                drop(e);
                let e = open(dir.path());
                let mut s = e.connect(1, "d", "postgres", "t").unwrap();
                s.query("COMMIT PREPARED 'whole'").unwrap();
                assert_eq!(get(&mut s, "SELECT count(*) FROM t"), "0");
                assert_eq!(get(&mut s, "SELECT i FROM u"), "1");
                assert_eq!(get(&mut s, "SELECT count(*) FROM pg_class WHERE relowner = 'r'::regrole"), "0");
                s.query("ALTER TABLE t ADD j int; DROP ROLE r").unwrap();
                drop(s);
                e.shutdown();
            } else if way == "read again" {
                write(Some(good));
                let e = open(dir.path());
                let mut s = e.connect(1, "d", "postgres", "t").unwrap();
                s.query("COMMIT PREPARED 'broken'").unwrap();
                s.query("ROLLBACK PREPARED 'whole'").unwrap();
                assert_eq!(get(&mut s, "SELECT i FROM t"), "1");
                assert_eq!(get(&mut s, "SELECT count(*) FROM u"), "0");
                assert_eq!(get(&mut s, &format!("SELECT pg_xact_status('{xid}')")), "committed");
                drop(s);
                e.shutdown();
            } else {
                for start in 0..2 {
                    let e = open(dir.path());
                    let mut s = connect(&e, 1);
                    if start == 0 {
                        s.query("DROP DATABASE d").unwrap();
                        assert_eq!(get(&mut s, &format!("SELECT pg_xact_status('{xid}')")), "aborted");
                        s.query("DROP ROLE r").unwrap();
                        s.query("BEGIN; CREATE TABLE y (i int); PREPARE TRANSACTION 'broken'").unwrap();
                        s.query("COMMIT PREPARED 'broken'").unwrap();
                    }
                    assert_eq!(get(&mut s, "SELECT count(*) FROM pg_prepared_xacts"), "0");
                    drop(s);
                    e.shutdown();
                }
            }
        }
    }

    /// Everything a transaction can have left is as if it had never been once it is rolled back unread, then and after a
    /// restart: rows it changed, deleted, locked alone or with others, its subtransactions', what it created, its locks, its
    /// place among the serializable ones.
    #[test]
    fn a_transaction_rolled_back_unread_leaves_nothing() {
        for iso in ["READ COMMITTED", "SERIALIZABLE"] {
            let dir = tempfile::tempdir().unwrap();
            let e = open(dir.path());
            let mut own = connect(&e, 1);
            own.query("CREATE DATABASE d").unwrap();
            let mut s = e.connect(2, "d", "postgres", "t").unwrap();
            s.query("CREATE TABLE t (i int PRIMARY KEY, v int); INSERT INTO t SELECT i, 0 FROM generate_series(1, 9) i; CREATE TABLE c (t int REFERENCES t); CREATE SEQUENCE q").unwrap();
            s.query(&format!("BEGIN ISOLATION LEVEL {iso}")).unwrap();
            for sql in [
                "SELECT count(*) FROM t",
                "UPDATE t SET v = 1 WHERE i = 1",
                "DELETE FROM t WHERE i = 2",
                "SELECT i FROM t WHERE i = 3 FOR UPDATE",
                "SELECT i FROM t WHERE i = 4 FOR SHARE",
                "SAVEPOINT a",
                "UPDATE t SET v = 2 WHERE i IN (1, 5)",
                "INSERT INTO t VALUES (10, 1)",
                "INSERT INTO c VALUES (6)",
                "RELEASE a",
                "CREATE TABLE made (i int PRIMARY KEY)",
                "INSERT INTO made SELECT generate_series(1, 500)",
                "CREATE INDEX made_v ON t (v)",
                "ALTER SEQUENCE q RESTART 50",
                "LOCK TABLE c IN ACCESS EXCLUSIVE MODE",
                "PREPARE TRANSACTION 'broken'",
            ] {
                s.query(sql).unwrap_or_else(|e| panic!("{sql}: {}", e.message));
            }
            let store = s.state.db.store.clone();
            let b = store.get(&record_key("broken"), store.visible_ts()).unwrap().unwrap();
            store.commit(vec![(record_key("broken"), Some(b.slice(..b.len() - 9)))], |_| Ok(())).unwrap();
            drop((s, own, store));
            e.shutdown();
            drop(e);
            for start in 0..2 {
                let e = open(dir.path());
                let mut s = connect(&e, 1);
                if start == 0 {
                    assert!(e.connect(3, "d", "postgres", "t").is_err());
                    s.query("ROLLBACK PREPARED 'broken'").unwrap();
                }
                assert_eq!(get(&mut s, "SELECT count(*) FROM pg_prepared_xacts"), "0");
                let mut d = e.connect(3, "d", "postgres", "t").unwrap();
                let at = format!("{iso}, start {start}");
                d.query("SET lock_timeout = '100ms'").unwrap();
                assert_eq!(get(&mut d, "SELECT i * 10 + v FROM t ORDER BY i"), "10,20,30,40,50,60,70,80,90", "{at}");
                assert_eq!(get(&mut d, "SELECT count(*) FROM c"), "0", "{at}");
                assert_eq!(get(&mut d, "SELECT count(*) FROM pg_class WHERE relname LIKE 'made%'"), "0", "{at}");
                assert_eq!(get(&mut d, "SELECT count(*) FROM pg_locks WHERE pid IS NULL"), "0", "{at}");
                assert_eq!(get(&mut d, "SELECT nextval('q')"), if start == 0 { "1" } else { "2" }, "{at}");
                d.query("BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT count(*) FROM t; SELECT i FROM t FOR UPDATE; UPDATE t SET v = v; INSERT INTO t VALUES (10, 0); DELETE FROM t WHERE i = 10; ALTER TABLE c ADD x int; ALTER TABLE c DROP x; COMMIT").unwrap();
                d.query("CREATE TABLE made (i int PRIMARY KEY); INSERT INTO made VALUES (1); CREATE INDEX made_v ON t (v)").unwrap();
                assert_eq!(get(&mut d, "SELECT count(*) FROM made"), "1", "{at}");
                d.query("DROP TABLE made; DROP INDEX made_v").unwrap();
                d.query("VACUUM t").unwrap();
                drop((s, d));
                e.shutdown();
            }
        }
    }

    /// Two that can't be read: each is rolled back for itself, and the database opens after the second.
    #[test]
    fn unreadable_prepared_transactions_are_rolled_back_one_by_one() {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let mut own = connect(&e, 1);
        own.query("CREATE DATABASE d").unwrap();
        let mut s = e.connect(2, "d", "postgres", "t").unwrap();
        s.query("CREATE TABLE t (i int)").unwrap();
        let store = s.state.db.store.clone();
        for g in ["one", "two"] {
            s.query(&format!("BEGIN; INSERT INTO t VALUES (1); PREPARE TRANSACTION '{g}'")).unwrap();
            let b = store.get(&record_key(g), store.visible_ts()).unwrap().unwrap();
            store.commit(vec![(record_key(g), Some(b.slice(..b.len() - 9)))], |_| Ok(())).unwrap();
        }
        drop((s, own, store));
        e.shutdown();
        drop(e);
        let e = open(dir.path());
        let mut s = connect(&e, 1);
        for (g, left) in [("two", "one"), ("one", "")] {
            assert!(e.connect(3, "d", "postgres", "t").is_err());
            // What needs the database, or it to be nobody's, says why it is shut.
            for sql in ["ALTER DATABASE d RENAME TO dd", "CREATE DATABASE dd TEMPLATE d"] {
                let err = s.query(sql).err().unwrap();
                assert!(err.code == "XX001" && err.message.contains("can't be read") && err.hint.is_some(), "{sql}: {}", err.message);
            }
            // An opening that doesn't get to it: nothing is said to be rolled back, and it stays.
            let tp = s.state.db.twophase();
            assert!(!tp.discard(g, true, |_| Ok(())).unwrap());
            assert!(e.connect(3, "d", "postgres", "t").is_err());
            // Several at once: one did it, for the others there is none.
            let at = std::sync::Barrier::new(4);
            let mut said: Vec<&str> = std::thread::scope(|t| {
                let all: Vec<_> = (10..14)
                    .map(|pid| {
                        let (e, at) = (&e, &at);
                        t.spawn(move || {
                            let mut s = connect(e, pid);
                            at.wait();
                            code_of(&mut s, &format!("ROLLBACK PREPARED '{g}'"))
                        })
                    })
                    .collect();
                all.into_iter().map(|h| h.join().unwrap()).collect()
            });
            said.sort();
            assert_eq!(said, ["", "42704", "42704", "42704"]);
            assert_eq!(get(&mut s, "SELECT gid FROM pg_prepared_xacts"), left);
        }
        let mut d = e.connect(3, "d", "postgres", "t").unwrap();
        d.query("ALTER TABLE t ADD j int").unwrap();
        assert_eq!(get(&mut d, "SELECT count(*) FROM t"), "0");
        drop((s, d));
        e.shutdown();
    }

    /// Sessions that roll back unreadable ones beside logins, whose openings fail again and again: each is rolled back once, and
    /// for the others it is gone; the one nobody finishes is listed all the time.
    #[test]
    fn a_shut_database_opened_again_and_again_keeps_its_list() {
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        for round in 0..30 {
            let dir = tempfile::tempdir().unwrap();
            let e = open(dir.path());
            let mut own = connect(&e, 1);
            own.query("CREATE DATABASE d").unwrap();
            let mut s = e.connect(2, "d", "postgres", "t").unwrap();
            s.query("CREATE TABLE t (i int)").unwrap();
            let store = s.state.db.store.clone();
            const GIDS: [&str; 4] = ["one", "two", "three", "whole"];
            for g in GIDS {
                s.query(&format!("BEGIN; INSERT INTO t VALUES (1); PREPARE TRANSACTION '{g}'")).unwrap();
                if g != "whole" {
                    let b = store.get(&record_key(g), store.visible_ts()).unwrap().unwrap();
                    store.commit(vec![(record_key(g), Some(b.slice(..b.len() - 9)))], |_| Ok(())).unwrap();
                }
            }
            drop((s, own, store));
            e.shutdown();
            drop(e);
            let e = open(dir.path());
            let (stop, at) = (AtomicBool::new(false), std::sync::Barrier::new(3));
            let mut said: Vec<(&str, &str)> = std::thread::scope(|t| {
                let (e, stop, at) = (&e, &stop, &at);
                for l in 0..3 {
                    t.spawn(move || while !stop.load(Relaxed) {
                        drop(e.connect(100 + l, "d", "postgres", "t"));
                    });
                }
                let listed = t.spawn(move || {
                    let mut s = connect(e, 90);
                    while !stop.load(Relaxed) {
                        assert_eq!(get(&mut s, "SELECT gid FROM pg_prepared_xacts WHERE gid = 'whole'"), "whole");
                    }
                });
                let all: Vec<_> = (0..3)
                    .map(|w| {
                        t.spawn(move || {
                            let mut s = connect(e, 10 + w as i32);
                            at.wait();
                            (0..3).map(|k| GIDS[(k + w * (round % 2)) % 3]).map(|g| (g, code_of(&mut s, &format!("ROLLBACK PREPARED '{g}'")))).collect::<Vec<_>>()
                        })
                    })
                    .collect();
                let said: Vec<_> = all.into_iter().map(|h| h.join()).collect();
                stop.store(true, Relaxed);
                listed.join().unwrap();
                said.into_iter().flat_map(|s| s.unwrap()).collect()
            });
            said.sort();
            assert_eq!(said, ["one", "three", "two"].iter().flat_map(|g| ["", "42704", "42704"].map(|c| (*g, c))).collect::<Vec<_>>());
            let mut s = e.connect(1, "d", "postgres", "t").unwrap();
            s.query("COMMIT PREPARED 'whole'").unwrap();
            assert_eq!(get(&mut s, "SELECT count(*) FROM t"), "1");
            drop(s);
            e.shutdown();
        }
    }

    /// A data directory with database `meet`, whose prepared transaction `one` can't be read and `whole` can, and the empty
    /// databases `more`.
    fn one_unreadable(more: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let mut own = connect(&e, 1);
        for d in ["meet"].iter().chain(more) {
            own.query(&format!("CREATE DATABASE {d}")).unwrap();
            drop(e.connect(3, d, "postgres", "t").unwrap());
        }
        let mut s = e.connect(2, "meet", "postgres", "t").unwrap();
        s.query("CREATE TABLE t (i int)").unwrap();
        let store = s.state.db.store.clone();
        for g in ["one", "whole"] {
            s.query(&format!("BEGIN; INSERT INTO t VALUES (1); PREPARE TRANSACTION '{g}'")).unwrap();
            if g == "one" {
                let b = store.get(&record_key(g), store.visible_ts()).unwrap().unwrap();
                store.commit(vec![(record_key(g), Some(b.slice(..b.len() - 9)))], |_| Ok(())).unwrap();
            }
        }
        drop((s, own, store));
        e.shutdown();
        dir
    }

    /// Three databases open at once, each stopped where it holds one lock and wants the next one's: they all go on.
    /// (`claim_open` under `open`; `hold_shared` under the list; `SharedLocks::opened` under its own.)
    /// (The databases' names are this test's alone: holds go by them, for all tests of the process.)
    #[test]
    fn openings_that_meet_all_go_on() {
        use crate::engine::{held_for_test, hold_for_test};
        let _holds = HOLDS_USED.lock();
        let dir = one_unreadable(&["meet_x", "meet_y"]);
        let e = open(dir.path());
        let (tx, rx) = std::sync::mpsc::channel::<(&str, String)>();
        let login = |pid: i32, db: &'static str| {
            let (tx, e) = (tx.clone(), e.clone());
            std::thread::spawn(move || tx.send((db, e.connect(pid, db, "postgres", "t").map_or_else(|x| x.message.clone(), |_| "in".into()))).ok());
        };
        // (Those let go look every 2 ms.)
        let held = |points: &str, n: usize| {
            hold_for_test(Some(points));
            std::thread::sleep(std::time::Duration::from_millis(100));
            let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while held_for_test() < n && std::time::Instant::now() < end {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            assert!(held_for_test() >= n, "{points}: {} of {n}", held_for_test());
        };
        hold_for_test(Some("opened meet_x"));
        login(5, "meet_x");
        held("opened meet_x", 1);
        hold_for_test(Some("opened meet_x|prepared shared meet"));
        {
            let (tx, e) = (tx.clone(), e.clone());
            std::thread::spawn(move || tx.send(("rollback", code_of(&mut connect(&e, 1), "ROLLBACK PREPARED 'one'").to_string())).ok());
        }
        held("opened meet_x|prepared shared meet", 2);
        held("prepared shared meet|publish meet_x", 2);
        hold_for_test(Some("prepared shared meet|publish meet_x|claim meet_y"));
        login(6, "meet_y");
        held("prepared shared meet|publish meet_x|claim meet_y", 3);
        hold_for_test(None);
        let mut said: Vec<_> = (0..3).map_while(|_| rx.recv_timeout(std::time::Duration::from_secs(20)).ok()).collect();
        said.sort();
        // (A hang can't be ended: not even by the engine's own shutdown.)
        if said.len() < 3 {
            eprintln!("openings that meet hang: only {said:?} went on");
            std::process::exit(3);
        }
        assert_eq!(said, [("meet_x", "in".into()), ("meet_y", "in".into()), ("rollback", String::new())]);
        e.shutdown();
    }

    /// One whose subtransactions' ids can't be read could be anybody's: the server doesn't start.
    #[test]
    fn unknown_ids_of_a_prepared_transaction_keep_the_server_from_starting() {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let mut s = connect(&e, 1);
        s.query("CREATE TABLE t (i int); BEGIN; SAVEPOINT a; INSERT INTO t VALUES (1); PREPARE TRANSACTION 'p'").unwrap();
        let store = s.state.db.store.clone();
        let b = store.get(&record_key("p"), store.visible_ts()).unwrap().unwrap();
        let info = s.state.db.twophase().list().remove(0);
        let next = s.state.db.xids().next();
        let sub = sub_ids(&info, &b, next).unwrap()[0];
        let mut e2 = Enc::default();
        e2.u64(sub);
        let i = b.windows(8).position(|w| w == &e2.0[..]).unwrap();
        // (The last is what the server is started with: far enough past the saved counter too, which is ahead of `next`.)
        for bad in [info.xid, 0, u64::MAX, next + IDS_AHEAD, next + 2 * IDS_AHEAD] {
            let mut enc = Enc::default();
            enc.u64(bad);
            let mut b = b.to_vec();
            b[i..i + 8].copy_from_slice(&enc.0);
            assert!(sub_ids(&info, &b, next).is_err(), "{bad}");
            store.commit(vec![(record_key("p"), Some(b.into()))], |_| Ok(())).unwrap();
        }
        drop((s, store));
        e.shutdown();
        drop(e);
        let settings = vec![("wal_level".into(), "logical".into())];
        assert!(Engine::open(EngineOptions { data_dir: dir.path().into(), max_prepared_transactions: 5, settings, ..Default::default() }).is_err());
    }

    /// The id counter's saves failed for a while (the data directory couldn't be written), then the server ended: it starts with
    /// ids it has handed out long ago, and a transaction prepared since is whole.
    #[test]
    fn a_prepared_transaction_far_past_the_saved_counter() {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let mut s = connect(&e, 1);
        s.query("CREATE TABLE t (i int)").unwrap();
        let saved = s.state.db.xids().next();
        let subs = |n| format!("BEGIN; {}", "SAVEPOINT s; INSERT INTO t VALUES (1); RELEASE s; ".repeat(n));
        s.query(&format!("{}; COMMIT; {}; PREPARE TRANSACTION 'late'", subs(1500), subs(3000))).unwrap();
        let next = s.state.db.xids().next();
        assert!(next > saved + 4500);
        drop(s);
        e.shutdown();
        drop(e);
        let file = dir.path().join("databases.json");
        let mut r: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert!(r["next_xid"].as_u64().unwrap() >= next);
        r["next_xid"] = saved.into();
        std::fs::write(&file, serde_json::to_vec(&r).unwrap()).unwrap();
        let e = open(dir.path());
        let mut s = connect(&e, 1);
        assert!(s.state.db.xids().next() >= next);
        s.query("COMMIT PREPARED 'late'").unwrap();
        assert_eq!(get(&mut s, "SELECT count(*) FROM t"), "4500");
        drop(s);
        e.shutdown();
    }

    /// The statistics a prepared ANALYZE wrote, or ALTER TYPE dropped, are its COMMIT PREPARED's
    /// after a restart too, also when others' DDL committed since.
    #[test]
    fn recovered_statistics_are_the_prepared_ones() {
        for (mine, want) in [("UPDATE a SET i = 7; ANALYZE a", "1"), ("ALTER TABLE a ALTER i TYPE text", "")] {
            let dir = tempfile::tempdir().unwrap();
            let e = open(dir.path());
            let mut s = connect(&e, 1);
            s.query("CREATE TABLE a (i int); INSERT INTO a SELECT generate_series(1, 100); ANALYZE a").unwrap();
            s.query(&format!("BEGIN; {mine}; PREPARE TRANSACTION 'p'")).unwrap();
            s.query("CREATE TABLE other (i int)").unwrap();
            drop(s);
            e.shutdown();
            let e = open(dir.path());
            let mut s = connect(&e, 1);
            s.query("COMMIT PREPARED 'p'").unwrap();
            assert_eq!(get(&mut s, "SELECT n_distinct::int FROM pg_stats WHERE tablename = 'a'"), want, "{mine}");
            drop(s);
            e.shutdown();
        }
    }

    /// A state record from before it had what its catalog changes started from.
    #[test]
    fn a_state_record_without_its_base_still_commits() {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let mut s = connect(&e, 1);
        s.query(SETUP).unwrap();
        s.query(PREPARE).unwrap();
        let store = s.state.db.store.clone();
        let b = store.get(&record_key("p"), store.visible_ts()).unwrap().unwrap();
        let mut base = Enc::default();
        {
            let tp = s.state.db.twophase();
            let l = tp.list.lock();
            let t = l[0].txn.as_ref().unwrap();
            let was = persist::record_changes(t.catalog.as_ref().unwrap(), t.catalog_base_cat.as_ref().unwrap()).unwrap();
            base.u64(was.len() as u64);
            for (tag, oid, v) in was {
                base.u8(tag);
                base.u32(oid);
                base.opt_bytes(v.as_deref());
            }
        }
        let old = b.strip_suffix(&base.0[..]).expect("the base is the record's end").to_vec();
        store.commit(vec![(record_key("p"), Some(old.into()))], |_| Ok(())).unwrap();
        drop((s, store));
        e.shutdown();
        drop(e);
        let e = open(dir.path());
        let mut s = connect(&e, 1);
        assert_prepared(&mut s, "old record");
        s.query("COMMIT PREPARED 'p'").unwrap();
        assert_eq!(get(&mut s, "SELECT v FROM t ORDER BY i"), "c,b");
        drop(s);
        e.shutdown();
    }
}
