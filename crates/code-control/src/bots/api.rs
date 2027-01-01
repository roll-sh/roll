//! roll bots' routes (docs/code/http-api.md, "Bots"; the design is docs/code/bots.md §8): the
//! bots of an owner under `/v1/code/agents/{owner}/bots…` (routed to the owner's agents node), the
//! conversation on changes and issues, the sessions on a subject, and an owner's public bots.

use super::{ACTIVE_TURNS, BOT_COLS, BotRow, MAX_INSTRUCTIONS, audit, bot_by_handle, bot_row, json_list, level, level_name, parse_json, valid_handle};
use crate::api::{Body, Q};
use crate::db::{now, now_ms};
use crate::model::{Owner, OwnerKind, RepoRow};
use crate::{Caller, Code, Error, RepoPermission, Result, new_id};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use code_sql::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

type S = State<Arc<Code>>;

/// Sessions a page answers.
const PAGE: i64 = 50;
/// The most leads above a bot (its lead, that one's, …; §5.11).
pub const REPORTS_DEPTH: usize = 8;
/// Most repos in an explicit selection. Full access has no such limit.
const MAX_ACCESS: usize = 200;

pub(crate) fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/agents/{owner}/bots", get(list).post(create))
        .route("/v1/code/agents/{owner}/bots/{handle}", get(show).patch(edit).delete(remove))
        .route("/v1/code/agents/{owner}/bots/{handle}/access", get(access).put(set_access))
        .route("/v1/code/agents/{owner}/bots/{handle}/sessions", get(sessions).post(super::sessions::create))
        .route("/v1/code/agents/{owner}/bots/{handle}/sessions/{id}", get(session))
        .route("/v1/code/agents/{owner}/bots/{handle}/sessions/{id}/messages", axum::routing::post(super::sessions::message))
        .route("/v1/code/agents/{owner}/bots/{handle}/sessions/{id}/stop", axum::routing::post(super::sessions::stop))
        .route("/v1/code/agents/{owner}/bots/{handle}/sessions/{id}/report", axum::routing::post(super::sessions::report))
        .route("/v1/code/agents/{owner}/bots/{handle}/chat", get(super::sessions::chat).post(super::sessions::chat_post))
        .route("/v1/code/agents/{owner}/bots/{handle}/chat/stop", axum::routing::post(super::sessions::chat_stop))
        .route("/v1/code/agents/{owner}/bots/{handle}/chat/fresh", axum::routing::post(super::sessions::chat_fresh))
        .route("/v1/code/agents/{owner}/bots/{handle}/chat/read", axum::routing::post(super::sessions::chat_read))
        .route("/v1/code/agents/{owner}/bots/{handle}/exchanges", get(super::exchanges::list).post(super::exchanges::send))
        .route("/v1/code/agents/{owner}/bots/{handle}/actions/{id}/undo", axum::routing::post(super::manage::undo))
        .route("/v1/code/changes/{id}/comments", get(super::comments::list_change).post(super::comments::post_change))
        .route("/v1/code/changes/{id}/comments/{cid}", axum::routing::patch(super::comments::edit_change).delete(super::comments::delete_change))
        .route("/v1/code/work/{id}/comments", get(super::comments::list_work).post(super::comments::post_work))
        .route("/v1/code/work/{id}/comments/{cid}", axum::routing::patch(super::comments::edit_work).delete(super::comments::delete_work))
        .route("/v1/code/repos/{owner}/{repo}/mentionable", get(super::comments::mentionable))
        .route("/v1/code/changes/{id}/bot-sessions", get(change_sessions))
        .route("/v1/code/work/{id}/bot-sessions", get(work_sessions))
        .route("/v1/code/owners/{owner}/bots", get(public_list))
        .route("/v1/code/owners/{owner}/bots/{handle}", get(public_show))
        .route("/v1/code/owners/{owner}/bots/{handle}/activity", get(public_activity))
        .merge(super::goals::routes())
        .merge(super::memory::routes())
        .merge(super::copy::routes())
        .merge(super::pool::routes())
        .merge(super::profile::routes())
        .merge(super::github::routes())
        .merge(super::orgs::routes())
        .merge(super::requests::routes())
        .merge(super::schedules::routes())
        .merge(super::settings::routes())
        .merge(super::stops::routes())
}

// ── who ──

/// The owner, for one of its members (§8: in the org, the person, or one of its bots). Anyone
/// else gets a 404, so a private bot list says nothing about who may read it. A bot of another
/// owner whose person is one of these is told what it can do instead (403 `not_its_owner`): its
/// person sees them anyway, and a 404 reads as an org that isn't there.
pub(crate) fn member_owner(code: &Code, caller: &Caller, owner: &str) -> Result<Owner> {
    let o = code.owner_or_404(owner)?;
    if Code::bot_member(caller, &o.id) {
        return Ok(o);
    }
    if matches!(caller, Caller::Anonymous) {
        return Err(Error::Unauthorized);
    }
    if let Some(me) = caller.bot()
        && let Some(p) = me.principal.as_deref().filter(|p| *p != super::OPERATOR)
        && code.person_caller(p)?.is_some_and(|c| Code::bot_member(&c, &o.id))
    {
        let (who, name, person) = (&me.bot.handle, &o.name, code.owner_name_of(p));
        return Err(Error::Coded(
            403,
            "not_its_owner",
            format!("@{who} isn't one of {name}'s bots, so it doesn't see or change them. It can make one there (@{person} says yes on a card first); anything else is @{person}'s to do, or one of {name}'s own bots'."),
        ));
    }
    Err(Error::NotFound(format!("bots of {owner}")))
}

/// The owner, for its admins: members who don't manage it get a 403.
pub(crate) fn admin_owner(code: &Code, caller: &Caller, owner: &str) -> Result<Owner> {
    let o = member_owner(code, caller, owner)?;
    match caller.bot() {
        _ if Code::manages(caller, &o.id) => Ok(o),
        Some(_) => Err(Error::Forbidden("a bot manages nothing, not even itself".into())),
        None => Err(Error::Forbidden(format!("only {}'s admins change its bots", o.name))),
    }
}

pub(crate) fn bot_or_404(code: &Code, o: &Owner, handle: &str) -> Result<BotRow> {
    bot_by_handle(code.db.sql(), &o.id, handle)?.ok_or_else(|| Error::NotFound(format!("bot {}/{handle}", o.name)))
}

/// Whether `caller` sees `b` on public pages: a public bot, or one of its owner's members.
fn sees(caller: &Caller, b: &BotRow) -> bool {
    b.visibility == "public" || Code::bot_member(caller, &b.owner_id)
}

// ── shapes (docs/code/bots.md §10.6) ──

/// `Home` from the stored `HomeInput`, with the machine's name.
fn home_json(code: &Code, owner_id: &str, home: &str) -> (Value, bool) {
    let h = parse_json(home, json!({}));
    match h["kind"].as_str() {
        Some("machine") => {
            let id = h["id"].as_str().unwrap_or_default();
            let m = crate::agents::store::machine(code.db.sql(), id).ok().flatten().filter(|m| !m.revoked);
            let label = m.as_ref().map_or_else(|| "a removed machine".to_string(), |m| m.name.clone());
            (json!({ "kind": "machine", "id": id, "label": label }), m.is_some() && code.agents.online(id))
        }
        Some("role") => {
            let role = agent_proto::MachineRole::from(h["role"].as_str().unwrap_or("management").to_string());
            let m = crate::agents::roles::pick(code, owner_id, &role).ok().flatten();
            let label = m.as_ref().map_or_else(|| format!("The {} machine (none has the role now)", role.label()), |m| format!("The {} machine ({})", role.label(), m.name));
            (json!({ "kind": "role", "role": role, "id": m.as_ref().map(|m| m.id.clone()), "label": label }), m.is_some_and(|m| code.agents.online(&m.id)))
        }
        _ => {
            let size = h["size"].as_str().or_else(|| code.sandboxes.sizes().first().map(|s| s.name.as_str())).unwrap_or_default();
            // The first turn saves both ids. The canvas follows the machine, even while it sleeps.
            let machine = h["machine"].as_str()
                .and_then(|id| crate::agents::store::machine(code.db.sql(), id).ok().flatten())
                .filter(|m| m.owner_id == owner_id && !m.revoked && m.sandbox.is_some());
            let id = machine.as_ref().map(|m| m.id.as_str());
            (json!({ "kind": "sandbox", "id": id, "size": size, "label": format!("A private sandbox ({size})") }), id.is_some_and(|id| code.agents.online(id)))
        }
    }
}

/// The colours a bot's face may have (§10.1): names, the dashboard holds their tokens. No orange.
pub(crate) const AVATAR_COLORS: [&str; 10] = ["blue", "sky", "teal", "green", "lime", "yellow", "red", "pink", "violet", "slate"];

pub(crate) fn avatar_json(avatar: &str) -> Value {
    // Only generated avatars exist until the upload route does (a later slice).
    let a = parse_json(avatar, json!({}));
    json!({ "kind": "generated", "seed": a["seed"].as_str(), "color": a["color"].as_str() })
}

/// The stored `avatar` from an `Avatar` (`None`: not given): a generated face, with the seed and
/// the colour its maker picked (§10.1; either may be left to the dashboard, which then draws
/// them from the bot's name). Uploaded images come with their route.
fn avatar_input(v: Option<&Value>) -> Result<Option<String>> {
    let v = match v {
        None => return Ok(None),
        Some(Value::Null) => return Ok(Some(json!({ "kind": "generated" }).to_string())),
        Some(v) => v,
    };
    if v["kind"] != "generated" {
        return Err(bad("avatar.kind is generated (uploading an image isn't here yet)"));
    }
    let mut out = json!({ "kind": "generated" });
    match v.get("seed") {
        None | Some(Value::Null) => {}
        Some(Value::String(seed)) if !seed.is_empty() && seed.len() <= 64 && seed.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') => out["seed"] = json!(seed),
        Some(_) => return Err(bad("avatar.seed is up to 64 letters, digits, - or _")),
    }
    match v.get("color") {
        None | Some(Value::Null) => {}
        Some(Value::String(color)) if AVATAR_COLORS.contains(&color.as_str()) => out["color"] = json!(color),
        Some(_) => return Err(bad(format!("avatar.color is one of: {}", AVATAR_COLORS.join(", ")))),
    }
    Ok(Some(out.to_string()))
}

fn budget_json(budget: &str) -> Value {
    let b = parse_json(budget, json!({}));
    json!({
        "monthly_usd": b["monthly_usd"].as_f64(), "session_usd": b["session_usd"].as_f64(), "turn_minutes": b["turn_minutes"].as_u64().unwrap_or(60),
        "goal_children": super::goals::children_cap(budget),
    })
}

/// Refusals a person can fix (§2.3, §6.6): the session reads Blocked, and the reason's words say
/// who and how. Refusals a person decided (`declined`, `bot_stopped`, `personal_bots_off`) read
/// Stopped; any other refusal (`no_repo`) reads Failed.
pub(crate) const FIXABLE: [&str; 7] = ["asker_no_plan", "no_access", "no_endpoint", "no_pool", "no_home", "estop", "cap"];
const DECIDED: [&str; 3] = ["declined", "bot_stopped", "personal_bots_off"];

/// A session's display state (§2.3) from its turns (the active one's state; the newest one's
/// state and reason) and the live step the mirror shows (`working` while that's a tool call). A
/// turn waiting to start reads as thinking: the bot has it.
pub(crate) fn display_of(active: Option<&str>, last: Option<(&str, Option<&str>)>, live: &Value, asking: bool) -> &'static str {
    match active {
        _ if asking => "needs_you",
        Some("waiting") => "needs_you",
        Some("held") => "blocked",
        Some("running") if live["step"]["status"] == "running" => "working",
        Some(_) => "thinking",
        None => match last {
            Some(("refused", Some(r))) if FIXABLE.contains(&r) => "blocked",
            Some(("refused", Some(r))) if DECIDED.contains(&r) => "stopped",
            Some(("failed" | "refused", _)) => "failed",
            // Stopped by a person (or roll): never shown as done.
            Some(("stopped", _)) => "stopped",
            _ => "done",
        },
    }
}

/// A session's newest unfinished turn's state, and its newest turn's state and reason.
pub(crate) type TurnStates = (Option<String>, Option<(String, Option<String>)>);

