//! PREPARE TRANSACTION, COMMIT PREPARED and ROLLBACK PREPARED (PrepareTransaction and
//! FinishPreparedTransaction), over the engine's registry of prepared transactions
//! (`txn::twophase`).

use super::{Session, TxnStatus};
use crate::error::{Error, Result, code};
use crate::txn::twophase::Info;

impl Session {
    /// PrepareTransaction for the open block: the transaction is checked as a commit
    /// would check it, its state record stored, and it leaves the session as prepared
    /// transaction `gid`. On an error it rolls back, as Postgres's does.
    pub(super) fn prepare_txn(&mut self, gid: &str) -> Result<()> {
        // PreCommit_Portals: a holdable cursor of this transaction can't be kept.
        if self.state.cursors.borrow().values().any(|c| c.hold && !c.held && !c.failed) {
            let _ = self.finish_txn(false);
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "cannot PREPARE a transaction that has created a cursor WITH HOLD",
            ));
        }
        if self.txn.as_ref().is_some_and(|t| t.borrow().has_rewrite_views())
            && let Err(e) = self.with_ctx(&[], |ctx| crate::session::ddl::apply_rewrite_views(ctx, None))
        {
            let _ = self.finish_txn(false);
            return Err(e);
        }
        // AfterTriggerFireDeferred.
        if self.txn.as_ref().is_some_and(|t| {
            !t.borrow().deferred.is_empty() || !t.borrow().deferred_triggers.is_empty()
        }) && let Err(e) = self.with_ctx(&[], |ctx| {
            crate::exec::trigger::fire_deferred(ctx, None, false)?;
            crate::exec::dml::check_deferred(ctx, None, false)
        }) {
            let _ = self.finish_txn(false);
            return Err(e);
        }
        // (As before a commit: what the last triggers raised couldn't be sent. A prepared transaction would stay, with its locks,
        // and nobody would know of it.)
        if let Err(e) = Self::all_was_sent() {
            let _ = self.finish_txn(false);
            return Err(e);
        }
        // XACT_EVENT_PRE_PREPARE: postgres_fdw refuses.
        if let Err(e) = crate::ext::postgres_fdw::connection::pre_prepare(&self.state) {
            let _ = self.finish_txn(false);
            return Err(e);
        }
        self.ensure_txn();
        let tp = self.state.db.twophase();
        let mut reserved = false;
        let r = self.prepare_steps(gid, &mut reserved);
        let info = match r {
            Ok(info) => info,
            Err(e) => {
                match self.txn.take_if(|_| reserved && e.uncertain_ts != 0) {
                    // (In the WAL or not, only recovery knows. The store has stopped.)
                    Some(t) => {
                        let mut t = t.into_inner();
                        t.detach_prepared();
                        tp.unsure(gid, t);
                    }
                    None if reserved => tp.remove(gid),
                    None => {}
                }
                let _ = self.finish_txn(false);
                return Err(e);
            }
        };
        let mut t = self.txn.take().unwrap().into_inner();
        self.state.proc.end();
        t.detach_prepared();
        tp.prepared(&info.gid, t);
        // The rest of a commit's cleanup, as far as the session is concerned (PREPARE acts
        // as COMMIT for settings; cursors of the transaction close).
        self.implicit = false;
        self.status = TxnStatus::Idle;
        self.txn_opts = None;
        self.portals.clear();
        super::cursor::end_transaction(&self.state, false, false);
        self.state.listen_actions.borrow_mut().clear();
        self.state.settings.borrow_mut().end_transaction(true);
        self.state.db.touch();
        Ok(())
    }

    /// PrepareTransaction from PreCommit_CheckForSerializationFailure to EndPrepare: the
    /// checks in Postgres's order, the gid reserved (`reserved` set once it is), the state
    /// record stored.
    fn prepare_steps(&mut self, gid: &str, reserved: &mut bool) -> Result<Info> {
        let txn = self.txn.as_ref().unwrap();
        txn.borrow_mut().prepare_checks()?;
        if self.state.temp_used.get() {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "cannot PREPARE a transaction that has operated on temporary objects",
            ));
        }
        if txn.borrow().has_exported_snapshots() {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "cannot PREPARE a transaction that has exported snapshots",
            ));
        }
        let cat = self.state.db.catalog();
        let info = Info {
            xid: txn.borrow_mut().xid(),
            gid: gid.to_string(),
            prepared_at: crate::types::datetime::Clock::system().now(),
            owner: self.state.current_role(&cat),
            db: self.state.db.oid,
            witnessed: true,
        };
        let id = txn.borrow().id;
        let tp = self.state.db.twophase();
        tp.reserve(info.clone())?;
        *reserved = true;
        // AtPrepare_Notify.
        if !txn.borrow().notifies.is_empty() || !self.state.listen_actions.borrow().is_empty() {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "cannot PREPARE a transaction that has executed LISTEN, UNLISTEN, or NOTIFY",
            ));
        }
        // AtPrepare_Locks.
        if self.state.db.locks.held_by_both(id, self.state.lock_owner) {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "cannot PREPARE while holding both session-level and transaction-level locks on the same object",
            ));
        }
        // EndPrepare: the state record, durable before PREPARE returns. (With the change
        // stream's records and its PREPARE record, when the transaction logs its changes.)
        let rec = txn.borrow().prepared_record(&info)?;
        let writes = info.records(rec);
        let mut txn = txn.borrow_mut();
        super::commit_settings(&self.state, &mut txn);
        crate::repl::log::prepare(&self.state.db, &mut txn, &info, writes)?;
        Ok(info)
    }

    /// FinishPreparedTransaction: commit or roll back prepared transaction `gid`.
    pub(super) fn finish_prepared(&mut self, gid: &str, commit: bool) -> Result<()> {
        let tp = self.state.db.twophase();
        let cat = self.state.db.catalog();
        let user = self.state.current_role(&cat);
        if !commit && tp.discard(gid, cat.is_superuser(user), |db| self.state.cluster.open_shut(db))? {
            return Ok(());
        }
        let (info, mut t) = tp.lock(gid, user, cat.is_superuser(user), self.state.db.oid)?;
        // The finishing backend's settings apply, including after a restart.
        super::commit_settings(&self.state, &mut t);
        let stats = std::mem::take(&mut t.pgstat);
        let r = if commit {
            let kept = t.kept_prepared();
            t.remove_state_record(&info);
            // (A session origin's position goes with the commit, as with any other.)
            let origin = crate::repl::origin::before_commit(&self.state, &mut t);
            let stamp = crate::repl::commit_ts::before_commit(&self.state, &mut t);
            let r = self.state.cluster.commit_in(&mut t).map(|_| ());
            if let Err(e) = r {
                if e.uncertain_ts == 0 {
                    t.pgstat = stats;
                    return Err(self.still_prepared(&info, t, Some(kept), e));
                }
                // (In the WAL or not, only recovery knows. The store has stopped.)
                tp.unsure(gid, t);
                return Err(e);
            }
            if let (Ok(()), Some(o)) = (&r, origin) {
                crate::repl::origin::after_commit(&self.state, o);
            }
            if let (Ok(()), Some(s)) = (&r, stamp) {
                crate::repl::commit_ts::after_commit(&self.state, s);
            }
            r
        } else {
            let mut writes: Vec<_> = info.removals().collect();
            // (And with the rollback record: a session origin's position.)
            let origin = crate::repl::origin::rollback_progress(&self.state);
            if let Some((id, lsn)) = origin {
                writes.push((crate::repl::origin::progress_key(id), Some(bytes::Bytes::copy_from_slice(&lsn.to_be_bytes()))));
            }
            if let Err(e) = crate::repl::log::rollback_prepared(&self.state.db, &t, writes) {
                if e.uncertain_ts == 0 {
                    t.pgstat = stats;
                    return Err(self.still_prepared(&info, t, None, e));
                }
                tp.unsure(gid, t);
                return Err(e);
            }
            t.rollback();
            if let Some(o) = origin {
                crate::repl::origin::after_commit(&self.state, o);
            }
            Ok(())
        };
        tp.remove(gid);
        crate::exec::pgstat::end_prepared(&self.state, stats, commit && r.is_ok(), &self.state.db.catalog());
        r
    }

    /// Prepared transaction `t` was refused with `e` before its commit or rollback record was in
    /// the WAL: it goes back as it was (what a commit took of it from `kept` and its state
    /// record), for another try or the other answer. The error to report.
    fn still_prepared(&self, info: &Info, mut t: crate::txn::Txn, kept: Option<crate::txn::twophase::Kept>, e: Error) -> Error {
        let tp = self.state.db.twophase();
        let store = &self.state.db.store;
        let whole = kept.map_or(Ok(()), |kept| {
            let b = store.get(&crate::txn::twophase::record_key(&info.gid), store.visible_ts())?;
            t.restore_prepared(kept, &b.ok_or_else(|| crate::error::internal("prepared transaction without its state record"))?)
        });
        match whole {
            Ok(()) => {
                tp.prepared(&info.gid, t);
                let again = format!("Transaction \"{}\" is still prepared: finish it with COMMIT PREPARED or ROLLBACK PREPARED.", info.gid);
                let hint = e.hint.as_deref().map_or_else(|| again.clone(), |h| format!("{h}\n{again}"));
                e.hint(hint)
            }
            Err(read) => {
                tracing::warn!(gid = %info.gid, error = %read, "a refused prepared transaction stays locked until a restart");
                tp.stuck(&info.gid, t);
                e.hint(format!("Transaction \"{}\" is still prepared, but its state could not be read: restart the server to finish it.", info.gid))
            }
        }
    }
}
