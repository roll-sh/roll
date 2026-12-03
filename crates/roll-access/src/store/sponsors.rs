//! Sponsors, suspensions and access reviews (docs/permissions.md, "Sponsors, suspending and
//! access reviews"), after Entra Agent ID's sponsors and Okta for AI Agents: a grant no person
//! owns names the person who answers for it; any grant can be suspended (kept whole, refused at
//! the gate) and resumed; and with the policy's `reviews`, sponsors confirm theirs every N days,
//! a missed review suspending it. Every read-then-write here is one write.

use super::*;

/// A suspension's note, at most this many characters.
const NOTE_MAX: usize = 300;

/// What a review scan found ([`Store::review_scan`]): grants newly due (their sponsor is told once
/// per due date), and grants it suspended (past due and the grace).
#[derive(Debug, Default)]
pub struct Reviewed {
    pub due: Vec<Grant>,
    pub suspended: Vec<Grant>,
}

/// When a sponsored grant's review is due: `every_ms` after its clock started, which is its last
/// confirmation (or when it got its sponsor, or was resumed), and never before reviews were turned
/// on (`since`), so turning them on doesn't find every old grant overdue at once.
pub fn review_due_at(g: &Grant, every_ms: i64, since: i64) -> i64 {
    g.reviewed_at.unwrap_or(g.created_at).max(since) + every_ms
}

/// A live grant that isn't suspended, inside a write: `Ok(row)` or the refusal.
fn live_row(c: &code_sql::Conn<'_>, id: &str, now: i64) -> Result<(Option<i64>, Option<String>, Option<String>, String, Option<String>)> {
    let row: Option<(Option<i64>, Option<i64>, Option<i64>, Option<String>, Option<String>, String, Option<String>)> = c
        .query_row("SELECT revoked_at, expires_at, suspended_at, suspended_why, user_id, kind, sponsor FROM grants WHERE id = ?", [id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
        })
        .optional()?;
    let Some((revoked, expires, suspended, why, user, kind, sponsor)) = row else { return Err(Error::NotFound(format!("no token {id}"))) };
    if revoked.is_some() || expires.is_some_and(|e| e <= now) {
        return Err(Error::Conflict("the token is revoked or expired".into()));
    }
    Ok((suspended, why, user, kind, sponsor))
}

impl Store {
    /// Suspend grant `id` (any kind): kept whole, refused at the gate from its next request.
    /// `why` is one of the `SUSPENDED_*`; `by` who did it. 409 if it's already suspended.
    pub fn suspend(&self, id: &str, why: &str, by: &str, note: Option<&str>) -> Result<Grant> {
        let note: Option<String> = note.map(|n| n.chars().filter(|c| !c.is_control()).take(NOTE_MAX).collect::<String>()).filter(|n| !n.trim().is_empty());
        let now = code_sql::now_ms();
        self.db.write(|c| {
            let (suspended, ..) = live_row(c, id, now)?;
            if suspended.is_some() {
                return Err(Error::Conflict("the token is already suspended".into()));
            }
            c.execute("UPDATE grants SET suspended_at = ?, suspended_why = ?, suspended_by = ?, suspended_note = ? WHERE id = ?", params![now, why, by, note, id])?;
            Ok(())
        })?;
        self.get(id)
    }

    /// Resume grant `id`: it works again from its next request, and (a sponsored one) its review's
    /// clock starts again. `allowed` sees why it was suspended and says whether this caller may
    /// lift that, checked in the write. 409 if it isn't suspended.
    pub fn resume(&self, id: &str, allowed: impl Fn(&str) -> Result<()>) -> Result<Grant> {
        let now = code_sql::now_ms();
        self.db.write(|c| {
            let (suspended, why, ..) = live_row(c, id, now)?;
            if suspended.is_none() {
                return Err(Error::Conflict("the token isn't suspended".into()));
            }
            allowed(why.as_deref().unwrap_or(SUSPENDED_ADMIN))?;
            lift(c, id, now)
        })?;
        self.get(id)
    }

    /// Name `sponsor` (a person who can sign in: the caller checks) as who answers for grant `id`,
    /// one no person owns ([`Grant::sponsorable`]). Its review's clock starts now, and one
    /// suspended because its sponsor was offboarded is resumed: someone answers for it again.
    pub fn set_sponsor(&self, id: &str, sponsor: &str) -> Result<Grant> {
        let now = code_sql::now_ms();
        self.db.write(|c| {
            let (_, why, user, kind, _) = live_row(c, id, now)?;
            let decoy: Option<bool> = c.query_row("SELECT decoy FROM grants WHERE id = ?", [id], |r| r.get(0))?;
            if user.is_some() {
                return Err(Error::Conflict("a person's own token needs no sponsor: it's theirs, and it ends when they're offboarded".into()));
            }
            if kind == "workload" || decoy.unwrap_or(false) {
                return Err(Error::Conflict("a workload's or a decoy's token takes no sponsor".into()));
            }
            c.execute("UPDATE grants SET sponsor = ?, reviewed_at = ?, review_told = NULL WHERE id = ?", params![sponsor, now, id])?;
            if why.as_deref() == Some(SUSPENDED_OFFBOARDED) {
                lift(c, id, now)?;
            }
            Ok(())
        })?;
        self.get(id)
    }

