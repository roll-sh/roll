//! A bot's instructions and memory (docs/code/bots.md §7.8). Instructions are revisions: every
//! edit adds one, against the revision it was based on (`409 stale_rev` otherwise). Memory is short
//! notes the bot keeps (`remember`, from a turn) and its people edit, each with where it came
//! from; one learned in a private repo or a members-only chat is private and never loads in a
//! public repo. A turn's note is its turn's repo's only: owner-wide notes are its admins', written
//! by hand or confirmed. One a turn wrote while it held anything untrusted (`bot_turns.untrusted`)
//! is `untrusted`, and loads fenced until an admin confirms it, as is one a token added (a scoped or
//! OAuth grant, an owner token): only a person in their session writes a trusted note.
//! [`load`] is what a turn's prompt takes of it.

use super::api::{admin_owner, bot_or_404, member_owner};
use super::{BotRow, MAX_INSTRUCTIONS, audit, parse_json};
use crate::api::{Body, Q, Via};
use crate::db::now;
use crate::model::{RepoRow, Visibility};
use crate::{Caller, Code, Error, Result, new_id};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use code_sql::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

type S = State<Arc<Code>>;

/// The most one memory entry holds.
pub(crate) const MEMORY_MAX: usize = 2 << 10;
/// The most entries one bot keeps.
pub(crate) const MEMORY_ENTRIES: i64 = 500;
/// Revisions `GET …/instructions` lists, newest first.
const REVISIONS: i64 = 100;

pub(crate) fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/agents/{owner}/bots/{handle}/instructions", get(instructions).put(set_instructions))
        .route("/v1/code/agents/{owner}/bots/{handle}/instructions/{rev}", get(revision))
        .route("/v1/code/agents/{owner}/bots/{handle}/memory", get(memory).post(remember))
        .route("/v1/code/agents/{owner}/bots/{handle}/memory/{id}", axum::routing::patch(edit_memory).delete(forget))
        .route("/v1/code/agents/{owner}/bots/{handle}/memory/{id}/confirm", axum::routing::post(confirm))
}

fn too_large(what: &str, max: usize) -> Error {
    Error::Coded(413, "too_large", format!("{what} is at most {} KiB.", max >> 10))
}

// ── instructions ──

