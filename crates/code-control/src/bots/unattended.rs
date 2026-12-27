//! Routines that run unattended to the end (docs/code/bots.md §5.12, "Unattended to the end"): the
//! repo a routine checks out, `service_failing` before the model, its maker's standing approvals,
//! and what a routine says while its last run waits on a card (the parking is `parked`'s).
//!
//! Everything here reads roll apps and roll-access as the routine's maker, now: through rolld's
//! gate as their session would be ([`Code::as_person`]), or the [`crate::AppsReach`] plugged in.

use crate::db::now;
use crate::{Code, Error, Result, new_id};
use axum::http::{Method, StatusCode};
use code_sql::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;

/// The most standing approvals a routine carries.
pub const STANDING_MAX: usize = 5;
/// What a routine's maker may approve in advance: a service's deploy to an environment that isn't
/// production or protected. Deletes, reveals and everything else always ask.
pub const STANDING_ACTIONS: [&str; 1] = ["deploy"];
/// An environment's `attention` that `service_failing` counts as failing.
pub const FAILING: [&str; 2] = ["crash_loop", "deploy_failed"];

// ── reading roll apps and roll-access as the maker ──

/// A service's or environment's name in a path: only what such a name holds, so nothing in it can
/// reach another route.
fn path_part(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')).collect()
}

fn said(v: &Value, status: StatusCode) -> String {
    v["error"].as_str().map(str::to_string).unwrap_or_else(|| format!("roll answered {status}"))
}

impl Code {
    /// `person` is a routine's maker, a roll code owner (`made_by`); rolld's gate acts for their roll
    /// account (`usr_…`), which their owner isn't (every check was "this person can't sign in").
    async fn as_person_json(self: &Arc<Self>, person: &str, method: Method, path: &str, body: Option<Value>) -> std::result::Result<Value, String> {
        let account = self.platform.get().and_then(|p| p.account_of(person)).unwrap_or_else(|| person.to_string());
        let (status, v) = self.as_person(&account, method, path, body).await;
        if status.is_success() { Ok(v) } else { Err(said(&v, status)) }
    }

    /// An environment of a roll apps service as `person` reads it now.
    pub(crate) async fn apps_environment(self: &Arc<Self>, person: &str, service: &str, env: &str) -> std::result::Result<Value, String> {
        if let Some(r) = self.apps_reach.get() {
            return r.environment(person, service, env).await;
        }
        let path = format!("/v1/apps/services/{}/environments/{}", path_part(service), path_part(env));
        self.as_person_json(person, Method::GET, &path, None).await
    }

    /// A roll apps service as `person` reads it now.
    pub(crate) async fn apps_service(self: &Arc<Self>, person: &str, service: &str) -> std::result::Result<Value, String> {
        if let Some(r) = self.apps_reach.get() {
            return r.service(person, service).await;
        }
        self.as_person_json(person, Method::GET, &format!("/v1/apps/services/{}", path_part(service)), None).await
    }

    /// A project's name as `person` reads it now, when they can.
    async fn project_name(self: &Arc<Self>, person: &str, project: &str) -> Option<String> {
        if let Some(r) = self.apps_reach.get() {
            return r.project_name(person, project).await;
        }
        let v = self.as_person_json(person, Method::GET, &format!("/v1/workspace/projects/{}", path_part(project)), None).await.ok()?;
        v["name"].as_str().map(str::to_string)
    }

    /// roll-access's decision for `rules` held within `person`'s session (`allow`, `ask`, `deny`).
    pub(crate) async fn access_check(self: &Arc<Self>, person: &str, rules: &Value, method: &str, path: &str) -> std::result::Result<String, String> {
        if let Some(r) = self.apps_reach.get() {
            return r.check(person, rules, method, path).await;
        }
        let body = json!({ "method": method, "path": path, "rules": rules });
        let v = self.as_person_json(person, Method::POST, "/v1/access/check", Some(body)).await?;
        v["decision"].as_str().map(str::to_string).ok_or_else(|| "roll-access gave no decision".to_string())
    }
}

// ── `only_if` ──

/// A routine's check before the model (`only_if`), as kept in `bot_schedules.only_if`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Condition {
    /// The repo's default branch moved since the last run.
    DefaultBranchMoved,
    /// The repo has open changes.
    OpenChanges,
    /// That roll apps environment needs a person's eye ([`FAILING`]).
    ServiceFailing { service: String, environment: String },
}

