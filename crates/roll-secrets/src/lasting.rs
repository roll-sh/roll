//! What reads an environment as people (docs/secrets.md, "Approved reveals", "Reviewing lasting
//! access"): every registration that reads it later as its maker, where that maker is a person or a
//! token of theirs. Syncs, workload identities whose rule reveals there or that log a gateway in
//! (with who may log in as each), keys bound to hosts, folders shared with other projects, the
//! project's gateways, and its backup schedule. Each is listed with the lasting approval it was
//! made under, or none: made before approved reveals were turned on there, or while they were off. Turning the protection on
//! revokes nothing (but pauses a person's backup schedule), so this list is what its approvers
//! review. They act on a row through that registration's own route (pause a sync, disable an
//! identity, unbind a key, unshare a folder, remove a gateway, stop the backups), audited as
//! always. Promotes made out of it under a lasting approval are listed too, as what happened
//! (never active: a copy is made once). Names and places only, never a value, a credential or a
//! URL's path.
//!
//! The approval a registration was made under is recorded in the registration's own write
//! ([`Lasted::record`]), replacing what an earlier definition of it recorded. References a product
//! bound (`roll://`, `Secrets::bind_ref`) are kept by that product, so they're not listed here.

use crate::access::{Action, Caller, Scope};
use crate::caller::Origin;
use crate::reveal_requests::Lasting;
use crate::{Error, Result, Secrets, envs, from_json};
use code_sql::{Conn, OptionalExtension, params};
use serde::Serialize;
use std::collections::HashMap;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS lasting_approvals (
    registration TEXT NOT NULL,
    registration_id TEXT NOT NULL,
    env_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    request_id TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (registration, registration_id, env_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS lasting_approvals_env ON lasting_approvals (env_id);
";

/// The most rows of each kind listed.
const LIST_MAX: i64 = 500;

/// The lasting approvals one registration used, per environment (`env_id`, the reveal request's
/// id): none where no environment asks, or for a caller who waits on no one. Every registration
/// that asks for lasting access records it in its own write.
#[must_use = "record it in the registration's own write (Lasted::record)"]
#[derive(Debug, Default)]
pub(crate) struct Lasted(Vec<(String, String)>);

impl Lasted {
    pub(crate) fn one(env_id: String, request: String) -> Lasted {
        Lasted(vec![(env_id, request)])
    }

    pub(crate) fn extend(&mut self, other: Lasted) {
        self.0.extend(other.0);
    }

    /// The approvals this definition of registration `id` (of kind `registration`, one of
    /// [`crate::reveal_requests::REGISTRATIONS`]) was made under, in place of what an earlier one
    /// recorded: in the write that makes or changes it. `env_id`: the one environment it reads (a
    /// sync, hosts, a share), else every environment (an identity, a gateway). Only the database.
    pub(crate) fn record(&self, c: &Conn<'_>, project: &str, registration: &str, id: &str, env_id: Option<&str>, now: i64) -> Result<()> {
        match env_id {
            Some(env) => c.execute("DELETE FROM lasting_approvals WHERE registration = ? AND registration_id = ? AND env_id = ?", [registration, id, env])?,
            None => c.execute("DELETE FROM lasting_approvals WHERE registration = ? AND registration_id = ? AND project_id = ?", [registration, id, project])?,
        };
        for (env_id, request) in &self.0 {
            c.execute(
                "INSERT INTO lasting_approvals (registration, registration_id, env_id, project_id, request_id, at) VALUES (?, ?, ?, ?, ?, ?)",
                params![registration, id, env_id, project, request, now],
            )?;
        }
        Ok(())
    }

    /// Dropped: what it was used for isn't kept here (a reference a product binds, an identity a
    /// restore brings back disabled and with no maker, which enabling asks for again).
    pub(crate) fn not_kept(self) {}
}

/// One registration that reads an environment as a person (`GET …/environments/{env}/lasting-access`).
#[derive(Debug, Serialize)]
pub struct LastingAccess {
    /// Which one: a sync's, an identity's or a gateway's id; the key's secret id (hosts: its route
    /// takes `lasting.paths[0]` and `lasting.name`); `<project>:<folder>` (export: the project
    /// it's shared with is `lasting.to`).
    pub id: String,
    /// What it is, as a lasting request names it: its kind, name, folders and keys, and where the
    /// values go (a sync's target by host, the hosts, the project) or what it may do.
    pub lasting: Lasting,
    /// The same in roll's words.
    pub what: String,
    /// Who made it: `usr_…` or a token of theirs (`token:<id>`).
    pub maker: String,
    /// The person it reads as (`usr_…`).
    pub person: String,
    pub made_at: i64,
    /// The lasting approval (a reveal request's id) it was made under; absent: made before
    /// approved reveals were turned on here, or while they were off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval: Option<String>,
    /// It reads now: a paused sync or a disabled identity doesn't.
    pub active: bool,
    /// Why it can't be shown in full (a sync whose sealed URLs don't open: its target by host
    /// only, and no `lasting.bound`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// A sync's id, kind, folder, keys, stored target, its sealed URLs, when and by whom it was made,
/// and when it was paused.
type SyncRow = (String, String, String, Option<String>, String, Option<Vec<u8>>, i64, String, Option<i64>);

/// A row before its maker is known to be a person.
struct Found {
    id: String,
    lasting: Lasting,
    by: String,
    made_at: i64,
    active: bool,
    /// The approval it was made under, when it's not recorded in `lasting_approvals` (a promote's).
    approval: Option<String>,
    /// [`LastingAccess::problem`].
    problem: Option<String>,
}

impl Secrets {
    /// What reads `slug` as people, made-before-the-protection first, then newest first: for its
    /// standing admins (those who decide its reveal requests; an elevation doesn't show it) and the
    /// operator. 404 to anyone else.
    pub fn lasting_access(&self, project: &str, slug: &str, caller: &Caller) -> Result<Vec<LastingAccess>> {
        if !caller.grants.sees(project) {
            return Err(Error::NotFound(format!("no project {project}")));
        }
        let dek = self.project(project)?;
        if !self.standing_allows(caller, Action::Admin, &Scope::env(project, slug))? {
            return Err(Error::NotFound(format!("no environment {slug}")));
        }
        let (found, approvals) = self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            let approvals: HashMap<(String, String), String> =
                c.query("SELECT registration, registration_id, request_id FROM lasting_approvals WHERE env_id = ?", [&env.id], |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?)))?.into_iter().collect();
            Ok::<_, Error>((self.found(c, &env, &dek)?, approvals))
        })?;
        let mut makers: HashMap<String, Option<String>> = HashMap::new();
        let mut out = vec![];
        for f in found {
            if !makers.contains_key(&f.by) {
                let person = match self.maker(&f.by)? {
                    Origin::Person(p) => Some(p),
                    Origin::Operator | Origin::Gone => None,
                };
                makers.insert(f.by.clone(), person);
            }
            let Some(person) = makers[&f.by].clone() else { continue };
            let approval = f.approval.clone().or_else(|| approvals.get(&(f.lasting.registration.clone(), f.id.clone())).cloned());
            out.push(LastingAccess { what: f.lasting.what(), id: f.id, lasting: f.lasting, maker: f.by, person, made_at: f.made_at, approval, active: f.active, problem: f.problem });
        }
        out.sort_by(|a, b| (a.approval.is_some(), std::cmp::Reverse(a.made_at), &a.id).cmp(&(b.approval.is_some(), std::cmp::Reverse(b.made_at), &b.id)));
        Ok(out)
    }

    /// Every registration that reads `env` as its maker, whoever that is.
    fn found(&self, c: &Conn<'_>, env: &envs::EnvRow, dek: &crate::crypto::Dek) -> Result<Vec<Found>> {
        let slug = env.slug.as_str();
        let mut out = vec![];
        let syncs: Vec<SyncRow> = c.query(
            "SELECT id, kind, path, keys, target, urls, created_at, created_by, paused_at FROM syncs WHERE env_id = ? ORDER BY created_at DESC LIMIT ?",
            params![env.id, LIST_MAX],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
        )?;
        for (id, kind, path, keys, target, urls, made_at, by, paused_at) in syncs {
            let keys: Option<Vec<String>> = keys.map(|k| from_json(&k));
            // Its URLs opened as the sync's own routes do: `bound` digests the target as made, as
            // the request that made it did. One whose URLs don't open is still listed, by host,
            // with no `bound` (it would digest another target) and saying so.
            let mut target: serde_json::Value = serde_json::from_str(&target).unwrap_or_default();
            let opened = urls.as_ref().map_or(Ok(()), |sealed| crate::syncs::open_urls_into(dek, &env.project_id, &id, sealed, &mut target));
            let mut lasting = self.sync_lasting_of(&kind, slug, &path, &keys, &target)?;
            let problem = opened.err().map(|e| {
                tracing::warn!(sync = %id, error = %e, "a sync's sealed URLs don't open");
                lasting.bound = None;
                "its target's sealed URLs don't open, so it's shown by host only".to_string()
            });
            out.push(Found { lasting, id, by, made_at, active: paused_at.is_none(), approval: None, problem });
        }
        for (i, jwks) in crate::identities::of_project(c, &env.project_id, LIST_MAX)? {
            let here = i.environments.as_ref().is_none_or(|e| e.iter().any(|e| e == slug));
            let lasting = match &i.gateway {
                // It logs its gateway in, which relays every environment.
                Some(g) => crate::caller::gateway_identity_definition(&i.name, slug, g, i.trust(jwks.as_deref())),
                None if here && i.actions.contains(&Action::Reveal) => crate::caller::identity_definition(&i.name, slug, &i.paths, &i.actions, i.trust(jwks.as_deref())),
                None => continue,
            };
            out.push(Found { lasting, id: i.id, by: i.created_by, made_at: i.created_at, active: i.disabled_at.is_none(), approval: None, problem: None });
        }
        let hosts: Vec<(String, String, String, String, String, i64)> = c.query(
            "SELECT h.secret_id, s.key, s.path, h.binding, h.set_by, h.set_at FROM key_hosts h JOIN secrets s ON s.id = h.secret_id WHERE s.env_id = ? ORDER BY h.set_at DESC LIMIT ?",
            params![env.id, LIST_MAX],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )?;
        for (id, key, path, binding, by, made_at) in hosts {
            let to = serde_json::from_str::<crate::placeholders::Hosts>(&binding).map(|h| h.hosts.join(", ")).unwrap_or_default();
            out.push(Found { lasting: Lasting::new("hosts", key.clone(), slug, [path], Some(vec![key]), to), id, by, made_at, active: true, approval: None, problem: None });
        }
        let exports: Vec<(String, String, i64, String)> =
            c.query("SELECT path, to_project, created_at, created_by FROM exports WHERE env_id = ? ORDER BY created_at DESC LIMIT ?", params![env.id, LIST_MAX], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        for (path, to, made_at, by) in exports {
            out.push(Found { id: export_id(&to, &path), lasting: Lasting::new("export", path.clone(), slug, [path], None, to), by, made_at, active: true, approval: None, problem: None });
        }
        let gateways: Vec<(String, String, i64, String)> =
            c.query("SELECT id, name, created_at, created_by FROM gateways WHERE project_id = ? ORDER BY created_at DESC LIMIT ?", params![env.project_id, LIST_MAX], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        for (id, name, made_at, by) in gateways {
            out.push(Found { lasting: Lasting::new("gateway", name.clone(), slug, ["/".to_string()], None, name), id, by, made_at, active: true, approval: None, problem: None });
        }
        let schedule: Option<(String, String, i64, String, Option<i64>)> =
            c.query_row("SELECT bucket, recipient, created_at, created_by, paused_at FROM backup_schedules WHERE project_id = ?", [&env.project_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).optional()?;
        if let Some((bucket, recipient, made_at, by, paused_at)) = schedule {
            out.push(Found { id: env.project_id.clone(), lasting: crate::backup_schedule::lasting(self.keys()?, slug, &bucket, &recipient), by, made_at, active: paused_at.is_none(), approval: None, problem: None });
        }
        // Promotes out of it, each under its own approval, used once: what happened, not what reads.
        let promotes: Vec<(String, String, String, i64)> = c.query(
            "SELECT id, lasting, requested_by, used_at FROM reveal_requests WHERE env_id = ? AND kind = 'lasting' AND state = 'used' AND used_at IS NOT NULL AND lasting LIKE '%\"registration\":\"promote\"%' ORDER BY used_at DESC LIMIT ?",
            params![env.id, LIST_MAX],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        for (id, lasting, by, used_at) in promotes {
            let Ok(lasting) = serde_json::from_str::<Lasting>(&lasting) else { continue };
            if lasting.registration == "promote" {
                out.push(Found { approval: Some(id.clone()), id, lasting, by, made_at: used_at, active: false, problem: None });
            }
        }
        Ok(out)
    }
}

/// A share's id here: the project it's shared with and the folder.
pub(crate) fn export_id(to: &str, path: &str) -> String {
    format!("{to}:{path}")
}
