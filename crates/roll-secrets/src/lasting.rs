//! What reads an environment as people (docs/secrets.md, "Approved reveals", "Reviewing lasting
//! access"): every registration that reads it later as its maker, where that maker is a person or a
//! token of theirs. Syncs, workload identities whose rule reveals there or that log a gateway in
//! (with who may log in as each), keys bound to hosts, folders shared with other projects, the
//! project's gateways, its backup schedule, the values and folders of the project's other
//! environments that reference or import it, and the trusted ephemeral environments on it
//! (`crate::gated_links`). Each is listed with the lasting approval it was
//! made under, or none: made before approved reveals were turned on there, or while they were off. Turning the protection on
//! revokes nothing (but pauses a person's backup schedule), so this list is what its approvers
//! review. They act on a row through that registration's own route (pause a sync, disable an
//! identity, unbind a key, unshare a folder, remove a gateway, stop the backups, turn roll previews'
//! `secrets.allow_production` off), audited as
//! always. Promotes made out of it under a lasting approval are listed too, as what happened
//! (never active: a copy is made once). Names and places only, never a value, a credential or a
//! URL's path.
//!
//! The approval a registration was made under is recorded in the registration's own write
//! ([`Lasted::record`]), replacing what an earlier definition of it recorded. References a product
//! bound (`roll://`, `Secrets::bind_ref`) are kept by that product, so they're not listed here.
//! roll previews' rules are kept by previews too, but what they read a gated environment by is
//! recorded here ([`PreviewRead`]), so they're listed, and a preview reads it only while that is.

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
CREATE TABLE IF NOT EXISTS preview_reads (
    project_id TEXT NOT NULL,
    rule TEXT NOT NULL,
    env_id TEXT NOT NULL,
    lasting TEXT NOT NULL,
    digest TEXT NOT NULL,
    made_by TEXT NOT NULL,
    made_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, rule, env_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS preview_reads_env ON preview_reads (env_id);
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
    /// it's shared with is `lasting.to`); roll previews' rule (preview: `lasting.name` too); a
    /// link's `lnk_…` (value-reference: the key `lasting.name` in the folder `lasting.to`,
    /// `<environment>:<folder>`, references it; import: that folder imports it; base: the trusted
    /// ephemeral environment `lasting.name` is on it).
    pub id: String,
    /// What it is, as a lasting request names it: its kind, name, folders and keys, and where the
    /// values go (a sync's target by host, the hosts, the project) or what it may do.
    pub lasting: Lasting,
    /// The same in roll's words.
    pub what: String,
    /// Who made it: `usr_…` or a token of theirs (`token:<id>`).
    pub maker: String,
    /// The person it reads as (`usr_…`); empty for a reference, an import or a base a person didn't
    /// write (the operator, a token with no person, an import set where nobody had to decide it).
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

/// Who reads by a [`PreviewRead`]: every trusted preview of the project, while its rules have
/// `secrets.allow_production`.
const PREVIEWS_TO: &str = "every trusted preview of the project (secrets.allow_production)";
const PREVIEW_WHAT: &str = "letting the project's trusted previews read this environment by a rule (secrets.allow_production)";

/// One way roll previews' rules let a project's trusted previews read an environment while
/// `secrets.allow_production` is on (docs/previews.md, "Secrets"): the base they follow (`rule`
/// `secrets.base`, the folder `/`, every key) or one rule's `roll://` reference (`rule` its scope
/// and name, its folder and key). Where the environment asks for approved reveals it's lasting
/// access (`registration: "preview"`, `name` the rule), recorded here under `rule`: previews keeps
/// its rules in a database of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewRead {
    pub rule: String,
    pub environment: String,
    pub path: String,
    pub key: Option<String>,
}

impl PreviewRead {
    /// The registration it is, as a lasting request names it.
    pub fn lasting(&self) -> Lasting {
        Lasting::new("preview", self.rule.clone(), &self.environment, [self.path.clone()], self.key.clone().map(|k| vec![k]), PREVIEWS_TO)
    }

