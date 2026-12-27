//! Time-boxed elevations (docs/members-v1-1.md, "Time-boxed elevation"): a person's ask is an
//! approval (method [`ELEVATE`], grant `session:<usr_…>`), and approving it writes an `elevations`
//! row in the same write. A person's session grant adds the live rows' rules on every request
//! (`Access::session`), never cached, so an elevation lapses at `until` on every node with nothing
//! to revoke.

use super::*;

/// An elevation's approval method.
pub const ELEVATE: &str = "ELEVATE";
/// The route an elevation is asked on (its approval's `route`).
pub const ELEVATIONS_ROUTE: &str = "/v1/access/elevations";
/// How long an ask waits for its approvers (other approvals keep the policy's minutes).
pub const ELEVATION_WAIT_MS: i64 = 24 * 3_600_000;
/// The states an elevation reads as (`Access::elevation_view`).
pub const ELEVATION_STATES: &[&str] = &["unconfirmed", "pending", "active", "ended", "denied", "expired"];
/// How long a token's ask waits for its person to confirm it in their session
/// (`TOKEN_ELEVATION_ASKS_NEED_THE_PERSON`).
pub const UNCONFIRMED_MS: i64 = 15 * 60_000;
/// Unconfirmed asks one person's tokens may have waiting at once (apart from
/// [`ELEVATIONS_PER_PERSON`], which they never fill).
pub const UNCONFIRMED_PER_PERSON: i64 = 2;
/// How long a node holds its claim on telling an elevation's start or end before another retakes it.
pub const CLAIM_MS: i64 = 5 * 60_000;
/// Pending and active elevations one person may have at once.
pub const ELEVATIONS_PER_PERSON: i64 = 5;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS elevations (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    role TEXT NOT NULL,
    environment TEXT,
    reason TEXT NOT NULL,
    approved_by TEXT NOT NULL,
    granted_at INTEGER NOT NULL,
    until INTEGER NOT NULL,
    ended_at INTEGER,
    ended_by TEXT,
    ended_why TEXT,
    noticed INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS elevations_live ON elevations (user_id, until);
CREATE INDEX IF NOT EXISTS elevations_noticed ON elevations (noticed, until);
";

const COLUMNS: &str = "id, user_id, project_id, role, environment, reason, approved_by, granted_at, until, ended_at, ended_by, ended_why";

/// An elevation once it's approved.
#[derive(Clone, Debug, Serialize)]
pub struct ElevationRow {
    /// The approval's `apr_…`.
    pub id: String,
    pub user_id: String,
    pub project_id: String,
    pub role: String,
    pub environment: Option<String>,
    pub reason: String,
    pub approved_by: Vec<String>,
    pub granted_at: i64,
    pub until: i64,
    pub ended_at: Option<i64>,
    pub ended_by: Option<String>,
    pub ended_why: Option<String>,
}

impl ElevationRow {
    /// Live now: started, not ended, before `until`.
    pub fn live(&self, now: i64) -> bool {
        self.ended_at.is_none() && self.until > now
    }

    /// Its role (a row is only ever written with `developer` or `admin`).
    pub fn role(&self) -> roll_auth::roles::Role {
        roll_auth::roles::Role::parse(&self.role).unwrap_or(roll_auth::roles::Role::Viewer)
    }
}

fn row(r: &code_sql::Row<'_>) -> code_sql::Result<ElevationRow> {
    let by: String = r.get(6)?;
    Ok(ElevationRow {
        id: r.get(0)?,
        user_id: r.get(1)?,
        project_id: r.get(2)?,
        role: r.get(3)?,
        environment: r.get(4)?,
        reason: r.get(5)?,
        approved_by: serde_json::from_str(&by).unwrap_or_default(),
        granted_at: r.get(7)?,
        until: r.get(8)?,
        ended_at: r.get(9)?,
        ended_by: r.get(10)?,
        ended_why: r.get(11)?,
    })
}

/// An elevation's approval as deciding reads it: state, expiry, approvers so far, args, grant,
/// project, environment, role.
type Deciding = (String, i64, Option<String>, Option<String>, String, Option<String>, Option<String>, String);

/// A person's ask, before it's stored.
pub struct ElevationAsk<'a> {
    pub user: &'a str,
    pub handle: &'a str,
    pub project: &'a str,
    pub role: &'a str,
    pub environment: Option<&'a str>,
    pub for_ms: i64,
    pub length: &'a str,
    pub reason: &'a str,
    pub summary: String,
    /// The person's token that asked for them (its name), when one did.
    pub via: Option<&'a str>,
    /// Filed `unconfirmed`: it waits [`UNCONFIRMED_MS`] for its person to confirm it in their
    /// session ([`Store::confirm_elevation`]) before anyone else sees it.
    pub unconfirmed: bool,
}

