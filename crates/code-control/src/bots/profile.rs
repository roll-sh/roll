//! A person's own profile (docs/code/bots.md §7.9): preferences their bots follow and notes kept
//! for them, the person's and no owner's. It's keyed by the person (their roll code owner,
//! `own_…`), so leaving an org leaves it as it is, and no org's admin, member, token or audit log
//! reaches it: the person reads and changes it (`/v1/code/me/profile…`), and a bot's turn reads and
//! writes it only for the person it acts for, only in that person's own chat with it:
//!
//! - **Preferences** load into the person's own chats with their bots, and with other bots (an
//!   org's) while they let them (`other_bots`); never into a mention, a routine, a goal, any other
//!   person's turn or another person's personal bot: those runs are mirrored where others read.
//! - **Notes** reach a bot only there too, when it asks (`read_my_profile`), and only a bot that
//!   reads their preferences: `other_bots` is one consent for both.
//! - **A bot's write is pending** until the person confirms it in their session (its card, or
//!   `…/confirm`): a pending entry never loads. A bot writes only from a turn that read nothing
//!   untrusted, by its row or its token's live flow-guard mark (a note from one that did goes to its
//!   card, which says so); after a turn read private data (its
//!   live `private` mark) the card says it may carry an org's code out, and an org's bot keeps no
//!   note then (`org_private`). Each write is a receipt on the turn the person can undo, with no row
//!   in the bot owner's audit log.
//! - **Forgetting** (the person's `DELETE`, a bot's forget) keeps the entry a week, restorable
//!   (`…/restore`, a receipt's Undo); then it's gone.
//! - **Facts** about their setup (their repos and which is which, what a bot made for them, their
//!   stack and conventions, the org they work in) are kept by their own bot as it learns them, with
//!   no card: short ([`FACT_MAX`]), never a secret's shape, never from a turn holding outside text,
//!   at most [`FACTS`] (the one learned longest ago goes first). Every turn of their own bot working
//!   for them reads them, in their own space and in an org, when its run is theirs alone in the
//!   mirror and its prompt holds no outside text ([`loads_facts`]); an org's bot, another person's
//!   turn and an untrusted turn never do. Start fresh in a chat leaves them; the person edits,
//!   forgets, or forgets all of them on their profile page.
//! - **Secrets** never pass through here: `save_to_profile` with kind `secret` opens a card naming
//!   the person's own roll secrets project ([`crate::ProfileSecrets`]: made on first use, kept by
//!   id, never one with other members), and the card is `saved` only once the key is there.

use super::api::{bot_or_404, member_owner};
use super::{BotCaller, BotRow, OPERATOR, parse_json};
use crate::api::{Body, Via};
use crate::db::now;
use crate::model::OwnerKind;
use crate::{Caller, Code, Error, Result, new_id};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, patch, post, put};
use axum::{Json, Router};
use code_sql::{OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;

type S = State<Arc<Code>>;

pub(crate) const SCHEMA: &str = r#"
-- A person's own profile (bots.md §7.9): what their bots follow and keep for them. `person` is
-- their roll code owner; `source` `{"kind":"person"}` or `{"kind":"turn","bot":…,"turn":…}`;
-- `pending` a bot's write the person hasn't confirmed (never loaded); `forgotten_at` a forget (the
-- person's or a bot's), undone for a week (`…/restore`, a bot's receipt), then deleted;
-- `learned_seq` a fact's place in the order its person's bots learned it (newest highest).
CREATE TABLE IF NOT EXISTS person_profile (
    id TEXT PRIMARY KEY,
    person TEXT NOT NULL,
    kind TEXT NOT NULL,
    text TEXT NOT NULL,
    source TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    forgotten_at INTEGER,
    pending INTEGER NOT NULL DEFAULT 0,
    confirmed_at INTEGER,
    learned_seq INTEGER
);
CREATE INDEX IF NOT EXISTS person_profile_person ON person_profile (person, kind, created_at);
-- `secrets_project`: the roll secrets project of their profile's secrets, by id (never by name);
-- `secrets_claim`, `secrets_claim_at`: who's making it now, so two first cards make one.
CREATE TABLE IF NOT EXISTS person_profile_settings (
    person TEXT PRIMARY KEY,
    other_bots INTEGER NOT NULL DEFAULT 1,
    secrets_project TEXT,
    secrets_claim TEXT,
    secrets_claim_at INTEGER,
    updated_at INTEGER NOT NULL
);
"#;

/// The most one entry holds.
pub(crate) const TEXT_MAX: usize = 2 << 10;
/// The most entries a person keeps.
pub(crate) const ENTRIES: i64 = 200;
/// The most of a person's preferences a turn loads.
pub(crate) const LOAD_MAX: usize = 8 << 10;
/// The most bot-written entries a person has waiting for their yes (429 `too_many_pending`).
pub(crate) const PENDING_MAX: i64 = 20;
/// The most open profile cards (confirm and secret) a person has (429 `too_many_cards`).
pub(crate) const CARDS_MAX: i64 = 10;
/// The most one learned fact holds: a line about the person's setup, not a note.
pub(crate) const FACT_MAX: usize = 280;
/// The most facts a person's bots keep for them: past it, the one learned longest ago goes.
pub(crate) const FACTS: i64 = 40;
/// How long a claim to make a person's profile project holds before another call may take it.
const CLAIM_S: i64 = 60;
/// The longest secret's name a bot may ask for.
pub(crate) const SECRET_NAME_MAX: usize = 64;
/// The environment of the person's profile project that holds their profile's secrets.
pub(crate) const SECRETS_ENV: &str = "profile";
/// How long a forget (the person's or a bot's) can be undone.
const FORGOTTEN_KEPT_S: i64 = 7 * 86_400;
/// The tools whose successful calls by a bot's turn aren't in the bot owner's audit log
/// (`mcp.call`): they write only the turn's own person's profile. A refused one is logged, by name;
/// `read_my_profile` is logged too.
pub(crate) const UNAUDITED_TOOLS: [&str; 2] = ["save_to_profile", "forget_from_profile"];
/// Where the person reads and changes their profile.
const PAGE: &str = "/dashboard/settings/profile";

pub(crate) fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/me/profile", get(show).post(add).delete(forget_all))
        .route("/v1/code/me/profile/settings", put(settings))
        .route("/v1/code/me/profile/{id}", patch(edit).delete(remove))
        .route("/v1/code/me/profile/{id}/confirm", post(confirm))
        .route("/v1/code/me/profile/{id}/restore", post(restore))
        .route("/v1/code/agents/{owner}/bots/{handle}/profile", get(bot_read).post(bot_save))
        .route("/v1/code/agents/{owner}/bots/{handle}/profile/{id}", axum::routing::delete(bot_forget))
}

// ── storage ──

const COLS: &str = "id, kind, text, source, created_at, updated_at, pending";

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
        "created_at": r.get::<_, i64>(4)?, "updated_at": r.get::<_, i64>(5)?, "pending": r.get::<_, i64>(6)? != 0,
    }))
}

