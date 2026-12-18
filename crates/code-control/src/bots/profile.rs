//! A person's own profile (docs/code/bots.md §7.9): preferences their bots follow and notes kept
//! for them, the person's and no owner's. It's keyed by the person (their roll code owner,
//! `own_…`), so leaving an org leaves it as it is, and no org's admin, member, token or audit log
//! reaches it: the person reads and changes it (`/v1/code/me/profile…`), and a bot's turn reads and
//! writes it only for the person it acts for:
//!
//! - **Preferences** load into every turn the person is the principal of, unless they turned that
//!   off for bots that aren't their own (`other_bots`); nobody else's turn ever reads them.
//! - **Notes** reach a bot only in the person's own signed-in chat with it (`read_my_profile`).
//! - **Writes** from a bot happen only in that chat, from a turn that holds nothing untrusted: an
//!   outsider's words never become the person's preference. Each is a receipt on the turn the
//!   person can undo, with no row in the bot owner's audit log.
//! - **Secrets** never pass through here: `save_to_profile` with kind `secret` opens a card, and
//!   the person puts the value into roll secrets themselves, in their own project.

use super::api::{bot_or_404, member_owner};
use super::{BotCaller, BotRow, OPERATOR, parse_json};
use crate::api::{Body, Via};
use crate::db::now;
use crate::model::OwnerKind;
use crate::{Caller, Code, Error, Result, new_id};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, put};
use axum::{Json, Router};
use code_sql::{OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;

type S = State<Arc<Code>>;

pub(crate) const SCHEMA: &str = r#"
-- A person's own profile (bots.md §7.9): what their bots follow and keep for them. `person` is
-- their roll code owner; `source` `{"kind":"person"}` or `{"kind":"turn","bot":…,"turn":…}`;
-- `forgotten_at` a bot's forget, which its receipt undoes for a week.
CREATE TABLE IF NOT EXISTS person_profile (
    id TEXT PRIMARY KEY,
    person TEXT NOT NULL,
    kind TEXT NOT NULL,
    text TEXT NOT NULL,
    source TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    forgotten_at INTEGER
);
CREATE INDEX IF NOT EXISTS person_profile_person ON person_profile (person, kind, created_at);
CREATE TABLE IF NOT EXISTS person_profile_settings (
    person TEXT PRIMARY KEY,
    other_bots INTEGER NOT NULL DEFAULT 1,
    updated_at INTEGER NOT NULL
);
"#;

/// The most one entry holds.
pub(crate) const TEXT_MAX: usize = 2 << 10;
/// The most entries a person keeps.
pub(crate) const ENTRIES: i64 = 200;
/// The most of a person's preferences a turn loads.
pub(crate) const LOAD_MAX: usize = 8 << 10;
/// How long a bot's forget can be undone.
const FORGOTTEN_KEPT_S: i64 = 7 * 86_400;
/// The tools whose calls by a bot's turn aren't in the bot owner's audit log (`mcp.call`): they
/// write only the turn's own person's profile. `read_my_profile` is logged, by name.
pub(crate) const UNAUDITED_TOOLS: [&str; 2] = ["save_to_profile", "forget_from_profile"];
/// Where the person reads and changes their profile.
const PAGE: &str = "/dashboard/settings/profile";

pub(crate) fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/me/profile", get(show).post(add))
        .route("/v1/code/me/profile/settings", put(settings))
        .route("/v1/code/me/profile/{id}", patch(edit).delete(remove))
        .route("/v1/code/agents/{owner}/bots/{handle}/profile", get(bot_read).post(bot_save))
        .route("/v1/code/agents/{owner}/bots/{handle}/profile/{id}", axum::routing::delete(bot_forget))
}

// ── storage ──

const COLS: &str = "id, kind, text, source, created_at, updated_at";

fn entry_json(code: &Code, r: &code_sql::Row<'_>) -> code_sql::Result<Value> {
    let source = parse_json(&r.get::<_, String>(3)?, json!({}));
    let source = match source["kind"].as_str() {
        Some("turn") => {
            let bot = source["bot"].as_str().and_then(|b| super::bot_by_id(code.db.sql(), b).ok().flatten()).map(|b| format!("{}/{}", code.owner_name_of(&b.owner_id), b.handle));
            json!({ "kind": "bot", "bot": bot, "turn": source["turn"] })
        }
        _ => json!({ "kind": "person" }),
    };
    Ok(json!({
        "id": r.get::<_, String>(0)?, "kind": r.get::<_, String>(1)?, "text": r.get::<_, String>(2)?, "source": source,
        "created_at": r.get::<_, i64>(4)?, "updated_at": r.get::<_, i64>(5)?,
    }))
}

