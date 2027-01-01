//! One thing of a project shared with another project (docs/workspace.md, "Sharing one thing"): the
//! other project's people see it on their canvas and work with it by their role there, and nothing
//! else of the project it belongs to. It stays that project's, whose owner pays for it.
//!
//! A share is never the thing's place or its home: `resources`, `homes` and [`Workspace::trusts`]
//! know nothing of it, so the project it's shared with can't act on it, move it or pass it on. It's
//! read on every request ([`Workspace::shared_with_person`]), and counts only while
//!
//! - the thing still belongs to the project that shared it, and
//! - when that project is a person's own, that person is still in the project it's shared with.

use crate::events::{self, Kind as Event};
use crate::members::{Actor, record};
use crate::shortcuts::ShortcutOrg;
use crate::{Error, Kind, Project, Resource, Result, Scope, Spot, Workspace, owner_of};
use code_sql::{Conn, OptionalExtension, params};
use roll_auth::roles::{Access, Membership, Role, SharedThing};
use roll_auth::scope::Action;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS thing_shares (
    project_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    source TEXT NOT NULL,
    access TEXT NOT NULL,
    x REAL NOT NULL,
    y REAL NOT NULL,
    shared_by TEXT NOT NULL,
    shared_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, kind, ref)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS thing_shares_ref ON thing_shares (kind, ref);
CREATE INDEX IF NOT EXISTS thing_shares_source ON thing_shares (source);
";

/// The most things shared with one project, and the most projects one thing is shared with.
pub const SHARES_MAX: i64 = 100;
/// How many projects one statement asks about.
const AT_ONCE: usize = 500;

/// What can be shared on its own: what belongs to a project by an id that's never given out again,
/// of a product whose people get in by their role (`roll_auth::roles::MEMBER_PRODUCTS`).
pub const KINDS: [Kind; 7] = [Kind::Postgres, Kind::Redis, Kind::Sqlite, Kind::Mysql, Kind::Search, Kind::McpUpstream, Kind::Service];

/// Where a share goes, as the project the thing belongs to says it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SharedTo {
    /// `prj_…`
    pub project: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub org: Option<ShortcutOrg>,
    pub access: Access,
    /// Who shared it, by handle.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    pub at: i64,
}

/// Where a shared thing comes from, as the project it's shared with says it: whose it is, never
/// which project it's in.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SharedFrom {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub org: Option<ShortcutOrg>,
    pub access: Access,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// The shares an answer about some projects holds, in their order.
#[derive(Default)]
pub(crate) struct Shares {
    /// What's shared with each, as cards of its canvas.
    pub(crate) here: Vec<Vec<(Resource, SharedFrom)>>,
    /// Where each project's own things are shared, by card.
    pub(crate) out: Vec<HashMap<String, Vec<SharedTo>>>,
}

struct Row {
    project: String,
    kind: Kind,
    r#ref: String,
    source: String,
    access: Access,
    at: Spot,
    by: String,
    shared_at: i64,
}

/// Rows that count: what was shared is at home where it was (a service says so itself, [`Workspace::still_of`]),
/// and a person's own is shared only where they are. `s` is the share, `sp` the project it's from.
const COUNTS: &str = "FROM thing_shares s JOIN projects sp ON sp.id = s.source JOIN projects tp ON tp.id = s.project_id \
     LEFT JOIN homes h ON h.kind = s.kind AND h.ref = s.ref \
     WHERE (h.project_id = s.source OR (h.project_id IS NULL AND s.kind = 'service')) \
     AND (SUBSTR(sp.owner, 1, 4) <> 'usr_' OR tp.owner = sp.owner \
       OR EXISTS (SELECT 1 FROM members m WHERE m.project_id = s.project_id AND m.user_id = sp.owner) \
       OR EXISTS (SELECT 1 FROM group_members gm JOIN group_roles gr ON gr.group_id = gm.group_id WHERE gr.project_id = s.project_id AND gm.user_id = sp.owner) \
       OR EXISTS (SELECT 1 FROM org_members om JOIN orgs o ON o.id = om.org_id WHERE om.org_id = tp.owner AND om.user_id = sp.owner AND (om.role <> 'member' OR o.base_project <> 'none')))";

