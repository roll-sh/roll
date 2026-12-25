//! A bot's scheduled asks (docs/code/bots.md §11, "a schedule"; `ScheduledAsk` in `bots-api.ts`):
//! what it's asked, on a cron line in a time zone. Each is a hidden automation of the bot's owner
//! (`aut_<bsc_…>`, `source = 'bot'`: never listed or streamed) on the engine's own `schedule`
//! trigger, with one step, `bot.ask`, which only roll may use. The engine fires it (one write per
//! slot, a missed slot once), and `bot.ask` writes one unattended turn (origin `schedule`) into its
//! maker's chat with the bot (§2.1): no one waits for it, so it runs on the owner's setting for unattended
//! work (§3.4, 3), never an asker's plan, and pacing, budgets and caps count it like any turn.
//!
//! The person who made a schedule is its turns' principal: each run checks, at their rights now,
//! that they still manage the bot (AGENTS.md: what a person made acts later only at their rights
//! now), and its turn acts within those rights. When they don't, the schedule turns itself off and
//! says why (`note`).

use super::api::{admin_owner, bot_or_404, member_owner, session_display, turns_json};
use super::sessions::{ChatAsk, chat_repo, chat_send};
use super::unattended::{Condition, Standing, standing_from, standing_of_column};
use super::{BOT_SOURCE, BotRow, audit, bot_by_id};
use crate::agents::automations::registry::{OwnerRef, StepKind, StepOutcome};
use crate::agents::automations::schedule::Schedule;
use crate::agents::automations::StepContext;
use crate::api::{Body, Via};
use crate::db::now;
use crate::model::Owner;
use crate::{Caller, Code, Error, Result, new_id};
use agent_proto::automation::{Retry, StepInfo, Trigger};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use code_sql::{Conn, OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

type S = State<Arc<Code>>;

/// The step a schedule's run takes: open the bot's session.
pub const ASK: &str = "bot.ask";
/// Most scheduled asks one bot has.
const MAX_PER_BOT: i64 = 20;
/// Most scheduled asks one person has on one bot (inside [`MAX_PER_BOT`]).
pub const MAX_PER_PERSON: i64 = 5;
/// The closest two of a schedule's runs may be: each run is a turn of its own, so a schedule
/// every minute would be a turn a minute no cap stops.
const MIN_GAP_S: i64 = 15 * 60;
/// The longest a scheduled ask is.
const MAX_MESSAGE: usize = 16 << 10;

pub(crate) fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/agents/{owner}/bots/{handle}/schedules", get(list).post(create))
        .route("/v1/code/agents/{owner}/bots/{handle}/schedules/{id}", patch(edit).delete(remove))
        .route("/v1/code/agents/{owner}/bots/{handle}/schedules/{id}/run", post(run_now))
}

/// A schedule's hidden automation.
fn automation_of(id: &str) -> String {
    format!("aut_{id}")
}

/// A schedule as it's kept: its row and its automation's trigger, switch and next firing.
struct Row {
    id: String,
    bot_id: String,
    message: String,
    made_by: String,
    note: Option<String>,
    last_at: Option<i64>,
    last_session: Option<String>,
    created_at: i64,
    updated_at: i64,
    cron: String,
    timezone: String,
    enabled: bool,
    /// ms.
    next_at: Option<i64>,
    /// It runs once, at its time, then turns itself off.
    once: bool,
    /// [`CONDITIONS`]: what's checked before the bot is asked ([`Condition::column`]).
    only_if: Option<String>,
    /// The repo its turns check out (§5.12), else the chat's best.
    repo_id: Option<String>,
    /// Its maker's standing approvals (§5.12).
    standing: Vec<Standing>,
    /// What a token that read outside text changed it after (§5.12): paused until its person
    /// confirms it in their session.
    untrusted: Option<String>,
    /// Bumped by every change: a change compares it and swaps.
    rev: i64,
    /// What a declined card asked, while `note` is still that decline's (`{note, what}`).
    declined: Option<Value>,
}

const SELECT: &str = "SELECT s.id, s.bot_id, s.message, s.made_by, s.note, s.last_at, s.last_session, s.created_at, s.updated_at, a.spec, a.enabled, a.next_at, s.once, s.only_if, s.repo_id, s.standing, s.untrusted, s.untrusted_what, s.rev, s.declined \
     FROM bot_schedules s JOIN automations a ON a.id = 'aut_' || s.id";

fn row(r: &code_sql::Row<'_>) -> code_sql::Result<Row> {
    let spec: Value = serde_json::from_str(&r.get::<_, String>(9)?).unwrap_or_default();
    Ok(Row {
        id: r.get(0)?,
        bot_id: r.get(1)?,
        message: r.get(2)?,
        made_by: r.get(3)?,
        note: r.get(4)?,
        last_at: r.get(5)?,
        last_session: r.get(6)?,
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
        cron: spec["trigger"]["cron"].as_str().unwrap_or_default().to_string(),
        timezone: spec["trigger"]["timezone"].as_str().unwrap_or("UTC").to_string(),
        enabled: r.get::<_, i64>(10)? != 0,
        next_at: r.get(11)?,
        once: r.get::<_, i64>(12)? != 0,
        only_if: r.get(13)?,
        repo_id: r.get(14)?,
        standing: standing_of_column(&r.get::<_, String>(15)?),
        untrusted: (r.get::<_, i64>(16)? != 0).then(|| r.get::<_, Option<String>>(17).ok().flatten().unwrap_or_default()),
        rev: r.get(18)?,
        declined: r.get::<_, Option<String>>(19)?.and_then(|d| serde_json::from_str(&d).ok()),
    })
}

fn one(db: &code_sql::Db, id: &str) -> code_sql::Result<Option<Row>> {
    db.query_row(&format!("{SELECT} WHERE s.id = ?"), [id], row).optional()
}

/// A routine's note: a declined card's title (its person's) only for whom `sees_waiting`.
fn note_for(s: &Row, sees_waiting: bool) -> Option<String> {
    let note = s.note.clone()?;
    match s.declined.as_ref().filter(|d| sees_waiting && d["note"] == note.as_str()).and_then(|d| d["what"].as_str()) {
        Some(what) => Some(format!("{}: {what}", note.trim_end_matches(" what it was waiting for."))),
        None => Some(note),
    }
}

