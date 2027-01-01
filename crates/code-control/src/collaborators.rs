//! Repo collaborators (docs/code/collaborators.md; GitHub's outside collaborators): a person given
//! read or write on one repo once they accept its admins' invitation. Never admin: a grant never
//! passes `check_manage` (the repo's settings, transfer, delete, webhooks, runners stay the
//! owner's), and the owner's bots never trust a collaborator as one of the team
//! (`Code::team_writes`). Every repo check goes
//! through `Code::permission_on`, which takes the higher of a caller's owner-level permission and
//! their grant here; the grants ride on a signed-in person's caller, read on the request.
//!
//! An org may stand there too (docs/code/collaborators.md, "With an organisation"): everybody in it
//! has the level while they're in it. Nobody accepts it: whoever shares is in the org themselves.

use crate::api::{Body, Via};
use crate::model::{OwnerKind, RepoRow};
use crate::{Caller, Code, Error, Orgs, RepoPermission, Result};
use axum::extract::{FromRequestParts, Path, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::routing::{get, post};
use axum::{Json, Router};
use code_sql::{OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

type S = State<Arc<Code>>;

pub(crate) const SCHEMA: &str = r#"
-- A repo's collaborators: a person (`owner_id`, a user owner) with `permission` (read, write)
-- on one repo once they accept (`state` invited | accepted | declined: a declined one is kept a
-- while so they aren't asked again at once). `invited_by`: the owner id of the admin who asked.
-- Times in unix seconds (`created_at`: when asked, or declined); an invitation a week old is gone.
-- `owner_id` is an org's too: everybody in it, `accepted` from the start.
CREATE TABLE IF NOT EXISTS repo_collaborators (
    repo_id TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    permission TEXT NOT NULL,
    state TEXT NOT NULL,
    invited_by TEXT,
    created_at INTEGER NOT NULL,
    accepted_at INTEGER,
    PRIMARY KEY (repo_id, owner_id)
);
CREATE INDEX IF NOT EXISTS repo_collaborators_person ON repo_collaborators (owner_id, state);
"#;

/// How long an invitation waits for its answer (GitHub's: 7 days).
pub const INVITATION_TTL_S: i64 = 7 * 86_400;
/// The most collaborators (and live invitations) one repo holds.
const MAX_PER_REPO: i64 = 1000;
/// The most live invitations one person holds, every repo together.
const MAX_PENDING_PER_PERSON: i64 = 50;
/// The most invitations one person sends a day.
const MAX_SENT_PER_DAY: i64 = 50;
/// How long a declined person isn't asked again by the same repo.
pub const DECLINED_COOLDOWN_S: i64 = 30 * 86_400;

/// A person's accepted collaborations and what's shared with the orgs they're in, by repo id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepoGrants(pub Arc<BTreeMap<String, RepoPermission>>);

impl RepoGrants {
    pub fn get(&self, repo_id: &str) -> Option<RepoPermission> {
        self.0.get(repo_id).copied()
    }
}

fn level(s: &str) -> Option<RepoPermission> {
    match s {
        "read" => Some(RepoPermission::Read),
        "write" => Some(RepoPermission::Write),
        _ => None,
    }
}

/// The repos person `owner_id`, who is in `orgs`, collaborates on now: their own accepted ones and
/// those shared with an org of theirs, at the higher level where it's both.
pub(crate) fn grants_of(code: &Code, owner_id: &str, orgs: &Orgs) -> Result<RepoGrants> {
    let who: Vec<&str> = std::iter::once(owner_id).chain(orgs.0.keys().map(String::as_str)).collect();
    let marks = vec!["?"; who.len()].join(",");
    let rows: Vec<(String, String)> =
        code.db.sql().query(&format!("SELECT repo_id, permission FROM repo_collaborators WHERE owner_id IN ({marks}) AND state = 'accepted'"), who.as_slice(), |r| Ok((r.get(0)?, r.get(1)?)))?;
    let mut grants = BTreeMap::new();
    for (repo, p) in rows {
        if let Some(p) = level(&p) {
            let held = grants.entry(repo).or_insert(p);
            *held = p.max(*held);
        }
    }
    Ok(RepoGrants(Arc::new(grants)))
}

/// Repo `repo` is `to`'s own now: what was shared with it is its by being its owner.
pub(crate) fn moved_to(c: &code_sql::Conn<'_>, repo: &str, to: &str) -> code_sql::Result<()> {
    c.execute("DELETE FROM repo_collaborators WHERE repo_id = ? AND owner_id = ?", [repo, to])?;
    Ok(())
}

impl Code {
    /// The person whose roll code owner is `person` may have left an org: their own repos aren't
    /// shared with one they're no longer in (an org holds nothing of somebody who isn't in it, as
    /// with their projects, docs/orgs.md). Does nothing for an org they're still in.
    pub fn repo_shares_follow(&self, person: &str) -> Result<()> {
        // roll's admin is in roll's own orgs too.
        let orgs = self.bot_orgs_of_owner(person)?;
        self.db.sql().write(|c| {
            let shared: Vec<(String, String, String)> = c.query(
                "SELECT c.repo_id, c.owner_id, o.name FROM repo_collaborators c JOIN repos r ON r.id = c.repo_id JOIN owners o ON o.id = c.owner_id WHERE r.owner_id = ? AND o.kind = 'org'",
                [person],
                |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)),
            )?;
            for (repo, org, name) in shared.iter().filter(|(_, org, _)| orgs.get(org).is_none()) {
                c.execute("DELETE FROM repo_collaborators WHERE repo_id = ? AND owner_id = ?", [repo, org])?;
                audit(c, repo, "roll", "collaborator_removed", &json!({ "org": name, "left": true }))?;
            }
            Ok(())
        })
    }
}

/// A repo deleted: its collaborators go with it.
pub(crate) fn forget_repo(c: &code_sql::Conn<'_>, repo: &str) -> code_sql::Result<()> {
    c.execute("DELETE FROM repo_collaborators WHERE repo_id = ?", [repo])?;
    Ok(())
}

/// A person or an org deleted: their collaborations and invitations go with them.
pub(crate) fn forget_person(c: &code_sql::Conn<'_>, owner_id: &str) -> code_sql::Result<()> {
    c.execute("DELETE FROM repo_collaborators WHERE owner_id = ?", [owner_id])?;
    Ok(())
}

/// What the audit log calls who a repo is shared with.
fn word(kind: OwnerKind) -> &'static str {
    match kind {
        OwnerKind::User => "person",
        OwnerKind::Org => "org",
    }
}

