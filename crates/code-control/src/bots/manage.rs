//! A bot changing bots (docs/code/bots.md §4.4): the one exception to "a bot manages nothing",
//! all of it here. A bot's turn changes bots only within its asker's rights: its turn's person
//! (`principal`) must manage the bots' owner now (`Code::manages`, read on every request), and be
//! waiting on the turn (`attended`). Then:
//!
//! - itself: its name, look (seed, colour), one-line description (`role`), instructions (a new
//!   revision), model and effort ([`SELF_FIELDS`]); never its access, budget, caps, credential
//!   settings, `can_lead`, visibility, home or allow list;
//! - other bots of the owner (another owner's: the person's card, `api::ask_to_make`): make one
//!   (`POST …/bots`, the same input as a person's, unsaid
//!   choices defaulted on the server, its access at most the making bot's within the person's;
//!   a lead's bot reports to it), change the same fields and whom one reports to
//!   ([`OTHERS_FIELDS`]), pause and resume ([`CREATES_PER_TURN`] made at most per ask);
//! - deleting one, raising its access, or making it a lead: a request to the person, in their
//!   chat ([`approval`]), done on their yes through the same route a person uses.
//!
//! Every change is a receipt on the turn (`Turn.actions`, `bot_actions`), and the person or the
//! owner's admins undo one exactly (`POST …/actions/{id}/undo`). Nothing here reaches owner
//! settings, credentials, endpoints and keys, the pool, members, tokens, billing or an emergency
//! stop: their routes take `admin_owner`, which refuses a bot.

