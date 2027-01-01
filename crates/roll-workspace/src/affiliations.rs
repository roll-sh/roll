//! Affiliated organisations (docs/orgs.md, "Affiliated organisations"): an org keeps its own name,
//! page and people, and belongs with another. One kind of link, with three things it does, each on
//! or off: it's shown publicly, the parent pays, and the parent's people have access.
//!
//! - One level: an org has at most one parent, and an affiliated org has none of its own under it.
//! - Access is a membership like a linked group's (`orgs::vias`): the parent's owners and admins
//!   have the same role in the org, its members are in it too when it says so, and every write that
//!   changes who is in the parent settles the org's memberships in the same transaction
//!   ([`follow`]). So nothing that reads a membership knows about it.
//! - Linking two orgs that exist, or doing more with a link, takes an owner of each: one asks and
//!   the other says yes ([`AffiliationAsk`]). Doing less, or ending it, either does alone.
//! - Who pays is kept with its dates (`org_payers`), so use is charged to whoever paid when it
//!   happened, however late it's counted.

use crate::members::{self, Actor, random, record};
use crate::orgs::{OrgRole, Through, locate, no_org, org_for, role_in, settle_for};
use crate::{Error, Org, Refusal, Result, Workspace};
use code_sql::{Conn, OptionalExtension, params};
use roll_auth::scope::Action;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS org_affiliations (
    child_id TEXT PRIMARY KEY,
    parent_id TEXT NOT NULL,
    public INTEGER NOT NULL,
    pays INTEGER NOT NULL,
    access TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS org_affiliations_parent ON org_affiliations (parent_id);
CREATE TABLE IF NOT EXISTS org_affiliation_asks (
    id TEXT PRIMARY KEY,
    parent_id TEXT NOT NULL,
    child_id TEXT NOT NULL,
    asked_by TEXT NOT NULL,
    public INTEGER NOT NULL,
    pays INTEGER NOT NULL,
    access TEXT NOT NULL,
    state TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS org_affiliation_asks_parent ON org_affiliation_asks (parent_id);
CREATE INDEX IF NOT EXISTS org_affiliation_asks_child ON org_affiliation_asks (child_id);
CREATE TABLE IF NOT EXISTS org_payers (
    org_id TEXT NOT NULL,
    since INTEGER NOT NULL,
    payer_id TEXT NOT NULL,
    until INTEGER,
    PRIMARY KEY (org_id, since)
) WITHOUT ROWID;
";

/// The most affiliated orgs one org has, whatever its plan.
pub const AFFILIATED_MAX: i64 = 50;
/// The most asks an org has open at once.
pub const ASKS_MAX: i64 = 20;
/// How many of the other org's owners an ask is mailed to.
const MAILED_MAX: usize = 10;
/// An ask taken back and made again within this isn't mailed again.
const MAIL_AGAIN_MS: i64 = 24 * 3_600_000;

/// Which of the parent's people have access to an affiliated org.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AffiliateAccess {
    /// Nobody, by the link alone.
    #[default]
    None,
    /// Its owners and admins, each with the same role there.
    Admins,
    /// Its members too, as members.
    Everyone,
}

impl AffiliateAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            AffiliateAccess::None => "none",
            AffiliateAccess::Admins => "admins",
            AffiliateAccess::Everyone => "everyone",
        }
    }

    /// What's stored; anything unknown gives nobody access.
    pub(crate) fn stored(s: &str) -> AffiliateAccess {
        match s {
            "admins" => AffiliateAccess::Admins,
            "everyone" => AffiliateAccess::Everyone,
            _ => AffiliateAccess::None,
        }
    }

    /// The role a person with `role` in the parent has in the affiliated org by it.
    pub(crate) fn gives(self, role: OrgRole) -> Option<OrgRole> {
        match self {
            AffiliateAccess::None => None,
            AffiliateAccess::Admins => (role > OrgRole::Member).then_some(role),
            AffiliateAccess::Everyone => Some(role),
        }
    }
}

/// What a link does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct AffiliateTerms {
    /// Both orgs' public pages say so.
    pub public: bool,
    /// The parent pays for what the affiliated org uses, on the parent's plan.
    pub pays: bool,
    pub access: AffiliateAccess,
}

impl AffiliateTerms {
    /// What both of two terms do.
    fn and(self, o: AffiliateTerms) -> AffiliateTerms {
        AffiliateTerms { public: self.public && o.public, pays: self.pays && o.pays, access: self.access.min(o.access) }
    }

    /// What either does.
    fn or(self, o: AffiliateTerms) -> AffiliateTerms {
        AffiliateTerms { public: self.public || o.public, pays: self.pays || o.pays, access: self.access.max(o.access) }
    }

    /// What these do that `o` doesn't.
    fn beyond(self, o: AffiliateTerms) -> AffiliateTerms {
        AffiliateTerms { public: self.public && !o.public, pays: self.pays && !o.pays, access: if self.access > o.access { self.access } else { AffiliateAccess::None } }
    }
}

/// What the caller changes of a link's terms: `None` leaves one.
#[derive(Clone, Copy, Debug, Default)]
pub struct AffiliateChange {
    pub public: Option<bool>,
    pub pays: Option<bool>,
    pub access: Option<AffiliateAccess>,
}

impl AffiliateChange {
    fn on(self, t: AffiliateTerms) -> AffiliateTerms {
        AffiliateTerms { public: self.public.unwrap_or(t.public), pays: self.pays.unwrap_or(t.pays), access: self.access.unwrap_or(t.access) }
    }
}

/// Which end of a link an org is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AffiliateSide {
    Parent,
    Child,
}

