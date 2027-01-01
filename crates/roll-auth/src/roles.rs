//! Project roles as rules (docs/members.md, "Built-in roles"): a membership is person × project ×
//! role, and a role is a fixed template of [`scope::Rule`]s over that one project. A person's
//! session grant is the union of their memberships' rules ([`session_scope`]), decided by the one
//! evaluator like any token's. Pure: no I/O.
//!
//! Every choice the user may still change (docs/members.md, "Open decisions") is a constant in
//! [`decisions`], so changing one is one edit here.

use crate::scope::{Action, Effect, Resources, Rule, Scope, Selector};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The open decisions D1–D9, each as the design's option (a).
pub mod decisions {
    /// D2: a viewer reveals no values (viewer is roll's `read`: names and history only).
    pub const VIEWER_REVEALS: bool = false;
    /// D3: a developer's default environments, when the membership names none.
    pub const DEVELOPER_DEFAULT: super::DeveloperDefault = super::DeveloperDefault::Unprotected;
    /// D4: a project admin (and owner) reveals in every environment, production too.
    pub const ADMIN_REVEALS_EVERYWHERE: bool = true;
    /// D5: an invite to an address without a roll account waits until roll's operator or an admin
    /// makes the account (only an admin gives someone new an account); project admins never make accounts.
    pub const INVITES_MAKE_ACCOUNTS: bool = false;
    /// D6: a resource made through a project has that project as its home, and the home is a
    /// source of trust (roll-workspace's `Workspace::trusts`).
    pub const HOMES: bool = true;
    /// D7: removing a member revokes their tokens confined to the project at once (audited);
    /// tokens reaching other projects only narrow.
    pub const REVOKE_CONFINED_ON_REMOVE: bool = true;
    /// D8: the operator's projects take members (the operator or an admin adds them).
    pub const OPERATOR_PROJECTS_TAKE_MEMBERS: bool = true;
    /// D9: roll's admin accounts stay the operator in every project, whatever their membership.
    pub const ADMIN_IS_OPERATOR: bool = true;
    /// Read-only Postgres SQL for a person who isn't roll's admin (a project's member, any role):
    /// held until fix/pg-readonly-no-secrets is on main. Its role reads with `pg_read_all_data`,
    /// which also reads subscriptions' and foreign servers' passwords, `pg_authid`'s SCRAM
    /// verifiers and others' SQL in `pg_stat_activity`. Turning it on is this line.
    pub const MEMBERS_READ_ONLY_SQL: bool = false;

    // Members v1.1 (docs/members-v1-1.md), D10–D18, each option (a).

