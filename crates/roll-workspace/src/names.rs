//! Org names (docs/orgs.md, "Names"): how fast one person takes new ones, and how long a name an
//! org gave up stays its own.
//!
//! There's no limit on how many orgs somebody has. What's held back is taking names quickly
//! ([`AT_ONCE`] at once, then one every [`EVERY_MS`]), as crates.io does for new crates. A name an
//! org was renamed from or deleted with is kept for [`HOLD_MS`] for whoever had it, so nobody else
//! answers at the links that still lead there. Both are decided in the write that takes the name.

use crate::members::Actor;
use crate::orgs::{OrgRole, role_in};
use crate::{Error, Refusal, Result, Workspace};
use code_sql::{Conn, OptionalExtension, params};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS org_name_holds (
    name TEXT PRIMARY KEY,
    org_id TEXT NOT NULL,
    person TEXT,
    until INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS org_name_holds_org ON org_name_holds (org_id);
CREATE TABLE IF NOT EXISTS org_name_pace (
    person TEXT PRIMARY KEY,
    at INTEGER NOT NULL
) WITHOUT ROWID;
";

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;
/// How many new names a person takes one after another.
pub const AT_ONCE: i64 = 5;
/// After those, one more each.
pub const EVERY_MS: i64 = DAY_MS;
/// How long a name stays its org's after a rename, or whoever deleted the org's.
pub const HOLD_MS: i64 = 90 * DAY_MS;

/// "3 days", "5 hours", "an hour".
fn span(ms: i64) -> String {
    let (hours, days) = ((ms + HOUR_MS - 1) / HOUR_MS, (ms + DAY_MS - 1) / DAY_MS);
    match (days, hours) {
        (d, h) if h > 48 => format!("{d} days"),
        (_, h) if h > 1 => format!("{h} hours"),
        _ => "an hour".into(),
    }
}

/// How long `name` is still kept for somebody other than `user` (`None`: it isn't).
fn kept_from(c: &Conn<'_>, now: i64, name: &str, user: Option<&str>) -> Result<Option<i64>> {
    let hold: Option<(String, Option<String>, i64)> =
        c.query_row("SELECT org_id, person, until FROM org_name_holds WHERE name = ? AND until > ?", params![name, now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
    let Some((org, person, until)) = hold else { return Ok(None) };
    let theirs = match user {
        None => false,
        Some(u) => person.as_deref() == Some(u) || role_in(c, &org, u)?.is_some_and(|r| r >= OrgRole::Admin),
    };
    Ok((!theirs).then_some(until - now))
}

fn kept(name: &str, left: i64) -> String {
    format!("{name} was another organisation's until lately: it's free again in {}", span(left))
}

/// Whether `actor` may take `name` for an org now, and whether it counts as a new one (a name that
/// was theirs, and the operator's, don't).
pub(crate) fn may_take(c: &Conn<'_>, now: i64, actor: &Actor, name: &str) -> Result<bool> {
    if actor.is_operator() {
        return Ok(false);
    }
    if let Some(left) = kept_from(c, now, name, actor.user.as_deref())? {
        return Err(Error::Refused(Refusal { status: 409, code: "taken".into(), message: kept(name, left) }));
    }
    if c.query_row("SELECT 1 FROM org_name_holds WHERE name = ? AND until > ?", params![name, now], |r| r.get::<_, i64>(0)).optional()?.is_some() {
        return Ok(false);
    }
    let wait = next_at(c, now, actor)? - now - (AT_ONCE - 1) * EVERY_MS;
    if wait > 0 {
        return Err(Error::Refused(Refusal {
            status: 429,
            code: "too_fast".into(),
            message: format!("You took {AT_ONCE} new names lately. You can take the next one in {}", span(wait)),
        }));
    }
    Ok(true)
}

fn who(actor: &Actor) -> &str {
    actor.user.as_deref().unwrap_or(&actor.id)
}

/// When `actor`'s names so far are all made up for: each new one moves it by [`EVERY_MS`].
fn next_at(c: &Conn<'_>, now: i64, actor: &Actor) -> Result<i64> {
    let at: Option<i64> = c.query_row("SELECT at FROM org_name_pace WHERE person = ?", [who(actor)], |r| r.get(0)).optional()?;
    Ok(at.unwrap_or(now).max(now))
}

/// `actor` takes `name` for an org, in the caller's write.
pub(crate) fn take(c: &Conn<'_>, now: i64, actor: &Actor, name: &str) -> Result<()> {
    if may_take(c, now, actor, name)? {
        let at = next_at(c, now, actor)? + EVERY_MS;
        c.execute("INSERT INTO org_name_pace (person, at) VALUES (?, ?) ON CONFLICT (person) DO UPDATE SET at = excluded.at", params![who(actor), at])?;
    }
    c.execute("DELETE FROM org_name_holds WHERE name = ? OR until <= ?", params![name, now])?;
    Ok(())
}

/// Org `org` was renamed from `name`: it's kept for it, in the caller's write.
pub(crate) fn keep(c: &Conn<'_>, now: i64, org: &str, name: &str, person: Option<&str>) -> Result<()> {
    c.execute(
        "INSERT INTO org_name_holds (name, org_id, person, until) VALUES (?, ?, ?, ?) ON CONFLICT (name) DO UPDATE SET org_id = excluded.org_id, person = excluded.person, until = excluded.until",
        params![name, org, person, now + HOLD_MS],
    )?;
    Ok(())
}

/// Org `org` named `name` was deleted by `actor`: its name, and those it was renamed from, are
/// kept for them.
pub(crate) fn keep_deleted(c: &Conn<'_>, now: i64, actor: &Actor, org: &str, name: &str) -> Result<()> {
    c.execute("UPDATE org_name_holds SET person = ? WHERE org_id = ?", params![actor.user, org])?;
    keep(c, now, org, name, actor.user.as_deref())
}

impl Workspace {
    /// Why `name` can't be `user`'s next org's, or anybody's handle, though nobody has it: it was
    /// an org's until lately, in words.
    pub fn name_kept(&self, name: &str, user: Option<&str>) -> Result<Option<String>> {
        let (name, now) = (name.trim().to_ascii_lowercase(), self.db.now_ms()?);
        Ok(self.db.read(|c| kept_from(c, now, &name, user))?.map(|left| kept(&name, left)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A day later there's room for one more, and a name given up is anybody's after its 90 days.
    #[test]
    fn a_day_makes_room_for_one_and_a_kept_name_runs_out() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::open(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), Default::default()).unwrap();
        let actor = |u: &str| Actor { id: u.into(), user: Some(u.into()), ..Default::default() };
        let take = |now: i64, who: &str, name: &str| ws.db.write(|c| take(c, now, &actor(who), name)).is_ok();
        for i in 0..AT_ONCE {
            assert!(take(0, "usr_ann", &format!("a{i}")));
        }
        assert!(!take(EVERY_MS - 1, "usr_ann", "b"));
        assert!(take(EVERY_MS, "usr_ann", "b"));
        assert!(!take(EVERY_MS, "usr_ann", "c"), "one, not five again");
        ws.db.write(|c| keep(c, 0, "org_gone", "acme", None)).unwrap();
        assert!(!take(HOLD_MS - 1, "usr_bob", "acme"));
        assert!(take(HOLD_MS, "usr_bob", "acme"));
    }

    #[test]
    fn a_wait_is_in_hours_then_days() {
        let of = |h: i64| super::span(h * super::HOUR_MS);
        assert_eq!([of(0), of(1), of(2), of(48), of(49), of(24 * 90)], ["an hour", "an hour", "2 hours", "48 hours", "3 days", "90 days"]);
    }
}
