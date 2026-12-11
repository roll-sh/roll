//! Stopping bots wholesale (docs/code/bots.md §5.9, 5): a bot's emergency stop
//! (`…/bots/{handle}/estop`), its owner's (`…/bots/estop`), and pausing and resuming a bot
//! (`…/bots/{handle}/pause`, `/resume`). A member turns an emergency stop on, only an admin turns it
//! off; turning one on stops every open session it covers, in the same write. While one is on, or
//! the bot is paused, `bot.prepare` refuses or holds every turn (§6.6, 1 and 2).

use super::api::{admin_owner, bot_json, bot_or_404, member_owner};
use super::credential::owner_settings;
use super::settings::settings_json;
use super::comments::{Kept, emit_comments};
use super::turn::stop_on;
use super::{BotRow, audit};
use crate::api::Body;
use crate::db::now;
use crate::model::Owner;
use crate::webhooks::Promises;
use crate::{Caller, Code, Error, Result};
use axum::extract::{Path, State};
use axum::routing::post;
use axum::{Json, Router};
use code_sql::{Conn, params};
use serde_json::{Value, json};
use std::sync::Arc;

/// An emergency stop's write: the sessions it stopped, the owners to wake, and what it promised.
type Stopped = (Vec<String>, Vec<String>, Vec<Kept>, Promises);

type S = State<Arc<Code>>;

pub(crate) fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/agents/{owner}/bots/estop", post(owner_estop))
        .route("/v1/code/agents/{owner}/bots/{handle}/estop", post(bot_estop))
        .route("/v1/code/agents/{owner}/bots/{handle}/pause", post(pause))
        .route("/v1/code/agents/{owner}/bots/{handle}/resume", post(resume))
}

/// `{on}`: required, a boolean.
fn on_of(b: &Value) -> Result<bool> {
    b.get("on").and_then(Value::as_bool).ok_or_else(|| Error::Invalid("on is true or false".into()))
}

/// The owner and `on`: any member (never a bot) turns a stop on; only an admin turns it off.
fn stopper(code: &Code, caller: &Caller, owner: &str, b: &Value) -> Result<(Owner, bool)> {
    let o = member_owner(code, caller, owner)?;
    if caller.bot().is_some() {
        return Err(Error::Forbidden("a bot can't pull or release an emergency stop".into()));
    }
    let on = on_of(b)?;
    if !on {
        admin_owner(code, caller, owner)?;
    }
    Ok((o, on))
}

/// Inside a write: stop each session ([`stop_on`]: queued and held turns stop, the active one is
/// interrupted).
fn stop_all(c: &Conn<'_>, promised: &mut Promises, kept: &mut Vec<Kept>, sessions: Vec<String>, by: &str) -> code_sql::Result<Vec<String>> {
    for s in &sessions {
        stop_on(c, promised, kept, s, by)?;
    }
    Ok(sessions)
}

impl Code {
    /// After stops: the engine runs the stopping turns' `bot.report`, and every page hears.
    fn after_stops(&self, owners: &[&str], sessions: &[String]) {
        for o in owners {
            self.wake_automations(o);
        }
        for s in sessions {
            self.push_bot_session(s);
        }
    }
}

/// `POST …/bots/{handle}/estop` `{on}` → `Bot`.
async fn bot_estop(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>, Body(b): Body) -> Result<Json<Value>> {
    let (o, on) = stopper(&code, &caller, &owner, &b)?;
    let bot = bot_or_404(&code, &o, &handle)?;
    let by = caller_id(&caller);
    let actor = code.bot_actor(&caller);
    let (sessions, kept, mut promised) = code.db.sql().write(|c| -> code_sql::Result<(Vec<String>, Vec<Kept>, Promises)> {
        let (mut promised, mut kept) = (Promises::default(), Vec::new());
        c.execute("UPDATE bots SET estop = ?, updated_at = ? WHERE id = ?", params![on as i64, now(), bot.id])?;
        audit(c, &o.id, Some(&bot.id), &actor, if on { "estop.on" } else { "estop.off" }, &json!({}))?;
        if !on {
            return Ok((vec![], kept, promised));
        }
        let open = c.query("SELECT id FROM bot_sessions WHERE bot_id = ? AND open = 1", [bot.id.as_str()], |r| r.get(0))?;
        let sessions = stop_all(c, &mut promised, &mut kept, open, &by)?;
        // Its keys on the model gateway end with it (§6.1).
        super::gateway::revoke_on(c, super::gateway::Keys::Bot(&bot.id))?;
        Ok((sessions, kept, promised))
    })?;
    if on {
        code.send_gateway_revokes(&o.id);
    }
    emit_comments(&code, &mut promised, kept);
    code.after_stops(&[o.id.as_str()], &sessions);
    if !on {
        code.wake_held(&o.id)?;
    }
    Ok(Json(bot_json(&code, &reload(&code, &bot)?)?))
}

