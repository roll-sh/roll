//! Who is calling and what they may do (docs/secrets.md, "Access").
//!
//! The roll-wide permission model (docs/permissions.md) classifies each request in rolld's gate.
//! Inside the product, the checks that the gate can't make from the request alone (a second
//! environment, a path inside a batch, each finding of a filtered answer) go through [`Grants`]:
//! the operator (everything), a roll-access grant (`rlt_…`/`rlo_…`, [`GrantGrants`]; a person's
//! own within their session, [`Within`]) or a signed-in person, whose session is the grant of their
//! memberships' roles (docs/members.md), decided the same way.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    /// Names, metadata, versions, history; never a value.
    Read,
    /// Values.
    Reveal,
    Write,
    Delete,
    /// Environment settings, protection, reviewing requests.
    Admin,
    /// Whether whole candidates are values (`POST …/scan`, a scanner's), never which value: no
    /// `read`, no `reveal`.
    Scan,
}

impl Action {
    pub const ALL: [Action; 6] = [Action::Read, Action::Reveal, Action::Write, Action::Delete, Action::Admin, Action::Scan];

    pub fn as_str(self) -> &'static str {
        match self {
            Action::Read => "read",
            Action::Reveal => "reveal",
            Action::Write => "write",
            Action::Delete => "delete",
            Action::Admin => "admin",
            Action::Scan => "scan",
        }
    }
}

/// What an action is on: a project, and optionally one environment and folder in it.
#[derive(Clone, Copy, Debug)]
pub struct Scope<'a> {
    pub project: &'a str,
    pub env: Option<&'a str>,
    pub path: Option<&'a str>,
    /// About the project as a whole and not filtered per environment or folder afterwards (its
    /// shares, required keys, rotators, the keys other environments have): only a rule over all of
    /// it reaches it. A plain project-wide read answers per environment and folder instead.
    pub whole: bool,
    /// The one key it's about (`None`: the folder as a whole). A rule limited to some keys
    /// (`keys: [...]`) reaches only a scope naming one of them.
    pub key: Option<&'a str>,
    /// The folder, answered or written key by key, each key asked again with [`Scope::key`]: a rule
    /// limited to some keys takes part in it (it then reads or writes those alone).
    pub by_key: bool,
    /// How much of what it doesn't name it takes in, for roll's guardrails alone ([`Takes`]).
    pub takes: Takes,
}

/// What an act takes in of what its [`Scope`] leaves out: what roll's guardrails (the policy's
/// `never`, docs/permissions.md) ask, when one is about an environment, a folder or a key the scope
/// doesn't name. Grants never read it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Takes {
    /// As the act does: revealing or deleting somewhere is revealing or deleting all that's in it;
    /// writing and managing are about what they name (a project's settings, an environment's name).
    #[default]
    ByAct,
    /// Everything in it, whatever the act (a restore, how long old values are kept).
    All,
    /// Nothing but what it names: it's about something of the project's that is in no environment
    /// (an encryption key, a CA).
    Named,
    /// It isn't the act itself, only a check of who may (ending a lease takes `delete`): no
    /// guardrail is asked.
    Nothing,
}

impl<'a> Scope<'a> {
    pub fn project(project: &'a str) -> Self {
        Scope { project, env: None, path: None, whole: false, key: None, by_key: false, takes: Takes::ByAct }
    }

    /// The project as a whole, unfiltered (see [`Scope::whole`]).
    pub fn whole(project: &'a str) -> Self {
        Scope { project, env: None, path: None, whole: true, key: None, by_key: false, takes: Takes::ByAct }
    }

    pub fn env(project: &'a str, env: &'a str) -> Self {
        Scope { project, env: Some(env), path: None, whole: false, key: None, by_key: false, takes: Takes::ByAct }
    }

    pub fn at(project: &'a str, env: &'a str, path: &'a str) -> Self {
        Scope { project, env: Some(env), path: Some(path), whole: false, key: None, by_key: false, takes: Takes::ByAct }
    }

    /// Only key `key` of it.
    pub fn key(self, key: &'a str) -> Self {
        Scope { key: Some(key), ..self }
    }

    /// Answered or written key by key (see [`Scope::by_key`]).
    pub fn by_key(self) -> Self {
        Scope { by_key: true, ..self }
    }

    /// See [`Takes`].
    pub fn takes(self, takes: Takes) -> Self {
        Scope { takes, ..self }
    }
}

/// Whether `caller` reaches a folder's key `key`: what a list or a batch asks of each key, once it
/// asked the folder [`Scope::by_key`].
pub fn reaches(caller: &Caller, action: Action, at: &Scope<'_>, key: &str) -> bool {
    !caller.grants.limits_keys() || caller.allows(action, &at.key(key))
}

/// What a caller may do.
pub trait Grants: Send + Sync + std::fmt::Debug {
    fn allows(&self, action: Action, at: &Scope<'_>) -> bool;
    /// Whether `action` at `at` is worth offering the caller: [`Grants::allows`] it, or a rule
    /// would have rolld's gate put the request to a person (`ask`). Only for what the dashboard
    /// shows (`can`); every request is still decided by [`Grants::allows`].
    fn offers(&self, action: Action, at: &Scope<'_>) -> bool {
        self.allows(action, at)
    }
    /// Looks up now what its rules ask about `project` ([`Protected::know`]), for a caller who is
    /// first asked inside a read or a write.
    fn know(&self, project: &str) {
        let _ = project;
    }
    /// The one project the caller is limited to, if any (`whoami`, and the CLI's default).
    fn project(&self) -> Option<&str> {
        None
    }
    /// Every project it could reach, when each of its rules about secrets names its projects: a
    /// search across projects (`find`) reads those projects' rows alone, not every tenant's. More
    /// than it reaches is fine (each row is asked again); fewer never is. `None`: any project.
    fn projects(&self) -> Option<std::collections::BTreeSet<String>> {
        None
    }
    /// A consumer running code nobody vetted (`Secrets::untrusted`): not even a folder another
    /// project shares reaches it from a protected environment.
    fn untrusted(&self) -> bool {
        false
    }
    /// Whether the caller may read repository `repo`'s (`owner/name`, on `project`'s canvas) code:
    /// health's `code` check says something about a repository's contents. roll-access answers from
    /// the caller's Grant (`code`, the repo in that project, `read`); here only the operator may.
    fn reads_code(&self, project: &str, repo: &str) -> bool {
        let _ = (project, repo);
        false
    }
    /// Who rolld's gate would decide a request of theirs as, for another product's resource that
    /// isn't a member product's (roll code's repositories): the person of a session (`usr_…`),
    /// or a token's or connection's grant id (a person's own token held as the gate holds it).
    /// Never the session's rules: they hold nothing for such a product. `None`: nobody to ask.
    fn acting(&self) -> Option<String> {
        None
    }
    /// Whether the caller may know `project` exists: a person's projects only (those they're a
    /// member of), so anyone else's answers 404, as the workspace does.
    fn sees(&self, project: &str) -> bool {
        let _ = project;
        true
    }
    /// The operator itself: what's about the whole server (the deployment key) is only theirs.
    fn everything(&self) -> bool {
        false
    }
    /// Whether the caller may `action` encryption key `name` of `project` (roll-access's rules
    /// can name one key: `{id: "prj_…", index: "<name>"}`). Others answer for the whole project.
    fn reaches_key(&self, action: Action, project: &str, name: &str) -> bool {
        let _ = name;
        self.allows(action, &Scope::project(project))
    }
    /// Whether the caller may have CA `ca` of `project` sign a CSR the request says is for `env`
    /// (`listed`: the environments the CA lists, docs/secrets.md "A login kept for certificates"):
    /// `write` on the whole project; `write` on `env` when the CA lists it; or (roll-access's) a
    /// rule naming the CA, `{id: "prj_…", index: "ca:<id>"}`, which signs under it and nothing
    /// else, in its own environments and where the CA lists `env`.
    fn signs(&self, project: &str, env: Option<&str>, ca: &str, listed: &[String]) -> bool {
        let _ = ca;
        signs_by_write(self, project, env, listed)
    }
    /// Whether some rule of it reaches only some secret keys (`keys: [...]`): then what's answered
    /// key by key is asked again per key ([`reaches`]). Others answer the same for every key.
    /// No default: a wrapper that answered `false` for a keyed grant inside it would make
    /// `reaches` say yes to every key, so a list or a values read answered the whole folder.
    /// Every implementation says what it forwards.
    fn limits_keys(&self) -> bool;
    /// Every key it could reach in any folder, when each of its rules about secrets names its
    /// keys: then a key-scoped digest reads those keys' rows alone, not the folder. More than it
    /// reaches is fine (each is asked again, [`reaches`]); fewer never is. `None`: any key.
    fn key_names(&self) -> Option<std::collections::BTreeSet<String>> {
        None
    }
    /// The token's name when it may only scan: a pre-receive hook's (an admin's token whose every
    /// rule is `scan`, asking nothing otherwise), the only kind whose word about a pusher binds a
    /// bare break-glass login (leaks.rs). Anything that may do more, or acts as a person, `None`.
    fn hook(&self) -> Option<&str> {
        None
    }
    /// Whether `f` holds for every roll-access grant this is made of (a person's token: its own
    /// and their session's), which is how another product's resource is asked about
    /// ([`Workloads::grant_allows`]). The operator: yes. Anything made of no grant: no.
    fn each_grant(&self, f: &dyn Fn(&roll_auth::Grant) -> bool) -> bool {
        let _ = f;
        self.everything()
    }
    /// What roll's guardrails keep from the request these are the grants of (`never.rs`), if any is
    /// about secrets. [`Grants::allows`] says no to it already; this is for saying why.
    fn guarded(&self) -> Option<&roll_auth::Guarded> {
        None
    }
}

/// [`Grants::signs`] by `write` alone (#2881): the whole project, or the one environment the
/// request names when the CA lists it. A CA that lists none signs every environment's names, so
/// it's the whole project's.
fn signs_by_write<G: Grants + ?Sized>(g: &G, project: &str, env: Option<&str>, listed: &[String]) -> bool {
    g.allows(Action::Write, &Scope::project(project)) || env.is_some_and(|e| listed.iter().any(|l| l == e) && g.allows(Action::Write, &Scope::env(project, e)))
}

/// Whether `repo` (`owner/name`) is under a person's own roll code owner.
pub fn owns_repo(code_owner: Option<&str>, repo: &str) -> bool {
    code_owner.is_some_and(|o| repo.split_once('/').is_some_and(|(owner, _)| owner == o))
}

/// What rules call every ephemeral environment, whatever its slug (`pv-12`), as rolld's gate does
/// (docs/permissions.md, "Resources").
pub(crate) const PREVIEW: &str = "preview";

/// What a rule asks about an environment.
#[derive(Clone, Copy, Debug)]
pub struct Mark {
    pub protected: bool,
    /// An ephemeral one: [`PREVIEW`] to a rule.
    pub preview: bool,
}

/// Which of a project's environments are protected and which are previews', as roll secrets has
/// them now: what a rule limited to unprotected environments (`roll_auth::scope::Rule::unprotected`,
/// a developer's default) or to named ones reaches. Looked up once per project for one request's
/// checks, never kept past it.
#[derive(Clone, Default)]
pub struct Protected {
    lookup: Option<Lookup>,
    seen: std::sync::Arc<std::sync::Mutex<Seen>>,
}

/// A project's environments, and what each is (`None`: couldn't be read).
type Lookup = std::sync::Arc<dyn Fn(&str) -> Option<Envs> + Send + Sync>;
/// By slug (`None`: not known, there's none of that name).
type Envs = std::collections::HashMap<String, Option<Mark>>;
/// What one request looked up already, by project.
type Seen = std::collections::HashMap<String, Option<Envs>>;

impl Protected {
    pub fn of(f: impl Fn(&str) -> Option<Envs> + Send + Sync + 'static) -> Protected {
        Protected { lookup: Some(std::sync::Arc::new(f)), seen: Default::default() }
    }

