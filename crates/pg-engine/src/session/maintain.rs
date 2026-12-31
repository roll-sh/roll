//! Maintenance of a table runs as its owner.
//!
//! VACUUM, ANALYZE, CLUSTER, REINDEX, REFRESH and an index's build run functions the table's owner chose (an
//! index's, a statistics object's, a materialized view's), and whoever runs the command, autovacuum's superuser
//! included, didn't. So each such operation is, as a whole and per table, in an `AsOwner`: the current user is the
//! owner, in a security-restricted operation, with search_path `pg_catalog, pg_temp`
//! (SetUserIdAndSecContext(relowner, SECURITY_RESTRICTED_OPERATION), NewGUCNestLevel, RestrictSearchPath).
//!
//! It covers what the owner's expressions are BOUND to as well as what they compute: an SQL function's body is bound
//! with the expression that calls it, and a name in it found by the caller's search_path is the caller's function,
//! run as the owner. So commands work in a context made inside the operation (`Ddl::as_owner`, `Operation`), and
//! refuse an index expression that wasn't bound there (`check_bound_as_owner`).
//!
//! What a mere reader needs computed (a size, a search structure) isn't an operation of the owner's at all:
//! `exec::derive`.

use super::state::SessionState;
use crate::catalog::{Catalog, Table};
use crate::error::{Error, Result, code};
use crate::exec::ExecCtx;
use crate::sql::binder::Binder;
use crate::sql::expr::Expr;
use crate::sql::plan::BoundIndex;
use crate::types::Value;
use std::cell::RefCell;
use std::sync::Arc;

/// The operation, until it is dropped: then the user, the settings and the restrictions are the caller's again.
#[must_use]
pub struct AsOwner<'a> {
    sess: &'a SessionState,
    /// The settings' nest level.
    level: usize,
}

impl<'a> AsOwner<'a> {
    pub fn new(sess: &'a SessionState, owner: u32) -> AsOwner<'a> {
        sess.definer.borrow_mut().push(owner);
        crate::scoped::checkpoint("session::definer");
        sess.sro.set(sess.sro.get() + 1);
        // (RestrictSearchPath is for whoever runs the command. An upgrade is nobody's command: what it looks at again was
        // computed by sessions that had a path, and their functions may find each other by it.)
        let own = sess.upkeep.get().then(|| sess.path_of(owner));
        let mut settings = sess.settings.borrow_mut();
        let level = match own {
            Some(path) => settings.restrict_search_path_to(&path),
            None => settings.restrict_search_path(),
        };
        drop(settings);
        AsOwner { sess, level }
    }
}

impl Drop for AsOwner<'_> {
    fn drop(&mut self) {
        // (Borrowed only when a panic unwinds: `SessionState::clear_running` clears all of it then.)
        if let Ok(mut s) = self.sess.settings.try_borrow_mut() {
            s.pop_restricted(self.level);
        }
        self.sess.sro.set(self.sess.sro.get().saturating_sub(1));
        if let Ok(mut d) = self.sess.definer.try_borrow_mut() {
            d.pop();
        }
    }
}

/// `f` as an operation of `owner`'s, in a context made inside it.
pub fn as_owner<T>(caller: &ExecCtx, owner: u32, f: impl FnOnce(&ExecCtx) -> Result<T>) -> Result<T> {
    let _owner = AsOwner::new(caller.sess, owner);
    let ctx = caller.resynced();
    let r = f(&ctx);
    ctx.take_input_notices();
    caller.notices.borrow_mut().append(&mut ctx.notices.borrow_mut());
    r
}

/// The owner's index values in a command that does something else as its caller (a table's rewrite: the new rows are
/// the caller's to compute): each is bound and computed in the operation, entered for it.
pub struct Operation<'a> {
    owner: u32,
    caller: &'a ExecCtx<'a>,
    /// Made inside the operation.
    ctx: ExecCtx<'a>,
    /// What failed first, for a command that goes on without the values and fails with it later (`or_later`).
    late: Option<RefCell<Option<Error>>>,
}

