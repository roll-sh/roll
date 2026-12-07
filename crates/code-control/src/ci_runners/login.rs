//! `roll ci runner login`: a runner signs in as an agent machine does (docs/code/ci-runners.md,
//! "Setting one up"). The machine asks for a code (`POST /v1/code/ci/runners/login`), a person
//! who manages the owner confirms it on the agents' connect page, and the machine's poll takes
//! the runner's token, once, in the write that registers the runner.
//!
//! The codes, their caps, their expiry and their table are the agents' device login's
//! (`agents::store`, kind `ci_runner`); one kind's code never finds, approves or mints the
//! other's. Deciding one is a route of its own under the owner's runners, not the agents' approve:
//! approving registers a machine that will run the owner's code and receive secret values, which
//! is roll code's to allow (a manager of the owner; `code` admin for a token), never an agents
//! grant's.

use super::api::{new_runner_token, runner_name};
use super::store;
use crate::agents::api::{guessed_wrong, guessing, normalize_user_code, start_login};
use crate::agents::store::{self as logins, Decision, LoginKind, Taken};
use crate::api::Body;
use crate::{Caller, Code, Error, Result, hash_token};
use agent_proto::ci::RunnerLoginPoll;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use serde_json::Value;
use std::sync::Arc;

type S = State<Arc<Code>>;

/// `POST /v1/code/ci/runners/login {name, hostname?, os?}`: a device login for a runner. `name`
/// is what it will be called (a runner's name: letters, digits, dots, dashes, underscores).
pub(super) async fn start(State(code): S, parts: Parts, Body(b): Body) -> Result<Response> {
    runner_name(b.get("name"))?;
    start_login(&code, &parts, &b, LoginKind::CiRunner)
}

/// `POST /v1/code/ci/runners/login/poll {device_code}`: `pending` until it's decided; then the
/// runner's token, once (the login is gone after).
pub(super) async fn poll(State(code): S, Body(b): Body) -> Result<Json<RunnerLoginPoll>> {
    let device_code = b.get("device_code").and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or_else(|| Error::Invalid("device_code is required".into()))?;
    let token = new_runner_token();
    let id = crate::new_id("run");
    let token_hash = hash_token(&token);
    let taken = logins::take_login(code.db.sql(), &hash_token(device_code), LoginKind::CiRunner, |c, a| {
        Ok(store::insert_runner_in(c, &id, &a.owner_id, &a.name, &token_hash, &a.decided_by)?.map(|r| (r, a.owner.clone())))
    })?;
    Ok(Json(match taken {
        Taken::Approved((r, owner)) => RunnerLoginPoll::Approved { token, runner: r.id, name: r.name, owner },
        Taken::Refused("taken") => RunnerLoginPoll::Refused { error: "the owner has a runner of that name now: run `roll ci runner login --name <another>`".into() },
        Taken::Refused(_) => RunnerLoginPoll::Refused { error: format!("the owner has {} runners: revoke one first", store::MAX_RUNNERS) },
        Taken::Pending => RunnerLoginPoll::Pending,
        Taken::Denied => RunnerLoginPoll::Denied,
        Taken::Expired => RunnerLoginPoll::Expired,
    }))
}

fn user_code_of(b: &Value) -> Result<String> {
    b.get("user_code").and_then(Value::as_str).map(normalize_user_code).filter(|s| !s.is_empty()).ok_or_else(|| Error::Invalid("user_code is required".into()))
}

fn gone(code: &Code, caller: &Caller, user_code: &str) -> Error {
    guessed_wrong(code, caller);
    Error::NotFound(format!("login {user_code} (it may have expired)"))
}

/// `GET /v1/code/owners/{owner}/ci/runners/login/{user_code}`: which machine a pending runner
/// login is, before anyone approves it.
pub(super) async fn pending(State(code): S, caller: Caller, Path((owner, user_code)): Path<(String, String)>) -> Result<Response> {
    let o = code.owner_or_404(&owner)?;
    code.check_manages_owner(&caller, &o, "register CI runners for")?;
    if let Err(r) = guessing(&code, &caller) {
        return Ok(*r);
    }
    let user_code = normalize_user_code(&user_code);
    match logins::pending_login(code.db.sql(), &user_code, LoginKind::CiRunner)? {
        Some(p) => Ok(Json(p).into_response()),
        None => Err(gone(&code, &caller, &user_code)),
    }
}

/// `POST /v1/code/owners/{owner}/ci/runners/login/approve {user_code, name?}`: register the
/// machine as one of the owner's runners. Its name (the one it asked for, or `name`) must be free:
/// checked here, and again when the runner takes its token.
pub(super) async fn approve(State(code): S, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<Response> {
    let o = code.owner_or_404(&owner)?;
    code.check_manages_owner(&caller, &o, "register CI runners for")?;
    if let Err(r) = guessing(&code, &caller) {
        return Ok(*r);
    }
    let user_code = user_code_of(&b)?;
    let name = match b.get("name") {
        None | Some(Value::Null) => None,
        v => Some(runner_name(v)?),
    };
    let Some(p) = logins::pending_login(code.db.sql(), &user_code, LoginKind::CiRunner)? else { return Err(gone(&code, &caller, &user_code)) };
    let called = name.clone().unwrap_or(p.name);
    if store::runner(code.db.sql(), &o.id, &called)?.is_some() {
        return Err(Error::Conflict(format!("{} already has a runner called {called}: give this one another name", o.name)));
    }
    if store::count(code.db.sql(), &o.id)? >= store::MAX_RUNNERS {
        return Err(Error::Conflict(format!("{} has {} runners: revoke one first", o.name, store::MAX_RUNNERS)));
    }
    let by = caller.identity().unwrap_or_else(|| "someone".into());
    let d = Decision { kind: LoginKind::CiRunner, owner_id: &o.id, by: &by, approve: true, name: name.as_deref() };
    if !logins::decide_login(code.db.sql(), &user_code, &d)? {
        return Err(gone(&code, &caller, &user_code));
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `POST /v1/code/owners/{owner}/ci/runners/login/deny {user_code}`: the machine's login fails.
pub(super) async fn deny(State(code): S, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<Response> {
    let o = code.owner_or_404(&owner)?;
    code.check_manages_owner(&caller, &o, "register CI runners for")?;
    if let Err(r) = guessing(&code, &caller) {
        return Ok(*r);
    }
    let user_code = user_code_of(&b)?;
    let by = caller.identity().unwrap_or_else(|| "someone".into());
    let d = Decision { kind: LoginKind::CiRunner, owner_id: &o.id, by: &by, approve: false, name: None };
    if !logins::decide_login(code.db.sql(), &user_code, &d)? {
        return Err(gone(&code, &caller, &user_code));
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}
