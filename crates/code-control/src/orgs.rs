//! Orgs in roll code (docs/orgs.md): an org is a roll code owner of kind `org` made and named by
//! the workspace's org, and what a signed-in person may do with its repos is their org role and
//! the org's base permission, read on every request ([`OrgReach`], set by rolld). Nothing here is
//! cached: a role or base permission changed counts on the next request.

use crate::model::{Owner, OwnerKind, RepoRow};
use crate::db::now;
use crate::{Caller, Code, Error, Result, names, new_id};
use code_sql::OptionalExtension;
use std::collections::BTreeMap;
use std::sync::Arc;

/// What a person may do to an org's repos (its base permission, or `admin` for its owners and
/// admins), weakest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RepoPermission {
    Read,
    Write,
    Admin,
}

impl RepoPermission {
    /// `read`, `write`, `admin`; anything else (`none`) is nothing.
    pub fn parse(s: &str) -> Option<RepoPermission> {
        match s {
            "read" => Some(RepoPermission::Read),
            "write" => Some(RepoPermission::Write),
            "admin" => Some(RepoPermission::Admin),
            _ => None,
        }
    }
}

/// A person's reach into one org's roll code owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OrgAccess {
    /// What they may do to its repos (`None`: nothing more than anyone).
    pub repos: Option<RepoPermission>,
    /// They manage the owner (its tokens, review apps, providers, repos made under it): the org's
    /// owners and admins.
    pub manages: bool,
}

/// A caller's orgs, by their roll code owner's id (`own_…`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Orgs(pub Arc<BTreeMap<String, OrgAccess>>);

impl Orgs {
    pub fn get(&self, owner_id: &str) -> Option<OrgAccess> {
        self.0.get(owner_id).copied()
    }
}

/// Why a name nobody has isn't somebody's to take ([`OrgReach::name_kept`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameKept {
    pub message: String,
    /// A well-known one: whoever proves that this domain is theirs takes it.
    pub domain: Option<String>,
}

/// What a signed-in person (`usr_…`) reaches of each org they're in, as the workspace has it now
/// (rolld answers). Asked on every request roll code serves them; a failed lookup is a 503.
pub trait OrgReach: Send + Sync {
    fn orgs(&self, user: &str) -> std::result::Result<Orgs, String>;

    /// Whether `user` is still signed in with the session `session` (`ses_…`), and still roll's
    /// admin where `admin` says they were: a sandbox's preview lets a browser in only so long
    /// (`agents/sandbox/ports.rs`).
    fn login_live(&self, _user: &str, _session: &str, _admin: bool) -> std::result::Result<bool, String> {
        Ok(true)
    }

    /// [`OrgReach::orgs`] of the person whose roll code owner is `code_owner` (`own_…`): a bot's
    /// asker or person (docs/code/bots.md §4.1), known to roll code only by their owner.
    fn orgs_of_owner(&self, _code_owner: &str) -> std::result::Result<Orgs, String> {
        Ok(Orgs::default())
    }

    /// [`OrgReach::orgs_of_owner`] for a bot's person cap only (docs/code/bots.md §4.1): roll's
    /// admin there also owns roll's own orgs, which their session reaches only as the operator.
    /// Beside it, only naming commits' authors (`authors.rs`) and keeping a repo shared with an org
    /// while its owner is in it (`collaborators.rs`) read it: every other later act of a person's
    /// keeps their memberships alone.
    fn bot_orgs_of_owner(&self, code_owner: &str) -> std::result::Result<Orgs, String> {
        self.orgs_of_owner(code_owner)
    }

    /// The orgs the person whose roll code owner is `code_owner` (`own_…`) shows on their profile:
    /// the memberships they made public (docs/orgs.md). Asked on every profile read.
    fn public_orgs(&self, _code_owner: &str) -> std::result::Result<Vec<PublicOrg>, String> {
        Ok(Vec::new())
    }

    /// The people of the org whose roll code owner is `code_owner`, for its page: how many members
    /// it has, and at most `limit` of them to name. `all` is asked only for a caller who is in the
    /// org; otherwise only the members who made their membership public are named.
    fn people(&self, _code_owner: &str, _all: bool, _limit: usize) -> std::result::Result<OrgPeople, String> {
        Ok(OrgPeople::default())
    }