/// `ScheduledAsk`. `waiting` (a card's title is its person's) only for whom `sees_waiting`: its
/// maker and the bot's admins; so is what a declined card asked, in `note`.
fn schedule_json(code: &Code, s: &Row, sees_waiting: bool) -> Result<Value> {
    let last = match (&s.last_at, &s.last_session) {
        (Some(at), Some(session)) => json!({ "at": at, "session": session, "display": session_display(code, session)? }),
        _ => Value::Null,
    };
    Ok(json!({
        "id": s.id, "bot": s.bot_id, "message": s.message, "cron": s.cron, "timezone": s.timezone, "enabled": s.enabled,
        "next_run_at": s.next_at.filter(|_| s.enabled).map(|ms| ms.div_euclid(1000)), "last": last, "note": note_for(s, sees_waiting),
        "created_by": code.owner_name_of(&s.made_by), "created_at": s.created_at, "updated_at": s.updated_at, "once": s.once,
        "only_if": Condition::from_column(s.only_if.as_deref()).map(|c| c.json()),
        "repo": s.repo_id.as_deref().and_then(|r| code.db.repo_by_id(r).ok().flatten()).map(|r| r.full_name()),
        "standing": s.standing.iter().map(|a| a.json(code)).collect::<Vec<_>>(),
        "waiting": if sees_waiting { super::unattended::waiting_json(code, &s.id)? } else { Value::Null },
        "untrusted": s.untrusted.as_ref().map(|what| json!({ "what": what })),
        "flow_marks": crate::mcp_flow::kept(code, &s.id).json(),
    }))
}

impl Code {
    /// Push a routine, whole, on its bot owner's agents stream (§9.2, `bot_routine`): made,
    /// changed, run, skipped, waiting on someone or done, the dashboard sees it at once. One that's
    /// gone is `{id, bot, deleted: true}`.
    /// Its maker's own stream gets it whole; the owner's members' gets it without `waiting` (a
    /// card's title is the maker's).
    pub(crate) fn push_routine(&self, id: &str) {
        let sql = self.db.sql();
        let Ok(Some(s)) = one(sql, id) else { return };
        let Ok(Some(b)) = bot_by_id(sql, &s.bot_id) else { return };
        let send = |hub: &str, v: Value| {
            let _ = self.agents.hub(hub).events.send(Arc::new(agent_proto::StreamEvent::BotRoutine { routine: Box::new(v) }));
        };
        if let Ok(v) = schedule_json(self, &s, true) {
            send(&s.made_by, v);
        }
        if b.owner_id != s.made_by
            && let Ok(v) = schedule_json(self, &s, false)
        {
            send(&b.owner_id, v);
        }
    }

    /// A routine removed, on its bot owner's stream.
    fn push_routine_removed(&self, owner: &str, bot: &str, id: &str) {
        let v = json!({ "id": id, "bot": bot, "deleted": true, "updated_at": now() });
        let _ = self.agents.hub(owner).events.send(Arc::new(agent_proto::StreamEvent::BotRoutine { routine: Box::new(v) }));
    }

    /// The routine a turn ran for, pushed (its run moved on).
    pub(crate) fn push_routine_of(&self, turn: &str) {
        if let Ok(Some(Some(r))) = self.db.sql().query_row("SELECT routine FROM bot_turns WHERE id = ?", [turn], |r| r.get::<_, Option<String>>(0)).optional() {
            self.push_routine(&r);
        }
    }
}

/// The hidden automation's spec: the cron line, and the one step.
fn spec(handle: &str, cron: &str, timezone: &str) -> Value {
    json!({
        "name": format!("@{handle} on a schedule"),
        "trigger": { "type": "schedule", "cron": cron, "timezone": timezone },
        "steps": [{ "id": "ask", "kind": ASK }],
        "concurrency": "skip",
    })
}

/// A cron line and time zone checked as the engine reads them, and never closer than
/// [`MIN_GAP_S`] between runs: the next firing after now (ms).
fn when(cron: &str, timezone: &str) -> Result<i64> {
    let t = Trigger::Schedule { cron: cron.to_string(), timezone: timezone.to_string() };
    let s = Schedule::of(&t).map_err(Error::Invalid)?.ok_or_else(|| Error::Invalid("cron is required".into()))?;
    let start = crate::db::now_ms();
    let first = s.next_after(start, start).ok_or_else(|| Error::Invalid(format!("cron {cron:?} never runs")))?;
    let mut at = first;
    for _ in 0..24 {
        let Some(next) = s.next_after(at, start) else { break };
        if next - at < MIN_GAP_S * 1000 {
            return Err(Error::Coded(400, "too_often", format!("A scheduled ask runs at most every {} minutes: {cron:?} runs more often.", MIN_GAP_S / 60)));
        }
        at = next;
    }
    Ok(first)
}

fn message_of(v: Option<&Value>) -> Result<Option<String>> {
    match v {
        None => Ok(None),
        Some(Value::String(m)) if !m.trim().is_empty() && m.len() <= MAX_MESSAGE => Ok(Some(m.trim().to_string())),
        Some(_) => Err(Error::Invalid(format!("message is what the bot is asked: 1 character to {} KiB", MAX_MESSAGE >> 10))),
    }
}

fn str_of(v: Option<&Value>, what: &str) -> Result<Option<String>> {
    match v {
        None => Ok(None),
        Some(Value::String(s)) if !s.trim().is_empty() && s.len() <= 200 => Ok(Some(s.trim().to_string())),
        Some(_) => Err(Error::Invalid(format!("{what} is a string"))),
    }
}

fn bool_of(v: Option<&Value>, what: &str) -> Result<Option<bool>> {
    match v {
        None => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(Error::Invalid(format!("{what} is true or false"))),
    }
}

/// A once-routine's time (`at`, Unix seconds, at least a minute away): the cron line that fires
/// on that minute in UTC (its turn turns the routine off after it runs).
fn once_cron(at: i64) -> Result<String> {
    if at < now() + 60 {
        return Err(Error::Invalid("at is a time at least a minute from now (Unix seconds)".into()));
    }
    let t = chrono::DateTime::from_timestamp(at, 0).ok_or_else(|| Error::Invalid("at is a time (Unix seconds)".into()))?;
    use chrono::{Datelike, Timelike};
    Ok(format!("{} {} {} {} *", t.minute(), t.hour(), t.day(), t.month()))
}

/// `only_if` from a request, checked as the routine's maker reads it now: a `service_failing`
/// environment they can't read is a 400.
async fn only_if_of(code: &Arc<Code>, person: &str, v: Option<&Value>) -> Result<Option<Option<String>>> {
    let c = Condition::of(v)?;
    if let Some(Some(Condition::ServiceFailing { service, environment })) = &c {
        code.apps_environment(person, service, environment).await.map_err(|e| Error::Coded(400, "unknown_service", format!("{service}'s {environment}: {e}")))?;
    }
    Ok(c.map(|c| c.map(|c| c.column())))
}