/// A person's entries of `kind`, newest first, without forgotten ones.
fn list(code: &Code, person: &str, kind: &str) -> Result<Vec<Value>> {
    Ok(code.db.sql().query(
        &format!("SELECT {COLS} FROM person_profile WHERE person = ? AND kind = ? AND forgotten_at IS NULL ORDER BY created_at DESC, id DESC LIMIT ?"),
        params![person, kind, ENTRIES],
        |r| entry_json(code, r),
    )?)
}

fn entry(code: &Code, person: &str, id: &str) -> Result<Value> {
    code.db
        .sql()
        .query_row(&format!("SELECT {COLS} FROM person_profile WHERE person = ? AND id = ? AND forgotten_at IS NULL"), params![person, id], |r| entry_json(code, r))
        .optional()?
        .ok_or_else(|| Error::NotFound(format!("profile entry {id}")))
}

/// Whether bots that aren't the person's own read their preferences in their turns (default on).
pub(crate) fn other_bots(code: &Code, person: &str) -> bool {
    code.db.sql().query_row("SELECT other_bots FROM person_profile_settings WHERE person = ?", [person], |r| r.get::<_, i64>(0)).optional().ok().flatten().is_none_or(|v| v != 0)
}

/// Whether `bot`'s turn for `person` reads their preferences: their own bot always, any other
/// while they let it.
pub(crate) fn reads_preferences(code: &Code, bot: &BotRow, person: &str) -> bool {
    person != OPERATOR && (bot.owner_user.as_deref() == Some(person) || other_bots(code, person))
}

fn body_kind(b: &Value, allowed: &[&str]) -> Result<String> {
    b.get("kind").and_then(Value::as_str).filter(|k| allowed.contains(k)).map(str::to_string).ok_or_else(|| Error::Invalid(format!("kind is one of {}", allowed.join(", "))))
}

fn body_text(b: &Value) -> Result<String> {
    let text = b.get("text").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).ok_or_else(|| Error::Invalid("text is required".into()))?;
    if text.len() > TEXT_MAX {
        return Err(Error::Coded(413, "too_large", format!("A profile entry is at most {} KiB.", TEXT_MAX >> 10)));
    }
    Ok(text.to_string())
}

/// Inside a write: a new entry, once forgotten ones past their week are gone and the person has
/// room (429 `profile_full`).
fn insert(c: &code_sql::Conn<'_>, id: &str, person: &str, kind: &str, text: &str, source: &Value) -> Result<()> {
    let t = now();
    c.execute("DELETE FROM person_profile WHERE person = ? AND forgotten_at IS NOT NULL AND forgotten_at < ?", params![person, t - FORGOTTEN_KEPT_S])?;
    let n: i64 = c.query_row("SELECT COUNT(*) FROM person_profile WHERE person = ?", [person], |r| r.get(0))?;
    if n >= ENTRIES {
        return Err(Error::Coded(429, "profile_full", format!("A profile keeps at most {ENTRIES} entries: forget some first ({PAGE}).")));
    }
    c.execute(
        "INSERT INTO person_profile (id, person, kind, text, source, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
        params![id, person, kind, text, source.to_string(), t, t],
    )?;
    Ok(())
}

// ── the person's own routes ──

/// The person behind a caller: their own credential (session, or a token of theirs that isn't a
/// bot's or an agent's). The operator has no profile; anyone else is refused.
fn person(code: &Code, caller: &Caller) -> Result<String> {
    match caller {
        Caller::Anonymous => Err(Error::Unauthorized),
        Caller::Owner { id, bot: None, .. } if caller.agent().is_none() && code.db.owner_by_id(id)?.is_some_and(|o| o.kind == OwnerKind::User) => Ok(id.clone()),
        Caller::Admin => Err(Error::NotFound("the operator's profile: only a person has one".into())),
        _ => Err(Error::Forbidden("A profile is a person's own: sign in as them.".into())),
    }
}

fn profile_json(code: &Code, person: &str) -> Result<Value> {
    Ok(json!({ "preferences": list(code, person, "preference")?, "notes": list(code, person, "note")?, "other_bots": other_bots(code, person) }))
}

/// The person's whole profile, live, on their own owner's agents stream only (nobody else reads
/// it), after a change that's already written: a missed one is read again with
/// `GET /v1/code/me/profile` when the stream reconnects.
pub(crate) fn push(code: &Code, person: &str) {
    if let Ok(p) = profile_json(code, person) {
        let _ = code.agents.hub(person).events.send(Arc::new(agent_proto::StreamEvent::Profile { profile: Box::new(p) }));
    }
}

