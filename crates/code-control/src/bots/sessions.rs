//! A bot's sessions as people and agents drive them (docs/code/bots.md §8.1): open one (a chat,
//! or on a change or an issue), message it (a steer while the same person's turn runs, else a new
//! turn), stop it (§5.9), and the bot's terminal report (§7.6). Each write that starts or stops
//! work adds its `bot_inbox` row in the same write, and the engine is woken after it.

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
            Some(p) if me.bot.id != bot.id && (allowed.contains(&me.bot.id) || allowed.contains(&named)) => Ok(Asker { by: me.bot.id.clone(), principal: p.clone(), attended: false }),
            _ => Err(cannot_summon(format!("@{} doesn't take work from @{}: its allow list would have to name it.", bot.handle, me.bot.handle))),
        };
    }
    match caller {
        Caller::Owner { id, .. } if code.db.owner_by_id(id)?.is_some_and(|o| o.kind == OwnerKind::User) => Ok(Asker { by: id.clone(), principal: id.clone(), attended: true }),
        // The operator (an open daemon): as whoever made the bot.
        Caller::Admin => {
            let p = bot.owner_user.clone().unwrap_or_else(|| bot.created_by.clone());
            Ok(Asker { by: p.clone(), principal: p, attended: true })
        }
        Caller::Anonymous => Err(Error::Unauthorized),
        _ => Err(cannot_summon("A bot takes work from a person or an allowed bot: use your own token.".into())),
    }
}

/// The subject a session is about: `(kind, id, repo)`. A change or an issue needs a writer, and
/// the bot must reach its repo within the asker's rights; a chat works in the first repo the
/// bot reaches so (`id` is `None`: the session is its own subject).
fn subject_for(code: &Code, caller: &Caller, bot: &BotRow, a: &Asker, v: Option<&Value>) -> Result<(String, Option<String>, RepoRow)> {
    let v = v.ok_or_else(|| Error::Invalid("subject is required".into()))?;
    let kind = v["kind"].as_str().unwrap_or_default();
    let rights = code.bot_caller_with(bot.clone(), None, Some(a.principal.clone()))?;
    match kind {
        "change" | "work" => {
            let id = v["id"].as_str().filter(|s| !s.is_empty()).ok_or_else(|| Error::Invalid("subject.id is required for a change or an issue".into()))?;
            let (r, sid) = match kind {
                "change" => code.readable_change(caller, id).map(|(r, c)| (r, c.id))?,
                _ => code.readable_work(caller, id).map(|(r, w)| (r, w.id))?,
            };
            if !Code::writes(caller, &r) {
                return Err(cannot_summon(format!("Asking @{} on {} takes write access to it.", bot.handle, r.full_name())));
            }
            if !rights.repos.contains_key(&r.id) {
                return Err(cannot_summon(format!("@{} has no access to {}.", bot.handle, r.full_name())));
            }
            Ok((kind.to_string(), Some(sid), r))
        }
        "chat" | "test" => Ok((kind.to_string(), None, best_repo(code, bot, &rights)?)),
        _ => Err(Error::Invalid("subject.kind is chat, test, change or work".into())),
    }
}

/// A chat's repo: the bot's best within `rights` (the repos it may write first, then by name).
fn best_repo(code: &Code, bot: &BotRow, rights: &super::BotCaller) -> Result<RepoRow> {
    let mut repos: Vec<(RepoRow, crate::RepoPermission)> = rights.repos.iter().filter_map(|(id, p)| code.db.repo_by_id(id).ok().flatten().map(|r| (r, *p))).collect();
    repos.sort_by(|(a, pa), (b, pb)| pb.cmp(pa).then_with(|| a.full_name().cmp(&b.full_name())));
    repos.into_iter().next().map(|(r, _)| r).ok_or_else(|| cannot_summon(format!("@{} has no repo it may work in: {} can give it access to one.", bot.handle, code.fixer(&bot.owner_id, false))))
}