fn instructions_json(code: &Code, bot: &BotRow) -> Result<Value> {
    let bot_id = bot.id.as_str();
    let rows: Vec<(i64, String, i64)> =
        code.db.sql().query("SELECT rev, edited_by, created_at FROM bot_instructions WHERE bot_id = ? ORDER BY rev DESC LIMIT ?", params![bot_id, REVISIONS], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    let text: String = code.db.sql().query_row("SELECT text FROM bot_instructions WHERE bot_id = ? ORDER BY rev DESC LIMIT 1", [bot_id], |r| r.get(0)).optional()?.unwrap_or_default();
    let name = |by: &str| code.owner_name_of(by);
    let (rev, by, at) = rows.first().cloned().unwrap_or((0, String::new(), 0));
    let text = super::prompt::current_instructions(bot, rev, text);
    Ok(json!({
        "rev": rev, "text": text, "edited_by": if by.is_empty() { String::new() } else { name(&by) }, "created_at": at,
        "revisions": rows.iter().map(|(rev, by, at)| json!({ "rev": rev, "edited_by": name(by), "created_at": at })).collect::<Vec<_>>(),
    }))
}

/// `GET …/bots/{handle}/instructions` (→ `Instructions`): the latest text and the revisions.
async fn instructions(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>) -> Result<Json<Value>> {
    let o = member_owner(&code, &caller, &owner)?;
    let b = bot_or_404(&code, &o, &handle)?;
    Ok(Json(instructions_json(&code, &b)?))
}

/// `GET …/bots/{handle}/instructions/{rev}` (→ `InstructionsRevision`).
async fn revision(State(code): S, caller: Caller, Path((owner, handle, rev)): Path<(String, String, String)>) -> Result<Json<Value>> {
    let o = member_owner(&code, &caller, &owner)?;
    let b = bot_or_404(&code, &o, &handle)?;
    let not_found = || Error::NotFound(format!("revision {rev} of @{handle}'s instructions"));
    let n: i64 = rev.parse().map_err(|_| not_found())?;
    let row: Option<(String, String, i64)> =
        code.db.sql().query_row("SELECT text, edited_by, created_at FROM bot_instructions WHERE bot_id = ? AND rev = ?", params![b.id, n], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
    let (text, by, at) = row.ok_or_else(not_found)?;
    Ok(Json(json!({ "rev": n, "text": text, "edited_by": code.owner_name_of(&by), "created_at": at })))
}

#[derive(Deserialize)]
struct InstructionsPut {
    text: String,
    base_rev: i64,
}

/// `PUT …/bots/{handle}/instructions` (`{text, base_rev}` → `Instructions`): a new revision,
/// when `base_rev` is still the latest (409 `stale_rev`: someone saved since). The same text
/// again adds none.
async fn set_instructions(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>, Body(b): Body) -> Result<Json<Value>> {
    let target = bot_or_404(&code, &super::api::member_owner(&code, &caller, &owner)?, &handle)?;
    let fields = ["instructions".to_string()];
    let (o, acting) = super::manage::gate(&code, &caller, &owner, super::manage::Change::Edit(&target, &fields))?;
    let bot = target;
    let p: InstructionsPut = serde_json::from_value(b).map_err(|e| Error::Invalid(format!("{{text, base_rev}}: {e}")))?;
    if p.text.len() > MAX_INSTRUCTIONS {
        return Err(too_large("Instructions are", MAX_INSTRUCTIONS));
    }
    let actor = code.bot_actor(&caller);
    code.db.sql().write(|c| {
        let latest: Option<(i64, String)> = c.query_row("SELECT rev, text FROM bot_instructions WHERE bot_id = ? ORDER BY rev DESC LIMIT 1", [bot.id.as_str()], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        let rev = latest.as_ref().map_or(0, |l| l.0);
        if rev != p.base_rev {
            return Err(Error::Coded(409, "stale_rev", format!("The instructions are at revision {rev} now: read them again and edit that.")));
        }
        if latest.as_ref().is_some_and(|(_, t)| *t == p.text) {
            return Ok(());
        }
        c.execute("INSERT INTO bot_instructions (bot_id, rev, text, edited_by, created_at) VALUES (?, ?, ?, ?, ?)", params![bot.id, rev + 1, p.text, actor, now()])?;
        c.execute("UPDATE bots SET updated_at = ? WHERE id = ?", params![now(), bot.id])?;
        audit(c, &o.id, Some(&bot.id), &actor, "instructions", &json!({ "rev": rev + 1 }))?;
        if let Some(a) = &acting {
            let kind = if a.bot.id == bot.id { "self.updated" } else { "bot.updated" };
            let undo = json!({ "fields": {}, "instructions": latest.as_ref().map_or("", |(_, t)| t.as_str()) });
            super::manage::receipt(c, a, kind, &bot.id, &super::manage::edit_text(a, &bot, &["instructions"]), &undo)?;
        }
        Ok(())
    })?;
    Ok(Json(instructions_json(&code, &bot)?))
}

// ── memory ──

const MEMORY_COLS: &str = "id, repo_id, text, private, source, created_at, updated_at, edited_by, untrusted, confirmed_by";

fn memory_json(code: &Code, r: &code_sql::Row<'_>) -> code_sql::Result<Value> {
    let repo: Option<String> = r.get(1)?;
    let source = parse_json(&r.get::<_, String>(4)?, json!({}));
    let source = match source["kind"].as_str() {
        Some("turn") => json!({ "kind": "turn", "turn": source["turn"], "session": source["session"] }),
        _ => json!({ "kind": "person", "user": code.owner_name_of(source["user"].as_str().unwrap_or_default()) }),
    };
    let edited_by: Option<String> = r.get(7)?;
    let confirmed_by: Option<String> = r.get(9)?;
    Ok(json!({
        "id": r.get::<_, String>(0)?,
        "repo": repo.as_deref().and_then(|id| code.db.repo_by_id(id).ok().flatten()).map(|r| r.full_name()),
        "text": r.get::<_, String>(2)?,
        "private": r.get::<_, i64>(3)? != 0,
        "source": source,
        "edited_by": edited_by.map(|e| code.owner_name_of(&e)),
        "untrusted": r.get::<_, i64>(8)? != 0,
        "confirmed_by": confirmed_by.map(|e| code.owner_name_of(&e)),
        "created_at": r.get::<_, i64>(5)?,
        "updated_at": r.get::<_, i64>(6)?,
    }))
}

fn entry(code: &Code, bot_id: &str, id: &str) -> Result<Value> {
    code.db
        .sql()
        .query_row(&format!("SELECT {MEMORY_COLS} FROM bot_memory WHERE bot_id = ? AND id = ?"), params![bot_id, id], |r| memory_json(code, r))
        .optional()?
        .ok_or_else(|| Error::NotFound(format!("memory {id}")))
}

/// The repo a memory names (`"owner/name"`), one the bot has access to.
fn memory_repo(code: &Code, bot: &BotRow, v: Option<&Value>) -> Result<Option<RepoRow>> {
    let name = match v {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) => s,
        Some(_) => return Err(Error::Invalid("repo is \"owner/name\", or null for the whole owner".into())),
    };
    let (o, n) = name.split_once('/').ok_or_else(|| Error::Invalid("repo is \"owner/name\"".into()))?;
    let r = code.find_repo(o, n).map_err(|_| Error::Invalid(format!("@{} has no access to {name}", bot.handle)))?;
    if code.bot_caller_with(bot.clone(), None, None)?.permission_on(&r).is_none() {
        return Err(Error::Invalid(format!("@{} has no access to {name}", bot.handle)));
    }
    Ok(Some(r))
}

fn memory_text(b: &Value) -> Result<String> {
    let text = b.get("text").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).ok_or_else(|| Error::Invalid("text is required".into()))?;
    if text.len() > MEMORY_MAX {
        return Err(too_large("A memory", MEMORY_MAX));
    }
    Ok(text.to_string())
}

#[derive(Deserialize)]
struct MemoryQ {
    repo: Option<String>,
}

/// `GET …/bots/{handle}/memory?repo=` (→ `MemoryEntry[]`): newest first; with `repo`, that
/// repo's entries only.
async fn memory(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>, Q(q): Q<MemoryQ>) -> Result<Json<Vec<Value>>> {
    let o = member_owner(&code, &caller, &owner)?;
    let b = bot_or_404(&code, &o, &handle)?;
    let repo = match q.repo.as_deref().filter(|r| !r.is_empty()) {
        Some(name) => match name.split_once('/').and_then(|(o, n)| code.find_repo(o, n).ok()) {
            Some(r) => Some(r.id),
            None => return Ok(Json(vec![])),
        },
        None => None,
    };
    let rows = code.db.sql().query(
        &format!("SELECT {MEMORY_COLS} FROM bot_memory WHERE bot_id = ?1 AND (CAST(?2 AS TEXT) IS NULL OR repo_id = ?2) ORDER BY created_at DESC, id DESC LIMIT ?3"),
        params![b.id, repo, MEMORY_ENTRIES],
        |r| memory_json(&code, r),
    )?;
    Ok(Json(rows))
}

/// `POST …/bots/{handle}/memory` (`{text, repo}` → `MemoryEntry`): the bot, from a turn (its
/// token), or its admins. A turn's is its turn's repo's (400 naming another); `untrusted` when the
/// turn held anything untrusted. An admin's from a token (a scoped or OAuth grant, an owner token)
/// is `untrusted` too and one repo's (400 for `repo: null`: confirming it with `owner_wide` makes
/// it owner-wide); only an admin in their session (or the operator's own token) writes a trusted
/// or owner-wide one. Private when learned in a private repo or a members-only chat (the turn's),
/// when it names a private repo, or when its token read private data in the last hour (the flow
/// guard's `private` mark, crate::mcp_flow::private_at_hand). 429 `memory_full` past [`MEMORY_ENTRIES`].
async fn remember(
    State(code): S,
    caller: Caller,
    via: Via,
    grant: Option<axum::Extension<roll_auth::Grant>>,
    Path((owner, handle)): Path<(String, String)>,
    Body(b): Body,
) -> Result<(StatusCode, Json<Value>)> {
    let o = member_owner(&code, &caller, &owner)?;
    let bot = bot_or_404(&code, &o, &handle)?;
    // Who first: a caller who may not add learns nothing from the body's faults.
    match caller.bot() {
        Some(me) if me.bot.id != bot.id => return Err(Error::Forbidden("Only the bot itself, or its admins, add to its memory.".into())),
        None if !Code::manages(&caller, &o.id) => return Err(Error::Forbidden(format!("Only {}'s admins add to a bot's memory.", o.name))),
        _ => {}
    }
    let text = memory_text(&b)?;
    let repo = memory_repo(&code, &bot, b.get("repo"))?;
    let named_private = repo.as_ref().is_some_and(|r| r.visibility == Visibility::Private);
    // Which token a person's note came by, for the audit log: none in person.
    let mut by = Value::Null;
    let (source, private, repo, untrusted) = match caller.bot() {
        Some(me) if me.bot.id == bot.id => {
            let turn = me.turn.as_deref().ok_or_else(|| Error::Forbidden("A bot remembers during a turn, with that turn's token.".into()))?;
            let found: Option<(String, Option<String>, String, Option<i64>)> = code
                .db
                .sql()
                .query_row("SELECT s.id, s.repo_id, s.subject_kind, t.untrusted FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id WHERE t.id = ?", [turn], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })
                .optional()?;
            let (session, learned_in, kind, held) = found.ok_or_else(|| Error::Forbidden("This token's turn is gone.".into()))?;
            // The turn's repo, whatever it names: owner-wide is an admin's to make.
            let here = learned_in.as_deref().and_then(|r| code.db.repo_by_id(r).ok().flatten()).ok_or_else(|| Error::Forbidden("This token's turn has no repo yet.".into()))?;
            if repo.as_ref().is_some_and(|r| r.id != here.id) {
                return Err(Error::Invalid(format!("A turn remembers for its own repo ({}): its admins make a note for anywhere else.", here.full_name())));
            }
            let members_chat = kind == "chat" && bot.visibility == "members";
            let private = named_private || here.visibility == Visibility::Private || members_chat;
            // Not yet known (the prompt is still being built, or a turn from before this): untrusted.
            (json!({ "kind": "turn", "turn": turn, "session": session }), private, Some(here), held.is_none_or(|h| h != 0))
        }
        Some(_) => return Err(Error::Forbidden("Only the bot itself, or its admins, add to its memory.".into())),
        None if Code::manages(&caller, &o.id) => {
            let person = json!({ "kind": "person", "user": code.bot_actor(&caller) });
            if Code::in_person(&caller, via) {
                (person, named_private, repo, false)
            } else {
                // A token: whoever holds it, or an agent that read outsiders' words, may be writing.
                if repo.is_none() {
                    return Err(Error::Invalid(format!(
                        "A note from a token is one repo's: name repo (\"owner/name\"). Its admins make it owner-wide by confirming it with owner_wide, signed in, in @{}'s Memory: {}{}",
                        bot.handle,
                        code.config.web_url.trim_end_matches('/'),
                        memory_page(&o, &bot)
                    )));
                }
                by = match (&grant, &caller) {
                    (Some(axum::Extension(g)), _) => json!({ "grant": &*g.id, "name": &*g.name }),
                    (None, Caller::Owner { token, .. }) => json!({ "token": token }),
                    _ => json!({ "token": null }),
                };
                (person, named_private, repo, true)
            }
        }
        None => return Err(Error::Forbidden(format!("Only {}'s admins add to a bot's memory.", o.name))),
    };
    // A token that read private data in the last hour (the flow guard's mark; a turn's token
    // starts with what its prompt and the tokens that asked it held) adds a private note, which
    // never loads in a public repo: else the note carries the data past the hour into every
    // later turn there, unmarked.
    let marked = crate::mcp_flow::private_at_hand();
    let private = private || marked.is_some();
    let id = new_id("bmm");
    let actor = code.bot_actor(&caller);
    code.db.sql().write(|c| {
        let n: i64 = c.query_row("SELECT COUNT(*) FROM bot_memory WHERE bot_id = ?", [bot.id.as_str()], |r| r.get(0))?;
        if n >= MEMORY_ENTRIES {
            return Err(Error::Coded(429, "memory_full", format!("@{} keeps at most {MEMORY_ENTRIES} memories: forget some first.", bot.handle)));
        }
        // (As its turn is now: it may have been marked since it was read above, `lower::switch_seen`.)
        let untrusted = untrusted
            || match source["turn"].as_str() {
                Some(turn) => c.query_row("SELECT 1 FROM bot_turns WHERE id = ? AND untrusted = 0", [turn], |_| Ok(())).optional()?.is_none(),
                None => false,
            };
        let t = now();
        c.execute(
            "INSERT INTO bot_memory (id, bot_id, repo_id, text, private, source, created_at, updated_at, edited_by, untrusted) VALUES (?, ?, ?, ?, ?, ?, ?, ?, NULL, ?)",
            params![id, bot.id, repo.as_ref().map(|r| r.id.clone()), text, private as i64, source.to_string(), t, t, untrusted as i64],
        )?;
        let mut detail = json!({ "memory": id, "untrusted": untrusted });
        if let Some(what) = &marked {
            detail["private_mark"] = json!(what);
        }
        if !by.is_null() {
            detail["by"] = by.clone();
        }
        audit(c, &o.id, Some(&bot.id), &actor, "memory.add", &detail)?;
        Ok(())
    })?;
    Ok((StatusCode::CREATED, Json(entry(&code, &bot.id, &id)?)))
}