impl<'a> Operation<'a> {
    pub fn new(caller: &'a ExecCtx<'a>, owner: u32) -> Operation<'a> {
        let _owner = AsOwner::new(caller.sess, owner);
        Operation { owner, caller, ctx: caller.refreshed(), late: None }
    }

    /// The same, whose first failure is kept for the end of the command (`failed`): nothing is computed after it. `already`: it has
    /// failed before it began.
    pub fn or_later(caller: &'a ExecCtx<'a>, owner: u32, already: Option<Error>) -> Operation<'a> {
        Operation { late: Some(RefCell::new(already)), ..Operation::new(caller, owner) }
    }

    /// What failed (`or_later`).
    pub fn failed(self) -> Option<Error> {
        self.late.and_then(RefCell::into_inner)
    }

    /// `r`, or `without` where the command goes on without it.
    fn kept<T>(&self, r: Result<T>, without: T) -> Result<T> {
        match (r, &self.late) {
            (Err(e), Some(late)) => {
                late.borrow_mut().get_or_insert(e);
                Ok(without)
            }
            (r, _) => r,
        }
    }

    fn has_failed(&self) -> bool {
        self.late.as_ref().is_some_and(|l| l.borrow().is_some())
    }

    /// The indexes of `t` as `cat` has them.
    pub fn bound_indexes(&self, t: &Arc<Table>, cat: Arc<Catalog>) -> Result<Vec<BoundIndex>> {
        if self.has_failed() {
            return Ok(Vec::new());
        }
        let _owner = AsOwner::new(self.ctx.sess, self.owner);
        let mut b = Binder::new(&self.ctx, Vec::new());
        b.cat = cat;
        self.kept(b.bound_indexes(t), Vec::new())
    }

    /// `ix`'s values of `row` (None: it leaves the row out).
    pub fn index_values(&self, ix: &BoundIndex, row: &[Value]) -> Result<Option<Vec<Value>>> {
        if columns_only(ix) {
            return crate::exec::dml::index_values(ix, row, &self.ctx);
        }
        if self.has_failed() {
            return Ok(None);
        }
        let _owner = AsOwner::new(self.ctx.sess, self.owner);
        check_bound_as_owner(ix, &self.ctx)?;
        let r = crate::exec::dml::index_values(ix, row, &self.ctx);
        self.ctx.take_input_notices();
        self.caller.notices.borrow_mut().append(&mut self.ctx.notices.borrow_mut());
        self.kept(r, None)
    }

    /// `exec::dml::class_duplicate`: the functions of `ix`'s operator classes compare its keys, columns or not.
    pub fn class_duplicate(&self, ix: &BoundIndex, keys: Vec<Vec<Value>>) -> Result<Option<Vec<Value>>> {
        if ix.by_class.is_none() || self.has_failed() {
            return Ok(None);
        }
        let _owner = AsOwner::new(self.ctx.sess, self.owner);
        let _current = super::current::enter(&self.ctx);
        let r = crate::exec::dml::class_duplicate(ix, keys, &self.ctx);
        self.ctx.take_input_notices();
        self.caller.notices.borrow_mut().append(&mut self.ctx.notices.borrow_mut());
        self.kept(r, None)
    }
}

/// Nothing of the owner's to compute.
pub fn columns_only(ix: &BoundIndex) -> bool {
    ix.predicate.is_none() && ix.keys.iter().all(|k| matches!(k, Expr::Col(..)))
}

/// Whether what `ctx` binds has its names looked up as an operation of an owner's has them.
pub fn binds_as_owner(ctx: &ExecCtx) -> bool {
    ctx.sess.security_restricted() && ctx.sess.settings.borrow().is_restricted() && !ctx.path_stale()
}

/// A command computes the owner's expressions as the owner, from what was bound as the owner, or not at all.
pub fn check_bound_as_owner(ix: &BoundIndex, ctx: &ExecCtx) -> Result<()> {
    if columns_only(ix) || (ix.as_owner && ctx.sess.security_restricted()) {
        return Ok(());
    }
    Err(crate::error::internal(format!("index {} is computed outside its owner's operation", ix.index.oid)))
}

/// DefineRelation's: a security-restricted operation makes no temporary relation. It would stay in front of the
/// caller's own tables in their search path.
pub fn check_temp(sess: &SessionState) -> Result<()> {
    if sess.security_restricted() {
        return Err(refused("cannot create temporary table"));
    }
    Ok(())
}

/// CheckRestrictedOperation: nor does it touch what else is the session's.
pub fn check_utility(sess: &SessionState, node: &pg_query::NodeEnum) -> Result<()> {
    use pg_query::NodeEnum as N;
    if !sess.security_restricted() {
        return Ok(());
    }
    let what = match node {
        N::PrepareStmt(_) => "PREPARE",
        N::DeallocateStmt(_) => "DEALLOCATE",
        N::ClosePortalStmt(_) => "CLOSE",
        N::ListenStmt(_) => "LISTEN",
        N::UnlistenStmt(_) => "UNLISTEN",
        N::DiscardStmt(_) => "DISCARD",
        _ => return Ok(()),
    };
    Err(refused(&format!("cannot execute {what}")))
}

fn refused(what: &str) -> Error {
    Error::new(code::INSUFFICIENT_PRIVILEGE, format!("{what} within security-restricted operation"))
}
