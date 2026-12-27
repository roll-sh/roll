//! Logical replication: the client-visible parts of PostgreSQL's logical decoding and
//! replication over the engine's own commit path (HANDOFF "Logical replication").
//!
//! - `lsn`: the cluster's WAL positions (pg_lsn values clients see).
//! - `slot`: replication slots, persistent and temporary.
//! - `log`: the change stream's capture: change records written by transactions while a
//!   database has logical slots, and a commit record per transaction.
//! - `decode`: reading committed transactions back in commit order; `plugin` drives an
//!   output plugin over them as logical.c / reorderbuffer.c drive one (streaming large
//!   transactions, two-phase commit, origins).
//! - `test_decoding`, `pgoutput`: the output plugins.
//! - `sqlfn`: the SQL interface (slot functions, pg_logical_slot_get_changes, ...).
//! - `walsender`: the replication protocol (`replication=database` connections).

pub mod apply;
mod apply_rows;
mod apply_stream;
pub mod cmd;
pub mod commit_ts;
pub mod decode;
pub mod log;
pub mod lsn;
pub mod origin;
pub mod pgoutput;
pub mod plugin;
pub mod slot;
pub mod sqlfn;
pub mod test_decoding;
pub mod walrcv;
pub mod walsender;

use crate::error::{Error, Result, code};
use crate::txn::Database;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};

/// The cluster's system identifier (IDENTIFY_SYSTEM's systemid; part of a table
/// synchronization slot's name, ReplicationSlotNameForTablesync).
pub const SYSTEM_IDENTIFIER: &str = "7000000000000000001";

/// wal_level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WalLevel {
    Minimal,
    Replica,
    Logical,
}

impl WalLevel {
    pub fn parse(s: &str) -> Option<WalLevel> {
        Some(match s {
            "minimal" => WalLevel::Minimal,
            "replica" | "archive" | "hot_standby" => WalLevel::Replica,
            "logical" => WalLevel::Logical,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            WalLevel::Minimal => "minimal",
            WalLevel::Replica => "replica",
            WalLevel::Logical => "logical",
        }
    }
}

/// A walsender, as pg_stat_replication shows it.
#[derive(Clone, Debug, Default)]
pub struct Sender {
    pub pid: i32,
    pub state: &'static str,
    pub sent_lsn: u64,
    pub write_lsn: u64,
    pub flush_lsn: u64,
    pub replay_lsn: u64,
    /// When the last standby status update came (timestamptz microseconds).
    pub reply_time: Option<i64>,
    pub slot: String,
    /// wal_sender_timeout (ms; 0: none).
    pub timeout: u64,
}

/// The cluster's replication state.
pub struct Repl {
    pub wal: Arc<lsn::WalPos>,
    pub slots: slot::Slots,
    pub wal_level: WalLevel,
    pub max_wal_senders: usize,
    pub origins: origin::Origins,
    /// track_commit_timestamp = on (a server-start setting): the commit timestamps' state.
    pub commit_ts: Option<commit_ts::CommitTs>,
    /// The open databases, by oid (to switch their change capture on and off).
    dbs: Mutex<HashMap<u32, Weak<Database>>>,
    /// Held while the slots there are decide a database's change capture (`capture`, `slots_changed`).
    capturing: Mutex<()>,
    pub senders: Mutex<Vec<Sender>>,
    /// The server shuts down: walsenders end once their clients have everything (`drain`).
    pub draining: std::sync::atomic::AtomicBool,
    /// When that wait is given up (`hurry`).
    give_up: Mutex<Option<std::time::Instant>>,
}

impl Repl {
    pub fn new(wal: lsn::WalPos, slots: slot::Slots, origins: origin::Origins, wal_level: WalLevel, max_wal_senders: usize) -> Repl {
        Repl {
            wal: Arc::new(wal),
            slots,
            wal_level,
            max_wal_senders,
            origins,
            commit_ts: None,
            dbs: Mutex::new(HashMap::new()),
            capturing: Mutex::new(()),
            senders: Mutex::new(Vec::new()),
            draining: Default::default(),
            give_up: Mutex::new(None),
        }
    }