/// A person's entries of `kind`, newest first, without forgotten ones; pending ones only for the
/// person's own view.
fn list(code: &Code, person: &str, kind: &str, pending: bool) -> Result<Vec<Value>> {
    Ok(code.db.sql().query(
        &format!("SELECT {COLS} FROM person_profile WHERE person = ? AND kind = ? AND forgotten_at IS NULL AND (? = 1 OR pending = 0) ORDER BY COALESCE(learned_seq, 0) DESC, created_at DESC, id DESC LIMIT ?"),
        params![person, kind, pending as i64, ENTRIES],
        |r| entry_json(code, r),
    )?)
}

/// The facts a bot's turn reads of its person ([`loads_facts`]). While full access is on, none that a
/// turn learned while it held outside text, nor before full access last went on (what a turn read
/// then wasn't all kept: `bots::lower::ENABLED`'s time, moved on when it goes on again): a turn
/// that may run without asking never takes a stranger's words through a fact.
fn facts_read(code: &Code, person: &str) -> Result<Vec<Value>> {
    let all = list(code, person, "fact", false)?;
    if !code.full_access_enabled() {
        return Ok(all);
    }
    let sql = code.db.sql();
    let since: i64 = sql.query_row("SELECT at FROM code_migrations WHERE name = ?", [super::lower::ENABLED], |r| r.get(0)).optional()?.unwrap_or(i64::MAX);
    let mut kept = Vec::new();
    for e in all {
        let trusted = match e["source"]["turn"].as_str() {
            // The person's own.
            None if e["source"]["kind"] == "person" => true,
            None => false,
            Some(turn) => {
                let clean = sql.query_row("SELECT COALESCE(untrusted, 0) = 0 FROM bot_turns WHERE id = ?", [turn], |r| r.get::<_, bool>(0)).optional()?.unwrap_or(false);
                // `updated_at` is in seconds: one learned in the second it went on counts.
                clean && e["updated_at"].as_i64().is_some_and(|at| at >= since / 1000)
            }
        };
        if trusted {
            kept.push(e);
        }
    }
    Ok(kept)
}

/// A person's entries forgotten in the last week (theirs or a bot's), newest forget first, each with
/// its `forgotten_at`: what `…/restore` brings back.
fn forgotten(code: &Code, person: &str) -> Result<Vec<Value>> {
    Ok(code.db.sql().query(
        &format!("SELECT {COLS}, forgotten_at FROM person_profile WHERE person = ? AND forgotten_at >= ? ORDER BY forgotten_at DESC, id DESC LIMIT ?"),
        params![person, now() - FORGOTTEN_KEPT_S, ENTRIES],
        |r| {
            let mut e = entry_json(code, r)?;
            e["forgotten_at"] = json!(r.get::<_, i64>(7)?);
            Ok(e)
        },
    )?)
}

/// A forgotten entry back (the person's restore, a bot's forget undone), while its week lasts.
fn unforget(code: &Code, person: &str, id: &str) -> Result<usize> {
    Ok(code.db.sql().execute(
        "UPDATE person_profile SET forgotten_at = NULL WHERE person = ? AND id = ? AND forgotten_at >= ?",
        params![person, id, now() - FORGOTTEN_KEPT_S],
    )?)
}

fn entry(code: &Code, person: &str, id: &str) -> Result<Value> {
    code.db
        .sql()
        .query_row(&format!("SELECT {COLS} FROM person_profile WHERE person = ? AND id = ? AND forgotten_at IS NULL"), params![person, id], |r| entry_json(code, r))
        .optional()?
        .ok_or_else(|| Error::NotFound(format!("profile entry {id}")))
}

/// Whether bots that aren't the person's own read their preferences and notes in their chats
/// (default on).
pub(crate) fn other_bots(code: &Code, person: &str) -> bool {
    // (Whether they turned it off can't be told: then no.)
    code.db.sql().query_row("SELECT other_bots FROM person_profile_settings WHERE person = ?", [person], |r| r.get::<_, i64>(0)).optional().is_ok_and(|v| v.is_none_or(|v| v != 0))
}

fn secrets_project(code: &Code, person: &str) -> Option<String> {
    code.db.sql().query_row("SELECT secrets_project FROM person_profile_settings WHERE person = ?", [person], |r| r.get::<_, Option<String>>(0)).optional().ok().flatten().flatten()
}

/// Whether `bot`'s turn for `person` reads their profile (preferences and notes alike): only in
/// their own chat with it (`in_chat`: its run is theirs alone in the agents mirror), from their own
/// bot always, from an org's bot while they let it (`other_bots`: consent to send it to that bot's
/// model and credential), and never from another person's personal bot.
pub(crate) fn reads_profile(code: &Code, bot: &BotRow, person: &str, in_chat: bool) -> bool {
    let theirs = bot.owner_user.as_deref() == Some(person);
    in_chat && person != OPERATOR && (theirs || (!bot.personal() && other_bots(code, person)))
}

/// Whether `bot` is `person`'s own, working for them: the only bot that learns and reads their facts.
fn own_bot(bot: &BotRow, person: &str) -> bool {
    person != OPERATOR && bot.owner_user.as_deref() == Some(person)
}

/// Whether a turn of `bot` for `person` reads their facts: their own bot, in a run that's theirs alone
/// in the agents mirror (their chat, or a bot that isn't public: `turn.rs`'s `private_to`), with no
/// outside text (`untrusted`: what its prompt carried, or its token read since).
pub(crate) fn loads_facts(bot: &BotRow, person: &str, in_chat: bool, untrusted: bool) -> bool {
    own_bot(bot, person) && (in_chat || bot.visibility != "public") && !untrusted
}

/// Whether a fact's text has a secret's shape: a roll credential, a well-known key's prefix, a
/// private key, or one long unbroken run of letters and digits. A secret goes to a card, never here.
fn looks_secret(text: &str) -> bool {
    const PREFIXES: [&str; 11] = ["sk-", "sk_live_", "ghp_", "gho_", "ghs_", "github_pat_", "glpat-", "xoxb-", "xoxp-", "AKIA", "AIza"];
    text.contains("-----BEGIN")
        || text.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '_' | '-'))).any(|w| {
            roll_auth::credentials::SECRET_PREFIXES.iter().chain(PREFIXES.iter()).any(|p| w.starts_with(p) && w.len() > p.len() + 8)
                || (w.len() >= 32 && w.chars().any(|c| c.is_ascii_digit()) && w.chars().any(|c| c.is_ascii_alphabetic()))
        })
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

/// A person's forgotten entries past their week, gone for good: on each of their profile's writes and
/// forgets (unseen and unrestorable before that: [`forgotten`], [`unforget`]).
fn purge(c: &code_sql::Conn<'_>, person: &str) -> code_sql::Result<()> {
    c.execute("DELETE FROM person_profile WHERE person = ? AND forgotten_at IS NOT NULL AND forgotten_at < ?", params![person, now() - FORGOTTEN_KEPT_S])?;
    Ok(())
}