use super::api::{admin_owner, bot_or_404, member_owner};
use super::turn::{TurnRow, turn_by_id};
use super::{BotRow, audit, bot_by_id, parse_json};
use crate::db::now;
use crate::model::Owner;
use crate::{Caller, Code, Error, Result, new_id};
use axum::Json;
use axum::extract::{Path, State};
use code_sql::{Conn, OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;

type S = State<Arc<Code>>;

/// What a bot changes of itself, and of the owner's other bots.
pub const SELF_FIELDS: [&str; 6] = ["display_name", "avatar", "role", "instructions", "model", "effort"];
/// What a bot changes of the owner's other bots: those, and the lead one reports to (§5.11).
pub const OTHERS_FIELDS: [&str; 7] = ["display_name", "avatar", "role", "instructions", "model", "effort", "reports_to"];
/// The most bots one person's ask makes (its whole chain).
pub const CREATES_PER_TURN: i64 = 5;
/// The receipts' kinds that undo exactly.
pub const UNDOABLE: [&str; 11] = ["bot.created", "self.updated", "bot.updated", "bot.paused", "bot.resumed", "routine.created", "routine.updated", "routine.approved", "resource.created", "profile.saved", "profile.forgotten"];

pub(crate) const SCHEMA: &str = r#"
-- What a bot's turn changed (bots.md §4.4): a receipt on the turn, with what undoes it.
CREATE TABLE IF NOT EXISTS bot_actions (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    bot_id TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    root_turn TEXT NOT NULL,
    principal TEXT NOT NULL,
    kind TEXT NOT NULL,
    target TEXT NOT NULL,
    text TEXT NOT NULL,
    undo TEXT NOT NULL DEFAULT '{}',
    at INTEGER NOT NULL,
    undone_at INTEGER,
    undone_by TEXT
);
CREATE INDEX IF NOT EXISTS bot_actions_turn ON bot_actions (turn_id, seq);
CREATE INDEX IF NOT EXISTS bot_actions_root ON bot_actions (root_turn, kind);
"#;

/// A bot's turn acting on bots: the bot, its turn, and the person's ask it's part of.
pub(crate) struct Acting {
    pub bot: BotRow,
    pub turn: TurnRow,
    pub root: String,
}

impl Acting {
    /// Its turn is in a chat, which only its person reads.
    pub(crate) fn in_chat(&self, code: &Code) -> Result<bool> {
        Ok(code.db.sql().query_row("SELECT subject_kind = 'chat' FROM bot_sessions WHERE id = ?", [self.turn.session.as_str()], |r| r.get(0))?)
    }
}

/// What a change is.
pub(crate) enum Change<'a> {
    /// A new bot of the owner.
    Create,
    /// These fields of a bot.
    Edit(&'a BotRow, &'a [String]),
    /// Pausing or resuming a bot.
    State(&'a BotRow),
}

fn refuse(code: &'static str, text: String) -> Error {
    Error::Coded(403, code, text)
}

/// The owner, for whoever may make `change`: its admins, or a bot's turn as above. `Ok((owner,
/// Some(acting)))` for a bot.
pub(crate) fn gate(code: &Code, caller: &Caller, owner: &str, change: Change<'_>) -> Result<(Owner, Option<Acting>)> {
    let Some(me) = caller.bot() else { return admin_owner(code, caller, owner).map(|o| (o, None)) };
    let o = member_owner(code, caller, owner)?;
    let acting = acting(code, &me.bot, me.turn.as_deref(), &o)?;
    let who = &me.bot.handle;
    let allowed = |target: &BotRow| if target.id == me.bot.id { &SELF_FIELDS[..] } else { &OTHERS_FIELDS[..] };
    match change {
        Change::Edit(target, fields) if !fields.iter().all(|f| allowed(target).contains(&f.as_str())) => {
            let not: Vec<&str> = fields.iter().map(String::as_str).filter(|f| !allowed(target).contains(f)).collect();
            let (whose, also) = if target.id == me.bot.id { ("its own", "") } else { ("a bot's", ", and whom it reports to") };
            Err(refuse(
                "not_yours_to_change",
                format!(
                    "@{who} changes {whose} name, look, description, instructions, model and effort{also}; {} {} a person's to change.",
                    not.join(", "),
                    if not.len() == 1 { "is" } else { "are" }
                ),
            ))
        }
        Change::State(target) | Change::Edit(target, _) if target.owner_id != o.id => Err(Error::NotFound(format!("bot {}", target.handle))),
        _ => Ok((o, Some(acting))),
    }
}

/// The turn a bot's token acts in, when its person may change the owner's bots now and is waiting
/// on it.
pub(crate) fn acting(code: &Code, bot: &BotRow, turn: Option<&str>, o: &Owner) -> Result<Acting> {
    let Some(t) = turn.and_then(|t| turn_by_id(code.db.sql(), t).ok().flatten()) else {
        return Err(refuse("not_a_turn", format!("@{} changes bots only from one of its turns, for the person waiting on it.", bot.handle)));
    };
    let person = code.owner_name_of(&t.principal);
    let manages = t.principal == super::OPERATOR || code.person_caller(&t.principal)?.is_some_and(|p| Code::manages(&p, &o.id));
    if !manages {
        return Err(refuse("beyond_your_rights", format!("@{} acts within @{person}'s rights, and @{person} doesn't manage {}'s bots.", bot.handle, o.name)));
    }
    if !t.attended {
        return Err(refuse("beyond_your_rights", format!("@{} changes bots only while @{person} is waiting on it, not in work no one asked for just now.", bot.handle)));
    }
    let root = code.db.sql().write(|c| super::exchanges::chain_of(c, &t.id))?.0;
    Ok(Acting { bot: bot.clone(), turn: t, root })
}

/// A turn's receipts, whatever it did (a repo it made, §4.5; the person's profile, §7.9): no
/// manage check, only the turn. `None` for a turn that's gone.
pub(crate) fn turn_acting(code: &Code, bot: &BotRow, turn: &str) -> Result<Option<Acting>> {
    let Some(t) = turn_by_id(code.db.sql(), turn)? else { return Ok(None) };
    let root = code.db.sql().write(|c| super::exchanges::chain_of(c, &t.id))?.0;
    Ok(Some(Acting { bot: bot.clone(), turn: t, root }))
}

/// Inside a write: a receipt on the acting turn, and the audit row (the person and the bot).
pub(crate) fn receipt(c: &Conn<'_>, a: &Acting, kind: &str, target: &str, text: &str, undo: &Value) -> code_sql::Result<String> {
    let id = private_receipt(c, a, kind, target, text, undo)?;
    audit(c, &a.bot.owner_id, Some(target).filter(|t| t.starts_with("bot_")), &a.bot.id, kind, &json!({ "person": a.turn.principal, "turn": a.turn.id, "action": id }))?;
    Ok(id)
}

/// Inside a write: a receipt on the acting turn with no row in the owner's audit log: what a bot did
/// to its person's own profile (§7.9) is theirs, never the org's record.
pub(crate) fn private_receipt(c: &Conn<'_>, a: &Acting, kind: &str, target: &str, text: &str, undo: &Value) -> code_sql::Result<String> {
    let id = new_id("bac");
    c.execute(
        "INSERT INTO bot_actions (id, owner_id, bot_id, turn_id, seq, root_turn, principal, kind, target, text, undo, at) \
         VALUES (?, ?, ?, ?, (SELECT COUNT(*) + 1 FROM bot_actions WHERE turn_id = ?), ?, ?, ?, ?, ?, ?, ?)",
        params![id, a.bot.owner_id, a.bot.id, a.turn.id, a.turn.id, a.root, a.turn.principal, kind, target, text, undo.to_string(), now()],
    )?;
    Ok(id)
}

/// Inside a write: 429 when this ask has made [`CREATES_PER_TURN`] bots.
pub(crate) fn check_creates(c: &Conn<'_>, a: &Acting) -> Result<()> {
    let made: i64 = c.query_row("SELECT COUNT(*) FROM bot_actions WHERE root_turn = ? AND kind = 'bot.created'", [a.root.as_str()], |r| r.get(0))?;
    if made >= CREATES_PER_TURN {
        return Err(Error::Coded(429, "too_many_bots", format!("This ask has made {CREATES_PER_TURN} bots, the most one ask makes: a person can make more.")));
    }
    Ok(())
}

/// What a bot can't put in a new bot: settings that are a person's.
pub(crate) fn check_create_input(a: &Acting, b: &Value) -> Result<()> {
    for k in ["credential", "endpoint_id", "teammates", "allow", "budget", "github_signin"] {
        if b.get(k).is_some_and(|v| !v.is_null()) {
            return Err(refuse("not_yours_to_change", format!("@{} makes a bot with the owner's defaults for who pays and what it may spend: {k} is a person's to set.", a.bot.handle)));
        }
    }
    if b.get("can_lead").and_then(Value::as_bool) == Some(true) {
        return Err(refuse("not_yours_to_change", format!("@{} can't make a lead: make the bot, then ask for it to lead (a person approves that).", a.bot.handle)));
    }
    Ok(())
}

// ── approvals ──

/// A change that needs the person's yes (delete, more access, a lead): a request in the person's
/// chat with the bot, done on their yes through the same route a person uses. 202 with the request.
/// `says`: what the title leaves out of what the yes does (a routine's words, repositories' names).
/// So it's never in a session on a change or an issue, which everyone who reads its repo reads: a
/// turn there asks in the chat (`data.by_roll`: none of the chat's turns asked, none carries on).
pub(crate) fn approval(code: &Code, a: &Acting, target: &BotRow, action: &str, title: String, says: Option<String>, body: Value) -> Result<(axum::http::StatusCode, Json<Value>)> {
    let text = says.into_iter().chain([format!("@{} asks for this in your chat with it. Nothing changes unless you approve.", a.bot.handle)]).collect::<Vec<_>>().join("\n\n");
    let mut payload = payload(&a.bot, target, action, &title, &text, &body);
    let key = format!("{}{action}:{}:{}", asked_by(&a.turn.id), target.id, super::exchanges::hash_of(&body.to_string()));
    let person = a.turn.principal.as_str();
    if a.in_chat(code)? {
        return super::requests::approval(code, &a.turn.session, &a.turn.id, person, &payload, None, &key);
    }
    payload["data"]["by_roll"] = json!(true);
    let repo = super::sessions::chat_repo(code, &a.bot, person).ok().flatten().map(|r| r.id);
    let made = new_id("bss");
    code.in_write(|c, p| {
        let (session, turn) = super::sessions::card_place(c, &a.bot.id, person, repo.as_deref(), &made)?;
        super::requests::open(c, p, &session, turn.as_deref(), "approval", Some(person), &payload, None, None, &key)
    })?;
    super::requests::asked(code, &key)
}

/// What the key of every card about bots and routines a turn asked for starts with, wherever the
/// card is.
pub(crate) fn asked_by(turn: &str) -> String {
    format!("manage:{turn}:")
}

/// The payload of a card whose yes changes `target` through its route ([`approved`]): `by` asks.
pub(crate) fn payload(by: &BotRow, target: &BotRow, action: &str, title: &str, text: &str, body: &Value) -> Value {
    json!({
        "title": title,
        "body": text,
        "options": [{ "id": "approve", "label": "Approve" }, { "id": "decline", "label": "Decline" }],
        "data": { "for": "manage", "action": action, "bot": target.id, "body": body, "by": by.id, "handles": { "bot": target.handle, "by": by.handle } },
    })
}

/// After a person approved a request of [`approval`]'s: the change, through its route, as them. A
/// bot that's gone since is an error (409 `gone`): nothing changed (§5.14).
pub(crate) async fn approved(code: &Arc<Code>, caller: &Caller, data: &Value) -> Result<()> {
    let Some(bot) = data["bot"].as_str().and_then(|b| bot_by_id(code.db.sql(), b).ok().flatten()) else {
        let who = data["handles"]["bot"].as_str().unwrap_or("that bot");
        return Err(Error::Coded(409, "gone", format!("@{who} is gone: nothing changed.")));
    };
    let owner = code.owner_name_of(&bot.owner_id);
    let path = Path((owner, bot.handle.clone()));
    match data["action"].as_str() {
        Some("delete") => super::api::remove(State(code.clone()), caller.clone(), path).await.map(|_| ()),
        Some("access") => super::api::set_access(State(code.clone()), caller.clone(), path, crate::api::Body(data["body"].clone())).await.map(|_| ()),
        Some("can_lead") => super::api::edit(State(code.clone()), caller.clone(), path, crate::api::Body(data["body"].clone())).await.map(|_| ()),
        // A routine's approvals in advance, or confirming it after outside text (§5.12).
        Some(a @ ("routine.standing" | "routine.confirm")) => super::schedules::card_approved(code, caller, &bot, a, &data["body"]).await,
        _ => Ok(()),
    }
}

/// `BotRequest.manage`: what a manage approval asks for, by handles (the handles it was asked with
/// when a bot is gone), and for `can_lead` whether to lead. Never its body (an access list): the
/// request's readers need only what and whom.
pub(crate) fn manage_json(code: &Code, data: &Value) -> Value {
    if data["for"] != "manage" {
        return Value::Null;
    }
    let handle = |id: &str, kept: &Value| bot_by_id(code.db.sql(), id).ok().flatten().map(|b| b.handle).or_else(|| kept.as_str().map(str::to_string));
    json!({
        "action": data["action"],
        "bot": handle(data["bot"].as_str().unwrap_or_default(), &data["handles"]["bot"]),
        "by": handle(data["by"].as_str().unwrap_or_default(), &data["handles"]["by"]),
        // Leading or no longer: the one thing of the body a reader needs.
        "lead": (data["action"] == "can_lead").then(|| data["body"]["can_lead"] == true),
        // Why the change a yes asked for wasn't made.
        "error": data["change"]["error"],
    })
}

// ── receipts and undo ──

/// `Turn.actions`: what a turn changed, oldest first.
pub(crate) fn actions_of(code: &Code, turn: &str) -> Vec<Value> {
    code.db
        .sql()
        .query(
            "SELECT id, kind, target, text, at, undone_at, link, undo FROM bot_actions WHERE turn_id = ? ORDER BY seq",
            [turn],
            |r| {
                let kind: String = r.get(1)?;
                // A resource the platform made undoes only while it can be (super::platform::undoable).
                let undoable = UNDOABLE.contains(&kind.as_str()) && (kind != "resource.created" || super::platform::undoable(code, r.get(4)?, &parse_json(&r.get::<_, String>(7)?, json!({}))));
                Ok(json!({
                    "id": r.get::<_, String>(0)?, "undoable": undoable, "kind": kind, "target": r.get::<_, String>(2)?, "text": r.get::<_, String>(3)?,
                    "at": r.get::<_, i64>(4)?, "undone_at": r.get::<_, Option<i64>>(5)?, "link": r.get::<_, Option<String>>(6)?,
                }))
            },
        )
        .unwrap_or_default()
        .into_iter()
        .map(|mut a: Value| {
            // An imported repo's progress, live (§4.6).
            if a["kind"] == "repo.imported" {
                a["import"] = super::github::import_of(code, a["target"].as_str().unwrap_or_default());
            }
            a
        })
        .collect()
}

/// `POST /v1/code/agents/{owner}/bots/{handle}/actions/{id}/undo` (→ `BotAction`): the person the
/// turn worked for, or an admin of the owner, undoes what the bot did, exactly, in their signed-in
/// session (never a token). 409 when it can't be (`in_use`: a bot it made has worked since;
/// `undone`; `not_undoable`).
pub(crate) async fn undo(State(code): S, caller: Caller, via: crate::api::Via, Path((owner, handle, id)): Path<(String, String, String)>) -> Result<Json<Value>> {
    if caller.bot().is_some() {
        return Err(refuse("not_yours_to_change", "A bot undoes nothing: the person it worked for, or an admin, does.".into()));
    }
    let o = member_owner(&code, &caller, &owner)?;
    let bot = bot_or_404(&code, &o, &handle)?;
    let not_found = || Error::NotFound(format!("action {id}"));
    let row: (String, String, String, String, Option<i64>, String, i64) = code
        .db
        .sql()
        .query_row("SELECT kind, target, undo, principal, undone_at, turn_id, at FROM bot_actions WHERE id = ? AND bot_id = ?", params![id, bot.id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get::<_, i64>(6)?))
        })
        .optional()?
        .ok_or_else(not_found)?;
    let (kind, target, undo, principal, undone_at, turn, made_at) = row;
    let me = code.bot_actor(&caller);
    // The person's profile is theirs alone: no admin of the bot's owner undoes it (§7.9).
    let theirs = kind.starts_with("profile.");
    if me != principal && (theirs || !Code::manages(&caller, &o.id)) {
        return Err(not_found());
    }
    code.person_decides(&caller, via, "Undoing a bot's action", &format!("/dashboard/bots/{}/{}", o.name, bot.handle))?;
    if undone_at.is_some() {
        return Err(Error::Coded(409, "undone", "This was undone already.".into()));
    }
    if !UNDOABLE.contains(&kind.as_str()) {
        return Err(Error::Coded(409, "not_undoable", "This can't be undone here: change it in the bot's settings.".into()));
    }
    let undo = parse_json(&undo, json!({}));
    match kind.as_str() {
        "bot.created" => {
            let Some(made) = bot_by_id(code.db.sql(), &target)? else { return Err(Error::Coded(409, "undone", "That bot is gone already.".into())) };
            let worked: i64 = code.db.sql().query_row("SELECT COUNT(*) FROM bot_sessions WHERE bot_id = ?", [made.id.as_str()], |r| r.get(0))?;
            if worked > 0 {
                return Err(Error::Coded(409, "in_use", format!("@{} has worked since it was made: delete it from its settings if it should go.", made.handle)));
            }
            super::api::delete_bot(&code, &made, &me)?;
        }
        "self.updated" | "bot.updated" => {
            let Some(b) = bot_by_id(code.db.sql(), &target)? else { return Err(Error::Coded(409, "undone", "That bot is gone.".into())) };
            restore(&code, &b, &undo, &me)?;
        }
        "bot.paused" | "bot.resumed" => {
            let state = if kind == "bot.paused" { "active" } else { "paused" };
            code.db.sql().write(|c| -> code_sql::Result<()> {
                c.execute("UPDATE bots SET state = ?, updated_at = ? WHERE id = ?", params![state, now(), target])?;
                if state != "active" {
                    super::gateway::revoke_on(c, super::gateway::Keys::Bot(&target))?;
                }
                Ok(())
            })?;
            if state == "active" {
                code.wake_held(&o.id)?;
            } else {
                code.send_gateway_revokes(&o.id);
            }
        }
        "routine.created" | "routine.updated" | "routine.approved" => super::schedules::undo(&code, &kind, &target, &undo)?,
        // What the bot made on roll's platform (§5.14): the person's own delete, as them.
        "resource.created" => super::platform::undo(&code, &me, made_at, &undo).await?,
        "profile.saved" | "profile.forgotten" => super::profile::undo(&code, &principal, &kind, &target)?,
        _ => {}
    }
    code.db.sql().execute("UPDATE bot_actions SET undone_at = ?, undone_by = ? WHERE id = ? AND undone_at IS NULL", params![now(), me, id])?;
    if let Ok(Some(t)) = turn_by_id(code.db.sql(), &turn) {
        code.push_bot_session(&t.session);
    }
    actions_of(&code, &turn).into_iter().find(|a| a["id"] == id.as_str()).map(Json).ok_or_else(not_found)
}