/// An audit row in the write that did it (a crash never keeps one without the other).
fn audit(c: &code_sql::Conn<'_>, repo: &str, actor: &str, action: &str, detail: &Value) -> code_sql::Result<()> {
    c.execute("INSERT INTO audit (repo_id, at, actor, action, detail) VALUES (?, ?, ?, ?, ?)", params![repo, now(), actor, action, detail.to_string()])?;
    Ok(())
}

pub fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/repos/{owner}/{repo}/collaborators", get(list))
        .route("/v1/code/repos/{owner}/{repo}/collaborators/{name}", axum::routing::put(invite).delete(remove))
        .route("/v1/code/repos/{owner}/{repo}/collaborators/{name}/accept", post(accept))
        .route("/v1/code/repos/{owner}/{repo}/collaborators/{name}/decline", post(decline))
        .route("/v1/code/me/invitations", get(invitations))
}

/// The signed-in admin of roll behind the request, by their own roll code owner: their session is
/// the operator's everywhere ([`Caller::Admin`]), but what a person does here they do as themselves.
struct Operator(Option<String>);

impl<St: Send + Sync> FromRequestParts<St> for Operator {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, st: &St) -> Result<Self, Self::Rejection> {
        let session = Via::from_request_parts(parts, st).await? == Via::Session;
        Ok(Operator(parts.extensions.get::<roll_auth::SignedIn>().filter(|u| session && u.admin).and_then(|u| u.code_owner.clone())))
    }
}

/// The signed-in person, in their own session (a person's token, a bot's, an agent's or the
/// operator's never grants, accepts or leaves a repo: 403 `not_a_person`).
fn me(code: &Code, caller: &Caller, operator: &Operator) -> Result<String> {
    let refused = || Error::Coded(403, roll_auth::person_only::CODE, roll_auth::person_only::COLLABORATION.into());
    match caller {
        Caller::Anonymous => Err(Error::Unauthorized),
        Caller::Admin => operator.0.clone().ok_or_else(refused),
        Caller::Owner { token, bot: None, .. } if token == crate::SESSION_TOKEN_NAME => crate::inbox::person(code, caller)?.ok_or_else(refused),
        _ => Err(refused()),
    }
}

/// Who a repo is given to by the name `name`: a person or an org, else 400.
fn named(code: &Code, name: &str) -> Result<crate::model::Owner> {
    let name = name.trim().trim_start_matches('@');
    code.db.owner(name)?.ok_or_else(|| Error::Invalid(format!("nobody on roll is called {name:?}")))
}

