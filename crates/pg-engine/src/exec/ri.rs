//! Who a foreign key's queries run as.
//!
//! Its triggers read and change a table that needn't be the user's: ri_PerformCheck runs their queries as the
//! owner of that table. So the owner's privileges are the ones checked, and what the change runs (the table's
//! triggers, defaults, CHECKs, generated columns) runs with the owner's rights, not with those of whoever
//! touched the other table.

use super::ExecCtx;
use crate::catalog::acl::{self, ObjKind};
use crate::catalog::{Catalog, Table};
use crate::error::{Error, Frame, Result, code};
use crate::session::state::Acting;
use crate::sql::binder::perms::{Perms, RelPerm, check_privileges};

/// What a query does to the table, besides reading its key columns.
pub(super) enum Does<'a> {
    Read,
    /// `SELECT 1 .. FOR KEY SHARE`.
    Lock,
    Delete,
    /// `UPDATE .. SET` of these columns.
    Update(&'a [usize]),
}

/// One query of a foreign key: the constraint (0: one that isn't kept), and which of its queries it is. The two
/// decide which columns it reads and sets.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Asked(pub u32, pub Query);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Query {
    /// A referencing row's key.
    Check,
    /// NO ACTION's look for another row that has the key now.
    Again,
    /// The rows that reference a key.
    Referenced,
    /// NO ACTION with PERIOD: the referenced table's part.
    Covered,
    /// ON DELETE CASCADE.
    Delete,
    /// ON DELETE SET NULL or DEFAULT, of some of the columns maybe.
    Unset,
    /// ON UPDATE's.
    Update,
}

/// A query found allowed: by the catalog of this version (which has every role, membership and ACL; versions are
/// never used twice), for the role, of the table.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Allowed {
    version: u64,
    role: u32,
    table: u32,
    asked: Asked,
}

/// The queries a session keeps as allowed: a statement's rows ask the same few again.
const KEPT: usize = 4;

/// Be the owner of `t` until the guard goes, once the owner is found to have the rights to `query`, which
/// reads the key columns `key`.
pub(super) fn as_owner<'a>(asked: Asked, t: &Table, key: &[usize], does: Does, query: impl FnOnce(&Catalog) -> Frame, ctx: &'a ExecCtx) -> Result<Acting<'a>> {
    require(asked, t.owner, t, key, does, query, ctx)?;
    Ok(ctx.sess.acting_for_key(t.owner))
}

/// What `as_owner` asks of `role`: once for the rows of a statement, and again when the catalog changed.
pub(super) fn require(asked: Asked, role: u32, t: &Table, key: &[usize], does: Does, query: impl FnOnce(&Catalog) -> Frame, ctx: &ExecCtx) -> Result<()> {
    let now = Allowed { version: ctx.catalog_version(), role, table: t.oid, asked };
    if asked.0 != 0 && ctx.sess.keys_allowed.borrow().contains(&now) {
        return Ok(());
    }
    match ctx.with_catalog(|cat| denied(role, t, key, does, cat, ctx).map(|e| (e, query(cat)))) {
        None => {
            let mut kept = ctx.sess.keys_allowed.borrow_mut();
            kept.truncate(KEPT - 1);
            kept.insert(0, now);
            Ok(())
        }
        Some(((e, named), frame)) => {
            // (A schema is denied where the query names it, which is the first thing it names.)
            let at = match &frame {
                Frame::Query { text, .. } if named => text.find('"'),
                _ => None,
            };
            let e = match at {
                Some(at) => e.position(at as u32 + 1),
                None => e,
            };
            ctx.sess.framed(frame, |_| Err(e))
        }
    }
}

/// (True: in finding the table, not in running the query.)
fn denied(role: u32, t: &Table, key: &[usize], does: Does, cat: &Catalog, ctx: &ExecCtx) -> Option<(Error, bool)> {
    if cat.is_superuser(role) {
        return None;
    }
    // (A temporary table's schema is the session's own.)
    if !t.temporary && !uses_schema(cat, t.schema, role, ctx) {
        let e = Error::new(code::INSUFFICIENT_PRIVILEGE, format!("permission denied for schema {}", cat.schema_name(t.schema)));
        return Some((e, true));
    }
    // (Nothing granted or revoked: the owner's.)
    if role == t.owner && cat.acl(ObjKind::Table, t.oid, 0).is_none() {
        return None;
    }
    let nums = |cols: &[usize]| cols.iter().map(|c| *c as i16 + 1).collect();
    let mut need = RelPerm { oid: t.oid, as_user: Some(role), select_cols: nums(key), ..Default::default() };
    match does {
        Does::Read => {}
        Does::Lock => need.privs = acl::UPDATE,
        Does::Delete => need.privs = acl::DELETE,
        Does::Update(set) => (need.privs, need.update_cols) = (acl::UPDATE, nums(set)),
    }
    check_privileges(&Perms { rels: vec![need], ..Default::default() }, cat, ctx).err().map(|e| (e, false))
}

/// RI_Initial_Check's: whether the current user may check a new key's rows in one query. Else each row is looked
/// up as its trigger does.
pub(crate) fn may_check_at_once(t: &Table, key: &[usize], ctx: &ExecCtx) -> bool {
    let me = ctx.current_user();
    ctx.with_catalog(|cat| {
        let bypass = cat.is_superuser(me) || cat.roles.get(&me).is_some_and(|r| r.bypass_rls);
        (bypass || !t.rls || cat.has_privs_of_role(me, t.owner, ctx.sess.db_owner(cat))) && denied(me, t, key, Does::Read, cat, ctx).is_none()
    })
}

/// USAGE of a schema. (The usual one, `public`, is everybody's.)
fn uses_schema(cat: &Catalog, schema: u32, role: u32, ctx: &ExecCtx) -> bool {
    let everybody = cat.acl(ObjKind::Schema, schema, 0).is_some_and(|a| a.iter().any(|i| i.grantee == 0 && i.privs & acl::USAGE != 0));
    everybody || cat.obj_mask(ObjKind::Schema, schema, role, ctx.sess.db_owner(cat)).0 & acl::USAGE != 0
}
