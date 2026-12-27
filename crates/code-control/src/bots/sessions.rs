//! A bot's sessions as people and agents drive them (docs/code/bots.md §8.1): a person's one chat
//! with a bot (§2.1: its messages, a steer while their turn runs, stop, a fresh start, read), work
//! on a change or an issue (open, message, stop: §5.9), and the bot's terminal report (§7.6).
//! Each write that starts or stops work adds its `bot_inbox` row in the same write, and the
//! engine is woken after it.

use super::api::{bot_or_404, member_owner, session_view, turns_json};
use super::comments::{Kept, MAX_COMMENT, QUEUED, bot_author, comment_value, emit_comments, event};
use super::turn::{session_by_id, turn_by_id};
use super::{BotRow, bot_by_handle, json_list};
use crate::agents::automations::registry::wake_run;
use crate::api::Body;
use crate::db::now;
use crate::model::{OwnerKind, RepoRow};
use crate::webhooks::Promises;
use crate::{Caller, Code, Error, Result, new_id};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use code_sql::{OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;

type S = State<Arc<Code>>;

/// The turn states a report may still land on.
const REPORTABLE: &str = "'dispatching', 'running', 'waiting', 'stopping'";

fn cannot_summon(m: String) -> Error {
    Error::Coded(403, "cannot_summon", m)
}

/// Who asks, and within whose rights the turn acts (§7.2).
pub(crate) struct Asker {
    /// `own_…`, or a bot's id.
    pub by: String,
    pub principal: String,
    pub attended: bool,
}

pub(crate) fn asker(code: &Code, caller: &Caller, bot: &BotRow) -> Result<Asker> {
    if let Some(me) = caller.bot() {
        let allowed = json_list(&bot.allow);
        let named = format!("{}/{}", code.owner_name_of(&me.bot.owner_id), me.bot.handle);
        return match &me.principal {
            Some(p) if me.bot.id != bot.id && (allowed.contains(&me.bot.id) || allowed.contains(&named) || super::reports_to(bot, &me.bot)) => {
                Ok(Asker { by: me.bot.id.clone(), principal: p.clone(), attended: false })
            }
            _ => Err(cannot_summon(format!("@{} doesn't take work from @{}: its allow list would have to name it, or it would report to it.", bot.handle, me.bot.handle))),
        };
    }
    match caller {
        Caller::Owner { id, .. } if code.db.owner_by_id(id)?.is_some_and(|o| o.kind == OwnerKind::User) => Ok(Asker { by: id.clone(), principal: id.clone(), attended: true }),
        // A signed-in admin with a roll code owner asks as that person: their own chat, within
        // their own person's rights. The operator (its own token, a scoped one, an admin with no
        // owner): the operator's chat. Never the bot's maker's (docs/code/bots.md §5.14).
        Caller::Admin => {
            let p = super::acting_person(caller).unwrap_or_else(|| super::OPERATOR.into());
            Ok(Asker { by: p.clone(), principal: p, attended: true })
        }
        Caller::Anonymous => Err(Error::Unauthorized),
        _ => Err(cannot_summon("A bot takes work from a person or an allowed bot: use your own token.".into())),
    }
}

/// The subject a session is about: `(kind, id, repo)`, a change or an issue. Asking on one needs
/// a writer, and the bot must reach its repo within the asker's rights. A chat isn't a session
/// anyone opens: it's the bot's own route (`…/chat`).
fn subject_for(code: &Code, caller: &Caller, bot: &BotRow, a: &Asker, v: Option<&Value>) -> Result<(String, String, RepoRow)> {
    let v = v.ok_or_else(|| Error::Invalid("subject is required".into()))?;
    let kind = v["kind"].as_str().unwrap_or_default();
    if !matches!(kind, "change" | "work") {
        return Err(Error::Invalid(format!("subject.kind is change or work: talking to @{} is its chat (POST …/bots/{}/chat)", bot.handle, bot.handle)));
    }
    let rights = code.bot_caller_with(bot.clone(), None, Some(a.principal.clone()))?;
    let id = v["id"].as_str().filter(|s| !s.is_empty()).ok_or_else(|| Error::Invalid("subject.id is required for a change or an issue".into()))?;
    let (r, sid) = match kind {
        "change" => code.readable_change(caller, id).map(|(r, c)| (r, c.id))?,
        _ => code.readable_work(caller, id).map(|(r, w)| (r, w.id))?,
    };
    if !Code::team_writes(caller, &r) {
        return Err(cannot_summon(format!("Asking @{} on {} takes write access to it.", bot.handle, r.full_name())));
    }
    if rights.permission_on(&r).is_none() {
        return Err(cannot_summon(format!("@{} has no access to {}.", bot.handle, r.full_name())));
    }
    Ok((kind.to_string(), sid, r))
}

/// A chat's repo for a bot acting within `principal`'s rights now: its best (the repos it may
/// write first, then by name), or none. A chat needs no repo: with none, the bot talks and uses
/// roll's tools, with no checkout (§2.1).
pub(crate) fn chat_repo(code: &Code, bot: &BotRow, principal: &str) -> Result<Option<RepoRow>> {
    let rights = code.bot_caller_with(bot.clone(), None, Some(principal.to_string()))?;
    // Its space first (docs/code/bots.md §4.5), then the best repo in it, or none: an org's repo
    // comes into a person's chat only through a placement card or a subject, never because the
    // bot's access reaches it.
    let chosen: Option<String> = code
        .db
        .sql()
        .query_row("SELECT space FROM bot_sessions WHERE bot_id = ? AND subject_kind = 'chat' AND subject_id = ? AND open = 1", params![bot.id, principal], |r| r.get(0))
        .optional()?
        .flatten();
    let space = chosen.unwrap_or_else(|| super::place::chat_home(bot, principal));
    let mut access = rights.access.clone();
    access.within(&space);
    access.checkout(code)
}

fn message_of(b: &Value) -> Result<String> {
    let m = b.get("message").and_then(Value::as_str).map(str::trim).filter(|m| !m.is_empty()).ok_or_else(|| Error::Invalid("message is required".into()))?;
    if m.len() > MAX_COMMENT {
        return Err(Error::Coded(413, "too_large", format!("A message is at most {} KiB.", MAX_COMMENT >> 10)));
    }
    Ok(m.to_string())
}

fn key_of(b: &Value) -> Result<String> {
    match b.get("key") {
        Some(Value::String(k)) if !k.is_empty() && k.len() <= 200 => Ok(k.clone()),
        _ => Err(Error::Invalid("key is required: a string of at most 200 characters (the same key returns the same record)".into())),
    }
}

fn model_of(b: &Value) -> Result<Option<String>> {
    match b.get("model") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(m)) if !m.trim().is_empty() && m.len() <= 200 && !m.contains('\n') => Ok(Some(m.trim().to_string())),
        Some(_) => Err(Error::Invalid("model is a model id".into())),
    }
}

