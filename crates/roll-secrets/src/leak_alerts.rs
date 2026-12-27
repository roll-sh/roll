//! Leak alerts (docs/secrets.md, "Leak alerts"): each leaked value a lasting `leaked` finding on
//! Health, as GitHub's secret scanning alerts and Infisical's findings are, until the value
//! changes. [`crate::leaks`] records one beside its `secret.leaked` row, in the same write, for
//! every shared value it matched (never a personal one: only its owner sees it). The alert keeps
//! the value's mark (its fingerprint, or a live link's resource generation) and is open while the
//! key still holds that value: a rotation or a new value resolves it, nothing else does. Someone
//! may dismiss it with a reason (`dismissals.rs`), for that value only.
//!
//! A live link's value is its resource's own password, which opens the resource for whoever has it
//! now, also after it moved away from the project whose key gave it away. So a resource's leaked
//! password is kept in `resource_leaks` too, until it's reset, for the project it's at home in
//! ([`crate::health::Issue::ResourceLeaked`]): never which project's key it was, nor where it was found, only
//! whether anyone may read it there. A branch with a password of its own has a row of its own.

use crate::Result;
use code_sql::{Conn, params};
use serde::Serialize;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS leak_alerts (
    project_id TEXT NOT NULL,
    env_id TEXT NOT NULL,
    path TEXT NOT NULL,
    key TEXT NOT NULL,
    mark TEXT NOT NULL,
    found TEXT NOT NULL,
    rotatable INTEGER NOT NULL,
    first_at INTEGER NOT NULL,
    last_at INTEGER NOT NULL,
    PRIMARY KEY (env_id, path, key)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS leak_alerts_project ON leak_alerts (project_id);
CREATE TABLE IF NOT EXISTS resource_leaks (
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    branch TEXT NOT NULL,
    generation INTEGER NOT NULL,
    public INTEGER NOT NULL,
    PRIMARY KEY (kind, ref, branch)
) WITHOUT ROWID;
";

/// Where and when a value was found, on its `leaked` finding and its key's insight.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Leak {
    /// Where it was found: a roll code repository, text someone reported published, a push let
    /// through with break glass.
    pub found: String,
    /// When this value was first found, and last.
    pub first_at: i64,
    pub last_at: i64,
    /// Whether roll can rotate it (a managed or live link's credential): `…/rotate` replaces it.
    /// Otherwise a person revokes it where it was issued and sets a new value.
    pub rotatable: bool,
}

/// An open alert: a key that still holds the value that leaked.
pub(crate) struct Open {
    pub env_id: String,
    pub path: String,
    pub key: String,
    pub mark: String,
    pub leak: Leak,
}

/// Record (or refresh) the alert for `key`'s value `mark`, in the leak's write. The same value
/// found again keeps its first time; another value starts the alert anew.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record(c: &Conn<'_>, project: &str, env_id: &str, path: &str, key: &str, mark: &str, found: &str, rotatable: bool, now: i64) -> Result<()> {
    c.execute(
        "INSERT INTO leak_alerts (project_id, env_id, path, key, mark, found, rotatable, first_at, last_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT (env_id, path, key) DO UPDATE SET first_at = CASE WHEN leak_alerts.mark = excluded.mark THEN leak_alerts.first_at ELSE excluded.first_at END,
           mark = excluded.mark, found = excluded.found, rotatable = excluded.rotatable, last_at = excluded.last_at",
        params![project, env_id, path, key, mark, found, rotatable as i64, now, now],
    )?;
    Ok(())
}

/// The project's alerts whose key still holds the value that leaked. A key deleted since, or
/// holding another value (rotated, set again), has none.
pub(crate) fn open(c: &Conn<'_>, project: &str) -> Result<Vec<Open>> {
    type Row = (String, String, String, String, String, i64, i64, i64, Option<String>, Option<String>);
    let rows: Vec<Row> = c.query(
        "SELECT a.env_id, a.path, a.key, a.mark, a.found, a.rotatable, a.first_at, a.last_at, CASE WHEN s.value IS NULL THEN '' ELSE s.fp END, s.link
         FROM leak_alerts a JOIN secrets s ON s.env_id = a.env_id AND s.path = a.path AND s.key = a.key AND s.owner = ''
         WHERE a.project_id = ? ORDER BY a.path, a.key",
        [project],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?)),
    )?;
    let mut out = vec![];
    for (env_id, path, key, mark, found, rotatable, first_at, last_at, fp, link) in rows {
        if mark_now(c, fp.unwrap_or_default(), link.as_deref())?.as_deref() != Some(mark.as_str()) {
            continue;
        }
        out.push(Open { env_id, path, key, mark, leak: Leak { found, first_at, last_at, rotatable: rotatable != 0 } });
    }
    Ok(out)
}