/// `repo` from a request (`owner/name`, or null to clear it): the bot must reach it within its
/// maker's rights now (§5.12), else 400 `no_access`.
fn repo_of(code: &Code, bot: &BotRow, person: &str, v: Option<&Value>) -> Result<Option<Option<String>>> {
    let name = match v {
        None => return Ok(None),
        Some(Value::Null) => return Ok(Some(None)),
        Some(Value::String(n)) => n.trim(),
        Some(_) => return Err(Error::Invalid("repo is owner/name, or null".into())),
    };
    let no_access = || Error::Coded(400, "no_access", format!("@{} can't reach {name} for @{}: its routines work only in repos it may use for them.", bot.handle, code.owner_name_of(person)));
    let (owner, repo) = name.split_once('/').ok_or_else(|| Error::Invalid("repo is owner/name".into()))?;
    let r = code.find_repo(owner, repo).map_err(|_| no_access())?;
    let rights = code.bot_caller_with(bot.clone(), None, Some(person.to_string()))?;
    if rights.permission_on(&r).is_none() {
        return Err(no_access());
    }
    Ok(Some(Some(r.id)))
}

/// What a request does to a routine's standing approvals (§5.12): `None` when it names none.
/// Only a person in their signed-in session adds one (`Code::in_person`); a bot's turn asks its
/// person with a card instead (`Ask`: the ones it would add), and any other token is refused (403
/// `needs_session`). Taking one away is anyone's who may change the routine.
enum StandingChange {
    Set(Vec<Standing>),
    Ask { kept: Vec<Standing>, wanted: Value },
}

async fn standing_input(code: &Arc<Code>, caller: &Caller, via: crate::api::Via, person: &str, v: Option<&Value>, existing: &[Standing], bot_asks: bool) -> Result<Option<StandingChange>> {
    let Some(v) = v else { return Ok(None) };
    let list = standing_from(code, person, v, existing).await?;
    let adds = list.iter().any(|s| !existing.iter().any(|e| e.id == s.id));
    if !adds || Code::in_person(caller, via) {
        return Ok(Some(StandingChange::Set(list)));
    }
    if bot_asks {
        let kept = existing.iter().filter(|e| list.iter().any(|s| s.id == e.id)).cloned().collect();
        // The new ones, by the service's name: the card says which deploys they are.
        let new: Vec<Value> = added(existing, &list).iter().map(|s| json!({ "action": s.action, "service": s.service, "service_name": s.service_name, "environment": s.environment })).collect();
        return Ok(Some(StandingChange::Ask { kept, wanted: json!(new) }));
    }
    code.person_decides(caller, via, "Approving a routine's actions in advance", "/dashboard/bots")?;
    Ok(Some(StandingChange::Set(list)))
}

/// The standing approvals in `new` that `old` didn't have.
fn added<'a>(old: &[Standing], new: &'a [Standing]) -> Vec<&'a Standing> {
    new.iter().filter(|s| !old.iter().any(|o| o.id == s.id)).collect()
}

/// The bot's admins, or a bot's turn for its person (§4.4: they manage the bot's owner and wait on
/// it); the bot.
fn manager(code: &Code, caller: &Caller, owner: &str, handle: &str) -> Result<(Owner, BotRow, Option<super::manage::Acting>)> {
    if caller.bot().is_none() {
        let o = admin_owner(code, caller, owner)?;
        let b = bot_or_404(code, &o, handle)?;
        return Ok((o, b, None));
    }
    let b = bot_or_404(code, &member_owner(code, caller, owner)?, handle)?;
    let (o, a) = super::manage::gate(code, caller, owner, super::manage::Change::State(&b))?;
    Ok((o, b, a))
}

/// Who made a schedule: a person (a bot's turn makes it for its person: the one recorded as
/// asking it, else its principal; §5.14), never a bot or the operator. Its runs act as them.
fn maker(code: &Code, caller: &Caller, acting: Option<&super::manage::Acting>) -> Result<String> {
    if let Some(a) = acting {
        return match turn_person(code, &a.turn)? {
            p if p != super::OPERATOR => Ok(p),
            _ => Err(Error::Forbidden("a scheduled ask runs within its maker's rights: ask for it as a person, signed in with your own account".into())),
        };
    }
    match caller {
        Caller::Owner { id, bot: None, .. } if code.db.owner_by_id(id)?.is_some_and(|o| o.kind == crate::model::OwnerKind::User) => Ok(id.clone()),
        // A signed-in admin with an account makes it as that person (`bots::acting_person`).
        Caller::Admin if super::acting_person(caller).is_some_and(|p| p != super::OPERATOR) => Ok(super::acting_person(caller).unwrap_or_default()),
        Caller::Owner { bot: None, .. } | Caller::Admin => {
            Err(Error::Forbidden("a scheduled ask runs within its maker's rights: make it as a person, signed in or with your own token".into()))
        }
        _ => Err(Error::Forbidden("a bot schedules nothing".into())),
    }
}

/// The person a bot's turn works for: the one recorded as asking it, else its principal.
fn turn_person(code: &Code, t: &super::turn::TurnRow) -> Result<String> {
    let row = code.db.sql().read(|c| crate::mcp_flow::person_row(c, &t.id))?;
    Ok(row.unwrap_or_else(|| t.principal.clone()))
}

/// The schedule `id` of the bot `owner/handle`, for its admins (404 when it's another bot's).
fn admin_schedule(code: &Code, caller: &Caller, owner: &str, handle: &str, id: &str) -> Result<(Owner, BotRow, Row, Option<super::manage::Acting>)> {
    let (o, b, a) = manager(code, caller, owner, handle)?;
    let s = one(code.db.sql(), id)?.filter(|s| s.bot_id == b.id).ok_or_else(|| Error::NotFound(format!("schedule {id}")))?;
    // A bot changes only its person's own routines.
    if let Some(a) = &a
        && turn_person(code, &a.turn)? != s.made_by
    {
        return Err(Error::NotFound(format!("schedule {id}")));
    }
    Ok((o, b, s, a))
}

/// A routine's words for a receipt.
fn routine_text(verb: &str, message: &str) -> String {
    format!("{verb}: {}", super::turn::first_line(message, 80))
}

/// `GET …/bots/{handle}/schedules` → `ScheduledAsk[]`, oldest first.
async fn list(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>) -> Result<Json<Vec<Value>>> {
    let o = member_owner(&code, &caller, &owner)?;
    let b = bot_or_404(&code, &o, &handle)?;
    let rows = code.db.sql().query(&format!("{SELECT} WHERE s.bot_id = ? ORDER BY s.created_at, s.id"), [b.id.as_str()], row)?;
    Ok(Json(rows.iter().map(|s| schedule_json(&code, s, sees_waiting(&code, &caller, &o.id, s))).collect::<Result<_>>()?))
}

/// Whom a run waits on, and for what, is its maker's and the bot's admins' to see.
fn sees_waiting(code: &Code, caller: &Caller, bot_owner: &str, s: &Row) -> bool {
    Code::manages(caller, bot_owner) || s.made_by == code.bot_actor(caller)
}

