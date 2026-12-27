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
    /// The own password of a resource at home in the project (a Redis or NoSQL database's, a
    /// Postgres branch's) was found somewhere public, through a live link of a project that has it
    /// no more, or that never was its home. Resetting it ends this. `resource` says which; `key` is
    /// its id, `environment` and `path` empty. Which project's link it was, and where the password
    /// was found, is never said. A resource at home nowhere is on the list of roll's admins
    /// ([`Secrets::all_health`]).
    ResourceLeaked,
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
    /// An encryption key's too (`key` its name, `environment` and `path` empty): it's tried again
    /// after a backoff, the time `detail` gives.
    RotationFailing,
    /// A link to another product's resource (a database, a bucket) whose writer may no longer do
    /// what it hands out there (they left, were narrowed, or their token ended): it reads and
    /// issues nothing, and its managed credential isn't rotated, until someone who may links it
    /// again. `detail` names who wrote it and what it asks.
    LinkLapsed,
    /// A managed key whose login still opens a resource that is another project's now, and that
    /// the move didn't end: made before roll kept where a resource was at home (moves.rs). Only
    /// for roll's admins, who end it (`POST …/secrets/{key}/end`) or dismiss this.
    LoginLeft,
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
    /// Something that acts later whose maker is the operator account (a sync, a workload identity,
    /// a folder share, a secret request or share link, a gateway, an ACME binding, a placeholder,
    /// an audit sink, a registration a link acts through, a backup schedule, an approval notices'
    /// URL, a host binding): made from an admin's session before makers were people, or with the
    /// deployment's token, so it would act after they're demoted or can't sign in. Re-saving it
    /// from a person's session binds it to them; where `adopt` is set a standing admin adopts it
    /// (`POST …/adopt`). `key` is its id (a project-wide one's `environment` is empty, its `path`
    /// `/`; an approval notices' URL's is its environment, a host binding's its key's id).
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
    /// An enabled GitHub Actions or GitLab CI identity whose subject names one repository but
    /// takes any of its refs (a wildcard after the repository, and no claim rule pinning a ref,
    /// workflow or environment: [`roll_oidc::any_ref`]): a job on any branch anyone who may push
    /// there makes logs in. One wider than a repository is `identity_refused`. A warning, never a
    /// refusal at login. `key` is its id, `environment` and `path` empty, `detail` the claims to pin.
    IdentityAnyRef,
    /// A private TLS CA whose domains name a top-level or public one (`com`, `github.io`,
    /// `internal`), made before a CA refused them (pki.rs `Policy::check`): it can sign a name
    /// under a domain the project doesn't own for whoever trusts it. A warning; it keeps signing.
    /// `key` is the CA's name, `environment` and `path` empty, `detail` the domains: make a CA for
    /// a domain of your own and move to it.
    CaPublicDomain,
    /// A CA whose older key (a renewal kept it while its certificate lasts) doesn't open: a damaged
    /// row, or one a data-key rotation missed. The CA still signs with its current key; that older
    /// key's leaves get no CRL (503) and no OCSP answer from it. A warning. `key` is the CA's name,
    /// `environment` and `path` empty, `detail` which of its keys: renew the CA with a new key
    /// (`POST …/cas/{id}/renew {rekey: true}`) and reissue what the older key signed.
    CaKeyUnopened,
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
            Issue::Leaked | Issue::ResourceLeaked | Issue::DecoyUsed => Level::Critical,
            Issue::Expired | Issue::Missing | Issue::Exposed | Issue::Public | Issue::LinkLapsed | Issue::LoginLeft | Issue::SyncStopped | Issue::SyncHoldsSensitive | Issue::BackupFailing | Issue::SinkFailing | Issue::SyncsFaked => Level::Serious,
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
    /// Whether `acting` ([`crate::access::Grants::acting`]: a person, or a token's grant id) may
    /// read repository `repo` (`owner/name`) now, as a `GET` of it on roll code would be decided
    /// (`agent`: an agent's call, through roll's MCP server). Blocking; never cached.
    fn may_read(&self, acting: &str, agent: bool, repo: &str) -> bool {
        let _ = (acting, agent, repo);
        false
    }
}

/// The most keys one `code` check looks for.
pub const CODE_KEYS_MAX: usize = 500;

/// A finding on the wire carries its issue's [`Level`] too.
#[derive(Clone, Debug, PartialEq)]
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
    /// An `operator_made` registration a standing admin may adopt (`POST …/adopt {kind, id}`,
    /// [`crate::adopt`]): its kind; `key` is its id.
    pub adopt: Option<&'static str>,
    /// A `resource_leaked` finding's resource, whose password is to be reset.
    pub resource: Option<Resource>,
    /// Its own level, where it matters more than its issue does ([`Issue::level`]).
    pub level: Option<Level>,
}

/// A resource of roll's own, as a finding names it.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Resource {
    pub kind: String,
    pub r#ref: String,
    pub name: String,
    /// The branch it's about, when it isn't the main one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Whether its password was found where anyone may read it.
    pub public: bool,
}

