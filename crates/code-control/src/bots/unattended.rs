//! Routines that run unattended to the end (docs/code/bots.md §5.12, "Unattended to the end"): the
//! repo a routine checks out, `service_failing` before the model, its maker's standing approvals,
//! and a turn that parks on an ask no one is there to answer and carries on when it's answered.
//!
//! Everything here reads roll apps and roll-access as the routine's maker, now: through rolld's
//! gate as their session would be ([`Code::as_person`]), or the [`crate::AppsReach`] plugged in.

use super::BotRow;
use super::comments::Kept;
use super::sessions::{ChatAsk, queue_chat_turn};
use crate::db::now;
use crate::webhooks::Promises;
use crate::{Code, Error, Result, new_id};
use axum::http::{Method, StatusCode};
use code_sql::{Conn, OptionalExtension, params};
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
/// The turn reason of a turn that ended waiting on its card.
pub const PARKED: &str = "parked";
/// A parked card's purpose (`payload.data.for`): an ask from the turn's platform grant.
pub const PLATFORM: &str = "platform";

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
    async fn as_person_json(self: &Arc<Self>, person: &str, method: Method, path: &str, body: Option<Value>) -> std::result::Result<Value, String> {
        let (status, v) = self.as_person(person, method, path, body).await;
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
        format!("Deploy {}'s landed code to {}", self.service_name, self.environment)
    }

    pub(crate) fn json(&self, code: &Code) -> Value {
        json!({ "id": self.id, "action": self.action, "service": self.service, "service_name": self.service_name, "environment": self.environment, "by": code.owner_name_of(&self.by), "at": self.at })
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
        let s = Standing { id: new_id("sta"), action, service: id, service_name: name, environment, by: person.to_string(), at: now() };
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

// ── parked asks ──

/// What a platform card asks, in words: its title without the "@rev asks to: " the card leads with.
fn card_what(title: &str) -> String {
    match title.split_once(" asks to: ") {
        Some((who, what)) if who.starts_with('@') && !who.contains(' ') => what.to_string(),
        _ => title.to_string(),
    }
}

/// The open card of a platform ask on `turn`, if it has one: its id and what it asks.
pub(crate) fn open_card(c: &Conn<'_>, turn: &str) -> code_sql::Result<Option<(String, String)>> {
    let rows: Vec<(String, String)> = c.query("SELECT id, payload FROM bot_requests WHERE turn_id = ? AND kind = 'approval' AND state = 'open' ORDER BY created_at, id", [turn], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.into_iter().find_map(|(id, p)| {
        let p: Value = serde_json::from_str(&p).unwrap_or_default();
        (p["data"]["for"] == PLATFORM).then(|| (id, card_what(p["title"].as_str().unwrap_or("its ask"))))
    }))
}

/// What a turn's platform asks are at its end (§5.12, "Parked asks"), read before the write that
/// ends it: every approval roll-access holds for the turn's grants has its card (one roll-access
/// told roll code of after the turn ended, or never, gets it now), and each card's approval's
/// state (`pending`, `approved`, `used`, `denied`, `expired`).
pub(crate) fn asks_at_end(code: &Code, turn: &str) -> std::collections::HashMap<String, String> {
    let mut states = std::collections::HashMap::new();
    let Some(p) = code.platform.get() else { return states };
    let grants: Vec<String> = code.db.sql().query("SELECT grant_id FROM bot_platform_grants WHERE turn_id = ?", [turn], |r| r.get(0)).unwrap_or_default();
    for g in &grants {
        for a in p.pending(g) {
            code.platform_asked(&a);
        }
    }
    let cards: Vec<String> = code.db.sql().query("SELECT payload FROM bot_requests WHERE turn_id = ? AND kind = 'approval'", [turn], |r| r.get(0)).unwrap_or_default();
    for payload in cards {
        let v: Value = serde_json::from_str(&payload).unwrap_or_default();
        if v["data"]["for"] == PLATFORM
            && let Some(id) = v["data"]["approval"].as_str()
            && let Some(a) = p.approval(id)
        {
            states.insert(id.to_string(), a["state"].as_str().unwrap_or_default().to_string());
        }
    }
    states
}

/// [`parks_on`]: the card it parks on and its words, if it does, and the carry-ons it queued.
pub(crate) type Parked = (Option<(String, String)>, Vec<Kept>);

/// Inside the write that ends an unattended turn (`done` or `failed`): with a platform ask still
/// open, it parks on it, "Waiting on @ana: …" (`Some`: the card and the words); else each of its
/// asks a person said yes to while it ran that it never used (roll-access says `approved`) carries
/// it on now. Nothing for an attended turn, whose person was there.
pub(crate) fn parks_on(c: &Conn<'_>, code: &Code, promised: &mut Promises, bot: &BotRow, turn: &str, states: &std::collections::HashMap<String, String>) -> code_sql::Result<Parked> {
    let Some(t) = super::turn::turn_on(c, turn)? else { return Ok((None, vec![])) };
    if t.attended {
        return Ok((None, vec![]));
    }
    if let Some((card, what)) = open_card(c, turn)? {
        let payload: String = c.query_row("SELECT payload FROM bot_requests WHERE id = ?", [card.as_str()], |r| r.get(0))?;
        let mut p: Value = serde_json::from_str(&payload).unwrap_or_else(|_| json!({}));
        p["data"]["parked"] = json!(true);
        c.execute("UPDATE bot_requests SET payload = ? WHERE id = ?", params![p.to_string(), card])?;
        // A chat bound to a Slack or Discord thread hears of it there.
        c.execute(
            "UPDATE bot_turns SET chat_thread = (SELECT id FROM chat_bot_threads WHERE session_id = ? ORDER BY created_at DESC LIMIT 1) WHERE id = ? AND chat_thread IS NULL",
            params![t.session, turn],
        )?;
        let text = format!("Waiting on @{}: {}", code.owner_name_of(&t.principal), super::turn::first_line(&what, 150));
        return Ok((Some((card, text)), vec![]));
    }
    let mut kept = Vec::new();
    let answered: Vec<(String, String, Option<String>)> =
        c.query("SELECT id, payload, answered_by FROM bot_requests WHERE turn_id = ? AND kind = 'approval' AND state = 'answered'", [turn], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    for (id, payload, by) in answered {
        let p: Value = serde_json::from_str(&payload).unwrap_or_default();
        let approval = p["data"]["approval"].as_str().unwrap_or_default();
        let by = by.as_deref().unwrap_or(&t.principal);
        // Read again here: a yes can land between the read before this write and the write itself
        // (a plain read, safe in a write that may run again); what was read before is the fallback.
        let fresh = code.platform.get().and_then(|p| p.approval(approval)).and_then(|a| a["state"].as_str().map(str::to_string));
        let state = fresh.or_else(|| states.get(approval).cloned());
        match state.as_deref().filter(|_| p["data"]["for"] == PLATFORM) {
            Some("approved") => kept.extend(resume(c, code, promised, bot, &t, &id, &p, by)?),
            Some("denied") => declined(c, code, &t.id, &p, by)?,
            _ => {}
        }
    }
    Ok((None, kept))
}

/// Inside a write: a no to `turn`'s ask (`p` its card's payload) runs nothing, and its routine's
/// note says so.
fn declined(c: &Conn<'_>, code: &Code, turn: &str, p: &Value, by: &str) -> code_sql::Result<()> {
    let routine: Option<String> = c.query_row("SELECT routine FROM bot_turns WHERE id = ?", [turn], |r| r.get(0))?;
    if let Some(r) = &routine {
        // The note is everyone's who sees the routine; what was asked only its maker's and
        // admins' (like `waiting`): `declined` holds it, tied to this note.
        let what = card_what(p["title"].as_str().unwrap_or("its ask"));
        let note = format!("@{} declined what it was waiting for.", code.owner_name_of(by));
        let declined = json!({ "note": note, "what": what }).to_string();
        c.execute("UPDATE bot_schedules SET note = ?, declined = ? WHERE id = ?", params![note, declined, r])?;
    }
    Ok(())
}

/// The words a carry-on after a parked card's yes starts with: roll's, not the person's. A flow
/// guard's approval is bound to the call's arguments, so the agent makes the very same call (`tool`).
pub(crate) fn resume_text(who: &str, what: &str, approval: Option<&str>, tool: Option<&str>) -> String {
    let call = tool.map_or("that call".to_string(), |t| format!("the {t} call"));
    match approval {
        Some(a) => format!(
            "@{who} approved what you were waiting for: {what} (approval {a}). Make {call} again now with exactly the same arguments as before and approval {a}, then finish the task and report."
        ),
        None => format!("@{who} approved what you were waiting for: {what}. Make {call} again now with exactly the same arguments as before, then finish the task and report."),
    }
}

/// Inside a write: the carry-on of `t`, which ended before its card's approval (`card`, `p` its
/// payload) was approved, queued once (`resume:<card>`) in its chat with its `bot_inbox` row
/// (durable, never the broadcast channel), on `t`'s rights, routine and thread, carrying what it
/// read.
#[allow(clippy::too_many_arguments)]
fn resume(c: &Conn<'_>, code: &Code, promised: &mut Promises, bot: &BotRow, t: &super::turn::TurnRow, card: &str, p: &Value, by: &str) -> code_sql::Result<Vec<Kept>> {
    let key = format!("resume:{card}");
    if c.query_row("SELECT 1 FROM bot_turns WHERE key = ?", [key.as_str()], |_| Ok(())).optional()?.is_some() {
        return Ok(vec![]);
    }
    let Some((kind, person)) = c.query_row("SELECT subject_kind, subject_id FROM bot_sessions WHERE id = ? AND open = 1", [t.session.as_str()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).optional()? else {
        return Ok(vec![]);
    };
    if kind != "chat" {
        return Ok(vec![]);
    }
    let routine: Option<String> = c.query_row("SELECT routine FROM bot_turns WHERE id = ?", [t.id.as_str()], |r| r.get(0))?;
    let what = card_what(p["title"].as_str().unwrap_or("its ask"));
    let message = resume_text(&code.owner_name_of(by), &what, p["data"]["approval"].as_str(), p["data"]["tool"].as_str());
    let ask = ChatAsk {
        bot,
        person: &person,
        asked_by: None,
        principal: &t.principal,
        attended: false,
        direct: false,
        origin: super::turn::CARRY_ON_ORIGIN,
        message: &message,
        model: t.model.clone(),
        key: &key,
        routine: routine.as_deref(),
        carries: Some(&t.id),
    };
    let (next, event) = queue_chat_turn(c, promised, &t.session, false, &ask)?;
    c.execute("UPDATE bot_turns SET chat_thread = (SELECT chat_thread FROM bot_turns WHERE id = ?) WHERE id = ?", params![t.id, next])?;
    Ok(event.into_iter().collect())
}

/// Inside the write that answers a platform card, or follows a decision made elsewhere: a turn
/// that ended on it (parked, or before a yes it never used) carries on once roll-access says the
/// approval is `approved` (a policy that needs two people's yes isn't, after the first); a no
/// runs nothing and the routine's note says so. A turn still running is the running agent's to
/// retry: its end looks again ([`parks_on`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn answered(c: &Conn<'_>, code: &Code, promised: &mut Promises, bot: &BotRow, card: &super::requests::RequestRow, state: &str, by: &str) -> code_sql::Result<Vec<Kept>> {
    let Some(t) = card.turn.as_deref().map(|t| super::turn::turn_on(c, t)).transpose()?.flatten() else { return Ok(vec![]) };
    let ended: bool = c.query_row("SELECT ended_at IS NOT NULL FROM bot_turns WHERE id = ?", [t.id.as_str()], |r| r.get(0))?;
    if t.attended || !ended {
        return Ok(vec![]);
    }
    match state {
        "approved" => resume(c, code, promised, bot, &t, &card.id, &card.payload, by),
        "denied" => {
            declined(c, code, &t.id, &card.payload, by)?;
            Ok(vec![])
        }
        _ => Ok(vec![]),
    }
}

/// `ScheduledAsk.waiting`: the card its last run waits on, if it does (§5.12, "Parked asks"):
/// `{on, request, what}`.
pub(crate) fn waiting_json(code: &Code, routine: &str) -> Result<Value> {
    let found: Option<(String, String, String)> = code
        .db
        .sql()
        .query_row(
            "SELECT t.principal, r.id, r.payload FROM bot_turns t JOIN bot_requests r ON r.turn_id = t.id WHERE t.routine = ? AND t.reason = ? AND r.state = 'open' AND (r.deadline IS NULL OR r.deadline > ?) ORDER BY r.created_at DESC LIMIT 1",
            params![routine, PARKED, now()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(found.map_or(Value::Null, |(on, request, payload)| {
        let p: Value = serde_json::from_str(&payload).unwrap_or_default();
        json!({ "on": code.owner_name_of(&on), "request": request, "what": card_what(p["title"].as_str().unwrap_or_default()) })
    }))
}

/// The routine's last run still waits on its card: why its next firing skips (§5.12).
pub(crate) fn waiting(code: &Code, routine: &str) -> Result<Option<String>> {
    let found: Option<String> = code
        .db
        .sql()
        .query_row(
            "SELECT t.principal FROM bot_turns t JOIN bot_requests r ON r.turn_id = t.id WHERE t.routine = ? AND t.reason = ? AND r.state = 'open' AND (r.deadline IS NULL OR r.deadline > ?) LIMIT 1",
            params![routine, PARKED, now()],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.map(|p| format!("Skipped: the last run waits on @{}.", code.owner_name_of(&p))))
}