    /// Look `project`'s environments up, unless this request did. The first question about a
    /// project does it, and a route asks one before it reads anything: a caller asked inside a
    /// read (each row's environment) then needs no second connection, which that read would hold
    /// the first one for (on Postgres, enough of them at once wait until they give up).
    pub fn know(&self, project: &str) {
        let Some(f) = &self.lookup else { return };
        if !self.seen.lock().expect("protected").contains_key(project) {
            let envs = f(project);
            self.seen.lock().expect("protected").entry(project.to_string()).or_insert(envs);
        }
    }

    /// What `project`'s environment `env` is (`None`: not known).
    pub fn get(&self, project: &str, env: &str) -> Option<Mark> {
        self.know(project);
        let known = |seen: &Seen| match seen.get(project) {
            Some(Some(envs)) => envs.get(env).copied(),
            _ => Some(None),
        };
        if let Some(p) = known(&self.seen.lock().expect("protected")) {
            return p;
        }
        // Made since, maybe by this request.
        let p = self.lookup.as_ref()?(project).and_then(|now| now.get(env).copied().flatten());
        if let Some(Some(envs)) = self.seen.lock().expect("protected").get_mut(project) {
            envs.insert(env.to_string(), p);
        }
        p
    }
}

impl std::fmt::Debug for Protected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Protected")
    }
}

