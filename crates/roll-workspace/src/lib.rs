//! Workspace projects (docs/workspace.md): product resources grouped into projects, each with its
//! place on the dashboard's canvas.
//!
//! The data is two tables in one `code_sql` database: SQLite at `<home>/workspace.db` on one
//! node, or the system database's `workspace` schema shared by every node. Every read-then-write
//! is one [`Db::write`] closure, so nodes need no leases. Membership only points at resources:
//! nothing here creates or deletes a product's resource.
//!
//! Every project has a namespace (`owner`): the id of the person who made it (docs/accounts.md), or
//! empty for the operator's. Names and resource places are per namespace. People share a project as
//! its members, each with a role ([`members`], docs/members.md), and through groups that hold roles
//! ([`groups`], docs/members-v1-1.md); a [`Scope`] says which projects a caller sees.
//!
//! A deleted project is kept apart (`deleted_projects`, `deleted_resources`, and its members,
//! homes and groups' roles in `deleted_members`, `deleted_homes`, `deleted_group_roles`) so it can come back ([`Workspace::restore`]) while a
//! product still keeps its data (roll secrets' recovery window), for at most [`KEEP_DELETED_DAYS`].
//! A product may refuse a delete first ([`Workspace::before_delete`]).
//!
//! [`api::router`] serves it under `/v1/workspace`.

pub mod affiliations;
pub mod api;
pub mod belongs;
pub mod elevation;
pub mod events;
pub mod feed;
pub mod groups;
mod leaving;
pub mod members;
pub mod names;
pub mod org_shares;
pub mod orgs;
pub mod shortcuts;
pub mod thing_shares;
pub mod unused;

pub use events::{EventPage, EventsQuery, FeedEvent, Provisioning, ProvisioningState};
pub use feed::{Credential, FeedQuery, LiveEvent, LivePage, LiveStream, Out, Probe, ProbeFn, Sessions, Viewer};
pub use leaving::{Leaving, Way};
pub use groups::{Counts, Group, GroupMember, GroupOp, GroupRole};
pub use members::{Actor, HomeRow, Homed, Invite, Member, MemberEvent, MyInvite, People, Person, TrustBasis};
pub use shortcuts::{Shortcut, ShortcutOrg};
pub use affiliations::{AffiliateAccess, AffiliateChange, AffiliateRules, AffiliateSide, AffiliateTerms, Affiliated, Affiliation, AffiliationAsk, AffiliationChanged, ShownAffiliation};
pub use org_shares::SharedWith;
pub use thing_shares::{SharedFrom, SharedTo};
pub use orgs::{Namespace, Org, OrgChange, OrgGroup, OrgInvite, OrgMember, OrgOwners, OrgReach, OrgRole, OrgVia};

use code_sql::{Db, OptionalExtension, Target, params};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};

