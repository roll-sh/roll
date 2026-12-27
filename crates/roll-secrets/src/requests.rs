//! Change requests (docs/secrets.md, "Protected environments and approvals"): a batch that waits
//! for approvals, with its values encrypted, applied as one change.

use crate::access::{Action, Caller, Scope, Takes};
use crate::crypto::{Dek, request_aad};
use crate::envs::{self, EnvRow};
use crate::folder_policy::Standing;
use crate::links::Link;
use crate::write::{Batch, Item, ItemAction, ItemDiff, SecretType, items};
use crate::{Error, Result, Secrets, Value, audit, from_json, json, names};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use code_sql::{Conn, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Serialize, Deserialize, Clone)]
struct StoredOp {
    path: String,
    key: String,
    owner: String,
    delete: bool,
    value: Option<String>,
    comment: Option<String>,
    tags: Option<Vec<String>>,
    #[serde(default)]
    link: Option<Option<Link>>,
    #[serde(default)]
    expires_at: Option<Option<i64>>,
    /// A move's source folder (`path` is where the key goes): nothing else to carry, its value
    /// stays where it is until the move.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    moved_from: Option<String>,
    /// A move's `replace`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    replace: bool,
    /// A delete's `retire_now` ([`crate::Op::Delete`]): what its reviewers approve.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    retire_now: bool,
    /// A promote's: the row it copies, its id and version ([`crate::write::Promotion::copies`]).
    /// Whether two promotes copy the same, or an applied one brought this already, is told from
    /// it and never from a value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    copies: Option<String>,
}

/// Never the value an op carries.
impl std::fmt::Debug for StoredOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredOp")
            .field("path", &self.path)
            .field("key", &self.key)
            .field("owner", &self.owner)
            .field("delete", &self.delete)
            .field("value", &crate::crypto::redacted(&self.value))
            .field("comment", &self.comment)
            .field("tags", &self.tags)
            .field("link", &self.link)
            .field("expires_at", &self.expires_at)
            .field("retire_now", &self.retire_now)
            .field("copies", &self.copies)
            .finish()
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct Review {
    pub by: String,
    pub verdict: String,
    pub comment: String,
    pub at: i64,
    /// The gates (by folder; `None`: the environment's) this review counts for: those whose
    /// scope its reviewer was admin of, and an approver of when the gate names them. Absent on
    /// reviews from before folder policies, which needed admin on the whole environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gates: Option<Vec<Option<String>>>,
    /// The person behind `by` (`Secrets::approver_of`): one approval per person, never the
    /// author's. Absent on reviews from before it: `by` as `Secrets::approver` reads it now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Request {
    pub id: String,
    pub environment: String,
    pub path: String,
    pub message: String,
    /// Who opened it, as the audit log names them (`Caller::did`): an admin's session as its
    /// person (`usr_…`), a token as itself. A request an admin opened before this was recorded as
    /// `operator`, and answers its person.
    pub by: String,
    /// The person it counts as on approvals (a person's own token is them): whoever this is
    /// doesn't approve it.
    pub author: String,
    /// The caller opened it, so their approval wouldn't count: a client offers them no Approve.
    pub yours: bool,
    /// It waits on the caller: it's open (or rejected, so a review may still change it), a gate
    /// they may approve for still needs approvals, and they haven't approved it.
    pub waiting_on_you: bool,
    /// The caller may review it now (approve or reject), as `review_request` decides: not its
    /// author, an approver of one of its gates, on their standing role there. A client offers
    /// Approve and Reject only on it.
    pub may_review: bool,
    pub at: i64,
    pub state: String,
    pub items: Vec<ItemDiff>,
    pub reviews: Vec<Review>,
    /// The people whose approval counts for one of its gates now (within its `approval_ttl_days`,
    /// among its approvers); each gate's own count is in `gates`.
    pub approvals: i64,
    pub approvals_needed: i64,
    /// What it must pass: the environment's policy and the folder policies covering its keys, each
    /// with the approvals it has.
    pub gates: Vec<GateView>,
    pub applied_seq: Option<i64>,
    /// What it does instead of changing keys: `delete_environment` (a protected environment's
    /// delete, applied as [`Secrets::forget_environment`]) or `rotate` (a leaked key's rotation,
    /// applied as [`Secrets::rotate_leaked`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// What applying it did instead of what it asked: a leak's rotation whose credential was
    /// already replaced says `already rotated (…)` and issued nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
}

