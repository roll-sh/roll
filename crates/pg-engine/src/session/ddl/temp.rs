//! The server's own drops of temporary objects: what a session leaves in its pg_temp when it ends or says DISCARD
//! (RemoveTempRelations), and ON COMMIT DROP (PreCommit_on_commit_actions).
//!
//! They aren't DROP commands: performDeletion with PERFORM_DELETION_INTERNAL. So no event trigger sees or refuses
//! them, a read-only transaction may make them, nobody's rights are asked, nothing is said, and it is all one step of the
//! transaction it is in. (They were `DROP ... CASCADE` texts, a commit after each, for the kinds somebody had thought of:
//! an event trigger kept a session's tables from going with it, or failed the COMMIT of a transaction with an ON
//! COMMIT DROP table; composite types, ranges, operators and others stayed for good.)

use super::objects::Deletion;
use super::{Ddl, table::lockmode};
use crate::catalog::depend::{Addr, REL, TYPE, temporary_default, temporary_objects};
use crate::error::Result;
use crate::exec::ExecCtx;
use std::collections::BTreeSet;

/// Which temporary objects go.
#[derive(Clone, Debug)]
pub(crate) enum TempDrop {
    /// Everything in these proc array slots' temporary schemas. An extension that has one of them for a member stays
    /// (PERFORM_DELETION_SKIP_EXTENSIONS): else the session's end drops it, and with it the columns of its types in
    /// everybody's tables.
    Slots(Vec<i32>),
    /// These tables, whose transaction commits. (Here the extension does go, as in PostgreSQL.)
    OnCommit(Vec<u32>),
}

/// The transaction may write while this is there, a read-only one too.
pub(crate) struct Writable<'c, 'a>(&'c ExecCtx<'a>, bool);

impl<'c, 'a> Writable<'c, 'a> {
    pub(crate) fn new(ctx: &'c ExecCtx<'a>) -> Self {
        let was = std::mem::replace(&mut ctx.txn.borrow_mut().read_only, false);
        Writable(ctx, was)
    }
}

impl Drop for Writable<'_, '_> {
    fn drop(&mut self) {
        // (Unwinding from a panic taken while it was borrowed: that transaction is over.)
        if let Ok(mut t) = self.0.txn.try_borrow_mut() {
            t.read_only = self.1;
        }
    }
}

/// DISCARD TEMP: the session's own temporary objects, whoever the current user is.
pub(crate) fn discard(ctx: &ExecCtx) -> Result<()> {
    let own = ctx.sess.proc.number();
    if temporary_objects(&ctx.catalog(), |s| s == own).is_empty() {
        return Ok(());
    }
    ctx.sess.definer.borrow_mut().push(crate::catalog::BOOTSTRAP_SUPERUSER_OID);
    let r = drop_temporary(ctx, &TempDrop::Slots(vec![own]));
    ctx.sess.definer.borrow_mut().pop();
    r
}

pub(crate) fn drop_temporary(ctx: &ExecCtx, what: &TempDrop) -> Result<()> {
    let _writable = Writable::new(ctx);
    // (As before any command: `execute`.)
    super::apply_rewrite_views(ctx, None)?;
    let mut d = Ddl::new(ctx, "");
    // (Dependencies reach a partition whose detach is pending too.)
    d.cat.unview();
    let mut locked: BTreeSet<Addr> = BTreeSet::new();
    let roots = loop {
        let roots: Vec<Addr> = match what {
            TempDrop::Slots(slots) => temporary_objects(&d.cat, |s| slots.contains(&s)),
            TempDrop::OnCommit(tables) => {
                tables.iter().filter(|t| d.cat.tables.contains_key(t)).map(|t| (REL, *t, 0)).collect()
            }
        };
        // AcquireDeletionLock of each; then what others committed while one was waited for.
        for r in roots.iter().filter(|r| locked.insert(**r)) {
            match r.0 {
                REL => {
                    d.note_lock_ok(r.1, lockmode::ACCESS_EXCLUSIVE)?;
                }
                class => d.lock_object(class, r.1, crate::txn::locks::LockMode::AccessExclusive)?,
            }
        }
        if !d.moved_on() {
            break roots;
        }
        d.refresh_catalog()?;
        d.cat.unview();
    };
    // The default privileges somebody set for the schema depend on it: a later session's tables there had them.
    let mut set = false;
    if let TempDrop::Slots(slots) = what {
        let theirs: BTreeSet<u32> =
            d.cat.default_acls.iter().filter(|a| temporary_default(&d.cat, a, |s| slots.contains(&s))).map(|a| a.oid).collect();
        set = !theirs.is_empty();
        d.cat.default_acls.retain(|a| !theirs.contains(&a.oid));
    }
    if roots.is_empty() {
        return if set { d.save() } else { Ok(()) };
    }
    // (XACT_FLAGS_ACCESSEDTEMPNAMESPACE, by their relation_open: such a transaction can't be prepared. A composite type has
    // a relation. Another type or a function alone doesn't count, in PostgreSQL either.)
    if roots.iter().any(|r| r.0 == REL || (r.0 == TYPE && d.cat.composites.contains_key(&r.1))) {
        ctx.sess.temp_used.set(true);
    }
    let am_before = d.am_index_storage();
    d.drop_objects_as(&roots, true, Deletion::Internal { keep_extensions: !matches!(what, TempDrop::OnCommit(_)) })?;
    d.save()?;
    d.rebuild_renewed_am_indexes(&am_before)
}