/// The states of a session's newest unfinished turn and of its newest turn (with its reason).
pub(crate) fn turn_states(code: &Code, session_id: &str) -> Result<TurnStates> {
    let sql = code.db.sql();
    let active: Option<String> =
        sql.query_row(&format!("SELECT state FROM bot_turns WHERE session_id = ? AND state IN ({ACTIVE_TURNS}) ORDER BY seq LIMIT 1"), [session_id], |r| r.get(0)).optional()?;
    let last = sql.query_row("SELECT state, reason FROM bot_turns WHERE session_id = ? ORDER BY seq DESC LIMIT 1", [session_id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    Ok((active, last))
}

/// [`display_of`] with [`turn_states`]' answer.
pub(crate) fn display_with(states: &TurnStates, live: &Value, asking: bool) -> &'static str {
    display_of(states.0.as_deref(), states.1.as_ref().map(|(s, r)| (s.as_str(), r.as_deref())), live, asking)
}

/// Read both from the same turns. A question can outlive its turn and still read as needs_you.
fn session_activity(code: &Code, id: &str) -> Result<(bool, &'static str)> {
    let states = turn_states(code, id)?;
    let asking = super::requests::waiting_for(code, id)?.is_some();
    let live = super::turn::live_of_session(code, id, false);
    Ok((states.0.is_some(), display_with(&states, &live, asking)))
}

/// A session's display state now (§2.3), as anyone outside its owner sees it.
pub(crate) fn session_display(code: &Code, id: &str) -> Result<&'static str> {
    Ok(session_activity(code, id)?.1)
}

/// How urgent a display state is, for a bot's own (the most urgent of its open sessions').
fn urgency(d: &str) -> u8 {
    match d {
        "needs_you" => 5,
        "blocked" => 4,
        "working" => 3,
        "thinking" => 2,
        "failed" => 1,
        _ => 0,
    }
}

/// The bot's busy count and display state: its open sessions with a turn not yet ended. A chat
/// counts only while a turn of it is under way (it never closes, so how it last ended says
/// nothing about the bot now), and a chat waiting on its person reads as thinking: that's theirs
/// to see in their own chat, not everyone's.
pub(crate) fn bot_activity(code: &Code, bot_id: &str) -> Result<(u64, &'static str)> {
    let open: Vec<(String, String)> = code.db.sql().query(
        &format!(
            "SELECT s.id, s.subject_kind FROM bot_sessions s WHERE s.bot_id = ? AND s.open = 1 \
             AND (s.subject_kind != 'chat' OR EXISTS (SELECT 1 FROM bot_turns t WHERE t.session_id = s.id AND t.state IN ({ACTIVE_TURNS})))"
        ),
        [bot_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (mut busy, mut display) = (0, "done");
    for (id, kind) in open {
        let (active, state) = session_activity(code, &id)?;
        // A chat can finish between the open-session query and this read.
        if kind == "chat" && !active {
            continue;
        }
        busy += u64::from(active);
        let d = match state {
            "needs_you" if kind == "chat" => "thinking",
            d => d,
        };
        if urgency(d) > urgency(display) {
            display = d;
        }
    }
    Ok((busy, display))
}

/// Why a bot is waiting: its oldest held turn's `{reason, text, resume_at}`, or null.
pub(crate) fn waiting(code: &Code, bot_id: &str) -> Result<Value> {
    held_where(code, "s.bot_id", bot_id)
}

/// The oldest held turn's `{reason, text, resume_at}` where `column` (`s.bot_id`, `s.id`) is
/// `id`, or null.
fn held_where(code: &Code, column: &str, id: &str) -> Result<Value> {
    let held = code
        .db
        .sql()
        .query_row(
            &format!(
                "SELECT t.reason, t.reason_text, t.resume_at FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id \
                 WHERE {column} = ? AND t.state = 'held' ORDER BY t.created_at, t.id LIMIT 1"
            ),
            [id],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<i64>>(2)?)),
        )
        .optional()?;
    Ok(held.map_or(Value::Null, |(reason, text, resume_at)| json!({ "reason": reason, "text": text.unwrap_or_default(), "resume_at": resume_at })))
}

/// Why a session isn't running (`SessionSummary.halted`): with no turn under way, its newest
/// turn's `{state, reason, text}` when that turn was refused, failed or stopped; else null.
fn halted(code: &Code, states: &TurnStates, session: &str) -> Result<Value> {
    let (None, Some((state, reason))) = states else { return Ok(Value::Null) };
    if !matches!(state.as_str(), "refused" | "failed" | "stopped") {
        return Ok(Value::Null);
    }
    let text: Option<String> = code.db.sql().query_row("SELECT reason_text FROM bot_turns WHERE session_id = ? ORDER BY seq DESC LIMIT 1", [session], |r| r.get(0))?;
    Ok(json!({ "state": state, "reason": reason, "text": text.unwrap_or_default() }))
}

pub(crate) fn bot_json(code: &Code, b: &BotRow) -> Result<Value> {
    // When it was read (see `summary_json`): `busy` and `display` move while `updated_at` doesn't.
    let as_of = now_ms();
    let (home, home_online) = home_json(code, &b.owner_id, &b.home);
    let rev: i64 = code.db.sql().query_row("SELECT COALESCE(MAX(rev), 0) FROM bot_instructions WHERE bot_id = ?", [b.id.as_str()], |r| r.get(0))?;
    let (busy, display) = bot_activity(code, &b.id)?;
    let last_activity: Option<i64> = code.db.sql().query_row("SELECT MAX(updated_at) FROM bot_sessions WHERE bot_id = ?", [b.id.as_str()], |r| r.get(0))?;
    Ok(json!({
        "id": b.id, "owner": code.owner_name_of(&b.owner_id), "handle": b.handle, "display_name": b.display_name, "role": super::prompt::current_role(b),
        "avatar": avatar_json(&b.avatar), "visibility": b.visibility, "state": b.state, "estop": b.estop, "can_lead": b.can_lead,
        "personal": b.personal(), "owner_user": b.owner_user.as_deref().map(|u| code.owner_name_of(u)), "access_mode": b.access_mode(),
        "provider": b.provider, "model": b.model, "effort": b.effort, "credential": b.credential, "endpoint_id": b.endpoint_id,
        "teammates": b.teammates, "home": home, "home_online": home_online, "allow": json_list(&b.allow), "fix_checks": b.fix_checks, "github_signin": b.github_signin,
        "budget": budget_json(&b.budget), "instructions_rev": rev, "busy": busy, "display": display,
        "created_by": code.owner_name_of(&b.created_by), "created_at": b.created_at, "updated_at": b.updated_at, "as_of": as_of,
        "usd_month": usd_month(code, &b.id)?, "last_activity": last_activity, "waiting": waiting(code, &b.id)?,
        "reports_to": reports_to_handle(code, b)?, "team": team_of(code, &b.id)?,
        "platform": super::platform::setting_json(code, b)?,
    }))
}

/// The handle of the lead `b` reports to (§5.11), or null.
fn reports_to_handle(code: &Code, b: &BotRow) -> Result<Value> {
    Ok(match &b.reports_to {
        Some(id) => super::bot_by_id(code.db.sql(), id)?.map_or(Value::Null, |l| json!(l.handle)),
        None => Value::Null,
    })
}

/// The handles of the bots that report to `lead` (§5.11), by handle.
pub(crate) fn team_of(code: &Code, lead: &str) -> Result<Vec<String>> {
    Ok(code.db.sql().query("SELECT handle FROM bots WHERE reports_to = ? ORDER BY handle_lower", [lead], |r| r.get(0))?)
}

/// The lead a bot of `owner_id` reports to (`reports_to`: a handle or null; §5.11), inside the
/// write that saves it: a bot of the same owner that leads, never `me` or one that reports up to
/// it. `Some(None)` clears it; `None` when the input doesn't say.
pub(crate) fn reports_to_input(c: &code_sql::Conn<'_>, owner_id: &str, me: Option<&str>, v: Option<&Value>) -> Result<Option<Option<String>>> {
    let handle = match v {
        None => return Ok(None),
        Some(Value::Null) => return Ok(Some(None)),
        Some(Value::String(h)) => h.trim().trim_start_matches('@').to_ascii_lowercase(),
        Some(_) => return Err(bad("reports_to is a lead's handle, or null")),
    };
    let lead: Option<(String, bool)> =
        c.query_row("SELECT id, can_lead FROM bots WHERE owner_id = ? AND handle_lower = ?", params![owner_id, handle], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0))).optional()?;
    let Some((lead, leads)) = lead else { return Err(bad(format!("reports_to names no bot @{handle} here"))) };
    if !leads {
        return Err(bad(format!("@{handle} doesn't lead: a bot reports to a lead")));
    }
    // Up the chain from the lead: never back to `me` (bounded: a chain this long is refused).
    let mut at = Some(lead.clone());
    for _ in 0..REPORTS_DEPTH {
        let Some(id) = at else { break };
        if Some(id.as_str()) == me {
            return Err(Error::Coded(400, "cycle", format!("@{handle} already reports, through its leads, to this bot.")));
        }
        at = c.query_row("SELECT reports_to FROM bots WHERE id = ?", [id.as_str()], |r| r.get::<_, Option<String>>(0)).optional()?.flatten();
    }
    if at.is_some() {
        return Err(Error::Coded(400, "too_deep", format!("@{handle}'s leads go {REPORTS_DEPTH} deep, the most roll keeps.")));
    }
    Ok(Some(Some(lead)))
}

/// What a bot spent this month (`BotRow.usd_month`): its turns' `usage.usd` (keys only; plans
/// cost nothing per turn).
fn usd_month(code: &Code, bot_id: &str) -> Result<f64> {
    use chrono::{Datelike, Utc};
    let d = Utc::now().date_naive();
    let from = chrono::NaiveDate::from_ymd_opt(d.year(), d.month(), 1).and_then(|d| d.and_hms_opt(0, 0, 0)).map_or(0, |t| t.and_utc().timestamp());
    let usages: Vec<String> = code
        .db
        .sql()
        .query("SELECT t.usage FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id WHERE s.bot_id = ? AND t.created_at >= ?", params![bot_id, from], |r| r.get(0))?;
    // `+ 0.0`: an empty sum is a negative zero, which JSON would answer as `-0.0`.
    Ok(usages.iter().filter_map(|u| parse_json(u, json!({}))["usd"].as_f64()).sum::<f64>() + 0.0)
}

/// Where a bot runs, in words a visitor may see: never a machine's own name.
fn public_home(code: &Code, b: &BotRow) -> Value {
    let h = parse_json(&b.home, json!({}));
    match h["kind"].as_str() {
        Some("machine") => {
            let whose = code.owner_name_of(b.owner_user.as_deref().unwrap_or(&b.owner_id));
            json!({ "kind": "machine", "label": format!("{whose}'s own machine") })
        }
        Some("role") => json!({ "kind": "machine", "label": format!("{}'s own machine", code.owner_name_of(&b.owner_id)) }),
        _ => json!({ "kind": "sandbox", "label": "A private roll sandbox" }),
    }
}

/// What a bot has done, counted only in the repos `caller` reads.
fn public_stats(code: &Code, caller: &Caller, bot_id: &str) -> Result<Value> {
    let rows = code.db.sql().query(
        "SELECT repo_id, COUNT(*), COUNT(CASE WHEN ended = 'done' THEN 1 END), COUNT(change_id), MAX(updated_at) \
         FROM bot_sessions WHERE bot_id = ? AND repo_id IS NOT NULL AND subject_kind IN ('change', 'work') GROUP BY repo_id",
        [bot_id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?, r.get::<_, i64>(4)?)),
    )?;
    let (mut sessions, mut done, mut changes, mut last_at) = (0, 0, 0, None::<i64>);
    for (repo, n, d, c, at) in rows {
        if code.db.repo_by_id(&repo)?.is_some_and(|r| Code::can_read(caller, &r)) {
            (sessions, done, changes) = (sessions + n, done + d, changes + c);
            last_at = last_at.max(Some(at));
        }
    }
    Ok(json!({ "sessions": sessions, "done": done, "changes": changes, "last_at": last_at }))
}

pub(crate) fn public_bot_json(code: &Code, caller: &Caller, b: &BotRow) -> Result<Value> {
    let (_, display) = bot_activity(code, &b.id)?;
    Ok(json!({
        "id": b.id, "owner": code.owner_name_of(&b.owner_id), "handle": b.handle, "display_name": b.display_name, "role": super::prompt::current_role(b),
        "avatar": avatar_json(&b.avatar), "can_lead": b.can_lead, "personal": b.personal(), "made_by": code.owner_name_of(&b.created_by),
        "provider": b.provider, "model": b.model, "home": public_home(code, b), "display": display,
        "stats": public_stats(code, caller, &b.id)?, "created_at": b.created_at,
    }))
}