impl Condition {
    /// `only_if` from a request: absent (`None`), null (`Some(None)`), or a condition.
    pub(crate) fn of(v: Option<&Value>) -> Result<Option<Option<Condition>>> {
        let bad = || Error::Invalid("only_if is default_branch_moved, open_changes, {kind: \"service_failing\", service, environment} or null".into());
        Ok(match v {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::String(c)) if c == "default_branch_moved" => Some(Some(Condition::DefaultBranchMoved)),
            Some(Value::String(c)) if c == "open_changes" => Some(Some(Condition::OpenChanges)),
            Some(Value::Object(o)) if o.get("kind").and_then(Value::as_str) == Some("service_failing") => {
                let field = |k: &str| o.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty() && s.len() <= 200 && !s.contains('/')).map(str::to_string);
                let (Some(service), Some(environment)) = (field("service"), field("environment")) else { return Err(bad()) };
                Some(Some(Condition::ServiceFailing { service, environment }))
            }
            Some(_) => return Err(bad()),
        })
    }

    pub(crate) fn column(&self) -> String {
        match self {
            Condition::DefaultBranchMoved => "default_branch_moved".into(),
            Condition::OpenChanges => "open_changes".into(),
            Condition::ServiceFailing { service, environment } => format!("service_failing:{service}/{environment}"),
        }
    }

    pub(crate) fn from_column(s: Option<&str>) -> Option<Condition> {
        match s? {
            "default_branch_moved" => Some(Condition::DefaultBranchMoved),
            "open_changes" => Some(Condition::OpenChanges),
            other => {
                let (service, environment) = other.strip_prefix("service_failing:")?.split_once('/')?;
                Some(Condition::ServiceFailing { service: service.into(), environment: environment.into() })
            }
        }
    }

    /// `RoutineCondition`.
    pub(crate) fn json(&self) -> Value {
        match self {
            Condition::ServiceFailing { service, environment } => json!({ "kind": "service_failing", "service": service, "environment": environment }),
            c => json!(c.column()),
        }
    }
}

/// Whether the environment is failing now, as `person` reads it: `Ok(None)` when it's healthy (why
/// nothing runs), `Ok(Some(what))` when it needs the bot, `Err` when it can't be read.
pub(crate) async fn failing(code: &Arc<Code>, person: &str, service: &str, environment: &str) -> std::result::Result<Option<String>, String> {
    let env = code.apps_environment(person, service, environment).await?;
    let attention: Vec<&str> = env["attention"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    Ok(FAILING.iter().find(|f| attention.contains(f)).map(|f| f.to_string()))
}

// ── standing approvals ──

/// A routine's standing approval (`StandingApproval`): its runs may deploy (roll-access's `write`)
/// `service` in `environment` without asking, within its maker's rights at each request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Standing {
    pub id: String,
    pub action: String,
    pub service: String,
    pub service_name: String,
    /// The project it's in: two may each have a service of that name. None on one given before roll
    /// kept it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    pub environment: String,
    /// Who gave it (`own_…`; the API shows their name) and when (Unix seconds).
    pub by: String,
    pub at: i64,
}

impl Standing {
    /// The rule its maker's rights are checked against: a deploy of the service to that
    /// environment, which isn't production (`write` there), nor a protected one.
    fn rule(&self) -> Value {
        json!({ "product": "apps", "resources": [{ "id": self.service }], "environments": [self.environment], "unprotected": true, "actions": { "write": "allow" } })
    }

    /// What a run's grant carries for it (roll-access's `flow::Standing`): not a rule, but its
    /// maker's yes to a rule's ask about exactly the service's own deploy to that environment
    /// (docs/mcp.md, "A service's own deploy"). Nothing else it might do there.
    fn on_grant(&self) -> Value {
        json!({ "id": self.id, "action": self.action, "service": self.service, "environment": self.environment, "by": self.by })
    }

    fn deploy_path(&self) -> String {
        format!("/v1/apps/services/{}/environments/{}/deploys", self.service, self.environment)
    }

    /// The words of a receipt and a card.
    pub fn text(&self) -> String {
        let place = self.project_name.as_ref().map(|p| format!(" in {p}")).unwrap_or_default();
        format!("Deploy {}'s landed code{place} to {}", self.service_name, self.environment)
    }