/// [`sees_waiting`] of the routine `id`, for the agents stream (`agents::reads`). `None`: it's gone.
pub(crate) fn may_see_waiting(code: &Code, caller: &Caller, id: &str) -> Result<Option<bool>> {
    let Some(s) = one(code.db.sql(), id)? else { return Ok(None) };
    Ok(bot_by_id(code.db.sql(), &s.bot_id)?.map(|b| sees_waiting(code, caller, &b.owner_id, &s)))
}

/// The routine `id` as it is now for whoever doesn't see that. `None`: it's gone, or couldn't be read.
pub(crate) fn without_waiting(code: &Code, id: &str) -> Option<Value> {
    let s = one(code.db.sql(), id).ok().flatten()?;
    schedule_json(code, &s, false).ok()
}

/// Why a change from a token that read outside text in the last hour pauses the routine (§5.12):
/// its words never run unattended until its person confirms them.
fn paused_untrusted(code: &Code, person: &str, what: &str) -> String {
    format!("Paused: changed by a token that read outside text ({what}); @{} confirms it in their session before it runs again.", code.owner_name_of(person))
}

/// The cards a bot's turn opens for its person about a routine (§5.12): the standing approvals it
/// asked for (`routine.standing`), and confirming a change it made after reading outside text
/// (`routine.confirm`). Each is done on their yes, in their session, through `PATCH`.
fn routine_cards(code: &Code, a: &super::manage::Acting, bot: &BotRow, id: &str, message: &str, wanted: Option<&Value>, confirm: bool) -> Result<Vec<Value>> {
    let mut asked = Vec::new();
    let short = super::turn::first_line(message, 80);
    if let Some(w) = wanted {
        let what: Vec<String> = w.as_array().into_iter().flatten().map(|x| format!("deploy {} to {}", x["service_name"].as_str().unwrap_or("?"), x["environment"].as_str().unwrap_or("?"))).collect();
        let title = format!("@{} asks you to approve in advance, for a routine (\"{short}\"): {}", a.bot.handle, what.join(", "));
        let (_, v) = super::manage::approval(code, a, bot, "routine.standing", title, json!({ "routine": id, "standing": w, "turn": a.turn.id }))?;
        asked.push(v.0["approval"].clone());
    }
    if confirm {
        let title = format!("@{} changed a routine (\"{short}\") after reading outside text: confirm it before it runs again", a.bot.handle);
        let (_, v) = super::manage::approval(code, a, bot, "routine.confirm", title, json!({ "routine": id, "confirm": true }))?;
        asked.push(v.0["approval"].clone());
    }
    Ok(asked)
}

/// `POST …/bots/{handle}/schedules` (`ScheduledAskInput` → `ScheduledAsk`, with `asked`: the cards
/// a bot's turn opened for its person).
async fn create(State(code): S, caller: Caller, via: Via, Path((owner, handle)): Path<(String, String)>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let (o, bot, acting) = manager(&code, &caller, &owner, &handle)?;
    let person = Code::in_person(&caller, via);
    let by = maker(&code, &caller, acting.as_ref())?;
    let message = message_of(b.get("message"))?.ok_or_else(|| Error::Invalid("message is required".into()))?;
    let at = b.get("at").filter(|v| !v.is_null()).map(|v| v.as_i64().ok_or_else(|| Error::Invalid("at is a time (Unix seconds)".into()))).transpose()?;
    let once = at.is_some();
    let (cron, timezone) = match at {
        Some(at) => (once_cron(at)?, "UTC".to_string()),
        None => (
            str_of(b.get("cron"), "cron")?.ok_or_else(|| Error::Invalid("cron (when it repeats) or at (once) is required".into()))?,
            str_of(b.get("timezone"), "timezone")?.unwrap_or_else(|| "UTC".into()),
        ),
    };
    let only_if = only_if_of(&code, &by, b.get("only_if")).await?.flatten();
    let repo = repo_of(&code, &bot, &by, b.get("repo"))?.flatten();
    let (standing, wanted) = match standing_input(&code, &caller, via, &by, b.get("standing"), &[], acting.is_some()).await? {
        None => (vec![], None),
        Some(StandingChange::Set(l)) => (l, None),
        Some(StandingChange::Ask { kept, wanted }) => (kept, Some(wanted)),
    };
    // Made by a token that read outside text: paused until its person confirms it (§5.12).
    let untrusted = crate::mcp_flow::handed_untrusted();
    let enabled = bool_of(b.get("enabled"), "enabled")?.unwrap_or(true) && untrusted.is_none();
    let note = untrusted.as_deref().map(|w| paused_untrusted(&code, &by, w));
    let next = when(&cron, &timezone)?;
    let id = new_id("bsc");
    let actor = code.bot_actor(&caller);
    code.db.sql().write(|c| -> Result<()> {
        let n: i64 = c.query_row("SELECT COUNT(*) FROM bot_schedules WHERE bot_id = ?", [bot.id.as_str()], |r| r.get(0))?;
        if n >= MAX_PER_BOT {
            return Err(Error::Coded(409, "too_many", format!("@{} has {MAX_PER_BOT} scheduled asks, the most it may.", bot.handle)));
        }
        let mine: i64 = c.query_row("SELECT COUNT(*) FROM bot_schedules WHERE bot_id = ? AND made_by = ?", params![bot.id, by], |r| r.get(0))?;
        if mine >= MAX_PER_PERSON {
            return Err(Error::Coded(409, "too_many", format!("@{} has {MAX_PER_PERSON} routines of @{}'s, the most one person has on one bot.", bot.handle, code.owner_name_of(&by))));
        }
        let t = now();
        c.execute(
            "INSERT INTO bot_schedules (id, bot_id, message, made_by, created_at, updated_at, once, only_if, repo_id, standing, untrusted, untrusted_what, note) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![id, bot.id, message, by, t, t, once as i64, only_if, repo, serde_json::to_string(&standing).unwrap_or_else(|_| "[]".into()), untrusted.is_some() as i64, untrusted, note],
        )?;
        // Its turns start with what the token that made it read, for the rest of the hour, and
        // with a marked token's marks on every run (docs/mcp.md, "Hand-offs carry the marks").
        crate::mcp_flow::hand_marks(c, &id)?;
        // Its turns are never wider than what made it (§5.14): the token its maker used, or the
        // turn of theirs that made it.
        match &acting {
            Some(a) => crate::mcp_flow::copy_within(c, &a.turn.id, &id)?,
            None => crate::mcp_flow::hand_within(c, &id)?,
        }
        crate::mcp_flow::keep(c, &id, person)?;
        if let Some(a) = &acting {
            super::manage::receipt(c, a, "routine.created", &id, &routine_text(if once { "Made a one-off routine" } else { "Made a routine" }, &message), &json!({}))?;
        }
        let ms = crate::db::now_ms();
        c.wake("roll_automations");
        c.execute(
            "INSERT INTO automations (id, owner_id, spec, enabled, source, revision, cursor, created_at, updated_at, created_by, next_at) VALUES (?, ?, ?, ?, ?, 1, 0, ?, ?, 'roll', ?)",
            params![automation_of(&id), bot.owner_id, spec(&bot.handle, &cron, &timezone).to_string(), enabled as i64, BOT_SOURCE, ms, ms, enabled.then_some(next)],
        )?;
        audit(c, &o.id, Some(&bot.id), &actor, "schedule.add", &json!({ "schedule": id, "cron": cron, "timezone": timezone, "untrusted": untrusted.is_some() }))?;
        Ok(())
    })?;
    let asked = match &acting {
        Some(a) => routine_cards(&code, a, &bot, &id, &message, wanted.as_ref(), untrusted.is_some())?,
        None => vec![],
    };
    code.wake_automations(&bot.owner_id);
    if let Some(a) = &acting {
        code.push_bot_session(&a.turn.session);
    }
    code.push_routine(&id);
    let s = one(code.db.sql(), &id)?.ok_or_else(|| Error::NotFound(format!("schedule {id}")))?;
    let mut v = schedule_json(&code, &s, true)?;
    v["asked"] = json!(asked);
    Ok((StatusCode::CREATED, Json(v)))
}