/// A subject's repo and its `Subject` (a change or an issue; `None` once it's gone), marked
/// `outside` when someone who can't push wrote it (a fork's change, a stranger's GitHub issue):
/// MCP's lockdown withholds its title, as goals' `WorkRef`.
pub(crate) fn subject_of(code: &Code, kind: &str, id: &str) -> Result<Option<(RepoRow, Value)>> {
    let (repo_id, number, title, outside) = match kind {
        "change" => match code.db.change(id)? {
            Some(c) => (c.repo_id, c.number, c.title, !c.trusted),
            None => return Ok(None),
        },
        "work" => match code.db.work(id)? {
            Some(w) => (w.repo_id, w.number, w.title, w.outside),
            None => return Ok(None),
        },
        _ => return Ok(None),
    };
    let Some(r) = code.db.repo_by_id(&repo_id)? else { return Ok(None) };
    let v = json!({ "kind": kind, "id": id, "repo": r.full_name(), "number": number, "title": title, "outside": outside });
    Ok(Some((r, v)))
}

/// A session's row: what `SessionSummary` reads.
pub(crate) struct SessionRow {
    id: String,
    pub(crate) bot_id: String,
    subject_kind: String,
    subject_id: String,
    open: bool,
    ended: Option<String>,
    tracking: Option<String>,
    branch: Option<String>,
    change_id: Option<String>,
    thread_id: Option<String>,
    started_by: String,
    created_at: i64,
    updated_at: i64,
    /// A chat's fresh starts, `[{at, after}]`.
    fresh: String,
    /// When a chat's person last read it.
    read_at: Option<i64>,
    /// The newest of its turns that had ended when it was read.
    read_seq: i64,
}

pub(crate) const SESSION_COLS: &str = "id, bot_id, subject_kind, subject_id, open, ended, tracking, branch, change_id, thread_id, started_by, created_at, updated_at, fresh, read_at, read_seq";

pub(crate) fn session_row(r: &code_sql::Row<'_>) -> code_sql::Result<SessionRow> {
    Ok(SessionRow {
        id: r.get(0)?,
        bot_id: r.get(1)?,
        subject_kind: r.get(2)?,
        subject_id: r.get(3)?,
        open: r.get::<_, i64>(4)? != 0,
        ended: r.get(5)?,
        tracking: r.get(6)?,
        branch: r.get(7)?,
        change_id: r.get(8)?,
        thread_id: r.get(9)?,
        started_by: r.get(10)?,
        created_at: r.get(11)?,
        updated_at: r.get(12)?,
        fresh: r.get(13)?,
        read_at: r.get(14)?,
        read_seq: r.get(15)?,
    })
}

/// Whether `caller` reads the chat `s`: its own person (or the bot that asked in it, or a bot's
/// turn acting for that person), and roll itself (`Caller::Admin`: the stream and events, which
/// send each chat to its person alone). Nobody else, not even the bot owner's admins.
pub(crate) fn reads_chat(caller: &Caller, s: &SessionRow) -> bool {
    reads_chat_with(caller, &s.subject_id, &s.bot_id)
}

/// [`reads_chat`], of `person`'s chat with the bot `bot_id`.
pub(crate) fn reads_chat_with(caller: &Caller, person: &str, bot_id: &str) -> bool {
    match caller {
        Caller::Admin => true,
        Caller::Owner { bot: Some(b), .. } => b.bot.id == person || (b.bot.id == bot_id && b.principal.as_deref() == Some(person)),
        Caller::Owner { id, .. } => id == person,
        _ => false,
    }
}

/// Whether `caller` reads the session `s` on a subject in `repo`: whoever reads the repo, a chat its
/// person. The one place that decides it, for the stored session and for its live text
/// (`agents::reads`): a rule that keeps a bot's answers to fewer people goes here.
pub(crate) fn reads_session(caller: &Caller, s: &SessionRow, repo: Option<&RepoRow>) -> bool {
    match repo {
        Some(r) => Code::can_read(caller, r),
        None => s.subject_kind != "chat" || reads_chat(caller, s),
    }
}

/// Whether `caller` reads a session whole, as the agents stream sends it (its steps' output and work
/// log are the bot owner's members'). `None`: there's no such session.
pub(crate) fn may_read_session(code: &Code, caller: &Caller, session: &str) -> Result<Option<bool>> {
    let Some(s) = code.db.sql().query_row(&format!("SELECT {SESSION_COLS} FROM bot_sessions WHERE id = ?"), [session], session_row).optional()? else { return Ok(None) };
    let Some(b) = super::bot_by_id(code.db.sql(), &s.bot_id)? else { return Ok(None) };
    let subject = subject_of(code, &s.subject_kind, &s.subject_id)?;
    Ok(Some(Code::bot_member(caller, &b.owner_id) && reads_session(caller, &s, subject.as_ref().map(|(r, _)| r))))
}

/// `SessionSummary`, or `None` when `caller` can't read its subject's repo (a chat: when it isn't
/// theirs).
pub(crate) fn summary_json(code: &Code, caller: &Caller, b: &BotRow, s: &SessionRow) -> Result<Option<Value>> {
    // When this record was read, before any of it is: of two, the later read is the newer record
    // (`updated_at` is in seconds and doesn't move with a step or a report).
    let as_of = now_ms();
    let found = subject_of(code, &s.subject_kind, &s.subject_id)?;
    if !reads_session(caller, s, found.as_ref().map(|(r, _)| r)) {
        return Ok(None);
    }
    let subject = match found {
        Some((_, v)) => v,
        None if s.subject_kind == "chat" => json!({ "kind": "chat", "id": null, "repo": null, "number": null, "title": "Chat" }),
        None => json!({ "kind": s.subject_kind, "id": s.subject_id, "repo": null, "number": null, "title": "" }),
    };
    let states = turn_states(code, &s.id)?;
    let turns: i64 = code.db.sql().query_row("SELECT COUNT(*) FROM bot_turns WHERE session_id = ?", [s.id.as_str()], |r| r.get(0))?;
    let live = super::turn::live_of_session(code, &s.id, false);
    let waiting = super::requests::waiting_for(code, &s.id)?;
    Ok(Some(json!({
        "id": s.id, "bot": s.bot_id, "handle": b.handle, "owner": code.owner_name_of(&b.owner_id), "subject": subject, "open": s.open,
        "ended": s.ended, "display": display_with(&states, &live, waiting.is_some()), "waiting_for": waiting.flatten(),
        "held": held_where(code, "s.id", &s.id)?, "halted": halted(code, &states, &s.id)?, "branch": s.branch,
        "change_id": s.change_id, "turn_count": turns, "started_by": code.owner_name_of(&s.started_by),
        "created_at": s.created_at, "updated_at": s.updated_at, "as_of": as_of,
    })))
}

/// Which of a session's turns an answer carries: a chat's newest `limit` before `before` (its
/// history comes a page at a time), a work session's all.
#[derive(Clone, Copy)]
pub(crate) struct Page {
    before: i64,
    limit: i64,
}

/// A chat's page of turns by default, and at most.
pub(crate) const CHAT_PAGE: i64 = 30;
const CHAT_PAGE_MAX: i64 = 100;

impl Page {
    pub(crate) fn chat(before: Option<i64>, limit: Option<i64>) -> Page {
        Page { before: before.unwrap_or(i64::MAX), limit: limit.unwrap_or(CHAT_PAGE).clamp(1, CHAT_PAGE_MAX) }
    }

    const ALL: Page = Page { before: i64::MAX, limit: i64::MAX };
}

/// `Session`: the summary with its turns and requests, or `None` when `caller` can't read its
/// subject's repo (or, a chat, when it isn't theirs). A chat's are its newest page ([`CHAT_PAGE`]).
pub(crate) fn session_json(code: &Code, caller: &Caller, b: &BotRow, s: &SessionRow) -> Result<Option<Value>> {
    session_page_json(code, caller, b, s, if s.subject_kind == "chat" { Page::chat(None, None) } else { Page::ALL })
}

/// [`session_json`] with a page of its turns: `older` is the `before` of the page before it (null
/// at the first turn); a chat's requests are its open ones and those of the page's turns.
fn session_page_json(code: &Code, caller: &Caller, b: &BotRow, s: &SessionRow, page: Page) -> Result<Option<Value>> {
    let Some(mut v) = summary_json(code, caller, b, s)? else { return Ok(None) };
    v["tracking"] = json!(s.tracking);
    v["thread_id"] = json!(s.thread_id);
    // A step's output, and the work log, are for the bot owner's members (§10.6).
    let members = Code::bot_member(caller, &b.owner_id);
    v["live"] = super::turn::live_of_session(code, &s.id, members);
    v["logs"] = json!(if members { super::turn::logs_of_session(code, &s.id) } else { vec![] });
    let turns = turns_query(code, &s.id, None, page)?;
    let first = turns.first().and_then(|t| t["seq"].as_i64());
    let older = match first {
        Some(seq) if seq > 1 => code.db.sql().query_row("SELECT MAX(seq) FROM bot_turns WHERE session_id = ? AND seq < ?", params![s.id, seq], |r| r.get::<_, Option<i64>>(0))?.map(|_| seq),
        _ => None,
    };
    let requests = if s.subject_kind == "chat" {
        super::requests::of_chat_page(code, &s.id, first.unwrap_or(i64::MAX), page.before)?
    } else {
        super::requests::of_session(code, &s.id)?
    };
    // A session on an outside subject works an outsider's task: what its turns were asked and
    // answered is marked too, so lockdown withholds it with the subject's title.
    let mut turns = turns;
    if v["subject"]["outside"] == true {
        for t in &mut turns {
            t["outside"] = json!(true);
            if t["report"].is_object() {
                t["report"]["outside"] = json!(true);
            }
        }
    }
    v["turns"] = json!(turns);
    v["older"] = json!(older);
    let outside = v["subject"]["outside"] == true;
    // A bot's question in that session was written while it worked the outsider's task: marked too.
    v["requests"] = json!(requests.iter().map(|r| {
        let mut q = super::requests::request_json(code, r);
        if outside {
            q["outside"] = json!(true);
        }
        q
    }).collect::<Vec<_>>());
    if s.subject_kind == "chat" {
        v["fresh"] = parse_json(&s.fresh, json!([]));
        v["read_at"] = json!(s.read_at);
        v["summary"] = chat_summary(code, s)?;
        // Where its things go, once its person said (§4.5).
        let space: Option<String> = code.db.sql().query_row("SELECT space FROM bot_sessions WHERE id = ?", [s.id.as_str()], |r| r.get(0)).optional()?.flatten();
        v["space"] = super::place::session_space(code, space.as_deref());
    }
    Ok(Some(v))
}

/// The first line of a chat's text as a row shows it: plain, at most 200 characters.
fn plain_line(text: &str) -> String {
    let line = text.lines().map(|l| l.trim().trim_start_matches(['#', '>', '*', '-', ' '])).find(|l| !l.is_empty()).unwrap_or("");
    super::turn::first_line(line, 200)
}