fn now() -> i64 {
    crate::db::now()
}

/// `GET /repos/{owner}/{repo}/collaborators`: who collaborates on it, a person or an org (`kind`), and who's invited (pending
/// invitations a week old are left out), for whoever writes it.
async fn list(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<Json<Vec<Value>>> {
    let r = code.writable(&caller, &owner, &repo)?;
    let rows: Vec<Value> = code.db.sql().query(
        "SELECT o.name, o.display_name, c.permission, c.state, (SELECT name FROM owners WHERE id = c.invited_by), c.created_at, c.accepted_at, o.kind \
         FROM repo_collaborators c JOIN owners o ON o.id = c.owner_id WHERE c.repo_id = ? AND (c.state = 'accepted' OR (c.state = 'invited' AND c.created_at > ?)) ORDER BY o.name",
        params![r.id, now() - INVITATION_TTL_S],
        |x| {
            Ok(json!({
                "name": x.get::<_, String>(0)?, "display_name": x.get::<_, Option<String>>(1)?, "permission": x.get::<_, String>(2)?,
                "state": x.get::<_, String>(3)?, "invited_by": x.get::<_, Option<String>>(4)?, "created_at": x.get::<_, i64>(5)?,
                "accepted_at": x.get::<_, Option<i64>>(6)?, "kind": x.get::<_, String>(7)?,
            }))
        },
    )?;
    Ok(Json(rows))
}

/// `PUT /repos/{owner}/{repo}/collaborators/{name} {permission}`: invite a person (or change an
/// accepted one's level). The repo's admins in their own session (`check_manage`, then `me`);
/// a person, not its owner; not one who declined it lately (409 `recently_declined`). Bounded per
/// repo, per invitee and per inviter. An org gets it at once, from someone who is in it: everybody
/// in it has the level, whoever joins later too. Audited in the same write.
async fn invite(State(code): S, caller: Caller, operator: Operator, Path((owner, repo, name)): Path<(String, String, String)>, Body(b): Body) -> Result<Json<Value>> {
    let r = code.writable(&caller, &owner, &repo)?;
    code.check_manage(&caller, &r)?;
    let by = me(&code, &caller, &operator)?;
    let p = b.get("permission").and_then(Value::as_str).unwrap_or("write");
    if level(p).is_none() {
        return Err(Error::Invalid("permission is read or write".into()));
    }
    let who = named(&code, &name)?;
    if who.id == r.owner_id {
        return Err(Error::Invalid(format!("{} owns {}", who.name, r.full_name())));
    }
    let org = who.kind == OwnerKind::Org;
    let in_it = org && (caller == Caller::Admin || caller.org(&who.id).is_some());
    let actor = caller.identity().unwrap_or_default();
    let t = now();
    let live = t - INVITATION_TTL_S;
    let state = code.db.sql().write(|c| {
        // What a week left behind goes first: it holds no place.
        c.execute("DELETE FROM repo_collaborators WHERE repo_id = ? AND state = 'invited' AND created_at <= ?", params![r.id, live])?;
        let was: Option<(String, i64)> =
            c.query_row("SELECT state, created_at FROM repo_collaborators WHERE repo_id = ? AND owner_id = ?", params![r.id, who.id], |x| Ok((x.get(0)?, x.get(1)?))).optional()?;
        let state = match &was {
            // Accepted: only its level changes.
            Some((s, _)) if s == "accepted" => {
                c.execute("UPDATE repo_collaborators SET permission = ? WHERE repo_id = ? AND owner_id = ?", params![p, r.id, who.id])?;
                "accepted"
            }
            Some((s, at)) if s == "declined" && *at > t - DECLINED_COOLDOWN_S => {
                return Err(Error::Coded(409, "recently_declined", format!("{} declined {} lately", who.name, r.full_name())));
            }
            _ if org && !in_it => {
                return Err(Error::Forbidden(format!("you share a repository with an organisation you're in, and you aren't in {}", who.name)));
            }
            _ => {
                let held: i64 = c.query_row("SELECT COUNT(*) FROM repo_collaborators WHERE repo_id = ? AND state <> 'declined'", [r.id.as_str()], |x| x.get(0))?;
                let pending: i64 =
                    c.query_row("SELECT COUNT(*) FROM repo_collaborators WHERE owner_id = ? AND state = 'invited' AND created_at > ?", params![who.id, live], |x| x.get(0))?;
                let sent: i64 =
                    c.query_row("SELECT COUNT(*) FROM repo_collaborators WHERE invited_by = ? AND created_at > ?", params![by, t - 86_400], |x| x.get(0))?;
                if was.is_none() && held >= MAX_PER_REPO {
                    return Err(Error::Coded(422, "too_many_collaborators", format!("a repo has at most {MAX_PER_REPO} collaborators")));
                }
                if pending >= MAX_PENDING_PER_PERSON {
                    return Err(Error::Coded(429, "too_many_invitations", format!("{} has {MAX_PENDING_PER_PERSON} invitations waiting already", who.name)));
                }
                if sent >= MAX_SENT_PER_DAY {
                    return Err(Error::Coded(429, "too_many_invitations", format!("one sends at most {MAX_SENT_PER_DAY} invitations a day")));
                }
                c.execute(
                    "INSERT INTO repo_collaborators (repo_id, owner_id, permission, state, invited_by, created_at, accepted_at) VALUES (?, ?, ?, ?, ?, ?, ?) \
                     ON CONFLICT (repo_id, owner_id) DO UPDATE SET permission = excluded.permission, state = excluded.state, invited_by = excluded.invited_by, created_at = excluded.created_at, accepted_at = excluded.accepted_at",
                    params![r.id, who.id, p, if org { "accepted" } else { "invited" }, by, t, org.then_some(t)],
                )?;
                if org { "accepted" } else { "invited" }
            }
        };
        audit(c, &r.id, &actor, "collaborator", &json!({ (word(who.kind)): who.name, "permission": p, "state": state }))?;
        Ok::<_, Error>(state)
    })?;
    Ok(Json(json!({ "name": who.name, "permission": p, "state": state })))
}

/// `DELETE /repos/{owner}/{repo}/collaborators/{name}`: an admin takes a collaborator (or an
/// invitation) off, or the person leaves (their own session, only where they have a row: anyone
/// else gets the same 404 a repo they can't see answers), as an org's owners and admins take the
/// repo out of their org. At once: their next request reads the
/// repo as anyone. Audited in the same write.
async fn remove(State(code): S, caller: Caller, operator: Operator, Path((owner, repo, name)): Path<(String, String, String)>) -> Result<StatusCode> {
    let named = code.db.owner(name.trim().trim_start_matches('@'))?;
    let mine = me(&code, &caller, &operator).ok();
    // Themselves, or an org they run.
    let own = named.as_ref().filter(|o| mine.as_ref().is_some_and(|me| o.id == *me || caller.org(&o.id).is_some_and(|a| a.manages)));
    let missing = || Error::NotFound(format!("repository {owner}/{repo}"));
    // Leaving: the person's own row, found without reading the repo; any miss is one 404.
    let leaving = match own {
        Some(o) => {
            let r = code.find_repo(&owner, &repo).map_err(|_| missing())?;
            let has: bool = code
                .db
                .sql()
                .query_row("SELECT 1 FROM repo_collaborators WHERE repo_id = ? AND owner_id = ? AND state <> 'declined'", params![r.id, o.id], |x| x.get::<_, i64>(0))
                .optional()?
                .is_some();
            if !has {
                return Err(missing());
            }
            Some(r)
        }
        None => None,
    };
    let r = match leaving {
        Some(r) => r,
        None => {
            let r = code.writable(&caller, &owner, &repo)?;
            code.check_manage(&caller, &r)?;
            me(&code, &caller, &operator)?;
            r
        }
    };
    let left = own.is_some();
    let who = named.ok_or_else(|| Error::NotFound(format!("{name} isn't a collaborator on {}", r.full_name())))?;
    let actor = caller.identity().unwrap_or_default();
    let gone = code.db.sql().write(|c| {
        let n = c.execute("DELETE FROM repo_collaborators WHERE repo_id = ? AND owner_id = ? AND state <> 'declined'", params![r.id, who.id])?;
        if n > 0 {
            audit(c, &r.id, &actor, "collaborator_removed", &json!({ (word(who.kind)): who.name, "left": left }))?;
        }
        Ok::<_, Error>(n)
    })?;
    if gone == 0 {
        return Err(Error::NotFound(format!("{} isn't a collaborator on {}", who.name, r.full_name())));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The invitation of `name` to `owner/repo` for the signed-in person who is `name`, in their own
/// session: the repo (found whether or not they read it yet) and their owner id. One 404 for
/// anyone else, a repo that isn't there or moved, and an invitation that isn't there: nothing
/// about the repo is said to them.
fn invitation(code: &Code, caller: &Caller, operator: &Operator, owner: &str, repo: &str, name: &str) -> Result<(RepoRow, String)> {
    let mine = me(code, caller, operator)?;
    let missing = || Error::NotFound(format!("an invitation to {owner}/{repo}"));
    let who = code.db.owner(name.trim().trim_start_matches('@'))?.filter(|o| o.kind == OwnerKind::User).ok_or_else(missing)?;
    if who.id != mine {
        return Err(missing());
    }
    let r = code.find_repo(owner, repo).map_err(|_| missing())?;
    Ok((r, mine))
}

/// `POST /repos/{owner}/{repo}/collaborators/{name}/accept`: the invited person says yes, and
/// collaborates from their next request. The invitation is read, checked live and taken in one
/// write.
async fn accept(State(code): S, caller: Caller, operator: Operator, Path((owner, repo, name)): Path<(String, String, String)>) -> Result<Json<Value>> {
    let (r, mine) = invitation(&code, &caller, &operator, &owner, &repo, &name)?;
    let actor = caller.identity().unwrap_or_default();
    let p: Option<String> = code.db.sql().write(|c| {
        let t = now();
        let n = c.execute(
            "UPDATE repo_collaborators SET state = 'accepted', accepted_at = ? WHERE repo_id = ? AND owner_id = ? AND state = 'invited' AND created_at > ?",
            params![t, r.id, mine, t - INVITATION_TTL_S],
        )?;
        if n == 0 {
            return Ok::<_, Error>(None);
        }
        let p: String = c.query_row("SELECT permission FROM repo_collaborators WHERE repo_id = ? AND owner_id = ?", params![r.id, mine], |x| x.get(0))?;
        audit(c, &r.id, &actor, "collaborator_accepted", &json!({ "permission": p }))?;
        Ok(Some(p))
    })?;
    let p = p.ok_or_else(|| Error::NotFound(format!("an invitation to {owner}/{repo}")))?;
    Ok(Json(json!({ "repo": r.full_name(), "permission": p, "state": "accepted" })))
}

/// `POST /repos/{owner}/{repo}/collaborators/{name}/decline`: the invited person says no. Kept a
/// while (`declined`), so the repo doesn't ask again at once. Audited.
async fn decline(State(code): S, caller: Caller, operator: Operator, Path((owner, repo, name)): Path<(String, String, String)>) -> Result<StatusCode> {
    let (r, mine) = invitation(&code, &caller, &operator, &owner, &repo, &name)?;
    let actor = caller.identity().unwrap_or_default();
    let n = code.db.sql().write(|c| {
        let t = now();
        let n = c.execute(
            "UPDATE repo_collaborators SET state = 'declined', created_at = ? WHERE repo_id = ? AND owner_id = ? AND state = 'invited' AND created_at > ?",
            params![t, r.id, mine, t - INVITATION_TTL_S],
        )?;
        if n > 0 {
            audit(c, &r.id, &actor, "collaborator_declined", &json!({}))?;
        }
        Ok::<_, Error>(n)
    })?;
    if n == 0 {
        return Err(Error::NotFound(format!("an invitation to {owner}/{repo}")));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /v1/code/me/invitations`: the signed-in person's pending invitations, newest first
/// (`[]` for anyone else).
async fn invitations(State(code): S, caller: Caller, operator: Operator) -> Result<Json<Vec<Value>>> {
    let Some(mine) = crate::inbox::person(&code, &caller)?.or(operator.0) else { return Ok(Json(Vec::new())) };
    let rows: Vec<Value> = code.db.sql().query(
        "SELECT o.name, r.name, c.permission, (SELECT name FROM owners WHERE id = c.invited_by), c.created_at \
         FROM repo_collaborators c JOIN repos r ON r.id = c.repo_id JOIN owners o ON o.id = r.owner_id \
         WHERE c.owner_id = ? AND c.state = 'invited' AND c.created_at > ? ORDER BY c.created_at DESC LIMIT 100",
        params![mine, now() - INVITATION_TTL_S],
        |x| {
            let at: i64 = x.get(4)?;
            Ok(json!({
                "repo": format!("{}/{}", x.get::<_, String>(0)?, x.get::<_, String>(1)?), "permission": x.get::<_, String>(2)?,
                "invited_by": x.get::<_, Option<String>>(3)?, "created_at": at, "expires_at": at + INVITATION_TTL_S,
            }))
        },
    )?;
    Ok(Json(rows))
}
