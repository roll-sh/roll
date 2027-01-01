//! An org from a chat (docs/code/bots.md §4.7): in a person's own chat with their own bot, "make an
//! org for Acme" is one card, "Create org acme (Acme Inc.) with you as its admin", with a handle
//! the person can change on it. Their yes, in their signed-in session, makes it as them
//! (`OrgReach::make_org`: the workspace's org with them as its owner, its roll code owner, the
//! `org.create` row in roll's audit log). A bot never makes an org: making one is owner management,
//! and only the person's answer does it.
//!
//! - Only the bot's own turn token, for a turn in its person's own chat (`not_your_chat`).
//! - The bot names the org (`display_name`) and may suggest a handle; roll picks a free one when it
//!   doesn't, or when its own is taken, and the card shows it.
//! - The yes records a receipt (`org.created`, not undoable: deleting an org is its owner's call in
//!   its settings) and queues the bot's next turn, worded as the person's line in the chat (as an
//!   import's answer is); a decline queues it too, saying so. The card's
//!   answer (`answer.org`) is what came of it, and the dashboard offers the next steps under it
//!   (the org's GitHub connection, inviting colleagues, whether the person's bot works there), each
//!   through the flow that already does it. None is needed to start: members' own bots work in a new
//!   org (`personal_bots` is on by default).

use super::manage::{Acting, receipt};
use super::requests::{self, RequestRow};
use super::turn::{TurnRow, turn_by_id};
use super::{BotRow, bot_by_id};
use crate::api::Body;
use crate::{Caller, Code, Error, Result, names};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use code_sql::OptionalExtension;
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) fn routes() -> Router<Arc<Code>> {
    Router::new().route("/v1/code/agents/{owner}/bots/{handle}/orgs", post(ask))
}

/// `bot_requests.payload.data.for` of an org's card.
pub(crate) const ORG: &str = "org";

fn refuse(code: &'static str, text: String) -> Error {
    Error::Coded(403, code, text)
}

/// The bot's own turn in its person's own chat: the bot and the turn.
fn asking(code: &Code, caller: &Caller, owner: &str, handle: &str) -> Result<(BotRow, TurnRow)> {
    let Some(me) = caller.bot() else {
        return Err(refuse("not_a_bot", "This is a bot's: a person makes an org with POST /v1/orgs, or from the dashboard.".into()));
    };
    let o = super::api::member_owner(code, caller, owner)?;
    let bot = super::api::bot_or_404(code, &o, handle)?;
    if bot.id != me.bot.id {
        return Err(refuse("not_yours", format!("@{} asks only for itself, not @{}.", me.bot.handle, bot.handle)));
    }
    let Some(turn) = me.turn.as_deref().and_then(|t| turn_by_id(code.db.sql(), t).ok().flatten()) else {
        return Err(refuse("not_a_turn", format!("@{} asks for an org only from one of its turns.", bot.handle)));
    };
    let chat: Option<(String, String)> =
        code.db.sql().query_row("SELECT subject_kind, subject_id FROM bot_sessions WHERE id = ?", [turn.session.as_str()], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    // A person's own bot, in that person's own chat, asked by them.
    let theirs = bot.personal() && chat.is_some_and(|(k, s)| k == "chat" && s == bot.owner_id) && turn.principal == bot.owner_id;
    if !theirs {
        return Err(refuse("not_your_chat", format!("@{} offers to make an org only in its person's own chat with it: an org is theirs to make.", bot.handle)));
    }
    Ok((bot, turn))
}

/// A handle from an org's name: lowercase letters, digits and single dashes, at most 39.
fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let mut s: String = out.trim_end_matches('-').chars().take(39).collect();
    while s.ends_with('-') {
        s.pop();
    }
    s
}

/// The handle the card suggests: `asked` (or the name's) when it's free, else the first free one of
/// a few like it, for `person` (`own_…`). `None` when none is.
fn suggest(code: &Code, person: &str, asked: &str) -> Option<String> {
    let base = slug(asked);
    if base.is_empty() {
        return None;
    }
    let free = |n: &str| code.check_org_owner_name(n, false).is_ok() && matches!(code.name_kept(n, Some(person)), Ok(None));
    let mut tries: Vec<String> = vec![base.clone()];
    tries.extend(["hq", "team", "inc"].iter().map(|s| format!("{base}-{s}")));
    tries.extend((2..10).map(|n| format!("{base}{n}")));
    tries.into_iter().filter(|n| n.len() <= 39).find(|n| free(n))
}

