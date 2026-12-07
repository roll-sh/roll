//! A bot's instructions and memory (docs/code/bots.md §7.8). Instructions are revisions: every
//! edit adds one, against the revision it was based on (`409 stale_rev` otherwise). Memory is short
//! notes the bot keeps (`remember`, from a turn) and its people edit, each with where it came
//! from; one learned in a private repo or a members-only chat is private and never loads in a
//! public repo. [`load`] is what a turn's prompt takes of it.

use super::api::{admin_owner, bot_or_404, member_owner};
use super::{BotRow, MAX_INSTRUCTIONS, audit, parse_json};
use crate::api::{Body, Q};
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
}

fn too_large(what: &str, max: usize) -> Error {
    Error::Coded(413, "too_large", format!("{what} is at most {} KiB.", max >> 10))
}

// ── instructions ──

fn instructions_json(code: &Code, bot_id: &str) -> Result<Value> {
    let rows: Vec<(i64, String, i64)> =
        code.db.sql().query("SELECT rev, edited_by, created_at FROM bot_instructions WHERE bot_id = ? ORDER BY rev DESC LIMIT ?", params![bot_id, REVISIONS], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    let text: String = code.db.sql().query_row("SELECT text FROM bot_instructions WHERE bot_id = ? ORDER BY rev DESC LIMIT 1", [bot_id], |r| r.get(0)).optional()?.unwrap_or_default();
    let name = |by: &str| code.owner_name_of(by);
    let (rev, by, at) = rows.first().cloned().unwrap_or((0, String::new(), 0));
    Ok(json!({
        "rev": rev, "text": text, "edited_by": if by.is_empty() { String::new() } else { name(&by) }, "created_at": at,
        "revisions": rows.iter().map(|(rev, by, at)| json!({ "rev": rev, "edited_by": name(by), "created_at": at })).collect::<Vec<_>>(),
    }))
}

/// `GET …/bots/{handle}/instructions` (→ `Instructions`): the latest text and the revisions.
async fn instructions(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>) -> Result<Json<Value>> {
    let o = member_owner(&code, &caller, &owner)?;
    let b = bot_or_404(&code, &o, &handle)?;
    Ok(Json(instructions_json(&code, &b.id)?))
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
    Ok(Json(instructions_json(&code, &bot.id)?))
}

// ── memory ──

const MEMORY_COLS: &str = "id, repo_id, text, private, source, created_at, updated_at, edited_by";

fn memory_json(code: &Code, r: &code_sql::Row<'_>) -> code_sql::Result<Value> {
    let repo: Option<String> = r.get(1)?;
    let source = parse_json(&r.get::<_, String>(4)?, json!({}));
    let source = match source["kind"].as_str() {
        Some("turn") => json!({ "kind": "turn", "turn": source["turn"], "session": source["session"] }),
        _ => json!({ "kind": "person", "user": code.owner_name_of(source["user"].as_str().unwrap_or_default()) }),
    };
    let edited_by: Option<String> = r.get(7)?;
    Ok(json!({
        "id": r.get::<_, String>(0)?,
        "repo": repo.as_deref().and_then(|id| code.db.repo_by_id(id).ok().flatten()).map(|r| r.full_name()),
        "text": r.get::<_, String>(2)?,
        "private": r.get::<_, i64>(3)? != 0,
        "source": source,
        "edited_by": edited_by.map(|e| code.owner_name_of(&e)),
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
    let has: bool = code.db.sql().query_row("SELECT EXISTS (SELECT 1 FROM bot_access WHERE bot_id = ? AND repo_id = ?)", params![bot.id, r.id], |row| row.get(0))?;
    if !has {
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
/// token), or its admins. Private when learned in a private repo or a members-only chat (the
/// turn's), or when it names a private repo. 429 `memory_full` past [`MEMORY_ENTRIES`].
async fn remember(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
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
    let (source, private) = match caller.bot() {
        Some(me) if me.bot.id == bot.id => {
            let turn = me.turn.as_deref().ok_or_else(|| Error::Forbidden("A bot remembers during a turn, with that turn's token.".into()))?;
            let found: Option<(String, Option<String>, String)> = code
                .db
                .sql()
                .query_row("SELECT s.id, s.repo_id, s.subject_kind FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id WHERE t.id = ?", [turn], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .optional()?;
            let (session, learned_in, kind) = found.ok_or_else(|| Error::Forbidden("This token's turn is gone.".into()))?;
            let in_private = learned_in.as_deref().and_then(|r| code.db.repo_by_id(r).ok().flatten()).is_some_and(|r| r.visibility == Visibility::Private);
            let members_chat = kind == "chat" && bot.visibility == "members";
            (json!({ "kind": "turn", "turn": turn, "session": session }), named_private || in_private || members_chat)
        }
        Some(_) => return Err(Error::Forbidden("Only the bot itself, or its admins, add to its memory.".into())),
        None if Code::manages(&caller, &o.id) => (json!({ "kind": "person", "user": code.bot_actor(&caller) }), named_private),
        None => return Err(Error::Forbidden(format!("Only {}'s admins add to a bot's memory.", o.name))),
    };
    let id = new_id("bmm");
    let actor = code.bot_actor(&caller);
    code.db.sql().write(|c| {
        let n: i64 = c.query_row("SELECT COUNT(*) FROM bot_memory WHERE bot_id = ?", [bot.id.as_str()], |r| r.get(0))?;
        if n >= MEMORY_ENTRIES {
            return Err(Error::Coded(429, "memory_full", format!("@{} keeps at most {MEMORY_ENTRIES} memories: forget some first.", bot.handle)));
        }
        let t = now();
        c.execute(
            "INSERT INTO bot_memory (id, bot_id, repo_id, text, private, source, created_at, updated_at, edited_by) VALUES (?, ?, ?, ?, ?, ?, ?, ?, NULL)",
            params![id, bot.id, repo.as_ref().map(|r| r.id.clone()), text, private as i64, source.to_string(), t, t],
        )?;
        audit(c, &o.id, Some(&bot.id), &actor, "memory.add", &json!({ "memory": id }))?;
        Ok(())
    })?;
    Ok((StatusCode::CREATED, Json(entry(&code, &bot.id, &id)?)))
}

/// `PATCH …/bots/{handle}/memory/{id}` (`{text}` → `MemoryEntry`): its admins.
async fn edit_memory(State(code): S, caller: Caller, Path((owner, handle, id)): Path<(String, String, String)>, Body(b): Body) -> Result<Json<Value>> {
    let o = admin_owner(&code, &caller, &owner)?;
    let bot = bot_or_404(&code, &o, &handle)?;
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

/// What a turn in `repo` loads of the bot's memory (§7.8), newest first within `budget` bytes:
/// the owner-wide entries and `repo`'s own. A private entry never loads in a public repo (it's
/// listed in `skipped` as `private`); past the budget, the oldest are skipped (`size`). Other
/// repos' entries aren't this turn's. `(entries, skipped)`; the caller takes the bytes used.
/// What [`load`] answers: the entries loaded (`(id, text)`), and what it skipped.
pub(crate) type Loaded = (Vec<(String, String)>, Vec<Value>);

pub(crate) fn load(code: &Code, bot_id: &str, repo: &RepoRow, budget: usize) -> Result<Loaded> {
    let rows: Vec<(String, String, bool)> = code.db.sql().query(
        "SELECT id, text, private FROM bot_memory WHERE bot_id = ? AND (repo_id IS NULL OR repo_id = ?) ORDER BY created_at DESC, id DESC LIMIT ?",
        params![bot_id, repo.id, MEMORY_ENTRIES],
        |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0)),
    )?;
    let public = repo.visibility == Visibility::Public;
    let (mut out, mut skipped, mut left) = (Vec::new(), Vec::new(), budget);
    for (id, text, private) in rows {
        if private && public {
            skipped.push(json!({ "what": id, "why": "private" }));
        } else if text.len() > left {
            skipped.push(json!({ "what": id, "why": "size" }));
            left = 0;
        } else {
            left -= text.len();
            out.push((id, text));
        }
    }
    Ok((out, skipped))
}