/// A bot's Memory settings in the dashboard, where its admins edit and confirm notes.
fn memory_page(o: &crate::model::Owner, bot: &BotRow) -> String {
    format!("/dashboard/bots/{}/{}?settings=memory", o.name, bot.handle)
}

/// `PATCH …/bots/{handle}/memory/{id}` (`{text}` → `MemoryEntry`): its admins, in their session
/// (a note keeps whether it's trusted, so a token's edit would make its words the bot's own).
async fn edit_memory(State(code): S, caller: Caller, via: Via, Path((owner, handle, id)): Path<(String, String, String)>, Body(b): Body) -> Result<Json<Value>> {
    let o = admin_owner(&code, &caller, &owner)?;
    let bot = bot_or_404(&code, &o, &handle)?;
    code.person_decides(&caller, via, "Editing what a bot remembered", &memory_page(&o, &bot))?;
    let text = memory_text(&b)?;
    let actor = code.bot_actor(&caller);
    let n = code.db.sql().write(|c| {
        let n = c.execute("UPDATE bot_memory SET text = ?, edited_by = ?, updated_at = ? WHERE bot_id = ? AND id = ?", params![text, actor, now(), bot.id, id])?;
        if n > 0 {
            audit(c, &o.id, Some(&bot.id), &actor, "memory.edit", &json!({ "memory": id }))?;
        }
        Ok::<_, code_sql::Error>(n)
    })?;
    if n == 0 {
        return Err(Error::NotFound(format!("memory {id}")));
    }
    Ok(Json(entry(&code, &bot.id, &id)?))
}