/// `GET /v1/code/me/profile` (→ `Profile`).
async fn show(State(code): S, caller: Caller) -> Result<Json<Value>> {
    let p = person(&code, &caller)?;
    Ok(Json(profile_json(&code, &p)?))
}

/// `POST /v1/code/me/profile` (`{kind, text}` → `ProfileEntry`): the person, in their session.
async fn add(State(code): S, caller: Caller, via: Via, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let p = person(&code, &caller)?;
    code.person_decides(&caller, via, "Writing your profile", PAGE)?;
    let kind = body_kind(&b, &["preference", "note"])?;
    let text = body_text(&b)?;
    let id = new_id("ppf");
    code.db.sql().write(|c| insert(c, &id, &p, &kind, &text, &json!({ "kind": "person" })))?;
    push(&code, &p);
    Ok((StatusCode::CREATED, Json(entry(&code, &p, &id)?)))
}

/// `PATCH /v1/code/me/profile/{id}` (`{text}` → `ProfileEntry`): the person, in their session.
async fn edit(State(code): S, caller: Caller, via: Via, Path(id): Path<String>, Body(b): Body) -> Result<Json<Value>> {
    let p = person(&code, &caller)?;
    code.person_decides(&caller, via, "Writing your profile", PAGE)?;
    let text = body_text(&b)?;
    let n = code.db.sql().execute(
        "UPDATE person_profile SET text = ?, source = ?, updated_at = ? WHERE person = ? AND id = ? AND forgotten_at IS NULL",
        params![text, json!({ "kind": "person" }).to_string(), now(), p, id],
    )?;
    if n == 0 {
        return Err(Error::NotFound(format!("profile entry {id}")));
    }
    push(&code, &p);
    Ok(Json(entry(&code, &p, &id)?))
}

