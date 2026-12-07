//! Requests: what a bot needs from a person (docs/code/bots.md §2.1, "Needs you"). A request is
//! opened in the write of what needs it (a question in a report, a teammate's turn on a person's
//! plan, a check it can't fix, an offer to run on the org's key); a person answers it once
//! (`POST …/bots/requests/{id}/answer`), and the answer acts in the same write: a credential
//! choice on the waiting turn, or a new turn with the answer's words. The Needs-you inbox
//! (`GET /v1/code/bots/inbox`) lists the open ones a person may answer, across every owner.

use super::comments::{Kept, emit_comments};
use super::ways::{Queue, queue_turn};
use super::{bot_by_id, parse_json};
use crate::agents::automations::registry::wake_run;
use crate::api::Body;
use crate::db::now;
use crate::webhooks::Promises;
use crate::{Caller, Code, Error, Result, new_id};
use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use code_sql::{Conn, OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/agents/{owner}/bots/requests/{id}/answer", post(answer))
        .route("/v1/code/bots/inbox", get(inbox))
}

/// A request's row.
pub(crate) struct RequestRow {
    pub id: String,
    pub session: String,
    pub turn: Option<String>,
    pub kind: String,
    pub for_user: Option<String>,
    pub payload: Value,
    pub state: String,
    pub answer: Option<Value>,
    pub answered_by: Option<String>,
    pub deadline: Option<i64>,
    pub on_deadline: Option<String>,
    pub created_at: i64,
    pub answered_at: Option<i64>,
}

const COLS: &str = "id, session_id, turn_id, kind, for_user, payload, state, answer, answered_by, deadline, on_deadline, created_at, answered_at";

fn row(r: &code_sql::Row<'_>) -> code_sql::Result<RequestRow> {
    Ok(RequestRow {
        id: r.get(0)?,
        session: r.get(1)?,
        turn: r.get(2)?,
        kind: r.get(3)?,
        for_user: r.get(4)?,
        payload: parse_json(&r.get::<_, String>(5)?, json!({})),
        state: r.get(6)?,
        answer: r.get::<_, Option<String>>(7)?.map(|a| parse_json(&a, Value::Null)),
        answered_by: r.get(8)?,
        deadline: r.get(9)?,
        on_deadline: r.get(10)?,
        created_at: r.get(11)?,
        answered_at: r.get(12)?,
    })
}

impl RequestRow {
    /// Its state as people see it: an open request past its deadline has expired.
    fn shown_state(&self) -> &str {
        if self.state == "open" && self.deadline.is_some_and(|d| d <= now()) { "expired" } else { &self.state }
    }
}

/// Inside a write: open a request, once per `key`, promising its `bot_request` event.
#[allow(clippy::too_many_arguments)]
pub(crate) fn open(
    c: &Conn<'_>,
    promised: &mut Promises,
    session: &str,
    turn: Option<&str>,
    kind: &str,
    for_user: Option<&str>,
    payload: &Value,
    deadline: Option<i64>,
    on_deadline: Option<&str>,
    key: &str,
) -> code_sql::Result<Vec<Kept>> {
    let id = new_id("brq");
    let n = c.execute(
        "INSERT INTO bot_requests (id, session_id, turn_id, kind, for_user, payload, deadline, on_deadline, key, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (key) DO NOTHING",
        params![id, session, turn, kind, for_user, payload.to_string(), deadline, on_deadline, key, now()],
    )?;
    Ok(if n == 1 { super::events::request(c, promised, session, "opened", &id)?.into_iter().collect() } else { vec![] })
}

/// Inside a write: the open requests of a turn past their deadline are expired.
pub(crate) fn expire_turn(c: &Conn<'_>, promised: &mut Promises, turn: &str) -> code_sql::Result<Vec<Kept>> {
    let ids: Vec<String> = c.query("SELECT id FROM bot_requests WHERE turn_id = ? AND state = 'open' AND deadline IS NOT NULL AND deadline <= ?", params![turn, now()], |r| r.get(0))?;
    let kept = super::events::requests(c, promised, &ids, "expired")?;
    for id in &ids {
        c.execute("UPDATE bot_requests SET state = 'expired' WHERE id = ? AND state = 'open'", [id.as_str()])?;
    }
    Ok(kept)
}

