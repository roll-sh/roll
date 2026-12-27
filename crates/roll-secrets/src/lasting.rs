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
//!
//! Ends (docs/secrets.md, "Lasting access that ends"). Where the environment sets `lasting_days`,
//! every lasting approval recorded there carries an end (`ends_at`), and rows made before get one
//! when it's set ([`give_ends`]). Past it the registration reads that environment no more: each
//! kind's own check that it's held asks [`lapsed`] (a link's `gated_links::recorded` and
//! `made_by`, previews' [`Secrets::preview_reads_unheld`] and [`Secrets::ephemeral_unheld`], a
//! share's `Secrets::dead_exports`, a sync's push, an identity's login, a key's hosts, a gateway's
//! link and a backup's run), failing closed as an unrecorded one does. Its maker asks for a new
//! lasting approval for the same registration and renews it ([`Secrets::renew_lasting`]). The
//! sweep ([`Secrets::sweep_lasting`]) mails the approvers and the maker a week before an end,
//! once per end, and audits `lasting.expired` once when it passes, each claimed in its own write.
//!
//! Last use. A row shows when it last read the environment (`last_used_at`): a sync's last push,
//! an identity's last login, a gateway's link's last report and a backup's last run from their own
//! rows; the rest (hosts, shares, previews' rules, links) from `lasting_uses`, which [`Uses`] writes
//! at most once an hour per row. Never a value.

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
CREATE TABLE IF NOT EXISTS lasting_uses (
    registration TEXT NOT NULL,
    registration_id TEXT NOT NULL,
    env_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (registration, registration_id, env_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS lasting_uses_env ON lasting_uses (env_id);
";

pub(crate) const DAY_MS: i64 = 86_400_000;
/// The longest `lasting_days` and `unused_after_days`.
pub(crate) const DAYS_MAX: i64 = 365;
/// A row with no recorded use for this many days is flagged unused, unless its environment says.
pub(crate) const UNUSED_AFTER_DAYS: i64 = 30;
/// How long before its end a row's maker and approvers are mailed.
const WARN_MS: i64 = 7 * DAY_MS;
/// A row's use reaches the database at most this often ([`Uses`]).
const USE_EVERY_MS: i64 = 3_600_000;
/// The most uses [`Uses`] holds between writes: past it, new rows wait for the next.
const USES_MAX: usize = 100_000;
/// The migration that marks when roll began keeping last use: before `unused_after_days` have
/// passed since, nothing reads as unused for want of a record.
pub(crate) const USES_SINCE: &str = "secrets-lasting-uses-1";
/// Rows the sweep claims a pass.
const SWEEP_TAKE: i64 = 100;
/// The most uses one write of [`Secrets::flush_lasting_uses`] holds.
const FLUSH_ROWS: usize = 1_000;


/// The most rows of each kind listed.
const LIST_MAX: i64 = 500;

/// The lasting approvals one registration used, per environment (`env_id`, the reveal request's
/// id): none where no environment asks, or for a caller who waits on no one. Every registration
/// that asks for lasting access records it in its own write, and with it an end in each
/// environment it reads that sets `lasting_days` ([`Lasted::record`]), approved or not.
#[must_use = "record it in the registration's own write (Lasted::record)"]
#[derive(Debug, Default)]
pub(crate) struct Lasted {
    used: Vec<(String, String)>,
    reads: Reads,
}

/// The environments a registration recorded with no environment of its own (an identity, a
/// gateway, a backup) reads, for its ends where no approval was asked.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) enum Reads {
    /// Every environment of its project (a gateway's, a backup's, an identity's rule over all).
    #[default]
    Every,
    /// These (an identity's rule's environments, by slug).
    Slugs(std::collections::BTreeSet<String>),
    /// None as people (an identity's rule that doesn't reveal).
    Nothing,
}

impl Lasted {
    pub(crate) fn one(env_id: String, request: String) -> Lasted {
        Lasted { used: vec![(env_id, request)], reads: Reads::Every }
    }

    /// Asked of nothing: what it records ends nowhere.
    pub(crate) fn nothing() -> Lasted {
        Lasted { used: vec![], reads: Reads::Nothing }
    }

    /// It reads these environments (slugs; `None`: every one), where no environment of its own is
    /// named when it's recorded.
    pub(crate) fn reading(mut self, envs: &Option<Vec<String>>) -> Lasted {
        self.reads = match envs {
            None => Reads::Every,
            Some(e) => Reads::Slugs(e.iter().cloned().collect()),
        };
        self
    }

    pub(crate) fn extend(&mut self, other: Lasted) {
        self.used.extend(other.used);
        self.reads = match (std::mem::take(&mut self.reads), other.reads) {
            (Reads::Every, _) | (_, Reads::Every) => Reads::Every,
            (Reads::Nothing, r) | (r, Reads::Nothing) => r,
            (Reads::Slugs(mut a), Reads::Slugs(b)) => {
                a.extend(b);
                Reads::Slugs(a)
            }
        };
    }

    /// The approval used in `env_id`, if one was.
    pub(crate) fn approval(&self) -> Option<&str> {
        self.used.first().map(|(_, r)| r.as_str())
    }

    /// The approvals this definition of registration `id` (of kind `registration`, one of
    /// [`crate::reveal_requests::REGISTRATIONS`]) was made under, in place of what an earlier one
    /// recorded: in the write that makes or changes it. `env_id`: the one environment it reads (a
    /// sync, hosts, a share, a link, a preview's rule), else the environments it [`Reads`] (an
    /// identity, a gateway, a backup). Only the database. Each carries its environment's end where
    /// it sets `lasting_days`, and an environment it reads there that no approval was asked in (a
    /// caller who waits on no one: an admin's session, a person's write before the environment
    /// asked) gets a row with no approval (`request_id` `''`) that carries the end: what reads as
    /// a person ends whoever made it. Not a bootstrap token's (it's not listed: its identity's own
    /// rows end it), nor what the operator or a token with no person made (it doesn't read as a
    /// person; a link does whoever made it), unless it was recorded before (a person's sync the
    /// operator resumes). A row past its end that this gives a new one is
    /// renewed, audited `lasting.renew`.
    pub(crate) fn record(&self, c: &Conn<'_>, w: &Recording<'_>, registration: &str, id: &str, env_id: Option<&str>) -> Result<()> {
        let (project, now) = (w.project, w.now);
        let only = |sql: &str| match env_id {
            Some(_) => format!("{sql} AND a.env_id = ?"),
            None => format!("{sql} AND a.project_id = ?"),
        };
        let place = env_id.unwrap_or(project);
        let ended: Vec<(String, String, i64)> = c.query(
            &only("SELECT a.env_id, e.slug, a.ends_at FROM lasting_approvals a JOIN environments e ON e.id = a.env_id WHERE a.registration = ? AND a.registration_id = ? AND a.ends_at <= ?"),
            params![registration, id, now, place],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let had = match env_id {
            Some(env) => c.execute("DELETE FROM lasting_approvals WHERE registration = ? AND registration_id = ? AND env_id = ?", [registration, id, env])?,
            None => c.execute("DELETE FROM lasting_approvals WHERE registration = ? AND registration_id = ? AND project_id = ?", [registration, id, project])?,
        };
        let ends = registration != "bootstrap";
        for (env_id, request) in &self.used {
            c.execute(
                "INSERT INTO lasting_approvals (registration, registration_id, env_id, project_id, request_id, at, ends_at)
                 VALUES (?, ?, ?, ?, ?, ?, (SELECT ? + lasting_days * ? FROM environments WHERE id = ? AND protected = 1 AND COALESCE(reveal_approval, 0) = 1 AND ? = 1))",
                params![registration, id, env_id, project, request, now, now, DAY_MS, env_id, i64::from(ends)],
            )?;
        }
        // Read as a person: a link (whoever made it), one a person makes or changes, or one that
        // was recorded here before (a person's sync the operator resumes keeps ending).
        let as_person = had > 0 || crate::gated_links::LINKS.contains(&registration) || crate::access::is_person(w.caller.made_by());
        if ends && as_person && self.reads != Reads::Nothing {
            const ENDING: &str = "INSERT INTO lasting_approvals (registration, registration_id, env_id, project_id, request_id, at, ends_at)
                SELECT ?, ?, id, project_id, '', ?, ? + lasting_days * ? FROM environments
                WHERE project_id = ? AND forgotten_at IS NULL AND protected = 1 AND COALESCE(reveal_approval, 0) = 1 AND lasting_days IS NOT NULL";
            const KEEP: &str = "ON CONFLICT (registration, registration_id, env_id) DO NOTHING";
            match (env_id, &self.reads) {
                (Some(env), _) => c.execute(&format!("{ENDING} AND id = ? {KEEP}"), params![registration, id, now, now, DAY_MS, project, env])?,
                (None, Reads::Every) => c.execute(&format!("{ENDING} {KEEP}"), params![registration, id, now, now, DAY_MS, project])?,
                (None, Reads::Slugs(slugs)) => {
                    let mut n = 0;
                    for slug in slugs {
                        n += c.execute(&format!("{ENDING} AND slug = ? {KEEP}"), params![registration, id, now, now, DAY_MS, project, slug])?;
                    }
                    n
                }
                (None, Reads::Nothing) => 0,
            };
        }
        for (env, slug, end) in ended {
            let new: Option<(i64, String)> = c
                .query_row("SELECT ends_at, request_id FROM lasting_approvals WHERE registration = ? AND registration_id = ? AND env_id = ? AND ends_at > ?", params![registration, id, env, now], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            if let Some((until, request)) = new {
                let under = if request.is_empty() { "no approval: its maker waits on no one there".to_string() } else { format!("under {request}") };
                let summary = format!("{registration} {id}, made again, reads {slug} again: its lasting approval there ended {} and now ends {} ({under})", crate::deleted::utc(end), crate::deleted::utc(until));
                crate::audit::record(c, w.mac, project, w.caller, "lasting.renew", Some(&slug), None, &[], &summary, now)?;
            }
        }
        Ok(())
    }

    /// Dropped: what it was used for isn't kept here (a reference a product binds, an identity a
    /// restore brings back disabled and with no maker, which enabling asks for again).
    pub(crate) fn not_kept(self) {}
}

/// Who records a registration's lasting approvals, and when ([`Lasted::record`]).
pub(crate) struct Recording<'a> {
    pub project: &'a str,
    /// Who makes or changes it: what it made reads as a person when [`Caller::made_by`] is one.
    pub caller: &'a Caller,
    pub mac: &'a crate::Keyring,
    pub now: i64,
}

/// Registration `id` of kind `registration` is deleted (`env_id`: from that environment only, a
/// share's id naming only the project and folder): its lasting approvals and uses go, in the
/// delete's own write, so nothing is mailed or listed for it after.
pub(crate) fn forget(c: &Conn<'_>, registration: &str, id: &str, env_id: Option<&str>) -> Result<()> {
    for t in ["lasting_approvals", "lasting_uses"] {
        match env_id {
            Some(env) => c.execute(&format!("DELETE FROM {t} WHERE registration = ? AND registration_id = ? AND env_id = ?"), [registration, id, env])?,
            None => c.execute(&format!("DELETE FROM {t} WHERE registration = ? AND registration_id = ?"), [registration, id])?,
        };
    }
    Ok(())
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
    /// When it last read here, as far as roll keeps it (a sync's last push, an identity's last
    /// login, a gateway's link's last report, a backup's last run; the rest within the hour).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<i64>,
    /// No use recorded for the environment's `unused_after_days` (30 by default), counted from
    /// when it was made, renewed, or roll began keeping uses, whichever is last.
    pub unused: bool,
    /// When its lasting approval here ends (the environment sets `lasting_days`); past it, it
    /// reads here no more until its maker renews it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    /// Its end has passed: it reads here no more.
    pub expired: bool,
}

/// A lasting approval renewed (`POST …/lasting-access/{registration}/{id}/renew`).
#[derive(Debug, Serialize)]
pub struct Renewed {
    pub registration: String,
    pub id: String,
    /// The lasting approval it's renewed under; absent: renewed by someone who waits on no one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval: Option<String>,
    pub expires_at: i64,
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
/// when it was paused, and when it last pushed.
type SyncRow = (String, String, String, Option<String>, String, Option<Vec<u8>>, i64, String, Option<i64>, Option<i64>);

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
    /// When it last read, from its own row (a sync's, an identity's, a gateway's, a backup's);
    /// `None`: from `lasting_uses`.
    used_at: Option<i64>,
}

impl Secrets {
    /// What reads `slug` as people, made-before-the-protection first, then newest first: for its
    /// standing admins (those who decide its reveal requests; an elevation doesn't show it) and the
    /// operator. Anyone else who may read the environment gets their own rows, the ones that read as
    /// them (the "mine" view, `?mine=true`, which an admin may ask for too), so they see what they
    /// must renew; 404 to anyone else.
    pub fn lasting_access(&self, project: &str, slug: &str, mine: bool, caller: &Caller) -> Result<Vec<LastingAccess>> {
        if !caller.grants.sees(project) {
            return Err(Error::NotFound(format!("no project {project}")));
        }
        let dek = self.project(project)?;
        let admin = self.standing_allows(caller, Action::Admin, &Scope::env(project, slug))?;
        let me = caller.person_behind().or_else(|| Some(caller.did()).filter(|d| crate::access::is_person(d))).map(str::to_string);
        let me = match (admin && !mine, me) {
            (true, _) => None,
            (false, Some(me)) if caller.allows(Action::Read, &Scope::env(project, slug)) => Some(me),
            _ => return Err(Error::NotFound(format!("no environment {slug}"))),
        };
        let env = self.db.read(|c| envs::by_slug(c, project, slug))?;
        let rows = self.lasting_rows(&env, &dek)?;
        Ok(match me {
            None => rows,
            Some(me) => rows.into_iter().filter(|r| r.person == me).collect(),
        })
    }

    /// [`Secrets::lasting_access`]'s rows, asked of nobody.
    fn lasting_rows(&self, env: &envs::EnvRow, dek: &crate::crypto::Dek) -> Result<Vec<LastingAccess>> {
        // Each row's recorded approval (`''`: made before, given an end), its end, when it was
        // recorded, and its last use from `lasting_uses`; and when roll began keeping uses.
        type Recorded = HashMap<(String, String), (String, Option<i64>, i64)>;
        let now = self.db.now_ms()?;
        let (found, approvals, uses, since) = self.db.read(|c| {
            let approvals: Recorded = c
                .query("SELECT registration, registration_id, request_id, ends_at, at FROM lasting_approvals WHERE env_id = ?", [&env.id], |r| Ok(((r.get(0)?, r.get(1)?), (r.get(2)?, r.get(3)?, r.get(4)?))))?
                .into_iter()
                .collect();
            let uses: HashMap<(String, String), i64> =
                c.query("SELECT registration, registration_id, at FROM lasting_uses WHERE env_id = ?", [&env.id], |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?)))?.into_iter().collect();
            let since: Option<i64> = c.query_row("SELECT at FROM code_migrations WHERE name = ?", [USES_SINCE], |r| r.get(0)).optional()?;
            Ok::<_, Error>((self.found(c, env, dek, LIST_MAX)?, approvals, uses, since.unwrap_or(0)))
        })?;
        let gated = crate::gated_links::gated(env);
        let unused_ms = env.unused_after_days.unwrap_or(UNUSED_AFTER_DAYS) * DAY_MS;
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
            let key = (f.lasting.registration.clone(), f.id.clone());
            let recorded = approvals.get(&key);
            let approval = f.approval.clone().or_else(|| recorded.map(|(r, ..)| r.clone()).filter(|r| !r.is_empty()));
            let expires_at = recorded.and_then(|(_, end, _)| *end).filter(|_| gated && f.active);
            let promote = f.lasting.registration == "promote";
            let last_used_at = if promote { None } else { f.used_at.or_else(|| uses.get(&key).copied()) };
            // Counted from the last of: its last use, when it was made or renewed, when uses began.
            let from = [last_used_at.unwrap_or(0), f.made_at, recorded.map_or(0, |(.., at)| *at), since].into_iter().max().unwrap_or(0);
            let unused = !promote && f.active && now - from >= unused_ms;
            out.push(LastingAccess {
                what: f.lasting.what(),
                id: f.id,
                lasting: f.lasting,
                maker: f.by,
                person,
                made_at: f.made_at,
                approval,
                active: f.active,
                problem: f.problem,
                last_used_at,
                unused,
                expired: expires_at.is_some_and(|e| e <= now),
                expires_at,
            });
        }
        out.sort_by(|a, b| (a.approval.is_some(), std::cmp::Reverse(a.made_at), &a.id).cmp(&(b.approval.is_some(), std::cmp::Reverse(b.made_at), &b.id)));
        Ok(out)
    }

    /// Whether each maker of what reads `env` (every row of every kind) reads as a person: what
    /// [`Secrets::give_ends`] gives an end to, besides links (anyone's). Looked up before the
    /// policy's write, which asks again for a maker it doesn't find here.
    pub(crate) fn lasting_makers(&self, env: &envs::EnvRow, dek: &crate::crypto::Dek) -> Result<HashMap<String, bool>> {
        let found = self.db.read(|c| self.found(c, env, dek, i64::MAX))?;
        let mut out = HashMap::new();
        for f in found {
            if let std::collections::hash_map::Entry::Vacant(e) = out.entry(f.by) {
                let person = self.reads_as_person(e.key())?;
                e.insert(person);
            }
        }
        Ok(out)
    }

    /// Whether what `by` made reads as a person: its maker is one, or a token of theirs.
    pub(crate) fn reads_as_person(&self, by: &str) -> Result<bool> {
        Ok(!by.is_empty() && matches!(self.maker(by)?, Origin::Person(_)))
    }

    /// `env` starts ending its lasting approvals (in the write that sets `lasting_days`): every
    /// row of its list (every one of every kind, read in this write, so nothing made meanwhile is
    /// missed) and every lasting approval recorded there without an end gets one, within the last
    /// fifth of the term from `now` ([`spread_end`], by the row: they don't all end on one day).
    /// Rows it records carry no approval, and no time they were made or renewed (`at` 0), so
    /// whether they're `unused` still counts from when they were made. Nothing is cut off at once.
    /// What reads as a person is asked of `makers` ([`Secrets::lasting_makers`], read before the
    /// write): a maker it doesn't have is answered as `Err` (look it up, then write again). How
    /// many got an end.
    pub(crate) fn give_ends(&self, c: &Conn<'_>, env: &envs::EnvRow, dek: &crate::crypto::Dek, makers: &HashMap<String, bool>, now: i64, days: i64) -> Result<std::result::Result<i64, Vec<String>>> {
        let term = days * DAY_MS;
        let mut listed = Vec::new();
        let mut unknown = Vec::new();
        for f in self.found(c, env, dek, i64::MAX)? {
            let registration = f.lasting.registration.as_str();
            if registration == "promote" {
                continue;
            }
            if !crate::gated_links::LINKS.contains(&registration) {
                match makers.get(&f.by) {
                    Some(true) => {}
                    Some(false) => continue,
                    None => {
                        unknown.push(f.by);
                        continue;
                    }
                }
            }
            listed.push((f.lasting.registration, f.id));
        }
        if !unknown.is_empty() {
            unknown.sort();
            unknown.dedup();
            return Ok(Err(unknown));
        }
        let mut n = 0;
        for (registration, id) in &listed {
            n += c.execute(
                "INSERT INTO lasting_approvals (registration, registration_id, env_id, project_id, request_id, at, ends_at) VALUES (?, ?, ?, ?, '', 0, ?)
                 ON CONFLICT (registration, registration_id, env_id) DO NOTHING",
                params![registration, id, env.id, env.project_id, spread_end(registration, id, now, term)],
            )? as i64;
        }
        // Recorded before without an end (made under an approval): each its own, likewise.
        let open: Vec<(String, String)> =
            c.query("SELECT registration, registration_id FROM lasting_approvals WHERE env_id = ? AND ends_at IS NULL AND registration <> 'bootstrap'", [&env.id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        for (registration, id) in open {
            n += c.execute(
                "UPDATE lasting_approvals SET ends_at = ?, warned_end = NULL, lapsed_end = NULL WHERE registration = ? AND registration_id = ? AND env_id = ? AND ends_at IS NULL",
                params![spread_end(&registration, &id, now, term), registration, id, env.id],
            )? as i64;
        }
        Ok(Ok(n))
    }

    /// Every registration that reads `env` as its maker, whoever that is: at most `limit` of each
    /// kind, newest first.
    fn found(&self, c: &Conn<'_>, env: &envs::EnvRow, dek: &crate::crypto::Dek, limit: i64) -> Result<Vec<Found>> {
        let slug = env.slug.as_str();
        let mut out = vec![];
        let syncs: Vec<SyncRow> = c.query(
            "SELECT id, kind, path, keys, target, urls, created_at, created_by, paused_at, last_synced_at FROM syncs WHERE env_id = ? ORDER BY created_at DESC LIMIT ?",
            params![env.id, limit],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?)),
        )?;
        for (id, kind, path, keys, target, urls, made_at, by, paused_at, pushed_at) in syncs {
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
            out.push(Found { lasting, id, by, made_at, active: paused_at.is_none(), approval: None, problem, used_at: pushed_at });
        }
        for (i, jwks) in crate::identities::of_project(c, &env.project_id, limit)? {
            let here = i.environments.as_ref().is_none_or(|e| e.iter().any(|e| e == slug));
            let lasting = match &i.gateway {
                // It logs its gateway in, which relays every environment.
                Some(g) => crate::caller::gateway_identity_definition(&i.name, slug, g, i.trust(jwks.as_deref())),
                None if here && i.actions.contains(&Action::Reveal) => crate::caller::identity_definition(&i.name, slug, &i.paths, &i.actions, i.trust(jwks.as_deref())),
                None => continue,
            };
            out.push(Found { lasting, id: i.id, by: i.created_by, made_at: i.created_at, active: i.disabled_at.is_none(), approval: None, problem: None, used_at: i.last_used_at });
        }
        let hosts: Vec<(String, String, String, String, String, i64)> = c.query(
            "SELECT h.secret_id, s.key, s.path, h.binding, h.set_by, h.set_at FROM key_hosts h JOIN secrets s ON s.id = h.secret_id WHERE s.env_id = ? ORDER BY h.set_at DESC LIMIT ?",
            params![env.id, limit],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )?;
        for (id, key, path, binding, by, made_at) in hosts {
            let to = serde_json::from_str::<crate::placeholders::Hosts>(&binding).map(|h| h.hosts.join(", ")).unwrap_or_default();
            out.push(Found { lasting: Lasting::new("hosts", key.clone(), slug, [path], Some(vec![key]), to), id, by, made_at, active: true, approval: None, problem: None, used_at: None });
        }
        let exports: Vec<(String, String, i64, String)> =
            c.query("SELECT path, to_project, created_at, created_by FROM exports WHERE env_id = ? ORDER BY created_at DESC LIMIT ?", params![env.id, limit], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        for (path, to, made_at, by) in exports {
            out.push(Found { id: export_id(&to, &path), lasting: Lasting::new("export", path.clone(), slug, [path], None, to), by, made_at, active: true, approval: None, problem: None, used_at: None });
        }
        // A gateway reads while its link is up: its last report.
        let gateways: Vec<(String, String, i64, String, Option<i64>)> = c.query(
            "SELECT id, name, created_at, created_by, last_seen_at FROM gateways WHERE project_id = ? ORDER BY created_at DESC LIMIT ?",
            params![env.project_id, limit],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
        for (id, name, made_at, by, seen) in gateways {
            out.push(Found { lasting: Lasting::new("gateway", name.clone(), slug, ["/".to_string()], None, name), id, by, made_at, active: true, approval: None, problem: None, used_at: seen });
        }
        type Schedule = (String, String, i64, String, Option<i64>, Option<i64>);
        let schedule: Option<Schedule> = c
            .query_row("SELECT bucket, recipient, created_at, created_by, paused_at, last_at FROM backup_schedules WHERE project_id = ?", [&env.project_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
            })
            .optional()?;
        if let Some((bucket, recipient, made_at, by, paused_at, ran)) = schedule {
            out.push(Found { id: env.project_id.clone(), lasting: crate::backup_schedule::lasting(self.keys()?, slug, &bucket, &recipient), by, made_at, active: paused_at.is_none(), approval: None, problem: None, used_at: ran });
        }
        // roll previews' rules its trusted previews read it by, as saved (`PreviewRead`).
        let previews: Vec<(String, String, String, i64)> =
            c.query("SELECT rule, lasting, made_by, made_at FROM preview_reads WHERE env_id = ? ORDER BY made_at DESC LIMIT ?", params![env.id, limit], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        for (id, lasting, by, made_at) in previews {
            let Ok(lasting) = serde_json::from_str::<Lasting>(&lasting) else { continue };
            out.push(Found { id, lasting, by, made_at, active: true, approval: None, problem: None, used_at: None });
        }
        // Values and folders of the project's other environments that reference or import it
        // (gated_links.rs): stopped by changing the value (`lasting.name` its key, in
        // `lasting.to`'s folder) or removing the import.
        for (id, lasting, by, made_at) in crate::gated_links::into(c, env, limit)? {
            out.push(Found { id, lasting, by, made_at, active: true, approval: None, problem: None, used_at: None });
        }
        // Promotes out of it, each under its own approval, used once: what happened, not what reads.
        let promotes: Vec<(String, String, String, i64)> = c.query(
            "SELECT id, lasting, requested_by, used_at FROM reveal_requests WHERE env_id = ? AND kind = 'lasting' AND state = 'used' AND used_at IS NOT NULL AND lasting LIKE '%\"registration\":\"promote\"%' ORDER BY used_at DESC LIMIT ?",
            params![env.id, limit],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        for (id, lasting, by, used_at) in promotes {
            let Ok(lasting) = serde_json::from_str::<Lasting>(&lasting) else { continue };
            if lasting.registration == "promote" {
                out.push(Found { approval: Some(id.clone()), id, lasting, by, made_at: used_at, active: false, problem: None, used_at: None });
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
                // Only where the environment asks: nowhere else is it waited on.
                let env: Option<String> = c.query_row(GATED_ENV, [project, r.environment.as_str()], |x| x.get(0)).optional()?;
                if let Some(env) = env {
                    lasted.record(c, &Recording { project, caller, mac, now }, "preview", &r.rule, Some(&env))?;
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
        // Who saved the rule, if it's kept, and its environment's slug and end if its approval ended.
        type KeptRule = (Option<String>, Option<(String, i64)>);
        let mut out = Vec::new();
        let now = self.db.now_ms()?;
        for r in reads {
            let digest = r.lasting().digest(project);
            // Its environment if it asks; who saved the rule, if kept; and when its approval ended.
            let kept: Option<KeptRule> = self.db.read(|c| {
                let env: Option<String> = c.query_row(GATED_ENV, [project, r.environment.as_str()], |x| x.get(0)).optional()?;
                let Some(env) = env else { return Ok(None) };
                let by: Option<String> =
                    c.query_row("SELECT made_by FROM preview_reads WHERE project_id = ? AND rule = ? AND env_id = ? AND digest = ?", params![project, r.rule, env, digest], |x| x.get(0)).optional()?;
                Ok::<_, Error>(Some((by, lapsed(c, "preview", &r.rule, Some(&env), now)?)))
            })?;
            out.push(match kept {
                None => None,
                Some((None, _)) => Some(format!("{}: {} asks for approved reveals, and no lasting approval for this rule is kept", r.rule, r.environment)),
                Some((Some(_), Some((slug, end)))) => Some(lapsed_why("preview", &r.rule, &slug, end)),
                Some((Some(by), None)) if !self.registration_reaches(&by, &[(Action::Reveal, r.scope(project))])? => {
                    Some(format!("{}: {by}, who saved it, may no longer reveal {}:{}", r.rule, r.environment, r.path))
                }
                Some((Some(_), None)) => None,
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
        // A rule's (its name, environment, definition, saver), held: its approval hasn't ended.
        type Kept = Vec<(String, String, String, String)>;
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
                } else {
                    self.note_lasting_use(crate::gated_links::BASE, &record.id(), id, project);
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
            let kept: Kept = match reads.is_empty() {
                true => Vec::new(),
                false => {
                    let now = clock(c)?;
                    let all: Kept = c.query("SELECT rule, env_id, lasting, made_by FROM preview_reads WHERE project_id = ?", [project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
                    let mut held = Vec::new();
                    for k in all {
                        if lapsed(c, "preview", &k.0, Some(&k.1), now)?.is_none() {
                            held.push(k);
                        }
                    }
                    held
                }
            };
            Ok(Ok((reads, kept)))
        })?;
        let (reads, kept) = match reads {
            Ok(r) => r,
            Err(why) => return Ok(Some(why)),
        };
        for (slug, id, path, key) in &reads {
            let keys = key.clone().map(|k| vec![k]);
            let held = kept.iter().filter(|(_, env, ..)| env == id).find_map(|(rule, _, lasting, by)| {
                serde_json::from_str::<Lasting>(lasting).ok().filter(|l| l.paths.len() == 1 && l.paths[0] == *path && l.keys == keys).map(|_| (rule, by))
            });
            let what = format!("{slug}:{path}{}", key.as_deref().map(|k| format!(" {k}")).unwrap_or_default());
            match held {
                Some((rule, by)) if self.registration_reaches(by, &[(Action::Reveal, Scope::at(project, slug, path))])? => self.note_lasting_use("preview", rule, id, project),
                Some((_, by)) => return Ok(Some(untrusted(format!("{by}, who saved roll previews' rule that reads {what}, may no longer reveal there")))),
                None => return Ok(Some(untrusted(format!("{} is roll previews' own, and no rule of previews' kept here reads {what} ({slug} asks for approved reveals, or the rule's lasting approval there ended)", env.slug)))),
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

/// Registration `id` of kind `registration` holds a lasting approval past its end in an
/// environment that still asks for approved reveals (`env_id`: that one; `None`: any of them, for
/// what reads every environment of its project: an identity, a gateway, a backup): that
/// environment's slug and the end. Asked by each kind's check that it's held, at every use: one
/// indexed read.
pub(crate) fn lapsed(c: &Conn<'_>, registration: &str, id: &str, env_id: Option<&str>, now: i64) -> Result<Option<(String, i64)>> {
    const SQL: &str = "SELECT e.slug, a.ends_at FROM lasting_approvals a JOIN environments e ON e.id = a.env_id
        WHERE a.registration = ? AND a.registration_id = ? AND a.ends_at IS NOT NULL AND a.ends_at <= ?
        AND e.forgotten_at IS NULL AND e.protected = 1 AND COALESCE(e.reveal_approval, 0) = 1";
    Ok(match env_id {
        Some(env) => c.query_row(&format!("{SQL} AND a.env_id = ?"), params![registration, id, now, env], |r| Ok((r.get(0)?, r.get(1)?))).optional()?,
        None => c.query_row(&format!("{SQL} ORDER BY a.ends_at LIMIT 1"), params![registration, id, now], |r| Ok((r.get(0)?, r.get(1)?))).optional()?,
    })
}

/// The database's clock, inside a read or a write (`Db::now_ms`, from the transaction's own
/// connection): one clock for every node, as ends are written by it.
pub(crate) fn clock(c: &Conn<'_>) -> Result<i64> {
    Ok(match c.backend() {
        code_sql::Backend::Postgres => c.query_row("SELECT CAST(EXTRACT(EPOCH FROM clock_timestamp()) * 1000 AS BIGINT)", (), |r| r.get(0))?,
        code_sql::Backend::Sqlite => code_sql::now_ms(),
    })
}

/// Why something past its end reads `slug` no more. Names only.
pub(crate) fn lapsed_why(registration: &str, id: &str, slug: &str, end: i64) -> String {
    format!(
        "{registration} {id}'s lasting approval in {slug} ended {}: it reads {slug} no more until its maker asks for a new lasting approval for it and renews it (POST …/environments/{slug}/lasting-access/{registration}/{{id}}/renew)",
        crate::deleted::utc(end)
    )
}

/// Where row `id` (of kind `registration`) given an end at `now` ends, for a term of `term` ms:
/// within its last fifth, by a hash of the row, so turning ends on doesn't end every row on one
/// day (and its reminders don't all come at once). The same row always lands on the same day.
pub(crate) fn spread_end(registration: &str, id: &str, now: i64, term: i64) -> i64 {
    // FNV-1a: stable across builds and nodes; nothing here is a secret.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in registration.bytes().chain([0]).chain(id.bytes()) {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    let window = (term / 5).max(1) as u64;
    now + term - (h % window) as i64
}

/// `env`'s lasting approvals no longer end (`lasting_days` cleared, or approved reveals ended
/// there): what [`give_ends`] recorded only to carry an end goes.
pub(crate) fn clear_ends(c: &Conn<'_>, env_id: &str) -> Result<()> {
    c.execute("DELETE FROM lasting_approvals WHERE env_id = ? AND request_id = ''", [env_id])?;
    c.execute("UPDATE lasting_approvals SET ends_at = NULL, warned_end = NULL, lapsed_end = NULL WHERE env_id = ?", [env_id])?;
    Ok(())
}

/// Uses of lasting access noted where they happen (inside a read, too) and written by
/// [`Secrets::flush_lasting_uses`] from the sweep: a row's at most once an hour from each node, and the database
/// keeps a row's newer use only an hour past the one it has. Names and times only. A read region
/// writes none: its reads don't count.
#[derive(Default)]
pub(crate) struct Uses {
    rows: std::sync::Mutex<HashMap<(String, String, String), Use>>,
    /// A row is due: a flush has something to write (otherwise it returns at once).
    due: std::sync::atomic::AtomicBool,
}

struct Use {
    project: String,
    at: i64,
    /// The use this node last wrote (0: none yet).
    written: i64,
}

impl Uses {
    /// Registration `id` (of kind `registration`) of `project` read environment `env_id` now.
    pub(crate) fn note(&self, registration: &str, id: &str, env_id: &str, project: &str) {
        let now = code_sql::now_ms();
        let mut m = self.rows.lock().unwrap_or_else(|e| e.into_inner());
        let key = (registration.to_string(), id.to_string(), env_id.to_string());
        let full = m.len() >= USES_MAX;
        let due = match m.entry(key) {
            std::collections::hash_map::Entry::Occupied(mut o) => {
                let u = o.get_mut();
                u.at = u.at.max(now);
                u.at >= u.written + USE_EVERY_MS
            }
            std::collections::hash_map::Entry::Vacant(v) if !full => {
                v.insert(Use { project: project.to_string(), at: now, written: 0 });
                true
            }
            std::collections::hash_map::Entry::Vacant(_) => false,
        };
        if due {
            self.due.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

impl Secrets {
    /// Writes the uses [`Uses`] holds that are due (none for an hour since this node last wrote
    /// the row), [`FLUSH_ROWS`] a write; forgets rows with nothing new for an hour. Best effort: a
    /// use that isn't written is written with the next. Only the sweep calls it, never a read.
    pub(crate) fn flush_lasting_uses(&self) {
        if !self.lasting_uses.due.swap(false, std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        if self.db.is_read_only() {
            self.lasting_uses.rows.lock().unwrap_or_else(|e| e.into_inner()).clear();
            return;
        }
        let now = code_sql::now_ms();
        let due: Vec<((String, String, String), String, i64)> = {
            let mut m = self.lasting_uses.rows.lock().unwrap_or_else(|e| e.into_inner());
            m.retain(|_, u| u.at > u.written || u.written > now - USE_EVERY_MS);
            m.iter().filter(|(_, u)| u.at > u.written && (u.written == 0 || u.at >= u.written + USE_EVERY_MS)).map(|(k, u)| (k.clone(), u.project.clone(), u.at)).collect()
        };
        if due.is_empty() {
            return;
        }
        // A bounded write each: a node that noted many rows never holds the writer long.
        for chunk in due.chunks(FLUSH_ROWS) {
            let wrote = self.db.write(|c| {
                for ((registration, id, env), project, at) in chunk {
                    c.execute(
                        "INSERT INTO lasting_uses (registration, registration_id, env_id, project_id, at) VALUES (?, ?, ?, ?, ?)
                         ON CONFLICT (registration, registration_id, env_id) DO UPDATE SET at = excluded.at WHERE lasting_uses.at <= excluded.at - ?",
                        params![registration, id, env, project, at, USE_EVERY_MS],
                    )?;
                }
                Ok::<_, Error>(())
            });
            match wrote {
                Ok(()) => {
                    let mut m = self.lasting_uses.rows.lock().unwrap_or_else(|e| e.into_inner());
                    for (k, _, at) in chunk {
                        if let Some(u) = m.get_mut(k) {
                            u.written = u.written.max(*at);
                        }
                    }
                }
                Err(e) => {
                    self.lasting_uses.due.store(true, std::sync::atomic::Ordering::Relaxed);
                    tracing::warn!("noting when lasting access was last used failed: {e}");
                    return;
                }
            }
        }
    }

    /// Registration `id` of `project` read `env_id` now ([`Uses`]).
    pub(crate) fn note_lasting_use(&self, registration: &str, id: &str, env_id: &str, project: &str) {
        self.lasting_uses.note(registration, id, env_id, project);
    }

    /// The handle a read's [`crate::exports::Dead`] notes uses through.
    pub(crate) fn lasting_uses_handle(&self) -> std::sync::Arc<Uses> {
        self.lasting_uses.clone()
    }

    /// [`lapsed`], as why it reads no more (names only), in a read of its own.
    pub(crate) fn lasting_lapsed(&self, registration: &str, id: &str, env_id: Option<&str>) -> Result<Option<String>> {
        let now = self.db.now_ms()?;
        Ok(self.db.read(|c| lapsed(c, registration, id, env_id, now))?.map(|(slug, end)| lapsed_why(registration, id, &slug, end)))
    }

    /// `POST …/environments/{env}/lasting-access/{registration}/{id}/renew` (docs/secrets.md,
    /// "Lasting access that ends"): the lasting approval of row `id` (of kind `registration`) of
    /// `slug`'s list ends `lasting_days` from now. Its own person renews it under their approved
    /// lasting request for exactly that registration (as the list shows it), which this spends in
    /// the same write (none for a person who waits on no one). Anyone else's row (or one with no
    /// person) is renewed only by the operator or a standing admin of the environment from their
    /// signed-in session (a recent sign-in where it asks), with no approval spent, the row keeping
    /// the approval it was made under: never a token with no person, nor another person's token.
    /// It needs reveal where it reads. A row past its end reads again. Audited `lasting.renew`.
    pub fn renew_lasting(&self, project: &str, slug: &str, registration: &str, id: &str, caller: &Caller) -> Result<Renewed> {
        if !caller.grants.sees(project) {
            return Err(Error::NotFound(format!("no project {project}")));
        }
        let dek = self.project(project)?;
        let env = self.db.read(|c| envs::by_slug(c, project, slug))?;
        let row = self.lasting_rows(&env, &dek)?.into_iter().find(|r| r.lasting.registration == registration && r.id == id && r.lasting.registration != "promote");
        let Some(row) = row else { return Err(Error::NotFound(format!("no {registration} {id} reads {slug} as a person"))) };
        let folder = row.lasting.folder();
        caller.kept(Action::Reveal, &Scope::at(project, slug, &folder))?;
        if !caller.allows(Action::Reveal, &Scope::at(project, slug, &folder)) {
            return Err(Error::Forbidden(format!("renewing what reads {slug} needs reveal there")));
        }
        let Some(days) = env.lasting_days.filter(|_| crate::gated_links::gated(&env)) else {
            return Err(Error::BadRequest(format!("{slug}'s lasting approvals don't end (it sets no lasting_days): nothing to renew")));
        };
        let what = "renewing lasting access";
        let me = caller.person_behind().or_else(|| Some(caller.did()).filter(|d| crate::access::is_person(d)));
        let own = !row.person.is_empty() && me == Some(row.person.as_str());
        if own {
            caller.need_fresh(project, Some(slug), what)?;
            // Its approval is spent in the write: whose approvers stand is looked up first.
            caller.prime_lasting(project)?;
        } else if caller.principal != "operator" {
            let whose = if row.person.is_empty() { "no person's".to_string() } else { format!("{}'s", row.person) };
            if !self.standing_allows(caller, Action::Admin, &Scope::env(project, slug))? {
                return Err(Error::Forbidden(format!("it reads {slug} as {whose}: its person renews it, or a standing admin of {slug} from their signed-in session")));
            }
            self.needs_session(caller, project, slug, &format!("renewing lasting access that reads {slug} as {whose}"))?;
            caller.need_fresh(project, Some(slug), what)?;
        }
        let now = self.db.now_ms()?;
        let ends_at = now + days * DAY_MS;
        let mac = self.keys()?;
        let approval = self.db.write(|c| {
            let lasted = match caller.reveal_gate().filter(|_| own) {
                Some(g) => g.lasting_in(c, caller, project, &row.lasting, now)?,
                None => Lasted::default(),
            };
            let approval = lasted.approval().map(str::to_string);
            // Renewed with no approval (an admin's, or by someone who waits on no one): it keeps the
            // one it was made under.
            c.execute(
                "INSERT INTO lasting_approvals (registration, registration_id, env_id, project_id, request_id, at, ends_at) VALUES (?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT (registration, registration_id, env_id) DO UPDATE SET request_id = CASE WHEN excluded.request_id = '' THEN lasting_approvals.request_id ELSE excluded.request_id END,
                 at = excluded.at, ends_at = excluded.ends_at, warned_end = NULL, lapsed_end = NULL",
                params![registration, id, env.id, project, approval.clone().unwrap_or_default(), now, ends_at],
            )?;
            let under = match (&approval, own) {
                (Some(a), _) => format!("under {a}"),
                (None, true) => "no approval: its person waits on no one".to_string(),
                (None, false) if row.person.is_empty() => "no approval: renewed by an admin".to_string(),
                (None, false) => format!("no approval: renewed by an admin for {}", row.person),
            };
            let summary = format!("renewed {} until {} ({under})", row.what, crate::deleted::utc(ends_at));
            crate::audit::record(c, mac, project, caller, "lasting.renew", Some(slug), Some(&row.lasting.folder()), row.lasting.keys.as_deref().unwrap_or_default(), &summary, now)?;
            Ok::<_, Error>(approval)
        })?;
        Ok(Renewed { registration: registration.to_string(), id: id.to_string(), approval, expires_at: ends_at })
    }

    /// Lasting approvals' ends (docs/secrets.md, "Lasting access that ends"), a pass of the sweep:
    /// uses noted here written; each row a week from its end mails its environment's approvers and
    /// its person, one mail per person, environment and day listing every such row
    /// ([`end_notice_id`]), once per end; each row past its end is audited `lasting.expired`, once
    /// per end, and an identity's live tokens are revoked then. Each row is claimed in its own
    /// write, with what it queues or audits.
    pub(crate) fn sweep_lasting(&self) -> Result<()> {
        self.flush_lasting_uses();
        let now = self.db.now_ms()?;
        type Row = (String, String, String, String, i64);
        let gated = "JOIN environments e ON e.id = a.env_id AND e.forgotten_at IS NULL AND e.protected = 1 AND COALESCE(e.reveal_approval, 0) = 1";
        let (lapsed, warn): (Vec<Row>, Vec<Row>) = self.db.read(|c| {
            let read = |r: &code_sql::Row<'_>| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?));
            let lapsed = c.query(
                &format!("SELECT a.registration, a.registration_id, a.env_id, a.project_id, a.ends_at FROM lasting_approvals a {gated} WHERE a.ends_at <= ? AND (a.lapsed_end IS NULL OR a.lapsed_end <> a.ends_at) LIMIT ?"),
                params![now, SWEEP_TAKE],
                read,
            )?;
            let warn = c.query(
                &format!("SELECT a.registration, a.registration_id, a.env_id, a.project_id, a.ends_at FROM lasting_approvals a {gated} WHERE a.ends_at > ? AND a.ends_at <= ? AND (a.warned_end IS NULL OR a.warned_end <> a.ends_at) LIMIT ?"),
                params![now, now + WARN_MS, SWEEP_TAKE],
                read,
            )?;
            Ok::<_, Error>((lapsed, warn))
        })?;
        let roll = Caller::acting("roll:lasting".into(), std::sync::Arc::new(crate::access::Everything));
        for (registration, id, env_id, project, end) in lapsed {
            // An identity's live tokens (its rows end every login: lasting.rs `lapsed`), revoked
            // once the write is in: they're roll access's, outside this database.
            let (live, gateway) = self.db.write(|c| {
                let claimed = c.execute(
                    "UPDATE lasting_approvals SET lapsed_end = ends_at WHERE registration = ? AND registration_id = ? AND env_id = ? AND ends_at = ? AND (lapsed_end IS NULL OR lapsed_end <> ends_at)",
                    params![registration, id, env_id, end],
                )?;
                if claimed != 1 {
                    return Ok::<_, Error>((Vec::new(), None));
                }
                let env = envs::by_id(c, &env_id)?;
                let (live, gateway): (Vec<String>, Option<String>) = match registration.as_str() {
                    "identity" => (
                        c.query("SELECT grant_id FROM identity_logins WHERE identity = ? AND expires_at > ?", params![id, now], |r| r.get(0))?,
                        c.query_row("SELECT gateway FROM identities WHERE id = ?", [&id], |r| r.get(0)).optional()?.flatten(),
                    ),
                    _ => (Vec::new(), None),
                };
                let revoked = match live.len() {
                    0 => String::new(),
                    n => format!("; {n} live token{} revoked", if n == 1 { "" } else { "s" }),
                };
                let summary = format!("{registration} {id}'s lasting approval ended {}: it reads {} no more until its maker renews it{revoked}", crate::deleted::utc(end), env.slug);
                crate::audit::record(c, self.keys()?, &project, &roll, "lasting.expired", Some(&env.slug), None, &[], &summary, now)?;
                Ok((live, gateway))
            })?;
            if let Some(w) = &self.workloads {
                for g in &live {
                    if let Err(e) = w.revoke(g) {
                        tracing::warn!(identity = %id, grant = %g, "revoking the token of an identity whose lasting approval ended failed: {e}");
                    }
                }
            }
            if let Some(g) = gateway.as_deref().filter(|_| !live.is_empty()) {
                self.recheck_gateway(g);
            }
        }
        // Who is mailed: the environment's approvers, and the row's person (read per environment,
        // outside the writes: a maker is looked up in roll access).
        let mut people: HashMap<String, HashMap<(String, String), String>> = HashMap::new();
        let day = now / DAY_MS;
        for (registration, id, env_id, project, end) in warn {
            if !people.contains_key(&env_id) {
                let rows = match self.project(&project).and_then(|dek| self.lasting_rows(&self.db.read(|c| envs::by_id(c, &env_id))?, &dek)) {
                    Ok(rows) => rows.into_iter().map(|r| ((r.lasting.registration, r.id), r.person)).collect(),
                    Err(e) => {
                        tracing::warn!(%project, "reading who made lasting access before mailing them its end failed: {e}");
                        HashMap::new()
                    }
                };
                people.insert(env_id.clone(), rows);
            }
            let person = people[&env_id].get(&(registration.clone(), id.clone())).cloned().unwrap_or_default();
            let st = match self.db.read(|c| envs::by_id(c, &env_id)) {
                Ok(env) => self.standing(&project, &env.slug, None),
                Err(_) => continue,
            };
            let notice = end_notice_id(day, &env_id);
            self.db.write(|c| {
                // Today's mail of this environment already went: the row waits for tomorrow's, so
                // it's listed in one (a week's warning, give or take a day).
                let sent: i64 = c.query_row("SELECT COUNT(*) FROM request_mails WHERE request_id = ? AND sent_at IS NOT NULL", [&notice], |r| r.get(0))?;
                if sent > 0 {
                    return Ok::<_, Error>(());
                }
                let claimed = c.execute(
                    "UPDATE lasting_approvals SET warned_end = ends_at WHERE registration = ? AND registration_id = ? AND env_id = ? AND ends_at = ? AND (warned_end IS NULL OR warned_end <> ends_at)",
                    params![registration, id, env_id, end],
                )?;
                if claimed == 1 {
                    let env = envs::by_id(c, &env_id)?;
                    let gates = crate::folder_policy::gates(c, &env, &["/"])?;
                    let mut to = crate::requests::mailed(&gates, &person, &st);
                    if crate::access::is_person(&person) {
                        to.push(person.clone());
                    }
                    crate::requests::queue_mails(c, &env, &notice, 0, &to, now)?;
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    /// The mail to `reader` that lasting access to `env_id` ends within the week ([`end_notice_id`]),
    /// while they may read the environment: every row of its list claimed for a reminder whose end
    /// is still within the week (all of them for one who decides its reveal requests, else the
    /// ones that read as the reader), each by kind and id, when, and how it's renewed. Never a
    /// value.
    pub(crate) fn lasting_end_mail(&self, _notice: &str, env_id: &str, project: &str, reader: &Caller) -> Result<Option<(String, String)>> {
        let Some(env) = self.db.read(|c| Ok::<_, Error>(envs::by_id(c, env_id).ok()))? else { return Ok(None) };
        if !reader.allows(Action::Read, &Scope::env(project, &env.slug)) {
            return Ok(None);
        }
        let now = self.db.now_ms()?;
        // Claimed for a reminder, and neither renewed nor removed since.
        let ending: HashMap<(String, String), i64> = self
            .db
            .read(|c| {
                c.query(
                    "SELECT registration, registration_id, ends_at FROM lasting_approvals WHERE env_id = ? AND warned_end = ends_at AND ends_at > ? AND ends_at <= ?",
                    params![env_id, now, now + WARN_MS],
                    |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?)),
                )
            })?
            .into_iter()
            .collect();
        if ending.is_empty() {
            return Ok(None);
        }
        let all = self.standing_allows(reader, Action::Admin, &Scope::env(project, &env.slug))?;
        let me = reader.person_behind().or_else(|| Some(reader.did()).filter(|d| crate::access::is_person(d))).unwrap_or_default().to_string();
        let mut rows: Vec<(i64, String)> = self
            .lasting_rows(&env, &self.project(project)?)?
            .into_iter()
            .filter(|r| all || (!me.is_empty() && r.person == me))
            .filter_map(|r| ending.get(&(r.lasting.registration.clone(), r.id.clone())).map(|end| (*end, format!("- {} ({} {}), ends {}", r.what, r.lasting.registration, r.id, crate::deleted::utc(*end)))))
            .collect();
        if rows.is_empty() {
            return Ok(None);
        }
        rows.sort();
        let project_name = self.workspace.get(roll_workspace::Scope::All, project).map(|p| p.name).unwrap_or_else(|_| project.to_string());
        let link = match &self.web_url {
            Some(w) => format!("\nSee {}/dashboard/projects/{project}/secrets?env={}.", w.trim_end_matches('/'), env.slug),
            None => String::new(),
        };
        let n = rows.len();
        let list: Vec<String> = rows.into_iter().map(|(_, line)| line).collect();
        Ok(Some((
            format!("Lasting access to {} of {project_name} ends within the week ({n} registration{})", env.slug, if n == 1 { "" } else { "s" }),
            format!(
                "These read {} of {project_name} under lasting approvals that end within the week. After its end each reads there no more, until its maker asks for a new lasting approval for it and renews it (roll secrets envs renew-lasting {} <registration> <id>, or Renew in the dashboard):\n\n{}\n{link}\n",
                env.slug,
                env.slug,
                list.join("\n")
            ),
        )))
    }
}

/// The mail queue's id for the reminders of `env_id`'s lasting access ending within the week, on
/// day `day` (days since the epoch): one mail per person, environment and day, listing the rows.
fn end_notice_id(day: i64, env_id: &str) -> String {
    format!("lse:{day}:{env_id}")
}
