//! A resource that moves to another project, and the logins its old project made for it
//! (docs/secrets.md, "When a resource moves"). A managed or dynamic credential made while the
//! resource was at home in its project says so, in the write that keeps it: once another project is
//! its home, that credential ends. One made while it was at home elsewhere, or nowhere, was made
//! knowing that, and stays. So does everything while the resource has no home, or came back before
//! roll looked. A home roll can't read ends nothing: the next pass asks again.
//!
//! The move itself ends them ([`Secrets::watch_workspace`]), and a pass every few minutes ends what
//! a crash in between left ([`Secrets::sweep_moved`]).

use crate::access::{Action, Caller, Scope};
use crate::links::{Link, Mode};
use crate::{Error, Result, Secrets};
use code_sql::params;
use serde::Serialize;
use serde_json::Value as Json;
use std::collections::{BTreeSet, HashMap};

/// Who ends them in the audit log.
const MOVES: &str = "roll:moves";
/// How often a pass looks for what a move left.
const PASS_MS: i64 = 5 * 60_000;
/// The keys one answer of [`Secrets::moves_stop`] names at most.
const NAMED: usize = 200;

/// Keep on a managed credential's link state whether its resource was at home in its project.
pub(crate) fn note(state: &mut Json, homed: bool) {
    state["homed"] = homed.into();
}

/// What [`note`] kept: none on a credential made before roll kept it.
pub(crate) fn homed(state: &Json) -> Option<bool> {
    state.get("homed").and_then(Json::as_bool)
}