/// Inside a write: a new entry, once forgotten ones past their week are gone and the person has
/// room: their own entries count toward [`ENTRIES`] (429 `profile_full`), a bot's pending ones
/// toward [`PENDING_MAX`] apart (429 `too_many_pending`), so a bot never crowds out the person.
fn insert(c: &code_sql::Conn<'_>, id: &str, person: &str, kind: &str, text: &str, source: &Value, pending: bool) -> Result<()> {
    let t = now();
    purge(c, person)?;
    let n: i64 = c.query_row("SELECT COUNT(*) FROM person_profile WHERE person = ? AND pending = ? AND kind <> 'fact'", params![person, pending as i64], |r| r.get(0))?;
    if pending && n >= PENDING_MAX {
        return Err(Error::Coded(429, "too_many_pending", format!("The profile has {PENDING_MAX} entries waiting for its person's yes: they answer those first ({PAGE}).")));
    }
    if !pending && n >= ENTRIES {
        return Err(Error::Coded(429, "profile_full", format!("A profile keeps at most {ENTRIES} entries: forget some first ({PAGE}).")));
    }
    c.execute(
        "INSERT INTO person_profile (id, person, kind, text, source, created_at, updated_at, pending, confirmed_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![id, person, kind, text, source.to_string(), t, t, pending as i64, (!pending).then_some(t)],
    )?;
    Ok(())
}

/// The key of an entry's confirmation card.
fn confirm_key(id: &str) -> String {
    format!("profile_confirm:{id}")
}

/// 429 `too_many_cards` when the person already has [`CARDS_MAX`] profile cards open.
fn room_for_card(code: &Code, person: &str) -> Result<()> {
    let open: i64 = code.db.sql().query_row(
        "SELECT COUNT(*) FROM bot_requests WHERE for_user = ? AND state = 'open' AND (key LIKE 'profile_confirm:%' OR key LIKE 'profile_secret:%' OR key LIKE 'profile_connect:%')",
        [person],
        |r| r.get(0),
    )?;
    if open >= CARDS_MAX {
        return Err(Error::Coded(429, "too_many_cards", format!("Your person has {CARDS_MAX} profile cards waiting: they answer those first.")));
    }
    Ok(())
}

/// An entry's open confirmation card withdrawn (it was confirmed elsewhere, deleted or undone).
fn withdraw_card(code: &Code, id: &str) {
    let session: Option<String> =
        code.db.sql().query_row("SELECT session_id FROM bot_requests WHERE key = ? AND state = 'open'", [confirm_key(id)], |r| r.get(0)).optional().ok().flatten();
    if let Some(s) = session {
        let _ = code.db.sql().execute("UPDATE bot_requests SET state = 'withdrawn' WHERE key = ? AND state = 'open'", [confirm_key(id)]);
        code.push_bot_session(&s);
    }
}

// ── the person's own routes ──

/// The person behind a caller: their own credential (session, or a token of theirs that isn't a
/// bot's or an agent's). The operator has no profile; anyone else is refused.
fn person(code: &Code, caller: &Caller) -> Result<String> {
    match caller {
        Caller::Anonymous => Err(Error::Unauthorized),
        Caller::Owner { id, bot: None, .. } if caller.agent().is_none() && code.db.owner_by_id(id)?.is_some_and(|o| o.kind == OwnerKind::User) => Ok(id.clone()),
        // A signed-in admin is their own person here (`bots::acting_person`); the operator isn't.
        Caller::Admin => super::acting_person(caller).filter(|p| p != super::OPERATOR).ok_or_else(|| Error::NotFound("the operator's profile: only a person has one".into())),
        _ => Err(Error::Forbidden("A profile is a person's own: sign in as them.".into())),
    }
}

fn profile_json(code: &Code, person: &str) -> Result<Value> {
    Ok(json!({
        "preferences": list(code, person, "preference", true)?, "notes": list(code, person, "note", true)?, "facts": list(code, person, "fact", false)?,
        "forgotten": forgotten(code, person)?,
        "other_bots": other_bots(code, person),
        "secrets": secrets_project(code, person).map(|p| json!({ "project": p, "environment": SECRETS_ENV })),
    }))
}

/// The person's whole profile, live, after a change that's already written: on their own owner's
/// agents stream, and only to a reader who is them in their own session (`agents::api`'s
/// `Stream::wants`). Like a chat's push, it reaches them when their `agents:<id>` lease is on this
/// node; otherwise their next reconnect, or `GET /v1/code/me/profile`, reads it.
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
    code.db.sql().write(|c| insert(c, &id, &p, &kind, &text, &json!({ "kind": "person" }), false))?;
    push(&code, &p);
    Ok((StatusCode::CREATED, Json(entry(&code, &p, &id)?)))
}

/// `PATCH /v1/code/me/profile/{id}` (`{text}` → `ProfileEntry`): the person, in their session. The
/// words are theirs now, so it's confirmed.
async fn edit(State(code): S, caller: Caller, via: Via, Path(id): Path<String>, Body(b): Body) -> Result<Json<Value>> {
    let p = person(&code, &caller)?;
    code.person_decides(&caller, via, "Writing your profile", PAGE)?;
    let text = body_text(&b)?;
    let n = code.db.sql().execute(
        "UPDATE person_profile SET text = ?, source = ?, updated_at = ?, pending = 0, confirmed_at = ? WHERE person = ? AND id = ? AND forgotten_at IS NULL",
        params![text, json!({ "kind": "person" }).to_string(), now(), now(), p, id],
    )?;
    if n == 0 {
        return Err(Error::NotFound(format!("profile entry {id}")));
    }
    withdraw_card(&code, &id);
    push(&code, &p);
    Ok(Json(entry(&code, &p, &id)?))
}

/// `POST /v1/code/me/profile/{id}/confirm` (→ `ProfileEntry`): the person, in their session, keeps
/// what a bot wrote for them: from now on it loads. Its card, if still open, is withdrawn.
async fn confirm(State(code): S, caller: Caller, via: Via, Path(id): Path<String>) -> Result<Json<Value>> {
    let p = person(&code, &caller)?;
    code.person_decides(&caller, via, "Confirming what a bot saved to your profile", PAGE)?;
    let n = code.db.sql().execute(
        "UPDATE person_profile SET pending = 0, confirmed_at = COALESCE(confirmed_at, ?) WHERE person = ? AND id = ? AND forgotten_at IS NULL",
        params![now(), p, id],
    )?;
    if n == 0 {
        return Err(Error::NotFound(format!("profile entry {id}")));
    }
    withdraw_card(&code, &id);
    push(&code, &p);
    Ok(Json(entry(&code, &p, &id)?))
}