/// `PATCH …/schedules/{id}` (`Partial<ScheduledAskInput>` → `ScheduledAsk`, with `asked`).
/// Turning it on again clears its note; whoever edits it becomes its maker (its runs act within
/// their rights), and its standing approvals another person gave go (§5.12). `confirm: true`, in
/// its person's session, confirms a change made after reading outside text. A change compares the
/// routine's revision and swaps it: one that raced another is 409 `stale`.
async fn edit(State(code): S, caller: Caller, via: Via, Path((owner, handle, id)): Path<(String, String, String)>, Body(b): Body) -> Result<Json<Value>> {
    let (o, bot, s, acting) = admin_schedule(&code, &caller, &owner, &handle, &id)?;
    let person = Code::in_person(&caller, via);
    let by = maker(&code, &caller, acting.as_ref())?;
    let message = message_of(b.get("message"))?.unwrap_or(s.message.clone());
    let at = b.get("at").filter(|v| !v.is_null()).map(|v| v.as_i64().ok_or_else(|| Error::Invalid("at is a time (Unix seconds)".into()))).transpose()?;
    let once = at.is_some() || (s.once && b.get("cron").is_none());
    let (cron, timezone) = match at {
        Some(at) => (once_cron(at)?, "UTC".to_string()),
        None => (str_of(b.get("cron"), "cron")?.unwrap_or(s.cron.clone()), str_of(b.get("timezone"), "timezone")?.unwrap_or(s.timezone.clone())),
    };
    let only_if = only_if_of(&code, &by, b.get("only_if")).await?.unwrap_or(s.only_if.clone());
    let repo = repo_of(&code, &bot, &by, b.get("repo"))?.unwrap_or(s.repo_id.clone());
    // A new maker's routine carries only the standing approvals they gave themselves.
    let base: Vec<Standing> = s.standing.iter().filter(|x| x.by == by).cloned().collect();
    let dropped: Vec<String> = s.standing.iter().filter(|x| x.by != by).map(Standing::text).collect();
    let (standing, wanted) = match standing_input(&code, &caller, via, &by, b.get("standing"), &base, acting.is_some()).await? {
        None => (base.clone(), None),
        Some(StandingChange::Set(l)) => (l, None),
        Some(StandingChange::Ask { kept, wanted }) => (kept, Some(wanted)),
    };
    let confirm = bool_of(b.get("confirm"), "confirm")?.unwrap_or(false);
    if confirm {
        code.person_decides(&caller, via, "Confirming a routine changed after reading outside text", "/dashboard/bots")?;
    }
    let untrusted = match crate::mcp_flow::handed_untrusted() {
        Some(w) => Some(w),
        None if confirm => None,
        None => s.untrusted.clone(),
    };
    let enabled = bool_of(b.get("enabled"), "enabled")?.unwrap_or(s.enabled || (confirm && s.untrusted.is_some())) && untrusted.is_none();
    let note = match (&untrusted, enabled) {
        (Some(w), _) => Some(paused_untrusted(&code, &by, w)),
        (None, true) => None,
        (None, false) => s.note.clone(),
    };
    let next = when(&cron, &timezone)?;
    let actor = code.bot_actor(&caller);
    let undo = json!({ "message": s.message, "cron": s.cron, "timezone": s.timezone, "enabled": s.enabled, "only_if": s.only_if, "once": s.once, "repo_id": s.repo_id, "standing": s.standing, "rev": s.rev + 1, "made_by": s.made_by });
    code.db.sql().write(|c| -> Result<()> {
        let t = now();
        // Undo puts its maker back with its words, and what they were asked within (a routine acts
        // as whoever wrote its current prompt, never one person's words on another's rights).
        let mut undo = undo.clone();
        undo["within"] = json!(crate::mcp_flow::within_row(c, &s.id)?);
        let n = c.execute(
            "UPDATE bot_schedules SET message = ?, made_by = ?, once = ?, only_if = ?, repo_id = ?, standing = ?, untrusted = ?, untrusted_what = ?, note = ?, updated_at = ?, rev = rev + 1 WHERE id = ? AND rev = ?",
            params![message, by, once as i64, only_if, repo, serde_json::to_string(&standing).unwrap_or_else(|_| "[]".into()), untrusted.is_some() as i64, untrusted, note, t, s.id, s.rev],
        )?;
        if n != 1 {
            return Err(Error::Coded(409, "stale", "The routine changed meanwhile: read it again and decide from what's there now.".into()));
        }
        crate::mcp_flow::hand_marks(c, &s.id)?;
        // Its editor is its maker now: its turns are within what they edited it with.
        match &acting {
            Some(a) => crate::mcp_flow::copy_within(c, &a.turn.id, &s.id)?,
            None => crate::mcp_flow::hand_within(c, &s.id)?,
        }
        crate::mcp_flow::keep(c, &s.id, person)?;
        // A person's yes to a bot's card made this: its follow-up, in this write (§5.14).
        super::parked::ride_along(c)?;
        if let Some(a) = &acting {
            let verb = if !enabled && s.enabled { "Paused a routine" } else { "Changed a routine" };
            let mut text = routine_text(verb, &message);
            if !dropped.is_empty() {
                text.push_str(&format!(" (its approvals in advance another person gave went: {})", dropped.join("; ")));
            }
            super::manage::receipt(c, a, "routine.updated", &s.id, &text, &undo)?;
        }
        c.wake("roll_automations");
        c.execute(
            "UPDATE automations SET spec = ?, enabled = ?, next_at = ?, updated_at = ?, revision = revision + 1 WHERE id = ?",
            params![spec(&bot.handle, &cron, &timezone).to_string(), enabled as i64, enabled.then_some(next), crate::db::now_ms(), automation_of(&s.id)],
        )?;
        audit(c, &o.id, Some(&bot.id), &actor, "schedule.edit", &json!({ "schedule": s.id, "cron": cron, "timezone": timezone, "enabled": enabled, "untrusted": untrusted.is_some(), "dropped": dropped }))?;
        Ok(())
    })?;
    let asked = match &acting {
        Some(a) => routine_cards(&code, a, &bot, &id, &message, wanted.as_ref(), untrusted.is_some() && s.untrusted.is_none())?,
        None => vec![],
    };
    code.wake_automations(&bot.owner_id);
    if let Some(a) = &acting {
        code.push_bot_session(&a.turn.session);
    }
    code.push_routine(&id);
    let s = one(code.db.sql(), &id)?.ok_or_else(|| Error::NotFound(format!("schedule {id}")))?;
    let mut v = schedule_json(&code, &s, true)?;
    v["asked"] = json!(asked);
    if !dropped.is_empty() {
        v["dropped"] = json!(dropped);
    }
    Ok(Json(v))
}