    /// D10: a group never holds `owner` (owners stay people, so an identity provider adding
    /// someone to a group can't widen what a project trusts). A group role of `owner` is a 400.
    pub const GROUPS_HOLD_OWNER: bool = false;
    /// D11: who gives a group a role on a project.
    pub const GROUP_ASSIGNERS: super::GroupAssigners = super::GroupAssigners::OperatorOrMemberAdmin;
    /// D12: who makes roll's own (non-SCIM) groups: the operator and roll's admin accounts only.
    pub const PEOPLE_MAKE_GROUPS: bool = false;
    /// D18: SCIM `Groups` is off for each SSO connection until an admin turns it on.
    pub const SCIM_GROUPS_BY_DEFAULT: bool = false;
    /// D13: time-boxed elevation is off for a project until a project admin enables its policy.
    pub const ELEVATION_BY_DEFAULT: bool = false;
    /// D14: approvals an elevation needs, and when it reaches a protected environment (or names
    /// none, and so reaches every one).
    pub const ELEVATION_APPROVALS: u8 = 1;
    pub const ELEVATION_PROTECTED_APPROVALS: u8 = 2;
    /// D15: roll's admin accounts approve elevations, as the operator everywhere (D9).
    pub const ELEVATION_ADMINS_APPROVE: bool = true;
    /// D16: an elevation does the work only. It never decides for others: reviews, accepts,
    /// `approve-run`, `role:` approvers, members, tokens and decoys read the standing rules.
    pub const ELEVATION_DECIDES_FOR_OTHERS: bool = false;
    pub const ELEVATION_SEES_DECOYS: bool = false;
    /// D17: an elevation's default and longest length, in milliseconds.
    pub const ELEVATION_DEFAULT_MAX_MS: i64 = 8 * 3_600_000;
    pub const ELEVATION_MAX_MS: i64 = 24 * 3_600_000;
    /// D19: a live elevation reaches the person's sessions and `roll login`'s OAuth connection
    /// (roll's own CLI) only. Their other tokens (`rlt_…`, other `rlo_…` clients, an agent's) act
    /// within their standing rules: an approver approves a person doing a job, not every
    /// credential that person handed out. An agent that needs more asks with its own token.
    pub const ELEVATION_REACHES_OTHER_TOKENS: bool = false;
    /// A person's own token (an agent's over MCP, `access_request`) may ask for an elevation for
    /// them, named on the ask ("asked through token …") so its approvers see it. Since D19 the
    /// elevation never reaches that token, so asking gains it nothing; their session and `roll
    /// login` get it once someone else approves. `false`: asking takes their session only.
    pub const TOKENS_ASK_FOR_ELEVATION: bool = true;
    /// A token's ask waits, `unconfirmed`, for its person to confirm it in their own session (one
    /// click in the dashboard; a token is refused) before any approver sees it or is mailed; it
    /// lapses after 15 minutes. Why: D19 lets an elevation reach `roll login`'s connection, which
    /// agents often run on, so a prompt-injected agent could otherwise ask, get a busy approver's
    /// yes, and use it. A session's ask doesn't wait.
    pub const TOKEN_ELEVATION_ASKS_NEED_THE_PERSON: bool = true;

    // A fresh second factor for risky approvals (docs/permissions.md, "A fresh second factor"),
    // each the safest option (decided 2026-12-03).

    /// Approving an `ask` for one of these actions in a protected environment needs a fresh
    /// passkey (or, without one, TOTP) proof bound to that one approval.
    pub const FRESH_FACTOR_ACTIONS: &[crate::scope::Action] = &[crate::scope::Action::Delete, crate::scope::Action::Deploy, crate::scope::Action::Reveal, crate::scope::Action::Admin];
    // Who proves it: the person signed in, roll's admins too (being the operator doesn't skip
    // it); never the operator's token, which has no person to prove one.
    /// A proof is good for its one approval, within this long of its challenge.
    pub const FRESH_FACTOR_TTL_MS: i64 = 5 * 60_000;
    /// A chat button (Slack, Discord) never decides one: it answers with the dashboard's link.
    pub const FRESH_FACTOR_FROM_CHAT: bool = false;
}

/// D11's options: who may give a group a role on a project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupAssigners {
    /// The operator, or a project admin who is in the group themselves (so an admin can't read
    /// any group's member list by assigning it, or put a whole company in a project).
    OperatorOrMemberAdmin,
    /// Any project admin, for any group.
    AnyAdmin,
    /// The operator only.
    Operator,
}

/// D3's options: where a developer's role applies in full when the membership names no
/// environments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeveloperDefault {
    /// Every environment the product says isn't protected (`unprotected` rules), never `production`
    /// unless named.
    Unprotected,
    /// Every environment.
    All,
    /// None until named: a viewer everywhere.
    None,
}

/// The products whose routes are open to members (docs/members.md, "Phasing": v1 is workspace and
/// secrets, v1.1 previews and search, then the MCP gateway's upstreams homed in a project, then
/// Postgres, Redis and roll apps, and roll sqlite and roll mysql from their start). Other products' routes keep answering a person as they did.
pub const MEMBER_PRODUCTS: &[&str] = &["workspace", "secrets", "previews", "search", "mcp", "postgres", "redis", "apps", "sqlite", "mysql"];

/// Member products whose resources have no environments (a database is protected or not as a
/// whole, its own mark): a developer's environments, when the membership names some, narrow
/// nothing there, and their default (what isn't protected) is what they reach.
const WHOLE: &[&str] = &["redis", "sqlite", "mysql"];