    pub(crate) fn json(&self, code: &Code) -> Value {
        json!({ "id": self.id, "action": self.action, "service": self.service, "service_name": self.service_name, "project_name": self.project_name, "environment": self.environment, "by": code.owner_name_of(&self.by), "at": self.at })
    }
}

pub(crate) fn standing_of_column(s: &str) -> Vec<Standing> {
    serde_json::from_str(s).unwrap_or_default()
}

fn not_standing(m: String) -> Error {
    Error::Coded(400, "not_standing", m)
}

/// Why an environment can't be approved in advance, from how its maker reads it (`Environment`).
fn protected(env_name: &str, env: &Value) -> Option<&'static str> {
    if env_name == roll_auth::scope::PRODUCTION {
        return Some("production always asks");
    }
    if env["ephemeral"] == true {
        return Some("a preview's environment isn't approved in advance");
    }
    if env["approvals"].as_u64().unwrap_or(0) > 0 {
        return Some("it asks for approvals, so it's protected");
    }
    None
}

/// A routine's standing approvals from a request (`standing`, replacing the list) for its maker
/// `person`: each one checked as they read the environment and as roll-access decides it for them
/// now. One that's already on the routine (the same action, service and environment) stays as it
/// was (who gave it, when).
pub(crate) async fn standing_from(code: &Arc<Code>, person: &str, v: &Value, existing: &[Standing]) -> Result<Vec<Standing>> {
    let items = v.as_array().ok_or_else(|| Error::Invalid("standing is a list of {action, service, environment}".into()))?;
    if items.len() > STANDING_MAX {
        return Err(not_standing(format!("A routine carries at most {STANDING_MAX} standing approvals.")));
    }
    let mut out: Vec<Standing> = Vec::new();
    for item in items {
        let field = |k: &str| item[k].as_str().map(str::trim).filter(|s| !s.is_empty() && s.len() <= 200 && !s.contains('/')).map(str::to_string);
        let (Some(action), Some(service), Some(environment)) = (field("action"), field("service"), field("environment")) else {
            return Err(Error::Invalid("each standing approval is {action, service, environment}".into()));
        };
        if !STANDING_ACTIONS.contains(&action.as_str()) {
            return Err(not_standing(format!(
                "Only a service's deploy can be approved in advance ({action:?} can't): deletes, revealing a credential, production and protected environments always ask."
            )));
        }
        if let Some(why) = protected(&environment, &Value::Null) {
            return Err(not_standing(format!("{service}'s {environment} can't be approved in advance: {why}.")));
        }
        let svc = code.apps_service(person, &service).await.map_err(|e| Error::Coded(400, "unknown_service", format!("{service}: {e}")))?;
        let id = svc["id"].as_str().unwrap_or(&service).to_string();
        let name = svc["name"].as_str().unwrap_or(&service).to_string();
        if out.iter().any(|s| s.service == id && s.environment == environment && s.action == action) {
            continue;
        }
        // The same yes, given by this person before, stays as it was (who, when).
        if let Some(kept) = existing.iter().find(|s| s.service == id && s.environment == environment && s.action == action && s.by == person) {
            out.push(kept.clone());
            continue;
        }
        let env = code.apps_environment(person, &id, &environment).await.map_err(|e| Error::Coded(400, "unknown_service", format!("{name}'s {environment}: {e}")))?;
        if let Some(why) = protected(&environment, &env) {
            return Err(not_standing(format!("{name}'s {environment} can't be approved in advance: {why}.")));
        }
        let project_name = match svc["project"].as_str() {
            Some(p) => code.project_name(person, p).await,
            None => None,
        };
        let s = Standing { id: new_id("sta"), action, service: id, service_name: name, project_name, environment, by: person.to_string(), at: now() };
        match code.access_check(person, &json!([s.rule()]), "POST", &s.deploy_path()).await {
            // Only what they may do without asking: a yes in advance never stands in for one an
            // approval needs.
            Ok(d) if d == "allow" => out.push(s),
            Ok(_) => return Err(not_standing(format!("@{} may not deploy {} to {} without asking, so they can't approve it in advance.", code.owner_name_of(person), s.service_name, s.environment))),
            Err(e) => return Err(not_standing(format!("roll couldn't check whether @{} may deploy {} to {}: {e}", code.owner_name_of(person), s.service_name, s.environment))),
        }
    }
    Ok(out)
}