/// The shares `and` picks. One of a kind or an access that only another release knows counts for nothing.
fn rows(c: &Conn<'_>, and: &str, args: &[&str]) -> Result<Vec<Row>> {
    let sql = format!("SELECT s.project_id, s.kind, s.ref, s.source, s.access, s.x, s.y, s.shared_by, s.shared_at {COUNTS} AND {and} ORDER BY s.shared_at, s.kind, s.ref, s.project_id");
    let found: Vec<Option<Row>> = c.query(&sql, args, |r| {
        let (kind, access): (String, String) = (r.get(1)?, r.get(4)?);
        let (Ok(kind), Some(access)) = (Kind::parse(&kind), Access::parse(&access)) else { return Ok(None) };
        Ok(Some(Row { project: r.get(0)?, kind, r#ref: r.get(2)?, source: r.get(3)?, access, at: Spot { x: r.get(5)?, y: r.get(6)? }, by: r.get(7)?, shared_at: r.get(8)? }))
    })?;
    Ok(found.into_iter().flatten().collect())
}

fn key(kind: Kind, r#ref: &str) -> String {
    format!("{}:{ref}", kind.as_str())
}

/// `kind ref` of `source` is off the canvas of `project`, in the caller's write.
fn end(c: &Conn<'_>, now: i64, actor: &Actor, (project, source): (&str, &str), (kind, r#ref): (&str, &str), reason: &str) -> Result<()> {
    c.execute("DELETE FROM thing_shares WHERE project_id = ? AND kind = ? AND ref = ?", [project, kind, r#ref])?;
    record(c, now, "resource.unshare", source, actor, None, json!({ "kind": kind, "ref": r#ref, "with": project, "why": reason }))?;
    events::emit(c, project, now, Event::ResourceRemoved, &format!("{kind}:{ref}"), &actor.id, json!({ "kind": kind, "ref": r#ref, "reason": "unshared" }))?;
    changed(c, now, &actor.id, source, kind, r#ref)
}

/// The project it belongs to hears that who it's shared with changed.
fn changed(c: &Conn<'_>, now: i64, by: &str, source: &str, kind: &str, r#ref: &str) -> Result<()> {
    // (A deleted project's feed has ended.)
    if c.query_row("SELECT 1 FROM projects WHERE id = ?", [source], |r| r.get::<_, i64>(0)).optional()?.is_some() {
        events::emit(c, source, now, Event::ResourceChanged, &format!("{kind}:{ref}"), by, json!({ "kind": kind, "ref": r#ref, "part": "shared" }))?;
    }
    Ok(())
}

/// Every share `which` picks ends.
fn end_all(c: &Conn<'_>, now: i64, actor: &Actor, which: &str, args: &[&str], reason: &str) -> Result<()> {
    let all: Vec<(String, String, String, String)> = c.query(&format!("SELECT project_id, kind, ref, source FROM thing_shares WHERE {which} ORDER BY project_id, kind, ref"), args, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
    for (project, kind, r#ref, source) in all {
        end(c, now, actor, (&project, &source), (&kind, &r#ref), reason)?;
    }
    Ok(())
}

/// `kind ref` belongs to `home` from this write on: what another project shared of it ends.
pub(crate) fn moved(c: &Conn<'_>, now: i64, actor: &Actor, kind: Kind, r#ref: &str, home: &str) -> Result<()> {
    end_all(c, now, actor, "kind = ?1 AND ref = ?2 AND (source <> ?3 OR project_id = ?3)", &[kind.as_str(), r#ref, home], "moved")
}

/// `kind ref` is gone.
pub(crate) fn deleted(c: &Conn<'_>, now: i64, kind: Kind, r#ref: &str) -> Result<()> {
    end_all(c, now, &Actor { id: "roll".into(), ..Default::default() }, "kind = ?1 AND ref = ?2", &[kind.as_str(), r#ref], "deleted")
}

/// `project` has another owner from this write on: what was shared with it was for its old owner's people.
pub(crate) fn owner_changed(c: &Conn<'_>, now: i64, actor: &Actor, project: &str) -> Result<()> {
    end_all(c, now, actor, "project_id = ?1", &[project], "project_moved")
}

/// `project` is being deleted: what it shared leaves the canvases it's on. The rows stay with what's
/// kept of the project, and count again should it come back.
pub(crate) fn source_gone(c: &Conn<'_>, now: i64, by: &str, project: &str) -> Result<()> {
    for r in rows(c, "s.source = ?1", &[project])? {
        let data = json!({ "kind": r.kind, "ref": r.r#ref, "reason": "unshared" });
        events::emit(c, &r.project, now, Event::ResourceRemoved, &key(r.kind, &r.r#ref), by, data)?;
    }
    Ok(())
}

/// A kept deleted project goes for good, and its shares with it. (Until then they're there for its
/// restore, and count for nothing.)
pub(crate) fn forget_aside(c: &Conn<'_>, project: &str) -> Result<()> {
    c.execute("DELETE FROM thing_shares WHERE project_id = ?1 OR source = ?1", [project])?;
    Ok(())
}

/// `kind from` goes by `to` from now on ([`Workspace::rekey`]).
pub(crate) fn rekeyed(c: &Conn<'_>, kind: &str, from: &str, to: &str) -> Result<()> {
    c.execute("DELETE FROM thing_shares WHERE kind = ?1 AND ref = ?2 AND project_id IN (SELECT project_id FROM thing_shares WHERE kind = ?1 AND ref = ?3)", params![kind, from, to])?;
    c.execute("UPDATE thing_shares SET ref = ?3 WHERE kind = ?1 AND ref = ?2", params![kind, from, to])?;
    Ok(())
}

/// Take `kind ref` off `project`'s canvas where it's there because it was shared: by whoever takes
/// cards off there. Whether it was.
pub(crate) fn taken_off(c: &Conn<'_>, now: i64, scope: Scope<'_>, project: &str, kind: Kind, r#ref: &str) -> Result<bool> {
    let source: Option<String> = c.query_row("SELECT source FROM thing_shares WHERE project_id = ? AND kind = ? AND ref = ?", [project, kind.as_str(), r#ref], |r| r.get(0)).optional()?;
    let Some(source) = source else { return Ok(false) };
    let actor = Actor { id: events::actor_of(scope).into(), ..Default::default() };
    end(c, now, &actor, (project, &source), (kind.as_str(), r#ref), "taken_off")?;
    Ok(true)
}

/// Where the cards shared with `project` stand, by key.
pub(crate) fn spots(c: &Conn<'_>, project: &str) -> Result<HashMap<String, (Kind, String, Spot, i64)>> {
    Ok(rows(c, "s.project_id = ?1", &[project])?.into_iter().map(|r| (key(r.kind, &r.r#ref), (r.kind, r.r#ref, r.at, r.shared_at))).collect())
}

/// Beside what's on the canvas already.
pub(crate) fn free(c: &Conn<'_>, project: &str) -> Result<Spot> {
    let all: Vec<(f64, f64)> = c.query("SELECT x, y FROM resources WHERE project_id = ?1 UNION ALL SELECT x, y FROM thing_shares WHERE project_id = ?1", [project], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let right = all.iter().map(|a| a.0).reduce(f64::max).map_or(0.0, |x| x + 340.0);
    Ok(Spot { x: right, y: all.iter().map(|a| a.1).reduce(f64::min).unwrap_or(0.0) })
}

impl Workspace {
    /// Share `kind ref`, which belongs to `source`, with project `with`, or change what it's shared
    /// for: by someone who manages what it belongs to (so nobody shares more than they may do
    /// themselves, and nobody passes on what was shared with them), and who puts cards on the other
    /// project's canvas, so nothing lands on a stranger's.
    pub fn share_thing(&self, actor: &Actor, source: &str, (kind, r#ref): (Kind, &str), with: &str, access: &str, at: Option<Spot>) -> Result<SharedTo> {
        let access = Access::parse(access).ok_or_else(|| Error::BadRequest(format!("unknown access {access:?}: view or use")))?;
        let canonical = self.canonical(kind, r#ref)?;
        let r#ref = canonical.as_str();
        if !KINDS.contains(&kind) {
            return Err(Error::BadRequest(format!("a {} can't be shared on its own: share its project, or invite people to it", kind.as_str())));
        }
        if kind == Kind::Service && access == Access::Use {
            return Err(Error::BadRequest("an app runs with its project's secrets, so whoever changes it reads them: share it to view, or share its project".into()));
        }
        if at.is_some_and(|s| !s.x.is_finite() || !s.y.is_finite()) {
            return Err(Error::BadRequest("x and y must be finite numbers".into()));
        }
        let actor = self.with_session(actor.clone())?;
        if !self.still_of(source, kind, r#ref)? {
            return Err(Error::NotFound(format!("{} {ref:?} doesn't belong to project {source}", kind.as_str())));
        }
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            owner_of(c, actor.scope(), source)?;
            owner_of(c, actor.scope(), with)?;
            if source == with {
                return Err(Error::Conflict("it belongs to this project already".into()));
            }
            if !actor.may_grant(source, Role::Admin, None) {
                return Err(Error::Forbidden("only the admins of the project it belongs to share it".into()));
            }
            if !actor.allowed(with, Action::Write) {
                return Err(Error::Forbidden("only its owners and admins add something to a project: ask one of them to invite you as an admin, or share it with a project of yours".into()));
            }
            self.begun(kind, actor.user.is_some())?;
            if kind != Kind::Service {
                let home: Option<String> = c.query_row("SELECT project_id FROM homes WHERE kind = ? AND ref = ?", [kind.as_str(), r#ref], |r| r.get(0)).optional()?;
                if home.as_deref() != Some(source) {
                    return Err(Error::Conflict("it moved to another project meanwhile: look again".into()));
                }
            }
            let old: Option<(String, f64, f64, i64)> = c.query_row("SELECT access, x, y, shared_at FROM thing_shares WHERE project_id = ? AND kind = ? AND ref = ? AND source = ?", [with, kind.as_str(), r#ref, source], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional()?;
            let was = old.as_ref().map(|o| o.0.clone());
            if was.as_deref() == Some(access.as_str()) && at.is_none() {
                return Ok(());
            }
            if old.is_none() {
                let (here, there): (i64, i64) = c.query_row("SELECT (SELECT COUNT(*) FROM thing_shares WHERE project_id = ?1), (SELECT COUNT(*) FROM thing_shares WHERE kind = ?2 AND ref = ?3)", [with, kind.as_str(), r#ref], |r| Ok((r.get(0)?, r.get(1)?)))?;
                if here >= SHARES_MAX || there >= SHARES_MAX {
                    return Err(Error::Limit(format!("at most {SHARES_MAX} things are shared with a project, and one thing with at most {SHARES_MAX} projects")));
                }
            }
            let spot = match (at, &old) {
                (Some(at), _) => at,
                (None, Some((_, x, y, _))) => Spot { x: *x, y: *y },
                (None, None) => free(c, with)?,
            };
            let shared_at = old.map_or(now, |o| o.3);
            c.execute("DELETE FROM thing_shares WHERE project_id = ? AND kind = ? AND ref = ?", [with, kind.as_str(), r#ref])?;
            c.execute(
                "INSERT INTO thing_shares (project_id, kind, ref, source, access, x, y, shared_by, shared_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![with, kind.as_str(), r#ref, source, access.as_str(), spot.x, spot.y, actor.id, shared_at],
            )?;
            record(c, now, "resource.share", source, &actor, None, json!({ "kind": kind, "ref": r#ref, "with": with, "access": access, "was": was }))?;
            let provisioning = events::provisioning_of(c, kind.as_str(), r#ref)?;
            let data = json!({ "kind": kind, "ref": r#ref, "x": spot.x, "y": spot.y, "added_at": shared_at, "moved": false, "provisioning": provisioning, "shared": true });
            events::emit(c, with, now, Event::ResourcePlaced, &key(kind, r#ref), &actor.id, data)?;
            changed(c, now, &actor.id, source, kind.as_str(), r#ref)
        })?;
        self.run_events();
        let to = self.db.read(|c| match rows(c, "s.project_id = ?1 AND s.kind = ?2 AND s.ref = ?3", &[with, kind.as_str(), r#ref])?.first() {
            Some(r) => to_of(c, r),
            None => Ok(None),
        })?;
        let to = to.ok_or_else(|| Error::Conflict("it isn't shared: you aren't in that project any more, or it moved meanwhile".into()))?;
        Ok(self.by_handle(to))
    }

    /// Stop sharing `kind ref` of `source` with project `with`: by whoever manages `source`, in
    /// `with` or not. Its people are out at once. (Who got in by a password they saw still has it.)
    pub fn unshare_thing(&self, actor: &Actor, source: &str, kind: Kind, r#ref: &str, with: &str) -> Result<()> {
        let canonical = self.canonical(kind, r#ref).unwrap_or_else(|_| r#ref.to_string());
        let actor = self.with_session(actor.clone())?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            owner_of(c, actor.scope(), source)?;
            if !actor.manages(source) {
                return Err(Error::Forbidden("only the admins of the project it belongs to stop sharing it".into()));
            }
            let there = c.query_row("SELECT 1 FROM thing_shares WHERE project_id = ? AND kind = ? AND ref = ? AND source = ?", [with, kind.as_str(), canonical.as_str(), source], |r| r.get::<_, i64>(0)).optional()?;
            if there.is_none() {
                return Err(Error::NotFound(format!("{} {ref:?} isn't shared with project {with}", kind.as_str())));
            }
            end(c, now, &actor, (with, source), (kind.as_str(), &canonical), "unshared")
        })?;
        self.run_events();
        Ok(())
    }

    /// Whether `kind ref` belongs to `project` now: a service by its product's word, anything else by its home.
    fn still_of(&self, project: &str, kind: Kind, r#ref: &str) -> Result<bool> {
        let owners = self.owners.get();
        if let Some(p) = owners.map_or(Ok(None), |o| o.kept_in(kind, r#ref))? {
            return Ok(p == project);
        }
        // A home that holds a person's own is being settled still, as [`Workspace::trusts`] reads it.
        Ok(self.home_of(kind, r#ref)?.as_deref() == Some(project) && !owners.map_or(Ok(false), |o| o.has_person_owner_read(kind, r#ref))?)
    }

    /// Only what still belongs where it was shared from, and what `scope` sees at all.
    fn counted(&self, scope: Scope<'_>, mut rows: Vec<Row>) -> Result<Vec<Row>> {
        let member = matches!(scope, Scope::Member(_));
        rows.retain(|r| !member || !self.tried(r.kind));
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            // The rest was asked for with its row ([`COUNTS`]).
            if r.kind != Kind::Service || self.still_of(&r.source, r.kind, &r.r#ref)? {
                out.push(r);
            }
        }
        Ok(out)
    }

    /// What's shared with the projects `user` is in by `memberships`, for their session's rules
    /// (`roll_auth::roles::shared_rules`). Never cached.
    pub fn shared_with_person(&self, user: &str, memberships: &[Membership]) -> Result<Vec<SharedThing>> {
        let mut through: HashMap<&str, Vec<&Membership>> = HashMap::new();
        for m in memberships {
            through.entry(m.project.as_str()).or_default().push(m);
        }
        let found = self.db.read(|c| {
            rows(
                c,
                &format!(
                    "s.project_id IN (SELECT project_id FROM members WHERE user_id = ?1 UNION SELECT gr.project_id FROM group_members gm JOIN group_roles gr ON gr.group_id = gm.group_id WHERE gm.user_id = ?1 UNION SELECT x.id FROM ({}) x)",
                    crate::orgs::PROJECT_ROLES
                ),
                &[user],
            )
        })?;
        let mut out = Vec::new();
        for r in self.counted(Scope::Member(user), found)? {
            for m in through.get(r.project.as_str()).into_iter().flatten() {
                out.push(SharedThing { through: (*m).clone(), product: r.kind.product().into(), id: r.r#ref.clone(), access: r.access });
            }
        }
        Ok(out)
    }

    /// The projects `kind ref` is shared with.
    pub fn shared_to(&self, kind: Kind, r#ref: &str) -> Result<Vec<String>> {
        let found = self.db.read(|c| rows(c, "s.kind = ?1 AND s.ref = ?2", &[kind.as_str(), r#ref]))?;
        Ok(self.counted(Scope::All, found)?.into_iter().map(|r| r.project).collect())
    }

    /// What's shared with project `project`, as `(kind, ref)`.
    pub fn things_shared_with(&self, scope: Scope<'_>, project: &str) -> Result<Vec<(Kind, String)>> {
        let found = self.db.read(|c| rows(c, "s.project_id = ?1", &[project]))?;
        Ok(self.counted(scope, found)?.into_iter().map(|r| (r.kind, r.r#ref)).collect())
    }

    /// The shares of `projects`, as `actor` is told of them: everyone in a project sees what's shared
    /// with it; where its own things go is for who manages it.
    pub(crate) fn shares_of(&self, actor: &Actor, projects: &[Project]) -> Result<Shares> {
        let at: HashMap<&str, usize> = projects.iter().enumerate().map(|(n, p)| (p.id.as_str(), n)).collect();
        let mut shares = Shares { here: projects.iter().map(|_| Vec::new()).collect(), out: projects.iter().map(|_| HashMap::new()).collect() };
        for some in projects.chunks(AT_ONCE) {
            let ids: Vec<&str> = some.iter().map(|p| p.id.as_str()).collect();
            let marks = (1..=ids.len()).map(|n| format!("?{n}")).collect::<Vec<_>>().join(", ");
            let found = self.db.read(|c| rows(c, &format!("(s.project_id IN ({marks}) OR s.source IN ({marks}))"), &ids))?;
            // Most projects share nothing, and nothing is shared with them.
            for r in self.counted(actor.scope(), found)? {
                let (from, to, provisioning) = self.db.read(|c| {
                    let owner: String = c.query_row("SELECT owner FROM projects WHERE id = ?", [r.source.as_str()], |r| r.get(0)).optional()?.unwrap_or_default();
                    Ok::<_, Error>((crate::org_named(c, &owner)?, to_of(c, &r)?, events::provisioning_of(c, r.kind.as_str(), &r.r#ref)?))
                })?;
                if let (Some(n), Some(to)) = (at.get(r.source.as_str()).filter(|_| actor.manages(&r.source)), to) {
                    shares.out[*n].entry(key(r.kind, &r.r#ref)).or_default().push(self.by_handle(to));
                }
                if let Some(n) = at.get(r.project.as_str()) {
                    let from = SharedFrom { org: from, access: r.access, by: self.person(&r.by).map(|p| p.handle) };
                    shares.here[*n].push((Resource { kind: r.kind, r#ref: r.r#ref, x: r.at.x, y: r.at.y, added_at: r.shared_at, provisioning }, from));
                }
            }
        }
        Ok(shares)
    }

    fn by_handle(&self, mut t: SharedTo) -> SharedTo {
        t.by = t.by.take().and_then(|u| self.person(&u)).map(|p| p.handle);
        t
    }
}

/// Where `row`'s share goes; `by` is the sharer's id still. `None`: that project is gone by now.
fn to_of(c: &Conn<'_>, row: &Row) -> Result<Option<SharedTo>> {
    let project: Option<(String, String)> = c.query_row("SELECT name, owner FROM projects WHERE id = ?", [row.project.as_str()], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    let Some((name, owner)) = project else { return Ok(None) };
    Ok(Some(SharedTo { project: row.project.clone(), name, org: crate::org_named(c, &owner)?, access: row.access, by: Some(row.by.clone()), at: row.shared_at }))
}

/// `project`'s answer with its shares: a card for what's shared with it (`shared_from`), and where
/// its own go (`shared_to`).
pub(crate) fn told(project: &mut Value, here: Vec<(Resource, SharedFrom)>, mut out: HashMap<String, Vec<SharedTo>>) {
    let Some(cards) = project["resources"].as_array_mut() else { return };
    let named = |card: &Value| format!("{}:{}", card["kind"].as_str().unwrap_or_default(), card["ref"].as_str().unwrap_or_default());
    for card in cards.iter_mut() {
        if let Some(to) = out.remove(&named(card)) {
            card["shared_to"] = json!(to);
        }
    }
    for (r, from) in here {
        let k = key(r.kind, &r.r#ref);
        // (On the canvas already, where the operator put it.)
        match cards.iter_mut().find(|c| named(c) == k) {
            Some(card) => card["shared_from"] = json!(from),
            None => {
                let mut card = json!(r);
                card["shared_from"] = json!(from);
                cards.push(card);
            }
        }
    }
}
