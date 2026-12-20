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
//!
//! A trusted ephemeral environment on such a base is one too (`base`): everyone who reads it reads
//! every value of its base. Its record is made with the environment ([`make_base`]); roll previews'
//! own (its `preview` label) are held by previews' rules instead (`crate::lasting::PreviewRead`).
//! One whose base or references nothing holds reads as an untrusted one
//! ([`crate::Secrets::ephemeral_unheld`]).

use crate::access::Caller;
use crate::crypto::Dek;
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
CREATE TABLE IF NOT EXISTS gated_links_before (
    project_id TEXT PRIMARY KEY,
    values_pending INTEGER NOT NULL,
    at INTEGER NOT NULL
) WITHOUT ROWID;
";

/// The registrations they are ([`crate::reveal_requests::REGISTRATIONS`]).
pub(crate) const VALUE_REFERENCE: &str = "value-reference";
pub(crate) const IMPORT: &str = "import";
pub(crate) const BASE: &str = "base";
/// Every kind of link.
pub(crate) const LINKS: &[&str] = &[VALUE_REFERENCE, IMPORT, BASE];

/// One link: a shared value's reference (`from_key` its key, `to_key` the key it names), a
/// folder's import (both keys empty), or a trusted ephemeral environment's base (`from_path`
/// empty, `to_path` `/`: no folder is ever empty), from one environment of a project into another.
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

    /// A trusted ephemeral environment `from` reading its base `to`.
    pub(crate) fn base(from: &EnvRow, to: &EnvRow) -> Link {
        Link { from_env: from.id.clone(), from_path: String::new(), from_key: String::new(), to_env: to.id.clone(), to_path: "/".into(), to_key: String::new() }
    }

    pub(crate) fn kind(&self) -> &'static str {
        if self.from_path.is_empty() {
            BASE
        } else if self.from_key.is_empty() {
            IMPORT
        } else {
            VALUE_REFERENCE
        }
    }

    /// Its id as a registration (`lasting_approvals.registration_id`, the lasting-access list's
    /// `id`): the same for the same link, whoever makes it.
    pub(crate) fn id(&self) -> String {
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
    /// asks), its folder and key; `name` the referencing key (a reference), the importing folder
    /// (an import) or the ephemeral environment (a base); `to` the folder (or environment) whose
    /// readers read it.
    pub(crate) fn lasting(&self, from_slug: &str, to_slug: &str) -> Lasting {
        let reader = format!("{from_slug}:{}", self.from_path);
        match self.kind() {
            BASE => Lasting::new(BASE, from_slug, to_slug, ["/".to_string()], None, from_slug),
            IMPORT => Lasting::new(IMPORT, reader.clone(), to_slug, [self.to_path.clone()], None, reader),
            _ => Lasting::new(VALUE_REFERENCE, self.from_key.clone(), to_slug, [self.to_path.clone()], Some(vec![self.to_key.clone()]), reader),
        }
    }

    /// Why a value through it isn't handed out: it has no record here, or its lasting approval
    /// ended. Names only.
    pub(crate) fn unrecorded(&self, from_slug: &str, to_slug: &str) -> String {
        let ended = format!("; or its lasting approval in {to_slug} ended, and its maker renews it (POST …/environments/{to_slug}/lasting-access/{}/{}/renew)", self.kind(), self.id());
        let why = match self.kind() {
            BASE => format!(
                "{from_slug} is a trusted ephemeral environment on {to_slug}, which asks for approved reveals, with no lasting approval for it: it reads as an untrusted one until it's made again by someone who may reveal there, with one"
            ),
            IMPORT => format!(
                "{from_slug}:{} imports {to_slug}:{}, which asks for approved reveals, with no lasting approval: someone who may reveal there sets the import again with one ({to_slug}'s approvers see it in what reads it as people)",
                self.from_path, self.to_path
            ),
            _ => format!(
                "{from_slug} reaches {to_slug}, which asks for approved reveals, through a reference with no lasting approval: someone who may reveal there writes {} again with one ({to_slug}'s approvers see it in what reads it as people)",
                self.from_key
            ),
        };
        why + &ended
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

/// Whether `l` is recorded and its lasting approval hasn't ended (`crate::lasting::lapsed`): a
/// value through it is handed out only then, where its target asks for approved reveals. Two
/// indexed rows.
pub(crate) fn recorded(c: &Conn<'_>, l: &Link) -> Result<bool> {
    Ok(made_by(c, l)?.is_some())
}

/// Who made `l`, if it's recorded and its lasting approval hasn't ended.
pub(crate) fn made_by(c: &Conn<'_>, l: &Link) -> Result<Option<String>> {
    let by: Option<String> = c
        .query_row(
            "SELECT made_by FROM gated_links WHERE from_env_id = ? AND from_path = ? AND from_key = ? AND to_env_id = ? AND to_path = ? AND to_key = ?",
            [&l.from_env, &l.from_path, &l.from_key, &l.to_env, &l.to_path, &l.to_key],
            |r| r.get(0),
        )
        .optional()?;
    match by {
        Some(_) if crate::lasting::lapsed(c, l.kind(), &l.id(), Some(&l.to_env), crate::lasting::clock(c)?)?.is_some() => Ok(None),
        by => Ok(by),
    }
}

pub(crate) fn gated(e: &EnvRow) -> bool {
    e.protected && e.reveal_approval
}

/// The trusted ephemeral environment `env`, just made on `base` (which asks for approved reveals),
/// in its write: the caller's lasting approval for exactly that (a `base`) used, or 403
/// `lasting_approval_required` (none for a caller who waits on no one), and recorded.
pub(crate) fn make_base(c: &Conn<'_>, mac: &crate::Keyring, caller: &Caller, env: &EnvRow, base: &EnvRow, now: i64) -> Result<()> {
    make(c, mac, caller, &Maker::caller(caller), env, base, &Link::base(env, base), now)
}

/// What a write of values changes about one shared key's links: its slot, and the references of
/// its new value (`None`: gone from here, deleted or moved away).
pub(crate) struct Slot<'a> {
    pub path: &'a str,
    pub key: &'a str,
    pub refs: Option<Vec<Ref>>,
}

/// Who makes the links a write adds ([`follow_values`]): the caller, or an applied change
/// request's author, who chose them.
pub(crate) struct Maker<'a> {
    /// Recorded as each link's maker ([`Caller::did`]).
    pub by: &'a str,
    /// Whose lasting approval pays for a new link (`None`: one whose reveals wait on no one).
    pub gate: Option<&'a crate::reveal_requests::RevealGate>,
    /// The caller is the maker: its session's step-up is asked too.
    pub present: bool,
    /// The change request being applied, whose author's approval it holds
    /// ([`crate::reveal_requests::RevealGate::hold_in`]): used first, past the hour.
    pub held: Option<&'a str>,
    /// The maker is a token that's gone (revoked, expired): an approval asked by it is never spent
    /// for it, so a link it would make leaves the request stale.
    pub gone: bool,
}