/// The session grant id an elevation's approval is filed under: the person, not one session, so
/// signing out doesn't drop it.
pub fn session_of(user: &str) -> String {
    format!("session:{user}")
}

impl Store {
    /// File an ask: the one already waiting for the same thing comes back (`false`: not new), and
    /// past [`ELEVATIONS_PER_PERSON`] pending or active it's a 409 `limit`. One write.
    pub fn ask_elevation(&self, a: &ElevationAsk<'_>) -> Result<(Approval, bool)> {
        let now = code_sql::now_ms();
        let grant = session_of(a.user);
        let args = json!({ "project": a.project, "role": a.role, "environment": a.environment, "for": a.length, "for_ms": a.for_ms, "reason": a.reason, "via": a.via }).to_string();
        let found = self.db.write(|c| {
            let same: Option<String> = c
                .query_row(
                    // A session's ask never takes a token's unconfirmed draft as its own (59th review, item 5):
                    // only a pending one; a token's ask takes either.
                    &format!("SELECT id FROM approvals WHERE grant_id = ? AND method = ? AND state IN ({}) AND expires_at > ? AND resource = ? AND action = ? AND COALESCE(environment, '') = ? ORDER BY created_at LIMIT 1", if a.unconfirmed { "'pending', 'unconfirmed'" } else { "'pending'" }),
                    params![grant, ELEVATE, now, a.project, a.role, a.environment.unwrap_or("")],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = same {
                return Ok((id, false));
            }
            // Unconfirmed drafts don't fill the person's own limit: they have one of their own.
            if a.unconfirmed {
                let drafts: i64 = c.query_row("SELECT COUNT(*) FROM approvals WHERE grant_id = ? AND method = ? AND state = 'unconfirmed' AND expires_at > ?", params![grant, ELEVATE, now], |r| r.get(0))?;
                if drafts >= UNCONFIRMED_PER_PERSON {
                    return Err(Error::Code(409, "limit", format!("your tokens have {UNCONFIRMED_PER_PERSON} elevation asks waiting for you to confirm: confirm or withdraw one first")));
                }
            }
            let pending: i64 = c.query_row("SELECT COUNT(*) FROM approvals WHERE grant_id = ? AND method = ? AND state = 'pending' AND expires_at > ?", params![grant, ELEVATE, now], |r| r.get(0))?;
            let active: i64 = c.query_row("SELECT COUNT(*) FROM elevations WHERE user_id = ? AND until > ? AND ended_at IS NULL", params![a.user, now], |r| r.get(0))?;
            if pending + active >= ELEVATIONS_PER_PERSON {
                return Err(Error::Code(409, "limit", format!("you have {ELEVATIONS_PER_PERSON} elevations waiting or active: end one, or wait for one to be decided")));
            }
            let id = new_id("apr");
            let (state, wait) = if a.unconfirmed { ("unconfirmed", UNCONFIRMED_MS) } else { ("pending", ELEVATION_WAIT_MS) };
            c.execute(
                &format!("INSERT INTO approvals ({APPROVAL_COLUMNS}) VALUES (?, ?, ?, 'workspace', ?, ?, ?, ?, ?, ?, ?, NULL, ?, NULL, ?, NULL, NULL, ?, ?, ?, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, ?, NULL, NULL)"),
                params![id, grant, a.handle, a.role, a.project, ELEVATE, ELEVATIONS_ROUTE, ELEVATIONS_ROUTE, a.summary, args, state, now, now + wait, format!("elevate:{id}"), a.environment, serde_json::to_string(&crate::decided::AskedBecause::only(crate::decided::AskKind::Elevation)).ok()],
            )?;
            Ok((id, true))
        })?;
        if found.1 {
            self.db.notify_after_commit(crate::APPROVALS_CHANNEL);
        }
        Ok((self.approval(&found.0)?, found.1))
    }

    /// `user`'s live elevations now: one indexed read, never cached.
    pub fn live_elevations(&self, user: &str, now: i64) -> Result<Vec<ElevationRow>> {
        Ok(self.db.read(|c| c.query(&format!("SELECT {COLUMNS} FROM elevations WHERE user_id = ? AND until > ? AND ended_at IS NULL ORDER BY until"), params![user, now], row))?)
    }

    /// One elevation's row, once it was approved.
    pub fn elevation_row(&self, id: &str) -> Result<Option<ElevationRow>> {
        Ok(self.db.read(|c| c.query_row(&format!("SELECT {COLUMNS} FROM elevations WHERE id = ?"), [id], row).optional())?)
    }

    /// Rows for these approvals (a page of them).
    pub fn elevation_rows(&self, ids: &[String]) -> Result<Vec<ElevationRow>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let args: Vec<code_sql::Value> = ids.iter().map(|i| code_sql::Value::Text(i.clone())).collect();
        Ok(self.db.read(|c| c.query(&format!("SELECT {COLUMNS} FROM elevations WHERE id IN ({})", vec!["?"; ids.len()].join(", ")), args.as_slice(), row))?)
    }