/// One page of `GET …/requests` (with `limit` or `before`; without either the answer is
/// `requests` alone, as before paging).
#[derive(Debug, Serialize)]
pub struct RequestPage {
    pub requests: Vec<Request>,
    /// `before` for the next page (`<at>:<id>`); absent at the end.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

/// SQL pages one call reads at most when folder reach hides rows, before it answers `next`.
const REQUEST_PAGES: usize = 10;
/// Every state a request is in (`?state=` takes one).
const STATES: &[&str] = &["open", "approved", "rejected", "applied", "closed", "stale"];

fn parse_cursor(s: &str) -> Result<(i64, String)> {
    s.split_once(':').and_then(|(at, id)| Some((at.parse().ok()?, id.to_string()))).filter(|(_, id)| !id.is_empty()).ok_or_else(|| Error::BadRequest("before is a page's next".into()))
}

fn cursor_of(c: Option<&(i64, String)>) -> Option<String> {
    c.map(|(at, id)| format!("{at}:{id}"))
}

/// A request that deletes its environment.
pub(crate) const DELETE_ENVIRONMENT: &str = "delete_environment";
/// A request that rotates its one key's managed credential (a leak in an environment that needs
/// approvals, "When a value leaks"), applied through the rotate path with no grace.
pub(crate) const ROTATE: &str = "rotate";

/// Who is mailed that a request waits on them: one row per request, round (its `round`, moved by a
/// reopen) and person, queued in the transaction that opens or reopens it and sent by the
/// notifications worker ([`Secrets::send_request_mails`]), claimed before it's sent: once each.
pub(crate) const MAILS: &str = "
CREATE TABLE IF NOT EXISTS request_mails (
    request_id TEXT NOT NULL,
    round INTEGER NOT NULL,
    user_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    env_id TEXT NOT NULL,
    queued_at INTEGER NOT NULL,
    sent_at INTEGER,
    PRIMARY KEY (request_id, round, user_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS request_mails_due ON request_mails (sent_at, queued_at);
";

/// The most people one request mails, as an elevation's.
const MAILED_MAX: usize = 20;

/// The people who may approve a request with `gates`, as they are now: members of the project
/// named, in a named group, with a named role or higher, or (a gate naming nobody) the project's
/// admins and owners. Never the author nor anyone who isn't a member now, at most [`MAILED_MAX`].
/// Tokens and identities aren't mailed. Who may still read what it changes is asked again as each
/// mail goes ([`Secrets::send_request_mails`]).
pub(crate) fn mailed(gates: &[crate::folder_policy::Gate], author: &str, st: &Standing) -> Vec<String> {
    use roll_auth::roles::Role;
    let mut who = BTreeSet::new();
    let at_least = |role: Role| st.roles.iter().filter(move |(_, r)| **r >= role).map(|(u, _)| u.clone());
    for g in gates {
        if g.approvers.is_empty() {
            who.extend(at_least(Role::Admin));
        }
        for a in &g.approvers {
            match a.strip_prefix("role:").and_then(Role::parse) {
                Some(role) => who.extend(at_least(role)),
                None => who.extend(st.roles.keys().filter(|u| crate::folder_policy::named(a, u, st)).cloned()),
            }
        }
    }
    who.remove(author);
    who.into_iter().take(MAILED_MAX).collect()
}

/// Queue the mails of a request just opened (round 0) to who may approve it, in its transaction:
/// every kind of request, a change, an environment's delete or a leak's rotation, the same way.
fn mail_approvers(c: &Conn<'_>, env: &EnvRow, row: &RequestRow, author: &str, st: &Standing, now: i64) -> Result<()> {
    queue_mails(c, env, &row.id, 0, &mailed(&request_gates(c, env, row)?, author, st), now)
}

/// Queue the mails of request `id`'s `round`, in the caller's transaction.
pub(crate) fn queue_mails(c: &Conn<'_>, env: &EnvRow, id: &str, round: i64, to: &[String], now: i64) -> Result<()> {
    for u in to {
        c.wake("roll_secrets_notifications");
        c.execute(
            "INSERT INTO request_mails (request_id, round, user_id, project_id, env_id, queued_at, sent_at) VALUES (?, ?, ?, ?, ?, ?, NULL) ON CONFLICT (request_id, round, user_id) DO NOTHING",
            params![id, round, u, env.project_id, env.id, now],
        )?;
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct GateView {
    #[serde(flatten)]
    pub gate: crate::folder_policy::Gate,
    pub approved: i64,
}

/// One item of a request with its values (`…/requests/{id}/values`).
#[derive(Debug, Serialize)]
pub struct RequestValue {
    pub key: String,
    pub path: String,
    #[serde(rename = "type")]
    pub kind: SecretType,
    pub delete: bool,
    /// The stored value now (`None`: no such key, or a live or dynamic link).
    pub now: Option<Value>,
    pub now_link: Option<Link>,
    /// What it proposes (`None`: a deletion, a link, or the value kept).
    pub proposed: Option<Value>,
    pub proposed_link: Option<Link>,
    /// Why the proposed value is easy to guess, for a credential (strength.rs): a reviewer sees
    /// it before approving.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposed_weak: Option<&'static str>,
    /// A move's source folder and the version of its key there now: what moves (`proposed` is that
    /// value, for a reviewer who may reveal it there).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moved_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_version: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Verdict {
    pub verdict: String,
    #[serde(default)]
    pub comment: String,
}

#[derive(Clone)]
struct RequestRow {
    id: String,
    path: String,
    message: String,
    by: String,
    at: i64,
    base_seq: i64,
    state: String,
    ops: Vec<u8>,
    items: String,
    reviews: String,
    applied_seq: Option<i64>,
    action: Option<String>,
    outcome: Option<String>,
    person: Option<String>,
}

impl RequestRow {
    /// Who the author is, for keeping their own approvals out: their person, else `by` as
    /// `st` reads it (a row from before `person`).
    fn author<'a>(&'a self, st: &'a Standing) -> &'a str {
        st.person(self.person.as_deref(), &self.by)
    }

    /// `caller` opened it: as `review_request` refuses them, with who made the caller standing in
    /// for its approver (the same for a session and a person's own token).
    fn opened_by(&self, st: &Standing, caller: &Caller) -> bool {
        self.author(st) == caller.made_by() || (self.person.is_none() && (self.by == caller.did() || self.by == caller.principal))
    }

    /// `by` as answered: a request an admin's session opened before `by` named the person was
    /// recorded as `operator`, with the person beside it.
    fn shown_by(&self) -> String {
        match &self.person {
            Some(p) if self.by == "operator" && crate::access::is_person(p) => p.clone(),
            _ => self.by.clone(),
        }
    }
}

const COLUMNS: &str = "id, env_id, path, message, by, at, base_seq, state, ops, items, reviews, applied_seq, action, outcome, person";

fn request_row(r: &code_sql::Row<'_>) -> code_sql::Result<RequestRow> {
    Ok(RequestRow {
        id: r.get(0)?,
        path: r.get(2)?,
        message: r.get(3)?,
        by: r.get(4)?,
        at: r.get(5)?,
        base_seq: r.get(6)?,
        state: r.get(7)?,
        ops: r.get(8)?,
        items: r.get(9)?,
        reviews: r.get(10)?,
        applied_seq: r.get(11)?,
        action: r.get(12)?,
        outcome: r.get(13)?,
        person: r.get(14)?,
    })
}

/// The people whose approval counts for some gate now: one each, never the author's, within its
/// gate's `approval_ttl_days` and among its approvers (what `folder_policy::counted` counts).
fn approvals(gates: &[crate::folder_policy::Gate], reviews: &[Review], author: &str, st: &Standing) -> i64 {
    let mut by: Vec<&str> = gates
        .iter()
        .flat_map(|g| reviews.iter().filter(move |r| crate::folder_policy::counts_for(g, r, author, st)))
        .map(|r| st.who(r))
        .collect();
    by.sort();
    by.dedup();
    by.len() as i64
}

/// Until when an environment's keys were sensitive (`write::sensitive_until`), read once for the
/// views that need it: a list's requests share it.
type Sensitive = std::cell::OnceCell<HashMap<(String, String), i64>>;

/// A request's items as `caller` sees them.
/// - A fingerprint only where it may reveal the key, as everywhere (`Caller::sees_key`): a
///   reviewer who may not reveal approves from names and what changed, and
///   `…/requests/{id}/values` is for those who may.
/// - No personal value's item but the caller's own. A request no longer takes one
///   (`Secrets::open_request_hooked`); one opened before still holds it, for its author alone.
/// - Only items in folders the caller may read, a move's source folder too: an item's folder
///   isn't the request's (71st review, 1.5).
fn shown_items(c: &Conn<'_>, env: &EnvRow, r: &RequestRow, caller: &Caller, sensitive: &Sensitive) -> Result<Vec<ItemDiff>> {
    let mut items: Vec<ItemDiff> = from_json(&r.items);
    if items.iter().any(|i| i.kind == SecretType::Personal) {
        let ops: Vec<StoredOp> = serde_json::from_slice(&r.ops).unwrap_or_default();
        items.retain(|i| i.kind != SecretType::Personal || ops.iter().any(|o| o.path == i.path && o.key == i.key && Some(o.owner.as_str()) == caller.owner()));
    }
    let project = &env.project_id;
    items.retain(|i| readable(caller, project, &env.slug, i));
    items
        .into_iter()
        .map(|i| {
            if (i.from_fp.is_none() && i.to_fp.is_none()) || !caller.sees_key(project, &env.slug, &i.path, &i.key, false) {
                return Ok(i.veiled());
            }
            let until = match sensitive.get() {
                Some(s) => s,
                None => {
                    let s = crate::write::sensitive_until(c, &env.id)?;
                    sensitive.get_or_init(|| s)
                }
            };
            let is = std::iter::once(i.path.as_str()).chain(moved_from(&i)).any(|path| until.get(&(path.to_string(), i.key.clone())).is_some_and(|seq| *seq > r.base_seq));
            Ok(i.seen_by(caller, project, &env.slug, is))
        })
        .collect()
}

/// The folder a move takes `i`'s key from.
fn moved_from(i: &ItemDiff) -> impl Iterator<Item = &str> {
    i.what.iter().filter_map(|w| w.strip_prefix("moved from "))
}

/// Whether `who` may read `i`'s folder, and a move's source folder.
fn readable(who: &Caller, project: &str, slug: &str, i: &ItemDiff) -> bool {
    std::iter::once(i.path.as_str()).chain(moved_from(i)).all(|p| who.allows(Action::Read, &Scope::at(project, slug, p)))
}

/// A request `caller` may see: they read its folder, and a request that changes keys changes one
/// they may read (`shown_items`).
fn visible(r: &RequestRow, shown: &Request, caller: &Caller, project: &str, slug: &str) -> bool {
    caller.allows(Action::Read, &Scope::at(project, slug, &r.path)) && (!shown.items.is_empty() || from_json::<Vec<ItemDiff>>(&r.items).is_empty())
}

fn view(c: &Conn<'_>, env: &EnvRow, r: RequestRow, st: &Standing, caller: &Caller) -> Result<Request> {
    view_with(c, env, r, st, caller, &Sensitive::new())
}

fn view_with(c: &Conn<'_>, env: &EnvRow, r: RequestRow, st: &Standing, caller: &Caller, sensitive: &Sensitive) -> Result<Request> {
    let items = shown_items(c, env, &r, caller, sensitive)?;
    let reviews: Vec<Review> = from_json(&r.reviews);
    let gates = request_gates(c, env, &r)?;
    let needed = gates.iter().map(|g| g.approvals).max().unwrap_or(1);
    let views: Vec<GateView> = gates.into_iter().map(|g| GateView { approved: crate::folder_policy::counted(&g, &reviews, r.author(st), st), gate: g }).collect();
    let (by, author, yours) = (r.shown_by(), r.author(st).to_string(), r.opened_by(st, caller));
    let me = caller.made_by();
    let approved_by_me = reviews.iter().any(|x| x.verdict == "approve" && (st.who(x) == me || x.by == caller.did()));
    // As `review_request` decides: on the caller's standing role (an elevation never reviews), an
    // approver of a gate whose folder they're an admin of.
    let reviewer = st.viewer.as_ref().unwrap_or(caller);
    let reviews_gate = |g: &crate::folder_policy::Gate| {
        let scope = match &g.path {
            Some(p) => Scope::at(&env.project_id, &env.slug, p),
            None => Scope::env(&env.project_id, &env.slug),
        };
        reviewer.allows(Action::Admin, &scope) && crate::folder_policy::may_review(std::slice::from_ref(g), caller.did(), st)
    };
    let may_review = !yours && ["open", "approved", "rejected"].contains(&r.state.as_str()) && views.iter().any(|v| reviews_gate(&v.gate));
    let waiting_on_you = may_review && !approved_by_me && ["open", "rejected"].contains(&r.state.as_str()) && views.iter().any(|v| v.approved < v.gate.approvals && reviews_gate(&v.gate));
    let gates: Vec<crate::folder_policy::Gate> = views.iter().map(|v| v.gate.clone()).collect();
    Ok(Request {
        approvals: approvals(&gates, &reviews, r.author(st), st),
        may_review,
        approvals_needed: needed,
        gates: views,
        id: r.id,
        environment: env.slug.clone(),
        path: r.path,
        message: r.message,
        by,
        author,
        yours,
        waiting_on_you,
        at: r.at,
        state: r.state,
        items,
        reviews,
        applied_seq: r.applied_seq,
        action: r.action,
        outcome: r.outcome,
    })
}

/// A request's gates, from the folders of the keys it changes (an environment's delete: every
/// folder policy in it, since all its folders go).
fn request_gates(c: &Conn<'_>, env: &EnvRow, r: &RequestRow) -> Result<Vec<crate::folder_policy::Gate>> {
    if r.action.as_deref() == Some(DELETE_ENVIRONMENT) {
        let policies: Vec<String> = crate::folder_policy::all(c, &env.id)?.into_iter().map(|p| p.path).collect();
        return crate::folder_policy::gates(c, env, &policies.iter().map(String::as_str).collect::<Vec<_>>());
    }
    let items: Vec<ItemDiff> = from_json(&r.items);
    // A move's source folder too: the key leaves it.
    let from = items.iter().flat_map(|i| i.what.iter().filter_map(|w| w.strip_prefix("moved from ")));
    let paths: Vec<&str> = items.iter().map(|i| i.path.as_str()).chain(from).collect();
    crate::folder_policy::gates(c, env, &paths)
}

/// Drop the sealed values a request carries, in the caller's write: once it's applied, closed or
/// stale its values live only in the keys' history (`versions`), where purge and retention reach
/// them, and a rejected one's go when purge or retention reaches its keys ([`drop_rejected`]).
pub(crate) fn drop_values(c: &Conn<'_>, id: &str) -> Result<()> {
    let Some(raw) = c.query_row("SELECT ops FROM requests WHERE id = ?", [id], |r| r.get::<_, Vec<u8>>(0)).optional()? else { return Ok(()) };
    let Ok(mut ops) = serde_json::from_slice::<Vec<StoredOp>>(&raw) else { return Ok(()) };
    if ops.iter().all(|o| o.value.is_none()) {
        return Ok(());
    }
    for o in &mut ops {
        o.value = None;
    }
    c.execute("UPDATE requests SET ops = ? WHERE id = ?", params![serde_json::to_vec(&ops).expect("JSON"), id])?;
    Ok(())
}

/// A rejected request (it can be reopened) still carries its proposed values: purge and retention
/// reach them through here. The rejected requests of `env_id` (every environment of `project`
/// with none) that carry a value for `slot` (folder, key; any with none), opened before `before`,
/// are closed and their values dropped, in the caller's write: one reopened later would apply
/// without what its reviewers saw. How many.
pub(crate) fn drop_rejected(c: &Conn<'_>, project: &str, env_id: Option<&str>, slot: Option<(&str, &str)>, before: i64) -> Result<usize> {
    let rows: Vec<(String, Vec<u8>)> = match env_id {
        Some(env) => c.query("SELECT id, ops FROM requests WHERE env_id = ? AND state = 'rejected' AND at < ?", params![env, before], |r| Ok((r.get(0)?, r.get(1)?)))?,
        None => c.query("SELECT id, ops FROM requests WHERE project_id = ? AND state = 'rejected' AND at < ?", params![project, before], |r| Ok((r.get(0)?, r.get(1)?)))?,
    };
    let mut n = 0;
    for (id, raw) in rows {
        let ops: Vec<StoredOp> = serde_json::from_slice(&raw).unwrap_or_default();
        if !ops.iter().any(|o| o.value.is_some() && slot.is_none_or(|(path, key)| o.path == path && o.key == key)) {
            continue;
        }
        drop_values(c, &id)?;
        n += c.execute("UPDATE requests SET state = 'closed' WHERE id = ? AND state = 'rejected'", [&id])?;
    }
    Ok(n)
}

/// Whether a request in `state` still answers its proposed values: only while it can be applied
/// (open, approved) or reopened (rejected).
fn carries_values(state: &str) -> bool {
    matches!(state, "open" | "approved" | "rejected")
}

fn load(c: &Conn<'_>, env: &EnvRow, id: &str) -> Result<RequestRow> {
    c.query_row(&format!("SELECT {COLUMNS} FROM requests WHERE id = ? AND env_id = ?"), [id, &env.id], request_row).optional()?.ok_or_else(|| Error::NotFound(format!("no request {id}")))
}

/// What `items` would do to `env`, from fingerprints (a request's diff), as `caller` may know it: a
/// value set over one it can't see is `changed`. `copied`: a promote's into an environment that
/// takes requests, where every key that's there is, whoever opens it; who may see both sides has
/// their fingerprints.
pub(crate) fn plan(c: &Conn<'_>, dek: &Dek, env: &EnvRow, items: &[Item], copied: bool, caller: &Caller) -> Result<Vec<ItemDiff>> {
    let mut out = vec![];
    for i in items {
        #[allow(clippy::type_complexity)]
        let cur: Option<(String, String, String, Option<String>, Option<i64>, Option<String>)> = c
            .query_row("SELECT fp, comment, tags, link, expires_at, link_state FROM secrets WHERE env_id = ? AND path = ? AND key = ? AND owner = ?", [&env.id, &i.path, &i.key, &i.owner], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
            })
            .optional()?;
        let kind = if i.owner.is_empty() { SecretType::Shared } else { SecretType::Personal };
        let (what, to_fp) = match (&i.action, &cur) {
            (ItemAction::Delete { .. }, None) => return Err(Error::NotFound(format!("no secret {} in {}:{}", i.key, env.slug, i.path))),
            (ItemAction::Delete { .. }, Some(_)) => (vec!["deleted".to_string()], None),
            (ItemAction::Move { replace: false, .. }, Some(_)) => return Err(Error::Conflict("exists", format!("{} is in {}:{} already: replace it, or move it elsewhere", i.key, env.slug, i.path))),
            (ItemAction::Move { from, .. }, _) => {
                // Where it is now: its fingerprint goes along (not a sensitive one's).
                let src: Option<(String, String)> = c.query_row("SELECT fp, tags FROM secrets WHERE env_id = ? AND path = ? AND key = ? AND owner = ?", [&env.id, from, &i.key, &i.owner], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
                let (fp, tags) = src.ok_or_else(|| Error::NotFound(format!("no secret {} in {}:{from}", i.key, env.slug)))?;
                let fp = (!crate::names::sensitive(&from_json::<Vec<String>>(&tags))).then_some(fp);
                (vec![format!("moved from {from}")], fp)
            }
            (ItemAction::Set { value: None, link: None | Some(None), .. }, None) => return Err(Error::BadRequest(format!("{}: a new secret needs a value", i.key))),
            (ItemAction::Set { value, comment, tags, link, expires_at, .. }, cur) => {
                let fp = match (link, value) {
                    (Some(Some(l)), _) if l.mode != crate::Mode::Managed => Some(dek.fingerprint(&l.fingerprint())),
                    (_, Some(v)) => Some(dek.fingerprint(v.expose())),
                    _ => None,
                };
                match cur {
                    None => (vec!["added".to_string()], fp),
                    Some((cfp, ccomment, ctags, clink, cexp, cstate)) => {
                        let mut w = vec![];
                        // Sensitive there, or once this lands.
                        let sensitive = crate::names::sensitive(&from_json::<Vec<String>>(ctags)) || tags.as_ref().is_some_and(|t| crate::names::sensitive(t));
                        let unseen = value.is_some() && (copied || !caller.sees_key(&env.project_id, &env.slug, &i.path, &i.key, sensitive));
                        if unseen || fp.as_ref().is_some_and(|f| f != cfp) {
                            w.push("changed".to_string());
                        }
                        if comment.as_ref().is_some_and(|x| x != ccomment) {
                            w.push("comment".into());
                        }
                        if tags.as_ref().is_some_and(|t| json(t) != *ctags) {
                            w.push("tags".into());
                        }
                        // The same link again is one too, where its login was ended: it gets a new one.
                        let ended = || cstate.as_ref().is_some_and(|s| crate::sweep::spent(serde_json::from_str(s).ok().as_ref()));
                        if link.as_ref().is_some_and(|l| l.as_ref().map(json) != *clink || (l.is_some() && ended())) {
                            w.push("link".into());
                        }
                        if expires_at.is_some_and(|e| e != *cexp) {
                            w.push("expiry".into());
                        }
                        (w, fp.or_else(|| Some(cfp.clone())))
                    }
                }
            }
        };
        if !what.is_empty() {
            // A sensitive key's fingerprints are in no diff (as `apply` leaves them out): the key
            // is one now, or the request makes it one.
            let sensitive = cur.as_ref().is_some_and(|c| crate::names::sensitive(&from_json::<Vec<String>>(&c.2))) || matches!(&i.action, ItemAction::Set { tags: Some(t), .. } if crate::names::sensitive(t));
            let item = ItemDiff { key: i.key.clone(), path: i.path.clone(), kind, what, from_fp: cur.map(|c| c.0), to_fp, owner: i.owner.clone() };
            out.push(if sensitive { item.veiled() } else { item });
        }
    }
    Ok(out)
}

/// The newest change of each shared key `path` of `env_id` holds or held.
fn written(c: &Conn<'_>, env_id: &str, path: &str) -> Result<BTreeMap<String, i64>> {
    Ok(c.query("SELECT key, MAX(seq) FROM versions WHERE env_id = ? AND path = ? AND owner = '' GROUP BY key", [env_id, path], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect())
}

/// What applied promotes brought to `path` of `env_id` that nothing changed since: each key with
/// the row it's a copy of. A nightly promote has nothing to do there, and that's told from
/// versions, so also to a caller who can't see the value.
pub(crate) fn brought(c: &Conn<'_>, env_id: &str, path: &str) -> Result<BTreeSet<(String, String)>> {
    let applied: Vec<(Vec<u8>, i64)> = c.query("SELECT ops, COALESCE(applied_seq, base_seq) FROM requests WHERE env_id = ? AND path = ? AND state = 'applied' ORDER BY at DESC, id DESC LIMIT 50", [env_id, path], |r| Ok((r.get(0)?, r.get(1)?)))?;
    if applied.is_empty() {
        return Ok(BTreeSet::new());
    }
    let written = written(c, env_id, path)?;
    let mut out = BTreeSet::new();
    for (ops, seq) in applied {
        for o in serde_json::from_slice::<Vec<StoredOp>>(&ops).unwrap_or_default() {
            if let Some(from) = o.copies
                && written.get(&o.key).is_some_and(|s| *s <= seq)
            {
                out.insert((o.key, from));
            }
        }
    }
    Ok(out)
}

/// `author`'s requests that already wait for exactly what this promote `copies` into `path`,
/// newest first: the same rows of the same keys, none changed there since. A promote
/// that's repeated answers one rather than asking its approvers again.
fn waiting(c: &Conn<'_>, env: &EnvRow, path: &str, copies: &BTreeMap<String, String>, author: &str) -> Result<Vec<RequestRow>> {
    if copies.is_empty() {
        return Ok(vec![]);
    }
    let open = c.query(&format!("SELECT {COLUMNS} FROM requests WHERE env_id = ? AND path = ? AND person = ? AND state IN ('open', 'approved') ORDER BY at DESC, id DESC LIMIT 50"), [env.id.as_str(), path, author], request_row)?;
    if open.is_empty() {
        return Ok(vec![]);
    }
    let written = written(c, &env.id, path)?;
    let same = |r: &RequestRow| {
        let ops: Vec<StoredOp> = serde_json::from_slice(&r.ops).unwrap_or_default();
        ops.len() == copies.len() && ops.iter().all(|o| o.copies.is_some() && o.copies.as_ref() == copies.get(&o.key) && written.get(&o.key).is_none_or(|s| *s <= r.base_seq))
    };
    Ok(open.into_iter().filter(same).collect())
}

impl Secrets {
    /// An environment's requests, newest first: up to `limit` (1-200, default 200) the caller may
    /// read, from before `before` (a page's `next`). `next` is set when more may follow. `state`
    /// filters in SQL; folder reach after it, so a page is read again (at most
    /// [`REQUEST_PAGES`] times) until it holds `limit` requests or the list ends.
    pub fn requests(&self, project: &str, slug: &str, state: Option<&str>, before: Option<&str>, limit: Option<i64>, caller: &Caller) -> Result<RequestPage> {
        let st = self.standing_for(project, slug, caller)?;
        caller.need(Action::Read, &Scope::env(project, slug))?;
        self.project(project)?;
        let limit = limit.unwrap_or(200);
        if !(1..=200).contains(&limit) {
            return Err(Error::BadRequest("limit is 1 to 200".into()));
        }
        // A misspelt state would match nothing and look like an empty list.
        if let Some(s) = state
            && !STATES.contains(&s)
        {
            return Err(Error::BadRequest(format!("state is one of {}", STATES.join(", "))));
        }
        let start = before.map(parse_cursor).transpose()?;
        self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            let mut cursor = start.clone();
            let mut out = Vec::new();
            let sensitive = Sensitive::new();
            for _ in 0..REQUEST_PAGES {
                let mut sql = format!("SELECT {COLUMNS} FROM requests WHERE env_id = ?");
                let mut args = vec![code_sql::Value::Text(env.id.clone())];
                if let Some(s) = state {
                    sql.push_str(" AND state = ?");
                    args.push(code_sql::Value::Text(s.into()));
                }
                if let Some((at, id)) = &cursor {
                    sql.push_str(" AND (at < ? OR (at = ? AND id < ?))");
                    args.extend([code_sql::Value::Int(*at), code_sql::Value::Int(*at), code_sql::Value::Text(id.clone())]);
                }
                sql.push_str(&format!(" ORDER BY at DESC, id DESC LIMIT {limit}"));
                let rows = c.query(&sql, args, request_row)?;
                let last_page = (rows.len() as i64) < limit;
                let n = rows.len();
                for (i, r) in rows.into_iter().enumerate() {
                    cursor = Some((r.at, r.id.clone()));
                    if caller.allows(Action::Read, &Scope::at(project, slug, &r.path)) {
                        let shown = view_with(c, &env, r.clone(), &st, caller, &sensitive)?;
                        if !visible(&r, &shown, caller, project, slug) {
                            continue;
                        }
                        out.push(shown);
                        if out.len() as i64 == limit {
                            let next = if last_page && i + 1 == n { None } else { cursor_of(cursor.as_ref()) };
                            return Ok(RequestPage { requests: out, next });
                        }
                    }
                }
                if last_page {
                    return Ok(RequestPage { requests: out, next: None });
                }
            }
            Ok(RequestPage { requests: out, next: cursor_of(cursor.as_ref()) })
        })
    }

    /// A request's values, for an approver who may reveal them: each item's stored value now and
    /// the one it proposes (unresolved; a link shows as `None` with its link). Audited. `only`:
    /// one item's, as (folder, key), revealed and audited alone (a reviewer's per-row reveal).
    pub fn request_values(&self, project: &str, slug: &str, id: &str, only: Option<(&str, &str)>, caller: &Caller) -> Result<Vec<RequestValue>> {
        caller.need(Action::Read, &Scope::env(project, slug))?;
        let dek = self.project(project)?;
        let (env, r, until) = self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            let r = load(c, &env, id)?;
            let until = crate::write::sensitive_until(c, &env.id)?;
            Ok::<_, Error>((env, r, until))
        })?;
        if !carries_values(&r.state) {
            return Err(Error::Conflict("conflict", format!("{id} is {}: what it changed is in each key's history, not the request", r.state)));
        }
        let ops: Vec<StoredOp> = serde_json::from_slice(&r.ops).map_err(|_| Error::Internal("a request's operations aren't JSON".into()))?;
        // A personal value's op (a request opened before they stopped taking one) is its
        // person's alone: left out for anyone else, as `shown_items` leaves its item out, and
        // before `only` is asked, so a 404 and an empty answer tell nobody else's op apart.
        let mine = |o: &StoredOp| o.owner.is_empty() || Some(o.owner.as_str()) == caller.owner();
        let wanted = |o: &StoredOp| mine(o) && only.is_none_or(|(path, key)| o.path == path && o.key == key);
        if ops.is_empty() || (only.is_some() && !ops.iter().any(wanted)) {
            return Err(Error::NotFound(format!("{id} doesn't change {}", only.map(|(_, k)| k).unwrap_or("anything"))));
        }
        for o in ops.iter().filter(|o| wanted(o)) {
            caller.need(Action::Reveal, &Scope::at(project, slug, &o.path))?;
        }
        let mut out = Vec::with_capacity(ops.len());
        for (n, o) in ops.iter().enumerate().filter(|(_, o)| wanted(o)) {
            let cur = self.db.read(|c| crate::write::current(c, &env.id, &o.path, &o.key, &o.owner))?;
            // A sensitive key's values stay out of reach here too: reviewers approve without them.
            // …whether it's sensitive now or the request makes it so (a promote, a new key), or it
            // was after the request was opened and is gone since.
            let since = o.owner.is_empty() && std::iter::once(&o.path).chain(&o.moved_from).any(|path| until.get(&(path.clone(), o.key.clone())).is_some_and(|seq| *seq > r.base_seq));
            // Nor a personal value nobody owns any more (`access::unowned`): no one reads those.
            let hidden = crate::access::unowned(&o.owner) || (!caller.runtime && (since || cur.as_ref().is_some_and(|c| crate::names::sensitive(&c.tags)) || o.tags.as_ref().is_some_and(|t| crate::names::sensitive(t))));
            let now = match &cur {
                _ if hidden => None,
                Some(cur) if cur.link.as_ref().is_none_or(|l| l.mode == crate::Mode::Managed) => cur.value.as_ref().map(|ct| dek.open(&crate::crypto::value_aad(project, &cur.id, cur.version), ct)).transpose()?,
                _ => None,
            };
            // A move carries its source's value as it is (any change since makes the request
            // stale): shown to a reviewer who may reveal it where it is, audited with the rest.
            // Without that, its key and version only.
            let source = match &o.moved_from {
                Some(from) => self.db.read(|c| crate::write::current(c, &env.id, from, &o.key, ""))?,
                None => None,
            };
            let from_version = source.as_ref().map(|s| s.version);
            // Where the source lives asks for approved reveals: shown only under one, used last.
            let source_shown = match (&o.moved_from, &source) {
                (Some(from), Some(s))
                    if !hidden
                        && o.value.is_none()
                        && caller.allows(Action::Reveal, &Scope::at(project, slug, from).key(&o.key))
                        && (caller.runtime || !crate::names::sensitive(&s.tags))
                        && s.link.as_ref().is_none_or(|l| l.mode == crate::Mode::Managed) =>
                {
                    match caller.reveal_gate() {
                        Some(g) => g.passes(caller, project, slug, from, &o.key)?,
                        None => true,
                    }
                }
                _ => false,
            };
            let proposed = match (&o.value, &o.moved_from, &source) {
                _ if hidden => None,
                (Some(b), _, _) => Some(dek.open(&request_aad(id, n), &STANDARD.decode(b).map_err(|_| Error::Internal("a pending value isn't base64".into()))?)?),
                (None, Some(_), Some(s)) if source_shown => {
                    s.value.as_ref().map(|ct| dek.open(&crate::crypto::value_aad(project, &s.id, s.version), ct)).transpose()?
                }
                _ => None,
            };
            let proposed_weak = proposed.as_ref().and_then(|v| crate::strength::weakness(&o.key, v.expose()));
            out.push(RequestValue {
                proposed_weak,
                key: o.key.clone(),
                path: o.path.clone(),
                kind: if o.owner.is_empty() { SecretType::Shared } else { SecretType::Personal },
                delete: o.delete,
                now,
                now_link: cur.and_then(|c| c.link),
                proposed,
                proposed_link: o.link.clone().flatten(),
                moved_from: o.moved_from.clone(),
                from_version,
            });
        }
        let keys: Vec<String> = out.iter().map(|v| v.key.clone()).collect();
        self.audit_read(project, caller, "request.reveal", Some(slug), Some(&r.path), &keys, &format!("revealed {id}'s values"))?;
        Ok(out)
    }

    pub fn request(&self, project: &str, slug: &str, id: &str, caller: &Caller) -> Result<Request> {
        let st = self.standing_for(project, slug, caller)?;
        caller.need(Action::Read, &Scope::env(project, slug))?;
        self.project(project)?;
        let (row, r) = self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            let row = load(c, &env, id)?;
            Ok::<_, Error>((row.clone(), view(c, &env, row, &st, caller)?))
        })?;
        caller.need(Action::Read, &Scope::at(project, slug, &r.path))?;
        if !visible(&row, &r, caller, project, slug) {
            return Err(Error::NotFound(format!("no request {id}")));
        }
        Ok(r)
    }

