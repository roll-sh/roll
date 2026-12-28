//! Whose temporary schema is whose. A session's is that of its proc array slot (pg_temp_N), and a later session in
//! the slot has it again: PostgreSQL empties it as the session ends (RemoveTempRelationsCallback), and again before a
//! session first uses it (InitTempTableNamespace), which fails when it can't. Here every lookup finds the schema by its
//! name, so a session never gets a slot whose schema isn't known to be empty (`own_schema_is_empty`): it would find a
//! former session's table there under its own name, with its rows.

use super::{Session, ddl::temp::TempDrop};
use crate::catalog::depend::{temporary_empty, temporary_slots};
use crate::error::{Result, code};
use crate::txn::limits::Limits;
use crate::txn::procs::Proc;
use crate::txn::{Isolation, TempSchema};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

impl Session {
    /// Drop temporary objects as a step of the open transaction (or of one of its own, which the statement's end
    /// commits): `ddl::temp`.
    pub(super) fn drop_temporary(&mut self, what: &TempDrop) -> Result<()> {
        // (The server does this, whoever the current user is.)
        self.state.definer.borrow_mut().push(crate::catalog::BOOTSTRAP_SUPERUSER_OID);
        let r = self.with_ctx(&[], |ctx| ctx.statement(|| super::ddl::temp::drop_temporary(ctx, what)));
        self.state.definer.borrow_mut().pop();
        r
    }

    /// DISCARD TEMP: the session's own temporary objects.
    pub(super) fn discard_temp(&mut self) -> Result<()> {
        let own = self.state.proc.number();
        // (Mostly there are none, when a pooler says DISCARD ALL: no transaction for that.)
        if temporary_empty(&self.catalog_now(), |s| s == own) {
            return Ok(());
        }
        self.drop_temporary(&TempDrop::Slots(vec![own]))
    }

    /// What `slots`' schemas hold goes, in a transaction of its own that has nothing of the session's settings (a role's or
    /// a database's default_transaction_read_only, lock_timeout or statement_timeout kept the objects there). `wait`: how
    /// long for a lock somebody has on one of them (None: as long as it takes).
    fn empty_slots_once(&mut self, slots: &[i32], wait: Option<Duration>) -> Result<()> {
        // (A connection's thread that is left early, by a panic say, drops its session with the client's end still known.)
        crate::exec::without_client(|| self.empty_slots_as_server(slots, wait))
    }

    fn empty_slots_as_server(&mut self, slots: &[i32], wait: Option<Duration>) -> Result<()> {
        if self.txn.is_some() {
            let _ = self.finish_txn(false);
        }
        self.txn_opts = Some((Isolation::ReadCommitted, false));
        self.ensure_txn();
        if let Some(t) = &self.txn {
            let mut t = t.borrow_mut();
            (t.limits, t.deadline) = (Arc::new(Limits::new(wait.map_or(0, |w| w.as_millis() as i64), 1000, 0)), None);
        }
        // (Its first statement would set the settings' statement_timeout.)
        let armed = std::mem::replace(&mut self.waits_armed, true);
        let r = self.drop_temporary(&TempDrop::Slots(slots.to_vec()));
        let done = self.finish_txn(r.is_ok());
        self.waits_armed = armed;
        r.and(done)
    }

    /// Whether the temporary schemas of `slots` are empty, for everybody: the version of the catalog in which they are.
    fn empty_at(&self, slots: &[i32]) -> Option<u64> {
        let cat = self.state.db.catalog();
        (slots.is_empty() || temporary_empty(&cat, |s| slots.contains(&s))).then_some(cat.version)
    }

    /// Whether a session that ends can still remove anything: not once the server stops, or a failed sync closed the database,
    /// which opens again only without this session. A cancel or pg_terminate_backend has ended the session already.
    fn goes_on(&mut self) -> bool {
        self.reads_clear_cancel = true;
        // (First the flag, then the questions: a shutdown says that it is one, then sets the flag, which ends a wait. So does
        // a failed sync.)
        self.cancel.store(false, Ordering::SeqCst);
        !self.state.cluster.is_stopping() && !self.state.db.store.fenced()
    }