/// `ChatSummary` (a bot's row in its person's list): the chat's last line, who said it, how many
/// of the bot's replies and requests came since its person last read it, and when it moved.
pub(crate) fn chat_summary(code: &Code, s: &SessionRow) -> Result<Value> {
    // (origin, asked_by, message, state, report, reason_text, created_at, ended_at, key, relayed_by)
    type Newest = (String, Option<String>, String, String, Option<String>, Option<String>, i64, Option<i64>, String, Option<String>);
    let as_of = now_ms();
    let sql = code.db.sql();
    let newest: Option<Newest> = sql
        .query_row(
            "SELECT origin, asked_by, message, state, report, reason_text, created_at, ended_at, key, relayed_by FROM bot_turns WHERE session_id = ? ORDER BY seq DESC LIMIT 1",
            [s.id.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?)),
        )
        .optional()?;
    let handle = |id: &str| super::bot_by_id(sql, id).ok().flatten().map_or_else(|| "deleted".to_string(), |b| b.handle);
    let last = newest.map(|(origin, asked_by, message, state, report, reason_text, created_at, ended_at, key, relayed_by)| {
        let summary = report.as_deref().map(|r| parse_json(r, Value::Null)).and_then(|r| r["summary"].as_str().map(str::to_string)).filter(|t| !t.trim().is_empty());
        let asked = || match origin.as_str() {
            // Another bot's message to this one (§5.10): its words, and who sent them.
            super::exchanges::EXCHANGE_ORIGIN => json!({ "text": plain_line(&message), "at": created_at, "from": "asked", "by": relayed_by.as_deref().map(handle) }),
            // A teammate's answer coming back: the first one's words, not roll's label around them.
            super::exchanges::REPLIES_ORIGIN => {
                let from_turn = key.strip_prefix("replies:").unwrap_or_default();
                let first = super::exchanges::sent_by(sql, from_turn).ok().and_then(|xs| xs.into_iter().find(|x| x.mode != "tell"));
                let (text, by) = first.map_or((String::new(), None), |x| (x.reply.as_deref().map(plain_line).filter(|t| !t.is_empty()).unwrap_or_else(|| format!("({})", x.state)), Some(handle(&x.to_bot))));
                json!({ "text": text, "at": created_at, "from": "answered", "by": by })
            }
            _ => {
                let from = match asked_by.as_deref() {
                    Some(a) if a == s.subject_id && origin != super::turn::CARRY_ON_ORIGIN => "me",
                    _ => "roll",
                };
                json!({ "text": plain_line(&message), "at": created_at, "from": from, "by": null })
            }
        };
        match (state.as_str(), summary, reason_text, ended_at) {
            // A stop is the person's own: the chat's last word is still what they asked.
            ("stopped", _, _, _) => asked(),
            (_, Some(t), _, Some(at)) => json!({ "text": plain_line(&t), "at": at, "from": "bot", "by": null }),
            ("done" | "failed" | "refused", None, Some(t), Some(at)) => json!({ "text": plain_line(&t), "at": at, "from": "roll", "by": null }),
            _ => asked(),
        }
    });
    // Unread: the bot's replies (turns ended since the read: later, or in its second but past the
    // newest turn ended then) and its requests since, a request's turn counted once.
    let read = s.read_at.unwrap_or(0);
    let unread: i64 = sql.query_row(
        "SELECT (SELECT COUNT(*) FROM bot_turns t WHERE t.session_id = ?1 AND t.state IN ('done', 'failed', 'refused') AND (t.ended_at > ?2 OR (t.ended_at = ?2 AND t.seq > ?3))) \
         + (SELECT COUNT(*) FROM bot_requests q WHERE q.session_id = ?1 AND (q.created_at > ?2 OR (q.created_at = ?2 AND q.state = 'open')) \
            AND NOT EXISTS (SELECT 1 FROM bot_turns t WHERE t.id = q.turn_id AND t.state IN ('done', 'failed', 'refused') AND (t.ended_at > ?2 OR (t.ended_at = ?2 AND t.seq > ?3))))",
        params![s.id, read, s.read_seq],
        |r| r.get(0),
    )?;
    let (active, display) = session_activity(code, &s.id)?;
    Ok(json!({
        "id": s.id, "active": active, "display": display, "last": last,
        "unread": unread, "updated_at": s.updated_at, "as_of": as_of,
    }))
}

/// The caller's chat with `b` (`Chat`, a page of it), or an empty one before their first message.
pub(crate) fn chat_view(code: &Code, caller: &Caller, b: &BotRow, person: &str, page: Page) -> Result<Value> {
    let found = code
        .db
        .sql()
        .query_row(&format!("SELECT {SESSION_COLS} FROM bot_sessions WHERE bot_id = ? AND subject_kind = 'chat' AND subject_id = ? AND open = 1"), params![b.id, person], session_row)
        .optional()?;
    if let Some(s) = found
        && let Some(v) = session_page_json(code, caller, b, &s, page)?
    {
        return Ok(v);
    }
    Ok(json!({
        "id": null, "bot": b.id, "handle": b.handle, "owner": code.owner_name_of(&b.owner_id),
        "subject": { "kind": "chat", "id": null, "repo": null, "number": null, "title": "Chat" },
        "open": true, "ended": null, "display": "done", "waiting_for": null, "held": null, "halted": null, "branch": null, "change_id": null,
        "turn_count": 0, "started_by": code.owner_name_of(person), "created_at": null, "updated_at": null, "tracking": null, "thread_id": null,
        "live": null, "logs": [], "turns": [], "older": null, "requests": [], "fresh": [], "read_at": null, "summary": null, "as_of": now_ms(),
    }))
}

/// `Bot` as `caller` reads it in their list: with `chat`, their own chat's `ChatSummary` (null
/// before they wrote to it, and for a caller who can't chat: an org's token).
pub(crate) fn bot_view(code: &Code, caller: &Caller, b: &BotRow) -> Result<Value> {
    let mut v = bot_json(code, b)?;
    v["chat"] = match super::sessions::asker(code, caller, b).ok() {
        Some(a) => chat_summary_of(code, b, &a.by)?,
        None => Value::Null,
    };
    Ok(v)
}

/// `person`'s `ChatSummary` with `b`, or null.
pub(crate) fn chat_summary_of(code: &Code, b: &BotRow, person: &str) -> Result<Value> {
    let found = code
        .db
        .sql()
        .query_row(&format!("SELECT {SESSION_COLS} FROM bot_sessions WHERE bot_id = ? AND subject_kind = 'chat' AND subject_id = ? AND open = 1"), params![b.id, person], session_row)
        .optional()?;
    found.map_or(Ok(Value::Null), |s| chat_summary(code, &s))
}

/// A session's `Turn`s, or the one turn `only`.
pub(crate) fn turns_json(code: &Code, session_id: &str, only: Option<&str>) -> Result<Vec<Value>> {
    turns_query(code, session_id, only, Page::ALL)
}

/// A session's `Turn`s in a page, oldest first (the newest `page.limit` before `page.before`).
fn turns_query(code: &Code, session_id: &str, only: Option<&str>, page: Page) -> Result<Vec<Value>> {
    let mut rows: Vec<Value> = code.db.sql().query(
        "SELECT id, session_id, seq, origin, asked_by, principal, attended, message, model, state, reason, resume_at, credential, home, thread_id, run_id, loaded, usage, \
         created_at, started_at, ended_at, report, steers, reason_text, relayed_by, root_turn, agents FROM bot_turns WHERE session_id = ?1 AND (CAST(?2 AS TEXT) IS NULL OR id = ?2) AND seq < ?3 ORDER BY seq DESC LIMIT ?4",
        params![session_id, only, page.before, page.limit],
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?, "session": r.get::<_, String>(1)?, "seq": r.get::<_, i64>(2)?, "origin": r.get::<_, String>(3)?,
                "asked_by": r.get::<_, Option<String>>(4)?, "principal": r.get::<_, String>(5)?, "attended": r.get::<_, i64>(6)? != 0,
                "message": r.get::<_, String>(7)?, "model": r.get::<_, Option<String>>(8)?, "state": r.get::<_, String>(9)?,
                "reason": r.get::<_, Option<String>>(10)?, "reason_text": r.get::<_, Option<String>>(23)?, "resume_at": r.get::<_, Option<i64>>(11)?,
                "credential": r.get::<_, Option<String>>(12)?.map(|c| parse_json(&c, Value::Null)), "home": r.get::<_, Option<String>>(13)?.map(|h| parse_json(&h, Value::Null)),
                "thread_id": r.get::<_, Option<String>>(14)?, "run_id": r.get::<_, Option<String>>(15)?,
                "loaded": r.get::<_, String>(16)?, "usage": r.get::<_, String>(17)?,
                "created_at": r.get::<_, i64>(18)?, "started_at": r.get::<_, Option<i64>>(19)?, "ended_at": r.get::<_, Option<i64>>(20)?,
                "report": r.get::<_, Option<String>>(21)?.map(|c| parse_json(&c, Value::Null)),
                "steers": r.get::<_, Option<String>>(22)?.map_or_else(|| json!([]), |s| parse_json(&s, json!([]))),
                "relayed_by": r.get::<_, Option<String>>(24)?, "root_turn": r.get::<_, Option<String>>(25)?,
                "agents": r.get::<_, Option<String>>(26)?.map_or_else(|| json!([]), |a| parse_json(&a, json!([]))),
            }))
        },
    )?;
    rows.reverse();
    let (machine, chat): (Option<String>, bool) =
        code.db.sql().query_row("SELECT machine_id, subject_kind = 'chat' FROM bot_sessions WHERE id = ?", [session_id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?.unwrap_or_default();
    Ok(rows
        .into_iter()
        .map(|mut t| {
            t["reply"] = super::turn::reply_of(code, machine.as_deref(), &t);
            for (k, default) in [
                ("loaded", json!({ "instructions_rev": 0, "memory": [], "repo_files": [], "skipped": [] })),
                ("usage", json!({ "tokens": 0, "minutes": 0, "usd": null, "input": 0, "output": 0, "cache_read": 0 })),
            ] {
                let mut v = parse_json(t[k].as_str().unwrap_or("{}"), json!({}));
                if let (Some(obj), Some(d)) = (v.as_object_mut(), default.as_object()) {
                    for (dk, dv) in d {
                        obj.entry(dk.clone()).or_insert_with(|| dv.clone());
                    }
                }
                t[k] = v;
            }
            // People by their owner's name, as everywhere in the API.
            for k in ["asked_by", "principal"] {
                if let Some(id) = t[k].as_str().map(str::to_string) {
                    t[k] = json!(code.owner_name_of(&id));
                }
            }
            // Bots talking to each other (§5.10): the bot that sent this turn its message, and what
            // this turn sent.
            if let Some(b) = t["relayed_by"].as_str().and_then(|b| super::bot_by_id(code.db.sql(), b).ok().flatten()) {
                t["relayed_by"] = json!(b.handle);
            }
            let id = t["id"].as_str().unwrap_or_default().to_string();
            t["actions"] = json!(super::manage::actions_of(code, &id));
            t["exchanges"] = json!(super::exchanges::sent_by(code.db.sql(), &id).unwrap_or_default().iter().map(|x| super::exchanges::exchange_json(code, x)).collect::<Vec<_>>());
            // Only a chat is its person's alone: a change or an issue is read by others too.
            if !chat {
                super::exchanges::unsaid(&mut t);
            }
            if let Some(steers) = t["steers"].as_array_mut() {
                for s in steers.iter_mut() {
                    let by = s["by"].as_str().map(|b| code.owner_name_of(b));
                    *s = json!({ "text": s["text"], "by": by, "at": s["at"] });
                }
            }
            t
        })
        .collect())
}

/// A bot's session as `caller` sees it (`Session`), when it's that bot's.
pub(crate) fn session_view(code: &Code, caller: &Caller, b: &BotRow, id: &str) -> Result<Option<Value>> {
    let Some(s) = code.db.sql().query_row(&format!("SELECT {SESSION_COLS} FROM bot_sessions WHERE id = ? AND bot_id = ?"), params![id, b.id], session_row).optional()? else {
        return Ok(None);
    };
    session_json(code, caller, b, &s)
}

/// A session's bot and its `SessionSummary` as the owner's admins see it (for its events).
pub(crate) fn summary_of(code: &Code, session: &str) -> Result<Option<(BotRow, Value)>> {
    let Some(s) = code.db.sql().query_row(&format!("SELECT {SESSION_COLS} FROM bot_sessions WHERE id = ?"), [session], session_row).optional()? else { return Ok(None) };
    let Some(b) = super::bot_by_id(code.db.sql(), &s.bot_id)? else { return Ok(None) };
    Ok(summary_json(code, &Caller::Admin, &b, &s)?.map(|v| (b, v)))
}

/// A session whole, as its owner's admins see it, with the owner's id (for the agents stream).
pub(crate) fn session_value(code: &Code, session: &str) -> Result<Option<(String, Value)>> {
    let Some(s) = code.db.sql().query_row(&format!("SELECT {SESSION_COLS} FROM bot_sessions WHERE id = ?"), [session], session_row).optional()? else { return Ok(None) };
    let Some(b) = super::bot_by_id(code.db.sql(), &s.bot_id)? else { return Ok(None) };
    Ok(session_json(code, &Caller::Admin, &b, &s)?.map(|v| (b.owner_id.clone(), v)))
}

// ── input ──

fn bad(msg: impl Into<String>) -> Error {
    Error::Invalid(msg.into())
}

fn one_line(v: Option<&Value>, what: &str, max: usize) -> Result<Option<String>> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let s = s.trim();
            if s.contains('\n') || s.chars().count() > max {
                return Err(bad(format!("{what} is one line of at most {max} characters")));
            }
            Ok(Some(s.to_string()))
        }
        Some(_) => Err(bad(format!("{what} must be a string"))),
    }
}

fn one_of(v: Option<&Value>, what: &str, allowed: &[&str]) -> Result<Option<String>> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if allowed.contains(&s.as_str()) => Ok(Some(s.clone())),
        Some(_) => Err(bad(format!("{what} is one of {}", allowed.join(", ")))),
    }
}

fn flag(v: Option<&Value>, what: &str) -> Result<Option<bool>> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(bad(format!("{what} must be true or false"))),
    }
}

/// `null` or absent: `Some(None)` only when present and null, so a patch can clear it.
fn nullable(v: Option<&Value>, what: &str) -> Result<Option<Option<String>>> {
    match v {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(s)) if !s.trim().is_empty() && s.len() <= 200 => Ok(Some(Some(s.trim().to_string()))),
        Some(_) => Err(bad(format!("{what} must be a string or null"))),
    }
}

