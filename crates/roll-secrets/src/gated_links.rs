//! Value references and imports into an environment that asks for approved reveals
//! (docs/secrets.md, "Approved reveals", "Links into it"). `${production.db.PASSWORD}` written in
//! `staging`, or `staging:/api` importing `production:/db`, lets everyone who reads the folder it's
//! in read production's value, runtimes and tokens included, for as long as it's there: lasting
//! access, as a sync is. Each such link is recorded here, keyed by exactly its source (environment,
//! folder, key) and target (environment, folder, key; no key for an import), in the write that
//! makes it, with the lasting approval it was made under ([`crate::lasting::Lasted::record`]; none
//! for a caller who waits on no one), and dropped in the write that removes it. Turning approved
//! reveals on records every link already there as made before it ([`record_before`]). The
//! resolver hands out a value through a link into such an environment only while its record is
//! here ([`recorded`]): never otherwise, whoever reads.

use crate::access::Caller;
use crate::envs::{self, EnvRow};
use crate::lasting::Lasted;
use crate::refs::Ref;
use crate::reveal_requests::Lasting;
use crate::{Error, Result};
use code_sql::{Conn, OptionalExtension, params};
use std::collections::{BTreeSet, HashMap};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS gated_links (
    project_id TEXT NOT NULL,
    from_env_id TEXT NOT NULL,
    from_path TEXT NOT NULL,
    from_key TEXT NOT NULL,
    to_env_id TEXT NOT NULL,
    to_path TEXT NOT NULL,
    to_key TEXT NOT NULL,
    id TEXT NOT NULL,
    made_by TEXT NOT NULL,
    made_at INTEGER NOT NULL,
    PRIMARY KEY (from_env_id, from_path, from_key, to_env_id, to_path, to_key)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS gated_links_to ON gated_links (to_env_id);
CREATE INDEX IF NOT EXISTS gated_links_project ON gated_links (project_id);
";

/// The registrations they are ([`crate::reveal_requests::REGISTRATIONS`]).
pub(crate) const VALUE_REFERENCE: &str = "value-reference";
pub(crate) const IMPORT: &str = "import";

/// One link: a shared value's reference (`from_key` its key, `to_key` the key it names) or a
/// folder's import (both keys empty), from one environment of a project into another.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Link {
    pub from_env: String,
    pub from_path: String,
    pub from_key: String,
    pub to_env: String,
    pub to_path: String,
    pub to_key: String,
}

impl Link {
    pub(crate) fn reference(from: &EnvRow, path: &str, key: &str, to: &EnvRow, r: &Ref) -> Link {
        Link { from_env: from.id.clone(), from_path: path.into(), from_key: key.into(), to_env: to.id.clone(), to_path: r.path.clone(), to_key: r.key.clone() }
    }

    pub(crate) fn import(from: &EnvRow, path: &str, to: &EnvRow, to_path: &str) -> Link {
        Link { from_env: from.id.clone(), from_path: path.into(), from_key: String::new(), to_env: to.id.clone(), to_path: to_path.into(), to_key: String::new() }
    }