/// `DELETE /v1/code/me/profile/{id}` (→ 204): the person, any credential of theirs (forgetting
/// can't poison anything).
async fn remove(State(code): S, caller: Caller, Path(id): Path<String>) -> Result<StatusCode> {
    let p = person(&code, &caller)?;
    let n = code.db.sql().execute("DELETE FROM person_profile WHERE person = ? AND id = ?", params![p, id])?;
    if n == 0 {
        return Err(Error::NotFound(format!("profile entry {id}")));
    }
    push(&code, &p);
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /v1/code/me/profile/settings` (`{other_bots}` → `Profile`): the person, in their session.
async fn settings(State(code): S, caller: Caller, via: Via, Body(b): Body) -> Result<Json<Value>> {
    let p = person(&code, &caller)?;
    code.person_decides(&caller, via, "Changing who reads your preferences", PAGE)?;
    let on = b.get("other_bots").and_then(Value::as_bool).ok_or_else(|| Error::Invalid("other_bots is true or false".into()))?;
    code.db.sql().execute(
        "INSERT INTO person_profile_settings (person, other_bots, updated_at) VALUES (?, ?, ?) ON CONFLICT (person) DO UPDATE SET other_bots = excluded.other_bots, updated_at = excluded.updated_at",
        params![p, on as i64, now()],
    )?;
    push(&code, &p);
    Ok(Json(profile_json(&code, &p)?))
}

// ── a bot's turn, for its person ──

/// The bot's own turn token, and the person it acts for. Anyone else (the bot's admins, another
/// bot, the person's own token): 403 naming the person's own route.
fn turn_person<'a>(code: &Code, caller: &'a Caller, owner: &str, handle: &str) -> Result<(&'a BotCaller, String)> {
    let o = member_owner(code, caller, owner)?;
    let bot = bot_or_404(code, &o, handle)?;
    let me = caller.bot().filter(|me| me.bot.id == bot.id && me.turn.is_some()).ok_or_else(|| {
        Error::Coded(403, "not_a_turn", format!("Only @{handle}'s own turn reaches the profile of the person it works for. Your own profile is /v1/code/me/profile."))
    })?;
    match me.principal.as_deref() {
        Some(p) if p != OPERATOR => Ok((me, p.to_string())),
        _ => Err(Error::NotFound("a profile: this turn works for no person".into())),
    }
}

/// Writes only in the person's own signed-in chat, from a turn that read nothing untrusted.
fn may_write(code: &Code, me: &BotCaller, person: &str) -> Result<()> {
    let name = code.owner_name_of(person);
    if me.chat.is_none() {
        return Err(Error::Coded(403, "not_your_chat", format!("@{} writes @{name}'s profile only in @{name}'s own chat with it: ask them to tell you there.", me.bot.handle)));
    }
    let turn = me.turn.as_deref().unwrap_or_default();
    let untrusted: Option<i64> = code.db.sql().query_row("SELECT untrusted FROM bot_turns WHERE id = ?", [turn], |r| r.get(0)).optional()?.flatten();
    if untrusted.is_none_or(|u| u != 0) {
        return Err(Error::Coded(
            403,
            "untrusted_turn",
            format!("This turn read words from outside, so it doesn't write @{name}'s profile: they can add it themselves on {PAGE}."),
        ));
    }
    Ok(())
}

/// `GET …/bots/{handle}/profile` (→ `BotProfileRead`): the turn's person's preferences (when the
/// bot reads them), and in their own chat their notes too.
async fn bot_read(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>) -> Result<Json<Value>> {
    let (me, p) = turn_person(&code, &caller, &owner, &handle)?;
    let reads = reads_preferences(&code, &me.bot, &p);
    Ok(Json(json!({
        "person": code.owner_name_of(&p),
        "preferences": if reads { list(&code, &p, "preference")? } else { vec![] },
        "preferences_off": !reads,
        "notes": if me.chat.is_some() { Value::from(list(&code, &p, "note")?) } else { Value::Null },
    })))
}

/// `POST …/bots/{handle}/profile` (`{kind, text}` or `{kind: "secret", name}` → `ProfileSaved`):
/// a preference or note saved for the person (201, `status: "saved"`, a receipt with Undo), or for a
/// secret a card asking them for its value (202, `status: "waiting_on_person"`).
async fn bot_save(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let (me, p) = turn_person(&code, &caller, &owner, &handle)?;
    may_write(&code, me, &p)?;
    let kind = body_kind(&b, &["preference", "note", "secret"])?;
    let turn = me.turn.clone().unwrap_or_default();
    if kind == "secret" {
        return secret_card(&code, me, &p, &turn, &b);
    }
    let text = body_text(&b)?;
    let id = new_id("ppf");
    let acting = super::manage::turn_acting(&code, &me.bot, &turn)?.ok_or_else(|| Error::Forbidden("This token's turn is gone.".into()))?;
    let action = code.db.sql().write(|c| -> Result<String> {
        insert(c, &id, &p, &kind, &text, &json!({ "kind": "turn", "bot": me.bot.id, "turn": turn }))?;
        Ok(super::manage::private_receipt(c, &acting, "profile.saved", &id, &format!("Saved a {kind} to your profile"), &json!({}))?)
    })?;
    code.push_bot_session(&acting.turn.session);
    push(&code, &p);
    Ok((StatusCode::CREATED, Json(json!({ "status": "saved", "entry": entry(&code, &p, &id)?, "action": action }))))
}

/// A key's name: as roll secrets takes it.
fn secret_name(b: &Value) -> Result<String> {
    let name = b.get("name").and_then(Value::as_str).unwrap_or_default();
    let ok = (1..=256).contains(&name.len()) && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !ok {
        return Err(Error::Invalid("name is the secret's key: letters, digits and _, not starting with a digit (and never its value)".into()));
    }
    if b.get("text").is_some() || b.get("value").is_some() {
        return Err(Error::Invalid("A secret's value never goes through a bot: send only its name, and the person pastes the value in the card.".into()));
    }
    Ok(name.to_string())
}

/// The card for a secret: the person puts its value into their own roll secrets project, in their
/// session; roll code never sees it. Options `saved` (the dashboard answers it once roll secrets
/// took the value) and `decline`.
fn secret_card(code: &Code, me: &BotCaller, person: &str, turn: &str, b: &Value) -> Result<(StatusCode, Json<Value>)> {
    let name = secret_name(b)?;
    let session: String = code.db.sql().query_row("SELECT session_id FROM bot_turns WHERE id = ?", [turn], |r| r.get(0))?;
    let payload = json!({
        "title": format!("Save {name} to your own secrets"),
        "body": format!("@{} asks to keep {name} in your profile. Its value goes straight into your own roll secrets project, never to @{} or {}.", me.bot.handle, me.bot.handle, code.owner_name_of(&me.bot.owner_id)),
        "options": [{ "id": "saved", "label": "Save", "primary": true }, { "id": "decline", "label": "Don't save" }],
        "data": { "for": "profile_secret", "name": name, "by": me.bot.id },
    });
    let key = format!("profile_secret:{turn}:{name}");
    let (status, Json(mut v)) = super::requests::approval(code, &session, turn, person, &payload, None, &key)?;
    v["status"] = json!("waiting_on_person");
    Ok((status, Json(v)))
}

/// `BotRequest.profile_secret`: the key a profile-secret card asks for.
pub(crate) fn secret_json(data: &Value) -> Value {
    if data["for"] != "profile_secret" {
        return Value::Null;
    }
    json!({ "name": data["name"] })
}

/// `DELETE …/bots/{handle}/profile/{id}` (→ `{status: "forgotten", action}`): in the person's own
/// chat, an entry forgotten, a receipt they can undo for a week.
async fn bot_forget(State(code): S, caller: Caller, Path((owner, handle, id)): Path<(String, String, String)>) -> Result<Json<Value>> {
    let (me, p) = turn_person(&code, &caller, &owner, &handle)?;
    may_write(&code, me, &p)?;
    let turn = me.turn.clone().unwrap_or_default();
    let kind: String = code
        .db
        .sql()
        .query_row("SELECT kind FROM person_profile WHERE person = ? AND id = ? AND forgotten_at IS NULL", params![p, id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| Error::NotFound(format!("profile entry {id}")))?;
    let acting = super::manage::turn_acting(&code, &me.bot, &turn)?.ok_or_else(|| Error::Forbidden("This token's turn is gone.".into()))?;
    let action = code.db.sql().write(|c| -> Result<String> {
        c.execute("UPDATE person_profile SET forgotten_at = ? WHERE person = ? AND id = ?", params![now(), p, id])?;
        Ok(super::manage::private_receipt(c, &acting, "profile.forgotten", &id, &format!("Forgot a {kind} from your profile"), &json!({}))?)
    })?;
    code.push_bot_session(&acting.turn.session);
    push(&code, &p);
    Ok(Json(json!({ "status": "forgotten", "action": action })))
}

/// Undoing a bot's receipt on the person's profile (`manage::undo`, the person only): a save goes,
/// a forget comes back while it's kept.
pub(crate) fn undo(code: &Code, person: &str, kind: &str, id: &str) -> Result<()> {
    let n = match kind {
        "profile.saved" => code.db.sql().execute("DELETE FROM person_profile WHERE person = ? AND id = ?", params![person, id])?,
        _ => code.db.sql().execute("UPDATE person_profile SET forgotten_at = NULL WHERE person = ? AND id = ?", params![person, id])?,
    };
    if n == 0 {
        return Err(Error::Coded(409, "undone", "That entry is gone from the profile already.".into()));
    }
    push(code, person);
    Ok(())
}

/// The prompt's part (§7.9): the person's preferences when this bot reads them (newest first, at
/// most [`LOAD_MAX`]), and how to reach their profile. The count loaded, for `loaded.preferences`.
pub(crate) fn prompt_part(code: &Code, rights: &BotCaller, owner: &str) -> Result<(Vec<String>, usize)> {
    let Some(p) = rights.principal.as_deref().filter(|p| *p != OPERATOR) else { return Ok((vec![], 0)) };
    let name = format!("@{}", code.owner_name_of(p));
    let mut parts = Vec::new();
    let mut n = 0;
    if reads_preferences(code, &rights.bot, p) {
        let mut left = LOAD_MAX;
        let mut lines = Vec::new();
        for e in list(code, p, "preference")? {
            let text = e["text"].as_str().unwrap_or_default();
            if text.len() > left {
                break;
            }
            left -= text.len();
            lines.push(format!("- {}", text.replace('\n', "\n  ")));
        }
        n = lines.len();
        if !lines.is_empty() {
            parts.push(format!("## {name}'s preferences (from their own profile: follow them wherever they fit the work)\n\n{}", lines.join("\n")));
        }
    }
    let handle = &rights.bot.handle;
    parts.push(match rights.chat.is_some() {
        true => format!(
            "## {name}'s profile\n\n{name} keeps a profile of their own, whatever org they work in: it's theirs, not {owner}'s. When they ask you to remember a \
             preference (\"I prefer pnpm\") or keep a note for them, call `save_to_profile` on the `roll` MCP server with owner \"{owner}\", bot \"{handle}\", kind \
             \"preference\" or \"note\" and the text; `read_my_profile` reads it and `forget_from_profile` forgets an entry. For a key, a token or a password, call \
             `save_to_profile` with kind \"secret\" and only its name: roll asks {name} for the value in a card. Never put a secret's value in a tool call, a note, \
             a comment or your report. A note about this repo or {owner}'s work belongs in `remember`, not in {name}'s profile."
        ),
        false => format!("## {name}'s profile\n\nTo keep something in {name}'s own profile, ask them to tell you in their own chat with you."),
    });
    Ok((parts, n))
}