/// `POST /v1/code/agents/{owner}/bots/{handle}/orgs {display_name, name?}` → 202 `{status:
/// "awaiting_approval", request}`: the person's card. Refusals: 403 `not_a_bot`, `not_yours`,
/// `not_a_turn`, `not_your_chat`; 400 `bad_name`; 409 `name_taken` (no free handle like it).
async fn ask(State(code): State<Arc<Code>>, caller: Caller, Path((owner, handle)): Path<(String, String)>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let (bot, turn) = asking(&code, &caller, &owner, &handle)?;
    let display = b.get("display_name").and_then(Value::as_str).map(str::trim).unwrap_or_default().to_string();
    if display.is_empty() || display.contains('\n') || display.chars().count() > 100 {
        return Err(Error::Coded(400, "bad_name", "display_name is the org's name, one line of at most 100 characters (\"Acme Inc.\").".into()));
    }
    let asked = b.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).unwrap_or(&display).to_string();
    let Some(name) = suggest(&code, &bot.owner_id, &asked) else {
        return Err(Error::Coded(409, "name_taken", format!("No handle like {} is free: suggest another name.", slug(&asked))));
    };
    let person = bot.owner_id.clone();
    let payload = json!({
        "title": format!("Create org {name} ({display}) with you as its admin"),
        "body": format!("@{} asks to make an organisation for you: you'll be its owner, and you can change its handle here first. Nothing happens unless you create it.", bot.handle),
        "options": [{ "id": "create", "label": "Create org", "primary": true }, { "id": "decline", "label": "Not now" }],
        "data": { "for": ORG, "org": { "name": name, "display_name": display }, "person": person, "bot": bot.id },
    });
    let request = card(&code, &turn, &person, &payload)?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "status": "awaiting_approval", "request": request }))))
}

/// The turn's open card asking what `payload.data` says, or a new one, in one write (as
/// `github::card` keys its own): asking again in a turn shows the same open card.
fn card(code: &Code, turn: &TurnRow, person: &str, payload: &Value) -> Result<Value> {
    let base = format!("org:{}:{}:{}", turn.session, turn.id, super::exchanges::hash_of(&payload["data"].to_string()));
    let fresh = format!("{base}:{}", crate::new_id("k"));
    const OPEN: &str = "SELECT id FROM bot_requests WHERE substr(key, 1, length(?1)) = ?1 AND state = 'open' ORDER BY created_at DESC, id DESC LIMIT 1";
    code.in_write(|c, p| {
        if c.query_row(OPEN, [base.as_str()], |r| r.get::<_, String>(0)).optional()?.is_some() {
            return Ok(vec![]);
        }
        requests::open(c, p, &turn.session, Some(&turn.id), "approval", Some(person), payload, None, None, &fresh)
    })?;
    code.push_bot_session(&turn.session);
    let id: String = code.db.sql().query_row(OPEN, [base.as_str()], |r| r.get(0))?;
    let r = requests::by_id(code, &id)?.ok_or_else(|| Error::NotFound(format!("request {id}")))?;
    Ok(requests::request_json(code, &r))
}

// ── the person's answer ──

/// Before an answer to an org's card is kept: only its person answers it, as themselves (an admin
/// answers no one else's), and a `create` with a handle of theirs needs it valid and free now.
/// The handle the org gets: theirs, else the card's.
pub(crate) fn check_answer(code: &Code, caller: &Caller, r: &RequestRow, option: Option<&str>, name: Option<&str>) -> Result<Option<String>> {
    let data = &r.payload["data"];
    if data["for"] != ORG {
        return Ok(None);
    }
    let person = data["person"].as_str().unwrap_or_default();
    // The person as themselves: their own session, or a signed-in roll admin's own (`acting_person`).
    if super::acting_person(caller).as_deref() != Some(person) {
        return Err(refuse("not_your_card", format!("Only @{} answers this: the org would be theirs.", code.owner_name_of(person))));
    }
    if option != Some("create") {
        return Ok(None);
    }
    let name = match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => n.to_ascii_lowercase(),
        None => data["org"]["name"].as_str().unwrap_or_default().to_string(),
    };
    names::owner_as(&name, false).map_err(|(_, m)| Error::Coded(400, "bad_name", m))?;
    code.check_org_owner_name(&name, false).map_err(|e| match e {
        Error::Conflict(m) => Error::Coded(409, "name_taken", m),
        Error::Unprocessable(m) => Error::Coded(400, "bad_name", m),
        e => e,
    })?;
    if let Some(k) = code.name_kept(&name, Some(person))? {
        return Err(Error::Coded(409, "name_taken", k.message));
    }
    Ok(Some(name))
}

