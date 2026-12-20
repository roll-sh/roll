//! Repo collaborators (docs/code/collaborators.md; GitHub's outside collaborators): a person given
//! read, write or admin on one repo once they accept its admins' invitation. Every repo check goes
//! through `Code::permission_on`, which takes the higher of a caller's owner-level permission and
//! their grant here; the grants ride on a signed-in person's caller, read on the request.

use crate::api::Body;
use crate::model::{OwnerKind, RepoRow};
use crate::{Caller, Code, Error, RepoPermission, Result};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use code_sql::{OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

type S = State<Arc<Code>>;

pub(crate) const SCHEMA: &str = r#"
-- A repo's collaborators: a person (`owner_id`, a user owner) with `permission` (read, write,
-- admin) on one repo once they accept (`state` invited | accepted). `invited_by`: the owner id of
-- the admin who asked. Times in unix seconds; an invitation older than a week is gone.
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
/// The most collaborators (and invitations) one repo holds.
const MAX_PER_REPO: i64 = 1000;

/// A person's accepted collaborations, by repo id.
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
        "admin" => Some(RepoPermission::Admin),
        _ => None,
    }
}

/// The repos person `owner_id` collaborates on (accepted), now.
pub(crate) fn grants_of(code: &Code, owner_id: &str) -> Result<RepoGrants> {
    let rows: Vec<(String, String)> =
        code.db.sql().query("SELECT repo_id, permission FROM repo_collaborators WHERE owner_id = ? AND state = 'accepted'", [owner_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(RepoGrants(Arc::new(rows.into_iter().filter_map(|(repo, p)| level(&p).map(|p| (repo, p))).collect())))
}

/// A repo deleted: its collaborators go with it.
pub(crate) fn forget_repo(c: &code_sql::Conn<'_>, repo: &str) -> code_sql::Result<()> {
    c.execute("DELETE FROM repo_collaborators WHERE repo_id = ?", [repo])?;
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

/// The signed-in person (only a person collaborates).
fn me(code: &Code, caller: &Caller) -> Result<String> {
    if matches!(caller, Caller::Anonymous) {
        return Err(Error::Unauthorized);
    }
    crate::inbox::person(code, caller)?.ok_or_else(|| Error::Coded(403, roll_auth::person_only::CODE, roll_auth::person_only::COLLABORATION.into()))
}

/// The person named `name` (a user owner), else 400.
fn person(code: &Code, name: &str) -> Result<crate::model::Owner> {
    let name = name.trim().trim_start_matches('@');
    code.db.owner(name)?.filter(|o| o.kind == OwnerKind::User).ok_or_else(|| Error::Invalid(format!("{name:?} isn't a person on roll")))
}

fn now() -> i64 {
    crate::db::now()
}

/// `GET /repos/{owner}/{repo}/collaborators`: who collaborates on it and who's invited (pending
/// invitations a week old are left out), for whoever writes it.
async fn list(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<Json<Vec<Value>>> {
    let r = code.writable(&caller, &owner, &repo)?;
    let rows: Vec<Value> = code.db.sql().query(
        "SELECT o.name, o.display_name, c.permission, c.state, (SELECT name FROM owners WHERE id = c.invited_by), c.created_at, c.accepted_at \
         FROM repo_collaborators c JOIN owners o ON o.id = c.owner_id WHERE c.repo_id = ? AND (c.state = 'accepted' OR c.created_at > ?) ORDER BY o.name",
        params![r.id, now() - INVITATION_TTL_S],
        |x| {
            Ok(json!({
                "name": x.get::<_, String>(0)?, "display_name": x.get::<_, Option<String>>(1)?, "permission": x.get::<_, String>(2)?,
                "state": x.get::<_, String>(3)?, "invited_by": x.get::<_, Option<String>>(4)?, "created_at": x.get::<_, i64>(5)?,
                "accepted_at": x.get::<_, Option<i64>>(6)?,
            }))
        },
    )?;
    Ok(Json(rows))
}

/// `PUT /repos/{owner}/{repo}/collaborators/{name} {permission}`: invite a person (or change an
/// accepted one's level). The repo's admins, never an agent's token (`check_manage`); not its
/// owner, not an org. Audited.
async fn invite(State(code): S, caller: Caller, Path((owner, repo, name)): Path<(String, String, String)>, Body(b): Body) -> Result<Json<Value>> {
    let r = code.writable(&caller, &owner, &repo)?;
    code.check_manage(&caller, &r)?;
    let p = b.get("permission").and_then(Value::as_str).unwrap_or("write");
    if level(p).is_none() {
        return Err(Error::Invalid("permission is read, write or admin".into()));
    }
    let who = person(&code, &name)?;
    if who.id == r.owner_id {
        return Err(Error::Invalid(format!("{} owns {}", who.name, r.full_name())));
    }
    let by = code.credit(&caller).map(|c| c.owner_id);
    let t = now();
    let state = code.db.sql().write(|c| {
        let held: i64 = c.query_row("SELECT COUNT(*) FROM repo_collaborators WHERE repo_id = ?", [r.id.as_str()], |x| x.get(0))?;
        let was: Option<(String, i64)> =
            c.query_row("SELECT state, created_at FROM repo_collaborators WHERE repo_id = ? AND owner_id = ?", params![r.id, who.id], |x| Ok((x.get(0)?, x.get(1)?))).optional()?;
        let state = match &was {
            // Accepted: only its level changes.
            Some((s, _)) if s == "accepted" => {
                c.execute("UPDATE repo_collaborators SET permission = ? WHERE repo_id = ? AND owner_id = ?", params![p, r.id, who.id])?;
                "accepted"
            }
            // Pending (or expired): asked again, from now.
            Some(_) => {
                c.execute(
                    "UPDATE repo_collaborators SET permission = ?, invited_by = ?, created_at = ? WHERE repo_id = ? AND owner_id = ?",
                    params![p, by, t, r.id, who.id],
                )?;
                "invited"
            }
            None => {
                if held >= MAX_PER_REPO {
                    return Err(Error::Coded(422, "too_many_collaborators", format!("a repo has at most {MAX_PER_REPO} collaborators")));
                }
                c.execute(
                    "INSERT INTO repo_collaborators (repo_id, owner_id, permission, state, invited_by, created_at) VALUES (?, ?, ?, 'invited', ?, ?)",
                    params![r.id, who.id, p, by, t],
                )?;
                "invited"
            }
        };
        Ok::<_, Error>(state)
    })?;
    code.db.audit(&r.id, &caller.identity().unwrap_or_default(), "collaborator", &json!({ "person": who.name, "permission": p, "state": state }))?;
    Ok(Json(json!({ "name": who.name, "permission": p, "state": state })))
}

/// `DELETE /repos/{owner}/{repo}/collaborators/{name}`: an admin takes a collaborator (or an
/// invitation) off, or the person leaves. At once: their next request reads the repo as anyone.
async fn remove(State(code): S, caller: Caller, Path((owner, repo, name)): Path<(String, String, String)>) -> Result<StatusCode> {
    let named = code.db.owner(name.trim().trim_start_matches('@'))?.filter(|o| o.kind == OwnerKind::User);
    let leaving = named.as_ref().is_some_and(|o| crate::inbox::person(&code, &caller).ok().flatten().as_deref() == Some(o.id.as_str()));
    // One leaving needn't read it any more (a pending invitation's person never did); anyone else
    // is the repo's admin, asked before the name is.
    let r = if leaving { code.find_repo(&owner, &repo)? } else { code.writable(&caller, &owner, &repo)? };
    if !leaving {
        code.check_manage(&caller, &r)?;
    }
    let who = named.ok_or_else(|| Error::NotFound(format!("{name} isn't a collaborator on {}", r.full_name())))?;
    let gone = code.db.sql().write(|c| Ok::<_, Error>(c.execute("DELETE FROM repo_collaborators WHERE repo_id = ? AND owner_id = ?", params![r.id, who.id])?))?;
    if gone == 0 {
        return Err(Error::NotFound(format!("{} isn't a collaborator on {}", who.name, r.full_name())));
    }
    code.db.audit(&r.id, &caller.identity().unwrap_or_default(), "collaborator_removed", &json!({ "person": who.name, "left": leaving }))?;
    Ok(StatusCode::NO_CONTENT)
}

/// The invitation of `name` to `owner/repo` for the signed-in person who is `name`: the repo
/// (found whether or not they read it yet) and their owner id. A 404 for anyone else, and for an
/// invitation that isn't there (or a week old): nothing about the repo is said to them.
fn invitation(code: &Code, caller: &Caller, owner: &str, repo: &str, name: &str) -> Result<(RepoRow, String)> {
    let mine = me(code, caller)?;
    let who = person(code, name)?;
    let missing = || Error::NotFound(format!("an invitation to {owner}/{repo}"));
    if who.id != mine {
        return Err(missing());
    }
    let r = code.find_repo(owner, repo).map_err(|_| missing())?;
    let pending: Option<i64> = code
        .db
        .sql()
        .query_row("SELECT created_at FROM repo_collaborators WHERE repo_id = ? AND owner_id = ? AND state = 'invited'", params![r.id, mine], |x| x.get(0))
        .optional()?;
    match pending {
        Some(at) if at > now() - INVITATION_TTL_S => Ok((r, mine)),
        _ => Err(missing()),
    }
}

/// `POST /repos/{owner}/{repo}/collaborators/{name}/accept`: the invited person says yes, and
/// collaborates from their next request.
async fn accept(State(code): S, caller: Caller, Path((owner, repo, name)): Path<(String, String, String)>) -> Result<Json<Value>> {
    let (r, mine) = invitation(&code, &caller, &owner, &repo, &name)?;
    let p: String = code.db.sql().write(|c| {
        c.execute("UPDATE repo_collaborators SET state = 'accepted', accepted_at = ? WHERE repo_id = ? AND owner_id = ? AND state = 'invited'", params![now(), r.id, mine])?;
        Ok::<_, Error>(c.query_row("SELECT permission FROM repo_collaborators WHERE repo_id = ? AND owner_id = ?", params![r.id, mine], |x| x.get(0))?)
    })?;
    code.db.audit(&r.id, &caller.identity().unwrap_or_default(), "collaborator_accepted", &json!({ "permission": p }))?;
    Ok(Json(json!({ "repo": r.full_name(), "permission": p, "state": "accepted" })))
}

/// `POST /repos/{owner}/{repo}/collaborators/{name}/decline`: the invited person says no.
async fn decline(State(code): S, caller: Caller, Path((owner, repo, name)): Path<(String, String, String)>) -> Result<StatusCode> {
    let (r, mine) = invitation(&code, &caller, &owner, &repo, &name)?;
    code.db.sql().write(|c| Ok::<_, Error>(c.execute("DELETE FROM repo_collaborators WHERE repo_id = ? AND owner_id = ? AND state = 'invited'", params![r.id, mine])?))?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /v1/code/me/invitations`: the signed-in person's pending invitations, newest first
/// (`[]` for anyone else).
async fn invitations(State(code): S, caller: Caller) -> Result<Json<Vec<Value>>> {
    let Some(mine) = crate::inbox::person(&code, &caller)? else { return Ok(Json(Vec::new())) };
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