/// What a turn's platform grant carries for its routine's standing approvals (docs/code/bots.md
/// §5.12; roll-access's `flow::Standing`, never rules): each one checked again now, as its maker
/// reads the environment and as roll-access decides it for them; one that's production or
/// protected now, or that they may no longer give, is left out (the routine's note says so). None
/// for a turn that runs for no routine, for someone else's routine, or for a routine an untrusted
/// turn changed that its person hasn't confirmed.
pub async fn standing_for_turn(code: &Arc<Code>, turn: &str) -> Result<Vec<Value>> {
    let found: Option<(Option<String>, String)> = code.db.sql().query_row("SELECT routine, principal FROM bot_turns WHERE id = ?", [turn], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    let Some((Some(routine), principal)) = found else { return Ok(vec![]) };
    let row: Option<(String, String, i64)> = code
        .db
        .sql()
        .query_row("SELECT standing, made_by, untrusted FROM bot_schedules WHERE id = ?", [routine.as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((standing, made_by, untrusted)) = row else { return Ok(vec![]) };
    // A routine acts within its maker's rights: a turn on someone else's is none of its business.
    if made_by != principal || untrusted != 0 {
        return Ok(vec![]);
    }
    let mut out = Vec::new();
    let mut left_out = Vec::new();
    for s in standing_of_column(&standing).into_iter().filter(|s| s.by == made_by) {
        let env = code.apps_environment(&principal, &s.service, &s.environment).await;
        let why = match &env {
            Err(e) => Some(e.clone()),
            Ok(env) => protected(&s.environment, env).map(str::to_string),
        };
        let why = match why {
            Some(w) => Some(w),
            None => match code.access_check(&principal, &json!([s.rule()]), "POST", &s.deploy_path()).await {
                Ok(d) if d == "allow" => None,
                Ok(_) => Some(format!("@{} may no longer deploy it without asking", code.owner_name_of(&principal))),
                Err(e) => Some(e),
            },
        };
        match why {
            None => out.push(s.on_grant()),
            Some(w) => left_out.push(format!("{} ({w})", s.text())),
        }
    }
    if !left_out.is_empty() {
        let note = format!("This run asks for what it was approved in advance to do: {}.", left_out.join("; "));
        code.db.sql().execute("UPDATE bot_schedules SET note = ? WHERE id = ?", params![note, routine])?;
        code.push_routine(&routine);
    }
    Ok(out)
}

/// `ScheduledAsk.waiting`: the card its last run waits on, if it does (§5.12, "Parked asks"):
/// `{on, request, what}`.
pub(crate) fn waiting_json(code: &Code, routine: &str) -> Result<Value> {
    let found: Option<(String, String, String)> = code
        .db
        .sql()
        .query_row(
            "SELECT t.principal, r.id, r.payload FROM bot_turns t JOIN bot_requests r ON r.turn_id = t.id WHERE t.routine = ? AND t.reason = ? AND r.state = 'open' AND (r.deadline IS NULL OR r.deadline > ?) ORDER BY r.created_at DESC LIMIT 1",
            params![routine, super::parked::PARKED, now()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(found.map_or(Value::Null, |(on, request, payload)| {
        let p: Value = serde_json::from_str(&payload).unwrap_or_default();
        json!({ "on": code.owner_name_of(&on), "request": request, "what": super::parked::card_what(p["title"].as_str().unwrap_or_default()) })
    }))
}

/// The routine's last run still waits on its card: why its next firing skips (§5.12).
pub(crate) fn waiting(code: &Code, routine: &str) -> Result<Option<String>> {
    let found: Option<String> = code
        .db
        .sql()
        .query_row(
            "SELECT t.principal FROM bot_turns t JOIN bot_requests r ON r.turn_id = t.id WHERE t.routine = ? AND t.reason = ? AND r.state = 'open' AND (r.deadline IS NULL OR r.deadline > ?) LIMIT 1",
            params![routine, super::parked::PARKED, now()],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.map(|p| format!("Skipped: the last run waits on @{}.", code.owner_name_of(&p))))
}