/// People's accounts as they are now (docs/accounts.md; rolld asks roll-accounts). What a person
/// made that acts later (a sync, a token, an identity) acts only while they can still sign in.
pub trait People: Send + Sync {
    /// `None` when the account is gone or disabled; an error when it couldn't be looked up.
    fn person(&self, user: &str) -> Result<Option<Person>, String>;
    /// How many accounts are admins now (they reveal everything; reach counts them). `None`:
    /// nothing tells.
    fn admins(&self) -> Result<Option<usize>, String> {
        Ok(None)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    pub admin: bool,
    /// Their roll code owner's name, if they have one.
    pub code_owner: Option<String>,
}

/// A person's user id (`usr_…`), as a principal.
pub fn is_person(principal: &str) -> bool {
    principal.starts_with("usr_")
}

/// The owner of the personal values written before they were a person's ([`Caller::owner`]): every
/// admin's session and the deployment's token wrote them as the one operator account. Nothing
/// tells whose each is, so nobody reads one or writes one again; the operator's token deletes
/// them, and health lists them (`operator_made`).
pub(crate) const UNOWNED: &str = "operator";

/// Whether `owner` (a row's, never empty) is a personal value nobody owns: [`UNOWNED`], or
/// anything else that isn't a person.
pub(crate) fn unowned(owner: &str) -> bool {
    !owner.is_empty() && !is_person(owner)
}

/// A person's own token, acting as them: what its rules allow, and only what their session's grant
/// (their memberships now) allows too: a person's token never reaches further than their session.
#[derive(Debug)]
pub struct Within(pub GrantGrants, pub GrantGrants);

impl Grants for Within {
    fn allows(&self, action: Action, at: &Scope<'_>) -> bool {
        self.1.allows(action, at) && self.0.allows(action, at)
    }
    fn offers(&self, action: Action, at: &Scope<'_>) -> bool {
        self.1.offers(action, at) && self.0.offers(action, at)
    }
    fn know(&self, project: &str) {
        self.0.know(project);
        self.1.know(project);
    }
    fn project(&self) -> Option<&str> {
        self.0.project().or_else(|| self.1.project())
    }
    fn projects(&self) -> Option<std::collections::BTreeSet<String>> {
        match (self.0.projects(), self.1.projects()) {
            (Some(a), Some(b)) => Some(a.intersection(&b).cloned().collect()),
            (a, b) => a.or(b),
        }
    }
    fn reads_code(&self, project: &str, repo: &str) -> bool {
        self.1.reads_code(project, repo) && self.0.reads_code(project, repo)
    }
    /// The token's: roll-access holds it within the person's session where the gate does.
    fn acting(&self) -> Option<String> {
        self.0.acting()
    }
    fn sees(&self, project: &str) -> bool {
        self.1.sees(project)
    }
    fn reaches_key(&self, action: Action, project: &str, name: &str) -> bool {
        self.0.reaches_key(action, project, name) && self.1.reaches_key(action, project, name)
    }
    fn signs(&self, project: &str, env: Option<&str>, ca: &str, listed: &[String]) -> bool {
        self.0.signs(project, env, ca, listed) && self.1.signs(project, env, ca, listed)
    }
    fn limits_keys(&self) -> bool {
        self.0.limits_keys() || self.1.limits_keys()
    }
    fn key_names(&self) -> Option<std::collections::BTreeSet<String>> {
        match (self.0.key_names(), self.1.key_names()) {
            (Some(a), Some(b)) => Some(a.intersection(&b).cloned().collect()),
            (a, b) => a.or(b),
        }
    }
    fn each_grant(&self, f: &dyn Fn(&roll_auth::Grant) -> bool) -> bool {
        self.0.each_grant(f) && self.1.each_grant(f)
    }
}

/// The operator: everything.
#[derive(Debug)]
pub struct Everything;

impl Grants for Everything {
    fn allows(&self, _: Action, _: &Scope<'_>) -> bool {
        true
    }
    fn everything(&self) -> bool {
        true
    }
    fn reads_code(&self, _: &str, _: &str) -> bool {
        true
    }
    fn limits_keys(&self) -> bool {
        false
    }
}

/// Everything except the environments it names: what checks and sandboxes get, so a protected
/// environment never reaches them, through a reference, an import or a base either.
#[derive(Debug)]
pub struct Except(pub Vec<String>);

impl Grants for Except {
    fn allows(&self, _: Action, at: &Scope<'_>) -> bool {
        at.env.is_none_or(|e| !self.0.iter().any(|x| x == e))
    }
    fn limits_keys(&self) -> bool {
        false
    }
}

/// `0`'s grants, never in `1`'s environments.
#[derive(Debug)]
struct Narrowed(std::sync::Arc<dyn Grants>, Except);

impl Grants for Narrowed {
    fn allows(&self, action: Action, at: &Scope<'_>) -> bool {
        self.1.allows(action, at) && self.0.allows(action, at)
    }
    fn know(&self, project: &str) {
        self.0.know(project);
    }
    fn project(&self) -> Option<&str> {
        self.0.project()
    }
    fn projects(&self) -> Option<std::collections::BTreeSet<String>> {
        self.0.projects()
    }
    fn untrusted(&self) -> bool {
        true
    }
    fn reads_code(&self, project: &str, repo: &str) -> bool {
        self.0.reads_code(project, repo)
    }
    fn sees(&self, project: &str) -> bool {
        self.0.sees(project)
    }
    fn limits_keys(&self) -> bool {
        self.0.limits_keys()
    }
    fn key_names(&self) -> Option<std::collections::BTreeSet<String>> {
        self.0.key_names()
    }
    fn guarded(&self) -> Option<&roll_auth::Guarded> {
        self.0.guarded()
    }
}

/// One rule of roll-access's model for secrets: `project`, its environments and folders (all
/// when `None`), these actions allowed. What a token made from secrets' page, and a workload
/// identity's login, may do.
pub fn rule(project: &str, environments: Option<Vec<String>>, paths: Option<Vec<String>>, actions: &[Action]) -> roll_auth::scope::Rule {
    use roll_auth::scope;
    let action = |a: Action| match a {
        Action::Read => scope::Action::Read,
        Action::Reveal => scope::Action::Reveal,
        Action::Write => scope::Action::Write,
        Action::Delete => scope::Action::Delete,
        Action::Admin => scope::Action::Admin,
        Action::Scan => scope::Action::Scan,
    };
    scope::Rule {
        product: "secrets".into(),
        resources: scope::Resources::Some(vec![scope::Selector::Project { project: project.into() }]),
        environments,
        paths,
        unprotected: false,
        keys: None,
        hours: None,
        quota: None,
        within: None,
        actions: actions.iter().map(|a| (action(*a), scope::Effect::Allow)).collect(),
    }
}

/// A rule that signs CSRs under `cas` (CA ids) of `project` and does nothing else: `write` on each
/// CA as a part of the project (`{id: project, index: "ca:<id>,…"}`, roll-auth's `ca_part`), in
/// `environments` (all when `None`). What a login kept for certificates holds (docs/secrets.md,
/// "A login kept for certificates").
pub fn sign_rule(project: &str, environments: Option<Vec<String>>, cas: &[String]) -> roll_auth::scope::Rule {
    use roll_auth::scope;
    let index = cas.iter().map(|c| scope::ca_part(c)).collect::<Vec<_>>().join(",");
    scope::Rule { resources: scope::Resources::Some(vec![scope::Selector::Id { id: project.into(), index: Some(index) }]), ..rule(project, environments, None, &[Action::Write]) }
}

pub(crate) fn scope_action(action: Action) -> roll_auth::scope::Action {
    use roll_auth::scope;
    match action {
        Action::Read => scope::Action::Read,
        Action::Reveal => scope::Action::Reveal,
        Action::Write => scope::Action::Write,
        Action::Delete => scope::Action::Delete,
        Action::Admin => scope::Action::Admin,
        Action::Scan => scope::Action::Scan,
    }
}

/// Whether grant `g` stays inside `project`: every rule, of any product, names only this project
/// (`{project}`, or secrets' own `{id}`, which is the project's id), never `*` or another project,
/// and nothing it isn't allowed asks a person instead (`ask_otherwise`). Read from the rules as
/// data, not evaluated: anything it can't prove confined reaches further. An incident's cut-off
/// leaves those to the operator, so one project's admin can't cut off another's.
pub fn confined_to(g: &roll_auth::Grant, project: &str) -> bool {
    roll_auth::roles::confined_to(&g.scope, g.ask_otherwise, project)
}

/// Whether `rule` can be about `project`'s secrets at all: secrets' or every product's, over every
/// project or naming this one (`{project}`, or `{id}`, which is the project's id). Read as data, a
/// superset of the rules that allow anything there: it narrows roll-access's tokens before each is
/// judged ([`Workloads::grants_naming`]).
pub fn rule_may_name(rule: &roll_auth::scope::Rule, project: &str) -> bool {
    use roll_auth::scope::{Resources, Selector};
    (rule.product == "secrets" || rule.product == "*")
        && match &rule.resources {
            Resources::All => true,
            Resources::Some(sel) => sel.iter().any(|s| match s {
                Selector::Project { project: p } => p == project,
                Selector::Id { id, .. } => id == project,
            }),
        }
}

/// Short-lived roll-access tokens for workload identities' logins (rolld: `Access::mint_workload`).
/// The login is the proof, so there's no caller to gate: roll-access checks the rule is within the
/// identity's scope and that its owner can still sign in.
pub trait Workloads: Send + Sync {
    /// A token for `minutes` with `rules` (an identity's: its values' rule, its CAs' signing rule,
    /// or both), from `ip_allow` only, owned by `owner` (`None`: the operator).
    fn mint(&self, name: &str, rules: roll_auth::scope::Scope, ip_allow: Option<Vec<String>>, minutes: u32, owner: Option<&str>) -> crate::Result<Minted>;
    /// End one at once (its identity was deleted).
    fn revoke(&self, id: &str) -> crate::Result<()>;
    /// roll-access's live tokens other than workload logins, as their grants now (reach lists
    /// those that reach a folder). Blocking.
    fn grants(&self) -> crate::Result<Vec<roll_auth::Grant>> {
        Ok(vec![])
    }
    /// Those of [`Workloads::grants`] with a rule that can name `project` ([`rule_may_name`]): the
    /// only ones that may reach it. An implementation narrows before resolving each. Blocking.
    /// Whether `grant` (a request's as rolld's gate handed it over, or a person's session grant)
    /// may `action` `product`'s resource `kind` `id`, as roll-access decides a request about it:
    /// the resource resolved as the gate resolves one (its projects by the canvas rule, its
    /// environment), and a person's session with what they own of the product too. An `ask` is a
    /// no, and so is a lookup that fails. What a link hands out of another product's resource asks
    /// this of its writer ([`crate::links::LinkProvider::link_asks`]). Blocking; never cached.
    fn grant_allows(&self, grant: &roll_auth::Grant, product: &str, kind: &str, id: &str, action: roll_auth::scope::Action) -> bool {
        let _ = (grant, product, kind, id, action);
        false
    }
    /// Whether person `user`, as they are now, may `action` `product`'s resource `kind` `id`: they
    /// can still sign in and their session allows it (an admin account always). What a person
    /// linked acts only while this holds. `Err`: it couldn't be looked up (why, never a secret),
    /// which is no answer. Blocking; never cached.
    fn person_reaches(&self, user: &str, product: &str, kind: &str, id: &str, action: roll_auth::scope::Action) -> std::result::Result<bool, String> {
        let _ = (user, product, kind, id, action);
        Ok(false)
    }
    /// Whether roll-access's grant `id` (a token with no person behind it), as it is now, may
    /// `action` `product`'s resource `kind` `ref`: the gate would honour it and its rules allow it.
    /// `Err`: as [`Workloads::person_reaches`]. Blocking; never cached.
    fn token_reaches(&self, grant: &str, product: &str, kind: &str, id: &str, action: roll_auth::scope::Action) -> std::result::Result<bool, String> {
        let _ = (grant, product, kind, id, action);
        Ok(false)
    }
    fn grants_naming(&self, project: &str) -> crate::Result<Vec<roll_auth::Grant>> {
        Ok(self.grants()?.into_iter().filter(|g| g.scope.0.iter().any(|r| rule_may_name(r, project))).collect())
    }
    /// roll-access's live tokens and connections whose rules reach roll secrets and that live
    /// more than `days` from now, or never end: those `max_token_days` would refuse made now (the
    /// operator's policy report). Not workload logins, decoys, or ones waiting for an admin.
    /// Blocking.
    fn outliving(&self, days: u32) -> crate::Result<Vec<crate::guardrails::Outliving>> {
        let _ = days;
        Ok(vec![])
    }
    /// A long-lived roll token with `rule`, made for the request `ext` belongs to as `POST
    /// /v1/access/tokens` makes one (its owner the caller; a gateway's). Blocking.
    fn token(&self, ext: &axum::http::Extensions, name: &str, rule: roll_auth::scope::Rule) -> crate::Result<Minted> {
        let _ = (ext, name, rule);
        Err(crate::Error::BadRequest("roll tokens aren't on this server".into()))
    }
    /// Revoke a token [`Workloads::token`] made, saying why. Blocking.
    fn revoke_token(&self, id: &str, why: &str) -> crate::Result<()> {
        let _ = (id, why);
        Ok(())
    }
    /// A decoy token (docs/secrets.md, "Decoys"; roll-access's decoys): it looks as `rule` says and
    /// allows nothing, and roll-access tells roll secrets of each use
    /// ([`crate::Secrets::decoy_used`]). Owned by `owner` (`None`: the operator), who's mailed
    /// on its use. `expires_at` is 0: a decoy doesn't end on its own.
    fn mint_decoy(&self, name: &str, rule: roll_auth::scope::Rule, owner: Option<&str>) -> crate::Result<Minted> {
        let _ = (name, rule, owner);
        Err(crate::Error::BadRequest("decoys aren't on this server".into()))
    }
    /// roll's own secrets (`rlt_`, `rlo_`, another product's `rlk_`, `rpb_`…) in `text` that has
    /// left (a report of published text, a push let through with break glass, a push to GitHub):
    /// each live one revoked as a leak, saying it was `found_at` (rolld: `roll_access::find_secrets`,
    /// then `Access::revoke_leaked`, which audits and mails). How many. Never for text that hasn't
    /// left (a plain scan, a refused push), and never inside a write. Blocking.
    fn revoke_leaked(&self, text: &[String], found_at: &str) -> usize {
        let _ = (text, found_at);
        0
    }
    /// Which of these decoy tokens roll-access no longer holds live (revoked on its tokens page,
    /// or gone), each with why: their decoy keys trap no one now. Blocking.
    fn decoys_revoked(&self, ids: &[String]) -> crate::Result<Vec<(String, String)>> {
        let _ = ids;
        Ok(vec![])
    }
    /// End a decoy token now (its key was deleted or changed). `Ok` when it's gone, whether or not
    /// it was live.
    fn revoke_decoy(&self, id: &str) -> crate::Result<()> {
        let _ = id;
        Ok(())
    }
    /// Revoke these grants at once, with why and who (an incident's cut-off: rolld calls
    /// `Access::revoke_many`). All or none: an id roll-access doesn't know refuses the lot. At most
    /// [`REVOKE_MAX`] ids. Blocking.
    fn revoke_many(&self, ids: &[String], why: &str, by: &str) -> crate::Result<()>;
    /// A machine identity's bootstrap token (roll-access's chains, docs/permissions.md "Bootstrap
    /// tokens"): single-use, for `minutes`, from `ip_allow` only, owned by `owner` (`None`: the
    /// operator). Its id is the chain. Blocking.
    fn bootstrap(&self, name: &str, ip_allow: Option<Vec<String>>, minutes: u32, owner: Option<&str>) -> crate::Result<Chained> {
        let _ = (name, ip_allow, minutes, owner);
        Err(crate::Error::BadRequest("bootstrap tokens aren't on this server".into()))
    }
    /// The chain a bootstrap token or machine credential belongs to (`None`: it isn't one).
    fn chain_of(&self, secret: &str) -> crate::Result<Option<String>> {
        let _ = secret;
        Ok(None)
    }
    /// Spend a live bootstrap token (`from_bootstrap`) or machine credential for a new machine
    /// credential of `hours`. A spent one revokes its chain: [`Step::Reused`]. Blocking.
    fn redeem(&self, secret: &str, from_bootstrap: bool, ip: Option<&str>, hours: u32) -> crate::Result<Step<Chained>> {
        let _ = (secret, from_bootstrap, ip, hours);
        Err(crate::Error::Unauthorized("bootstrap tokens aren't on this server".into()))
    }
    /// A live machine credential's grant and chain, to log in with (nothing is spent). A spent one
    /// revokes its chain. Blocking.
    fn machine(&self, secret: &str, ip: Option<&str>) -> crate::Result<Step<(String, String)>> {
        let _ = (secret, ip);
        Err(crate::Error::Unauthorized("machine credentials aren't on this server".into()))
    }
    /// [`Workloads::mint`] for a machine credential's login (`via`: its grant): the token joins its
    /// chain and goes with it. Blocking.
    fn mint_via(&self, name: &str, rules: roll_auth::scope::Scope, ip_allow: Option<Vec<String>>, minutes: u32, owner: Option<&str>, via: &str) -> crate::Result<Minted> {
        let _ = (name, rules, ip_allow, minutes, owner, via);
        Err(crate::Error::Unauthorized("machine credentials aren't on this server".into()))
    }
    /// End every credential and token of a chain (its identity deleted or disabled, or an admin
    /// revoked the machine). Blocking.
    fn revoke_chain(&self, chain: &str, why: &str) -> crate::Result<()> {
        let _ = (chain, why);
        Ok(())
    }
    /// Where each of `chains` stands (a machine identity's machines); one the store no longer
    /// holds is left out. Blocking.
    fn chains(&self, chains: &[String]) -> crate::Result<Vec<ChainState>> {
        let _ = chains;
        Ok(vec![])
    }
}

/// Where a machine's chain stands: its newest bootstrap token or machine credential (no secret).
pub struct ChainState {
    pub chain: String,
    /// `waiting` (its bootstrap token not exchanged yet), `live`, `ended` or `revoked`.
    pub state: &'static str,
    /// When its newest machine credential was made (the exchange, or the last replacement).
    pub refreshed_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub revoked_at: Option<i64>,
    pub revoked_why: Option<String>,
}

/// A bootstrap token or machine credential (shown once), its chain and when it was made and ends
/// (Unix ms).
pub struct Chained {
    pub chain: String,
    pub secret: String,
    pub issued_at: i64,
    pub expires_at: i64,
}

/// What presenting a chain's secret came to.
pub enum Step<T> {
    Live(T),
    /// It had been spent: its whole chain is revoked now.
    Reused { chain: String },
}

/// The most grants one [`Workloads::revoke_many`] takes (roll-access's `MAX_REVOKE`).
pub const REVOKE_MAX: usize = 500;

/// A workload token: its grant's id, the secret (shown once) and when it ends (Unix ms).
pub struct Minted {
    pub id: String,
    pub secret: String,
    pub expires_at: i64,
}


/// A roll-access grant (`rlt_…` tokens, OAuth connections, a person's session; docs/permissions.md):
/// rolld's gate classified the request already; this answers the second resources the product
/// checks itself. `1` says which environments are protected and which are previews'.
#[derive(Debug)]
pub struct GrantGrants(pub roll_auth::Grant, pub Protected);

impl GrantGrants {
    /// Whether one of its rules names environments, or leaves protected ones out.
    fn asks_environments(&self) -> bool {
        self.0.scope.0.iter().any(|r| r.unprotected || r.environments.is_some())
    }