/// A bot's fields as an edit left them before (`undo`'s `fields`), and its instructions'
/// earlier text as a new revision.
fn restore(code: &Code, b: &BotRow, undo: &Value, by: &str) -> Result<()> {
    let f = &undo["fields"];
    let s = |k: &str, cur: &str| f.get(k).and_then(Value::as_str).unwrap_or(cur).to_string();
    let o = |k: &str, cur: &Option<String>| match f.get(k) {
        Some(Value::String(v)) => Some(v.clone()),
        Some(Value::Null) => None,
        _ => cur.clone(),
    };
    code.db.sql().write(|c| -> code_sql::Result<()> {
        // The lead it reported to, if that one still leads.
        let reports_to = match o("reports_to", &b.reports_to) {
            Some(lead) => c.query_row("SELECT id FROM bots WHERE id = ? AND owner_id = ? AND can_lead = 1", params![lead, b.owner_id], |r| r.get::<_, String>(0)).optional()?,
            None => None,
        };
        c.execute(
            "UPDATE bots SET display_name = ?, avatar = ?, role = ?, model = ?, effort = ?, reports_to = ?, updated_at = ? WHERE id = ?",
            params![s("display_name", &b.display_name), s("avatar", &b.avatar), s("role", &b.role), o("model", &b.model), o("effort", &b.effort), reports_to, now(), b.id],
        )?;
        if let Some(text) = undo["instructions"].as_str() {
            let rev: i64 = c.query_row("SELECT COALESCE(MAX(rev), 0) FROM bot_instructions WHERE bot_id = ?", [b.id.as_str()], |r| r.get(0))?;
            c.execute("INSERT INTO bot_instructions (bot_id, rev, text, edited_by, created_at) VALUES (?, ?, ?, ?, ?)", params![b.id, rev + 1, text, by, now()])?;
        }
        audit(c, &b.owner_id, Some(&b.id), by, "undone", &json!({ "fields": f.as_object().map(|m| m.keys().cloned().collect::<Vec<_>>()) }))
    })?;
    Ok(())
}

/// The words of a receipt for an edit of `target` by `a`'s bot.
pub(crate) fn edit_text(a: &Acting, target: &BotRow, fields: &[&str]) -> String {
    let what: Vec<&str> = fields
        .iter()
        .map(|f| match *f {
            "display_name" => "name",
            "avatar" => "look",
            "role" => "description",
            "reports_to" => "lead",
            other => other,
        })
        .collect();
    let whose = if target.id == a.bot.id { "its own".to_string() } else { format!("@{}'s", target.handle) };
    format!("Changed {whose} {}", what.join(", "))
}