/// The bot's work session (on a change or an issue), for someone who may see it: its owner's
/// members, or a reader of its subject's repo. 404 otherwise, and for a chat: a chat is reached
/// by its own route, by its own person.
fn visible_session(code: &Code, caller: &Caller, owner: &str, handle: &str, id: &str) -> Result<(BotRow, super::turn::SessionRow, Option<RepoRow>)> {
    let o = code.owner_or_404(owner)?;
    let not_found = || Error::NotFound(format!("session {id}"));
    let b = bot_by_handle(code.db.sql(), &o.id, handle)?.ok_or_else(not_found)?;
    let s = session_by_id(code.db.sql(), id)?.filter(|s| s.subject_kind != "chat").ok_or_else(not_found)?;
    let bot_of: String = code.db.sql().query_row("SELECT bot_id FROM bot_sessions WHERE id = ?", [id], |r| r.get(0))?;
    if bot_of != b.id {
        return Err(not_found());
    }
    let repo = s.repo_id.as_deref().map(|r| code.db.repo_by_id(r)).transpose()?.flatten();
    let reads = repo.as_ref().is_some_and(|r| Code::can_read(caller, r));
    if !(Code::bot_member(caller, &o.id) || reads) {
        return Err(match caller {
            Caller::Anonymous => Error::Unauthorized,
            _ => not_found(),
        });
    }
    Ok((b, s, repo))
}

/// A new session on a change or an issue and its first turn, as one write: its tracking comment,
/// the turn (keyed by its source, so the same key opens nothing twice) and its inbox row. The
/// owner's engine is woken after it.
pub(crate) struct Opening<'a> {
    pub bot: &'a BotRow,
    /// `change` or `work`.
    pub kind: &'a str,
    /// The change's or issue's id.
    pub subject: &'a str,
    pub repo: &'a RepoRow,
    /// `chat`, `webhook`.
    pub origin: &'a str,
    /// The asker (`own_…`, a bot's id); `None` when no one is waiting.
    pub asked_by: Option<&'a str>,
    pub principal: &'a str,
    pub attended: bool,
    pub message: &'a str,
    pub model: Option<String>,
    pub key: &'a str,
}