    fn kind(&self) -> &'static str {
        if self.from_key.is_empty() { IMPORT } else { VALUE_REFERENCE }
    }

    /// Its id as a registration (`lasting_approvals.registration_id`, the lasting-access list's
    /// `id`): the same for the same link, whoever makes it.
    fn id(&self) -> String {
        use roll_crypto::sha2::Digest as _;
        let mut h = roll_crypto::sha2::Sha256::new();
        for p in [&self.from_env, &self.from_path, &self.from_key, &self.to_env, &self.to_path, &self.to_key] {
            h.update(p.as_bytes());
            h.update(b"\0");
        }
        let hex: String = h.finalize().iter().take(12).map(|b| format!("{b:02x}")).collect();
        format!("lnk_{hex}")
    }

    /// The registration it is, as a lasting request names it: in `to` (the environment that
    /// asks), its folder and key; `name` the referencing key (a reference) or the importing
    /// folder (an import); `to` the folder whose readers read it.
    pub(crate) fn lasting(&self, from_slug: &str, to_slug: &str) -> Lasting {
        let reader = format!("{from_slug}:{}", self.from_path);
        match self.kind() {
            IMPORT => Lasting::new(IMPORT, reader.clone(), to_slug, [self.to_path.clone()], None, reader),
            _ => Lasting::new(VALUE_REFERENCE, self.from_key.clone(), to_slug, [self.to_path.clone()], Some(vec![self.to_key.clone()]), reader),
        }
    }

    /// Why a value through it isn't handed out: it has no record here. Names only.
    pub(crate) fn unrecorded(&self, from_slug: &str, to_slug: &str) -> String {
        match self.kind() {
            IMPORT => format!(
                "{from_slug}:{} imports {to_slug}:{}, which asks for approved reveals, with no lasting approval: someone who may reveal there sets the import again with one ({to_slug}'s approvers see it in what reads it as people)",
                self.from_path, self.to_path
            ),
            _ => format!(
                "{from_slug} reaches {to_slug}, which asks for approved reveals, through a reference with no lasting approval: someone who may reveal there writes {} again with one ({to_slug}'s approvers see it in what reads it as people)",
                self.from_key
            ),
        }
    }

    fn insert(&self, c: &Conn<'_>, project: &str, by: &str, made_at: i64) -> Result<bool> {
        Ok(c.execute(
            "INSERT INTO gated_links (project_id, from_env_id, from_path, from_key, to_env_id, to_path, to_key, id, made_by, made_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (from_env_id, from_path, from_key, to_env_id, to_path, to_key) DO NOTHING",
            params![project, self.from_env, self.from_path, self.from_key, self.to_env, self.to_path, self.to_key, self.id(), by, made_at],
        )? == 1)
    }

    fn delete(&self, c: &Conn<'_>) -> Result<()> {
        c.execute("DELETE FROM lasting_approvals WHERE registration = ? AND registration_id = ? AND env_id = ?", [self.kind(), self.id().as_str(), self.to_env.as_str()])?;
        c.execute(
            "DELETE FROM gated_links WHERE from_env_id = ? AND from_path = ? AND from_key = ? AND to_env_id = ? AND to_path = ? AND to_key = ?",
            [&self.from_env, &self.from_path, &self.from_key, &self.to_env, &self.to_path, &self.to_key],
        )?;
        Ok(())
    }
}

