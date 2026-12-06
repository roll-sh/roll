//! A project's health (docs/secrets.md, "Health"): everything insights flag, in every standard
//! environment and folder at once, worst first, so nothing waits on someone opening the right
//! folder. Each finding names a key where it's set, never a value; nothing is decrypted.

use crate::access::{Action, Caller, Scope};
use crate::envs::{self, Kind};
use crate::insights::EXPIRING_DAYS;
use crate::{Result, Secrets, from_json};
use code_sql::{OptionalExtension, params};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// Reads of values over this many days count as use.
const UNREAD_DAYS: i64 = 90;

#[derive(Clone, Copy, Debug, Serialize, serde::Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Issue {
    /// A value found where it shouldn't be (docs/secrets.md, "Leak alerts"): in a roll code
    /// repository, in text someone reported published, in a push let through with break glass.
    /// Open while the key holds that value: rotating it or setting another resolves it. `leak`
    /// says where it was found and whether roll can rotate it.
    Leaked,
    /// A decoy key's credential was used (docs/secrets.md, "Decoys"): someone found it where it
    /// was planted. Only the project's admins see it, signed in or the operator, never a token.
    DecoyUsed,
    /// The project's `production` isn't protected (a project made before new ones started with it
    /// protected, or unprotected by hand): checks, sandboxes and untrusted previews read it, and
    /// nothing there needs a change request. `detail` lists what reaches it: members by role,
    /// checks and sandboxes that read it in the last 90 days. `key` is empty. Never changed for
    /// the project: protecting it is the admin's call (the dashboard's "Protect production").
    ProductionUnprotected,
    /// Someone who may no longer back the project up took a backup of it in its history
    /// (`history_days`, else 90 days) that carried registrations' keys (a CA's, a vendor's
    /// credential, a DNS token): they can restore those anywhere. `key` is the person, `detail`
    /// what each backup carried and what to do (re-issue a CA, rotate a credential); `environment`
    /// is empty. Only for the project's admins. Gone once those backups are older than its history.
    BackupLeft,
    /// The project is below roll secrets' policy (guardrails.rs), as it was before the policy or
    /// a floor was raised: nothing is rewritten. `detail` says the floor and how far it is:
    /// `production` (`key` empty), `leaks.rotate` (`environment` and `key` empty), or a sync of
    /// a kind the policy leaves out, or storing a cloud key under `no_stored_cloud_keys` (`key`
    /// the sync's id, which then isn't `stored_cloud_key` too).
    OffPolicy,
    /// An enabled workload identity that making one refuses now (saved before a rule, or before
    /// the shared-issuer rule knew a spelling of its issuer): it doesn't log in until an admin
    /// makes it again. `key` is its id, `environment` and `path` empty, `detail` the rule's reason.
    IdentityRefused,
    /// The project's scheduled backup failed its last run (`last_error`: its maker may no longer
    /// back it up, its bucket left the project, the backup is over what a restore takes…), so the
    /// newest backup in its bucket is older than it should be. `key` is the bucket, `environment`
    /// and `path` empty, `detail` the run's error. Gone at the next good run.
    BackupFailing,
    /// An audit sink whose deliveries have failed for over 30 minutes (its endpoint refuses or
    /// doesn't answer, its token ended, its bucket left the canvas, its maker may no longer
    /// manage the project): the SIEM is missing the project's audit rows, which wait for it. `key`
    /// is the sink's id, `environment` and `path` empty, `detail` its host and last error. Only for
    /// the project's admins. Gone once a delivery works, or it's paused or deleted.
    SinkFailing,
    /// Its value stopped working outside roll. A SaaS rotator's registered credential too (`key`
    /// its name, `environment` empty): roll can't issue or revoke its keys any more.
    Expired,
    /// Its scheduled rotation fails (the database, vendor or rotator refused or didn't answer).
    RotationFailing,
    /// A link to another product's resource (a database, a bucket) whose writer may no longer do
    /// what it hands out there (they left, were narrowed, or their token ended): it reads and
    /// issues nothing, and its managed credential isn't rotated, until someone who may links it
    /// again. `detail` names who wrote it and what it asks.
    LinkLapsed,
    /// A retired or expired credential roll can't revoke yet (it keeps trying), or a public
    /// certificate's revocation the CA hasn't taken (`key` its name, `environment` empty).
    RevokeFailing,
    /// A required key an environment doesn't define.
    Missing,
    /// A protected environment's value, also set in an unprotected one; or a public certificate
    /// linked into a protected environment whose private key is also linked into one that isn't.
    Exposed,
    /// A server's credential under a name a framework puts in the browser bundle
    /// (`NEXT_PUBLIC_`, `VITE_`…): whoever loads the site can read it.
    Public,
    /// A credential easy to guess (shown to whoever may reveal it).
    Weak,
    /// A repository the project stands for ([`Secrets::counts_for_repo`]) that anyone may read
    /// (roll code's own visibility, or the GitHub repository it mirrors as the mirror last saw it),
    /// while the project's `leaks.rotate` is `off`: a value pushed there is world-readable at
    /// once, and roll only reports it. `key` is the repository, `environment` empty. A warning;
    /// under a policy that keeps `leaks.rotate` managed it's `off_policy` instead.
    PublicRepoNoLeakRotation,
    /// A key bound to hosts with no header or query parameter (bound before a placement was
    /// required): a trusted reader's placeholder may ride in any header, one the host might echo,
    /// and an untrusted consumer's doesn't swap.
    Unplaced,
    /// A Kubernetes cluster registered before namespace allowlists: any folder admin's link to it
    /// may name any namespace, and make cluster-wide roles. Setting its namespaces (`PATCH
    /// …/kubernetes/{id}`, a project admin's) ends it. `key` is the cluster's name, `environment`
    /// and `path` empty.
    KubernetesUnscoped,
    /// A sync, a workload identity or an audit sink whose maker is the operator account: made
    /// from an admin's session before makers were people, so it would act after they're demoted
    /// or can't sign in. Re-saving it from a person's session binds it to them. `key` is its id
    /// (an identity's or a sink's `environment` is empty, its `path` `/`).
    OperatorMade,
    /// A sync whose maker may no longer push it (gone, or no longer allowed to make it: an admin
    /// made developer), so it stopped: its target keeps what it had. `key` is the sync's id,
    /// `detail` why. Making it again from someone who may resumes it.
    SyncStopped,
    /// A key tagged `sensitive` after a sync pushed it: the sync never pushes it again (only roll's
    /// runtimes get a sensitive key), and never deletes it either, so the target still holds its
    /// last value in plain text. `key` is the sync's id, `detail` the key, its name there and what
    /// to do (delete it there, rotate it).
    SyncHoldsSensitive,
    /// Every sync goes to a local fake (rolld's `ROLL_SECRETS_SYNC_FAKE`, local development only):
    /// nothing reaches the real platforms. `detail` names the fake; `environment`, `path` and `key`
    /// are empty. Gone once the server runs without it.
    SyncsFaked,
    /// A sync that signs in to AWS, Google or Azure with a cloud key stored in roll where it could
    /// sign in without one (the project's AWS role, workload identity federation, a federated
    /// credential: docs/secrets.md, "Syncing without a cloud key"). A recommendation: the key
    /// works, but it can leak, expire and needs rotating. `key` is the sync's id, `detail` what to
    /// use instead.
    StoredCloudKey,
    /// An enabled GitHub Actions identity that trusts repositories by name only: neither its
    /// subject nor its claims pin `repository_owner_id` or `repository_id` to a number
    /// ([`roll_oidc::github_names_only`]). Names are reused (an owner renamed or deleted, then
    /// registered again by someone else); the numbers never are. A warning, never a refusal at
    /// login. `key` is its id, `environment` and `path` empty, `detail` the claim to add.
    IdentityByName,
    /// Its value stops working outside roll within two weeks (a credential a vendor ends by
    /// itself, such as a GitLab token, that roll hasn't rotated by then), or a SaaS rotator's
    /// registered credential does (`credential_expires_at`; `key` its name, `environment` empty).
    Expiring,
    /// A certificate a project CA signed for a CSR ends within two weeks (pki.rs). Links' own
    /// certificates are replaced by roll; a CSR's is the requester's to renew. `key` is its
    /// names, `path` the CA's name, `environment` empty.
    CertificateExpiring,
    /// Unchanged for longer than the environment's `max_age_days`.
    Stale,
    /// Nobody read it in 90 days.
    Unread,
    /// No repository on the project's canvas mentions it (health's `code` check).
    Unreferenced,
}