/// `POST …/bots/{handle}/memory/{id}/confirm` (`{owner_wide?}` → `MemoryEntry`): its admins vouch
/// for a note in their session: it loads as the bot's own, no longer fenced, and with `owner_wide`
/// in every repo (still never a private one in a public repo). Never a token's: an agent's would
/// vouch for what it just read.
async fn confirm(State(code): S, caller: Caller, via: Via, Path((owner, handle, id)): Path<(String, String, String)>, Body(b): Body) -> Result<Json<Value>> {
    let o = admin_owner(&code, &caller, &owner)?;
    let bot = bot_or_404(&code, &o, &handle)?;
    code.person_decides(&caller, via, "Confirming what a bot remembered", &memory_page(&o, &bot))?;
    let owner_wide = match b.get("owner_wide") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(w)) => *w,
        Some(_) => return Err(Error::Invalid("owner_wide is true or false".into())),
    };
    let actor = code.bot_actor(&caller);
    let n = code.db.sql().write(|c| {
        let n = c.execute(
            "UPDATE bot_memory SET untrusted = 0, confirmed_by = ?, updated_at = ?, repo_id = CASE WHEN ? = 1 THEN NULL ELSE repo_id END WHERE bot_id = ? AND id = ?",
            params![actor, now(), owner_wide as i64, bot.id, id],
        )?;
        if n > 0 {
            audit(c, &o.id, Some(&bot.id), &actor, "memory.confirm", &json!({ "memory": id, "owner_wide": owner_wide }))?;
        }
        Ok::<_, code_sql::Error>(n)
    })?;
    if n == 0 {
        return Err(Error::NotFound(format!("memory {id}")));
    }
    Ok(Json(entry(&code, &bot.id, &id)?))
}