/// Member products a developer only reads, as a viewer: Postgres has no protection mark of its own
/// yet (docs/members.md), so nothing tells a production database from another, and every one is
/// its project's admins' to change. Reading is its rows and settings, not SQL: members' read-only
/// SQL waits on [`decisions::MEMBERS_READ_ONLY_SQL`].
const READ_ONLY_FOR_DEVELOPERS: &[&str] = &["postgres"];

/// The built-in roles (D1: `viewer`, `developer`, `admin`, `owner`), weakest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Viewer,
    Developer,
    Admin,
    Owner,
}

impl Role {
    pub const ALL: [Role; 4] = [Role::Viewer, Role::Developer, Role::Admin, Role::Owner];

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Viewer => "viewer",
            Role::Developer => "developer",
            Role::Admin => "admin",
            Role::Owner => "owner",
        }
    }

    pub fn parse(s: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|r| r.as_str() == s)
    }

    /// What the role may do to the project itself (the workspace product): its members are managed
    /// with `admin`, and only an owner deletes it.
    fn workspace(self) -> &'static [Action] {
        match self {
            Role::Viewer | Role::Developer => &[Action::Read],
            Role::Admin => &[Action::Read, Action::Write, Action::Admin],
            Role::Owner => &[Action::Read, Action::Write, Action::Delete, Action::Admin],
        }
    }

    /// What the role may do to the project's upstream MCP servers (docs/mcp.md, "Gateway"): a call
    /// of a tool is the action it was pinned with, so a viewer calls read-only tools, a developer
    /// also the ones that write, and an admin or owner every one, and registers, reviews, curates
    /// and removes them. An upstream has no environments; what an admin or owner reveals is what
    /// its recorded calls held (docs/mcp.md, "Recording an upstream's calls"), which they turn on.
    fn mcp(self) -> &'static [Action] {
        match self {
            Role::Viewer => &[Action::Read],
            Role::Developer => &[Action::Read, Action::Write],
            Role::Admin | Role::Owner => &[Action::Read, Action::Write, Action::Delete, Action::Admin, Action::Reveal],
        }
    }
}

/// One membership as the rules see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Membership {
    /// `prj_…`
    pub project: String,
    pub role: Role,
    /// A developer's environments, where the role applies in full (`None`: [`decisions::DEVELOPER_DEFAULT`]).
    pub environments: Option<Vec<String>>,
}

fn allow(actions: &[Action]) -> BTreeMap<Action, Effect> {
    actions.iter().map(|a| (*a, Effect::Allow)).collect()
}

fn on(product: &str, project: &str, actions: &[Action]) -> Rule {
    Rule { product: product.into(), resources: Resources::Some(vec![Selector::Project { project: project.into() }]), environments: None, paths: None, unprotected: false, keys: None, hours: None, quota: None, within: None, actions: allow(actions) }
}

/// What an org's id starts with (docs/orgs.md). A membership whose `project` is an org is an org
/// role: `member` is [`Role::Viewer`], `admin` [`Role::Admin`], `owner` [`Role::Owner`], and its rules
/// are the workspace product's on the org alone (no other product has anything in an org itself;
/// what an org's projects give is their own memberships).
pub const ORG_PREFIX: &str = "org_";