    /// What `action` at `at` is on, as rolld's gate saw it: the project is also its id, so a rule
    /// naming it by id (`{id: "prj_…"}`, as the builder and Tighten write it) reaches it as one
    /// naming the project does.
    fn resource(&self, action: roll_auth::scope::Action, at: &Scope<'_>) -> roll_auth::scope::Resource {
        use roll_auth::scope;
        // A project-wide read that answers per environment and folder (its environments' names,
        // health, findings, the audit log) answers only what the grant reaches in each: a rule
        // limited to some of them takes part in it, as roll-access's `filters_itself` routes do.
        // One about the project as a whole (`Scope::whole`) needs a rule over all of it.
        // A scanner's check (`scan`) matches per environment and folder the same way.
        let filtered = at.env.is_none() && matches!(action, scope::Action::Read | scope::Action::Scan) && !at.whole;
        // Only a rule that names environments or leaves protected ones out asks what each is, and
        // from the first question about the project on ([`Protected::know`]).
        self.know(at.project);
        let mark = self.asks_environments().then_some(at.env).flatten().and_then(|e| self.1.get(at.project, e));
        let environment = at.env.map(|e| if mark.is_some_and(|m| m.preview) { PREVIEW } else { e }.to_string());
        let protected = mark.map(|m| m.protected);
        scope::Resource { product: "secrets".into(), id: Some(at.project.into()), project: Some(at.project.into()), environment, protected, path: at.path.map(Into::into), filters_itself: filtered, key: at.key.map(Into::into), filters_keys: at.by_key, ..Default::default() }
    }
}

impl Grants for GrantGrants {
    fn know(&self, project: &str) {
        if self.asks_environments() {
            self.1.know(project);
        }
    }

    fn allows(&self, action: Action, at: &Scope<'_>) -> bool {
        let action = scope_action(action);
        // `ask` pauses a whole request at the gate; inside the product it's a no.
        self.0.allows(&self.resource(action, at), action) == roll_auth::scope::Outcome::Allow
    }

    /// An `ask` too: the gate puts the request to a person, so the dashboard still offers it.
    fn offers(&self, action: Action, at: &Scope<'_>) -> bool {
        let action = scope_action(action);
        self.0.allows(&self.resource(action, at), action) != roll_auth::scope::Outcome::Deny
    }

    /// One key, as rolld's gate judges a request naming it (the project's id, the key as its index).
    fn reaches_key(&self, action: Action, project: &str, name: &str) -> bool {
        use roll_auth::scope;
        let r = scope::Resource { product: "secrets".into(), id: Some(project.into()), project: Some(project.into()), index: Some(name.into()), ..Default::default() };
        self.allows(action, &Scope::project(project)) || self.0.allows(&r, scope_action(action)) == scope::Outcome::Allow
    }

    /// Or a rule naming the CA (`ca:<id>`, `ca:*`), and only such a rule: one about the project
    /// or an environment of it matches the CA's part too, and is `write`'s to decide.
    fn signs(&self, project: &str, env: Option<&str>, ca: &str, listed: &[String]) -> bool {
        use roll_auth::scope::{self, Resources, Selector};
        if signs_by_write(self, project, env, listed) {
            return true;
        }
        if env.is_some_and(|e| !listed.is_empty() && !listed.iter().any(|l| l == e)) {
            return false;
        }
        let naming = scope::Scope(
            self.0
                .scope
                .0
                .iter()
                .filter_map(|r| {
                    let Resources::Some(sel) = &r.resources else { return None };
                    let sel: Vec<Selector> = sel.iter().filter(|s| matches!(s, Selector::Id { index: Some(ix), .. } if scope::names_ca(ix))).cloned().collect();
                    (!sel.is_empty()).then(|| scope::Rule { resources: Resources::Some(sel), ..r.clone() })
                })
                .collect(),
        );
        let at = env.map_or(Scope::project(project), |e| Scope::env(project, e));
        let r = scope::Resource { index: Some(scope::ca_part(ca)), ..self.resource(scope::Action::Write, &at) };
        naming.outcome(&scope::Target::One(r), scope::Action::Write) == scope::Outcome::Allow
    }

    fn limits_keys(&self) -> bool {
        self.0.scope.0.iter().any(|r| r.keys.is_some())
    }

    /// A project is reached only through a rule about secrets (or `*`) that names it, by name or by
    /// id (a secrets resource's id is its project's), or one about every resource.
    fn projects(&self) -> Option<std::collections::BTreeSet<String>> {
        use roll_auth::scope::{Resources, Selector};
        let mut found = std::collections::BTreeSet::new();
        for r in self.0.scope.0.iter().filter(|r| r.product == "secrets" || r.product == "*") {
            let Resources::Some(sel) = &r.resources else { return None };
            found.extend(sel.iter().map(|s| match s {
                Selector::Project { project } => project.clone(),
                Selector::Id { id, .. } => id.clone(),
            }));
        }
        Some(found)
    }

    /// A key is reached only through a rule about secrets (or `*`) that lists it, or one that lists none.
    fn key_names(&self) -> Option<std::collections::BTreeSet<String>> {
        let mut names = std::collections::BTreeSet::new();
        for r in self.0.scope.0.iter().filter(|r| r.product == "secrets" || r.product == "*") {
            names.extend(r.keys.as_ref()?.iter().cloned());
        }
        Some(names)
    }

    fn each_grant(&self, f: &dyn Fn(&roll_auth::Grant) -> bool) -> bool {
        f(&self.0)
    }

