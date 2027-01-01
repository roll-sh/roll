//! Workspace projects in rolld (docs/workspace.md). Always on: not a product in `ROLL_PRODUCTS`.
//!
//! On a node of its own the data is `workspace.db` under `--home`; with the system database
//! (`ROLL_SYSTEM_DATABASE`) it's that database's `workspace` schema, which every node shares
//! without leases (each read-then-write is one transaction).

use crate::products::{Product, Products};
use roll_workspace::Kind;
use std::path::Path;
use std::sync::Arc;

pub fn open(args: &crate::Args, home: &Path) -> anyhow::Result<Arc<roll_workspace::Workspace>> {
    let target = match args.code.cluster.system_database.as_deref().filter(|u| !u.is_empty()) {
        Some(url) => code_sql::Target::Postgres { url: url.to_string(), schema: "workspace".into() },
        None => code_sql::Target::Sqlite(home.join("workspace.db")),
    };
    let pg = code_sql::PgOptions { max_connections: args.db_budget()?.workspace, ca: args.code.code_db_ca.clone(), ..Default::default() };
    // Opening blocks on the database.
    Ok(Arc::new(steps::aside(|| roll_workspace::Workspace::open(&target, pg))?))
}

/// The kinds of the products that aren't released and are off here ([`roll_workspace::Workspace::not_yet`]).
pub fn not_yet(on: Products) -> Vec<Kind> {
    let off = |k: &Kind| Product::UNRELEASED.iter().any(|p| !on.on(*p) && p.name() == k.product());
    Kind::ALL.into_iter().filter(off).collect()
}

/// The kinds that are `products`' resources.
pub fn kinds_of(products: Products) -> Vec<Kind> {
    Kind::ALL.into_iter().filter(|k| products.iter().any(|p| p.name() == k.product())).collect()
}

/// An org's roll code owner (docs/orgs.md): the org's name is a roll code owner's, in one namespace
/// with people's handles, and the owner is made, renamed and deleted with the org. Without roll
/// code on this node an org has no owner (it holds projects only), and its name is checked
/// against people's handles alone.
pub struct OrgOwners {
    pub code: Option<Arc<code_control::Code>>,
    pub accounts: Arc<roll_accounts::Accounts>,
    /// roll packages, once it's open: an org whose owner holds packages isn't deleted.
    pub packages: crate::access::PackagesSlot,
}

fn refusal(e: code_control::Error) -> roll_workspace::Refusal {
    let (status, code) = match &e {
        code_control::Error::Conflict(_) => (409, "taken"),
        code_control::Error::Unprocessable(_) | code_control::Error::Invalid(_) => (400, "invalid"),
        code_control::Error::Unavailable(_) => (503, "unavailable"),
        _ => (500, "internal"),
    };
    roll_workspace::Refusal { status, code: code.into(), message: e.to_string() }
}

impl roll_workspace::OrgOwners for OrgOwners {
    fn check_name(&self, name: &str, operator: bool) -> Result<(), roll_workspace::Refusal> {
        let taken = |m: String| roll_workspace::Refusal { status: 409, code: "taken".into(), message: m };
        match self.accounts.user_by_handle(name) {
            Ok(None) => {}
            Ok(Some(_)) => return Err(taken(format!("{name} is taken"))),
            Err(e) => return Err(roll_workspace::Refusal { status: 503, code: "unavailable".into(), message: format!("reading accounts: {e}") }),
        }
        match &self.code {
            Some(c) => c.check_org_owner_name(name, operator).map(|_| ()).map_err(refusal),
            None => code_control::names::owner_as(name, operator).map(|_| ()).map_err(|(_, m)| roll_workspace::Refusal { status: 400, code: "invalid".into(), message: m }),
        }
    }

    fn create(&self, name: &str, display_name: &str, operator: bool) -> Result<String, roll_workspace::Refusal> {
        match &self.code {
            Some(c) => c.create_org_owner(name, display_name, operator).map_err(refusal),
            None => Err(roll_workspace::Refusal { status: 503, code: "unavailable".into(), message: "roll code isn't running here".into() }),
        }
    }