/// The rules of one membership: the project itself, and each member product in it.
pub fn rules(m: &Membership) -> Vec<Rule> {
    let p = m.project.as_str();
    if p.starts_with(ORG_PREFIX) {
        return vec![on("workspace", p, m.role.workspace())];
    }
    let mut out = vec![on("workspace", p, m.role.workspace()), on("mcp", p, m.role.mcp())];
    for product in MEMBER_PRODUCTS.iter().filter(|p| !matches!(**p, "workspace" | "mcp")) {
        let viewer: &[Action] = if decisions::VIEWER_REVEALS { &[Action::Read, Action::Reveal] } else { &[Action::Read] };
        match m.role {
            Role::Viewer => out.push(on(product, p, viewer)),
            Role::Developer if READ_ONLY_FOR_DEVELOPERS.contains(product) => out.push(on(product, p, viewer)),
            Role::Developer => {
                out.push(on(product, p, viewer));
                let full = on(product, p, &[Action::Read, Action::Write, Action::Reveal]);
                match (&m.environments, decisions::DEVELOPER_DEFAULT) {
                    (_, DeveloperDefault::Unprotected | DeveloperDefault::All) if WHOLE.contains(product) => out.push(Rule { unprotected: true, ..full }),
                    (Some(envs), _) => out.push(Rule { environments: Some(envs.clone()), ..full }),
                    (None, DeveloperDefault::Unprotected) => out.push(Rule { unprotected: true, ..full }),
                    (None, DeveloperDefault::All) => out.push(full),
                    (None, DeveloperDefault::None) => {}
                }
            }
            Role::Admin | Role::Owner => {
                let mut every = Action::ALL.to_vec();
                if !decisions::ADMIN_REVEALS_EVERYWHERE {
                    every.retain(|a| *a != Action::Reveal);
                }
                out.push(on(product, p, &every));
            }
        }
    }
    // A developer works on the canvas every day: they put its cards where they want them, and
    // change nothing else about the project.
    if m.role == Role::Developer {
        let canvas = Selector::Id { id: p.into(), index: Some(crate::scope::CANVAS.into()) };
        out.push(Rule { resources: Resources::Some(vec![canvas]), ..on("workspace", p, &[Action::Write]) });
    }
    out
}

/// The weakest role whose rules let a member `action` `product` in a project (a developer's in the
/// environments their role reaches), for a refusal to say what would. A rule about one named part
/// of it isn't one.
pub fn weakest_allowed(product: &str, action: Action) -> Option<Role> {
    Role::ALL.into_iter().find(|role| {
        rules(&Membership { project: String::new(), role: *role, environments: None }).iter().any(|r| r.product == product && r.actions.get(&action) == Some(&Effect::Allow) && !matches!(&r.resources, Resources::Some(s) if s.iter().any(|s| matches!(s, Selector::Id { index: Some(_), .. }))))
    })
}

/// A person's session grant: every membership's rules, their own and their groups' (roles add
/// up: a union of rules, so one role through a group and another directly give both).
pub fn session_scope(memberships: &[Membership]) -> Scope {
    Scope(memberships.iter().flat_map(rules).collect())
}

/// What a project's people may do with one thing another project shared with it (docs/workspace.md,
/// "Sharing one thing"), never more than their role lets them do with the project's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    /// See it: what a viewer does.
    View,
    /// Work with it: read, write and see its credentials. Never delete it, deploy it or manage it.
    Use,
}

impl Access {
    pub const ALL: [Access; 2] = [Access::View, Access::Use];

    pub fn as_str(self) -> &'static str {
        match self {
            Access::View => "view",
            Access::Use => "use",
        }
    }

    pub fn parse(s: &str) -> Option<Access> {
        Access::ALL.into_iter().find(|a| a.as_str() == s)
    }
}

/// One thing shared with a project, as the rules of a person in that project see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedThing {
    /// Their role in the project it's shared with.
    pub through: Membership,
    pub product: String,
    pub id: String,
    pub access: Access,
}

/// The rules of one shared thing: what the person's role would give on it in their own project, cut
/// to what it's shared for, and naming it alone. So it says nothing of the project it belongs to.
pub fn shared_rules(t: &SharedThing) -> Vec<Rule> {
    let role = if t.access == Access::View { Role::Viewer } else { t.through.role };
    // What an upstream's recorded calls held is the business of the project that recorded them.
    let gives: &[Action] = if t.product == "mcp" { &[Action::Read, Action::Write] } else { &[Action::Read, Action::Write, Action::Reveal] };
    rules(&Membership { role, ..t.through.clone() })
        .into_iter()
        .filter(|r| r.product == t.product)
        .map(|mut r| {
            r.resources = Resources::Some(vec![Selector::Id { id: t.id.clone(), index: None }]);
            r.actions.retain(|a, _| gives.contains(a));
            r
        })
        .collect()
}