/// A person's yes to a routine's card (`routine.standing`, `routine.confirm`; [`routine_cards`]):
/// the change, through `PATCH` in their session. A standing approval it adds is a receipt on the
/// turn that asked, with Undo.
pub(crate) async fn card_approved(code: &Arc<Code>, caller: &Caller, bot: &BotRow, action: &str, body: &Value) -> Result<()> {
    let Some(id) = body["routine"].as_str() else { return Err(Error::Coded(409, "gone", "That routine is gone: nothing changed.".into())) };
    let owner = code.owner_name_of(&bot.owner_id);
    let before = one(code.db.sql(), id)?.map(|s| s.standing).unwrap_or_default();
    let patch = match action {
        "routine.standing" => {
            let mut wanted: Vec<Value> = before.iter().map(|s| json!({ "action": s.action, "service": s.service, "environment": s.environment })).collect();
            wanted.extend(body["standing"].as_array().cloned().unwrap_or_default());
            json!({ "standing": wanted })
        }
        _ => json!({ "confirm": true }),
    };
    let _ = edit(State(code.clone()), caller.clone(), crate::api::Via::Session, Path((owner, bot.handle.clone(), id.to_string())), Body(patch)).await?;
    if action == "routine.standing"
        && let Some(turn) = body["turn"].as_str()
        && let Some(after) = one(code.db.sql(), id)?
        && let Some(t) = super::turn::turn_by_id(code.db.sql(), turn)?
    {
        let asker: String = code.db.sql().query_row("SELECT bot_id FROM bot_sessions WHERE id = ?", [t.session.as_str()], |r| r.get(0))?;
        let Some(asker) = bot_by_id(code.db.sql(), &asker)? else { return Ok(()) };
        let a = super::manage::Acting { bot: asker, root: t.id.clone(), turn: t };
        code.db.sql().write(|c| -> code_sql::Result<()> {
            for n in added(&before, &after.standing) {
                super::manage::receipt(c, &a, "routine.approved", id, &format!("Approved in advance for a routine: {}", n.text()), &json!({ "standing": n.id }))?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// Inside a write: a schedule and its automation gone (its runs cancelled).
pub(crate) fn drop_on(c: &Conn<'_>, owner_id: &str, id: &str) -> code_sql::Result<()> {
    let a = automation_of(id);
    crate::agents::automations::engine::cancel_runs_of(c, owner_id, &a, "the scheduled ask was deleted")?;
    c.execute("UPDATE automations SET deleted_at = ?, next_at = NULL, enabled = 0 WHERE id = ?", params![crate::db::now_ms(), a])?;
    c.execute("DELETE FROM bot_schedules WHERE id = ?", [id])?;
    c.execute("DELETE FROM mcp_flow_kept WHERE id = ?", [id])?;
    Ok(())
}

/// `DELETE …/schedules/{id}` → 204. Sessions it started stay.
async fn remove(State(code): S, caller: Caller, Path((owner, handle, id)): Path<(String, String, String)>) -> Result<StatusCode> {
    let (o, bot, s, acting) = admin_schedule(&code, &caller, &owner, &handle, &id)?;
    let actor = code.bot_actor(&caller);
    code.db.sql().write(|c| -> code_sql::Result<()> {
        drop_on(c, &bot.owner_id, &s.id)?;
        if let Some(a) = &acting {
            super::manage::receipt(c, a, "routine.removed", &s.id, &routine_text("Removed a routine", &s.message), &json!({}))?;
        }
        audit(c, &o.id, Some(&bot.id), &actor, "schedule.remove", &json!({ "schedule": s.id }))
    })?;
    code.push_routine_removed(&bot.owner_id, &bot.id, &s.id);
    Ok(StatusCode::NO_CONTENT)
}

fn key_of(b: &Value) -> Result<String> {
    match b.get("key") {
        Some(Value::String(k)) if !k.is_empty() && k.len() <= 200 => Ok(k.clone()),
        _ => Err(Error::Invalid("key is required: a string of at most 200 characters (the same key returns the same session)".into())),
    }
}

/// `POST …/schedules/{id}/run` (`{key}` → `Turn`): Run now, as the schedule runs (its maker's
/// rights, unattended): the turn it queued in its maker's chat. The same key answers the same turn.
async fn run_now(State(code): S, caller: Caller, Path((owner, handle, id)): Path<(String, String, String)>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let (_, _, s, _) = admin_schedule(&code, &caller, &owner, &handle, &id)?;
    let key = key_of(&b)?;
    let sent = match code.ask_on_schedule(&s.id, &format!("schedule:{}:now:{key}", s.id)).await? {
        Asked::Turn(sent) => sent,
        Asked::Off(why) | Asked::Skipped(why) => return Err(Error::Coded(409, "schedule_off", why)),
    };
    let v = turns_json(&code, &sent.session, Some(&sent.turn))?.into_iter().next().ok_or_else(|| Error::NotFound(format!("turn {}", sent.turn)))?;
    Ok((if sent.new { StatusCode::CREATED } else { StatusCode::OK }, Json(v)))
}

/// What a schedule's run did.
pub(crate) enum Asked {
    /// The turn it queued in its maker's chat (or queued before, for the same key).
    Turn(super::sessions::Sent),
    /// It's off, or it turned itself off: why.
    Off(String),
    /// Its check before the model said there's nothing to do (`only_if`): why.
    Skipped(String),
}

impl Code {
    /// Ask the schedule's bot (`key`: the firing or the Run now): one unattended turn in its
    /// maker's chat with the bot, within their rights now.
    pub(crate) async fn ask_on_schedule(self: &Arc<Self>, id: &str, key: &str) -> Result<Asked> {
        let asked = self.ask_routine(id, key).await;
        // Run, skipped or turned off: the dashboard sees it at once.
        self.push_routine(id);
        asked
    }

    async fn ask_routine(self: &Arc<Self>, id: &str, key: &str) -> Result<Asked> {
        let sql = self.db.sql();
        if let Some((turn, session)) = sql.query_row("SELECT id, session_id FROM bot_turns WHERE key = ?", [key], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).optional()? {
            return Ok(Asked::Turn(super::sessions::Sent { session, turn, new: false }));
        }
        let Some(s) = one(sql, id)? else { return Ok(Asked::Off("the scheduled ask was deleted".into())) };
        let Some(bot) = bot_by_id(sql, &s.bot_id)? else { return Ok(Asked::Off("its bot was deleted".into())) };
        // Changed after reading outside text and not confirmed yet: it never runs (§5.12).
        if let Some(what) = &s.untrusted {
            return Ok(Asked::Off(paused_untrusted(self, &s.made_by, what)));
        }
        let maker = self.person_caller(&s.made_by)?;
        let name = self.owner_name_of(&s.made_by);
        let off = match &maker {
            Some(m) if Code::manages(m, &bot.owner_id) => None,
            _ => Some(format!("Off: @{name}, who set it up, can no longer change @{}. {} can turn it on again, as themselves.", bot.handle, self.fixer(&bot.owner_id, true))),
        };
        let repo = match off {
            Some(why) => Err(why),
            None => self.routine_repo(&bot, &s).map_err(|e| format!("Off: {e}")),
        };
        let repo = match repo {
            Ok(r) => r,
            Err(why) => {
                self.db.sql().write(|c| -> code_sql::Result<()> {
                    c.execute("UPDATE bot_schedules SET note = ?, updated_at = ? WHERE id = ?", params![why, now(), s.id])?;
                    c.execute("UPDATE automations SET enabled = 0, next_at = NULL WHERE id = ?", [automation_of(&s.id)])?;
                    audit(c, &bot.owner_id, Some(&bot.id), super::OPERATOR, "schedule.off", &json!({ "schedule": s.id, "made_by": name }))
                })?;
                return Ok(Asked::Off(why));
            }
        };
        // Its check before the model (a firing's, not a Run now's): nothing to do is no turn.
        if !key.contains(":now:")
            && let Some(why) = self.nothing_to_do(&s, repo.as_ref()).await?
        {
            // A one-off has had its one firing: it turns itself off, saying why it asked nothing.
            self.db.sql().write(|c| -> code_sql::Result<()> {
                c.execute("UPDATE bot_schedules SET note = ?, updated_at = ? WHERE id = ?", params![why, now(), s.id])?;
                if s.once {
                    c.execute("UPDATE automations SET enabled = 0, next_at = NULL WHERE id = ?", [automation_of(&s.id)])?;
                }
                Ok(())
            })?;
            return Ok(Asked::Skipped(why));
        }
        let ask = ChatAsk {
            bot: &bot,
            person: &s.made_by,
            asked_by: None,
            principal: &s.made_by,
            attended: false,
            direct: false,
            origin: "schedule",
            message: &s.message,
            model: bot.model.clone(),
            key,
            // What the routine holds and the person it was made for, in the turn's own write
            // (crate::mcp_flow::hand_on).
            routine: Some(&s.id),
            carries: None,
        };
        let sent = chat_send(self, &ask)?;
        if sent.new {
            self.db.sql().execute("UPDATE bot_schedules SET last_at = ?, last_session = ?, note = NULL WHERE id = ?", params![now(), sent.session, s.id])?;
            // A one-off has run: it turns itself off, saying so (no second scheduler: its cron line
            // names its minute, and this is its only firing).
            if s.once && !key.contains(":now:") {
                self.db.sql().write(|c| -> code_sql::Result<()> {
                    c.execute("UPDATE bot_schedules SET note = 'Ran once.', updated_at = ? WHERE id = ?", params![now(), s.id])?;
                    c.execute("UPDATE automations SET enabled = 0, next_at = NULL WHERE id = ?", [automation_of(&s.id)])?;
                    Ok(())
                })?;
            }
        }
        Ok(Asked::Turn(sent))
    }

    /// The repo a routine's turn works in, within its maker's rights now: its own (§5.12), which
    /// the bot must still reach for them, else the chat's best (§2.1).
    pub(crate) fn routine_repo(&self, bot: &BotRow, s_repo: &impl RoutineRepo) -> Result<Option<crate::model::RepoRow>> {
        let (repo_id, made_by) = s_repo.repo_and_maker();
        let Some(id) = repo_id else { return chat_repo(self, bot, made_by) };
        let rights = self.bot_caller_with(bot.clone(), None, Some(made_by.to_string()))?;
        match self.db.repo_by_id(id)? {
            Some(r) if rights.permission_on(&r).is_some() => Ok(Some(r)),
            Some(r) => Err(Error::Forbidden(format!("@{} can no longer reach {} for @{}.", bot.handle, r.full_name(), self.owner_name_of(made_by)))),
            None => Err(Error::NotFound("its repo was deleted.".into())),
        }
    }

    /// A routine's check before the model (`only_if`): why there's nothing to do, or `None` to ask.
    /// The repo checks read its repo: with none, there's nothing to check. A run whose last run
    /// still waits on its person's yes skips too (§5.12, "Parked asks").
    async fn nothing_to_do(self: &Arc<Self>, s: &Row, repo: Option<&crate::model::RepoRow>) -> Result<Option<String>> {
        if let Some(why) = super::unattended::waiting(self, &s.id)? {
            return Ok(Some(why));
        }
        if let Some(Condition::ServiceFailing { service, environment }) = Condition::from_column(s.only_if.as_deref()) {
            return Ok(match super::unattended::failing(self, &s.made_by, &service, &environment).await {
                Ok(Some(_)) => None,
                Ok(None) => Some(format!("Skipped: {service}'s {environment} is healthy.")),
                Err(e) => Some(format!("Skipped: roll couldn't read {service}'s {environment} for @{}: {e}", self.owner_name_of(&s.made_by))),
            });
        }
        let Some(repo) = repo else {
            return Ok(s.only_if.is_some().then(|| "Skipped: the bot has no repo to check.".to_string()));
        };
        match s.only_if.as_deref() {
            Some("default_branch_moved") => {
                let head = self.head(repo)?.map(|h| h.to_string()).unwrap_or_default();
                let seen: Option<String> = self.db.sql().query_row("SELECT seen_head FROM bot_schedules WHERE id = ?", [s.id.as_str()], |r| r.get(0))?;
                if seen.as_deref() == Some(head.as_str()) {
                    return Ok(Some(format!("Skipped: {}'s {} hasn't moved since the last run.", repo.full_name(), repo.default_branch)));
                }
                self.db.sql().execute("UPDATE bot_schedules SET seen_head = ? WHERE id = ?", params![head, s.id])?;
                Ok(None)
            }
            Some("open_changes") => {
                let open: i64 = self.db.sql().query_row("SELECT COUNT(*) FROM changes WHERE repo_id = ? AND state = 'open'", [repo.id.as_str()], |r| r.get(0))?;
                Ok((open == 0).then(|| format!("Skipped: {} has no open changes.", repo.full_name())))
            }
            _ => Ok(None),
        }
    }
}

// ── the step ──

pub(crate) struct Ask;

#[async_trait::async_trait]
impl StepKind for Ask {
    fn info(&self) -> StepInfo {
        super::turn::step_info(ASK, "Ask a bot on its schedule", "roll's own: open the scheduled ask's session", &["session"])
    }

    fn check(&self, _owner: &OwnerRef, _config: &Value) -> std::result::Result<(), String> {
        Err(super::turn::ROLLS_OWN.into())
    }

    fn default_retry(&self) -> Retry {
        Retry { attempts: 5, backoff_s: 30 }
    }

    fn default_timeout(&self) -> Duration {
        Duration::from_secs(15 * 60)
    }

    async fn run(&self, ctx: &mut StepContext) -> StepOutcome {
        let Some(id) = ctx.automation().as_str().strip_prefix("aut_").map(str::to_string) else { return StepOutcome::Fail("not a scheduled ask".into()) };
        let key = format!("schedule:{id}:{}", ctx.context()["event"]["id"].as_str().unwrap_or_default());
        match ctx.code.ask_on_schedule(&id, &key).await {
            Ok(Asked::Turn(sent)) => StepOutcome::Done(json!({ "session": sent.session, "turn": sent.turn })),
            Ok(Asked::Off(why)) => StepOutcome::Done(json!({ "off": why })),
            Ok(Asked::Skipped(why)) => StepOutcome::Done(json!({ "skipped": why })),
            Err(e) => StepOutcome::Retry(e.to_string()),
        }
    }
}

/// Undo a bot's routine change (§4.4): a routine it made goes; one it changed is as it was.
pub(crate) fn undo(code: &Code, kind: &str, id: &str, undo: &Value) -> Result<()> {
    let Some(s) = one(code.db.sql(), id)? else { return Err(Error::Coded(409, "undone", "That routine is gone already.".into())) };
    let Some(bot) = bot_by_id(code.db.sql(), &s.bot_id)? else { return Ok(()) };
    if kind == "routine.created" {
        code.db.sql().write(|c| drop_on(c, &bot.owner_id, &s.id))?;
        code.push_routine_removed(&bot.owner_id, &bot.id, &s.id);
        return Ok(());
    }
    // A standing approval a turn added (§5.12): gone, the rest as they are.
    if kind == "routine.approved" {
        // Read and written in one write: a change in between can't be lost.
        code.db.sql().write(|c| -> code_sql::Result<()> {
            let standing: String = c.query_row("SELECT standing FROM bot_schedules WHERE id = ?", [s.id.as_str()], |r| r.get(0))?;
            let left: Vec<Standing> = standing_of_column(&standing).into_iter().filter(|a| undo["standing"].as_str() != Some(a.id.as_str())).collect();
            c.execute("UPDATE bot_schedules SET standing = ?, updated_at = ?, rev = rev + 1 WHERE id = ?", params![serde_json::to_string(&left).unwrap_or_else(|_| "[]".into()), now(), s.id])?;
            Ok(())
        })?;
        code.push_routine(&s.id);
        return Ok(());
    }
    let cron = undo["cron"].as_str().unwrap_or(&s.cron).to_string();
    let timezone = undo["timezone"].as_str().unwrap_or(&s.timezone).to_string();
    let enabled = undo["enabled"].as_bool().unwrap_or(s.enabled);
    let next = when(&cron, &timezone).ok();
    // Only the routine as the change left it is put back: one changed since (by anyone) stays. A
    // receipt from before roll kept its revision and maker can't say, so it puts nothing back.
    let (Some(rev), Some(_)) = (undo["rev"].as_i64(), undo["made_by"].as_str()) else {
        return Err(Error::Coded(409, "stale", "This change was made before roll kept what Undo needs: change the routine instead.".into()));
    };
    code.db.sql().write(|c| -> Result<()> {
        let n = c.execute(
            "UPDATE bot_schedules SET message = ?, made_by = ?, once = ?, only_if = ?, repo_id = ?, standing = ?, updated_at = ?, rev = rev + 1 WHERE id = ? AND rev = ?",
            params![
                undo["message"].as_str().unwrap_or(&s.message),
                undo["made_by"].as_str().unwrap_or(&s.made_by),
                undo["once"].as_bool().unwrap_or(s.once) as i64,
                undo["only_if"].as_str(),
                undo["repo_id"].as_str(),
                undo.get("standing").map_or_else(|| serde_json::to_string(&s.standing).unwrap_or_default(), Value::to_string),
                now(),
                s.id,
                rev
            ],
        )?;
        if n != 1 {
            return Err(Error::Coded(409, "stale", "The routine changed since: undo only puts back what that change left.".into()));
        }
        // Its previous maker's, as they made it: within what they were asked within, never the
        // undoer's.
        if undo.get("made_by").is_some() {
            crate::mcp_flow::set_within(c, &s.id, undo["within"].as_str())?;
        }
        crate::mcp_flow::hand_marks(c, &s.id)?;
        crate::mcp_flow::keep(c, &s.id, false)?;
        c.wake("roll_automations");
        c.execute(
            "UPDATE automations SET spec = ?, enabled = ?, next_at = ?, updated_at = ?, revision = revision + 1 WHERE id = ?",
            params![spec(&bot.handle, &cron, &timezone).to_string(), enabled as i64, next.filter(|_| enabled), crate::db::now_ms(), automation_of(&s.id)],
        )?;
        Ok(())
    })?;
    code.wake_automations(&bot.owner_id);
    code.push_routine(&s.id);
    Ok(())
}

/// What [`Code::routine_repo`] reads of a routine: its repo and its maker.
pub(crate) trait RoutineRepo {
    fn repo_and_maker(&self) -> (Option<&str>, &str);
}

impl RoutineRepo for Row {
    fn repo_and_maker(&self) -> (Option<&str>, &str) {
        (self.repo_id.as_deref(), &self.made_by)
    }
}

impl RoutineRepo for (Option<String>, String) {
    fn repo_and_maker(&self) -> (Option<&str>, &str) {
        (self.0.as_deref(), &self.1)
    }
}