    /// The orgs the one whose roll code owner is `code_owner` is affiliated with, for its page
    /// (docs/orgs.md, "Affiliated organisations"): those it shows to everyone, and for `viewer` (a
    /// person's roll code owner) also those they may know of.
    fn affiliations(&self, _code_owner: &str, _viewer: Option<&str>) -> std::result::Result<Affiliations, String> {
        Ok(Affiliations::default())
    }

    /// Whether the org whose roll code owner is `code_owner` lets its members' own machines work
    /// on its repos (the org's setting, default on; docs/code/agents.md, "Agents in roll code");
    /// `None` for an owner that's no org's. Asked on every grant and every use of one.
    fn member_machines(&self, _code_owner: &str) -> std::result::Result<Option<bool>, String> {
        Ok(None)
    }

    /// Why `name`, which no owner has, isn't `viewer`'s (a person's roll code owner) to take
    /// (docs/orgs.md, "Names"): an org had it until lately, or it's a well-known one.
    fn name_kept(&self, _name: &str, _viewer: Option<&str>) -> std::result::Result<Option<NameKept>, String> {
        Ok(None)
    }

    /// Make an org named `name` for the person whose roll code owner is `code_owner`, as them (the
    /// workspace's `POST /v1/orgs` with their own account as its maker and owner, docs/orgs.md):
    /// only ever on that person's own yes in their signed-in session (docs/code/bots.md §4.7).
    fn make_org(&self, _code_owner: &str, _name: &str, _display_name: &str) -> std::result::Result<MadeOrg, OrgRefusal> {
        Err(OrgRefusal { status: 503, code: "unavailable".into(), message: "orgs aren't made here".into() })
    }
}

/// An org [`OrgReach::make_org`] made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MadeOrg {
    /// `org_…`.
    pub id: String,
    pub name: String,
    pub display_name: String,
    /// Its roll code owner (`own_…`).
    pub code_owner: Option<String>,
}

/// Why [`OrgReach::make_org`] made nothing: an HTTP status, a code and words a person can read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrgRefusal {
    pub status: u16,
    pub code: String,
    pub message: String,
}

/// The orgs an org is affiliated with, as its page shows them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Affiliations {
    /// The one it's affiliated with.
    pub parent: Option<AffiliatedOrg>,
    /// Those affiliated with it, by name.
    pub orgs: Vec<AffiliatedOrg>,
}

/// An org on another's page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AffiliatedOrg {
    /// Its roll code owner (`own_…`).
    pub code_owner: String,
    pub members: u64,
    /// Everyone sees it there; `false`: only this viewer and others who may know.
    pub public: bool,
}

/// An org's people, as its page shows them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OrgPeople {
    /// How many members the org has, shown or not.
    pub count: u64,
    /// The members to name.
    pub members: Vec<OrgPerson>,
}

/// A member an org's page names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrgPerson {
    /// Their roll code owner (`own_…`).
    pub code_owner: String,
    /// They're one of the org's owners.
    pub owner: bool,
}

/// An org a person shows on their profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicOrg {
    /// The org's roll code owner (`own_…`).
    pub code_owner: String,
    /// How many members the org has.
    pub members: u64,
}

impl Caller {
    /// The caller's reach into owner `owner_id` as one of its org's members.
    pub fn org(&self, owner_id: &str) -> Option<OrgAccess> {
        match self {
            Caller::Owner { orgs, .. } => orgs.get(owner_id),
            _ => None,
        }
    }

    /// What the caller may do to `owner_id`'s repos as one of its org's members.
    pub fn repo_permission(&self, owner_id: &str) -> Option<RepoPermission> {
        self.org(owner_id).and_then(|o| o.repos)
    }

    /// What the caller may do to repo `repo_id` as its collaborator (docs/code/collaborators.md):
    /// a signed-in person's accepted invitation, read on the request.
    pub fn repo_grant(&self, repo_id: &str) -> Option<RepoPermission> {
        match self {
            Caller::Owner { repos, bot: None, .. } => repos.get(repo_id),
            _ => None,
        }
    }
}

