//! Environments (standard and ephemeral), their policies, folders and imports
//! (docs/secrets.md, "Environments", "Folders", "Imports").

use crate::access::{Action, Caller, Scope};
use crate::write::{Item, ItemAction};
use crate::{Error, Result, Secrets, audit, from_json, json, names, refs};
use code_sql::{Conn, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Standard,
    Ephemeral,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Standard => "standard",
            Kind::Ephemeral => "ephemeral",
        }
    }
}

/// An environment as stored.
#[derive(Clone, Debug)]
pub(crate) struct EnvRow {
    pub id: String,
    pub project_id: String,
    pub slug: String,
    pub name: String,
    pub position: i64,
    pub kind: Kind,
    pub base_id: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub expires_at: Option<i64>,
    pub protected: bool,
    pub approvals: i64,
    pub approvers: Vec<String>,
    pub created_at: i64,
    /// Keys unchanged for longer are flagged stale (insights).
    pub max_age_days: Option<i64>,
    /// The host change requests are announced to (the URL itself is sealed).
    pub notify: Option<String>,
    /// An ephemeral environment whose readers may see a protected base (its code was vetted).
    pub trusted: bool,
    /// The resources its preview branched: links to them aren't followed ([`Branch`]).
    pub branches: Vec<Branch>,
    /// How long an approval of a change here counts, in days.
    pub approval_ttl_days: i64,
    /// Who may apply a change here without its approvals (people, `group:<id>`, `role:X`);
    /// `None`: the environment's standing admins.
    pub bypass: Option<Vec<String>>,
    /// Its protection asks a person's session for a recent proof (step-up); only while protected.
    pub step_up: bool,
    /// Its protection makes each reveal a person makes here wait on another person's approval
    /// (docs/secrets.md, "Approved reveals"); only while protected.
    pub reveal_approval: bool,
    /// Days a lasting approval recorded here lasts (docs/secrets.md, "Lasting access that ends");
    /// `None`: until what it was for is removed. Only while it asks for approved reveals.
    pub lasting_days: Option<i64>,
    /// Days with no recorded use after which a row of its lasting-access list is flagged unused;
    /// `None`: [`crate::lasting::UNUSED_AFTER_DAYS`].
    pub unused_after_days: Option<i64>,
}

impl EnvRow {
    /// Whether a write here is a change request: a protected environment that asks for approvals.
    /// Protected with `approvals: 0` (a new project's production) still keeps developers' default,
    /// checks, sandboxes and untrusted readers out, and asks for a confirm to delete, but whoever
    /// may write writes directly: a solo owner isn't sent to request their own changes.
    pub(crate) fn needs_request(&self) -> bool {
        self.protected && self.approvals > 0
    }
}

/// A resource an ephemeral environment's preview branched (docs/secrets.md, "Ephemeral
/// environments (previews)"): a key linked to `(kind, parent)` doesn't resolve there, so no value
/// of the parent's ever leaves roll secrets; the answer names it in `followed` and roll previews
/// sets it from its branch.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Branch {
    /// The link kind (`postgres`, `redis`, `bucket`, `stream`, `search`…).
    pub kind: String,
    /// The branched resource's id, as links name it (`Link::ref`).
    pub parent: String,
}

/// The most branches one environment lists.
const MAX_BRANCHES: usize = 64;

/// `list` checked, sorted and without repeats.
fn branches(mut list: Vec<Branch>) -> Result<Vec<Branch>> {
    for b in &list {
        if b.kind.is_empty() || b.kind.len() > 32 || !b.kind.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-') {
            return Err(Error::BadRequest("a branch's kind is 1–32 characters of [a-z0-9_-] (postgres, redis, bucket…)".into()));
        }
        if b.parent.is_empty() || b.parent.len() > 200 || b.parent.chars().any(char::is_control) {
            return Err(Error::BadRequest("a branch's parent is the branched resource's id (1–200 characters)".into()));
        }
    }
    list.sort();
    list.dedup();
    if list.len() > MAX_BRANCHES {
        return Err(Error::BadRequest(format!("at most {MAX_BRANCHES} branches")));
    }
    Ok(list)
}

/// Whether `caller` may change an environment's branches: roll previews (the operator, as its
/// adapter calls the API, or its in-process consumer). Adding an entry changes what previews must
/// fill, and removing one would hand the preview's code the parent's values, so nobody else does
/// either.
fn sets_branches(caller: &Caller) -> bool {
    caller.principal == "operator" || (caller.runtime && caller.principal == crate::access::PREVIEWS)
}

/// The label roll previews puts on each environment it ensures (`labels.preview`): its trusted
/// ones read a base that asks for approved reveals by previews' rules (`crate::lasting::PreviewRead`),
/// not by a `base` record. roll previews' alone ([`roll_previews`]): nobody else sets, changes or
/// removes it.
pub(crate) const PREVIEW_LABEL: &str = "preview";

/// Whether `caller` is roll previews, as rolld calls roll secrets for it: the deployment's own
/// token (`Api`, rolld's previews/secrets.rs; never an admin's session, whose maker is a person),
/// or its in-process consumer. Never told by a label.
pub(crate) fn roll_previews(caller: &Caller) -> bool {
    (caller.principal == "operator" && caller.maker.is_none()) || (caller.runtime && caller.principal == crate::access::PREVIEWS)
}

/// Whether what `by` (a record's `made_by`, [`Caller::did`]) made, roll previews made.
pub(crate) fn by_roll_previews(by: &str) -> bool {
    by == "operator" || by == crate::access::PREVIEWS
}

/// 403 unless `caller` is roll previews, when `from` (the labels there) and `to` (the labels
/// asked for) disagree on [`PREVIEW_LABEL`]: a trusted ephemeral environment that loses it reads
/// its base only by a `base` record, and one that gains it would read it by previews' rules.
fn preview_label(caller: &Caller, from: &BTreeMap<String, String>, to: &BTreeMap<String, String>) -> Result<()> {
    if from.get(PREVIEW_LABEL) != to.get(PREVIEW_LABEL) && !roll_previews(caller) {
        return Err(Error::Forbidden(format!(
            "the {PREVIEW_LABEL} label is roll previews' own: only previews sets, changes or removes it. Make the environment without it (a trusted one on a base that asks for approved reveals then asks for a `base` lasting approval there)"
        )));
    }
    Ok(())
}

/// 403 unless `caller` is roll previews, when a change of `env`, one of previews' own (its
/// [`PREVIEW_LABEL`]), renames it or changes its expiry: previews deletes its environments by
/// slug and holds a trusted one's read of its base by its rules only while it has the slug
/// previews gave it and an expiry ([`Secrets::ephemeral_unheld`]), so a renamed or lasting copy is
/// never previews' to forget.
fn previews_lifecycle(caller: &Caller, env: &EnvRow, renames: bool, expiry: bool) -> Result<()> {
    if env.labels.contains_key(PREVIEW_LABEL) && (renames || expiry) && !roll_previews(caller) {
        return Err(Error::Forbidden(format!(
            "{} is roll previews' own environment: only previews renames it or changes its expiry (it deletes it when the preview goes). Make an environment of your own for anything that should last",
            env.slug
        )));
    }
    Ok(())
}

const ENV_COLUMNS: &str = "id, project_id, slug, name, position, kind, base_id, labels, expires_at, protected, approvals, approvers, created_at";
/// What reads select: the columns above, and the ones added since.
const ENV_SELECT: &str = "id, project_id, slug, name, position, kind, base_id, labels, expires_at, protected, approvals, approvers, created_at, max_age_days, notify_host, COALESCE(trusted, 0), branches, approval_ttl_days, bypass, COALESCE(step_up, 0), COALESCE(reveal_approval, 0), lasting_days, unused_after_days";

fn env_row(r: &code_sql::Row<'_>) -> code_sql::Result<EnvRow> {
    let kind: String = r.get(5)?;
    Ok(EnvRow {
        id: r.get(0)?,
        project_id: r.get(1)?,
        slug: r.get(2)?,
        name: r.get(3)?,
        position: r.get(4)?,
        kind: if kind == "ephemeral" { Kind::Ephemeral } else { Kind::Standard },
        base_id: r.get(6)?,
        labels: from_json(&r.get::<_, String>(7)?),
        expires_at: r.get(8)?,
        protected: r.get::<_, i64>(9)? != 0,
        approvals: r.get(10)?,
        approvers: from_json(&r.get::<_, String>(11)?),
        created_at: r.get(12)?,
        max_age_days: r.get(13)?,
        notify: r.get(14)?,
        trusted: r.get::<_, i64>(15)? != 0,
        branches: r.get::<_, Option<String>>(16)?.map(|s| from_json(&s)).unwrap_or_default(),
        approval_ttl_days: r.get::<_, Option<i64>>(17)?.unwrap_or(crate::folder_policy::APPROVAL_TTL_DAYS),
        bypass: r.get::<_, Option<String>>(18)?.map(|s| from_json(&s)),
        step_up: r.get::<_, i64>(19)? != 0,
        reveal_approval: r.get::<_, i64>(20)? != 0,
        lasting_days: r.get(21)?,
        unused_after_days: r.get(22)?,
    })
}

/// An environment as the API shows it.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Environment {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub position: i64,
    pub kind: Kind,
    /// The base's slug (ephemeral environments).
    pub base: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub expires_at: Option<i64>,
    pub protected: bool,
    pub approvals: i64,
    pub approvers: Vec<String>,
    pub created_at: i64,
    pub max_age_days: Option<i64>,
    /// The host opened change requests are announced to (`notify_url`'s; the URL stays sealed).
    pub notify: Option<String>,
    /// Shared secrets in every folder.
    pub secrets: i64,
    /// An ephemeral environment that may read a protected base (else it reads it as an untrusted
    /// consumer would: not at all).
    pub trusted: bool,
    /// An ephemeral environment's branched resources: keys linked to them are `followed`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<Branch>,
    /// How long an approval of a change here counts, in days (1–30, 7 by default).
    pub approval_ttl_days: i64,
    /// Who may apply a change here without its approvals; absent: its standing admins.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bypass: Option<Vec<String>>,
    /// A person's session needs a recent proof here (docs/secrets.md, "Step-up"): its protection
    /// says so, or roll secrets' policy does for every protected environment. Never on an
    /// unprotected one.
    pub step_up: bool,
    /// Each reveal a person makes here waits on another person's approval (docs/secrets.md,
    /// "Approved reveals"). Never on an unprotected one.
    pub reveal_approval: bool,
    /// Days each lasting approval recorded here lasts before its maker renews it (1–365;
    /// docs/secrets.md, "Lasting access that ends"); absent: until what it was for is removed.
    /// Only while it asks for approved reveals.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lasting_days: Option<i64>,
    /// Days with no recorded use after which its lasting-access list flags a row unused (1–365,
    /// 30 by default).
    pub unused_after_days: i64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewEnvironment {
    pub slug: String,
    pub name: Option<String>,
    pub kind: Option<Kind>,
    pub base: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    pub expires_at: Option<i64>,
    pub ttl_minutes: Option<i64>,
    /// An ephemeral environment's first overrides and links, written with it.
    #[serde(default)]
    pub secrets: Vec<crate::Op>,
    /// The folder `secrets` are written to (default `/`).
    pub path: Option<String>,
    /// An ephemeral environment running vetted code (a same-repo change): it may read a protected
    /// base. Needs `admin` on that base. Default: untrusted.
    #[serde(default)]
    pub trusted: bool,
    /// An ephemeral environment's branched resources (roll previews only).
    #[serde(default)]
    pub branches: Vec<Branch>,
}

