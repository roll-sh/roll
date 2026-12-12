//! Cutting a person off at once (docs/permissions.md, "Cutting a person off"): everything of
//! theirs roll-access holds, revoked in one write, and when, for products' other nodes. Their sessions and their sign-ins to the
//! gateway's upstreams are other products' and end after it (`Access::revoke_person`).

use super::*;

/// What [`Store::revoke_person`] ended: the grants it revoked (newest first), by kind, and the
/// pending approvals it closed.
#[derive(Debug, Default)]
pub struct PersonRevoked {
    pub revoked: Vec<Grant>,
    pub tokens: usize,
    pub connections: usize,
    pub machine_clients: usize,
    pub approvals: usize,
}

/// How long a cut-off's time is kept: nothing a product holds open of a person's lasts longer.
pub const CUT_OFF_KEPT_MS: i64 = 24 * 3_600_000;

impl Store {
    /// The people cut off at `since` (unix ms) or later, and when, as any node recorded it.
    pub fn cut_offs_since(&self, since: i64) -> Result<Vec<(String, i64)>> {
        Ok(self.db.query("SELECT user_id, at FROM person_cut_offs WHERE at >= ?", [since], |r| Ok((r.get(0)?, r.get(1)?)))?)
    }

    /// Every live token, OAuth connection and machine client `user` owns, revoked in one write with
    /// `why` (their secrets gone, and every token exchanged from them), and every pending approval
    /// of any grant of theirs closed ([`ENDED_CUT_OFF`]). Not workload tokens: they end on their
    /// own within minutes. A second call finds nothing live and ends nothing.
    pub fn revoke_person(&self, user: &str, why: &str) -> Result<PersonRevoked> {
        let why: String = why.chars().filter(|c| !c.is_control()).take(300).collect();
        let now = code_sql::now_ms();
        let (ids, mut out) = self.db.write(|c| {
            let mut out = PersonRevoked::default();
            // When, for every node of every product that holds something of theirs open (roll
            // apps' shells, commands and tunnels): whichever node takes this call.
            c.execute("DELETE FROM person_cut_offs WHERE at < ?", [now - CUT_OFF_KEPT_MS])?;
            c.execute("INSERT INTO person_cut_offs (user_id, at) VALUES (?, ?) ON CONFLICT (user_id) DO UPDATE SET at = excluded.at WHERE excluded.at > person_cut_offs.at", params![user, now])?;
            // Approvals first, so each card says why: the person was cut off, not one token revoked.
            let all: Vec<String> = c.query("SELECT id FROM grants WHERE user_id = ?", [user], |r| r.get(0))?;
            for id in &all {
                out.approvals += end_approvals(c, id, now, ENDED_CUT_OFF)?;
            }
            let live: Vec<(String, String, bool)> = c.query(
                "SELECT g.id, g.kind, EXISTS (SELECT 1 FROM oauth_clients o WHERE o.grant_id = g.id AND o.confidential = 1) FROM grants g \
                 WHERE g.user_id = ? AND g.kind <> 'workload' AND g.parent IS NULL AND g.revoked_at IS NULL ORDER BY g.created_at DESC, g.id",
                [user],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            let mut ids = Vec::new();
            // What was exchanged from each goes with it (`revoke_children`).
            for (id, kind, machine) in live {
                if c.execute("UPDATE grants SET revoked_at = ?, revoked_why = ? WHERE id = ? AND revoked_at IS NULL", params![now, why, id])? == 0 {
                    continue;
                }
                c.execute("DELETE FROM grant_secrets WHERE grant_id = ?", [id.as_str()])?;
                revoke_children(c, &id, now, &why)?;
                match (kind.as_str(), machine) {
                    (_, true) => out.machine_clients += 1,
                    ("oauth", _) => out.connections += 1,
                    _ => out.tokens += 1,
                }
                ids.push(id);
            }
            Ok::<_, Error>((ids, out))
        })?;
        self.db.notify_after_commit(crate::APPROVALS_CHANNEL);
        out.revoked = ids.iter().map(|id| self.get(id)).collect::<Result<_>>()?;
        Ok(out)
    }
}