    pub fn open_request(&self, project: &str, slug: &str, b: Batch, caller: &Caller) -> Result<Request> {
        let path = names::path(b.path.as_deref().unwrap_or("/"))?;
        caller.need(Action::Write, &Scope::at(project, slug, &path))?;
        let message = b.message.unwrap_or_default();
        names::message(&message)?;
        let items = items(&path, &b.ops, caller)?;
        self.check_items(project, slug, &items, caller)?;
        let expect = crate::write::expectations(&b.ops)?;
        self.open_request_hooked(project, slug, &path, message, items, &expect, b.if_seq, &BTreeMap::new(), caller, &|_, _| Ok(()))
    }

    /// Open a request for `items` (a batch's, or a promotion's into a protected environment).
    /// `expect`: check-and-set, checked as the request is opened, in the write that records what
    /// it's based on (applying it later needs the environment unchanged since). `hook` runs with
    /// the request's id in the transaction that opens it (it may run again when the write retries:
    /// database only). `if_seq`: a batch's, the environment unchanged since that change (409
    /// `stale` otherwise), as a direct change checks. `copies`: a promote's
    /// ([`crate::write::Promotion::copies`]); a request that already waits for exactly that is
    /// answered instead, without `hook`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_request_hooked(&self, project: &str, slug: &str, path: &str, message: String, items: Vec<Item>, expect: &[(usize, i64)], if_seq: Option<i64>, copies: &BTreeMap<String, String>, caller: &Caller, hook: &dyn Fn(&Conn<'_>, &str) -> Result<()>) -> Result<Request> {
        // A personal value is no part of a change request. A request shows its reviewers what
        // they approve, and a personal value's key is its person's alone; and there's nothing to
        // approve, since no one else and no runtime ever reads it (`write::own_alone`: it's
        // written directly, in a protected environment too). So a request carries its shared ops
        // only, and the caller's own personal ones are written with it, as their own change in
        // the transaction that opens it (both or neither). `expect` indexes `all`.
        let all = items;
        let (own, items): (Vec<Item>, Vec<Item>) = all.iter().cloned().partition(|i| !i.owner.is_empty());
        if let Some(i) = own.iter().find(|i| Some(i.owner.as_str()) != caller.owner()) {
            return Err(Error::BadRequest(format!("{} is someone else's personal value: a request never carries one", i.key)));
        }
        if let (Some(i), true) = (own.first(), items.is_empty()) {
            return Err(Error::BadRequest(format!(
                "{} is a personal value, which a change request doesn't carry: its reviewers would see it, and only you read it, so it needs no approval. Set it directly, in a protected environment too (`roll secrets set {}=… --personal`)",
                i.key, i.key
            )));
        }
        for i in &own {
            caller.need(if matches!(i.action, ItemAction::Delete { .. }) { Action::Delete } else { Action::Write }, &Scope::at(project, slug, &i.path).key(&i.key))?;
        }
        let st = self.standing(project, slug, None);
        let path = path.to_string();
        let members = if items.iter().any(|i| matches!(i.action, ItemAction::Set { link: Some(Some(_)), .. })) { self.members(project)? } else { Default::default() };
        caller.kept_items(project, slug, &items)?;
        for i in &items {
            // Its folder as a whole, for the grant; the key alone was asked of roll's guardrails.
            caller.need(if matches!(i.action, ItemAction::Delete { .. }) { Action::Delete } else { Action::Write }, &Scope::at(project, slug, &i.path).takes(Takes::Nothing))?;
            if let ItemAction::Set { link: Some(Some(l)), .. } = &i.action {
                // The project's own resource before the product is asked about it.
                if !members.contains(&(l.kind.clone(), l.r#ref.clone())) {
                    return Err(Error::BadRequest(self.not_linkable(project, &l.kind, &l.r#ref)));
                }
                self.links.check(l)?;
            }
        }
        if items.is_empty() {
            return Err(Error::BadRequest("a request changes at least one key".into()));
        }
        self.check_types(project, &all)?;
        let dek = self.project(project)?;
        let id = names::new_id("req", 12);
        let ops: Vec<StoredOp> = items
            .iter()
            .enumerate()
            .map(|(n, i)| match &i.action {
                ItemAction::Delete { retire_now } => StoredOp { path: i.path.clone(), key: i.key.clone(), owner: i.owner.clone(), delete: true, value: None, comment: None, tags: None, link: None, expires_at: None, moved_from: None, replace: false, retire_now: *retire_now, copies: None },
                ItemAction::Move { from, replace } => StoredOp { path: i.path.clone(), key: i.key.clone(), owner: i.owner.clone(), delete: false, value: None, comment: None, tags: None, link: None, expires_at: None, moved_from: Some(from.clone()), replace: *replace, retire_now: false, copies: None },
                ItemAction::Set { value, comment, tags, link, expires_at, .. } => StoredOp {
                    path: i.path.clone(),
                    key: i.key.clone(),
                    owner: i.owner.clone(),
                    delete: false,
                    value: value.as_ref().map(|v| STANDARD.encode(dek.seal(&request_aad(&id, n), v))),
                    comment: comment.clone(),
                    tags: tags.clone(),
                    link: link.clone(),
                    expires_at: *expires_at,
                    moved_from: None,
                    replace: false,
                    retire_now: false,
                    copies: copies.get(&i.key).cloned(),
                },
            })
            .collect();
        let now = self.db.now_ms()?;
        // A link or a base the write makes spends the caller's lasting approval: whose approvers
        // stand is looked up first, outside the write.
        caller.prime_lasting(project)?;
        let author = self.approver_of(caller);
        let spent = self.no_longer_approved(project, slug, &path, copies, &author)?;
        self.db.write(|c| {
            let env = envs::by_slug(c, project, slug)?;
            crate::write::check_versions(c, &env.id, &all, expect)?;
            if let Some(r) = waiting(c, &env, &path, copies, &author)?.into_iter().find(|r| !spent.contains(&r.id)) {
                return view(c, &env, r, &st, caller);
            }
            if let Some(s) = if_seq
                && crate::write::last_seq(c, &env.id)? > s
            {
                return Err(Error::Conflict("stale", format!("{} changed after #{s}", env.slug)));
            }
            let diff = plan(c, &dek, &env, &items, !copies.is_empty(), caller)?;
            if diff.is_empty() {
                return Err(Error::BadRequest("the request changes nothing".into()));
            }
            if !own.is_empty() {
                crate::write::apply(c, &dek, self.keys()?, &env, &own, crate::write::Via::Write, &message, caller, now)?;
            }
            let base_seq: i64 = c.query_row("SELECT seq FROM projects WHERE project_id = ?", [project], |r| r.get(0))?;
            c.execute(
                &format!("INSERT INTO requests ({COLUMNS}, project_id) VALUES (?, ?, ?, ?, ?, ?, ?, 'open', ?, ?, '[]', NULL, NULL, NULL, ?, ?)"),
                params![id, env.id, path, message, caller.did(), now, base_seq, json(&ops).into_bytes(), json(&diff), author, project],
            )?;
            self.hold_author_approvals(c, &dek, &env, &items, &id, caller, now)?;
            let keys: Vec<String> = diff.iter().map(|d| d.key.clone()).collect();
            let event = crate::events::Event::new(crate::events::Kind::RequestPending, serde_json::json!({ "request": id, "type": "change" }));
            audit::record_event(c, self.keys()?, project, caller, "request.open", Some(slug), Some(&path), &keys, &format!("opened {id}: {}", crate::write::summarize(&diff)), now, event)?;
            // The approvers hear about it (delivered by the sweeper, never from here).
            let notify: Option<i64> = c.query_row("SELECT 1 FROM environments WHERE id = ? AND notify_url IS NOT NULL", [&env.id], |r| r.get(0)).optional()?;
            if notify.is_some() {
                let link = self.web_url.as_ref().map(|w| format!("{}/dashboard/projects/{project}/secrets?env={slug}", w.trim_end_matches('/')));
                crate::notices::queue(c, project, &env.id, slug, &id, caller.did(), &message, &keys, link, now)?;
            }
            hook(c, &id)?;
            // Each person who may approve it is mailed (by the notifications worker), once.
            let row = load(c, &env, &id)?;
            mail_approvers(c, &env, &row, &author, &st, now)?;
            view(c, &env, row, &st, caller)
        })
    }

    /// Which of the approved requests a repeated promote would be answered with ([`waiting`]) can't
    /// be applied any more, since their approvals ran out or an approver may no longer decide it
    /// (asked as [`Secrets::apply_request`] does): that promote opens a new one instead.
    fn no_longer_approved(&self, project: &str, slug: &str, path: &str, copies: &BTreeMap<String, String>, author: &str) -> Result<BTreeSet<String>> {
        let found = self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            waiting(c, &env, path, copies, author)?.into_iter().filter(|r| r.state == "approved").map(|r| request_gates(c, &env, &r).map(|g| (r, g))).collect::<Result<Vec<_>>>()
        })?;
        let applies = |r: &RequestRow, gates: &[crate::folder_policy::Gate]| {
            let reviews: Vec<Review> = from_json(&r.reviews);
            let mut st = self.standing(project, slug, Some((gates, &reviews)));
            st.people = self.people(r);
            crate::folder_policy::satisfied(gates, &reviews, r.author(&st), &st)
        };
        Ok(found.into_iter().filter(|(r, gates)| !applies(r, gates)).map(|(r, _)| r.id).collect())
    }

    /// A reference request `id` adds into an environment that asks for approved reveals (a value
    /// set, or a key moved here with its references) is lasting access, made as its author's when
    /// it's applied, under their lasting approval for exactly it: one is held for it now, in the
    /// write that opens it, so they learn before anyone reviews it and it waits for the review
    /// however long that takes ([`crate::reveal_requests::RevealGate::hold_in`]). Their session's
    /// step-up is asked for the environment it reads, as a direct write asks it.
    #[allow(clippy::too_many_arguments)]
    fn hold_author_approvals(&self, c: &Conn<'_>, dek: &Dek, env: &EnvRow, items: &[Item], id: &str, caller: &Caller, now: i64) -> Result<()> {
        let Some(g) = caller.reveal_gate() else { return Ok(()) };
        let mut written: Vec<(&str, &str, Vec<crate::refs::Ref>)> = vec![];
        for i in items {
            let refs = match &i.action {
                ItemAction::Set { value: Some(v), .. } => crate::refs::refs(v.expose()),
                ItemAction::Move { from, .. } => crate::gated_links::stored_refs(c, dek, env, from, &i.key)?,
                _ => continue,
            };
            if refs.iter().any(|r| r.env.is_some()) {
                written.push((i.path.as_str(), i.key.as_str(), refs));
            }
        }
        if written.is_empty() {
            return Ok(());
        }
        let slots: Vec<crate::gated_links::Slot<'_>> = written.iter().map(|(path, key, refs)| crate::gated_links::Slot { path, key, refs: Some(refs.clone()) }).collect();
        let mut held = std::collections::HashSet::new();
        for (l, to) in crate::gated_links::added(c, env, &slots)? {
            if !held.insert(l.digest(&env.project_id)) {
                continue;
            }
            caller.need_fresh_write(c, &to, "letting another environment's readers read values here")?;
            g.hold_in(c, caller, &env.project_id, &l, id, now)?;
        }
        Ok(())
    }

    pub fn review_request(&self, project: &str, slug: &str, id: &str, v: Verdict, caller: &Caller) -> Result<Request> {
        // A review decides for others: a person's own signed-in call (or the operator's), never a
        // token nor a call through roll MCP, here as at the gate, whatever path calls it.
        self.needs_session(caller, project, slug, "reviewing a change request")?;
        let mut st = self.standing_for(project, slug, caller)?;
        // Reviews from before `person` are read as their reviewer's person now, and stored so.
        // Nothing is told from this read: the write below decides.
        if let Ok(r) = self.db.read(|c| load(c, &envs::by_slug(c, project, slug)?, id)) {
            st.people = self.people(&r);
        }
        // Admin where the request changes things (checked per folder below, before anything about
        // the request is told): a folder's own admin reviews its folder's requests, without a read
        // of the whole environment.
        if !["approve", "reject"].contains(&v.verdict.as_str()) {
            return Err(Error::BadRequest("verdict is approve or reject".into()));
        }
        names::comment(&v.comment)?;
        self.project(project)?;
        let now = self.db.now_ms()?;
        let me = self.approver_of(caller);
        // A review decides for others: its admin is the reviewer's standing role, never a
        // time-boxed elevation (D16).
        let standing = self.standing_caller(caller, project)?;
        self.db.write(|c| {
            let env = envs::by_slug(c, project, slug)?;
            let r = load(c, &env, id)?;
            let changed: Vec<ItemDiff> = from_json(&r.items);
            if changed.is_empty() {
                standing.need(Action::Admin, &Scope::env(project, slug))?;
            }
            for i in &changed {
                standing.need(Action::Admin, &Scope::at(project, slug, &i.path))?;
            }
            // A reject is a review like any other: while the request isn't applied or closed, a
            // reviewer may change theirs, and the request follows.
            if !["open", "approved", "rejected"].contains(&r.state.as_str()) {
                return Err(Error::Conflict("conflict", format!("{id} is {}", r.state)));
            }
            // Who the review is recorded as: an admin's session as its person (`usr_…`), so their
            // approval counts only while they're an admin (`admin_now`); the operator itself as
            // `operator`, a token as itself. It counts as `me`, the person behind it: never the
            // author's own (by session or by token), once per person. A request from before
            // `person` is its `by`'s, recorded either way.
            let who = caller.did();
            if r.author(&st) == me || (r.person.is_none() && (r.by == who || r.by == caller.principal)) {
                return Err(Error::Forbidden("the author of a request can't review it (an admin can apply it with bypass)".into()));
            }
            let gates = request_gates(c, &env, &r)?;
            // A folder's admin approves for its folder's gate, never for the environment's.
            let may: Vec<Option<String>> = gates
                .iter()
                .filter(|g| {
                    let scope = match &g.path {
                        Some(p) => Scope::at(project, slug, p),
                        None => Scope::env(project, slug),
                    };
                    standing.allows(Action::Admin, &scope) && crate::folder_policy::may_review(std::slice::from_ref(g), who, &st)
                })
                .map(|g| g.path.clone())
                .collect();
            if may.is_empty() {
                return Err(Error::Forbidden(format!("{who} isn't an approver of what {id} changes")));
            }
            let mut reviews: Vec<Review> = from_json(&r.reviews);
            for x in reviews.iter_mut().filter(|x| x.person.is_none()) {
                x.person = st.people.get(&x.by).cloned();
            }
            reviews.retain(|x| st.who(x) != me);
            reviews.push(Review { by: who.to_string(), verdict: v.verdict.clone(), comment: v.comment.clone(), at: now, gates: Some(may), person: Some(me.clone()) });
            let state = if reviews.iter().any(|x| x.verdict == "reject") {
                "rejected"
            } else if crate::folder_policy::satisfied(&gates, &reviews, r.author(&st), &st) {
                "approved"
            } else {
                "open"
            };
            c.execute("UPDATE requests SET reviews = ?, state = ? WHERE id = ?", params![json(&reviews), state, id])?;
            let (action, summary) = (format!("request.{}", v.verdict), format!("{} {id}", if v.verdict == "approve" { "approved" } else { "rejected" }));
            // Decided once its state moves: an approval that leaves it waiting on more isn't.
            match state {
                "open" => audit::record(c, self.keys()?, project, caller, &action, Some(slug), Some(&r.path), &[], &summary, now)?,
                _ => {
                    let event = crate::events::Event::new(crate::events::Kind::RequestDecided, serde_json::json!({ "request": id, "type": "change", "state": state }));
                    audit::record_event(c, self.keys()?, project, caller, &action, Some(slug), Some(&r.path), &[], &summary, now, event)?
                }
            }
            view(c, &env, load(c, &env, id)?, &st, caller)
        })
    }

    /// A person's own call for others (`what`: applying or rolling back without approval), as #1807
    /// made reviewing: their signed-in session or the operator's token decides it, never a token
    /// of any kind (their own, `roll login`'s, an agent's, a workload's), nor a call through roll's
    /// MCP server, even on their session. 403 `needs_session`, saying where to do it signed in.
    pub(crate) fn needs_session(&self, caller: &Caller, project: &str, slug: &str, what: &str) -> Result<()> {
        self.needs_session_at(caller, &format!("/dashboard/projects/{project}/secrets?env={slug}&tab=requests"), what)
    }

    /// [`Secrets::needs_session`], pointing at dashboard page `page` (`/app/…`).
    pub(crate) fn needs_session_at(&self, caller: &Caller, page: &str, what: &str) -> Result<()> {
        if caller.in_session() {
            return Ok(());
        }
        let page = self.web_url.as_ref().map(|w| format!(": do it signed in, at {}{page}", w.trim_end_matches('/'))).unwrap_or_else(|| ": do it signed in, in the dashboard".into());
        Err(Error::NeedsSession(format!("{what} needs your signed-in session, never a token or a call through roll MCP{page}")))
    }

    /// What decides who may act later, and outlasts the call (D16): who must approve an
    /// environment's or a folder's changes and who may skip that (protection, approvers, `bypass`),
    /// who may push past the leak hook (break-glass), what rules naming an environment reach (its
    /// slug). The caller's standing rules decide it at `at` (an hour's elevation does the work,
    /// never leaves a lasting change of who may act), from their own signed-in session or the
    /// operator's token, never a token of any kind nor a call through roll's MCP server. Asked by the functions that make each change,
    /// so every path to one (a route, a restore) asks it, not only the gate's rows.
    pub(crate) fn decides_for_others(&self, caller: &Caller, at: &Scope<'_>, page: &str, what: &str) -> Result<()> {
        if !self.standing_allows(caller, Action::Admin, at)? {
            return Err(Error::Forbidden(format!("{what} takes an admin's own role here: a time-boxed elevation does the work, never decides for others")));
        }
        self.needs_session_at(caller, page, what)
    }

    /// Apply an approved request (or any open one, with `bypass` and `admin`) as one change.
    /// `bypass` takes a reason, audited with it when the bypass skips approvals.
    pub fn apply_request(&self, project: &str, slug: &str, id: &str, bypass: Option<&str>, caller: &Caller) -> Result<Request> {
        caller.need(Action::Write, &Scope::env(project, slug))?;
        let reason = match bypass {
            Some(why) => {
                caller.need(Action::Admin, &Scope::env(project, slug))?;
                // A bypass decides for the approvers: an elevation never does (D16).
                if !self.standing_allows(caller, Action::Admin, &Scope::env(project, slug))? {
                    return Err(Error::Forbidden("applying without approval takes an admin's own role here: a time-boxed elevation does the work, never decides for others".into()));
                }
                self.needs_session(caller, project, slug, "applying a change request without approval")?;
                self.on_bypass_list(project, slug, caller)?;
                Some(names::bypass_reason(Some(why))?)
            }
            None => None,
        };
        let bypass = reason.is_some();
        let without = |id: &str| format!("applied {id} without approval: {}", reason.as_deref().unwrap_or_default());
        let dek = self.project(project)?;
        let (_, r, gates) = self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            let r = load(c, &env, id)?;
            // As the policies are now: one added after the approvals still has to be met.
            let gates = request_gates(c, &env, &r)?;
            Ok::<_, Error>((env, r, gates))
        })?;
        // Approvals count as their approvers are now: one removed from the project, or no longer
        // its admin there, doesn't.
        let mut st = self.standing(project, slug, Some((&gates, &from_json::<Vec<Review>>(&r.reviews))));
        st.people = self.people(&r);
        let met = crate::folder_policy::satisfied(&gates, &from_json::<Vec<Review>>(&r.reviews), r.author(&st), &st);
        match r.state.as_str() {
            "approved" if met || bypass => {}
            "open" if bypass => {}
            "approved" | "open" => return Err(Error::Conflict("approval_required", format!("{id} doesn't have the approvals what it changes needs ({} so far)", approvals(&gates, &from_json::<Vec<Review>>(&r.reviews), r.author(&st), &st)))),
            s => return Err(Error::Conflict("conflict", format!("{id} is {s}"))),
        }
        self.author_still_may(project, slug, &r)?;
        // An approval held for its author counts as its approver is now, as the request's own
        // approvals do: one who can no longer decide it leaves the request stale.
        if let Some((approval, by)) = self.held_approvers_gone(project, id)?.into_iter().next() {
            self.mark_stale(&r)?;
            return Err(Error::Conflict("stale", format!("{by}, who approved {approval} (the lasting approval {id} holds for its author), can no longer approve reveals there: it isn't spent on their word; its author asks for a new approval and opens a new request")));
        }
        if r.action.as_deref() == Some(DELETE_ENVIRONMENT) {
            return self.apply_env_delete(project, slug, r, bypass.then(|| without(id)), &st, caller);
        }
        if r.action.as_deref() == Some(ROTATE) {
            return self.apply_rotate(project, slug, r, bypass.then(|| without(id)), &st, caller);
        }
        let ops: Vec<StoredOp> = serde_json::from_slice(&r.ops).map_err(|_| Error::Internal("a request's operations aren't JSON".into()))?;
        let mut items = Vec::with_capacity(ops.len());
        for (n, o) in ops.iter().enumerate() {
            let action = if o.delete {
                ItemAction::Delete { retire_now: o.retire_now }
            } else if let Some(from) = &o.moved_from {
                ItemAction::Move { from: from.clone(), replace: o.replace }
            } else {
                let value = match &o.value {
                    Some(b) => Some(dek.open(&request_aad(id, n), &STANDARD.decode(b).map_err(|_| Error::Internal("a pending value isn't base64".into()))?)?),
                    None => None::<Value>,
                };
                ItemAction::Set { value, comment: o.comment.clone(), tags: o.tags.clone(), link: o.link.clone(), link_state: None, expires_at: o.expires_at }
            };
            // Opened before personal values were a person's: it would write one nobody owns.
            if crate::access::unowned(&o.owner) {
                return Err(Error::Conflict("stale", format!("{id} changes a personal value of the operator account, which nobody owns any more: whoever opened it opens a new request from their own session")));
            }
            // Opened before requests stopped taking personal values: its reviewers approved a
            // key they can no longer see, so it isn't applied on their word.
            if !o.owner.is_empty() {
                return Err(Error::Conflict("stale", format!("{id} sets a personal value, which a change request no longer carries: its author sets {} directly (it needs no approval) and opens a new request for the rest", o.key)));
            }
            items.push(Item { path: o.path.clone(), key: o.key.clone(), owner: o.owner.clone(), action });
        }
        caller.kept_items(project, slug, &items)?;
        let message = if r.message.is_empty() { format!("applied {id}") } else { format!("{} ({id})", r.message) };
        // Not with bypass: that's the applier's own admin.
        let admins = if bypass { BTreeMap::new() } else { self.approving_admins(project, slug, &from_json::<Vec<Review>>(&r.reviews), &items) };
        let prepared = self.prepare(project, slug, &items, caller)?;
        // A link into an environment that asks for approved reveals it adds is its author's: made
        // under their lasting approval for exactly it, never the applier's (who may wait on no one).
        let author_gate = self.author_gate(&r);
        let gone = match (r.by.strip_prefix("token:"), &self.grants) {
            (Some(token), Some(_)) => self.grant_now(token)?.is_none(),
            _ => false,
        };
        let author = crate::gated_links::Maker { by: &r.by, gate: author_gate.as_deref(), present: false, held: Some(id), gone };
        // A link the request adds spends its author's lasting approval: whose approvers stand is
        // looked up first, outside the write.
        if let Some(g) = author_gate.as_deref() {
            g.prime_lasting(project)?;
        }
        let now = self.db.now_ms()?;
        // One transaction: the request is still in the state it was read in, no key it touches
        // changed since it was opened, the change, and the request marked applied.
        let res = self.db.write(|c| {
            let kept = self.still_reached_all(c, project, slug, &prepared)?;
            let env = envs::by_slug(c, project, slug)?;
            let current = load(c, &env, id)?;
            if current.state != r.state {
                return Err(Error::Conflict("conflict", format!("{id} is {} now", current.state)));
            }
            // The gates as they are in this transaction: a policy added since the read counts.
            let met = crate::folder_policy::satisfied(&request_gates(c, &env, &current)?, &from_json::<Vec<Review>>(&current.reviews), current.author(&st), &st);
            if !met && !bypass {
                return Err(Error::Conflict("approval_required", format!("{id} doesn't have the approvals what it changes needs")));
            }
            // Every slot an item reads: a move's source too, so what moves is what was approved.
            for i in prepared.items.iter().flat_map(|i| [i.clone(), i.as_read()]) {
                let newer: i64 = c.query_row(
                    "SELECT COUNT(*) FROM versions WHERE env_id = ? AND path = ? AND key = ? AND owner = ? AND seq > ?",
                    params![env.id, i.path, i.key, i.owner, r.base_seq],
                    |x| x.get(0),
                )?;
                if newer > 0 {
                    return Err(Error::Conflict("stale", format!("{} changed after {id} was opened: open a new request", i.key)));
                }
            }
            let (change, diffs) = crate::write::apply_approved(c, &dek, self.keys()?, &env, &kept, crate::write::Via::Request, &message, caller, now, &admins, Some(&author))?;
            let seq = (!diffs.is_empty()).then_some(change.seq);
            c.execute("UPDATE requests SET state = 'applied', applied_seq = ? WHERE id = ? AND state = ?", params![seq, id, r.state])?;
            drop_values(c, id)?;
            if bypass && !met {
                audit::record(c, self.keys()?, project, caller, "approval.bypass", Some(slug), Some(&r.path), &[], &without(id), now)?;
            }
            Ok(())
        });
        if let Err(e) = res {
            self.discard(project, &prepared);
            if matches!(e, Error::Conflict("stale", _)) {
                self.db.write(|c| {
                    if c.execute("UPDATE requests SET state = 'stale' WHERE id = ? AND state = ?", [id, r.state.as_str()])? == 1 {
                        drop_values(c, id)?;
                    }
                    Ok::<_, Error>(())
                })?;
            }
            return Err(e);
        }
        self.settle(&prepared);
        self.revoke_retired_now(project, slug, &prepared.items);
        self.request(project, slug, id, caller)
    }

    /// Whether whoever opened `r` may still make each change it carries, as they are now (their
    /// person, a person's token standing for them even once it ends: `registration_reaches`): the
    /// approvers vouched for a change from someone on the team. One who left, was narrowed or
    /// demoted, or whose token (with no person) was revoked: 409 `stale`, and the request is marked
    /// so, whatever its approvals or a bypass. What roll itself opened (a leak's rotation) stands.
    fn author_still_may(&self, project: &str, slug: &str, r: &RequestRow) -> Result<()> {
        if r.action.as_deref() == Some(ROTATE) {
            return Ok(());
        }
        let delete = r.action.as_deref() == Some(DELETE_ENVIRONMENT);
        let ops: Vec<StoredOp> = if delete { vec![] } else { serde_json::from_slice(&r.ops).map_err(|_| Error::Internal("a request's operations aren't JSON".into()))? };
        let mut needs: Vec<(Action, Scope<'_>)> = ops.iter().flat_map(|o| std::iter::once(o.path.as_str()).chain(o.moved_from.as_deref()).map(move |p| (Action::Write, Scope::at(project, slug, p).key(&o.key)))).collect();
        // And what else opening it asked (`Secrets::check_items`): what a delete, a move or a link
        // takes goes with the role too.
        for o in &ops {
            let at = Scope::at(project, slug, &o.path).key(&o.key);
            if o.delete || o.replace {
                needs.push((Action::Delete, at));
            }
            if matches!(o.link, Some(Some(_))) {
                needs.push((Action::Admin, at));
            }
            if let Some(from) = &o.moved_from {
                let there = Scope::at(project, slug, from).key(&o.key);
                needs.extend([(Action::Reveal, there), (Action::Delete, there)]);
            }
        }
        if delete {
            needs.push((Action::Delete, Scope::env(project, slug)));
        }
        if needs.is_empty() {
            return Ok(());
        }
        let author = r.person.as_deref().unwrap_or(&r.by);
        if self.registration_reaches(author, &needs)? {
            return Ok(());
        }
        let id = &r.id;
        self.mark_stale(r)?;
        Err(Error::Conflict("stale", format!("{author}, who opened {id}, may no longer make the changes it carries in {slug} (they left the project, or their role there was narrowed): it isn't applied on their word; someone who may opens a new request")))
    }

    /// `r` marked stale (from the state it was read in), its values dropped.
    fn mark_stale(&self, r: &RequestRow) -> Result<()> {
        self.db.write(|c| {
            if c.execute("UPDATE requests SET state = 'stale' WHERE id = ? AND state = ?", [r.id.as_str(), r.state.as_str()])? == 1 {
                drop_values(c, &r.id)?;
            }
            Ok::<_, Error>(())
        })
    }

    /// With a `bypass` list on the environment's protection, only those on it apply without
    /// approval: the person behind the caller, named, in a named group, or with a named role or
    /// higher (as they are now). Without one, any standing admin there, as before.
    /// Asked of every bypass (a request's, a rollback's): a session's step-up comes first.
    pub(crate) fn on_bypass_list(&self, project: &str, slug: &str, caller: &Caller) -> Result<()> {
        caller.need_fresh(project, Some(slug), "applying a change without its approvals")?;
        let env = self.db.read(|c| envs::by_slug(c, project, slug))?;
        let Some(list) = &env.bypass else { return Ok(()) };
        let me = self.approver_of(caller);
        let st = self.standing(project, slug, None);
        let on = list.iter().any(|a| match a.strip_prefix("group:") {
            Some(group) => crate::access::is_person(&me) && self.workspace.in_group(group, &me).unwrap_or(false),
            None => crate::folder_policy::named(a, &me, &st),
        });
        if !on {
            return Err(Error::Forbidden(format!("only those on {slug}'s bypass list apply a change there without its approvals")));
        }
        Ok(())
    }

    /// Ask the reviewers again after a reject: every review is dropped, approvals as well as
    /// rejects, so the request is open again and every approver decides it anew (a reject is a
    /// veto its author can't step around), and its approvers are mailed again. Its author reopens
    /// it, or a standing admin from their session ([`Secrets::decides_for_others`]: discarding
    /// others' reviews is a decision for them).
    pub fn reopen_request(&self, project: &str, slug: &str, id: &str, caller: &Caller) -> Result<Request> {
        let mut st = self.standing_for(project, slug, caller)?;
        caller.need(Action::Write, &Scope::env(project, slug))?;
        self.project(project)?;
        let me = self.approver_of(caller);
        let authored = |r: &RequestRow, st: &Standing| r.by == caller.principal || r.author(st) == me;
        let r = self.db.read(|c| load(c, &envs::by_slug(c, project, slug)?, id))?;
        st.people = self.people(&r);
        let theirs = authored(&r, &st);
        if !theirs {
            self.decides_for_others(caller, &Scope::env(project, slug), &format!("/dashboard/projects/{project}/secrets?env={slug}&tab=requests"), "reopening someone else's change request")?;
        }
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let env = envs::by_slug(c, project, slug)?;
            let r = load(c, &env, id)?;
            if authored(&r, &st) != theirs {
                return Err(Error::Conflict("conflict", format!("{id} changed meanwhile: try again")));
            }
            if r.state != "rejected" {
                return Err(Error::Conflict("conflict", format!("{id} is {}: only a rejected request is reopened", r.state)));
            }
            // Every gate takes one approval at least, so with none it's open.
            let gates = request_gates(c, &env, &r)?;
            let round: i64 = c.query_row("SELECT round FROM requests WHERE id = ?", [id], |x| x.get(0))?;
            c.execute("UPDATE requests SET reviews = '[]', state = 'open', round = ? WHERE id = ? AND state = 'rejected'", params![round + 1, id])?;
            // A hold is made only when a request is opened, by its author's own write: the one it
            // lost when it was rejected isn't taken back by whoever reopens it.
            crate::reveal_requests::let_go(c, id)?;
            let event = crate::events::Event::new(crate::events::Kind::RequestPending, serde_json::json!({ "request": id, "type": "change" }));
            audit::record_event(c, self.keys()?, project, caller, "request.reopen", Some(slug), Some(&r.path), &[], &format!("reopened {id}: its reviews are cleared, every approver decides it again"), now, event)?;
            queue_mails(c, &env, id, round + 1, &mailed(&gates, r.author(&st), &st), now)?;
            view(c, &env, load(c, &env, id)?, &st, caller)
        })
    }

    /// Send the queued mails of requests that wait on someone (`MAILS`), each claimed before it
    /// goes: one per request, round and person. A request decided since isn't mailed. Names,
    /// the message and a link, never a value. Best effort, as an elevation's: a failed send isn't
    /// retried.
    pub(crate) fn send_request_mails(&self, notifier: &dyn crate::notifications::Notifier) -> Result<usize> {
        if !notifier.mail_on() {
            return Ok(0);
        }
        let due: Vec<(String, i64, String, String, String)> = self.db.read(|c| {
            c.query("SELECT request_id, round, user_id, project_id, env_id FROM request_mails WHERE sent_at IS NULL ORDER BY queued_at LIMIT 100", params![], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        })?;
        let mut sent = 0;
        for (id, round, user, project, env_id) in due {
            let now = self.db.now_ms()?;
            let claimed = self.db.write(|c| c.execute("UPDATE request_mails SET sent_at = ? WHERE request_id = ? AND round = ? AND user_id = ? AND sent_at IS NULL", params![now, id, round, user]))?;
            if claimed != 1 {
                continue;
            }
            // A reveal request (reveal_requests.rs) waits on its approvers the same way, its
            // approvers hear at once when approved reveals end, and its person when its approval
            // is withdrawn.
            if id.starts_with("rvr_") || id.starts_with("rvo:") || id.starts_with("rvw:") || id.starts_with("lse:") {
                let mail = match self.mail_reader(&user) {
                    Ok(Some(reader)) if id.starts_with("rvo:") => self.reveal_approval_off_mail(&id, &env_id, &project, &reader),
                    Ok(Some(reader)) if id.starts_with("rvw:") => self.reveal_withdrawn_mail(&id, &env_id, &project, &reader),
                    // A lasting approval's end, a week before (lasting.rs).
                    Ok(Some(reader)) if id.starts_with("lse:") => self.lasting_end_mail(&id, &env_id, &project, &reader),
                    Ok(Some(reader)) => self.reveal_request_mail(&id, &env_id, &project, &reader),
                    Ok(None) => Ok(None),
                    Err(e) => Err(e),
                };
                match mail {
                    Ok(Some((subject, text))) => match notifier.mail(&user, &subject, &text) {
                        Ok(()) => sent += 1,
                        Err(e) => tracing::warn!(%project, request = %id, "mailing a reveal request's approver failed: {e}"),
                    },
                    Ok(None) => {}
                    Err(e) => tracing::warn!(%project, request = %id, "looking up a reveal request's approver before mailing them failed, so they aren't mailed: {e}"),
                }
                continue;
            }
            let Some((env, r)) = self.db.read(|c| {
                let Ok(env) = envs::by_id(c, &env_id) else { return Ok::<_, Error>(None) };
                Ok(load(c, &env, &id).ok().map(|r| (env, r)))
            })?
            else {
                continue;
            };
            if !["open", "approved"].contains(&r.state.as_str()) {
                continue;
            }
            // Only to who may still read what it changes, as they are now (mail can wait), naming
            // only the keys in folders they may read: an approver who left the project, or a
            // folder's approver, hears nothing of the rest.
            let reader = match self.mail_reader(&user) {
                Ok(Some(r)) => r,
                Ok(None) => continue,
                Err(e) => {
                    tracing::warn!(%project, request = %id, "looking up a request's approver before mailing them failed, so they aren't mailed: {e}");
                    continue;
                }
            };
            let all: Vec<ItemDiff> = from_json(&r.items);
            let items: Vec<ItemDiff> = all.iter().filter(|i| readable(&reader, &project, &env.slug, i)).cloned().collect();
            if !reader.allows(Action::Read, &Scope::at(&project, &env.slug, &r.path)) || (items.is_empty() && !all.is_empty()) {
                continue;
            }
            let project_name = self.workspace.get(roll_workspace::Scope::All, &project).map(|p| p.name).unwrap_or_else(|_| project.clone());
            let mut keys: Vec<&str> = items.iter().map(|i| i.key.as_str()).collect();
            keys.dedup();
            let named = if keys.len() > 10 { format!("{} and {} more", keys[..10].join(", "), keys.len() - 10) } else { keys.join(", ") };
            let message: String = r.message.chars().filter(|c| !c.is_control()).take(200).collect();
            let link = match &self.web_url {
                Some(w) => format!("Review it at {}/dashboard/projects/{project}/secrets?env={}&tab=requests&request={id}.", w.trim_end_matches('/'), env.slug),
                None => "Review it in the dashboard's Requests.".into(),
            };
            let at = if r.path == "/" { String::new() } else { format!(":{}", r.path) };
            let ttl = env.approval_ttl_days;
            // A rotation's and an environment's delete say what they do (their message is roll's
            // own); the rest, the author's message.
            let (subject, text) = match r.action.as_deref() {
                Some(DELETE_ENVIRONMENT) => (
                    format!("Deleting {} in {project_name} waits on your approval", env.slug),
                    format!("{} asks to delete the environment {} in {project_name}. {link} An approval counts for {ttl} days.\n", r.shown_by(), env.slug),
                ),
                Some(ROTATE) => (
                    format!("Rotating a leaked key in {} of {project_name} waits on your approval", env.slug),
                    format!("{named}'s value leaked: rotating it in {project_name}, {}{at} needs approval. {link} An approval counts for {ttl} days.\n", env.slug),
                ),
                _ => {
                    let said = if message.is_empty() { String::new() } else { format!(" (\"{message}\")") };
                    (
                        format!("A change to {} in {project_name} waits on your approval", env.slug),
                        format!("{} asks to change {named} in {project_name}, {}{at}{said}. {link} An approval counts for {ttl} days.\n", r.shown_by(), env.slug),
                    )
                }
            };
            match notifier.mail(&user, &subject, &text) {
                Ok(()) => sent += 1,
                Err(e) => tracing::warn!(%project, request = %id, "mailing a request's approver failed: {e}"),
            }
        }
        Ok(sent)
    }

    /// Who `user` is now, for what a mail to them may say: an admin account, or their standing
    /// rules (a member's role; nothing once they've left), or `None` once they can't sign in.
    fn mail_reader(&self, user: &str) -> Result<Option<Caller>> {
        let Some(p) = self.person(user)? else { return Ok(None) };
        if p.admin {
            return Ok(Some(Caller::admin(user)));
        }
        Ok(Some(Caller::person(user, std::sync::Arc::new(self.standing_grants_now(user)?))))
    }

    pub fn close_request(&self, project: &str, slug: &str, id: &str, caller: &Caller) -> Result<Request> {
        let st = self.standing_for(project, slug, caller)?;
        caller.need(Action::Write, &Scope::env(project, slug))?;
        self.project(project)?;
        let now = self.db.now_ms()?;
        let me = self.approver_of(caller);
        // Someone else's request is closed by an admin there on their standing role (D16).
        let admin = self.standing_allows(caller, Action::Admin, &Scope::env(project, slug))?;
        self.db.write(|c| {
            let env = envs::by_slug(c, project, slug)?;
            let r = load(c, &env, id)?;
            if r.by != caller.principal && r.author(&st) != me && !admin {
                return Err(Error::Forbidden("only the author or an admin closes a request".into()));
            }
            if ["applied", "closed"].contains(&r.state.as_str()) {
                return Err(Error::Conflict("conflict", format!("{id} is {}", r.state)));
            }
            c.execute("UPDATE requests SET state = 'closed' WHERE id = ?", [id])?;
            drop_values(c, id)?;
            let event = crate::events::Event::new(crate::events::Kind::RequestDecided, serde_json::json!({ "request": id, "type": "change", "state": "closed" }));
            audit::record_event(c, self.keys()?, project, caller, "request.close", Some(slug), Some(&r.path), &[], &format!("closed {id}"), now, event)?;
            view(c, &env, load(c, &env, id)?, &st, caller)
        })
    }
}