    /// `empty_slots_once` that waits for nobody. A login waits for it (`temp_cleanups`), so that its first statements don't
    /// meet this one's DDL.
    fn empty_slots_now(&mut self, slots: &[i32]) -> Result<()> {
        self.state.db.temp_cleanups.fetch_add(1, Ordering::SeqCst);
        let r = self.empty_slots_once(slots, Some(Duration::from_millis(20)));
        self.state.db.temp_cleanups.fetch_sub(1, Ordering::SeqCst);
        r
    }

    /// `empty_at`, made so. Nothing but the end of the server, or of the database by a failed sync, stops it (`goes_on`): whoever
    /// has a lock there is waited for, as a session's end does in PostgreSQL.
    fn empty_slots(&mut self, slots: &[i32]) -> Option<u64> {
        let (mut tries, mut failed) = (0, 0);
        loop {
            let empty = self.empty_at(slots);
            if !self.goes_on() || empty.is_some() || failed == 20 {
                return empty;
            }
            // (Logins wait for the first tries only, not as long as somebody has a lock.)
            tries += 1;
            let r = if tries <= 3 { self.empty_slots_now(slots) } else { self.empty_slots_once(slots, None) };
            match r.map_err(|e| e.code) {
                // The wait for a lock was ended: again.
                Err(code::LOCK_NOT_AVAILABLE | code::QUERY_CANCELED) => {}
                // Others' DDL came between.
                Err(code::DEADLOCK_DETECTED | code::SERIALIZATION_FAILURE) => std::thread::sleep(Duration::from_millis(10)),
                _ => {
                    failed += 1;
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }

    /// Whether this session's temporary schema is empty as it begins, before the role's settings and anything the client
    /// asks. If not the session has to take another slot (`take_slot`). `remove`: a former session's objects in it
    /// (one that couldn't remove them, a killed server's) go, if nobody has a lock on them.
    pub(crate) fn own_schema_is_empty(&mut self, remove: bool) -> bool {
        let own = self.state.proc.number();
        let seen = {
            let mut slots = self.state.db.temp_slots.lock();
            match slots.insert(own, TempSchema::Held) {
                // (A session that ends is emptying it.)
                Some(TempSchema::Held) => return false,
                Some(TempSchema::EmptyAt(version)) => Some(version),
                None => None,
            }
        };
        // (No DDL since it was seen empty: nobody can have made anything there, a superuser who names the schema neither.)
        self.temp_empty_at = seen
            .filter(|v| *v == self.state.db.catalog().version)
            .or_else(|| self.empty_at(&[own]))
            .or_else(|| {
                (remove && self.empty_slots_once(&[own], Some(Duration::from_millis(20))).is_ok()).then(|| self.empty_at(&[own])).flatten()
            });
        if self.temp_empty_at.is_none() {
            self.let_go(own, None);
        }
        self.temp_empty_at.is_some()
    }

    /// The session goes on in another proc array slot.
    pub(crate) fn take_slot(&mut self, proc: Arc<Proc>) {
        self.state.proc = proc;
    }

    /// The session ends: its temporary objects go before its slot is free again, and with the database's last session
    /// what others had to leave.
    pub(super) fn end_temp(&mut self) {
        let own = self.state.proc.number();
        // (No DDL since it was found empty: there is nothing.)
        let version = self.state.db.catalog().version;
        let empty = self.temp_empty_at.filter(|v| *v == version).or_else(|| self.empty_slots(&[own]));
        self.let_go(own, empty);
        if self.state.db.sessions.load(Ordering::SeqCst) != 1 {
            return;
        }
        // (Those nobody has, and nobody gets while this session has them: a session that connects now may have made
        // something in its own.)
        let left: Vec<i32> = {
            let mut slots = self.state.db.temp_slots.lock();
            let mut left = temporary_slots(&self.state.db.catalog());
            left.retain(|s| !slots.contains_key(s));
            slots.extend(left.iter().map(|s| (*s, TempSchema::Held)));
            left
        };
        // (Each by itself, and without waiting: they aren't this session's, and no session gets a slot that isn't empty. What
        // a killed server left may have a prepared transaction's lock on it, which stays until somebody finishes that.)
        for s in left {
            if self.empty_at(&[s]).is_none() && self.goes_on() {
                let _ = self.empty_slots_now(&[s]);
            }
            self.let_go(s, self.empty_at(&[s]));
        }
    }

    /// `slot`'s schema is nobody's any more: empty when the catalog had version `empty_at`, or (None) not known to be.
    fn let_go(&self, slot: i32, empty_at: Option<u64>) {
        let mut slots = self.state.db.temp_slots.lock();
        match empty_at {
            Some(v) => slots.insert(slot, TempSchema::EmptyAt(v)),
            None => slots.remove(&slot),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Engine, EngineOptions};

    fn open(dir: &std::path::Path) -> Arc<Engine> {
        Engine::open(EngineOptions { data_dir: dir.to_path_buf(), sync: false, password: None, ..EngineOptions::default() }).unwrap()
    }

    fn rows(s: &mut Session, sql: &str) -> String {
        s.query(sql).map_or_else(|e| e.message.clone(), |r| format!("{:?}", r.last().unwrap().rows))
    }

    /// A session counted itself alone in the database, and one that connects then has made a table before the first removes
    /// what is nobody's: that is somebody's.
    #[test]
    fn a_session_that_begins_keeps_its_own_while_the_last_one_ends() {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let last = e.connect(1, "postgres", "postgres", "").unwrap();
        let mut new = e.connect(2, "postgres", "postgres", "").unwrap();
        new.query("CREATE TEMP TABLE x (a int); INSERT INTO x VALUES (7)").unwrap();
        let db = last.state.db.clone();
        db.sessions.fetch_sub(1, Ordering::SeqCst);
        drop(last);
        db.sessions.fetch_add(1, Ordering::SeqCst);
        assert_eq!(rows(&mut new, "SELECT a FROM x"), "[[Int4(7)]]");
    }

    /// A slot whose schema a session is emptying isn't another one's meanwhile.
    #[test]
    fn a_held_slot_is_not_given_to_anybody() {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let first = e.connect(1, "postgres", "postgres", "").unwrap();
        let db = first.state.db.clone();
        db.temp_slots.lock().extend((0..400).map(|n| (n, TempSchema::Held)));
        let held: Vec<i32> = db.temp_slots.lock().keys().copied().collect();
        let other = e.connect(2, "postgres", "postgres", "").unwrap();
        assert!(!held.contains(&other.state.proc.number()));
        db.temp_slots.lock().clear();
    }

    /// A session's end waits for a table a prepared transaction has. A failed sync closes the database, which opens again
    /// once nobody is there: it doesn't wait on.
    #[test]
    fn a_failed_sync_ends_the_wait_of_a_sessions_end() {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(EngineOptions { data_dir: dir.path().to_path_buf(), max_prepared_transactions: 5, ..EngineOptions::default() }).unwrap();
        let connect = |e: &Arc<Engine>| e.connect(e.register_backend(None, None, 4).0, "postgres", "postgres", "").unwrap();
        let mut other = connect(&e);
        let (tell, told) = std::sync::mpsc::channel();
        let (go, end) = std::sync::mpsc::channel::<()>();
        let engine = e.clone();
        std::thread::spawn(move || {
            let mut ends = connect(&engine);
            ends.query("CREATE TYPE pg_temp.y AS ENUM ('a'); CREATE TABLE t (a int, b pg_temp.y)").unwrap();
            tell.send(()).unwrap();
            end.recv().unwrap();
            drop(ends);
            tell.send(())
        });
        told.recv().unwrap();
        other.query("BEGIN; SELECT a FROM t; PREPARE TRANSACTION 'p'").unwrap();
        go.send(()).unwrap();
        assert!(told.recv_timeout(Duration::from_millis(500)).is_err(), "it didn't wait");
        other.state.db.store.fail_next_wal_sync();
        other.query("CREATE TABLE z ()").unwrap_err();
        drop(other);
        told.recv_timeout(Duration::from_secs(20)).expect("it waits on");
        let mut s = connect(&e);
        assert_eq!(rows(&mut s, "SELECT count(*) FROM pg_prepared_xacts"), "[[Int8(1)]]");
        s.query("ROLLBACK PREPARED 'p'").unwrap();
        drop(s);
        let mut s = connect(&e);
        assert_eq!(rows(&mut s, "SELECT count(*) FROM pg_type WHERE typname = 'y'"), "[[Int8(0)]]");
    }
}