    fn rename(&self, code_owner: &str, name: &str, operator: bool) -> Result<(), roll_workspace::Refusal> {
        self.code.as_ref().map_or(Ok(()), |c| c.rename_owner(code_owner, name, operator).map_err(refusal))
    }

    /// Asked before an org is deleted: its owner's packages (the trash's too) hold it back as its
    /// repos do, with their own answer.
    fn repos(&self, code_owner: &str) -> Result<u64, roll_workspace::Refusal> {
        if let Some(p) = self.packages.0.get() {
            let n = p.count_of_owner(code_owner).map_err(|e| roll_workspace::Refusal { status: 503, code: "unavailable".into(), message: format!("reading packages: {e}") })?;
            if n > 0 {
                return Err(roll_workspace::Refusal { status: 409, code: "not_empty".into(), message: format!("the org still has {n} package{}: delete {} first (a deleted package leaves the trash after 7 days)", if n == 1 { "" } else { "s" }, if n == 1 { "it" } else { "them" }) });
            }
        }
        self.code.as_ref().map_or(Ok(0), |c| c.owner_repo_count(code_owner).map_err(refusal))
    }

    fn delete(&self, code_owner: &str) -> Result<(), roll_workspace::Refusal> {
        self.code.as_ref().map_or(Ok(()), |c| c.delete_owner(code_owner).map_err(refusal))
    }
}

/// What's in an org, for its name (docs/orgs.md, "Names"), and where its owners hear of it.
pub struct OrgUse {
    pub code: Option<Arc<code_control::Code>>,
    pub packages: crate::access::PackagesSlot,
    /// Without billing roll is somebody's own: names there are the operator's to free.
    pub billing: Arc<roll_billing::Billing>,
    pub notify: Arc<roll_notify::Notify>,
}

impl roll_workspace::unused::OrgUse for OrgUse {
    fn in_use(&self, id: &str, code_owner: Option<&str>) -> Result<bool, String> {
        let payer = self.billing.payer(id).map_err(|e| e.to_string())?;
        if self.billing.unlimited(&payer).map_err(|e| e.to_string())? || self.billing.bars_paying_for(&payer).map_err(|e| e.to_string())?.is_some() {
            return Ok(true);
        }
        let Some(owner) = code_owner else { return Ok(false) };
        if let Some(p) = self.packages.0.get()
            && p.count_of_owner(owner).map_err(|e| e.to_string())? > 0
        {
            return Ok(true);
        }
        self.code.as_ref().map_or(Ok(false), |c| c.owner_in_use(owner).map_err(|e| e.to_string()))
    }

    fn tell(&self, id: &str, name: &str, news: roll_workspace::unused::NameNews) -> Result<(), String> {
        use roll_workspace::unused::NameNews;
        let source = format!("org-name:{id}:");
        let wrong = match news {
            NameNews::Free => return self.notify.forget(id, &source).map_err(|e| e.to_string()),
            NameNews::Kept => Vec::new(),
            NameNews::FreeAt(at) => {
                let day = chrono::DateTime::from_timestamp_millis(at).map(|d| d.format("%-d %B").to_string()).unwrap_or_default();
                vec![roll_notify::Notice {
                    topic: &roll_notify::ORG_NAME_UNUSED,
                    key: format!("{source}{name}"),
                    title: format!("The name {name} comes free on {day}"),
                    text: "Nothing is in the organisation, so somebody else can take its name from then. Put something in it and it keeps the name: a repository with code, an app, a database. Otherwise the organisation stays, under another name.".into(),
                    detail: None,
                    // Where something can be put in it.
                    path: format!("/{name}?tab=repositories"),
                    people: Vec::new(),
                    admins: true,
                    wait_ms: 0,
                }]
            }
        };
        self.notify.sync(id, &source, &wrong).map_err(|e| e.to_string())
    }
}