    /// The server shuts down, its sessions over: every walsender sends what was committed, waits
    /// until its client has confirmed it (WalSndDone) and ends. Clients that hang don't keep the
    /// server: given up once none of them has got or confirmed anything for wal_sender_timeout (a
    /// walsender blocked in a write doesn't see its own; a minute where it is off), or as `hurry`
    /// says. Their slots keep what they haven't confirmed.
    pub fn drain(&self) {
        use std::time::{Duration, Instant};
        self.draining.store(true, Ordering::SeqCst);
        let at = |s: &Repl| s.senders.lock().iter().map(|x| (x.pid, x.sent_lsn, x.flush_lsn)).collect::<Vec<_>>();
        let limit = self.senders.lock().iter().map(|x| if x.timeout == 0 { 60_000 } else { x.timeout }).max().unwrap_or(0);
        let (mut seen, mut moved) = (at(self), Instant::now());
        while !seen.is_empty() {
            if moved.elapsed() > Duration::from_millis(limit) || self.give_up.lock().is_some_and(|t| Instant::now() >= t) {
                tracing::warn!(walsenders = seen.len(), "shutting down with changes its subscribers haven't confirmed");
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
            let now = at(self);
            if now != seen {
                (seen, moved) = (now, Instant::now());
            }
        }
    }

    /// `drain` waits no longer than this from now on (a fast shutdown).
    pub fn hurry(&self, within: std::time::Duration) {
        let t = std::time::Instant::now() + within;
        let mut g = self.give_up.lock();
        *g = Some(g.map_or(t, |x| x.min(t)));
    }

    pub fn with_commit_ts(mut self, on: bool) -> Repl {
        self.commit_ts = on.then(Default::default);
        self
    }

    /// A database opened: it logs changes while it has logical slots.
    pub fn attach(&self, db: &Arc<Database>) {
        self.dbs.lock().insert(db.oid, Arc::downgrade(db));
        db.log.commit_ts.store(self.commit_ts.is_some(), Ordering::Relaxed);
        let on = !self.slots.logical_in(db.oid).is_empty();
        db.log.capture.store(on, Ordering::SeqCst);
    }

    /// A database opened, its prepared transactions recovered (their ids running): the
    /// commit records slots haven't confirmed are tracked again, and what no slot needs is
    /// discarded.
    pub fn opened(&self, db: &Database) {
        if !self.slots.logical_in(db.oid).is_empty() {
            match log::stored_commits(&db.store) {
                Ok(found) => db.log.recover_unconfirmed(found),
                Err(e) => {
                    tracing::warn!(error = %e, "reading the change stream's commit records failed");
                    return;
                }
            }
        }
        self.slots_changed(db.oid);
    }

    pub fn detach(&self, db: &Database) {
        let mut d = self.dbs.lock();
        if d.get(&db.oid).is_some_and(|w| w.upgrade().is_none_or(|x| std::ptr::eq(&*x, db))) {
            d.remove(&db.oid);
        }
    }

    pub fn open_db(&self, oid: u32) -> Option<Arc<Database>> {
        self.dbs.lock().get(&oid).and_then(Weak::upgrade)
    }

    pub fn open_dbs(&self) -> Vec<Arc<Database>> {
        self.dbs.lock().values().filter_map(Weak::upgrade).collect()
    }

    /// Transactions of `db` that get an id from now on log their changes: a logical slot is being
    /// made (it is among the slots already, `creating`).
    pub fn capture(&self, db: &Database) {
        let _one = self.capturing.lock();
        db.log.capture.store(true, Ordering::SeqCst);
    }

    /// Database `oid`'s slots changed: capture follows, and what no slot needs any more is
    /// removed.
    pub fn slots_changed(&self, oid: u32) {
        let Some(db) = self.open_db(oid) else { return };
        let slots = {
            // (The last slot's drop beside a new one's making: `capture` comes after this, or
            // this finds the new one.)
            let _one = self.capturing.lock();
            let slots = self.slots.logical_in(oid);
            if slots.is_empty() {
                db.log.capture.store(false, Ordering::SeqCst);
            }
            slots
        };
        db.log.wake();
        let upto = if slots.is_empty() {
            u64::MAX
        } else if slots.iter().any(|s| s.creating) {
            return;
        } else {
            slots.iter().map(|s| s.data.confirmed_flush).min().unwrap_or(0)
        };
        // (The oldest running id first: see `DbLog::confirmed`.)
        let running = db.xids().oldest_running();
        let (xid, lsn) = db.log.confirmed(upto, running, &self.wal);
        // A slot made meanwhile may need what its creation found committed: only floors
        // computed for the slots there are now go.
        let same = |a: &[slot::Slot], b: &[slot::Slot]| {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.data.name == y.data.name && !y.creating)
        };
        if !same(&slots, &self.slots.logical_in(oid)) {
            return;
        }
        log::discard_below(&db.store, xid, lsn);
        db.log.forget(upto);
    }

    /// CheckLogicalDecodingRequirements.
    pub fn check_logical(&self) -> Result<()> {
        self.check_slots()?;
        if self.wal_level < WalLevel::Logical {
            return Err(Error::new(
                code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "logical decoding requires \"wal_level\" >= \"logical\"",
            ));
        }
        Ok(())
    }

    /// CheckSlotRequirements.
    pub fn check_slots(&self) -> Result<()> {
        if self.slots.max == 0 {
            return Err(Error::new(
                code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "replication slots can only be used if \"max_replication_slots\" > 0",
            ));
        }
        if self.wal_level < WalLevel::Replica {
            return Err(Error::new(
                code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "replication slots can only be used if \"wal_level\" >= \"replica\"",
            ));
        }
        Ok(())
    }
}

/// CheckSlotPermissions: the REPLICATION attribute (or superuser).
pub fn check_permissions(cat: &crate::catalog::Catalog, role: u32) -> Result<()> {
    let ok = cat.roles.get(&role).is_some_and(|r| r.superuser || r.replication);
    if ok {
        return Ok(());
    }
    Err(Error::new(code::INSUFFICIENT_PRIVILEGE, "permission denied to use replication slots")
        .detail("Only roles with the REPLICATION attribute may use replication slots."))
}