impl AffiliateSide {
    fn as_str(self) -> &'static str {
        match self {
            AffiliateSide::Parent => "parent",
            AffiliateSide::Child => "child",
        }
    }

    fn other(self) -> AffiliateSide {
        match self {
            AffiliateSide::Parent => AffiliateSide::Child,
            AffiliateSide::Child => AffiliateSide::Parent,
        }
    }
}

/// The org at the other end of a link, as one of the orgs sees it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Affiliation {
    /// `org_…`
    pub org: String,
    pub name: String,
    pub display_name: String,
    pub members: i64,
    /// The caller's role in it, when they're in it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<OrgRole>,
    #[serde(flatten)]
    pub terms: AffiliateTerms,
    pub since: i64,
}

/// One org asked another to be affiliated, or to do more with the link they have.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AffiliationAsk {
    /// `oaf_…`
    pub id: String,
    /// The other org.
    pub org: String,
    pub name: String,
    pub display_name: String,
    /// What the other org is, or would be, to this one.
    #[serde(rename = "as")]
    pub side: AffiliateSide,
    /// This org asked: the other answers.
    pub sent: bool,
    /// They're affiliated already, and it asks for more.
    pub linked: bool,
    /// What a yes turns on.
    #[serde(flatten)]
    pub terms: AffiliateTerms,
    /// The handle of whoever asked.
    pub by: String,
    pub created_at: i64,
    pub expires_at: i64,
}

/// An org's place among its affiliated orgs.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Affiliated {
    /// The org it's affiliated with.
    pub parent: Option<Affiliation>,
    /// The orgs affiliated with it, by name.
    pub orgs: Vec<Affiliation>,
    /// Open asks, for its owners and admins.
    pub asks: Vec<AffiliationAsk>,
    /// How many it can have on its plan, for its owners and admins.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub most: Option<i64>,
}

/// What asking, or changing a link, came to.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AffiliationChanged {
    /// The link as it is now, when there is one.
    pub affiliation: Option<Affiliation>,
    /// The ask the other org's owners answer, when it takes them.
    pub ask: Option<AffiliationAsk>,
}

/// A link for an org's public page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShownAffiliation {
    /// The other org's roll code owner.
    pub code_owner: String,
    pub members: u64,
    /// Shown to everyone; `false`: only to this viewer, who may know.
    pub public: bool,
}

/// What an org's plan says about affiliated orgs (rolld answers, from roll billing). Each is
/// called outside the workspace's write.
pub trait AffiliateRules: Send + Sync {
    /// The most affiliated orgs `org` has on its plan.
    fn most(&self, org: &str) -> std::result::Result<i64, Refusal>;
    /// Whether another org may start paying for `org`: a refusal when it has a plan of its own.
    fn may_be_paid_for(&self, org: &str) -> std::result::Result<(), Refusal>;
}

struct Link {
    parent: String,
    terms: AffiliateTerms,
}

fn link(c: &Conn<'_>, child: &str) -> Result<Option<Link>> {
    Ok(c.query_row("SELECT parent_id, public, pays, access FROM org_affiliations WHERE child_id = ?", [child], |r| {
        Ok(Link { parent: r.get(0)?, terms: AffiliateTerms { public: r.get::<_, i64>(1)? != 0, pays: r.get::<_, i64>(2)? != 0, access: AffiliateAccess::stored(&r.get::<_, String>(3)?) } })
    })
    .optional()?)
}

fn children(c: &Conn<'_>, parent: &str) -> Result<i64> {
    Ok(c.query_row("SELECT COUNT(*) FROM org_affiliations WHERE parent_id = ?", [parent], |r| r.get(0))?)
}

fn name_of(c: &Conn<'_>, org: &str) -> Result<String> {
    c.query_row("SELECT name FROM orgs WHERE id = ?", [org], |r| r.get(0)).optional()?.ok_or_else(|| no_org(org))
}

/// Whether `user` may know `child` is affiliated with `parent` when it isn't shown publicly: an
/// owner or admin of either, and whoever is in both.
fn knows(c: &Conn<'_>, parent: &str, child: &str, user: &str) -> Result<bool> {
    let (p, k) = (role_in(c, parent, user)?, role_in(c, child, user)?);
    Ok(p.is_some() && k.is_some() || p.max(k) > Some(OrgRole::Member))
}