    fn scope<'a>(&'a self, project: &'a str) -> Scope<'a> {
        Scope::at(project, &self.environment, &self.path)
    }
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
                let person = match f.by.as_str() {
                    "" => None,
                    by => match self.maker(by)? {
                        Origin::Person(p) => Some(p),
                        Origin::Operator | Origin::Gone => None,
                    },
                };
                makers.insert(f.by.clone(), person);
            }
            // A link from another environment is read by everyone who reads it, whoever wrote it:
            // listed whatever its maker (`person` empty when it isn't a person's).
            let link = [crate::gated_links::VALUE_REFERENCE, crate::gated_links::IMPORT, crate::gated_links::BASE].contains(&f.lasting.registration.as_str());
            let Some(person) = makers[&f.by].clone().or_else(|| link.then(String::new)) else { continue };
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
        // roll previews' rules its trusted previews read it by, as saved (`PreviewRead`).
        let previews: Vec<(String, String, String, i64)> =
            c.query("SELECT rule, lasting, made_by, made_at FROM preview_reads WHERE env_id = ? ORDER BY made_at DESC LIMIT ?", params![env.id, LIST_MAX], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        for (id, lasting, by, made_at) in previews {
            let Ok(lasting) = serde_json::from_str::<Lasting>(&lasting) else { continue };
            out.push(Found { id, lasting, by, made_at, active: true, approval: None, problem: None });
        }
        // Values and folders of the project's other environments that reference or import it
        // (gated_links.rs): stopped by changing the value (`lasting.name` its key, in
        // `lasting.to`'s folder) or removing the import.
        for (id, lasting, by, made_at) in crate::gated_links::into(c, env, LIST_MAX)? {
            out.push(Found { id, lasting, by, made_at, active: true, approval: None, problem: None });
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

impl Secrets {
    /// roll previews saving a project's rules as `caller` (docs/previews.md, "Secrets"). Each of
    /// `asked` (read by trusted previews now and not before: `secrets.allow_production` turned on,
    /// a new base, a new reference) needs reveal on its folder and, where its environment asks for
    /// approved reveals, a lasting approval for exactly it (none for a caller who waits on no one:
    /// the operator, an admin's session): every one is checked first, using none, so one refused
    /// refuses them all. Each of `kept` (read before too: the dashboard's form sends every rule
    /// back) is asked nothing, but one with no record here is recorded when it passes now (an
    /// approval that's waiting for it is used); those still without one are answered (their
    /// definitions, to ask with), one whose saver may not reveal there too. Approvals are used in
    /// the write that records what was saved, by whom and under which approval, so a save that
    /// fails here spends none. What the project's other rules recorded is dropped. previews' rules
    /// are in its own database, so this is recorded before they're saved: if that save fails, a
    /// record names a rule no preview reads by, which opens nothing (a preview reads by its rules as
    /// saved, [`Secrets::preview_reads_unheld`]); it shows in the list until the project's next
    /// save drops it.
    pub fn keep_preview_reads(&self, caller: &Caller, project: &str, asked: &[PreviewRead], kept: &[PreviewRead]) -> Result<Vec<Lasting>> {
        // Who saved it: nothing to record, no one to name (a workload identity's login may still
        // turn the rules off).
        let by = if asked.is_empty() && kept.is_empty() { String::new() } else { self.maker_of(caller)? };
        for r in asked {
            if !caller.allows(Action::Reveal, &r.scope(project)) {
                return Err(Error::Forbidden(format!("{}: letting trusted previews read {}:{} needs reveal there in roll secrets", r.rule, r.environment, r.path)));
            }
            caller.need_lasting_unspent(&r.scope(project), PREVIEW_WHAT, r.lasting())?;
        }
        let mut waiting = Vec::new();
        let mut passing = Vec::new();
        let unheld = self.unheld(project, kept)?;
        for r in kept.iter().zip(unheld).filter_map(|(r, why)| why.map(|_| r)) {
            if !caller.allows(Action::Reveal, &r.scope(project)) {
                waiting.push(r.lasting());
                continue;
            }
            match caller.need_lasting_unspent(&r.scope(project), PREVIEW_WHAT, r.lasting()) {
                Ok(()) => passing.push(r),
                Err(Error::LastingApprovalRequired(_, ask)) => waiting.push(ask.lasting),
                Err(Error::RevealApprovalRequired(_) | Error::StepUpRequired(_) | Error::Forbidden(_) | Error::NeedsSession(_)) => waiting.push(r.lasting()),
                Err(e) => return Err(e),
            }
        }
        let rules: Vec<&str> = asked.iter().chain(kept).map(|r| r.rule.as_str()).collect();
        let now = self.db.now_ms()?;
        let mac = self.keys()?;
        let raced = self.db.write(|c| {
            // Each approval used here, with what it pays for: an asked rule's refusal refuses the
            // save; a kept one's (its approval used meanwhile) leaves it waiting.
            let mut used: Vec<(&PreviewRead, Lasted)> = Vec::new();
            let mut raced = Vec::new();
            for (r, must) in asked.iter().map(|r| (r, true)).chain(passing.iter().map(|r| (*r, false))) {
                let lasted = match caller.reveal_gate() {
                    Some(g) => g.lasting_in(c, caller, project, &r.lasting(), now),
                    None => Ok(Lasted::default()),
                };
                match lasted {
                    Ok(l) => used.push((r, l)),
                    Err(Error::LastingApprovalRequired(_, ask)) if !must => raced.push(ask.lasting),
                    Err(e) => return Err(e),
                }
            }
            // Each rule dropped is audited in the environment it read, naming who saved the rules
            // (an approver's "Turn off" among them), and each one recorded too.
            let recorded: Vec<(String, String)> =
                c.query("SELECT p.rule, e.slug FROM preview_reads p JOIN environments e ON e.id = p.env_id WHERE p.project_id = ?", [project], |r| Ok((r.get(0)?, r.get(1)?)))?;
            for (rule, env) in recorded.iter().filter(|(rule, _)| !rules.contains(&rule.as_str()) || used.iter().any(|(r, _)| r.rule == *rule)) {
                c.execute("DELETE FROM preview_reads WHERE project_id = ? AND rule = ?", [project, rule.as_str()])?;
                c.execute("DELETE FROM lasting_approvals WHERE registration = 'preview' AND project_id = ? AND registration_id = ?", [project, rule.as_str()])?;
                if !used.iter().any(|(r, _)| r.rule == *rule) {
                    crate::audit::record(c, mac, project, caller, "preview_rule.drop", Some(env), None, &[], &format!("the project's trusted previews no longer read {env} by roll previews' rule {rule}"), now)?;
                }
            }
            for (r, lasted) in &used {
                lasted.record(c, project, "preview", &r.rule, None, now)?;
                // Only where the environment asks: nowhere else is it waited on.
                let env: Option<String> = c.query_row(GATED_ENV, [project, r.environment.as_str()], |x| x.get(0)).optional()?;
                if let Some(env) = env {
                    let l = r.lasting();
                    c.execute(
                        "INSERT INTO preview_reads (project_id, rule, env_id, lasting, digest, made_by, made_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
                        params![project, r.rule, env, crate::json(&l), l.digest(project), by, now],
                    )?;
                    crate::audit::record(c, mac, project, caller, "preview_rule.record", Some(&r.environment), Some(&r.path), r.key.as_slice(), &l.what(), now)?;
                }
            }
            Ok::<_, Error>(raced)
        })?;
        waiting.extend(raced);
        Ok(waiting)
    }

    /// Whether `env` of `project` asks for approved reveals (docs/secrets.md, "Approved reveals"):
    /// roll previews refuses a preview's own variable naming its keys, since only the project's
    /// rules hold a lasting approval. Never cached.
    pub fn asks_for_approved_reveals(&self, project: &str, env: &str) -> Result<bool> {
        Ok(self.db.read(|c| c.query_row(GATED_ENV, [project, env], |x| x.get::<_, String>(0)).optional())?.is_some())
    }

    /// Why each of `reads` (a project's trusted previews' rules as saved) may not read its
    /// environment now, if it may not: the environment asks for approved reveals and nothing
    /// saved exactly that rule here since (rules from before it was asked, or dropped), or whoever
    /// saved it may no longer reveal there. Its trusted previews then resolve as untrusted. Asked
    /// by previews at every start and converge, never cached (and by roll secrets at every read of
    /// a preview's environment, [`Secrets::ephemeral_unheld`]). Names only.
    pub fn preview_reads_unheld(&self, project: &str, reads: &[PreviewRead]) -> Result<Vec<String>> {
        Ok(self.unheld(project, reads)?.into_iter().flatten().collect())
    }

    fn unheld(&self, project: &str, reads: &[PreviewRead]) -> Result<Vec<Option<String>>> {
        let mut out = Vec::new();
        for r in reads {
            let digest = r.lasting().digest(project);
            let kept: Option<Option<String>> = self.db.read(|c| {
                let env: Option<String> = c.query_row(GATED_ENV, [project, r.environment.as_str()], |x| x.get(0)).optional()?;
                let Some(env) = env else { return Ok(None) };
                let by: Option<String> =
                    c.query_row("SELECT made_by FROM preview_reads WHERE project_id = ? AND rule = ? AND env_id = ? AND digest = ?", params![project, r.rule, env, digest], |x| x.get(0)).optional()?;
                Ok::<_, Error>(Some(by))
            })?;
            out.push(match kept {
                None => None,
                Some(None) => Some(format!("{}: {} asks for approved reveals, and no lasting approval for this rule is kept", r.rule, r.environment)),
                Some(Some(by)) if !self.registration_reaches(&by, &[(Action::Reveal, r.scope(project))])? => {
                    Some(format!("{}: {by}, who saved it, may no longer reveal {}:{}", r.rule, r.environment, r.path))
                }
                Some(Some(_)) => None,
            });
        }
        Ok(out)
    }
}

impl Secrets {
    /// Why `env`, a trusted ephemeral environment, reads an environment that asks for approved
    /// reveals by something nothing holds now, if it does (names only). Its base is held by its
    /// `base` record (`crate::gated_links`, made with it under a lasting approval) or, for roll
    /// previews' own (its `preview` label, while it has the slug previews gave it, the label's
    /// value, and an expiry), by a rule's record here ([`PreviewRead`]) whose saver may still reveal
    /// there. A reference in its own values is held by its recorded link, or by a rule's record. In
    /// roll previews' own, a link previews wrote (the rules' `roll://`) counts only through its
    /// rule: turning a rule off drops the preview at once. One that isn't held reads as an untrusted
    /// one ([`Secrets::caller_for`]): a preview roll apps wakes from its kept template is never
    /// ensured again, so this is asked at every read, never cached. `dek` (the project's data key)
    /// is needed only for its own values from before references were kept, which without it hold
    /// nothing. Any other environment: `None`. One read.
    pub(crate) fn ephemeral_unheld(&self, env: &envs::EnvRow, dek: Option<&crate::crypto::Dek>) -> Result<Option<String>> {
        if env.kind != envs::Kind::Ephemeral || !env.trusted {
            return Ok(None);
        }
        let previews = env.labels.get(envs::PREVIEW_LABEL) == Some(&env.slug) && env.expires_at.is_some();
        let project = env.project_id.as_str();
        let untrusted = |why: String| format!("{why}; until then {} reads as an untrusted ephemeral environment", env.slug);
        // What only a rule can hold (slug, id, folder, key), and the rules kept; or why nothing
        // holds something.
        type Read = (String, String, String, Option<String>);
        type Kept = Vec<(String, String, String)>;
        let reads: std::result::Result<(Vec<Read>, Kept), String> = self.db.read(|c| {
            let gated: Vec<(String, String)> = c.query(
                "SELECT slug, id FROM environments WHERE project_id = ? AND forgotten_at IS NULL AND protected = 1 AND COALESCE(reveal_approval, 0) = 1",
                [project],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if gated.is_empty() {
                return Ok::<_, Error>(Ok((Vec::new(), Vec::new())));
            }
            let mut reads: Vec<Read> = Vec::new();
            let base = gated.iter().find(|(_, id)| env.base_id.as_ref() == Some(id));
            if let Some((slug, id)) = base {
                let record = crate::gated_links::Link { from_env: env.id.clone(), from_path: String::new(), from_key: String::new(), to_env: id.clone(), to_path: "/".into(), to_key: String::new() };
                if !crate::gated_links::recorded(c, &record)? {
                    if !previews {
                        return Ok(Err(record.unrecorded(&env.slug, slug)));
                    }
                    reads.push((slug.clone(), id.clone(), "/".to_string(), None));
                }
            }
            for row in crate::read::own_references(c, &env.id)? {
                let displays = match (&row.refs, dek) {
                    (Some(r), _) => r.clone(),
                    (None, Some(dek)) => row.references(dek, project),
                    (None, None) => return Ok(Err(untrusted(format!("{} in {} is from before references were kept, and the project's data key isn't open to read what it references", row.key, env.slug)))),
                };
                for display in displays {
                    let Some(r) = crate::refs::refs(&format!("${{{display}}}")).into_iter().next() else { continue };
                    let Some(target) = r.env.as_deref() else { continue };
                    // Its base, held, covers every key of it.
                    if base.is_some_and(|(slug, _)| slug == target) {
                        continue;
                    }
                    let Some((slug, id)) = gated.iter().find(|(slug, _)| slug == target) else { continue };
                    let link = crate::gated_links::Link { from_env: env.id.clone(), from_path: row.path.clone(), from_key: row.key.clone(), to_env: id.clone(), to_path: r.path.clone(), to_key: r.key.clone() };
                    match crate::gated_links::made_by(c, &link)? {
                        Some(by) if !(previews && crate::envs::by_roll_previews(&by)) => {}
                        _ if previews => reads.push((slug.clone(), id.clone(), r.path.clone(), Some(r.key.clone()))),
                        _ => return Ok(Err(untrusted(link.unrecorded(&env.slug, slug)))),
                    }
                }
            }
            let kept: Kept = if reads.is_empty() { Vec::new() } else { c.query("SELECT env_id, lasting, made_by FROM preview_reads WHERE project_id = ?", [project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))? };
            Ok(Ok((reads, kept)))
        })?;
        let (reads, kept) = match reads {
            Ok(r) => r,
            Err(why) => return Ok(Some(why)),
        };
        for (slug, id, path, key) in &reads {
            let keys = key.clone().map(|k| vec![k]);
            let held = kept.iter().filter(|(env, ..)| env == id).find_map(|(_, lasting, by)| {
                serde_json::from_str::<Lasting>(lasting).ok().filter(|l| l.paths.len() == 1 && l.paths[0] == *path && l.keys == keys).map(|_| by)
            });
            let what = format!("{slug}:{path}{}", key.as_deref().map(|k| format!(" {k}")).unwrap_or_default());
            match held {
                Some(by) if self.registration_reaches(by, &[(Action::Reveal, Scope::at(project, slug, path))])? => {}
                Some(by) => return Ok(Some(untrusted(format!("{by}, who saved roll previews' rule that reads {what}, may no longer reveal there")))),
                None => return Ok(Some(untrusted(format!("{} is roll previews' own, and no rule of previews' kept here reads {what} ({slug} asks for approved reveals)", env.slug)))),
            }
        }
        Ok(None)
    }
}

/// An environment of a project (`?`, its slug `?`) that asks for approved reveals: its id.
const GATED_ENV: &str = "SELECT id FROM environments WHERE project_id = ? AND slug = ? AND forgotten_at IS NULL AND protected = 1 AND COALESCE(reveal_approval, 0) = 1";

/// A share's id here: the project it's shared with and the folder.
pub(crate) fn export_id(to: &str, path: &str) -> String {
    format!("{to}:{path}")
}
