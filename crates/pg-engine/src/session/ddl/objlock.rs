//! What a DDL command locks but relations (those: `Ddl::open_locked`), as PostgreSQL 18.6 does.
//!
//! - The object it names (get_object_address's LockDatabaseObject), before anything else: held by
//!   another transaction it is waited for, then looked up again by its name (`lock_named`).
//! - The catalog rows it changes (heap_update's and heap_delete's tuple lock), as it stores them
//!   (`lock_rows`): a row another transaction is changing is waited for, and if that committed the
//!   command fails, "tuple concurrently updated". So nobody else's change can be in the row under the
//!   lock, and the merge of two transactions' catalogs (`txn::catmerge`) has none to decide.

use super::Ddl;
use crate::catalog::rows;
use crate::error::{Error, Result, code};
use crate::txn::locks::{LockMode, RowLockMode, WaitPolicy};
use pg_query::NodeEnum as N;
use pg_query::protobuf as pb;
use pb::ObjectType as O;

/// Kinds whose ALTER ... OWNER TO, RENAME TO and SET SCHEMA go the generic way, through
/// get_object_address (alter.c's ExecRenameStmt, ExecAlterObjectSchemaStmt and ExecAlterOwnerStmt);
/// the others' own functions lock nothing but the row.
fn generic(kind: O) -> bool {
    matches!(
        kind,
        O::ObjectAggregate
            | O::ObjectCollation
            | O::ObjectConversion
            | O::ObjectFunction
            | O::ObjectLanguage
            | O::ObjectOperator
            | O::ObjectOpclass
            | O::ObjectOpfamily
            | O::ObjectProcedure
            | O::ObjectRoutine
            | O::ObjectStatisticExt
            | O::ObjectTablespace
            | O::ObjectTsconfiguration
            | O::ObjectTsdictionary
            | O::ObjectTsparser
            | O::ObjectTstemplate
    )
}

/// The objects `node` names and the mode 18.6 locks them in, relations aside.
fn named(node: &N) -> Option<(O, LockMode, Vec<&pb::Node>)> {
    let kind = |k: i32| O::try_from(k).unwrap_or(O::ObjectTable);
    fn one(o: &Option<Box<pb::Node>>) -> Vec<&pb::Node> {
        o.as_deref().into_iter().collect()
    }
    Some(match node {
        N::CommentStmt(s) => (kind(s.objtype), LockMode::ShareUpdateExclusive, one(&s.object)),
        N::DropStmt(s) => (kind(s.remove_type), LockMode::AccessExclusive, s.objects.iter().collect()),
        N::AlterOwnerStmt(s) if generic(kind(s.object_type)) => (kind(s.object_type), LockMode::AccessExclusive, one(&s.object)),
        N::AlterObjectSchemaStmt(s) if generic(kind(s.object_type)) => (kind(s.object_type), LockMode::AccessExclusive, one(&s.object)),
        N::RenameStmt(s)
            if generic(kind(s.rename_type))
                || matches!(kind(s.rename_type), O::ObjectEventTrigger | O::ObjectFdw | O::ObjectForeignServer | O::ObjectPublication | O::ObjectSubscription) =>
        {
            (kind(s.rename_type), LockMode::AccessExclusive, one(&s.object))
        }
        N::GrantStmt(s) if s.targtype == pb::GrantTargetType::AclTargetObject as i32 => (kind(s.objtype), LockMode::AccessShare, s.objects.iter().collect()),
        _ => return None,
    })
}

impl Ddl<'_, '_> {
    /// Lock the objects `node` names, but relations and what is part of one. (One that isn't there is
    /// the command's to refuse, or to skip.)
    pub(super) fn lock_named(&mut self, node: &N) -> Result<()> {
        let Some((kind, mode, objects)) = named(node) else { return Ok(()) };
        for o in objects {
            let mut last = None;
            while let Some(found) = self.named_object(kind, o) {
                if last == Some(found) {
                    break;
                }
                if let Some((class, oid)) = last {
                    self.unlock_object(class, oid, mode);
                }
                self.lock_object(found.0, found.1, mode)?;
                last = Some(found);
                if !self.moved_on() {
                    break;
                }
                self.refresh_catalog()?;
            }
        }
        Ok(())
    }

    /// The object (class, oid) of `kind` that `o` names, if it is of a kind that is locked and there.
    fn named_object(&mut self, kind: O, o: &pb::Node) -> Option<(u32, u32)> {
        match kind {
            O::ObjectTable
            | O::ObjectView
            | O::ObjectMatview
            | O::ObjectSequence
            | O::ObjectForeignTable
            | O::ObjectIndex
            | O::ObjectColumn
            | O::ObjectAttribute
            | O::ObjectRule
            | O::ObjectTrigger
            | O::ObjectPolicy
            | O::ObjectTabconstraint
            | O::ObjectDomconstraint => None,
            _ => self.object_address(kind, Some(o)).ok(),
        }
    }

    fn unlock_object(&self, class: u32, oid: u32, mode: LockMode) {
        let key = crate::txn::locks::object_key(self.object_database(class), class, oid, 0);
        self.ctx.txn.borrow_mut().unlock(&key, mode);
    }

    /// Lock the rows this command's changes update, as heap_update and heap_delete do (`rows`). One
    /// that a transaction it waited for changed: "tuple concurrently updated" (or deleted).
    pub(super) fn lock_rows(&mut self) -> Result<()> {
        let mine = rows::updated(&self.synced, &self.cat);
        let mut waited = Vec::new();
        for &(class, oid) in &mine {
            if rows::shared(class) {
                // (In every database: `sharedlocks`. `sub` 1: the row, not the object.)
                let key = crate::txn::locks::object_key(0, class, oid, 1);
                let before = self.ctx.txn.borrow().catalog().version;
                self.ctx.sess.cluster.lock_shared(&mut self.ctx.txn.borrow_mut(), &key, LockMode::Exclusive)?;
                if self.ctx.txn.borrow().catalog().version != before {
                    waited.push((class, oid));
                }
                continue;
            }
            let mut txn = self.ctx.txn.borrow_mut();
            let mode = RowLockMode::NoKeyUpdate;
            if !txn.lock_catalog_row_or(class, oid, mode, true, WaitPolicy::SkipLocked)? {
                txn.lock_catalog_row(class, oid, mode, true)?;
                waited.push((class, oid));
            }
        }
        if waited.is_empty() || !self.moved_on() {
            return Ok(());
        }
        let now = self.ctx.catalog();
        let theirs = rows::updated(&self.synced, &now);
        for row in waited.iter().filter(|r| theirs.contains(r)) {
            let what = if rows::there(&now, *row) { "updated" } else { "deleted" };
            return Err(Error::new(code::INTERNAL_ERROR, format!("tuple concurrently {what}")));
        }
        Ok(())
    }
}