    /// Code read on the repository, as it sits on `project`'s canvas.
    fn reads_code(&self, project: &str, repo: &str) -> bool {
        use roll_auth::scope;
        let r = scope::Resource { product: "code".into(), id: Some(repo.into()), project: Some(project.into()), ..Default::default() };
        self.0.allows(&r, scope::Action::Read) == scope::Outcome::Allow
    }

    /// A session's person, or the token's or connection's own id.
    fn acting(&self) -> Option<String> {
        match self.0.kind {
            roll_auth::GrantKind::Session => self.0.user.as_deref().map(str::to_string),
            roll_auth::GrantKind::Token | roll_auth::GrantKind::Oauth => Some(self.0.id.to_string()),
        }
    }

    /// A person's session knows only the projects they're a member of: anyone else's is a 404.
    fn sees(&self, project: &str) -> bool {
        self.0.kind != roll_auth::GrantKind::Session || roll_auth::roles::names_project(&self.0.scope, project)
    }

    fn hook(&self) -> Option<&str> {
        let g = &self.0;
        let scans = |r: &roll_auth::scope::Rule| !r.actions.is_empty() && r.actions.keys().all(|a| *a == roll_auth::scope::Action::Scan);
        (g.kind == roll_auth::GrantKind::Token && g.user.is_none() && !g.ask_otherwise && !g.scope.0.is_empty() && g.scope.0.iter().all(scans)).then_some(&*g.name)
    }

    /// The one project its secrets rules name, if they name exactly one.
    fn project(&self) -> Option<&str> {
        use roll_auth::scope::{Resources, Selector};
        let mut found: Option<&str> = None;
        for rule in self.0.scope.0.iter().filter(|r| r.product == "secrets" || r.product == "*") {
            let Resources::Some(sel) = &rule.resources else { return None };
            for s in sel {
                let Selector::Project { project } = s else { return None };
                match found {
                    Some(p) if p != project => return None,
                    _ => found = Some(project),
                }
            }
        }
        found
    }
}

/// The caller of a request, or of an in-process call.
#[derive(Clone, Debug)]
pub struct Caller {
    /// Stable and safe to log: `operator`, `token:tok_…`, `app:<service>`, `preview:<repo>`.
    pub principal: String,
    pub grants: std::sync::Arc<dyn Grants>,
    /// The client's address, for the audit log.
    pub ip: Option<String>,
    /// A machine roll runs or trusts (apps, previews, checks, sandboxes, syncs, a workload
    /// identity's login): the only callers a sensitive key's value reaches.
    pub runtime: bool,
    /// The person's approval that let this request through roll-access's gate (an `ask` approved,
    /// or a rule an approval remembered for a while), for the audit log.
    pub approval: Option<Approval>,
    /// The person behind an admin's session (which acts as the operator) or behind a person's own
    /// token: what's recorded as the maker of something that acts later (a sync, an identity, a
    /// product's reference, a registration), so it follows them, not the token, and stops when
    /// they're demoted or can't sign in. `None`: the principal is the maker.
    pub maker: Option<String>,
    /// Who it is may read past an incident's freeze, where it has Admin ([`Caller::reads_frozen`]):
    /// the operator, a signed-in person, a roll-access token. Private, so only their constructors
    /// set it: a consumer, an untrusted caller, a sync, a login or a share link never has it.
    frozen: bool,
    /// A signed-in person's session or the operator ([`Caller::sees_decoys`]). Private, so only
    /// their constructors set it.
    session: bool,
    /// The request came through roll's MCP server ([`ThroughMcp`]): an agent's tool call, even on a
    /// person's session, so never their own call for others ([`Caller::in_session`]). Private, so
    /// only [`Caller::through_mcp`] sets it.
    mcp: bool,
    /// The person who signed this client in as themselves ([`Caller::signed_in_by`]): it reads and
    /// writes their personal values ([`Caller::owner`]). Private, so only that sets it.
    client_of: Option<String>,
    /// A workload identity's login: its own grant's id ([`Caller::login`]). Every login of one
    /// identity is the same principal; this tells them apart. Private, so only that sets it.
    login: Option<String>,
    /// A signed-in person's session (theirs, or an admin's): until when it proved who it is, and
    /// which environments need that ([`Caller::need_fresh`]). `None` for everything that isn't a
    /// session (the operator's token, any roll-access token, a runtime, something roll runs for
    /// someone): step-up never asks them. Private, so only [`Caller::with_step_up`] sets it.
    /// Behind an `Arc`: a caller is moved and cloned a lot, and is one pointer bigger for it.
    step_up: Option<std::sync::Arc<StepUp>>,
    /// A person (their session, an admin account's, or a token of theirs): where an environment's
    /// protection asks for approved reveals, each reveal they make there needs another person's
    /// approval first ([`crate::reveal_requests::RevealGate`], docs/secrets.md "Approved reveals").
    /// `None` for everything else (the operator's token, a token with no person, a workload
    /// identity's login, a runtime, something roll runs as someone): machines can't wait. Private,
    /// so only [`Caller::with_reveal_gate`] sets it.
    reveal_gate: Option<std::sync::Arc<crate::reveal_requests::RevealGate>>,
}

/// Whether `project`'s environment `env` needs a recent proof from a session (docs/secrets.md,
/// "Step-up"); `None`: any of the project's (a whole-project reveal, a backup).
pub(crate) type NeedsStepUp = std::sync::Arc<dyn Fn(&str, Option<&str>) -> bool + Send + Sync>;

/// The 403 a stale session gets ([`Caller::need_fresh`]): what it tried, where, and what to do.
fn step_up_required(what: &str, place: &str) -> crate::Error {
    crate::Error::StepUpRequired(format!(
        "confirm it's you first: {what} {place} needs you to have signed in or confirmed it's you in the last two hours (the dashboard asks; GET /v1/accounts/me/reauth says how), then try again"
    ))
}

/// A session's freshness and what needs it ([`Caller::step_up`]).
#[derive(Clone)]
pub(crate) struct StepUp {
    fresh_until: i64,
    needs: NeedsStepUp,
}

impl std::fmt::Debug for StepUp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StepUp").field("fresh_until", &self.fresh_until).finish_non_exhaustive()
    }
}

/// An approval from roll-access's gate, as the audit log records it (roll-secrets-chain, so an
/// export is verified with the same type).
pub use roll_secrets_chain::Approval;

/// The audit log's record of roll-access's approval.
pub(crate) fn approval(a: &roll_auth::Approved) -> Approval {
    Approval { id: a.id.to_string(), by: a.by.iter().map(|b| b.to_string()).collect(), until: a.until }
}

/// On a request roll's MCP server made for a tool call (rolld puts it there from roll-access's
/// `McpCall`): an agent's call, even on a person's own session, which never decides a person's own
/// call for others ([`Caller::in_session`]), as roll-access's gate refuses its `session_only` rows.
#[derive(Clone, Copy, Debug)]
pub struct ThroughMcp;

/// roll previews' in-process consumer: the operator's equal for an environment's branches.
pub const PREVIEWS: &str = "roll:previews";

impl Caller {
    pub fn operator() -> Caller {
        Caller { principal: "operator".into(), grants: std::sync::Arc::new(Everything), ip: None, runtime: false, approval: None, frozen: true, maker: None, session: true, mcp: false, client_of: None, login: None, step_up: None, reveal_gate: None }
    }

    /// An admin's session: the operator, with the person (`usr_…`) as the maker of what it makes.
    pub(crate) fn admin(user: &str) -> Caller {
        Caller { maker: Some(user.into()), ..Caller::operator() }
    }

    /// An in-process consumer (roll apps, previews, sandboxes, tasks): everything the caller
    /// handing out the call may do, named for the audit log. Never past a freeze: the services,
    /// checks and previews reading a leaked folder are what a freeze stops.
    pub fn consumer(name: &str) -> Caller {
        Caller { principal: name.into(), grants: std::sync::Arc::new(Everything), ip: None, runtime: true, approval: None, frozen: false, maker: None, session: false, mcp: false, client_of: None, login: None, step_up: None, reveal_gate: None }
    }

    /// A signed-in person (`usr_…`), with what they may do.
    pub(crate) fn person(user: &str, grants: std::sync::Arc<dyn Grants>) -> Caller {
        Caller { principal: user.into(), grants, ip: None, runtime: false, approval: None, frozen: true, maker: None, session: true, mcp: false, client_of: None, login: None, step_up: None, reveal_gate: None }
    }

    /// A roll-access token (`token:<id>`), with what its rules allow here.
    pub(crate) fn token(id: &str, grants: std::sync::Arc<dyn Grants>) -> Caller {
        Caller { principal: format!("token:{id}"), grants, ip: None, runtime: false, approval: None, frozen: true, maker: None, session: false, mcp: false, client_of: None, login: None, step_up: None, reveal_gate: None }
    }

    /// Something roll runs on someone's behalf that isn't a person or their token (a sync, a
    /// workload identity's login, a share link): not a runtime, never past a freeze.
    pub(crate) fn acting(principal: String, grants: std::sync::Arc<dyn Grants>) -> Caller {
        Caller { principal, grants, ip: None, runtime: false, approval: None, frozen: false, maker: None, session: false, mcp: false, client_of: None, login: None, step_up: None, reveal_gate: None }
    }

    /// This caller's access, acting as `principal` ([`Caller::acting`]): a sync runs as its maker.
    /// This caller with `user` behind it (a person's own token): they're the maker of what it
    /// registers ([`Caller::made_by`]).
    pub(crate) fn of_person(mut self, user: Option<&str>) -> Caller {
        self.maker = user.map(str::to_string);
        self
    }