/// Free the names of orgs with nothing in them, every ten minutes on the node that leads; the
/// first time once everything that could be in one has started.
pub fn sweep_unused_orgs(workspace: Arc<roll_workspace::Workspace>, cluster: Arc<roll_cluster::Cluster>) {
    tokio::spawn(async move {
        code_sql::started().await;
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(600)).await;
            let (ws, cluster) = (workspace.clone(), cluster.clone());
            let now = chrono::Utc::now().timestamp_millis();
            match tokio::task::spawn_blocking(move || if cluster.singleton("workspace:names") { ws.sweep_unused_orgs(now) } else { Ok(0) }).await {
                Ok(Err(e)) => tracing::warn!(error = %e, "workspace: looking for orgs with nothing in them failed; tried again"),
                Err(e) => tracing::warn!(error = %e, "workspace: looking for orgs with nothing in them stopped; tried again"),
                Ok(Ok(_)) => {}
            }
        }
    });
}

/// What a signed-in person reaches of their orgs' roll code owners, for roll code on every request
/// (docs/orgs.md): an org's owners and admins manage its owner and are admins of its repos; its
/// members have its base permission.
pub struct OrgReach {
    pub workspace: Arc<roll_workspace::Workspace>,
    pub accounts: Arc<roll_accounts::Accounts>,
}

impl code_control::OrgReach for OrgReach {
    fn orgs(&self, user: &str) -> Result<code_control::Orgs, String> {
        let reach = self.workspace.org_reach(user).map_err(|e| e.to_string())?;
        let map = reach
            .into_iter()
            .map(|r| {
                let manages = r.role >= roll_workspace::OrgRole::Admin;
                let repos = if manages { Some(code_control::RepoPermission::Admin) } else { code_control::RepoPermission::parse(&r.base_repo) };
                (r.code_owner, code_control::OrgAccess { repos, manages })
            })
            .collect();
        Ok(code_control::Orgs(Arc::new(map)))
    }

    fn login_live(&self, user: &str, session: &str, admin: bool) -> Result<bool, String> {
        let live = self.accounts.session_live(user, session).map_err(|e| e.to_string())?;
        Ok(live && (!admin || self.accounts.user(user).map_err(|e| e.to_string())?.admin))
    }

    /// The orgs of the person behind a roll code owner (a bot's asker or person, docs/code/bots.md
    /// §4.1): as [`Self::orgs`] for their account; nothing for an owner that's no one's.
    fn orgs_of_owner(&self, code_owner: &str) -> Result<code_control::Orgs, String> {
        match self.accounts.user_of_code_owner(code_owner).map_err(|e| e.to_string())? {
            Some(user) => self.orgs(&user),
            None => Ok(code_control::Orgs::default()),
        }
    }

    /// A bot's person cap (docs/code/bots.md §4.1): [`Self::orgs_of_owner`], and for roll's admin
    /// (now, still signing in) roll's own orgs as their owner: roll's own names and the orgs the
    /// operator's token made, which their session reaches only as the operator. An org a person
    /// made, an admin or not, is never one, so a customer's org stays its members'.
    fn bot_orgs_of_owner(&self, code_owner: &str) -> Result<code_control::Orgs, String> {
        let Some(user) = self.accounts.user_of_code_owner(code_owner).map_err(|e| e.to_string())? else { return Ok(code_control::Orgs::default()) };
        let orgs = self.orgs(&user)?;
        let admin = match self.accounts.user(&user) {
            Ok(u) => u.admin && !u.disabled,
            Err(roll_accounts::Error::NotFound(_)) => false,
            Err(e) => return Err(e.to_string()),
        };
        if !admin {
            return Ok(orgs);
        }
        let mut map = (*orgs.0).clone();
        for owner in self.workspace.operator_orgs(code_control::names::ROLL_OWN).map_err(|e| e.to_string())? {
            map.insert(owner, code_control::OrgAccess { repos: Some(code_control::RepoPermission::Admin), manages: true });
        }
        Ok(code_control::Orgs(Arc::new(map)))
    }