/// Why `link`'s credentials end.
pub(crate) fn moved(link: &Link) -> String {
    format!("{} {} moved to another project. Someone who may use it there links it again, or unlink it", link.kind, link.r#ref)
}

/// What stops when a resource moves away (`GET /v1/secrets/moves/{kind}/{ref}`).
#[derive(Debug, Serialize)]
pub struct Stops {
    /// The project it's at home in.
    pub project: String,
    pub stops: Vec<Stop>,
    /// Keys that stop too, which the caller may not see (or past the first [`NAMED`]).
    pub more: usize,
}

/// A key that stops working when its resource moves away.
#[derive(Debug, Serialize)]
pub struct Stop {
    pub environment: String,
    pub path: String,
    pub key: String,
    /// `managed` and `dynamic`: its login ends. `live`: it can't read the resource any more.
    pub mode: Mode,
}

/// A managed key with its environment's slug, its link and its link state.
pub(crate) struct Managed {
    pub(crate) project: String,
    pub(crate) slug: String,
    pub(crate) path: String,
    pub(crate) key: String,
    pub(crate) link: Link,
    pub(crate) state: Json,
}

impl Secrets {
    /// Whether `kind ref` is at home in a project that isn't `project`.
    pub(crate) fn moved_away(&self, project: &str, kind: &str, r#ref: &str) -> Result<bool> {
        Ok(self.home_of(kind, r#ref)?.is_some_and(|home| home != project))
    }

    /// End what former projects of `only` (a kind and a ref, else of every resource) made for it
    /// while it was theirs. Answers how many credentials; an error once everything else is ended,
    /// when a home couldn't be read or a login not ended, so whoever asked asks again.
    pub(crate) fn end_moved(&self, only: Option<(&str, &str)>) -> Result<u64> {
        let roll = Caller::consumer(MOVES);
        let mut ended = 0;
        // Each resource's home, asked once. One that can't be read is as good as none.
        let failed = std::cell::Cell::new(None);
        let mut homes: HashMap<(String, String), Option<String>> = HashMap::new();
        let mut away = |project: &str, link: &Link| {
            let home = homes.entry((link.kind.clone(), link.r#ref.clone())).or_insert_with(|| {
                self.home_of(&link.kind, &link.r#ref).unwrap_or_else(|e| {
                    tracing::warn!(kind = %link.kind, "a resource's home can't be read, so nothing made for it is ended: {e}");
                    failed.set(Some(e));
                    None
                })
            });
            home.as_deref().is_some_and(|home| home != project)
        };
        let about = |link: &Link| only.is_none_or(|(kind, r#ref)| link.kind == kind && link.r#ref == r#ref);
        let mut seen = BTreeSet::new();
        for m in self.managed("s.link_state LIKE '%\"homed\":true%'", only)? {
            if !about(&m.link) || !away(&m.project, &m.link) || crate::sweep::ended(Some(&m.state)) {
                continue;
            }
            // One credential, whatever the keys that share it.
            if !seen.insert((m.project.clone(), m.slug.clone(), m.state.get("credential").and_then(Json::as_str).unwrap_or(&m.key).to_string())) {
                continue;
            }
            match self.end_credential(&m.project, &m.slug, (&m.path, &m.key), &m.link, Some(&m.state), &roll, moved(&m.link), crate::sweep::Ends::Moved) {
                Ok(_) => ended += 1,
                // Rotated, unlinked or moved back meanwhile: the next pass looks again.
                Err(Error::Conflict(..)) => {}
                Err(e) => {
                    tracing::warn!(project = %m.project, env = %m.slug, key = %m.key, "ending a login of a resource that moved failed: {e}");
                    failed.set(Some(e));
                }
            }
        }
        for (id, home, link) in self.noted_leases()? {
            let Ok(link) = serde_json::from_str::<Link>(&link) else { continue };
            if about(&link) && away(&home, &link) {
                match self.end_moved_lease(&id, &home, &link, &roll) {
                    Ok(true) => ended += 1,
                    Ok(false) => {}
                    Err(e) => {
                        tracing::warn!(lease = %id, "ending a login of a resource that moved failed: {e}");
                        failed.set(Some(e));
                    }
                }
            }
        }
        failed.take().map_or(Ok(ended), Err)
    }

    /// [`Secrets::end_moved`] for every resource, every few minutes on the node that sweeps, and as
    /// it starts: what a node that stopped right after a move left. At the next pass again, when it
    /// couldn't look at all of it.
    pub(crate) fn sweep_moved(&self) -> Result<u64> {
        use std::sync::atomic::Ordering::Relaxed;
        let now = self.db.now_ms()?;
        if now - self.moved_at.load(Relaxed) < PASS_MS {
            return Ok(0);
        }
        let ended = self.end_moved(None)?;
        self.moved_at.store(now, Relaxed);
        Ok(ended)
    }

    /// The leases (a dynamic credential, a replaced managed one in its grace) made while their
    /// resource was at home in the project whose key it is: id, that project, link.
    fn noted_leases(&self) -> Result<Vec<(String, String, String)>> {
        Ok(self.db.read(|c| {
            c.query("SELECT l.id, e.project_id, l.link FROM leases l JOIN environments e ON e.id = l.env_id WHERE l.homed = 1 AND l.revoked_at IS NULL", (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        })?)
    }

    /// End lease `id`, of a key in `project`: due now and in the audit log in one write, then
    /// revoked (a failed revoke is the sweeper's, as any due lease's).
    fn end_moved_lease(&self, id: &str, project: &str, link: &Link, by: &Caller) -> Result<bool> {
        let now = self.db.now_ms()?;
        let claimed = self.db.write(|c| {
            if !self.moved_away(project, &link.kind, &link.r#ref)? {
                return Ok(false);
            }
            let row: Vec<(String, String, String, String)> =
                c.query("SELECT l.project_id, e.slug, COALESCE(l.path, '/'), l.key FROM leases l JOIN environments e ON e.id = l.env_id WHERE l.id = ? AND l.homed = 1 AND l.revoked_at IS NULL", [id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?;
            let Some((held_by, slug, path, key)) = row.into_iter().next() else { return Ok(false) };
            c.execute("UPDATE leases SET homed = 0, expires_at = ? WHERE id = ?", params![now, id])?;
            let keys: Vec<String> = Some(key).filter(|k| !k.is_empty()).into_iter().collect();
            crate::audit::record(c, self.keys()?, &held_by, by, "lease.revoke", Some(&slug), Some(&path), &keys, &format!("ended {id}: {} {} moved to another project", link.kind, link.r#ref), now)?;
            Ok::<_, Error>(true)
        })?;
        if claimed && let Err(e) = self.revoke_one(id) {
            tracing::warn!(lease = %id, "revoking a login of a resource that moved failed (the sweeper retries): {e}");
        }
        Ok(claimed)
    }

    /// Managed keys of projects that are there, where `cond` holds: of those that link `only`, or
    /// of every project.
    pub(crate) fn managed(&self, cond: &str, only: Option<(&str, &str)>) -> Result<Vec<Managed>> {
        let linking = if only.is_some() { " AND s.project_id IN (SELECT project_id FROM link_refs WHERE link_kind = ? AND link_ref = ?)" } else { "" };
        let sql = format!(
            "SELECT s.project_id, e.slug, s.path, s.key, s.link, s.link_state FROM secrets s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL
             WHERE s.owner = '' AND s.link IS NOT NULL AND s.link_state IS NOT NULL AND {cond}{linking} AND {} ORDER BY s.project_id, e.slug, s.path, s.key",
            crate::deleted::live("s.project_id")
        );
        type Row = (String, String, String, String, String, String);
        let row = |r: &code_sql::Row<'_>| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?));
        let rows: Vec<Row> = self.db.read(|c| match only {
            Some((kind, r#ref)) => c.query(&sql, [kind, r#ref], row),
            None => c.query(&sql, (), row),
        })?;
        Ok(rows
            .into_iter()
            .filter_map(|(project, slug, path, key, link, state)| Some(Managed { project, slug, path, key, link: serde_json::from_str(&link).ok()?, state: serde_json::from_str(&state).ok()? }))
            .collect())
    }

    /// What stops in the project `kind ref` is at home in once it moves to another, for whoever
    /// may move it: an admin of that project. Nothing is asked of the resource's product.
    pub fn moves_stop(&self, kind: &str, r#ref: &str, caller: &Caller) -> Result<Stops> {
        let none = || Error::NotFound(format!("{kind} {ref} isn't at home in a project you manage"));
        let Some(project) = self.home_of(kind, r#ref)?.filter(|p| caller.allows(Action::Admin, &Scope::project(p))) else { return Err(none()) };
        // A project that trusts it without being its home (the operator's, an admin's own) goes on
        // reading it.
        let keeps = {
            let unread = |e: roll_workspace::Error| Error::Internal(e.to_string());
            let owner = self.workspace.get(roll_workspace::Scope::All, &project).map_err(unread)?.owner;
            owner.is_empty() || (self.workspace.owners_of(&project).map_err(unread)?.contains(&owner) && self.person(&owner)?.is_some_and(|p| p.admin))
        };
        let rows: Vec<(String, String, String, String, Option<String>)> = self.db.read(|c| {
            c.query(
                "SELECT e.slug, s.path, s.key, s.link, s.link_state FROM secrets s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL WHERE s.project_id = ? AND s.owner = '' AND s.link IS NOT NULL ORDER BY e.position, e.slug, s.path, s.key",
                [&project],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
        })?;
        let (mut stops, mut more) = (vec![], 0);
        for (environment, path, key, link, state) in rows {
            let Ok(link) = serde_json::from_str::<Link>(&link) else { continue };
            if link.kind != kind || link.r#ref != r#ref {
                continue;
            }
            let ends = match link.mode {
                Mode::Managed => state.and_then(|s| serde_json::from_str::<Json>(&s).ok()).is_some_and(|s| homed(&s) == Some(true) && !crate::sweep::ended(Some(&s))),
                Mode::Live | Mode::Dynamic => !keeps,
            };
            if !ends {
                continue;
            }
            if stops.len() < NAMED && caller.allows(Action::Read, &Scope::at(&project, &environment, &path).key(&key)) {
                stops.push(Stop { environment, path, key, mode: link.mode });
            } else {
                more += 1;
            }
        }
        Ok(Stops { project, stops, more })
    }

    /// Managed keys whose login still opens a resource that's another project's now, and that no
    /// move ends: made before roll kept where the resource was at home, or made elsewhere by a
    /// project that may not use it any more. For roll's admins, who end each or leave it
    /// ([`crate::health::Issue::LoginLeft`]). `only`: that project's.
    pub(crate) fn logins_left(&self, only: Option<&str>) -> Result<Vec<(String, crate::health::Finding)>> {
        let mut out = vec![];
        let mut homes: HashMap<(String, String), bool> = HashMap::new();
        let mut members: HashMap<String, BTreeSet<(String, String)>> = HashMap::new();
        for m in self.managed("s.link_state NOT LIKE '%\"homed\":true%' AND s.link_state LIKE '%\"handle\":%'", None)? {
            if only.is_some_and(|p| p != m.project) {
                continue;
            }
            let at = (m.link.kind.clone(), m.link.r#ref.clone());
            let homeable = *homes.entry(at.clone()).or_insert_with(|| self.home_of(&at.0, &at.1).is_ok_and(|h| h.is_some()));
            if !homeable || !self.moved_away(&m.project, &at.0, &at.1).unwrap_or(false) {
                continue;
            }
            if homed(&m.state) == Some(false) {
                // Made while it was another's: on purpose, for as long as the project may use it.
                if !members.contains_key(&m.project) {
                    members.insert(m.project.clone(), self.members(&m.project)?);
                }
                if members[&m.project].contains(&at) {
                    continue;
                }
            }
            let day = m.state.get("issued_at").and_then(Json::as_i64).map(|at| format!("Made {}. ", crate::health::chrono_day(at))).unwrap_or_default();
            let detail = format!("{day}It still opens {} {}, which another project has now. End it, or dismiss this if they know.", at.0, at.1);
            out.push((m.project, crate::health::found(crate::health::Issue::LoginLeft, m.slug, m.path, m.key, detail)));
        }
        Ok(out)
    }

    /// End such a key's login by hand (`POST …/secrets/{key}/end`): one of roll's admins'.
    pub fn end_login(&self, project: &str, slug: &str, path: &str, key: &str, caller: &Caller) -> Result<String> {
        let path = crate::names::path(path)?;
        caller.need(Action::Admin, &Scope::at(project, slug, &path).key(key))?;
        if !caller.grants.everything() {
            return Err(Error::Forbidden(format!("only roll's admins end {key}'s login from here: unlink it, or link it again")));
        }
        let Some(m) = self.managed_key(project, slug, &path, key)? else { return Err(Error::NotFound(format!("no login of {key} in {slug}:{path}"))) };
        if crate::sweep::ended(Some(&m.state)) {
            return Err(Error::Conflict("conflict", format!("{key}'s login is ended already")));
        }
        if !self.moved_away(project, &m.link.kind, &m.link.r#ref)? {
            return Err(Error::Conflict("conflict", format!("{} {} isn't another project's: rotate {key} instead", m.link.kind, m.link.r#ref)));
        }
        self.end_credential(project, slug, (&path, key), &m.link, Some(&m.state), caller, moved(&m.link), crate::sweep::Ends::Moved)
    }

    fn managed_key(&self, project: &str, slug: &str, path: &str, key: &str) -> Result<Option<Managed>> {
        let row: Vec<(String, String)> = self.db.read(|c| {
            let env = crate::envs::by_slug(c, project, slug)?;
            Ok::<_, Error>(c.query("SELECT link, link_state FROM secrets WHERE env_id = ? AND path = ? AND key = ? AND owner = '' AND link IS NOT NULL AND link_state IS NOT NULL", [&env.id, path, key], |r| Ok((r.get(0)?, r.get(1)?)))?)
        })?;
        Ok(row.into_iter().next().and_then(|(link, state)| {
            Some(Managed { project: project.into(), slug: slug.into(), path: path.into(), key: key.into(), link: serde_json::from_str(&link).ok()?, state: serde_json::from_str(&state).ok()? })
        }))
    }
}
