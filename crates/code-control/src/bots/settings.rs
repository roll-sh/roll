//! An owner's bot settings and what its admins read (docs/code/bots.md §3, §6.7, §7.7): the
//! owner's settings (`…/bots/settings`), a member's own plan for bots (`…/bots/me`), seat usage
//! (`…/bots/seats`), the audit log (`…/bots/audit`, `…/bots/{handle}/audit`) and what the New bot
//! form may choose from (`…/bots/options`). Every read is fresh: a turn reads the same rows.

use super::api::{admin_owner, bot_or_404, member_owner};
use super::credential::{OwnerSettings, SETTINGS_COLS, effective_default, endpoint_name, has_pool, member_home, owner_settings};
use super::{audit, parse_json};
use crate::agents::automations::registry::wake_run;
use crate::api::{Body, Q, Via};
use crate::db::now;
use crate::model::{Owner, OwnerKind};
use crate::{Caller, Code, Error, Result};
use agent_proto::{AuthStatus, ModelOption, OptionRole};
use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use code_sql::params;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

type S = State<Arc<Code>>;

/// Audit entries a page answers.
const AUDIT_PAGE: i64 = 50;

pub(crate) fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/agents/{owner}/bots/settings", get(show).put(save))
        .route("/v1/code/agents/{owner}/bots/me", get(me).put(set_me))
        .route("/v1/code/agents/{owner}/bots/seats", get(seats))
        .route("/v1/code/agents/{owner}/bots/audit", get(owner_audit))
        .route("/v1/code/agents/{owner}/bots/options", get(options))
        .route("/v1/code/agents/{owner}/bots/usage", get(bots_days))
        .route("/v1/code/agents/{owner}/bots/{handle}/audit", get(bot_audit))
        .route("/v1/code/agents/{owner}/bots/{handle}/usage", get(bot_usage))
}

// ── the owner's settings (§3.1) ──

/// `OwnerBotSettings` (§10.6).
pub(crate) fn settings_json(code: &Code, owner_id: &str, s: &OwnerSettings) -> Value {
    json!({
        "default_credential": s.default_credential, "default_endpoint": s.default_endpoint, "unattended": s.unattended,
        "unattended_endpoint": s.unattended_endpoint, "asker_fallback": s.asker_fallback, "personal_bots": s.personal_bots,
        "second_person": s.second_person, "estop": s.estop, "estop_by": s.estop_by.as_deref().map(|u| code.owner_name_of(u)), "estop_at": s.estop_at,
        "digest_hour": s.digest_hour, "tz": s.tz, "agents_per_turn": s.agents_per_turn, "personal_work": s.personal_work, "effective_default": effective_default(code, owner_id),
        "updated_by": s.updated_by.as_deref().map(|u| code.owner_name_of(u)), "updated_at": s.updated_at,
    })
}