impl Secrets {
    /// A protected environment's delete, as a change request with its approvals (the confirm and
    /// the checks are done): applied, it's kept for the window like any other delete.
    pub(crate) fn request_env_delete(&self, project: &str, env: &EnvRow, caller: &Caller) -> Result<Request> {
        let st = self.standing(project, &env.slug, None);
        let id = names::new_id("req", 12);
        let message = format!("delete the environment {}", env.slug);
        let now = self.db.now_ms()?;
        let author = self.approver_of(caller);
        self.db.write(|c| {
            let env = envs::by_slug(c, project, &env.slug)?;
            let open: Option<String> = c.query_row("SELECT id FROM requests WHERE env_id = ? AND action = ? AND state IN ('open', 'approved')", params![env.id, DELETE_ENVIRONMENT], |r| r.get(0)).optional()?;
            if let Some(open) = open {
                return Err(Error::Conflict("conflict", format!("{open} already asks to delete {}", env.slug)));
            }
            let base_seq: i64 = c.query_row("SELECT seq FROM projects WHERE project_id = ?", [project], |r| r.get(0))?;
            c.execute(
                &format!("INSERT INTO requests ({COLUMNS}, project_id) VALUES (?, ?, '/', ?, ?, ?, ?, 'open', ?, '[]', '[]', NULL, ?, NULL, ?, ?)"),
                params![id, env.id, message, caller.did(), now, base_seq, "[]".as_bytes().to_vec(), DELETE_ENVIRONMENT, author, project],
            )?;
            audit::record(c, self.keys()?, project, caller, "request.open", Some(&env.slug), Some("/"), &[], &format!("opened {id}: delete the environment {}", env.slug), now)?;
            let notify: Option<i64> = c.query_row("SELECT 1 FROM environments WHERE id = ? AND notify_url IS NOT NULL", [&env.id], |r| r.get(0)).optional()?;
            if notify.is_some() {
                let link = self.web_url.as_ref().map(|w| format!("{}/dashboard/projects/{project}/secrets?env={}", w.trim_end_matches('/'), env.slug));
                crate::notices::queue(c, project, &env.id, &env.slug, &id, caller.did(), &message, &[], link, now)?;
            }
            let row = load(c, &env, &id)?;
            mail_approvers(c, &env, &row, &author, &st, now)?;
            view(c, &env, row, &st, caller)
        })
    }