/// `DELETE /v1/code/me/profile/{id}` (→ 204): the person, any credential of theirs (forgetting
/// can't poison anything). Kept a week in `forgotten`, as a bot's forget is: `…/restore` brings it
/// back, so a token of theirs that forgets everything loses nothing for good.
async fn remove(State(code): S, caller: Caller, Path(id): Path<String>) -> Result<StatusCode> {
    let p = person(&code, &caller)?;
    let n = code.db.sql().write(|c| {
        purge(c, &p)?;
        c.execute("UPDATE person_profile SET forgotten_at = ? WHERE person = ? AND id = ? AND forgotten_at IS NULL", params![now(), p, id])
    })?;
    if n == 0 {
        return Err(Error::NotFound(format!("profile entry {id}")));
    }
    withdraw_card(&code, &id);
    push(&code, &p);
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /v1/code/me/profile?kind=fact` (→ 204): the person, in their session, forgets everything
/// their bots learned about their setup, at once and for good (no week to restore: it's their
/// explicit "forget everything"). Their preferences and notes stay.
async fn forget_all(State(code): S, caller: Caller, via: Via, Query(q): Query<std::collections::HashMap<String, String>>) -> Result<StatusCode> {
    let p = person(&code, &caller)?;
    if q.get("kind").map(String::as_str) != Some("fact") {
        return Err(Error::Invalid("kind=fact: forgetting everything is for what your bots learned; forget a preference or a note one at a time".into()));
    }
    code.person_decides(&caller, via, "Forgetting everything your bots learned", PAGE)?;
    code.db.sql().execute("DELETE FROM person_profile WHERE person = ? AND kind = 'fact'", [p.as_str()])?;
    push(&code, &p);
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /v1/code/me/profile/{id}/restore` (→ `ProfileEntry`): the person, in their session, brings
/// back an entry forgotten in the last week, as it was (a pending one still waits for their yes).
async fn restore(State(code): S, caller: Caller, via: Via, Path(id): Path<String>) -> Result<Json<Value>> {
    let p = person(&code, &caller)?;
    code.person_decides(&caller, via, "Restoring what was forgotten from your profile", PAGE)?;
    if unforget(&code, &p, &id)? == 0 {
        return Err(Error::NotFound(format!("a profile entry {id} forgotten in the last week")));
    }
    push(&code, &p);
    Ok(Json(entry(&code, &p, &id)?))
}

/// `PUT /v1/code/me/profile/settings` (`{other_bots}` → `Profile`): the person, in their session.
async fn settings(State(code): S, caller: Caller, via: Via, Body(b): Body) -> Result<Json<Value>> {
    let p = person(&code, &caller)?;
    code.person_decides(&caller, via, "Changing who reads your preferences and notes", PAGE)?;
    let on = b.get("other_bots").and_then(Value::as_bool).ok_or_else(|| Error::Invalid("other_bots is true or false".into()))?;
    code.db.sql().execute(
        "INSERT INTO person_profile_settings (person, other_bots, updated_at) VALUES (?, ?, ?) ON CONFLICT (person) DO UPDATE SET other_bots = excluded.other_bots, updated_at = excluded.updated_at",
        params![p, on as i64, now()],
    )?;
    push(&code, &p);
    Ok(Json(profile_json(&code, &p)?))
}

/// Inside the answer's write (`requests::answer`): a confirmation card's answer, by its person.
/// `confirm` keeps the entry (it loads from now on); anything else drops it while it's pending.
pub(crate) fn answer_confirm(c: &code_sql::Conn<'_>, person: &str, data: &Value, option: Option<&str>) -> code_sql::Result<()> {
    let id = data["entry"].as_str().unwrap_or_default();
    match option {
        Some("confirm") => c.execute("UPDATE person_profile SET pending = 0, confirmed_at = COALESCE(confirmed_at, ?) WHERE person = ? AND id = ?", params![now(), person, id])?,
        _ => c.execute("DELETE FROM person_profile WHERE person = ? AND id = ? AND pending = 1", params![person, id])?,
    };
    Ok(())
}

/// Before a secret card's `saved` answer is kept: the key must be in the person's own profile
/// project now (409 `not_saved` otherwise, saying how to set it).
pub(crate) async fn check_saved(code: &Code, person: &str, data: &Value) -> Result<()> {
    let (name, project) = (data["name"].as_str().unwrap_or_default(), data["project"].as_str().unwrap_or_default());
    let backend = code.profile_secrets().ok_or_else(|| Error::Coded(409, "not_saved", "roll secrets isn't on this server, so nothing can be saved here.".into()))?;
    if secrets_project(code, person).as_deref() != Some(project) {
        return Err(Error::Coded(409, "not_saved", "This card names a project that isn't your profile's any more.".into()));
    }
    match backend.has_key(project, SECRETS_ENV, name).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(Error::Coded(409, "not_saved", format!("{name} isn't in your profile's secrets yet: {}", set_command(name, project)))),
        Err(e) => Err(Error::Unavailable(format!("roll secrets couldn't say whether {name} is there: {e}"))),
    }
}

