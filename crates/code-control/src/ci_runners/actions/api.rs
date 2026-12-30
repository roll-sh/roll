//! `/v1/code/owners/{owner}/ci/actions` (docs/code/http-api.md, "GitHub Actions on roll"): whether a GitHub
//! organisation's `runs-on: roll` jobs run on roll's machines, turned on and off by those who
//! manage the owner. And the calls of those machines, which take only their own token (`rlca_…`),
//! looked up every time.

use super::machines::Task;
use super::{SIZES, store};
use crate::api::Body;
use crate::github::bindings;
use crate::model::Owner;
use crate::{Caller, Code, Error, Result};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Datelike;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

type S = State<Arc<Code>>;

pub fn routes(code: &Arc<Code>) -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/owners/{owner}/ci/actions", get(show).put(set))
        .route("/v1/code/owners/{owner}/ci/actions/repos", get(repos))
        .route("/v1/code/owners/{owner}/ci/actions/repos/{account}/{repo}", post(move_repo))
        .route("/v1/code/ci/repos", get(ran))
        .route("/v1/code/ci/actions/machines/{machine}/task", post(task))
        .route("/v1/code/ci/actions/machines/{machine}/done", post(done))
        .merge(super::cache::routes(code))
}

async fn show(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<Json<Value>> {
    let o = code.owner_or_404(&owner)?;
    if !Code::manages(&caller, &o.id) {
        return Err(Error::NotFound(format!("owner {owner}")));
    }
    view(&code, &o).await.map(Json)
}

async fn view(code: &Code, o: &Owner) -> Result<Value> {
    let owner_id = o.id.as_str();
    let missing = code.actions_off_for(o);
    let on = if missing.is_none() { store::on_of_owner(code.db.sql(), owner_id)? } else { Vec::new() };
    let organisations: Vec<Value> = bindings::of_owner(code, owner_id)?
        .into_iter()
        .map(|b| {
            let row = on.iter().find(|r| r.installation == b.installation_id && !r.going);
            json!({
                "installation_id": b.installation_id,
                "account": b.account,
                // GitHub shares runners between the repositories of an organisation only.
                "organisation": b.account_type.as_deref() != Some("User"),
                "on": row.is_some(),
                "problem": row.and_then(|r| r.problem.clone()),
            })
        })
        .collect();
    let counts = store::counts(code.db.sql(), owner_id)?;
    let sizes: Vec<Value> = SIZES
        .iter()
        .map(|(label, vcpus)| {
            let (busy, starting) = counts.iter().find(|(l, ..)| l == label).map_or((0, 0), |(_, b, s)| (*b, *s));
            json!({
                "label": label,
                "vcpus": vcpus,
                "memory_gb": vcpus * crate::ci_runners::hosted::GB_PER_VCPU,
                "nanos_per_minute": roll_billing::ci::price(i64::from(*vcpus) * 1000, 60_000),
                "running": busy,
                "starting": starting,
            })
        })
        .collect();
    Ok(json!({
        "available": missing.is_none(),
        "unavailable_because": missing,
        "organisations": organisations,
        "sizes": sizes,
        "vcpu_limit": code.ci_vcpu_limit(owner_id),
        // Why its jobs wait at GitHub for now.
        "refused_because": code.ci_refused(owner_id).map(|r| r.says()),
        "waits_for_room": match code.sandbox_account(owner_id, None) {
            Ok(account) => crate::ci_runners::share::jobs_wait(code.db.sql(), &account)?,
            Err(_) => false,
        },
        "cache_bytes": if missing.is_none() { code.actions_cached(owner_id).await } else { 0 },
        "cache_limit_bytes": ci_cache::OWNER_BYTES,
    }))
}

/// `{"installation_id"?, "on"}`: the only organisation there is, unless one is named.
async fn set(State(code): S, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<Json<Value>> {
    let o = code.owner_or_404(&owner)?;
    code.check_manages_owner(&caller, &o, "change GitHub Actions of")?;
    if let Some(why) = code.actions_off_for(&o) {
        return Err(Error::Unavailable(why.into()));
    }
    let on = b.get("on").and_then(Value::as_bool).ok_or_else(|| Error::Invalid("on is true or false".into()))?;
    let bound = bindings::of_owner(&code, &o.id)?;
    let chosen = match b.get("installation_id").filter(|v| !v.is_null()) {
        Some(v) => {
            let id = v.as_u64().ok_or_else(|| Error::Invalid("installation_id is a number".into()))?;
            bound.into_iter().find(|b| b.installation_id == id).ok_or_else(|| Error::NotFound(format!("GitHub installation {id} connected to {}", o.name)))?
        }
        None => {
            let mut organisations = bound.into_iter().filter(|b| b.account_type.as_deref() != Some("User"));
            match (organisations.next(), organisations.next()) {
                (Some(b), None) => b,
                (None, _) => return Err(Error::Conflict(format!("{} has no GitHub organisation connected: connect one first", o.name))),
                _ => return Err(Error::Invalid(format!("{} has several GitHub organisations: say which, by installation_id", o.name))),
            }
        }
    };
    if on && chosen.account_type.as_deref() == Some("User") {
        return Err(Error::Conflict(format!("{} is a personal account on GitHub, which can't share runners between its repositories: GitHub allows that for organisations", chosen.account)));
    }
    if on {
        turn_on(&code, &o.id, &chosen, &caller)?;
    } else {
        let by = by(&caller);
        code.db.write(|c| {
            if store::turn_off(c, chosen.installation_id, &o.id)? {
                audit(c, &o.id, &chosen, &by, "ci.actions_off")?;
            }
            Ok(())
        })?;
    }
    view(&code, &o).await.map(Json)
}

pub(super) fn by(caller: &Caller) -> String {
    caller.identity().unwrap_or_else(|| "someone".into())
}

fn audit(c: &code_sql::Conn<'_>, owner_id: &str, b: &bindings::Binding, by: &str, what: &str) -> code_sql::Result<()> {
    crate::bots::audit(c, owner_id, None, by, what, &json!({ "installation_id": b.installation_id, "account": b.account }))?;
    Ok(())
}

/// The organisation's jobs run on roll from now on. The caller manages the owner, and it's an organisation.
pub(super) fn turn_on(code: &Code, owner_id: &str, b: &bindings::Binding, caller: &Caller) -> Result<()> {
    let by = by(caller);
    code.db.write(|c| {
        store::turn_on(c, b.installation_id, owner_id, &by)?;
        audit(c, owner_id, b, &by, "ci.actions_on")
    })?;
    Ok(())
}

#[derive(Deserialize)]
struct Find {
    q: Option<String>,
}

/// The owner, for someone who may bring its GitHub repositories to roll: never an agent's token.
fn mover(code: &Code, caller: &Caller, owner: &str) -> Result<Owner> {
    let o = bindings::readable(code, caller, owner)?;
    if !bindings::may_import(caller, &o.id) {
        return Err(Error::Forbidden(format!("not allowed to change how {}'s repositories run their jobs", o.name)));
    }
    Ok(o)
}

/// `GET /v1/code/owners/{owner}/ci/actions/repos?q=`: which GitHub Actions jobs of its repositories on GitHub
/// can run on roll, and what's still needed for it.
async fn repos(State(code): S, caller: Caller, Path(owner): Path<String>, Query(find): Query<Find>) -> Result<Json<Value>> {
    let o = mover(&code, &caller, &owner)?;
    code.actions_repos(&o, &caller, find.q.as_deref()).await.map(Json)
}

/// `POST /v1/code/owners/{owner}/ci/actions/repos/{account}/{repo}`: the pull request that moves one's, and the switch.
async fn move_repo(State(code): S, caller: Caller, Path((owner, account, repo)): Path<(String, String, String)>) -> Result<Json<Value>> {
    let o = mover(&code, &caller, &owner)?;
    code.move_actions(&o, &caller, &account, &repo).await.map(Json)
}

/// `GET /v1/code/ci/repos`: the GitHub repositories whose jobs ran here this month, or run now, of every owner
/// the caller works in. What it cost is for those who manage the owner.
async fn ran(State(code): S, caller: Caller) -> Result<Json<Value>> {
    if caller == Caller::Anonymous {
        return Err(Error::Unauthorized);
    }
    let owners: Vec<Owner> = code.db.owners()?.into_iter().filter(|o| bindings::may_import(&caller, &o.id)).collect();
    let name = |id: &str| owners.iter().find(|o| o.id == id).map(|o| o.name.clone());
    // Without the App there's no table of accounts, and no jobs of theirs.
    let missing = code.actions_missing();
    let mut accounts = if missing.is_none() { store::accounts(code.db.sql())? } else { Vec::new() };
    accounts.retain(|a| name(&a.owner_id).is_some());
    let mut bound: Vec<String> = accounts.iter().map(|a| a.owner_id.clone()).collect();
    bound.dedup();
    let today = chrono::Utc::now().date_naive();
    let from = today.with_day(1).unwrap_or(today).and_time(chrono::NaiveTime::MIN).and_utc().timestamp_millis();

    /// One repository of one owner, added up.
    #[derive(Default)]
    struct Sum {
        repo: String,
        running: i64,
        millicpu_ms: i64,
        last_at: Option<i64>,
        days: Vec<Value>,
    }
    let minutes = |millicpu_ms: i64| roll_billing::ci::minutes(roll_billing::ci::price(millicpu_ms, 1));
    let mut sums: BTreeMap<(String, String), Sum> = BTreeMap::new();
    for r in store::ran(code.db.sql(), &bound, from)? {
        let s = sums.entry((r.owner_id, r.repo.to_ascii_lowercase())).or_default();
        s.repo = r.repo;
        s.millicpu_ms += r.millicpu_ms;
        s.last_at = s.last_at.max(Some(r.last_at));
        s.days.push(json!({ "day": chrono::DateTime::from_timestamp_millis(r.day * 86_400_000).map(|d| d.format("%Y-%m-%d").to_string()), "minutes": minutes(r.millicpu_ms) }));
    }
    for owner in &bound {
        for (repo, n) in store::running(code.db.sql(), owner)? {
            let s = sums.entry((owner.clone(), repo.to_ascii_lowercase())).or_default();
            s.repo = repo;
            s.running = n;
        }
    }
    let repos: Vec<Value> = sums
        .into_iter()
        .map(|((owner, _), s)| {
            json!({
                "repo": s.repo,
                "owner": name(&owner),
                "running": s.running,
                "minutes": minutes(s.millicpu_ms),
                "price_nanos": Code::manages(&caller, &owner).then(|| roll_billing::ci::price(s.millicpu_ms, 1)),
                "last_at": s.last_at,
                "days": s.days,
            })
        })
        .collect();
    let accounts: Vec<Value> = accounts.iter().map(|a| json!({ "account": a.account, "owner": name(&a.owner_id), "on": a.on })).collect();
    Ok(Json(json!({ "available": missing.is_none() && code.actions_open_to(&owners), "accounts": accounts, "repos": repos })))
}

// ── a machine's own calls ──

fn token(headers: &HeaderMap) -> Result<&str> {
    crate::ci_runners::api::bearer(headers).filter(|t| t.starts_with("rlca_")).ok_or(Error::Unauthorized)
}

/// What to run, once that's known: 204 to ask again, 401 when the machine isn't wanted any more.
async fn task(State(code): S, Path(machine): Path<String>, headers: HeaderMap) -> Result<Response> {
    Ok(match code.action_task(&machine, token(&headers)?).await? {
        Task::Run(jit) => Json(json!({ "jit": jit })).into_response(),
        Task::Wait => StatusCode::NO_CONTENT.into_response(),
        Task::Gone => return Err(Error::Unauthorized),
    })
}

/// Its runner ended, whatever GitHub says of it later: the machine goes now.
async fn done(State(code): S, Path(machine): Path<String>, headers: HeaderMap) -> Result<StatusCode> {
    let r = code.action_machine(&machine, token(&headers)?)?.ok_or(Error::Unauthorized)?;
    code.finish_action(&r.id, code_sql::now_ms()).await;
    Ok(StatusCode::NO_CONTENT)
}