/// `PUT …/environments/{env}`: what an environment should be (docs/secrets.md, "Ensuring an
/// environment"). Absent fields leave what's there.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ensure {
    pub name: Option<String>,
    pub kind: Option<Kind>,
    pub base: Option<String>,
    pub labels: Option<BTreeMap<String, String>>,
    pub expires_at: Option<i64>,
    pub ttl_minutes: Option<i64>,
    /// Its own keys at `path`: set as given (an unchanged one is no change).
    #[serde(default)]
    pub secrets: Vec<crate::Op>,
    pub path: Option<String>,
    #[serde(default)]
    pub trusted: bool,
    /// Also delete the folder's own keys `secrets` doesn't name (never a linked or personal one).
    #[serde(default)]
    pub replace: bool,
    /// An ephemeral environment's branched resources: replaces the list; absent keeps it.
    pub branches: Option<Vec<Branch>>,
}

/// What ensuring did.
#[derive(Debug, Serialize)]
pub struct Ensured {
    pub environment: Environment,
    pub created: bool,
    /// The change it made to the overrides, if any.
    pub change: Option<crate::Change>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvChange {
    pub slug: Option<String>,
    pub name: Option<String>,
    /// `Some(None)`: no expiry.
    #[serde(default, deserialize_with = "some")]
    pub expires_at: Option<Option<i64>>,
    /// Flag keys unchanged for longer (insights); `Some(None)`: never.
    #[serde(default, deserialize_with = "some")]
    pub max_age_days: Option<Option<i64>>,
    /// `?confirm=<new slug>`: rename even though memberships, tokens or identities name the old or
    /// the new slug ([`Secrets::named_by`]); they follow the name, not the environment.
    #[serde(skip)]
    pub confirm: Option<String>,
}

/// A protection's `bypass` list checked: at most 50, each a person (`usr_…`), `group:<id>` or
/// `role:X` (a role or higher), sorted and without repeats. An empty list lets nobody bypass.
fn bypass_list(mut list: Vec<String>) -> Result<Vec<String>> {
    let ok = |a: &str| {
        crate::access::is_person(a)
            || a.strip_prefix("group:").is_some_and(|g| !g.is_empty() && g.len() <= 100 && !g.chars().any(char::is_control))
            || a.strip_prefix("role:").and_then(roll_auth::roles::Role::parse).is_some()
    };
    if list.len() > 50 || list.iter().any(|a| !ok(a)) {
        return Err(Error::BadRequest("bypass lists at most 50 people (usr_…), groups (group:<id>) or roles (role:admin, role:owner)".into()));
    }
    list.sort();
    list.dedup();
    Ok(list)
}

fn some<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub protected: bool,
    #[serde(default)]
    pub approvals: Option<i64>,
    #[serde(default)]
    pub approvers: Option<Vec<String>>,
    /// Where opened change requests are announced (a Slack or Discord incoming webhook, any
    /// HTTPS URL); `null` stops it, absent keeps it. Kept sealed: the URL is a credential.
    #[serde(default, deserialize_with = "some")]
    pub notify_url: Option<Option<String>>,
    /// How long an approval counts, in days (1–30); `null` is the default (7), absent keeps it.
    #[serde(default, deserialize_with = "some")]
    pub approval_ttl_days: Option<Option<i64>>,
    /// Who alone may apply without approval (people `usr_…`, `group:<id>`, `role:X`); `null`: the
    /// environment's standing admins, as before; absent keeps it.
    #[serde(default, deserialize_with = "some")]
    pub bypass: Option<Option<Vec<String>>>,
    /// A person's session needs a recent proof to reveal here, back it up, bypass its approvals,
    /// purge or delete in it (docs/secrets.md, "Step-up"); absent keeps it. Only on a protected
    /// environment: unprotecting turns it off.
    #[serde(default)]
    pub step_up: Option<bool>,
    /// Each reveal a person makes here (their session, or a token of theirs) waits on another
    /// person's approval (docs/secrets.md, "Approved reveals"); absent keeps it. Only on a
    /// protected environment: unprotecting turns it off.
    #[serde(default)]
    pub reveal_approval: Option<bool>,
    /// Days each lasting approval recorded here lasts (1–365; docs/secrets.md, "Lasting access
    /// that ends"); `null`: until what it was for is removed; absent keeps it. Only where it asks
    /// for approved reveals: ending those clears it.
    #[serde(default, deserialize_with = "some")]
    pub lasting_days: Option<Option<i64>>,
    /// Days with no recorded use after which a lasting-access row is flagged unused (1–365);
    /// `null`: 30; absent keeps it.
    #[serde(default, deserialize_with = "some")]
    pub unused_after_days: Option<Option<i64>>,
}

/// Never the notify URL (a credential).
impl std::fmt::Debug for Policy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Policy")
            .field("protected", &self.protected)
            .field("approvals", &self.approvals)
            .field("approvers", &self.approvers)
            .field("notify_url", &self.notify_url.as_ref().map(crate::crypto::redacted))
            .field("approval_ttl_days", &self.approval_ttl_days)
            .field("bypass", &self.bypass)
            .field("step_up", &self.step_up)
            .field("reveal_approval", &self.reveal_approval)
            .field("lasting_days", &self.lasting_days)
            .field("unused_after_days", &self.unused_after_days)
            .finish()
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Import {
    /// Another project, which shares that folder with this one (exports.rs); absent: this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub environment: String,
    pub path: String,
}

/// What [`Secrets::delete_folder_as_maker`] did with a folder: the environments where it was
/// deleted, and those where it stays and why.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct FolderDeleted {
    pub deleted: Vec<String>,
    pub kept: Vec<FolderKept>,
}

/// One environment where [`Secrets::delete_folder_as_maker`] kept the folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FolderKept {
    pub environment: String,
    #[serde(flatten)]
    pub kept: Kept,
}

/// Why a folder stays: named, with roll secrets' own words (a place and a rule, never a value).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", content = "why", rename_all = "snake_case")]
pub enum Kept {
    /// The maker may not delete there now (their rights, or they're gone).
    Forbidden(String),
    /// A protected environment, or a folder policy: deleting it needs a change request.
    NeedsApproval(String),
}

