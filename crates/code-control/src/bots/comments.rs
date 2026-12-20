//! The conversation on a change and comments on an issue (docs/code/bots.md §2.1 `comments`,
//! §5.2), and what a mention in one does: a writer's mention of a bot that may act in the repo
//! acknowledges in the same write as the comment (the comment's `acks`, the bot's session, its
//! tracking comment, a queued turn and a `bot_inbox` row), so the answer carries the ack. Anyone
//! else's mention starts nothing and says nothing, so a bot can't be used to probe who may summon
//! it (§7.2). A mention while the same person's turn is under way steers that turn instead
//! (§5.2, step 7), and a writer's `@bot stop` stops the bot's session on the subject (§5.9). The
//! engine is woken after the write; `inbox` takes the rows.
//!
//! A comment is `outside` when its author couldn't push to the repo when they wrote it (kept with
//! the row) or can't now: anyone who reads a public repo comments on it, and roll's MCP server in
//! lockdown withholds such a comment's text from a model (`roll_auth::lockdown`), as it does a
//! stranger's review comment.

use super::{BotRow, bot_by_handle, json_list, mentions};
use crate::api::Body;
use crate::db::now;
use crate::model::{OwnerKind, RepoRow};
use crate::webhooks::Promises;
use crate::{Caller, Code, Error, RepoPermission, Result, new_id};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use code_sql::{OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

type S = State<Arc<Code>>;

/// The longest comment (64 KiB).
pub const MAX_COMMENT: usize = 64 << 10;
/// Comments one author (a person or a bot) posts on one subject in a minute; the next is a 429.
pub const COMMENTS_A_MINUTE: i64 = 10;
/// Most comments a list answers (and its default page).
const LIST_MAX: i64 = 1_000;
/// What a bot's tracking comment says until its turn starts (slice 3 edits it as the turn goes).
pub const QUEUED: &str = "Queued.";

/// Who writes a comment: a person (their owner, `own_…`) or a bot.
enum Author {
    Person(String),
    Bot(Box<BotRow>, Option<String>),
}

impl Author {
    fn id(&self) -> &str {
        match self {
            Author::Person(id) => id,
            Author::Bot(b, _) => &b.id,
        }
    }
}

/// The subject's repo and id, for a caller who reads it (404 otherwise).
fn subject(code: &Code, caller: &Caller, kind: &str, id: &str) -> Result<(RepoRow, String)> {
    match kind {
        "change" => code.readable_change(caller, id).map(|(r, c)| (r, c.id)),
        _ => code.readable_work(caller, id).map(|(r, w)| (r, w.id)),
    }
}

/// The comment's author: a person, or a bot that may read the repo. An org's token, an app
/// and the admin aren't anyone to converse with.
fn author(code: &Code, caller: &Caller, r: &RepoRow) -> Result<Author> {
    if let Some(b) = caller.bot() {
        if Code::permission_on(caller, r).is_none() {
            return Err(Error::Forbidden(format!("@{} has no access to {}", b.bot.handle, r.full_name())));
        }
        return Ok(Author::Bot(Box::new(b.bot.clone()), b.principal.clone()));
    }
    match caller {
        Caller::Anonymous => Err(Error::Unauthorized),
        Caller::Owner { id, .. } if code.db.owner_by_id(id)?.is_some_and(|o| o.kind == OwnerKind::User) => Ok(Author::Person(id.clone())),
        _ => Err(Error::Coded(403, roll_auth::person_only::CODE, roll_auth::person_only::COMMENTS.into())),
    }
}

/// A comment's `author` as the API shows it in `space`'s repos (the repo owner's): a person's own
/// bot outside their own space is their assistant there (§4.7, `assistant::author`).
pub(crate) fn author_json(code: &Code, author: &str, space: Option<&str>) -> Value {
    if author.starts_with("bot_")
        && let Ok(Some(b)) = super::bot_by_id(code.db.sql(), author)
    {
        return bot_author(code, &b, space);
    }
    match code.db.owner_by_id(author) {
        Ok(Some(o)) => json!({ "kind": "person", "user": o.name, "name": if o.display_name.is_empty() { o.name.clone() } else { o.display_name } }),
        // A bot that was deleted, or a person who's gone.
        _ if author.starts_with("bot_") => json!({ "kind": "bot", "bot": author, "handle": "", "owner": "" }),
        _ => json!({ "kind": "person", "user": author, "name": author }),
    }
}

pub(crate) fn bot_author(code: &Code, b: &BotRow, space: Option<&str>) -> Value {
    super::assistant::author(code, b, space)
}

/// One stored comment, as its row reads.
struct Row {
    id: String,
    author: String,
    body: String,
    tracking: bool,
    acks: String,
    created_at: i64,
    edited_at: Option<i64>,
    /// Its author couldn't push to the repo when they wrote it.
    outside: bool,
}

const COLS: &str = "id, author, body, tracking, acks, created_at, edited_at, outside";

fn row(r: &code_sql::Row<'_>) -> code_sql::Result<Row> {
    Ok(Row {
        id: r.get(0)?,
        author: r.get(1)?,
        body: r.get(2)?,
        tracking: r.get::<_, i64>(3)? != 0,
        acks: r.get(4)?,
        created_at: r.get(5)?,
        edited_at: r.get(6)?,
        outside: r.get::<_, i64>(7)? != 0,
    })
}

/// Whether `author` (`own_…` or `bot_…`) can't push to `r` now: a person or a bot without write
/// access there, or one who's gone. A failed lookup counts as outside.
fn outside_now(code: &Code, r: &RepoRow, author: &str) -> bool {
    let writes = || -> Result<bool> {
        if author.starts_with("bot_") {
            let Some(b) = super::bot_by_id(code.db.sql(), author)? else { return Ok(false) };
            return Ok(code.bot_caller_with(b, None, None)?.permission_on(r) >= Some(RepoPermission::Write));
        }
        Ok(code.person_caller(author)?.is_some_and(|c| Code::team_writes(&c, r)))
    };
    !writes().unwrap_or(false)
}

/// Most characters of a comment an inbox row quotes.
const EXCERPT: usize = 280;

/// The start of comment `id` (a conversation's, or a pull request's diff thread's) for an inbox
/// row: `{text, outside}`, `outside` as a read of it answers (its author couldn't push then or
/// can't now), so lockdown withholds an outsider's words. None for one deleted since.
pub(crate) fn excerpt(code: &Code, r: &RepoRow, id: &str) -> Result<Option<Value>> {
    let said: Option<(String, String, bool)> =
        code.db.sql().query_row("SELECT author, body, outside FROM comments WHERE id = ?", [id], |x| Ok((x.get(0)?, x.get(1)?, x.get::<_, i64>(2)? != 0))).optional()?;
    let (body, outside) = match said {
        Some((author, body, kept)) => (body, kept || outside_now(code, r, &author)),
        None => match code
            .db
            .sql()
            .query_row("SELECT body, outside FROM review_comments WHERE id = ? AND deleted = 0", [id], |x| Ok((x.get::<_, String>(0)?, x.get::<_, i64>(1)? != 0)))
            .optional()?
        {
            Some(found) => found,
            None => return Ok(None),
        },
    };
    let mut text: String = body.chars().take(EXCERPT).collect();
    if text.len() < body.len() {
        text.push('…');
    }
    Ok(Some(json!({ "text": text, "outside": outside })))
}

/// `Comment` (§10.6) from its parts.
#[allow(clippy::too_many_arguments)]
pub(crate) fn comment_value(id: &str, kind: &str, subject: &str, repo: &str, author: Value, body: &str, tracking: bool, acks: Value, created_at: i64, edited_at: Option<i64>) -> Value {
    json!({
        "id": id, "subject": { "kind": kind, "id": subject, "repo": repo }, "author": author, "body": body, "tracking": tracking,
        "acks": acks, "created_at": created_at, "edited_at": edited_at,
    })
}

/// One ack as `space`'s repos show it: the bot's handle and its session, or for a person's own bot
/// outside their own space only who it works for (§4.7: no handle, no session to open).
fn ack_json(code: &Code, bot: Option<&BotRow>, stored: &Value, space: &str) -> Value {
    match bot {
        Some(b) if super::assistant::masked_in(b, space) => {
            json!({ "bot": "", "handle": "", "via": code.owner_name_of(&b.owner_id), "session": null, "turn": null, "at": stored["at"] })
        }
        b => json!({ "bot": stored["bot"], "handle": b.map(|b| b.handle.clone()).unwrap_or_default(), "session": stored["session"], "turn": stored["turn"], "at": stored["at"] }),
    }
}

/// The stored `acks` (`[{bot, session, turn, at}]`) with each bot's handle, in `space`'s repos.
fn acks_json(code: &Code, acks: &str, bots: &mut HashMap<String, Option<BotRow>>, space: &str) -> Value {
    let list: Vec<Value> = serde_json::from_str(acks).unwrap_or_default();
    json!(
        list.into_iter()
            .filter_map(|a| {
                let id = a["bot"].as_str()?.to_string();
                let bot = bots.entry(id.clone()).or_insert_with(|| super::bot_by_id(code.db.sql(), &id).ok().flatten()).clone();
                Some(ack_json(code, bot.as_ref(), &a, space))
            })
            .collect::<Vec<_>>()
    )
}

/// The `acks` just stored, with each bot's handle, in `space`'s repos.
fn shown(code: &Code, stored: &Value, acks: &[Ack], space: &str) -> Value {
    let list = stored.as_array().map(Vec::as_slice).unwrap_or_default();
    json!(list.iter().zip(acks).map(|(s, a)| ack_json(code, Some(&a.bot), s, space)).collect::<Vec<_>>())
}

/// A stored comment as a read answers it: `outside` when its author couldn't push when they wrote
/// it or can't now (`outsiders` keeps each author's answer for one read).
fn row_json(code: &Code, kind: &str, subject: &str, r: &RepoRow, c: &Row, bots: &mut HashMap<String, Option<BotRow>>, outsiders: &mut HashMap<String, bool>) -> Value {
    let mut v = comment_value(&c.id, kind, subject, &r.full_name(), author_json(code, &c.author, Some(&r.owner_id)), &c.body, c.tracking, acks_json(code, &c.acks, bots, &r.owner_id), c.created_at, c.edited_at);
    v["outside"] = json!(c.outside || *outsiders.entry(c.author.clone()).or_insert_with(|| outside_now(code, r, &c.author)));
    v
}

pub(crate) fn event(action: &str, comment: &Value) -> Value {
    json!({ "action": action, "comment": comment, "subject": comment["subject"] })
}

fn body_text(b: &Value) -> Result<String> {
    let text = b.get("body").and_then(Value::as_str).ok_or_else(|| Error::Invalid("body is required".into()))?;
    if text.trim().is_empty() {
        return Err(Error::Invalid("body is required".into()));
    }
    if text.len() > MAX_COMMENT {
        return Err(Error::Coded(413, "too_large", format!("A comment is at most {} KiB.", MAX_COMMENT >> 10)));
    }
    Ok(text.to_string())
}

/// One bot a comment acknowledges: whose rights its turn acts within, and the ids its write uses
/// (made before the write, so a re-run of it makes the same rows).
struct Ack {
    bot: BotRow,
    principal: String,
    attended: bool,
    session: String,
    tracking: String,
}

/// Whose rights a turn of `bot` that `author`'s mention starts would act within, if the mention
/// starts one (§7.2): a person with write access to the repo now, or a bot in the target's
/// `allow` (or the lead it reports to, §5.11) acting for its own turn's principal; and the bot must be able to act in the repo
/// within those rights (§4.1).
fn summoner(code: &Code, caller: &Caller, author: &Author, bot: &BotRow, r: &RepoRow) -> Result<Option<(String, bool)>> {
    let (principal, attended) = match author {
        // A person's own bot in another owner's repo is their assistant there (§4.7): a teammate's
        // mention summons it only once its person made it public, so a private one never shows.
        Author::Person(id) if super::assistant::masked_in(bot, &r.owner_id) && *id != bot.owner_id && bot.visibility != "public" => return Ok(None),
        Author::Person(id) if Code::team_writes(caller, r) => (id.clone(), true),
        Author::Person(_) => return Ok(None),
        Author::Bot(me, principal) => {
            let allowed = json_list(&bot.allow);
            let me_named = format!("{}/{}", code.owner_name_of(&me.owner_id), me.handle);
            match principal {
                Some(p) if me.id != bot.id && (allowed.contains(&me.id) || allowed.contains(&me_named) || super::reports_to(bot, me)) => (p.clone(), false),
                _ => return Ok(None),
            }
        }
    };
    let rights = code.bot_caller_with(bot.clone(), None, Some(principal.clone()))?;
    Ok(rights.permission_on(r).map(|_| (principal, attended)))
}

/// The bots a comment's mentions summon, each once.
fn acks_for(code: &Code, caller: &Caller, author: &Author, r: &RepoRow, body: &str) -> Result<Vec<Ack>> {
    let mut out: Vec<Ack> = Vec::new();
    for m in mentions::mentions(body) {
        let owner_id = match &m.owner {
            Some(name) => match code.db.owner(name)? {
                Some(o) => o.id,
                None => continue,
            },
            None => r.owner_id.clone(),
        };
        let Some(bot) = bot_by_handle(code.db.sql(), &owner_id, &m.handle)? else { continue };
        if out.iter().any(|a| a.bot.id == bot.id) {
            continue;
        }
        if let Some((principal, attended)) = summoner(code, caller, author, &bot, r)? {
            out.push(Ack { bot, principal, attended, session: new_id("bss"), tracking: new_id("cmt") });
        }
    }
    Ok(out)
}

/// What a post's write did.
enum Posted {
    /// The same `key` again: the comment it made then.
    Again(String),
    New { promised: Promises, ev: Vec<Kept>, tracking: Vec<(String, BotRow)>, comment: Value, at: i64 },
}

async fn post(code: &Code, caller: &Caller, kind: &'static str, id: &str, b: &Value) -> Result<(StatusCode, Json<Value>)> {
    let (r, sid) = subject(code, caller, kind, id)?;
    let author = author(code, caller, &r)?;
    let text = body_text(b)?;
    let key = match b.get("key") {
        None | Some(Value::Null) => None,
        Some(Value::String(k)) if !k.is_empty() && k.len() <= 200 => Some(k.clone()),
        Some(_) => return Err(Error::Invalid("key is a string of at most 200 characters".into())),
    };
    // A writer's `@rev stop` stops the bot's session here instead of starting a turn (§5.9).
    let stop = match (&author, stop_command(&text)) {
        (Author::Person(_), Some((owner, handle))) if Code::team_writes(caller, &r) => {
            let owner_id = match owner {
                Some(name) => code.db.owner(&name)?.map(|o| o.id),
                None => Some(r.owner_id.clone()),
            };
            match owner_id {
                Some(o) => bot_by_handle(code.db.sql(), &o, &handle)?.map(|b| b.id),
                None => None,
            }
        }
        _ => None,
    };
    let acks = if stop.is_some() { Vec::new() } else { acks_for(code, caller, &author, &r, &text)? };
    // The people it mentions, told in the comment's own write with the rest of the conversation.
    let mentioned = crate::inbox::mentioned(code, &r, &text)?;
    let comment_id = new_id("cmt");
    let author_id = author.id().to_string();
    // Someone who can't push writes as an outsider: kept with the row, so gaining access later
    // doesn't make what they wrote the team's.
    let outside = !Code::team_writes(caller, &r);
    let author_v = match &author {
        Author::Bot(b, _) => bot_author(code, b, Some(&r.owner_id)),
        Author::Person(p) => author_json(code, p, Some(&r.owner_id)),
    };
    let repo = r.full_name();
    let posted = code.db.sql().write(|c| {
        if let Some(k) = &key {
            let again: Option<String> = c
                .query_row("SELECT id FROM comments WHERE subject_kind = ? AND subject_id = ? AND author = ? AND key = ?", params![kind, sid, author_id, k], |r| r.get(0))
                .optional()?;
            if let Some(again) = again {
                return Ok::<_, Error>(Posted::Again(again));
            }
        }
        let t = now();
        let recent: i64 = c.query_row(
            "SELECT COUNT(*) FROM comments WHERE subject_kind = ? AND subject_id = ? AND author = ? AND tracking = 0 AND created_at > ?",
            params![kind, sid, author_id, t - 60],
            |r| r.get(0),
        )?;
        if recent >= COMMENTS_A_MINUTE {
            return Err(Error::Coded(429, "too_many_comments", format!("At most {COMMENTS_A_MINUTE} comments a minute here: wait a minute and post again.")));
        }
        let mut promised = Promises::default();
        let mut ev: Vec<Kept> = Vec::new();
        // Each ack's session and turn first, so the comment's `acks` can name them.
        let (mut stored_acks, mut tracking) = (Vec::new(), Vec::new());
        for a in &acks {
            let open: Option<(String, Option<String>)> = c
                .query_row("SELECT id, tracking FROM bot_sessions WHERE bot_id = ? AND subject_kind = ? AND subject_id = ? AND open = 1", params![a.bot.id, kind, sid], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?;
            let opened = open.is_none();
            let (session, has_tracking) = match open {
                Some((s, t)) => (s, t.is_some()),
                None => {
                    c.execute(
                        "INSERT INTO bot_sessions (id, bot_id, subject_kind, subject_id, repo_id, started_by, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                        params![a.session, a.bot.id, kind, sid, r.id, a.principal, t, t],
                    )?;
                    (a.session.clone(), false)
                }
            };
            if !has_tracking {
                c.execute(
                    "INSERT INTO comments (id, subject_kind, subject_id, repo_id, author, body, tracking, acks, created_at) VALUES (?, ?, ?, ?, ?, ?, 1, '[]', ?)",
                    params![a.tracking, kind, sid, r.id, a.bot.id, QUEUED, t],
                )?;
                c.execute("UPDATE bot_sessions SET tracking = ? WHERE id = ?", params![a.tracking, session])?;
                tracking.push((a.tracking.clone(), a.bot.clone()));
            }
            let turn_key = format!("mention:{comment_id}:{}", a.bot.id);
            // The same person again while their turn's run is under way: it steers that turn (§5.2,
            // 7). One still dispatching can be held or refused yet, and the steer lost with it.
            let steering: Option<(String, Option<String>)> = c
                .query_row(
                    "SELECT id, steers FROM bot_turns WHERE session_id = ? AND asked_by = ? AND state IN ('running', 'waiting') AND report IS NULL ORDER BY seq DESC LIMIT 1",
                    params![session, author_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            // Only the same person's words steer it (§5.14): another admin's is a turn of its own.
            let steering = match steering {
                Some((turn, steers)) if crate::mcp_flow::person_row(c, &turn)? == crate::mcp_flow::asking_person() && crate::mcp_flow::within_row(c, &turn)? == crate::mcp_flow::asking_within() => Some((turn, steers)),
                _ => None,
            };
            if let Some((turn, steers)) = steering {
                let mut list: Vec<Value> = steers.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
                if !list.iter().any(|s| s["key"] == turn_key.as_str()) {
                    list.push(json!({ "text": text, "by": author_id, "at": t, "key": turn_key }));
                    c.execute("UPDATE bot_turns SET steers = ? WHERE id = ?", params![Value::Array(list).to_string(), turn])?;
                }
                crate::mcp_flow::hand_marks(c, &turn)?;
                let payload = json!({ "session": session, "turn": turn, "comment": comment_id });
                c.wake("roll_automations");
                c.execute(
                    "INSERT INTO bot_inbox (owner_id, bot_id, key, kind, payload, created_at) VALUES (?, ?, ?, 'steer', ?, ?) ON CONFLICT (key) DO NOTHING",
                    params![a.bot.owner_id, a.bot.id, format!("steer:{turn_key}"), payload.to_string(), t],
                )?;
                c.execute("UPDATE bot_sessions SET updated_at = ? WHERE id = ?", params![t, session])?;
                stored_acks.push(json!({ "bot": a.bot.id, "session": session, "turn": turn, "at": t }));
                continue;
            }
            let seq: i64 = c.query_row("SELECT COALESCE(MAX(seq), 0) + 1 FROM bot_turns WHERE session_id = ?", [session.as_str()], |r| r.get(0))?;
            c.execute(
                "INSERT INTO bot_turns (id, session_id, seq, key, origin, asked_by, principal, attended, message, model, state, created_at) \
                 VALUES (?, ?, ?, ?, 'mention', ?, ?, ?, ?, ?, 'queued', ?) ON CONFLICT (key) DO NOTHING",
                params![new_id("btn"), session, seq, turn_key, author_id, a.principal, a.attended as i64, text, a.bot.model, t],
            )?;
            let turn: String = c.query_row("SELECT id FROM bot_turns WHERE key = ?", [turn_key.as_str()], |r| r.get(0))?;
            crate::mcp_flow::hand(c, &turn)?;
            ev.extend(super::events::turn(c, &mut promised, &session, if opened { "session.opened" } else { "turn.queued" }, Some(&turn))?);
            let payload = json!({ "session": session, "turn": turn, "comment": comment_id, "subject": { "kind": kind, "id": sid, "repo": r.id } });
            c.wake("roll_automations");
            c.execute(
                "INSERT INTO bot_inbox (owner_id, bot_id, key, kind, payload, created_at) VALUES (?, ?, ?, 'mention', ?, ?) ON CONFLICT (key) DO NOTHING",
                params![a.bot.owner_id, a.bot.id, turn_key, payload.to_string(), t],
            )?;
            c.execute("UPDATE bot_sessions SET updated_at = ? WHERE id = ?", params![t, session])?;
            stored_acks.push(json!({ "bot": a.bot.id, "session": session, "turn": turn, "at": t }));
        }
        let stored_acks = Value::Array(stored_acks);
        c.execute(
            "INSERT INTO comments (id, subject_kind, subject_id, repo_id, author, body, tracking, acks, key, created_at, outside) VALUES (?, ?, ?, ?, ?, ?, 0, ?, ?, ?, ?)",
            params![comment_id, kind, sid, r.id, author_id, text, stored_acks.to_string(), key, t, outside as i64],
        )?;
        let mut comment = comment_value(&comment_id, kind, &sid, &repo, author_v.clone(), &text, false, shown(code, &stored_acks, &acks, &r.owner_id), t, None);
        comment["outside"] = json!(outside);
        promised.promise(c, &r.id, "comment", &comment_id, Some(&event("created", &comment)))?;
        crate::inbox::comment(c, kind, &sid, &r.id, &author_id, &comment_id, &mentioned)?;
        for (tid, bot) in &tracking {
            let tc = comment_value(tid, kind, &sid, &repo, bot_author(code, bot, Some(&r.owner_id)), QUEUED, true, json!([]), t, None);
            promised.promise(c, &r.id, "comment", tid, Some(&event("created", &tc)))?;
        }
        Ok(Posted::New { promised, ev, tracking, comment, at: t })
    })?;
    let mut bots = HashMap::new();
    match posted {
        Posted::Again(again) => {
            let c = code.db.sql().query_row(&format!("SELECT {COLS} FROM comments WHERE id = ?"), [again.as_str()], row)?;
            Ok((StatusCode::OK, Json(row_json(code, kind, &sid, &r, &c, &mut bots, &mut HashMap::new()))))
        }
        Posted::New { mut promised, ev, tracking, comment, at } => {
            code.emit_kept(&mut promised, &r.id, "comment", event("created", &comment));
            // Wake-ups go through the inbox (`bot_inbox`), taken on the bots' owners' nodes.
            let mut owners: Vec<&str> = acks.iter().map(|a| a.bot.owner_id.as_str()).collect();
            owners.dedup();
            for o in owners {
                code.wake_automations(o);
            }
            for (tid, bot) in &tracking {
                let tc = comment_value(tid, kind, &sid, &repo, bot_author(code, bot, Some(&r.owner_id)), QUEUED, true, json!([]), at, None);
                code.emit_kept(&mut promised, &r.id, "comment", event("created", &tc));
            }
            emit_comments(code, &mut promised, ev);
            if let Some(bot) = stop
                && let Some(session) = code.open_session(&bot, kind, &sid)?
            {
                code.stop_session(&session, &author_id).await?;
            }
            Ok((StatusCode::CREATED, Json(comment)))
        }
    }
}

/// A page of a conversation: the comments after `after` (a comment's id, the last one of the page
/// before), at most `limit` of them (and [`LIST_MAX`]).
#[derive(serde::Deserialize)]
pub(crate) struct ListQuery {
    after: Option<String>,
    limit: Option<i64>,
}

fn list(code: &Code, caller: &Caller, kind: &str, id: &str, q: &ListQuery) -> Result<Vec<Value>> {
    let (r, sid) = subject(code, caller, kind, id)?;
    let limit = q.limit.unwrap_or(LIST_MAX).clamp(1, LIST_MAX);
    // Where the page before ended, in the list's order (one deleted since still marks it).
    let (at, tracking, after) = match q.after.as_deref().filter(|a| !a.is_empty()) {
        None => (None, None, None),
        Some(a) => {
            let (at, tracking): (i64, i64) = code
                .db
                .sql()
                .query_row("SELECT created_at, tracking FROM comments WHERE id = ? AND subject_kind = ? AND subject_id = ?", params![a, kind, sid], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?
                .ok_or_else(|| Error::Invalid(format!("after: {a} isn't a comment here")))?;
            (Some(at), Some(tracking), Some(a.to_string()))
        }
    };
    let rows = code.db.sql().query(
        &format!(
            "SELECT {COLS} FROM comments WHERE subject_kind = ?1 AND subject_id = ?2 AND deleted_at IS NULL \
             AND (CAST(?3 AS BIGINT) IS NULL OR created_at > ?3 OR (created_at = ?3 AND (tracking > ?4 OR (tracking = ?4 AND id > ?5)))) \
             ORDER BY created_at, tracking, id LIMIT ?6"
        ),
        params![kind, sid, at, tracking, after, limit],
        row,
    )?;
    let (mut bots, mut outsiders) = (HashMap::new(), HashMap::new());
    Ok(rows.iter().map(|c| row_json(code, kind, &sid, &r, c, &mut bots, &mut outsiders)).collect())
}

/// A comment on the subject that hasn't been deleted.
fn comment_or_404(code: &Code, kind: &str, sid: &str, cid: &str) -> Result<Row> {
    code.db
        .sql()
        .query_row(&format!("SELECT {COLS} FROM comments WHERE id = ? AND subject_kind = ? AND subject_id = ? AND deleted_at IS NULL"), params![cid, kind, sid], row)
        .optional()?
        .ok_or_else(|| Error::NotFound(format!("comment {cid}")))
}

/// The id a caller writes comments as: their owner, or their bot.
fn author_id(caller: &Caller) -> Option<String> {
    match (caller.bot(), caller) {
        (Some(b), _) => Some(b.bot.id.clone()),
        (None, Caller::Owner { id, .. }) => Some(id.clone()),
        _ => None,
    }
}

async fn edit(code: &Code, caller: &Caller, kind: &'static str, id: &str, cid: &str, b: &Value) -> Result<Json<Value>> {
    let (r, sid) = subject(code, caller, kind, id)?;
    let old = comment_or_404(code, kind, &sid, cid)?;
    match author_id(caller) {
        None if *caller == Caller::Anonymous => return Err(Error::Unauthorized),
        Some(me) if me == old.author => {}
        _ => return Err(Error::Forbidden("only its author edits a comment".into())),
    }
    let text = body_text(b)?;
    let (who, acks) = (author_json(code, &old.author, Some(&r.owner_id)), acks_json(code, &old.acks, &mut HashMap::new(), &r.owner_id));
    let (mut p, v) = code.db.sql().write(|c| {
        let t = now();
        c.execute("UPDATE comments SET body = ?, edited_at = ? WHERE id = ?", params![text, t, cid])?;
        let mut p = Promises::default();
        let v = comment_value(cid, kind, &sid, &r.full_name(), who.clone(), &text, old.tracking, acks.clone(), old.created_at, Some(t));
        p.promise(c, &r.id, "comment", cid, Some(&event("edited", &v)))?;
        Ok::<_, Error>((p, v))
    })?;
    code.emit_kept(&mut p, &r.id, "comment", event("edited", &v));
    Ok(Json(v))
}

async fn delete(code: &Code, caller: &Caller, kind: &'static str, id: &str, cid: &str) -> Result<StatusCode> {
    let (r, sid) = subject(code, caller, kind, id)?;
    let old = comment_or_404(code, kind, &sid, cid)?;
    let admin = Code::permission_on(caller, &r) == Some(RepoPermission::Admin) && caller.agent().is_none();
    match author_id(caller) {
        None if *caller == Caller::Anonymous => return Err(Error::Unauthorized),
        Some(me) if me == old.author => {}
        _ if admin => {}
        _ => return Err(Error::Forbidden("only its author or the repo's admins delete a comment".into())),
    }
    let v = comment_value(cid, kind, &sid, &r.full_name(), author_json(code, &old.author, Some(&r.owner_id)), "", old.tracking, acks_json(code, &old.acks, &mut HashMap::new(), &r.owner_id), old.created_at, old.edited_at);
    let mut p = code.db.sql().write(|c| {
        c.execute("UPDATE comments SET body = '', deleted_at = ? WHERE id = ?", params![now(), cid])?;
        let mut p = Promises::default();
        p.promise(c, &r.id, "comment", cid, Some(&event("deleted", &v)))?;
        Ok::<_, Error>(p)
    })?;
    code.emit_kept(&mut p, &r.id, "comment", event("deleted", &v));
    Ok(StatusCode::NO_CONTENT)
}

// ── handlers ──

pub(crate) async fn list_change(State(code): S, caller: Caller, Path(id): Path<String>, Query(q): Query<ListQuery>) -> Result<Json<Vec<Value>>> {
    Ok(Json(list(&code, &caller, "change", &id, &q)?))
}

pub(crate) async fn post_change(State(code): S, caller: Caller, Path(id): Path<String>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    post(&code, &caller, "change", &id, &b).await
}

pub(crate) async fn edit_change(State(code): S, caller: Caller, Path((id, cid)): Path<(String, String)>, Body(b): Body) -> Result<Json<Value>> {
    edit(&code, &caller, "change", &id, &cid, &b).await
}

pub(crate) async fn delete_change(State(code): S, caller: Caller, Path((id, cid)): Path<(String, String)>) -> Result<StatusCode> {
    delete(&code, &caller, "change", &id, &cid).await
}

pub(crate) async fn list_work(State(code): S, caller: Caller, Path(id): Path<String>, Query(q): Query<ListQuery>) -> Result<Json<Vec<Value>>> {
    Ok(Json(list(&code, &caller, "work", &id, &q)?))
}

pub(crate) async fn post_work(State(code): S, caller: Caller, Path(id): Path<String>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    post(&code, &caller, "work", &id, &b).await
}

pub(crate) async fn edit_work(State(code): S, caller: Caller, Path((id, cid)): Path<(String, String)>, Body(b): Body) -> Result<Json<Value>> {
    edit(&code, &caller, "work", &id, &cid, &b).await
}

pub(crate) async fn delete_work(State(code): S, caller: Caller, Path((id, cid)): Path<(String, String)>) -> Result<StatusCode> {
    delete(&code, &caller, "work", &id, &cid).await
}

// ── what a bot's turn writes ──

/// An event a write promised, to emit after it: a `comment` event (repo id, event), or a `bot` or
/// `bot_request` event (repo id, kind, what it's about: its payload is read when it's emitted).
pub(crate) enum Kept {
    Comment(String, Value),
    Bot(String, &'static str, String),
}

/// Rewrite a tracking comment's text inside a write, promising its `edited` event (§5.2, step 6).
/// `None` when it's gone or says that already.
pub(crate) fn edit_tracking(code: &Code, c: &code_sql::Conn<'_>, promised: &mut Promises, id: &str, body: &str) -> code_sql::Result<Option<Kept>> {
    // A goal's card stays on top (§5.7, 2): the turn's words replace what's under it.
    rewrite_tracking(code, c, promised, id, |old| match old.find(CARD_END) {
        Some(i) => format!("{}{CARD_END}{body}", &old[..i]),
        None => body.to_string(),
    })
}

/// Between a goal's card and its lead's turn in the goal's tracking comment.
pub(crate) const CARD_END: &str = "\n\n---\n\n";

/// Inside a write: the goal's card on top of its tracking comment, what the lead's turn last
/// said kept under it.
pub(crate) fn set_card(code: &Code, c: &code_sql::Conn<'_>, promised: &mut Promises, id: &str, card: &str) -> code_sql::Result<Option<Kept>> {
    rewrite_tracking(code, c, promised, id, |old| {
        let under = old.find(CARD_END).map_or(old, |i| &old[i + CARD_END.len()..]);
        format!("{card}{CARD_END}{under}")
    })
}

fn rewrite_tracking(code: &Code, c: &code_sql::Conn<'_>, promised: &mut Promises, id: &str, f: impl FnOnce(&str) -> String) -> code_sql::Result<Option<Kept>> {
    let found: Option<(String, String, String, String, String, i64)> = c
        .query_row(
            "SELECT subject_kind, subject_id, repo_id, author, body, created_at FROM comments WHERE id = ? AND tracking = 1 AND deleted_at IS NULL",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    let Some((kind, sid, repo_id, author, old, created_at)) = found else { return Ok(None) };
    let body = f(&old);
    let body = body.as_str();
    if old == body {
        return Ok(None);
    }
    let t = now();
    c.execute("UPDATE comments SET body = ?, edited_at = ? WHERE id = ?", params![body, t, id])?;
    let found = code.db.repo_by_id(&repo_id).ok().flatten();
    let repo = found.as_ref().map(|r| r.full_name()).unwrap_or_default();
    let v = comment_value(id, &kind, &sid, &repo, author_json(code, &author, found.as_ref().map(|r| r.owner_id.as_str())), body, true, json!([]), created_at, Some(t));
    let e = event("edited", &v);
    promised.promise(c, &repo_id, "comment", id, Some(&e))?;
    Ok(Some(Kept::Comment(repo_id, e)))
}

/// A bot's answer on its session's subject inside a write (once per `key`), promising its
/// `created` event.
#[allow(clippy::too_many_arguments)]
pub(crate) fn insert_answer(code: &Code, c: &code_sql::Conn<'_>, promised: &mut Promises, bot: &BotRow, kind: &str, sid: &str, repo_id: &str, body: &str, key: &str) -> code_sql::Result<Option<Kept>> {
    let id = new_id("cmt");
    let t = now();
    let n = c.execute(
        "INSERT INTO comments (id, subject_kind, subject_id, repo_id, author, body, tracking, acks, key, created_at) VALUES (?, ?, ?, ?, ?, ?, 0, '[]', ?, ?) ON CONFLICT DO NOTHING",
        params![id, kind, sid, repo_id, bot.id, body, key, t],
    )?;
    if n == 0 {
        return Ok(None);
    }
    let found = code.db.repo_by_id(repo_id).ok().flatten();
    let repo = found.as_ref().map(|r| r.full_name()).unwrap_or_default();
    let v = comment_value(&id, kind, sid, &repo, bot_author(code, bot, found.as_ref().map(|r| r.owner_id.as_str())), body, false, json!([]), t, None);
    let e = event("created", &v);
    promised.promise(c, repo_id, "comment", &id, Some(&e))?;
    Ok(Some(Kept::Comment(repo_id.to_string(), e)))
}

/// Emit what a write promised: [`edit_tracking`]'s and [`insert_answer`]'s comments, and the bot's
/// events ([`super::events`]) with what they're about as it is now.
pub(crate) fn emit_comments(code: &Code, promised: &mut Promises, kept: Vec<Kept>) {
    for k in kept {
        match k {
            Kept::Comment(repo_id, e) => code.emit_kept(promised, &repo_id, "comment", e),
            Kept::Bot(repo_id, kind, subject) => match super::events::data(code, kind, &subject) {
                Ok(Some(d)) => code.emit_kept(promised, &repo_id, kind, d),
                Ok(None) => {}
                Err(e) => tracing::warn!(event = kind, error = %e, "bots: reading an event's payload; the outbox delivers it"),
            },
        }
    }
}

/// `@rev stop` or `@acme/rev stop`, the whole comment: the bot it names.
fn stop_command(body: &str) -> Option<(Option<String>, String)> {
    let mut words = body.split_whitespace();
    let (who, verb) = (words.next()?.strip_prefix('@')?, words.next()?);
    if words.next().is_some() || !verb.trim_end_matches(['.', '!']).eq_ignore_ascii_case("stop") {
        return None;
    }
    match who.split_once('/') {
        Some((o, h)) => Some((Some(o.to_string()), h.to_ascii_lowercase())),
        None => Some((None, who.to_ascii_lowercase())),
    }
}

// ── the mention list ──

/// Most rows the mention list answers.
const MENTIONABLE_MAX: usize = 20;

#[derive(serde::Deserialize)]
pub(crate) struct MentionQuery {
    #[serde(default)]
    q: String,
}

/// The bots `caller`'s mention in `r` would summon ([`summoner`]), as the mention list's rows: the
/// repo's owner's, then the caller's own (a person's bots, named `owner/handle`), at most
/// [`MENTIONABLE_MAX`] of those `hit` keeps.
fn askable(code: &Code, caller: &Caller, author: &Author, r: &RepoRow, hit: &dyn Fn(&str, &str) -> bool) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    let mut owners = vec![r.owner_id.clone()];
    if let Caller::Owner { id, .. } = caller
        && *id != r.owner_id
    {
        owners.push(id.clone());
    }
    for o in &owners {
        let bots = code.db.sql().query(&format!("SELECT {} FROM bots WHERE owner_id = ? ORDER BY handle_lower", super::BOT_COLS), [o.as_str()], super::bot_row)?;
        for b in bots {
            if out.len() >= MENTIONABLE_MAX || !hit(&b.handle, &b.display_name) || summoner(code, caller, author, &b, r)?.is_none() {
                continue;
            }
            let owner_name = code.owner_name_of(&b.owner_id);
            let (busy, _) = super::api::bot_activity(code, &b.id)?;
            out.push(json!({
                "kind": "bot", "id": b.id, "name": mention_name(code, &b, r), "owner": owner_name, "display_name": b.display_name, "role": b.role,
                "avatar": super::api::avatar_json(&b.avatar), "busy": busy, "hold": hold_now(code, &b, r)?,
            }));
        }
    }
    Ok(out)
}

/// How a comment in `r` names `b`: `handle` for the repo's owner's bot, `owner/handle` for anyone
/// else's (a person's own).
fn mention_name(code: &Code, b: &BotRow, r: &RepoRow) -> String {
    if b.owner_id == r.owner_id { b.handle.clone() } else { format!("{}/{}", code.owner_name_of(&b.owner_id), b.handle) }
}

/// `GET /v1/code/repos/{owner}/{repo}/mentionable?q=` (§10.5): who typing `@` here can name. The
/// bots are the ones the caller's mention would summon (the same rule a comment's mention meets:
/// [`summoner`]), with how busy each is and why it would hold now; nobody else is told which
/// bots they couldn't. The people are the repo's owner, or the org's members the caller may see.
pub(crate) async fn mentionable(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>, axum::extract::Query(q): axum::extract::Query<MentionQuery>) -> Result<Json<Vec<Value>>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let q = q.q.trim().trim_start_matches('@').to_lowercase();
    let hit = |name: &str, display: &str| q.is_empty() || name.to_lowercase().contains(&q) || display.to_lowercase().contains(&q);
    let mut out = match author(&code, &caller, &r) {
        Ok(author) => askable(&code, &caller, &author, &r, &hit)?,
        Err(_) => Vec::new(),
    };
    let people: Vec<(String, &'static str)> = match code.db.owner_by_id(&r.owner_id)? {
        Some(o) if o.kind == OwnerKind::User => vec![(o.id, "owner")],
        Some(o) => match code.org_reach.get() {
            Some(reach) => {
                let member = caller.org(&o.id).is_some();
                let people = reach.people(&o.id, member, 200).map_err(|e| Error::Unavailable(format!("reading orgs: {e}")))?;
                people.members.into_iter().map(|m| (m.code_owner, if m.owner { "owner" } else { "member" })).collect()
            }
            None => vec![],
        },
        None => vec![],
    };
    let mut named = Vec::new();
    for (id, role) in people {
        if let Some(p) = code.db.owner_by_id(&id)?
            && hit(&p.name, &p.display_name)
        {
            let display = if p.display_name.is_empty() { p.name.clone() } else { p.display_name };
            named.push(json!({ "kind": "person", "id": p.name, "name": p.name, "owner": null, "display_name": display, "role": role, "avatar": null, "busy": null, "hold": null }));
        }
    }
    named.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    out.extend(named.into_iter().take(MENTIONABLE_MAX.saturating_sub(out.len())));
    Ok(Json(out))
}

/// Why a turn of `bot` in `r` would hold (or be refused) now, in a few words: an emergency stop,
/// the bot paused or stopped, or what its oldest held turn waits on.
fn hold_now(code: &Code, bot: &BotRow, r: &RepoRow) -> Result<Option<String>> {
    let db = code.db.sql();
    if super::credential::owner_settings(db, &bot.owner_id)?.estop || super::credential::owner_settings(db, &r.owner_id)?.estop || bot.estop {
        return Ok(Some("emergency stop is on".into()));
    }
    match bot.state.as_str() {
        "paused" => return Ok(Some("paused".into())),
        "stopped" => return Ok(Some("stopped".into())),
        _ => {}
    }
    Ok(super::api::waiting(code, &bot.id)?["text"].as_str().filter(|t| !t.is_empty()).map(str::to_string))
}

// ── asked from another product ──

/// What [`Code::ask_bot_on_change`] did: the comment that asks, the bot as the comment names it
/// (`rev`, or `ada/rev` for a person's own), and the session and turn its acknowledgement names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    pub comment: String,
    pub bot: String,
    pub session: String,
    pub turn: String,
    /// The same `key` again: the comment it made then, and nothing new.
    pub again: bool,
}

impl Code {
    /// Whether signed-in `person` may write `change`'s repo now, as [`Code::ask_bot_on_change`]
    /// asks of its asker: for another product that writes into roll code on a person's session
    /// (roll previews' resolved note, a review on the change; its note made a work item), so it
    /// asks roll code's rule, never one of its own. A change they can't read (or that's gone) is
    /// a no.
    pub fn person_writes_change(&self, person: &roll_auth::SignedIn, change: &str) -> Result<bool> {
        let caller = self.session_caller(person)?;
        match self.readable_change(&caller, change) {
            Ok((r, _)) => Ok(Code::team_writes(&caller, &r)),
            Err(Error::NotFound(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// The bots `asker` may ask on `change`, as the mention list's rows (`GET …/mentionable`,
    /// the same rule: [`summoner`]). None for someone who can't write the change's repo, as their
    /// mention would summon none.
    pub fn askable_bots(&self, asker: &roll_auth::SignedIn, change: &str) -> Result<Vec<Value>> {
        let caller = self.session_caller(asker)?;
        let (r, _) = self.readable_change(&caller, change)?;
        match author(self, &caller, &r) {
            Ok(author) => askable(self, &caller, &author, &r, &|_, _| true),
            Err(_) => Ok(Vec::new()),
        }
    }

    /// `asker` asks bot `bot` (`rev`, `@rev`, `ada/rev`) on `change`: their comment on its
    /// conversation, `@bot` then `text`, posted through the conversation's own path ([`post`]), so
    /// the mention acknowledges, opens the bot's session and writes its `bot_inbox` row in the
    /// comment's write, as one typed there does. For another product that asks on a person's
    /// behalf while they wait (roll previews' "Ask a bot", docs/previews.md).
    ///
    /// Refused before anything is written unless the comment would summon that bot: only a person
    /// (never the operator, a token with no person behind it or a bot: `not_a_person`, as a
    /// comment's), who can write the change's repo now (403), naming a bot their mention summons
    /// there (404 otherwise, the same for a bot that doesn't exist and one they can't summon, so
    /// nobody learns which bots there are, §7.2).
    pub async fn ask_bot_on_change(&self, asker: &roll_auth::SignedIn, change: &str, bot: &str, text: &str, key: Option<&str>) -> Result<Asked> {
        let caller = self.session_caller(asker)?;
        let (r, c) = self.readable_change(&caller, change)?;
        let who = match author(self, &caller, &r)? {
            who @ Author::Person(_) => who,
            Author::Bot(..) => return Err(Error::Coded(403, roll_auth::person_only::CODE, roll_auth::person_only::COMMENTS.into())),
        };
        if !Code::team_writes(&caller, &r) {
            return Err(Error::Forbidden(format!("asking a bot on a change takes write access to {}", r.full_name())));
        }
        let named = bot.trim().trim_start_matches('@');
        let unknown = || Error::NotFound(format!("a bot @{named} to ask on {}", r.full_name()));
        let (owner_id, handle) = match named.split_once('/') {
            Some((owner, handle)) => (self.db.owner(owner)?.map(|o| o.id), handle),
            None => (Some(r.owner_id.clone()), named),
        };
        let found = match owner_id {
            Some(o) => bot_by_handle(self.db.sql(), &o, handle)?,
            None => None,
        };
        let b = found.ok_or_else(unknown)?;
        if summoner(self, &caller, &who, &b, &r)?.is_none() {
            return Err(unknown());
        }
        let name = mention_name(self, &b, &r);
        let body = format!("@{name} {}", text.trim());
        // `@rev stop` stops its session instead of asking it.
        if stop_command(&body).is_some() {
            return Err(Error::Invalid("say what you're asking".into()));
        }
        let mut input = json!({ "body": body });
        if let Some(key) = key {
            input["key"] = json!(key);
        }
        let (status, Json(comment)) = post(self, &caller, "change", &c.id, &input).await?;
        let ack = comment["acks"].as_array().and_then(|acks| acks.iter().find(|a| a["bot"] == b.id.as_str()));
        let ack = ack.ok_or_else(|| Error::Conflict(format!("@{name} wasn't asked: its access changed as the comment was posted")))?;
        Ok(Asked {
            comment: comment["id"].as_str().unwrap_or_default().to_string(),
            bot: name,
            session: ack["session"].as_str().unwrap_or_default().to_string(),
            turn: ack["turn"].as_str().unwrap_or_default().to_string(),
            again: status == StatusCode::OK,
        })
    }
}