const CREDENTIALS: &[&str] = &["inherit", "owner_plan", "pool", "asker_plan", "endpoint", "gateway"];
const TEAMMATES: &[&str] = &["owner_plan", "ask_owner", "asker_plan"];

/// The words after `…/bots/` that are routes of their own, so never a handle.
const ROUTE_WORDS: &[&str] = &["settings", "me", "seats", "audit", "options", "test", "estop", "requests", "pool", "inbox", "digest", "usage"];

fn no_bot_handle(msg: String) -> Error {
    Error::Coded(400, "bad_handle", msg)
}

/// A handle that may name a new bot of `o` (§5.1): its form, not a reserved name, and not the
/// name of a person with access to its repos (the owner itself, or one of the org's people).
fn check_handle(code: &Code, o: &Owner, handle: &str) -> Result<()> {
    if !valid_handle(handle) {
        return Err(no_bot_handle("A handle is 1–39 of a-z, 0-9 and -, starting with a letter or digit and not ending in -.".into()));
    }
    if crate::names::RESERVED.contains(&handle) || ROUTE_WORDS.contains(&handle) {
        return Err(no_bot_handle(format!("{handle} is a reserved name.")));
    }
    if o.name == handle {
        return Err(no_bot_handle(format!("{handle} is {}'s own name.", o.name)));
    }
    if o.kind == OwnerKind::Org
        && let Some(person) = code.db.owner(handle)?.filter(|p| p.kind == OwnerKind::User)
        && let Some(reach) = code.org_reach.get()
    {
        let people = reach.people(&o.id, true, 10_000).map_err(|e| Error::Unavailable(format!("reading {}'s people: {e}", o.name)))?;
        if people.members.iter().any(|m| m.code_owner == person.id) {
            return Err(no_bot_handle(format!("{handle} is one of {}'s people.", o.name)));
        }
    }
    Ok(())
}