impl<'a> Maker<'a> {
    pub(crate) fn caller(caller: &'a Caller) -> Maker<'a> {
        Maker { by: caller.did(), gate: caller.reveal_gate(), present: true, held: None, gone: false }
    }
}

/// The links into environments that ask for approved reveals `s`'s new value would have, and
/// `targets` (by slug) filled as they're read.
fn links_of(c: &Conn<'_>, env: &EnvRow, s: &Slot<'_>, targets: &mut HashMap<String, Option<EnvRow>>) -> Result<BTreeSet<Link>> {
    let mut out = BTreeSet::new();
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
            out.insert(Link::reference(env, s.path, s.key, to, r));
        }
    }
    Ok(out)
}

/// The links a write of `slots` in `env` would add (none recorded yet), each with what its
/// registration is as a lasting request names it and the environment it reads: what a change
/// request holds its author's lasting approval for when it's opened
/// ([`crate::reveal_requests::RevealGate::hold_in`]), so they learn before anyone reviews it.
pub(crate) fn added(c: &Conn<'_>, env: &EnvRow, slots: &[Slot<'_>]) -> Result<Vec<(Lasting, EnvRow)>> {
    let mut targets: HashMap<String, Option<EnvRow>> = HashMap::new();
    let mut out = Vec::new();
    for s in slots {
        let before = from_slot(c, &env.id, s.path, s.key)?;
        for l in links_of(c, env, s, &mut targets)?.into_iter().filter(|l| !before.contains(l)) {
            let to = targets.values().flatten().find(|t| t.id == l.to_env).cloned().ok_or_else(|| Error::Internal("a link's environment went missing".into()))?;
            out.push((l.lasting(&env.slug, &to.slug), to));
        }
    }
    Ok(out)
}