/// After the person answered an org's card (in their session): on `create`, the org made as them,
/// a receipt on the turn, and the bot's next turn; on `decline`, the next turn saying so. What came
/// of it is the card's `answer.org`: `{name, display_name}` or `{error, code}`.
pub(crate) fn answered(code: &Arc<Code>, r: &RequestRow, option: Option<&str>, name: Option<&str>) -> Value {
    let data = &r.payload["data"];
    let person = data["person"].as_str().unwrap_or_default().to_string();
    let who = code.owner_name_of(&person);
    let display = data["org"]["display_name"].as_str().unwrap_or_default().to_string();
    let bot = data["bot"].as_str().and_then(|b| bot_by_id(code.db.sql(), b).ok().flatten());
    let (outcome, message) = match (option, name) {
        (Some("create"), Some(name)) => match code.make_org(&person, name, &display) {
            Ok(made) => {
                if let (Some(bot), Some(turn)) = (&bot, r.turn.as_deref().and_then(|t| turn_by_id(code.db.sql(), t).ok().flatten())) {
                    let text = format!("Made the org {} ({}), @{who} its owner", made.name, made.display_name);
                    let kept = code.db.sql().write(|c| {
                        let root = super::exchanges::chain_of(c, &turn.id)?.0;
                        receipt(c, &Acting { bot: bot.clone(), turn: turn.clone(), root }, "org.created", made.code_owner.as_deref().unwrap_or(&made.id), &text, &json!({}))
                    });
                    if let Err(e) = kept {
                        tracing::warn!(request = %r.id, error = %e, "an org from a chat: its receipt");
                    }
                }
                // The person's line in the chat (as an import's answer is): their words, to the bot.
                let message = format!(
                    "I created the org {} ({}): I'm its owner, and you can work there for me. Carry on with what I asked.",
                    made.name, made.display_name
                );
                (json!({ "name": made.name, "display_name": made.display_name }), message)
            }
            Err(e) => {
                let (shown, code_of) = match &e {
                    // roll's own failures are never shown as they are: the log has them.
                    Error::Internal(_) | Error::Unavailable(_) => {
                        tracing::warn!(request = %r.id, error = %e, "an org from a chat failed");
                        ("Couldn't make the org just now. Ask again in a while.".to_string(), None)
                    }
                    Error::Coded(_, c, m) => (m.clone(), Some(*c)),
                    e => (e.to_string(), None),
                };
                let message = format!("Creating the org {name} didn't work: {shown}");
                (json!({ "error": shown, "code": code_of }), message)
            }
        },
        _ => (Value::Null, format!("Not now: don't make the org {display}. Carry on without it.")),
    };
    if let Some(bot) = bot {
        let queued = code.in_write(|c, p| super::github::carry_on(code, c, p, &r.session, &format!("answer:{}", r.id), &bot, &person, None, None, &message, true));
        if let Err(e) = queued {
            tracing::warn!(request = %r.id, error = %e, "an org from a chat: queueing the bot's next turn");
        }
        code.wake_automations(&bot.owner_id);
    }
    code.push_bot_session(&r.session);
    outcome
}

/// `BotRequest.org` (docs/code/bots.md §10.6): what an org's card asks, `{name, display_name}`;
/// null for any other request.
pub(crate) fn request_org(data: &Value) -> Value {
    if data["for"] != ORG {
        return Value::Null;
    }
    json!({ "name": data["org"]["name"], "display_name": data["org"]["display_name"] })
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_handle_comes_from_a_name() {
        assert_eq!(super::slug("Acme Inc."), "acme-inc");
        assert_eq!(super::slug("  ÁBC -- Labs!! "), "bc-labs");
        assert_eq!(super::slug("---"), "");
        assert_eq!(super::slug(&"a".repeat(50)).len(), 39);
    }
}
