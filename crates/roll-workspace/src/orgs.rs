//! Organisations (docs/orgs.md): an org owns projects (its namespace, `org_…`) and, through its
//! roll code owner, repositories; its members have a role (`owner`, `admin`, `member`), and every
//! member has the org's base permissions on its repos and projects.
//!
//! An org membership is a membership of the org itself as roll-access sees it
//! (`roll_auth::roles::rules` gives an `org_` id the workspace rules only), plus one per project in
//! the org's namespace ([`Workspace::memberships_of`]), so a person's session decides org routes
//! and org projects exactly as it decides any project's. Every read-then-write is one
//! `code_sql` write; anything another product keeps (the org's roll code owner) goes through
//! [`OrgOwners`], outside the write, with what it did undone when the write fails.
//!
//! An org's owners link SCIM groups to it (docs/orgs.md, "Groups from an identity provider"):
//! each of a linked group's people is a member, as `member` or `admin`, never `owner`. A
//! membership's row holds the role they have (the higher of their own and their groups') and
//! their own role apart (`direct`), so a group never takes or lowers what a person was given, and
//! every write that changes a linked group's people, or a link, settles their memberships in the
//! same transaction ([`follow_group`]).
//!
//! An org affiliated with another (docs/orgs.md, "Affiliated organisations";
//! [`crate::affiliations`]) may have the other's people in the same way: that org is one more of
//! the ways somebody is in ([`vias`]).