/// `user`'s role in `parent` as `child` has it through their link, with the parent's name.
pub(crate) fn through_parent(c: &Conn<'_>, child: &str, user: &str) -> Result<Option<(String, String, OrgRole)>> {
    let row: Option<(String, String, String, String)> = c
        .query_row(
            "SELECT o.id, o.name, m.role, a.access FROM org_affiliations a JOIN orgs o ON o.id = a.parent_id JOIN org_members m ON m.org_id = a.parent_id WHERE a.child_id = ? AND m.user_id = ? AND a.access <> 'none'",
            [child, user],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    Ok(row.and_then(|(id, name, role, access)| AffiliateAccess::stored(&access).gives(OrgRole::stored(&role)).map(|r| (id, name, r))))
}

/// [`through_parent`] for everyone it makes a member of `child`: `(user, parent, its name, role)`.
/// Nobody, when `viewer` (a person) may not know of the link.
pub(crate) fn all_through_parent(c: &Conn<'_>, child: &str, viewer: Option<&str>) -> Result<Vec<(String, String, String, OrgRole)>> {
    let Some(l) = link(c, child)?.filter(|l| l.terms.access != AffiliateAccess::None) else { return Ok(Vec::new()) };
    if let Some(v) = viewer
        && !l.terms.public
        && !knows(c, &l.parent, child, v)?
    {
        return Ok(Vec::new());
    }
    let name = name_of(c, &l.parent)?;
    let rows: Vec<(String, String)> = c.query("SELECT user_id, role FROM org_members WHERE org_id = ?", [l.parent.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.into_iter().filter_map(|(u, role)| l.terms.access.gives(OrgRole::stored(&role)).map(|r| (u, l.parent.clone(), name.clone(), r))).collect())
}

/// `user`'s membership of `parent` changed: theirs of the orgs affiliated with it follow, in the
/// caller's write. An affiliated org has none of its own, so this goes one level.
pub(crate) fn follow(c: &Conn<'_>, now: i64, actor: &Actor, parent: &str, user: &str) -> Result<()> {
    let orgs: Vec<String> = c.query("SELECT child_id FROM org_affiliations WHERE parent_id = ? AND access <> 'none' ORDER BY child_id", [parent], |r| r.get(0))?;
    for org in &orgs {
        settle_for(c, now, org, user, actor, Through::Parent(parent))?;
    }
    Ok(())
}

/// Org `org` is being deleted, in the caller's write: its link and its asks go. Refused while orgs
/// are affiliated with it.
pub(crate) fn forget_deleted(c: &Conn<'_>, now: i64, actor: &Actor, org: &str) -> Result<()> {
    let under: Vec<String> = c.query("SELECT o.name FROM org_affiliations a JOIN orgs o ON o.id = a.child_id WHERE a.parent_id = ? ORDER BY o.name", [org], |r| r.get(0))?;
    if !under.is_empty() {
        return Err(Error::Refused(Refusal {
            status: 409,
            code: "not_empty".into(),
            message: format!("{} {} affiliated with it: end that, or delete {}, first", under.join(", "), if under.len() == 1 { "is" } else { "are" }, if under.len() == 1 { "it" } else { "them" }),
        }));
    }
    if let Some(l) = link(c, org)? {
        c.execute("DELETE FROM org_affiliations WHERE child_id = ?", [org])?;
        c.execute("UPDATE org_payers SET until = ? WHERE org_id = ? AND until IS NULL", params![now, org])?;
        record(c, now, "org.affiliate_end", &l.parent, actor, None, json!({ "org": org, "why": "the org was deleted" }))?;
    }
    c.execute("DELETE FROM org_affiliation_asks WHERE parent_id = ?1 OR child_id = ?1", [org])?;
    Ok(())
}

/// Whether `child` may be affiliated with `parent` at all, `most` at most under it.
fn may_link(c: &Conn<'_>, parent: &str, child: &str, most: i64) -> Result<()> {
    if parent == child {
        return Err(Error::BadRequest("an org isn't affiliated with itself".into()));
    }
    let (p, k) = (name_of(c, parent)?, name_of(c, child)?);
    if let Some(l) = link(c, parent)? {
        return Err(Error::Conflict(format!("{p} is affiliated with {} itself, so nothing is affiliated with it", name_of(c, &l.parent)?)));
    }
    if link(c, child)?.is_some_and(|l| l.parent != parent) {
        return Err(Error::Conflict(format!("{k} is affiliated with another org already: that ends first")));
    }
    if children(c, child)? > 0 {
        return Err(Error::Conflict(format!("{k} has affiliated orgs of its own, so it isn't affiliated with another")));
    }
    let n = children(c, parent)?;
    if n >= most.min(AFFILIATED_MAX) {
        return Err(too_many(&p, most));
    }
    Ok(())
}

fn too_many(name: &str, most: i64) -> Error {
    if most >= AFFILIATED_MAX { Error::Limit(format!("an org has at most {AFFILIATED_MAX} affiliated orgs")) } else { Error::Refused(Refusal { status: 409, code: "plan_limit".into(), message: format!("{name}'s plan has room for {most} affiliated orgs: a bigger plan has up to {AFFILIATED_MAX}") }) }
}

/// `child` keeps an owner of its own who can sign in once `parent`'s people have less access there:
/// the person doing it becomes one if nobody is, when the link makes them its owner now.
fn keeps_own_owner(c: &Conn<'_>, now: i64, actor: &Actor, child: &str, signing: &HashSet<String>) -> Result<()> {
    let own: Vec<String> = c.query("SELECT user_id FROM org_members WHERE org_id = ? AND (direct = 'owner' OR (direct IS NULL AND role = 'owner'))", [child], |r| r.get(0))?;
    if own.iter().any(|u| signing.contains(u)) {
        return Ok(());
    }
    if let Some(u) = actor.user.as_deref()
        && role_in(c, child, u)? == Some(OrgRole::Owner)
    {
        c.execute("UPDATE org_members SET direct = NULL WHERE org_id = ? AND user_id = ?", [child, u])?;
        return record(c, now, "org.role", child, actor, Some(u), json!({ "old": "owner", "new": "owner", "direct": "owner", "why": "its owner once it's on its own" }));
    }
    Err(Error::LastOwner(format!("{} would have no owner who can sign in: make someone an owner of it first", name_of(c, child)?)))
}

/// Make the link between `parent` and `child` do `new`, in the caller's write: what it decides
/// (who is in the org, who pays) follows at once.
pub(crate) fn apply(c: &Conn<'_>, now: i64, actor: &Actor, parent: &str, child: &str, new: AffiliateTerms, signing: &HashSet<String>) -> Result<()> {
    let old = link(c, child)?;
    let was = old.as_ref().map(|l| l.terms).unwrap_or_default();
    if old.is_some() && was == new {
        return Ok(());
    }
    if new.access < was.access {
        keeps_own_owner(c, now, actor, child, signing)?;
    }
    if new.access > was.access {
        let joining: i64 = c.query_row(
            "SELECT COUNT(*) FROM org_members p WHERE p.org_id = ?1 AND NOT EXISTS (SELECT 1 FROM org_members m WHERE m.org_id = ?2 AND m.user_id = p.user_id)",
            [parent, child],
            |r| r.get(0),
        )?;
        let members: i64 = c.query_row("SELECT COUNT(*) FROM org_members WHERE org_id = ?", [child], |r| r.get(0))?;
        if members + joining > crate::orgs::MEMBERS_MAX {
            return Err(Error::Limit(format!("an org has at most {} members: this would make {}", crate::orgs::MEMBERS_MAX, members + joining)));
        }
    }
    c.execute(
        "INSERT INTO org_affiliations (child_id, parent_id, public, pays, access, created_by, created_at) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (child_id) DO UPDATE SET public = excluded.public, pays = excluded.pays, access = excluded.access",
        params![child, parent, i64::from(new.public), i64::from(new.pays), new.access.as_str(), actor.id, now],
    )?;
    if new.pays != was.pays {
        pays(c, now, child, new.pays.then_some(parent))?;
    }
    let (action, detail) = match old {
        None => ("org.affiliate", json!({ "terms": new })),
        Some(_) => ("org.affiliate_change", json!({ "terms": new, "old": was })),
    };
    both(c, now, action, actor, parent, child, &detail)?;
    if new.access != was.access {
        settle_everyone(c, now, actor, parent, child)?;
    }
    Ok(())
}

/// Take the link between `parent` and `child` away, in the caller's write.
fn end(c: &Conn<'_>, now: i64, actor: &Actor, parent: &str, child: &str, was: AffiliateTerms, signing: &HashSet<String>) -> Result<()> {
    if was.access != AffiliateAccess::None {
        keeps_own_owner(c, now, actor, child, signing)?;
    }
    c.execute("DELETE FROM org_affiliations WHERE child_id = ?", [child])?;
    if was.pays {
        pays(c, now, child, None)?;
    }
    c.execute("DELETE FROM org_affiliation_asks WHERE parent_id = ? AND child_id = ? AND state = 'pending'", [parent, child])?;
    both(c, now, "org.affiliate_end", actor, parent, child, &json!({ "old": was }))?;
    if was.access != AffiliateAccess::None {
        settle_everyone(c, now, actor, parent, child)?;
    }
    Ok(())
}

/// From `now` on `payer` pays for `org`; `None`: it pays for itself.
fn pays(c: &Conn<'_>, now: i64, org: &str, payer: Option<&str>) -> Result<()> {
    c.execute("UPDATE org_payers SET until = ? WHERE org_id = ? AND until IS NULL", params![now, org])?;
    if let Some(p) = payer {
        c.execute("INSERT INTO org_payers (org_id, since, payer_id) VALUES (?, ?, ?) ON CONFLICT (org_id, since) DO UPDATE SET payer_id = excluded.payer_id, until = NULL", params![org, now, p])?;
    }
    Ok(())
}

/// Record `action` on both orgs, each naming the other.
fn both(c: &Conn<'_>, now: i64, action: &str, actor: &Actor, parent: &str, child: &str, detail: &serde_json::Value) -> Result<()> {
    for (org, other, side) in [(child, parent, AffiliateSide::Parent), (parent, child, AffiliateSide::Child)] {
        let mut d = detail.clone();
        d["org"] = json!(other);
        d["as"] = json!(side);
        record(c, now, action, org, actor, None, d)?;
    }
    Ok(())
}

fn settle_everyone(c: &Conn<'_>, now: i64, actor: &Actor, parent: &str, child: &str) -> Result<()> {
    let users: Vec<String> = c.query("SELECT user_id FROM org_members WHERE org_id = ? ORDER BY user_id", [parent], |r| r.get(0))?;
    for u in &users {
        settle_for(c, now, child, u, actor, Through::Parent(parent))?;
    }
    Ok(())
}

const AFFILIATION: &str = "o.id, o.name, o.display_name, (SELECT COUNT(*) FROM org_members c WHERE c.org_id = o.id), a.public, a.pays, a.access, a.created_at";

fn affiliation_row(r: &code_sql::Row<'_>) -> code_sql::Result<Affiliation> {
    Ok(Affiliation {
        org: r.get(0)?,
        name: r.get(1)?,
        display_name: r.get(2)?,
        members: r.get(3)?,
        role: None,
        terms: AffiliateTerms { public: r.get::<_, i64>(4)? != 0, pays: r.get::<_, i64>(5)? != 0, access: AffiliateAccess::stored(&r.get::<_, String>(6)?) },
        since: r.get(7)?,
    })
}

struct Ask {
    id: String,
    parent: String,
    child: String,
    asked_by: AffiliateSide,
    terms: AffiliateTerms,
    state: String,
    by: String,
    created_at: i64,
    expires_at: i64,
}

const ASK: &str = "SELECT id, parent_id, child_id, asked_by, public, pays, access, state, created_by, created_at, expires_at FROM org_affiliation_asks";

fn ask_row(r: &code_sql::Row<'_>) -> code_sql::Result<Ask> {
    Ok(Ask {
        id: r.get(0)?,
        parent: r.get(1)?,
        child: r.get(2)?,
        asked_by: if r.get::<_, String>(3)? == "child" { AffiliateSide::Child } else { AffiliateSide::Parent },
        terms: AffiliateTerms { public: r.get::<_, i64>(4)? != 0, pays: r.get::<_, i64>(5)? != 0, access: AffiliateAccess::stored(&r.get::<_, String>(6)?) },
        state: r.get(7)?,
        by: r.get(8)?,
        created_at: r.get(9)?,
        expires_at: r.get(10)?,
    })
}

impl Ask {
    /// The org that asked, and the one that answers.
    fn sides(&self) -> (&str, &str) {
        match self.asked_by {
            AffiliateSide::Parent => (&self.parent, &self.child),
            AffiliateSide::Child => (&self.child, &self.parent),
        }
    }
}

impl Workspace {
    /// What plans say about affiliated orgs (set once, by rolld).
    pub fn set_affiliate_rules(&self, rules: std::sync::Arc<dyn AffiliateRules>) {
        let _ = self.affiliate_rules.set(rules);
    }

    fn most_affiliated(&self, org: &str) -> Result<i64> {
        self.affiliate_rules.get().map_or(Ok(AFFILIATED_MAX), |r| r.most(org).map_err(Error::Refused))
    }

    /// Who `org` is affiliated with, which orgs are affiliated with it, and the open asks.
    pub fn affiliated(&self, actor: &Actor, r: &str) -> Result<Affiliated> {
        let now = self.db.now_ms()?;
        let user = actor.user.as_deref();
        let (id, parent, orgs, asks) = self.db.read(|c| {
            let id = org_for(c, actor.scope(), r)?;
            let seen = |parent: &str, child: &str, mut a: Affiliation| -> Result<Option<Affiliation>> {
                let Some(u) = user else { return Ok(Some(a)) };
                if !a.terms.public && !knows(c, parent, child, u)? {
                    return Ok(None);
                }
                a.role = role_in(c, &a.org, u)?;
                Ok(Some(a))
            };
            let parent: Option<Affiliation> = c.query_row(&format!("SELECT {AFFILIATION} FROM org_affiliations a JOIN orgs o ON o.id = a.parent_id WHERE a.child_id = ?"), [id.as_str()], affiliation_row).optional()?;
            let parent = match parent {
                Some(a) => seen(&a.org.clone(), &id, a)?,
                None => None,
            };
            let rows: Vec<Affiliation> = c.query(&format!("SELECT {AFFILIATION} FROM org_affiliations a JOIN orgs o ON o.id = a.child_id WHERE a.parent_id = ? ORDER BY o.name"), [id.as_str()], affiliation_row)?;
            let mut orgs = Vec::with_capacity(rows.len());
            for a in rows {
                orgs.extend(seen(&id, &a.org.clone(), a)?);
            }
            let asks: Vec<Ask> = c.query(&format!("{ASK} WHERE (parent_id = ?1 OR child_id = ?1) AND state = 'pending' AND expires_at > ?2 ORDER BY created_at, id"), params![id, now], ask_row)?;
            Ok::<_, Error>((id, parent, orgs, asks))
        })?;
        let admin = actor.allowed(&id, Action::Admin);
        let asks = if admin { asks.into_iter().map(|a| self.shown_ask(a, &id)).collect::<Result<Vec<_>>>()? } else { Vec::new() };
        // An affiliated org has none of its own.
        let most = if admin && parent.is_none() { Some(self.most_affiliated(&id)?) } else { None };
        Ok(Affiliated { parent, orgs, asks, most })
    }

    /// `a` as org `org`, one of its two, sees it.
    fn shown_ask(&self, a: Ask, org: &str) -> Result<AffiliationAsk> {
        let side = if a.parent == org { AffiliateSide::Child } else { AffiliateSide::Parent };
        let other = if a.parent == org { &a.child } else { &a.parent };
        let (name, display_name, linked) = self.db.read(|c| {
            let (n, d): (String, String) = c.query_row("SELECT name, display_name FROM orgs WHERE id = ?", [other.as_str()], |r| Ok((r.get(0)?, r.get(1)?))).optional()?.ok_or_else(|| no_org(other))?;
            Ok::<_, Error>((n, d, link(c, &a.child)?.is_some_and(|l| l.parent == a.parent)))
        })?;
        let by = match a.by.strip_prefix("token:") {
            Some(_) => "a token".to_string(),
            None => self.handle(&a.by),
        };
        Ok(AffiliationAsk { org: other.clone(), sent: a.sides().0 == org, id: a.id, name, display_name, side, linked, terms: a.terms, by, created_at: a.created_at, expires_at: a.expires_at })
    }

    /// A new org affiliated with `parent`, by one of the parent's owners or admins. Where the
    /// parent's people have access, everyone in it is in the new org as they are there, its maker
    /// too; else its maker is its owner.
    pub fn create_affiliated_org(&self, actor: &Actor, parent: &str, maker: Option<&str>, name: &str, display_name: Option<&str>, terms: AffiliateTerms) -> Result<Org> {
        let parent = self.db.read(|c| org_for(c, actor.scope(), parent))?;
        if !actor.allowed(&parent, Action::Admin) {
            return Err(Error::Forbidden("only the org's owners and admins make an org affiliated with it".into()));
        }
        let most = self.most_affiliated(&parent)?;
        self.db.read(|c| {
            if let Some(l) = link(c, &parent)? {
                return Err(Error::Conflict(format!("{} is affiliated with {} itself, so nothing is affiliated with it", name_of(c, &parent)?, name_of(c, &l.parent)?)));
            }
            if children(c, &parent)? >= most.min(AFFILIATED_MAX) { Err(too_many(&name_of(c, &parent)?, most)) } else { Ok(()) }
        })?;
        let maker_owns = terms.access == AffiliateAccess::None;
        self.make_org(actor, maker, maker_owns, name, display_name, |c, now, id| {
            may_link(c, &parent, id, most)?;
            apply(c, now, actor, &parent, id, terms, &HashSet::new())
        })
    }

    /// Affiliate org `other` with `r` (or `r` with it: `side` is what `other` is to `r`), or change
    /// what their link does. What it does less of happens at once; what it does more of takes an
    /// owner of each, so it's an ask unless the caller is both.
    pub fn affiliate(&self, actor: &Actor, r: &str, other: &str, side: Option<AffiliateSide>, change: AffiliateChange) -> Result<AffiliationChanged> {
        let owns = |org: &str| actor.may_grant(org, OrgRole::Owner.rules_role(), None);
        let (id, other, side, old) = self.db.read(|c| {
            let id = org_for(c, actor.scope(), r)?;
            // Any org by name: its page is public, and its owners answer.
            let (other, _) = locate(c, other)?.ok_or_else(|| no_org(other))?;
            let (up, down) = (link(c, &id)?.filter(|l| l.parent == other), link(c, &other)?.filter(|l| l.parent == id));
            let side = if up.is_some() { AffiliateSide::Parent } else if down.is_some() { AffiliateSide::Child } else { side.unwrap_or(AffiliateSide::Child) };
            Ok::<_, Error>((id, other, side, up.or(down).map(|l| l.terms)))
        })?;
        if !owns(&id) {
            return Err(Error::Forbidden("only the org's owners affiliate it with another, or change that".into()));
        }
        let (parent, child) = match side {
            AffiliateSide::Child => (id.as_str(), other.as_str()),
            AffiliateSide::Parent => (other.as_str(), id.as_str()),
        };
        // An org that joins: shown publicly, and each pays and decides for itself, unless they say so.
        let was = old.unwrap_or_default();
        let want = change.on(old.unwrap_or(AffiliateTerms { public: true, ..Default::default() }));
        let more = want.beyond(was);
        let asks = (old.is_none() || more != AffiliateTerms::default()) && !owns(&other);
        let most = if old.is_none() { self.most_affiliated(parent)? } else { AFFILIATED_MAX };
        if more.pays {
            self.may_be_paid_for(child)?;
        }
        let signing = self.signing_org_owners(child)?;
        let now = self.db.now_ms()?;
        let (ask, mail) = self.db.write(|c| {
            if link(c, child)?.map(|l| (l.parent, l.terms)) != old.map(|t| (parent.to_string(), t)) {
                return Err(Error::Conflict("somebody else just changed this: look again".into()));
            }
            if old.is_none() {
                may_link(c, parent, child, most)?;
            }
            if !asks {
                c.execute("DELETE FROM org_affiliation_asks WHERE parent_id = ? AND child_id = ? AND state = 'pending'", [parent, child])?;
                apply(c, now, actor, parent, child, want, &signing)?;
                return Ok((None, false));
            }
            if old.is_some() {
                apply(c, now, actor, parent, child, want.and(was), &signing)?;
            }
            self.ask(c, now, actor, parent, child, side.other(), more).map(|(id, mail)| (Some(id), mail))
        })?;
        self.run_events();
        let ask = match ask {
            Some(ask) => {
                let found = self.db.read(|c| Ok::<_, Error>(c.query_row(&format!("{ASK} WHERE id = ?"), [ask.as_str()], ask_row).optional()?))?;
                let found = found.ok_or_else(|| Error::NotFound("the ask was answered already".into()))?;
                if mail {
                    self.mail_ask(&found, old.is_some());
                }
                Some(self.shown_ask(found, &id)?)
            }
            None => None,
        };
        // Read by itself: the caller may have been in the org through the access they just ended.
        let affiliation = self.db.read(|c| {
            let end = if side == AffiliateSide::Child { "a.child_id" } else { "a.parent_id" };
            let a = c.query_row(&format!("SELECT {AFFILIATION} FROM org_affiliations a JOIN orgs o ON o.id = {end} WHERE a.child_id = ? AND a.parent_id = ?"), [child, parent], affiliation_row).optional()?;
            let Some(mut a) = a else { return Ok::<_, Error>(None) };
            if let Some(u) = actor.user.as_deref() {
                a.role = role_in(c, &a.org, u)?;
            }
            Ok(Some(a))
        })?;
        Ok(AffiliationChanged { affiliation, ask })
    }

    fn may_be_paid_for(&self, org: &str) -> Result<()> {
        self.affiliate_rules.get().map_or(Ok(()), |r| r.may_be_paid_for(org).map_err(Error::Refused))
    }

    /// Ask the other org's owners, in the caller's write: the ask's id, and whether to mail it.
    #[allow(clippy::too_many_arguments)]
    fn ask(&self, c: &Conn<'_>, now: i64, actor: &Actor, parent: &str, child: &str, asked_by: AffiliateSide, terms: AffiliateTerms) -> Result<(String, bool)> {
        let before: Vec<Ask> = c.query(&format!("{ASK} WHERE parent_id = ? AND child_id = ? AND expires_at > ?"), params![parent, child, now], ask_row)?;
        let (asker, answers) = if asked_by == AffiliateSide::Parent { (parent, child) } else { (child, parent) };
        for a in &before {
            let theirs = a.asked_by != asked_by;
            if theirs && a.state == "pending" {
                return Err(Error::Conflict(format!("{} asked already: answer that", name_of(c, answers)?)));
            }
            if !theirs && a.state == "declined" {
                return Err(Error::Conflict(format!("{} said no lately: they can ask you", name_of(c, answers)?)));
            }
        }
        let open: i64 = c.query_row(
            "SELECT COUNT(*) FROM org_affiliation_asks WHERE state = 'pending' AND expires_at > ?1 AND ((asked_by = 'parent' AND parent_id = ?2) OR (asked_by = 'child' AND child_id = ?2))",
            params![now, asker],
            |r| r.get(0),
        )?;
        if open >= ASKS_MAX {
            return Err(Error::Limit(format!("an org has at most {ASKS_MAX} asks open: take one back first")));
        }
        // What they asked before and is still open goes into this one: one ask a pair.
        let mine = before.iter().filter(|a| a.asked_by == asked_by);
        let terms = mine.clone().filter(|a| a.state == "pending").fold(terms, |t, a| t.or(a.terms));
        let mail = !mine.clone().any(|a| a.created_at > now - MAIL_AGAIN_MS);
        c.execute("DELETE FROM org_affiliation_asks WHERE parent_id = ? AND child_id = ? AND asked_by = ?", [parent, child, asked_by.as_str()])?;
        let id = format!("oaf_{}", random(12));
        c.execute(
            "INSERT INTO org_affiliation_asks (id, parent_id, child_id, asked_by, public, pays, access, state, created_by, created_at, expires_at) VALUES (?, ?, ?, ?, ?, ?, ?, 'pending', ?, ?, ?)",
            params![id, parent, child, asked_by.as_str(), i64::from(terms.public), i64::from(terms.pays), terms.access.as_str(), actor.id, now, now + members::INVITE_TTL_MS],
        )?;
        both(c, now, "org.affiliate_ask", actor, parent, child, &json!({ "ask": id, "terms": terms }))?;
        Ok((id, mail))
    }

    /// Tell the other org's owners what they're asked. Best effort: it's on their settings too.
    fn mail_ask(&self, a: &Ask, linked: bool) {
        let (asker, answers) = a.sides();
        let read = self.db.read(|c| {
            let owners: Vec<String> = c.query("SELECT user_id FROM org_members WHERE org_id = ? AND role = 'owner' ORDER BY added_at, user_id", [answers], |r| r.get(0))?;
            Ok::<_, Error>((name_of(c, asker)?, name_of(c, answers)?, owners))
        });
        let (Ok((asker, answers, owners)), Some(people)) = (read, self.people.get()) else { return };
        let (parent, child) = if a.asked_by == AffiliateSide::Parent { (&asker, &answers) } else { (&answers, &asker) };
        let mut does = Vec::new();
        if a.terms.public {
            does.push("Both pages say so publicly.".to_string());
        }
        if a.terms.pays {
            does.push(format!("{parent} pays for what {child} uses."));
        }
        match a.terms.access {
            AffiliateAccess::None => {}
            AffiliateAccess::Admins => does.push(format!("{parent}'s owners and admins have the same role in {child}.")),
            AffiliateAccess::Everyone => does.push(format!("Everyone in {parent} is in {child} too, with the same role.")),
        }
        let what = if linked { format!("{asker} asks to change how {child} and {parent} are affiliated on roll.") } else { format!("{asker} asks for {child} to be affiliated with {parent} on roll.") };
        let url = format!("{}/{answers}?tab=settings#affiliated", self.web_url.get().map_or("", String::as_str));
        let text = format!("{what} If you say yes:\n\n{}\n\nAnswer within 7 days:\n\n{url}\n", does.iter().map(|d| format!("- {d}")).collect::<Vec<_>>().join("\n"));
        for to in owners.iter().filter_map(|o| self.person(o)).filter_map(|p| p.email).take(MAILED_MAX) {
            people.mail(&to, &format!("{asker} asks to be affiliated with {answers} on roll"), &text);
        }
    }

    /// Say yes to ask `ask`, as an owner of the org it was put to, while whoever asked may still.
    pub fn accept_affiliation(&self, actor: &Actor, r: &str, ask: &str) -> Result<Affiliated> {
        let (id, a) = self.open_ask(actor, r, ask)?;
        let (asker, answers) = a.sides();
        if answers != id {
            return Err(Error::Forbidden("the other org's owners answer this".into()));
        }
        if !actor.may_grant(&id, OrgRole::Owner.rules_role(), None) {
            return Err(Error::Forbidden("only the org's owners answer this".into()));
        }
        if !self.inviter(&a.by).is_some_and(|i| i.may_grant(asker, OrgRole::Owner.rules_role(), None)) {
            return Err(Error::Forbidden("whoever asked isn't an owner there any more: they ask again".into()));
        }
        let most = self.most_affiliated(&a.parent)?;
        if a.terms.pays {
            self.may_be_paid_for(&a.child)?;
        }
        let signing = self.signing_org_owners(&a.child)?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            // Asked again in the write: it may have been taken back since.
            if c.execute("DELETE FROM org_affiliation_asks WHERE id = ? AND state = 'pending'", [a.id.as_str()])? == 0 {
                return Err(gone());
            }
            let old = link(c, &a.child)?.filter(|l| l.parent == a.parent).map(|l| l.terms);
            if old.is_none() {
                may_link(c, &a.parent, &a.child, most)?;
            }
            apply(c, now, actor, &a.parent, &a.child, a.terms.or(old.unwrap_or_default()), &signing)
        })?;
        self.run_events();
        self.affiliated(actor, &id)
    }

    /// Say no to ask `ask`, or take back one the org made: an owner or admin of it.
    pub fn drop_affiliation_ask(&self, actor: &Actor, r: &str, ask: &str) -> Result<()> {
        let (id, a) = self.open_ask(actor, r, ask)?;
        if !actor.may_grant(&id, OrgRole::Owner.rules_role(), None) {
            return Err(Error::Forbidden("only the org's owners answer this, or take it back".into()));
        }
        let state = if a.sides().0 == id { "withdrawn" } else { "declined" };
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            // Kept until it would have ended: a no holds that long, and taking one back doesn't
            // mail the other org again.
            if c.execute("UPDATE org_affiliation_asks SET state = ? WHERE id = ? AND state = 'pending'", [state, a.id.as_str()])? == 0 {
                return Err(gone());
            }
            both(c, now, "org.affiliate_no", actor, &a.parent, &a.child, &json!({ "ask": a.id, "state": state }))
        })?;
        self.run_events();
        Ok(())
    }

    fn open_ask(&self, actor: &Actor, r: &str, ask: &str) -> Result<(String, Ask)> {
        let now = self.db.now_ms()?;
        self.db.read(|c| {
            let id = org_for(c, actor.scope(), r)?;
            let a: Option<Ask> = c.query_row(&format!("{ASK} WHERE id = ?1 AND (parent_id = ?2 OR child_id = ?2) AND state = 'pending' AND expires_at > ?3"), params![ask, id, now], ask_row).optional()?;
            Ok((id, a.ok_or_else(gone)?))
        })
    }

    /// End the link between two orgs: an owner of either.
    pub fn end_affiliation(&self, actor: &Actor, r: &str, other: &str) -> Result<()> {
        let (id, parent, child) = self.db.read(|c| {
            let id = org_for(c, actor.scope(), r)?;
            let not = || Error::NotFound("they aren't affiliated".into());
            let (other, _) = locate(c, other)?.ok_or_else(not)?;
            if link(c, &id)?.is_some_and(|l| l.parent == other) {
                return Ok((id.clone(), other, id));
            }
            if link(c, &other)?.is_some_and(|l| l.parent == id) {
                return Ok((id.clone(), id, other));
            }
            Err(not())
        })?;
        if !actor.may_grant(&id, OrgRole::Owner.rules_role(), None) {
            return Err(Error::Forbidden("only an org's owners end what it's affiliated with".into()));
        }
        let signing = self.signing_org_owners(&child)?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let l = link(c, &child)?.filter(|l| l.parent == parent).ok_or_else(|| Error::NotFound("they aren't affiliated".into()))?;
            end(c, now, actor, &parent, &child, l.terms, &signing)
        })?;
        self.run_events();
        Ok(())
    }

    /// The orgs that paid for `org`, as `(payer, since, until)`, oldest first; the one with no end
    /// does now. Read on every use, never cached: who pays changes at once.
    pub fn payers(&self, org: &str) -> Result<Vec<(String, i64, Option<i64>)>> {
        self.db.read(|c| Ok(c.query("SELECT payer_id, since, until FROM org_payers WHERE org_id = ? ORDER BY since", [org], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?))
    }

    /// The orgs `org` pays for now.
    pub fn pays_for(&self, org: &str) -> Result<Vec<String>> {
        self.db.read(|c| Ok(c.query("SELECT child_id FROM org_affiliations WHERE parent_id = ? AND pays = 1 ORDER BY child_id", [org], |r| r.get(0))?))
    }

    /// Whether `user` may know that `child` is affiliated with `parent`: everybody when it's shown
    /// publicly, else an owner or admin of either and whoever is in both.
    pub fn knows_affiliation(&self, user: &str, parent: &str, child: &str) -> Result<bool> {
        self.db.read(|c| Ok(link(c, child)?.is_some_and(|l| l.parent == parent && l.terms.public) || knows(c, parent, child, user)?))
    }

    /// An org's name and display name, for what's shown about another (billing's split).
    pub fn org_names(&self, org: &str) -> Result<Option<(String, String)>> {
        self.db.read(|c| Ok::<_, Error>(c.query_row("SELECT name, display_name FROM orgs WHERE id = ?", [org], |r| Ok((r.get(0)?, r.get(1)?))).optional()?))
    }

    /// The links of the org whose roll code owner is `code_owner` that `viewer` sees on its public
    /// page (`None`: nobody signed in): the one it's affiliated with, and those affiliated with it.
    /// One that isn't public is only for who may know of it.
    pub fn shown_affiliations(&self, code_owner: &str, viewer: Option<&str>) -> Result<(Option<ShownAffiliation>, Vec<ShownAffiliation>)> {
        self.db.read(|c| {
            let Some(org) = c.query_row("SELECT id FROM orgs WHERE code_owner = ?", [code_owner], |r| r.get::<_, String>(0)).optional()? else { return Ok((None, Vec::new())) };
            let rows: Vec<(String, String, String, i64, i64)> = c.query(
                "SELECT a.parent_id, a.child_id, o.code_owner, a.public, (SELECT COUNT(*) FROM org_members c WHERE c.org_id = o.id) FROM org_affiliations a JOIN orgs o ON o.id = CASE WHEN a.child_id = ?1 THEN a.parent_id ELSE a.child_id END WHERE (a.child_id = ?1 OR a.parent_id = ?1) AND o.code_owner IS NOT NULL ORDER BY o.name",
                [org.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?;
            let (mut up, mut down) = (None, Vec::new());
            for (parent, child, code_owner, public, members) in rows {
                let public = public != 0;
                let seen = public
                    || match viewer {
                        Some(u) => knows(c, &parent, &child, u)?,
                        None => false,
                    };
                if !seen {
                    continue;
                }
                let shown = ShownAffiliation { code_owner, members: members.max(0) as u64, public };
                if child == org { up = Some(shown) } else { down.push(shown) }
            }
            Ok((up, down))
        })
    }
}

fn gone() -> Error {
    Error::NotFound("this was answered, taken back or has ended".into())
}