/// [`Opening`] done: the session's id, and whether it's new.
pub(crate) fn open_session(code: &Code, o: &Opening<'_>) -> Result<(String, bool)> {
    let (session, tracking, turn) = (new_id("bss"), new_id("cmt"), new_id("btn"));
    let (bot, kind, r, sid) = (o.bot, o.kind, o.repo, o.subject);
    let repo = r.full_name();
    let made = code.db.sql().write(|c| -> Result<(String, bool, Vec<Kept>, Promises)> {
        let mut promised = Promises::default();
        if let Some(again) = c.query_row("SELECT session_id FROM bot_turns WHERE key = ?", [o.key], |r| r.get::<_, String>(0)).optional()? {
            return Ok((again, false, vec![], promised));
        }
        if let Some(open) = c
            .query_row("SELECT id FROM bot_sessions WHERE bot_id = ? AND subject_kind = ? AND subject_id = ? AND open = 1", params![bot.id, kind, sid], |r| r.get::<_, String>(0))
            .optional()?
        {
            return Err(Error::Coded(409, "session_open", format!("@{} has an open session on this already: {open}. Message it instead.", bot.handle)));
        }
        let t = now();
        c.execute(
            "INSERT INTO bot_sessions (id, bot_id, subject_kind, subject_id, repo_id, started_by, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![session, bot.id, kind, sid, r.id, o.principal, t, t],
        )?;
        let mut kept = Vec::new();
        c.execute(
            "INSERT INTO comments (id, subject_kind, subject_id, repo_id, author, body, tracking, acks, created_at) VALUES (?, ?, ?, ?, ?, ?, 1, '[]', ?)",
            params![tracking, kind, sid, r.id, bot.id, QUEUED, t],
        )?;
        c.execute("UPDATE bot_sessions SET tracking = ? WHERE id = ?", params![tracking, session])?;
        let v = comment_value(&tracking, kind, sid, &repo, bot_author(code, bot, Some(&r.owner_id)), QUEUED, true, json!([]), t, None);
        let e = event("created", &v);
        promised.promise(c, &r.id, "comment", &tracking, Some(&e))?;
        kept.push(Kept::Comment(r.id.clone(), e));
        c.execute(
            "INSERT INTO bot_turns (id, session_id, seq, key, origin, asked_by, principal, attended, message, model, state, created_at) VALUES (?, ?, 1, ?, ?, ?, ?, ?, ?, ?, 'queued', ?)",
            params![turn, session, o.key, o.origin, o.asked_by, o.principal, o.attended as i64, o.message, o.model, t],
        )?;
        crate::mcp_flow::hand(c, &turn)?;
        c.wake("roll_automations");
        c.execute(
            "INSERT INTO bot_inbox (owner_id, bot_id, key, kind, payload, created_at) VALUES (?, ?, ?, 'chat', ?, ?) ON CONFLICT (key) DO NOTHING",
            params![bot.owner_id, bot.id, o.key, json!({ "session": session, "turn": turn }).to_string(), t],
        )?;
        kept.extend(super::events::turn(c, &mut promised, &session, "session.opened", Some(&turn))?);
        Ok((session.clone(), true, kept, promised))
    })?;
    let (id, new, kept, mut promised) = made;
    if new {
        emit_comments(code, &mut promised, kept);
        code.wake_automations(&bot.owner_id);
        code.push_bot_session(&id);
    }
    Ok((id, new))
}

/// `POST /v1/code/agents/{owner}/bots/{handle}/sessions` (`SessionCreate` → `Session`): work on a
/// change or an issue.
pub(crate) async fn create(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let o = member_owner(&code, &caller, &owner)?;
    let bot = bot_or_404(&code, &o, &handle)?;
    let a = asker(&code, &caller, &bot)?;
    let (kind, subject, r) = subject_for(&code, &caller, &bot, &a, b.get("subject"))?;
    let message = message_of(&b)?;
    let key = key_of(&b)?;
    let model = model_of(&b)?.or(bot.model.clone());
    let turn_key = format!("session:{}:{}:{key}", bot.id, a.by);
    let opening = Opening {
        bot: &bot,
        kind: &kind,
        subject: &subject,
        repo: &r,
        origin: "chat",
        asked_by: Some(&a.by),
        principal: &a.principal,
        attended: a.attended,
        message: &message,
        model,
        key: &turn_key,
    };
    let (id, new) = open_session(&code, &opening)?;
    let v = session_view(&code, &caller, &bot, &id)?.or(session_view(&code, &Caller::Admin, &bot, &id)?).ok_or_else(|| Error::NotFound(format!("session {id}")))?;
    Ok((if new { StatusCode::CREATED } else { StatusCode::OK }, Json(v)))
}