impl Serialize for Finding {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut m = s.serialize_map(None)?;
        m.serialize_entry("issue", &self.issue)?;
        m.serialize_entry("level", &self.level.unwrap_or(self.issue.level()))?;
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
        if let Some(a) = self.adopt {
            m.serialize_entry("adopt", a)?;
        }
        if let Some(r) = &self.resource {
            m.serialize_entry("resource", r)?;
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

/// What a caller must be allowed for a finding to be theirs. A project's [`Health`] is worked out
/// once, with every right, and each caller's answer keeps a finding only where every one holds.
#[derive(Clone, Debug)]
pub(crate) enum Need {
    /// Read on a folder (environment, path).
    Folder(String, String),
    /// Read on an environment.
    Env(String),
    /// Read on the whole project.
    Whole,
    /// Admin on the whole project.
    Admin,
    /// Reveal on a folder.
    Reveal(String, String),
    /// May see a value (sensitive: `true`) there ([`Caller::sees`]), and isn't a channel
    /// (reminders).
    Sees(String, String, bool),
    /// Sees which keys are decoys ([`Secrets::sees_decoys`]).
    Decoys,
    /// Doesn't, or isn't sparing them (reminders): a decoy's leak, staleness and disuse, as any key's.
    NotDecoys,
    /// A view of every folder as the operator's is ([`whole_view`]): what a view decided (a
    /// sensitive key a sync's target holds), which [`Secrets::answer`] works out again from any
    /// other caller's own.
    WholeView,
}

/// A finding as [`Health`] keeps it, with what a caller needs to be told of it.
#[derive(Clone)]
pub(crate) struct Raw {
    finding: Finding,
    needs: Vec<Need>,
    /// The detail for a caller who may not reveal the finding's folder.
    unrevealed: Option<String>,
    /// The environments its detail names, between its two halves: each only to a caller who may
    /// know of it, and the finding only while one is.
    also: Option<Also>,
}

/// A detail's first half, the environments it names between with what each needs, and its second half.
type Also = (String, Vec<(String, Need)>, String);

impl Raw {
    fn new(finding: Finding, needs: Vec<Need>) -> Raw {
        Raw { finding, needs, unrevealed: None, also: None }
    }
}

/// A finding with nothing but its issue and where.
pub(crate) fn found(issue: Issue, environment: impl Into<String>, path: impl Into<String>, key: impl Into<String>, detail: impl Into<String>) -> Finding {
    Finding { issue, environment: environment.into(), path: path.into(), key: key.into(), detail: detail.into(), owner: None, decoy: None, leak: None, dismissed: None, version: None, adopt: None, resource: None, level: None }
}

/// Whose `resource` (`postgres prj_…`) is now couldn't be looked up (`e`, for the log).
pub(crate) fn place_unread(resource: &str, e: &dyn std::fmt::Display) -> crate::Error {
    tracing::warn!("which project has {resource} couldn't be looked up: {e}");
    crate::Error::Unread(format!("roll couldn't check just now which project has {resource}"))
}

/// A resource's leaked password, for whoever has it now: never whose link it was, nor where it stood.
fn resource_leaked(leak: crate::leak_alerts::ResourceLeak, name: String) -> Finding {
    let place = if leak.public { "in public" } else { "in a repository" };
    let detail = match leak.branch.as_str() {
        "" => format!("The password of {name} was found {place}. Reset it."),
        b => format!("The password of {name}'s branch {b} was found {place}. Reset it, then dismiss this."),
    };
    let branch = Some(leak.branch).filter(|b| !b.is_empty());
    Finding { resource: Some(Resource { kind: leak.kind, r#ref: leak.r#ref, name, branch, public: leak.public }), ..found(Issue::ResourceLeaked, "", "", leak.key, detail) }
}

/// An `operator_made` finding an admin may adopt as `kind` ([`crate::adopt::KINDS`]).
fn adoptable(kind: &'static str, environment: impl Into<String>, path: impl Into<String>, id: impl Into<String>, detail: impl Into<String>) -> Finding {
    debug_assert!(crate::adopt::kind(kind).is_some(), "{kind}");
    Finding { adopt: Some(kind), ..found(Issue::OperatorMade, environment, path, id, detail) }
}

/// A project's findings as worked out with every right, before any caller's answer.
pub(crate) struct Health {
    raw: Vec<Raw>,
    /// Required keys a folder doesn't set itself but an import or its base supplies there
    /// (environment, path, key): missing for a caller who may not read through to them.
    supplied: Vec<(String, String, String)>,
    dismissed: crate::dismissals::Dismissed,
    owners: Vec<crate::required::Required>,
    /// Each standard environment's position, for the order.
    position: HashMap<String, i64>,
}

impl Health {
    fn size(&self) -> usize {
        self.raw.len() + self.supplied.len() + 1
    }
}

/// What a project's [`Health`] was worked out at: its change number (`projects.seq`) and its audit
/// head. Every write moves the first, and nearly everything else Health reads (reads of values,
/// leaks, dismissals, decoys used, settings) writes an audit row.
type HealthState = (i64, i64);

/// How long a project's Health is reused while its [`HealthState`] stands: what it reads that
/// writes no row of the project (the clock, members, other products' rights and repositories,
/// roll's policy) shows within this.
const HEALTH_TTL: std::time::Duration = std::time::Duration::from_secs(60);

/// The most findings (and supplied keys) the Healths kept on a node hold together. Past it the
/// least recently used go; one project's alone past it isn't kept.
const HEALTH_KEPT_MAX: usize = 200_000;

/// Projects' Health as last worked out on this node (Home asks every project's on each load), each
/// with the [`HealthState`] and the time it was worked out at. Never a caller's answer: each is
/// filtered for its caller after ([`Secrets::answer`]).
#[derive(Default)]
pub(crate) struct HealthCache(std::sync::Mutex<HealthLru>);

#[derive(Default)]
struct HealthLru {
    by_project: HashMap<String, (u64, HealthState, std::time::Instant, Arc<Health>)>,
    by_use: BTreeMap<u64, String>,
    kept: usize,
    next: u64,
}

impl HealthCache {
    fn get(&self, project: &str, state: HealthState) -> Option<Arc<Health>> {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let m = &mut *m;
        let now = m.next;
        let e = m.by_project.get_mut(project).filter(|e| e.1 == state && e.2.elapsed() < HEALTH_TTL)?;
        m.by_use.remove(&e.0);
        e.0 = now;
        m.by_use.insert(now, project.to_string());
        m.next += 1;
        Some(e.3.clone())
    }

    fn put(&self, project: &str, state: HealthState, at: std::time::Instant, h: Arc<Health>) {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(was) = m.by_project.remove(project) {
            m.by_use.remove(&was.0);
            m.kept -= was.3.size();
        }
        if h.size() > HEALTH_KEPT_MAX {
            return;
        }
        let used = m.next;
        m.next += 1;
        m.kept += h.size();
        m.by_use.insert(used, project.to_string());
        m.by_project.insert(project.to_string(), (used, state, at, h));
        while m.kept > HEALTH_KEPT_MAX {
            let Some((_, oldest)) = m.by_use.pop_first() else { break };
            if let Some(e) = m.by_project.remove(&oldest) {
                m.kept -= e.3.size();
            }
        }
    }
}

/// Whether `caller` views every folder as the operator does: every right, nothing untrusted, no
/// rule limited to some keys, no guardrail about secrets.
fn whole_view(caller: &Caller) -> bool {
    caller.grants.everything() && !caller.grants.untrusted() && !caller.grants.limits_keys() && caller.grants.guarded().is_none()
}

/// Asks a caller [`Need`]s about one project, asking whether they see decoys at most once.
struct Asker<'a> {
    secrets: &'a Secrets,
    project: &'a str,
    caller: &'a Caller,
    /// `false`: reminders, whose readers roll doesn't know. A decoy's staleness is listed as any
    /// key's, and no value is said to be another's.
    exempt: bool,
    decoys: std::cell::OnceCell<bool>,
}

impl Asker<'_> {
    fn may(&self, n: &Need) -> bool {
        let (p, c) = (self.project, self.caller);
        let decoys = || *self.decoys.get_or_init(|| self.secrets.sees_decoys(p, c));
        match n {
            Need::Folder(e, at) => c.allows(Action::Read, &Scope::at(p, e, at)),
            Need::Env(e) => c.allows(Action::Read, &Scope::env(p, e)),
            Need::Whole => c.allows(Action::Read, &Scope::whole(p)),
            Need::Admin => c.allows(Action::Admin, &Scope::whole(p)),
            Need::Reveal(e, at) => c.allows(Action::Reveal, &Scope::at(p, e, at)),
            Need::Sees(e, at, sensitive) => self.exempt && (!sensitive || c.runtime) && c.sees(p, e, at, &[]),
            Need::Decoys => decoys(),
            Need::NotDecoys => !self.exempt || !decoys(),
            Need::WholeView => whole_view(c),
        }
    }

    /// `r` as the caller is told of it, if they are.
    fn told(&self, r: &Raw) -> Option<Finding> {
        if !r.needs.iter().all(|n| self.may(n)) {
            return None;
        }
        let mut f = r.finding.clone();
        if let Some(d) = &r.unrevealed
            && !self.may(&Need::Reveal(f.environment.clone(), f.path.clone()))
        {
            f.detail = d.clone();
        }
        if let Some((before, others, after)) = &r.also {
            let named: BTreeSet<&str> = others.iter().filter(|(_, n)| self.may(n)).map(|(e, _)| e.as_str()).collect();
            if named.is_empty() {
                return None;
            }
            f.detail = format!("{before}{}{after}", named.into_iter().collect::<Vec<_>>().join(", "));
        }
        Some(f)
    }
}

impl Secrets {
    /// Where roll code's search comes from (rolld, once roll code is open).
    pub fn set_code_refs(&self, refs: Arc<dyn CodeRefs>) {
        let _ = self.code_refs.set(refs);
    }

    /// Every project's findings the caller may read (`GET /v1/secrets/findings`), projects with
    /// none left out: what Home and `roll secrets health --all` show. Each project's [`Health`]
    /// comes from this node's cache while its [`HealthState`] stands. For roll's admins, resources
    /// at home nowhere whose password leaked come first, with no project.
    pub fn all_health(&self, caller: &Caller) -> Result<Vec<ProjectFindings>> {
        let mut homeless = vec![];
        for (home, leak) in self.leaked_resources()? {
            match home {
                // It may have no secrets yet: then it isn't among the states below.
                Some(p) if caller.allows(Action::Read, &Scope::whole(&p)) => {
                    let _ = self.project(&p);
                }
                Some(_) => {}
                None if caller.grants.everything() => homeless.push(leak),
                None => {}
            }
        }
        let mut left: HashMap<String, Vec<Finding>> = HashMap::new();
        if whole_view(caller) {
            self.logins_left(caller.grants.project())?.into_iter().for_each(|(p, f)| left.entry(p).or_default().push(f));
        }
        let states = self.health_states(caller.grants.project())?;
        let mut out = vec![];
        for (project, state) in states {
            if !caller.allows(Action::Read, &Scope::project(&project)) {
                continue;
            }
            let findings = match self.health_of(&project, Some(state)).and_then(|h| self.answer(&project, &h, left.remove(&project).unwrap_or_default(), caller, true)) {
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
        let mut findings = vec![];
        for leak in homeless {
            // One the product doesn't know is deleted: nothing opens with its password. One a
            // project's own `leaked` finding is about is theirs to reset.
            if let Some(name) = self.links.get(&leak.kind).ok().and_then(|p| p.name(&leak.r#ref))
                && !self.answered_for(&leak)?
            {
                findings.push(resource_leaked(leak, name));
            }
        }
        if !findings.is_empty() {
            out.insert(0, ProjectFindings { project: String::new(), project_name: String::new(), findings });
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
        let health = if !exempt {
            // Reminders (daily): worked out now, whatever this node kept.
            Arc::new(self.work_out_health(project, false)?)
        } else if code && self.code_refs.get().is_some() {
            // Whether a name appears in a repository says something about its contents: only for
            // a caller who may read every one of them.
            // Never naming it: that would tell a caller who can't see the canvas that it's there.
            if self.canvas_repos(project).iter().any(|r| !self.reads_code(caller, project, r)) {
                return Err(crate::Error::Forbidden("checking the code needs read on every repository on this project's canvas, and you can't read one of them".into()));
            }
            Arc::new(self.work_out_health(project, true)?)
        } else {
            let state = self.health_states(Some(project))?.into_iter().next().map(|(_, s)| s);
            self.health_of(project, state)?
        };
        // Not in a reminder: a channel's readers aren't roll's admins.
        let left = if whole_view(caller) && exempt { self.logins_left(Some(project))?.into_iter().map(|(_, f)| f).collect() } else { vec![] };
        self.answer(project, &health, left, caller, exempt)
    }

    /// Each project's [`HealthState`], `only` that one's.
    fn health_states(&self, only: Option<&str>) -> Result<Vec<(String, HealthState)>> {
        const SQL: &str = "SELECT p.project_id, p.seq, COALESCE(h.seq, 0) FROM projects p LEFT JOIN audit_heads h ON h.project_id = p.project_id";
        let row = |r: &code_sql::Row<'_>| Ok((r.get(0)?, (r.get(1)?, r.get(2)?)));
        Ok(self.db.read(|c| match only {
            Some(p) => c.query(&format!("{SQL} WHERE p.project_id = ?"), [p], row),
            None => c.query(&format!("{SQL} ORDER BY p.project_id"), (), row),
        })?)
    }

    /// The project's [`Health`]: the cache's while `state` (read before) stands, else worked out
    /// now and kept.
    fn health_of(&self, project: &str, state: Option<HealthState>) -> Result<Arc<Health>> {
        let Some(state) = state else { return Ok(Arc::new(self.work_out_health(project, false)?)) };
        if let Some(h) = self.health_cache.get(project, state) {
            return Ok(h);
        }
        let at = std::time::Instant::now();
        let h = Arc::new(self.work_out_health(project, false)?);
        self.health_cache.put(project, state, at, h.clone());
        Ok(h)
    }

    /// Whether `caller` may read repository `repo` on `project`'s canvas: a rule of their grant
    /// about it (a token's code rule, the operator), or roll code's read of it as the gate and
    /// roll code would decide it for whoever acts ([`CodeRefs::may_read`]). Never a person's
    /// session rules alone: roll code isn't a member product, so they hold nothing for it.
    fn reads_code(&self, caller: &Caller, project: &str, repo: &str) -> bool {
        caller.grants.reads_code(project, repo) || caller.grants.acting().zip(self.code_refs.get()).is_some_and(|(acting, refs)| refs.may_read(&acting, caller.through_mcp_server(), repo))
    }

    /// The repositories on the project's canvas.
    fn canvas_repos(&self, project: &str) -> Vec<String> {
        self.workspace.get(roll_workspace::Scope::All, project).map(|p| p.resources.into_iter().filter(|r| r.kind == roll_workspace::Kind::Repo).map(|r| r.r#ref).collect()).unwrap_or_default()
    }

    /// `h` as `caller` is told of it, worst first: what they may read of it, and what views decide
    /// worked out from their own view where it isn't the operator's. `left`: more findings, theirs
    /// to see and read now.
    fn answer(&self, project: &str, h: &Health, left: Vec<Finding>, caller: &Caller, exempt: bool) -> Result<Vec<Finding>> {
        let asker = Asker { secrets: self, project, caller, exempt, decoys: Default::default() };
        let mut out: Vec<Finding> = h.raw.iter().filter_map(|r| asker.told(r)).chain(left).collect();
        if !whole_view(caller) {
            // A required key is there for them only if their own view reaches it.
            let mut views: HashMap<(&str, &str), HashSet<String>> = HashMap::new();
            for (env, path, key) in &h.supplied {
                if !caller.allows(Action::Read, &Scope::at(project, env, path)) {
                    continue;
                }
                let seen = match views.entry((env.as_str(), path.as_str())) {
                    std::collections::hash_map::Entry::Occupied(o) => o.into_mut(),
                    std::collections::hash_map::Entry::Vacant(v) => v.insert(self.view(project, env, path, caller, true, Action::Read)?.into_iter().map(|e| e.row.key).collect()),
                };
                if !seen.contains(key) {
                    out.push(found(Issue::Missing, env, path, key, "required"));
                }
            }
            out.extend(self.held_sensitive(project, caller)?);
        }
        // Read now, not kept with the rest: a reset at the product writes nothing of the project.
        if caller.allows(Action::Read, &Scope::whole(project)) {
            let here = self.leaked_at_home(project)?;
            // Their dismissals too: a restore carries one on to the resource's next generation.
            let dismissed = if here.is_empty() { Default::default() } else { self.db.read(|c| crate::dismissals::of(c, project))? };
            out.extend(here.into_iter().map(|(leak, name)| {
                let id = (Issue::ResourceLeaked.as_str(), String::new(), String::new(), leak.key.clone());
                let dismissed = dismissed.get(&id).filter(|(mark, _)| *mark == leak.mark).map(|(_, d)| d.clone());
                Finding { dismissed, ..resource_leaked(leak, name) }
            }));
        }
        for f in out.iter_mut().filter(|f| !matches!(f.issue, Issue::Leaked | Issue::ResourceLeaked)) {
            f.dismissed = h.dismissed.get(&(f.issue.as_str(), f.environment.clone(), f.path.clone(), f.key.clone())).map(|(_, d)| d.clone());
        }
        // Who to ask: the required key's owner, its folder's rule first, else the key's anywhere.
        for f in &mut out {
            f.owner = h.owners.iter().find(|r| r.key == f.key && r.path == f.path).or_else(|| h.owners.iter().find(|r| r.key == f.key)).and_then(|r| r.owner.clone());
        }
        out.sort_by(|a, b| (a.issue, h.position.get(&a.environment), &a.path, &a.key).cmp(&(b.issue, h.position.get(&b.environment), &b.path, &b.key)));
        Ok(out)
    }

    /// The project `kind ref` is at home in, if any.
    pub(crate) fn home_of(&self, kind: &str, r#ref: &str) -> Result<Option<String>> {
        let Ok(kind) = roll_workspace::Kind::parse(kind) else { return Ok(None) };
        self.workspace.home_of(kind, r#ref).map_err(|e| place_unread(&format!("{} {ref}", kind.as_str()), &e))
    }

    /// Resources whose own password leaked and wasn't reset since, each with its home now. One whose
    /// home can't be read is left out until it can: whoever asks may have nothing to do with it, and
    /// neither fails for it nor hears its name.
    fn leaked_resources(&self) -> Result<Vec<(Option<String>, crate::leak_alerts::ResourceLeak)>> {
        let open = self.db.read(crate::leak_alerts::open_resources)?;
        let at_home = |l: crate::leak_alerts::ResourceLeak| match self.home_of(&l.kind, &l.r#ref) {
            Ok(home) => Some((home, l)),
            Err(e) => {
                tracing::warn!(kind = %l.kind, "a leaked resource's home can't be read, so nobody is told of it now: {e}");
                None
            }
        };
        Ok(open.into_iter().filter_map(at_home).collect())
    }

    /// Those at home in `project`, with their names. Not one a key of its own holds too: that
    /// key's `leaked` finding says it.
    pub(crate) fn leaked_at_home(&self, project: &str) -> Result<Vec<(crate::leak_alerts::ResourceLeak, String)>> {
        let here: Vec<_> = self.leaked_resources()?.into_iter().filter(|(home, _)| home.as_deref() == Some(project)).map(|(_, l)| l).collect();
        if here.is_empty() {
            return Ok(vec![]);
        }
        let own: HashSet<String> = self.db.read(|c| crate::leak_alerts::open(c, project))?.into_iter().map(|a| a.mark).collect();
        Ok(here
            .into_iter()
            .filter(|l| !own.contains(&l.mark))
            .map(|l| {
                let name = self.links.get(&l.kind).ok().and_then(|p| p.name(&l.r#ref)).unwrap_or_else(|| l.r#ref.clone());
                (l, name)
            })
            .collect())
    }

    /// Whether a project that still has `leak`'s resource (at home nowhere) says it leaked, on a
    /// key of its own.
    fn answered_for(&self, leak: &crate::leak_alerts::ResourceLeak) -> Result<bool> {
        let holders: Vec<String> = self.db.read(|c| c.query("SELECT DISTINCT project_id FROM leak_alerts WHERE mark = ?", [&leak.mark], |r| r.get(0)))?;
        for p in holders {
            if self.resets(&p, &leak.kind, &leak.r#ref)? && self.db.read(|c| crate::leak_alerts::open(c, &p))?.iter().any(|a| a.mark == leak.mark) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether a leaked value's `mark` is of a live link's resource whose password isn't reset from
    /// `project` any more.
    pub(crate) fn went_elsewhere(&self, project: &str, mark: &str) -> Result<bool> {
        crate::leak_alerts::live_mark(mark).map_or(Ok(false), |(kind, r#ref, _)| Ok(!self.resets(project, kind, r#ref)?))
    }

    /// Whether roll resets the password of `kind ref` for `project` when it leaks there: it has the
    /// resource, and no other project is its home. A project that's gone has nothing.
    fn resets(&self, project: &str, kind: &str, r#ref: &str) -> Result<bool> {
        let has = self.members(project).is_ok_and(|m| m.contains(&(kind.to_string(), r#ref.to_string())));
        Ok(has && self.home_of(kind, r#ref)?.is_none_or(|home| home == project))
    }

    /// Keys made sensitive after a sync pushed them: still at its target. As `caller` views the folders.
    fn held_sensitive(&self, project: &str, caller: &Caller) -> Result<Vec<Finding>> {
        let mut out = vec![];
        for s in self.sensitive_at_targets(project, caller)? {
            for (key, name) in &s.held {
                let detail = format!("{key} is sensitive, but {} sync {} pushed it before and the target still holds it as {name}: roll never pushes or deletes it now; delete {name} there, and rotate {key} if its value matters", s.kind, s.sync);
                out.push(found(Issue::SyncHoldsSensitive, s.environment.clone(), s.path.clone(), s.sync.clone(), detail));
            }
        }
        Ok(out)
    }

    /// Every finding in the project's standard environments, with what a caller needs to be told
    /// of each: no caller's answer ([`Self::answer`] makes those). With `code`, `unreferenced` too.
    fn work_out_health(&self, project: &str, code: bool) -> Result<Health> {
        let all = Caller::operator();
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
        let folder = |env: &str, path: &str| Need::Folder(env.to_string(), path.to_string());
        // Decoys: their use for the admins, and no staleness or disuse for them (nobody should
        // read one); everyone else hears of a decoy as of any key.
        let used = self.used_decoys(project)?;
        let decoys: HashSet<(String, String, String)> = self.live_decoys(project)?;
        let spared = |is: bool| if is { vec![Need::NotDecoys] } else { vec![] };
        // Plain keys (configuration, `names::PLAIN`) are never exposed, weak or in the browser.
        let config = |tags: &str| crate::names::plain(&from_json::<Vec<String>>(tags));
        // Stored values of unprotected environments, by fingerprint: where a protected one's also is.
        // (environment, folder, sensitive) of each: access is checked where the copy actually is.
        let sensitive = |tags: &str| crate::names::sensitive(&from_json::<Vec<String>>(tags));
        let mut unprotected: HashMap<&str, BTreeSet<(&str, &str, bool)>> = HashMap::new();
        for (env_id, at, _, fp, link, refs, .., tags, _, _) in &rows {
            if let Some(e) = slug.get(env_id.as_str())
                && !e.protected
                && !config(tags)
                && link.is_none()
                && refs.as_deref().is_none_or(|r| r == "[]")
                && *fp != empty
            {
                unprotected.entry(fp.as_str()).or_default().insert((e.slug.as_str(), at.as_str(), sensitive(tags)));
            }
        }
        let mut out: Vec<Raw> = vec![];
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
            out.push(Raw::new(Finding { decoy: Some(d.decoy), ..found(Issue::DecoyUsed, env, d.path, d.key, detail) }, vec![Need::Decoys]));
        }
        // Leaks whose value is still the key's (leak_alerts.rs), each with what to do.
        let (alerts, dismissed) = self.db.read(|c| Ok::<_, crate::Error>((crate::leak_alerts::open(c, project)?, crate::dismissals::of(c, project)?)))?;
        for mut a in alerts {
            let Some(e) = slug.get(a.env_id.as_str()) else { continue };
            // A live link's resource that went elsewhere: its password is reset there.
            let gone = self.went_elsewhere(project, &a.mark)?;
            a.leak.rotatable &= !gone;
            // A live decoy found somewhere is doing its job: nobody who sees decoys should rotate it
            // (its `secret.leaked` row stays, so a token's view is a normal key's).
            let mut needs = spared(decoys.contains(&(a.env_id.clone(), a.path.clone(), a.key.clone())));
            needs.push(folder(&e.slug, &a.path));
            let day = chrono_day(a.leak.first_at);
            let detail = if gone {
                format!("found in {} on {day}: what {} links belongs to this project no more, and whoever has it now was told to reset its password; unlink {}, and remove the value from there", a.leak.found, a.key, a.key)
            } else if a.leak.rotatable {
                format!("found in {} on {day}: rotate it (roll secrets rotate {}), then remove it from there", a.leak.found, a.key)
            } else {
                format!("found in {} on {day}: revoke it where it was issued, set a new value (roll secrets set {}), and remove it from there; this clears when the value changes", a.leak.found, a.key)
            };
            let id = (Issue::Leaked.as_str(), e.slug.clone(), a.path.clone(), a.key.clone());
            let dismissal = dismissed.get(&id).filter(|(mark, _)| *mark == a.mark).map(|(_, d)| d.clone());
            out.push(Raw::new(Finding { leak: Some(a.leak), dismissed: dismissal, ..found(Issue::Leaked, e.slug.clone(), a.path, a.key, detail) }, needs));
        }
        if let Some(e) = envs.iter().find(|e| e.slug == crate::PRODUCTION && !e.protected) {
            let detail = self.production_reach(project, now)?;
            out.push(Raw::new(found(Issue::ProductionUnprotected, e.slug.clone(), "/", "", detail), vec![Need::Env(e.slug.clone())]));
        }
        out.extend(self.backups_left(project, now)?.into_iter().map(|f| Raw::new(f, vec![Need::Admin])));
        // How far the project is from roll secrets' policy.
        let floors = self.floors()?;
        out.extend(self.off_policy_raw(project, &floors, &envs)?);
        out.extend(self.public_repos_unrotated(project, &floors)?.into_iter().map(|f| Raw::new(f, vec![Need::Whole])));
        for name in self.kubernetes_unscoped(project)? {
            let detail = "registered before namespace allowlists: a link to it may name any namespace and make cluster-wide roles; set the namespaces it allows";
            out.push(Raw::new(found(Issue::KubernetesUnscoped, "", "", name, detail), vec![]));
        }
        let mut have: HashSet<(String, String, String)> = HashSet::new();
        for (env_id, path, key, fp, link, refs, updated_at, expires_at, weak, public, tags, version, last_read_at) in &rows {
            let Some(e) = slug.get(env_id.as_str()) else { continue };
            let config = config(tags);
            have.insert((e.slug.clone(), path.clone(), key.clone()));
            let raw = |issue: Issue, detail: String, more: Vec<Need>| {
                let mut needs = vec![folder(&e.slug, path)];
                needs.extend(more);
                Raw::new(Finding { version: Some(*version), ..found(issue, e.slug.clone(), path.clone(), key.clone(), detail) }, needs)
            };
            let day = |ms: i64| chrono_day(ms);
            if let Some(t) = expires_at {
                if *t <= now {
                    out.push(raw(Issue::Expired, format!("expired {}", day(*t)), vec![]));
                } else if *t < now + EXPIRING_DAYS * 86_400_000 {
                    out.push(raw(Issue::Expiring, format!("expires {}", day(*t)), vec![]));
                }
            }
            if let Some(w) = weak
                && !config
            {
                out.push(raw(Issue::Weak, w.clone(), vec![Need::Reveal(e.slug.clone(), path.clone())]));
            }
            // Judged at write by the value; a link's secret field (or an older row's name) here, and
            // only for a name a framework sends to browsers.
            let linked = || link.as_deref().and_then(|l| serde_json::from_str::<crate::Link>(l).ok());
            let judged = || crate::strength::browser_exposure(key, None, self.secret_field(linked().as_ref()).as_deref());
            if let Some(p) = public.clone().or_else(|| crate::strength::browser_named(key).then(judged).flatten()).filter(|_| !config) {
                // What kind of credential it is comes from the value: only for whoever may reveal it.
                let without = crate::strength::public_without_reveal(&p);
                out.push(Raw { unrevealed: Some(without), ..raw(Issue::Public, p, vec![]) });
            }
            if e.protected
                && !config
                && link.is_none()
                && refs.as_deref().is_none_or(|r| r == "[]")
                && *fp != empty
                && let Some(others) = unprotected.get(fp.as_str())
            {
                let others = others.iter().map(|(o, at, s)| (o.to_string(), Need::Sees(o.to_string(), at.to_string(), *s))).collect();
                let sees = Need::Sees(e.slug.clone(), path.clone(), sensitive(tags));
                out.push(Raw { also: Some(("also in ".into(), others, String::new())), ..raw(Issue::Exposed, String::new(), vec![sees]) });
            }
            let decoy = decoys.contains(&(env_id.clone(), path.clone(), key.clone()));
            let changes_alone = link.as_deref().is_none_or(|l| l.contains("\"mode\":\"managed\""));
            if let Some(d) = e.max_age_days
                && changes_alone
                && now - updated_at > d * 86_400_000
            {
                out.push(raw(Issue::Stale, format!("unchanged for over {d} days"), spared(decoy)));
            }
            let unread = |since: i64| now - since > UNREAD_DAYS * 86_400_000;
            if unread(*updated_at) && last_read_at.is_none_or(unread) {
                out.push(raw(Issue::Unread, format!("not read in {UNREAD_DAYS} days"), spared(decoy)));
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
                let others: Vec<(String, Need)> = others.iter().map(|(o, at)| (o.to_string(), folder(o, at))).collect();
                for (env, (path, key, _)) in protected {
                    let name = names.get(r).map_or(r.as_str(), String::as_str);
                    let mut raw = Raw::new(found(Issue::Exposed, *env, *path, *key, ""), vec![folder(env, path)]);
                    raw.also = Some((format!("public certificate {name}'s private key is also linked into "), others.clone(), format!(": {env}'s key is readable there (give it a public certificate of its own)")));
                    out.push(raw);
                }
            }
        }
        // Bindings from before a placement was required.
        let unplaced: Vec<(String, String, String, String)> = self.db.read(|c| c.query("SELECT s.env_id, s.path, s.key, h.binding FROM key_hosts h JOIN secrets s ON s.id = h.secret_id WHERE h.project_id = ? ORDER BY s.path, s.key", [project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))))?;
        for (env_id, path, key, binding) in unplaced {
            let Some(e) = slug.get(env_id.as_str()) else { continue };
            let placed = serde_json::from_str::<crate::placeholders::Hosts>(&binding).map_or(true, |b| b.placed());
            if !placed {
                let detail = format!("a placeholder for {key} may ride in any header, one its host might echo, and an untrusted consumer's doesn't swap: bind it again with a header (Authorization: Bearer {{}}) or a query parameter");
                out.push(Raw::new(found(Issue::Unplaced, e.slug.clone(), path.clone(), key, detail), vec![folder(&e.slug, &path)]));
            }
        }
        // Required keys a standard environment doesn't define (its imports and base included): each
        // reported only in environments the caller may read. One view per folder, however many
        // keys it requires; a key an import supplies is worked out again for a caller who may not
        // read through to it.
        let required = self.db.read(|c| crate::required::of(c, project))?;
        let mut views: HashMap<(&str, &str), HashSet<String>> = HashMap::new();
        let mut supplied = vec![];
        for r in &required {
            for e in &envs {
                if have.contains(&(e.slug.clone(), r.path.clone(), r.key.clone())) {
                    continue;
                }
                let seen = match views.entry((e.slug.as_str(), r.path.as_str())) {
                    std::collections::hash_map::Entry::Occupied(o) => o.into_mut(),
                    std::collections::hash_map::Entry::Vacant(v) => v.insert(self.view(project, &e.slug, &r.path, &all, true, Action::Read)?.into_iter().map(|x| x.row.key).collect()),
                };
                if seen.contains(&r.key) {
                    supplied.push((e.slug.clone(), r.path.clone(), r.key.clone()));
                } else {
                    out.push(Raw::new(found(Issue::Missing, e.slug.clone(), r.path.clone(), r.key.clone(), "required"), vec![folder(&e.slug, &r.path)]));
                }
            }
        }
        if code && let Some(refs) = self.code_refs.get() {
            let repos = self.canvas_repos(project);
            let keys: Vec<String> = have.iter().map(|(_, _, k)| k.clone()).collect::<BTreeSet<_>>().into_iter().take(CODE_KEYS_MAX).collect();
            // Every repository answers, or nothing is said: an unsearchable one might read them all.
            let found_in: Option<Vec<BTreeSet<String>>> = if repos.is_empty() { None } else { repos.iter().map(|r| refs.referenced(r, &keys)).collect() };
            if let Some(found_in) = found_in {
                let read: BTreeSet<&String> = found_in.iter().flatten().collect();
                let unread_by_code: BTreeSet<&String> = keys.iter().filter(|k| !read.contains(k)).collect();
                for (env_id, path, key, ..) in &rows {
                    let Some(e) = slug.get(env_id.as_str()) else { continue };
                    if unread_by_code.contains(key) {
                        out.push(Raw::new(found(Issue::Unreferenced, e.slug.clone(), path.clone(), key.clone(), format!("not in {}", repos.join(", "))), vec![folder(&e.slug, path)]));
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
            out.push(Raw::new(found(Issue::CertificateExpiring, "", ca, names, format!("ends {} (serial {serial}): sign a new CSR", chrono_day(end))), vec![]));
        }
        // SaaS rotators whose own credential ends: after that roll can't issue or revoke their keys.
        for (name, vendor, end) in self.saas_credentials_ending(project, now + EXPIRING_DAYS * 86_400_000)? {
            let (issue, detail) = if end <= now {
                (Issue::Expired, format!("its {vendor} credential expired {}: roll can't issue or revoke its keys", chrono_day(end)))
            } else {
                (Issue::Expiring, format!("its {vendor} credential expires {}: after that roll can't issue or revoke its keys", chrono_day(end)))
            };
            out.push(Raw::new(found(issue, "", "/", name, detail), vec![]));
        }
        // What roll couldn't do for a key: rotate it on schedule, or revoke a credential it issued.
        // The last: its credential is ended and none replaces it by itself, so what reads it is stopped.
        type Failed = Vec<(String, String, String, String, bool)>;
        let (failing, unrevoked): (Failed, Failed) = self.db.read(|c| {
            Ok::<_, crate::Error>((
                // Only a linked key is rotated (an unlinked one's old failure isn't one).
                c.query("SELECT env_id, path, key, rotation_error, link_state FROM secrets WHERE project_id = ? AND owner = '' AND rotation_error IS NOT NULL AND link IS NOT NULL", [project], |r| {
                    let state: Option<serde_json::Value> = r.get::<_, Option<String>>(4)?.and_then(|s| serde_json::from_str(&s).ok());
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, crate::sweep::stopped(state.as_ref())))
                })?,
                // A retired credential's lease names no key: its link's field says what it was.
                c.query(
                    "SELECT env_id, COALESCE(path, '/'), key, link, revoke_error FROM leases WHERE project_id = ? AND revoked_at IS NULL AND revoke_error IS NOT NULL",
                    [project],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?)),
                )?
                .into_iter()
                .map(|(env, path, key, link, why)| {
                    let key = if key.is_empty() { serde_json::from_str::<crate::Link>(&link).map(|l| format!("{} {} ({})", l.kind, l.r#ref, l.field)).unwrap_or_default() } else { key };
                    (env, path, key, why, false)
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
        let mut moved: HashMap<(String, String), bool> = HashMap::new();
        let members = if linked.is_empty() { BTreeSet::new() } else { self.members(project)? };
        for (env_id, path, key, link, by) in linked {
            let Some(e) = slug.get(env_id.as_str()) else { continue };
            let Ok(l) = serde_json::from_str::<crate::Link>(&link) else { continue };
            // One that reads the resource, or issues on it, each time it's read, and may no longer:
            // the resource is another project's now. (A managed one says so once its login ended.)
            if l.mode != crate::Mode::Managed && !members.contains(&(l.kind.clone(), l.r#ref.clone())) {
                let at = (l.kind.clone(), l.r#ref.clone());
                let away = match moved.get(&at) {
                    Some(away) => *away,
                    None => {
                        let away = self.moved_away(project, &l.kind, &l.r#ref)?;
                        moved.insert(at, away);
                        away
                    }
                };
                if away {
                    out.push(Raw::new(found(Issue::LinkLapsed, e.slug.clone(), path.clone(), key, crate::moves::moved(&l)), vec![folder(&e.slug, &path)]));
                    continue;
                }
            }
            if self.links.get(&l.kind).ok().and_then(|p| p.link_asks(&l)).is_none() {
                continue;
            }
            let memo = (by.clone(), link);
            let gone = match lapsed.get(&memo) {
                Some(g) => *g,
                None => {
                    // One that couldn't be looked up isn't called lapsed, and the rest is said.
                    let g = match self.linker_reaches(&by, &l) {
                        Ok(reaches) => !reaches,
                        Err(crate::Error::Unread(_)) => false,
                        Err(e) => return Err(e),
                    };
                    lapsed.insert(memo, g);
                    g
                }
            };
            if gone {
                out.push(Raw::new(found(Issue::LinkLapsed, e.slug.clone(), path.clone(), key, crate::read::lapsed(&by, &l)), vec![folder(&e.slug, &path)]));
            }
        }
        for (issue, rows) in [(Issue::RotationFailing, failing), (Issue::RevokeFailing, unrevoked)] {
            for (env_id, path, key, why, stopped) in rows {
                let Some(e) = slug.get(env_id.as_str()) else { continue };
                let level = stopped.then_some(Level::Serious);
                out.push(Raw::new(Finding { level, ..found(issue, e.slug.clone(), path.clone(), key, why) }, vec![folder(&e.slug, &path)]));
            }
        }
        // A public certificate's revocation the CA hasn't taken (a leak's, or asked by hand): the
        // job keeps asking. On the registration (`key` its name, `environment` empty).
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
            out.push(Raw::new(found(Issue::RevokeFailing, "", "", name, detail), vec![Need::Whole]));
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
            let detail = match kind {
                "sync" => format!("{what} sync made by the operator account: re-save it (make it again) from a person's session to bind it to them"),
                "export" => format!("{env}:{path} shared with project {id} by the operator account: share the folder again from a person's session to bind it to them"),
                "ask" => format!("secret request {id} ({}) made by the operator account: cancel it and ask again from a person's session, so an answer lands only while they may write", from_json::<Vec<String>>(&what).join(", ")),
                "personal" => format!("a personal value of {id} made by the operator account: every admin's session and the operator's token shared it, so nobody reads it any more; whoever it was sets it again from their own session, and the operator's token deletes this one (DELETE …/secrets/{id}?type=personal)"),
                _ => format!("placeholder for {what} taken by the operator account: it swaps whatever its taker's rights; adopt it from your session, or revoke it and resolve again from a person's session or a token"),
            };
            let needs = vec![folder(&env, &path)];
            let f = if kind == "placeholder" { adoptable("placeholder", env, path, id, detail) } else { found(Issue::OperatorMade, env, path, id, detail) };
            out.push(Raw::new(f, needs));
        }
        // Syncs whose maker may no longer push them (their last push said so), and those roll
        // paused itself (a credential changed by someone who may not make the sync, a day of
        // failing) until an admin resumes them.
        let stopped: Vec<(String, String, String, String, String)> = self.db.read(|c| {
            c.query(
                &format!(
                    "SELECT e.slug, s.path, s.id, s.kind, COALESCE(s.paused_why, s.error) FROM syncs s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL WHERE s.project_id = ? AND ((s.status = 'error' AND s.error LIKE '%make the sync again%') OR (s.paused_at IS NOT NULL AND s.paused_why LIKE '%{}%')) ORDER BY s.id",
                    crate::syncs::ADMIN_RESUMES
                ),
                [project],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
        })?;
        for (env, path, id, kind, why) in stopped {
            let needs = vec![folder(&env, &path)];
            out.push(Raw::new(found(Issue::SyncStopped, env, path, id, format!("{kind} sync stopped: {why}")), needs));
        }
        // Keys made sensitive after a sync pushed them: still at its target. As the operator views
        // the folders; any other caller's own view decides theirs.
        for f in self.held_sensitive(project, &all)? {
            let needs = vec![folder(&f.environment, &f.path), Need::WholeView];
            out.push(Raw::new(f, needs));
        }
        // Every sync goes to a local fake: never silent.
        if let Some(fake) = self.syncs.fake() {
            let detail = format!("syncs go to a local fake ({fake}, ROLL_SECRETS_SYNC_FAKE): nothing reaches the real platforms; local development only");
            out.push(Raw::new(found(Issue::SyncsFaked, "", "", "", detail), vec![]));
        }
        // Syncs that keep a cloud key where they could sign in without one.
        let all_syncs: Vec<(String, String, String, String, String)> = self.db.read(|c| {
            c.query("SELECT e.slug, s.path, s.id, s.kind, s.target FROM syncs s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL WHERE s.project_id = ? ORDER BY s.id", [project], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
        })?;
        // (Under `no_stored_cloud_keys` they're `off_policy` instead.)
        for (env, path, id, kind, target) in all_syncs.into_iter().filter(|_| !floors.no_stored_cloud_keys) {
            let Ok(t) = self.syncs.get(&kind) else { continue };
            let target: serde_json::Value = serde_json::from_str(&target).unwrap_or_default();
            let Some(instead) = t.stored_cloud_key(&target) else { continue };
            let keys = t.credentials(&target).join(", ");
            let detail = format!("{kind} sync signs in with a cloud key stored in roll ({keys}): {instead}, and delete the key (\"Syncing without a cloud key\")");
            let needs = vec![folder(&env, &path)];
            out.push(Raw::new(found(Issue::StoredCloudKey, env, path, id, detail), needs));
        }
        let failing: Option<(String, String)> = self.db.read(|c| c.query_row("SELECT bucket, last_error FROM backup_schedules WHERE project_id = ? AND last_error IS NOT NULL AND paused_at IS NULL", [project], |r| Ok((r.get(0)?, r.get(1)?))).optional())?;
        let whole = |f: Finding| Raw::new(f, vec![Need::Whole]);
        if let Some((bucket, error)) = failing {
            out.push(whole(found(Issue::BackupFailing, "", "", bucket, format!("the last scheduled backup failed: {error}"))));
        }
        for (id, detail) in self.failing_sinks(project, now)? {
            out.push(whole(found(Issue::SinkFailing, "", "", id, detail)));
        }
        for (id, detail) in self.refused_identities(project)? {
            out.push(whole(found(Issue::IdentityRefused, "", "", id, detail)));
        }
        for (id, detail) in self.identities_by_name(project)? {
            out.push(whole(found(Issue::IdentityByName, "", "", id, detail)));
        }
        for (id, detail) in self.identities_any_ref(project)? {
            out.push(whole(found(Issue::IdentityAnyRef, "", "", id, detail)));
        }
        let cas: Vec<(String, String, String)> = self.db.read(|c| c.query("SELECT id, name, policy FROM cas WHERE project_id = ? ORDER BY name", [project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?;
        let pki = self.pki().ok();
        for (id, name, policy) in cas {
            // Opened as signing opens it: an older key that doesn't open is left out there, and said here.
            if let Some(unopened) = pki.as_ref().and_then(|p| p.open(&id).ok()).map(|o| o.unopened).filter(|u| !u.is_empty()) {
                let keys: Vec<String> = unopened.iter().map(|g| format!("key {g}")).collect();
                out.push(whole(found(Issue::CaKeyUnopened, "", "", name.clone(), format!("its older {} doesn't open: the certificates it signed get no CRL or OCSP answer. Renew the CA with a new key and reissue them", keys.join(", ")))));
            }
            let public: Vec<String> = serde_json::from_str::<crate::pki::Policy>(&policy).map(|p| p.domains.into_iter().filter(|d| crate::ssh::public_domain(d)).collect()).unwrap_or_default();
            if !public.is_empty() {
                out.push(whole(found(Issue::CaPublicDomain, "", "", name, format!("signs for {}, a top-level or public domain: make a CA for a domain of your own and move to it", public.join(", ")))));
            }
        }
        for (env, path, id, name) in identities {
            out.push(whole(adoptable("identity", env, path, id, format!("identity {name} made by the operator account: adopt it from your session, make it again (or set its pinned keys again) from a person's session to bind it to them, or delete it"))));
        }
        for (env, path, id, note) in shares {
            out.push(whole(found(Issue::OperatorMade, env, path, id, format!("share link \"{note}\" made by the operator account: revoke it and share again from a person's session, so it ends unopened when they may no longer reveal it"))));
        }
        for (env, path, id, name) in gateways {
            out.push(whole(adoptable("gateway", env, path, id, format!("gateway {name} added by the operator account: adopt it from your session, add it again from a person's session to bind it to them, or delete it"))));
        }
        // An admin's: sinks are an admin's to see and set up.
        for (env, path, id, url) in sinks {
            let detail = format!("audit sink to {} made by the operator account: it streams the audit log whoever made it; adopt it from your session, or add it again from a person's session (that records them as its maker), then delete this one", crate::sinks::host(&url));
            out.push(Raw::new(adoptable("audit_sink", env, path, id, detail), vec![Need::Whole, Need::Admin]));
        }
        for (env, path, id, ca) in bindings {
            out.push(whole(adoptable("acme_binding", env, path, id, format!("ACME binding on CA {ca} made by the operator account: its key gets certificates whoever made it; adopt it from your session, or make a new one from a person's session and revoke this one"))));
        }
        // Registrations links act through, a backup schedule, approval notices' URLs and host
        // bindings made as the operator account: each acts later whoever made it. An admin's to
        // see (and adopt) for the project-wide ones; a host binding's folder's readers see it too.
        for (kind, id, name) in self.operator_registrations(project)? {
            let Some(k) = crate::adopt::kind(kind) else { continue };
            let detail = format!("{} {name} registered by the operator account: it acts whoever registered it; adopt it from your session to bind it to you, or {}", k.what, k.remove);
            out.push(Raw::new(adoptable(kind, "", "/", id, detail), vec![Need::Whole, Need::Admin]));
        }
        let (notify, hosts): (Made, Made) = self.db.read(|c| {
            Ok::<_, crate::Error>((
                made(c, "SELECT slug, '/', slug, '' FROM environments WHERE project_id = ? AND forgotten_at IS NULL AND notify_url IS NOT NULL AND (notify_by IS NULL OR notify_by = 'operator') ORDER BY position", [project])?,
                made(c, "SELECT e.slug, s.path, h.secret_id, s.key FROM key_hosts h JOIN secrets s ON s.id = h.secret_id JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL WHERE h.project_id = ? AND h.set_by = 'operator' ORDER BY e.position, s.path, s.key", [project])?,
            ))
        })?;
        for (env, _, slug, _) in notify {
            let detail = format!("{env}'s approval notices' URL set by the operator account (or before roll recorded who): notices go there whoever set it; adopt it from your session, or set it again from a person's session, or clear it");
            // The project's (its admins'), not the environment's: never in its stale-key reminder.
            out.push(Raw::new(adoptable("notify_url", "", "/", slug, detail), vec![Need::Whole, Need::Admin]));
        }
        for (env, path, id, key) in hosts {
            let detail = format!("{key}'s host binding set by the operator account: its placeholders swap whoever bound it; adopt it from your session, or bind the key again from a person's session, or clear it");
            let needs = vec![folder(&env, &path)];
            out.push(Raw::new(adoptable("host_binding", env, path, id, detail), needs));
        }
        // Encryption keys whose scheduled rotation failed: each backs off, tried again later.
        for (name, why, next) in self.transit_rotations_failing(project)? {
            let detail = format!("encryption key {name}'s scheduled rotation failed: {why}; it's tried again from {}", chrono_day(next));
            out.push(whole(found(Issue::RotationFailing, "", "", name, detail)));
        }
        let owners = required.into_iter().filter(|r| r.owner.is_some()).collect();
        let position = envs.iter().map(|e| (e.slug.clone(), e.position)).collect();
        Ok(Health { raw: out, supplied, dismissed, owners, position })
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
    /// findings): the operator's report across projects ([`Secrets::policy_report`]). Each
    /// project's Health has them from [`Self::off_policy_raw`]. `envs`: the project's standard ones.
    pub(crate) fn off_policy(&self, project: &str, caller: &Caller, floors: &crate::guardrails::Guardrails, envs: &[envs::EnvRow]) -> Result<Vec<Finding>> {
        let asker = Asker { secrets: self, project, caller, exempt: true, decoys: Default::default() };
        Ok(self.off_policy_raw(project, floors, envs)?.iter().filter_map(|r| asker.told(r)).collect())
    }

    /// The project's `off_policy` findings, each with what a caller needs to be told of it.
    fn off_policy_raw(&self, project: &str, floors: &crate::guardrails::Guardrails, envs: &[envs::EnvRow]) -> Result<Vec<Raw>> {
        let mut out = vec![];
        if let Some(n) = floors.production_approvals
            && let Some(e) = envs.iter().find(|e| e.slug == crate::PRODUCTION && e.kind == Kind::Standard)
            && (!e.protected || e.approvals < n)
        {
            let has = if e.protected { format!("{} approval{}", e.approvals, if e.approvals == 1 { "" } else { "s" }) } else { "no protection".into() };
            let detail = format!("roll secrets' policy keeps production protected with at least {n} approval{}; it has {has}", if n == 1 { "" } else { "s" });
            out.push(Raw::new(found(Issue::OffPolicy, e.slug.clone(), "/", "", detail), vec![Need::Env(e.slug.clone())]));
        }
        if floors.leaks_rotate == Some(crate::leaks::LeakRotate::Managed) && self.leak_rotate(project)? != crate::leaks::LeakRotate::Managed {
            let detail = "roll secrets' policy keeps leaks.rotate managed; it's off, so a leaked managed key isn't rotated";
            out.push(Raw::new(found(Issue::OffPolicy, "", "/", "", detail), vec![Need::Whole]));
        }
        if floors.no_breakglass && !self.breakglass(project)?.is_empty() {
            let detail = "roll secrets' policy allows no break glass; this project's breakglass list names someone (it's refused at the hook either way)";
            out.push(Raw::new(found(Issue::OffPolicy, "", "/", "", detail), vec![Need::Whole]));
        }
        let syncs: Vec<(String, String, String, String, String)> = self.db.read(|c| {
            c.query("SELECT e.slug, s.path, s.id, s.kind, s.target FROM syncs s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL WHERE s.project_id = ? ORDER BY s.id", [project], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
        })?;
        for (env, path, id, kind, target) in syncs {
            let Ok(t) = self.syncs.get(&kind) else { continue };
            let needs = vec![Need::Folder(env.clone(), path.clone())];
            if let Some(kinds) = floors.sync_kinds.as_ref().filter(|ks| !t.internal() && !ks.contains(&kind)) {
                let allowed = if kinds.is_empty() { "none".to_string() } else { kinds.join(", ") };
                let detail = format!("{kind} sync: roll secrets' policy allows only these sync kinds ({allowed})");
                out.push(Raw::new(found(Issue::OffPolicy, env.clone(), path.clone(), id.clone(), detail), needs.clone()));
            }
            let target: serde_json::Value = serde_json::from_str(&target).unwrap_or_default();
            if let (true, Some(instead)) = (floors.no_stored_cloud_keys, t.stored_cloud_key(&target)) {
                let keys = t.credentials(&target).join(", ");
                let detail = format!("{kind} sync signs in with a cloud key stored in roll ({keys}), which roll secrets' policy rules out: {instead}, and delete the key (\"Syncing without a cloud key\")");
                out.push(Raw::new(found(Issue::OffPolicy, env, path, id, detail), needs));
            }
        }
        Ok(out)
    }

    /// [`Issue::PublicRepoNoLeakRotation`]: each repository the project stands for that anyone may
    /// read, while its `leaks.rotate` is `off` (under a policy that keeps it managed, `off_policy`
    /// already says so). For whoever reads the whole project, as `leaks.rotate`'s own finding.
    fn public_repos_unrotated(&self, project: &str, floors: &crate::guardrails::Guardrails) -> Result<Vec<Finding>> {
        let Some(code) = self.code_refs.get() else { return Ok(vec![]) };
        if floors.leaks_rotate == Some(crate::leaks::LeakRotate::Managed) || self.leak_rotate(project)? == crate::leaks::LeakRotate::Managed {
            return Ok(vec![]);
        }
        let repos: BTreeSet<String> = self.canvas_repos(project).into_iter().collect();
        let mut out = vec![];
        for repo in repos.into_iter().filter(|r| self.counts_for_repo(project, r)) {
            let Some(at) = code.public(&repo) else { continue };
            let detail = format!("{repo} is public on {at}, and leaks.rotate is off: a value pushed there is world-readable at once, and roll only reports it. Rotate leaked managed keys at once: `roll secrets leaks managed`, or the dashboard's Leaked keys setting");
            out.push(found(Issue::PublicRepoNoLeakRotation, "", "/", repo, detail));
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
            out.push(Finding { issue: Issue::BackupLeft, environment: String::new(), path: "/".into(), key: user, detail, owner: None, decoy: None, leak: None, dismissed: None, version: None, adopt: None, resource: None, level: None });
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