impl Kept {
    /// The reason's name: `forbidden` or `approval_required`.
    pub fn name(&self) -> &'static str {
        match self {
            Kept::Forbidden(_) => "forbidden",
            Kept::NeedsApproval(_) => "approval_required",
        }
    }

    /// roll secrets' words for it.
    pub fn why(&self) -> &str {
        match self {
            Kept::Forbidden(w) | Kept::NeedsApproval(w) => w,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Folder {
    pub path: String,
    pub name: String,
    pub secrets: i64,
    pub folders: i64,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn insert(
    c: &Conn<'_>,
    project: &str,
    slug: &str,
    name: &str,
    position: i64,
    kind: Kind,
    base_id: Option<&str>,
    labels: &BTreeMap<String, String>,
    expires_at: Option<i64>,
    now: i64,
) -> Result<EnvRow> {
    let id = names::new_id("env", 12);
    c.execute(
        &format!("INSERT INTO environments ({ENV_COLUMNS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 0, 0, '[]', ?)"),
        params![id, project, slug, name, position, kind.as_str(), base_id, json(labels), expires_at, now],
    )?;
    c.execute("INSERT INTO folders (env_id, path, created_at) VALUES (?, '/', ?) ON CONFLICT (env_id, path) DO NOTHING", params![id, now])?;
    Ok(EnvRow {
        id,
        project_id: project.into(),
        slug: slug.into(),
        name: name.into(),
        position,
        kind,
        base_id: base_id.map(Into::into),
        labels: labels.clone(),
        expires_at,
        protected: false,
        approvals: 0,
        approvers: vec![],
        created_at: now,
        max_age_days: None,
        notify: None,
        trusted: false,
        branches: vec![],
        approval_ttl_days: crate::folder_policy::APPROVAL_TTL_DAYS,
        bypass: None,
        step_up: false,
        reveal_approval: false,
        lasting_days: None,
        unused_after_days: None,
    })
}

/// Whether `env` asks a person's session for a recent proof (docs/secrets.md, "Step-up"): it's
/// protected, and its protection's `step_up` or roll secrets' policy's `step_up_protected` says so.
/// Inside a write, as the write reads it; `Secrets::needs_step_up` asks the same outside one.
pub(crate) fn asks_step_up(c: &Conn<'_>, env: &EnvRow) -> Result<bool> {
    Ok(env.protected && (env.step_up || crate::guardrails::read(c)?.step_up_protected))
}

pub(crate) fn by_slug(c: &Conn<'_>, project: &str, slug: &str) -> Result<EnvRow> {
    c.query_row(&format!("SELECT {ENV_SELECT} FROM environments WHERE project_id = ? AND slug = ? AND forgotten_at IS NULL"), [project, slug], env_row)
        .optional()?
        .ok_or_else(|| Error::NotFound(format!("no environment {slug}")))
}

/// By id, deleted or not: for rows that name it (a base, a request, a value's environment).
pub(crate) fn by_id(c: &Conn<'_>, id: &str) -> Result<EnvRow> {
    c.query_row(&format!("SELECT {ENV_SELECT} FROM environments WHERE id = ?"), [id], env_row)
        .optional()?
        .ok_or_else(|| Error::NotFound(format!("no environment {id}")))
}

pub(crate) fn all(c: &Conn<'_>, project: &str) -> Result<Vec<EnvRow>> {
    Ok(c.query(&format!("SELECT {ENV_SELECT} FROM environments WHERE project_id = ? AND forgotten_at IS NULL ORDER BY position, created_at"), [project], env_row)?)
}

/// 409 when `slug` is taken: by an environment, or by a deleted one in its recovery window (its
/// slug stays its own until the purge, so a recovery never collides and `${slug.X}` never starts
/// reading another environment's values meanwhile).
pub(crate) fn free(c: &Conn<'_>, project: &str, slug: &str) -> Result<()> {
    let row: Option<Option<i64>> = c.query_row("SELECT purge_at FROM environments WHERE project_id = ? AND slug = ?", [project, slug], |r| r.get(0)).optional()?;
    match row {
        None => Ok(()),
        Some(None) => Err(Error::Conflict("conflict", format!("an environment named {slug} exists"))),
        Some(Some(at)) => Err(Error::Conflict("conflict", format!("{slug} was deleted and is kept until {}: recover it (POST …/environments/{slug}/recover) or pick another name until then", crate::deleted::utc(at)))),
    }
}

fn view(c: &Conn<'_>, rows: Vec<EnvRow>) -> Result<Vec<Environment>> {
    let Some(first) = rows.first() else { return Ok(vec![]) };
    let counts: HashMap<String, i64> = c
        .query("SELECT env_id, COUNT(*) FROM secrets WHERE project_id = ? AND owner = '' GROUP BY env_id", [&first.project_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .into_iter()
        .collect();
    let slugs: HashMap<String, String> = all(c, &first.project_id)?.into_iter().map(|e| (e.id, e.slug)).collect();
    let floor = crate::guardrails::read(c)?.step_up_protected;
    Ok(rows
        .into_iter()
        .map(|e| Environment {
            secrets: counts.get(&e.id).copied().unwrap_or(0),
            base: e.base_id.as_ref().and_then(|b| slugs.get(b).cloned()),
            id: e.id,
            slug: e.slug,
            name: e.name,
            position: e.position,
            kind: e.kind,
            labels: e.labels,
            expires_at: e.expires_at,
            protected: e.protected,
            approvals: e.approvals,
            approvers: e.approvers,
            created_at: e.created_at,
            max_age_days: e.max_age_days,
            notify: e.notify,
            trusted: e.trusted,
            branches: e.branches,
            approval_ttl_days: e.approval_ttl_days,
            bypass: e.bypass,
            step_up: e.protected && (e.step_up || floor),
            reveal_approval: e.protected && e.reveal_approval,
            lasting_days: e.lasting_days.filter(|_| e.protected && e.reveal_approval),
            unused_after_days: e.unused_after_days.unwrap_or(crate::lasting::UNUSED_AFTER_DAYS),
        })
        .collect())
}

fn one(c: &Conn<'_>, row: EnvRow) -> Result<Environment> {
    Ok(view(c, vec![row])?.remove(0))
}

impl Secrets {
    /// The project's environments the caller may read, in order.
    pub fn environments(&self, project: &str, caller: &Caller) -> Result<Vec<Environment>> {
        caller.need(Action::Read, &Scope::project(project))?;
        self.project(project)?;
        self.db.read(|c| {
            let rows = all(c, project)?.into_iter().filter(|e| caller.allows(Action::Read, &Scope::env(project, &e.slug))).collect();
            view(c, rows)
        })
    }

    /// Create `slug` as `e` says, or bring it to that: labels, expiry and its own keys at `path`
    /// in one change. Idempotent: ensuring what's there changes nothing. Its kind, base and trust
    /// aren't changed in place (409 `mismatch`: delete and ensure again, on purpose).
    pub fn ensure_environment(&self, project: &str, slug: &str, e: Ensure, caller: &Caller) -> Result<Ensured> {
        let found = self.db.read(|c| Ok::<_, Error>(by_slug(c, project, slug).ok()))?;
        let Some(env) = found else {
            let new = NewEnvironment { slug: slug.to_string(), name: e.name, kind: e.kind, base: e.base, labels: e.labels.unwrap_or_default(), expires_at: e.expires_at, ttl_minutes: e.ttl_minutes, secrets: e.secrets, path: e.path, trusted: e.trusted, branches: e.branches.unwrap_or_default() };
            let environment = self.create_environment(project, new, caller)?;
            return Ok(Ensured { environment, created: true, change: None });
        };
        caller.need(Action::Write, &Scope::env(project, slug))?;
        let base = self.db.read(|c| env.base_id.as_deref().map(|b| by_id(c, b).map(|b| b.slug)).transpose())?;
        let kind = e.kind.unwrap_or(if e.base.is_some() { Kind::Ephemeral } else { env.kind });
        if kind != env.kind || (e.base.is_some() && e.base != base) || (env.kind == Kind::Ephemeral && e.trusted != env.trusted) {
            return Err(Error::Conflict("mismatch", format!("{slug} exists with another kind, base or trust: delete it and ensure it again")));
        }
        if let Some(l) = &e.labels {
            names::labels(l)?;
            preview_label(caller, &env.labels, l)?;
        }
        if e.branches.is_some() && env.kind != Kind::Ephemeral {
            return Err(Error::BadRequest("branches are an ephemeral environment's (a preview's branched resources)".into()));
        }
        let branched = e.branches.map(branches).transpose()?;
        let path = names::path(e.path.as_deref().unwrap_or("/"))?;
        let now = self.db.now_ms()?;
        // First, so a refused addition changes nothing else. Read and replaced in one write: two
        // ensures racing can't each pass the check against a list the other changed.
        if let Some(list) = &branched {
            self.db.write(|c| {
                let old: Vec<Branch> = c.query_row("SELECT branches FROM environments WHERE id = ?", [&env.id], |r| r.get::<_, Option<String>>(0))?.map(|s| from_json(&s)).unwrap_or_default();
                if old == *list {
                    return Ok(());
                }
                if !sets_branches(caller) {
                    return Err(Error::Forbidden("only roll previews changes an environment's branches".into()));
                }
                c.execute("UPDATE environments SET branches = ? WHERE id = ?", params![json(list), env.id])?;
                audit::record(c, self.keys()?, project, caller, "environment.ensure", Some(slug), None, &[], &format!("{slug} leaves links to {} to roll previews", crate::write::plural(list.len(), "branched resource")), now)
            })?;
        }
        let expires_at = match (e.expires_at, e.ttl_minutes) {
            (Some(at), _) => Some(at),
            (None, Some(m)) if m > 0 => Some(now + m * 60_000),
            (None, Some(_)) => return Err(Error::BadRequest("ttl_minutes is positive".into())),
            (None, None) => None,
        };
        if expires_at.is_some() && env.kind != Kind::Ephemeral {
            return Err(Error::BadRequest("only an ephemeral environment expires".into()));
        }
        // A later expiry that moves it by less than a tenth of what's left (at least 10 minutes)
        // leaves it: a preview ensured on every converge with "a day from now" isn't a change (or
        // an audit row) each time. An earlier one always moves it.
        let expires_at = expires_at.filter(|&at| env.expires_at.is_none_or(|old| at < old || at - old > ((at - now) / 10).max(10 * 60_000)));
        if expires_at.is_some_and(|at| Some(at) != env.expires_at) {
            previews_lifecycle(caller, &env, false, true)?;
        }
        if e.labels.as_ref().is_some_and(|l| *l != env.labels) || expires_at.is_some_and(|at| Some(at) != env.expires_at) || e.name.as_ref().is_some_and(|n| *n != env.name) {
            if let Some(n) = &e.name {
                names::env_name(n)?;
            }
            self.db.write(|c| {
                if let Some(l) = &e.labels {
                    c.execute("UPDATE environments SET labels = ? WHERE id = ?", params![json(l), env.id])?;
                }
                if let Some(at) = expires_at {
                    c.execute("UPDATE environments SET expires_at = ? WHERE id = ?", params![at, env.id])?;
                }
                if let Some(n) = &e.name {
                    c.execute("UPDATE environments SET name = ? WHERE id = ?", params![n, env.id])?;
                }
                audit::record(c, self.keys()?, project, caller, "environment.ensure", Some(slug), None, &[], &format!("brought {slug}'s settings up to date"), now)
            })?;
        }
        let mut ops = e.secrets;
        if e.replace {
            let named: std::collections::HashSet<String> = ops.iter().map(|o| match o {
                crate::Op::Set { key, .. } | crate::Op::Delete { key, .. } | crate::Op::Move { key, .. } => key.clone(),
            }).collect();
            let own = self.secrets(project, slug, &path, caller)?;
            ops.extend(own.into_iter().filter(|s| s.source == crate::read::Source::Own && s.kind == crate::SecretType::Shared && s.link.is_none() && !named.contains(&s.key)).map(|s| crate::Op::Delete { key: s.key, kind: None, path: None, if_version: None, retire_now: false }));
        }
        let change = if ops.is_empty() { None } else { self.batch(project, slug, crate::Batch { path: Some(path), message: Some("ensured".into()), ops, if_seq: None, confirm: None }, caller)?.change };
        let environment = self.environment(project, slug, caller)?;
        Ok(Ensured { environment, created: false, change })
    }

    /// The caller a read of `slug` runs as: an ephemeral environment that isn't trusted never reads
    /// a protected one (its base, an import or a reference), nor a sensitive key, whoever reads it
    /// (roll apps running a fork's preview included), since the code running with it wasn't vetted.
    /// A trusted one that reads an environment that asks for approved reveals by something nothing
    /// holds (its base, a reference) reads the same way ([`Secrets::ephemeral_unheld`]).
    pub(crate) fn caller_for(&self, project: &str, slug: &str, caller: &Caller) -> Result<Caller> {
        self.narrowed_for(project, slug, caller).map(|(c, _)| c)
    }

    /// [`Secrets::caller_for`], with why a trusted ephemeral environment reads as an untrusted one
    /// when nothing holds what it reads (names only). Asked on every read, never cached: one read
    /// of the environment and whether its project has an environment that asks for approved
    /// reveals, and nothing more when it hasn't (no data key opened); the data key only when one
    /// of the environment's own values is from before references were kept.
    pub(crate) fn narrowed_for(&self, project: &str, slug: &str, caller: &Caller) -> Result<(Caller, Option<String>)> {
        const GATED_ANY: &str = "SELECT CASE WHEN EXISTS (SELECT 1 FROM environments WHERE project_id = ? AND forgotten_at IS NULL AND protected = 1 AND COALESCE(reveal_approval, 0) = 1) THEN 1 ELSE 0 END";
        const UNKEPT: &str = "SELECT CASE WHEN EXISTS (SELECT 1 FROM secrets WHERE env_id = ? AND owner = '' AND refs IS NULL) THEN 1 ELSE 0 END";
        let (env, gated, unkept) = self.db.read(|c| {
            let env = by_slug(c, project, slug)?;
            if env.kind != Kind::Ephemeral || !env.trusted {
                return Ok::<_, Error>((env, false, false));
            }
            let gated: i64 = c.query_row(GATED_ANY, [project], |r| r.get(0))?;
            let unkept: i64 = if gated == 1 { c.query_row(UNKEPT, [&env.id], |r| r.get(0))? } else { 0 };
            Ok((env, gated == 1, unkept == 1))
        })?;
        if env.kind != Kind::Ephemeral || (env.trusted && !gated) {
            return Ok((caller.clone(), None));
        }
        if !env.trusted {
            return Ok((self.untrusted(project, caller)?.not_runtime(), None));
        }
        let dek = if unkept { Some(self.project(project)?) } else { None };
        Ok(match self.ephemeral_unheld(&env, dek.as_ref())? {
            None => (caller.clone(), None),
            Some(why) => (self.without_protected(project, caller)?.not_runtime(), Some(why)),
        })
    }

    /// `caller` as a consumer running code nobody vetted (a check, a sandbox, a preview): kept out
    /// of the project's protected environments, as they are when it asks.
    pub fn untrusted(&self, project: &str, caller: &Caller) -> Result<Caller> {
        self.project(project)?;
        self.without_protected(project, caller)
    }

    /// [`Secrets::untrusted`] for a project already known to be there.
    fn without_protected(&self, project: &str, caller: &Caller) -> Result<Caller> {
        let protected = self.db.read(|c| Ok::<_, Error>(all(c, project)?.into_iter().filter(|e| e.protected).map(|e| e.slug).collect()))?;
        Ok(caller.without(protected))
    }

    pub fn environment(&self, project: &str, slug: &str, caller: &Caller) -> Result<Environment> {
        caller.need(Action::Read, &Scope::env(project, slug))?;
        self.project(project)?;
        self.db.read(|c| {
            let e = by_slug(c, project, slug)?;
            one(c, e)
        })
    }

    pub fn create_environment(&self, project: &str, new: NewEnvironment, caller: &Caller) -> Result<Environment> {
        names::slug(&new.slug)?;
        caller.need(Action::Write, &Scope::env(project, &new.slug))?;
        let name = new.name.clone().unwrap_or_else(|| title(&new.slug));
        names::env_name(&name)?;
        names::labels(&new.labels)?;
        preview_label(caller, &BTreeMap::new(), &new.labels)?;
        let kind = new.kind.unwrap_or(if new.base.is_some() { Kind::Ephemeral } else { Kind::Standard });
        if kind == Kind::Standard && (new.base.is_some() || new.expires_at.is_some() || new.ttl_minutes.is_some() || !new.secrets.is_empty()) {
            return Err(Error::BadRequest("only an ephemeral environment has a base, an expiry or secrets to create it with".into()));
        }
        if kind == Kind::Ephemeral && new.base.is_none() {
            return Err(Error::BadRequest("an ephemeral environment needs a base environment".into()));
        }
        let dek = self.project(project)?;
        let now = self.db.now_ms()?;
        let expires_at = match (new.expires_at, new.ttl_minutes) {
            (Some(at), _) => Some(at),
            (None, Some(m)) if m > 0 => Some(now + m * 60_000),
            (None, Some(_)) => return Err(Error::BadRequest("ttl_minutes is positive".into())),
            (None, None) => None,
        };
        let path = names::path(new.path.as_deref().unwrap_or("/"))?;
        // An ephemeral environment shows its base's values: whoever makes one must be able to
        // read them. A trusted one reads them for as long as it's there: where the base asks for
        // approved reveals, that's a lasting approval (its `base` record, below), never a look.
        if let Some(b) = &new.base {
            if new.trusted {
                caller.need_ungated(Action::Reveal, &Scope::at(project, b, &path))?;
                caller.need(Action::Admin, &Scope::at(project, b, &path))?;
            } else {
                caller.need(Action::Reveal, &Scope::at(project, b, &path))?;
            }
            self.kept_base(project, b, caller)?;
        }
        if new.trusted && kind != Kind::Ephemeral {
            return Err(Error::BadRequest("trusted is for ephemeral environments (a standard one reads what its readers may)".into()));
        }
        let branched = branches(new.branches)?;
        if !branched.is_empty() && kind != Kind::Ephemeral {
            return Err(Error::BadRequest("branches are an ephemeral environment's (a preview's branched resources)".into()));
        }
        if !branched.is_empty() && !sets_branches(caller) {
            return Err(Error::Forbidden("only roll previews changes an environment's branches".into()));
        }
        let items = crate::write::items(&path, &new.secrets, caller)?;
        self.check_items(project, &new.slug, &items, caller)?;
        self.check_types(project, &items)?;
        let items = self.prepare(project, &new.slug, &items, caller)?;
        // A base or a link the new environment makes spends the caller's lasting approval: whose
        // approvers stand is looked up first, outside the write.
        caller.prime_lasting(project)?;
        let env = self.db.write(|c| {
            let kept = self.still_reached_all(c, project, &new.slug, &items)?;
            free(c, project, &new.slug)?;
            let base_row = match &new.base {
                Some(b) => {
                    let b = by_slug(c, project, b)?;
                    if b.kind != Kind::Standard {
                        return Err(Error::BadRequest("a base is a standard environment".into()));
                    }
                    Some(b)
                }
                None => None,
            };
            let base = base_row.as_ref().map(|b| b.id.clone());
            let position = match kind {
                Kind::Standard => c.query_row("SELECT COALESCE(MAX(position), -1) + 1 FROM environments WHERE project_id = ? AND kind = 'standard'", [project], |r| r.get(0))?,
                Kind::Ephemeral => 1_000_000,
            };
            let mut env = insert(c, project, &new.slug, &name, position, kind, base.as_deref(), &new.labels, expires_at, now)?;
            if new.trusted {
                c.execute("UPDATE environments SET trusted = 1 WHERE id = ?", [&env.id])?;
                env.trusted = true;
            }
            // A new `production` is born at roll secrets' policy, as a new project's is.
            if kind == Kind::Standard
                && new.slug == crate::PRODUCTION
                && let Some(n) = crate::guardrails::read(c)?.born_approvals()
            {
                c.execute("UPDATE environments SET protected = 1, approvals = ? WHERE id = ?", params![n, env.id])?;
                env.protected = true;
                env.approvals = n;
            }
            if !branched.is_empty() {
                c.execute("UPDATE environments SET branches = ? WHERE id = ?", params![json(&branched), env.id])?;
                env.branches = branched.clone();
            }
            audit::record(c, self.keys()?, project, caller, "environment.create", Some(&env.slug), None, &[], &format!("created {} environment {}", kind.as_str(), env.slug), now)?;
            // Trusted on a base that asks for approved reveals: everyone who reads it reads every
            // value of the base, lasting access (a `base`), but roll previews' own, which its
            // rules hold.
            if let Some(b) = base_row.as_ref().filter(|b| env.trusted && crate::gated_links::gated(b))
                && !(roll_previews(caller) && env.labels.contains_key(PREVIEW_LABEL))
            {
                crate::gated_links::make_base(c, self.keys()?, caller, &env, b, now)?;
            }
            if !items.is_empty() {
                crate::write::apply(c, &dek, self.keys()?, &env, &kept, crate::write::Via::Write, "created with the environment", caller, now)?;
            }
            one(c, env)
        });
        match &env {
            Ok(_) => self.settle(&items),
            Err(_) => self.discard(project, &items),
        }
        env
    }

    pub fn update_environment(&self, project: &str, slug: &str, change: EnvChange, caller: &Caller) -> Result<Environment> {
        caller.need(Action::Admin, &Scope::env(project, slug))?;
        let renames = change.slug.as_deref().is_some_and(|s| s != slug);
        let lifecycle = |env: &EnvRow| previews_lifecycle(caller, env, renames, change.expires_at.is_some());
        lifecycle(&self.db.read(|c| by_slug(c, project, slug))?)?;
        if let Some(s) = &change.slug {
            names::slug(s)?;
            caller.need(Action::Admin, &Scope::env(project, s))?;
            caller.keeps_name(project, slug, s)?;
        }
        if let Some(n) = &change.name {
            names::env_name(n)?;
        }
        if let Some(new) = change.slug.as_deref().filter(|s| *s != slug) {
            // Rules name environments by slug, so a rename changes what they reach (D16): a
            // standing admin's own call, of both names, from their session. Its name, expiry and
            // max age stay any admin's.
            let page = format!("/dashboard/projects/{project}/secrets?env={slug}");
            for at in [slug, new] {
                self.decides_for_others(caller, &Scope::env(project, at), &page, "renaming an environment")?;
            }
            // Everything reading it by its slug would read whatever takes the name next, as
            // unprotecting it would let anyone write there.
            caller.need_fresh(project, Some(slug), "renaming an environment")?;
            if change.confirm.as_deref() != Some(new) {
                let mut named = self.named_by(project, slug)?;
                named.extend(self.named_by(project, new)?);
                if !named.is_empty() {
                    const SHOWN: usize = 5;
                    let more = named.len().saturating_sub(SHOWN);
                    named.truncate(SHOWN);
                    if more > 0 {
                        named.push(format!("{more} more"));
                    }
                    return Err(Error::Conflict("confirm_required", format!("{} name {slug} or {new} by its slug, so renaming re-points them: change them first, or confirm with ?confirm={new}", named.join(", "))));
                }
            }
        }
        let dek = self.project(project)?;
        let now = self.db.now_ms()?;
        let env = self.db.write(|c| {
            let mut env = by_slug(c, project, slug)?;
            lifecycle(&env)?;
            if let Some(n) = &change.name {
                c.execute("UPDATE environments SET name = ? WHERE id = ?", [n, &env.id])?;
                env.name = n.clone();
            }
            if let Some(at) = change.expires_at {
                if env.kind != Kind::Ephemeral {
                    return Err(Error::BadRequest("only an ephemeral environment expires".into()));
                }
                c.execute("UPDATE environments SET expires_at = ? WHERE id = ?", params![at, env.id])?;
                env.expires_at = at;
            }
            if let Some(d) = change.max_age_days {
                if d.is_some_and(|d| !(1..=3650).contains(&d)) {
                    return Err(Error::BadRequest("max_age_days is 1–3650".into()));
                }
                c.execute("UPDATE environments SET max_age_days = ? WHERE id = ?", params![d, env.id])?;
                env.max_age_days = d;
            }
            if let Some(new) = change.slug.as_deref().filter(|s| *s != slug) {
                // Under a production floor, `production` stays one, and what becomes it meets it.
                if env.kind == Kind::Standard && slug == crate::PRODUCTION {
                    crate::guardrails::read(c)?.keeps_production()?;
                }
                if env.kind == Kind::Standard && new == crate::PRODUCTION {
                    crate::guardrails::read(c)?.production(env.protected, env.approvals)?;
                }
                free(c, project, new)?;
                c.execute("UPDATE environments SET slug = ? WHERE id = ?", [new, &env.id])?;
                env.slug = new.to_string();
                rewrite_references(c, &dek, self.keys()?, project, slug, new, caller, now)?;
                // Notifications of this environment's events follow it (they name it by its slug,
                // as the events feed does): never quiet, nor told of a new one that takes the name.
                c.execute("UPDATE notifications SET environment = ? WHERE project_id = ? AND environment = ?", [new, project, slug])?;
                audit::record(c, self.keys()?, project, caller, "environment.rename", Some(new), None, &[], &format!("renamed {slug} to {new}"), now)?;
            }
            one(c, env)
        })?;
        // Rules name environments by slug: whoever reached it only by its old name (or reaches no
        // `production`) has their dynamic leases there end now (members.rs).
        if let Some(new) = change.slug.as_deref().filter(|s| *s != slug) {
            self.env_narrowed(project, &env.id, &format!(", it was renamed from {slug} to {new}"));
        }
        Ok(env)
    }

    pub fn order_environments(&self, project: &str, order: &[String], caller: &Caller) -> Result<Vec<Environment>> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let envs: Vec<EnvRow> = all(c, project)?.into_iter().filter(|e| e.kind == Kind::Standard).collect();
            let mut sorted: Vec<&str> = order.iter().map(String::as_str).collect();
            sorted.sort();
            let mut have: Vec<&str> = envs.iter().map(|e| e.slug.as_str()).collect();
            have.sort();
            if sorted != have {
                return Err(Error::BadRequest(format!("order lists every standard environment once: {}", have.join(", "))));
            }
            for (i, slug) in order.iter().enumerate() {
                c.execute("UPDATE environments SET position = ? WHERE project_id = ? AND slug = ?", params![i as i64, project, slug])?;
            }
            audit::record(c, self.keys()?, project, caller, "environment.order", None, None, &[], &order.join(" → "), now)?;
            let rows = all(c, project)?;
            view(c, rows)
        })
    }

    pub fn set_policy(&self, project: &str, slug: &str, p: Policy, caller: &Caller) -> Result<Environment> {
        self.set_policy_as(project, slug, p, true, caller)
    }

    /// [`Secrets::set_policy`], its approvers checked ([`Secrets::check_approvers`]); a restore
    /// (`checked: false`) keeps an archive's as they were (one who isn't a member here never
    /// approves, and is never mailed).
    pub(crate) fn set_policy_as(&self, project: &str, slug: &str, p: Policy, checked: bool, caller: &Caller) -> Result<Environment> {
        caller.need(Action::Admin, &Scope::env(project, slug))?;
        self.decides_for_others(caller, &Scope::env(project, slug), &format!("/dashboard/projects/{project}/secrets?env={slug}"), "changing who must approve an environment's changes")?;
        let approvals = p.approvals.unwrap_or(if p.protected { 1 } else { 0 });
        if !(0..=10).contains(&approvals) {
            return Err(Error::BadRequest("approvals is 0–10".into()));
        }
        let approvers = p.approvers.unwrap_or_default();
        if checked {
            self.check_approvers(project, &Scope::env(project, slug), &approvers)?;
        } else if approvers.len() > 50 || approvers.iter().any(|a| a.is_empty() || a.len() > 200) {
            return Err(Error::BadRequest("at most 50 approvers, each a principal".into()));
        }
        // Loosening a protection that asks for step-up asks for it too: a stale cookie can't turn
        // it off and then reveal.
        if !p.protected || p.step_up == Some(false) {
            caller.need_fresh(project, Some(slug), "unprotecting an environment or turning its step-up off")?;
        }
        let ttl = p.approval_ttl_days.map(crate::folder_policy::approval_ttl).transpose()?;
        let bypass = p.bypass.map(|b| b.map(bypass_list).transpose()).transpose()?;
        if let Some(Some(u)) = &p.notify_url {
            self.deliver.as_ref().ok_or_else(|| Error::BadRequest("notifications aren't on this server".into()))?.check(u)?;
        }
        let dek = self.project(project)?;
        let now = self.db.now_ms()?;
        // Whether the URL may hear a decoy was used: set by someone who sees decoys.
        let session = self.sees_decoys(project, caller);
        // Who hears at once that approved reveals ended: the environment's approvers.
        let st = self.standing(project, slug, None);
        // A backup schedule a person set up seals every value to a key they chose: turning
        // approved reveals on pauses it, until it's set up again with a lasting approval.
        let person_schedule: Option<String> = match p.reveal_approval == Some(true) && p.protected {
            true => match self.db.read(|c| c.query_row("SELECT created_by FROM backup_schedules WHERE project_id = ? AND paused_at IS NULL", [project], |r| r.get::<_, String>(0)).optional())? {
                Some(by) if matches!(self.maker(&by)?, crate::caller::Origin::Person(_)) => Some(by),
                _ => None,
            },
            false => None,
        };
        for (field, days) in [("lasting_days", p.lasting_days), ("unused_after_days", p.unused_after_days)] {
            if let Some(Some(d)) = days
                && !(1..=crate::lasting::DAYS_MAX).contains(&d)
            {
                return Err(Error::BadRequest(format!("{field} is 1–{} days", crate::lasting::DAYS_MAX)));
            }
        }
        // Whether each maker of what reads it reads as a person (roll access's answer, looked up
        // outside the write), for each row to get an end where lasting approvals start ending: the
        // write reads every row itself and asks again for a maker made meanwhile.
        let mut makers = match p.protected && (matches!(p.lasting_days, Some(Some(_))) || p.reveal_approval == Some(true)) {
            true => self.lasting_makers(&self.db.read(|c| by_slug(c, project, slug))?, &dek)?,
            false => std::collections::HashMap::new(),
        };
        let mut tries = 0;
        let (out, narrowed) = loop {
            let unknown = std::cell::RefCell::new(Vec::new());
            let wrote = self.db.write(|c| {
                let env = by_slug(c, project, slug)?;
                match &p.notify_url {
                    Some(Some(u)) => {
                        let sealed = dek.seal(&crate::notices::notify_aad(project, &env.id), &crate::Value::new(u.trim()));
                        let host = crate::names::url_host(u);
                        c.execute("UPDATE environments SET notify_url = ?, notify_host = ?, notify_set_by_session = ?, notify_by = ? WHERE id = ?", params![sealed, host, session as i64, caller.made_by().to_string(), env.id])?;
                    }
                    Some(None) => {
                        c.execute("UPDATE environments SET notify_url = NULL, notify_host = NULL, notify_set_by_session = NULL, notify_by = NULL WHERE id = ?", [&env.id])?;
                    }
                    None => {}
                }
                if env.kind == Kind::Ephemeral && p.protected {
                    return Err(Error::BadRequest("an ephemeral environment can't be protected".into()));
                }
                let floors = crate::guardrails::read(c)?;
                if slug == crate::PRODUCTION && env.kind == Kind::Standard {
                    floors.production(p.protected, approvals)?;
                }
                // Absent keeps what it is.
                let ttl = ttl.unwrap_or(env.approval_ttl_days);
                let bypass = bypass.clone().unwrap_or_else(|| env.bypass.clone());
                // Step-up is part of the protection: unprotecting ends it, and only a protected
                // environment takes it. Turning it off where the policy asks for it is refused.
                if p.step_up == Some(true) && !p.protected {
                    return Err(Error::BadRequest("step_up is a protected environment's: protect it too (\"protected\": true)".into()));
                }
                if p.protected && p.step_up == Some(false) {
                    floors.step_up(false)?;
                }
                let step_up = p.protected && p.step_up.unwrap_or(env.step_up);
                // Approved reveals are part of the protection too.
                if p.reveal_approval == Some(true) && !p.protected {
                    return Err(Error::BadRequest("reveal_approval is a protected environment's: protect it too (\"protected\": true)".into()));
                }
                let reveal_approval = p.protected && p.reveal_approval.unwrap_or(env.reveal_approval);
                if matches!(p.lasting_days, Some(Some(_))) && !reveal_approval {
                    return Err(Error::BadRequest("lasting_days is an environment's that asks for approved reveals: turn reveal_approval on too".into()));
                }
                // Ending approved reveals ends this too.
                let lasting_days = if reveal_approval { p.lasting_days.unwrap_or(env.lasting_days) } else { None };
                let unused_after_days = p.unused_after_days.unwrap_or(env.unused_after_days);
                // Ending approved reveals (turned off, or unprotected while on) asks a recent sign-in
                // wherever it is, step-up or not, and its approvers are mailed at once.
                let ended = env.protected && env.reveal_approval && !reveal_approval;
                if ended {
                    caller.need_fresh_at(if p.protected { "turning approved reveals off" } else { "unprotecting an environment that asks for approved reveals" }, &format!("in {slug}"))?;
                    let gates = crate::folder_policy::gates(c, &env, &["/"])?;
                    let who = caller.did().to_string();
                    let notice = crate::reveal_requests::notice_id(if p.protected { "off" } else { "unprotected" }, &who);
                    crate::requests::queue_mails(c, &env, &notice, 0, &crate::requests::mailed(&gates, &who, &st), now)?;
                }
                c.execute(
                    "UPDATE environments SET protected = ?, approvals = ?, approvers = ?, approval_ttl_days = ?, bypass = ?, step_up = ?, reveal_approval = ?, lasting_days = ?, unused_after_days = ? WHERE id = ?",
                    params![p.protected as i64, approvals, json(&approvers), ttl, bypass.as_ref().map(json), step_up as i64, reveal_approval as i64, lasting_days, unused_after_days, env.id],
                )?;
                let mut summary = if p.protected { format!("protected, {approvals} approval{}", if approvals == 1 { "" } else { "s" }) } else { "unprotected".into() };
                if step_up != env.step_up {
                    summary.push_str(if step_up { ", step-up on" } else { ", step-up off" });
                } else if step_up {
                    summary.push_str(", step-up");
                }
                if reveal_approval != env.reveal_approval {
                    summary.push_str(if reveal_approval { ", reveal approval on" } else { ", reveal approval off" });
                    // Turning it on revokes nothing: what reads here as its maker keeps running.
                    if reveal_approval {
                        // References and imports into it from the project's other environments keep
                        // resolving: recorded as made before it (gated_links.rs).
                        crate::gated_links::record_before(c, Some(&dek), &env, now)?;
                        let n = lasting_registrations(c, &env)?;
                        summary.push_str(&format!(" ({n} registration{} made before it keep running", if n == 1 { "" } else { "s" }));
                        if let Some(by) = &person_schedule {
                            let why = format!("{slug} asks for approved reveals now, and these backups seal its values to a key {by} chose: set them up again (PUT …/backup/schedule), which asks for a lasting approval in each environment that asks");
                            if c.execute("UPDATE backup_schedules SET paused_at = ?, paused_why = ? WHERE project_id = ? AND created_by = ? AND paused_at IS NULL", params![now, why, project, by])? > 0 {
                                summary.push_str("; the backup schedule is paused");
                            }
                        }
                        summary.push(')');
                    }
                } else if reveal_approval {
                    summary.push_str(", reveal approval");
                }
                // Lasting approvals that end (lasting.rs): turned on, nothing recorded here is cut off
                // at once; each row gets the full term from now.
                let had = env.lasting_days.filter(|_| env.protected && env.reveal_approval);
                if lasting_days != had {
                    match lasting_days {
                        Some(d) => {
                            let n = match self.give_ends(c, &env, &dek, &makers, now, d)? {
                                Ok(n) => n,
                                Err(missing) => {
                                    *unknown.borrow_mut() = missing;
                                    return Err(Error::Conflict("retry", format!("something was made in {slug} while its lasting approvals were given ends: try again")));
                                }
                            };
                            let s = |n: i64| if n == 1 { "" } else { "s" };
                            let term = d * crate::lasting::DAY_MS;
                            summary.push_str(&format!(
                                ", lasting approvals end after {d} day{} ({n} registration{} here given an end between {} and {})",
                                s(d),
                                s(n),
                                crate::deleted::utc(now + term - term / 5),
                                crate::deleted::utc(now + term)
                            ));
                        }
                        None => {
                            crate::lasting::clear_ends(c, &env.id)?;
                            summary.push_str(", lasting approvals no longer end");
                        }
                    }
                }
                if unused_after_days != env.unused_after_days {
                    summary.push_str(&format!(", lasting access unused after {} days", unused_after_days.unwrap_or(crate::lasting::UNUSED_AFTER_DAYS)));
                }
                // Health's `production_unprotected`, as it starts; otherwise who may change what moved.
                let event = if slug == crate::PRODUCTION && env.protected && !p.protected {
                    Some(crate::events::Event::new(crate::events::Kind::ProductionUnprotected, serde_json::json!({})))
                } else if (env.protected, env.approvals, &env.approvers, env.approval_ttl_days, &env.bypass, env.step_up, env.reveal_approval) != (p.protected, approvals, &approvers, ttl, &bypass, step_up, reveal_approval) {
                    Some(crate::events::Event::new(crate::events::Kind::AccessChanged, serde_json::json!({ "what": "environment", "protected": p.protected, "approvals": approvals })))
                } else {
                    None
                };
                match event {
                    Some(event) => audit::record_event(c, self.keys()?, project, caller, "environment.policy", Some(slug), None, &[], &summary, now, event)?,
                    None => audit::record(c, self.keys()?, project, caller, "environment.policy", Some(slug), None, &[], &summary, now)?,
                }
                // Protecting it takes it from every rule that reaches only unprotected environments
                // (a developer's by default).
                let narrowed = (p.protected && !env.protected).then(|| env.id.clone());
                let env = by_id(c, &env.id)?;
                Ok((one(c, env)?, narrowed))
            });
            let unknown = unknown.take();
            if unknown.is_empty() || tries == 3 {
                break wrote?;
            }
            for by in unknown {
                let person = self.reads_as_person(&by)?;
                makers.insert(by, person);
            }
            tries += 1;
        };
        // Their dynamic leases there end now, not when they expire (members.rs).
        if let Some(id) = narrowed {
            self.env_narrowed(project, &id, ", it was protected");
        }
        Ok(out)
    }

    /// Delete an environment. An ephemeral one goes at once, with everything in it (its leases
    /// revoked first). A standard one is kept for the recovery window (deleted_envs.rs): asked to
    /// confirm with `?confirm=<slug>` when it's protected or anything reads it (a key, a folder, a
    /// service, a sandbox, a sync, an identity or a token: the 409 names what breaks), and, where
    /// its policy or a folder policy in it asks for approvals, opened as a change request.
    pub fn delete_environment(&self, project: &str, slug: &str, confirm: Option<&str>, caller: &Caller) -> Result<crate::deleted_envs::Deletion> {
        caller.need(Action::Delete, &Scope::env(project, slug))?;
        caller.need_fresh(project, Some(slug), "deleting an environment")?;
        let dek = self.project(project)?;
        let env = self.db.read(|c| by_slug(c, project, slug))?;
        if env.kind == Kind::Ephemeral {
            self.drop_ephemeral(project, &env, &format!("deleted ephemeral environment {slug}"), caller)?;
            return Ok(crate::deleted_envs::Deletion::Erased);
        }
        self.db.read(|c| deletable(c, project, &env))?;
        let breaks = self.env_breaks(&env, &dek, caller)?;
        if (env.protected || !breaks.is_empty()) && confirm != Some(slug) {
            return Err(Error::Conflict("confirm_required", crate::deleted_envs::refusal(&env, &breaks, self.window_days())));
        }
        // A folder policy's approvers decide its keys' delete, as a key's delete or a folder's
        // would: the environment's delete is a request whose gates are its folder policies too.
        let folders_gated = |c: &Conn<'_>| -> Result<bool> { Ok(!crate::folder_policy::all(c, &env.id)?.is_empty()) };
        if env.needs_request() || self.db.read(folders_gated)? {
            return Ok(crate::deleted_envs::Deletion::Requested(Box::new(self.request_env_delete(project, &env, caller)?)));
        }
        // Checked again in the delete's transaction: a policy set meanwhile counts.
        self.forget_environment(project, &env, caller, &|c| {
            if by_id(c, &env.id)?.needs_request() || folders_gated(c)? {
                return Err(Error::Conflict("approval_required", format!("{slug} has a change policy now: deleting it opens a change request, try again")));
            }
            Ok(())
        })
    }

    /// An ephemeral environment and everything in it, at once (its leases revoked first).
    pub(crate) fn drop_ephemeral(&self, project: &str, e: &EnvRow, summary: &str, caller: &Caller) -> Result<()> {
        self.revoke_leases_where("env_id = ?", &e.id);
        let managed = self.managed_where("env_id = ?", &e.id);
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            drop_env(c, e)?;
            audit::record(c, self.keys()?, project, caller, "environment.delete", Some(&e.slug), None, &[], summary, now)
        })?;
        self.revoke_gone(project, managed);
        Ok(())
    }

    /// Delete every ephemeral environment with label `k=v`. Returns their slugs.
    pub fn delete_by_label(&self, project: &str, label: &str, caller: &Caller) -> Result<Vec<String>> {
        let (k, v) = label.split_once('=').ok_or_else(|| Error::BadRequest("label is key=value".into()))?;
        caller.need(Action::Read, &Scope::project(project))?;
        self.project(project)?;
        let doomed: Vec<EnvRow> = self.db.read(|c| Ok::<_, Error>(all(c, project)?.into_iter().filter(|e| e.kind == Kind::Ephemeral && e.labels.get(k).is_some_and(|x| x == v)).collect()))?;
        for e in &doomed {
            caller.need(Action::Delete, &Scope::env(project, &e.slug))?;
        }
        let mut deleted = vec![];
        for e in doomed {
            self.drop_ephemeral(project, &e, &format!("deleted ephemeral environment {} ({k}={v})", e.slug), caller)?;
            deleted.push(e.slug);
        }
        Ok(deleted)
    }

    pub fn folders(&self, project: &str, slug: &str, path: &str, caller: &Caller) -> Result<Vec<Folder>> {
        let path = names::path(path)?;
        caller.need(Action::Read, &Scope::at(project, slug, &path))?;
        self.project(project)?;
        self.db.read(|c| {
            let env = by_slug(c, project, slug)?;
            let all_paths = c.query("SELECT path FROM folders WHERE env_id = ?", [&env.id], |r| r.get::<_, String>(0))?;
            let counts: HashMap<String, i64> =
                c.query("SELECT path, COUNT(*) FROM secrets WHERE env_id = ? AND owner = '' GROUP BY path", [&env.id], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect();
            let mut out: Vec<Folder> = all_paths
                .iter()
                .filter(|p| p.as_str() != path && names::parents(p).last().map(String::as_str) == Some(path.as_str()))
                .map(|p| Folder {
                    path: p.clone(),
                    name: p.rsplit('/').next().unwrap_or_default().to_string(),
                    secrets: counts.get(p).copied().unwrap_or(0),
                    folders: all_paths.iter().filter(|q| names::parents(q).last() == Some(p)).count() as i64,
                })
                .filter(|f| caller.allows(Action::Read, &Scope::at(project, slug, &f.path)))
                .collect();
            out.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(out)
        })
    }

    pub fn create_folder(&self, project: &str, slug: &str, path: &str, caller: &Caller) -> Result<Folder> {
        let path = names::path(path)?;
        if path == "/" {
            return Err(Error::BadRequest("/ always exists".into()));
        }
        caller.need(Action::Write, &Scope::at(project, slug, &path))?;
        self.project(project)?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let env = by_slug(c, project, slug)?;
            if c.query_row("SELECT 1 FROM folders WHERE env_id = ? AND path = ?", [&env.id, &path], |_| Ok(())).optional()?.is_some() {
                return Err(Error::Conflict("conflict", format!("{path} exists")));
            }
            ensure_folders(c, &env.id, &path, now)?;
            audit::record(c, self.keys()?, project, caller, "folder.create", Some(slug), Some(&path), &[], &format!("created {path}"), now)?;
            Ok(Folder { name: path.rsplit('/').next().unwrap_or_default().into(), path: path.clone(), secrets: 0, folders: 0 })
        })
    }

    /// Delete a folder and what's under it, as one change. `retire_now`: every key's, as
    /// [`crate::Op::Delete`]'s (the folder's keys all go, so a credential only they hold ends).
    pub fn delete_folder(&self, project: &str, slug: &str, path: &str, retire_now: bool, caller: &Caller) -> Result<Option<crate::write::Change>> {
        let path = names::path(path)?;
        if path == "/" {
            return Err(Error::BadRequest("/ can't be deleted".into()));
        }
        caller.need(Action::Delete, &Scope::at(project, slug, &path))?;
        let dek = self.project(project)?;
        let now = self.db.now_ms()?;
        let mut deleted: Vec<Item> = vec![];
        let change = self.db.write(|c| {
            deleted.clear();
            let env = by_slug(c, project, slug)?;
            if env.needs_request() {
                return Err(Error::Conflict("approval_required", format!("{slug} is protected: deleting a folder needs a change request")));
            }
            // A folder with a change policy, or one holding one, goes only through change requests.
            if let Some(p) = crate::folder_policy::all(c, &env.id)?.into_iter().find(|p| names::under(&p.path, &path) || names::under(&path, &p.path)) {
                return Err(Error::Conflict("approval_required", format!("changes to {} in {slug} need approval: delete its keys through a change request", p.path)));
            }
            let under = |p: &str| names::under(p, &path);
            let rows = c.query("SELECT path, key, owner FROM secrets WHERE env_id = ?", [&env.id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
            let items: Vec<Item> =
                rows.into_iter().filter(|(p, _, _)| under(p)).map(|(path, key, owner)| Item { path, key, owner, action: ItemAction::Delete { retire_now } }).collect();
            let folders = c.query("SELECT path FROM folders WHERE env_id = ?", [&env.id], |r| r.get::<_, String>(0))?;
            if !folders.contains(&path) {
                return Err(Error::NotFound(format!("no folder {path}")));
            }
            // Other people's personal values go with it, but the answer counts only what the caller
            // may see, as the change view does.
            let theirs = items.iter().filter(|i| !i.owner.is_empty() && Some(i.owner.as_str()) != caller.owner()).count() as i64;
            let change = if items.is_empty() {
                None
            } else {
                crate::write::without_theirs(crate::write::apply(c, &dek, self.keys()?, &env, &items, crate::write::Via::Write, &format!("deleted folder {path}"), caller, now)?.0, theirs)
            };
            for f in folders.iter().filter(|f| under(f)) {
                c.execute("DELETE FROM folders WHERE env_id = ? AND path = ?", [&env.id, f])?;
                c.execute("DELETE FROM imports WHERE env_id = ? AND path = ?", [&env.id, f])?;
                c.execute("DELETE FROM exports WHERE env_id = ? AND path = ?", [&env.id, f])?;
            }
            crate::gated_links::drop_folder(c, &env.id, &path)?;
            // Its syncs stop rather than mirror an empty folder: the next push would delete at the
            // target every name they pushed (a service's folder going with the service, say).
            // What they pushed stays there; resuming one mirrors the folder as it is then.
            let syncs: Vec<(String, String)> = c.query("SELECT id, path FROM syncs WHERE env_id = ? AND paused_at IS NULL", [&env.id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            for (id, p) in syncs.iter().filter(|(_, p)| under(p)) {
                let why = format!("its folder {p} was deleted: what it pushed stays at the target. Resuming it pushes the folder as it is then (removing at the target what's gone); or delete the sync");
                c.execute("UPDATE syncs SET paused_at = ?, paused_why = ? WHERE id = ?", params![now, why, id])?;
            }
            audit::record(c, self.keys()?, project, caller, "folder.delete", Some(slug), Some(&path), &[], &format!("deleted {path}"), now)?;
            deleted = items;
            Ok(change)
        })?;
        self.revoke_retired_now(project, slug, &deleted);
        Ok(change)
    }

    /// Deletes `path` in every environment of `project` as `by` would now (the maker's rights,
    /// checked on this call, never cached): roll apps' purge of a service's `/services/<id>`.
    /// Each environment holding it goes through [`Secrets::delete_folder`], so its checks
    /// (folder policies, protected environments), its change, its audit entry (as `by`, roll
    /// acting for them as `why`) and its pausing of the syncs on or under it are the route's. An
    /// environment where `by` may not delete it, or where it needs a change request, keeps it,
    /// and the answer says which and why (never a value).
    /// `retire_now`: [`Secrets::delete_folder`]'s, in each environment.
    pub fn delete_folder_as_maker(&self, project: &str, path: &str, by: &str, why: &str, retire_now: bool) -> Result<FolderDeleted> {
        let path = names::path(path)?;
        let slugs: Vec<String> = self.db.read(|c| {
            c.query(
                "SELECT e.slug FROM folders f JOIN environments e ON e.id = f.env_id WHERE e.project_id = ? AND f.path = ? AND e.forgotten_at IS NULL ORDER BY e.position, e.slug",
                [project, path.as_str()],
                |r| r.get::<_, String>(0),
            )
        })?;
        let mut out = FolderDeleted::default();
        if slugs.is_empty() {
            return Ok(out);
        }
        let caller = match self.maker_caller(by, why) {
            Ok(c) => Ok(c),
            Err(Error::Forbidden(w)) => Err(Kept::Forbidden(w)),
            Err(e) => return Err(e),
        };
        for environment in slugs {
            let kept = match &caller {
                Err(k) => k.clone(),
                Ok(c) => match self.delete_folder(project, &environment, &path, retire_now, c) {
                    Ok(_) => {
                        out.deleted.push(environment);
                        continue;
                    }
                    // Gone meanwhile (the folder, its environment or its project).
                    Err(Error::NotFound(_)) => continue,
                    Err(Error::Forbidden(w)) => Kept::Forbidden(w),
                    Err(Error::Conflict("approval_required", w)) => Kept::NeedsApproval(w),
                    Err(e) => return Err(e),
                },
            };
            out.kept.push(FolderKept { environment, kept });
        }
        Ok(out)
    }

    /// Deletes `keys` (shared values only) from `path` in `env` of `project` as `by` would now
    /// (the maker's rights, checked on this call, never cached): roll apps taking a moved
    /// service's link keys out of the project it left, as the person who offered the move, while
    /// the rest of its folder (another owner's variables moved there) stays. One write through
    /// [`Secrets::batch`], so its checks (rights key by key, protected environments, folder
    /// policies), its change and its audit entry (as `by`, roll acting for them as `why`) are the
    /// route's. Keys that aren't there any more are skipped, so a retry is safe. `Ok(n)`: how many
    /// went (0: none was there, or the environment or project is gone). `Err(kept)`: none went,
    /// and why, in roll secrets' words (never a value). `retire_now`: [`Op::Delete`]'s.
    /// No `Workspace::trusts` check: it acts for nothing, only as `by` at their rights now (after a
    /// transfer the project no longer stands for the service, which is the case it exists for). So
    /// the caller picks only keys that are still its own to pick (roll apps: the folder's own
    /// `no-inherit` keys still linked to the resource it recorded), never names alone: a key someone
    /// made since under the same name isn't the maker's choice to delete.
    #[allow(clippy::too_many_arguments)]
    pub fn delete_keys_as_maker(&self, project: &str, env: &str, path: &str, keys: &[String], by: &str, why: &str, retire_now: bool) -> Result<std::result::Result<usize, Kept>> {
        let path = names::path(path)?;
        let caller = match self.maker_caller(by, why) {
            Ok(c) => c,
            Err(Error::Forbidden(w)) => return Ok(Err(Kept::Forbidden(w))),
            Err(e) => return Err(e),
        };
        // A key deleted meanwhile fails the write (`NotFound`): look again, a few times.
        for _ in 0..3 {
            let there: Vec<String> = match self.db.read(|c| -> Result<Vec<String>> {
                let e = by_slug(c, project, env)?;
                Ok(c.query("SELECT key FROM secrets WHERE env_id = ? AND path = ? AND owner = ''", [&e.id, &path], |r| r.get::<_, String>(0))?)
            }) {
                Ok(t) => t,
                Err(Error::NotFound(_)) => return Ok(Ok(0)),
                Err(e) => return Err(e),
            };
            let gone: Vec<&String> = keys.iter().filter(|k| there.contains(k)).collect();
            if gone.is_empty() {
                return Ok(Ok(0));
            }
            let batch = crate::write::Batch {
                path: Some(path.clone()),
                message: Some(why.chars().take(names::MESSAGE_MAX).collect()),
                ops: gone.iter().map(|k| crate::write::Op::Delete { key: (*k).clone(), kind: None, path: None, if_version: None, retire_now }).collect(),
                if_seq: None,
                confirm: None,
            };
            match self.batch(project, env, batch, &caller) {
                Ok(_) => return Ok(Ok(gone.len())),
                Err(Error::NotFound(_)) => continue,
                Err(Error::Forbidden(w)) => return Ok(Err(Kept::Forbidden(w))),
                Err(Error::Conflict("approval_required", w)) => return Ok(Err(Kept::NeedsApproval(w))),
                Err(e) => return Err(e),
            }
        }
        Err(Error::Conflict("conflict", format!("{env}:{path}'s keys kept changing while roll deleted {why}'s: try again")))
    }

    pub fn imports(&self, project: &str, slug: &str, path: &str, caller: &Caller) -> Result<Vec<Import>> {
        let path = names::path(path)?;
        caller.need(Action::Read, &Scope::at(project, slug, &path))?;
        self.project(project)?;
        self.db.read(|c| {
            let env = by_slug(c, project, slug)?;
            imports_of(c, &env.id, &path)
        })
    }

    pub fn set_imports(&self, project: &str, slug: &str, path: &str, list: Vec<Import>, caller: &Caller) -> Result<Vec<Import>> {
        let path = names::path(path)?;
        caller.need(Action::Write, &Scope::at(project, slug, &path))?;
        if list.len() > 20 {
            return Err(Error::BadRequest("at most 20 imports per folder".into()));
        }
        let mut list = list;
        for i in &mut list {
            i.path = names::path(&i.path)?;
            if i.project.as_deref() == Some(project) {
                i.project = None;
            }
            match &i.project {
                // Another project's folder: shared with this one by its admin (checked in the
                // write), and taken in by an admin here, since every reader of the folder reads it.
                Some(p) => {
                    caller.need(Action::Admin, &Scope::at(project, slug, &path))?;
                    caller.kept(Action::Reveal, &Scope::at(p, &i.environment, &i.path))?;
                }
                // Reveal there, never using a look approval: an import into an environment that
                // asks for approved reveals is lasting access, asked in the write
                // (gated_links.rs).
                None => {
                    caller.need_ungated(Action::Reveal, &Scope::at(project, &i.environment, &i.path))?;
                    self.kept_values(project, &i.environment, &i.path, None, caller)?;
                }
            }
            if i.project.is_none() && i.environment == slug && i.path == path {
                return Err(Error::BadRequest("a folder can't import itself".into()));
            }
        }
        self.project(project)?;
        let now = self.db.now_ms()?;
        // On a protected environment, or in a folder with a change policy, imports change what it
        // resolves to without a change request: a standing admin's decision from their own session,
        // like its policy (D16: never an elevation, a token or a call through roll MCP), bound to
        // them (`created_by`, `Secrets::dead`), so it ends when they may no longer decide it.
        // Checked again in the write, so a policy added meanwhile counts.
        let guarded = |c: &Conn<'_>, env: &EnvRow| -> Result<bool> { Ok(env.protected || !crate::folder_policy::covering(c, &env.id, &[path.as_str()])?.is_empty()) };
        let decided = match self.db.read(|c| guarded(c, &by_slug(c, project, slug)?))? {
            true => {
                let what = format!("changing what {slug}:{path} imports (it changes what a protected folder resolves to without approval)");
                self.decides_for_others(caller, &Scope::at(project, slug, &path), &format!("/dashboard/projects/{project}/secrets?env={slug}"), &what)?;
                Some(self.maker_of(caller)?)
            }
            false => None,
        };
        // A link or a base the write makes spends the caller's lasting approval: whose approvers
        // stand is looked up first, outside the write.
        caller.prime_lasting(project)?;
        let dead = self.dead_exports("x.to_project = ?", project)?;
        self.db.write(|c| {
            let env = by_slug(c, project, slug)?;
            if decided.is_none() && guarded(c, &env)? {
                return Err(Error::Conflict("conflict", format!("{slug}:{path} was protected meanwhile: its imports are a standing admin's to set, from their session")));
            }
            // What the folder imports is what it resolves to, as a write of its values is.
            caller.need_fresh_write(c, &env, "changing what a folder imports")?;
            c.execute("DELETE FROM imports WHERE env_id = ? AND path = ?", [&env.id, &path])?;
            let mut own: Vec<(EnvRow, String)> = vec![];
            for (n, i) in list.iter().enumerate() {
                // Another project's environment that's missing and one that isn't shared answer
                // alike: no probing its slugs.
                let not_shared = |p: &str| Error::Forbidden(format!("{p} doesn't share {}:{} with this project", i.environment, i.path));
                let from = match &i.project {
                    None => by_slug(c, project, &i.environment)?,
                    Some(p) => match by_slug(c, p, &i.environment) {
                        Ok(f) if crate::exports::exported(c, &f.id, &i.path, project, &dead)? => f,
                        _ => return Err(not_shared(p)),
                    },
                };
                c.execute(
                    "INSERT INTO imports (env_id, path, position, from_env_id, from_path, created_by) VALUES (?, ?, ?, ?, ?, ?)",
                    params![env.id, path, n as i64, from.id, i.path, decided],
                )?;
                if i.project.is_none() {
                    own.push((from, i.path.clone()));
                }
            }
            // Each import from an environment that asks for approved reveals is lasting access:
            // a new one needs a lasting approval for exactly it, and is recorded.
            crate::gated_links::follow_imports(c, self.keys()?, caller, &env, &path, &own, now)?;
            ensure_folders(c, &env.id, &path, now)?;
            let summary = list.iter().map(|i| format!("{}{}:{}", i.project.as_ref().map(|p| format!("{p}/")).unwrap_or_default(), i.environment, i.path)).collect::<Vec<_>>().join(", ");
            audit::record(c, self.keys()?, project, caller, "imports.set", Some(slug), Some(&path), &[], &format!("imports: {}", if summary.is_empty() { "none" } else { &summary }), now)?;
            imports_of(c, &env.id, &path)
        })
    }
}

pub(crate) fn imports_of(c: &Conn<'_>, env_id: &str, path: &str) -> Result<Vec<Import>> {
    Ok(c.query(
        "SELECT e.slug, i.from_path, CASE WHEN e.project_id = me.project_id THEN NULL ELSE e.project_id END FROM imports i
         JOIN environments e ON e.id = i.from_env_id JOIN environments me ON me.id = i.env_id WHERE i.env_id = ? AND i.path = ? ORDER BY i.position",
        [env_id, path],
        |r| Ok(Import { environment: r.get(0)?, path: r.get(1)?, project: r.get(2)? }),
    )?)
}

/// `path` and its parents exist as folders.
pub(crate) fn ensure_folders(c: &Conn<'_>, env_id: &str, path: &str, now: i64) -> Result<()> {
    for p in names::parents(path).iter().map(String::as_str).chain([path]) {
        c.execute("INSERT INTO folders (env_id, path, created_at) VALUES (?, ?, ?) ON CONFLICT (env_id, path) DO NOTHING", params![env_id, p, now])?;
    }
    Ok(())
}

/// Whether a standard environment may go: not the project's last, and no ephemeral environment
/// based on it.
pub(crate) fn deletable(c: &Conn<'_>, project: &str, env: &EnvRow) -> Result<()> {
    let standard: i64 = c.query_row("SELECT COUNT(*) FROM environments WHERE project_id = ? AND kind = 'standard' AND forgotten_at IS NULL", [project], |r| r.get(0))?;
    if standard <= 1 {
        return Err(Error::Conflict("last_environment", "a project keeps at least one environment".into()));
    }
    let dependants: i64 = c.query_row("SELECT COUNT(*) FROM environments WHERE base_id = ? AND forgotten_at IS NULL", [&env.id], |r| r.get(0))?;
    if dependants > 0 {
        return Err(Error::Conflict("conflict", format!("{dependants} ephemeral environment(s) are based on {}: delete them first", env.slug)));
    }
    if env.kind == Kind::Standard && env.slug == crate::PRODUCTION {
        crate::guardrails::read(c)?.keeps_production()?;
    }
    Ok(())
}

/// Every row of an environment (an ephemeral one's delete, a standard one's purge). Its decoys
/// stay: they end, and their tokens are revoked, once their keys are gone (decoys.rs).
pub(crate) fn drop_env(c: &Conn<'_>, env: &EnvRow) -> Result<()> {
    // Its keys' hosts and its placeholders (a preview's, torn down with it) end with it, and so
    // do their consumers' CAs naming those hosts, at their next ask.
    c.execute(&format!("{}env_id = ?)", crate::intercept::RECHECK_HOLDERS), [&env.id])?;
    c.execute("DELETE FROM key_hosts WHERE secret_id IN (SELECT id FROM secrets WHERE env_id = ?)", [&env.id])?;
    c.execute("DELETE FROM totp_checks WHERE secret_id IN (SELECT id FROM secrets WHERE env_id = ?)", [&env.id])?;
    for t in ["secrets", "versions", "requests", "leases", "folders", "imports", "exports", "folder_policies", "placeholders", "freezes", "syncs", "notices", "read_bursts", "shares", "value_requests", "lasting_approvals", "preview_reads", "lasting_uses"] {
        c.execute(&format!("DELETE FROM {t} WHERE env_id = ?"), [&env.id])?;
    }
    c.execute("DELETE FROM imports WHERE from_env_id = ?", [&env.id])?;
    crate::gated_links::drop_env(c, &env.id)?;
    c.execute("DELETE FROM changes WHERE env_id = ?", [&env.id])?;
    c.execute("DELETE FROM environments WHERE id = ?", [&env.id])?;
    Ok(())
}

/// After a rename from `from` to `to`: every value in the project that references `from` points
/// at `to`, as one change per environment that had one.
#[allow(clippy::too_many_arguments)]
fn rewrite_references(c: &Conn<'_>, dek: &crate::crypto::Dek, mac: &crate::Keyring, project: &str, from: &str, to: &str, caller: &Caller, now: i64) -> Result<()> {
    let rows = c.query(
        "SELECT id, env_id, path, key, owner, version, value FROM secrets WHERE project_id = ? AND value IS NOT NULL",
        [project],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, i64>(5)?, r.get::<_, Vec<u8>>(6)?)),
    )?;
    let mut by_env: BTreeMap<String, Vec<Item>> = BTreeMap::new();
    for (id, env_id, path, key, owner, version, ct) in rows {
        let v = dek.open(&crate::crypto::value_aad(project, &id, version), &ct)?;
        if let Some(new) = refs::rename_env(v.expose(), from, to) {
            by_env.entry(env_id).or_default().push(Item { path, key, owner, action: ItemAction::set_value(crate::Value::new(new)) });
        }
    }
    for (env_id, items) in by_env {
        let env = by_id(c, &env_id)?;
        crate::write::apply(c, dek, mac, &env, &items, crate::write::Via::Rename, &format!("references to {from} now point at {to}"), caller, now)?;
    }
    Ok(())
}

/// `development` → `Development`, `eu-prod` → `Eu prod`.
fn title(slug: &str) -> String {
    let s = slug.replace('-', " ");
    let mut cs = s.chars();
    cs.next().map(|f| f.to_uppercase().collect::<String>() + cs.as_str()).unwrap_or_default()
}

/// What reads `env` as its maker and was registered before approved reveals were turned on there
/// (they keep running, but a person's backup schedule, which pauses; docs/secrets.md, "Approved
/// reveals"): its syncs, the workload identities whose rule reveals there, its keys bound to
/// hosts, its folders shared with other projects, the project's gateways and its backup schedule,
/// roll previews' rules recorded here (`lasting::PreviewRead`), and the values and folders of the
/// project's other environments that reference or import it (`gated_links`). References other
/// products bound are theirs to count.
fn lasting_registrations(c: &Conn<'_>, env: &EnvRow) -> Result<i64> {
    let count = |sql: &str, arg: &str| c.query_row(sql, [arg], |r| r.get::<_, i64>(0));
    let identities: Vec<(Option<String>, String)> = c.query("SELECT environments, actions FROM identities WHERE project_id = ? AND disabled_at IS NULL", [&env.project_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let reveals = identities
        .iter()
        .filter(|(envs, actions)| from_json::<Vec<Action>>(actions).contains(&Action::Reveal) && envs.as_deref().is_none_or(|e| from_json::<Vec<String>>(e).contains(&env.slug)))
        .count() as i64;
    Ok(count("SELECT COUNT(*) FROM syncs WHERE env_id = ?", &env.id)?
        + reveals
        + count("SELECT COUNT(*) FROM key_hosts h JOIN secrets s ON s.id = h.secret_id WHERE s.env_id = ?", &env.id)?
        + count("SELECT COUNT(DISTINCT path) FROM exports WHERE env_id = ?", &env.id)?
        + count("SELECT COUNT(*) FROM gateways WHERE project_id = ?", &env.project_id)?
        + count("SELECT COUNT(*) FROM backup_schedules WHERE project_id = ?", &env.project_id)?
        + count("SELECT COUNT(*) FROM preview_reads WHERE env_id = ?", &env.id)?
        + crate::gated_links::count_into(c, &env.id)?)
}