/// The stored `home` from a `HomeInput`, with its machine's providers (a sandbox's are known
/// only once it's made).
fn home_input(code: &Code, o: &Owner, v: &Value) -> Result<(String, Option<Vec<agent_proto::ProviderInfo>>)> {
    let no_home = |m: String| Error::Coded(400, "no_home", m);
    match v["kind"].as_str() {
        Some("machine") => {
            let id = v["id"].as_str().unwrap_or_default();
            let m = crate::agents::store::machine(code.db.sql(), id)?.filter(|m| m.owner_id == o.id && !m.revoked).ok_or_else(|| no_home(format!("{} has no machine {id}.", o.name)))?;
            Ok((json!({ "kind": "machine", "id": m.id }).to_string(), Some(m.info.map(|i| i.providers).unwrap_or_default())))
        }
        // Whichever machine has the role when a turn starts (docs/code/agents.md, "Roles").
        Some("role") => {
            let role = match v.get("role") {
                None | Some(Value::Null) => agent_proto::MachineRole::Management,
                Some(Value::String(r)) => agent_proto::MachineRole::parse(r).map_err(no_home)?,
                Some(_) => return Err(no_home("a role is a string".into())),
            };
            // Checked against the machine with the role now, once it has said what it has.
            let providers = crate::agents::roles::pick(code, &o.id, &role)?.and_then(|m| m.info.map(|i| i.providers));
            Ok((json!({ "kind": "role", "role": role }).to_string(), providers))
        }
        Some("sandbox") => {
            // A size is one of the server's sandbox sizes; none is the server's default, decided
            // when the sandbox is made.
            let sizes = code.sandboxes.sizes();
            match v.get("size") {
                None | Some(Value::Null) => Ok((json!({ "kind": "sandbox" }).to_string(), None)),
                Some(Value::String(s)) if sizes.iter().any(|x| &x.name == s) => Ok((json!({ "kind": "sandbox", "size": s }).to_string(), None)),
                Some(_) => Err(no_home(format!("A sandbox's size is one of {}.", sizes.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ")))),
            }
        }
        _ => Err(no_home("home is {\"kind\":\"machine\",\"id\":…}, {\"kind\":\"role\",\"role\":\"management\"} or {\"kind\":\"sandbox\",\"size\":…}.".into())),
    }
}

/// The provider and model on a machine's `ProviderInfo` (§5.1).
fn check_model(providers: Option<&[agent_proto::ProviderInfo]>, provider: &str, model: Option<&str>) -> Result<()> {
    let no_model = |m: String| Error::Coded(400, "no_model", m);
    if provider.is_empty() {
        return Err(no_model("provider is required.".into()));
    }
    let Some(providers) = providers else { return Ok(()) };
    let p = providers.iter().find(|p| p.id.0 == provider).ok_or_else(|| no_model(format!("The home has no {provider}.")))?;
    if let Some(m) = model
        && !p.models.is_empty()
        && !p.models.iter().any(|x| x.id == m)
    {
        return Err(no_model(format!("{} on that home has no model {m}.", p.name)));
    }
    Ok(())
}

fn budget_input(old: &str, v: Option<&Value>) -> Result<String> {
    let mut b = parse_json(old, json!({}));
    let Some(v) = v.filter(|v| !v.is_null()) else { return Ok(b.to_string()) };
    let obj = v.as_object().ok_or_else(|| bad("budget is {monthly_usd, session_usd, turn_minutes, goal_children}"))?;
    for (k, val) in obj {
        match (k.as_str(), val) {
            ("monthly_usd" | "session_usd", Value::Null) => b[k] = Value::Null,
            ("monthly_usd" | "session_usd", Value::Number(n)) if n.as_f64().is_some_and(|f| f >= 0.0) => b[k] = val.clone(),
            ("turn_minutes", Value::Number(n)) if n.as_u64().is_some_and(|m| (1..=24 * 60).contains(&m)) => b[k] = val.clone(),
            ("goal_children", Value::Number(n)) if n.as_i64().is_some_and(|m| (1..=super::goals::CHILDREN_PER_GOAL_MAX).contains(&m)) => b[k] = val.clone(),
            _ => {
                return Err(bad(format!(
                    "budget.{k}: a number of dollars (or null), turn_minutes from 1 to 1440, or goal_children from 1 to {}",
                    super::goals::CHILDREN_PER_GOAL_MAX
                )));
            }
        }
    }
    Ok(b.to_string())
}

fn instructions_input(v: Option<&Value>) -> Result<String> {
    let text = match v {
        None | Some(Value::Null) => "",
        Some(Value::String(s)) => s.as_str(),
        Some(_) => return Err(bad("instructions must be a string")),
    };
    if text.len() > MAX_INSTRUCTIONS {
        return Err(Error::Coded(413, "too_large", format!("Instructions are at most {} KiB.", MAX_INSTRUCTIONS >> 10)));
    }
    Ok(text.to_string())
}

fn allow_input(v: &Value) -> Result<String> {
    let list = v.as_array().ok_or_else(|| bad("allow is a list of bots (owner/handle) and apps"))?;
    let mut out = Vec::new();
    for a in list {
        let a = a.as_str().map(str::trim).filter(|a| !a.is_empty() && a.len() <= 80).ok_or_else(|| bad("allow is a list of bots (owner/handle) and apps"))?;
        if !out.iter().any(|x: &String| x == a) {
            out.push(a.to_ascii_lowercase());
        }
    }
    if out.len() > 50 {
        return Err(bad("allow names at most 50"));
    }
    Ok(json!(out).to_string())
}

/// `BotAccess[]` as rows: each repo read by `caller` at no more than their own rights (403
/// `beyond_your_rights`), an org bot's only in its org, and a personal bot's only where its person
/// reaches now (403 `beyond_your_rights`, `personal_bots_off`): a row its turns would drop is
/// refused, never saved (§4.1).
fn access_input(code: &Code, caller: &Caller, o: &Owner, v: &Value) -> Result<Vec<(String, &'static str)>> {
    let list = v.as_array().ok_or_else(|| bad("access is {mode: \"full\"} or a list of {repo, level}"))?;
    if list.len() > MAX_ACCESS {
        return Err(bad(format!("access names at most {MAX_ACCESS} repos")));
    }
    let person = if o.kind == OwnerKind::User { code.bot_person(&o.id)? } else { None };
    let reach = person.as_ref().map(|p| super::access::Access::owners(code, &o.id, Some(p))).transpose()?;
    let mut out: Vec<(String, &'static str)> = Vec::new();
    for a in list {
        let (Some(repo), Some(lvl)) = (a["repo"].as_str(), a["level"].as_str().and_then(level)) else {
            return Err(bad("access is a list of {repo: \"owner/name\", level: \"read\" | \"write\"}"));
        };
        let (ro, rn) = repo.split_once('/').ok_or_else(|| bad(format!("{repo}: a repo is owner/name")))?;
        let r = code.readable(caller, ro, rn)?;
        if o.kind == OwnerKind::Org && r.owner_id != o.id {
            return Err(bad(format!("{}'s bots work only in {}'s repos; {repo} isn't one", o.name, o.name)));
        }
        if Code::permission_on(caller, &r) < Some(lvl) {
            return Err(Error::Coded(403, "beyond_your_rights", format!("You can't give a bot more than your own access to {}.", r.full_name())));
        }
        if let (Some(p), Some(reach)) = (&person, &reach)
            && reach.get(&r.owner_id).copied() < Some(lvl)
        {
            let repo = r.full_name();
            let who = p.identity().unwrap_or_default();
            return Err(match (reach.get(&r.owner_id), Code::repo_permission(p, &r.owner_id)) {
                (None, Some(_)) => Error::Coded(403, "personal_bots_off", format!("{} doesn't let members' own bots work in its repos, so @{who}'s bots can't use {repo}.", r.owner)),
                (None, None) => Error::Coded(403, "beyond_your_rights", format!("@{who} has no access to {repo}, and a personal bot works only within its person's rights.")),
                (Some(_), _) => Error::Coded(403, "beyond_your_rights", format!("@{who} can only read {repo}, and a personal bot works only within its person's rights.")),
            });
        }
        out.retain(|(id, _)| *id != r.id);
        out.push((r.id, level_name(lvl)));
    }
    Ok(out)
}

fn access_json(code: &Code, caller: &Caller, bot: &BotRow) -> Result<Vec<Value>> {
    if let Some(me) = caller.bot().filter(|me| me.bot.id == bot.id) {
        return me.access.json(code, None);
    }
    // A selection names repos one by one: only those the caller can read now are listed (a private
    // repo's name is its readers'; docs/code/bots.md §4.5). Full access is per owner, already
    // limited to the owners the caller reaches.
    let readable = |rows: Vec<Value>| -> Vec<Value> {
        rows.into_iter().filter(|v| v["repo"].as_str().and_then(|n| n.split_once('/')).is_some_and(|(o, r)| code.readable(caller, o, r).is_ok())).collect()
    };
    if !bot.full_access && Code::manages(caller, &bot.owner_id) {
        return Ok(readable(super::access::Access::selected(code, bot)?.json(code, None)?));
    }
    let mut access = code.bot_caller_with(bot.clone(), None, None)?.access.clone();
    if caller.bot().is_none() {
        access.limit_to(Some(caller));
    }
    let rows = access.json(code, caller.bot())?;
    Ok(if bot.full_access { rows } else { readable(rows) })
}

enum AccessInput {
    Full,
    Selected(Vec<(String, &'static str)>),
}

impl AccessInput {
    fn for_creation(code: &Code, caller: &Caller, o: &Owner, v: &Value) -> Result<Self> {
        if !v.is_null() {
            return Self::parse(code, caller, o, v);
        }
        // The gate already checked that the waiting person manages this owner (`manage::gate`). A
        // bot with Full access makes bots with Full access in any owner they manage, its own or
        // another (the user's request: a bot made in their company's org works without a grant),
        // each turn still at the least of its own, its asker's and its person's rights; a narrowed
        // one passes on only its current rights, never a rule covering future repositories.
        let Some(me) = caller.bot() else { return Ok(Self::Full) };
        if me.bot.full_access {
            return Ok(Self::Full);
        }
        let repos = me.access.repos(code)?;
        if repos.len() > MAX_ACCESS {
            return Err(bad(format!("Choose up to {MAX_ACCESS} repositories in access for the new bot, or pass [] for none.")));
        }
        Ok(Self::Selected(repos.into_iter().map(|r| (r.id, level_name(r.permission))).collect()))
    }

    fn parse(code: &Code, caller: &Caller, o: &Owner, v: &Value) -> Result<Self> {
        if *v == json!({ "mode": "full" }) {
            if !Code::manages(caller, &o.id) {
                return Err(Error::Coded(403, "beyond_your_rights", "Only an admin can enable Full access.".into()));
            }
            return Ok(Self::Full);
        }
        Ok(Self::Selected(access_input(code, caller, o, v)?))
    }

    fn write(&self, c: &code_sql::Conn<'_>, bot_id: &str, by: &str) -> code_sql::Result<()> {
        c.execute("UPDATE bots SET full_access = ?, updated_at = ? WHERE id = ?", params![matches!(self, Self::Full) as i64, now(), bot_id])?;
        c.execute("DELETE FROM bot_access WHERE bot_id = ?", [bot_id])?;
        if let Self::Selected(rows) = self {
            for (repo_id, lvl) in rows {
                c.execute("INSERT INTO bot_access (bot_id, repo_id, level, granted_by, created_at) VALUES (?, ?, ?, ?, ?)", params![bot_id, repo_id, lvl, by, now()])?;
            }
        }
        Ok(())
    }
}

fn handle_taken(o: &Owner, handle: &str) -> Error {
    Error::Coded(409, "handle_taken", format!("{} already has a bot named {handle}.", o.name))
}

// ── /v1/code/agents/{owner}/bots ──

async fn list(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<Json<Vec<Value>>> {
    let o = member_owner(&code, &caller, &owner)?;
    let bots = code.db.sql().query(&format!("SELECT {BOT_COLS} FROM bots WHERE owner_id = ? ORDER BY handle_lower"), [o.id.as_str()], bot_row)?;
    Ok(Json(bots.iter().map(|b| bot_view(&code, &caller, b)).collect::<Result<_>>()?))
}

/// A new bot's choices nobody said (§10.2's defaults, kept here once): its home the owner's first
/// online machine with a provider (else a sandbox), that provider and its default model, its look
/// from its handle and who sees it (an org's everyone, a person's own just them).
/// Repository defaults are in [`AccessInput::for_creation`].
fn fill_defaults(code: &Code, o: &Owner, mut b: Value) -> Result<Value> {
    if !b.is_object() {
        return Err(bad("a bot is an object"));
    }
    let handle = b["handle"].as_str().unwrap_or_default().trim().to_string();
    let management = || crate::agents::roles::pick(code, &o.id, &agent_proto::MachineRole::Management).ok().flatten().is_some();
    if b.get("home").is_none_or(Value::is_null) && management() {
        // A Management machine is where bots run unless someone says otherwise.
        b["home"] = json!({ "kind": "role", "role": "management" });
    }
    if b.get("home").is_none_or(Value::is_null) {
        let machines: Vec<crate::agents::store::MachineRow> = crate::agents::store::machines(code.db.sql(), &o.id).unwrap_or_default().into_iter().filter(|m| !m.revoked && m.sandbox.is_none()).collect();
        let with = |m: &crate::agents::store::MachineRow| m.info.as_ref().is_some_and(|i| !i.providers.is_empty());
        let pick = machines.iter().find(|m| code.agents.online(&m.id) && with(m)).or_else(|| machines.iter().find(|m| code.agents.online(&m.id)));
        b["home"] = match pick {
            Some(m) => json!({ "kind": "machine", "id": m.id }),
            None if code.sandboxes.backend.is_some() || machines.is_empty() => json!({ "kind": "sandbox" }),
            None => json!({ "kind": "machine", "id": machines[0].id }),
        };
    }
    let providers = home_input(code, o, &b["home"]).ok().and_then(|h| h.1).unwrap_or_default();
    if b.get("provider").and_then(Value::as_str).is_none_or(|p| p.trim().is_empty()) {
        b["provider"] = json!(providers.first().map_or("claude", |p| p.id.0.as_str()));
    }
    if b.get("model").is_none()
        && let Some(p) = providers.iter().find(|p| b["provider"] == p.id.0.as_str())
    {
        b["model"] = json!(p.models.iter().find(|m| m.default).map(|m| m.id.clone()));
    }
    if b.get("avatar").is_none_or(Value::is_null) {
        let n = handle.bytes().fold(0usize, |a, c| a.wrapping_mul(31).wrapping_add(c as usize));
        b["avatar"] = json!({ "kind": "generated", "seed": handle, "color": AVATAR_COLORS[n % AVATAR_COLORS.len()] });
    }
    if b.get("visibility").is_none_or(Value::is_null) {
        b["visibility"] = json!(if o.kind == OwnerKind::User { "members" } else { "public" });
    }
    Ok(b)
}

/// A new bot's name when none is given: its handle in words, capitalised ("doc-writer" → "Doc
/// writer"), as a name typed in the dashboard's popup reads beside the handle made from it.
pub(crate) fn name_from_handle(handle: &str) -> String {
    let words = handle.split(['-', '_']).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    let mut chars = words.chars();
    chars.next().map_or_else(|| handle.to_string(), |c| c.to_uppercase().chain(chars).collect())
}

async fn create(State(code): S, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    if let Some(me) = caller.bot() {
        let o = code.owner_or_404(&owner)?;
        if o.id != me.bot.owner_id {
            return ask_to_make(&code, &caller, me, &o, b);
        }
    }
    let (o, acting) = super::manage::gate(&code, &caller, &owner, super::manage::Change::Create)?;
    if let Some(a) = &acting {
        super::manage::check_create_input(a, &b)?;
    }
    let bot = make(&code, &caller, &o, acting.as_ref(), b, false)?.ok_or_else(|| Error::Internal(anyhow::anyhow!("a made bot is gone")))?;
    Ok((StatusCode::CREATED, Json(bot_json(&code, &bot)?)))
}

/// A bot's turn makes a bot in another owner than its own (§4.5): always its person's card, made
/// as them on their yes ([`make_approved`]). Everything a yes couldn't make work is refused first:
/// an owner it never makes things in, a person who doesn't manage it or isn't waiting, a taken or
/// bad handle, choices that are a person's. Only its owner's people see it unless it asks for
/// `public`, and a narrowed bot passes on only its own repos there.
fn ask_to_make(code: &Code, caller: &Caller, me: &super::BotCaller, o: &Owner, mut b: Value) -> Result<(StatusCode, Json<Value>)> {
    let turn = me.turn.as_deref().ok_or_else(|| Error::Coded(403, "not_a_turn", format!("@{} makes bots only from one of its turns, for the person waiting on it.", me.bot.handle)))?;
    let place = super::place::of_turn(code, &me.bot, turn)?;
    super::place::may_place(code, &me.bot, &place.person, &o.id)?;
    let acting = super::manage::acting(code, &me.bot, Some(turn), o)?;
    super::manage::check_create_input(&acting, &b)?;
    if !b.is_object() {
        return Err(bad("a bot is an object"));
    }
    if b.get("visibility").is_none_or(Value::is_null) {
        b["visibility"] = json!("members");
    }
    if !me.bot.full_access && b.get("access").is_none_or(Value::is_null) {
        let there = me.access.repos(code)?.into_iter().filter(|r| r.owner == o.id);
        b["access"] = there.map(|r| json!({ "repo": r.name, "level": level_name(r.permission) })).collect();
    }
    make(code, caller, o, None, b.clone(), true)?;
    let handle = b["handle"].as_str().unwrap_or_default().trim().to_string();
    let told = b["instructions"].as_str().map(str::trim).filter(|t| !t.is_empty()).map(|t| {
        let shown: String = t.chars().take(CARD_INSTRUCTIONS).collect();
        let more = t.chars().count() - shown.chars().count();
        format!(" Its instructions: “{shown}”{}", if more > 0 { format!(" … and {more} more characters, on its settings once it's made.") } else { String::new() })
    });
    let what = format!("the bot @{handle}");
    super::place::card(code, me, &place, Some(&o.id), &what, json!({ "make": "bot", "what": what, "about": told, "input": b }))
}

/// How much of a new bot's instructions its card quotes.
const CARD_INSTRUCTIONS: usize = 400;

/// The bot of a card [`ask_to_make`] raised, made as the person who said yes, within their rights
/// now: `owner/handle`.
pub(crate) fn make_approved(code: &Code, caller: &Caller, o: &Owner, b: Value) -> Result<String> {
    let o = admin_owner(code, caller, &o.name)?;
    let bot = make(code, caller, &o, None, b, false)?.ok_or_else(|| Error::Internal(anyhow::anyhow!("a made bot is gone")))?;
    Ok(format!("{}/{}", o.name, bot.handle))
}

/// Make a bot of `o` from a `BotCreate`, every unsaid choice defaulted; with `check_only`, only
/// whether it could be made now (`None`).
fn make(code: &Code, caller: &Caller, o: &Owner, acting: Option<&super::manage::Acting>, b: Value, check_only: bool) -> Result<Option<BotRow>> {
    make_with(code, caller, o, acting, b, check_only, &|_, _| Ok(()))
}

/// What a bot is made with beside its `BotCreate`, in the same write, by the new bot's id.
pub(super) type Along<'a> = &'a dyn Fn(&code_sql::Conn<'_>, &str) -> Result<()>;

/// [`make`], with what goes `along`.
pub(super) fn make_with(code: &Code, caller: &Caller, o: &Owner, acting: Option<&super::manage::Acting>, b: Value, check_only: bool, along: Along<'_>) -> Result<Option<BotRow>> {
    let b = fill_defaults(code, o, b)?;
    let handle = b["handle"].as_str().unwrap_or_default().trim().to_string();
    check_handle(code, o, &handle)?;
    let display_name = one_line(b.get("display_name"), "display_name", 64)?.filter(|d| !d.is_empty()).unwrap_or_else(|| name_from_handle(&handle));
    let role = one_line(b.get("role"), "role", 120)?.unwrap_or_default();
    let visibility = one_of(b.get("visibility"), "visibility", &["public", "members"])?.unwrap_or_else(|| "public".into());
    let can_lead = flag(b.get("can_lead"), "can_lead")?.unwrap_or(false);
    let provider = b["provider"].as_str().unwrap_or_default().trim().to_string();
    let model = nullable(b.get("model"), "model")?.flatten();
    let effort = nullable(b.get("effort"), "effort")?.flatten();
    let credential = one_of(b.get("credential"), "credential", CREDENTIALS)?.unwrap_or_else(|| "inherit".into());
    let endpoint_id = nullable(b.get("endpoint_id"), "endpoint_id")?.flatten();
    let teammates = one_of(b.get("teammates"), "teammates", TEAMMATES)?.unwrap_or_else(|| "ask_owner".into());
    let github_signin = flag(b.get("github_signin"), "github_signin")?.unwrap_or(true);
    let (home, providers) = home_input(code, o, b.get("home").unwrap_or(&Value::Null))?;
    check_model(providers.as_deref(), &provider, model.as_deref())?;
    let instructions = instructions_input(b.get("instructions"))?;
    let avatar = avatar_input(b.get("avatar"))?.unwrap_or_else(|| json!({ "kind": "generated" }).to_string());
    let access = AccessInput::for_creation(code, caller, o, &b["access"])?;
    let budget = budget_input("{}", b.get("budget"))?;
    let owner_user = (o.kind == OwnerKind::User).then(|| o.id.clone());
    let actor = code.bot_actor(caller);
    let id = new_id("bot");
    let free = |c: &code_sql::Conn<'_>| -> Result<()> {
        let taken: Option<String> = c.query_row("SELECT id FROM bots WHERE owner_id = ? AND handle_lower = ?", params![o.id, handle], |r| r.get(0)).optional()?;
        if taken.is_some() { Err(handle_taken(o, &handle)) } else { Ok(()) }
    };
    if check_only {
        code.db.sql().read(|c| {
            free(c)?;
            reports_to_input(c, &o.id, None, b.get("reports_to")).map(|_| ())
        })?;
        return Ok(None);
    }
    code.db.sql().write(|c| {
        free(c)?;
        // A lead's turn that makes a bot is its lead, unless it says otherwise (§5.11).
        let reports_to = match (reports_to_input(c, &o.id, None, b.get("reports_to"))?, acting) {
            (Some(r), _) => r,
            (None, Some(a)) if a.bot.can_lead && a.bot.owner_id == o.id => Some(a.bot.id.clone()),
            (None, _) => None,
        };
        if let Some(a) = acting {
            super::manage::check_creates(c, a)?;
            super::manage::receipt(c, a, "bot.created", &id, &format!("Made @{handle}"), &json!({}))?;
        }
        let t = now();
        c.execute(
            "INSERT INTO bots (id, owner_id, handle, handle_lower, display_name, role, avatar, visibility, can_lead, provider, model, effort, credential, endpoint_id, teammates, home, \
             owner_user, budget, created_by, created_at, updated_at, reports_to, github_signin) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                id, o.id, handle, handle, display_name, role, avatar, visibility, can_lead as i64, provider, model, effort, credential, endpoint_id, teammates, home, owner_user,
                budget, actor, t, t, reports_to, github_signin as i64
            ],
        )?;
        c.execute("INSERT INTO bot_instructions (bot_id, rev, text, edited_by, created_at) VALUES (?, 1, ?, ?, ?)", params![id, instructions, actor, t])?;
        access.write(c, &id, &actor)?;
        let detail = match &access {
            AccessInput::Full => json!({ "handle": handle, "mode": "full" }),
            AccessInput::Selected(rows) => json!({ "handle": handle, "mode": "selected", "repos": rows.len() }),
        };
        audit(c, &o.id, Some(&id), &actor, "created", &detail)?;
        along(c, &id)?;
        Ok::<_, Error>(())
    })?;
    Ok(super::bot_by_id(code.db.sql(), &id)?)
}

async fn show(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>) -> Result<Json<Value>> {
    let o = member_owner(&code, &caller, &owner)?;
    let b = bot_or_404(&code, &o, &handle)?;
    Ok(Json(bot_view(&code, &caller, &b)?))
}

pub(crate) async fn edit(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>, Body(p): Body) -> Result<(StatusCode, Json<Value>)> {
    let target = bot_or_404(&code, &member_owner(&code, &caller, &owner)?, &handle)?;
    // Instructions have their own route: the one the flow guard holds after outside text
    // (`mcp_flow::HELD`), and a revision each.
    if p.get("instructions").is_some() {
        return Err(Error::Invalid(format!("instructions change with PUT /v1/code/agents/{owner}/bots/{handle}/instructions (set_bot_instructions), not here")));
    }
    let fields: Vec<String> = p.as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
    // A bot asks for another to lead; the person says yes (§4.4).
    if let Some(me) = caller.bot()
        && fields.iter().any(|f| f == "can_lead")
        && me.bot.id != target.id
        && fields.len() == 1
    {
        let (_, a) = super::manage::gate(&code, &caller, &owner, super::manage::Change::State(&target))?;
        let a = a.ok_or_else(|| Error::Forbidden("a bot asks".into()))?;
        let title = format!("@{} wants @{} to {}", a.bot.handle, target.handle, if p["can_lead"] == true { "lead goals" } else { "stop leading goals" });
        return super::manage::approval(&code, &a, &target, "can_lead", title, None, json!({ "can_lead": p["can_lead"] }));
    }
    let (o, acting) = super::manage::gate(&code, &caller, &owner, super::manage::Change::Edit(&target, &fields))?;
    let before = target.clone();
    let mut b = target;
    let mut changed: Vec<&str> = Vec::new();
    let new_handle = match p.get("handle").and_then(Value::as_str).map(|h| h.trim().to_string()) {
        Some(h) if h != b.handle => {
            check_handle(&code, &o, &h)?;
            changed.push("handle");
            Some(h)
        }
        _ => None,
    };
    if let Some(d) = one_line(p.get("display_name"), "display_name", 64)?.filter(|d| !d.is_empty()) {
        b.display_name = d;
        changed.push("display_name");
    }
    if let Some(r) = one_line(p.get("role"), "role", 120)? {
        b.role = r;
        changed.push("role");
    }
    if let Some(a) = avatar_input(p.get("avatar"))? {
        b.avatar = a;
        changed.push("avatar");
    }
    if let Some(v) = one_of(p.get("visibility"), "visibility", &["public", "members"])? {
        b.visibility = v;
        changed.push("visibility");
    }
    if let Some(v) = flag(p.get("can_lead"), "can_lead")? {
        b.can_lead = v;
        changed.push("can_lead");
    }
    if let Some(v) = flag(p.get("fix_checks"), "fix_checks")? {
        b.fix_checks = v;
        changed.push("fix_checks");
    }
    if let Some(v) = flag(p.get("github_signin"), "github_signin")? {
        b.github_signin = v;
        changed.push("github_signin");
    }
    if let Some(v) = one_of(p.get("credential"), "credential", CREDENTIALS)? {
        b.credential = v;
        changed.push("credential");
    }
    if let Some(v) = nullable(p.get("endpoint_id"), "endpoint_id")? {
        b.endpoint_id = v;
        changed.push("endpoint_id");
    }
    if let Some(v) = one_of(p.get("teammates"), "teammates", TEAMMATES)? {
        b.teammates = v;
        changed.push("teammates");
    }
    if let Some(v) = p.get("allow") {
        b.allow = allow_input(v)?;
        changed.push("allow");
    }
    if p.get("budget").is_some() {
        b.budget = budget_input(&b.budget, p.get("budget"))?;
        changed.push("budget");
    }
    let mut providers = None;
    if let Some(h) = p.get("home") {
        let (home, ps) = home_input(&code, &o, h)?;
        b.home = home;
        providers = Some(ps);
        changed.push("home");
    }
    if let Some(v) = p.get("provider").and_then(Value::as_str) {
        b.provider = v.trim().to_string();
        changed.push("provider");
    }
    if let Some(v) = nullable(p.get("model"), "model")? {
        b.model = v;
        changed.push("model");
    }
    if let Some(v) = nullable(p.get("effort"), "effort")? {
        b.effort = v;
        changed.push("effort");
    }
    if p.get("reports_to").is_some() {
        changed.push("reports_to");
    }
    // Its reach into roll's platform (§5.14): an admin's, never a bot's (not in SELF_FIELDS).
    let platform = match p.get("platform") {
        Some(v) => {
            changed.push("platform");
            Some(super::platform::input(&super::platform::setting(code.db.sql(), &b.id)?, v)?)
        }
        None => None,
    };
    if changed.iter().any(|c| matches!(*c, "home" | "provider" | "model")) {
        let ps = match providers {
            Some(ps) => ps,
            None => home_input(&code, &o, &parse_json(&b.home, json!({})))?.1,
        };
        check_model(ps.as_deref(), &b.provider, b.model.as_deref())?;
    }
    if changed.is_empty() {
        return Ok((StatusCode::OK, Json(bot_json(&code, &b)?)));
    }
    let actor = code.bot_actor(&caller);
    // What undoes a bot's edit (§4.4): each changed field as it was.
    let undo = json!({ "fields": changed.iter().map(|f| (f.to_string(), match *f {
        "display_name" => json!(before.display_name), "avatar" => json!(before.avatar), "role" => json!(before.role),
        "model" => json!(before.model), "effort" => json!(before.effort), "reports_to" => json!(before.reports_to), _ => Value::Null,
    })).collect::<serde_json::Map<_, _>>() });
    let handle_now = new_handle.clone().unwrap_or_else(|| b.handle.clone());
    code.db.sql().write(|c| {
        if new_handle.is_some() {
            let taken: Option<String> =
                c.query_row("SELECT id FROM bots WHERE owner_id = ? AND handle_lower = ? AND id != ?", params![o.id, handle_now, b.id], |r| r.get(0)).optional()?;
            if taken.is_some() {
                return Err(handle_taken(&o, &handle_now));
            }
            // Its tokens keep working under its new name.
            c.execute("UPDATE owner_tokens SET name = ? WHERE bot_id = ?", params![format!("agent:{handle_now}"), b.id])?;
        }
        let reports_to = match reports_to_input(c, &o.id, Some(&b.id), p.get("reports_to"))? {
            Some(r) => r,
            None => b.reports_to.clone(),
        };
        // A bot that stops leading has no team (§5.11).
        if !b.can_lead {
            c.execute("UPDATE bots SET reports_to = NULL WHERE reports_to = ?", [b.id.as_str()])?;
        }
        c.execute(
            "UPDATE bots SET handle = ?, handle_lower = ?, display_name = ?, role = ?, avatar = ?, visibility = ?, can_lead = ?, provider = ?, model = ?, effort = ?, credential = ?, \
             endpoint_id = ?, teammates = ?, home = ?, allow = ?, fix_checks = ?, budget = ?, reports_to = ?, github_signin = ?, updated_at = ? WHERE id = ?",
            params![
                handle_now,
                handle_now,
                b.display_name,
                b.role,
                b.avatar,
                b.visibility,
                b.can_lead as i64,
                b.provider,
                b.model,
                b.effort,
                b.credential,
                b.endpoint_id,
                b.teammates,
                b.home,
                b.allow,
                b.fix_checks as i64,
                b.budget,
                reports_to,
                b.github_signin as i64,
                now(),
                b.id
            ],
        )?;
        if let Some(s) = &platform {
            super::platform::save(c, &b.id, s, &actor)?;
        }
        audit(c, &o.id, Some(&b.id), &actor, "edited", &json!({ "fields": changed }))?;
        super::parked::ride_along(c)?;
        if let Some(a) = &acting {
            let kind = if a.bot.id == b.id { "self.updated" } else { "bot.updated" };
            super::manage::receipt(c, a, kind, &b.id, &super::manage::edit_text(a, &b, &changed), &undo)?;
        }
        // A new way to pay or a new home: its keys on the model gateway end (§6.1).
        let rekey = changed.iter().any(|f| matches!(*f, "credential" | "home"));
        Ok::<_, Error>(rekey && super::gateway::revoke_on(c, super::gateway::Keys::Bot(&b.id))?)
    })
    .map(|revoked| {
        if revoked {
            code.send_gateway_revokes(&o.id);
        }
    })?;
    // A raised budget: turns held on it look again now (§7.4).
    if changed.contains(&"budget") {
        code.wake_held(&o.id)?;
        // Its gateway keys' daily tokens follow its monthly budget.
        if let Some(r) = super::gateway::running(&code, &o.id) {
            let code = code.clone();
            tokio::spawn(async move { super::gateway::sync_limits(&code, &r.owner_id, &r.host).await });
        }
    }
    let bot = super::bot_by_id(code.db.sql(), &b.id)?.ok_or_else(|| Error::NotFound(format!("bot {}", b.id)))?;
    if let Some(a) = &acting {
        code.push_bot_session(&a.turn.session);
    }
    Ok((StatusCode::OK, Json(bot_json(&code, &bot)?)))
}

/// Delete a bot: its sessions stop, its tokens go, its audit stays (§8.1).
pub(crate) async fn remove(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>) -> Result<axum::response::Response> {
    use axum::response::IntoResponse;
    if caller.bot().is_some() {
        // A bot asks the person to delete a bot (§4.4).
        let target = bot_or_404(&code, &member_owner(&code, &caller, &owner)?, &handle)?;
        let (_, a) = super::manage::gate(&code, &caller, &owner, super::manage::Change::State(&target))?;
        let a = a.ok_or_else(|| Error::Forbidden("a bot asks".into()))?;
        let title = format!("@{} wants to delete @{}", a.bot.handle, target.handle);
        return super::manage::approval(&code, &a, &target, "delete", title, None, json!({})).map(IntoResponse::into_response);
    }
    let o = admin_owner(&code, &caller, &owner)?;
    let b = bot_or_404(&code, &o, &handle)?;
    let actor = code.bot_actor(&caller);
    delete_bot(&code, &b, &actor)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Delete `b` for `actor` in one write: its sessions stop, its tokens go, its audit stays.
/// Its keys on the owner's model gateway are revoked in the same write (sent to the gateway's host
/// now, or as it next connects).
pub(crate) fn delete_bot(code: &Arc<Code>, b: &BotRow, actor: &str) -> Result<()> {
    let o_id = b.owner_id.clone();
    // Its turns' grants on roll's platform go with its tokens (§5.14).
    let turns: Vec<String> = code.db.sql().query("SELECT turn_id FROM bot_platform_grants WHERE bot_id = ? AND retired_at IS NULL", [b.id.as_str()], |r| r.get(0))?;
    for t in turns {
        super::platform::end(code, &t);
    }
    let (revoked, closed, kept, mut promised) = code.db.sql().write(|c| {
        let (mut closed, mut kept, mut promised) = (Vec::new(), Vec::new(), crate::webhooks::Promises::default());
        let t = now();
        c.execute(
            &format!("UPDATE bot_turns SET state = 'stopped', reason = 'bot_deleted', reason_text = 'Its bot was deleted.', resume_at = NULL, ended_at = ? WHERE state IN ({ACTIVE_TURNS}) AND session_id IN (SELECT id FROM bot_sessions WHERE bot_id = ?)"),
            params![t, b.id],
        )?;
        c.execute("UPDATE bot_sessions SET open = 0, ended = 'stopped', updated_at = ? WHERE bot_id = ? AND open = 1", params![t, b.id])?;
        c.execute("DELETE FROM owner_tokens WHERE bot_id = ?", [b.id.as_str()])?;
        c.execute("DELETE FROM bot_access WHERE bot_id = ?", [b.id.as_str()])?;
        c.execute("DELETE FROM bot_instructions WHERE bot_id = ?", [b.id.as_str()])?;
        c.execute("DELETE FROM bot_memory WHERE bot_id = ?", [b.id.as_str()])?;
        c.execute("DELETE FROM bot_inbox WHERE bot_id = ?", [b.id.as_str()])?;
        c.execute("DELETE FROM bot_reservations WHERE bot_id = ?", [b.id.as_str()])?;
        c.execute("DELETE FROM bot_platform WHERE bot_id = ?", [b.id.as_str()])?;
        let schedules: Vec<String> = c.query("SELECT id FROM bot_schedules WHERE bot_id = ?", [b.id.as_str()], |r| r.get(0))?;
        for s in schedules {
            let (cards, events) = super::schedules::drop_on(c, &mut promised, &b.owner_id, &s)?;
            closed.extend(cards);
            kept.extend(events);
        }
        c.execute("UPDATE bots SET reports_to = NULL WHERE reports_to = ?", [b.id.as_str()])?;
        c.execute("DELETE FROM bots WHERE id = ?", [b.id.as_str()])?;
        let revoked = super::gateway::revoke_on(c, super::gateway::Keys::Bot(&b.id))?;
        audit(c, &o_id, Some(&b.id), actor, "deleted", &json!({ "handle": b.handle }))?;
        // A person's yes to a bot's card made this: its follow-up, in this write (§5.14).
        super::parked::ride_along(c)?;
        Ok::<_, Error>((revoked, closed, kept, promised))
    })?;
    super::schedules::tell_closed(code, &mut promised, &closed, kept);
    // A turn that started while it was being deleted: its grant goes now.
    super::platform::sweep(code);
    if revoked {
        code.send_gateway_revokes(&o_id);
    }
    Ok(())
}

#[derive(Deserialize)]
struct AccessQuery {
    view: Option<String>,
}

async fn access(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>, Q(q): Q<AccessQuery>) -> Result<Json<Value>> {
    let o = member_owner(&code, &caller, &owner)?;
    let b = bot_or_404(&code, &o, &handle)?;
    let repos = access_json(&code, &caller, &b)?;
    if q.view.as_deref() == Some("settings") {
        let manage = Code::manages(&caller, &o.id);
        let available = if manage && !b.full_access { super::settings::repo_options(&code, &caller, &o)? } else { Vec::new() };
        return Ok(Json(json!({ "mode": b.access_mode(), "manage": manage, "repos": repos, "available": available, "selection_limit": MAX_ACCESS })));
    }
    Ok(Json(Value::Array(repos)))
}

pub(crate) async fn set_access(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>, Body(v): Body) -> Result<(StatusCode, Json<Value>)> {
    if caller.bot().is_some() {
        // A bot asks the person to change a bot's access (§4.4); the person's own rights decide it then.
        let target = bot_or_404(&code, &member_owner(&code, &caller, &owner)?, &handle)?;
        let (_, a) = super::manage::gate(&code, &caller, &owner, super::manage::Change::State(&target))?;
        let a = a.ok_or_else(|| Error::Forbidden("a bot asks".into()))?;
        if !v.is_array() {
            return Err(bad("access is a list of {repo, level}"));
        }
        let title = format!("@{} wants to change what @{} may touch", a.bot.handle, target.handle);
        let line = |x: &Value| match (x["repo"].as_str(), x["level"].as_str()) {
            (Some(repo), Some(level)) => format!("- {repo}: {level}"),
            _ => format!("- {x}"),
        };
        let list: Vec<String> = v.as_array().into_iter().flatten().map(|x| line(x).split_whitespace().collect::<Vec<_>>().join(" ")).collect();
        let says = if list.is_empty() { "No repository any more.".to_string() } else { format!("Only these repositories from then on:\n\n{}", list.join("\n")) };
        return super::manage::approval(&code, &a, &target, "access", title, Some(says), v);
    }
    let o = admin_owner(&code, &caller, &owner)?;
    let b = bot_or_404(&code, &o, &handle)?;
    let access = AccessInput::parse(&code, &caller, &o, &v)?;
    let actor = code.bot_actor(&caller);
    code.db.sql().write(|c| {
        access.write(c, &b.id, &actor)?;
        let detail = match &access {
            AccessInput::Full => json!({ "mode": "full" }),
            AccessInput::Selected(rows) => json!({ "mode": "selected", "repos": rows.iter().map(|(r, l)| json!({ "repo": r, "level": l })).collect::<Vec<_>>() }),
        };
        audit(c, &o.id, Some(&b.id), &actor, "access", &detail)?;
        super::parked::ride_along(c)?;
        Ok::<_, Error>(())
    })?;
    let saved = super::bot_by_id(code.db.sql(), &b.id)?.ok_or_else(|| Error::NotFound(format!("bot {handle}")))?;
    Ok((StatusCode::OK, Json(Value::Array(access_json(&code, &caller, &saved)?))))
}

#[derive(Deserialize)]
struct SessionsQuery {
    open: Option<String>,
    before: Option<i64>,
}

async fn sessions(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>, Q(q): Q<SessionsQuery>) -> Result<Json<Vec<Value>>> {
    let o = member_owner(&code, &caller, &owner)?;
    let b = bot_or_404(&code, &o, &handle)?;
    let open_only = matches!(q.open.as_deref(), Some("1" | "true"));
    let rows = code.db.sql().query(
        &format!(
            "SELECT {SESSION_COLS} FROM bot_sessions WHERE bot_id = ? AND subject_kind IN ('change', 'work') AND (? = 0 OR open = 1) AND updated_at < ? ORDER BY updated_at DESC, id DESC LIMIT ?"
        ),
        params![b.id, open_only as i64, q.before.unwrap_or(i64::MAX), PAGE],
        session_row,
    )?;
    let mut out = Vec::new();
    for s in &rows {
        out.extend(summary_json(&code, &caller, &b, s)?);
    }
    Ok(Json(out))
}

async fn session(State(code): S, caller: Caller, Path((owner, handle, id)): Path<(String, String, String)>) -> Result<Json<Value>> {
    let o = code.owner_or_404(&owner)?;
    let not_found = || Error::NotFound(format!("session {id}"));
    let b = bot_by_handle(code.db.sql(), &o.id, &handle)?.ok_or_else(not_found)?;
    // A chat is reached by its own route (`…/chat`), by its own person.
    let s = code
        .db
        .sql()
        .query_row(&format!("SELECT {SESSION_COLS} FROM bot_sessions WHERE id = ? AND bot_id = ? AND subject_kind != 'chat'"), params![id, b.id], session_row)
        .optional()?
        .ok_or_else(not_found)?;
    // Its owner's members see it; anyone else, when they read the subject's repo.
    let member = Code::bot_member(&caller, &o.id);
    match session_json(&code, &caller, &b, &s)? {
        Some(v) if member || (sees(&caller, &b) && v["subject"]["repo"].is_string()) => Ok(Json(v)),
        _ => Err(not_found()),
    }
}

// ── sessions on a subject ──

/// Every bot's sessions on a change or an issue, whole (`Session[]`): what the conversation's
/// tracking comments show, in one answer.
fn subject_sessions(code: &Code, caller: &Caller, kind: &str, id: &str, space: &str) -> Result<Vec<Value>> {
    let rows = code.db.sql().query(
        &format!("SELECT {SESSION_COLS} FROM bot_sessions WHERE subject_kind = ? AND subject_id = ? ORDER BY created_at DESC, id DESC LIMIT ?"),
        params![kind, id, PAGE],
        session_row,
    )?;
    let mut out = Vec::new();
    for s in &rows {
        let Some(b) = super::bot_by_id(code.db.sql(), &s.bot_id)? else { continue };
        // A person's own bot in another owner's repo is their assistant there (§4.7): its sessions,
        // turns and requests are its person's alone.
        if super::assistant::masked_in(&b, space) && !Code::bot_member(caller, &b.owner_id) {
            continue;
        }
        out.extend(session_json(code, caller, &b, s)?);
    }
    Ok(out)
}

async fn change_sessions(State(code): S, caller: Caller, Path(id): Path<String>) -> Result<Json<Vec<Value>>> {
    let (r, c) = code.readable_change(&caller, &id)?;
    Ok(Json(subject_sessions(&code, &caller, "change", &c.id, &r.owner_id)?))
}

async fn work_sessions(State(code): S, caller: Caller, Path(id): Path<String>) -> Result<Json<Vec<Value>>> {
    let (r, w) = code.readable_work(&caller, &id)?;
    Ok(Json(subject_sessions(&code, &caller, "work", &w.id, &r.owner_id)?))
}

// ── /v1/code/owners/{owner}/bots: public ──

async fn public_list(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<Json<Vec<Value>>> {
    let o = code.owner_or_404(&owner)?;
    let bots = code.db.sql().query(&format!("SELECT {BOT_COLS} FROM bots WHERE owner_id = ? ORDER BY handle_lower"), [o.id.as_str()], bot_row)?;
    Ok(Json(bots.iter().filter(|b| sees(&caller, b)).map(|b| public_bot_json(&code, &caller, b)).collect::<Result<_>>()?))
}

fn public_bot(code: &Code, caller: &Caller, owner: &str, handle: &str) -> Result<BotRow> {
    let o = code.owner_or_404(owner)?;
    bot_by_handle(code.db.sql(), &o.id, handle)?.filter(|b| sees(caller, b)).ok_or_else(|| Error::NotFound(format!("bot {owner}/{handle}")))
}

async fn public_show(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>) -> Result<Json<Value>> {
    let b = public_bot(&code, &caller, &owner, &handle)?;
    Ok(Json(public_bot_json(&code, &caller, &b)?))
}

#[derive(Deserialize)]
struct Before {
    before: Option<i64>,
}

/// What a bot did lately, in the repos `caller` reads: newest first, a page at a time.
async fn public_activity(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>, Q(q): Q<Before>) -> Result<Json<Vec<Value>>> {
    let b = public_bot(&code, &caller, &owner, &handle)?;
    let rows = code.db.sql().query(
        &format!("SELECT {SESSION_COLS} FROM bot_sessions WHERE bot_id = ? AND repo_id IS NOT NULL AND subject_kind IN ('change', 'work') AND updated_at < ? ORDER BY updated_at DESC, id DESC LIMIT ?"),
        params![b.id, q.before.unwrap_or(i64::MAX), PAGE * 4],
        session_row,
    )?;
    let mut out = Vec::new();
    for s in &rows {
        let Some(v) = summary_json(&code, &caller, &b, s)? else { continue };
        let landed = || -> Result<bool> {
            let Some(id) = s.change_id.as_deref() else { return Ok(false) };
            Ok(code.db.change(id)?.is_some_and(|c| c.state == crate::model::ChangeState::Landed))
        };
        let first: Option<String> =
            code.db.sql().query_row("SELECT origin FROM bot_turns WHERE session_id = ? ORDER BY seq LIMIT 1", [s.id.as_str()], |r| r.get(0)).optional()?;
        let review = first.as_deref() == Some("review");
        let kind = if landed()? {
            "landed"
        } else if s.change_id.is_some() {
            "change"
        } else if review {
            "review"
        } else {
            "comment"
        };
        let verb = match (s.open, s.ended.as_deref()) {
            (true, _) => "is working on",
            (false, Some("done")) => "finished",
            (false, Some("stopped")) => "was stopped on",
            (false, Some("failed")) => "failed on",
            _ => "worked on",
        };
        out.push(json!({ "session": s.id, "subject": v["subject"], "kind": kind, "verb": verb, "display": v["display"], "at": s.updated_at }));
        if out.len() as i64 >= PAGE {
            break;
        }
    }
    Ok(Json(out))
}

impl Code {
    /// Whether `caller` may write `r` now: for a bot, its own worked-out rights there.
    pub(crate) fn writes(caller: &Caller, r: &RepoRow) -> bool {
        Self::permission_on(caller, r) >= Some(RepoPermission::Write)
    }

    /// Whether `caller` writes `r` as one of its owner's team (its owner, a member of its org with
    /// write, or a bot's own rights there), never through a collaboration on the repo alone
    /// (docs/code/collaborators.md). What the owner's bots trust: whose words go in a prompt
    /// unfenced, who asks, steers, stops and answers them, who approves a lead's plan. A
    /// collaborator's text is an outsider's to them.
    pub(crate) fn team_writes(caller: &Caller, r: &RepoRow) -> bool {
        match caller.bot() {
            Some(b) => b.permission_on(r) >= Some(RepoPermission::Write),
            None => Self::repo_permission(caller, &r.owner_id) >= Some(RepoPermission::Write),
        }
    }
}