/// A resource whose own password leaked and wasn't reset since.
pub(crate) struct ResourceLeak {
    /// Its finding's: the resource, or `<resource>/<branch>`.
    pub key: String,
    pub kind: String,
    pub r#ref: String,
    /// The branch whose password it is; empty: the main one's.
    pub branch: String,
    /// Found where anyone may read it.
    pub public: bool,
    /// Its credential's mark, as an alert on a key that links it live keeps it.
    pub mark: String,
}

/// The kind, resource and generation a live link's mark names.
pub(crate) fn live_mark(mark: &str) -> Option<(&str, &str, i64)> {
    let (resource, generation) = mark.strip_prefix("live:")?.rsplit_once(':')?;
    let (kind, r#ref) = resource.split_once(':')?;
    Some((kind, r#ref, generation.parse().ok()?))
}

/// Keep that the password `mark` names (`branch`'s, when not empty) leaked, and whether anyone may
/// read it where it was found: once public, it stays so for that password.
pub(crate) fn record_resource(c: &Conn<'_>, mark: &str, branch: &str, public: bool) -> Result<()> {
    let Some((kind, r#ref, generation)) = live_mark(mark) else { return Ok(()) };
    c.execute(
        "INSERT INTO resource_leaks (kind, ref, branch, generation, public) VALUES (?, ?, ?, ?, ?)
         ON CONFLICT (kind, ref, branch) DO UPDATE SET generation = excluded.generation,
           public = CASE WHEN resource_leaks.generation = excluded.generation AND resource_leaks.public = 1 THEN 1 ELSE excluded.public END
         WHERE resource_leaks.generation <= excluded.generation",
        params![kind, r#ref, branch, generation, public as i64],
    )?;
    Ok(())
}

/// `kind ref`'s next generation may have the password it has: what's open about it now, or was
/// dismissed, stays so.
pub(crate) fn carry(c: &Conn<'_>, kind: &str, r#ref: &str) -> Result<()> {
    let now: i64 = c.query_row("SELECT COALESCE((SELECT generation FROM source_generations WHERE kind = ? AND ref = ?), 0)", [kind, r#ref], |r| r.get(0))?;
    c.execute("UPDATE resource_leaks SET generation = ? WHERE kind = ? AND ref = ? AND generation = ?", params![now + 1, kind, r#ref, now])?;
    let mark = |generation: i64| format!("live:{kind}:{ref}:{generation}", ref = r#ref);
    for table in ["leak_alerts", "finding_dismissals"] {
        c.execute(&format!("UPDATE {table} SET mark = ? WHERE mark = ?"), params![mark(now + 1), mark(now)])?;
    }
    Ok(())
}

/// The resources whose leaked password is still theirs: a reset moves the generation on. A
/// branch's own reset isn't heard, so its leak stays until someone dismisses it.
pub(crate) fn open_resources(c: &Conn<'_>) -> Result<Vec<ResourceLeak>> {
    Ok(c.query(
        "SELECT l.kind, l.ref, l.branch, l.generation, l.public FROM resource_leaks l
         WHERE l.branch <> '' OR l.generation = COALESCE((SELECT g.generation FROM source_generations g WHERE g.kind = l.kind AND g.ref = l.ref), 0) ORDER BY l.kind, l.ref, l.branch",
        (),
        |r| {
            let (kind, r#ref, branch, generation, public): (String, String, String, i64, i64) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
            let key = if branch.is_empty() { r#ref.clone() } else { format!("{ref}/{branch}") };
            Ok(ResourceLeak { key, mark: format!("live:{kind}:{ref}:{generation}"), kind, r#ref, branch, public: public == 1 })
        },
    )?)
}

/// A key's value's mark now, as the leak scan's match keeps it: the stored fingerprint, or a live
/// link's resource and its generation (a live link stores no value; rotating it moves the
/// generation). None: nothing that can leak (a dynamic link).
fn mark_now(c: &Conn<'_>, fp: String, link: Option<&str>) -> Result<Option<String>> {
    if !fp.is_empty() {
        return Ok(Some(fp));
    }
    let Some(l) = link.and_then(|l| serde_json::from_str::<crate::Link>(l).ok()).filter(|l| l.mode == crate::Mode::Live) else { return Ok(None) };
    let generation: i64 = c.query_row("SELECT COALESCE((SELECT generation FROM source_generations WHERE kind = ? AND ref = ?), 0)", [l.kind.as_str(), l.r#ref.as_str()], |r| r.get(0))?;
    Ok(Some(format!("live:{}:{}:{generation}", l.kind, l.r#ref)))
}