/// `DELETE …/bots/{handle}/memory/{id}` (→ 204): its admins.
async fn forget(State(code): S, caller: Caller, Path((owner, handle, id)): Path<(String, String, String)>) -> Result<StatusCode> {
    let o = admin_owner(&code, &caller, &owner)?;
    let bot = bot_or_404(&code, &o, &handle)?;
    let actor = code.bot_actor(&caller);
    let n = code.db.sql().write(|c| {
        let n = c.execute("DELETE FROM bot_memory WHERE bot_id = ? AND id = ?", params![bot.id, id])?;
        if n > 0 {
            audit(c, &o.id, Some(&bot.id), &actor, "memory.delete", &json!({ "memory": id }))?;
        }
        Ok::<_, code_sql::Error>(n)
    })?;
    if n == 0 {
        return Err(Error::NotFound(format!("memory {id}")));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// One memory entry a turn loads.
pub(crate) struct Note {
    pub id: String,
    pub text: String,
    /// Written by a turn that held untrusted text, and not confirmed: the prompt fences it.
    pub untrusted: bool,
}

/// What [`load`] answers: the entries loaded, and what it skipped.
pub(crate) type Loaded = (Vec<Note>, Vec<Value>);

/// What a turn in `repo` loads of the bot's memory (§7.8), newest first within `budget` bytes:
/// the owner-wide entries and `repo`'s own (with no repo, the owner-wide only). A private entry
/// never loads in a public repo (it's listed in `skipped` as `private`); past the budget, the
/// oldest are skipped (`size`). Other repos' entries aren't this turn's. The caller takes the
/// bytes used.
pub(crate) fn load(code: &Code, bot_id: &str, repo: Option<&RepoRow>, budget: usize) -> Result<Loaded> {
    let rows: Vec<(String, String, bool, bool)> = code.db.sql().query(
        "SELECT id, text, private, untrusted FROM bot_memory WHERE bot_id = ? AND (repo_id IS NULL OR repo_id = ?) ORDER BY created_at DESC, id DESC LIMIT ?",
        params![bot_id, repo.map(|r| r.id.as_str()), MEMORY_ENTRIES],
        |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0, r.get::<_, i64>(3)? != 0)),
    )?;
    // No repo: a chat, which only the owner's members have.
    let public = repo.is_some_and(|r| r.visibility == Visibility::Public);
    let (mut out, mut skipped, mut left) = (Vec::new(), Vec::new(), budget);
    for (id, text, private, untrusted) in rows {
        if private && public {
            skipped.push(json!({ "what": id, "why": "private" }));
        } else if text.len() > left {
            skipped.push(json!({ "what": id, "why": "size" }));
            left = 0;
        } else {
            left -= text.len();
            out.push(Note { id, text, untrusted });
        }
    }
    Ok((out, skipped))
}