/// Inside a write: a steer for `by`'s turn under way in `session`, when there is one (sent on its
/// next step): the turn's id. Only a turn whose run has started: one still dispatching can yet be
/// held or refused, and a steer on it would be lost with it, so the message is a turn of its own.
/// Nor one whose report is in: it's over (§7.6), so a steer would be read by no one, and the
/// person's message is the next turn, which waits for that run to wind down.
#[allow(clippy::too_many_arguments)]
fn steer_on(c: &code_sql::Conn<'_>, bot: &BotRow, session: &str, by: &str, message: &str, key: &str, direct: bool, lowering: bool) -> Result<Option<String>> {
    // A token's message must never steer a signed-in chat with the person's extra rights.
    let steering: Option<(String, Option<String>)> = c
        .query_row(
            "SELECT id, steers FROM bot_turns WHERE session_id = ? AND asked_by = ? AND direct_chat = ? AND state IN ('running', 'waiting') AND report IS NULL ORDER BY seq DESC LIMIT 1",
            params![session, by, direct as i64],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((turn, steers)) = steering else { return Ok(None) };
    // Only the same person's words, with the same credential's reach, steer it: the operator's chat
    // is several askers', a turn works for the person recorded as asking it, and a narrow token's
    // words never steer a wider turn (§5.14). Another's message is a turn of its own.
    if crate::mcp_flow::person_row(c, &turn)? != crate::mcp_flow::asking_person() || crate::mcp_flow::within_row(c, &turn)? != crate::mcp_flow::asking_within() {
        return Ok(None);
    }
    let t = now();
    let mut list: Vec<Value> = steers.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
    if !list.iter().any(|s| s["key"] == key) {
        // A question can arrive while a person is typing. A steer cannot answer it. Keep the
        // draft on the client so they can see the question before answering it by id.
        let asking = c.query_row(
            "SELECT 1 FROM bot_requests WHERE session_id = ? AND turn_id = ? AND kind = 'question' AND state = 'open' LIMIT 1",
            params![session, turn],
            |_| Ok(()),
        ).optional()?.is_some();
        if asking {
            return Err(Error::Coded(409, "answer_required", format!("@{} just asked a question. Check it before sending your reply.", bot.handle)));
        }
        // Words from a token that read outside text are outside text: they reach the turn only once
        // its threads in full_access ask before a command (`lower::before_outside`, docs/code/bots.md
        // "Its own sandbox").
        // (With full access on; off, the steer is kept as it always was.)
        let mut steer = json!({ "text": message, "by": by, "at": t, "key": key });
        if lowering {
            steer["outside"] = json!(crate::mcp_flow::handed_untrusted().is_some());
        }
        list.push(steer);
        c.execute("UPDATE bot_turns SET steers = ? WHERE id = ?", params![Value::Array(list).to_string(), turn])?;
    }
    // The running turn reads these words now: its token takes the sender's marks, and outside
    // text among them holds the turn for good (`bot_turns.untrusted`), whatever full access says.
    crate::mcp_flow::hand_marks(c, &turn)?;
    if crate::mcp_flow::handed_untrusted().is_some() {
        c.execute("UPDATE bot_turns SET untrusted = 1 WHERE id = ?", [turn.as_str()])?;
    }
    c.wake("roll_automations");
    c.execute(
        "INSERT INTO bot_inbox (owner_id, bot_id, key, kind, payload, created_at) VALUES (?, ?, ?, 'steer', ?, ?) ON CONFLICT (key) DO NOTHING",
        params![bot.owner_id, bot.id, format!("steer:{key}"), json!({ "session": session, "turn": turn }).to_string(), t],
    )?;
    c.execute("UPDATE bot_sessions SET updated_at = ? WHERE id = ?", params![t, session])?;
    Ok(Some(turn))
}

/// `POST …/sessions/{id}/messages` (`{message, model, key}` → `Turn`): a steer while the same
/// asker's turn is under way (sent on its next step), else a new queued turn.
pub(crate) async fn message(State(code): S, caller: Caller, Path((owner, handle, id)): Path<(String, String, String)>, Body(b): Body) -> Result<Json<Value>> {
    let (bot, s, repo) = visible_session(&code, &caller, &owner, &handle, &id)?;
    let a = asker(&code, &caller, &bot)?;
    if let Some(r) = &repo
        && !Code::team_writes(&caller, r)
    {
        return Err(cannot_summon(format!("Asking @{} on {} takes write access to it.", bot.handle, r.full_name())));
    }
    if !s.open {
        return Err(Error::Coded(409, "session_closed", "This session has ended: ask the bot again to open a new one.".into()));
    }
    let message = message_of(&b)?;
    let key = key_of(&b)?;
    let model = model_of(&b)?.or(bot.model.clone());
    let turn_key = format!("message:{}:{}:{key}", s.id, a.by);
    let new_turn = new_id("btn");
    // Read before the write (its own query): whether roll's barrier runs.
    let lowering = crate::bots::lower::active(&code);
    let (turn, kept, mut promised) = code.db.sql().write(|c| -> Result<(String, Vec<Kept>, Promises)> {
        if let Some(again) = c.query_row("SELECT id FROM bot_turns WHERE key = ?", [turn_key.as_str()], |r| r.get::<_, String>(0)).optional()? {
            return Ok((again, vec![], Promises::default()));
        }
        let open: bool = c.query_row("SELECT open = 1 FROM bot_sessions WHERE id = ?", [s.id.as_str()], |r| r.get(0))?;
        if !open {
            return Err(Error::Coded(409, "session_closed", "This session has ended: ask the bot again to open a new one.".into()));
        }
        if let Some(turn) = steer_on(c, &bot, &s.id, &a.by, &message, &turn_key, false, lowering)? {
            return Ok((turn, vec![], Promises::default()));
        }
        let t = now();
        let seq: i64 = c.query_row("SELECT COALESCE(MAX(seq), 0) + 1 FROM bot_turns WHERE session_id = ?", [s.id.as_str()], |r| r.get(0))?;
        c.execute(
            "INSERT INTO bot_turns (id, session_id, seq, key, origin, asked_by, principal, attended, message, model, state, created_at) VALUES (?, ?, ?, ?, 'chat', ?, ?, ?, ?, ?, 'queued', ?)",
            params![new_turn, s.id, seq, turn_key, a.by, a.principal, a.attended as i64, message, model, t],
        )?;
        crate::mcp_flow::hand(c, &new_turn)?;
        c.wake("roll_automations");
        c.execute(
            "INSERT INTO bot_inbox (owner_id, bot_id, key, kind, payload, created_at) VALUES (?, ?, ?, 'message', ?, ?) ON CONFLICT (key) DO NOTHING",
            params![bot.owner_id, bot.id, turn_key, json!({ "session": s.id, "turn": new_turn }).to_string(), t],
        )?;
        c.execute("UPDATE bot_sessions SET updated_at = ? WHERE id = ?", params![t, s.id])?;
        let mut promised = Promises::default();
        let kept = super::events::turn(c, &mut promised, &s.id, "turn.queued", Some(&new_turn))?.into_iter().collect();
        Ok((new_turn.clone(), kept, promised))
    })?;
    emit_comments(&code, &mut promised, kept);
    code.wake_automations(&bot.owner_id);
    code.push_bot_session(&s.id);
    let v = turns_json(&code, &s.id, Some(&turn))?.into_iter().next().ok_or_else(|| Error::NotFound(format!("turn {turn}")))?;
    Ok(Json(v))
}

// ── a person's chat with a bot (§2.1) ──

/// A turn in a person's chat with a bot: the chat is made the first time; a message while the
/// same asker's turn runs steers it; anything else queues behind the chat's other turns.
pub(crate) struct ChatAsk<'a> {
    pub bot: &'a BotRow,
    /// Whose chat: the person (`own_…`), or the bot that asks.
    pub person: &'a str,
    /// Who asked; `None` when no one is waiting (a scheduled ask).
    pub asked_by: Option<&'a str>,
    pub principal: &'a str,
    pub attended: bool,
    /// The person themselves asked in their signed-in chat. Never inherited by another turn.
    pub direct: bool,
    /// `chat`, `schedule`.
    pub origin: &'a str,
    pub message: &'a str,
    pub model: Option<String>,
    pub key: &'a str,
    /// The routine that asks (a scheduled ask): its turn starts with what the routine holds
    /// (`mcp_flow::hand_on`), handed in the write that queues it, before it can start; and its
    /// repo and standing approvals (§5.12).
    pub routine: Option<&'a str>,
    /// The turn this one carries on (§5.12, a parked ask's yes): its person, what it was asked
    /// within and its marks, not the routine's (whose maker may have changed since).
    pub carries: Option<&'a str>,
}