    /// The orgs the person behind a roll code owner shows on their profile: their own choice, per
    /// membership (`PATCH /v1/orgs/{org}/members/me`).
    fn public_orgs(&self, code_owner: &str) -> Result<Vec<code_control::PublicOrg>, String> {
        let Some(user) = self.accounts.user_of_code_owner(code_owner).map_err(|e| e.to_string())? else { return Ok(Vec::new()) };
        let shown = self.workspace.public_orgs(&user).map_err(|e| e.to_string())?;
        Ok(shown.into_iter().map(|(code_owner, members)| code_control::PublicOrg { code_owner, members }).collect())
    }

    /// An org's people for its page: the workspace decides who is named (everyone to a member,
    /// else only who made their membership public); each is then their roll code owner.
    fn people(&self, code_owner: &str, all: bool, limit: usize) -> Result<code_control::OrgPeople, String> {
        let (count, shown) = self.workspace.org_people(code_owner, all, limit).map_err(|e| e.to_string())?;
        let mut members = Vec::with_capacity(shown.len());
        for (user, owner) in shown {
            if let Some(code_owner) = self.accounts.code_owner_id(&user).map_err(|e| e.to_string())? {
                members.push(code_control::OrgPerson { code_owner, owner });
            }
        }
        Ok(code_control::OrgPeople { count, members })
    }

    fn affiliations(&self, code_owner: &str, viewer: Option<&str>) -> Result<code_control::Affiliations, String> {
        let viewer = match viewer {
            Some(v) => self.accounts.user_of_code_owner(v).map_err(|e| e.to_string())?,
            None => None,
        };
        let (parent, orgs) = self.workspace.shown_affiliations(code_owner, viewer.as_deref()).map_err(|e| e.to_string())?;
        let shown = |a: roll_workspace::ShownAffiliation| code_control::AffiliatedOrg { code_owner: a.code_owner, members: a.members, public: a.public };
        Ok(code_control::Affiliations { parent: parent.map(shown), orgs: orgs.into_iter().map(shown).collect() })
    }

    fn name_kept(&self, name: &str, viewer: Option<&str>) -> Result<Option<code_control::NameKept>, String> {
        let viewer = match viewer {
            Some(v) => self.accounts.user_of_code_owner(v).map_err(|e| e.to_string())?,
            None => None,
        };
        let kept = self.workspace.name_kept(name, viewer.as_deref()).map_err(|e| e.to_string())?;
        Ok(kept.map(|k| code_control::NameKept { message: k.message, domain: k.domain.map(str::to_string) }))
    }

    fn member_machines(&self, code_owner: &str) -> Result<Option<bool>, String> {
        self.workspace.member_machines(code_owner).map_err(|e| e.to_string())
    }

    /// An org for the person behind a roll code owner, made as them (docs/code/bots.md §4.7): the
    /// same write as their `POST /v1/orgs`, they its maker and owner, on their own yes in their
    /// signed-in session (roll code checked that). A disabled account makes nothing.
    fn make_org(&self, code_owner: &str, name: &str, display_name: &str) -> Result<code_control::MadeOrg, code_control::OrgRefusal> {
        let refuse = |status: u16, code: &str, message: String| code_control::OrgRefusal { status, code: code.into(), message };
        let user = match self.accounts.user_of_code_owner(code_owner) {
            Ok(Some(u)) => u,
            Ok(None) => return Err(refuse(404, "not_found", "no account makes this org".into())),
            Err(e) => return Err(refuse(503, "unavailable", format!("reading accounts: {e}"))),
        };
        match self.accounts.user(&user) {
            Ok(u) if !u.disabled => {}
            Ok(_) | Err(roll_accounts::Error::NotFound(_)) => return Err(refuse(403, "refused", "this account can't make an org".into())),
            Err(e) => return Err(refuse(503, "unavailable", format!("reading accounts: {e}"))),
        }
        let actor = roll_workspace::Actor { id: user.clone(), user: Some(user.clone()), ..Default::default() };
        match self.workspace.create_org(&actor, Some(&user), name, Some(display_name)) {
            Ok(org) => Ok(code_control::MadeOrg { id: org.id, name: org.name, display_name: org.display_name, code_owner: org.code_owner }),
            Err(roll_workspace::Error::Conflict(m)) => Err(refuse(409, "taken", m)),
            Err(roll_workspace::Error::BadRequest(m)) => Err(refuse(400, "invalid", m)),
            Err(roll_workspace::Error::Limit(m) | roll_workspace::Error::TooMany(m)) => Err(refuse(429, "limit", m)),
            Err(roll_workspace::Error::Refused(r)) => Err(refuse(r.status, &r.code, r.message)),
            Err(e) => Err(refuse(503, "unavailable", e.to_string())),
        }
    }
}