pub use api::router;
pub use elevation::ElevationPolicy;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS projects (
    id TEXT PRIMARY KEY,
    owner TEXT NOT NULL DEFAULT '',
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    icon TEXT,
    created_at INTEGER NOT NULL,
    UNIQUE (owner, name)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS resources (
    owner TEXT NOT NULL DEFAULT '',
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    project_id TEXT NOT NULL,
    x REAL NOT NULL,
    y REAL NOT NULL,
    added_at INTEGER NOT NULL,
    PRIMARY KEY (owner, kind, ref)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS deleted_projects (
    id TEXT PRIMARY KEY,
    owner TEXT NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL,
    icon TEXT,
    created_at INTEGER NOT NULL,
    deleted_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS deleted_resources (
    project_id TEXT NOT NULL,
    owner TEXT NOT NULL,
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    x REAL NOT NULL,
    y REAL NOT NULL,
    added_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, kind, ref)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS resources_project ON resources (project_id);
-- `Workspace::projects_of`: the projects a resource is in, whoever's canvas it's on.
CREATE INDEX IF NOT EXISTS resources_ref ON resources (kind, ref);
-- `Workspace::refs_named`: a resource by its name whatever its case.
CREATE INDEX IF NOT EXISTS resources_ref_lower ON resources (kind, lower(ref));
";

/// Which projects a caller sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope<'a> {
    /// Every project: the operator and admins.
    All,
    /// Only the projects this person (a user's id) is a member of.
    Member(&'a str),
}

/// The Secrets card's key among a canvas's `<kind>:<ref>`.
pub const SECRETS_CARD: &str = "secrets";
/// How many cards one [`Workspace::arrange`] moves.
pub const ARRANGE_MAX: usize = 1000;
/// The longest project name.
pub const NAME_MAX: usize = 48;
/// The longest resource ref, in characters.
pub const REF_MAX: usize = 200;
/// The longest description, in characters.
pub const DESCRIPTION_MAX: usize = 280;
/// The biggest picture an icon may carry, as its `data:` URL.
pub const IMAGE_MAX: usize = 200 * 1024;
/// How long a deleted project is kept to be restored, at most (a product drops it sooner with
/// [`Workspace::forget_deleted`]): longer than any product keeps a deleted project's data.
pub const KEEP_DELETED_DAYS: i64 = 91;
/// The colours an icon may have (`--id-<name>` in the dashboard's globals.css).
pub const COLORS: [&str; 8] = ["slate", "violet", "purple", "pink", "rose", "teal", "cyan", "green"];

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Forbidden(String),
    /// The change would leave the project without an owner who can sign in.
    #[error("{0}")]
    LastOwner(String),
    /// The write would pass one of the groups' limits (409 `limit`, naming it).
    #[error("{0}")]
    Limit(String),
    /// A SCIM group's name or members: its identity provider's (403 `managed`).
    #[error("{0}")]
    Managed(String),
    /// More than a group holds (SCIM's `tooMany`; nothing in the request applied).
    #[error("{0}")]
    TooMany(String),
    /// A product refused a delete ([`Workspace::before_delete`]).
    #[error("{}", .0.message)]
    Refused(Refusal),
    /// A live feed cursor this feed can't follow (made up, from before what's kept, ahead of the
    /// head): start again from this one, the head (410 `resync`).
    #[error("this cursor can't be followed: start again from next")]
    Resync(String),
    /// An org by a name it had: it is called this now (301 `{redirect}`).
    #[error("the org is called {0} now")]
    Moved(String),
    #[error("workspace database: {0}")]
    Db(#[from] code_sql::Error),
    #[error("{0}")]
    Internal(String),
}

/// What a resource is: the product it belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Postgres,
    Redis,
    Stream,
    Bucket,
    Nosql,
    Search,
    Queue,
    Tasks,
    Repo,
    /// A roll apps service (`svc_…`; docs/apps/README.md).
    Service,
    /// An upstream MCP server roll's MCP gateway fronts (`mcpu_…`; docs/mcp.md, "Gateway").
    #[serde(rename = "mcp_upstream")]
    McpUpstream,
    /// A GitHub repository's jobs on roll (its name on GitHub; docs/code/ci-actions.md): a way to them, nothing of its own.
    Ci,
    /// A roll sqlite database (`sq-…`).
    Sqlite,
    /// A roll mysql database (`my-…`).
    Mysql,
}

impl Kind {
    pub const ALL: [Kind; 14] = [Kind::Postgres, Kind::Redis, Kind::Stream, Kind::Bucket, Kind::Nosql, Kind::Search, Kind::Queue, Kind::Tasks, Kind::Repo, Kind::Service, Kind::McpUpstream, Kind::Ci, Kind::Sqlite, Kind::Mysql];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Postgres => "postgres",
            Kind::Redis => "redis",
            Kind::Stream => "stream",
            Kind::Bucket => "bucket",
            Kind::Nosql => "nosql",
            Kind::Search => "search",
            Kind::Queue => "queue",
            Kind::Tasks => "tasks",
            Kind::Repo => "repo",
            Kind::Service => "service",
            Kind::McpUpstream => "mcp_upstream",
            Kind::Ci => "ci",
            Kind::Sqlite => "sqlite",
            Kind::Mysql => "mysql",
        }
    }

    pub fn parse(s: &str) -> Result<Kind> {
        Kind::ALL.into_iter().find(|k| k.as_str() == s).ok_or_else(|| {
            let all = Kind::ALL.map(Kind::as_str).join(", ");
            Error::BadRequest(format!("unknown resource kind {s:?}: one of {all}"))
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Project {
    pub id: String,
    /// The user it belongs to (`usr_…`), or empty for the operator's.
    pub owner: String,
    /// The org it's in, by name: someone in one of its projects without being in the org sees whose it is too.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub org: Option<ShortcutOrg>,
    /// The orgs it's shared with, those the caller is in (docs/orgs.md, "Sharing a project").
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shared_with: Vec<SharedWith>,
    pub name: String,
    pub description: String,
    /// How the project shows itself (docs/workspace.md, "Shapes"); `null` for the default.
    pub icon: Option<Value>,
    pub created_at: i64,
    /// The caller's role in it, when they're a member.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<roll_auth::roles::Role>,
    /// Where its Secrets card was put; `null` until somebody moves it.
    pub secrets_at: Option<Spot>,
    pub resources: Vec<Resource>,
}

/// A place on the canvas.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spot {
    pub x: f64,
    pub y: f64,
}

/// What [`Workspace::arrange`] did, by the cards' keys.
#[derive(Debug, PartialEq, Serialize)]
pub struct Arranged {
    pub moved: Vec<String>,
    /// Not on this canvas (any more).
    pub missing: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Resource {
    pub kind: Kind,
    /// The product's own id (a bucket's name, `owner/name` for a repo).
    pub r#ref: String,
    pub x: f64,
    pub y: f64,
    pub added_at: i64,
    /// While its product is still making it, or gave up (docs/workspace.md, "Provisioning"):
    /// absent once it's ready.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provisioning: Option<ProvisioningState>,
}

/// A resource's columns as [`resource_row`] reads them, from `resources` (or `deleted_resources`)
/// as `r` joined with `provisioning` as `pv`.
const RESOURCE_COLUMNS: &str = "r.kind, r.ref, r.x, r.y, r.added_at, pv.state, pv.error, pv.at";
const PROVISIONING_JOIN: &str = "LEFT JOIN provisioning pv ON pv.kind = r.kind AND pv.ref = r.ref";

/// A project being deleted, and the request deleting it: what a [`BeforeDelete`] decides on and
/// an [`OnDelete`] is told.
pub struct Deleting<'a> {
    pub project: &'a Project,
    /// rolld's gate put who's asking on its extensions; a product's own confirmation
    /// (`?confirm=`) is in its query.
    pub request: &'a axum::http::request::Parts,
}

/// A product's no to a delete: the status, a stable code and why, answered as they are.
#[derive(Debug)]
pub struct Refusal {
    pub status: u16,
    pub code: String,
    pub message: String,
}

/// Something a project is still home to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct StillHome {
    pub kind: Kind,
    pub r#ref: String,
    /// Its name, or its id where its product says none.
    pub name: String,
}

/// Asks the products what a project is still home to ([`Workspace::still_home`]). `Err`: that can't
/// be told now.
pub type AsksHome = Box<dyn Fn(&Project) -> std::result::Result<Vec<StillHome>, Refusal> + Send + Sync>;

/// Asked before a project is deleted, outside the transaction (roll secrets refuses while the
/// project holds secrets, unless a secrets admin confirms).
pub type BeforeDelete = Box<dyn Fn(&Deleting<'_>) -> std::result::Result<(), Refusal> + Send + Sync>;

/// Asked inside a project delete's transaction with the homes in the project then, as
/// `(kind, ref)`: a product refuses one whose resource came alive since [`BeforeDelete`] asked (a
/// restore meanwhile). Quick and read-only; it may be asked again if the write re-runs.
pub type InDelete = Box<dyn Fn(&str, &[(String, String)]) -> std::result::Result<(), Refusal> + Send + Sync>;

/// Asked inside a project restore's transaction, after its members and groups are back, about each
/// home its project kept, as `(kind, ref, project)`: whether it comes back ([`HomeBack`]). Quick and
/// read-only; it may be asked again if the write re-runs. A [`Refusal`] stops the restore.
pub type InRestore = Box<dyn Fn(Kind, &str, &str) -> std::result::Result<HomeBack, Refusal> + Send + Sync>;

/// What [`InRestore`] says of a kept home.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HomeBack {
    Yes,
    /// It goes with the deleted project's other kept rows.
    No,
    /// Only if this person is an admin or owner of the restored project.
    IfManagedBy(String),
}

/// Called after a project is deleted, outside the transaction (roll secrets keeps its secrets for
/// a recovery window).
pub type OnDelete = Box<dyn Fn(&Deleting<'_>) + Send + Sync>;

/// Run after a project's canvas gains or loses a resource ([`Workspace::on_canvas`]): the
/// project's id. A resource moved from one project to another tells both.
pub type OnCanvas = Box<dyn Fn(&str) + Send + Sync>;

/// Who owns a product's resource, as far as a person's project may stand for it: rolld answers
/// from the products' own records (a repo under the person's roll code owner), and an admin's
/// projects stand for anything. Looked up on every use; a failed lookup is a no.
pub trait Owners: Send + Sync {
    /// Whether a project `user` (`usr_…`) made may stand for `kind ref` on its canvas (an admin's:
    /// anything, as the operator's).
    fn trusts(&self, user: &str, kind: Kind, r#ref: &str) -> bool;
    /// Whether `kind ref` is `user`'s own (their repo, their cluster), whatever their account is:
    /// what an owner adds to a project they didn't make, and what a person may place or home. An
    /// admin account is no wider here (docs/members.md, "The canvas rule"). No default: each
    /// implementer says it.
    fn owns(&self, user: &str, kind: Kind, r#ref: &str) -> bool;
    /// [`Owners::trusts`] for who acts on a no ([`Workspace::trusts_read`]): an error when it
    /// couldn't be looked up. Default: what `trusts` says.
    fn trusts_read(&self, user: &str, kind: Kind, r#ref: &str) -> Result<bool> {
        Ok(self.trusts(user, kind, r#ref))
    }
    /// [`Owners::owns`], the same.
    fn owns_read(&self, user: &str, kind: Kind, r#ref: &str) -> Result<bool> {
        Ok(self.owns(user, kind, r#ref))
    }
    /// The ref `kind ref` goes by for good: a name resolved to its product's id (a search cluster
    /// by name), so canvases and homes never keep a name a later resource could take. `None`: no
    /// such resource, or one this node can't resolve (refused). Default: the ref as given.
    fn canonical(&self, kind: Kind, r#ref: &str) -> Option<String> {
        let _ = kind;
        Some(r#ref.to_string())
    }
    /// Every ref that canvases, homes and links may have for what `kind ref` names now, while a kind goes over from names to ids.
    /// None: that ref isn't good for what has the name by now. Default: the ref as given.
    fn refs(&self, kind: Kind, r#ref: &str) -> Vec<String> {
        let _ = kind;
        vec![r#ref.to_string()]
    }
    /// Whether `kind ref` (by its id) belongs to a person, not to a project: a home that holds one
    /// is still being settled (from before members, or a hand-over not done yet), so only that
    /// person or the operator moves it. Default: nothing is.
    fn has_person_owner(&self, kind: Kind, r#ref: &str) -> bool {
        let _ = (kind, r#ref);
        false
    }
    /// The project a product itself keeps `kind ref` in (a roll apps service). `None`: the
    /// product keeps none, and its home says it. Default: that.
    fn kept_in(&self, kind: Kind, r#ref: &str) -> Result<Option<String>> {
        let _ = (kind, r#ref);
        Ok(None)
    }
    /// [`Owners::has_person_owner`], the same.
    fn has_person_owner_read(&self, kind: Kind, r#ref: &str) -> Result<bool> {
        Ok(self.has_person_owner(kind, r#ref))
    }
}

/// The workspace store.
pub struct Workspace {
    db: Db,
    before_delete: std::sync::RwLock<Vec<BeforeDelete>>,
    asks_home: std::sync::OnceLock<AsksHome>,
    on_delete: std::sync::RwLock<Vec<OnDelete>>,
    on_canvas: std::sync::RwLock<Vec<OnCanvas>>,
    owners: std::sync::OnceLock<std::sync::Arc<dyn Owners>>,
    people: std::sync::OnceLock<std::sync::Arc<dyn People>>,
    org_owners: std::sync::OnceLock<std::sync::Arc<dyn OrgOwners>>,
    affiliate_rules: std::sync::OnceLock<std::sync::Arc<dyn AffiliateRules>>,
    txt_lookup: std::sync::OnceLock<names::TxtLookup>,
    org_use: std::sync::OnceLock<std::sync::Arc<dyn unused::OrgUse>>,
    /// roll-access's grants as they are now, for an invite's inviter at accept time.
    grants: std::sync::OnceLock<std::sync::Arc<dyn roll_auth::Grants>>,
    web_url: std::sync::OnceLock<String>,
    /// [`Workspace::not_yet`].
    not_yet: std::sync::OnceLock<Vec<Kind>>,
    /// [`Workspace::trial`].
    trial: std::sync::OnceLock<Vec<Kind>>,
    on_event: std::sync::RwLock<Vec<members::OnEvent>>,
    on_homed: std::sync::RwLock<Vec<members::OnHomed>>,
    in_delete: std::sync::RwLock<Vec<InDelete>>,
    in_restore: std::sync::RwLock<Vec<InRestore>>,
    /// The live feed's open streams on this node per credential ([`api::FEED_STREAMS`] each).
    pub(crate) streams: std::sync::Arc<std::sync::Mutex<HashMap<String, usize>>>,
    /// The node's one reader of the live feed ([`feed::Hub`]).
    pub(crate) hub: feed::Hub,
    /// The key the live feed's cursors are made with ([`Workspace::seal`]).
    pub(crate) feed_key: std::sync::OnceLock<[u8; 32]>,
    /// Whether a session still works, for the live feed's streams.
    pub(crate) sessions: std::sync::OnceLock<std::sync::Arc<dyn feed::Sessions>>,
    /// Each product's answer about a resource it's making ([`Workspace::probe`]).
    pub(crate) probes: std::sync::RwLock<HashMap<&'static str, feed::ProbeFn>>,
}

impl Workspace {
    /// Open `target` and create the tables if they're missing (every node may do this at once).
    pub fn open(target: &Target, pg: code_sql::PgOptions) -> Result<Workspace> {
        let db = match target {
            Target::Sqlite(path) => Db::open_sqlite(path, code_sql::SqliteOptions { readers: 2, cache_kib: 2 << 10 })?,
            Target::Postgres { url, schema } => Db::connect(url, schema, pg)?,
        };
        Workspace::new(db)
    }

    pub fn new(db: Db) -> Result<Workspace> {
        // Projects before owners (names unique, resources keyed by kind and ref alone): move
        // the old tables aside, create the new ones, and copy them over as the operator's.
        if db.has_column("projects", "id")? && !db.has_column("projects", "owner")? {
            db.migrate("workspace-owners-aside", |c| {
                c.execute_batch("DROP INDEX IF EXISTS resources_project; ALTER TABLE projects RENAME TO projects_v1; ALTER TABLE resources RENAME TO resources_v1;")
            })?;
        }
        db.ensure_schema(SCHEMA)?;
        db.ensure_schema(members::SCHEMA)?;
        db.ensure_schema(groups::SCHEMA)?;
        db.ensure_schema(events::SCHEMA)?;
        db.ensure_schema(orgs::SCHEMA)?;
        db.ensure_schema(affiliations::SCHEMA)?;
        db.ensure_schema(names::SCHEMA)?;
        db.ensure_schema(unused::SCHEMA)?;
        db.ensure_schema(shortcuts::SCHEMA)?;
        db.ensure_schema(thing_shares::SCHEMA)?;
        // The live feed's sequence and resources' provisioning (docs/workspace.md, "The live feed").
        feed::migrate(&db)?;
        // A project's elevation policy (docs/members-v1-1.md): moves with it when it's deleted.
        db.add_column("projects", "elevation", "TEXT")?;
        db.add_column("deleted_projects", "elevation", "TEXT")?;
        // Where the Secrets card stands: every project has one, placed by nobody until it's moved.
        for table in ["projects", "deleted_projects"] {
            db.add_column(table, "secrets_x", "REAL")?;
            db.add_column(table, "secrets_y", "REAL")?;
        }
        // A member's own choice to show an org on their public profile (docs/orgs.md).
        db.add_column("org_members", "public", "INTEGER NOT NULL DEFAULT 0")?;
        // An org member's own role apart from their linked groups' (docs/orgs.md, "Groups from an
        // identity provider"): NULL is `role` itself, so every membership from before is theirs.
        db.add_column("org_members", "direct", "TEXT")?;
        // Whether members' own machines work on the org's repos (docs/code/agents.md): on unless
        // an admin turns it off.
        db.add_column("orgs", "member_machines", "INTEGER NOT NULL DEFAULT 1")?;
        db.migrate("workspace-owners-copy", |c| {
            if !c.has_column("projects_v1", "id")? {
                return Ok(());
            }
            // Projects made since descriptions and icons came (before owners) keep theirs.
            let look = if c.has_column("projects_v1", "icon")? { "description, icon" } else { "'', NULL" };
            c.execute_batch(&format!(
                "INSERT INTO projects (id, owner, name, description, icon, created_at) SELECT id, '', name, {look}, created_at FROM projects_v1;
                 INSERT INTO resources (owner, kind, ref, project_id, x, y, added_at) SELECT '', kind, ref, project_id, x, y, added_at FROM resources_v1;
                 DROP TABLE projects_v1; DROP TABLE resources_v1;",
            ))
        })?;
        // Members came after owners: every project's maker is its owner.
        db.migrate("workspace-members", members::migrate)?;
        let ws = Workspace { db, before_delete: Default::default(), asks_home: Default::default(), on_delete: Default::default(), on_canvas: Default::default(), owners: Default::default(), people: Default::default(), org_owners: Default::default(), affiliate_rules: Default::default(), txt_lookup: Default::default(), org_use: Default::default(), grants: Default::default(), web_url: Default::default(), not_yet: Default::default(), trial: Default::default(), on_event: Default::default(), on_homed: Default::default(), in_delete: Default::default(), in_restore: Default::default(), streams: Default::default(), hub: feed::Hub::new(), feed_key: Default::default(), sessions: Default::default(), probes: Default::default() };
        // The cursors' key, made now where this node may write (a read region's comes from its home).
        let _ = ws.feed_key();
        Ok(ws)
    }

    /// Every project `scope` sees, with its resources, oldest first.
    pub fn list(&self, scope: Scope<'_>) -> Result<Vec<Project>> {
        let projects: Vec<Project> = self.db.read(|c| {
            let projects = c.query(&format!("SELECT {PROJECT_COLUMNS} FROM projects ORDER BY created_at, id"), (), project_row)?;
            let projects: Vec<Project> = match scope {
                Scope::All => projects,
                Scope::Member(user) => {
                    // Their highest role in each project, their own, a group's or an org's.
                    let mut roles: HashMap<String, roll_auth::roles::Role> = HashMap::new();
                    let rows: Vec<(String, String, i64)> = c.query(
                        &format!(
                            "SELECT project_id, role, 0 FROM members WHERE user_id = ?1 UNION ALL \
                             SELECT gr.project_id, gr.role, 1 FROM group_members gm JOIN group_roles gr ON gr.group_id = gm.group_id WHERE gm.user_id = ?1 UNION ALL \
                             SELECT x.*, 0 FROM ({}) x",
                            orgs::PROJECT_ROLES
                        ),
                        [user],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )?;
                    for (project, role, via) in rows {
                        let role = if via == 1 { groups::group_role(&role) } else { roll_auth::roles::Role::parse(&role).unwrap_or(roll_auth::roles::Role::Viewer) };
                        let e = roles.entry(project).or_insert(role);
                        *e = (*e).max(role);
                    }
                    projects
                        .into_iter()
                        .filter_map(|mut p| {
                            p.role = Some(*roles.get(&p.id)?);
                            Some(p)
                        })
                        .collect()
                }
            };
            let resources = c.query(
                &format!("SELECT r.project_id, {RESOURCE_COLUMNS} FROM resources r {PROVISIONING_JOIN} ORDER BY r.added_at, r.kind, r.ref"),
                (),
                |r| Ok((r.get::<_, String>(0)?, resource_row(r, 1)?)),
            )?;
            let orgs: HashMap<String, ShortcutOrg> = c
                .query("SELECT id, name, display_name FROM orgs WHERE id IN (SELECT owner FROM projects)", (), org_row)?
                .into_iter()
                .map(|o| (o.id.clone(), o))
                .collect();
            let mut shares = org_shares::shares(c, scope, None)?;
            let mut by_project: HashMap<String, Vec<Resource>> = HashMap::new();
            for (project, resource) in resources {
                by_project.entry(project).or_default().extend(resource);
            }
            Ok::<_, Error>(projects
                .into_iter()
                .map(|mut p| {
                    p.resources = by_project.remove(&p.id).unwrap_or_default();
                    p.org = orgs.get(&p.owner).cloned();
                    p.shared_with = shares.remove(&p.id).unwrap_or_default();
                    self.seen(scope, p)
                })
                .collect::<Vec<_>>())
        })?;
        Ok(projects.into_iter().map(|p| self.sharers(p)).collect())
    }

    pub fn get(&self, scope: Scope<'_>, id: &str) -> Result<Project> {
        let p = self.db.read(|c| {
            owner_of(c, scope, id)?;
            let mut p = load(c, id)?;
            p.shared_with = org_shares::shares(c, scope, Some(id))?.remove(id).unwrap_or_default();
            if let Scope::Member(user) = scope {
                p.role = groups::effective_role(c, id, user)?;
            }
            Ok::<_, Error>(self.seen(scope, p))
        })?;
        Ok(self.sharers(p))
    }

    /// A new project of `owner` (a user's id, an org's, or empty for the operator's). A person's
    /// project has them as its owner; an org's has its owners and admins through the org.
    pub fn create(&self, owner: &str, name: &str, description: &str, icon: Option<&Value>) -> Result<Project> {
        let person = !owner.is_empty() && !owner.starts_with(roll_auth::roles::ORG_PREFIX);
        check_name(name)?;
        check_description(description)?;
        let icon = icon.map(check_icon).transpose()?;
        let id = new_id();
        let now = self.db.now_ms()?;
        let handle = self.handle(owner);
        self.db.write(|c| {
            name_free(c, owner, name, None)?;
            // After every project before it, even one made the same millisecond: projects list
            // in the order they were made.
            let last: Option<i64> = c.query_row("SELECT MAX(created_at) FROM projects", (), |r| r.get(0))?;
            let at = last.map_or(now, |l| now.max(l + 1));
            c.execute("INSERT INTO projects (id, owner, name, description, icon, created_at) VALUES (?, ?, ?, ?, ?, ?)", params![id, owner, name, description, icon, at])?;
            let by = if owner.is_empty() { "operator" } else { owner };
            events::emit(c, &id, at, events::Kind::ProjectCreated, &id, by, serde_json::json!({ "name": name, "owner": owner }))?;
            if person {
                members::first_owner(c, &id, owner, at)?;
                let data = serde_json::json!({ "user": owner, "handle": handle, "role": "owner", "environments": null, "via": "created" });
                events::emit(c, &id, at, events::Kind::MemberAdded, owner, owner, data)?;
            }
            let mut p = load(c, &id)?;
            p.role = person.then_some(roll_auth::roles::Role::Owner);
            Ok(p)
        })
    }

    /// Change what `change` names; the rest stays.
    pub fn update(&self, scope: Scope<'_>, id: &str, change: &Change) -> Result<Project> {
        if let Some(name) = &change.name {
            check_name(name)?;
        }
        if let Some(d) = &change.description {
            check_description(d)?;
        }
        let icon = match &change.icon {
            Some(Some(v)) => Some(Some(check_icon(v)?)),
            Some(None) => Some(None),
            None => None,
        };
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let owner = owner_of(c, scope, id)?;
            if let Some(name) = &change.name {
                name_free(c, &owner, name, Some(id))?;
                c.execute("UPDATE projects SET name = ? WHERE id = ?", params![name, id])?;
            }
            if let Some(d) = &change.description {
                c.execute("UPDATE projects SET description = ? WHERE id = ?", params![d, id])?;
            }
            if let Some(icon) = &icon {
                c.execute("UPDATE projects SET icon = ? WHERE id = ?", params![icon, id])?;
            }
            let p = load(c, id)?;
            // The icon's picture can be 200 KiB: only that it changed.
            let data = serde_json::json!({ "name": change.name, "description": change.description, "icon": icon.is_some() });
            events::emit(c, id, now, events::Kind::ProjectUpdated, id, events::actor_of(scope), data)?;
            Ok(self.seen(scope, p))
        })
    }

    /// The projects a resource is in (`kind` as stored: `postgres`, `repo`, …).
    pub fn projects_of(&self, kind: &str, r#ref: &str) -> Result<Vec<String>> {
        let refs = Kind::parse(kind).map_or_else(|_| vec![r#ref.to_string()], |k| self.kept_as(k, r#ref));
        let mut on: Vec<String> = Vec::new();
        for r in &refs {
            on.extend(self.db.read(|c| c.query("SELECT project_id FROM resources WHERE kind = ? AND ref = ? ORDER BY project_id", [kind, r.as_str()], |r| r.get(0)))?);
        }
        if refs.len() > 1 {
            on.sort();
            on.dedup();
        }
        Ok(on)
    }

    /// [`Workspace::projects_of`] for a repo by its name (`owner/name`), however the request or a
    /// canvas spells it: in any case, with `.git` or without.
    pub fn projects_of_repo(&self, repo: &str) -> Result<Vec<String>> {
        let name = roll_auth::scope::bare_repo(repo).to_ascii_lowercase();
        Ok(self.db.read(|c| c.query("SELECT DISTINCT project_id FROM resources WHERE kind = ? AND lower(ref) IN (?, ?) ORDER BY project_id", [Kind::Repo.as_str(), name.as_str(), &format!("{name}.git")], |r| r.get(0)))?)
    }

    /// The refs of `kind` on any project's canvas that are one of `names` but for case (ASCII), as
    /// each canvas has them: a canvas keeps a ref as it was placed, and a repo's name is one
    /// whatever its case.
    pub fn refs_named(&self, kind: &str, names: &[String]) -> Result<Vec<String>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; names.len()].join(", ");
        let params: Vec<String> = std::iter::once(kind.to_string()).chain(names.iter().map(|n| n.to_ascii_lowercase())).collect();
        Ok(self.db.read(|c| c.query(&format!("SELECT DISTINCT ref FROM resources WHERE kind = ? AND lower(ref) IN ({marks}) ORDER BY ref"), &params, |r| r.get(0)))?)
    }

    /// Remove a project, its canvas rows, members and homes (never the resources themselves), once
    /// every [`Workspace::before_delete`] agrees, then tell what [`Workspace::on_delete`]
    /// registered. The project, its canvas, members and homes are kept apart to be restored
    /// ([`Workspace::restore`]); its pending invites end.
    pub fn delete(&self, scope: Scope<'_>, id: &str, request: &axum::http::request::Parts) -> Result<()> {
        // (With what it doesn't show whoever asks: that goes with it, or keeps it.)
        let project = Project { resources: self.get(Scope::All, id)?.resources, ..self.get(scope, id)? };
        // The homes and the canvas the products' hooks were asked about: what came meanwhile (a create
        // placed in the project between them and this write) wasn't, so the delete is refused, never
        // left with something that lost its owner to a project that's gone. The canvas counts too:
        // a bucket, a queues host or an app is only there.
        let homes_asked = self.homes_of_project(id)?;
        for f in self.before_delete.read().expect("before_delete").iter() {
            f(&Deleting { project: &project, request }).map_err(Error::Refused)?;
        }
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            owner_of(c, scope, id)?;
            let homes_now = members::homes_of(c, id)?;
            if homes_now.iter().any(|h| !homes_asked.contains(h)) {
                return Err(Error::Conflict(format!("something got a home in project {id} while it was being deleted: try again")));
            }
            let canvas: Vec<(String, String)> = c.query("SELECT kind, ref FROM resources WHERE project_id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            // (Nobody here can say what goes with it, or lead anybody to it.)
            if let Some((kind, _)) = canvas.iter().find(|(kind, _)| Kind::parse(kind).is_err()) {
                return Err(Error::Conflict(format!("project {id} has a {kind} on its canvas, which this server doesn't know: it runs another release of roll. Try again later")));
            }
            if canvas.iter().any(|(kind, r#ref)| !project.resources.iter().any(|r| r.kind.as_str() == kind && &r.r#ref == r#ref)) {
                return Err(Error::Conflict(format!("something was put in project {id} while it was being deleted: try again")));
            }
            leaving::held(c, &roll_auth::Fixed::on(&request.extensions), Way::Gone(id))?;
            for f in self.in_delete.read().expect("in_delete").iter() {
                f(id, &homes_now).map_err(Error::Refused)?;
            }
            let old: Vec<String> = c.query("SELECT id FROM deleted_projects WHERE deleted_at < ? OR id = ?", params![now - KEEP_DELETED_DAYS * 86_400_000, id], |r| r.get(0))?;
            for p in &old {
                forget_deleted_rows(c, p)?;
                // Gone for good: its feed too (never this project's, which may come back and
                // must go on from its cursor).
                if p != id {
                    events::forget(c, p)?;
                }
            }
            c.execute(&format!("INSERT INTO deleted_projects ({PROJECT_COLUMNS}, elevation, deleted_at) SELECT {PROJECT_COLUMNS}, elevation, ? FROM projects WHERE id = ?"), params![now, id])?;
            c.execute("INSERT INTO deleted_resources (project_id, owner, kind, ref, x, y, added_at) SELECT project_id, owner, kind, ref, x, y, added_at FROM resources WHERE project_id = ?", [id])?;
            c.execute("DELETE FROM resources WHERE project_id = ?", [id])?;
            events::emit(c, id, now, events::Kind::ProjectDeleted, id, events::actor_of(scope), serde_json::json!({ "name": project.name }))?;
            thing_shares::source_gone(c, now, events::actor_of(scope), id)?;
            members::put_aside(c, id)?;
            c.execute("DELETE FROM projects WHERE id = ?", [id])?;
            Ok::<_, Error>(())
        })?;
        for f in self.on_delete.read().expect("on_delete").iter() {
            f(&Deleting { project: &project, request });
        }
        Ok(())
    }

    /// A deleted project as it was, while it's kept ([`KEEP_DELETED_DAYS`]).
    pub fn deleted(&self, id: &str) -> Result<Option<Project>> {
        self.db.read(|c| {
            let Some(mut project) = c.query_row(&format!("SELECT {PROJECT_COLUMNS} FROM deleted_projects WHERE id = ?"), [id], project_row).optional()? else { return Ok(None) };
            project.resources = resources(c, "deleted_resources", id)?;
            Ok(Some(project))
        })
    }

    /// Bring a deleted project back with its canvas, members and homes (a resource since placed in
    /// another project stays there, and a home set elsewhere since stays). 404 if it isn't kept;
    /// 409 if its namespace has another project of its name now. A project that exists is answered
    /// as it is.
    pub fn restore(&self, id: &str) -> Result<Project> {
        let now = self.db.now_ms()?;
        let mut homes: Vec<(String, String)> = Vec::new();
        let p = self.db.write(|c| {
            homes.clear();
            if c.query_row("SELECT 1 FROM projects WHERE id = ?", [id], |r| r.get::<_, i64>(0)).optional()?.is_some() {
                return load(c, id);
            }
            // Its homes come back where nothing else holds one: what a product does when something
            // gets a home back runs for those.
            let kept: Vec<(String, String)> = c.query(
                "SELECT kind, ref FROM deleted_homes d WHERE project_id = ? AND NOT EXISTS (SELECT 1 FROM homes h WHERE h.kind = d.kind AND h.ref = d.ref)",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let (owner, name): (String, String) = c.query_row("SELECT owner, name FROM deleted_projects WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?.ok_or_else(|| not_found(id))?;
            name_free(c, &owner, &name, None).map_err(|_| Error::Conflict(format!("a project named {name} exists now: rename it, then restore this one")))?;
            c.execute(&format!("INSERT INTO projects ({PROJECT_COLUMNS}, elevation) SELECT {PROJECT_COLUMNS}, elevation FROM deleted_projects WHERE id = ?"), [id])?;
            c.execute(
                "INSERT INTO resources (owner, kind, ref, project_id, x, y, added_at) SELECT owner, kind, ref, project_id, x, y, added_at FROM deleted_resources WHERE project_id = ? ON CONFLICT (owner, kind, ref) DO NOTHING",
                [id],
            )?;
            members::bring_back(c, id)?;
            // Groups' roles too, except those of groups deleted since (each in the audit log).
            groups::bring_back(c, id, now)?;
            // Each kept home a product lets come back, decided here with the project's members
            // back, so nothing can act on a home in between (the rest go with the kept rows).
            for (kind, r#ref) in kept {
                if self.home_comes_back(c, id, &kind, &r#ref)? {
                    members::bring_back_home(c, id, &kind, &r#ref)?;
                    homes.push((kind, r#ref));
                }
            }
            forget_deleted_rows(c, id)?;
            let p = load(c, id)?;
            events::emit(c, id, now, events::Kind::ProjectRestored, id, "roll", serde_json::json!({ "name": p.name }))?;
            Ok(p)
        })?;
        for (kind, r#ref) in &homes {
            if let Ok(kind) = Kind::parse(kind) {
                for f in self.on_homed.read().expect("on_homed").iter() {
                    f(kind, r#ref, id, members::Homed::Restored);
                }
            }
        }
        self.run_events();
        Ok(p)
    }

    /// Whether every [`InRestore`] lets `kind ref`'s kept home in `project` come back.
    fn home_comes_back(&self, c: &code_sql::Conn<'_>, project: &str, kind: &str, r#ref: &str) -> Result<bool> {
        let Ok(k) = Kind::parse(kind) else { return Ok(true) };
        for f in self.in_restore.read().expect("in_restore").iter() {
            match f(k, r#ref, project).map_err(Error::Refused)? {
                HomeBack::Yes => {}
                HomeBack::No => return Ok(false),
                HomeBack::IfManagedBy(user) => {
                    if !matches!(groups::effective_role(c, project, &user)?, Some(roll_auth::roles::Role::Admin | roll_auth::roles::Role::Owner)) {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }

    /// Stop keeping a deleted project (a product purged what it kept of it).
    pub fn forget_deleted(&self, id: &str) -> Result<()> {
        self.db.write(|c| {
            // Only a project that is kept deleted, never one restored since.
            let kept = c.query_row("SELECT 1 FROM deleted_projects WHERE id = ?", [id], |r| r.get::<_, i64>(0)).optional()?.is_some();
            if kept {
                events::forget(c, id)?;
            }
            forget_deleted_rows(c, id)
        })
    }

    /// Whether a deleted project's canvas stood for `kind ref` when it was deleted, from its kept
    /// homes and owners ([`Workspace::trusts`] as it answered then): only for what a product keeps
    /// doing for it through its recovery window (roll secrets' audit sinks), never to decide who
    /// may bring it back.
    pub fn trusts_deleted(&self, project: &Project, kind: Kind, r#ref: &str) -> bool {
        project.owner.is_empty() || self.trusted_when_deleted(&project.id, &project.owner, kind, r#ref)
    }

    /// Ask `f` inside each project restore's transaction about each kept home ([`InRestore`]).
    pub fn in_restore(&self, f: InRestore) {
        self.in_restore.write().expect("in_restore").push(f);
    }

    /// Ask `f` inside each project delete's transaction ([`InDelete`]): a [`Refusal`] stops it.
    pub fn in_delete(&self, f: InDelete) {
        self.in_delete.write().expect("in_delete").push(f);
    }

    /// Ask `f` before each project is deleted, outside the transaction: a [`Refusal`] stops it.
    pub fn before_delete(&self, f: BeforeDelete) {
        self.before_delete.write().expect("before_delete").push(f);
    }

    /// Say what a project is still home to with `f` (once).
    pub fn asks_home(&self, f: AsksHome) {
        let _ = self.asks_home.set(f);
    }

    /// What `project` is still home to: what stands in the way of deleting it. `f` may wait for the
    /// products, so only on a blocking thread.
    pub fn still_home(&self, project: &Project) -> Result<Vec<StillHome>> {
        let f = self.asks_home.get().ok_or_else(|| Error::NotFound("this roll doesn't say what a project is home to".into()))?;
        f(project).map_err(Error::Refused)
    }

    /// Who owns what a person's canvas holds (set once, by rolld).
    pub fn set_owners(&self, owners: std::sync::Arc<dyn Owners>) {
        let _ = self.owners.set(owners);
    }

    /// Whether `project`'s canvas may stand for `kind ref`: what may act on the resource through the
    /// project (its secrets reaching a repo's checks and previews, a link reaching a database's
    /// credentials). Anyone may put any resource on a canvas, so a person's project stands only for
    /// what was made through it (its home, docs/members.md "The canvas rule") or what [`Owners`]
    /// says is one of its owners'; the operator's projects stand for their canvas. The one check
    /// every consumer asks: never decide this from canvas membership alone.
    pub fn trusts(&self, project: &Project, kind: Kind, r#ref: &str) -> bool {
        project.owner.is_empty() || self.trusted_by_members(&project.id, &project.owner, kind, r#ref)
    }

    /// [`Workspace::trusts`] for who acts on a no: an error when the project, its owners or the
    /// resource's home couldn't be read, which is never a no. Nor is a project that's gone, unless
    /// the resource is at home in another by now.
    pub fn trusts_read(&self, project: &str, kind: Kind, r#ref: &str) -> Result<bool> {
        match self.trust_basis(project)? {
            None if self.home_of(kind, r#ref)?.is_some_and(|h| h != project) => Ok(false),
            None => Err(Error::NotFound(format!("no project {project}"))),
            Some(basis) => self.trusts_on_read(project, &basis, kind, r#ref),
        }
    }

    /// The ref `kind ref` is kept by ([`Owners::canonical`]): its id where the product names it by
    /// one; a ref the product doesn't know is refused (404).
    pub fn canonical(&self, kind: Kind, r#ref: &str) -> Result<String> {
        match self.owners.get() {
            None => Ok(r#ref.to_string()),
            Some(o) => o.canonical(kind, r#ref).ok_or_else(|| Error::NotFound(format!("no {} {ref:?} here", kind.as_str()))),
        }
    }

    /// Every ref that what `kind ref` names may be kept by ([`Owners::refs`]).
    pub fn kept_as(&self, kind: Kind, r#ref: &str) -> Vec<String> {
        self.owners.get().map_or_else(|| vec![r#ref.to_string()], |o| o.refs(kind, r#ref))
    }

    /// Whether [`Owners`] says `kind ref` is `user`'s own (their repo, their search cluster): what a
    /// person may put on a canvas, or make a project the home of.
    pub fn owned_by(&self, user: &str, kind: Kind, r#ref: &str) -> bool {
        // By the id it goes by (a name is resolved first; the owner answers for ids only).
        let Ok(r#ref) = self.canonical(kind, r#ref) else { return false };
        self.owners.get().is_some_and(|o| o.owns(user, kind, &r#ref))
    }

    /// Run `f` after each project is deleted, outside the transaction.
    pub fn on_delete(&self, f: OnDelete) {
        self.on_delete.write().expect("on_delete").push(f);
    }

    /// Run `f` after a resource is put on a project's canvas or taken off it, outside the
    /// transaction, on the node that made the change (roll previews: the project is discovered at
    /// once, so a repo taken off has its previews go then, not at the next sweep). Not for a
    /// resource only moved on the canvas it's on. It must not block.
    pub fn on_canvas(&self, f: OnCanvas) {
        self.on_canvas.write().expect("on_canvas").push(f);
    }

    fn canvas_changed(&self, project: &str) {
        for f in self.on_canvas.read().expect("on_canvas").iter() {
            f(project);
        }
    }

    /// Kinds of products that aren't released and that this node doesn't run: nothing of them is put in a project. There is
    /// nothing of them to put, and a release from before they were made reads the same rows after a rollback. Set once, by rolld.
    pub fn not_yet(&self, kinds: Vec<Kind>) {
        let _ = self.not_yet.set(kinds);
    }

    /// Kinds of products that only roll's admins have yet: a member puts none in a project, and sees none that an admin put
    /// there. Set once, by rolld.
    pub fn trial(&self, kinds: Vec<Kind>) {
        let _ = self.trial.set(kinds);
    }

    fn tried(&self, kind: Kind) -> bool {
        self.trial.get().is_some_and(|k| k.contains(&kind))
    }

    /// `p` as `scope` sees it.
    fn seen(&self, scope: Scope<'_>, mut p: Project) -> Project {
        if matches!(scope, Scope::Member(_)) {
            p.resources.retain(|r| !self.tried(r.kind));
        }
        p
    }

    /// `member`: it's not the operator nor roll's admin who puts it there.
    pub(crate) fn begun(&self, kind: Kind, member: bool) -> Result<()> {
        match self.not_yet.get().is_some_and(|k| k.contains(&kind)) || (member && self.tried(kind)) {
            true => Err(Error::BadRequest(format!("roll {} is off here, so there is nothing of it to put in a project", kind.product()))),
            false => Ok(()),
        }
    }

    /// Put a resource in project `id` at (`x`, `y`): add it, move it on the canvas, or move it
    /// out of another project of the same owner. `added_at` is kept while it stays in the same
    /// project.
    pub fn place(&self, scope: Scope<'_>, id: &str, kind: Kind, r#ref: &str, x: f64, y: f64) -> Result<Resource> {
        self.place_unless(scope, id, kind, r#ref, x, y, &roll_auth::Fixed::default())
    }

    /// [`Workspace::place`] for a request that may not take it out of what `fixed` names.
    #[allow(clippy::too_many_arguments)]
    pub fn place_unless(&self, scope: Scope<'_>, id: &str, kind: Kind, r#ref: &str, x: f64, y: f64, fixed: &roll_auth::Fixed) -> Result<Resource> {
        check_ref(r#ref)?;
        let canonical = self.canonical(kind, r#ref)?;
        let r#ref = canonical.as_str();
        if !x.is_finite() || !y.is_finite() {
            return Err(Error::BadRequest("x and y must be finite numbers".into()));
        }
        let now = self.db.now_ms()?;
        // Where it was before, when that's another project (or nowhere): told after the write,
        // which may run again.
        let mut was: Option<Option<String>> = None;
        let placed = self.db.write(|c| {
            let owner = owner_of(c, scope, id)?;
            leaving::held(c, fixed, Way::Onto { project: id, kind, r#ref })?;
            let current = c
                .query_row("SELECT project_id, added_at FROM resources WHERE owner = ? AND kind = ? AND ref = ?", [owner.as_str(), kind.as_str(), r#ref], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })
                .optional()?;
            was = match &current {
                Some((project, _)) if project == id => None,
                other => Some(other.as_ref().map(|(project, _)| project.clone())),
            };
            let added_at = match &current {
                Some((project, added_at)) if project == id => *added_at,
                _ => now,
            };
            if current.is_some() {
                c.execute(
                    "UPDATE resources SET project_id = ?, x = ?, y = ?, added_at = ? WHERE owner = ? AND kind = ? AND ref = ?",
                    params![id, x, y, added_at, owner, kind.as_str(), r#ref],
                )?;
            } else {
                self.begun(kind, matches!(scope, Scope::Member(_)))?;
                c.execute(
                    "INSERT INTO resources (owner, kind, ref, project_id, x, y, added_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
                    params![owner, kind.as_str(), r#ref, id, x, y, added_at],
                )?;
            }
            let provisioning = events::provisioning_of(c, kind.as_str(), r#ref)?;
            let subject = format!("{}:{ref}", kind.as_str());
            let by = events::actor_of(scope);
            let from = match &was {
                Some(Some(from)) => Some(from.clone()),
                _ => None,
            };
            // Moved between projects: each side hears it, never the other project's id (their
            // members may not be the same people).
            if let Some(from) = &from {
                events::emit(c, from, now, events::Kind::ResourceRemoved, &subject, by, serde_json::json!({ "kind": kind.as_str(), "ref": r#ref, "reason": "moved" }))?;
            }
            let data = serde_json::json!({ "kind": kind.as_str(), "ref": r#ref, "x": x, "y": y, "added_at": added_at, "moved": from.is_some(), "provisioning": provisioning });
            events::emit(c, id, now, events::Kind::ResourcePlaced, &subject, by, data)?;
            Ok::<_, Error>(Resource { kind, r#ref: r#ref.to_string(), x, y, added_at, provisioning })
        })?;
        if let Some(from) = was {
            self.canvas_changed(id);
            if let Some(from) = from {
                self.canvas_changed(&from);
            }
        }
        Ok(placed)
    }

    /// Take a resource out of project `id`.
    pub fn remove(&self, scope: Scope<'_>, id: &str, kind: Kind, r#ref: &str) -> Result<()> {
        self.remove_unless(scope, id, kind, r#ref, &roll_auth::Fixed::default())
    }

    /// [`Workspace::remove`] for a request that may not take it out of what `fixed` names.
    pub fn remove_unless(&self, scope: Scope<'_>, id: &str, kind: Kind, r#ref: &str, fixed: &roll_auth::Fixed) -> Result<()> {
        // By its id where it's known; a ref that no longer resolves is taken off as it's kept.
        let canonical = self.canonical(kind, r#ref).unwrap_or_else(|_| r#ref.to_string());
        let mut refs = self.kept_as(kind, r#ref);
        if !refs.contains(&canonical) {
            refs.push(canonical.clone());
        }
        let r#ref = canonical.as_str();
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            owner_of(c, scope, id)?;
            leaving::held(c, fixed, Way::Off { project: id, kind, r#ref })?;
            let mut n = 0;
            for r in &refs {
                n += c.execute("DELETE FROM resources WHERE project_id = ? AND kind = ? AND ref = ?", [id, kind.as_str(), r.as_str()])?;
            }
            if thing_shares::taken_off(c, now, scope, id, kind, r#ref)? && n == 0 {
                return Ok(());
            }
            if n == 0 {
                return Err(Error::NotFound(format!("{} {ref:?} isn't in project {id}", kind.as_str())));
            }
            let data = serde_json::json!({ "kind": kind.as_str(), "ref": r#ref, "reason": "removed" });
            events::emit(c, id, now, events::Kind::ResourceRemoved, &format!("{}:{ref}", kind.as_str()), events::actor_of(scope), data)?;
            Ok(())
        })?;
        self.canvas_changed(id);
        Ok(())
    }

    /// Move cards that are already on project `id`'s canvas, all in one write, and nothing else: one
    /// that isn't there is named in the answer, never added. `to` is by key (`<kind>:<ref>`, or
    /// [`SECRETS_CARD`]).
    pub fn arrange(&self, scope: Scope<'_>, id: &str, to: &BTreeMap<String, Spot>) -> Result<Arranged> {
        if to.is_empty() || to.len() > ARRANGE_MAX {
            return Err(Error::BadRequest(format!("positions names 1 to {ARRANGE_MAX} cards")));
        }
        if to.values().any(|s| !s.x.is_finite() || !s.y.is_finite()) {
            return Err(Error::BadRequest("x and y must be finite numbers".into()));
        }
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            owner_of(c, scope, id)?;
            let by = events::actor_of(scope);
            let project = load(c, id)?;
            let here: HashMap<String, &Resource> = project.resources.iter().map(|r| (format!("{}:{}", r.kind.as_str(), r.r#ref), r)).collect();
            let shared = thing_shares::spots(c, id)?;
            let mut done = Arranged { moved: Vec::new(), missing: Vec::new() };
            for (key, spot) in to {
                let Spot { x, y } = *spot;
                if key == SECRETS_CARD {
                    if project.secrets_at != Some(*spot) {
                        c.execute("UPDATE projects SET secrets_x = ?, secrets_y = ? WHERE id = ?", params![x, y, id])?;
                        events::emit(c, id, now, events::Kind::ProjectUpdated, id, by, serde_json::json!({ "secrets_at": spot }))?;
                    }
                } else if let Some(r) = here.get(key) {
                    if (r.x, r.y) != (x, y) {
                        c.execute("UPDATE resources SET x = ?, y = ? WHERE project_id = ? AND kind = ? AND ref = ?", params![x, y, id, r.kind.as_str(), r.r#ref])?;
                        let data = serde_json::json!({ "kind": r.kind, "ref": r.r#ref, "x": x, "y": y, "added_at": r.added_at, "moved": false, "provisioning": r.provisioning });
                        events::emit(c, id, now, events::Kind::ResourcePlaced, key, by, data)?;
                    }
                } else if let Some((kind, r#ref, at, added_at)) = shared.get(key) {
                    if at != spot {
                        c.execute("UPDATE thing_shares SET x = ?, y = ? WHERE project_id = ? AND kind = ? AND ref = ?", params![x, y, id, kind.as_str(), r#ref.as_str()])?;
                        let provisioning = events::provisioning_of(c, kind.as_str(), r#ref)?;
                        let data = serde_json::json!({ "kind": kind, "ref": r#ref, "x": x, "y": y, "added_at": added_at, "moved": false, "provisioning": provisioning, "shared": true });
                        events::emit(c, id, now, events::Kind::ResourcePlaced, key, by, data)?;
                    }
                } else {
                    done.missing.push(key.clone());
                    continue;
                }
                done.moved.push(key.clone());
            }
            Ok(done)
        })
    }
}

/// What [`Workspace::update`] changes: `None` leaves a field; `icon: Some(None)` clears the icon.
#[derive(Debug, Default)]
pub struct Change {
    pub name: Option<String>,
    pub description: Option<String>,
    pub icon: Option<Option<Value>>,
}

const PROJECT_COLUMNS: &str = "id, owner, name, description, icon, created_at, secrets_x, secrets_y";

fn project_row(r: &code_sql::Row<'_>) -> code_sql::Result<Project> {
    let icon: Option<String> = r.get(4)?;
    // Only checked icons are stored; one that doesn't parse shows as the default.
    let icon = icon.and_then(|s| serde_json::from_str(&s).ok());
    let secrets_at = r.get::<_, Option<f64>>(6)?.zip(r.get::<_, Option<f64>>(7)?).map(|(x, y)| Spot { x, y });
    Ok(Project { id: r.get(0)?, owner: r.get(1)?, org: None, shared_with: Vec::new(), name: r.get(2)?, description: r.get(3)?, icon, created_at: r.get(5)?, role: None, secrets_at, resources: Vec::new() })
}

/// What is on a project's canvas, by `table`: `resources` or `deleted_resources`.
fn resources(c: &code_sql::Conn<'_>, table: &str, project: &str) -> code_sql::Result<Vec<Resource>> {
    let sql = format!("SELECT {RESOURCE_COLUMNS} FROM {table} r {PROVISIONING_JOIN} WHERE r.project_id = ? ORDER BY r.added_at, r.kind, r.ref");
    Ok(c.query(&sql, [project], |r| resource_row(r, 0))?.into_iter().flatten().collect())
}

/// A resource from columns `kind, ref, x, y, added_at` starting at `at`. `None`: a kind that only another release knows, which
/// wrote it here before a rollback or during a deploy. Its card is missing until a release that knows it reads it, and nothing
/// else is.
fn resource_row(r: &code_sql::Row<'_>, at: usize) -> code_sql::Result<Option<Resource>> {
    let kind: String = r.get(at)?;
    let Ok(kind) = Kind::parse(&kind) else {
        tracing::debug!(kind, "a card of a kind that this roll doesn't know");
        return Ok(None);
    };
    let state: Option<String> = r.get(at + 5)?;
    let provisioning = match state {
        Some(state) => Some(ProvisioningState { state: if state == "failed" { Provisioning::Failed } else { Provisioning::Creating }, error: r.get(at + 6)?, at: r.get(at + 7)? }),
        None => None,
    };
    Ok(Some(Resource { kind, r#ref: r.get(at + 1)?, x: r.get(at + 2)?, y: r.get(at + 3)?, added_at: r.get(at + 4)?, provisioning }))
}

pub(crate) fn org_row(r: &code_sql::Row<'_>) -> code_sql::Result<ShortcutOrg> {
    Ok(ShortcutOrg { id: r.get(0)?, name: r.get(1)?, display_name: r.get(2)? })
}

/// The org whose id is `owner`, by name; none for a person's or the operator's.
pub(crate) fn org_named(c: &code_sql::Conn<'_>, owner: &str) -> Result<Option<ShortcutOrg>> {
    if !owner.starts_with(roll_auth::roles::ORG_PREFIX) {
        return Ok(None);
    }
    Ok(c.query_row("SELECT id, name, display_name FROM orgs WHERE id = ?", [owner], org_row).optional()?)
}

pub(crate) fn load(c: &code_sql::Conn<'_>, id: &str) -> Result<Project> {
    let project = c.query_row(&format!("SELECT {PROJECT_COLUMNS} FROM projects WHERE id = ?"), [id], project_row).optional()?;
    let mut project = project.ok_or_else(|| not_found(id))?;
    project.org = org_named(c, &project.owner)?;
    project.resources = resources(c, "resources", id)?;
    Ok(project)
}

/// The namespace of project `id`, if `scope` sees it (a project the caller isn't a member of is a
/// 404, as if it didn't exist).
pub(crate) fn owner_of(c: &code_sql::Conn<'_>, scope: Scope<'_>, id: &str) -> Result<String> {
    let owner = c.query_row("SELECT owner FROM projects WHERE id = ?", [id], |r| r.get::<_, String>(0)).optional()?;
    let seen = match (scope, &owner) {
        (_, None) => false,
        (Scope::All, Some(_)) => true,
        // A member, directly or through one of their groups.
        (Scope::Member(user), Some(_)) => c.query_row(&format!("SELECT 1 WHERE {}", groups::REACHES), [id, user], |r| r.get::<_, i64>(0)).optional()?.is_some(),
    };
    match owner {
        Some(owner) if seen => Ok(owner),
        _ => Err(not_found(id)),
    }
}

/// No project of `owner` but `except` is named `name`.
pub(crate) fn name_free(c: &code_sql::Conn<'_>, owner: &str, name: &str, except: Option<&str>) -> Result<()> {
    let taken = c.query_row("SELECT id FROM projects WHERE owner = ? AND name = ?", [owner, name], |r| r.get::<_, String>(0)).optional()?;
    match taken {
        Some(other) if Some(other.as_str()) != except => Err(Error::Conflict(format!("a project named {name} exists"))),
        _ => Ok(()),
    }
}

pub(crate) fn not_found(id: &str) -> Error {
    Error::NotFound(format!("no project {id}"))
}

/// 1–48 characters of `[a-z0-9-]`, not starting or ending with `-`.
fn check_name(name: &str) -> Result<()> {
    let charset = name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if (1..=NAME_MAX).contains(&name.len()) && charset && !name.starts_with('-') && !name.ends_with('-') {
        return Ok(());
    }
    Err(Error::BadRequest(format!(
        "a project name is 1–{NAME_MAX} characters of a-z, 0-9 and -, not starting or ending with -"
    )))
}

fn check_description(d: &str) -> Result<()> {
    match d.chars().count() {
        0..=DESCRIPTION_MAX => Ok(()),
        _ => Err(Error::BadRequest(format!("a description is at most {DESCRIPTION_MAX} characters"))),
    }
}

/// An icon is `{kind, color?}` plus its kind's field: `monogram` (`text`, 1–3 characters, or
/// none for the name's), `emoji` (`emoji`), or `image` (`url`, a PNG, JPEG or WebP `data:` URL
/// up to [`IMAGE_MAX`]; never SVG, which can carry script). Returns it as stored JSON.
fn check_icon(v: &Value) -> Result<String> {
    let bad = |m: &str| Error::BadRequest(format!("icon: {m}"));
    let o: &Map<String, Value> = v.as_object().ok_or_else(|| bad("an object"))?;
    let kind = o.get("kind").and_then(Value::as_str).ok_or_else(|| bad("kind is monogram, emoji or image"))?;
    let field = match kind {
        "monogram" => "text",
        "emoji" => "emoji",
        "image" => "url",
        _ => return Err(bad("kind is monogram, emoji or image")),
    };
    if let Some(k) = o.keys().find(|k| !["kind", "color", field].contains(&k.as_str())) {
        return Err(bad(&format!("unknown field {k}")));
    }
    if let Some(c) = o.get("color")
        && !c.as_str().is_some_and(|c| COLORS.contains(&c))
    {
        return Err(bad(&format!("color is one of {}", COLORS.join(", "))));
    }
    let text = o.get(field).map(|f| f.as_str().ok_or_else(|| bad(&format!("{field} is a string")))).transpose()?;
    match (kind, text) {
        ("monogram", None) => {}
        ("monogram", Some(t)) if (1..=3).contains(&t.chars().count()) && !t.chars().any(char::is_whitespace) => {}
        ("monogram", Some(_)) => return Err(bad("text is 1–3 characters")),
        ("emoji", Some(e)) if (1..=16).contains(&e.chars().count()) && !e.chars().any(|c| c.is_ascii_alphanumeric()) => {}
        ("emoji", _) => return Err(bad("emoji is one emoji")),
        ("image", Some(u)) if u.len() <= IMAGE_MAX && ["png", "jpeg", "webp"].iter().any(|t| u.starts_with(&format!("data:image/{t};base64,"))) => {}
        ("image", Some(u)) if u.len() > IMAGE_MAX => return Err(bad(&format!("the picture is over {} KiB", IMAGE_MAX / 1024))),
        _ => return Err(bad("url is a data:image/png, jpeg or webp base64 URL")),
    }
    Ok(serde_json::to_string(v).expect("JSON"))
}

pub(crate) fn check_ref(r#ref: &str) -> Result<()> {
    match r#ref.chars().count() {
        1..=REF_MAX => Ok(()),
        _ => Err(Error::BadRequest(format!("a resource ref is 1–{REF_MAX} characters"))),
    }
}

/// `prj_` and 12 random characters of lowercase base32.
fn new_id() -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut b = [0u8; 12];
    getrandom::fill(&mut b).expect("system randomness");
    let suffix: String = b.iter().map(|x| ALPHABET[(x & 31) as usize] as char).collect();
    format!("prj_{suffix}")
}

/// A kept deleted project's rows go: the project, its canvas, members and homes.
fn forget_deleted_rows(c: &code_sql::Conn<'_>, id: &str) -> Result<()> {
    c.execute("DELETE FROM deleted_resources WHERE project_id = ?", [id])?;
    members::forget_aside(c, id)?;
    // (Not a project that came back: this runs after its restore too.)
    if c.query_row("SELECT 1 FROM projects WHERE id = ?", [id], |r| r.get::<_, i64>(0)).optional()?.is_none() {
        thing_shares::forget_aside(c, id)?;
    }
    c.execute("DELETE FROM deleted_projects WHERE id = ?", [id])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// After a rollback a newer release's cards are there still: they are missing from their projects, and nobody's list fails.
    /// The project isn't deleted by a server that can't say what would go with it.
    #[test]
    fn a_card_of_another_releases_kind_fails_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_or_test(&Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
        let ws = Workspace::new(db).unwrap();
        let id = ws.create("", "shop", "", None).unwrap().id;
        ws.place(Scope::All, &id, Kind::Postgres, "prj_1", 1.0, 2.0).unwrap();
        ws.db.execute("INSERT INTO resources (owner, kind, ref, project_id, x, y, added_at) VALUES ('', 'hologram', 'h-1', ?1, 0, 0, 1)", [&id]).unwrap();
        for p in [ws.list(Scope::All).unwrap().remove(0), ws.get(Scope::All, &id).unwrap()] {
            assert_eq!(p.resources.iter().map(|r| r.r#ref.as_str()).collect::<Vec<_>>(), ["prj_1"]);
        }
        let request = axum::http::Request::new(()).into_parts().0;
        let no = ws.delete(Scope::All, &id, &request).unwrap_err().to_string();
        assert!(no.contains("has a hologram on its canvas, which this server doesn't know"), "{no}");
        ws.db.execute("DELETE FROM resources WHERE kind = 'hologram'", ()).unwrap();
        ws.delete(Scope::All, &id, &request).unwrap();
    }

    /// What moves to another owner's project is on its canvas, out of an operator's project too, whose own
    /// card stays; once, wherever the new owner has one already. Within one owner's projects no card moves
    /// by itself, and a first home places none.
    #[test]
    fn what_moves_to_another_owner_is_on_their_canvas() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_or_test(&Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
        let ws = Workspace::new(db).unwrap();
        let made = |owner: &str, name: &str| ws.create(owner, name, "", None).unwrap().id;
        let (ours, adas, other, bobs) = (made("", "ours"), made("usr_ada", "web"), made("usr_ada", "other"), made("usr_bob", "team"));
        let home = |to: &str, r: &str, first: bool| ws.set_home(&Actor::operator(), to, Kind::Redis, r, first).unwrap();
        let on = |r: &str| [&ours, &adas, &other, &bobs].map(|p| ws.get(Scope::All, p).unwrap().resources.iter().filter(|c| c.r#ref == r).count());
        ws.place(Scope::All, &ours, Kind::Redis, "cache", 0.0, 0.0).unwrap();
        home(&ours, "cache", true);
        for (to, cards) in [(&adas, [1, 1, 0, 0]), (&bobs, [1, 0, 0, 1]), (&ours, [1, 0, 0, 0]), (&adas, [1, 1, 0, 0]), (&other, [1, 1, 0, 0])] {
            home(to, "cache", false);
            assert_eq!(on("cache"), cards, "to {to}");
        }
        home(&adas, "first", true);
        home(&bobs, "first", true);
        assert_eq!(on("first"), [0; 4]);
    }

    /// Nothing is put in a project of what isn't on yet; a card that is there already still moves.
    #[test]
    fn what_isnt_on_yet_goes_in_no_project() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_or_test(&Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
        let ws = Workspace::new(db).unwrap();
        let id = ws.create("", "shop", "", None).unwrap().id;
        ws.place(Scope::All, &id, Kind::Sqlite, "sq-there", 0.0, 0.0).unwrap();
        ws.not_yet(vec![Kind::Sqlite]);
        let home = |r: &str| ws.set_home(&Actor::operator(), &id, Kind::Sqlite, r, false);
        for no in [ws.place(Scope::All, &id, Kind::Sqlite, "sq-new", 0.0, 0.0).map(|_| ()), home("sq-new")] {
            assert!(matches!(&no, Err(Error::BadRequest(m)) if m.contains("roll sqlite is off here")), "{no:?}");
        }
        assert_eq!(ws.place(Scope::All, &id, Kind::Sqlite, "sq-there", 5.0, 0.0).unwrap().x, 5.0);
        ws.place(Scope::All, &id, Kind::Mysql, "my-new", 0.0, 0.0).unwrap();
    }

    /// What is only tried out is there for roll's admins: a member puts none in a project, and isn't shown an admin's.
    #[test]
    fn what_is_tried_out_is_no_members() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_or_test(&Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
        let ws = Workspace::new(db).unwrap();
        ws.trial(vec![Kind::Sqlite]);
        let id = ws.create("usr_a", "shop", "", None).unwrap().id;
        let member = Scope::Member("usr_a");
        ws.place(Scope::All, &id, Kind::Sqlite, "sq-1", 0.0, 0.0).unwrap();
        ws.place(member, &id, Kind::Redis, "rd-1", 0.0, 0.0).unwrap();
        let no = ws.place(member, &id, Kind::Sqlite, "sq-2", 0.0, 0.0);
        assert!(matches!(&no, Err(Error::BadRequest(m)) if m.contains("roll sqlite is off here")), "{no:?}");
        let refs = |p: Project| p.resources.into_iter().map(|r| r.r#ref).collect::<Vec<_>>();
        for seen in [ws.list(member).unwrap().remove(0), ws.get(member, &id).unwrap(), ws.update(member, &id, &Change::default()).unwrap()] {
            assert_eq!(refs(seen), ["rd-1"]);
        }
        assert_eq!(refs(ws.get(Scope::All, &id).unwrap()).len(), 2);
        // It doesn't keep a member's project either, and what is asked before a delete is told of it.
        let told = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
        let t = told.clone();
        ws.before_delete(Box::new(move |d| {
            t.lock().unwrap().extend(d.project.resources.iter().map(|r| r.r#ref.clone()));
            Ok(())
        }));
        ws.delete(member, &id, &axum::http::Request::new(()).into_parts().0).unwrap();
        told.lock().unwrap().sort();
        assert_eq!(*told.lock().unwrap(), ["rd-1", "sq-1"]);
    }
}
