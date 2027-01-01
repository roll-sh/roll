//! Org names (docs/orgs.md, "Names"): how fast one person takes new ones, and how long a name an
//! org gave up stays its own.
//!
//! There's no limit on how many orgs somebody has. What's held back is taking names quickly
//! ([`AT_ONCE`] at once, then one every [`EVERY_MS`]), as crates.io does for new crates. A name an
//! org was renamed from or deleted with is kept for [`HOLD_MS`] for whoever had it, so nobody else
//! answers at the links that still lead there. Both are decided in the write that takes the name.
//!
//! The names of companies and projects everybody knows ([`domain_of`]) are kept for whoever proves,
//! with a TXT record, that the domain beside them is theirs ([`Workspace::name_record`]).

use crate::members::{Actor, random};
use crate::orgs::{OrgRole, role_in};
use crate::{Error, Refusal, Result, Workspace};
use code_sql::{Conn, OptionalExtension, params};
use serde::Serialize;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};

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
CREATE TABLE IF NOT EXISTS org_name_proofs (
    name TEXT NOT NULL,
    person TEXT NOT NULL,
    value TEXT NOT NULL,
    checked_at INTEGER NOT NULL DEFAULT 0,
    proved_at INTEGER,
    PRIMARY KEY (name, person)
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
/// How long after proving its domain a person may take a well-known name.
pub const PROOF_MS: i64 = 7 * DAY_MS;
/// A person's record is looked up this often at most.
const LOOK_MS: i64 = 2_000;

static WELL_KNOWN: LazyLock<HashMap<&str, &str>> = LazyLock::new(|| include_str!("well-known-names.txt").lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split_once(' ')).collect());

/// The domain whose owner `name` is kept for (`None`: it isn't a well-known one).
pub fn domain_of(name: &str) -> Option<&'static str> {
    WELL_KNOWN.get(name).copied()
}

/// The values of a host's TXT records (rolld's lookup; a table in tests).
pub type TxtLookup = Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = Vec<String>> + Send>> + Send + Sync>;

/// Why nobody but somebody else may take a name that nobody has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    pub message: String,
    /// It's a well-known one: proving that this domain is theirs gives it to a person.
    pub domain: Option<&'static str>,
}