async fn show(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<Json<Value>> {
    let o = member_owner(&code, &caller, &owner)?;
    Ok(Json(settings_json(&code, &o.id, &owner_settings(code.db.sql(), &o.id)?)))
}

fn no_endpoint(m: String) -> Error {
    Error::Coded(400, "no_endpoint", m)
}

/// An endpoint field: null, or one of the owner's endpoint profiles.
fn endpoint_field(code: &Code, o: &Owner, v: &Value, what: &str) -> Result<Option<String>> {
    match v {
        Value::Null => Ok(None),
        Value::String(id) if endpoint_name(code, &o.id, id).is_some() => Ok(Some(id.clone())),
        Value::String(id) => Err(no_endpoint(format!("{id} isn't one of {}'s endpoints.", o.name))),
        _ => Err(Error::Invalid(format!("{what} is an endpoint's id or null"))),
    }
}

fn word(v: &Value, what: &str, allowed: &[&str]) -> Result<String> {
    v.as_str().filter(|s| allowed.contains(s)).map(str::to_string).ok_or_else(|| Error::Invalid(format!("{what} is one of {}", allowed.join(", "))))
}

/// `PUT …/bots/settings` (admins): the fields given change; `estop` has its own route, and the
/// read-only fields are ignored.
async fn save(State(code): S, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<Json<Value>> {
    let o = admin_owner(&code, &caller, &owner)?;
    let mut s = owner_settings(code.db.sql(), &o.id)?;
    let mut changed = Vec::new();
    for (k, v) in b.as_object().ok_or_else(|| Error::Invalid("the body is an object".into()))? {
        match k.as_str() {
            "default_credential" => s.default_credential = word(v, k, &["auto", "pool", "gateway", "asker_plan", "endpoint", "owner_plan"])?,
            "default_endpoint" => s.default_endpoint = endpoint_field(&code, &o, v, k)?,
            "unattended" => s.unattended = word(v, k, &["auto", "pool", "gateway", "endpoint"])?,
            "unattended_endpoint" => s.unattended_endpoint = endpoint_field(&code, &o, v, k)?,
            "asker_fallback" => s.asker_fallback = endpoint_field(&code, &o, v, k)?,
            "personal_bots" => s.personal_bots = v.as_bool().ok_or_else(|| Error::Invalid("personal_bots is true or false".into()))?,
            "personal_work" if o.kind == OwnerKind::Org => s.personal_work = v.as_bool().ok_or_else(|| Error::Invalid("personal_work is true or false".into()))?,
            "personal_work" => return Err(Error::Invalid(format!("{} is a person: personal_work is an org's setting", o.name))),
            "second_person" => s.second_person = v.as_bool().ok_or_else(|| Error::Invalid("second_person is true or false".into()))?,
            "digest_hour" => s.digest_hour = v.as_i64().filter(|h| (0..24).contains(h)).ok_or_else(|| Error::Invalid("digest_hour is 0 to 23".into()))?,
            "agents_per_turn" => {
                s.agents_per_turn = v.as_i64().filter(|n| (0..=super::credential::AGENTS_MAX).contains(n)).ok_or_else(|| Error::Invalid(format!("agents_per_turn is 0 to {}", super::credential::AGENTS_MAX)))?
            }
            "tz" => {
                let tz = v.as_str().ok_or_else(|| Error::Invalid("tz is a time zone's name".into()))?;
                tz.parse::<chrono_tz::Tz>().map_err(|_| Error::Invalid(format!("{tz} isn't a time zone")))?;
                s.tz = tz.to_string();
            }
            "estop" | "estop_by" | "estop_at" | "effective_default" | "updated_by" | "updated_at" => continue,
            other => return Err(Error::Invalid(format!("{other} isn't a setting"))),
        }
        changed.push(k.clone());
    }
    let pool = has_pool(code.db.sql(), &o.id);
    if (s.default_credential == "pool" || s.unattended == "pool") && !pool {
        return Err(Error::Coded(400, "no_pool", format!("{} has no pool: make one first, or choose another way to pay.", o.name)));
    }
    if (s.default_credential == "gateway" || s.unattended == "gateway") && crate::agents::gateway_share::serving(&code, &o.id)?.is_none() {
        return Err(Error::Coded(400, "no_gateway", format!("{} has no model gateway: set up model access first, or choose another way to pay.", o.name)));
    }
    if s.default_credential == "endpoint" && s.default_endpoint.is_none() {
        return Err(no_endpoint("default_credential endpoint needs default_endpoint.".into()));
    }
    if s.unattended == "endpoint" && s.unattended_endpoint.is_none() {
        return Err(no_endpoint("unattended endpoint needs unattended_endpoint.".into()));
    }
    if o.kind != OwnerKind::Org && (s.default_credential == "asker_plan" || s.default_credential == "pool") {
        return Err(Error::Invalid(format!("{} is a person: their bots run on their own plan or a key.", o.name)));
    }
    let by = code.bot_actor(&caller);
    code.db.sql().write(|c| -> code_sql::Result<()> {
        let at = now();
        c.execute(
            &format!(
                "INSERT INTO owner_bot_settings (owner_id, {SETTINGS_COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (owner_id) DO UPDATE SET default_credential = excluded.default_credential, default_endpoint = excluded.default_endpoint, \
                 unattended = excluded.unattended, unattended_endpoint = excluded.unattended_endpoint, asker_fallback = excluded.asker_fallback, \
                 personal_bots = excluded.personal_bots, second_person = excluded.second_person, digest_hour = excluded.digest_hour, tz = excluded.tz, \
                 agents_per_turn = excluded.agents_per_turn, personal_work = excluded.personal_work, updated_by = excluded.updated_by, updated_at = excluded.updated_at"
            ),
            params![
                o.id,
                s.default_credential,
                s.default_endpoint,
                s.unattended,
                s.unattended_endpoint,
                s.asker_fallback,
                s.personal_bots as i64,
                s.second_person as i64,
                s.estop as i64,
                s.estop_by,
                s.estop_at,
                s.digest_hour,
                s.tz,
                by,
                at,
                s.agents_per_turn,
                s.personal_work as i64
            ],
        )?;
        audit(c, &o.id, None, &by, "settings", &json!({ "fields": changed }))
    })?;
    code.wake_held(&o.id)?;
    Ok(Json(settings_json(&code, &o.id, &owner_settings(code.db.sql(), &o.id)?)))
}

impl Code {
    /// Held turns of the owner's bots, or in its repos, look again now: a setting changed that
    /// may let them run (or refuse them).
    pub(crate) fn wake_held(&self, owner_id: &str) -> Result<()> {
        let owners = self.db.sql().write(|c| -> code_sql::Result<BTreeSet<String>> {
            let rows: Vec<(String, String)> = c.query(
                "SELECT t.automation_run, b.owner_id FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id JOIN bots b ON b.id = s.bot_id \
                 LEFT JOIN repos r ON r.id = s.repo_id WHERE t.state = 'held' AND t.automation_run IS NOT NULL AND (b.owner_id = ? OR r.owner_id = ?)",
                params![owner_id, owner_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let mut woke = BTreeSet::new();
            for (run, owner) in rows {
                if wake_run(c, &run)? {
                    woke.insert(owner);
                }
            }
            Ok(woke)
        })?;
        for o in owners {
            self.wake_automations(&o);
        }
        Ok(())
    }
}

// ── a member's plan for bots (§3.3) ──

/// `MemberSetup` (§10.6) for `member` in `o`.
fn setup_json(code: &Code, o: &Owner, member: &str) -> Result<Value> {
    let Some(h) = member_home(code.db.sql(), &o.id, member)? else {
        return Ok(json!({ "home": null, "providers": [], "home_online": false, "auth": [] }));
    };
    let id = h.home["id"].as_str().unwrap_or_default();
    let m = crate::agents::store::machine(code.db.sql(), id)?.filter(|m| !m.revoked && m.owner_id == member);
    let label = m.as_ref().map_or_else(|| "a removed machine".to_string(), |m| m.name.clone());
    let online = m.is_some() && code.agents.online(id);
    let infos = m.and_then(|m| m.info).map(|i| i.providers).unwrap_or_default();
    let auth: Vec<Value> = h
        .providers
        .iter()
        .map(|p| {
            let a = infos.iter().find(|i| &i.id.0 == p).map_or("unknown", |i| auth_word(&i.auth));
            json!({ "provider": p, "auth": a })
        })
        .collect();
    Ok(json!({ "home": { "kind": "machine", "id": id, "label": label }, "providers": h.providers, "home_online": online, "auth": auth }))
}

fn auth_word(a: &AuthStatus) -> &'static str {
    match a {
        AuthStatus::Ready => "ready",
        AuthStatus::Missing => "missing",
        AuthStatus::Unknown => "unknown",
    }
}

/// The person behind `caller`, for their own setup: never a bot, an org's token or the operator.
fn person_of(code: &Code, caller: &Caller) -> Result<String> {
    match caller {
        Caller::Owner { id, bot: None, .. } if code.db.owner_by_id(id)?.is_some_and(|o| o.kind == OwnerKind::User) => Ok(id.clone()),
        Caller::Anonymous => Err(Error::Unauthorized),
        _ => Err(Error::Forbidden("a plan for bots is a person's own: sign in as them".into())),
    }
}

/// `GET …/bots/me`: the caller's own plan for bots here (none for whoever isn't a person).
async fn me(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<Json<Value>> {
    let o = member_owner(&code, &caller, &owner)?;
    match person_of(&code, &caller) {
        Ok(who) => Ok(Json(setup_json(&code, &o, &who)?)),
        Err(_) => Ok(Json(json!({ "home": null, "providers": [], "home_online": false, "auth": [] }))),
    }
}

/// `PUT …/bots/me`: `{home, providers}`, the member's own, set in their signed-in session (never
/// a token). `home` is one of their own machines (`null` takes the plan away); a private sandbox
/// for it isn't built yet.
async fn set_me(State(code): S, caller: Caller, via: Via, Path(owner): Path<String>, Body(b): Body) -> Result<Json<Value>> {
    let o = member_owner(&code, &caller, &owner)?;
    let who = person_of(&code, &caller)?;
    code.person_decides(&caller, via, "Setting your own plan for bots", &format!("/dashboard/bots/settings?owner={}&tab=you", o.name))?;
    let not_yours = |m: String| Error::Coded(400, "not_your_home", m);
    let home = match b.get("home") {
        None | Some(Value::Null) => None,
        Some(h) if h["kind"] == "machine" => {
            let id = h["id"].as_str().unwrap_or_default();
            let m = crate::agents::store::machine(code.db.sql(), id)?.filter(|m| !m.revoked && m.owner_id == who);
            let m = m.ok_or_else(|| not_yours(format!("{id} isn't one of your machines.")))?;
            Some((json!({ "kind": "machine", "id": m.id }), m))
        }
        Some(_) => return Err(not_yours("Pick one of your own machines: a private sandbox for your plan isn't built yet.".into())),
    };
    let providers: Vec<String> = match b.get("providers") {
        None | Some(Value::Null) => vec![],
        Some(Value::Array(l)) => l.iter().map(|p| p.as_str().map(str::to_string).ok_or_else(|| Error::Invalid("providers is a list of provider ids".into()))).collect::<Result<_>>()?,
        Some(_) => return Err(Error::Invalid("providers is a list of provider ids".into())),
    };
    let providers: Vec<String> = providers.into_iter().collect::<BTreeSet<_>>().into_iter().collect();
    if let Some((_, m)) = &home {
        if providers.is_empty() {
            return Err(Error::Invalid("providers names at least one provider you offer".into()));
        }
        let known: Vec<String> = m.info.as_ref().map(|i| i.providers.iter().map(|p| p.id.0.clone()).collect()).unwrap_or_default();
        if let Some(p) = providers.iter().find(|p| !known.contains(p)) {
            return Err(Error::Invalid(format!("{} has no {p}.", m.name)));
        }
    }
    code.db.sql().write(|c| -> code_sql::Result<()> {
        match &home {
            Some((h, _)) => {
                c.execute(
                    "INSERT INTO bot_member_homes (owner_id, member, home, providers, updated_at) VALUES (?, ?, ?, ?, ?) \
                     ON CONFLICT (owner_id, member) DO UPDATE SET home = excluded.home, providers = excluded.providers, updated_at = excluded.updated_at",
                    params![o.id, who, h.to_string(), json!(providers).to_string(), now()],
                )?;
            }
            None => {
                c.execute("DELETE FROM bot_member_homes WHERE owner_id = ? AND member = ?", params![o.id, who])?;
            }
        }
        audit(c, &o.id, None, &who, "member.plan", &json!({ "set": home.is_some(), "providers": providers }))
    })?;
    Ok(Json(setup_json(&code, &o, &who)?))
}

// ── seats (§6.7) ──

#[derive(Deserialize)]
struct MonthQuery {
    month: Option<String>,
}

/// A month's bounds in Unix seconds (UTC): `2026-12`, or this month.
fn month_bounds(month: Option<&str>) -> Result<(i64, i64)> {
    use chrono::{Datelike, NaiveDate, Utc};
    let (y, m) = match month {
        Some(s) => {
            let (y, m) = s.split_once('-').ok_or_else(|| Error::Invalid("month is YYYY-MM".into()))?;
            (y.parse::<i32>().map_err(|_| Error::Invalid("month is YYYY-MM".into()))?, m.parse::<u32>().map_err(|_| Error::Invalid("month is YYYY-MM".into()))?)
        }
        None => {
            let d = Utc::now().date_naive();
            (d.year(), d.month())
        }
    };
    let start = NaiveDate::from_ymd_opt(y, m, 1).ok_or_else(|| Error::Invalid("month is YYYY-MM".into()))?;
    let end = if m == 12 { NaiveDate::from_ymd_opt(y + 1, 1, 1) } else { NaiveDate::from_ymd_opt(y, m + 1, 1) }.ok_or_else(|| Error::Invalid("month is YYYY-MM".into()))?;
    let ts = |d: NaiveDate| d.and_hms_opt(0, 0, 0).map(|t| t.and_utc().timestamp()).unwrap_or_default();
    Ok((ts(start), ts(end)))
}

#[derive(Default)]
struct Seat {
    asked: u64,
    own_plan: u64,
    pool: u64,
    seconds: i64,
    tokens: u64,
    bots: BTreeSet<String>,
}

/// `GET …/bots/seats?month=` (an org's admins): one row per member, from the turns they asked of
/// the org's bots or in its repos. It reads no message, transcript or mirror record.
async fn seats(State(code): S, caller: Caller, Path(owner): Path<String>, Q(q): Q<MonthQuery>) -> Result<Json<Vec<Value>>> {
    let o = admin_owner(&code, &caller, &owner)?;
    let (from, to) = month_bounds(q.month.as_deref())?;
    // (asked_by, credential, started_at, ended_at, usage, handle)
    type SeatRow = (Option<String>, Option<String>, Option<i64>, Option<i64>, String, String);
    // A member's own bot is "ana's bot" here (shown "@ana's bot"), never its handle (§4.7).
    let rows: Vec<SeatRow> = code
        .db
        .sql()
        .query(
            "SELECT t.asked_by, t.credential, t.started_at, t.ended_at, t.usage, s.bot_id FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id \
             JOIN bots b ON b.id = s.bot_id LEFT JOIN repos r ON r.id = s.repo_id WHERE (b.owner_id = ? OR r.owner_id = ?) AND t.created_at >= ? AND t.created_at < ?",
            params![o.id, o.id, from, to],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )?
        .into_iter()
        .map(|(a, c, s, e, u, bot): SeatRow| {
            let shown = match super::bot_by_id(code.db.sql(), &bot).ok().flatten() {
                Some(b) if super::assistant::masked_in(&b, &o.id) => format!("{}'s bot", code.owner_name_of(&b.owner_id)),
                Some(b) => b.handle,
                None => String::new(),
            };
            (a, c, s, e, u, shown)
        })
        .collect();
    let mut seats: BTreeMap<String, Seat> = BTreeMap::new();
    if let Some(reach) = code.org_reach.get()
        && o.kind == OwnerKind::Org
    {
        let people = reach.people(&o.id, true, 10_000).map_err(|e| Error::Unavailable(format!("reading {}'s people: {e}", o.name)))?;
        for p in people.members {
            seats.entry(p.code_owner).or_default();
        }
    }
    for (asked_by, credential, started, ended, usage, handle) in rows {
        let Some(who) = asked_by.filter(|a| !a.starts_with("bot_")) else { continue };
        let seat = seats.entry(who.clone()).or_default();
        let cr = credential.map(|c| parse_json(&c, Value::Null)).unwrap_or(Value::Null);
        seat.asked += 1;
        if cr["mode"] == "pool" {
            seat.pool += 1;
        }
        if matches!(cr["mode"].as_str(), Some("asker_plan" | "owner_plan")) && cr["plan_of"].as_str() == Some(code.owner_name_of(&who).as_str()) {
            seat.own_plan += 1;
        }
        if let (Some(s), Some(e)) = (started, ended) {
            seat.seconds += (e - s).max(0);
        }
        seat.tokens += parse_json(&usage, json!({}))["tokens"].as_u64().unwrap_or(0);
        seat.bots.insert(handle);
    }
    let mut accounts = super::pool::seat_accounts(&code, &o.id)?;
    Ok(Json(
        seats
            .into_iter()
            .map(|(who, s)| {
                let pool_accounts = accounts.remove(&who).unwrap_or_default();
                json!({
                    "member": code.owner_name_of(&who), "turns_asked": s.asked, "turns_own_plan": s.own_plan, "turns_pool": s.pool,
                    "minutes": s.seconds / 60, "tokens": s.tokens, "bots": s.bots, "pool_accounts": pool_accounts,
                })
            })
            .collect(),
    ))
}

// ── the audit log (§7.7) ──

#[derive(Deserialize)]
struct Before {
    before: Option<i64>,
}

/// A page of the audit log: who did it (a person's name, `@handle` for a bot, `roll`), the bot
/// it's about (`@handle`; null for the owner's own rows), and the detail, with the repos an
/// `access` row names by their names now (a deleted repo keeps its id).
async fn audit_rows(code: &Arc<Code>, column: &str, id: &str, before: Option<i64>) -> Result<Vec<Value>> {
    // The MCP calls this node made so far are in what it reads (their rows are written off the
    // calls' path: crate::mcp's writer, which takes a millisecond or so). The wait is on the
    // blocking pool: while the database is down it lasts the whole 2 s.
    let c = code.clone();
    let _ = tokio::task::spawn_blocking(move || c.flush_mcp_audit(std::time::Duration::from_secs(2))).await;
    let rows: Vec<(i64, Option<String>, String, String, String, i64)> = code.db.sql().query(
        &format!("SELECT id, bot_id, actor, action, detail, at FROM bot_audit WHERE {column} = ?1 AND (CAST(?2 AS BIGINT) IS NULL OR id < ?2) ORDER BY id DESC LIMIT ?3"),
        params![id, before, AUDIT_PAGE],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
    )?;
    // A member's own bot in an org's log is "@ana's bot" (§4.7): its person and what it did.
    let handle = |bot: &str| {
        super::bot_by_id(code.db.sql(), bot).ok().flatten().map(|b| if column == "owner_id" && super::assistant::masked_in(&b, id) { super::assistant::label(code, &b) } else { format!("@{}", b.handle) })
    };
    Ok(rows
        .into_iter()
        .map(|(id, bot, actor, action, detail, at)| {
            let actor = match actor.strip_prefix("bot_").and_then(|_| handle(&actor)) {
                Some(h) => h,
                None => code.owner_name_of(&actor),
            };
            let mut detail = parse_json(&detail, json!({}));
            if action == "access" {
                for r in detail["repos"].as_array_mut().into_iter().flatten() {
                    if let Some(repo) = r["repo"].as_str().and_then(|id| code.db.repo_by_id(id).ok().flatten()) {
                        r["repo"] = json!(repo.full_name());
                    }
                }
            }
            let bot = bot.map(|b| handle(&b).unwrap_or(b));
            json!({ "id": id, "bot": bot, "actor": actor, "action": action, "detail": detail, "at": at })
        })
        .collect())
}

async fn owner_audit(State(code): S, caller: Caller, Path(owner): Path<String>, Q(q): Q<Before>) -> Result<Json<Vec<Value>>> {
    let o = admin_owner(&code, &caller, &owner)?;
    Ok(Json(audit_rows(&code, "owner_id", &o.id, q.before).await?))
}

async fn bot_audit(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>, Q(q): Q<Before>) -> Result<Json<Vec<Value>>> {
    let o = admin_owner(&code, &caller, &owner)?;
    let b = bot_or_404(&code, &o, &handle)?;
    Ok(Json(audit_rows(&code, "bot_id", &b.id, q.before).await?))
}

/// `GET …/bots/{handle}/usage?month=` (members) → `BotUsage`: the month's turns that ran (they
/// started), their minutes, dollars (keys only) and tokens, and the same by credential mode.
async fn bot_usage(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>, Q(q): Q<MonthQuery>) -> Result<Json<Value>> {
    let o = member_owner(&code, &caller, &owner)?;
    let b = bot_or_404(&code, &o, &handle)?;
    let (from, to) = month_bounds(q.month.as_deref())?;
    let month = chrono::DateTime::from_timestamp(from, 0).map(|d| d.format("%Y-%m").to_string()).unwrap_or_default();
    let rows: Vec<(Option<String>, String)> = code.db.sql().query(
        "SELECT t.credential, t.usage FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id \
         WHERE s.bot_id = ? AND t.started_at IS NOT NULL AND t.created_at >= ? AND t.created_at < ?",
        params![b.id, from, to],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (mut turns, mut minutes, mut usd, mut input, mut output, mut cache_read) = (0u64, 0u64, 0.0f64, 0u64, 0u64, 0u64);
    let mut by: BTreeMap<String, (u64, u64, f64)> = BTreeMap::new();
    for (credential, usage) in rows {
        let u = parse_json(&usage, json!({}));
        let (m, d) = (u["minutes"].as_u64().unwrap_or(0), u["usd"].as_f64().unwrap_or(0.0));
        turns += 1;
        minutes += m;
        usd += d;
        input += u["input"].as_u64().unwrap_or(0);
        output += u["output"].as_u64().unwrap_or(0);
        cache_read += u["cache_read"].as_u64().unwrap_or(0);
        let mode = credential.as_deref().map(|c| parse_json(c, Value::Null)).and_then(|c| c["mode"].as_str().map(str::to_string));
        if let Some(mode) = mode {
            let e = by.entry(mode).or_default();
            e.0 += 1;
            e.1 += m;
            e.2 += d;
        }
    }
    let by_credential: Vec<Value> = by.into_iter().map(|(mode, (turns, minutes, usd))| json!({ "mode": mode, "turns": turns, "minutes": minutes, "usd": usd })).collect();
    Ok(Json(json!({
        "month": month, "turns": turns, "minutes": minutes, "usd": usd,
        "tokens": { "input": input, "output": output, "cache_read": cache_read }, "by_credential": by_credential,
    })))
}

/// The days `GET …/bots/usage` covers, today the last.
const DAYS: i64 = 30;

/// `GET …/bots/usage` (members) → `BotsDays`: what each of the owner's bots did a day (UTC) over
/// the last [`DAYS`] days, counting the turns `bot_usage` counts. Bots without one aren't listed.
async fn bots_days(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<Json<Value>> {
    let o = member_owner(&code, &caller, &owner)?;
    let start = now().div_euclid(86_400) - (DAYS - 1);
    let rows: Vec<(String, i64, String)> = code.db.sql().query(
        "SELECT b.handle, t.created_at, t.usage FROM bots b JOIN bot_sessions s ON s.bot_id = b.id JOIN bot_turns t ON t.session_id = s.id \
         WHERE b.owner_id = ? AND t.started_at IS NOT NULL AND t.created_at >= ?",
        params![o.id, start * 86_400],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let mut bots: BTreeMap<String, [Vec<u64>; 3]> = BTreeMap::new();
    for (handle, at, usage) in rows {
        let Some(day) = usize::try_from(at.div_euclid(86_400) - start).ok().filter(|d| *d < DAYS as usize) else { continue };
        let u = parse_json(&usage, json!({}));
        let n = |k: &str| u[k].as_u64().unwrap_or(0);
        let days = bots.entry(handle).or_insert_with(|| std::array::from_fn(|_| vec![0; DAYS as usize]));
        for (d, add) in days.iter_mut().zip([1, n("minutes"), n("input") + n("output") + n("cache_read")]) {
            d[day] += add;
        }
    }
    let bots: Vec<Value> = bots.into_iter().map(|(handle, [turns, minutes, tokens])| json!({ "handle": handle, "turns": turns, "minutes": minutes, "tokens": tokens })).collect();
    Ok(Json(json!({ "start": start, "bots": bots })))
}

// ── what the New bot form may choose (proposed `BotOptions`) ──

/// The effort choices a model takes: its reasoning option's.
fn efforts(options: &[ModelOption]) -> Vec<String> {
    options
        .iter()
        .find_map(|o| match o {
            ModelOption::Select { id, role, choices, .. } if *role == Some(OptionRole::Reasoning) || id == "effort" => Some(choices.iter().map(|c| c.id.clone()).collect()),
            _ => None,
        })
        .unwrap_or_default()
}

/// `GET …/bots/options` (members): the owner's homes with their providers' sign-in state and
/// models, its endpoints by name (never a key), the repos the caller may grant, and whether they
/// manage the owner's bots.
async fn options(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<Json<Value>> {
    let o = member_owner(&code, &caller, &owner)?;
    let providers_of = |m: &crate::agents::store::MachineRow| -> Vec<Value> {
        m.info
            .as_ref()
            .map(|i| i.providers.as_slice())
            .unwrap_or_default()
            .iter()
            .filter(|p| p.installed)
            .map(|p| {
                let models: Vec<Value> = p.models.iter().map(|md| json!({ "id": md.id, "name": md.name, "default": md.default, "efforts": efforts(&md.options) })).collect();
                json!({ "id": p.id.0, "name": p.name, "auth": auth_word(&p.auth), "models": models })
            })
            .collect()
    };
    let mut homes: Vec<Value> = crate::agents::store::machines(code.db.sql(), &o.id)?
        .into_iter()
        .filter(|m| !m.revoked && m.sandbox.is_none())
        .map(|m| json!({ "home": { "kind": "machine", "id": m.id }, "label": m.name, "online": code.agents.online(&m.id), "providers": providers_of(&m) }))
        .collect();
    // The Management role first, when a machine has it: a home that follows the role, read at each
    // turn (docs/code/agents.md, "Roles"), described by the machine it stands for now.
    let management = agent_proto::MachineRole::Management;
    if let Some(m) = crate::agents::roles::pick(&code, &o.id, &management)? {
        homes.insert(
            0,
            json!({ "home": { "kind": "role", "role": management.as_str() }, "label": format!("The {} machine ({})", management.label(), m.name), "online": code.agents.online(&m.id), "providers": providers_of(&m) }),
        );
    }
    if code.sandboxes.backend.is_some() {
        // The sandbox image carries these two CLIs (deploy/agent/Dockerfile). A new sandbox has no
        // sign-in, and its models are known only once its daemon says hello.
        let carried = [("claude", "Claude Code"), ("codex", "Codex")].map(|(id, name)| json!({ "id": id, "name": name, "auth": "missing", "models": [] }));
        homes.push(json!({ "home": { "kind": "sandbox", "size": code.sandboxes.sizes().first().map(|s| s.name.as_str()) }, "label": "A private sandbox", "online": true, "providers": carried }));
    }
    let endpoints: Vec<Value> = crate::agents::endpoints::list(code.db.sql(), &o.id)?
        .into_iter()
        .map(|p| {
            let kind = serde_json::to_value(p.spec.kind).ok().and_then(|k| k.as_str().map(str::to_string)).unwrap_or_default();
            let keys_only = matches!(kind.as_str(), "anthropic" | "openai");
            json!({ "id": p.spec.id, "name": p.spec.name, "kind": kind, "keys_only": keys_only })
        })
        .collect();
    let repos = repo_options(&code, &caller, &o)?;
    Ok(Json(json!({ "homes": homes, "endpoints": endpoints, "repos": repos, "manage": Code::manages(&caller, &o.id) })))
}

/// Repositories available for selection follow the same rules as Full access: a personal bot's are
/// what its person reaches now (never the caller's, who may be an admin editing it), within the
/// caller's own rights.
pub(super) fn repo_options(code: &Code, caller: &Caller, o: &Owner) -> Result<Vec<Value>> {
    use super::access::Access;
    if let Some(me) = caller.bot() {
        return me.access.json(code, None);
    }
    let person = if o.kind == OwnerKind::User { code.bot_person(&o.id)? } else { None };
    let mut access = Access::Full(Access::owners(code, &o.id, person.as_ref())?);
    access.limit_to(Some(caller));
    access.json(code, None)
}