/// `BotRequest` (§10.6).
pub(crate) fn request_json(code: &Code, r: &RequestRow) -> Value {
    let p = &r.payload;
    let options: Vec<Value> = p["options"].as_array().cloned().unwrap_or_default().into_iter().map(|o| json!({ "id": o["id"], "label": o["label"], "primary": o["primary"].as_bool().unwrap_or(false) })).collect();
    json!({
        "id": r.id, "session": r.session, "turn": r.turn, "kind": r.kind,
        "for_user": r.for_user.as_deref().map(|u| code.owner_name_of(u)),
        "title": p["title"].as_str().unwrap_or_default(), "body": p["body"].as_str().unwrap_or_default(), "options": options,
        "state": r.shown_state(), "answer": r.answer.as_ref().map(|a| json!({ "option": a["option"], "text": a["text"] })),
        "answered_by": r.answered_by.as_deref().map(|u| code.owner_name_of(u)), "deadline": r.deadline, "on_deadline": r.on_deadline,
        "created_at": r.created_at, "answered_at": r.answered_at,
    })
}

/// A session's requests, oldest first.
pub(crate) fn of_session(code: &Code, session: &str) -> Result<Vec<RequestRow>> {
    Ok(code.db.sql().query(&format!("SELECT {COLS} FROM bot_requests WHERE session_id = ? ORDER BY created_at, id"), [session], row)?)
}

/// The person a session's open request waits for (`SessionSummary.waiting_for`), when one does;
/// `Some(None)` when an open request names no one (any writer answers it).
pub(crate) fn waiting_for(code: &Code, session: &str) -> Result<Option<Option<String>>> {
    Ok(of_session(code, session)?.into_iter().find(|r| r.shown_state() == "open").map(|r| r.for_user.map(|u| code.owner_name_of(&u))))
}

pub(crate) fn by_id(code: &Code, id: &str) -> Result<Option<RequestRow>> {
    Ok(code.db.sql().query_row(&format!("SELECT {COLS} FROM bot_requests WHERE id = ?"), [id], row).optional()?)
}

/// The caller's own id, for `for_user` and `answered_by`: a person's owner id, or the operator.
fn caller_id(caller: &Caller) -> Option<String> {
    match caller {
        Caller::Owner { id, bot: None, .. } => Some(id.clone()),
        Caller::Admin => Some(super::OPERATOR.into()),
        _ => None,
    }
}

/// Whether `caller` may answer `r`: the person it's for, or, when it names no one, a writer of
/// the session's repo. A bot answers nothing.
fn may_answer(code: &Code, caller: &Caller, r: &RequestRow) -> Result<bool> {
    if caller.bot().is_some() {
        return Ok(false);
    }
    if matches!(caller, Caller::Admin) {
        return Ok(true);
    }
    let me = caller_id(caller);
    match &r.for_user {
        Some(u) => Ok(me.as_deref() == Some(u.as_str())),
        None => {
            let repo: Option<String> = code.db.sql().query_row("SELECT repo_id FROM bot_sessions WHERE id = ?", [r.session.as_str()], |x| x.get(0)).optional()?.flatten();
            Ok(match repo.and_then(|id| code.db.repo_by_id(&id).ok().flatten()) {
                Some(repo) => Code::writes(caller, &repo),
                None => false,
            })
        }
    }
}

/// What an answer did, for after the write.
struct Answered {
    owner: String,
    session: String,
    kept: Vec<Kept>,
    promised: Promises,
    /// It had expired: nothing was answered (410).
    expired: bool,
}