/// The references of the shared value at `path`/`key` of `env` as stored (`secrets.refs`), or,
/// for a row from before they were kept, found by opening it with `dek` (never kept or logged):
/// what a move carries to where it goes. None when there's no such key.
pub(crate) fn stored_refs(c: &Conn<'_>, dek: &Dek, env: &EnvRow, path: &str, key: &str) -> Result<Vec<Ref>> {
    // Its id and version, its kept references, and its sealed value when none are kept.
    type Stored = (String, i64, Option<String>, Option<Vec<u8>>);
    let row: Option<Stored> = c
        .query_row(
            "SELECT id, version, refs, CASE WHEN refs IS NULL THEN value END FROM secrets WHERE env_id = ? AND path = ? AND key = ? AND owner = ''",
            [&env.id, path, key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    Ok(match row {
        Some((_, _, Some(stored), _)) => crate::from_json::<Vec<String>>(&stored).iter().flat_map(|d| crate::refs::refs(&format!("${{{d}}}"))).collect(),
        Some((id, version, None, Some(ct))) => crate::refs::refs(dek.open(&crate::crypto::value_aad(&env.project_id, &id, version), &ct)?.expose()),
        _ => vec![],
    })
}

/// After a write of values in `env` (in its transaction, as [`crate::write::apply_approved`] runs
/// it): each slot's links into environments that ask for approved reveals follow its new value.
/// One it no longer has goes (with the approval it was made under); one it has that isn't recorded
/// is a new link: `ask` (a change a caller chose, not roll's own rotation or rename) uses `maker`'s
/// lasting approval for exactly it (the caller's, or an applied change request's author's), or
/// refuses the write with 403 `lasting_approval_required` (a look approval never pays for it; none
/// for a maker who waits on no one), and records it as `maker`'s. Only the database: the write may
/// run it again.
#[allow(clippy::too_many_arguments)]
pub(crate) fn follow_values(c: &Conn<'_>, mac: &crate::Keyring, caller: &Caller, maker: &Maker<'_>, env: &EnvRow, slots: &[Slot<'_>], ask: bool, now: i64) -> Result<()> {
    let mut targets: HashMap<String, Option<EnvRow>> = HashMap::new();
    for s in slots {
        let now_links = links_of(c, env, s, &mut targets)?;
        let before = from_slot(c, &env.id, s.path, s.key)?;
        for l in before.iter().filter(|l| !now_links.contains(*l)) {
            l.delete(c)?;
        }
        for l in now_links.iter().filter(|l| !before.contains(*l)) {
            if ask {
                let to = targets.values().flatten().find(|t| t.id == l.to_env).cloned().ok_or_else(|| Error::Internal("a link's environment went missing".into()))?;
                make(c, mac, caller, maker, env, &to, l, now)?;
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
        make(c, mac, caller, &Maker::caller(caller), env, to, l, now)?;
    }
    Ok(())
}

/// A new link `l` from `from` into `to` (which asks): `maker`'s lasting approval for exactly it
/// used, and recorded as theirs.
#[allow(clippy::too_many_arguments)]
fn make(c: &Conn<'_>, mac: &crate::Keyring, caller: &Caller, maker: &Maker<'_>, from: &EnvRow, to: &EnvRow, l: &Link, now: i64) -> Result<()> {
    let lasting = l.lasting(&from.slug, &to.slug);
    let lasted = match maker.gate {
        Some(_) if maker.gone => {
            return Err(Error::Conflict(
                "stale",
                format!("{}, which opened the request, was revoked or has expired, and the request adds a link into {} its lasting approval would pay for: an approval isn't spent for a token that's gone; its person opens the request again", maker.by, to.slug),
            ));
        }
        Some(g) => {
            if maker.present {
                caller.need_fresh_write(c, to, "letting another environment's readers read values here")?;
            }
            g.lasting_held_in(c, caller, &from.project_id, &lasting, maker.held, now)?
        }
        None => Lasted::default(),
    };
    l.insert(c, &from.project_id, maker.by, now)?;
    lasted.record(c, &crate::lasting::Recording { project: &from.project_id, caller, mac, now }, l.kind(), &l.id(), Some(&to.id))?;
    let what = if maker.by == caller.did() { lasting.what() } else { format!("{} (for {})", lasting.what(), maker.by) };
    crate::audit::record(c, mac, &from.project_id, caller, "link.record", Some(&to.slug), Some(&l.to_path), &key_of(l), &what, now)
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

/// Every link from a folder of `env` (`path` and the folders under it), when it goes. Matched
/// here as the folder's delete matches its keys ([`crate::names::under`]), never by `LIKE` (whose
/// `_` is any character, and which ignores case on SQLite). Its base's stays.
pub(crate) fn drop_folder(c: &Conn<'_>, env_id: &str, path: &str) -> Result<()> {
    let links: Vec<Link> = c.query("SELECT from_path, from_key, to_env_id, to_path, to_key FROM gated_links WHERE from_env_id = ?", [env_id], |r| {
        Ok(Link { from_env: env_id.into(), from_path: r.get(0)?, from_key: r.get(1)?, to_env: r.get(2)?, to_path: r.get(3)?, to_key: r.get(4)? })
    })?;
    for l in links.into_iter().filter(|l| l.kind() != BASE && crate::names::under(&l.from_path, path)) {
        l.delete(c)?;
    }
    Ok(())
}

/// Every link from or into `env`, when it goes.
pub(crate) fn drop_env(c: &Conn<'_>, env_id: &str) -> Result<()> {
    c.execute(
        "DELETE FROM lasting_approvals WHERE registration IN ('value-reference', 'import', 'base') AND registration_id IN (SELECT id FROM gated_links WHERE from_env_id = ? OR to_env_id = ?)",
        [env_id, env_id],
    )?;
    c.execute("DELETE FROM gated_links WHERE from_env_id = ? OR to_env_id = ?", [env_id, env_id])?;
    Ok(())
}

/// Records every link into `env` from its project's other environments that isn't recorded yet,
/// as made before approved reveals were turned on there (no approval, made by whoever wrote the
/// value or set the import): in the write that turns them on, so they keep resolving. Reads the
/// references each value keeps (`secrets.refs`), never a value, but a row's from before they were
/// kept, opened with `dek` (the project's data key; `None`: those rows aren't recorded, and fail
/// closed) only to find them, as a deleted environment's refusal does: never kept or logged. A
/// source in its recovery window counts too, so it keeps them when it's recovered. Trusted
/// ephemeral environments on it that aren't roll previews' (their `preview` label: previews'
/// rules hold those) get their `base` record. How many it recorded.
pub(crate) fn record_before(c: &Conn<'_>, dek: Option<&Dek>, env: &EnvRow, now: i64) -> Result<i64> {
    let mut n = record_values(c, dek, env, false)?;
    let imports: Vec<(String, String, String, Option<String>)> = c.query(
        "SELECT i.env_id, i.path, i.from_path, i.created_by FROM imports i JOIN environments e ON e.id = i.env_id
         WHERE i.from_env_id = ? AND i.env_id <> ? AND e.project_id = ?",
        [&env.id, &env.id, &env.project_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    for (from_env, path, to_path, by) in imports {
        let l = Link { from_env, from_path: path, from_key: String::new(), to_env: env.id.clone(), to_path, to_key: String::new() };
        n += l.insert(c, &env.project_id, by.as_deref().unwrap_or_default(), now)? as i64;
    }
    for e in envs::all(c, &env.project_id)? {
        if e.kind == envs::Kind::Ephemeral && e.trusted && e.base_id.as_deref() == Some(env.id.as_str()) && !e.labels.contains_key(envs::PREVIEW_LABEL) {
            n += Link::base(&e, env).insert(c, &env.project_id, "", e.created_at)? as i64;
        }
    }
    Ok(n)
}

/// [`record_before`]'s references: every value's of the project's other environments that names
/// `env` (`unkept_only`: only rows from before references were kept, the part a data key that
/// didn't open left for later).
fn record_values(c: &Conn<'_>, dek: Option<&Dek>, env: &EnvRow, unkept_only: bool) -> Result<i64> {
    let mut n = 0;
    type Row = (String, String, String, String, i64, String, Option<String>, i64, Option<Vec<u8>>);
    const COLUMNS: &str = "id, env_id, path, key, updated_at, updated_by, refs, version, CASE WHEN refs IS NULL THEN value END";
    let read = |r: &code_sql::Row<'_>| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?));
    let rows: Vec<Row> = if unkept_only {
        c.query(&format!("SELECT {COLUMNS} FROM secrets WHERE project_id = ? AND env_id <> ? AND owner = '' AND refs IS NULL"), [&env.project_id, &env.id], read)?
    } else {
        c.query(
            &format!("SELECT {COLUMNS} FROM secrets WHERE project_id = ? AND env_id <> ? AND owner = '' AND (refs IS NULL OR refs LIKE ?)"),
            params![env.project_id, env.id, format!("%\"{}.%", env.slug)],
            read,
        )?
    };
    for (id, from_env, path, key, at, by, stored, version, value) in rows {
        let found: Vec<Ref> = match (stored, value, dek) {
            (Some(stored), _, _) => serde_json::from_str::<Vec<String>>(&stored).unwrap_or_default().iter().flat_map(|d| crate::refs::refs(&format!("${{{d}}}"))).collect(),
            (None, Some(ct), Some(dek)) => match dek.open(&crate::crypto::value_aad(&env.project_id, &id, version), &ct) {
                Ok(v) => crate::refs::refs(v.expose()),
                Err(_) => {
                    tracing::warn!(project = %env.project_id, secret = %id, "a value from before references were kept doesn't open: its references into an environment that asks for approved reveals aren't recorded");
                    vec![]
                }
            },
            _ => vec![],
        };
        for r in found.into_iter().filter(|r| r.env.as_deref() == Some(env.slug.as_str())) {
            let l = Link { from_env: from_env.clone(), from_path: path.clone(), from_key: key.clone(), to_env: env.id.clone(), to_path: r.path, to_key: r.key };
            n += l.insert(c, &env.project_id, &by, at)? as i64;
        }
    }
    Ok(n)
}

/// Opens a project's sealed data key (its id, the sealed key).
pub(crate) type OpenDek<'a> = dyn Fn(&str, String) -> Result<Dek> + 'a;

/// Which projects [`record_before_projects`] records.
#[derive(Clone, Copy)]
pub(crate) enum Before {
    /// Every project not done (`secrets-gated-links-before-2`).
    All,
    /// Those `-2`, run at this time before a deleted project in its window counted, passed over
    /// (`secrets-gated-links-before-3`), and in them only the environments that already asked
    /// then ([`turned_on_since`]).
    PassedOverBy(i64),
}

/// Whether approved reveals were turned on in environment `slug` of `project` after `at`: its
/// `environment.policy` audit row saying "reveal approval on" (the one write that turns them on
/// writes it, in its transaction), under the slug it had then (renames since followed back). That
/// write recorded the links already there as made before it, and every link since is recorded as
/// it's made: recording them again would bring back what went. The audit decides it, not
/// `gated_links`: a reference recorded at turning on keeps its value's own time (`made_at`), and an
/// environment with no links then left no row at all.
fn turned_on_since(c: &Conn<'_>, project: &str, slug: &str, at: i64) -> Result<bool> {
    let rows: Vec<(String, Option<String>, String)> = c.query(
        "SELECT action, env, summary FROM audit WHERE project_id = ? AND at > ? AND action IN ('environment.policy', 'environment.rename') ORDER BY id DESC",
        params![project, at],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let mut names = BTreeSet::from([slug.to_string()]);
    for (action, env, summary) in rows {
        let Some(env) = env.filter(|e| names.contains(e)) else { continue };
        if action == "environment.rename" {
            // "renamed <old> to <new>", written under <new>.
            if let Some(old) = summary.strip_prefix("renamed ").and_then(|r| r.strip_suffix(&format!(" to {env}"))) {
                names.insert(old.to_string());
            }
        } else if summary.contains(", reveal approval on") {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `secrets-gated-links-before-2`, project by project: every environment that asks for approved
/// reveals now has its links recorded as made before ([`record_before`]), for links nodes from
/// before this table wrote while a rolling deploy put it on, rows from before references were
/// kept, and trusted ephemeral environments' bases. A project is marked in `gated_links_before`
/// in the write that records it, so it's never done twice. One with values from before references
/// were kept needs its data key (opened by `open` before its write: a customer's key is a call to
/// their KMS; `None`: the deployment key is sealed); when that doesn't open, everything else of the
/// project is recorded now and only those values wait (`values_pending`) for a later start: no
/// other project waits on it. A deleted project in its recovery window counts (only a closed one
/// doesn't), so recovering it finds its links recorded. Whether every project is done, so the
/// migration can be marked.
pub(crate) fn record_before_projects(db: &code_sql::Db, open: Option<&OpenDek<'_>>, which: Before) -> Result<bool> {
    const GATED: &str = "SELECT id FROM environments WHERE project_id = ? AND forgotten_at IS NULL AND protected = 1 AND COALESCE(reveal_approval, 0) = 1";
    const UNKEPT: &str = "SELECT CASE WHEN EXISTS (SELECT 1 FROM secrets WHERE project_id = ? AND owner = '' AND refs IS NULL) THEN 1 ELSE 0 END";
    const PROJECTS: &str = "SELECT p.project_id, p.dek FROM projects p WHERE p.closed_at IS NULL
             AND NOT EXISTS (SELECT 1 FROM gated_links_before b WHERE b.project_id = p.project_id AND b.values_pending = 0)
             AND EXISTS (SELECT 1 FROM environments e WHERE e.project_id = p.project_id AND e.forgotten_at IS NULL AND e.protected = 1 AND COALESCE(e.reveal_approval, 0) = 1)";
    let projects: Vec<(String, String)> = db.read(|c| match which {
        Before::All => c.query(PROJECTS, (), |r| Ok((r.get(0)?, r.get(1)?))),
        // Only those `-2` passed over (it read `forgotten_at IS NULL`): deleted before it ran, and
        // still in their window or recovered since. Never one that turned approved reveals on
        // after it, whose links since are recorded as they're made: recording them again as made
        // before would bring back what went.
        Before::PassedOverBy(at) => c.query(
            &format!(
                "{PROJECTS}
             AND ((p.forgotten_at IS NOT NULL AND p.forgotten_at <= ?)
                  OR EXISTS (SELECT 1 FROM audit a WHERE a.project_id = p.project_id AND a.action = 'project.recover' AND a.at >= ?))"
            ),
            params![at, at],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ),
    })?;
    let mut done = true;
    for (project, sealed) in projects {
        let unkept: i64 = db.read(|c| c.query_row(UNKEPT, [&project], |r| r.get(0)))?;
        let dek = match open.filter(|_| unkept == 1) {
            Some(open) => match open(&project, sealed) {
                Ok(dek) => Some(dek),
                Err(e) => {
                    tracing::warn!(%project, error = %e, "recording this project's references into environments that ask for approved reveals, from values from before references were kept, waits for a start where its data key opens");
                    None
                }
            },
            None => None,
        };
        let pending = db.write(|c| {
            let state: Option<i64> = c.query_row("SELECT values_pending FROM gated_links_before WHERE project_id = ?", [&project], |r| r.get(0)).optional()?;
            if state == Some(0) {
                return Ok::<_, Error>(false);
            }
            let now = code_sql::now_ms();
            let unkept: i64 = c.query_row(UNKEPT, [&project], |r| r.get(0))?;
            let gated: Vec<String> = c.query(GATED, [&project], |r| r.get(0))?;
            for id in gated {
                let env = envs::by_id(c, &id)?;
                if let Before::PassedOverBy(at) = which
                    && turned_on_since(c, &project, &env.slug, at)?
                {
                    continue;
                }
                match (state, &dek) {
                    (None, dek) => {
                        record_before(c, dek.as_ref(), &env, now)?;
                    }
                    (Some(_), Some(dek)) => {
                        record_values(c, Some(dek), &env, true)?;
                    }
                    (Some(_), None) => {}
                }
            }
            let pending = unkept == 1 && dek.is_none();
            c.execute(
                "INSERT INTO gated_links_before (project_id, values_pending, at) VALUES (?, ?, ?) ON CONFLICT (project_id) DO UPDATE SET values_pending = excluded.values_pending, at = excluded.at",
                params![project, pending as i64, now],
            )?;
            Ok(pending)
        })?;
        done &= !pending;
    }
    Ok(done)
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