    /// This caller as the client `user` signed in themselves (a consented `rlo_…` connection,
    /// [`roll_auth::Grant::consented`]: `roll login`, an MCP client they connected): their
    /// personal values are its own, as in their session. Never a token someone made (`rlt_…`),
    /// whoever made it: those go to CI and services, and a deploy would read its maker's
    /// overrides. Nor a connection nobody asked them about (a machine client's, an app their
    /// company's identity provider signed in for them).
    pub(crate) fn signed_in_by(mut self, user: Option<&str>) -> Caller {
        self.client_of = user.filter(|u| is_person(u)).map(str::to_string);
        self
    }

    pub(crate) fn acting_as(self, principal: String) -> Caller {
        Caller { principal, frozen: false, session: false, client_of: None, login: None, step_up: None, reveal_gate: None, ..self }
    }

    /// [`Caller::acting_as`] for what another product shows the person in their own request (roll
    /// apps' reveal of a service's values): the reads are theirs, so their session's step-up and
    /// their approved reveals still ask.
    pub(crate) fn shown_as(self, principal: String) -> Caller {
        let (step_up, reveal_gate) = (self.step_up.clone(), self.reveal_gate.clone());
        Caller { step_up, reveal_gate, ..self.acting_as(principal) }
    }

    /// This caller as a person's session that proved who it is until `fresh_until` (ms;
    /// `roll_auth::SignedIn::fresh_until`), with `needs` saying where that's asked.
    pub(crate) fn with_step_up(mut self, fresh_until: i64, needs: NeedsStepUp) -> Caller {
        self.step_up = Some(std::sync::Arc::new(StepUp { fresh_until, needs }));
        self
    }

    /// This caller as a person whose reveals wait on another person's approval where an
    /// environment asks for it ([`Caller::reveal_gate`]).
    pub(crate) fn with_reveal_gate(mut self, gate: std::sync::Arc<crate::reveal_requests::RevealGate>) -> Caller {
        self.reveal_gate = Some(gate);
        self
    }

    /// The approvals this caller's reveals wait on ([`Caller::need`] asks it of every reveal, the
    /// resolver of every value it hands out); `None`: none ever does.
    pub(crate) fn reveal_gate(&self) -> Option<&crate::reveal_requests::RevealGate> {
        self.reveal_gate.as_deref()
    }

    /// Refused with 403 `step_up_required` when this caller is a person's session that hasn't
    /// proved who it is lately (sudo mode's two hours, docs/accounts.md) and `env` of `project`
    /// (`None`: any of its environments) needs it (docs/secrets.md, "Step-up"): `what` is said in
    /// the refusal, which names no value. The one check every step-up guard goes through:
    /// [`Caller::need`] for a reveal, [`Caller::need_fresh_write`] for a change of values, and each
    /// guarded call that isn't one (a backup, an approval's bypass, a purge, a delete). Anything
    /// that isn't a session passes.
    pub(crate) fn need_fresh(&self, project: &str, env: Option<&str>, what: &str) -> crate::Result<()> {
        self.need_fresh_where(env, what, |needs| Ok(needs(project, env)))
    }

    /// [`Caller::need_fresh`] for changing what keys resolve to in `env`: asked in the change's own
    /// transaction by [`crate::write::apply_approved`], which every value write goes through (a set,
    /// a delete, a move, an import, a promote, a rollback, a restore, an applied change request, a
    /// link set), with the environment as that transaction reads it. An overwrite can point an app
    /// somewhere else, which is worse than a reveal.
    pub(crate) fn need_fresh_write(&self, c: &code_sql::Conn<'_>, env: &crate::envs::EnvRow, what: &str) -> crate::Result<()> {
        self.need_fresh_where(Some(&env.slug), what, |_| crate::envs::asks_step_up(c, env))
    }

    /// The refusal behind [`Caller::need_fresh`] and [`Caller::need_fresh_write`]: a stale session
    /// where `asks` says the environment (`None`: any of the project's) asks for a recent proof.
    fn need_fresh_where(&self, env: Option<&str>, what: &str, asks: impl FnOnce(&NeedsStepUp) -> crate::Result<bool>) -> crate::Result<()> {
        let Some(s) = &self.step_up else { return Ok(()) };
        if s.fresh_until > code_sql::now_ms() || !asks(&s.needs)? {
            return Ok(());
        }
        let place = match env {
            Some(e) => format!("in {e}, whose protection asks for a recent sign-in,"),
            None => "in a project whose protected environments ask for a recent sign-in".to_string(),
        };
        Err(step_up_required(what, &place))
    }

    /// [`Caller::need_fresh`] for a registration that reveals later as this caller, asked when it's
    /// made, pointed somewhere new, resumed or forced to run: a sync, a bound `roll://` reference, a
    /// key's hosts (placeholders), a gateway, a folder shared with other projects, a secret request
    /// (its answer is written as the asker: a write, the same risk as one). Its later use runs
    /// as its maker (`Secrets::maker_caller` is `acting_as`, with no session for step-up to ask), so
    /// the session registering it is asked now, for the environment it will reveal (`at.env`; none:
    /// any of the project's). What reveals now goes through [`Caller::need`] instead (a share, a
    /// backup schedule, an identity's rules). One registered before step-up was turned on keeps
    /// working, as a token made then does (docs/secrets.md, "Step-up").
    pub(crate) fn need_registration(&self, at: &Scope<'_>, what: &str) -> crate::Result<()> {
        self.need_fresh(at.project, at.env, what)
    }

    /// [`Caller::need_fresh`] wherever step-up is asked for now, for what loosens it everywhere
    /// (roll secrets' policy's `step_up_protected` turned off).
    pub(crate) fn need_fresh_now(&self, what: &str) -> crate::Result<()> {
        self.need_fresh_at(what, "on this server")
    }

    /// [`Caller::need_fresh`] whether or not step-up is asked anywhere, for what loosens a guard
    /// against people's own sessions (approved reveals turned off) or lets a workload log in (an
    /// identity made or turned on): `place` is said.
    pub(crate) fn need_fresh_at(&self, what: &str, place: &str) -> crate::Result<()> {
        match &self.step_up {
            Some(s) if s.fresh_until <= code_sql::now_ms() => Err(step_up_required(what, place)),
            _ => Ok(()),
        }
    }

    /// This caller as workload identity login `grant` (`roll_auth::Grant::id`).
    pub(crate) fn login(mut self, grant: &str) -> Caller {
        self.login = Some(grant.to_string());
        self
    }

    /// Who a long poll is counted as ([`crate::api::wait_digest`]): each login of a workload
    /// identity on its own (a fleet's pods, functions and mounts share the identity), with the
    /// identity as the ceiling's key; anyone else as [`Caller::did`] (an admin's session as its
    /// person), with no ceiling of its own.
    pub(crate) fn poll_counted_as(&self) -> (&str, Option<&str>) {
        match &self.login {
            Some(login) => (login, Some(&self.principal)),
            None => (self.did(), None),
        }
    }

    /// Whether it may be told which keys are decoys (docs/secrets.md, "Decoys"), where it's an admin
    /// ([`crate::Secrets::sees_decoys`]): a signed-in person's session (the dashboard) or the
    /// operator. Never a token, admin or not (`rlt_`, `rlo_`, a workload identity's login), an
    /// in-process consumer, a sync or anything acting for someone: a prompt-injected agent or a
    /// leaked admin token that could tell the decoys would skip them. Planting one needs it too, or
    /// a token could plant one and learn the mark by elimination. A member's session sees them only
    /// where their role manages the project (docs/members.md): a developer or a viewer gets the
    /// answers a normal key's would, as a token does.
    /// When the approval that let this request through ends (a time-boxed elevation's `until`, a
    /// rule an approval remembered for a while): what it issues lives no longer (docs/members-v1-1.md,
    /// "Ending"). `None`: no approval, or one for this request alone.
    /// This caller as `approval` let it through (an audit row names it).
    pub(crate) fn with_approval(mut self, approval: Approval) -> Caller {
        self.approval = Some(approval);
        self
    }

    pub fn approved_until(&self) -> Option<i64> {
        self.approval.as_ref().and_then(|a| a.until)
    }

    pub fn sees_decoys(&self) -> bool {
        self.session
    }

    /// Whether it's a signed-in person's session or the operator, not through roll's MCP server:
    /// what decides a person's own call for others ([`crate::Secrets::needs_session`]), never a
    /// token of any kind, nor an agent acting through the person's open session.
    pub fn in_session(&self) -> bool {
        self.session && !self.mcp
    }

    /// Whether it's a tool call through roll's MCP server ([`ThroughMcp`]).
    pub(crate) fn through_mcp_server(&self) -> bool {
        self.mcp
    }

    /// This caller as a tool call through roll's MCP server made it ([`ThroughMcp`]).
    pub fn through_mcp(mut self) -> Caller {
        self.mcp = true;
        self
    }

    /// Whether it reads past an incident's freeze where it's an admin: the operator, a signed-in
    /// person, a roll-access token, never a runtime, code nobody vetted, a sync, a login or a link.
    pub fn reads_frozen(&self) -> bool {
        self.frozen && !self.runtime && !self.grants.untrusted()
    }

    /// Whether it reads `env`'s `path` of `project` while it's frozen (`cutoff.rs`).
    pub(crate) fn passes_freeze(&self, project: &str, env: &str, path: &str) -> bool {
        self.reads_frozen() && self.allows(Action::Admin, &Scope::at(project, env, path))
    }

    /// Whether this caller may learn anything of a row's value: reveal it, see its fingerprint, or
    /// test a guess against it. A sensitive row's only reaches a runtime.
    pub fn sees(&self, project: &str, env: &str, path: &str, tags: &[String]) -> bool {
        (self.runtime || !crate::names::sensitive(tags)) && self.allows(Action::Reveal, &Scope::at(project, env, path))
    }