/// `POST /v1/code/agents/{owner}/bots/requests/{id}/answer` (§8.1): `{option, text}`.
async fn answer(State(code): State<Arc<Code>>, caller: Caller, Path((owner, id)): Path<(String, String)>, Body(b): Body) -> Result<Json<Value>> {
    match &caller {
        Caller::Anonymous => return Err(Error::Unauthorized),
        c if c.bot().is_some() => return Err(Error::Forbidden("a bot answers no request: a person does".into())),
        _ => {}
    }
    let o = code.owner_or_404(&owner)?;
    let not_found = || Error::NotFound(format!("request {id}"));
    let r = by_id(&code, &id)?.ok_or_else(not_found)?;
    let (bot_id, repo_id): (String, Option<String>) = code.db.sql().query_row("SELECT bot_id, repo_id FROM bot_sessions WHERE id = ?", [r.session.as_str()], |x| Ok((x.get(0)?, x.get(1)?)))?;
    let bot = bot_by_id(code.db.sql(), &bot_id)?.ok_or_else(not_found)?;
    // The request is the bot owner's, or names a person in this owner (a personal bot's teammate).
    if bot.owner_id != o.id && repo_id.as_deref().and_then(|r| code.db.repo_by_id(r).ok().flatten()).is_none_or(|r| r.owner_id != o.id) {
        return Err(not_found());
    }
    if !may_answer(&code, &caller, &r)? {
        return Err(match caller {
            Caller::Anonymous => Error::Unauthorized,
            _ => not_found(),
        });
    }
    let option = b.get("option").and_then(Value::as_str).map(str::to_string);
    let text = b.get("text").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
    if text.as_ref().is_some_and(|t| t.len() > 16 << 10) {
        return Err(Error::Coded(413, "too_large", "An answer is at most 16 KiB.".into()));
    }
    let options: Vec<String> = r.payload["options"].as_array().map(|l| l.iter().filter_map(|o| o["id"].as_str().map(str::to_string)).collect()).unwrap_or_default();
    match &option {
        Some(opt) if !options.contains(opt) => return Err(Error::Coded(400, "bad_option", format!("{opt} isn't one of this request's answers: {}.", options.join(", ")))),
        // Words alone answer a request with options too (they reach the bot), except a credential
        // choice: whose plan pays is one of its options, never words.
        None if r.kind == "credential" && !options.is_empty() => {
            let labels: Vec<String> = r.payload["options"].as_array().into_iter().flatten().filter_map(|o| o["label"].as_str().map(|l| format!("\"{l}\""))).collect();
            return Err(Error::Coded(400, "bad_option", format!("Words can't answer this: whose plan pays is one of its answers ({}).", labels.join(", "))));
        }
        None if !options.is_empty() && text.is_none() => return Err(Error::Coded(400, "bad_option", format!("Pick one of: {}.", options.join(", ")))),
        None if text.is_none() => return Err(Error::Invalid("text is required: this request asks for words".into())),
        _ => {}
    }
    let me = caller_id(&caller).ok_or(Error::Unauthorized)?;
    // A plan is approved or sent back by a person who writes the goal's repo (§8.3).
    let plan = match r.kind.as_str() {
        "plan" => {
            let repo = repo_id.as_deref().and_then(|x| code.db.repo_by_id(x).ok().flatten()).ok_or_else(not_found)?;
            let work = r.payload["data"]["work"].as_str().and_then(|w| code.db.work(w).ok().flatten()).ok_or_else(not_found)?;
            if !Code::writes(&caller, &repo) {
                return Err(Error::Coded(403, "not_a_writer", "A person who writes the repo approves a plan or asks for changes.".into()));
            }
            Some((repo, work))
        }
        _ => None,
    };
    let done = code.db.sql().write(|c| -> code_sql::Result<std::result::Result<Answered, Error>> {
        let mut promised = Promises::default();
        let at = now();
        let Some(cur) = c.query_row(&format!("SELECT {COLS} FROM bot_requests WHERE id = ?"), [id.as_str()], row).optional()? else { return Ok(Err(not_found())) };
        match cur.state.as_str() {
            "open" if cur.deadline.is_some_and(|d| d <= at) => {
                let kept = super::events::request(c, &mut promised, &cur.session, "expired", &cur.id)?.into_iter().collect();
                c.execute("UPDATE bot_requests SET state = 'expired' WHERE id = ? AND state = 'open'", [id.as_str()])?;
                return Ok(Ok(Answered { owner: bot.owner_id.clone(), session: cur.session.clone(), kept, promised, expired: true }));
            }
            "open" => {}
            "expired" => return Ok(Err(Error::Coded(410, "expired", "This request expired before it was answered.".into()))),
            _ => return Ok(Err(Error::Coded(409, "answered", "This request was answered already.".into()))),
        }
        let answer = json!({ "option": option, "text": text });
        c.execute(
            "UPDATE bot_requests SET state = 'answered', answer = ?, answered_by = ?, answered_at = ? WHERE id = ? AND state = 'open'",
            params![answer.to_string(), me, at, id],
        )?;
        let mut kept: Vec<Kept> = Vec::new();
        let turn = cur.turn.as_deref().and_then(|t| super::turn::turn_by_id(code.db.sql(), t).ok().flatten());
        let purpose = cur.payload["data"]["for"].as_str().unwrap_or_default().to_string();
        match (cur.kind.as_str(), purpose.as_str()) {
            // A teammate's turn on a person's plan (§5.6): the choice goes on the waiting turn.
            ("credential", "teammate") => {
                let mode = match option.as_deref() {
                    Some("mine") => "owner_plan",
                    Some("asker") => "asker_plan",
                    _ => "decline",
                };
                let choice = json!({ "mode": mode, "request": cur.id, "by": me, "plan_of": cur.payload["data"]["asker"] });
                if let Some(t) = &turn {
                    c.execute("UPDATE bot_turns SET choice = ? WHERE id = ?", params![choice.to_string(), t.id])?;
                    if let Some(run) = &t.automation_run {
                        wake_run(c, run)?;
                    }
                }
            }
            // A refused turn's asker runs it on the org's key (§6.4): the same ask, again, chosen.
            ("credential", "offer") => {
                let (Some(t), Some(repo)) = (&turn, repo_id.as_deref().and_then(|r| code.db.repo_by_id(r).ok().flatten())) else { return Ok(Err(not_found())) };
                let (kind, subject): (String, String) = c.query_row("SELECT subject_kind, subject_id FROM bot_sessions WHERE id = ?", [cur.session.as_str()], |x| Ok((x.get(0)?, x.get(1)?)))?;
                let key = format!("answer:{}", cur.id);
                let q = Queue { bot: &bot, kind: &kind, subject: &subject, repo: &repo, origin: &t.origin, asked_by: t.asked_by.as_deref(), principal: &t.principal, attended: true, message: &t.message, key: &key };
                kept.extend(queue_turn(&code, c, &mut promised, &q)?.kept);
                let choice = json!({ "mode": "endpoint", "request": cur.id, "by": me, "endpoint_id": cur.payload["data"]["endpoint"] });
                c.execute("UPDATE bot_turns SET choice = ? WHERE key = ?", params![choice.to_string(), key])?;
            }
            // A lead's plan (§5.7, 3): approved, or sent back with the person's words.
            ("plan", _) => {
                let Some((repo, work)) = &plan else { return Ok(Err(not_found())) };
                let rev = cur.payload["data"]["rev"].as_i64().unwrap_or(0);
                if option.as_deref() == Some("approve") {
                    match super::goals::approve_on(&code, c, &mut promised, repo, work, Some(&bot), rev, &me)? {
                        Ok(q) => kept.extend(q.into_iter().flat_map(|q| q.kept)),
                        Err(e) => {
                            c.execute("UPDATE bot_requests SET state = 'open', answer = NULL, answered_by = NULL, answered_at = NULL WHERE id = ?", [id.as_str()])?;
                            return Ok(Err(e));
                        }
                    }
                } else {
                    let key = format!("answer:{}", cur.id);
                    kept.extend(super::goals::revise_on(&code, c, &mut promised, repo, work, &bot, rev, &me, text.as_deref(), &key)?.into_iter().flat_map(|q| q.kept));
                }
            }
            // A question, or a bot that's stuck: the answer's words are the session's next turn.
            _ => {
                let words = text.clone().or(option.clone()).unwrap_or_default();
                let open: Option<(String, String, Option<String>)> =
                    c.query_row("SELECT subject_kind, subject_id, repo_id FROM bot_sessions WHERE id = ? AND open = 1", [cur.session.as_str()], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?))).optional()?;
                if let Some((kind, subject, Some(repo))) = open
                    && let Some(repo) = code.db.repo_by_id(&repo).ok().flatten()
                    && me != super::OPERATOR
                {
                    let key = format!("answer:{}", cur.id);
                    let origin = turn.as_ref().map_or("chat", |t| t.origin.as_str());
                    let q = Queue { bot: &bot, kind: &kind, subject: &subject, repo: &repo, origin, asked_by: Some(&me), principal: &me, attended: true, message: &words, key: &key };
                    kept.extend(queue_turn(&code, c, &mut promised, &q)?.kept);
                }
            }
        }
        // Answered (not put back open above): its event first.
        let mut all: Vec<Kept> = super::events::request(c, &mut promised, &cur.session, "answered", &cur.id)?.into_iter().collect();
        all.extend(kept);
        Ok(Ok(Answered { owner: bot.owner_id.clone(), session: cur.session.clone(), kept: all, promised, expired: false }))
    })??;
    let Answered { owner, session, kept, mut promised, expired } = done;
    emit_comments(&code, &mut promised, kept);
    code.wake_automations(&owner);
    code.push_bot_session(&session);
    if expired {
        return Err(Error::Coded(410, "expired", "This request expired before it was answered.".into()));
    }
    let r = by_id(&code, &id)?.ok_or_else(not_found)?;
    Ok(Json(request_json(&code, &r)))
}