/// How much a finding matters: `critical` and `serious` are to fix now (the badges, Home,
/// reminders' first lines, and `roll secrets health`'s exit code unless `--fail-on` says
/// otherwise); `warning` is worth a look.
#[derive(Clone, Copy, Debug, Serialize, serde::Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Critical,
    Serious,
    Warning,
}

impl Issue {
    pub fn level(self) -> Level {
        match self {
            Issue::Leaked | Issue::DecoyUsed => Level::Critical,
            Issue::Expired | Issue::Missing | Issue::Exposed | Issue::Public | Issue::LinkLapsed | Issue::SyncStopped | Issue::SyncHoldsSensitive | Issue::BackupFailing | Issue::SinkFailing | Issue::SyncsFaked => Level::Serious,
            _ => Level::Warning,
        }
    }

    /// Its name on the wire (`leaked`, `exposed`…).
    pub fn as_str(self) -> String {
        serde_json::to_value(self).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default()
    }
}

/// roll code, as health needs it (rolld implements it over code-control): its search for the
/// `code` check, from roll code's trigram index, and repositories' visibility. roll secrets reads
/// no files and asks no other service.
pub trait CodeRefs: Send + Sync {
    /// Which of `keys` appear on repository `repo`'s (`owner/name`) default branch, anywhere, case
    /// sensitive (a substring is enough: a key that might be read is never flagged). `None`: the
    /// repository can't be searched here (not indexed yet, roll code off), so nothing is said.
    fn referenced(&self, repo: &str, keys: &[String]) -> Option<BTreeSet<String>>;
    /// Where anyone may read repository `repo` (`owner/name`): "roll code", or the GitHub
    /// repository it mirrors, from what roll code already knows (no network call). `None`: private
    /// everywhere, or nothing tells (no such repository, roll code off), so nothing is said.
    fn public(&self, repo: &str) -> Option<String>;
}

/// The most keys one `code` check looks for.
pub const CODE_KEYS_MAX: usize = 500;

/// A finding on the wire carries its issue's [`Level`] too.
#[derive(Debug, PartialEq)]
pub struct Finding {
    pub issue: Issue,
    pub environment: String,
    pub path: String,
    pub key: String,
    /// What exactly (the other environments, the reason, the date).
    pub detail: String,
    /// Who supplies the key, when a required key names them.
    pub owner: Option<String>,
    /// A `decoy_used` finding's decoy (only [`Secrets::sees_decoys`] callers get the finding): its
    /// uses and the last one's where. Never in a reminder: that lists issue, path, key and detail.
    pub decoy: Option<crate::decoys::Decoy>,
    /// A `leaked` finding's leak: where it was found, and whether roll can rotate it.
    pub leak: Option<crate::leak_alerts::Leak>,
    /// Someone said it isn't to fix ([`crate::dismissals`]): listed, not counted.
    pub dismissed: Option<crate::dismissals::Dismissal>,
    /// The key's version when the finding was made, for a fix that sets it (`if_version`): a key
    /// changed since isn't overwritten. Only on a finding about one stored key.
    pub version: Option<i64>,
}

impl Serialize for Finding {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut m = s.serialize_map(None)?;
        m.serialize_entry("issue", &self.issue)?;
        m.serialize_entry("level", &self.issue.level())?;
        m.serialize_entry("environment", &self.environment)?;
        m.serialize_entry("path", &self.path)?;
        m.serialize_entry("key", &self.key)?;
        m.serialize_entry("detail", &self.detail)?;
        if let Some(o) = &self.owner {
            m.serialize_entry("owner", o)?;
        }
        if let Some(d) = &self.decoy {
            m.serialize_entry("decoy", d)?;
        }
        if let Some(l) = &self.leak {
            m.serialize_entry("leak", l)?;
        }
        if let Some(d) = &self.dismissed {
            m.serialize_entry("dismissed", d)?;
        }
        if let Some(v) = self.version {
            m.serialize_entry("version", &v)?;
        }
        m.end()
    }
}

/// One project's findings, for health across projects.
#[derive(Debug, Serialize)]
pub struct ProjectFindings {
    pub project: String,
    pub project_name: String,
    pub findings: Vec<Finding>,
}

impl Secrets {
    /// Where roll code's search comes from (rolld, once roll code is open).
    pub fn set_code_refs(&self, refs: Arc<dyn CodeRefs>) {
        let _ = self.code_refs.set(refs);
    }

    /// Every project's findings the caller may read (`GET /v1/secrets/findings`), projects with
    /// none left out: what Home and `roll secrets health --all` show.
    pub fn all_health(&self, caller: &Caller) -> Result<Vec<ProjectFindings>> {
        let projects: Vec<String> = match caller.grants.project() {
            Some(p) => vec![p.to_string()],
            None => self.db.read(|c| c.query("SELECT project_id FROM projects ORDER BY project_id", (), |r| r.get(0)))?,
        };
        let mut out = vec![];
        for project in projects {
            if !caller.allows(Action::Read, &Scope::project(&project)) {
                continue;
            }
            let findings = match self.project_health(&project, caller, false) {
                Ok(f) => f,
                // A project gone from the workspace, or one the caller can't read after all.
                Err(_) => continue,
            };
            if findings.is_empty() {
                continue;
            }
            let project_name = self.workspace.get(roll_workspace::Scope::All, &project).map(|p| p.name).unwrap_or_else(|_| project.clone());
            out.push(ProjectFindings { project, project_name, findings });
        }
        Ok(out)
    }

    /// Every finding in the project's standard environments the caller may read, worst first.
    /// With `code`, keys no repository on the project's canvas mentions too (`unreferenced`):
    /// a search per key and repository, so only when asked for.
    pub fn project_health(&self, project: &str, caller: &Caller, code: bool) -> Result<Vec<Finding>> {
        self.findings(project, caller, code, true)
    }