    /// The newest elevation approvals: a person's own (`user`), or everyone's, pending or decided.
    pub fn elevation_approvals(&self, user: Option<&str>, limit: usize) -> Result<Vec<Approval>> {
        let limit = limit.clamp(1, 500) as i64;
        let now = code_sql::now_ms();
        let rows = match user {
            Some(u) => self.db.read(|c| c.query(&format!("SELECT {APPROVAL_COLUMNS} FROM approvals WHERE grant_id = ? AND method = ? ORDER BY created_at DESC LIMIT ?"), params![session_of(u), ELEVATE, limit], approval_row))?,
            None => self.db.read(|c| c.query(&format!("SELECT {APPROVAL_COLUMNS} FROM approvals WHERE method = ? ORDER BY created_at DESC LIMIT ?"), params![ELEVATE, limit], approval_row))?,
        };
        Ok(rows
            .into_iter()
            .map(|mut a| {
                if matches!(a.state.as_str(), "pending" | "unconfirmed") && a.expires_at <= now {
                    a.state = "expired".into();
                }
                a
            })
            .collect())
    }

    /// The pending elevation approvals (for whoever may decide them), oldest first.
    pub fn pending_elevations(&self, limit: usize) -> Result<Vec<Approval>> {
        let limit = limit.clamp(1, 500) as i64;
        Ok(self.db.read(|c| c.query(&format!("SELECT {APPROVAL_COLUMNS} FROM approvals WHERE method = ? AND state = 'pending' AND expires_at > ? ORDER BY created_at LIMIT ?"), params![ELEVATE, code_sql::now_ms(), limit], approval_row))?)
    }