impl Code {
    /// Plug in the workspace's orgs (rolld).
    pub fn set_org_reach(&self, r: Arc<dyn OrgReach>) {
        let _ = self.org_reach.set(r);
    }

    /// `user`'s orgs, now.
    pub(crate) fn orgs_of(&self, user: &str) -> Result<Orgs> {
        match self.org_reach.get() {
            None => Ok(Orgs::default()),
            Some(r) => r.orgs(user).map_err(|e| Error::Unavailable(format!("reading orgs: {e}"))),
        }
    }

    /// The orgs of the person whose roll code owner is `owner_id`, now.
    pub(crate) fn orgs_of_owner(&self, owner_id: &str) -> Result<Orgs> {
        match self.org_reach.get() {
            None => Ok(Orgs::default()),
            Some(r) => r.orgs_of_owner(owner_id).map_err(|e| Error::Unavailable(format!("reading orgs: {e}"))),
        }
    }

    /// [`Code::orgs_of_owner`] for a bot's person cap ([`OrgReach::bot_orgs_of_owner`]), now.
    pub(crate) fn bot_orgs_of_owner(&self, owner_id: &str) -> Result<Orgs> {
        match self.org_reach.get() {
            None => Ok(Orgs::default()),
            Some(r) => r.bot_orgs_of_owner(owner_id).map_err(|e| Error::Unavailable(format!("reading orgs: {e}"))),
        }
    }

    /// Whether owner `owner_id`'s repos open on machines that aren't its own (its org's setting,
    /// [`OrgReach::member_machines`]): yes for an owner that's no org's, now.
    pub(crate) fn member_machines(&self, owner_id: &str) -> Result<bool> {
        match self.org_reach.get() {
            None => Ok(true),
            Some(r) => Ok(r.member_machines(owner_id).map_err(|e| Error::Unavailable(format!("reading orgs: {e}")))?.unwrap_or(true)),
        }
    }

    /// Make an org for the person whose roll code owner is `code_owner`, as them ([`OrgReach::make_org`]).
    pub(crate) fn make_org(&self, code_owner: &str, name: &str, display_name: &str) -> Result<MadeOrg> {
        let Some(r) = self.org_reach.get() else { return Err(Error::Unavailable("orgs aren't made here".into())) };
        r.make_org(code_owner, name, display_name).map_err(|e| match e.status {
            409 => Error::Coded(409, "name_taken", e.message),
            400 => Error::Coded(400, "bad_name", e.message),
            403 | 429 => Error::Coded(e.status, "refused", e.message),
            _ => Error::Unavailable(e.message),
        })
    }

    /// Why `name` is kept from `viewer` ([`OrgReach::name_kept`]), now.
    pub(crate) fn name_kept(&self, name: &str, viewer: Option<&str>) -> Result<Option<NameKept>> {
        match self.org_reach.get() {
            None => Ok(None),
            Some(r) => r.name_kept(name, viewer).map_err(|e| Error::Unavailable(format!("reading orgs: {e}"))),
        }
    }

    /// Whether `name` could be a new org's owner: `Unprocessable` when it isn't a valid owner name
    /// or is reserved (roll's own names are the `operator`'s), `Conflict` when an owner has it.
    pub fn check_org_owner_name(&self, name: &str, operator: bool) -> Result<String> {
        let n = names::owner_as(name, operator).map_err(|(_, msg)| Error::Unprocessable(msg))?;
        if self.db.owner(&n)?.is_some() {
            return Err(Error::Conflict(format!("{n} is taken")));
        }
        Ok(n)
    }

    /// The roll code owner of a new org (kind `org`): its id. One of roll's own names (the
    /// operator's) takes the others that no owner has as its redirects.
    pub fn create_org_owner(&self, name: &str, display_name: &str, operator: bool) -> Result<String> {
        let name = self.check_org_owner_name(name, operator)?;
        let o = Owner {
            id: new_id("own"),
            display_name: Some(display_name.trim()).filter(|d| !d.is_empty()).unwrap_or(&name).chars().take(100).collect(),
            name,
            kind: OwnerKind::Org,
            bio: None,
            url: None,
            created_at: now(),
            repos_count: 0,
            show_usage: false,
        };
        if !self.db.insert_owner(&o)? {
            return Err(Error::Conflict(format!("{} is taken", o.name)));
        }
        self.redirect_roll_own(&o.id, &o.name)?;
        Ok(o.id)
    }