    /// [`Self::project_health`]. `exempt`: decoys left out of `stale` and `unread` for whoever sees
    /// them (nobody should rotate or read one). Reminders pass `false`: a channel lists a decoy's
    /// staleness as any key's, so nothing is learned there by elimination.
    pub(crate) fn findings(&self, project: &str, caller: &Caller, code: bool, exempt: bool) -> Result<Vec<Finding>> {
        caller.need(Action::Read, &Scope::project(project))?;
        let dek = self.project(project)?;
        let now = self.db.now_ms()?;
        let empty = dek.fingerprint("");
        // Each key's last read, wherever it was read through (`Secrets::note_read`): a column of its
        // row, never a scan of the audit log.
        type Row = (String, String, String, String, Option<String>, Option<String>, i64, Option<i64>, Option<String>, Option<String>, String, i64, Option<i64>);
        let (envs, rows) = self.db.read(|c| {
            let envs: Vec<envs::EnvRow> = envs::all(c, project)?.into_iter().filter(|e| e.kind == Kind::Standard).collect();
            let rows: Vec<Row> = c.query(
                "SELECT env_id, path, key, fp, link, refs, updated_at, expires_at, weak, public, tags, version, last_read_at FROM secrets WHERE project_id = ? AND owner = '' ORDER BY path, key",
                [project],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?, r.get(11)?, r.get(12)?)),
            )?;
            Ok::<_, crate::Error>((envs, rows))
        })?;
        let slug: HashMap<&str, &envs::EnvRow> = envs.iter().map(|e| (e.id.as_str(), e)).collect();
        // Decoys, for the admins: their use first, and no staleness or disuse (nobody should read one).
        let admin = self.sees_decoys(project, caller);
        let used = if admin { self.used_decoys(project)? } else { vec![] };
        let decoys: HashSet<(String, String, String)> = if admin && exempt { self.live_decoys(project)? } else { HashSet::new() };
        // Plain keys (configuration, `names::PLAIN`) are never exposed, weak or in the browser.
        let config = |tags: &str| crate::names::plain(&from_json::<Vec<String>>(tags));
        // Stored values of unprotected environments, by fingerprint: where a protected one's also is.
        // (environment, folder) of each: access is checked where the copy actually is.
        let mut unprotected: HashMap<&str, BTreeSet<(&str, &str)>> = HashMap::new();
        for (env_id, at, _, fp, link, refs, .., tags, _, _) in &rows {
            if let Some(e) = slug.get(env_id.as_str())
                && !e.protected
                && !config(tags)
                && link.is_none()
                && refs.as_deref().is_none_or(|r| r == "[]")
                && *fp != empty
            {
                unprotected.entry(fp.as_str()).or_default().insert((e.slug.as_str(), at.as_str()));
            }
        }
        let mut out = vec![];
        for d in used {
            // An ephemeral environment's (or a deleted one's) shows where the decoy was planted.
            let env = slug.get(d.env_id.as_str()).map_or_else(|| d.env_id.clone(), |e| e.slug.clone());
            let u = &d.decoy;
            let from = u.used_ip.as_deref().map(|i| format!(" from {i}")).unwrap_or_default();
            let on = match (&u.used_route, &u.used_endpoint) {
                (_, Some(ep)) => format!(" on Postgres endpoint {ep}"),
                (Some(route), None) => format!(" calling {route}"),
                (None, None) => String::new(),
            };
            let times = if u.uses == 1 { "once".to_string() } else { format!("{} times", u.uses) };
            let day = u.used_at.map(chrono_day).unwrap_or_default();
            let detail = format!("used {times}, last on {day}{from}{on}: cut it off and rotate what sits beside it");
            out.push(Finding { issue: Issue::DecoyUsed, environment: env, path: d.path, key: d.key, detail, owner: None, decoy: Some(d.decoy), leak: None, dismissed: None, version: None });
        }
        // Leaks whose value is still the key's (leak_alerts.rs), each with what to do.
        let (alerts, dismissed) = self.db.read(|c| Ok::<_, crate::Error>((crate::leak_alerts::open(c, project)?, crate::dismissals::of(c, project)?)))?;
        for a in alerts {
            let Some(e) = slug.get(a.env_id.as_str()) else { continue };
            // A live decoy found somewhere is doing its job: nobody should rotate it (its
            // `secret.leaked` row stays, so a token's view is a normal key's).
            if decoys.contains(&(a.env_id.clone(), a.path.clone(), a.key.clone())) {
                continue;
            }
            if !caller.allows(Action::Read, &Scope::at(project, &e.slug, &a.path)) {
                continue;
            }
            let day = chrono_day(a.leak.first_at);
            let detail = if a.leak.rotatable {
                format!("found in {} on {day}: rotate it (roll secrets rotate {}), then remove it from there", a.leak.found, a.key)
            } else {
                format!("found in {} on {day}: revoke it where it was issued, set a new value (roll secrets set {}), and remove it from there; this clears when the value changes", a.leak.found, a.key)
            };
            let id = (Issue::Leaked.as_str(), e.slug.clone(), a.path.clone(), a.key.clone());
            let dismissal = dismissed.get(&id).filter(|(mark, _)| *mark == a.mark).map(|(_, d)| d.clone());
            out.push(Finding { issue: Issue::Leaked, environment: e.slug.clone(), path: a.path, key: a.key, detail, owner: None, decoy: None, leak: Some(a.leak), dismissed: dismissal, version: None });
        }
        if let Some(e) = envs.iter().find(|e| e.slug == crate::PRODUCTION && !e.protected)
            && caller.allows(Action::Read, &Scope::env(project, &e.slug))
        {
            let detail = self.production_reach(project, now)?;
            out.push(Finding { issue: Issue::ProductionUnprotected, environment: e.slug.clone(), path: "/".into(), key: String::new(), detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
        }
        if caller.allows(Action::Admin, &Scope::whole(project)) {
            out.extend(self.backups_left(project, now)?);
        }
        // How far the project is from roll secrets' policy.
        let floors = self.floors()?;
        out.extend(self.off_policy(project, caller, &floors, &envs)?);
        out.extend(self.public_repos_unrotated(project, caller, &floors)?);
        for name in self.kubernetes_unscoped(project)? {
            let detail = "registered before namespace allowlists: a link to it may name any namespace and make cluster-wide roles; set the namespaces it allows".to_string();
            out.push(Finding { issue: Issue::KubernetesUnscoped, environment: String::new(), path: String::new(), key: name, detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
        }
        let mut have: HashSet<(String, String, String)> = HashSet::new();
        for (env_id, path, key, fp, link, refs, updated_at, expires_at, weak, public, tags, version, last_read_at) in &rows {
            let Some(e) = slug.get(env_id.as_str()) else { continue };
            let config = config(tags);
            have.insert((e.slug.clone(), path.clone(), key.clone()));
            if !caller.allows(Action::Read, &Scope::at(project, &e.slug, path)) {
                continue;
            }
            let mut add = |issue: Issue, detail: String| out.push(Finding { issue, environment: e.slug.clone(), path: path.clone(), key: key.clone(), detail, owner: None, decoy: None, leak: None, dismissed: None, version: Some(*version) });
            let day = |ms: i64| chrono_day(ms);
            if let Some(t) = expires_at {
                if *t <= now {
                    add(Issue::Expired, format!("expired {}", day(*t)));
                } else if *t < now + EXPIRING_DAYS * 86_400_000 {
                    add(Issue::Expiring, format!("expires {}", day(*t)));
                }
            }
            if let Some(w) = weak
                && !config
                && caller.allows(Action::Reveal, &Scope::at(project, &e.slug, path))
            {
                add(Issue::Weak, w.clone());
            }
            // Judged at write by the value; a link's secret field (or an older row's name) here, and
            // only for a name a framework sends to browsers.
            let linked = || link.as_deref().and_then(|l| serde_json::from_str::<crate::Link>(l).ok());
            let judged = || crate::strength::browser_exposure(key, None, self.secret_field(linked().as_ref()).as_deref());
            if let Some(p) = public.clone().or_else(|| crate::strength::browser_named(key).then(judged).flatten()).filter(|_| !config) {
                // What kind of credential it is comes from the value: only for whoever may reveal it.
                let shown = if caller.allows(Action::Reveal, &Scope::at(project, &e.slug, path)) { p } else { crate::strength::public_without_reveal(&p) };
                add(Issue::Public, shown);
            }
            if e.protected
                && !config
                && link.is_none()
                && refs.as_deref().is_none_or(|r| r == "[]")
                && *fp != empty
                && let Some(others) = unprotected.get(fp.as_str())
            {
                let named: Vec<&str> = others.iter().filter(|(o, at)| caller.allows(Action::Read, &Scope::at(project, o, at))).map(|(o, _)| *o).collect::<BTreeSet<_>>().into_iter().collect();
                if !named.is_empty() {
                    add(Issue::Exposed, format!("also in {}", named.join(", ")));
                }
            }
            let decoy = decoys.contains(&(env_id.clone(), path.clone(), key.clone()));
            let changes_alone = !decoy && link.as_deref().is_none_or(|l| l.contains("\"mode\":\"managed\""));
            if let Some(d) = e.max_age_days
                && changes_alone
                && now - updated_at > d * 86_400_000
            {
                add(Issue::Stale, format!("unchanged for over {d} days"));
            }
            let unread = |since: i64| now - since > UNREAD_DAYS * 86_400_000;
            if !decoy && unread(*updated_at) && last_read_at.is_none_or(unread) {
                add(Issue::Unread, format!("not read in {UNREAD_DAYS} days"));
            }
        }
        // A public certificate linked into a protected environment and, with its private key,
        // into one that isn't: every key and environment gets the same certificate, so the
        // protected one's key is readable there. Once per protected environment, on its key.
        let mut held: BTreeMap<String, BTreeMap<&str, (&str, &str, bool)>> = BTreeMap::new();
        let mut keyed: BTreeMap<String, BTreeSet<(&str, &str)>> = BTreeMap::new();
        for (env_id, path, key, _, link, ..) in &rows {
            let (Some(e), Some(l)) = (slug.get(env_id.as_str()), link.as_deref().and_then(|l| serde_json::from_str::<crate::Link>(l).ok())) else { continue };
            if l.kind != crate::public_certs::KIND {
                continue;
            }
            let private = l.field == "private_key";
            if e.protected {
                let at = held.entry(l.r#ref.clone()).or_default().entry(e.slug.as_str()).or_insert((path.as_str(), key.as_str(), private));
                if private && !at.2 {
                    *at = (path.as_str(), key.as_str(), true);
                }
            } else if private {
                keyed.entry(l.r#ref).or_default().insert((e.slug.as_str(), path.as_str()));
            }
        }
        if !held.is_empty() && !keyed.is_empty() {
            let names: HashMap<String, String> = self.public_cert_refs(project)?.into_iter().collect();
            for (r, protected) in &held {
                let Some(others) = keyed.get(r) else { continue };
                let named: Vec<&str> = others.iter().filter(|(o, at)| caller.allows(Action::Read, &Scope::at(project, o, at))).map(|(o, _)| *o).collect::<BTreeSet<_>>().into_iter().collect();
                for (env, (path, key, _)) in protected {
                    if named.is_empty() || !caller.allows(Action::Read, &Scope::at(project, env, path)) {
                        continue;
                    }
                    let name = names.get(r).map_or(r.as_str(), String::as_str);
                    let detail = format!("public certificate {name}'s private key is also linked into {}: {env}'s key is readable there (give it a public certificate of its own)", named.join(", "));
                    out.push(Finding { issue: Issue::Exposed, environment: env.to_string(), path: path.to_string(), key: key.to_string(), detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
                }
            }
        }
        // Bindings from before a placement was required.
        let unplaced: Vec<(String, String, String, String)> = self.db.read(|c| c.query("SELECT s.env_id, s.path, s.key, h.binding FROM key_hosts h JOIN secrets s ON s.id = h.secret_id WHERE h.project_id = ? ORDER BY s.path, s.key", [project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))))?;
        for (env_id, path, key, binding) in unplaced {
            let Some(e) = slug.get(env_id.as_str()) else { continue };
            let placed = serde_json::from_str::<crate::placeholders::Hosts>(&binding).map_or(true, |b| b.placed());
            if !placed && caller.allows(Action::Read, &Scope::at(project, &e.slug, &path)) {
                let detail = format!("a placeholder for {key} may ride in any header, one its host might echo, and an untrusted consumer's doesn't swap: bind it again with a header (Authorization: Bearer {{}}) or a query parameter");
                out.push(Finding { issue: Issue::Unplaced, environment: e.slug.clone(), path, key, detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
            }
        }
        // Required keys a standard environment doesn't define (its imports and base included): each
        // reported only in environments the caller may read.
        for r in self.db.read(|c| crate::required::of(c, project))? {
            for e in &envs {
                if have.contains(&(e.slug.clone(), r.path.clone(), r.key.clone())) || !caller.allows(Action::Read, &Scope::at(project, &e.slug, &r.path)) {
                    continue;
                }
                let seen = self.view(project, &e.slug, &r.path, caller, false, Action::Read)?.iter().any(|x| x.row.key == r.key);
                if !seen {
                    out.push(Finding { issue: Issue::Missing, environment: e.slug.clone(), path: r.path.clone(), key: r.key.clone(), detail: "required".into(), owner: None, decoy: None, leak: None, dismissed: None, version: None });
                }
            }
        }
        if code && let Some(refs) = self.code_refs.get() {
            let repos: Vec<String> = self.workspace.get(roll_workspace::Scope::All, project).map(|p| p.resources.into_iter().filter(|r| r.kind == roll_workspace::Kind::Repo).map(|r| r.r#ref).collect()).unwrap_or_default();
            // Whether a name appears in a repository says something about its contents: only for
            // a caller who may read every one of them.
            // Never naming it: that would tell a caller who can't see the canvas that it's there.
            if repos.iter().any(|r| !caller.grants.reads_code(project, r)) {
                return Err(crate::Error::Forbidden("checking the code needs read on every repository on this project's canvas, and you can't read one of them".into()));
            }
            let keys: Vec<String> = have.iter().map(|(_, _, k)| k.clone()).collect::<BTreeSet<_>>().into_iter().take(CODE_KEYS_MAX).collect();
            // Every repository answers, or nothing is said: an unsearchable one might read them all.
            let found: Option<Vec<BTreeSet<String>>> = if repos.is_empty() { None } else { repos.iter().map(|r| refs.referenced(r, &keys)).collect() };
            if let Some(found) = found {
                let read: BTreeSet<&String> = found.iter().flatten().collect();
                let unread_by_code: BTreeSet<&String> = keys.iter().filter(|k| !read.contains(k)).collect();
                for (env_id, path, key, ..) in &rows {
                    let Some(e) = slug.get(env_id.as_str()) else { continue };
                    if unread_by_code.contains(key) && caller.allows(Action::Read, &Scope::at(project, &e.slug, path)) {
                        out.push(Finding { issue: Issue::Unreferenced, environment: e.slug.clone(), path: path.clone(), key: key.clone(), detail: format!("not in {}", repos.join(", ")), owner: None, decoy: None, leak: None, dismissed: None, version: None });
                    }
                }
            }
        }
        // Certificates from CSRs that end within two weeks: nothing renews them but whoever asked.
        let ending: Vec<(String, String, String, i64)> = self.db.read(|c| {
            c.query(
                "SELECT a.name, k.names, k.serial, k.not_after FROM ca_certs k JOIN cas a ON a.id = k.ca_id WHERE k.project_id = ? AND k.source = 'csr' AND k.revoked_at IS NULL AND k.not_after >= ? AND k.not_after < ? ORDER BY k.not_after LIMIT 200",
                params![project, now, now + EXPIRING_DAYS * 86_400_000],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
        })?;
        for (ca, names, serial, end) in ending {
            let names = from_json::<Vec<String>>(&names).join(", ");
            out.push(Finding { issue: Issue::CertificateExpiring, environment: String::new(), path: ca, key: names, detail: format!("ends {} (serial {serial}): sign a new CSR", chrono_day(end)), owner: None, decoy: None, leak: None, dismissed: None, version: None });
        }
        // SaaS rotators whose own credential ends: after that roll can't issue or revoke their keys.
        for (name, vendor, end) in self.saas_credentials_ending(project, now + EXPIRING_DAYS * 86_400_000)? {
            let (issue, detail) = if end <= now {
                (Issue::Expired, format!("its {vendor} credential expired {}: roll can't issue or revoke its keys", chrono_day(end)))
            } else {
                (Issue::Expiring, format!("its {vendor} credential expires {}: after that roll can't issue or revoke its keys", chrono_day(end)))
            };
            out.push(Finding { issue, environment: String::new(), path: "/".into(), key: name, detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
        }
        // What roll couldn't do for a key: rotate it on schedule, or revoke a credential it issued.
        type Failed = Vec<(String, String, String, String)>;
        let (failing, unrevoked): (Failed, Failed) = self.db.read(|c| {
            Ok::<_, crate::Error>((
                // Only a linked key is rotated (an unlinked one's old failure isn't one).
                c.query("SELECT env_id, path, key, rotation_error FROM secrets WHERE project_id = ? AND owner = '' AND rotation_error IS NOT NULL AND link IS NOT NULL", [project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?,
                // A retired credential's lease names no key: its link's field says what it was.
                c.query(
                    "SELECT env_id, COALESCE(path, '/'), key, link, revoke_error FROM leases WHERE project_id = ? AND revoked_at IS NULL AND revoke_error IS NOT NULL",
                    [project],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?)),
                )?
                .into_iter()
                .map(|(env, path, key, link, why)| {
                    let key = if key.is_empty() { serde_json::from_str::<crate::Link>(&link).map(|l| format!("{} {} ({})", l.kind, l.r#ref, l.field)).unwrap_or_default() } else { key };
                    (env, path, key, why)
                })
                .collect(),
            ))
        })?;
        // Links whose writer may no longer do what they hand out of another product's resource:
        // they read and issue nothing (`linker_reaches`, asked once per writer and link).
        let linked: Vec<(String, String, String, String, String)> = self.db.read(|c| {
            c.query(
                "SELECT env_id, path, key, link, COALESCE(linked_by, updated_by) FROM secrets WHERE project_id = ? AND owner = '' AND link IS NOT NULL ORDER BY path, key",
                [project],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
        })?;
        let mut lapsed: HashMap<(String, String), bool> = HashMap::new();
        for (env_id, path, key, link, by) in linked {
            let Some(e) = slug.get(env_id.as_str()) else { continue };
            let Ok(l) = serde_json::from_str::<crate::Link>(&link) else { continue };
            if !caller.allows(Action::Read, &Scope::at(project, &e.slug, &path)) || self.links.get(&l.kind).ok().and_then(|p| p.link_asks(&l)).is_none() {
                continue;
            }
            let memo = (by.clone(), link);
            let gone = match lapsed.get(&memo) {
                Some(g) => *g,
                None => {
                    let g = !self.linker_reaches(&by, &l)?;
                    lapsed.insert(memo, g);
                    g
                }
            };
            if gone {
                out.push(Finding { issue: Issue::LinkLapsed, environment: e.slug.clone(), path, key, detail: crate::read::lapsed(&by, &l), owner: None, decoy: None, leak: None, dismissed: None, version: None });
            }
        }
        for (issue, rows) in [(Issue::RotationFailing, failing), (Issue::RevokeFailing, unrevoked)] {
            for (env_id, path, key, why) in rows {
                let Some(e) = slug.get(env_id.as_str()) else { continue };
                if caller.allows(Action::Read, &Scope::at(project, &e.slug, &path)) {
                    out.push(Finding { issue, environment: e.slug.clone(), path, key, detail: why, owner: None, decoy: None, leak: None, dismissed: None, version: None });
                }
            }
        }
        // A public certificate's revocation the CA hasn't taken (a leak's, or asked by hand): the
        // job keeps asking. On the registration (`key` its name, `environment` empty).
        if caller.allows(Action::Read, &Scope::whole(project)) {
            let pending: Vec<(String, String, String, bool)> = self.db.read(|c| {
                c.query(
                    "SELECT p.name, r.serial, COALESCE(r.held, r.last_error), CASE WHEN r.held IS NULL THEN 0 ELSE 1 END FROM public_cert_revocations r JOIN public_certs p ON p.id = r.cert_id WHERE r.project_id = ? AND r.revoked_at IS NULL AND (r.last_error IS NOT NULL OR r.held IS NOT NULL) AND r.not_after > ? ORDER BY p.name, r.serial",
                    params![project, now],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0)),
                )
            })?;
            for (name, serial, why, held) in pending {
                // A leak's held for an admin: roll doesn't send it until one asks.
                let detail = if held { format!("certificate {serial} isn't revoked: {why}") } else { format!("certificate {serial} isn't revoked at the CA yet (roll keeps trying): {why}") };
                out.push(Finding { issue: Issue::RevokeFailing, environment: String::new(), path: String::new(), key: name, detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
            }
        }
        // What acts later made as the operator account (syncs, identities, folder shares, open secret
        // requests and share links, gateways, ACME bindings, placeholders and audit sinks), and the personal
        // values it was given: an admin's session before it recorded the person, or the
        // deployment's own token. Nothing tells which, so both are flagged. Not dynamic leases:
        // the deployment's token takes many as `operator`, and an old admin-made one ends at its
        // expiry.
        type Made = Vec<(String, String, String, String)>;
        fn made(c: &code_sql::Conn<'_>, sql: &str, p: impl code_sql::Params) -> code_sql::Result<Made> {
            c.query(sql, p, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        }
        let (syncs, identities, exports, asks, shares, gateways, bindings, placeholders, unowned, sinks) = self.db.read(|c| {
            Ok::<_, crate::Error>((
                made(c, "SELECT e.slug, s.path, s.id, s.kind FROM syncs s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL WHERE s.project_id = ? AND s.created_by = 'operator' ORDER BY s.id", [project])?,
                made(c, "SELECT '', '/', id, name FROM identities WHERE project_id = ? AND created_by = 'operator' ORDER BY id", [project])?,
                made(c, "SELECT e.slug, x.path, x.to_project, '' FROM exports x JOIN environments e ON e.id = x.env_id AND e.forgotten_at IS NULL WHERE e.project_id = ? AND x.created_by = 'operator' ORDER BY e.slug, x.path, x.to_project", [project])?,
                made(c, "SELECT e.slug, v.path, v.id, v.keys FROM value_requests v JOIN environments e ON e.id = v.env_id AND e.forgotten_at IS NULL WHERE v.project_id = ? AND v.created_by = 'operator' AND v.seal_key IS NOT NULL AND v.answers_left > 0 AND v.expires_at > ? ORDER BY v.id", params![project, now])?,
                made(c, "SELECT '', '/', id, note FROM shares WHERE project_id = ? AND created_by = 'operator' AND ciphertext IS NOT NULL AND expires_at > ? ORDER BY id", params![project, now])?,
                made(c, "SELECT '', '/', id, name FROM gateways WHERE project_id = ? AND created_by = 'operator' ORDER BY id", [project])?,
                made(c, "SELECT '', '/', b.id, a.name FROM acme_bindings b JOIN cas a ON a.id = b.ca_id WHERE b.project_id = ? AND b.created_by = 'operator' AND b.revoked_at IS NULL AND (b.expires_at IS NULL OR b.expires_at > ?) ORDER BY b.id", params![project, now])?,
                made(c, "SELECT e.slug, p.path, p.id, p.key FROM placeholders p JOIN environments e ON e.id = p.env_id AND e.forgotten_at IS NULL WHERE p.project_id = ? AND p.issued_by = 'operator' AND p.revoked_at IS NULL AND p.expires_at > ? ORDER BY p.id", params![project, now])?,
                // Personal values from before they were a person's (`access::UNOWNED`): nobody reads them.
                made(c, "SELECT e.slug, s.path, s.key, '' FROM secrets s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL WHERE s.project_id = ? AND s.owner = ? ORDER BY e.position, s.path, s.key", params![project, crate::access::UNOWNED])?,
                // Audit sinks an admin's session made before sinks recorded the person: they stream
                // the audit log whoever that admin is now. Not a closing one: it goes by itself.
                made(c, "SELECT '', '/', id, url FROM audit_sinks WHERE project_id = ? AND created_by = 'operator' AND (stop IS NULL OR stop <> 'close') ORDER BY id", [project])?,
            ))
        })?;
        let in_folder = [(syncs, "sync"), (exports, "export"), (asks, "ask"), (placeholders, "placeholder"), (unowned, "personal")].into_iter().flat_map(|(rows, kind)| rows.into_iter().map(move |r| (r, kind)));
        for ((env, path, id, what), kind) in in_folder {
            if caller.allows(Action::Read, &Scope::at(project, &env, &path)) {
                let detail = match kind {
                    "sync" => format!("{what} sync made by the operator account: re-save it (make it again) from a person's session to bind it to them"),
                    "export" => format!("{env}:{path} shared with project {id} by the operator account: share the folder again from a person's session to bind it to them"),
                    "ask" => format!("secret request {id} ({}) made by the operator account: cancel it and ask again from a person's session, so an answer lands only while they may write", from_json::<Vec<String>>(&what).join(", ")),
                    "personal" => format!("a personal value of {id} made by the operator account: every admin's session and the operator's token shared it, so nobody reads it any more; whoever it was sets it again from their own session, and the operator's token deletes this one (DELETE …/secrets/{id}?type=personal)"),
                    _ => format!("placeholder for {what} taken by the operator account: it swaps whatever its taker's rights; revoke it and resolve again from a person's session or a token"),
                };
                out.push(Finding { issue: Issue::OperatorMade, environment: env, path, key: id, detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
            }
        }
        // Syncs whose maker may no longer push them (their last push said so).
        let stopped: Vec<(String, String, String, String, String)> = self.db.read(|c| {
            c.query(
                "SELECT e.slug, s.path, s.id, s.kind, s.error FROM syncs s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL WHERE s.project_id = ? AND s.status = 'error' AND s.error LIKE '%make the sync again%' ORDER BY s.id",
                [project],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
        })?;
        for (env, path, id, kind, why) in stopped {
            if caller.allows(Action::Read, &Scope::at(project, &env, &path)) {
                out.push(Finding { issue: Issue::SyncStopped, environment: env, path, key: id, detail: format!("{kind} sync stopped: {why}"), owner: None, decoy: None, leak: None, dismissed: None, version: None });
            }
        }
        // Keys made sensitive after a sync pushed them: still at its target.
        for s in self.sensitive_at_targets(project, caller)? {
            for (key, name) in &s.held {
                let detail = format!("{key} is sensitive, but {} sync {} pushed it before and the target still holds it as {name}: roll never pushes or deletes it now; delete {name} there, and rotate {key} if its value matters", s.kind, s.sync);
                out.push(Finding { issue: Issue::SyncHoldsSensitive, environment: s.environment.clone(), path: s.path.clone(), key: s.sync.clone(), detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
            }
        }
        // Every sync goes to a local fake: never silent.
        if let Some(fake) = self.syncs.fake() {
            let detail = format!("syncs go to a local fake ({fake}, ROLL_SECRETS_SYNC_FAKE): nothing reaches the real platforms; local development only");
            out.push(Finding { issue: Issue::SyncsFaked, environment: String::new(), path: String::new(), key: String::new(), detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
        }
        // Syncs that keep a cloud key where they could sign in without one.
        let all: Vec<(String, String, String, String, String)> = self.db.read(|c| {
            c.query("SELECT e.slug, s.path, s.id, s.kind, s.target FROM syncs s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL WHERE s.project_id = ? ORDER BY s.id", [project], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
        })?;
        // (Under `no_stored_cloud_keys` they're `off_policy` instead.)
        for (env, path, id, kind, target) in all.into_iter().filter(|_| !floors.no_stored_cloud_keys) {
            if !caller.allows(Action::Read, &Scope::at(project, &env, &path)) {
                continue;
            }
            let Ok(t) = self.syncs.get(&kind) else { continue };
            let target: serde_json::Value = serde_json::from_str(&target).unwrap_or_default();
            let Some(instead) = t.stored_cloud_key(&target) else { continue };
            let keys = t.credentials(&target).join(", ");
            let detail = format!("{kind} sync signs in with a cloud key stored in roll ({keys}): {instead}, and delete the key (\"Syncing without a cloud key\")");
            out.push(Finding { issue: Issue::StoredCloudKey, environment: env, path, key: id, detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
        }
        if caller.allows(Action::Read, &Scope::whole(project)) {
            let failing: Option<(String, String)> = self.db.read(|c| c.query_row("SELECT bucket, last_error FROM backup_schedules WHERE project_id = ? AND last_error IS NOT NULL AND paused_at IS NULL", [project], |r| Ok((r.get(0)?, r.get(1)?))).optional())?;
            if let Some((bucket, error)) = failing {
                let detail = format!("the last scheduled backup failed: {error}");
                out.push(Finding { issue: Issue::BackupFailing, environment: String::new(), path: String::new(), key: bucket, detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
            }
            for (id, detail) in self.failing_sinks(project, now)? {
                out.push(Finding { issue: Issue::SinkFailing, environment: String::new(), path: String::new(), key: id, detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
            }
            for (id, detail) in self.refused_identities(project)? {
                out.push(Finding { issue: Issue::IdentityRefused, environment: String::new(), path: String::new(), key: id, detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
            }
            for (id, detail) in self.identities_by_name(project)? {
                out.push(Finding { issue: Issue::IdentityByName, environment: String::new(), path: String::new(), key: id, detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
            }
            for (env, path, id, name) in identities {
                out.push(Finding { issue: Issue::OperatorMade, environment: env, path, key: id, detail: format!("identity {name} made by the operator account: make it again (or set its pinned keys again) from a person's session to bind it to them"), owner: None, decoy: None, leak: None, dismissed: None, version: None });
            }
            for (env, path, id, note) in shares {
                out.push(Finding { issue: Issue::OperatorMade, environment: env, path, key: id, detail: format!("share link \"{note}\" made by the operator account: revoke it and share again from a person's session, so it ends unopened when they may no longer reveal it"), owner: None, decoy: None, leak: None, dismissed: None, version: None });
            }
            for (env, path, id, name) in gateways {
                out.push(Finding { issue: Issue::OperatorMade, environment: env, path, key: id, detail: format!("gateway {name} added by the operator account: add it again from a person's session to bind it to them"), owner: None, decoy: None, leak: None, dismissed: None, version: None });
            }
            // An admin's: sinks are an admin's to see and set up.
            if caller.allows(Action::Admin, &Scope::whole(project)) {
                for (env, path, id, url) in sinks {
                    let detail = format!("audit sink to {} made by the operator account: it streams the audit log whoever made it; add it again from a person's session (that records them as its maker), then delete this one", crate::sinks::host(&url));
                    out.push(Finding { issue: Issue::OperatorMade, environment: env, path, key: id, detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
                }
            }
            for (env, path, id, ca) in bindings {
                out.push(Finding { issue: Issue::OperatorMade, environment: env, path, key: id, detail: format!("ACME binding on CA {ca} made by the operator account: its key gets certificates whoever made it; make a new one from a person's session and revoke this one"), owner: None, decoy: None, leak: None, dismissed: None, version: None });
            }
        }
        // Who to ask: the required key's owner, its folder's rule first, else the key's anywhere.
        let owners: Vec<crate::required::Required> = self.db.read(|c| crate::required::of(c, project))?.into_iter().filter(|r| r.owner.is_some()).collect();
        for f in out.iter_mut().filter(|f| f.issue != Issue::Leaked) {
            f.dismissed = dismissed.get(&(f.issue.as_str(), f.environment.clone(), f.path.clone(), f.key.clone())).map(|(_, d)| d.clone());
        }
        for f in &mut out {
            f.owner = owners.iter().find(|r| r.key == f.key && r.path == f.path).or_else(|| owners.iter().find(|r| r.key == f.key)).and_then(|r| r.owner.clone());
        }
        let position: HashMap<&str, i64> = envs.iter().map(|e| (e.slug.as_str(), e.position)).collect();
        out.sort_by(|a, b| (a.issue, position.get(a.environment.as_str()), &a.path, &a.key).cmp(&(b.issue, position.get(b.environment.as_str()), &b.path, &b.key)));
        Ok(out)
    }
}

/// The most names one kind lists in a `production_unprotected` finding.
const REACH_NAMES: usize = 10;

/// `names` joined, the first [`REACH_NAMES`] and how many more.
fn some(names: &BTreeSet<String>) -> String {
    let shown: Vec<&str> = names.iter().take(REACH_NAMES).map(String::as_str).collect();
    match names.len().saturating_sub(REACH_NAMES) {
        0 => shown.join(", "),
        n => format!("{} and {n} more", shown.join(", ")),
    }
}

impl Secrets {
    /// How far `project` is from roll secrets' policy, as `caller` may read it (`off_policy`
    /// findings): each project's Health and the operator's report across projects
    /// ([`Secrets::policy_report`]) both come from here. `envs`: the project's standard ones.
    pub(crate) fn off_policy(&self, project: &str, caller: &Caller, floors: &crate::guardrails::Guardrails, envs: &[envs::EnvRow]) -> Result<Vec<Finding>> {
        let mut out = vec![];
        if let Some(n) = floors.production_approvals
            && let Some(e) = envs.iter().find(|e| e.slug == crate::PRODUCTION && e.kind == Kind::Standard)
            && (!e.protected || e.approvals < n)
            && caller.allows(Action::Read, &Scope::env(project, &e.slug))
        {
            let has = if e.protected { format!("{} approval{}", e.approvals, if e.approvals == 1 { "" } else { "s" }) } else { "no protection".into() };
            let detail = format!("roll secrets' policy keeps production protected with at least {n} approval{}; it has {has}", if n == 1 { "" } else { "s" });
            out.push(Finding { issue: Issue::OffPolicy, environment: e.slug.clone(), path: "/".into(), key: String::new(), detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
        }
        if floors.leaks_rotate == Some(crate::leaks::LeakRotate::Managed) && self.leak_rotate(project)? != crate::leaks::LeakRotate::Managed && caller.allows(Action::Read, &Scope::whole(project)) {
            let detail = "roll secrets' policy keeps leaks.rotate managed; it's off, so a leaked managed key isn't rotated".to_string();
            out.push(Finding { issue: Issue::OffPolicy, environment: String::new(), path: "/".into(), key: String::new(), detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
        }
        if floors.no_breakglass && caller.allows(Action::Read, &Scope::whole(project)) && !self.breakglass(project)?.is_empty() {
            let detail = "roll secrets' policy allows no break glass; this project's breakglass list names someone (it's refused at the hook either way)".to_string();
            out.push(Finding { issue: Issue::OffPolicy, environment: String::new(), path: "/".into(), key: String::new(), detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
        }
        let syncs: Vec<(String, String, String, String, String)> = self.db.read(|c| {
            c.query("SELECT e.slug, s.path, s.id, s.kind, s.target FROM syncs s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL WHERE s.project_id = ? ORDER BY s.id", [project], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
        })?;
        for (env, path, id, kind, target) in syncs {
            if !caller.allows(Action::Read, &Scope::at(project, &env, &path)) {
                continue;
            }
            let Ok(t) = self.syncs.get(&kind) else { continue };
            if let Some(kinds) = floors.sync_kinds.as_ref().filter(|ks| !t.internal() && !ks.contains(&kind)) {
                let allowed = if kinds.is_empty() { "none".to_string() } else { kinds.join(", ") };
                let detail = format!("{kind} sync: roll secrets' policy allows only these sync kinds ({allowed})");
                out.push(Finding { issue: Issue::OffPolicy, environment: env.clone(), path: path.clone(), key: id.clone(), detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
            }
            let target: serde_json::Value = serde_json::from_str(&target).unwrap_or_default();
            if let (true, Some(instead)) = (floors.no_stored_cloud_keys, t.stored_cloud_key(&target)) {
                let keys = t.credentials(&target).join(", ");
                let detail = format!("{kind} sync signs in with a cloud key stored in roll ({keys}), which roll secrets' policy rules out: {instead}, and delete the key (\"Syncing without a cloud key\")");
                out.push(Finding { issue: Issue::OffPolicy, environment: env, path, key: id, detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
            }
        }
        Ok(out)
    }

    /// [`Issue::PublicRepoNoLeakRotation`]: each repository the project stands for that anyone may
    /// read, while its `leaks.rotate` is `off` (under a policy that keeps it managed, `off_policy`
    /// already says so). For whoever reads the whole project, as `leaks.rotate`'s own finding.
    fn public_repos_unrotated(&self, project: &str, caller: &Caller, floors: &crate::guardrails::Guardrails) -> Result<Vec<Finding>> {
        let Some(code) = self.code_refs.get() else { return Ok(vec![]) };
        if floors.leaks_rotate == Some(crate::leaks::LeakRotate::Managed) || !caller.allows(Action::Read, &Scope::whole(project)) || self.leak_rotate(project)? == crate::leaks::LeakRotate::Managed {
            return Ok(vec![]);
        }
        let repos: BTreeSet<String> = self.workspace.get(roll_workspace::Scope::All, project).map(|p| p.resources.into_iter().filter(|r| r.kind == roll_workspace::Kind::Repo).map(|r| r.r#ref).collect()).unwrap_or_default();
        let mut out = vec![];
        for repo in repos.into_iter().filter(|r| self.counts_for_repo(project, r)) {
            let Some(at) = code.public(&repo) else { continue };
            let detail = format!("{repo} is public on {at}, and leaks.rotate is off: a value pushed there is world-readable at once, and roll only reports it. Rotate leaked managed keys at once: `roll secrets leaks managed`, or the dashboard's Leaked keys setting");
            out.push(Finding { issue: Issue::PublicRepoNoLeakRotation, environment: String::new(), path: "/".into(), key: repo, detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
        }
        Ok(out)
    }

    /// What reaches an unprotected `production`, as a finding's detail: members by role (owners and
    /// admins everywhere, developers who name it), and the checks and sandboxes that read it in the
    /// last 90 days (its audit log: what can be told without reading any repository).
    fn production_reach(&self, project: &str, now: i64) -> Result<String> {
        use roll_auth::roles::Role;
        let mut by_role: [(Role, &str, BTreeSet<String>); 3] = [(Role::Owner, "owners", BTreeSet::new()), (Role::Admin, "admins", BTreeSet::new()), (Role::Developer, "developers who name it", BTreeSet::new())];
        for m in self.workspace.members(roll_workspace::Scope::All, project, false).unwrap_or_default() {
            let names_it = m.environments.as_ref().is_some_and(|l| l.iter().any(|e| roll_auth::scope::env_covers(e, crate::PRODUCTION)));
            if m.inactive || (m.role == Role::Developer && !names_it) {
                continue;
            }
            if let Some((_, _, set)) = by_role.iter_mut().find(|(r, ..)| *r == m.role) {
                set.insert(m.handle);
            }
        }
        let rows: Vec<(String, String)> = self.db.read(|c| {
            c.query(
                "SELECT actor, summary FROM audit WHERE project_id = ? AND env = ? AND action = 'secrets.resolve' AND at >= ? ORDER BY id DESC LIMIT 2000",
                params![project, crate::PRODUCTION, now - UNREAD_DAYS * 86_400_000],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })?;
        let (mut checks, mut sandboxes) = (BTreeSet::new(), BTreeSet::new());
        for (actor, summary) in rows {
            if let Some(check) = actor.strip_prefix("check:") {
                checks.insert(check.to_string());
            } else if let Some(rest) = summary.split(" for sandbox:").nth(1) {
                sandboxes.insert(rest.split(' ').next().unwrap_or_default().to_string());
            }
        }
        let mut reach: Vec<String> = by_role.iter().filter(|(.., s)| !s.is_empty()).map(|(_, name, s)| format!("{name} {}", some(s))).collect();
        if !checks.is_empty() {
            reach.push(format!("checks {}", some(&checks)));
        }
        if !sandboxes.is_empty() {
            reach.push(format!("sandboxes {}", some(&sandboxes)));
        }
        let reach = if reach.is_empty() { String::new() } else { format!("; these reach it: {}", reach.join("; ")) };
        Ok(format!("production isn't protected: any check or sandbox may read it, untrusted previews too, and no change there needs approval{reach}"))
    }
}

/// 2027-03-31 (UTC).
impl Secrets {
    /// [`Issue::BackupLeft`]: one finding per person who took backups carrying registrations' keys
    /// in the project's history and may no longer back it up, as they are now.
    fn backups_left(&self, project: &str, now: i64) -> Result<Vec<Finding>> {
        let since = now - crate::backup::taken_days(self.history_days(project)?) * 86_400_000;
        let mut by: BTreeMap<String, (i64, BTreeSet<String>)> = BTreeMap::new();
        for t in self.backups_taken(project, since, false)?.into_iter().filter(|t| !t.registrations.is_empty()) {
            if let Some(user) = self.reader_person(&t.actor) {
                let e = by.entry(user).or_default();
                e.0 = e.0.max(t.at);
                e.1.extend(t.registrations);
            }
        }
        let mut out = vec![];
        for (user, (last, carried)) in by {
            if self.maker_reaches(&user, &[(Action::Admin, Scope::whole(project)), (Action::Reveal, Scope::whole(project))])? {
                continue;
            }
            let advice: Vec<String> = carried.iter().map(|r| crate::backup::advice(r)).collect();
            let detail = format!("took a backup on {} and may no longer back the project up: {}", chrono_day(last), advice.join("; "));
            out.push(Finding { issue: Issue::BackupLeft, environment: String::new(), path: "/".into(), key: user, detail, owner: None, decoy: None, leak: None, dismissed: None, version: None });
        }
        Ok(out)
    }
}

pub(crate) fn chrono_day(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// The secrets-last-read migration: each key's `last_read_at` from the reads the audit log holds
/// for its own folder over the last [`UNREAD_DAYS`], as health counted them before the column.
pub(crate) fn backfill_last_read(c: &code_sql::Conn<'_>) -> code_sql::Result<()> {
    let since = code_sql::now_ms() - UNREAD_DAYS * 86_400_000;
    let reads: Vec<(String, String, String, String, i64)> = c.query(
        "SELECT project_id, env, path, keys, MAX(at) FROM audit WHERE at >= ? AND env IS NOT NULL AND path IS NOT NULL
         AND action IN ('secrets.reveal', 'secrets.export', 'secrets.resolve', 'secrets.revalidate', 'secrets.totp', 'sync.push') GROUP BY project_id, env, path, keys",
        [since],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    let mut last: HashMap<(String, String, String, String), i64> = HashMap::new();
    for (project, env, path, keys, at) in reads {
        for k in from_json::<Vec<String>>(&keys) {
            let e = last.entry((project.clone(), env.clone(), path.clone(), k)).or_default();
            *e = (*e).max(at);
        }
    }
    for ((project, env, path, key), at) in last {
        c.execute(
            "UPDATE secrets SET last_read_at = ? WHERE project_id = ? AND path = ? AND key = ? AND env_id IN (SELECT id FROM environments WHERE project_id = ? AND slug = ?) AND (last_read_at IS NULL OR last_read_at < ?)",
            params![at, project, path, key, project, env, at],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn days_are_civil_dates() {
        assert_eq!(super::chrono_day(0), "1970-01-01");
        assert_eq!(super::chrono_day(1_869_609_600_000), "2029-03-31");
        assert_eq!(super::chrono_day(951_782_400_000), "2000-02-29");
    }
}