/// Inside a write: a session's open requests (of `kind`, or all) are withdrawn (it stopped or
/// closed, or a newer plan replaces one).
pub(crate) fn withdraw(c: &Conn<'_>, promised: &mut Promises, session: &str, kind: Option<&str>) -> code_sql::Result<Vec<Kept>> {
    let ids: Vec<String> = c.query("SELECT id FROM bot_requests WHERE session_id = ? AND state = 'open' AND (? IS NULL OR kind = ?)", params![session, kind, kind], |r| r.get(0))?;
    let kept = super::events::requests(c, promised, &ids, "withdrawn")?;
    for id in &ids {
        c.execute("UPDATE bot_requests SET state = 'withdrawn' WHERE id = ? AND state = 'open'", [id.as_str()])?;
    }
    Ok(kept)
}

/// `GET /v1/code/bots/inbox` (§8.4): the caller's Needs you across every owner: the open requests
/// for them, and those for no one in sessions whose repo they write. Newest first, at most 200.
async fn inbox(State(code): State<Arc<Code>>, caller: Caller) -> Result<Json<Vec<Value>>> {
    let me = match &caller {
        Caller::Owner { id, bot: None, .. } => id.clone(),
        Caller::Anonymous => return Err(Error::Unauthorized),
        _ => return Ok(Json(vec![])),
    };
    let rows: Vec<RequestRow> = code.db.sql().query(
        &format!("SELECT {COLS} FROM bot_requests WHERE state = 'open' AND (for_user = ? OR for_user IS NULL) ORDER BY created_at DESC, id DESC LIMIT 1000"),
        [me.as_str()],
        row,
    )?;
    let mut out = Vec::new();
    for r in rows {
        if out.len() >= 200 {
            break;
        }
        if r.shown_state() != "open" || !may_answer(&code, &caller, &r)? {
            continue;
        }
        let Some((bot_id, kind, subject_id)) = code
            .db
            .sql()
            .query_row("SELECT bot_id, subject_kind, subject_id FROM bot_sessions WHERE id = ?", [r.session.as_str()], |x| Ok((x.get::<_, String>(0)?, x.get::<_, String>(1)?, x.get::<_, String>(2)?)))
            .optional()?
        else {
            continue;
        };
        let Some(bot) = bot_by_id(code.db.sql(), &bot_id)? else { continue };
        let subject = match super::api::subject_of(&code, &kind, &subject_id)? {
            Some((repo, v)) if Code::can_read(&caller, &repo) => v,
            Some(_) => continue,
            None => json!({ "kind": kind, "id": subject_id, "repo": null, "number": null, "title": "" }),
        };
        out.push(json!({
            "owner": code.owner_name_of(&bot.owner_id),
            "bot": super::api::public_bot_json(&code, &caller, &bot)?,
            "request": request_json(&code, &r),
            "subject": subject,
        }));
    }
    Ok(Json(out))
}