    /// When owner `id` is named one of roll's own names, the others that no owner has lead to it.
    fn redirect_roll_own(&self, id: &str, name: &str) -> Result<()> {
        if names::ROLL_OWN.contains(&name) {
            let others: Vec<&str> = names::ROLL_OWN.iter().copied().filter(|n| *n != name).collect();
            self.db.redirect_free_names(id, &others)?;
        }
        Ok(())
    }

    /// Rename owner `id` (an org's, renamed in the workspace): its old name leads to it, and its
    /// repos' old full names answer where they are now.
    pub fn rename_owner(&self, id: &str, name: &str, operator: bool) -> Result<()> {
        let n = names::owner_as(name, operator).map_err(|(_, msg)| Error::Unprocessable(msg))?;
        if !self.db.rename_owner(id, &n)? {
            return Err(Error::Conflict(format!("{n} is taken")));
        }
        self.redirect_roll_own(id, &n)
    }

    /// Whether something real is under owner `id`: code in a repo, a bot, or a machine (its agents',
    /// its sandboxes', its model gateway's).
    pub fn owner_in_use(&self, id: &str) -> Result<bool> {
        let any = |t: &str, live: &str| self.db.sql().query_row(&format!("SELECT 1 FROM {t} WHERE owner_id = ?{live} LIMIT 1"), [id], |r| r.get::<_, i64>(0)).optional();
        if any("bots", "")?.is_some() || any("agent_machines", " AND revoked_at IS NULL")?.is_some() {
            return Ok(true);
        }
        for r in self.db.repos(Some(id))? {
            if self.head(&r)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// How many repos owner `id` holds.
    pub fn owner_repo_count(&self, id: &str) -> Result<u64> {
        Ok(self.db.count_owner_repos(id)?)
    }

    /// Delete owner `id` (an empty org's): refused while it holds a repo.
    pub fn delete_owner(&self, id: &str) -> Result<()> {
        if !self.db.delete_owner(id)? {
            return Err(Error::Conflict("the owner still has repositories".into()));
        }
        Ok(())
    }

    /// `POST /repos/{owner}/{repo}/transfer {owner}`: move a repo to another owner (an org) by
    /// someone who manages both: `admin` on the repo alone (an org whose base permission is
    /// `admin`) never takes it from its owner. Its name must be free there; the old full name
    /// redirects.
    pub fn transfer_repo(&self, caller: &Caller, owner: &str, name: &str, to: &str) -> Result<RepoRow> {
        let r = self.writable(caller, owner, name)?;
        self.check_manage(caller, &r)?;
        if !Self::manages(caller, &r.owner_id) {
            return Err(Error::Forbidden(format!("only {}'s owners and admins move {} out of it", r.owner, r.name)));
        }
        if to.is_empty() {
            return Err(Error::Invalid("owner is required".into()));
        }
        let target = self.owner_or_404(to)?;
        if !Self::manages(caller, &target.id) {
            return Err(Error::Forbidden(format!("a repository moves only to an owner you manage, not {}", target.name)));
        }
        if target.id == r.owner_id {
            return Ok(r);
        }
        match self.db.transfer_repo(&r, &target.id)? {
            crate::db::NameClaim::Claimed => {}
            crate::db::NameClaim::Taken => return Err(Error::Conflict(format!("{}/{} already exists", target.name, r.name))),
            crate::db::NameClaim::Held(held) => return Err(Error::Conflict(format!("{}/{} is an old name of {held}", target.name, r.name))),
        }
        if r.github.is_some() {
            // The pickers' GitHub repos go by owner.
            self.lookups_changed(&r.owner_id, "github");
            self.lookups_changed(&target.id, "github");
        }
        self.repo_by_id(&r.id)
    }
}