/// What an elevation to `role` on `project` gives (docs/members-v1-1.md, "What an elevation
/// gives"): the role's product rules in every environment, or in `environment` alone, protected or
/// not. Never a workspace rule, so an elevation never manages the project; and nothing of the MCP
/// gateway when it names an environment (an upstream has none).
pub fn elevation_rules(project: &str, role: Role, environment: Option<&str>) -> Vec<Rule> {
    // A developer's full rule is limited to the environments a membership names: every one here
    // (or the one asked for), set below.
    rules(&Membership { project: project.into(), role, environments: Some(Vec::new()) })
        .into_iter()
        .filter(|r| r.product != "workspace" && !(environment.is_some() && r.product == "mcp"))
        .map(|r| Rule { environments: environment.map(|e| vec![e.to_string()]), unprotected: false, ..r })
        .collect()
}

/// Whether `granter` may give (or take away) `role` in `project`: the role's rules are covered by
/// the granter's (`Scope::covers`), so nobody grants more than they hold. An admin can't make, or
/// remove, an owner, because the owner's rules (deleting the project) aren't an admin's.
pub fn may_grant(granter: &Scope, project: &str, role: Role, environments: Option<&[String]>) -> bool {
    granter.covers(&Scope(rules(&Membership { project: project.into(), role, environments: environments.map(<[String]>::to_vec) })))
}

/// Whether `scope` names `project` in any rule: a session that doesn't is a stranger to it, and the
/// project answers 404 as if it didn't exist.
pub fn names_project(scope: &Scope, project: &str) -> bool {
    scope.0.iter().any(|r| match &r.resources {
        Resources::All => true,
        Resources::Some(sel) => sel.iter().any(|s| matches!(s, Selector::Project { project: p } if p == project) || matches!(s, Selector::Id { id, .. } if id == project)),
    })
}

/// Whether rules `scope` stay inside `project`: every rule, of any product, names only this
/// project (`{project}`, or the `{id}` of secrets and workspace, which is the project's id), never
/// `*` or another project, and nothing they don't allow asks a person instead (`ask_otherwise`).
/// Read as data, not evaluated: anything it can't prove confined reaches further.
pub fn confined_to(scope: &Scope, ask_otherwise: bool, project: &str) -> bool {
    confined_within(scope, ask_otherwise, |p| p == project)
}