/// What [`chat_send`] did: the chat, its turn (a new one, or the one steered or asked before
/// with the same key), and whether a turn was queued now.
pub(crate) struct Sent {
    pub session: String,
    pub turn: String,
    pub new: bool,
}

/// The bot's chat with `person`, if they have one.
pub(crate) fn chat_of(db: &code_sql::Db, bot_id: &str, person: &str) -> code_sql::Result<Option<String>> {
    db.query_row("SELECT id FROM bot_sessions WHERE bot_id = ? AND subject_kind = 'chat' AND subject_id = ? AND open = 1", params![bot_id, person], |r| r.get(0)).optional()
}

/// Inside a write: the person's chat with a bot, begun (as `made`) when they have none, and whether
/// it's new.
pub(crate) fn chat_on(c: &code_sql::Conn<'_>, bot: &str, person: &str, repo: Option<&str>, made: &str) -> code_sql::Result<(String, bool)> {
    let found: Option<String> = c.query_row("SELECT id FROM bot_sessions WHERE bot_id = ? AND subject_kind = 'chat' AND subject_id = ? AND open = 1", params![bot, person], |r| r.get(0)).optional()?;
    if let Some(s) = found {
        return Ok((s, false));
    }
    let t = now();
    c.execute(
        "INSERT INTO bot_sessions (id, bot_id, subject_kind, subject_id, repo_id, started_by, created_at, updated_at) VALUES (?, ?, 'chat', ?, ?, ?, ?, ?)",
        params![made, bot, person, repo, person, t, t],
    )?;
    Ok((made.to_string(), true))
}

/// Inside a write: where a card for `person` that no turn of their chat with a bot asked for goes:
/// that chat ([`chat_on`]), at its last turn that ended. Never one that parked: what's open on it is
/// what it waits for, and its routine's next firing with it.
pub(crate) fn card_place(c: &code_sql::Conn<'_>, bot: &str, person: &str, repo: Option<&str>, made: &str) -> code_sql::Result<(String, Option<String>)> {
    let (session, _) = chat_on(c, bot, person, repo, made)?;
    let turn = c
        .query_row(
            "SELECT id FROM bot_turns WHERE session_id = ? AND ended_at IS NOT NULL AND COALESCE(reason, '') <> ? ORDER BY seq DESC LIMIT 1",
            [session.as_str(), super::parked::PARKED],
            |r| r.get(0),
        )
        .optional()?;
    Ok((session, turn))
}

/// [`ChatAsk`], in one write; the owner's engine is woken after it.
pub(crate) fn chat_send(code: &Code, a: &ChatAsk<'_>) -> Result<Sent> {
    let repo = chat_repo(code, a.bot, a.principal)?;
    let made = new_id("bss");
    // Read before the write (its own query): whether roll's barrier runs.
    let lowering = crate::bots::lower::active(code);
    let (sent, kept, mut promised) = code.db.sql().write(|c| -> Result<(Sent, Vec<Kept>, Promises)> {
        if let Some((turn, session)) = c.query_row("SELECT id, session_id FROM bot_turns WHERE key = ?", [a.key], |r| Ok((r.get(0)?, r.get(1)?))).optional()? {
            return Ok((Sent { session, turn, new: false }, vec![], Promises::default()));
        }
        let t = now();
        let (session, new_chat) = chat_on(c, &a.bot.id, a.person, repo.as_ref().map(|r| r.id.as_str()), &made)?;
        if let Some(by) = a.asked_by
            && let Some(turn) = steer_on(c, a.bot, &session, by, a.message, a.key, a.direct, lowering)?
        {
            if by == a.person {
                c.execute(MARK_READ, params![t, session])?;
            }
            return Ok((Sent { session, turn, new: false }, vec![], Promises::default()));
        }
        let mut promised = Promises::default();
        let (turn, event) = queue_chat_turn(c, &mut promised, &session, new_chat, a)?;
        Ok((Sent { session, turn, new: true }, event.into_iter().collect(), promised))
    })?;
    emit_comments(code, &mut promised, kept);
    code.wake_automations(&a.bot.owner_id);
    code.push_bot_session(&sent.session);
    Ok(sent)
}