    /// Its sponsor confirms grant `id` still needs what it has: the review's clock starts again, and
    /// one suspended for a missed review is resumed. Only a sponsored grant (the caller checks
    /// who).
    pub fn confirm(&self, id: &str) -> Result<Grant> {
        let now = code_sql::now_ms();
        self.db.write(|c| {
            let (_, why, _, _, sponsor) = live_row(c, id, now)?;
            if sponsor.is_none() {
                return Err(Error::Conflict("the token has no sponsor to confirm it: an admin names one first".into()));
            }
            c.execute("UPDATE grants SET reviewed_at = ?, review_told = NULL WHERE id = ?", params![now, id])?;
            if why.as_deref() == Some(SUSPENDED_REVIEW) {
                lift(c, id, now)?;
            }
            Ok(())
        })?;
        self.get(id)
    }

    /// Every live grant `sponsor` sponsors that isn't suspended yet, suspended in one write, why
    /// [`SUSPENDED_OFFBOARDED`]: nothing keeps running with nobody answering for it. The grants as
    /// they are now.
    pub fn suspend_sponsored_by(&self, sponsor: &str) -> Result<Vec<Grant>> {
        let now = code_sql::now_ms();
        let ids = self.db.write(|c| {
            let ids: Vec<String> = c.query(
                "SELECT id FROM grants WHERE sponsor = ? AND revoked_at IS NULL AND suspended_at IS NULL AND (expires_at IS NULL OR expires_at > ?)",
                params![sponsor, now],
                |r| r.get(0),
            )?;
            for id in &ids {
                c.execute("UPDATE grants SET suspended_at = ?, suspended_why = ?, suspended_by = 'roll', suspended_note = NULL WHERE id = ? AND suspended_at IS NULL", params![now, SUSPENDED_OFFBOARDED, id])?;
            }
            Ok::<_, Error>(ids)
        })?;
        ids.iter().map(|id| self.get(id)).collect()
    }

    /// Live grants `sponsor` sponsors (revoked ones aren't theirs to answer for any more).
    pub fn sponsored_by(&self, sponsor: &str) -> Result<Vec<Grant>> {
        Ok(self.db.read(|c| c.query(&format!("SELECT {GRANT_COLUMNS} FROM {GRANT_FROM} WHERE g.sponsor = ? AND g.revoked_at IS NULL ORDER BY g.created_at DESC, g.id"), [sponsor], grant_row))?)
    }

    /// An access review's pass at `now` (the policy's `reviews`: every `every_ms`, a grace of
    /// `grace_ms`, on since `since`), in one write: each sponsored live grant newly due is marked
    /// told (so its sponsor hears once per due date), and each past due and the grace is suspended,
    /// why [`SUSPENDED_REVIEW`]. What it found.
    pub fn review_scan(&self, now: i64, every_ms: i64, grace_ms: i64, since: i64) -> Result<Reviewed> {
        let (due, missed) = self.db.write(|c| {
            let rows: Vec<(String, i64, Option<i64>, Option<i64>)> = c.query(
                "SELECT id, created_at, reviewed_at, review_told FROM grants WHERE sponsor IS NOT NULL AND user_id IS NULL AND kind <> 'workload' AND revoked_at IS NULL \
                 AND suspended_at IS NULL AND (expires_at IS NULL OR expires_at > ?)",
                [now],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            let (mut due, mut missed) = (Vec::new(), Vec::new());
            for (id, created_at, reviewed_at, told) in rows {
                let at = reviewed_at.unwrap_or(created_at).max(since) + every_ms;
                if now > at + grace_ms {
                    c.execute("UPDATE grants SET suspended_at = ?, suspended_why = ?, suspended_by = 'roll', suspended_note = NULL WHERE id = ?", params![now, SUSPENDED_REVIEW, id])?;
                    missed.push(id);
                } else if now >= at && told != Some(at) {
                    c.execute("UPDATE grants SET review_told = ? WHERE id = ?", params![at, id])?;
                    due.push(id);
                }
            }
            Ok::<_, Error>((due, missed))
        })?;
        Ok(Reviewed { due: due.iter().map(|id| self.get(id)).collect::<Result<_>>()?, suspended: missed.iter().map(|id| self.get(id)).collect::<Result<_>>()? })
    }
}

/// A suspension lifted inside a write; the review's clock starts again.
fn lift(c: &code_sql::Conn<'_>, id: &str, now: i64) -> Result<()> {
    c.execute(
        "UPDATE grants SET suspended_at = NULL, suspended_why = NULL, suspended_by = NULL, suspended_note = NULL, reviewed_at = CASE WHEN sponsor IS NULL THEN reviewed_at ELSE ? END, review_told = NULL WHERE id = ?",
        params![now, id],
    )?;
    Ok(())
}