/// [`confined_to`] for a set of projects: every rule names only projects `inside` holds (an org's,
/// docs/permissions.md, "Org admins"), by the same reading.
pub fn confined_within(scope: &Scope, ask_otherwise: bool, inside: impl Fn(&str) -> bool) -> bool {
    !ask_otherwise
        && scope.0.iter().all(|r| match &r.resources {
            Resources::All => false,
            Resources::Some(sel) => sel.iter().all(|s| match s {
                Selector::Project { project: p } => inside(p),
                Selector::Id { id, .. } => matches!(r.product.as_str(), "secrets" | "workspace") && inside(id),
            }),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::{Outcome, Resource, Target};

    fn secret(env: &str, protected: bool) -> Target {
        Target::One(Resource { project: Some("prj_a".into()), environment: Some(env.into()), protected: Some(protected), ..Resource::new("secrets", "prj_a") })
    }

    fn scope(role: Role, environments: Option<Vec<String>>) -> Scope {
        session_scope(&[Membership { project: "prj_a".into(), role, environments }])
    }

    /// Each role allows and denies what docs/members.md's role table says, nobody grants more than they
    /// hold, and a refusal names the weakest role that may.
    #[test]
    fn roles_are_rules() {
        {
            let (viewer, dev, admin, owner) = (scope(Role::Viewer, None), scope(Role::Developer, None), scope(Role::Admin, None), scope(Role::Owner, None));
            assert_eq!(viewer.outcome(&secret("development", false), Action::Read), Outcome::Allow);
            assert_eq!(viewer.outcome(&secret("development", false), Action::Reveal), Outcome::Deny, "D2: a viewer sees no values");
            assert_eq!(dev.outcome(&secret("development", false), Action::Reveal), Outcome::Allow);
            // What a new project has: development and staging plain, production protected.
            assert_eq!(dev.outcome(&secret("staging", false), Action::Write), Outcome::Allow);
            assert_eq!(dev.outcome(&secret("production", true), Action::Reveal), Outcome::Deny, "D3: not a protected environment");
            assert_eq!(dev.outcome(&secret("production", true), Action::Read), Outcome::Allow);
            // A project made before production started protected: still only when named.
            assert_eq!(dev.outcome(&secret("production", false), Action::Reveal), Outcome::Deny, "D3: production only when named");
            assert_eq!(dev.outcome(&secret("production", false), Action::Write), Outcome::Deny);
            assert_eq!(dev.outcome(&secret("development", false), Action::Delete), Outcome::Deny);
            let named = scope(Role::Developer, Some(vec!["production".into()]));
            assert_eq!(named.outcome(&secret("production", true), Action::Reveal), Outcome::Allow, "production when named");
            assert_eq!(named.outcome(&secret("production", false), Action::Reveal), Outcome::Allow);
            assert_eq!(named.outcome(&secret("development", false), Action::Reveal), Outcome::Deny, "only the named ones");
            assert_eq!(admin.outcome(&secret("production", true), Action::Reveal), Outcome::Allow, "D4");
            assert_eq!(admin.outcome(&secret("production", true), Action::Admin), Outcome::Allow);
            let project = Target::One(Resource { project: Some("prj_a".into()), ..Resource::new("workspace", "prj_a") });
            assert_eq!(admin.outcome(&project, Action::Delete), Outcome::Deny);
            assert_eq!(owner.outcome(&project, Action::Delete), Outcome::Allow);
            assert_eq!(dev.outcome(&Target::One(Resource { project: Some("prj_b".into()), ..Resource::new("secrets", "prj_b") }), Action::Read), Outcome::Deny);
            // Granting: up to your own role, never past it.
            assert!(may_grant(&admin, "prj_a", Role::Admin, None) && may_grant(&admin, "prj_a", Role::Developer, Some(&["production".into()])));
            assert!(!may_grant(&admin, "prj_a", Role::Owner, None), "an admin can't make an owner");
            assert!(may_grant(&owner, "prj_a", Role::Owner, None));
            assert!(!may_grant(&owner, "prj_b", Role::Viewer, None), "nothing in another project");
            assert!(!may_grant(&viewer, "prj_a", Role::Developer, None));
            assert!(names_project(&viewer, "prj_a") && !names_project(&viewer, "prj_b"));
        }
        {
            // A refusal names the weakest role that may: what each role's rules allow, weakest first.
            assert_eq!(weakest_allowed("secrets", Action::Read), Some(Role::Viewer));
            assert_eq!(weakest_allowed("secrets", Action::Write), Some(Role::Developer));
            assert_eq!(weakest_allowed("secrets", Action::Admin), Some(Role::Admin));
            assert_eq!(weakest_allowed("workspace", Action::Admin), Some(Role::Admin));
            assert_eq!(weakest_allowed("workspace", Action::Delete), Some(Role::Owner));
            assert_eq!(weakest_allowed("search", Action::Read), Some(Role::Viewer));
            assert_eq!(weakest_allowed("search", Action::Admin), Some(Role::Admin));
            assert_eq!(weakest_allowed("mcp", Action::Read), Some(Role::Viewer));
            assert_eq!(weakest_allowed("mcp", Action::Write), Some(Role::Developer));
            assert_eq!(weakest_allowed("mcp", Action::Delete), Some(Role::Admin));
            assert_eq!(weakest_allowed("mcp", Action::Reveal), Some(Role::Admin), "an upstream's recorded calls are its admins' to read");
            assert_eq!(weakest_allowed("storage", Action::Read), None, "not a member product");
            assert_eq!(weakest_allowed("redis", Action::Read), Some(Role::Viewer));
            assert_eq!(weakest_allowed("redis", Action::Reveal), Some(Role::Developer));
            assert_eq!(weakest_allowed("redis", Action::Delete), Some(Role::Admin), "deletes stay with admins");
            assert_eq!(weakest_allowed("postgres", Action::Read), Some(Role::Viewer));
            assert_eq!(weakest_allowed("postgres", Action::Write), Some(Role::Admin), "no mark tells production from the rest yet");
            assert_eq!(weakest_allowed("apps", Action::Write), Some(Role::Developer));
            assert_eq!(weakest_allowed("apps", Action::Deploy), Some(Role::Admin), "production deploys stay with admins");
        }
        {
            // Redis (docs/members.md): a database is protected or not as a whole. A developer
            // writes, reveals and makes unprotected ones, whatever environments their membership
            // names; a protected one they only read. roll apps: production is theirs to read.
            let db = |protected: Option<bool>| Target::One(Resource { project: Some("prj_a".into()), protected, ..Resource::new("redis", "rdb_1") });
            let made = |unprotected: bool| Target::Create { product: "redis".into(), project: Some("prj_a".into()), environment: None, unprotected };
            let (viewer, dev, admin) = (scope(Role::Viewer, None), scope(Role::Developer, Some(vec!["staging".into()])), scope(Role::Admin, None));
            assert_eq!(viewer.outcome(&db(Some(false)), Action::Read), Outcome::Allow);
            assert_eq!(viewer.outcome(&db(Some(false)), Action::Reveal), Outcome::Deny, "a viewer holds no credential");
            assert_eq!(dev.outcome(&db(Some(false)), Action::Reveal), Outcome::Allow, "named environments narrow nothing here");
            assert_eq!(dev.outcome(&db(Some(true)), Action::Write), Outcome::Deny);
            assert_eq!(dev.outcome(&db(None), Action::Write), Outcome::Deny, "unknown is protected");
            assert_eq!(dev.outcome(&db(Some(true)), Action::Read), Outcome::Allow);
            assert_eq!(dev.outcome(&db(Some(false)), Action::Delete), Outcome::Deny);
            assert_eq!(dev.outcome(&made(true), Action::Write), Outcome::Allow, "a developer makes an unprotected database");
            assert_eq!(dev.outcome(&made(false), Action::Write), Outcome::Deny);
            assert_eq!(viewer.outcome(&made(true), Action::Write), Outcome::Deny);
            assert_eq!(admin.outcome(&db(Some(true)), Action::Delete), Outcome::Allow);
            let svc = |env: &str| Target::One(Resource { project: Some("prj_a".into()), environment: Some(env.into()), protected: Some(env == "production"), ..Resource::new("apps", "svc_1") });
            let default_dev = scope(Role::Developer, None);
            assert_eq!(default_dev.outcome(&svc("staging"), Action::Write), Outcome::Allow);
            assert_eq!(default_dev.outcome(&svc("production"), Action::Write), Outcome::Deny);
            assert_eq!(default_dev.outcome(&svc("production"), Action::Deploy), Outcome::Deny);
            assert_eq!(admin.outcome(&svc("production"), Action::Deploy), Outcome::Allow);
        }
        {
            // One thing shared with their project: their role there, cut to what it's shared for, on it alone.
            let shared = |role, access| {
                let through = Membership { project: "prj_a".into(), role, environments: None };
                Scope(shared_rules(&SharedThing { through, product: "redis".into(), id: "rdb_1".into(), access }))
            };
            let db = |id: &str| Target::One(Resource { project: Some("prj_b".into()), protected: Some(true), ..Resource::new("redis", id) });
            let (view, uses) = (shared(Role::Owner, Access::View), shared(Role::Owner, Access::Use));
            assert_eq!(view.outcome(&db("rdb_1"), Action::Read), Outcome::Allow);
            assert_eq!(view.outcome(&db("rdb_1"), Action::Reveal), Outcome::Deny);
            for a in [Action::Read, Action::Write, Action::Reveal] {
                assert_eq!(uses.outcome(&db("rdb_1"), a), Outcome::Allow, "{a}");
            }
            for a in [Action::Delete, Action::Deploy, Action::Admin] {
                assert_eq!(uses.outcome(&db("rdb_1"), a), Outcome::Deny, "{a} stays with the project it belongs to");
            }
            assert_eq!(uses.outcome(&db("rdb_2"), Action::Read), Outcome::Deny, "nothing else in that project");
            assert!(!names_project(&uses, "prj_b"));
            assert_eq!(shared(Role::Viewer, Access::Use).outcome(&db("rdb_1"), Action::Write), Outcome::Deny, "a viewer there stays one");
            assert_eq!(shared(Role::Developer, Access::Use).outcome(&db("rdb_1"), Action::Write), Outcome::Deny, "protected, as their own would be");
        }
        {
            // An elevation (docs/members-v1-1.md): the role's product rules, in one environment or
            // all of them, never the workspace's (it never manages the project).
            let dev = Scope(elevation_rules("prj_a", Role::Developer, Some("production")));
            assert_eq!(dev.outcome(&secret("production", true), Action::Reveal), Outcome::Allow);
            assert_eq!(dev.outcome(&secret("staging", false), Action::Reveal), Outcome::Deny, "only the one asked for");
            let project = Target::One(Resource { project: Some("prj_a".into()), ..Resource::new("workspace", "prj_a") });
            let admin = Scope(elevation_rules("prj_a", Role::Admin, None));
            assert_eq!(admin.outcome(&secret("production", true), Action::Admin), Outcome::Allow, "every environment");
            assert_eq!(admin.outcome(&project, Action::Read), Outcome::Deny, "no workspace rule");
            assert!(!may_grant(&admin, "prj_a", Role::Developer, None));
        }
        {
            // Where the cards stand is a developer's too, the rest of the project isn't, and
            // whoever holds the project holds its canvas.
            let project = |index: Option<&str>| Target::One(Resource { project: Some("prj_a".into()), index: index.map(Into::into), ..Resource::new("workspace", "prj_a") });
            for (role, moves, changes) in [(Role::Viewer, false, false), (Role::Developer, true, false), (Role::Admin, true, true), (Role::Owner, true, true)] {
                let allowed = |index| scope(role, None).outcome(&project(index), Action::Write) == Outcome::Allow;
                assert_eq!((allowed(Some(crate::scope::CANVAS)), allowed(None)), (moves, changes), "{role:?}");
            }
            assert!(may_grant(&scope(Role::Admin, None), "prj_a", Role::Developer, None) && !may_grant(&scope(Role::Developer, None), "prj_a", Role::Admin, None));
            assert_eq!(weakest_allowed("workspace", Action::Write), Some(Role::Admin));
            assert!(!scope(Role::Developer, None).may("workspace", Action::Write) && scope(Role::Admin, None).may("workspace", Action::Write), "no tool of a developer's moves cards");
        }
        {
            // A token on a project by its id, its canvas alone included, is the project's: it goes
            // with its person, and its org's admins can stop it. One that has the project isn't
            // narrowed to the id, only to the canvas.
            let named = |resources: Selector| Scope(vec![Rule { resources: Resources::Some(vec![resources]), ..on("workspace", "prj_a", &[Action::Write]) }]);
            let (project, id) = (Scope(vec![on("workspace", "prj_a", &[Action::Write])]), named(Selector::id("prj_a")));
            let canvas = named(Selector::Id { id: "prj_a".into(), index: Some(crate::scope::CANVAS.into()) });
            for rules in [&project, &id, &canvas] {
                assert!(confined_to(rules, false, "prj_a") && !confined_to(rules, false, "prj_b"), "{rules:?}");
            }
            assert!(project.covers(&canvas) && id.covers(&canvas) && !project.covers(&id) && !canvas.covers(&id));
        }
        {
            // An org role (docs/orgs.md): the workspace rule on the org, nothing else; an admin
            // grants up to admin, never owner.
            let org = |role| session_scope(&[Membership { project: "org_a".into(), role, environments: None }]);
            let (member, admin, owner) = (org(Role::Viewer), org(Role::Admin), org(Role::Owner));
            let it = Target::One(Resource { project: Some("org_a".into()), ..Resource::new("workspace", "org_a") });
            assert_eq!(member.outcome(&it, Action::Read), Outcome::Allow);
            assert_eq!(member.outcome(&it, Action::Admin), Outcome::Deny);
            assert_eq!(admin.outcome(&it, Action::Admin), Outcome::Allow);
            assert_eq!(admin.outcome(&it, Action::Delete), Outcome::Deny);
            assert_eq!(owner.outcome(&it, Action::Delete), Outcome::Allow);
            assert!(owner.0.iter().all(|r| r.product == "workspace"), "no other product's rules");
            assert!(may_grant(&admin, "org_a", Role::Admin, None) && !may_grant(&admin, "org_a", Role::Owner, None));
        }
    }
}