/// A chat's repo for a bot acting within `principal`'s rights now.
pub(crate) fn chat_repo(code: &Code, bot: &BotRow, principal: &str) -> Result<RepoRow> {
    let rights = code.bot_caller_with(bot.clone(), None, Some(principal.to_string()))?;
    best_repo(code, bot, &rights)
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

/// The bot's session, for someone who may see it: its owner's members, or a reader of its
/// subject's repo. 404 otherwise.
fn visible_session(code: &Code, caller: &Caller, owner: &str, handle: &str, id: &str) -> Result<(BotRow, super::turn::SessionRow, Option<RepoRow>)> {
    let o = code.owner_or_404(owner)?;
    let not_found = || Error::NotFound(format!("session {id}"));
    let b = bot_by_handle(code.db.sql(), &o.id, handle)?.ok_or_else(not_found)?;
    let s = session_by_id(code.db.sql(), id)?.ok_or_else(not_found)?;
    let bot_of: String = code.db.sql().query_row("SELECT bot_id FROM bot_sessions WHERE id = ?", [id], |r| r.get(0))?;
    if bot_of != b.id {
        return Err(not_found());
    }
    let repo = s.repo_id.as_deref().map(|r| code.db.repo_by_id(r)).transpose()?.flatten();
    let reads = matches!(s.subject_kind.as_str(), "change" | "work") && repo.as_ref().is_some_and(|r| Code::can_read(caller, r));
    if !(Code::bot_member(caller, &o.id) || reads) {
        return Err(match caller {
            Caller::Anonymous => Error::Unauthorized,
            _ => not_found(),
        });
    }
    Ok((b, s, repo))
}

/// A new session and its first turn, as one write: its tracking comment on a change or an issue,
/// the turn (keyed by its source, so the same key opens nothing twice) and its inbox row. The
/// owner's engine is woken after it.
pub(crate) struct Opening<'a> {
    pub bot: &'a BotRow,
    /// `chat`, `test`, `change` or `work`.
    pub kind: &'a str,
    /// The change's or issue's id; `None`: the session is its own subject (a chat).
    pub subject: Option<&'a str>,
    pub repo: &'a RepoRow,
    /// `chat`, `schedule`, `webhook`, `slack`, `discord`.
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
    let (bot, kind, r) = (o.bot, o.kind, o.repo);
    let repo = r.full_name();
    let made = code.db.sql().write(|c| -> Result<(String, bool, Vec<Kept>, Promises)> {
        let mut promised = Promises::default();
        if let Some(again) = c.query_row("SELECT session_id FROM bot_turns WHERE key = ?", [o.key], |r| r.get::<_, String>(0)).optional()? {
            return Ok((again, false, vec![], promised));
        }
        let sid = o.subject.map_or_else(|| session.clone(), str::to_string);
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
        if o.subject.is_some() {
            c.execute(
                "INSERT INTO comments (id, subject_kind, subject_id, repo_id, author, body, tracking, acks, created_at) VALUES (?, ?, ?, ?, ?, ?, 1, '[]', ?)",
                params![tracking, kind, sid, r.id, bot.id, QUEUED, t],
            )?;
            c.execute("UPDATE bot_sessions SET tracking = ? WHERE id = ?", params![tracking, session])?;
            let v = comment_value(&tracking, kind, &sid, &repo, bot_author(code, bot), QUEUED, true, json!([]), t, None);
            let e = event("created", &v);
            promised.promise(c, &r.id, "comment", &tracking, Some(&e))?;
            kept.push(Kept::Comment(r.id.clone(), e));
        }
        c.execute(
            "INSERT INTO bot_turns (id, session_id, seq, key, origin, asked_by, principal, attended, message, model, state, created_at) VALUES (?, ?, 1, ?, ?, ?, ?, ?, ?, ?, 'queued', ?)",
            params![turn, session, o.key, o.origin, o.asked_by, o.principal, o.attended as i64, o.message, o.model, t],
        )?;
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

/// `POST /v1/code/agents/{owner}/bots/{handle}/sessions` (`SessionCreate` → `Session`).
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
        subject: subject.as_deref(),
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

/// `POST …/sessions/{id}/messages` (`{message, model, key}` → `Turn`): a steer while the same
/// asker's turn is under way (sent on its next step), else a new queued turn.
pub(crate) async fn message(State(code): S, caller: Caller, Path((owner, handle, id)): Path<(String, String, String)>, Body(b): Body) -> Result<Json<Value>> {
    let (bot, s, repo) = visible_session(&code, &caller, &owner, &handle, &id)?;
    let a = asker(&code, &caller, &bot)?;
    match (&repo, s.subject_kind.as_str()) {
        (Some(r), "change" | "work") if !Code::writes(&caller, r) => return Err(cannot_summon(format!("Asking @{} on {} takes write access to it.", bot.handle, r.full_name()))),
        (_, "chat" | "test") if !Code::bot_member(&caller, &bot.owner_id) => return Err(Error::NotFound(format!("session {id}"))),
        _ => {}
    }
    if !s.open {
        return Err(Error::Coded(409, "session_closed", "This session has ended: ask the bot again to open a new one.".into()));
    }
    let message = message_of(&b)?;
    let key = key_of(&b)?;
    let model = model_of(&b)?.or(bot.model.clone());
    let turn_key = format!("message:{}:{}:{key}", s.id, a.by);
    let new_turn = new_id("btn");
    let (turn, kept, mut promised) = code.db.sql().write(|c| -> Result<(String, Vec<Kept>, Promises)> {
        if let Some(again) = c.query_row("SELECT id FROM bot_turns WHERE key = ?", [turn_key.as_str()], |r| r.get::<_, String>(0)).optional()? {
            return Ok((again, vec![], Promises::default()));
        }
        let open: bool = c.query_row("SELECT open = 1 FROM bot_sessions WHERE id = ?", [s.id.as_str()], |r| r.get(0))?;
        if !open {
            return Err(Error::Coded(409, "session_closed", "This session has ended: ask the bot again to open a new one.".into()));
        }
        let t = now();
        let steering: Option<(String, Option<String>)> = c
            .query_row(
                "SELECT id, steers FROM bot_turns WHERE session_id = ? AND asked_by = ? AND state IN ('dispatching', 'running', 'waiting') ORDER BY seq DESC LIMIT 1",
                params![s.id, a.by],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((turn, steers)) = steering {
            let mut list: Vec<Value> = steers.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
            if !list.iter().any(|s| s["key"] == turn_key.as_str()) {
                list.push(json!({ "text": message, "by": a.by, "at": t, "key": turn_key }));
                c.execute("UPDATE bot_turns SET steers = ? WHERE id = ?", params![Value::Array(list).to_string(), turn])?;
            }
            c.execute(
                "INSERT INTO bot_inbox (owner_id, bot_id, key, kind, payload, created_at) VALUES (?, ?, ?, 'steer', ?, ?) ON CONFLICT (key) DO NOTHING",
                params![bot.owner_id, bot.id, format!("steer:{turn_key}"), json!({ "session": s.id, "turn": turn }).to_string(), t],
            )?;
            c.execute("UPDATE bot_sessions SET updated_at = ? WHERE id = ?", params![t, s.id])?;
            return Ok((turn, vec![], Promises::default()));
        }
        let seq: i64 = c.query_row("SELECT COALESCE(MAX(seq), 0) + 1 FROM bot_turns WHERE session_id = ?", [s.id.as_str()], |r| r.get(0))?;
        c.execute(
            "INSERT INTO bot_turns (id, session_id, seq, key, origin, asked_by, principal, attended, message, model, state, created_at) VALUES (?, ?, ?, ?, 'chat', ?, ?, ?, ?, ?, 'queued', ?)",
            params![new_turn, s.id, seq, turn_key, a.by, a.principal, a.attended as i64, message, model, t],
        )?;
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

/// `POST …/sessions/{id}/stop` (→ `Session`): a writer of its subject's repo, one of the owner's
/// members, or someone who asked it.
pub(crate) async fn stop(State(code): S, caller: Caller, Path((owner, handle, id)): Path<(String, String, String)>) -> Result<Json<Value>> {
    let (bot, s, repo) = visible_session(&code, &caller, &owner, &handle, &id)?;
    let by = code.bot_actor(&caller);
    let asked: bool = code.db.sql().query_row("SELECT EXISTS (SELECT 1 FROM bot_turns WHERE session_id = ? AND asked_by = ?)", params![s.id, by], |r| r.get(0))?;
    let writer = repo.as_ref().is_some_and(|r| Code::writes(&caller, r));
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
/// token only. The turn ends when its run does (`bot.report`).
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
