//! A project shared with an org (docs/orgs.md, "Sharing a project"): everyone in the org gets a role
//! on it, while it stays its owner's, who pays for it.
//!
//! The org's people are a group roll keeps (`source` is `org:<its id>`), made at the org's first
//! share and changed in the same write as the org's members ([`follow`]), and a share is that group's
//! role on the project (`groups`). So whoever joins the org is in at once, whoever leaves is out at
//! once, and everything that asks who reaches a project already knows.

use crate::groups::{self, GroupRole};
use crate::members::{Actor, random};
use crate::orgs::{org_for, role_in};
use crate::shortcuts::ShortcutOrg;
use crate::{Error, Result, Scope, Workspace, owner_of};
use code_sql::{Conn, OptionalExtension, params};
use roll_auth::roles::Role;
use roll_auth::scope::Action;
use serde::Serialize;
use std::collections::HashMap;

/// A group of an org's people: its `source` is this and the org's id.
pub(crate) const SOURCE: &str = "org:";

/// An org a project is shared with, as the project says it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SharedWith {
    #[serde(flatten)]
    pub org: ShortcutOrg,
    /// What the org's people may do there.
    pub role: Role,
    /// Who shared it, by handle.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// The group of `org`'s people, if the org was ever shared with.
fn group_of(c: &Conn<'_>, org: &str) -> Result<Option<String>> {
    Ok(c.query_row("SELECT id FROM groups WHERE source = ?", [format!("{SOURCE}{org}")], |r| r.get(0)).optional()?)
}

/// The same, made with everyone who's in the org now.
fn group_for(c: &Conn<'_>, now: i64, actor: &Actor, org: &str) -> Result<String> {
    if let Some(g) = group_of(c, org)? {
        return Ok(g);
    }
    let id = format!("grp_{}", random(12));
    // Its name is read from the org (`groups::NAME`): this one is never shown.
    c.execute("INSERT INTO groups (id, name, description, source, external_id, created_by, created_at) VALUES (?, ?, '', ?, NULL, ?, ?)", params![id, org, format!("{SOURCE}{org}"), actor.id, now])?;
    c.execute("INSERT INTO group_members (group_id, user_id, added_by, added_at) SELECT ?, user_id, added_by, ? FROM org_members WHERE org_id = ?", params![id, now, org])?;
    Ok(id)
}

/// `user` joined or left `org`, in that write: the projects shared with it follow. One who leaves
/// takes their own projects along: the org holds nothing of somebody who isn't in it.
pub(crate) fn follow(c: &Conn<'_>, now: i64, actor: &Actor, org: &str, user: &str) -> Result<()> {
    let Some(group) = group_of(c, org)? else { return Ok(()) };
    if role_in(c, org, user)?.is_some() {
        c.execute("INSERT INTO group_members (group_id, user_id, added_by, added_at) VALUES (?, ?, ?, ?) ON CONFLICT (group_id, user_id) DO NOTHING", params![group, user, actor.id, now])?;
        return Ok(());
    }
    let theirs: Vec<String> = c.query("SELECT gr.project_id FROM group_roles gr JOIN projects p ON p.id = gr.project_id WHERE gr.group_id = ? AND p.owner = ? ORDER BY gr.project_id", [group.as_str(), user], |r| r.get(0))?;
    for project in &theirs {
        groups::end_role(c, now, actor, project, &group, "owner_left")?;
    }
    c.execute("DELETE FROM deleted_group_roles WHERE group_id = ? AND project_id IN (SELECT id FROM deleted_projects WHERE owner = ?)", [group.as_str(), user])?;
    groups::remove_members(c, now, &group, actor, &[user.to_string()])
}

/// `project` is `org`'s own now: what was shared with it is the org's by its roles there.
pub(crate) fn moved_in(c: &Conn<'_>, now: i64, actor: &Actor, project: &str, org: &str) -> Result<()> {
    match group_of(c, org)? {
        Some(group) => groups::end_role(c, now, actor, project, &group, "moved_in"),
        None => Ok(()),
    }
}

/// `org` is being deleted: what was shared with it isn't any more.
pub(crate) fn forget_org(c: &Conn<'_>, now: i64, actor: &Actor, org: &str) -> Result<()> {
    match group_of(c, org)? {
        Some(group) => groups::drop_in(c, now, actor, &group),
        None => Ok(()),
    }
}