/// The TXT record that proves a well-known name is a person's to take, and whether it has.
#[derive(Clone, Debug, Serialize)]
pub struct NameProof {
    pub name: String,
    pub domain: &'static str,
    pub dns: NameRecord,
    pub proved: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct NameRecord {
    pub name: String,
    pub value: String,
}

/// "3 days", "5 hours", "an hour".
fn span(ms: i64) -> String {
    let (hours, days) = ((ms + HOUR_MS - 1) / HOUR_MS, (ms + DAY_MS - 1) / DAY_MS);
    match (days, hours) {
        (d, h) if h > 48 => format!("{d} days"),
        (_, h) if h > 1 => format!("{h} hours"),
        _ => "an hour".into(),
    }
}

/// Why `name` is kept for somebody other than `user` (`None`: it isn't).
fn kept_from(c: &Conn<'_>, now: i64, name: &str, user: Option<&str>) -> Result<Option<Kept>> {
    let hold: Option<(String, Option<String>, i64)> =
        c.query_row("SELECT org_id, person, until FROM org_name_holds WHERE name = ? AND until > ?", params![name, now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
    let Some((org, person, until)) = hold else {
        let Some(domain) = domain_of(name) else { return Ok(None) };
        let proved = match user {
            None => false,
            Some(u) => c.query_row("SELECT 1 FROM org_name_proofs WHERE name = ? AND person = ? AND proved_at > ?", params![name, u, now - PROOF_MS], |r| r.get::<_, i64>(0)).optional()?.is_some(),
        };
        return Ok((!proved).then(|| Kept { message: format!("{name} is kept for whoever owns {domain}"), domain: Some(domain) }));
    };
    let theirs = match user {
        None => false,
        Some(u) => person.as_deref() == Some(u) || role_in(c, &org, u)?.is_some_and(|r| r >= OrgRole::Admin),
    };
    Ok((!theirs).then(|| Kept { message: format!("{name} was another organisation's until lately: it's free again in {}", span(until - now)), domain: None }))
}

/// Whether `actor` may take `name` for an org now, and whether it counts as a new one (a name that
/// was theirs, and the operator's, don't).
pub(crate) fn may_take(c: &Conn<'_>, now: i64, actor: &Actor, name: &str) -> Result<bool> {
    if actor.is_operator() {
        return Ok(false);
    }
    if let Some(k) = kept_from(c, now, name, actor.user.as_deref())? {
        let code = if k.domain.is_some() { "kept_for" } else { "taken" };
        return Err(Error::Refused(Refusal { status: 409, code: code.into(), message: k.message }));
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
    /// an org's until lately, or it's a well-known one.
    pub fn name_kept(&self, name: &str, user: Option<&str>) -> Result<Option<Kept>> {
        let (name, now) = (name.trim().to_ascii_lowercase(), self.db.now_ms()?);
        self.db.read(|c| kept_from(c, now, &name, user))
    }

    /// How TXT records are looked up (set once, by rolld).
    pub fn set_txt_lookup(&self, lookup: TxtLookup) {
        let _ = self.txt_lookup.set(lookup);
    }

    /// The record that proves the well-known `name` is `person`'s to take, made the first time
    /// it's asked for, and whether to look for it now: not that first time, nor again at once.
    pub(crate) fn name_record(&self, person: &str, name: &str) -> Result<(NameProof, bool)> {
        let (name, now) = (name.trim().to_ascii_lowercase(), self.db.now_ms()?);
        let domain = domain_of(&name).ok_or_else(|| Error::NotFound(format!("{name} isn't kept for the owner of a domain")))?;
        let fresh = format!("roll-name={}", random(24));
        let (value, proved, look) = self.db.write(|c| {
            let had: Option<(String, i64, Option<i64>)> =
                c.query_row("SELECT value, checked_at, proved_at FROM org_name_proofs WHERE name = ? AND person = ?", [name.as_str(), person], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
            let Some((value, checked, proved)) = had else {
                c.execute("INSERT INTO org_name_proofs (name, person, value) VALUES (?, ?, ?)", params![name, person, fresh])?;
                return Ok::<_, Error>((fresh.clone(), false, false));
            };
            let proved = proved.is_some_and(|at| at > now - PROOF_MS);
            let look = !proved && now - checked >= LOOK_MS;
            if look {
                c.execute("UPDATE org_name_proofs SET checked_at = ? WHERE name = ? AND person = ?", params![now, name, person])?;
            }
            Ok((value, proved, look))
        })?;
        Ok((NameProof { dns: NameRecord { name: format!("_roll-name.{domain}"), value }, name, domain, proved }, look))
    }

    /// `person`'s record for `name` was there.
    pub(crate) fn name_proved(&self, person: &str, name: &str) -> Result<()> {
        let now = self.db.now_ms()?;
        self.db.write(|c| Ok::<_, Error>(c.execute("UPDATE org_name_proofs SET proved_at = ? WHERE name = ? AND person = ?", params![now, name, person])?))?;
        Ok(())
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

    /// The list is in order, each name once and one an org can have, each with a domain.
    #[test]
    fn well_known_names_are_names_with_a_domain() {
        let rows: Vec<&str> = include_str!("well-known-names.txt").lines().filter(|l| !l.starts_with('#')).collect();
        assert!(rows.is_sorted_by(|a, b| a.split(' ').next() < b.split(' ').next()));
        for r in rows {
            let (name, domain) = r.split_once(' ').unwrap_or_default();
            assert_eq!(crate::orgs::check_name(name).ok().as_deref(), Some(name), "{r}");
            assert!(domain.contains('.') && domain.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-.".contains(&b)), "{r}");
        }
        assert_eq!((domain_of("stripe"), domain_of("acme")), (Some("stripe.com"), None));
    }

    #[test]
    fn a_wait_is_in_hours_then_days() {
        let of = |h: i64| super::span(h * super::HOUR_MS);
        assert_eq!([of(0), of(1), of(2), of(48), of(49), of(24 * 90)], ["an hour", "an hour", "2 hours", "48 hours", "3 days", "90 days"]);
    }
}