/// Inside a write at startup (`bot_memory_turns_fenced`): notes turns wrote before turns knew what
/// they held are untrusted, and the owner-wide ones become their turn's repo's.
pub(crate) fn fence_old_turns(c: &code_sql::Conn<'_>) -> code_sql::Result<()> {
    fence_turns(c, None)
}

/// The same of all that turns wrote, or since a time (in seconds) and of turns that hold outside
/// text, but for what an admin confirmed (`lower::switch_seen`).
pub(crate) fn fence_turns(c: &code_sql::Conn<'_>, since: Option<i64>) -> code_sql::Result<()> {
    let row = |r: &code_sql::Row<'_>| Ok((r.get(0)?, r.get(1)?));
    let rows: Vec<(String, String)> = match since {
        None => c.query("SELECT id, source FROM bot_memory", (), row)?,
        Some(at) => c.query("SELECT id, source FROM bot_memory WHERE untrusted = 0 AND confirmed_by IS NULL AND created_at >= ?", [at], row)?,
    };
    for (id, source) in rows {
        let source = parse_json(&source, json!({}));
        if source["kind"] != "turn" {
            continue;
        }
        let turn = source["turn"].as_str().unwrap_or_default();
        if since.is_some() && c.query_row("SELECT 1 FROM bot_turns WHERE id = ? AND COALESCE(untrusted, 0) = 0", [turn], |_| Ok(())).optional()?.is_some() {
            continue;
        }
        let repo: Option<String> =
            c.query_row("SELECT s.repo_id FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id WHERE t.id = ?", [turn], |r| r.get(0)).optional()?.flatten();
        c.execute("UPDATE bot_memory SET untrusted = 1, repo_id = COALESCE(repo_id, ?) WHERE id = ?", params![repo, id])?;
    }
    Ok(())
}