/// Append a new turn and its wake-up to this chat in the caller's write. A reply to a question
/// takes this path too, even if another turn is running. The repo is chosen at dispatch.
pub(crate) fn queue_chat_turn(c: &code_sql::Conn<'_>, promised: &mut Promises, session: &str, new_chat: bool, a: &ChatAsk<'_>) -> code_sql::Result<(String, Option<Kept>)> {
    let turn = new_id("btn");
    let t = now();
    if a.asked_by == Some(a.person) {
        c.execute(MARK_READ, params![t, session])?;
    }
    let seq: i64 = c.query_row("SELECT COALESCE(MAX(seq), 0) + 1 FROM bot_turns WHERE session_id = ?", [session], |r| r.get(0))?;
    c.execute(
        "INSERT INTO bot_turns (id, session_id, seq, key, origin, asked_by, principal, attended, direct_chat, message, model, state, created_at, routine) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'queued', ?, ?)",
        params![turn, session, seq, a.key, a.origin, a.asked_by, a.principal, a.attended as i64, a.direct as i64, a.message, a.model, t, a.routine],
    )?;
    match (a.carries, a.routine) {
        // A carry-on works for whom the turn it carries on did, within what that turn was asked.
        (Some(from), _) => {
            crate::mcp_flow::hand_marks(c, &turn)?;
            crate::mcp_flow::hand_on(c, from, &turn)?;
        }
        // A routine's turn is its maker's (its principal), whoever runs it now: only the marks of
        // the request, and what the routine holds.
        (None, Some(routine)) => {
            crate::mcp_flow::hand_marks(c, &turn)?;
            crate::mcp_flow::hand_on(c, routine, &turn)?;
        }
        (None, None) => crate::mcp_flow::hand(c, &turn)?,
    }
    c.wake("roll_automations");
    c.execute(
        "INSERT INTO bot_inbox (owner_id, bot_id, key, kind, payload, created_at) VALUES (?, ?, ?, 'chat', ?, ?) ON CONFLICT (key) DO NOTHING",
        params![a.bot.owner_id, a.bot.id, a.key, json!({ "session": session, "turn": turn }).to_string(), t],
    )?;
    c.execute("UPDATE bot_sessions SET updated_at = ? WHERE id = ?", params![t, session])?;
    let event = super::events::turn(c, promised, session, if new_chat { "session.opened" } else { "turn.queued" }, Some(&turn))?;
    Ok((turn, event))
}

/// A chat read up to now (`?1` the time, `?2` the chat): the time, and the newest turn that had
/// ended by then, which tells a reply in the same second from one before it.
const MARK_READ: &str = "UPDATE bot_sessions SET read_at = ?1, read_seq = (SELECT COALESCE(MAX(seq), 0) FROM bot_turns WHERE session_id = ?2 AND ended_at IS NOT NULL) WHERE id = ?2";

/// `?before=<seq>&limit=<n>`: a page of a chat's turns, the newest before `before`.
#[derive(serde::Deserialize)]
pub(crate) struct ChatPage {
    before: Option<i64>,
    limit: Option<i64>,
}

/// The bot, and the caller as its asker (whose chat it is).
fn chat_caller(code: &Code, caller: &Caller, owner: &str, handle: &str) -> Result<(BotRow, Asker)> {
    let o = member_owner(code, caller, owner)?;
    let bot = bot_or_404(code, &o, handle)?;
    let a = asker(code, caller, &bot)?;
    Ok((bot, a))
}

/// `GET /v1/code/agents/{owner}/bots/{handle}/chat` (→ `Chat`): the caller's chat with the bot, its
/// newest turns first in pages (`before`, `limit`); an empty chat before their first message.
pub(crate) async fn chat(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>, crate::api::Q(q): crate::api::Q<ChatPage>) -> Result<Json<Value>> {
    let (bot, a) = chat_caller(&code, &caller, &owner, &handle)?;
    let page = super::api::Page::chat(q.before, q.limit);
    Ok(Json(super::api::chat_view(&code, &caller, &bot, &a.by, page)?))
}

/// `POST …/chat` (`{message, model, key}` → `Turn`): a message to the bot in the caller's chat. 201
/// when it queued a turn; 200 when it steered the caller's turn under way, or the key was sent
/// before.
pub(crate) async fn chat_post(State(code): S, caller: Caller, via: crate::api::Via, Path((owner, handle)): Path<(String, String)>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let (bot, a) = chat_caller(&code, &caller, &owner, &handle)?;
    let message = message_of(&b)?;
    let key = key_of(&b)?;
    let model = model_of(&b)?.or(bot.model.clone());
    let key = format!("chat:{}:{}:{key}", bot.id, a.by);
    let direct = Code::in_person(&caller, via);
    let ask = ChatAsk { bot: &bot, person: &a.by, asked_by: Some(&a.by), principal: &a.principal, attended: a.attended, direct, origin: "chat", message: &message, model, key: &key, routine: None, carries: None };
    let sent = chat_send(&code, &ask)?;
    let v = turns_json(&code, &sent.session, Some(&sent.turn))?.into_iter().next().ok_or_else(|| Error::NotFound(format!("turn {}", sent.turn)))?;
    Ok((if sent.new { StatusCode::CREATED } else { StatusCode::OK }, Json(v)))
}