    /// A leaked key's rotation as a change request, in the leak's write (`c`): the environment, or
    /// the key's folder, needs approvals, and a rotation is a change like any other there. Its
    /// one item is the key, `rotated`; nothing is issued until it's applied, and only while the
    /// key is still on `credential`, the one that leaked. `st`: the project's standing, looked up
    /// before the write, for who is mailed.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_rotate_request(&self, c: &Conn<'_>, project: &str, env: &EnvRow, path: &str, key: &str, credential: &str, by: &Caller, st: &Standing, now: i64) -> Result<String> {
        let id = names::new_id("req", 12);
        let message = format!("rotate {key}: its value leaked");
        let item = ItemDiff { key: key.to_string(), path: path.to_string(), kind: SecretType::Shared, what: vec!["rotated".into()], from_fp: None, to_fp: None, owner: String::new() };
        let base_seq: i64 = c.query_row("SELECT seq FROM projects WHERE project_id = ?", [project], |r| r.get(0))?;
        c.execute(
            &format!("INSERT INTO requests ({COLUMNS}, project_id, credential) VALUES (?, ?, ?, ?, ?, ?, ?, 'open', ?, ?, '[]', NULL, ?, NULL, ?, ?, ?)"),
            params![id, env.id, path, message, by.did(), now, base_seq, "[]".as_bytes().to_vec(), json(&[item]), ROTATE, by.made_by(), project, credential],
        )?;
        let keys = [key.to_string()];
        let event = crate::events::Event::new(crate::events::Kind::RequestPending, serde_json::json!({ "request": id, "type": "change" }));
        audit::record_event(c, self.keys()?, project, by, "request.open", Some(&env.slug), Some(path), &keys, &format!("opened {id}: {message}"), now, event)?;
        let notify: Option<i64> = c.query_row("SELECT 1 FROM environments WHERE id = ? AND notify_url IS NOT NULL", [&env.id], |r| r.get(0)).optional()?;
        if notify.is_some() {
            let link = self.web_url.as_ref().map(|w| format!("{}/dashboard/projects/{project}/secrets?env={}", w.trim_end_matches('/'), env.slug));
            crate::notices::queue(c, project, &env.id, &env.slug, &id, by.did(), &message, &keys, link, now)?;
        }
        mail_approvers(c, env, &load(c, env, &id)?, by.made_by(), st, now)?;
        Ok(id)
    }

    /// Apply an approved rotation request: claimed (marked applied) in a write, then rotated
    /// outside it; a rotation that fails gives the request back as it was. A key no longer on the
    /// credential that leaked was rotated meanwhile: the request is applied as `already rotated`,
    /// and nothing is issued (the credential it's on now never leaked).
    /// `bypass`: the audit row's summary when it skips approvals.
    fn apply_rotate(&self, project: &str, slug: &str, r: RequestRow, bypass: Option<String>, st: &Standing, caller: &Caller) -> Result<Request> {
        let item = from_json::<Vec<ItemDiff>>(&r.items).into_iter().next().ok_or_else(|| Error::Internal("a rotation request names no key".into()))?;
        let id = r.id.clone();
        let now = self.db.now_ms()?;
        let superseded = self.db.write(|c| {
            let env = envs::by_slug(c, project, slug)?;
            let current = load(c, &env, &id)?;
            if current.state != r.state {
                return Err(Error::Conflict("conflict", format!("{id} is {} now", current.state)));
            }
            let met = crate::folder_policy::satisfied(&request_gates(c, &env, &current)?, &from_json::<Vec<Review>>(&current.reviews), current.author(st), st);
            if !met && bypass.is_none() {
                return Err(Error::Conflict("approval_required", format!("{id} doesn't have the approvals what it changes needs")));
            }
            let outcome = superseded_by(c, &env, &id, &item.path, &item.key)?.map(|version| format!("already rotated ({} is on another credential since the leak, at version {version})", item.key));
            c.execute("UPDATE requests SET state = 'applied', outcome = ? WHERE id = ? AND state = ?", params![outcome, id, r.state])?;
            if let (Some(summary), false) = (&bypass, met) {
                audit::record(c, self.keys()?, project, caller, "approval.bypass", Some(slug), Some(&r.path), &[], summary, now)?;
            }
            if let Some(outcome) = &outcome {
                audit::record(c, self.keys()?, project, caller, "request.apply", Some(slug), Some(&r.path), std::slice::from_ref(&item.key), &format!("applied {id}: {outcome}; nothing issued"), now)?;
            }
            Ok::<_, Error>(outcome.is_some())
        })?;
        if superseded {
            return self.request(project, slug, &id, caller);
        }
        // As whoever applies it: `rotate_now` asks their rights before a revocation at a source.
        match self.rotate_leaked(project, slug, &item.path, &item.key, caller, true) {
            Ok(applied) => {
                let seq = applied.change.map(|c| c.seq);
                // A leak rotation like a report's: the key isn't rotated for a leak again within the hour.
                self.db.write(|c| {
                    c.execute("UPDATE requests SET applied_seq = ? WHERE id = ?", params![seq, id])?;
                    c.execute("UPDATE leak_rotations SET state = 'rotated', at = ? WHERE request_id = ?", params![now, id])
                })?;
            }
            Err(e) => {
                self.db.write(|c| c.execute("UPDATE requests SET state = ? WHERE id = ? AND state = 'applied'", [r.state.as_str(), id.as_str()]))?;
                return Err(e);
            }
        }
        self.request(project, slug, &id, caller)
    }

    /// Apply an approved request to delete its environment: the environment is kept for the
    /// window, and the request marked applied in the same write.
    /// `bypass`: the audit row's summary when it skips approvals.
    fn apply_env_delete(&self, project: &str, slug: &str, r: RequestRow, bypass: Option<String>, st: &Standing, caller: &Caller) -> Result<Request> {
        caller.need(Action::Delete, &Scope::env(project, slug))?;
        let env = self.db.read(|c| envs::by_slug(c, project, slug))?;
        let id = r.id.clone();
        let now = self.db.now_ms()?;
        self.forget_environment(project, &env, caller, &|c| {
            let current = load(c, &env, &id)?;
            if current.state != r.state {
                return Err(Error::Conflict("conflict", format!("{id} is {} now", current.state)));
            }
            let met_now = crate::folder_policy::satisfied(&request_gates(c, &env, &current)?, &from_json::<Vec<Review>>(&current.reviews), current.author(st), st);
            if !met_now && bypass.is_none() {
                return Err(Error::Conflict("approval_required", format!("{id} doesn't have the approvals deleting {slug} needs")));
            }
            c.execute("UPDATE requests SET state = 'applied' WHERE id = ? AND state = ?", [id.as_str(), r.state.as_str()])?;
            if let (Some(summary), false) = (&bypass, met_now) {
                audit::record(c, self.keys()?, project, caller, "approval.bypass", Some(slug), Some("/"), &[], summary, now)?;
            }
            Ok(())
        })?;
        // The environment is deleted now: its request is read by id.
        self.db.read(|c| view(c, &env, load(c, &env, &id)?, st, caller))
    }

    /// The project's members' roles now and, for a request being applied, which of its reviewers
    /// still count for each gate, as they are now ([`Secrets::admin_now`]).
    pub(crate) fn standing(&self, project: &str, slug: &str, applying: Option<(&[crate::folder_policy::Gate], &[Review])>) -> Standing {
        let counts = applying.map(|(gates, reviews)| {
            let mut out = std::collections::HashSet::new();
            for r in reviews.iter().filter(|r| r.verdict == "approve") {
                for g in gates {
                    let at = match &g.path {
                        Some(p) => Scope::at(project, slug, p),
                        None => Scope::env(project, slug),
                    };
                    if self.admin_now(&r.by, &at) {
                        out.insert((r.by.clone(), g.path.clone()));
                    }
                }
            }
            out
        });
        Standing { counts, ..self.stand.standing(project, slug) }
    }

    /// [`Secrets::standing`] as `caller` reads a request: what it offers them (`may_review`,
    /// `waiting_on_you`) on their standing role, as `review_request` decides.
    fn standing_for(&self, project: &str, slug: &str, caller: &Caller) -> Result<Standing> {
        let mut st = self.standing(project, slug, None);
        st.viewer = Some(self.standing_caller(caller, project)?);
        Ok(st)
    }

    /// Group `g`'s members now (a `group:` approver), at most 5,000; none when it's gone.
    pub(crate) fn group_members_now(&self, g: &str) -> std::collections::HashSet<String> {
        self.stand.group_members_now(g)
    }

    /// Whether a reviewer's approval still stands as an admin's of `at`, as they are now (looked
    /// up on every apply, never cached): the operator always (an admin's session reviews as its
    /// person; an `operator` review recorded before that still counts); a person while they're an
    /// admin account or their session has admin there; a token while roll-access still has its
    /// grant and it allows admin there (a person's own within their session now); a workload
    /// identity's login while its own rule and its maker both reach admin there. A revoked token's
    /// approval, a demoted admin's, or a demoted person's token's, counts for nothing.
    pub(crate) fn admin_now(&self, by: &str, at: &Scope<'_>) -> bool {
        if by == "operator" {
            return true;
        }
        if let Some(id) = by.strip_prefix("token:") {
            // Without roll-access no token reaches here but the operator's (as `Secrets::maker`).
            let Some(grants) = &self.grants else { return true };
            return grants.grant(id).is_some_and(|g| self.grant_grants_as(&g, true).is_ok_and(|g| g.allows(Action::Admin, at)));
        }
        if crate::access::is_person(by) {
            return match self.person(by).ok().flatten() {
                None => false,
                // Their standing role: an elevation never makes them an approver (D16).
                Some(p) => p.admin || self.standing_grants_now(by).is_ok_and(|g| crate::access::Grants::allows(&g, Action::Admin, at)),
            };
        }
        if let Some(id) = by.strip_prefix("identity:")
            && !self.identity_allows(id, Action::Admin, at)
        {
            return false;
        }
        self.maker_reaches(by, &[(Action::Admin, *at)]).unwrap_or(false)
    }

    /// The reveal gate of `r`'s author, as it was when they opened it: a person's session (`by`
    /// the person) or a person's own token (`by` the token), whose lasting approvals count only
    /// from that credential. `None` for an author whose reveals wait on no one (the operator, a
    /// token with no person, a workload identity's login).
    fn author_gate(&self, r: &RequestRow) -> Option<std::sync::Arc<crate::reveal_requests::RevealGate>> {
        let person = r.person.clone().unwrap_or_else(|| self.approver(&r.by));
        (crate::access::is_person(&person) && (r.by == person || r.by.starts_with("token:"))).then(|| self.reveal_gate(&person, &r.by))
    }

    /// Who `caller` counts as on a change request, as its author or a reviewer: who made it
    /// ([`Caller::made_by`]: the person behind an admin's session or their own token, the maker a
    /// value request's answer acts as) as [`Secrets::approver`] reads it.
    pub(crate) fn approver_of(&self, caller: &Caller) -> String {
        self.approver(caller.made_by())
    }

    /// Who `by` counts as on a change request: the person at the end of its chain (a person's
    /// token, a workload identity's login: its maker's person), else itself (the operator, a
    /// consumer, a sync, a token that's gone). A token made without a person (the deployment's own
    /// token minted it) is its own approver: without sign-in those tokens are how people are told
    /// apart, and whoever holds the deployment's token can apply with bypass anyway (audited).
    pub(crate) fn approver(&self, by: &str) -> String {
        match self.maker(by) {
            Ok(crate::caller::Origin::Person(p)) => p,
            _ => by.to_string(),
        }
    }

    /// [`Standing::people`] for `r`: its reviews and author recorded before `person`.
    fn people(&self, r: &RequestRow) -> std::collections::HashMap<String, String> {
        let reviews: Vec<Review> = from_json(&r.reviews);
        let old = reviews.iter().filter(|x| x.person.is_none()).map(|x| x.by.as_str()).chain(r.person.is_none().then_some(r.by.as_str()));
        old.map(|by| (by.to_string(), self.approver(by))).collect()
    }

    /// For each folder of `items`, an approver of the request who is an admin of it now: an
    /// approved request opts that folder's keys in or out with their authority, not the
    /// applier's (`write::tag_change`). Reviewing took admin of every folder the request changes.
    fn approving_admins(&self, project: &str, slug: &str, reviews: &[Review], items: &[Item]) -> BTreeMap<String, String> {
        let folders: BTreeSet<&str> = items.iter().filter(|i| matches!(i.action, ItemAction::Set { tags: Some(_), .. })).map(|i| i.path.as_str()).collect();
        folders
            .into_iter()
            .filter_map(|f| reviews.iter().filter(|r| r.verdict == "approve").find(|r| self.admin_now(&r.by, &Scope::at(project, slug, f))).map(|r| (f.to_string(), r.by.clone())))
            .collect()
    }
}