    /// [`Caller::sees`] of one key, wherever a fingerprint shows outside the folder's list (a
    /// change's item, a version, a request's item, a write's answer): asked key by key, so a rule
    /// limited to some keys shows only theirs. `sensitive`: the key is now, or was when this was
    /// written.
    pub fn sees_key(&self, project: &str, env: &str, path: &str, key: &str, sensitive: bool) -> bool {
        (self.runtime || !sensitive) && self.allows(Action::Reveal, &Scope::at(project, env, path).key(key))
    }

    /// The deployment's own token: the operator account with no person behind it. The one caller
    /// the audit log answers every row to (audit.rs, `personal_of`): its export is the copy the
    /// chain verifies from end to end.
    pub fn bare_operator(&self) -> bool {
        self.did() == "operator"
    }

    /// The same caller, not a runtime: sensitive values are left out (checks, sandboxes).
    pub fn not_runtime(mut self) -> Caller {
        self.runtime = false;
        self
    }

    /// This caller, kept out of `except` (a project's protected environments) whatever it may
    /// otherwise do: an untrusted one ([`Secrets::untrusted`](crate::Secrets::untrusted)), which
    /// never reads past a freeze.
    pub fn without(&self, except: Vec<String>) -> Caller {
        Caller { principal: self.principal.clone(), grants: std::sync::Arc::new(Narrowed(self.grants.clone(), Except(except))), ip: self.ip.clone(), runtime: self.runtime, approval: self.approval.clone(), frozen: false, maker: self.maker.clone(), session: false, mcp: self.mcp, client_of: self.client_of.clone(), login: self.login.clone(), step_up: self.step_up.clone(), reveal_gate: self.reveal_gate.clone() }
    }

    pub fn allows(&self, action: Action, at: &Scope<'_>) -> bool {
        self.grants.allows(action, at)
    }