/// `POST …/chat/stop` (→ `Chat`): the caller's chat's turn under way is interrupted and what's
/// queued behind it doesn't start; the chat stays, and the next message starts a new turn.
pub(crate) async fn chat_stop(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>) -> Result<Json<Value>> {
    let (bot, a) = chat_caller(&code, &caller, &owner, &handle)?;
    if let Some(s) = chat_of(code.db.sql(), &bot.id, &a.by)? {
        code.stop_session(&s, &code.bot_actor(&caller)).await?;
    }
    Ok(Json(super::api::chat_view(&code, &caller, &bot, &a.by, super::api::Page::chat(None, None))?))
}

/// `POST …/chat/read` (→ 204): the caller has read their chat up to now (its `unread` is 0). One
/// write, no event.
pub(crate) async fn chat_read(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>) -> Result<StatusCode> {
    let (bot, a) = chat_caller(&code, &caller, &owner, &handle)?;
    if let Some(s) = chat_of(code.db.sql(), &bot.id, &a.by)? {
        let t = now();
        code.db.sql().execute(MARK_READ, params![t, s])?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The most fresh starts a chat keeps (the oldest go).
const FRESH_KEPT: usize = 50;

/// `POST …/chat/fresh` (→ `Chat`): the chat's next turn begins a new conversation with the bot,
/// with nothing said before; the transcript stays, and `fresh` marks where (after the newest turn
/// that started). Nothing new when nothing has run since the last fresh start.
pub(crate) async fn chat_fresh(State(code): S, caller: Caller, Path((owner, handle)): Path<(String, String)>) -> Result<Json<Value>> {
    let (bot, a) = chat_caller(&code, &caller, &owner, &handle)?;
    if let Some(s) = chat_of(code.db.sql(), &bot.id, &a.by)? {
        let marked = code.db.sql().write(|c| -> code_sql::Result<bool> {
            let after: i64 = c.query_row("SELECT COALESCE(MAX(seq), 0) FROM bot_turns WHERE session_id = ? AND state NOT IN ('queued', 'held')", [s.as_str()], |r| r.get(0))?;
            let fresh: String = c.query_row("SELECT fresh FROM bot_sessions WHERE id = ?", [s.as_str()], |r| r.get(0))?;
            let mut list: Vec<Value> = serde_json::from_str(&fresh).unwrap_or_default();
            if after == 0 || list.last().and_then(|m| m["after"].as_i64()) == Some(after) {
                return Ok(false);
            }
            list.push(json!({ "at": now(), "after": after }));
            let list = list.split_off(list.len().saturating_sub(FRESH_KEPT));
            c.execute("UPDATE bot_sessions SET fresh = ?, space = NULL, updated_at = ? WHERE id = ?", params![Value::Array(list).to_string(), now(), s])?;
            Ok(true)
        })?;
        if marked {
            code.push_bot_session(&s);
        }
    }
    Ok(Json(super::api::chat_view(&code, &caller, &bot, &a.by, super::api::Page::chat(None, None))?))
}

/// Inside a write at startup (`bot_chats_one_per_person`): each person's chat sessions with a bot
/// (and test chats, gone with the dashboard's test step) become one chat, the newest, with every
/// turn in order (oldest session first) and the older sessions' requests and chat-thread bindings,
/// read up to now.
pub(crate) fn fold_chats(c: &code_sql::Conn<'_>) -> code_sql::Result<()> {
    let people: Vec<(String, String)> = c.query("SELECT DISTINCT bot_id, started_by FROM bot_sessions WHERE subject_kind IN ('chat', 'test')", (), |r| Ok((r.get(0)?, r.get(1)?)))?;
    for (bot, person) in people {
        let sessions: Vec<String> =
            c.query("SELECT id FROM bot_sessions WHERE bot_id = ? AND started_by = ? AND subject_kind IN ('chat', 'test') ORDER BY created_at, id", params![bot, person], |r| r.get(0))?;
        let Some(keep) = sessions.last().cloned() else { continue };
        let mut turns: Vec<String> = Vec::new();
        for s in &sessions {
            turns.extend(c.query::<String>("SELECT id FROM bot_turns WHERE session_id = ? ORDER BY seq", [s.as_str()], |r| r.get(0))?);
        }
        // Out of the way of `(session_id, seq)` first, then numbered in order.
        for t in &turns {
            c.execute("UPDATE bot_turns SET seq = -seq - 1000000 WHERE id = ?", [t.as_str()])?;
        }
        for (i, t) in turns.iter().enumerate() {
            c.execute("UPDATE bot_turns SET session_id = ?, seq = ? WHERE id = ?", params![keep, i as i64 + 1, t])?;
        }
        for s in sessions.iter().filter(|s| **s != keep) {
            c.execute("UPDATE bot_requests SET session_id = ? WHERE session_id = ?", params![keep, s])?;
            c.execute("UPDATE chat_bot_threads SET session_id = ? WHERE session_id = ?", params![keep, s])?;
            c.execute("UPDATE bot_schedules SET last_session = ? WHERE last_session = ?", params![keep, s])?;
            c.execute("DELETE FROM bot_sessions WHERE id = ?", [s.as_str()])?;
        }
        c.execute("UPDATE bot_sessions SET subject_kind = 'chat', subject_id = ?, open = 1, ended = NULL WHERE id = ?", params![person, keep])?;
        // What was said before is read: the old chats were each read where they were had.
        c.execute(MARK_READ, params![now(), keep])?;
    }
    Ok(())
}

/// `POST …/sessions/{id}/stop` (→ `Session`): a writer of its subject's repo, one of the owner's
/// members, or someone who asked it.
pub(crate) async fn stop(State(code): S, caller: Caller, Path((owner, handle, id)): Path<(String, String, String)>) -> Result<Json<Value>> {
    let (bot, s, repo) = visible_session(&code, &caller, &owner, &handle, &id)?;
    let by = code.bot_actor(&caller);
    let asked: bool = code.db.sql().query_row("SELECT EXISTS (SELECT 1 FROM bot_turns WHERE session_id = ? AND asked_by = ?)", params![s.id, by], |r| r.get(0))?;
    let writer = repo.as_ref().is_some_and(|r| Code::team_writes(&caller, r));
    if !(Code::bot_member(&caller, &bot.owner_id) || writer || asked) {
        return Err(Error::Forbidden(format!("Stopping @{} here takes write access, or being one of its owner's people.", bot.handle)));
    }
    code.stop_session(&s.id, &by).await?;
    let v = session_view(&code, &caller, &bot, &s.id)?.ok_or_else(|| Error::NotFound(format!("session {id}")))?;
    Ok(Json(v))
}

fn not_your_turn() -> Error {
    Error::Coded(409, "not_your_turn", "This token's turn isn't this session's turn under way.".into())
}

/// The `Report` a bot ends its turn with (§10.6), checked.
fn report_of(b: &Value) -> Result<Value> {
    let bad = |m: &str| Error::Invalid(m.into());
    let status = b.get("status").and_then(Value::as_str).filter(|s| matches!(*s, "done" | "failed" | "needs_input")).ok_or_else(|| bad("status is done, failed or needs_input"))?;
    let summary = b.get("summary").and_then(Value::as_str).ok_or_else(|| bad("summary is required"))?;
    if summary.len() > MAX_COMMENT {
        return Err(Error::Coded(413, "too_large", format!("A summary is at most {} KiB.", MAX_COMMENT >> 10)));
    }
    let changed = match b.get("changed") {
        None | Some(Value::Null) => Value::Null,
        Some(c) => {
            let branch = c.get("branch").and_then(Value::as_str).filter(|s| !s.is_empty() && s.len() <= 255).ok_or_else(|| bad("changed.branch is a branch name"))?;
            let commits = c.get("commits").and_then(Value::as_u64).ok_or_else(|| bad("changed.commits is a count"))?;
            let pushed = c.get("pushed").and_then(Value::as_bool).ok_or_else(|| bad("changed.pushed is true or false"))?;
            json!({ "branch": branch, "commits": commits, "pushed": pushed })
        }
    };
    let left: Vec<String> = match b.get("left") {
        None | Some(Value::Null) => vec![],
        Some(Value::Array(l)) if l.len() <= 50 => l.iter().map(|v| v.as_str().filter(|s| s.len() <= 2000).map(str::to_string).ok_or_else(|| bad("left is a list of short strings"))).collect::<Result<_>>()?,
        Some(_) => return Err(bad("left is a list of at most 50 strings")),
    };
    Ok(json!({ "status": status, "summary": summary, "changed": changed, "left": left }))
}

/// `POST …/sessions/{id}/report` (`Report` → 204): the bot's terminal call, with its turn's own
/// token only. It wakes `bot.report`, which ends the turn at it (§7.6).
pub(crate) async fn report(State(code): S, caller: Caller, Path((owner, handle, id)): Path<(String, String, String)>, Body(b): Body) -> Result<StatusCode> {
    let Some(me) = caller.bot() else { return Err(Error::Forbidden("Only a bot's turn reports, with its own token.".into())) };
    let o = code.owner_or_404(&owner)?;
    let bot = bot_by_handle(code.db.sql(), &o.id, &handle)?.ok_or_else(|| Error::NotFound(format!("bot {owner}/{handle}")))?;
    let turn = me.turn.as_deref().filter(|_| bot.id == me.bot.id).ok_or_else(not_your_turn)?;
    let t = turn_by_id(code.db.sql(), turn)?.filter(|t| t.session == id).ok_or_else(not_your_turn)?;
    let rep = report_of(&b)?;
    let woke = code.db.sql().write(|c| -> Result<bool> {
        let n = c.execute(&format!("UPDATE bot_turns SET report = ? WHERE id = ? AND state IN ({REPORTABLE})"), params![rep.to_string(), t.id])?;
        if n == 0 {
            return Err(not_your_turn());
        }
        let run: Option<String> = c.query_row("SELECT automation_run FROM bot_turns WHERE id = ?", [t.id.as_str()], |r| r.get(0))?;
        Ok(match run {
            Some(run) => wake_run(c, &run)?,
            None => false,
        })
    })?;
    if woke {
        code.wake_automations(&bot.owner_id);
    }
    Ok(StatusCode::NO_CONTENT)
}