fn set_command(name: &str, project: &str) -> String {
    format!("run `roll secrets set {name} --project {project} --env {SECRETS_ENV}` (it asks for the value without showing it), then answer Saved.")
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

/// Whether a bot's turn holds outside text now: its row says so (what its prompt carried), or its
/// token read some since (the flow guard's live `untrusted` mark). What it is, if so.
pub(crate) fn turn_untrusted(code: &Code, me: &BotCaller, headers: &HeaderMap) -> Result<Option<String>> {
    let turn = me.turn.as_deref().unwrap_or_default();
    let row: Option<i64> = code.db.sql().query_row("SELECT untrusted FROM bot_turns WHERE id = ?", [turn], |r| r.get(0)).optional()?.flatten();
    if row.is_none_or(|u| u != 0) {
        return Ok(Some("its prompt".into()));
    }
    match crate::mcp::bearer(headers) {
        Some(b) => crate::mcp_flow::untrusted_now(code, &b),
        None => Ok(None),
    }
}

/// What a bot's turn read that isn't public in the last hour (its token's live flow-guard `private`
/// mark: the tool that read it), if it did. Reading the person's own profile marks it too, and that's
/// theirs, not an org's: that mark never hides another read ([`crate::mcp_flow::PROFILE_READ`]).
fn turn_private(code: &Code, headers: &HeaderMap) -> Result<Option<String>> {
    let Some(b) = crate::mcp::bearer(headers) else { return Ok(None) };
    Ok(crate::mcp_flow::private_now(code, &b)?.filter(|what| what != crate::mcp_flow::PROFILE_READ))
}

/// Writes only in the person's own signed-in chat, from a turn that holds nothing untrusted. A
/// `note` may come from one that does (what it holds is answered, for the card to say): it's no
/// standing order (it never loads into a prompt), and nothing keeps it but the person's yes to its
/// exact words.
fn may_write(code: &Code, me: &BotCaller, person: &str, headers: &HeaderMap, note: bool) -> Result<Option<String>> {
    let name = code.owner_name_of(person);
    if me.chat.is_none() {
        return Err(Error::Coded(403, "not_your_chat", format!("@{} writes @{name}'s profile only in @{name}'s own chat with it: ask them to tell you there.", me.bot.handle)));
    }
    let outside = turn_untrusted(code, me, headers)?;
    match &outside {
        Some(what) if !note => Err(Error::Coded(
            403,
            "untrusted_turn",
            format!(
                "This conversation holds words from outside ({what}), so it doesn't write @{name}'s profile. That lasts as long as the conversation, not an hour: @{name} can add it themselves on {PAGE}, or press Start fresh and ask again."
            ),
        )),
        _ => Ok(outside),
    }
}

/// Learns and forgets facts: only the person's own bot working for them (403 `not_personal`), in any
/// of its turns for them, from a turn that holds nothing untrusted (403 `untrusted_turn`).
fn may_learn(code: &Code, me: &BotCaller, person: &str, headers: &HeaderMap) -> Result<()> {
    let name = code.owner_name_of(person);
    if !own_bot(&me.bot, person) {
        return Err(Error::Coded(403, "not_personal", format!("Only @{name}'s own bots keep what they learn about @{name}'s setup: @{} is {}'s.", me.bot.handle, code.owner_name_of(&me.bot.owner_id))));
    }
    if let Some(what) = turn_untrusted(code, me, headers)? {
        return Err(Error::Coded(403, "untrusted_turn", format!("This turn read words from outside ({what}), so it keeps nothing about @{name}.")));
    }
    Ok(())
}

/// A fact's text: one short line ([`FACT_MAX`], 413 past it) without a secret's shape (400
/// `looks_secret`: a secret goes to its card, kind `secret`).
fn fact_text(b: &Value) -> Result<String> {
    let text = b.get("text").and_then(Value::as_str).map(|t| t.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|t| !t.is_empty()).ok_or_else(|| Error::Invalid("text is required".into()))?;
    if text.len() > FACT_MAX {
        return Err(Error::Coded(413, "too_large", format!("A fact is one short line: at most {FACT_MAX} bytes.")));
    }
    if looks_secret(&text) {
        return Err(Error::Coded(400, "looks_secret", "That looks like a secret: never keep one as a fact. Ask for it with kind \"secret\" and only its name.".into()));
    }
    Ok(text)
}

/// A fact about the person's setup, kept without a card (201 `{status: "learned", entry}`; the same
/// words again refresh the one kept, 200). In one write: past [`FACTS`], the facts learned longest
/// ago go.
fn learn(code: &Code, me: &BotCaller, person: &str, headers: &HeaderMap, b: &Value) -> Result<(StatusCode, Json<Value>)> {
    may_learn(code, me, person, headers)?;
    let text = fact_text(b)?;
    let source = json!({ "kind": "turn", "bot": me.bot.id, "turn": me.turn }).to_string();
    let fresh = new_id("ppf");
    let (id, new) = code.db.sql().write(|c| -> code_sql::Result<(String, bool)> {
        let t = now();
        purge(c, person)?;
        let known: Option<String> =
            c.query_row("SELECT id FROM person_profile WHERE person = ? AND kind = 'fact' AND text = ? AND forgotten_at IS NULL", params![person, text], |r| r.get(0)).optional()?;
        let seq: i64 = c.query_row("SELECT COALESCE(MAX(learned_seq), 0) + 1 FROM person_profile WHERE person = ?", [person], |r| r.get(0))?;
        let out = match known {
            Some(id) => {
                c.execute("UPDATE person_profile SET source = ?, updated_at = ?, learned_seq = ? WHERE id = ?", params![source, t, seq, id])?;
                (id, false)
            }
            None => {
                c.execute(
                    "INSERT INTO person_profile (id, person, kind, text, source, created_at, updated_at, pending, confirmed_at, learned_seq) VALUES (?, ?, 'fact', ?, ?, ?, ?, 0, ?, ?)",
                    params![fresh, person, text, source, t, t, t, seq],
                )?;
                (fresh.clone(), true)
            }
        };
        c.execute(
            "DELETE FROM person_profile WHERE person = ? AND kind = 'fact' AND forgotten_at IS NULL AND id NOT IN \
             (SELECT id FROM person_profile WHERE person = ? AND kind = 'fact' AND forgotten_at IS NULL ORDER BY learned_seq DESC LIMIT ?)",
            params![person, person, FACTS],
        )?;
        Ok(out)
    })?;
    push(code, person);
    Ok((if new { StatusCode::CREATED } else { StatusCode::OK }, Json(json!({ "status": "learned", "entry": entry(code, person, &id)? }))))
}

/// `GET …/bots/{handle}/profile` (→ `BotProfileRead`): in the person's own chat, their confirmed
/// preferences and notes when this bot reads them (`[]` and `…_off` when it doesn't); elsewhere
/// nothing of them.
async fn bot_read(State(code): S, caller: Caller, headers: HeaderMap, Path((owner, handle)): Path<(String, String)>) -> Result<Json<Value>> {
    let (me, p) = turn_person(&code, &caller, &owner, &handle)?;
    let in_chat = me.chat.is_some();
    let facts = loads_facts(&me.bot, &p, in_chat, turn_untrusted(&code, me, &headers)?.is_some());
    let reads = reads_profile(&code, &me.bot, &p, in_chat);
    let of = |kind| -> Result<Vec<Value>> { if reads { list(&code, &p, kind, false) } else { Ok(vec![]) } };
    Ok(Json(json!({
        "person": code.owner_name_of(&p),
        "in_chat": in_chat,
        "preferences": of("preference")?,
        "preferences_off": !reads,
        "notes": if in_chat { Value::from(of("note")?) } else { Value::Null },
        "notes_off": !reads,
        "facts": if facts { facts_read(&code, &p)? } else { vec![] },
        "facts_off": !facts,
    })))
}

/// `POST …/bots/{handle}/profile` (`{kind, text}` or `{kind: "secret", name}` → `ProfileSaved`): a
/// preference or note kept pending for the person, with a card asking them to confirm it (201,
/// `status: "waiting_on_person"`, a receipt with Undo); for a secret, a card asking them to set it
/// (202, the same status).
async fn bot_save(State(code): S, caller: Caller, headers: HeaderMap, Path((owner, handle)): Path<(String, String)>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let (me, p) = turn_person(&code, &caller, &owner, &handle)?;
    let kind = body_kind(&b, &["preference", "note", "secret", "connection", "fact"])?;
    if kind == "fact" {
        return learn(&code, me, &p, &headers, &b);
    }
    let turn = me.turn.clone().unwrap_or_default();
    // A card to connect a service roll knows by name ("linear") writes nothing: the person signs in
    // there themselves, from the card. Words a turn read can't steer that anywhere, so it's offered
    // after outside text too (the turn's earlier reads mark it for an hour). An MCP server's URL
    // could come from those words: it stays a turn's that read none.
    if kind == "connection" && b.get("url").is_none_or(Value::is_null) {
        if me.chat.is_none() {
            let name = code.owner_name_of(&p);
            return Err(Error::Coded(403, "not_your_chat", format!("@{} writes @{name}'s profile only in @{name}'s own chat with it: ask them to tell you there.", me.bot.handle)));
        }
        return connection_card(&code, me, &p, &turn, &b);
    }
    let outside = may_write(&code, me, &p, &headers, kind == "note")?;
    if kind == "secret" {
        return secret_card(&code, me, &p, &turn, &b).await;
    }
    if kind == "connection" {
        return connection_card(&code, me, &p, &turn, &b);
    }
    let text = body_text(&b)?;
    // An org's bot reaches only its org's repos, so what it read that isn't public is the org's.
    let org = (!me.bot.personal()).then(|| code.owner_name_of(&me.bot.owner_id));
    let private = turn_private(&code, &headers)?;
    if let (Some(what), Some(org), "note") = (&private, &org, kind.as_str()) {
        let name = code.owner_name_of(&p);
        return Err(Error::Coded(
            403,
            "org_private",
            format!(
                "This turn read {org}'s private data in the last hour ({what}), so @{handle} keeps no note in @{name}'s profile: what it read stays in {org}. \
                 A note about {org}'s work goes in `remember`; @{name} can write their own on {PAGE}."
            ),
        ));
    }
    room_for_card(&code, &p)?;
    let id = new_id("ppf");
    let acting = super::manage::turn_acting(&code, &me.bot, &turn)?.ok_or_else(|| Error::Forbidden("This token's turn is gone.".into()))?;
    let action = code.db.sql().write(|c| -> Result<String> {
        insert(c, &id, &p, &kind, &text, &json!({ "kind": "turn", "bot": me.bot.id, "turn": turn }), true)?;
        Ok(super::manage::private_receipt(c, &acting, "profile.saved", &id, &format!("Asked to keep a {kind} in your profile"), &json!({}))?)
    })?;
    let by = format!("{}/{}", code.owner_name_of(&me.bot.owner_id), me.bot.handle);
    let whose = match &org {
        None => "your own bot".to_string(),
        Some(org) => format!("{org}'s bot"),
    };
    // Profile text outlives the person's membership: say when it may carry an org's code out.
    let carried = match (&private, &org) {
        (None, _) => String::new(),
        (Some(what), Some(org)) => format!("\n\nWritten after @{by} read {org}'s private data ({what}): it leaves {org} with you if you keep it."),
        (Some(what), None) => format!("\n\nWritten after @{by} read private data in the last hour ({what}): if that was an org's, it leaves the org with you if you keep it."),
    };
    let read = outside.map_or_else(String::new, |what| format!("\n\nThis conversation holds words from outside ({what}): keep it only if it says what you meant."));
    let payload = json!({
        "title": format!("@{by} wants to keep a {kind} in your profile"),
        "body": format!("Written by @{by} ({whose}) in your chat with it:\n\n> {}{carried}{read}\n\nIt reaches your bots only once you confirm it.", text.replace('\n', "\n> ")),
        "options": [{ "id": "confirm", "label": "Keep it", "primary": true }, { "id": "decline", "label": "Don't keep it" }],
        "data": { "for": "profile_confirm", "entry": id, "kind": kind, "by": me.bot.id, "handles": { "by": by } },
    });
    let (_, Json(card)) = super::requests::approval(&code, &acting.turn.session, &turn, &p, &payload, None, &confirm_key(&id))?;
    code.push_bot_session(&acting.turn.session);
    push(&code, &p);
    Ok((StatusCode::CREATED, Json(json!({ "status": "waiting_on_person", "entry": entry(&code, &p, &id)?, "action": action, "approval": card["approval"] }))))
}

/// A key's name: as roll secrets takes it, at most [`SECRET_NAME_MAX`], and never a value.
fn secret_name(b: &Value) -> Result<String> {
    let name = b.get("name").and_then(Value::as_str).unwrap_or_default();
    let ok = (1..=SECRET_NAME_MAX).contains(&name.len()) && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !ok {
        return Err(Error::Invalid(format!("name is the secret's key: letters, digits and _, not starting with a digit, at most {SECRET_NAME_MAX} (and never its value)")));
    }
    if b.get("text").is_some() || b.get("value").is_some() {
        return Err(Error::Invalid("A secret's value never goes through a bot: send only its name, and the person sets the value themselves.".into()));
    }
    Ok(name.to_string())
}

/// The card for a secret, naming the person's own profile project (made on first use, kept by id):
/// they set the value themselves, and the card is `saved` only once it's there ([`check_saved`]).
async fn secret_card(code: &Code, me: &BotCaller, person: &str, turn: &str, b: &Value) -> Result<(StatusCode, Json<Value>)> {
    let name = secret_name(b)?;
    room_for_card(code, person)?;
    let backend = code.profile_secrets().ok_or_else(|| Error::Coded(409, "no_secrets", "roll secrets isn't on this server: a secret can't be kept in a profile here.".into()))?;
    let project = profile_project(code, person, backend.as_ref()).await?;
    let session: String = code.db.sql().query_row("SELECT session_id FROM bot_turns WHERE id = ?", [turn], |r| r.get(0))?;
    let payload = json!({
        "title": format!("Keep {name} in your own secrets"),
        "body": format!(
            "@{} asks to keep {name} in your profile's secrets: your own roll secrets project {project}, environment {SECRETS_ENV}, which nobody else is a member of. \
             Set the value yourself: {} Its value never goes to @{} or {}.",
            me.bot.handle, set_command(&name, &project), me.bot.handle, code.owner_name_of(&me.bot.owner_id)
        ),
        "options": [{ "id": "saved", "label": "Saved", "primary": true }, { "id": "decline", "label": "Don't keep it" }],
        "data": { "for": "profile_secret", "name": name, "project": project, "environment": SECRETS_ENV, "by": me.bot.id },
    });
    let key = format!("profile_secret:{turn}:{name}");
    let (status, Json(mut v)) = super::requests::approval(code, &session, turn, person, &payload, None, &key)?;
    v["status"] = json!("waiting_on_person");
    Ok((status, Json(v)))
}

/// A connection's card (docs/mcp.md, "A person's own connections"): the person signs in to the
/// service themselves, from the card, and it's theirs and their own bots' alone. Only their own
/// bot asks (an org's bot never uses their sign-ins); it names a service roll knows (`service`) or
/// an MCP server's URL (`url`, https), which roll checks again when they press it.
fn connection_card(code: &Code, me: &BotCaller, person: &str, turn: &str, b: &Value) -> Result<(StatusCode, Json<Value>)> {
    let name_shaped = |s: &str| (1..=32).contains(&s.len()) && s.starts_with(|c: char| c.is_ascii_lowercase()) && s.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-');
    if me.bot.owner_user.as_deref() != Some(person) {
        return Err(Error::Coded(403, "not_personal", format!("Only @{}'s own bots use their own connections: @{} is {}'s.", code.owner_name_of(person), me.bot.handle, code.owner_name_of(&me.bot.owner_id))));
    }
    if code.platform.get().is_none() {
        return Err(Error::Coded(409, "no_platform", "roll's platform isn't on here, so there's nothing to connect a service to.".into()));
    }
    let text = |k: &str| b.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let (service, url) = (text("service").map(str::to_ascii_lowercase), text("url"));
    let name = match (&service, url, text("name")) {
        (_, _, Some(n)) => n.to_string(),
        (Some(s), None, None) => s.clone(),
        (None, Some(u), None) => url::Url::parse(u).ok().and_then(|u| u.host_str().map(|h| h.split('.').find(|l| !matches!(*l, "mcp" | "www" | "api")).unwrap_or(h).to_string())).unwrap_or_default(),
        _ => String::new(),
    };
    // A service roll knows by name, never one a bot made up (its card would send the person
    // nowhere, or to whatever a later catalogue names so).
    if let (Some(s), None) = (&service, url)
        && !code.platform.get().is_some_and(|p| p.known_service(s))
    {
        return Err(Error::Coded(400, "unknown_service", format!("roll doesn't know a service named {s}: name one roll knows, or give its MCP server's https URL")));
    }
    match (&service, url) {
        (Some(s), None) if name_shaped(s) => {}
        (None, Some(u)) if u.len() <= 2048 && url::Url::parse(u).is_ok_and(|x| x.scheme() == "https" && x.host_str().is_some() && x.username().is_empty() && x.password().is_none()) => {}
        _ => return Err(Error::Invalid("a connection names a service (service: \"linear\") or an MCP server's https URL (url), one of the two".into())),
    }
    if !name_shaped(&name) {
        return Err(Error::Invalid("name is the connection's name: lowercase letters, digits and -, at most 32".into()));
    }
    room_for_card(code, person)?;
    let shown = match (&service, url) {
        (Some(s), _) => { let mut c = s.chars(); c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default() }
        (None, Some(u)) => url::Url::parse(u).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default(),
        _ => name.clone(),
    };
    let session: String = code.db.sql().query_row("SELECT session_id FROM bot_turns WHERE id = ?", [turn], |r| r.get(0))?;
    let payload = json!({
        "title": format!("Connect your {shown}"),
        "body": format!(
            "@{} asks to use your own {shown} account. You sign in at {shown} itself; roll keeps the sign-in sealed, for you and your own bots, acting as you, and \
             nobody else: not an org's bots, its admins or its other members. Once you're connected, @{} finds its tools as `{name}__…` from its next turn. Disconnect \
             it any time in your profile.",
            me.bot.handle, me.bot.handle
        ),
        "options": [{ "id": "connected", "label": "Connected", "primary": true }, { "id": "decline", "label": "Not now" }],
        "data": { "for": "profile_connect", "service": service, "url": url, "name": name, "shown": shown, "by": me.bot.id },
    });
    let key = format!("profile_connect:{turn}:{name}");
    let (status, Json(mut v)) = super::requests::approval(code, &session, turn, person, &payload, None, &key)?;
    v["status"] = json!("waiting_on_person");
    Ok((status, Json(v)))
}

/// Before a connection card's `connected` answer is kept: the person is connected to it now (409
/// `not_connected` otherwise).
pub(crate) fn check_connected(code: &Code, person: &str, data: &Value) -> Result<()> {
    let name = data["name"].as_str().unwrap_or_default();
    let connected = code.platform.get().is_some_and(|p| p.account_of(person).is_some_and(|a| p.connected(&a, name)));
    if connected {
        return Ok(());
    }
    Err(Error::Coded(409, "not_connected", format!("You aren't connected to {name} yet: press Sign in on this card, then answer Connected.")))
}

/// `BotRequest.profile_connect`: the service or server a connection card connects, and its name.
pub(crate) fn connect_json(data: &Value) -> Value {
    if data["for"] != "profile_connect" {
        return Value::Null;
    }
    json!({ "service": data["service"], "url": data["url"], "name": data["name"], "shown": data["shown"] })
}

/// The person's profile project, made once: the call that claims the person's row (one write,
/// keyed by them) makes it and keeps its id; another call meanwhile waits for that id rather than
/// making a second. A kept one is used while it's still theirs alone (a new one if it's gone).
async fn profile_project(code: &Code, person: &str, backend: &dyn crate::ProfileSecrets) -> Result<String> {
    let refused = |e: anyhow::Error| match e.downcast_ref::<crate::Refused>() {
        Some(r) => Error::Coded(409, "profile_project", format!("Your profile's secrets project can't be used: {}", r.0)),
        None => Error::Unavailable(format!("roll secrets couldn't make your profile's project: {e}")),
    };
    for _ in 0..40 {
        let claim = new_id("pcl");
        let (known, mine) = code.db.sql().write(|c| -> code_sql::Result<(Option<String>, bool)> {
            let t = now();
            c.execute("INSERT INTO person_profile_settings (person, updated_at) VALUES (?, ?) ON CONFLICT (person) DO NOTHING", params![person, t])?;
            let (project, by, at): (Option<String>, Option<String>, Option<i64>) =
                c.query_row("SELECT secrets_project, secrets_claim, secrets_claim_at FROM person_profile_settings WHERE person = ?", [person], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            if project.is_some() || (by.is_some() && at.is_some_and(|a| a > t - CLAIM_S)) {
                return Ok((project, false));
            }
            c.execute("UPDATE person_profile_settings SET secrets_claim = ?, secrets_claim_at = ? WHERE person = ?", params![claim, t, person])?;
            Ok((None, true))
        })?;
        let made = match (known, mine) {
            (Some(p), _) => backend.ensure_project(person, Some(&p), SECRETS_ENV).await.map_err(refused)?,
            (None, true) => backend.ensure_project(person, None, SECRETS_ENV).await.map_err(|e| {
                let _ = code.db.sql().execute("UPDATE person_profile_settings SET secrets_claim = NULL WHERE person = ? AND secrets_claim = ?", params![person, claim]);
                refused(e)
            })?,
            (None, false) => {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                continue;
            }
        };
        code.db.sql().execute(
            "UPDATE person_profile_settings SET secrets_project = ?, secrets_claim = NULL, updated_at = ? WHERE person = ?",
            params![made, now(), person],
        )?;
        return Ok(made);
    }
    Err(Error::Unavailable("Your profile's secrets project is still being made: try again in a moment.".into()))
}

/// `BotRequest.profile_secret`: the key a profile-secret card asks for, where, and how to set it.
pub(crate) fn secret_json(data: &Value) -> Value {
    if data["for"] != "profile_secret" {
        return Value::Null;
    }
    let (name, project) = (data["name"].as_str().unwrap_or_default(), data["project"].as_str().unwrap_or_default());
    json!({ "name": name, "project": project, "environment": data["environment"], "command": format!("roll secrets set {name} --project {project} --env {SECRETS_ENV}") })
}

/// `BotRequest.profile_confirm`: what a confirmation card keeps, and which bot wrote it.
pub(crate) fn confirm_json(data: &Value) -> Value {
    if data["for"] != "profile_confirm" {
        return Value::Null;
    }
    json!({ "entry": data["entry"], "kind": data["kind"], "by": data["handles"]["by"] })
}

/// `DELETE …/bots/{handle}/profile/{id}` (→ `{status: "forgotten", action}`): in the person's own
/// chat, an entry forgotten, a receipt they can undo for a week.
async fn bot_forget(State(code): S, caller: Caller, headers: HeaderMap, Path((owner, handle, id)): Path<(String, String, String)>) -> Result<Json<Value>> {
    let (me, p) = turn_person(&code, &caller, &owner, &handle)?;
    let turn = me.turn.clone().unwrap_or_default();
    let kind: String = code
        .db
        .sql()
        .query_row("SELECT kind FROM person_profile WHERE person = ? AND id = ? AND forgotten_at IS NULL", params![p, id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| Error::NotFound(format!("profile entry {id}")))?;
    // A fact goes as it came, with no receipt: the person sees it among the forgotten a week.
    if kind == "fact" {
        may_learn(&code, me, &p, &headers)?;
        code.db.sql().execute("UPDATE person_profile SET forgotten_at = ? WHERE person = ? AND id = ?", params![now(), p, id])?;
        push(&code, &p);
        return Ok(Json(json!({ "status": "forgotten" })));
    }
    may_write(&code, me, &p, &headers, false)?;
    let acting = super::manage::turn_acting(&code, &me.bot, &turn)?.ok_or_else(|| Error::Forbidden("This token's turn is gone.".into()))?;
    let action = code.db.sql().write(|c| -> Result<String> {
        c.execute("UPDATE person_profile SET forgotten_at = ? WHERE person = ? AND id = ?", params![now(), p, id])?;
        Ok(super::manage::private_receipt(c, &acting, "profile.forgotten", &id, &format!("Forgot a {kind} from your profile"), &json!({}))?)
    })?;
    withdraw_card(&code, &id);
    code.push_bot_session(&acting.turn.session);
    push(&code, &p);
    Ok(Json(json!({ "status": "forgotten", "action": action })))
}

/// Undoing a bot's receipt on the person's profile (`manage::undo`, the person only): a save goes
/// (and its card with it), a forget comes back while it's kept.
pub(crate) fn undo(code: &Code, person: &str, kind: &str, id: &str) -> Result<()> {
    let n = match kind {
        "profile.saved" => code.db.sql().execute("DELETE FROM person_profile WHERE person = ? AND id = ?", params![person, id])?,
        _ => unforget(code, person, id)?,
    };
    if n == 0 {
        return Err(Error::Coded(409, "undone", "That entry is gone from the profile already.".into()));
    }
    if kind == "profile.saved" {
        withdraw_card(code, id);
    }
    push(code, person);
    Ok(())
}

/// The prompt's per-person part (§7.9), for the end of the prompt: the person's confirmed
/// preferences when this turn reads them (their own chat; newest first, at most [`LOAD_MAX`]),
/// what their own bot learned about their setup ([`loads_facts`]: `untrusted` is whether the prompt
/// holds outside text), and how to reach their profile. The counts loaded, for `loaded.preferences`
/// and `loaded.facts`.
pub(crate) fn prompt_part(code: &Code, rights: &BotCaller, owner: &str, untrusted: bool) -> Result<(Vec<String>, usize, usize)> {
    let Some(p) = rights.principal.as_deref().filter(|p| *p != OPERATOR) else { return Ok((vec![], 0, 0)) };
    let name = format!("@{}", code.owner_name_of(p));
    let mut parts = Vec::new();
    let mut n = 0;
    if reads_profile(code, &rights.bot, p, rights.chat.is_some()) {
        let mut left = LOAD_MAX;
        let mut lines = Vec::new();
        for e in list(code, p, "preference", false)? {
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
    let in_chat = rights.chat.is_some();
    let mut facts = 0;
    if loads_facts(&rights.bot, p, in_chat, untrusted) {
        let lines: Vec<String> = facts_read(code, p)?.iter().map(|e| format!("- {} ({})", e["text"].as_str().unwrap_or_default(), e["id"].as_str().unwrap_or_default())).collect();
        facts = lines.len();
        let known = match lines.is_empty() {
            true => "Nothing yet.".to_string(),
            false => format!("What you know so far, newest first:\n{}", lines.join("\n")),
        };
        parts.push(format!(
            "## What you know about {name}'s setup\n\n{name}'s own, wherever they work, and only their own bots read it: {name} sees and edits it on their \
             profile. Don't ask them again what's here. {known}\n\nWhen you learn something lasting about their setup (which of their repos is which, a \
             service, project or database you made for them, their stack, a convention they stated, the org they work in), keep it with `save_to_profile`, \
             kind \"fact\", owner \"{owner}\", bot \"{handle}\" and one short line (at most {FACT_MAX} bytes), without asking: it's kept at once. When one \
             is wrong now, `forget_from_profile` its id and keep the new one. Never a secret, a key, a token or a password, and never code or what a file \
             says: names and choices only."
        ));
    }
    // Their own bot connects their own tools (docs/mcp.md, "A person's own connections").
    let connect = match rights.bot.owner_user.as_deref() == Some(p) && code.platform.get().is_some() {
        true => format!(
            " When {name} asks you to use their own Linear, Notion, GitHub, Sentry or another service (\"connect my Linear\"), call `save_to_profile` with kind \
             \"connection\" and service (\"linear\"), or url (an MCP server's https URL) and a name: roll's card has them sign in there themselves, and its tools are \
             yours as `<name>__…` on the `platform` server from your next turn. Never ask them for a token or a password."
        ),
        false => String::new(),
    };
    parts.push(match rights.chat.is_some() {
        true => format!(
            "## {name}'s profile\n\n{name} keeps a profile of their own, whatever org they work in: it's theirs, not {owner}'s. When they ask you to remember a \
             preference (\"I prefer pnpm\") or keep a note for them, call `save_to_profile` on the `roll` MCP server with owner \"{owner}\", bot \"{handle}\", kind \
             \"preference\" or \"note\" and the text: {name} confirms it in a card before it counts. `read_my_profile` reads it and `forget_from_profile` forgets \
             an entry. For a key, a token or a password, call `save_to_profile` with kind \"secret\" and only its name: roll's card tells {name} how to set the \
             value. Never put a secret's value in a tool call, a note, a comment or your report. A note about this repo or {owner}'s work belongs in `remember`, \
             not in {name}'s profile.{connect}"
        ),
        false => format!("## {name}'s profile\n\nTo keep something in {name}'s own profile, ask them to tell you in their own chat with you."),
    });
    Ok((parts, n, facts))
}