/// Whose namespace a roll code owner or a workspace project is, for the account its sandboxes on
/// roll's machines bill (docs/orgs.md, "The billing seam"): an org's owner is the org's, a
/// person's own is theirs, any other is the operator's (roll's own, not billed). Read on every
/// create and look, never cached.
pub struct SandboxNamespaces {
    pub workspace: Arc<roll_workspace::Workspace>,
    pub accounts: Arc<roll_accounts::Accounts>,
    /// Who is roll's own: billing's own answer, so roll code never decides it a second way.
    pub orgs: Arc<crate::billing::Orgs>,
}

impl code_control::agents::sandbox::Namespaces for SandboxNamespaces {
    fn owner(&self, owner_id: &str) -> Result<String, String> {
        if let Some(org) = self.workspace.org_of_code_owner(owner_id).map_err(|e| e.to_string())? {
            return Ok(org);
        }
        Ok(self.accounts.user_of_code_owner(owner_id).map_err(|e| e.to_string())?.unwrap_or_default())
    }

    fn project(&self, project: &str) -> Result<Option<String>, String> {
        match self.workspace.namespace(project) {
            Ok(roll_workspace::Namespace::Org(id) | roll_workspace::Namespace::Person(id)) => Ok(Some(id)),
            Ok(roll_workspace::Namespace::Operator) => Ok(Some(String::new())),
            Err(roll_workspace::Error::NotFound(_)) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn roll_own(&self, account: &str) -> Result<bool, String> {
        Ok(roll_billing::Directory::internal(&*self.orgs, account)?.is_some())
    }
}

/// roll accounts' SCIM `Groups` keep their groups here (docs/members-v1-1.md, "SCIM Groups"): each
/// change is one workspace write, as the connection.
pub struct Directory(pub Arc<roll_workspace::Workspace>);

fn dir_error(e: roll_workspace::Error) -> roll_accounts::scim_groups::DirError {
    use roll_accounts::scim_groups::DirError;
    match e {
        roll_workspace::Error::NotFound(m) => DirError::NotFound(m),
        roll_workspace::Error::Conflict(m) => DirError::Conflict(m),
        roll_workspace::Error::TooMany(m) | roll_workspace::Error::Limit(m) => DirError::TooMany(m),
        roll_workspace::Error::BadRequest(m) => DirError::Invalid(m),
        e => DirError::Internal(e.to_string()),
    }
}

fn dir_group(g: roll_workspace::Group, members: Vec<roll_workspace::GroupMember>) -> roll_accounts::scim_groups::DirGroup {
    roll_accounts::scim_groups::DirGroup { id: g.id, name: g.name, external_id: g.external_id, members: members.into_iter().map(|m| (m.user, m.handle)).collect(), created_at: g.created_at }
}

fn counts(c: roll_workspace::Counts) -> roll_accounts::scim_groups::Counts {
    roll_accounts::scim_groups::Counts { added: c.added, removed: c.removed, skipped: c.skipped }
}

impl roll_accounts::scim_groups::Directory for Directory {
    fn list(&self, conn: &str, filter: Option<(&str, &str)>, offset: i64, count: i64) -> Result<(i64, Vec<roll_accounts::scim_groups::DirGroup>), roll_accounts::scim_groups::DirError> {
        let (total, page) = self.0.scim_groups(conn, filter, offset, count).map_err(dir_error)?;
        Ok((total, page.into_iter().map(|g| dir_group(g, vec![])).collect()))
    }

    fn get(&self, conn: &str, id: &str, members: bool) -> Result<roll_accounts::scim_groups::DirGroup, roll_accounts::scim_groups::DirError> {
        let (g, m) = self.0.scim_group(conn, id, members).map_err(dir_error)?;
        Ok(dir_group(g, m))
    }

    fn create(&self, conn: &str, name: &str, external_id: Option<&str>, members: &[String]) -> Result<(roll_accounts::scim_groups::DirGroup, roll_accounts::scim_groups::Counts), roll_accounts::scim_groups::DirError> {
        let (g, c) = self.0.scim_create(conn, name, external_id, members).map_err(dir_error)?;
        Ok((dir_group(g, vec![]), counts(c)))
    }

    fn patch(&self, conn: &str, id: &str, ops: &[roll_accounts::scim_groups::GroupOp]) -> Result<roll_accounts::scim_groups::Counts, roll_accounts::scim_groups::DirError> {
        use roll_accounts::scim_groups::GroupOp as A;
        use roll_workspace::GroupOp as W;
        let ops: Vec<W> = ops
            .iter()
            .map(|o| match o {
                A::Add(l) => W::AddMembers(l.clone()),
                A::Remove(l) => W::RemoveMembers(l.clone()),
                A::Replace(l) => W::ReplaceMembers(l.clone()),
                A::Rename(n) => W::Rename(n.clone()),
                A::ExternalId(x) => W::ExternalId(x.clone()),
            })
            .collect();
        self.0.scim_patch(conn, id, &ops).map(counts).map_err(dir_error)
    }

    fn delete(&self, conn: &str, id: &str) -> Result<(), roll_accounts::scim_groups::DirError> {
        self.0.scim_delete(conn, id).map_err(dir_error)
    }

    fn forget_connection(&self, conn: &str) -> Result<(), roll_accounts::scim_groups::DirError> {
        self.0.forget_connection_groups(conn).map(|_| ()).map_err(dir_error)
    }
}

/// Whether a session still works, for the workspace's live feed streams: roll accounts, asked on
/// every check, never remembered.
pub struct FeedSessions(pub std::sync::Arc<roll_accounts::Accounts>);

impl roll_workspace::Sessions for FeedSessions {
    fn session_live(&self, user: &str, session: &str) -> Result<bool, String> {
        self.0.session_live(user, session).map_err(|e| e.to_string())
    }

    fn is_admin(&self, user: &str) -> Result<bool, String> {
        self.0.user(user).map(|u| u.admin && !u.disabled).map_err(|e| e.to_string())
    }
}

/// Whether a roll Postgres project counts as homed for pg-control's SQL as the branch's own role
/// (`pg_control::Control::set_homed`, docs/members.md): it has a home in a workspace project, sits
/// on any project's canvas, or a roll apps service links it (`linked`: `Some` when this node can
/// say, `None` when it can't). In doubt (a read that fails, links nobody here can see) it is:
/// then the operator's SQL runs without the superuser, which is only ever narrower.
pub fn postgres_homed(workspace: Arc<roll_workspace::Workspace>, linked: impl Fn(&str) -> Option<bool> + Send + Sync + 'static) -> pg_control::control::HomedFn {
    Box::new(move |id| {
        let home = workspace.home_of(roll_workspace::Kind::Postgres, id).map(|h| h.is_some());
        let placed = workspace.projects_of("postgres", id).map(|p| !p.is_empty());
        match (home, placed) {
            (Ok(false), Ok(false)) => linked(id).unwrap_or(true),
            _ => true,
        }
    })
}

/// Whether `kind id` is at home in a project that counts for a repository (`counts`: roll secrets'
/// `counts_for_repo`), which the project has on its canvas by one of `names`. The home itself and
/// nothing less, on an operator's project too: such a project trusts all its canvas, and anything
/// can be put on a canvas.
pub fn at_home_for(ws: &roll_workspace::Workspace, counts: impl Fn(&str, &str) -> bool, names: &[String], kind: roll_workspace::Kind, id: &str) -> anyhow::Result<bool> {
    let Some(home) = ws.home_of(kind, id)? else { return Ok(false) };
    if !ws.trusts(&ws.get(roll_workspace::Scope::All, &home)?, kind, id) {
        return Ok(false);
    }
    let repo = roll_workspace::Kind::Repo.as_str();
    for on_canvas in ws.refs_named(repo, names)? {
        if ws.projects_of(repo, &on_canvas)?.contains(&home) && counts(&home, &on_canvas) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    /// A Postgres project is homed (the operator's SQL there isn't the superuser's) when it has a
    /// home, sits on a canvas, or a service links it, and whenever that can't be told.
    #[test]
    fn a_postgres_project_is_homed_by_a_home_a_canvas_or_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Arc::new(roll_workspace::Workspace::open(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), Default::default()).unwrap());
        let project = ws.create("", "shop", "", None).unwrap().id;
        ws.place(roll_workspace::Scope::All, &project, roll_workspace::Kind::Postgres, "prj_placed", 0.0, 0.0).unwrap();
        ws.set_home(&roll_workspace::Actor::operator(), &project, roll_workspace::Kind::Postgres, "prj_homed", false).unwrap();
        let homed = super::postgres_homed(ws, |id| match id {
            "prj_linked" => Some(true),
            "prj_unknown" => None,
            _ => Some(false),
        });
        for id in ["prj_placed", "prj_homed", "prj_linked", "prj_unknown"] {
            assert!(homed(id), "{id}");
        }
        assert!(!homed("prj_alone"), "on no canvas, at home nowhere and linked by nothing: the operator's");
    }

    /// The databases a repository's previews copy: at home in a project that has the repository
    /// (by any name it's asked by, whatever the case) on its canvas and counts for it.
    #[test]
    fn a_repositorys_databases_are_at_home_in_its_projects() {
        use roll_workspace::{Actor, Kind, Scope};
        let dir = tempfile::tempdir().unwrap();
        let ws = roll_workspace::Workspace::open(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), Default::default()).unwrap();
        let [shop, other] = ["shop", "other"].map(|n| ws.create("", n, "", None).unwrap().id);
        for (project, kind, r) in [(&shop, Kind::Repo, "Acme/Web"), (&other, Kind::Repo, "globex/site"), (&shop, Kind::Redis, "rdb_canvas"), (&shop, Kind::Redis, "rdb_other")] {
            ws.place(Scope::All, project, kind, r, 0.0, 0.0).unwrap();
        }
        for (project, kind, r) in [(&shop, Kind::Redis, "rdb_shop"), (&shop, Kind::Postgres, "prj_shop"), (&other, Kind::Redis, "rdb_other")] {
            ws.set_home(&Actor::operator(), project, kind, r, false).unwrap();
        }
        let asked = |names: &[&str], kind, id: &str, counts: bool| {
            let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
            super::at_home_for(&ws, |_, _| counts, &names, kind, id).unwrap()
        };
        assert!(asked(&["acme/web"], Kind::Redis, "rdb_shop", true));
        assert!(asked(&["acme/site", "acme/web"], Kind::Postgres, "prj_shop", true), "by a name it had");
        assert!(!asked(&["acme/web"], Kind::Redis, "rdb_shop", false), "the project doesn't count for the repository");
        assert!(!asked(&["acme/web"], Kind::Redis, "rdb_canvas", true), "on the canvas, at home nowhere");
        assert!(!asked(&["acme/web"], Kind::Redis, "rdb_other", true), "on the canvas, at home in another project");
        assert!(!asked(&["acme/web"], Kind::Redis, "rdb_nosuch", true));
        assert!(!asked(&["acme/api"], Kind::Redis, "rdb_shop", true), "a repository on no canvas");
        assert!(!asked(&[], Kind::Redis, "rdb_shop", true));
    }
}