/// `POST …/bots/estop` `{on}` → `OwnerBotSettings`: every open session of the owner's bots, and of
/// any bot in the owner's repos.
async fn owner_estop(State(code): S, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<Json<Value>> {
    let (o, on) = stopper(&code, &caller, &owner, &b)?;
    let by = caller_id(&caller);
    let actor = code.bot_actor(&caller);
    let (sessions, owners, kept, mut promised) = code.db.sql().write(|c| -> code_sql::Result<Stopped> {
        let (mut promised, mut kept) = (Promises::default(), Vec::new());
        let at = now();
        let (estop_by, estop_at) = if on { (Some(by.as_str()), Some(at)) } else { (None, None) };
        c.execute(
            "INSERT INTO owner_bot_settings (owner_id, estop, estop_by, estop_at, updated_by, updated_at) VALUES (?, ?, ?, ?, ?, ?) \
             ON CONFLICT (owner_id) DO UPDATE SET estop = excluded.estop, estop_by = excluded.estop_by, estop_at = excluded.estop_at, \
             updated_by = excluded.updated_by, updated_at = excluded.updated_at",
            params![o.id, on as i64, estop_by, estop_at, by, at],
        )?;
        // The owner's own stop, told apart from one bot's (`estop.on`) in the log.
        audit(c, &o.id, None, &actor, if on { "owner_estop.on" } else { "owner_estop.off" }, &json!({}))?;
        if !on {
            return Ok((vec![], vec![], kept, promised));
        }
        let owners: Vec<String> = c.query(
            "SELECT DISTINCT b.owner_id FROM bot_sessions s JOIN bots b ON b.id = s.bot_id LEFT JOIN repos r ON r.id = s.repo_id WHERE s.open = 1 AND (b.owner_id = ? OR r.owner_id = ?)",
            params![o.id, o.id],
            |r| r.get(0),
        )?;
        let open = c.query(
            "SELECT s.id FROM bot_sessions s JOIN bots b ON b.id = s.bot_id LEFT JOIN repos r ON r.id = s.repo_id WHERE s.open = 1 AND (b.owner_id = ? OR r.owner_id = ?)",
            params![o.id, o.id],
            |r| r.get(0),
        )?;
        let sessions = stop_all(c, &mut promised, &mut kept, open, &by)?;
        // Its bots' keys on its model gateway end with them (§6.1).
        super::gateway::revoke_on(c, super::gateway::Keys::Owner(&o.id))?;
        Ok((sessions, owners, kept, promised))
    })?;
    if on {
        code.send_gateway_revokes(&o.id);
    }
    emit_comments(&code, &mut promised, kept);
    let owners: Vec<&str> = owners.iter().map(String::as_str).collect();
    code.after_stops(&owners, &sessions);
    if !on {
        code.wake_held(&o.id)?;
    }
    Ok(Json(settings_json(&code, &o.id, &owner_settings(code.db.sql(), &o.id)?)))
}

/// `POST …/bots/{handle}/pause` → `Bot`: new turns wait (`paused`); what runs finishes.
async fn pause(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>) -> Result<Json<Value>> {
    set_state(code, caller, owner, handle, "paused").await
}

/// `POST …/bots/{handle}/resume` → `Bot`: held turns look again at once.
async fn resume(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>) -> Result<Json<Value>> {
    set_state(code, caller, owner, handle, "active").await
}

async fn set_state(code: Arc<Code>, caller: Caller, owner: String, handle: String, state: &str) -> Result<Json<Value>> {
    let target = bot_or_404(&code, &member_owner(&code, &caller, &owner)?, &handle)?;
    let (o, acting) = super::manage::gate(&code, &caller, &owner, super::manage::Change::State(&target))?;
    let bot = target;
    if bot.state != state {
        let actor = code.bot_actor(&caller);
        let by = caller_id(&caller);
        let (kept, mut promised, moved) = code.db.sql().write(|c| -> code_sql::Result<(Vec<Kept>, Promises, Vec<String>)> {
            let (mut promised, mut kept) = (Promises::default(), Vec::new());
            c.execute("UPDATE bots SET state = ?, updated_at = ? WHERE id = ?", params![state, now(), bot.id])?;
            audit(c, &o.id, Some(&bot.id), &actor, if state == "paused" { "paused" } else { "resumed" }, &json!({}))?;
            // A pause stops what the bot's turns set other bots doing (§5.10), and ends its keys on
            // the model gateway (§6.1).
            let moved = if state == "paused" { super::exchanges::cascade_from_bot(c, &mut promised, &mut kept, &bot.id, &by)? } else { vec![] };
            if state != "active" {
                super::gateway::revoke_on(c, super::gateway::Keys::Bot(&bot.id))?;
            }
            if let Some(a) = &acting {
                let (kind, verb) = if state == "paused" { ("bot.paused", "Paused") } else { ("bot.resumed", "Resumed") };
                let who = if a.bot.id == bot.id { "itself".to_string() } else { format!("@{}", bot.handle) };
                super::manage::receipt(c, a, kind, &bot.id, &format!("{verb} {who}"), &json!({}))?;
            }
            Ok((kept, promised, moved))
        })?;
        emit_comments(&code, &mut promised, kept);
        super::exchanges::after(&code, moved);
        if state == "active" {
            code.wake_held(&o.id)?;
        } else {
            code.send_gateway_revokes(&o.id);
        }
    }
    Ok(Json(bot_json(&code, &reload(&code, &bot)?)?))
}

fn reload(code: &Code, bot: &BotRow) -> Result<BotRow> {
    super::bot_by_id(code.db.sql(), &bot.id)?.ok_or_else(|| Error::NotFound(format!("bot {}", bot.id)))
}

/// Who stopped it, as `bot_turns.stopped_by` keeps it: a person's id.
fn caller_id(caller: &Caller) -> String {
    match caller {
        Caller::Owner { id, .. } => id.clone(),
        _ => super::OPERATOR.to_string(),
    }
}
