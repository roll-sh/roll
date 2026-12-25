//! Maintenance of a table runs as its owner.
//!
//! VACUUM, ANALYZE, CLUSTER, REINDEX, REFRESH and an index's build run functions the table's owner chose (an
//! index's, a statistics object's, a materialized view's), and whoever runs the command, autovacuum's superuser
//! included, didn't. So each such operation is, as a whole and per table, in an `AsOwner`: the current user is the
//! owner, in a security-restricted operation, with search_path `pg_catalog, pg_temp`
//! (SetUserIdAndSecContext(relowner, SECURITY_RESTRICTED_OPERATION), NewGUCNestLevel, RestrictSearchPath). What
//! computes the owner's expressions asks for one, so that a command can't forget it.

use crate::sql::expr::Expr;
use crate::sql::plan::BoundIndex;
use super::state::SessionState;

/// The operation, until it is dropped: then the user, the settings and the restrictions are the caller's again.
#[must_use]
pub struct AsOwner<'a> {
    sess: &'a SessionState,
    /// The settings' nest level.
    level: usize,
}

impl<'a> AsOwner<'a> {
    /// For what computes the values of `indexes` of `owner`'s table on its own account (None: they are columns,
    /// nobody's functions).
    pub fn for_indexes<'i>(sess: &'a SessionState, owner: u32, indexes: impl IntoIterator<Item = &'i BoundIndex>) -> Option<AsOwner<'a>> {
        let own = |ix: &BoundIndex| ix.predicate.is_some() || ix.keys.iter().any(|k| !matches!(k, Expr::Col(..)));
        indexes.into_iter().any(own).then(|| AsOwner::new(sess, owner))
    }

    pub fn new(sess: &'a SessionState, owner: u32) -> AsOwner<'a> {
        sess.definer.borrow_mut().push(owner);
        crate::scoped::checkpoint("session::definer");
        sess.sro.set(sess.sro.get() + 1);
        AsOwner { sess, level: sess.settings.borrow_mut().restrict_search_path() }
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