/// The credential a leak's rotation request names (kept on the request; from its
/// `leak_rotations` claim for one opened before requests kept it).
fn leaked_credential(c: &Conn<'_>, id: &str) -> Result<Option<String>> {
    Ok(c.query_row("SELECT COALESCE(credential, (SELECT l.credential FROM leak_rotations l WHERE l.request_id = requests.id)) FROM requests WHERE id = ?", [id], |r| r.get::<_, Option<String>>(0)).optional()?.flatten())
}

/// The key's version when it's on another credential than the one rotation request `id` names
/// as leaked (it rotated meanwhile); `None` while it's still on it, or nothing can tell.
fn superseded_by(c: &Conn<'_>, env: &EnvRow, id: &str, path: &str, key: &str) -> Result<Option<i64>> {
    let Some(leaked) = leaked_credential(c, id)? else { return Ok(None) };
    let row: Option<(Option<String>, Option<String>, i64)> = c.query_row("SELECT link, link_state, version FROM secrets WHERE env_id = ? AND path = ? AND key = ? AND owner = ''", [&env.id, path, key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
    let Some((link, state, version)) = row else { return Ok(None) };
    let now = crate::leaks::credential_of("", link.as_deref(), state.as_deref(), path, key, |l| crate::read::generation(c, l))?;
    Ok((now.as_deref() != Some(leaked.as_str())).then_some(version))
}

/// A scheduled rotation (in its write, `c`) replaced `leaked`: every leak's rotation request still
/// waiting for it is applied as `already rotated`, with nothing issued, so approving one later
/// can't cut the new credential with no grace.
#[allow(clippy::too_many_arguments)]
pub(crate) fn close_superseded(c: &Conn<'_>, keys: &crate::crypto::Keyring, project: &str, env: &EnvRow, leaked: &str, version: i64, by: &Caller, now: i64) -> Result<()> {
    let waiting: Vec<(String, String, String)> = c.query(
        "SELECT id, path, items FROM requests WHERE env_id = ? AND action = ? AND state IN ('open', 'approved')
           AND COALESCE(credential, (SELECT l.credential FROM leak_rotations l WHERE l.request_id = requests.id)) = ?",
        params![env.id, ROTATE, leaked],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    for (id, path, items) in waiting {
        let keys_of: Vec<String> = from_json::<Vec<ItemDiff>>(&items).into_iter().map(|i| i.key).collect();
        let outcome = format!("already rotated (scheduled, to version {version})");
        c.execute("UPDATE requests SET state = 'applied', outcome = ? WHERE id = ? AND state IN ('open', 'approved')", params![outcome, id])?;
        let event = crate::events::Event::new(crate::events::Kind::RequestDecided, serde_json::json!({ "request": id, "type": "change", "state": "applied" }));
        audit::record_event(c, keys, project, by, "request.apply", Some(&env.slug), Some(&path), &keys_of, &format!("applied {id}: {outcome}; nothing issued"), now, event)?;
    }
    Ok(())
}