/// Whether `l` is recorded: a value through it is handed out only then, where its target asks for
/// approved reveals. One indexed row.
pub(crate) fn recorded(c: &Conn<'_>, l: &Link) -> Result<bool> {
    Ok(c
        .query_row(
            "SELECT 1 FROM gated_links WHERE from_env_id = ? AND from_path = ? AND from_key = ? AND to_env_id = ? AND to_path = ? AND to_key = ?",
            [&l.from_env, &l.from_path, &l.from_key, &l.to_env, &l.to_path, &l.to_key],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

fn gated(e: &EnvRow) -> bool {
    e.protected && e.reveal_approval
}

/// What a write of values changes about one shared key's links: its slot, and the references of
/// its new value (`None`: gone from here, deleted or moved away).
pub(crate) struct Slot<'a> {
    pub path: &'a str,
    pub key: &'a str,
    pub refs: Option<Vec<Ref>>,
}

/// After a write of values in `env` (in its transaction, as [`crate::write::apply_approved`] runs
/// it): each slot's links into environments that ask for approved reveals follow its new value.
/// One it no longer has goes (with the approval it was made under); one it has that isn't recorded
/// is a new link: `ask` (a change a caller chose, not roll's own rotation or rename) uses the
/// caller's lasting approval for exactly it, or refuses the write with 403
/// `lasting_approval_required` (a look approval never pays for it; none for a caller who waits on
/// no one), and records it. Only the database: the write may run it again.
pub(crate) fn follow_values(c: &Conn<'_>, mac: &crate::Keyring, caller: &Caller, env: &EnvRow, slots: &[Slot<'_>], ask: bool, now: i64) -> Result<()> {
    let mut targets: HashMap<String, Option<EnvRow>> = HashMap::new();
    for s in slots {
        let mut now_links: BTreeSet<Link> = BTreeSet::new();
        for r in s.refs.iter().flatten() {
            let Some(slug) = r.env.as_deref().filter(|e| *e != env.slug) else { continue };
            if !targets.contains_key(slug) {
                let t = match envs::by_slug(c, &env.project_id, slug) {
                    Ok(t) => Some(t),
                    Err(Error::NotFound(_)) => None,
                    Err(e) => return Err(e),
                };
                targets.insert(slug.to_string(), t);
            }
            if let Some(to) = targets[slug].as_ref().filter(|t| gated(t)) {
                now_links.insert(Link::reference(env, s.path, s.key, to, r));
            }
        }
        let before = from_slot(c, &env.id, s.path, s.key)?;
        for l in before.iter().filter(|l| !now_links.contains(*l)) {
            l.delete(c)?;
        }
        for l in now_links.iter().filter(|l| !before.contains(*l)) {
            if ask {
                let to = targets.values().flatten().find(|t| t.id == l.to_env).cloned().ok_or_else(|| Error::Internal("a link's environment went missing".into()))?;
                make(c, mac, caller, env, &to, l, now)?;
            }
        }
    }
    Ok(())
}

/// After `env`'s folder `path` imports `imports` (each from an environment of the same project,
/// in [`crate::Secrets::set_imports`]'s write): as [`follow_values`], for imports.
pub(crate) fn follow_imports(c: &Conn<'_>, mac: &crate::Keyring, caller: &Caller, env: &EnvRow, path: &str, imports: &[(EnvRow, String)], now: i64) -> Result<()> {
    let now_links: Vec<(Link, &EnvRow)> = imports.iter().filter(|(from, _)| from.id != env.id && gated(from)).map(|(from, p)| (Link::import(env, path, from, p), from)).collect();
    let before = from_slot(c, &env.id, path, "")?;
    for l in before.iter().filter(|l| !now_links.iter().any(|(n, _)| n == *l)) {
        l.delete(c)?;
    }
    for (l, to) in now_links.iter().filter(|(l, _)| !before.contains(l)) {
        make(c, mac, caller, env, to, l, now)?;
    }
    Ok(())
}

/// A new link `l` from `from` into `to` (which asks): the caller's lasting approval for exactly it
/// used, and recorded.
fn make(c: &Conn<'_>, mac: &crate::Keyring, caller: &Caller, from: &EnvRow, to: &EnvRow, l: &Link, now: i64) -> Result<()> {
    let lasting = l.lasting(&from.slug, &to.slug);
    let lasted = match caller.reveal_gate() {
        Some(g) => {
            caller.need_fresh_write(c, to, "letting another environment's readers read values here")?;
            g.lasting_in(c, caller, &from.project_id, &lasting, now)?
        }
        None => Lasted::default(),
    };
    l.insert(c, &from.project_id, caller.did(), now)?;
    lasted.record(c, &from.project_id, l.kind(), &l.id(), Some(&to.id), now)?;
    crate::audit::record(c, mac, &from.project_id, caller, "link.record", Some(&to.slug), Some(&l.to_path), &key_of(l), &lasting.what(), now)
}

fn key_of(l: &Link) -> Vec<String> {
    if l.to_key.is_empty() { vec![] } else { vec![l.to_key.clone()] }
}

/// The links recorded from one slot (`key` empty: a folder's imports).
fn from_slot(c: &Conn<'_>, env_id: &str, path: &str, key: &str) -> Result<BTreeSet<Link>> {
    Ok(c
        .query("SELECT to_env_id, to_path, to_key FROM gated_links WHERE from_env_id = ? AND from_path = ? AND from_key = ?", [env_id, path, key], |r| {
            Ok(Link { from_env: env_id.into(), from_path: path.into(), from_key: key.into(), to_env: r.get(0)?, to_path: r.get(1)?, to_key: r.get(2)? })
        })?
        .into_iter()
        .collect())
}

/// Every link from a folder of `env` (`path` and the folders under it), when it goes.
pub(crate) fn drop_folder(c: &Conn<'_>, env_id: &str, path: &str) -> Result<()> {
    let under = format!("{}/%", path.trim_end_matches('/'));
    let links: Vec<Link> = c.query(
        "SELECT from_path, from_key, to_env_id, to_path, to_key FROM gated_links WHERE from_env_id = ? AND (from_path = ? OR from_path LIKE ?)",
        [env_id, path, under.as_str()],
        |r| Ok(Link { from_env: env_id.into(), from_path: r.get(0)?, from_key: r.get(1)?, to_env: r.get(2)?, to_path: r.get(3)?, to_key: r.get(4)? }),
    )?;
    for l in links {
        l.delete(c)?;
    }
    Ok(())
}

/// Every link from or into `env`, when it goes.
pub(crate) fn drop_env(c: &Conn<'_>, env_id: &str) -> Result<()> {
    c.execute(
        "DELETE FROM lasting_approvals WHERE registration IN ('value-reference', 'import') AND registration_id IN (SELECT id FROM gated_links WHERE from_env_id = ? OR to_env_id = ?)",
        [env_id, env_id],
    )?;
    c.execute("DELETE FROM gated_links WHERE from_env_id = ? OR to_env_id = ?", [env_id, env_id])?;
    Ok(())
}

/// Records every link into `env` from its project's other environments that isn't recorded yet,
/// as made before approved reveals were turned on there (no approval, made by whoever wrote the
/// value or set the import): in the write that turns them on, so they keep resolving. Reads the
/// references each value keeps (`secrets.refs`), never a value. How many it recorded.
pub(crate) fn record_before(c: &Conn<'_>, env: &EnvRow, now: i64) -> Result<i64> {
    let mut n = 0;
    let rows: Vec<(String, String, String, String, i64, String)> = c.query(
        "SELECT s.env_id, s.path, s.key, s.refs, s.updated_at, s.updated_by FROM secrets s JOIN environments e ON e.id = s.env_id
         WHERE s.project_id = ? AND s.env_id <> ? AND s.owner = '' AND e.forgotten_at IS NULL AND s.refs LIKE ?",
        params![env.project_id, env.id, format!("%\"{}.%", env.slug)],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
    )?;
    for (from_env, path, key, refs, at, by) in rows {
        let displays: Vec<String> = serde_json::from_str(&refs).unwrap_or_default();
        for d in displays {
            for r in crate::refs::refs(&format!("${{{d}}}")) {
                if r.env.as_deref() != Some(env.slug.as_str()) {
                    continue;
                }
                let l = Link { from_env: from_env.clone(), from_path: path.clone(), from_key: key.clone(), to_env: env.id.clone(), to_path: r.path.clone(), to_key: r.key.clone() };
                n += l.insert(c, &env.project_id, &by, at)? as i64;
            }
        }
    }
    let imports: Vec<(String, String, String, Option<String>)> = c.query(
        "SELECT i.env_id, i.path, i.from_path, i.created_by FROM imports i JOIN environments e ON e.id = i.env_id
         WHERE i.from_env_id = ? AND i.env_id <> ? AND e.project_id = ? AND e.forgotten_at IS NULL",
        [&env.id, &env.id, &env.project_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    for (from_env, path, to_path, by) in imports {
        let l = Link { from_env, from_path: path, from_key: String::new(), to_env: env.id.clone(), to_path, to_key: String::new() };
        n += l.insert(c, &env.project_id, by.as_deref().unwrap_or_default(), now)? as i64;
    }
    Ok(n)
}

/// Every environment that asks for approved reveals now, its links recorded as made before
/// (once, when this table came: links made while they asked, before roll recorded them, keep
/// resolving).
pub(crate) fn record_before_everywhere(c: &Conn<'_>) -> Result<()> {
    let gated: Vec<String> = c.query("SELECT id FROM environments WHERE forgotten_at IS NULL AND protected = 1 AND COALESCE(reveal_approval, 0) = 1", (), |r| r.get(0))?;
    let now = code_sql::now_ms();
    for id in gated {
        record_before(c, &envs::by_id(c, &id)?, now)?;
    }
    Ok(())
}

/// How many links into `env` are recorded.
pub(crate) fn count_into(c: &Conn<'_>, env_id: &str) -> Result<i64> {
    Ok(c.query_row("SELECT COUNT(*) FROM gated_links WHERE to_env_id = ?", [env_id], |r| r.get(0))?)
}

/// A link into an environment as listed: its id, the source's slug, folder and key, the target's
/// folder and key, who made it and when.
type IntoRow = (String, String, String, String, String, String, String, i64);

/// The links recorded into `env` (newest first, at most `max`): each one's id, its definition,
/// who made it and when.
pub(crate) fn into(c: &Conn<'_>, env: &EnvRow, max: i64) -> Result<Vec<(String, Lasting, String, i64)>> {
    let rows: Vec<IntoRow> = c.query(
        "SELECT g.id, e.slug, g.from_path, g.from_key, g.to_path, g.to_key, g.made_by, g.made_at FROM gated_links g JOIN environments e ON e.id = g.from_env_id
         WHERE g.to_env_id = ? AND e.forgotten_at IS NULL ORDER BY g.made_at DESC LIMIT ?",
        params![env.id, max],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
    )?;
    Ok(rows
        .into_iter()
        .map(|(id, from_slug, from_path, from_key, to_path, to_key, by, at)| {
            let l = Link { from_env: String::new(), from_path, from_key, to_env: env.id.clone(), to_path, to_key };
            (id, l.lasting(&from_slug, &env.slug), by, at)
        })
        .collect())
}
