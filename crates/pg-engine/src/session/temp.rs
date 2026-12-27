//! The end of temporary objects. A session's temporary schema is that of its proc array slot
//! (pg_temp_N), and a later session in the slot uses it again: PostgreSQL empties it as the session
//! ends (RemoveTempRelationsCallback), and again before a session first uses it
//! (InitTempTableNamespace), which fails when it can't. Here every lookup finds the schema by its
//! name, so no session gets a slot whose schema isn't known to be empty (`own_empty_schema`).

use super::{Session, ddl};
use crate::catalog::depend::members;
use crate::error::{Result, code};
use crate::exec::ExecCtx;
use crate::txn::Isolation;
use crate::txn::procs::Proc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

impl Session {
    /// The oids of the temporary schemas of `slots`.
    fn temp_schemas(&self, slot: impl Fn(i32) -> bool) -> Vec<u32> {
        let number = |name: &str| name.strip_prefix("pg_temp_").and_then(|n| n.parse().ok());
        self.state.db.with_catalog(|cat| cat.schemas.values().filter(|s| number(&s.name).is_some_and(&slot)).map(|s| s.oid).collect())
    }

    /// The temporary schemas of `slots` are empty, for everybody.
    fn temp_empty(&self, schemas: &[u32]) -> bool {
        schemas.is_empty() || self.state.db.with_catalog(|cat| members(cat, schemas).is_empty())
    }

    /// The server's own doing in the transaction open now, not a statement of the session: whoever the
    /// current user is and also in a read-only transaction, without notices.
    pub(super) fn as_server<T>(&mut self, f: impl FnOnce(&ExecCtx) -> Result<T>) -> Result<T> {
        self.ensure_txn();
        let read_only = self.txn.as_ref().map(|t| std::mem::replace(&mut t.borrow_mut().read_only, false));
        self.state.definer.borrow_mut().push(crate::catalog::BOOTSTRAP_SUPERUSER_OID);
        let held = self.state.notice_hold.replace(self.state.notice_hold.get() + 1);
        let before = self.notices.len();
        let r = self.with_ctx(&[], f);
        self.notices.truncate(before);
        self.state.notice_hold.set(held);
        self.state.definer.borrow_mut().pop();
        if let (Some(ro), Some(t)) = (read_only, &self.txn) {
            t.borrow_mut().read_only = ro;
        }
        r
    }

    /// Everything in `schemas` goes, in a transaction of its own, none of the session's settings in it
    /// (a role's or a database's default_transaction_read_only, lock_timeout or statement_timeout kept
    /// the objects, for the slot's next session to find). `wait`: how long for a lock.
    fn remove_temp_alone(&mut self, schemas: &[u32], wait: Duration) -> Result<()> {
        let _ = self.finish_txn(false);
        self.state.on_commit.borrow_mut().clear();
        self.txn_opts = Some((Isolation::ReadCommitted, false));
        self.ensure_txn();
        if let Some(t) = &self.txn {
            let mut t = t.borrow_mut();
            t.lock_timeout = Some(wait);
            t.txn_deadline = None;
        }
        // (Not armed from the settings as a statement's are.)
        let armed = std::mem::replace(&mut self.waits_armed, true);
        let r = self.as_server(|ctx| ddl::empty_schemas(ctx, schemas));
        let done = self.finish_txn(r.is_ok());
        self.waits_armed = armed;
        r.and(done)
    }

    /// DISCARD TEMP: the session's own temporary objects.
    pub(super) fn discard_temp(&mut self) -> Result<()> {
        let own = self.state.proc.number();
        let schemas = self.temp_schemas(|n| n == own);
        if schemas.is_empty() {
            return Ok(());
        }
        self.as_server(|ctx| ddl::empty_schemas(ctx, &schemas))
    }

    /// Whether the session's temporary schema is empty as it begins, before the role's settings and
    /// anything the client asks. If not, the session has to take another slot (`take_slot`).
    /// `remove`: a former session's objects in it (one that couldn't remove them, a crashed
    /// server's) go, if nobody has them locked.
    pub(crate) fn own_empty_schema(&mut self, remove: bool) -> bool {
        let own = self.state.proc.number();
        // (Out while the session has it.)
        let known = self.state.db.temp_empty.lock().remove(&own);
        let empty = known || {
            let schemas = self.temp_schemas(|n| n == own);
            self.temp_empty(&schemas)
                || (remove && self.remove_temp_alone(&schemas, Duration::from_millis(20)).is_ok() && self.temp_empty(&schemas))
        };
        self.state.temp_was_empty.set(empty);
        empty
    }

    pub(crate) fn take_slot(&mut self, proc: Arc<Proc>) {
        self.state.proc = proc;
    }

    /// The session ends: its temporary objects go before its slot is free again, and with the
    /// database's last session what others had to leave.
    pub(super) fn end_temp(&mut self) {
        // (Nothing stops it: what ended the session, a cancel or pg_terminate_backend, has done so.)
        self.cancel = Arc::new(AtomicBool::new(false));
        let own = self.state.proc.number();
        // (Found empty as the session began, and no DDL since: there is nothing. The common session
        // doesn't go through the catalog's objects.)
        if self.state.temp_was_empty.get() && !self.state.proc.made_ddl() || self.empty_temp(&self.temp_schemas(|n| n == own)) {
            self.state.db.temp_empty.lock().insert(own);
        }
        if self.state.db.sessions.load(Ordering::SeqCst) == 1 {
            let empty = self.state.db.temp_empty.lock().clone();
            let left = self.temp_schemas(|n| !empty.contains(&n));
            self.empty_temp(&left);
        }
    }

    /// `schemas` emptied: tried again when others' DDL came between, and for as long as somebody has a
    /// table of them locked, unless the database is closed.
    fn empty_temp(&mut self, schemas: &[u32]) -> bool {
        if self.temp_empty(schemas) {
            return true;
        }
        // (A login waits for it, to find what the session before it left gone: `Session::login`. Not for a
        // lock, which somebody can hold for hours.)
        self.state.db.temp_cleanups.fetch_add(1, Ordering::SeqCst);
        let mut r = self.remove_temp_alone(schemas, Duration::from_millis(20));
        self.state.db.temp_cleanups.fetch_sub(1, Ordering::SeqCst);
        let mut failed = 0;
        while let Err(e) = r {
            if self.temp_empty(schemas) || self.state.db.store.is_closing() {
                break;
            }
            if e.code != code::LOCK_NOT_AVAILABLE {
                failed += 1;
                if failed == 20 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            r = self.remove_temp_alone(schemas, Duration::from_secs(1));
        }
        self.temp_empty(schemas)
    }
}