    /// What the caller may be offered in folder `path` of `env` ([`Grants::offers`]): the
    /// dashboard's `can`, so it shows only actions that won't be refused. A rule limited to some
    /// keys counts (it reaches those). Never a check: every request is asked again.
    pub fn can(&self, project: &str, env: &str, path: &str) -> Vec<&'static str> {
        self.can_at(&Scope::at(project, env, path).by_key())
    }

    /// As [`Caller::can`], over a whole scope: the environment (`Scope::env`) for what acts on all
    /// of it (a rollback), the project (`Scope::whole`) for what's the project's (a decoy, reach).
    pub fn can_at(&self, at: &Scope<'_>) -> Vec<&'static str> {
        [Action::Read, Action::Reveal, Action::Write, Action::Delete, Action::Admin].into_iter().filter(|a| self.grants.offers(*a, at)).map(Action::as_str).collect()
    }

    /// As [`Caller::need`], for encryption key `name` of `project`: a grant limited to that key
    /// reaches it too.
    pub fn need_key(&self, action: Action, project: &str, name: &str) -> crate::Result<()> {
        if self.grants.reaches_key(action, project, name) {
            return Ok(());
        }
        self.need(action, &Scope::project(project).takes(Takes::Named))
    }

    /// Refused unless the caller may `action` at `at`. A reveal also asks for a session's recent
    /// proof where the environment (or, with none, any of the project's) asks for one
    /// ([`Caller::need_fresh`]), and a person's approved reveal request where it asks for those
    /// ([`Caller::reveal_gate`]): every route that hands out values, and every rule a caller
    /// writes for a token or an identity that would reveal there, comes through here.
    pub fn need(&self, action: Action, at: &Scope<'_>) -> crate::Result<()> {
        self.need_gated(action, at, Some(crate::reveal_requests::Spend::Use))
    }

    /// [`Caller::need`] that only asks that an approved reveal covers it, using none: for a call
    /// whose own refusals (a quota, a sensitive key, a missing one) come before it hands values
    /// out, which then uses it ([`Caller::spend_reveal`], or the resolver per value); and for a
    /// plan that shows fingerprints, never a value.
    pub(crate) fn need_unspent(&self, action: Action, at: &Scope<'_>) -> crate::Result<()> {
        self.need_gated(action, at, Some(crate::reveal_requests::Spend::Ask))
    }

    /// [`Caller::need`] without approved reveals: for a registration, which asks for lasting
    /// access instead ([`Caller::need_lasting`]); a look approval never pays for one.
    pub(crate) fn need_ungated(&self, action: Action, at: &Scope<'_>) -> crate::Result<()> {
        self.need_gated(action, at, None)
    }

    /// Use the approved reveal that covers `at` now, after [`Caller::need_unspent`] and the call's
    /// other refusals: the last check before its values are handed out.
    pub(crate) fn spend_reveal(&self, at: &Scope<'_>) -> crate::Result<()> {
        match &self.reveal_gate {
            Some(g) => g.pass(self, at, crate::reveal_requests::Spend::Use),
            None => Ok(()),
        }
    }

    /// Asked of every registration that reads an environment as its maker later (a sync made,
    /// edited or resumed; a reference bound; an identity's rule; hosts set; a share added; a
    /// gateway): a stale session where step-up is asked ([`Caller::need_fresh`], `what` said), and,
    /// where the environment asks for approved reveals, a `lasting` approval of the person's for
    /// exactly `l` (docs/secrets.md, "Approved reveals"), never a look's. `at.env` `None`: every
    /// environment of the project that asks, each its own approval. Answers the approvals it used,
    /// which the registration's own write records ([`crate::lasting::Lasted::record`]). Nothing asks
    /// roll's guardrails once it runs as its maker, so what they keep of `at` is refused here.
    pub(crate) fn need_lasting(&self, at: &Scope<'_>, what: &str, l: crate::reveal_requests::Lasting) -> crate::Result<crate::lasting::Lasted> {
        self.kept(Action::Reveal, at)?;
        self.need_fresh(at.project, at.env, what)?;
        match &self.reveal_gate {
            Some(g) => g.lasting(self, at.project, &crate::reveal_requests::Lasting { environment: at.env.unwrap_or_default().to_string(), ..l }),
            None => Ok(Default::default()),
        }
    }

    /// Before a write that may spend this caller's lasting approval in `project` (a link a value
    /// write adds, an import, a base): whose approvers still stand is looked up here, outside it
    /// ([`crate::reveal_requests::RevealGate::prime_lasting`]). Nothing for a caller who waits on
    /// no one.
    pub(crate) fn prime_lasting(&self, project: &str) -> crate::Result<()> {
        match &self.reveal_gate {
            Some(g) => g.prime_lasting(project),
            None => Ok(()),
        }
    }

    /// [`Caller::need_lasting`] that only asks that the approval is there, using none: a plan of
    /// what the registration would do.
    pub(crate) fn need_lasting_unspent(&self, at: &Scope<'_>, what: &str, l: crate::reveal_requests::Lasting) -> crate::Result<()> {
        self.kept(Action::Reveal, at)?;
        self.need_fresh(at.project, at.env, what)?;
        match &self.reveal_gate {
            Some(g) => g.lasting_asked(self, at.project, &crate::reveal_requests::Lasting { environment: at.env.unwrap_or_default().to_string(), ..l }),
            None => Ok(()),
        }
    }

    fn need_gated(&self, action: Action, at: &Scope<'_>, spend: Option<crate::reveal_requests::Spend>) -> crate::Result<()> {
        if self.allows(action, at) {
            // An admin's lists aren't shortened, so `allows` says yes to a look: one place is refused.
            self.kept(action, at)?;
            if action == Action::Reveal {
                self.need_fresh(at.project, at.env, "revealing values")?;
                // Where the environment asks for approved reveals, a person's needs one first,
                // used by this call (docs/secrets.md, "Approved reveals").
                if let (Some(g), Some(spend)) = (&self.reveal_gate, spend) {
                    g.pass(self, at, spend)?;
                }
            }
            return Ok(());
        }
        if !self.grants.sees(at.project) {
            return Err(crate::Error::NotFound(format!("no project {}", at.project)));
        }
        self.kept(action, at)?;
        let mut place = match (at.env, at.path) {
            (Some(e), Some(p)) if p != "/" => format!("{e}:{p}"),
            (Some(e), _) => e.to_string(),
            _ => at.project.to_string(),
        };
        // A rule that reaches the folder key by key, asked about the folder as a whole: say so.
        if at.key.is_none() && !at.by_key && self.grants.limits_keys() && self.allows(action, &at.by_key()) {
            return Err(crate::Error::Forbidden(roll_auth::scope::keys_only(&place, "this request")));
        }
        if let Some(k) = at.key {
            place = format!("{place} ({k})");
        }
        Err(crate::Error::Forbidden(format!("this token may not {} in {place}", action.as_str())))
    }

    /// Who to record as the maker of something that acts later as them: the person behind an
    /// admin's session or a person's own token, else the principal.
    pub fn made_by(&self) -> &str {
        self.maker.as_deref().unwrap_or(&self.principal)
    }

    /// The person this caller is (`usr_…`): their session, or a token of theirs (`roll login`'s
    /// connection, one they made) acting as them. Never an admin's session (the operator), a token
    /// with no person, a workload identity's login, or something roll runs as someone: what's
    /// theirs to decide stays the person's own call.
    pub(crate) fn person_behind(&self) -> Option<&str> {
        if is_person(&self.principal) {
            return Some(&self.principal);
        }
        self.maker.as_deref().filter(|m| self.principal.starts_with("token:") && is_person(m))
    }

    /// Who to record as having done something that acts later as them (a folder shared with
    /// another project, a share, a secret request, a gateway): an admin's session as its person,
    /// since the operator account would pass every later check forever; anyone else as
    /// themselves, so what a person's token does ends with the token.
    pub fn did(&self) -> &str {
        if self.principal == "operator" { self.made_by() } else { &self.principal }
    }

    /// The person whose personal overrides this caller reads and writes (`usr_…`): a signed-in
    /// person, an admin's session as its person, and a client one of them signed in as themselves
    /// ([`Caller::signed_in_by`]). Never the principal: every admin's session and
    /// the deployment's own token are `operator`, so what one of them stored the others would
    /// read. `None` for anything without a person of its own (the operator's token, a token made
    /// for CI or a service, a workload identity's login, a service, something roll runs for
    /// someone): it owns no personal value and reads only shared ones.
    pub fn owner(&self) -> Option<&str> {
        self.client_of.as_deref().or_else(|| Some(self.did()).filter(|who| is_person(who)))
    }

    /// [`Caller::owner`], or the 400 that says who owns personal values and how to be one.
    pub(crate) fn need_owner(&self) -> crate::Result<&str> {
        self.owner().ok_or_else(|| {
            crate::Error::BadRequest(format!(
                "{} can't own personal values: a personal value belongs to a signed-in person. Sign in as yourself to set or read one (`roll login`, or the dashboard): a token made for CI or a service (`rlt_…`), a workload identity's login and the operator's token never do",
                self.did()
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The columns that say who made or did something: whatever acts later reads them. `consumer`
    /// is who a lease or a placeholder is for, which offboarding reads too (members.rs).
    const MAKER_COLUMNS: &[&str] = &["created_by", "issued_by", "maker", "asked_by", "set_by", "made_by", "requested_by", "updated_by", "consumer"];

    /// Where `src` (file `file`, its tests left out) writes a maker column from a caller's
    /// `principal`, which is `operator` for every admin's session: `file: table.column` for an
    /// INSERT or UPDATE binding it (directly, or through a `let` in the same function), `file:
    /// .column` for a field set from it (a row's answer, or the arguments an insert takes), and
    /// `file: secrets.owner` where a line of code reads a principal while it says `personal` or
    /// `owner`: a personal value's owner (`secrets.owner`, `versions.owner`) never reaches its
    /// INSERT as a bind named `principal`, so it's found where it's chosen.
    ///
    /// It reads text, one statement or field at a time, and follows nothing: a principal handed to
    /// a function that does the write (`retire(…, &caller.principal, …)`), a closure's or a
    /// function's result, a column outside [`MAKER_COLUMNS`], a read (`WHERE … = ?` with a
    /// principal) and other crates are all unseen. It catches the shapes that went wrong before;
    /// a new maker column is still read by hand.
    fn principal_makers(file: &str, src: &str) -> Vec<String> {
        // Built once for every file: built per file and statement, unoptimised, they took seconds.
        static SCAN: std::sync::LazyLock<[regex::Regex; 4]> = std::sync::LazyLock::new(|| {
            [r"\bprincipal\b", r#""(?:INSERT(?: OR \w+)? INTO|UPDATE) (\w+)\b((?:[^"\\]|\\.)*)""#, format!(r"\b({})\s*:\s*([^,}}\n;]*)", MAKER_COLUMNS.join("|")).as_str(), r"(?i)personal|\bowner\b"].map(|re| regex::Regex::new(re).unwrap())
        });
        static COLUMNS: std::sync::LazyLock<Vec<(&str, regex::Regex)>> = std::sync::LazyLock::new(|| MAKER_COLUMNS.iter().map(|&c| (c, regex::Regex::new(&format!(r"\b{c}\b")).unwrap())).collect());
        let [principal, statement, field, personal] = &*SCAN;
        let src = src.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        let mut found = vec![];
        let mut lets: std::collections::HashMap<&str, regex::Regex> = Default::default();
        for m in statement.captures_iter(src) {
            let (whole, table, sql) = (m.get(0).unwrap(), &m[1], &m[2]);
            let cols: Vec<&str> = COLUMNS.iter().filter(|(_, re)| re.is_match(sql)).map(|&(c, _)| c).collect();
            if cols.is_empty() {
                continue;
            }
            // Its binds: the `[…]` or `params![…]` right after it.
            let rest = &src[whole.end()..];
            let Some(open) = rest.find('[').filter(|&i| i < 200) else { continue };
            let (mut depth, mut close) = (0, open);
            for (i, ch) in rest[open..].char_indices() {
                depth += match ch { '[' => 1, ']' => -1, _ => 0 };
                if depth == 0 {
                    close = open + i;
                    break;
                }
            }
            let binds = &rest[open + 1..close];
            let body = &src[src[..whole.start()].rfind("fn ").unwrap_or(0)..whole.start()];
            let through_let = binds.split(',').map(|b| b.trim().trim_start_matches('&')).filter(|b| !b.is_empty() && b.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')).any(|b| {
                let re = lets.entry(b).or_insert_with(|| regex::Regex::new(&format!(r"let (?:mut )?{b}\b[^=;]*=([^;]*);")).unwrap());
                re.captures_iter(body).any(|l| principal.is_match(&l[1]))
            });
            if principal.is_match(binds) || through_let {
                found.extend(cols.iter().map(|c| format!("{file}: {table}.{c}")));
            }
        }
        for m in field.captures_iter(src) {
            if principal.is_match(&m[2]) {
                found.push(format!("{file}: .{}", &m[1]));
            }
        }
        if src.lines().map(str::trim_start).any(|l| l.contains("principal") && !l.starts_with("//") && personal.is_match(l) && principal.is_match(l)) {
            found.push(format!("{file}: secrets.owner"));
        }
        found
    }

    /// No maker column is written from `caller.principal`: an admin's session would be recorded as
    /// `operator`, which every later check passes forever (`Caller::did`, `made_by` or `maker_of`
    /// instead). `maker-not-did.txt` lists the reviewed exceptions, and what the scan can't see
    /// ([`principal_makers`]). The same goes for a personal value's owner, which is [`Caller::owner`] (a
    /// person): owned by `operator`, every admin's session and the deployment's token read it. The
    /// canary is what reviews found in Nov 2026 (ACME bindings, placeholders and leases; then
    /// personal values), as they were.
    #[test]
    fn no_maker_column_is_written_from_a_callers_principal() {
        const CANARY: &str = r#"
    fn add_binding() {
            c.execute(
                "INSERT INTO acme_bindings (id, ca_id, project_id, hmac, label, names, expires_at, created_at, created_by) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![id, ca, project, sealed, label, names_json, expires_at, now, caller.principal],
            )?;
    }
    fn resolve() {
            let how = crate::placeholders::Issue { consumer: &who, issued_by: &caller.principal, resource: None };
    }
    fn finish() {
        let by = self.caller.principal.clone();
        let res = self.s.db.write(|c| {
                c.execute(
                    "INSERT INTO leases (id, project_id, consumer, issued_by) VALUES (?, ?, ?, ?)",
                    params![id, project, consumer, by],
                )?;
    }
    fn items() {
            SecretType::Personal if caller.personal() => Ok(caller.principal.clone()),
    }
"#;
        assert_eq!(principal_makers("canary.rs", CANARY), ["canary.rs: acme_bindings.created_by", "canary.rs: leases.issued_by", "canary.rs: leases.consumer", "canary.rs: .issued_by", "canary.rs: secrets.owner"]);
        // Each shape personal values had: the view's, the digest's, the history's.
        for was in ["let principal = (!shared && caller.personal()).then_some(caller.principal.as_str());", "let person = if caller.personal() { caller.principal.clone() } else { String::new() };", "Some(SecretType::Personal) => caller.principal.clone(),", "let owner = principal.unwrap_or(\"\");"] {
            assert_eq!(principal_makers("canary.rs", was), ["canary.rs: secrets.owner"], "{was}");
        }
        let list = include_str!("maker-not-did.txt");
        let allowed: std::collections::BTreeSet<&str> = list.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()).map(|l| l.rsplit_once(": ").expect("`file.rs: table.column: why`").0).collect();
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = std::collections::BTreeSet::new();
        let mut dirs = vec![src.clone()];
        while let Some(dir) = dirs.pop() {
            for e in std::fs::read_dir(&dir).unwrap() {
                let path = e.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|x| x == "rs") {
                    let file = path.strip_prefix(&src).unwrap().to_string_lossy().into_owned();
                    found.extend(principal_makers(&file, &std::fs::read_to_string(&path).unwrap()));
                }
            }
        }
        // A field set from `principal` is reviewed with its file's statement for that column.
        let listed = |f: &String| allowed.contains(f.as_str()) || f.split_once(": .").is_some_and(|(file, col)| allowed.iter().any(|a| a.starts_with(&format!("{file}: ")) && a.ends_with(&format!(".{col}"))));
        let new: Vec<&String> = found.iter().filter(|f| !listed(f)).collect();
        assert!(new.is_empty(), "a maker column written from a caller's principal records an admin's session as `operator`: store `caller.did()` (or `made_by()`), or add a reviewed line to maker-not-did.txt: {new:?}");
        let stale: Vec<&&str> = allowed.iter().filter(|a| !found.contains(**a)).collect();
        assert!(stale.is_empty(), "lines in maker-not-did.txt that nothing matches any more: {stale:?}");
    }

    #[test]
    fn a_secrets_rule_names_its_project_environments_folders_and_actions() {
        let r = rule("prj_a", Some(vec!["production".into()]), Some(vec!["/api".into()]), &[Action::Read, Action::Reveal]);
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["product"], "secrets");
        assert_eq!(json["resources"], serde_json::json!([{ "project": "prj_a" }]));
        assert_eq!((json["environments"].clone(), json["paths"].clone()), (serde_json::json!(["production"]), serde_json::json!(["/api"])));
        assert_eq!(json["actions"], serde_json::json!({ "read": "allow", "reveal": "allow" }));
    }
}