    /// Decide an elevation's approval. As [`Store::decide`], and once `enough` says the approvers
    /// are enough, the `elevations` row in the same write: live from now for the length asked,
    /// or ended at once with `not_member` as why when the person isn't a member any more.
    /// `before`: the approvals the caller counted over; another landed since is "moved" (409), and
    /// the caller counts again.
    #[allow(clippy::too_many_arguments)]
    pub fn decide_elevation(&self, id: &str, approve: bool, by: &str, reason: Option<&str>, before: &[String], enough: &dyn Fn(&[String]) -> bool, not_member: Option<&str>) -> Result<Approval> {
        let now = code_sql::now_ms();
        let changed = self.db.write(|c| {
            let found: Option<Deciding> = c
                .query_row("SELECT state, expires_at, approved_by, args, grant_id, resource, environment, action FROM approvals WHERE id = ? AND method = ?", params![id, ELEVATE], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?))
                })
                .optional()?;
            let Some((state, expires_at, so_far, args, grant_id, project, environment, role)) = found else { return Err(Error::NotFound(format!("no approval {id}"))) };
            if state != "pending" {
                return Ok(false);
            }
            if expires_at <= now {
                return Err(Error::Code(409, "expired", "the elevation's request expired: ask again".into()));
            }
            let seq = "(SELECT COALESCE(MAX(decided_seq), 0) + 1 FROM approvals)";
            if !approve {
                c.execute(
                    &format!("UPDATE approvals SET state = 'denied', decided_at = ?, decided_by = ?, reason = ?, expires_at = ?, decided_seq = {seq} WHERE id = ?"),
                    params![now, by, reason, now + APPROVAL_TTL_MS, id],
                )?;
                return Ok(true);
            }
            let mut who: Vec<String> = so_far.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
            if who.iter().any(|w| w == by) {
                return Err(Error::Conflict("you've approved this already: it needs someone else too".into()));
            }
            if who != before {
                return Err(Error::Code(409, "moved", "another approval landed meanwhile".into()));
            }
            who.push(by.to_string());
            let list = serde_json::to_string(&who).unwrap_or_default();
            if !enough(&who) {
                c.execute("UPDATE approvals SET approved_by = ? WHERE id = ?", params![list, id])?;
                return Ok(true);
            }
            let args: Value = args.and_then(|a| serde_json::from_str(&a).ok()).unwrap_or_default();
            let for_ms = args["for_ms"].as_i64().unwrap_or(0).clamp(0, roll_auth::roles::decisions::ELEVATION_MAX_MS);
            let user = grant_id.strip_prefix("session:").unwrap_or(&grant_id).to_string();
            let until = now + for_ms;
            // Shown approved while the elevation lasts.
            c.execute(
                &format!("UPDATE approvals SET state = 'approved', decided_at = ?, decided_by = ?, approved_by = ?, expires_at = ?, decided_seq = {seq} WHERE id = ?"),
                params![now, by, list, until.max(now + APPROVAL_TTL_MS), id],
            )?;
            let (ended_at, ended_by, ended_why) = match not_member {
                Some(why) => (Some(now), Some("roll"), Some(why)),
                None => (None, None, None),
            };
            c.execute(
                &format!("INSERT INTO elevations ({COLUMNS}, noticed, told_start, told_end) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"),
                // One that never started has nothing to tell.
                params![id, user, project.unwrap_or_default(), role, environment, args["reason"].as_str().unwrap_or(""), list, now, until, ended_at, ended_by, ended_why, i64::from(not_member.is_some()), i64::from(not_member.is_some()), i64::from(not_member.is_some())],
            )?;
            Ok(true)
        })?;
        self.db.notify_after_commit(crate::APPROVALS_CHANNEL);
        let a = self.approval(id)?;
        if !changed {
            return Err(Error::Conflict(format!("the approval is {}", a.state)));
        }
        Ok(a)
    }

    /// End a live elevation early: `Ok(None)` when it has ended already (or never started).
    pub fn end_elevation(&self, id: &str, by: &str, why: Option<&str>) -> Result<Option<ElevationRow>> {
        let now = code_sql::now_ms();
        let n = self.db.write(|c| c.execute("UPDATE elevations SET ended_at = ?, ended_by = ?, ended_why = ?, noticed = 1 WHERE id = ? AND ended_at IS NULL AND until > ?", params![now, by, why, id, now]))?;
        if n == 0 {
            return Ok(None);
        }
        self.elevation_row(id)
    }

    /// Confirm `user`'s own unconfirmed ask (their session's call): it's `pending` from now, and
    /// waits [`ELEVATION_WAIT_MS`] for its approvers. `Ok(None)`: not theirs, not unconfirmed, or
    /// past its 15 minutes.
    pub fn confirm_elevation(&self, id: &str, user: &str) -> Result<Option<Approval>> {
        let now = code_sql::now_ms();
        let n = self.db.write(|c| {
            // Confirmed, it counts toward the person's limit like any of their own asks.
            let pending: i64 = c.query_row("SELECT COUNT(*) FROM approvals WHERE grant_id = ? AND method = ? AND state = 'pending' AND expires_at > ?", params![session_of(user), ELEVATE, now], |r| r.get(0))?;
            let active: i64 = c.query_row("SELECT COUNT(*) FROM elevations WHERE user_id = ? AND until > ? AND ended_at IS NULL", params![user, now], |r| r.get(0))?;
            if pending + active >= ELEVATIONS_PER_PERSON {
                return Err(Error::Code(409, "limit", format!("you have {ELEVATIONS_PER_PERSON} elevations waiting or active: end one, or wait for one to be decided")));
            }
            Ok::<_, Error>(c.execute(
                "UPDATE approvals SET state = 'pending', expires_at = ? WHERE id = ? AND method = ? AND grant_id = ? AND state = 'unconfirmed' AND expires_at > ?",
                params![now + ELEVATION_WAIT_MS, id, ELEVATE, session_of(user), now],
            )?)
        })?;
        if n == 0 {
            return Ok(None);
        }
        self.db.notify_after_commit(crate::APPROVALS_CHANNEL);
        self.approval(id).map(Some)
    }

    /// Withdraw a pending ask (its requester ending it before anyone decided): denied by them.
    pub fn withdraw_elevation(&self, id: &str, by: &str, why: Option<&str>) -> Result<bool> {
        let now = code_sql::now_ms();
        let n = self.db.write(|c| {
            c.execute(
                "UPDATE approvals SET state = 'denied', decided_at = ?, decided_by = ?, reason = ?, expires_at = ?, decided_seq = (SELECT COALESCE(MAX(decided_seq), 0) + 1 FROM approvals) WHERE id = ? AND method = ? AND state IN ('pending', 'unconfirmed') AND expires_at > ?",
                params![now, by, why.unwrap_or("withdrawn"), now + APPROVAL_TTL_MS, id, ELEVATE, now],
            )
        })?;
        if n > 0 {
            self.db.notify_after_commit(crate::APPROVALS_CHANNEL);
        }
        Ok(n > 0)
    }

    /// Elevations whose time is up and that nobody has noticed yet, claimed in the same write (so
    /// one node's sweep writes each one's `elevation.expire`).
    pub fn claim_expired_elevations(&self, now: i64) -> Result<Vec<ElevationRow>> {
        self.db.write(|c| {
            let rows = c.query(&format!("SELECT {COLUMNS} FROM elevations WHERE noticed = 0 AND until <= ? ORDER BY until LIMIT 200"), [now], row)?;
            for r in &rows {
                c.execute("UPDATE elevations SET noticed = 1 WHERE id = ?", [&r.id])?;
            }
            Ok::<_, Error>(rows)
        })
    }

    /// The outbox of what follows a start or an end (roll secrets' chain rows): up to 100 starts
    /// and 100 ends nobody has told yet, claimed in one write (a claim time, so one node tells each
    /// while it holds it; one older than [`CLAIM_MS`] is retaken, its node having stopped). They're
    /// marked told only after telling ([`Store::told_elevation`]). `false`: a start, `true`: an end
    /// (ended early, or past `until`).
    pub fn claim_untold_elevations(&self, now: i64) -> Result<Vec<(ElevationRow, bool)>> {
        let stale = now - CLAIM_MS;
        self.db.write(|c| {
            let mut out = Vec::new();
            for r in c.query(&format!("SELECT {COLUMNS} FROM elevations WHERE told_start = 0 AND (claim_start IS NULL OR claim_start < ?) ORDER BY granted_at LIMIT 100"), [stale], row)? {
                c.execute("UPDATE elevations SET claim_start = ? WHERE id = ?", params![now, r.id])?;
                out.push((r, false));
            }
            for r in c.query(&format!("SELECT {COLUMNS} FROM elevations WHERE told_end = 0 AND (ended_at IS NOT NULL OR until <= ?) AND (claim_end IS NULL OR claim_end < ?) ORDER BY until LIMIT 100"), params![now, stale], row)? {
                c.execute("UPDATE elevations SET claim_end = ? WHERE id = ?", params![now, r.id])?;
                out.push((r, true));
            }
            Ok::<_, Error>(out)
        })
    }

    /// A claimed start or end told: never claimed again.
    pub fn told_elevation(&self, id: &str, end: bool) -> Result<()> {
        let col = if end { "told_end" } else { "told_start" };
        self.db.write(|c| c.execute(&format!("UPDATE elevations SET {col} = 1 WHERE id = ?"), [id]))?;
        Ok(())
    }

    /// A claimed start or end whose telling failed: its claim dropped, told again on the next round.
    pub fn untell_elevation(&self, id: &str, end: bool) -> Result<()> {
        let col = if end { "claim_end" } else { "claim_start" };
        self.db.write(|c| c.execute(&format!("UPDATE elevations SET {col} = NULL WHERE id = ?"), [id]))?;
        Ok(())
    }

    /// Every live elevation (for the sweep that ends those whose person left the project).
    pub fn all_live_elevations(&self, now: i64) -> Result<Vec<ElevationRow>> {
        Ok(self.db.read(|c| c.query(&format!("SELECT {COLUMNS} FROM elevations WHERE ended_at IS NULL AND until > ? ORDER BY until LIMIT 1000"), [now], row))?)
    }
}