use crate::members::{self, Actor, hash_token, normal_email, out_since, random, record};
use crate::{Error, Refusal, Result, Scope, Workspace, load, name_free, names, owner_of};
use code_sql::{Conn, OptionalExtension, params};
use roll_auth::roles::{self, Role};
use roll_auth::scope::Action;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashSet;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS orgs (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    display_name TEXT NOT NULL,
    code_owner TEXT,
    base_repo TEXT NOT NULL DEFAULT 'read',
    base_project TEXT NOT NULL DEFAULT 'viewer',
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS org_names (
    name TEXT PRIMARY KEY,
    org_id TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS org_members (
    org_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    role TEXT NOT NULL,
    added_by TEXT NOT NULL,
    added_at INTEGER NOT NULL,
    PRIMARY KEY (org_id, user_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS org_members_user ON org_members (user_id);
CREATE TABLE IF NOT EXISTS org_invites (
    id TEXT PRIMARY KEY,
    org_id TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    user_id TEXT,
    email TEXT,
    role TEXT NOT NULL,
    state TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    used_by TEXT,
    used_at INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS org_invites_org ON org_invites (org_id);
CREATE INDEX IF NOT EXISTS org_invites_user ON org_invites (user_id);
CREATE INDEX IF NOT EXISTS org_invites_email ON org_invites (email);
CREATE TABLE IF NOT EXISTS org_groups (
    org_id TEXT NOT NULL,
    group_id TEXT NOT NULL,
    role TEXT NOT NULL,
    added_by TEXT NOT NULL,
    added_at INTEGER NOT NULL,
    PRIMARY KEY (org_id, group_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS org_groups_group ON org_groups (group_id);
";

/// The longest org name: a roll code owner's.
pub const NAME_MAX: usize = 39;
/// The most members an org has.
pub const MEMBERS_MAX: i64 = 5_000;
/// The most orgs a person is in: more than anybody gets to at the pace names are taken
/// ([`crate::names`]), so that what's read on every request of theirs has an end.
pub const ORGS_MAX: i64 = 1_000;
/// The most pending invites an org has.
pub const INVITES_MAX: i64 = 500;
/// The most groups linked to one org.
pub const ORG_GROUPS_MAX: i64 = 50;

/// `(project, role as stored)` for every project of `?1`'s orgs they reach: an owner or admin
/// always, a member while the org's base project role isn't `none` (`groups::REACHES` asks the
/// same of one project).
pub(crate) const PROJECT_ROLES: &str = "SELECT p.id, CASE om.role WHEN 'owner' THEN 'owner' WHEN 'admin' THEN 'admin' ELSE o.base_project END FROM org_members om JOIN orgs o ON o.id = om.org_id JOIN projects p ON p.owner = om.org_id WHERE om.user_id = ?1 AND (om.role <> 'member' OR o.base_project <> 'none')";

/// A role in an org, weakest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OrgRole {
    Member,
    Admin,
    Owner,
}

impl OrgRole {
    pub fn as_str(self) -> &'static str {
        match self {
            OrgRole::Member => "member",
            OrgRole::Admin => "admin",
            OrgRole::Owner => "owner",
        }
    }

    pub fn parse(s: &str) -> Result<OrgRole> {
        match s {
            "member" => Ok(OrgRole::Member),
            "admin" => Ok(OrgRole::Admin),
            "owner" => Ok(OrgRole::Owner),
            _ => Err(Error::BadRequest(format!("unknown org role {s:?}: one of member, admin, owner"))),
        }
    }

    /// The project role whose rules it has on the org itself (`roll_auth::roles::ORG_PREFIX`).
    pub fn rules_role(self) -> Role {
        match self {
            OrgRole::Member => Role::Viewer,
            OrgRole::Admin => Role::Admin,
            OrgRole::Owner => Role::Owner,
        }
    }

    pub(crate) fn stored(s: &str) -> OrgRole {
        OrgRole::parse(s).unwrap_or(OrgRole::Member)
    }
}

/// What every member may do to the org's repos.
pub const REPO_PERMISSIONS: [&str; 4] = ["none", "read", "write", "admin"];
/// The role every member has on the org's projects.
pub const PROJECT_ROLES_BASE: [&str; 4] = ["none", "viewer", "developer", "admin"];

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Org {
    /// `org_…`, never reused.
    pub id: String,
    pub name: String,
    pub display_name: String,
    /// The billing seam's kind: always `org` here (a person's own namespace is `person`).
    pub kind: &'static str,
    /// Its roll code owner (`own_…`), when roll code runs here.
    pub code_owner: Option<String>,
    pub base_repo_permission: String,
    pub base_project_role: String,
    /// Members' own machines (their personal agents' machines and sandboxes) can work on the
    /// org's repos, as far as each member reaches them (docs/code/agents.md, "Agents in roll
    /// code"). Off: only the org's own machines get its repos. Default on.
    pub member_machines: bool,
    pub created_by: String,
    pub created_at: i64,
    /// Nothing is in it: when its name comes free (docs/orgs.md, "Names").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_free_at: Option<i64>,
    /// The caller's role, when they're a member.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<OrgRole>,
    pub members: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OrgMember {
    pub org: String,
    pub user: String,
    pub handle: String,
    /// Shown only to the org's admins.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub role: OrgRole,
    pub added_by: String,
    pub added_at: i64,
    /// Their account can't sign in now: they count for nothing, the last owner rule included.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub inactive: bool,
    /// They show this membership on their public profile (their own choice, off until they set it).
    pub public: bool,
    /// They're a member themselves (invited, or the org's maker), not only through `via`.
    pub direct: bool,
    /// What else makes them a member, with the role each gives: linked groups, and the org this
    /// one is affiliated with.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub via: Vec<OrgVia>,
}

/// What makes a person a member besides themselves: a linked group (`group`), or being in the org
/// this one is affiliated with (`org`).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OrgVia {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
    pub name: String,
    pub role: OrgRole,
}

impl OrgVia {
    fn of_group(group: String, name: String, role: &str) -> OrgVia {
        OrgVia { group: Some(group), org: None, name, role: OrgRole::stored(role).min(OrgRole::Admin) }
    }
}

/// A SCIM group linked to an org: its people are members with `role`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OrgGroup {
    pub org: String,
    pub group: String,
    pub name: String,
    /// `scim:<SSO connection id>`.
    pub source: String,
    /// `member` or `admin`, never `owner`.
    pub role: OrgRole,
    /// How many people are in the group.
    pub members: i64,
    pub added_by: String,
    pub added_at: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OrgInvite {
    /// `oin_…`
    pub id: String,
    pub org: String,
    pub org_name: String,
    /// The person it's for, by handle (an invite by handle), or `null`.
    pub handle: Option<String>,
    /// The address it's for (an invite by email), or `null`.
    pub email: Option<String>,
    pub role: OrgRole,
    pub state: String,
    pub created_by: String,
    pub created_at: i64,
    pub expires_at: i64,
}

/// What a person reaches of one org's roll code owner, for roll code (`code_control::OrgReach`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrgReach {
    pub org: String,
    /// The org's roll code owner (`own_…`).
    pub code_owner: String,
    pub role: OrgRole,
    /// `none`, `read`, `write` or `admin`.
    pub base_repo: String,
    /// [`Org::member_machines`].
    pub member_machines: bool,
}

/// Whose a namespace is, for billing (docs/orgs.md, "The billing seam"): a project's `owner` as
/// the account it will be billed to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Namespace {
    /// roll's own (the operator's projects).
    Operator,
    /// A person's own namespace, their "personal org": `usr_…`.
    Person(String),
    /// An org: `org_…`.
    Org(String),
}

impl Namespace {
    pub fn of(owner: &str) -> Namespace {
        match owner {
            "" => Namespace::Operator,
            o if o.starts_with(roles::ORG_PREFIX) => Namespace::Org(o.into()),
            o => Namespace::Person(o.into()),
        }
    }

    /// `operator`, `person` or `org`.
    pub fn kind(&self) -> &'static str {
        match self {
            Namespace::Operator => "operator",
            Namespace::Person(_) => "person",
            Namespace::Org(_) => "org",
        }
    }
}

/// An org's roll code owner, kept by roll code (rolld answers). Each is called outside the
/// workspace's write; a refusal is answered as it is.
pub trait OrgOwners: Send + Sync {
    /// Whether `name` may be a new org's: a valid owner name, not reserved (roll's own names are
    /// the `operator`'s), not a person's handle, not another roll code owner's.
    fn check_name(&self, name: &str, operator: bool) -> std::result::Result<(), Refusal>;
    /// Make the org's roll code owner (kind `org`): its id.
    fn create(&self, name: &str, display_name: &str, operator: bool) -> std::result::Result<String, Refusal>;
    /// Rename it (its old name redirects).
    fn rename(&self, code_owner: &str, name: &str, operator: bool) -> std::result::Result<(), Refusal>;
    /// How many repositories it holds.
    fn repos(&self, code_owner: &str) -> std::result::Result<u64, Refusal>;
    /// Delete it (it holds no repositories).
    fn delete(&self, code_owner: &str) -> std::result::Result<(), Refusal>;
}

/// What [`Workspace::update_org`] changes: `None` leaves a field.
#[derive(Clone, Debug, Default)]
pub struct OrgChange {
    pub name: Option<String>,
    pub display_name: Option<String>,
    pub base_repo_permission: Option<String>,
    pub base_project_role: Option<String>,
    pub member_machines: Option<bool>,
}

/// 1–39 characters of `[a-z0-9-]`, not starting or ending with `-`, no `--` (a roll code owner's
/// name; roll code's own check, with its reserved names, is [`OrgOwners::check_name`]).
pub fn check_name(name: &str) -> Result<String> {
    let n = name.trim().to_ascii_lowercase();
    let ok = (1..=NAME_MAX).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') && !n.starts_with('-') && !n.ends_with('-') && !n.contains("--");
    if ok {
        Ok(n)
    } else {
        Err(Error::BadRequest(format!("an org name is 1–{NAME_MAX} characters of a-z, 0-9 and -, not starting or ending with - and without --")))
    }
}

fn check_display(d: &str) -> Result<String> {
    let d = d.trim();
    if d.chars().count() > 100 || d.chars().any(char::is_control) {
        return Err(Error::BadRequest("a display name is at most 100 characters, no control characters".into()));
    }
    Ok(d.to_string())
}

fn check_base(value: &str, allowed: &[&str], what: &str) -> Result<()> {
    if allowed.contains(&value) { Ok(()) } else { Err(Error::BadRequest(format!("{what} is one of {}", allowed.join(", ")))) }
}

pub(crate) fn no_org(r: &str) -> Error {
    Error::NotFound(format!("no org {r}"))
}

const ORG_COLUMNS: &str = "o.id, o.name, o.display_name, o.code_owner, o.base_repo, o.base_project, o.created_by, o.created_at, (SELECT COUNT(*) FROM org_members c WHERE c.org_id = o.id), o.member_machines, (SELECT u.told_at FROM org_name_use u WHERE u.org_id = o.id)";

fn org_row(r: &code_sql::Row<'_>) -> code_sql::Result<Org> {
    let role: Option<String> = r.get(11)?;
    Ok(Org {
        id: r.get(0)?,
        name: r.get(1)?,
        display_name: r.get(2)?,
        kind: "org",
        code_owner: r.get(3)?,
        base_repo_permission: r.get(4)?,
        base_project_role: r.get(5)?,
        member_machines: r.get::<_, i64>(9)? != 0,
        created_by: r.get(6)?,
        created_at: r.get(7)?,
        name_free_at: r.get::<_, Option<i64>>(10)?.map(|told| told + crate::unused::NOTICE_MS),
        role: role.as_deref().map(OrgRole::stored),
        members: r.get(8)?,
    })
}

/// An org by its id, its name, or a name it had: `(id, the name it has now when `r` is an old one)`.
pub(crate) fn locate(c: &Conn<'_>, r: &str) -> Result<Option<(String, Option<String>)>> {
    if r.starts_with(roles::ORG_PREFIX) {
        return Ok(c.query_row("SELECT id FROM orgs WHERE id = ?", [r], |x| x.get::<_, String>(0)).optional()?.map(|id| (id, None)));
    }
    let name = r.trim().to_ascii_lowercase();
    if let Some(id) = c.query_row("SELECT id FROM orgs WHERE name = ?", [name.as_str()], |x| x.get::<_, String>(0)).optional()? {
        return Ok(Some((id, None)));
    }
    Ok(c.query_row("SELECT o.id, o.name FROM org_names n JOIN orgs o ON o.id = n.org_id WHERE n.name = ?", [name.as_str()], |x| Ok((x.get::<_, String>(0)?, x.get::<_, String>(1)?)))
        .optional()?
        .map(|(id, now)| (id, Some(now))))
}

/// `user`'s role in `org`.
pub(crate) fn role_in(c: &Conn<'_>, org: &str, user: &str) -> Result<Option<OrgRole>> {
    let r: Option<String> = c.query_row("SELECT role FROM org_members WHERE org_id = ? AND user_id = ?", [org, user], |x| x.get(0)).optional()?;
    Ok(r.as_deref().map(OrgRole::stored))
}

/// The org `r` names, if `scope` sees it (a person who isn't in it gets a 404, as if it didn't
/// exist). An old name answers [`Error::Moved`] to those who see the org.
pub(crate) fn org_for(c: &Conn<'_>, scope: Scope<'_>, r: &str) -> Result<String> {
    let Some((id, moved)) = locate(c, r)? else { return Err(no_org(r)) };
    if let Scope::Member(user) = scope
        && role_in(c, &id, user)?.is_none()
    {
        return Err(no_org(r));
    }
    match moved {
        Some(now) => Err(Error::Moved(now)),
        None => Ok(id),
    }
}

fn load_org(c: &Conn<'_>, id: &str, user: Option<&str>) -> Result<Org> {
    let role = if user.is_some() { "(SELECT m.role FROM org_members m WHERE m.org_id = o.id AND m.user_id = ?2)" } else { "NULL" };
    let sql = format!("SELECT {ORG_COLUMNS}, {role} FROM orgs o WHERE o.id = ?1");
    let org = match user {
        Some(u) => c.query_row(&sql, [id, u], org_row).optional()?,
        None => c.query_row(&sql, [id], org_row).optional()?,
    };
    org.ok_or_else(|| no_org(id))
}

/// The org's owners who can sign in, from `owners` (read before the write).
fn keeps_an_owner(c: &Conn<'_>, org: &str, leaving: &str, signing: &HashSet<String>) -> Result<()> {
    let owners: Vec<String> = c.query("SELECT user_id FROM org_members WHERE org_id = ? AND role = 'owner'", [org], |r| r.get(0))?;
    if owners.iter().any(|o| o != leaving && signing.contains(o)) {
        return Ok(());
    }
    Err(Error::LastOwner("the org would have no owner who can sign in: make someone else an owner first".into()))
}

/// The projects in `org`'s namespace, with the org itself first: what a person who loses (some of)
/// their role there may have lost (`org.lost`, as a group's `group.lost`).
fn reach_of(c: &Conn<'_>, org: &str) -> Result<Vec<String>> {
    let mut out = vec![org.to_string()];
    out.extend(c.query::<String>("SELECT id FROM projects WHERE owner = ? ORDER BY id", [org], |r| r.get(0))?);
    Ok(out)
}

fn lost(c: &Conn<'_>, now: i64, org: &str, actor: &Actor, user: &str) -> Result<()> {
    let projects = reach_of(c, org)?;
    record(c, now, "org.lost", org, actor, Some(user), json!({ "projects": projects }))
}

/// `user`'s own role in `org` from its row: `direct` is NULL when it's `role` (every membership
/// made by an invite or with the org), `none` when they're in only through linked groups.
fn direct_of(role: &str, direct: Option<&str>) -> Option<OrgRole> {
    match direct {
        None => Some(OrgRole::stored(role)),
        Some("none") => None,
        Some(d) => Some(OrgRole::stored(d)),
    }
}

/// What makes `user` a member of `org` besides themselves, highest role first: linked groups (a
/// stored `owner`, a hand edit, reads as `admin`: a group never makes an owner), and the org it's
/// affiliated with, where its people have access.
fn vias(c: &Conn<'_>, org: &str, user: &str) -> Result<Vec<OrgVia>> {
    let rows: Vec<(String, String, String)> = c.query(
        "SELECT og.group_id, g.name, og.role FROM org_groups og JOIN groups g ON g.id = og.group_id JOIN group_members gm ON gm.group_id = og.group_id WHERE og.org_id = ? AND gm.user_id = ? ORDER BY g.name, og.group_id",
        [org, user],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let mut out: Vec<OrgVia> = rows.into_iter().map(|(group, name, role)| OrgVia::of_group(group, name, &role)).collect();
    out.extend(crate::affiliations::through_parent(c, org, user)?.map(|(id, name, role)| OrgVia { group: None, org: Some(id), name, role }));
    out.sort_by_key(|v| std::cmp::Reverse(v.role));
    Ok(out)
}

/// What settling one membership did.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Settled {
    Same,
    Joined(OrgRole),
    Left(OrgRole),
    Changed(OrgRole, OrgRole),
    /// A group, or the org it's affiliated with, would have made them a member, but the org or the person is at a limit.
    Skipped,
}

/// Make `user`'s row in `org` say what their own role and what else makes them a member
/// ([`vias`]) give now: the higher of the two, their own kept apart. Only the row changes; the caller records events.
fn settle(c: &Conn<'_>, now: i64, org: &str, user: &str, added_by: &str) -> Result<Settled> {
    let row: Option<(String, Option<String>)> = c.query_row("SELECT role, direct FROM org_members WHERE org_id = ? AND user_id = ?", [org, user], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    let direct = row.as_ref().and_then(|(r, d)| direct_of(r, d.as_deref()));
    let via = vias(c, org, user)?.first().map(|v| v.role);
    let want = direct.max(via);
    let stored_direct = |want: OrgRole| match direct {
        Some(d) if d == want => None,
        Some(d) => Some(d.as_str()),
        None => Some("none"),
    };
    Ok(match (row, want) {
        (None, None) => Settled::Same,
        (None, Some(r)) => {
            let members: i64 = c.query_row("SELECT COUNT(*) FROM org_members WHERE org_id = ?", [org], |x| x.get(0))?;
            let orgs: i64 = c.query_row("SELECT COUNT(*) FROM org_members WHERE user_id = ?", [user], |x| x.get(0))?;
            if members >= MEMBERS_MAX || orgs >= ORGS_MAX {
                return Ok(Settled::Skipped);
            }
            c.execute("INSERT INTO org_members (org_id, user_id, role, direct, added_by, added_at) VALUES (?, ?, ?, ?, ?, ?)", params![org, user, r.as_str(), stored_direct(r), added_by, now])?;
            Settled::Joined(r)
        }
        (Some((old, _)), None) => {
            c.execute("DELETE FROM org_members WHERE org_id = ? AND user_id = ?", [org, user])?;
            Settled::Left(OrgRole::stored(&old))
        }
        (Some((old, _)), Some(r)) => {
            c.execute("UPDATE org_members SET role = ?, direct = ? WHERE org_id = ? AND user_id = ?", params![r.as_str(), stored_direct(r), org, user])?;
            let old = OrgRole::stored(&old);
            if old == r { Settled::Same } else { Settled::Changed(old, r) }
        }
    })
}

/// What changed somebody's membership besides themselves and the org's people.
#[derive(Clone, Copy)]
pub(crate) enum Through<'a> {
    /// A linked group's people, or its link.
    Group(&'a str),
    /// The people of the org this one is affiliated with, or what their link gives them.
    Parent(&'a str),
}

impl Through<'_> {
    /// `detail` with what it was through, as `group` or `parent` ([`out_since`] reads which).
    fn noted(self, mut detail: Value) -> Value {
        match self {
            Through::Group(g) => detail["group"] = json!(g),
            Through::Parent(o) => detail["parent"] = json!(o),
        }
        detail
    }
}

/// Settle `user`'s membership of `org` after a change to what it's `through`, and record what
/// changed: a join, a role, or a leave through the org's own leave path (`org.remove` and
/// `org.lost`, as a removal). The orgs affiliated with `org` follow.
pub(crate) fn settle_for(c: &Conn<'_>, now: i64, org: &str, user: &str, actor: &Actor, through: Through<'_>) -> Result<()> {
    match settle(c, now, org, user, &actor.id)? {
        Settled::Same => return Ok(()),
        Settled::Skipped => return record(c, now, "org.join_skipped", org, actor, Some(user), through.noted(json!({ "why": format!("an org has at most {MEMBERS_MAX} members, and a person is in at most {ORGS_MAX} orgs") }))),
        Settled::Joined(r) => {
            record(c, now, "org.join", org, actor, Some(user), through.noted(json!({ "role": r })))?;
            crate::org_shares::follow(c, now, actor, org, user)?;
        }
        Settled::Left(old) => {
            let why = match through {
                Through::Group(_) => "no longer in a linked group",
                Through::Parent(_) => "no longer in it through the org it's affiliated with",
            };
            record(c, now, "org.remove", org, actor, Some(user), through.noted(json!({ "role": old, "why": why })))?;
            crate::shortcuts::forget_org(c, user, org)?;
            lost(c, now, org, actor, user)?;
            crate::org_shares::follow(c, now, actor, org, user)?;
        }
        Settled::Changed(old, new) => {
            record(c, now, "org.role", org, actor, Some(user), through.noted(json!({ "old": old, "new": new })))?;
            if new < old {
                lost(c, now, org, actor, user)?;
            }
        }
    }
    match through {
        Through::Group(_) => crate::affiliations::follow(c, now, actor, org, user),
        Through::Parent(_) => Ok(()),
    }
}

/// `group`'s people `users` changed (added, removed, or the group deleted): their memberships of
/// every org it's linked to follow, in the caller's write.
pub(crate) fn follow_group(c: &Conn<'_>, now: i64, actor: &Actor, group: &str, users: &[String]) -> Result<()> {
    let orgs: Vec<String> = c.query("SELECT org_id FROM org_groups WHERE group_id = ? ORDER BY org_id", [group], |r| r.get(0))?;
    for org in &orgs {
        for u in users {
            settle_for(c, now, org, u, actor, Through::Group(group))?;
        }
    }
    Ok(())
}

/// `group` is being deleted: its links go, and its people's memberships follow (call before its
/// members are deleted; the links are gone when this returns).
pub(crate) fn drop_group_links(c: &Conn<'_>, now: i64, actor: &Actor, group: &str) -> Result<()> {
    let orgs: Vec<String> = c.query("SELECT org_id FROM org_groups WHERE group_id = ? ORDER BY org_id", [group], |r| r.get(0))?;
    if orgs.is_empty() {
        return Ok(());
    }
    let users: Vec<String> = c.query("SELECT user_id FROM group_members WHERE group_id = ? ORDER BY user_id", [group], |r| r.get(0))?;
    c.execute("DELETE FROM org_groups WHERE group_id = ?", [group])?;
    for org in &orgs {
        record(c, now, "org.group_unlink", org, actor, None, json!({ "group": group, "why": "the group was deleted" }))?;
        for u in &users {
            settle_for(c, now, org, u, actor, Through::Group(group))?;
        }
    }
    Ok(())
}

/// Who may link a group to an org besides being its owner: roll's operator (never a scoped
/// token), or a person who is in the group (as D11 for a project's group roles: otherwise an
/// owner could learn any group's people by linking it).
fn may_link(c: &Conn<'_>, actor: &Actor, group: &str) -> Result<()> {
    let Some(user) = &actor.user else {
        return if actor.grant.is_none() { Ok(()) } else { Err(Error::Forbidden("a token of the operator's never links a group: roll's operator or an org owner in the group does".into())) };
    };
    if c.query_row("SELECT 1 FROM group_members WHERE group_id = ? AND user_id = ?", [group, user.as_str()], |r| r.get::<_, i64>(0)).optional()?.is_none() {
        return Err(Error::Forbidden("only an org owner who is in the group links it".into()));
    }
    Ok(())
}

fn org_group_rows(c: &Conn<'_>, filter: &str, p: impl code_sql::Params) -> Result<Vec<OrgGroup>> {
    Ok(c.query(
        &format!("SELECT og.org_id, og.group_id, g.name, g.source, og.role, (SELECT COUNT(*) FROM group_members m WHERE m.group_id = og.group_id), og.added_by, og.added_at FROM org_groups og JOIN groups g ON g.id = og.group_id WHERE {filter} ORDER BY g.name, og.group_id"),
        p,
        |r| {
            let role: String = r.get(4)?;
            Ok(OrgGroup { org: r.get(0)?, group: r.get(1)?, name: r.get(2)?, source: r.get(3)?, role: OrgRole::stored(&role).min(OrgRole::Admin), members: r.get(5)?, added_by: r.get(6)?, added_at: r.get(7)? })
        },
    )?)
}

fn invite_rows(c: &Conn<'_>, filter: &str, p: impl code_sql::Params) -> Result<Vec<(OrgInvite, Option<String>)>> {
    Ok(c.query(
        &format!("SELECT i.id, i.org_id, o.name, i.user_id, i.email, i.role, i.state, i.created_by, i.created_at, i.expires_at FROM org_invites i JOIN orgs o ON o.id = i.org_id WHERE {filter} ORDER BY i.created_at, i.id"),
        p,
        |r| {
            let role: String = r.get(5)?;
            let invite = OrgInvite { id: r.get(0)?, org: r.get(1)?, org_name: r.get(2)?, handle: None, email: r.get(4)?, role: OrgRole::stored(&role), state: r.get(6)?, created_by: r.get(7)?, created_at: r.get(8)?, expires_at: r.get(9)? };
            Ok((invite, r.get::<_, Option<String>>(3)?))
        },
    )?)
}

/// A pending invite as an answer reads it.
struct Pending {
    id: String,
    org: String,
    user: Option<String>,
    email: Option<String>,
    role: String,
    expires_at: i64,
    created_by: String,
    created_at: i64,
}

fn pending(c: &Conn<'_>, key: &str) -> Result<Option<Pending>> {
    let (filter, value) = if key.starts_with("oin_") { ("id", key.to_string()) } else { ("token_hash", hash_token(key)) };
    Ok(c.query_row(&format!("SELECT id, org_id, user_id, email, role, expires_at, created_by, created_at FROM org_invites WHERE {filter} = ? AND state = 'pending'"), [value.as_str()], |r| {
        Ok(Pending { id: r.get(0)?, org: r.get(1)?, user: r.get(2)?, email: r.get(3)?, role: r.get(4)?, expires_at: r.get(5)?, created_by: r.get(6)?, created_at: r.get(7)? })
    })
    .optional()?)
}

impl Pending {
    fn for_person(&self, user: &str, email: Option<&str>) -> bool {
        match (&self.user, &self.email) {
            (Some(u), _) => u == user,
            (None, Some(e)) => email.is_some_and(|m| m == e),
            (None, None) => false,
        }
    }
}

impl Workspace {
    /// Who keeps an org's roll code owner (set once, by rolld).
    pub fn set_org_owners(&self, owners: std::sync::Arc<dyn OrgOwners>) {
        let _ = self.org_owners.set(owners);
    }

    /// `actor` with their session's rules when the request carried no grant (a person's own route,
    /// which rolld's gate only watches): what their memberships allow now.
    pub(crate) fn with_session(&self, mut actor: Actor) -> Result<Actor> {
        if let (Some(u), None) = (actor.user.clone(), &actor.grant) {
            actor.grant = Some(roles::session_scope(&self.memberships_of(&u)?));
        }
        Ok(actor)
    }

    /// The org `r` names (its id, its name, or a name it had), for rolld's gate: `None` when
    /// there's none.
    pub fn org_id(&self, r: &str) -> Result<Option<String>> {
        self.db.read(|c| Ok(locate(c, r)?.map(|(id, _)| id)))
    }

    /// The orgs `scope` sees, by name: a person's own, every one for the operator.
    pub fn orgs(&self, scope: Scope<'_>) -> Result<Vec<Org>> {
        self.db.read(|c| {
            Ok(match scope {
                Scope::All => c.query(&format!("SELECT {ORG_COLUMNS}, NULL FROM orgs o ORDER BY o.name"), (), org_row)?,
                Scope::Member(u) => c.query(&format!("SELECT {ORG_COLUMNS}, m.role FROM orgs o JOIN org_members m ON m.org_id = o.id WHERE m.user_id = ? ORDER BY o.name"), [u], org_row)?,
            })
        })
    }

    pub fn org(&self, scope: Scope<'_>, r: &str) -> Result<Org> {
        self.db.read(|c| {
            let id = org_for(c, scope, r)?;
            load_org(c, &id, scope_user(scope))
        })
    }

    /// A new org named `name`, with `maker` (a person) its first owner; the operator's has no
    /// members until someone is invited. Its roll code owner is made first, and removed again if
    /// the org can't be written.
    pub fn create_org(&self, actor: &Actor, maker: Option<&str>, name: &str, display_name: Option<&str>) -> Result<Org> {
        self.make_org(actor, maker, true, name, display_name, |_, _, _| Ok(()))
    }

    /// [`Workspace::create_org`], with `maker` its owner only when `maker_owns`, and `then` run in
    /// the write that makes it (with the moment and its id).
    pub(crate) fn make_org(&self, actor: &Actor, maker: Option<&str>, maker_owns: bool, name: &str, display_name: Option<&str>, then: impl Fn(&Conn<'_>, i64, &str) -> Result<()>) -> Result<Org> {
        let name = check_name(name)?;
        let display = check_display(display_name.unwrap_or(""))?;
        let display = if display.is_empty() { name.clone() } else { display };
        let hook = self.org_owners.get().cloned();
        let now = self.db.now_ms()?;
        self.db.read(|c| {
            if c.query_row("SELECT 1 FROM orgs WHERE name = ?", [name.as_str()], |r| r.get::<_, i64>(0)).optional()?.is_some() {
                return Err(Error::Conflict(format!("{name} is taken")));
            }
            if let Some(u) = maker {
                let n: i64 = c.query_row("SELECT COUNT(*) FROM org_members WHERE user_id = ?", [u], |r| r.get(0))?;
                if n >= ORGS_MAX {
                    return Err(Error::Limit(format!("a person is in at most {ORGS_MAX} orgs")));
                }
            }
            names::may_take(c, now, actor, &name).map(drop)
        })?;
        if let Some(h) = &hook {
            h.check_name(&name, actor.is_operator()).map_err(Error::Refused)?;
        }
        let code_owner = hook.as_ref().map(|h| h.create(&name, &display, actor.is_operator())).transpose().map_err(Error::Refused)?;
        let id = format!("org_{}", random(12));
        let made = self.db.write(|c| {
            if c.query_row("SELECT 1 FROM orgs WHERE name = ?", [name.as_str()], |r| r.get::<_, i64>(0)).optional()?.is_some() {
                return Err(Error::Conflict(format!("{name} is taken")));
            }
            names::take(c, now, actor, &name)?;
            // A name an org had before is free for a new one: its redirect ends.
            c.execute("DELETE FROM org_names WHERE name = ?", [name.as_str()])?;
            c.execute(
                "INSERT INTO orgs (id, name, display_name, code_owner, base_repo, base_project, created_by, created_at) VALUES (?, ?, ?, ?, 'read', 'viewer', ?, ?)",
                params![id, name, display, code_owner, actor.id, now],
            )?;
            if let Some(u) = maker.filter(|_| maker_owns) {
                c.execute("INSERT INTO org_members (org_id, user_id, role, added_by, added_at) VALUES (?, ?, 'owner', ?, ?)", params![id, u, u, now])?;
            }
            record(c, now, "org.create", &id, actor, maker, json!({ "name": name, "code_owner": code_owner }))?;
            then(c, now, &id)?;
            load_org(c, &id, maker)
        });
        if made.is_err()
            && let (Some(h), Some(o)) = (&hook, &code_owner)
            && let Err(e) = h.delete(o)
        {
            tracing::warn!(code_owner = %o, error = %e.message, "workspace: an org that wasn't made left its roll code owner");
        }
        self.run_events();
        made
    }

    /// Change what `change` names: the org's admins. A rename renames its roll code owner too, and
    /// the old name redirects, kept for it a while ([`names`]), until another org takes it.
    pub fn update_org(&self, actor: &Actor, r: &str, change: &OrgChange) -> Result<Org> {
        let name = change.name.as_deref().map(check_name).transpose()?;
        let display = change.display_name.as_deref().map(check_display).transpose()?;
        if let Some(b) = &change.base_repo_permission {
            check_base(b, &REPO_PERMISSIONS, "base_repo_permission")?;
        }
        if let Some(b) = &change.base_project_role {
            check_base(b, &PROJECT_ROLES_BASE, "base_project_role")?;
        }
        let (id, old, code_owner) = self.db.read(|c| {
            let id = org_for(c, actor.scope(), r)?;
            let (old, code_owner): (String, Option<String>) = c.query_row("SELECT name, code_owner FROM orgs WHERE id = ?", [id.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok::<_, Error>((id, old, code_owner))
        })?;
        if !actor.allowed(&id, Action::Admin) {
            return Err(Error::Forbidden("only the org's owners and admins change it".into()));
        }
        let rename = name.filter(|n| *n != old);
        let hook = self.org_owners.get().cloned();
        let now = self.db.now_ms()?;
        if let Some(n) = &rename {
            self.db.read(|c| {
                if c.query_row("SELECT 1 FROM orgs WHERE name = ?", [n.as_str()], |r| r.get::<_, i64>(0)).optional()?.is_some() {
                    return Err(Error::Conflict(format!("{n} is taken")));
                }
                names::may_take(c, now, actor, n).map(drop)
            })?;
            if let (Some(h), Some(o)) = (&hook, &code_owner) {
                h.check_name(n, actor.is_operator()).map_err(Error::Refused)?;
                h.rename(o, n, actor.is_operator()).map_err(Error::Refused)?;
            }
        }
        let user = actor.user.clone();
        let done = self.db.write(|c| {
            let current: String = c.query_row("SELECT name FROM orgs WHERE id = ?", [id.as_str()], |r| r.get(0)).optional()?.ok_or_else(|| no_org(r))?;
            if let Some(n) = &rename {
                if c.query_row("SELECT 1 FROM orgs WHERE name = ? AND id <> ?", [n.as_str(), id.as_str()], |r| r.get::<_, i64>(0)).optional()?.is_some() {
                    return Err(Error::Conflict(format!("{n} is taken")));
                }
                names::take(c, now, actor, n)?;
                names::keep(c, now, &id, &current, None)?;
                c.execute("UPDATE orgs SET name = ? WHERE id = ?", [n.as_str(), id.as_str()])?;
                c.execute("DELETE FROM org_names WHERE name = ?", [n.as_str()])?;
                c.execute("INSERT INTO org_names (name, org_id) VALUES (?, ?) ON CONFLICT (name) DO UPDATE SET org_id = excluded.org_id", [current.as_str(), id.as_str()])?;
                record(c, now, "org.rename", &id, actor, None, json!({ "old": current, "new": n }))?;
            }
            let mut fields = serde_json::Map::new();
            if let Some(d) = &display {
                let d = if d.is_empty() { rename.clone().unwrap_or(current.clone()) } else { d.clone() };
                c.execute("UPDATE orgs SET display_name = ? WHERE id = ?", [d.as_str(), id.as_str()])?;
                fields.insert("display_name".into(), json!(d));
            }
            if let Some(b) = &change.base_repo_permission {
                c.execute("UPDATE orgs SET base_repo = ? WHERE id = ?", [b.as_str(), id.as_str()])?;
                fields.insert("base_repo_permission".into(), json!(b));
            }
            if let Some(b) = &change.base_project_role {
                c.execute("UPDATE orgs SET base_project = ? WHERE id = ?", [b.as_str(), id.as_str()])?;
                fields.insert("base_project_role".into(), json!(b));
            }
            if let Some(on) = change.member_machines {
                c.execute("UPDATE orgs SET member_machines = ? WHERE id = ?", params![on, id.as_str()])?;
                fields.insert("member_machines".into(), json!(on));
            }
            if !fields.is_empty() {
                record(c, now, "org.update", &id, actor, None, Value::Object(fields))?;
            }
            load_org(c, &id, user.as_deref())
        });
        if done.is_err()
            && let (Some(_), Some(h), Some(o)) = (&rename, &hook, &code_owner)
            && let Err(e) = h.rename(o, &old, true)
        {
            tracing::warn!(code_owner = %o, error = %e.message, "workspace: an org's rename failed after its roll code owner's; it keeps the new name");
        }
        self.run_events();
        done
    }

    /// Delete an org: its owners, only when it's empty (no projects, kept or live, and no repos).
    /// Its members, invites and roll code owner go with it.
    pub fn delete_org(&self, actor: &Actor, r: &str) -> Result<()> {
        let (id, code_owner) = self.db.read(|c| {
            let id = org_for(c, actor.scope(), r)?;
            let code_owner: Option<String> = c.query_row("SELECT code_owner FROM orgs WHERE id = ?", [id.as_str()], |r| r.get(0))?;
            Ok::<_, Error>((id, code_owner))
        })?;
        if !actor.allowed(&id, Action::Delete) {
            return Err(Error::Forbidden("only the org's owners delete it".into()));
        }
        let not_empty = |what: String| Error::Refused(Refusal { status: 409, code: "not_empty".into(), message: format!("the org still has {what}: move or delete it first") });
        let hook = self.org_owners.get().cloned();
        if let (Some(h), Some(o)) = (&hook, &code_owner) {
            let n = h.repos(o).map_err(Error::Refused)?;
            if n > 0 {
                return Err(not_empty(format!("{n} repositor{}", if n == 1 { "y" } else { "ies" })));
            }
        }
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let projects: Vec<String> = c.query("SELECT name FROM projects WHERE owner = ?1 UNION SELECT name FROM deleted_projects WHERE owner = ?1 ORDER BY 1", [id.as_str()], |r| r.get(0))?;
            if !projects.is_empty() {
                return Err(not_empty(format!("project{} {}", if projects.len() == 1 { "" } else { "s" }, projects.join(", "))));
            }
            crate::affiliations::forget_deleted(c, now, actor, &id)?;
            let members: Vec<String> = c.query("SELECT user_id FROM org_members WHERE org_id = ?", [id.as_str()], |r| r.get(0))?;
            for m in &members {
                record(c, now, "org.lost", &id, actor, Some(m), json!({ "projects": [id] }))?;
            }
            crate::org_shares::forget_org(c, now, actor, &id)?;
            for t in ["org_members", "org_invites", "org_names", "org_groups", "org_name_use"] {
                c.execute(&format!("DELETE FROM {t} WHERE org_id = ?"), [id.as_str()])?;
            }
            crate::shortcuts::forget_deleted_org(c, &id)?;
            let name: Option<String> = c.query_row("SELECT name FROM orgs WHERE id = ?", [id.as_str()], |r| r.get(0)).optional()?;
            names::keep_deleted(c, now, actor, &id, &name.ok_or_else(|| no_org(r))?)?;
            c.execute("DELETE FROM orgs WHERE id = ?", [id.as_str()])?;
            record(c, now, "org.delete", &id, actor, None, json!({ "code_owner": code_owner }))?;
            Ok(())
        })?;
        if let (Some(h), Some(o)) = (&hook, &code_owner)
            && let Err(e) = h.delete(o)
        {
            tracing::warn!(code_owner = %o, error = %e.message, "workspace: a deleted org's roll code owner stayed");
        }
        self.run_events();
        Ok(())
    }

    /// The org's members. Emails only for its admins.
    pub fn org_members(&self, actor: &Actor, r: &str) -> Result<Vec<OrgMember>> {
        let (id, rows, mut via) = self.db.read(|c| {
            let id = org_for(c, actor.scope(), r)?;
            let rows: Vec<MemberRow> = c.query("SELECT user_id, role, direct, added_by, added_at, public FROM org_members WHERE org_id = ? ORDER BY added_at, user_id", [id.as_str()], member_row)?;
            let mut via: std::collections::HashMap<String, Vec<OrgVia>> = std::collections::HashMap::new();
            let links: Vec<(String, String, String, String)> = c.query(
                "SELECT gm.user_id, og.group_id, g.name, og.role FROM org_groups og JOIN groups g ON g.id = og.group_id JOIN group_members gm ON gm.group_id = og.group_id WHERE og.org_id = ? ORDER BY og.role = 'admin' DESC, g.name, og.group_id",
                [id.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            for (user, group, name, role) in links {
                via.entry(user).or_default().push(OrgVia::of_group(group, name, &role));
            }
            for (user, org, name, role) in crate::affiliations::all_through_parent(c, &id, actor.user.as_deref())? {
                via.entry(user).or_default().push(OrgVia { group: None, org: Some(org), name, role });
            }
            for v in via.values_mut() {
                v.sort_by_key(|v| std::cmp::Reverse(v.role));
            }
            Ok::<_, Error>((id, rows, via))
        })?;
        let emails = actor.allowed(&id, Action::Admin);
        Ok(rows.into_iter().map(|m| {
            let v = via.remove(&m.user).unwrap_or_default();
            self.org_member(&id, m, v, emails)
        }).collect())
    }

    fn org_member(&self, org: &str, m: MemberRow, via: Vec<OrgVia>, emails: bool) -> OrgMember {
        let p = self.person(&m.user);
        OrgMember {
            org: org.into(),
            handle: p.as_ref().map_or_else(|| m.user.clone(), |p| p.handle.clone()),
            email: p.as_ref().and_then(|p| p.email.clone()).filter(|_| emails),
            inactive: p.is_none(),
            direct: direct_of(&m.role, m.direct.as_deref()).is_some(),
            via,
            public: m.public,
            role: OrgRole::stored(&m.role),
            user: m.user,
            added_by: m.added_by,
            added_at: m.added_at,
        }
    }

    fn org_member_now(&self, org: &str, user: &str, emails: bool) -> Result<OrgMember> {
        let (row, via) = self.db.read(|c| {
            let row = c.query_row("SELECT user_id, role, direct, added_by, added_at, public FROM org_members WHERE org_id = ? AND user_id = ?", [org, user], member_row).optional()?;
            Ok::<_, Error>((row, vias(c, org, user)?))
        })?;
        let row = row.ok_or_else(|| Error::NotFound(format!("{user} isn't in the org")))?;
        Ok(self.org_member(org, row, via, emails))
    }

    /// Show or hide `user`'s own membership of the org on their public profile: theirs alone to
    /// set, whatever their role (nobody sets it for them).
    pub fn set_org_public(&self, actor: &Actor, r: &str, user: &str, public: bool) -> Result<OrgMember> {
        let id = self.db.read(|c| org_for(c, actor.scope(), r))?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            if role_in(c, &id, user)?.is_none() {
                return Err(Error::NotFound(format!("{user} isn't in the org")));
            }
            c.execute("UPDATE org_members SET public = ? WHERE org_id = ? AND user_id = ?", params![i64::from(public), id.as_str(), user])?;
            record(c, now, "org.visibility", &id, actor, Some(user), json!({ "public": public }))
        })?;
        self.run_events();
        self.org_member_now(&id, user, actor.allowed(&id, Action::Admin))
    }

    /// The roll code owners of the orgs `user` shows on their public profile, each with how many
    /// members it has: for anyone to read, so only what the person chose to show.
    pub fn public_orgs(&self, user: &str) -> Result<Vec<(String, u64)>> {
        self.db.read(|c| {
            Ok(c.query(
                "SELECT o.code_owner, (SELECT COUNT(*) FROM org_members c WHERE c.org_id = o.id) FROM org_members m JOIN orgs o ON o.id = m.org_id WHERE m.user_id = ? AND m.public = 1 AND o.code_owner IS NOT NULL ORDER BY o.name",
                [user],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?.max(0) as u64)),
            )?)
        })
    }

    /// The SCIM groups linked to the org (its owners and admins).
    pub fn org_groups(&self, actor: &Actor, r: &str) -> Result<Vec<OrgGroup>> {
        let (id, rows) = self.db.read(|c| {
            let id = org_for(c, actor.scope(), r)?;
            let rows = org_group_rows(c, "og.org_id = ?", [id.as_str()])?;
            Ok::<_, Error>((id, rows))
        })?;
        if !actor.allowed(&id, Action::Admin) {
            return Err(Error::Forbidden("only the org's owners and admins see its linked groups".into()));
        }
        Ok(rows)
    }

    /// Link SCIM group `group` to the org as `role` (`member` or `admin`, never `owner`), or change
    /// the role of its link: the org's owners (or roll's operator), and a person only for a group
    /// they're in. Its people are members from this write on, as long as they're in the group.
    pub fn link_org_group(&self, actor: &Actor, r: &str, group: &str, role: &str) -> Result<OrgGroup> {
        let role = OrgRole::parse(role)?;
        if role == OrgRole::Owner {
            return Err(Error::BadRequest("a group never makes an org owner: owners are people (make someone an owner in Members)".into()));
        }
        let id = self.db.read(|c| org_for(c, actor.scope(), r))?;
        if !actor.may_grant(&id, OrgRole::Owner.rules_role(), None) {
            return Err(Error::Forbidden("only the org's owners link a group to it".into()));
        }
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let g = crate::groups::load(c, group)?.ok_or_else(|| Error::NotFound(format!("no group {group}")))?;
            if g.connection().is_none() {
                return Err(Error::BadRequest(format!("{} isn't from an identity provider: only a SCIM group is linked to an org", g.name)));
            }
            may_link(c, actor, group)?;
            let old: Option<String> = c.query_row("SELECT role FROM org_groups WHERE org_id = ? AND group_id = ?", [id.as_str(), group], |r| r.get(0)).optional()?;
            if old.is_none() {
                let links: i64 = c.query_row("SELECT COUNT(*) FROM org_groups WHERE org_id = ?", [id.as_str()], |r| r.get(0))?;
                if links >= ORG_GROUPS_MAX {
                    return Err(Error::Limit(format!("an org links at most {ORG_GROUPS_MAX} groups")));
                }
                let joining: i64 = c.query_row(
                    "SELECT COUNT(*) FROM group_members gm WHERE gm.group_id = ?1 AND NOT EXISTS (SELECT 1 FROM org_members om WHERE om.org_id = ?2 AND om.user_id = gm.user_id)",
                    [group, id.as_str()],
                    |r| r.get(0),
                )?;
                let members: i64 = c.query_row("SELECT COUNT(*) FROM org_members WHERE org_id = ?", [id.as_str()], |r| r.get(0))?;
                if members + joining > MEMBERS_MAX {
                    return Err(Error::Limit(format!("an org has at most {MEMBERS_MAX} members: {} would make {}", g.name, members + joining)));
                }
            }
            c.execute(
                "INSERT INTO org_groups (org_id, group_id, role, added_by, added_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT (org_id, group_id) DO UPDATE SET role = excluded.role",
                params![id, group, role.as_str(), actor.id, now],
            )?;
            record(c, now, "org.group_link", &id, actor, None, json!({ "group": group, "name": g.name, "role": role, "old": old }))?;
            let users: Vec<String> = c.query("SELECT user_id FROM group_members WHERE group_id = ? ORDER BY user_id", [group], |r| r.get(0))?;
            for u in &users {
                settle_for(c, now, &id, u, actor, Through::Group(group))?;
            }
            Ok(())
        })?;
        self.run_events();
        self.db.read(|c| org_group_rows(c, "og.org_id = ? AND og.group_id = ?", [id.as_str(), group]))?.pop().ok_or_else(|| Error::NotFound(format!("no group {group}")))
    }

    /// Unlink `group` from the org (its owners, or roll's operator): its people who aren't members
    /// otherwise leave, through the org's leave path; a direct member stays as they were.
    pub fn unlink_org_group(&self, actor: &Actor, r: &str, group: &str) -> Result<()> {
        let id = self.db.read(|c| org_for(c, actor.scope(), r))?;
        if !actor.may_grant(&id, OrgRole::Owner.rules_role(), None) {
            return Err(Error::Forbidden("only the org's owners unlink a group".into()));
        }
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            if c.execute("DELETE FROM org_groups WHERE org_id = ? AND group_id = ?", [id.as_str(), group])? == 0 {
                return Err(Error::NotFound(format!("{group} isn't linked to the org")));
            }
            record(c, now, "org.group_unlink", &id, actor, None, json!({ "group": group }))?;
            let users: Vec<String> = c.query("SELECT user_id FROM group_members WHERE group_id = ? ORDER BY user_id", [group], |r| r.get(0))?;
            for u in &users {
                settle_for(c, now, &id, u, actor, Through::Group(group))?;
            }
            Ok(())
        })?;
        self.run_events();
        Ok(())
    }

    /// The org's owners who can sign in now (looked up before a write: accounts are another
    /// database's).
    pub(crate) fn signing_org_owners(&self, org: &str) -> Result<HashSet<String>> {
        let owners: Vec<String> = self.db.read(|c| Ok::<_, Error>(c.query("SELECT user_id FROM org_members WHERE org_id = ? AND role = 'owner'", [org], |r| r.get(0))?))?;
        Ok(owners.into_iter().filter(|o| self.person(o).is_some()).collect())
    }

    /// Change `user`'s role in the org: the old and the new role must both be the actor's to give.
    pub fn set_org_role(&self, actor: &Actor, r: &str, user: &str, role: &str) -> Result<OrgMember> {
        let role = OrgRole::parse(role)?;
        let id = self.db.read(|c| org_for(c, actor.scope(), r))?;
        let signing = self.signing_org_owners(&id)?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let Some(old) = role_in(c, &id, user)? else { return Err(Error::NotFound(format!("{user} isn't in the org"))) };
            if !actor.may_grant(&id, old.rules_role(), None) || !actor.may_grant(&id, role.rules_role(), None) {
                return Err(Error::Forbidden(format!("you can't change an org {} into an {}: it's more than your own role gives", old.as_str(), role.as_str())));
            }
            // Their own role; a linked group, or the org it's affiliated with, may keep them
            // higher (settle takes the higher one).
            let stays_owner = vias(c, &id, user)?.first().is_some_and(|v| v.role == OrgRole::Owner);
            if old == OrgRole::Owner && role != OrgRole::Owner && !stays_owner {
                keeps_an_owner(c, &id, user, &signing)?;
            }
            c.execute("UPDATE org_members SET direct = ? WHERE org_id = ? AND user_id = ?", [role.as_str(), id.as_str(), user])?;
            settle(c, now, &id, user, &actor.id)?;
            let new = role_in(c, &id, user)?.unwrap_or(role);
            record(c, now, "org.role", &id, actor, Some(user), json!({ "old": old, "new": new, "direct": role }))?;
            if new < old {
                lost(c, now, &id, actor, user)?;
            }
            crate::affiliations::follow(c, now, actor, &id, user)
        })?;
        self.run_events();
        self.org_member_now(&id, user, true)
    }

    /// Take `user` out of the org (the actor must be able to give their role), or, when `user` is
    /// the actor, leave it. Their open invites to it end too, whatever role they give.
    pub fn remove_org_member(&self, actor: &Actor, r: &str, user: &str) -> Result<()> {
        let leaving = actor.user.as_deref() == Some(user);
        let id = self.db.read(|c| org_for(c, actor.scope(), r))?;
        let signing = self.signing_org_owners(&id)?;
        let address = self.address(user)?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let Some(old) = role_in(c, &id, user)? else { return Err(Error::NotFound(format!("{user} isn't in the org"))) };
            if !leaving && !actor.may_grant(&id, old.rules_role(), None) {
                return Err(Error::Forbidden(format!("you can't remove an org {}: it's more than your own role gives", old.as_str())));
            }
            if let Some(v) = vias(c, &id, user)?.first() {
                return Err(Error::Managed(match &v.org {
                    Some(_) => format!("in through {}, the org this one is affiliated with: take them out there, or change who in {} has access here", v.name, v.name),
                    None => format!("in through {}, a group from your identity provider: take them out of it there, or unlink the group", v.name),
                }));
            }
            if old == OrgRole::Owner {
                keeps_an_owner(c, &id, user, &signing)?;
            }
            c.execute("DELETE FROM org_members WHERE org_id = ? AND user_id = ?", [id.as_str(), user])?;
            // The invites they made stay, and stop working: an accept asks the inviter's rights now.
            record(c, now, if leaving { "org.leave" } else { "org.remove" }, &id, actor, Some(user), json!({ "role": old }))?;
            let open: Vec<String> = c.query("SELECT id FROM org_invites WHERE org_id = ?1 AND state = 'pending' AND expires_at > ?2 AND (user_id = ?3 OR email = ?4)", params![id, now, user, address], |r| r.get(0))?;
            for invite in open {
                c.execute("UPDATE org_invites SET state = 'revoked' WHERE id = ?", [invite.as_str()])?;
                record(c, now, "org.invite_revoke", &id, actor, Some(user), json!({ "invite": invite, "why": "its person's membership ended" }))?;
            }
            crate::shortcuts::forget_org(c, user, &id)?;
            lost(c, now, &id, actor, user)?;
            crate::org_shares::follow(c, now, actor, &id, user)?;
            crate::affiliations::follow(c, now, actor, &id, user)
        })?;
        self.run_events();
        Ok(())
    }

    /// Invite a person by `handle`, or an address by `email`, into the org as `role`: the link
    /// (with its token) is in the answer once, and mailed.
    pub fn org_invite(&self, actor: &Actor, r: &str, handle: Option<&str>, email: Option<&str>, role: &str) -> Result<(OrgInvite, String)> {
        let role = OrgRole::parse(role)?;
        let (user, email, shown_handle) = match (handle.map(str::trim).filter(|h| !h.is_empty()), email.map(str::trim).filter(|e| !e.is_empty())) {
            (Some(h), None) => {
                let h = h.trim_start_matches('@').to_ascii_lowercase();
                let user = self.people.get().and_then(|p| p.user_by_handle(&h)).ok_or_else(|| Error::NotFound(format!("no one is called {h}")))?;
                (Some(user), None, Some(h))
            }
            (None, Some(e)) => (None, Some(normal_email(e)?), None),
            _ => return Err(Error::BadRequest("an invite names a handle or an email, one of them".into())),
        };
        let id = self.db.read(|c| org_for(c, actor.scope(), r))?;
        if !actor.may_grant(&id, role.rules_role(), None) {
            return Err(Error::Forbidden(format!("you can't invite an org {}: it's more than your own role gives", role.as_str())));
        }
        let me = actor.user.as_deref();
        let my_email = me.and_then(|u| self.person(u)).and_then(|p| p.email).map(|e| e.to_ascii_lowercase());
        if (user.is_some() && user.as_deref() == me) || (email.is_some() && email == my_email) {
            return Err(Error::Forbidden("you can't invite yourself".into()));
        }
        // Mailed to the person's own address for an invite by handle.
        let mail_to = match &user {
            Some(u) => self.person(u).and_then(|p| p.email),
            None => email.clone(),
        };
        let token = roll_auth::credentials::new_secret("rlv_");
        let invite = format!("oin_{}", random(12));
        let now = self.db.now_ms()?;
        let expires = now + members::INVITE_TTL_MS;
        let name = self.db.write(|c| {
            let name: String = c.query_row("SELECT name FROM orgs WHERE id = ?", [id.as_str()], |r| r.get(0)).optional()?.ok_or_else(|| no_org(r))?;
            if let Some(u) = &user
                && role_in(c, &id, u)?.is_some()
            {
                return Err(Error::Conflict("they're in the org already: change their role instead".into()));
            }
            let pending: i64 = c.query_row("SELECT COUNT(*) FROM org_invites WHERE org_id = ? AND state = 'pending' AND expires_at > ?", params![id, now], |r| r.get(0))?;
            if pending >= INVITES_MAX {
                return Err(Error::Limit(format!("an org has at most {INVITES_MAX} pending invites")));
            }
            // A pending invite to the same person replaced, only by someone who may give its role.
            let same: Vec<(String, String)> = c.query(
                // A NULL matches no row by itself, and Postgres can't type a parameter only tested for NULL.
                "SELECT id, role FROM org_invites WHERE org_id = ?1 AND state = 'pending' AND (user_id = ?2 OR email = ?3)",
                params![id, user, email],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            for (old, old_role) in &same {
                if !actor.may_grant(&id, OrgRole::stored(old_role).rules_role(), None) {
                    return Err(Error::Conflict(format!("they have a pending invite as {old_role}, which is more than your own role gives")));
                }
                c.execute("UPDATE org_invites SET state = 'revoked' WHERE id = ?", [old.as_str()])?;
                record(c, now, "org.invite_revoke", &id, actor, None, json!({ "invite": old, "why": "replaced" }))?;
            }
            c.execute(
                "INSERT INTO org_invites (id, org_id, token_hash, user_id, email, role, state, created_by, created_at, expires_at) VALUES (?, ?, ?, ?, ?, ?, 'pending', ?, ?, ?)",
                params![invite, id, hash_token(&token), user, email, role.as_str(), actor.id, now, expires],
            )?;
            record(c, now, "org.invite", &id, actor, user.as_deref(), json!({ "invite": invite, "email": email, "role": role }))?;
            Ok(name)
        })?;
        self.run_events();
        let url = self.mail_org_invite(mail_to.as_deref(), &name, role, &token);
        let out = OrgInvite { id: invite, org: id, org_name: name, handle: shown_handle, email, role, state: "pending".into(), created_by: actor.id.clone(), created_at: now, expires_at: expires };
        Ok((out, url))
    }

    /// An org invite's link (the token in it), mailed to `to` when there's an address.
    fn mail_org_invite(&self, to: Option<&str>, org_name: &str, role: OrgRole, token: &str) -> String {
        let url = format!("{}/dashboard/invites?org_invite={token}", self.web_url.get().map_or("", String::as_str));
        if let (Some(p), Some(to)) = (self.people.get(), to) {
            let text = format!("You're invited to the org {org_name} on roll as a {}. Sign in and accept it within 7 days:\n\n{url}\n", role.as_str());
            p.mail(to, &format!("You're invited to {org_name} on roll"), &text);
        }
        url
    }

    /// Send pending invite `invite` again: a fresh link (the old one stops working) for the same
    /// person and role, good for another 7 days, mailed again. In one write: the old invite is
    /// revoked and its successor made, by someone who may give its role.
    pub fn resend_org_invite(&self, actor: &Actor, r: &str, invite: &str) -> Result<(OrgInvite, String)> {
        let token = roll_auth::credentials::new_secret("rlv_");
        let fresh = format!("oin_{}", random(12));
        let now = self.db.now_ms()?;
        let expires = now + members::INVITE_TTL_MS;
        let (org, name, user, email, role) = self.db.write(|c| {
            let id = org_for(c, actor.scope(), r)?;
            let found: Option<(Option<String>, Option<String>, String)> = c
                .query_row("SELECT user_id, email, role FROM org_invites WHERE id = ? AND org_id = ? AND state = 'pending'", [invite, id.as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .optional()?;
            let Some((user, email, role)) = found else { return Err(Error::NotFound(format!("no pending invite {invite}"))) };
            let role = OrgRole::stored(&role);
            if !actor.may_grant(&id, role.rules_role(), None) {
                return Err(Error::Forbidden(format!("you can't resend an invite as {}: it's more than your own role gives", role.as_str())));
            }
            let name: String = c.query_row("SELECT name FROM orgs WHERE id = ?", [id.as_str()], |r| r.get(0))?;
            c.execute("UPDATE org_invites SET state = 'revoked' WHERE id = ?", [invite])?;
            record(c, now, "org.invite_revoke", &id, actor, None, json!({ "invite": invite, "why": "resent" }))?;
            c.execute(
                "INSERT INTO org_invites (id, org_id, token_hash, user_id, email, role, state, created_by, created_at, expires_at) VALUES (?, ?, ?, ?, ?, ?, 'pending', ?, ?, ?)",
                params![fresh, id, hash_token(&token), user, email, role.as_str(), actor.id, now, expires],
            )?;
            record(c, now, "org.invite", &id, actor, user.as_deref(), json!({ "invite": fresh, "email": email, "role": role, "resends": invite }))?;
            Ok((id, name, user, email, role))
        })?;
        self.run_events();
        let mail_to = match &user {
            Some(u) => self.person(u).and_then(|p| p.email),
            None => email.clone(),
        };
        let url = self.mail_org_invite(mail_to.as_deref(), &name, role, &token);
        let handle = user.as_deref().map(|u| self.handle(u));
        let out = OrgInvite { id: fresh, org, org_name: name, handle, email, role, state: "pending".into(), created_by: actor.id.clone(), created_at: now, expires_at: expires };
        Ok((out, url))
    }

    /// The org's pending invites (its admins), never a token.
    pub fn org_invites(&self, actor: &Actor, r: &str) -> Result<Vec<OrgInvite>> {
        let now = self.db.now_ms()?;
        let (id, rows) = self.db.read(|c| {
            let id = org_for(c, actor.scope(), r)?;
            let rows = invite_rows(c, "i.org_id = ? AND i.state = 'pending' AND i.expires_at > ?", params![id, now])?;
            Ok::<_, Error>((id, rows))
        })?;
        if !actor.allowed(&id, Action::Admin) {
            return Err(Error::Forbidden("only the org's owners and admins see its invites".into()));
        }
        Ok(self.with_handles(rows))
    }

    fn with_handles(&self, rows: Vec<(OrgInvite, Option<String>)>) -> Vec<OrgInvite> {
        rows.into_iter().map(|(mut i, user)| {
            i.handle = user.map(|u| self.handle(&u));
            i
        })
        .collect()
    }

    pub fn revoke_org_invite(&self, actor: &Actor, r: &str, invite: &str) -> Result<()> {
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let id = org_for(c, actor.scope(), r)?;
            let role: Option<String> = c.query_row("SELECT role FROM org_invites WHERE id = ? AND org_id = ? AND state = 'pending'", [invite, id.as_str()], |r| r.get(0)).optional()?;
            let Some(role) = role else { return Err(Error::NotFound(format!("no pending invite {invite}"))) };
            if !actor.may_grant(&id, OrgRole::stored(&role).rules_role(), None) {
                return Err(Error::Forbidden(format!("you can't revoke an invite as {role}: it's more than your own role gives")));
            }
            c.execute("UPDATE org_invites SET state = 'revoked' WHERE id = ?", [invite])?;
            record(c, now, "org.invite_revoke", &id, actor, None, json!({ "invite": invite }))
        })?;
        self.run_events();
        Ok(())
    }

    /// The pending org invites for `user`: by their handle or their address.
    pub fn my_org_invites(&self, user: &str) -> Result<Vec<OrgInvite>> {
        let email = self.person(user).and_then(|p| p.email).map(|e| e.to_ascii_lowercase());
        let now = self.db.now_ms()?;
        let rows = self.db.read(|c| {
            let mut open = vec![];
            for i in invite_rows(c, "i.state = 'pending' AND i.expires_at > ?1 AND (i.user_id = ?2 OR i.email = ?3)", params![now, user, email])? {
                if !out_since(c, &i.0.org, user, i.0.created_at)? {
                    open.push(i);
                }
            }
            Ok::<_, Error>(open)
        })?;
        Ok(self.with_handles(rows))
    }

    /// Accept (or decline) the org invite `key` names (its id or its token), as `user`: only when
    /// it's theirs, and, to accept, while whoever invited them may still give its role.
    pub fn answer_org_invite(&self, user: &str, key: &str, accept: bool, ip: Option<String>) -> Result<Option<OrgMember>> {
        // The same answer for every way it can fail: an invite can't be used to learn who has an
        // account or which addresses were invited.
        let gone = || Error::NotFound("this invite was used, revoked or has expired, or it's for someone else".into());
        let email = self.person(user).and_then(|p| p.email).map(|e| e.to_ascii_lowercase());
        let now = self.db.now_ms()?;
        let Some(found) = self.db.read(|c| pending(c, key))? else { return Err(gone()) };
        if !found.for_person(user, email.as_deref()) || found.expires_at <= now {
            return Err(gone());
        }
        let role = OrgRole::stored(&found.role);
        if accept {
            let inviter = self.inviter(&found.created_by);
            if inviter.as_ref().and_then(|a| a.user.as_deref()) == Some(user) {
                return Err(Error::Forbidden("an invite you made yourself can't be accepted".into()));
            }
            if !inviter.is_some_and(|a| a.may_grant(&found.org, role.rules_role(), None)) {
                return Err(Error::Forbidden("whoever invited you can no longer give this role: ask the org's admins for a new invite".into()));
            }
        }
        let actor = Actor { id: user.into(), user: Some(user.into()), ip, ..Default::default() };
        let org = self.db.write(|c| {
            let Some(p) = pending(c, &found.id)? else { return Err(gone()) };
            if p.org != found.org || p.role != found.role || !p.for_person(user, email.as_deref()) || p.expires_at <= now {
                return Err(gone());
            }
            if !accept {
                c.execute("UPDATE org_invites SET state = 'revoked', used_by = ?, used_at = ? WHERE id = ?", params![user, now, p.id])?;
                record(c, now, "org.decline", &p.org, &actor, Some(user), json!({ "invite": p.id }))?;
                return Ok(p.org);
            }
            if out_since(c, &p.org, user, p.created_at)? {
                return Err(gone());
            }
            let row: Option<(String, Option<String>)> = c.query_row("SELECT role, direct FROM org_members WHERE org_id = ? AND user_id = ?", [p.org.as_str(), user], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            if let Some((r, d)) = &row {
                if direct_of(r, d.as_deref()).is_some() {
                    return Err(Error::Conflict("you're in this org already: an admin changes your role".into()));
                }
                // In through a group (or the org it's affiliated with) until now: the invite's role is their own from here on.
                c.execute("UPDATE org_members SET direct = ? WHERE org_id = ? AND user_id = ?", [p.role.as_str(), p.org.as_str(), user])?;
                let before = OrgRole::stored(r);
                settle(c, now, &p.org, user, &p.created_by)?;
                c.execute("UPDATE org_invites SET state = 'used', used_by = ?, used_at = ? WHERE id = ?", params![user, now, p.id])?;
                let after = role_in(c, &p.org, user)?.unwrap_or(before);
                record(c, now, "org.accept", &p.org, &actor, Some(user), json!({ "invite": p.id, "role": p.role, "old": before, "new": after }))?;
                crate::affiliations::follow(c, now, &actor, &p.org, user)?;
                return Ok(p.org);
            }
            let members: i64 = c.query_row("SELECT COUNT(*) FROM org_members WHERE org_id = ?", [p.org.as_str()], |r| r.get(0))?;
            let orgs: i64 = c.query_row("SELECT COUNT(*) FROM org_members WHERE user_id = ?", [user], |r| r.get(0))?;
            if members >= MEMBERS_MAX || orgs >= ORGS_MAX {
                return Err(Error::Limit(format!("an org has at most {MEMBERS_MAX} members, and a person is in at most {ORGS_MAX} orgs")));
            }
            c.execute("INSERT INTO org_members (org_id, user_id, role, added_by, added_at) VALUES (?, ?, ?, ?, ?)", params![p.org, user, p.role, p.created_by, now])?;
            c.execute("UPDATE org_invites SET state = 'used', used_by = ?, used_at = ? WHERE id = ?", params![user, now, p.id])?;
            record(c, now, "org.accept", &p.org, &actor, Some(user), json!({ "invite": p.id, "role": p.role }))?;
            crate::org_shares::follow(c, now, &actor, &p.org, user)?;
            crate::affiliations::follow(c, now, &actor, &p.org, user)?;
            Ok(p.org)
        })?;
        self.run_events();
        if accept { self.org_member_now(&org, user, false).map(Some) } else { Ok(None) }
    }

    /// An org invite's token was found leaked: it stops working.
    pub(crate) fn revoke_leaked_org_invite(&self, token: &str) -> Option<String> {
        let now = self.db.now_ms().ok()?;
        let actor = Actor { id: "roll:leak".into(), ..Default::default() };
        self.db
            .write(|c| {
                let found: Option<(String, String)> = c.query_row("SELECT id, org_id FROM org_invites WHERE token_hash = ? AND state = 'pending'", [hash_token(token)], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
                let Some((id, org)) = found else { return Ok(None) };
                c.execute("UPDATE org_invites SET state = 'revoked' WHERE id = ?", [id.as_str()])?;
                record(c, now, "org.invite_revoke", &org, &actor, None, json!({ "invite": id, "why": "leaked" }))?;
                Ok::<_, Error>(Some(format!("invite {id} to org {org}")))
            })
            .ok()
            .flatten()
    }

    /// Whether `user` may put `kind ref` on org project `project` as the org's own (the canvas
    /// rule): they're one of the org's owners or admins, who are admins of its repos, and its
    /// projects stand for it. A failed lookup is a no.
    pub fn places_for_org(&self, user: &str, project: &str, kind: crate::Kind, r#ref: &str) -> bool {
        let Ok(r#ref) = self.canonical(kind, r#ref) else { return false };
        let manages = self.db.read(|c| {
            let org: Option<String> = c.query_row("SELECT owner FROM projects WHERE id = ?", [project], |r| r.get(0)).optional()?;
            let Some(org) = org.filter(|o| o.starts_with(roles::ORG_PREFIX)) else { return Ok::<_, Error>(None) };
            Ok(matches!(role_in(c, &org, user)?, Some(OrgRole::Owner | OrgRole::Admin)).then_some(org))
        });
        matches!(manages, Ok(Some(org)) if self.owners.get().is_some_and(|o| o.trusts(&org, kind, &r#ref)))
    }

    /// The people of the org whose roll code owner is `code_owner`, for its public page: how many
    /// members it has, and `limit` at most of them as `(user, is an owner)`, owners first, then
    /// whoever has been in longest. Every member when `all` (the asker is in the org), else only
    /// the ones who show their membership publicly: a count names nobody.
    pub fn org_people(&self, code_owner: &str, all: bool, limit: usize) -> Result<(u64, Vec<(String, bool)>)> {
        self.db.read(|c| {
            let Some(org) = c.query_row("SELECT id FROM orgs WHERE code_owner = ?", [code_owner], |r| r.get::<_, String>(0)).optional()? else { return Ok((0, Vec::new())) };
            let count: i64 = c.query_row("SELECT COUNT(*) FROM org_members WHERE org_id = ?", [org.as_str()], |r| r.get(0))?;
            let shown = if all { "" } else { "AND public = 1" };
            let members = c.query(
                &format!("SELECT user_id, role FROM org_members WHERE org_id = ? {shown} ORDER BY CASE role WHEN 'owner' THEN 0 ELSE 1 END, added_at, user_id LIMIT ?"),
                params![org, limit as i64],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)? == "owner")),
            )?;
            Ok((count.max(0) as u64, members))
        })
    }

    /// The org `r` names (its id, its name or a name it had) and what's in it: the org itself, then
    /// the projects in its namespace, as `org.lost` names them. With `user`, only when they're one of
    /// its owners or admins now: whose tokens they may stop (docs/permissions.md, "Org admins").
    /// Read on every request, never cached; `None` when there's no such org, or `user` doesn't run it.
    pub fn org_admin_reach(&self, user: Option<&str>, r: &str) -> Result<Option<(String, Vec<String>)>> {
        self.db.read(|c| {
            let Some((id, _)) = locate(c, r)? else { return Ok(None) };
            if let Some(u) = user
                && !matches!(role_in(c, &id, u)?, Some(OrgRole::Owner | OrgRole::Admin))
            {
                return Ok(None);
            }
            Ok(Some((id.clone(), reach_of(c, &id)?)))
        })
    }

    /// [`Workspace::org_admin_reach`] for every org `user` is an owner or admin of now, by id.
    pub fn org_admin_reaches(&self, user: &str) -> Result<Vec<(String, Vec<String>)>> {
        self.db.read(|c| {
            let orgs: Vec<String> = c.query("SELECT org_id FROM org_members WHERE user_id = ? AND role IN ('owner', 'admin') ORDER BY org_id", [user], |r| r.get(0))?;
            orgs.into_iter().map(|o| Ok((o.clone(), reach_of(c, &o)?))).collect()
        })
    }

    /// What `user` reaches of each of their orgs' roll code owners, read on every request roll
    /// code serves them (never cached).
    pub fn org_reach(&self, user: &str) -> Result<Vec<OrgReach>> {
        self.db.read(|c| {
            Ok(c.query(
                "SELECT o.id, o.code_owner, m.role, o.base_repo, o.member_machines FROM org_members m JOIN orgs o ON o.id = m.org_id WHERE m.user_id = ? AND o.code_owner IS NOT NULL ORDER BY o.id",
                [user],
                |r| {
                    let role: String = r.get(2)?;
                    Ok(OrgReach { org: r.get(0)?, code_owner: r.get(1)?, role: OrgRole::stored(&role), base_repo: r.get(3)?, member_machines: r.get::<_, i64>(4)? != 0 })
                },
            )?)
        })
    }

    /// Whether the org whose roll code owner is `code_owner` lets its members' own machines work
    /// on its repos ([`Org::member_machines`]); `None` when no org has that owner. Read on every
    /// grant and every use of one (never cached).
    pub fn member_machines(&self, code_owner: &str) -> Result<Option<bool>> {
        self.db.read(|c| Ok::<_, Error>(c.query_row("SELECT member_machines FROM orgs WHERE code_owner = ?", [code_owner], |r| r.get::<_, i64>(0)).optional()?.map(|on| on != 0)))
    }

    /// The roll code owners of the orgs the operator holds as roll's own: those named one of
    /// `own_names` (roll's own names) and those the operator's token made (`operator`,
    /// `token:…`). An org a person made, an admin or not, is never one. Read on every request.
    pub fn operator_orgs(&self, own_names: &[&str]) -> Result<Vec<String>> {
        let marks = vec!["?"; own_names.len()].join(",");
        let names = if own_names.is_empty() { "0".to_string() } else { format!("name IN ({marks})") };
        self.db.read(|c| {
            Ok::<_, Error>(c.query(
                &format!("SELECT code_owner FROM orgs WHERE code_owner IS NOT NULL AND ({names} OR created_by = 'operator' OR created_by LIKE 'token:%') ORDER BY code_owner"),
                own_names,
                |r| r.get(0),
            )?)
        })
    }

    /// The org whose roll code owner is `code_owner` (the billing seam's answer for a repo).
    pub fn org_of_code_owner(&self, code_owner: &str) -> Result<Option<String>> {
        self.db.read(|c| Ok::<_, Error>(c.query_row("SELECT id FROM orgs WHERE code_owner = ?", [code_owner], |r| r.get(0)).optional()?))
    }

    /// Whose project `id` is, for billing.
    pub fn namespace(&self, id: &str) -> Result<Namespace> {
        let owner: Option<String> = self.db.read(|c| Ok::<_, Error>(c.query_row("SELECT owner FROM projects WHERE id = ?", [id], |r| r.get(0)).optional()?))?;
        owner.map(|o| Namespace::of(&o)).ok_or_else(|| crate::not_found(id))
    }

    /// The org a new project goes in, for `actor`: one they're an owner or admin of.
    pub fn org_for_new_project(&self, actor: &Actor, r: &str) -> Result<String> {
        let actor = self.with_session(actor.clone())?;
        let id = self.db.read(|c| org_for(c, actor.scope(), r))?;
        // The person's org role decides (owners and admins); a token or a bot's turn in front of
        // them needs only what making is (`write`), as rolld's gate decided the route.
        if !actor.allowed_split(&id, Action::Write, Action::Admin) {
            return Err(Error::Forbidden("only the org's owners and admins make projects in it".into()));
        }
        Ok(id)
    }

    /// Whether `actor` may take project `project`, or something that's in it, away from the owner it
    /// has now, by the rule its transfer goes by: `Ok`, a 403 that says who may, or a 404 for a
    /// project they don't see. For a product whose own things change owner with their project (roll
    /// apps' services); what they need on the project itself is asked beside it.
    pub fn may_leave(&self, actor: &Actor, project: &str) -> Result<()> {
        let actor = self.with_session(actor.clone())?;
        self.db.read(|c| may_leave(c, &actor, &owner_of(c, actor.scope(), project)?))
    }

    /// Move project `project` into org `r`'s namespace: by someone who is an admin of both, and who
    /// may take it from the owner it leaves ([`may_leave`]). Its name must be free there, and none
    /// of its canvas may be on another of the org's projects already. Members and homes stay; from
    /// another org, that org's members keep only what they hold on the project itself
    /// ([`left_org`]).
    pub fn transfer_project(&self, actor: &Actor, project: &str, r: &str) -> Result<crate::Project> {
        let actor = self.with_session(actor.clone())?;
        let org = self.db.read(|c| org_for(c, actor.scope(), r))?;
        if !actor.manages(project) {
            return Err(Error::Forbidden("only the project's owners and admins transfer it".into()));
        }
        if !actor.allowed(&org, Action::Admin) {
            return Err(Error::Forbidden("a project moves only into an org you're an owner or admin of".into()));
        }
        let before = self.db.read(|c| owner_of(c, actor.scope(), project))?;
        let now = self.db.now_ms()?;
        let user = actor.user.clone();
        let p = self.db.write(|c| {
            // Asked again in the write: it may have moved since.
            let from = owner_of(c, actor.scope(), project)?;
            if from != before {
                return Err(Error::Conflict("the project moved meanwhile: look again".into()));
            }
            if from != org {
                may_leave(c, &actor, &from)?;
                let name: String = c.query_row("SELECT name FROM projects WHERE id = ?", [project], |r| r.get(0))?;
                name_free(c, &org, &name, None)?;
                let clash: Option<(String, String)> = c
                    .query_row(
                        "SELECT r.kind, r.ref FROM resources r WHERE r.project_id = ?1 AND EXISTS (SELECT 1 FROM resources x WHERE x.owner = ?2 AND x.kind = r.kind AND x.ref = r.ref) ORDER BY r.kind, r.ref LIMIT 1",
                        [project, org.as_str()],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if let Some((kind, r#ref)) = clash {
                    return Err(Error::Conflict(format!("{kind} {ref} is on another of the org's projects: take it off there first")));
                }
                c.execute("UPDATE resources SET owner = ? WHERE project_id = ?", [org.as_str(), project])?;
                c.execute("UPDATE projects SET owner = ? WHERE id = ?", [org.as_str(), project])?;
                record(c, now, "project.transfer", project, &actor, None, json!({ "from": from, "to": org }))?;
                // The org's people reach it now: the live feed tells them.
                crate::events::emit(c, project, now, crate::events::Kind::ProjectUpdated, project, &actor.id, json!({ "owner": org }))?;
                crate::org_shares::moved_in(c, now, &actor, project, &org)?;
                crate::thing_shares::owner_changed(c, now, &actor, project)?;
                if from.starts_with(roles::ORG_PREFIX) {
                    left_org(c, now, &actor, &from, project, &org)?;
                }
            }
            let mut p = load(c, project)?;
            if let Some(u) = &user {
                p.role = crate::groups::effective_role(c, project, u)?;
            }
            Ok::<_, Error>(p)
        })?;
        self.run_events();
        Ok(p)
    }

    /// Move org project `project` out of its org, into the namespace of the person asking, who
    /// owns it from then on: by someone who is the project's admin and the org's owner or admin,
    /// as moving one in. Its name must be free among theirs, and none of its canvas may be on
    /// another of their projects already. Its own members and homes stay; the org's members keep
    /// only what they were given on the project itself (each an `org.lost`).
    pub fn transfer_project_out(&self, actor: &Actor, project: &str) -> Result<crate::Project> {
        let actor = self.with_session(actor.clone())?;
        let Some(user) = actor.user.clone() else {
            return Err(Error::BadRequest("a project moves out of an org to a person: the operator isn't one".into()));
        };
        let org = self.db.read(|c| owner_of(c, actor.scope(), project))?;
        if !org.starts_with(roles::ORG_PREFIX) {
            return Err(Error::Conflict("the project isn't in an org".into()));
        }
        if !actor.manages(project) {
            return Err(Error::Forbidden("only the project's owners and admins transfer it".into()));
        }
        if !actor.allowed(&org, Action::Admin) {
            return Err(Error::Forbidden("a project moves out of an org only for its owners and admins".into()));
        }
        let now = self.db.now_ms()?;
        let p = self.db.write(|c| {
            // Asked again in the write: it may have moved since.
            let from: String = c.query_row("SELECT owner FROM projects WHERE id = ?", [project], |r| r.get(0)).optional()?.ok_or_else(|| crate::not_found(project))?;
            if from != org {
                return Err(Error::Conflict("the project moved meanwhile: look again".into()));
            }
            may_leave(c, &actor, &from)?;
            let name: String = c.query_row("SELECT name FROM projects WHERE id = ?", [project], |r| r.get(0))?;
            name_free(c, &user, &name, None)?;
            let clash: Option<(String, String)> = c
                .query_row(
                    "SELECT r.kind, r.ref FROM resources r WHERE r.project_id = ?1 AND EXISTS (SELECT 1 FROM resources x WHERE x.owner = ?2 AND x.kind = r.kind AND x.ref = r.ref) ORDER BY r.kind, r.ref LIMIT 1",
                    [project, user.as_str()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((kind, r#ref)) = clash {
                return Err(Error::Conflict(format!("{kind} {ref} is on another of your projects: take it off there first")));
            }
            c.execute("UPDATE resources SET owner = ? WHERE project_id = ?", [user.as_str(), project])?;
            c.execute("UPDATE projects SET owner = ? WHERE id = ?", [user.as_str(), project])?;
            // Theirs now, as a project's maker is (`members::first_owner`).
            c.execute(
                "INSERT INTO members (project_id, user_id, role, environments, added_by, added_at) VALUES (?, ?, 'owner', NULL, ?, ?) ON CONFLICT (project_id, user_id) DO UPDATE SET role = 'owner', environments = NULL",
                params![project, user, user, now],
            )?;
            record(c, now, "project.transfer", project, &actor, None, json!({ "from": org, "to": user }))?;
            crate::events::emit(c, project, now, crate::events::Kind::ProjectUpdated, project, &actor.id, json!({ "owner": user }))?;
            left_org(c, now, &actor, &org, project, &user)?;
            crate::thing_shares::owner_changed(c, now, &actor, project)?;
            let mut p = load(c, project)?;
            p.role = crate::groups::effective_role(c, project, &user)?;
            Ok::<_, Error>(p)
        })?;
        self.run_events();
        Ok(p)
    }
}

/// Whether `actor` may take a project, or what's in one, out of namespace `from` (a transfer asks
/// inside its write): an org's owners and admins (their role in it now, and what the request itself
/// may do there), a person their own, the operator everything. The project's admin alone never: its
/// owner would lose it.
fn may_leave(c: &Conn<'_>, actor: &Actor, from: &str) -> Result<()> {
    if actor.is_operator() {
        return Ok(());
    }
    if from.starts_with(roles::ORG_PREFIX) {
        let runs = match &actor.user {
            Some(u) => matches!(role_in(c, from, u)?, Some(OrgRole::Owner | OrgRole::Admin)),
            None => true,
        };
        if runs && actor.allowed(from, Action::Admin) {
            return Ok(());
        }
        return Err(Error::Forbidden("only an org's owners and admins move a project, or what's in one, out of the org".into()));
    }
    if from.is_empty() {
        return Err(Error::Forbidden("the project is the operator's: only the operator moves it or what's in it, not a token".into()));
    }
    if actor.user.as_deref() == Some(from) {
        return Ok(());
    }
    Err(Error::Forbidden("the project is another person's own: only they move it or what's in it".into()))
}

/// Project `project` left `org` for namespace `to`, in the write that moved it: the org's own row
/// says where it went, and each of the org's other people may have lost it (`org.lost`: their
/// confined tokens and leases there end unless they still hold what those need).
fn left_org(c: &Conn<'_>, now: i64, actor: &Actor, org: &str, project: &str, to: &str) -> Result<()> {
    record(c, now, "org.project_left", org, actor, None, json!({ "project": project, "to": to }))?;
    let members: Vec<String> = c.query("SELECT user_id FROM org_members WHERE org_id = ? AND user_id <> ? ORDER BY user_id", [org, to], |r| r.get(0))?;
    for m in &members {
        record(c, now, "org.lost", org, actor, Some(m), json!({ "projects": [project] }))?;
        let keeps = c.query_row(&format!("SELECT 1 WHERE {}", crate::groups::REACHES), [project, m.as_str()], |r| r.get::<_, i64>(0)).optional()?.is_some();
        // A shortcut is to what lives in an org they reach: it stays only for who reaches it in the
        // org it went to.
        if !(keeps && to.starts_with(roles::ORG_PREFIX)) {
            crate::shortcuts::forget_project(c, m, project)?;
        }
        // Out of their reach unless they hold a role on it still: the live feed tells them
        // (docs/workspace.md, "The live feed").
        if !keeps {
            let data = json!({ "user": m, "handle": m, "role": null, "environments": null, "reason": "org_transfer" });
            crate::events::emit(c, project, now, crate::events::Kind::MemberRemoved, m, &actor.id, data)?;
        }
    }
    Ok(())
}

/// An `org_members` row as answers read it.
struct MemberRow {
    user: String,
    role: String,
    direct: Option<String>,
    added_by: String,
    added_at: i64,
    public: bool,
}

fn member_row(r: &code_sql::Row<'_>) -> code_sql::Result<MemberRow> {
    Ok(MemberRow { user: r.get(0)?, role: r.get(1)?, direct: r.get(2)?, added_by: r.get(3)?, added_at: r.get(4)?, public: r.get::<_, i64>(5)? != 0 })
}

fn scope_user<'a>(scope: Scope<'a>) -> Option<&'a str> {
    match scope {
        Scope::All => None,
        Scope::Member(u) => Some(u),
    }
}

/// `user`'s role on `project` through the org whose namespace it's in (`none`: nothing).
pub(crate) fn project_role(c: &Conn<'_>, project: &str, user: &str) -> Result<Option<Role>> {
    let r: Option<String> = c
        .query_row(
            "SELECT CASE om.role WHEN 'owner' THEN 'owner' WHEN 'admin' THEN 'admin' ELSE o.base_project END FROM projects p JOIN org_members om ON om.org_id = p.owner JOIN orgs o ON o.id = om.org_id WHERE p.id = ? AND om.user_id = ?",
            [project, user],
            |r| r.get(0),
        )
        .optional()?;
    Ok(r.as_deref().and_then(Role::parse))
}
