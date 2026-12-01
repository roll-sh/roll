//! The grants "who can" goes through (`crate::reach`): one read of them all.

use super::*;

impl Store {
    /// Every grant that's neither revoked nor expired, workloads too, by id: one pass, whatever
    /// the number. Decoys, pending ones and ones not started yet are here; the caller asks
    /// `Access::standing` of each.
    pub fn unexpired(&self, now: i64) -> Result<Vec<Grant>> {
        Ok(self.db.read(|c| c.query(&format!("SELECT {GRANT_COLUMNS} FROM {GRANT_FROM} WHERE g.revoked_at IS NULL AND (g.expires_at IS NULL OR g.expires_at > ?) ORDER BY g.id"), [now], grant_row))?)
    }
}