impl Workspace {
    /// Share `project` with everyone in org `r` as `role`, or change what they may do there: by
    /// someone whose own rules on the project cover it and who is in the org, so nobody puts a
    /// project in front of people they don't know.
    pub fn share_with_org(&self, actor: &Actor, project: &str, r: &str, role: &str, environments: Option<Vec<String>>) -> Result<GroupRole> {
        let role = groups::grants(role, &environments)?;
        let now = self.db.now_ms()?;
        let group = self.db.write(|c| {
            let owner = owner_of(c, actor.scope(), project)?;
            let org = org_for(c, actor.scope(), r)?;
            if owner == org {
                return Err(Error::Conflict("the project is this org's already: its people get in by the org's own roles".into()));
            }
            let group = group_for(c, now, actor, &org)?;
            groups::set_role(c, now, actor, project, &group, role, &environments)?;
            Ok::<_, Error>(group)
        })?;
        self.run_events();
        self.group_role_now(project, &group)
    }

    /// Stop sharing `project` with org `r` (its id or name, whether or not the caller is in it):
    /// its people are out at once, but for who is in another way.
    pub fn unshare_with_org(&self, actor: &Actor, project: &str, r: &str) -> Result<()> {
        let group = self.db.read(|c| {
            owner_of(c, actor.scope(), project)?;
            shared_group(c, project, r)
        })?;
        self.remove_group_role(actor, project, &group)
    }

    /// The same from the org's side: its owners and admins take a project shared with it out of it,
    /// whatever their role there.
    pub fn end_org_share(&self, actor: &Actor, r: &str, project: &str) -> Result<()> {
        let actor = self.with_session(actor.clone())?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let org = org_for(c, actor.scope(), r)?;
            if !actor.allowed(&org, Action::Admin) {
                return Err(Error::Forbidden("only the org's owners and admins take a shared project out of it".into()));
            }
            let group = shared_group(c, project, &org)?;
            groups::end_role(c, now, &actor, project, &group, "org_removed")
        })?;
        self.run_events();
        Ok(())
    }

    /// Say who shared each, by handle (after the read: people are another product's to look up).
    pub(crate) fn sharers(&self, mut p: crate::Project) -> crate::Project {
        for s in &mut p.shared_with {
            s.by = s.by.take().and_then(|u| self.person(&u)).map(|p| p.handle);
        }
        p
    }
}

/// The orgs each project (or only `of`) is shared with that `scope` may know of: a person, those
/// they're in. `by` is the sharer's id still ([`Workspace::sharers`]).
pub(crate) fn shares(c: &Conn<'_>, scope: Scope<'_>, of: Option<&str>) -> Result<HashMap<String, Vec<SharedWith>>> {
    let mut args: Vec<&str> = vec![];
    let mut filter = String::new();
    if let Some(p) = of {
        args.push(p);
        filter += " AND gr.project_id = ?";
    }
    if let Scope::Member(u) = scope {
        args.push(u);
        filter += " AND EXISTS (SELECT 1 FROM org_members om WHERE om.org_id = o.id AND om.user_id = ?)";
    }
    let rows: Vec<(String, SharedWith)> = c.query(
        &format!(
            "SELECT gr.project_id, o.id, o.name, o.display_name, gr.role, gr.added_by FROM group_roles gr JOIN groups g ON g.id = gr.group_id JOIN orgs o ON o.id = SUBSTR(g.source, 5) \
             WHERE g.source LIKE 'org:%'{filter} ORDER BY o.name"
        ),
        &args,
        |r| Ok((r.get(0)?, SharedWith { org: ShortcutOrg { id: r.get(1)?, name: r.get(2)?, display_name: r.get(3)? }, role: groups::group_role(&r.get::<_, String>(4)?), by: Some(r.get(5)?) })),
    )?;
    let mut out: HashMap<String, Vec<SharedWith>> = HashMap::new();
    for (project, s) in rows {
        out.entry(project).or_default().push(s);
    }
    Ok(out)
}

/// The group `project` is shared with org `r` through; a 404 says the same for an org that doesn't exist.
fn shared_group(c: &Conn<'_>, project: &str, r: &str) -> Result<String> {
    c.query_row(
        "SELECT gr.group_id FROM group_roles gr JOIN groups g ON g.id = gr.group_id JOIN orgs o ON o.id = SUBSTR(g.source, 5) WHERE gr.project_id = ?1 AND (o.id = ?2 OR o.name = ?2)",
        [project, r],
        |r| r.get(0),
    )
    .optional()?
    .ok_or_else(|| Error::NotFound(format!("the project isn't shared with {r}")))
}
