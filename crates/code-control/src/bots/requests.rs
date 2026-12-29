//! Requests: what a bot needs from a person (docs/code/bots.md §2.1, "Needs you"). A request is
//! opened in the write of what needs it (a question in a report, a teammate's turn on a person's
//! plan, a check it can't fix, an offer to run on the org's key); a person answers it once
//! (`POST …/bots/requests/{id}/answer`), and the answer acts in the same write: a credential
//! choice on the waiting turn, or a new turn with the answer's words. The Needs-you inbox
//! (`GET /v1/code/bots/inbox`) lists the open ones a person may answer, across every owner.

use super::comments::{Kept, emit_comments};
use super::sessions::{ChatAsk, queue_chat_turn};
use super::ways::{Queue, queue_turn};
use super::{bot_by_id, parse_json};
use crate::agents::automations::registry::wake_run;
use crate::agents::sandbox::api::chat as sandbox;
use crate::api::{Body, Via};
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
    /// The turn queued by a report question's answer, looked up by its unique key. Before chats
    /// could answer without a repo, a saved answer could have no turn at all.
    pub answer_turn: Option<String>,
    pub answered_by: Option<String>,
    pub deadline: Option<i64>,
    pub on_deadline: Option<String>,
    pub created_at: i64,
    pub answered_at: Option<i64>,
}

const COLS: &str = "id, session_id, turn_id, kind, for_user, payload, state, answer, answered_by, deadline, on_deadline, created_at, answered_at, \
    CASE WHEN state = 'answered' AND key LIKE 'question:%' THEN \
      (SELECT t.id FROM bot_turns t WHERE t.key = 'answer:' || bot_requests.id AND t.session_id = bot_requests.session_id) END";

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
        answer_turn: r.get(13)?,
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

/// A tool that needs the person's decision returns the same card on every retry.
pub(crate) fn approval(code: &Code, session: &str, turn: &str, person: &str, payload: &Value, deadline: Option<i64>, key: &str) -> Result<(axum::http::StatusCode, Json<Value>)> {
    code.in_write(|c, p| open(c, p, session, Some(turn), "approval", Some(person), payload, deadline, deadline.map(|_| "decline"), key))?;
    asked(code, key)
}

/// The card opened as `key`, as the tool that asked gets it; its session is pushed.
pub(crate) fn asked(code: &Code, key: &str) -> Result<(axum::http::StatusCode, Json<Value>)> {
    let id: String = code.db.sql().query_row("SELECT id FROM bot_requests WHERE key = ?", [key], |r| r.get(0))?;
    let r = by_id(code, &id)?.ok_or_else(|| Error::NotFound(format!("request {id}")))?;
    code.push_bot_session(&r.session);
    Ok((axum::http::StatusCode::ACCEPTED, Json(json!({ "approval": request_json(code, &r) }))))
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

// ── a thread's own requests ──
//
// A provider's own approval or question on a bot's thread (the request the daemon mirrors) is a
// request like any other: a row opened by `bot.report` the first time it sees it pending, for the
// turn's asker (else any writer of the repo), with `payload.data` `{for: "thread", request,
// machine, thread, type}`. An answer here goes to the daemon as `request.respond`, as the person
// who gave it, and the row closes only once the daemon took it. Answered or cancelled anywhere
// else (the canvas, the session screen, a chat card), the next `bot.report` pass closes the row;
// a turn that ends withdraws its rows.

/// The key of a thread request's row.
fn thread_key(request: &str) -> String {
    format!("thread:{request}")
}

/// A decision's option: its id (the wire's own name) and label.
fn decision_option(d: agent_proto::Decision) -> (&'static str, &'static str) {
    use agent_proto::Decision::*;
    match d {
        Accept => ("accept", "Approve"),
        AcceptForSession => ("accept_for_session", "Approve for this session"),
        Decline => ("decline", "Deny"),
        Cancel => ("cancel", "Deny and stop"),
    }
}

/// Text in a fence no line of it can close.
pub(super) fn fenced(text: &str) -> String {
    let mut fence = "```".to_string();
    while text.contains(&fence) {
        fence.push('`');
    }
    format!("{fence}\n{text}\n{fence}")
}

/// A thread's request as a request's kind (`approval` or `question`) and payload.
fn thread_payload(handle: &str, machine: &str, r: &agent_proto::Request) -> (&'static str, Value) {
    use agent_proto::RequestBody;
    let data = |kind: &str| json!({ "for": "thread", "request": r.id.as_str(), "machine": machine, "thread": r.thread.as_str(), "type": kind });
    match &r.body {
        RequestBody::Approval(a) => {
            let mut body = vec![a.title.clone()];
            if let Some(c) = a.command.as_deref().filter(|c| !c.is_empty()) {
                body.push(fenced(c));
            }
            if !a.files.is_empty() {
                body.push(a.files.iter().take(50).map(|f| format!("- {}", f.path)).collect::<Vec<_>>().join("\n"));
            }
            if let Some(why) = a.reason.as_deref().filter(|w| !w.is_empty()) {
                body.push(format!("Why: {why}"));
            }
            let options: Vec<Value> = a
                .decisions
                .iter()
                .map(|d| {
                    let (id, label) = decision_option(*d);
                    json!({ "id": id, "label": label, "primary": *d == agent_proto::Decision::Accept })
                })
                .collect();
            let title = format!("@{handle} asks to go ahead: {}", super::turn::first_line(&a.title, 150));
            // What a chat card adds to it, or can't show (`chatops::cards::said`).
            let mut data = data("approval");
            data["partial"] = json!(!crate::chatops::cards::said(a).1);
            data["folder"] = json!(a.cwd);
            data["for_session"] = json!(crate::chatops::cards::for_session(a));
            ("approval", json!({ "title": title, "body": body.join("\n\n"), "options": options, "data": data }))
        }
        RequestBody::Questions { questions } => {
            let (body, options) = match questions.as_slice() {
                [q] => {
                    let options: Vec<Value> = q.options.iter().enumerate().map(|(i, o)| json!({ "id": format!("o{i}"), "label": o.label, "primary": false })).collect();
                    (q.question.clone(), options)
                }
                qs => {
                    let lines: Vec<String> = qs
                        .iter()
                        .enumerate()
                        .map(|(i, q)| {
                            let choices = q.options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>().join(" / ");
                            let choices = if choices.is_empty() { String::new() } else { format!(" ({choices})") };
                            format!("{}. **{}**: {}{choices}", i + 1, q.header, q.question)
                        })
                        .collect();
                    (lines.join("\n"), vec![])
                }
            };
            ("question", json!({ "title": format!("@{handle} needs your answer"), "body": body, "options": options, "data": data("questions") }))
        }
    }
}

/// The answer a person gave, as the provider takes it: an approval's decision (the words a note
/// back to the agent); a question's option or words; several questions' words, for each.
fn thread_response(r: &agent_proto::Request, option: Option<&str>, text: Option<&str>) -> Result<agent_proto::Response> {
    use agent_proto::{RequestBody, Response};
    match &r.body {
        RequestBody::Approval(a) => {
            let Some(d) = option.and_then(|o| a.decisions.iter().find(|d| decision_option(**d).0 == o)) else {
                let ids: Vec<&str> = a.decisions.iter().map(|d| decision_option(*d).0).collect();
                return Err(Error::Coded(400, "bad_option", format!("Pick one of: {}.", ids.join(", "))));
            };
            Ok(Response::Decision { decision: *d, message: text.map(str::to_string) })
        }
        RequestBody::Questions { questions } => {
            let picked = option.and_then(|o| o.strip_prefix('o')).and_then(|i| i.parse::<usize>().ok());
            let answers = questions
                .iter()
                .map(|q| {
                    let label = picked.filter(|_| questions.len() == 1).and_then(|i| q.options.get(i)).map(|o| o.label.clone());
                    let words = match (label, text) {
                        (Some(l), Some(t)) => format!("{l}: {t}"),
                        (Some(l), None) => l,
                        (None, Some(t)) => t.to_string(),
                        (None, None) => String::new(),
                    };
                    (q.id.clone(), words)
                })
                .collect::<std::collections::BTreeMap<_, _>>();
            if answers.values().any(String::is_empty) {
                return Err(Error::Invalid("text is required: this request asks for words".into()));
            }
            Ok(Response::Answers { answers })
        }
    }
}

/// What a resolved thread request's answer was, as a row's `answer` (`option` when it was one).
fn thread_answer(r: &agent_proto::Request) -> Value {
    use agent_proto::{RequestBody, Response};
    match (&r.body, &r.response) {
        (_, Some(Response::Decision { decision, message })) => json!({ "option": decision_option(*decision).0, "text": message }),
        (RequestBody::Questions { questions }, Some(Response::Answers { answers })) => {
            let option = match questions.as_slice() {
                [q] => answers.get(&q.id).and_then(|a| q.options.iter().position(|o| &o.label == a)).map(|i| format!("o{i}")),
                _ => None,
            };
            let text = option.is_none().then(|| {
                // One reply in the chat answers every part of a grouped question. The mirror
                // confirms it once per id. Keep the person's words once, just as the POST does.
                let mut words = answers.values();
                if let Some(first) = words.next()
                    && words.all(|v| v == first)
                {
                    return first.clone();
                }
                answers.values().cloned().collect::<Vec<_>>().join("; ")
            });
            json!({ "option": option, "text": text })
        }
        _ => json!({ "option": null, "text": null }),
    }
}

/// Inside a write: a resolved thread request's row is answered (by whoever the daemon says
/// answered it), a cancelled one's withdrawn. Nothing when it's closed already.
fn close_thread_row(c: &Conn<'_>, promised: &mut Promises, session: &str, id: &str, r: &agent_proto::Request) -> code_sql::Result<Vec<Kept>> {
    match r.status {
        agent_proto::RequestStatus::Pending => Ok(vec![]),
        agent_proto::RequestStatus::Resolved => {
            let by = r.resolved_by.as_deref().unwrap_or(super::OPERATOR);
            let by: String = match by {
                "admin" | "roll" => super::OPERATOR.to_string(),
                name => c.query_row("SELECT id FROM owners WHERE name = ?", [name], |x| x.get(0)).optional()?.unwrap_or_else(|| name.to_string()),
            };
            let at = r.resolved_at.map_or_else(now, |ms| (ms / 1000) as i64);
            let n = c.execute(
                "UPDATE bot_requests SET state = 'answered', answer = ?, answered_by = ?, answered_at = ? WHERE id = ? AND state = 'open'",
                params![thread_answer(r).to_string(), by, at, id],
            )?;
            Ok(if n == 1 { super::events::request(c, promised, session, "answered", id)?.into_iter().collect() } else { vec![] })
        }
        agent_proto::RequestStatus::Cancelled => {
            let kept = super::events::request(c, promised, session, "withdrawn", id)?.into_iter().collect();
            let n = c.execute("UPDATE bot_requests SET state = 'withdrawn' WHERE id = ? AND state = 'open'", [id])?;
            Ok(if n == 1 { kept } else { vec![] })
        }
    }
}

/// A turn's thread as `bot.report` sees it, for [`sync_thread`].
pub(crate) struct OnThread<'a> {
    pub session: &'a str,
    pub turn: &'a str,
    /// Who answers: the turn's asker when a person asked, else any writer of the repo (`None`).
    pub for_user: Option<&'a str>,
    pub handle: &'a str,
    pub machine: &'a str,
    pub thread: &'a str,
    pub run: &'a str,
}

/// The thread's own requests on the turn's run, as the session's requests: each pending one
/// opened once, those answered or cancelled since closed. Whether anything changed.
pub(crate) fn sync_thread(code: &Code, on: &OnThread<'_>) -> Result<bool> {
    let rows: Vec<String> =
        code.db.sql().query("SELECT json FROM agent_entities WHERE machine_id = ? AND kind = 'request' AND thread = ?", [on.machine, on.thread], |r| r.get(0))?;
    let mirrored: Vec<agent_proto::Request> = rows
        .iter()
        .filter_map(|j| match serde_json::from_str::<agent_proto::Entity>(j) {
            Ok(agent_proto::Entity::Request(r)) if r.run.as_str() == on.run => Some(r),
            _ => None,
        })
        .collect();
    if mirrored.is_empty() {
        return Ok(false);
    }
    let (changed, kept, mut promised) = code.db.sql().write(|c| -> code_sql::Result<_> {
        // A chat without a repo has no webhook events. Its stream still needs every change,
        // including a second question while the turn stays in the waiting state.
        let rows: Vec<(String, String, String)> = c.query("SELECT key, id, state FROM bot_requests WHERE turn_id = ? AND key LIKE 'thread:%'", [on.turn], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let mut changed = false;
        let mut promised = Promises::default();
        let mut kept = Vec::new();
        for r in &mirrored {
            let key = thread_key(r.id.as_str());
            let existing = rows.iter().find(|(k, ..)| k == &key);
            match (existing, r.status) {
                (None, agent_proto::RequestStatus::Pending) => {
                    let (kind, payload) = thread_payload(on.handle, on.machine, r);
                    kept.extend(open(c, &mut promised, on.session, Some(on.turn), kind, on.for_user, &payload, None, None, &key)?);
                }
                (_, agent_proto::RequestStatus::Pending) => continue,
                (Some((_, id, state)), _) if state == "open" => kept.extend(close_thread_row(c, &mut promised, on.session, id, r)?),
                _ => continue,
            }
            changed = true;
        }
        Ok((changed, kept, promised))
    })?;
    emit_comments(code, &mut promised, kept);
    Ok(changed)
}

/// Inside a write: a turn that ended withdraws its thread requests still open (its run, and so
/// the provider's question, is over).
pub(crate) fn withdraw_thread(c: &Conn<'_>, promised: &mut Promises, turn: &str) -> code_sql::Result<Vec<Kept>> {
    let ids: Vec<String> = c.query("SELECT id FROM bot_requests WHERE turn_id = ? AND state = 'open' AND key LIKE 'thread:%'", [turn], |r| r.get(0))?;
    let kept = super::events::requests(c, promised, &ids, "withdrawn")?;
    for id in &ids {
        c.execute("UPDATE bot_requests SET state = 'withdrawn' WHERE id = ? AND state = 'open'", [id.as_str()])?;
    }
    Ok(kept)
}

/// The answer to a thread's request (`answer`'s for `data.for == "thread"`): sent to the home as
/// `request.respond`, as the person who answered; the row is answered once the daemon took it.
/// An offline home sends nothing and the request stays open (503 `home_offline`).
async fn answer_thread(code: &Arc<Code>, caller: &Caller, handle: &str, r: &RequestRow, option: Option<&str>, text: Option<&str>, me: &str) -> Result<Json<Value>> {
    let answered = || Error::Coded(409, "answered", "This request was answered already.".into());
    if r.shown_state() != "open" {
        return Err(answered());
    }
    let data = &r.payload["data"];
    let (Some(machine), Some(request)) = (data["machine"].as_str(), data["request"].as_str()) else { return Err(Error::NotFound(format!("request {}", r.id))) };
    let Some(m) = crate::agents::store::machine(code.db.sql(), machine)?.filter(|m| !m.revoked) else {
        return Err(Error::Coded(409, "home_gone", format!("@{handle}'s home is gone, and its question with it.")));
    };
    let pending = match crate::agents::store::mirrored(code.db.sql(), machine, agent_proto::EntityKind::Request, request)? {
        Some(agent_proto::Entity::Request(t)) if t.status == agent_proto::RequestStatus::Pending => t,
        Some(agent_proto::Entity::Request(t)) => {
            code.in_write(|c, p| close_thread_row(c, p, &r.session, &r.id, &t))?;
            code.push_bot_session(&r.session);
            return Err(answered());
        }
        _ => return Err(answered()),
    };
    let response = thread_response(&pending, option, text)?;
    // The same answer from the same person is one command (a retry after a timeout runs once).
    let digest = {
        use roll_crypto::sha2::Digest;
        let h = roll_crypto::sha2::Sha256::digest(json!([me, option, text]).to_string().as_bytes());
        hex::encode(&h[..6])
    };
    let by = if me == super::OPERATOR { super::OPERATOR.to_string() } else { caller.identity().unwrap_or_else(|| super::OPERATOR.into()) };
    let cmd = agent_proto::Command::RequestRespond { request: pending.id.clone(), response, outside: false };
    if let agent_proto::Reply::Error(e) = code.machine_command(&m, format!("bot_answer_{}_{digest}", r.id), by, cmd, None).await {
        use agent_proto::ErrorCode::*;
        return Err(match e.code {
            MachineOffline => Error::Coded(503, "home_offline", format!("@{handle}'s home is offline, so the answer wasn't sent. The question stays open: answer it again once the home is back.")),
            Timeout => Error::Coded(503, "not_sent", format!("@{handle}'s home didn't answer in time. If the question is still open, answer it again.")),
            Conflict | NotFound => answered(),
            Invalid => Error::Coded(400, "bad_option", e.message),
            _ => Error::Coded(502, "home_refused", format!("@{handle}'s home refused the answer: {}", e.message)),
        });
    }
    let at = now();
    code.in_write(|c, p| {
        let n = c.execute(
            "UPDATE bot_requests SET state = 'answered', answer = ?, answered_by = ?, answered_at = ? WHERE id = ? AND state = 'open'",
            params![json!({ "option": option, "text": text }).to_string(), me, at, r.id],
        )?;
        Ok(if n == 1 { super::events::request(c, p, &r.session, "answered", &r.id)?.into_iter().collect() } else { vec![] })
    })?;
    code.push_bot_session(&r.session);
    let r = by_id(code, &r.id)?.ok_or_else(|| Error::NotFound(format!("request {}", r.id)))?;
    Ok(Json(request_json(code, &r)))
}

/// `BotRequest` (§10.6).
pub(crate) fn request_json(code: &Code, r: &RequestRow) -> Value {
    let p = &r.payload;
    let options: Vec<Value> = p["options"].as_array().cloned().unwrap_or_default().into_iter().map(|o| json!({ "id": o["id"], "label": o["label"], "primary": o["primary"].as_bool().unwrap_or(false) })).collect();
    let thread_request = (p["data"]["for"] == "thread").then(|| p["data"]["request"].clone());
    let sandbox = (p["data"]["for"] == "sandbox").then(|| p["data"]["operation"]["action"].clone());
    let platform = (p["data"]["for"] == "platform").then(|| {
        let d = &p["data"];
        json!({ "approval": d["approval"], "tool": d["tool"], "product": d["product"], "action": d["action"], "resource": d["resource"], "outside": d["outside"] == true,
            "creates": d["creates"] == true, "name": d["name"], "project": d["project"], "environment": d["environment"],
            // A card from before roll kept the call says it shows less: it has no yes.
            "partial": d["partial"] != false || !d["call"].is_object(), "call": d["call"], "into": d["into"] })
    });
    let answer = r.answer.as_ref().map(|a| {
        let mut v = json!({ "option": a["option"], "text": a["text"] });
        if sandbox.is_some() {
            v["sandbox"] = a["sandbox"].clone();
        }
        if !a["github"].is_null() {
            v["github"] = a["github"].clone();
            // The import's progress, live: importing → done, or error with why (§4.6).
            if let Some(repo) = a["github"]["repo"].as_str().and_then(|n| n.split_once('/')).and_then(|(o, n)| code.find_repo_following(o, n).ok()) {
                v["github"]["import"] = super::github::import_of(code, &repo.id);
            }
        }
        // What an org's card came to (§4.7): `{name, display_name}` or `{error, code}`.
        if !a["org"].is_null() {
            v["org"] = a["org"].clone();
        }
        // What a placement card's answer came to (§4.5): `{made}` or `{error}`.
        if p["data"]["for"] == "place" && !a["place"].is_null() {
            v["place"] = a["place"].clone();
        }
        if r.kind == "question" && thread_request.is_none() {
            v["turn"] = json!(r.answer_turn);
        }
        // The follow-up a yes to it queued (§5.14, "Parked steps").
        if !p["data"]["resumed"].is_null() {
            v["turn"] = p["data"]["resumed"].clone();
        }
        v
    });
    json!({
        "id": r.id, "session": r.session, "turn": r.turn, "kind": r.kind, "thread_request": thread_request, "manage": super::manage::manage_json(code, &p["data"]),
        "place": super::place::place_json(&p["data"]), "profile_secret": super::profile::secret_json(&p["data"]),
        "profile_confirm": super::profile::confirm_json(&p["data"]), "profile_connect": super::profile::connect_json(&p["data"]),
        "sandbox": sandbox, "platform": platform, "github": super::github::request_github(code, &p["data"]), "org": super::orgs::request_org(&p["data"]), "for_user": r.for_user.as_deref().map(|u| code.owner_name_of(u)),
        "title": p["title"].as_str().unwrap_or_default(), "body": p["body"].as_str().unwrap_or_default(), "options": options,
        "state": r.shown_state(), "answer": answer, "parked": p["data"]["parked"] == true,
        "answered_by": r.answered_by.as_deref().map(|u| code.owner_name_of(u)), "deadline": r.deadline, "on_deadline": r.on_deadline,
        "created_at": r.created_at, "answered_at": r.answered_at,
    })
}

/// A session's requests, oldest first.
pub(crate) fn of_session(code: &Code, session: &str) -> Result<Vec<RequestRow>> {
    Ok(code.db.sql().query(&format!("SELECT {COLS} FROM bot_requests WHERE session_id = ? ORDER BY created_at, id"), [session], row)?)
}

/// A chat's requests for one page of its turns (seq `from` up to `before`) and every open one.
pub(crate) fn of_chat_page(code: &Code, session: &str, from: i64, before: i64) -> Result<Vec<RequestRow>> {
    Ok(code.db.sql().query(
        &format!(
            "SELECT {COLS} FROM bot_requests WHERE session_id = ?1 AND (state = 'open' OR turn_id IN (SELECT id FROM bot_turns WHERE session_id = ?1 AND seq >= ?2 AND seq < ?3)) \
             ORDER BY created_at, id LIMIT 200"
        ),
        params![session, from, before],
        row,
    )?)
}

/// The person a session's open request waits for (`SessionSummary.waiting_for`), when one does;
/// `Some(None)` when an open request names no one (any writer answers it).
pub(crate) fn waiting_for(code: &Code, session: &str) -> Result<Option<Option<String>>> {
    let open: Vec<RequestRow> = code.db.sql().query(&format!("SELECT {COLS} FROM bot_requests WHERE session_id = ? AND state = 'open' ORDER BY created_at, id LIMIT 50"), [session], row)?;
    Ok(open.into_iter().find(|r| r.shown_state() == "open").map(|r| r.for_user.map(|u| code.owner_name_of(&u))))
}

pub(crate) fn by_id(code: &Code, id: &str) -> Result<Option<RequestRow>> {
    Ok(code.db.sql().query_row(&format!("SELECT {COLS} FROM bot_requests WHERE id = ?"), [id], row).optional()?)
}

/// The caller's own id, for `for_user` and `answered_by`: the person they act as
/// (`bots::acting_person`: a signed-in admin's own owner), or the operator.
fn caller_id(caller: &Caller) -> Option<String> {
    super::acting_person(caller)
}

/// Whether `caller` may answer `r`: the person it's for, or, when it names no one, a writer of
/// the session's repo (a chat's: its own person). A bot answers nothing.
fn may_answer(code: &Code, caller: &Caller, r: &RequestRow) -> Result<bool> {
    if caller.bot().is_some() {
        return Ok(false);
    }
    // A platform card decides in roll-access, as its answerer, about its person's own things
    // (docs/code/bots.md §5.14): only that person answers it. Any admin only for the operator's.
    if r.payload["data"]["for"] == "platform" {
        return Ok(match r.for_user.as_deref() {
            Some(super::OPERATOR) => matches!(caller, Caller::Admin),
            Some(u) => caller_id(caller).as_deref() == Some(u),
            None => false,
        });
    }
    if matches!(caller, Caller::Admin) {
        return Ok(true);
    }
    let me = caller_id(caller);
    match &r.for_user {
        Some(u) => Ok(me.as_deref() == Some(u.as_str())),
        None => {
            let (kind, subject, repo): (String, String, Option<String>) =
                code.db.sql().query_row("SELECT subject_kind, subject_id, repo_id FROM bot_sessions WHERE id = ?", [r.session.as_str()], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)))?;
            if kind == "chat" {
                return Ok(me.as_deref() == Some(subject.as_str()));
            }
            Ok(match repo.map(|id| code.db.repo_by_id(&id)).transpose()?.flatten() {
                Some(repo) => Code::team_writes(caller, &repo),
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

/// `POST /v1/code/agents/{owner}/bots/requests/{id}/answer` (§8.1): `{option, text}`, by a person
/// in their signed-in session (never a token: an agent picks no plan to pay, nor approves one).
async fn answer(State(code): State<Arc<Code>>, caller: Caller, via: Via, Path((owner, id)): Path<(String, String)>, Body(b): Body) -> Result<Json<Value>> {
    match &caller {
        Caller::Anonymous => return Err(Error::Unauthorized),
        c if c.bot().is_some() => return Err(Error::Forbidden("a bot answers no request: a person does".into())),
        _ => {}
    }
    let o = code.owner_or_404(&owner)?;
    let not_found = || Error::NotFound(format!("request {id}"));
    let r = by_id(&code, &id)?.ok_or_else(not_found)?;
    let (bot_id, repo_id, kind): (String, Option<String>, String) =
        code.db.sql().query_row("SELECT bot_id, repo_id, subject_kind FROM bot_sessions WHERE id = ?", [r.session.as_str()], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)))?;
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
    code.person_decides(&caller, via, "Answering a bot's request", "/dashboard/bots/inbox")?;
    let option = b.get("option").and_then(Value::as_str).map(str::to_string);
    let text = b.get("text").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
    let sandbox = r.kind == "approval" && r.payload["data"]["for"] == "sandbox";
    if sandbox {
        if kind != "chat" || o.id != bot.owner_id {
            return Err(not_found());
        }
        match option.as_deref() {
            Some("approve") => sandbox::check(&code, &caller, &o, &bot)?,
            Some("decline") => {}
            _ => return Err(Error::Coded(400, "bad_option", "Choose the sandbox action or decline it.".into())),
        }
    }
    // A bot's GitHub import card is its person's alone to answer (§4.6).
    super::github::check_answer(&code, &caller, &r, option.as_deref(), text.as_deref())?;
    // An org's card (§4.7) is its person's alone, with the handle they may have changed on it.
    let org_name = super::orgs::check_answer(&code, &caller, &r, option.as_deref(), b.get("name").and_then(Value::as_str))?;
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
    // A call on roll's platform that asked (§5.14): the person decides its approval in roll-access,
    // as themselves, before the card says so. Approved, a call still waiting runs now; one the bot
    // sends again with the approval runs once (a later turn of the chat takes it over).
    if r.kind == "approval" && r.payload["data"]["for"] == "platform" {
        let Some(approval) = r.payload["data"]["approval"].as_str() else { return Err(not_found()) };
        // A crossing's card (§4.5) is answered `space:<owner>` or `decline`, as a placement card is.
        let yes = match option.as_deref() {
            Some("decline") => false,
            Some(o) if options.iter().any(|x| x == o) && (o == "approve" || o.starts_with("space:")) => true,
            _ => return Err(Error::Coded(400, "bad_option", "Pick one of the card's answers.".into())),
        };
        if r.shown_state() != "open" {
            return Err(Error::Coded(409, "answered", "This request was answered already.".into()));
        }
        if yes {
            super::platform::check_crossing(&code, &bot.id, &r.payload["data"])?;
        }
        super::platform::decide(&code, approval, yes, &me)?;
    }
    // A profile secret's card is `saved` only once the key is in the person's own project (§7.9).
    if r.kind == "approval" && r.payload["data"]["for"] == "profile_secret" && option.as_deref() == Some("saved") {
        super::profile::check_saved(&code, r.for_user.as_deref().unwrap_or(&me), &r.payload["data"]).await?;
    }
    // A connection's card is `connected` only once the person is (docs/mcp.md, "A person's own connections").
    if r.kind == "approval" && r.payload["data"]["for"] == "profile_connect" && option.as_deref() == Some("connected") {
        super::profile::check_connected(&code, r.for_user.as_deref().unwrap_or(&me), &r.payload["data"])?;
    }
    // The provider's own question goes to the thread, not to a new turn.
    if r.payload["data"]["for"] == "thread" {
        return answer_thread(&code, &caller, &bot.handle, &r, option.as_deref(), text.as_deref(), &me).await;
    }
    // Work and endpoint offers use the subject's repo. A chat message picks its repo at dispatch.
    let repo = if kind == "chat" && r.payload["data"]["for"] != "offer" { None } else { repo_id.as_deref().map(|id| code.db.repo_by_id(id)).transpose()?.flatten() };
    // On an open daemon the operator sends a message as the bot's maker, just like POST …/chat.
    let author = if me == super::OPERATOR { super::sessions::asker(&code, &caller, &bot)?.by } else { me.clone() };
    // A plan is approved or sent back by a person who writes the goal's repo (§8.3).
    let plan = match r.kind.as_str() {
        "plan" => {
            let repo = repo.as_ref().ok_or_else(not_found)?;
            let work = r.payload["data"]["work"].as_str().and_then(|w| code.db.work(w).ok().flatten()).ok_or_else(not_found)?;
            if !Code::team_writes(&caller, repo) {
                return Err(Error::Coded(403, "not_a_writer", "A person who writes the repo approves a plan or asks for changes.".into()));
            }
            Some((repo, work))
        }
        _ => None,
    };
    let done = code.db.sql().write(|c| -> Result<Answered> {
        let mut promised = Promises::default();
        let at = now();
        let cur = c.query_row(&format!("SELECT {COLS} FROM bot_requests WHERE id = ?"), [id.as_str()], row).optional()?.ok_or_else(not_found)?;
        match cur.state.as_str() {
            "open" if cur.deadline.is_some_and(|d| d <= at) => {
                let kept = super::events::request(c, &mut promised, &cur.session, "expired", &cur.id)?.into_iter().collect();
                c.execute("UPDATE bot_requests SET state = 'expired' WHERE id = ? AND state = 'open'", [id.as_str()])?;
                return Ok(Answered { owner: bot.owner_id.clone(), session: cur.session.clone(), kept, promised, expired: true });
            }
            "open" => {}
            "expired" => return Err(Error::Coded(410, "expired", "This request expired before it was answered.".into())),
            _ => return Err(Error::Coded(409, "answered", "This request was answered already.".into())),
        }
        let answer = json!({ "option": option, "text": text });
        let changed = c.execute(
            "UPDATE bot_requests SET state = 'answered', answer = ?, answered_by = ?, answered_at = ? WHERE id = ? AND state = 'open'",
            params![answer.to_string(), me, at, id],
        )?;
        if changed != 1 {
            return Err(Error::Coded(409, "answered", "This request was answered already.".into()));
        }
        let mut kept: Vec<Kept> = Vec::new();
        let turn = cur.turn.as_deref().map(|t| super::turn::turn_on(c, t)).transpose()?.flatten();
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
                let t = turn.as_ref().ok_or_else(not_found)?;
                let repo = repo.as_ref().ok_or_else(not_found)?;
                let (kind, subject): (String, String) = c.query_row("SELECT subject_kind, subject_id FROM bot_sessions WHERE id = ?", [cur.session.as_str()], |x| Ok((x.get(0)?, x.get(1)?)))?;
                let key = format!("answer:{}", cur.id);
                let q = Queue {
                    bot: &bot,
                    kind: &kind,
                    subject: &subject,
                    repo,
                    origin: &t.origin,
                    asked_by: t.asked_by.as_deref(),
                    principal: &t.principal,
                    attended: true,
                    message: &t.message,
                    key: &key,
                };
                kept.extend(queue_turn(&code, c, &mut promised, &q)?.kept);
                let choice = json!({ "mode": "endpoint", "request": cur.id, "by": me, "endpoint_id": cur.payload["data"]["endpoint"] });
                c.execute("UPDATE bot_turns SET choice = ? WHERE key = ?", params![choice.to_string(), key])?;
            }
            // A lead's plan (§5.7, 3): approved, or sent back with the person's words.
            ("plan", _) => {
                let (repo, work) = plan.as_ref().ok_or_else(not_found)?;
                let rev = cur.payload["data"]["rev"].as_i64().unwrap_or(0);
                if option.as_deref() == Some("approve") {
                    let queued = super::goals::approve_on(&code, c, &mut promised, repo, work, Some(&bot), rev, &me)??;
                    kept.extend(queued.into_iter().flat_map(|q| q.kept));
                } else {
                    let key = format!("answer:{}", cur.id);
                    kept.extend(super::goals::revise_on(&code, c, &mut promised, repo, work, &bot, rev, &me, text.as_deref(), &key)?.into_iter().flat_map(|q| q.kept));
                }
            }
            // Apply the exact change after this write on approval. The card records the
            // outcome, so answering it doesn't start another model turn.
            // A platform card's answer was decided in roll-access above: the bot's call (waiting, or
            // sent again) runs or is refused there. A turn that ended is carried on by its own
            // owner (§5.12, "Parked asks": after this match, a parked turn's yes carries it on).
            // A bot's write to the person's profile (§7.9): kept or dropped in this same write.
            ("approval", "profile_confirm") => super::profile::answer_confirm(c, cur.for_user.as_deref().unwrap_or(&me), &cur.payload["data"], option.as_deref())?,
            // An org's card (§4.7): made, or not, after this write.
            ("approval", "manage" | "sandbox" | "profile_secret" | "profile_connect" | "platform" | "org") => {}
            // A placement card (§4.6) is applied after this write; one for a GitHub import (§4.6)
            // that the person declined is the bot's next turn now.
            ("approval", "place") if super::github::import_data(&cur.payload["data"]).is_none() => {}
            // A GitHub import (§4.6): a declined one is the bot's next turn now; an approved
            // one's comes once it's done.
            ("approval", "github_import" | "place") => kept.extend(super::github::answered_on(&code, c, &mut promised, &cur, repo.as_ref(), option.as_deref(), text.as_deref())?),
            // A question, or a bot that's stuck: the answer's words are the session's next turn.
            _ => {
                let words = text.clone().or(option.clone()).unwrap_or_default();
                let open: Option<(String, String, Option<String>)> = c
                    .query_row("SELECT subject_kind, subject_id, repo_id FROM bot_sessions WHERE id = ? AND open = 1", [cur.session.as_str()], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)))
                    .optional()?;
                let (kind, subject, current_repo) = open.ok_or_else(not_found)?;
                let key = format!("answer:{}", cur.id);
                if kind == "chat" {
                    // This is the person's own message, even if a routine or a teammate prompted
                    // the question. Use the same identity and queue as a message from their chat.
                    if author != subject || !Code::bot_member(&caller, &bot.owner_id) {
                        return Err(not_found());
                    }
                    let ask =
                        ChatAsk { bot: &bot, person: &subject, asked_by: Some(&author), principal: &author, attended: true, direct: true, origin: "chat", message: &words, model: bot.model.clone(), key: &key, routine: None, carries: None };
                    let (_, event) = queue_chat_turn(c, &mut promised, &cur.session, false, &ask)?;
                    kept.extend(event);
                } else {
                    let repo = repo.as_ref().filter(|r| current_repo.as_ref() == Some(&r.id)).ok_or_else(not_found)?;
                    // A carry-on's answer is the ask it carried on.
                    let origin = match turn.as_ref().map(|t| t.origin.as_str()) {
                        Some(super::turn::CARRY_ON_ORIGIN) => c
                            .query_row("SELECT origin FROM bot_turns WHERE session_id = ? AND origin != ? ORDER BY seq DESC LIMIT 1", params![cur.session, super::turn::CARRY_ON_ORIGIN], |x| x.get(0))
                            .optional()?
                            .unwrap_or_else(|| "chat".to_string()),
                        Some(o) => o.to_string(),
                        None => "chat".to_string(),
                    };
                    let origin = origin.as_str();
                    let q = Queue { bot: &bot, kind: &kind, subject: &subject, repo, origin, asked_by: Some(&author), principal: &author, attended: true, message: &words, key: &key };
                    kept.extend(queue_turn(&code, c, &mut promised, &q)?.kept);
                }
                // Asked from a Slack or Discord thread: the answer's turn reports there too.
                if let Some(t) = &turn {
                    c.execute("UPDATE bot_turns SET chat_thread = (SELECT chat_thread FROM bot_turns WHERE id = ?) WHERE key = ? AND chat_thread IS NULL", params![t.id, key])?;
                }
            }
        }
        // A turn that ended waiting on its cards (§5.14, "Parked steps"): each card resolving
        // looks at them all again. A platform yes counts once roll-access says it's approved (a
        // policy that wants two people's yes isn't, after the first); a change to bots on its
        // yes is made below, with its follow-up in the change's own write.
        let made_below = purpose == super::parked::MANAGE && option.as_deref() == Some("approve");
        if cur.kind == "approval" && [super::parked::PLATFORM, super::parked::MANAGE].contains(&purpose.as_str()) && !made_below {
            kept.extend(super::parked::answered(c, &code, &mut promised, &bot, &cur)?);
        }
        // Its event first. A failed action rolls back the answer with it.
        let mut all: Vec<Kept> = super::events::request(c, &mut promised, &cur.session, "answered", &cur.id)?.into_iter().collect();
        all.extend(kept);
        Ok(Answered { owner: bot.owner_id.clone(), session: cur.session.clone(), kept: all, promised, expired: false })
    })?;
    let Answered { owner, session, kept, mut promised, expired } = done;
    let platform_turn = r.turn.clone().filter(|_| r.payload["data"]["for"] == super::parked::PLATFORM);
    emit_comments(&code, &mut promised, kept);
    // A bot's change that waited for the person (§4.4): theirs to make now, through its route.
    if !expired && r.kind == "approval" && r.payload["data"]["for"] == "manage" && option.as_deref() == Some("approve") {
        // Made with the card's outcome and its turn's follow-up in one write (§5.14); one that
        // can't be made says so on the card and in the follow-up, and to the person.
        let card = by_id(&code, &id)?.ok_or_else(not_found)?;
        let made = super::parked::manage_approved(&code, &caller, &bot, &card).await;
        if made.is_err() {
            code.push_bot_session(&r.session);
        }
        made?;
    }
    if !expired && r.kind == "approval" && r.payload["data"]["for"] == "profile_confirm" {
        super::profile::push(&code, r.for_user.as_deref().unwrap_or(&me));
    }
    // A placement card (§4.5): made where the person chose, as them. The card keeps what it came to
    // (`answer.place`: what was made, or why nothing was), and the chat's place is set only when
    // something was made. One for a GitHub import (§4.6) is the import's: below.
    let place_import = r.kind == "approval" && r.payload["data"]["for"] == "place" && super::github::import_data(&r.payload["data"]).is_some();
    if !expired && !place_import && r.kind == "approval" && r.payload["data"]["for"] == "place"
        && let Some(opt) = option.as_deref().filter(|o| o.starts_with("space:"))
    {
        let outcome = match super::place::approved(&code, &caller, &r.session, &r.payload, opt).await {
            Ok(made) => json!({ "made": made }),
            Err(e) => json!({ "error": e.to_string(), "code": match &e { Error::Coded(_, c, _) => Some(*c), Error::Conflict(_) => Some("conflict"), _ => None } }),
        };
        let answer = json!({ "option": option, "text": text, "place": outcome });
        code.db.sql().execute("UPDATE bot_requests SET answer = ? WHERE id = ? AND state = 'answered'", params![answer.to_string(), r.id])?;
        // Its turn ended waiting on it (§5.14, "Parked steps"): what was made carries the turn on.
        let bot_id: Option<String> = code.db.sql().query_row("SELECT bot_id FROM bot_sessions WHERE id = ?", [r.session.as_str()], |x| x.get(0)).optional()?;
        if let (Some(turn), Some(Ok(Some(bot)))) = (r.turn.clone(), bot_id.map(|b| super::bot_by_id(code.db.sql(), &b))) {
            let carried = code.in_write(|c, p| super::parked::carry_on(c, &code, p, &bot, &turn));
            if let Err(e) = carried {
                tracing::warn!(request = %r.id, error = %e, "a placement card's yes: carrying its turn on");
            }
        }
    }
    // An org from a chat (§4.7): made as the person on their yes; either answer is the bot's next turn.
    if !expired && r.kind == "approval" && r.payload["data"]["for"] == super::orgs::ORG {
        let outcome = super::orgs::answered(&code, &r, option.as_deref(), org_name.as_deref());
        if !outcome.is_null() {
            let answer = json!({ "option": option, "text": text, "org": outcome });
            code.db.sql().execute("UPDATE bot_requests SET answer = ? WHERE id = ? AND state = 'answered'", params![answer.to_string(), id])?;
        }
    }
    // A GitHub import (§4.6): its own card's yes, or a placement card's (into the space chosen).
    let import_into = match option.as_deref() {
        Some("approve") if r.payload["data"]["for"] == "github_import" => Some(None),
        Some(o) if place_import => o.strip_prefix("space:").map(|owner| code.owner_or_404(owner).ok().map(|o| o.id)),
        _ => None,
    };
    if !expired && let Some(into) = import_into {
        // Like a sandbox's: the outcome is kept on the card even if the person's request goes away.
        let code2 = code.clone();
        let (caller2, r2) = (caller.clone(), by_id(&code, &id)?.ok_or_else(not_found)?);
        let outcome = tokio::spawn(async move { super::github::approved(&code2, &caller2, &r2, into.as_deref()).await }).await.map_err(|_| Error::Unavailable("Couldn't confirm the import.".into()))?;
        let answer = json!({ "option": option, "text": text, "github": outcome });
        code.db.sql().execute("UPDATE bot_requests SET answer = ? WHERE id = ? AND state = 'answered'", params![answer.to_string(), id])?;
        code.push_bot_session(&r.session);
    } else if !expired && sandbox && option.as_deref() == Some("approve") {
        // A person can close the panel while the backend is responding. Keep the outcome
        // on the card even if their HTTP request goes away. Never retry a claimed operation.
        let code = code.clone();
        let request = id.clone();
        tokio::spawn(async move {
            let result = match sandbox::apply(&code, &caller, &o, &r.payload["data"]).await {
                Ok(result) => result,
                Err(Error::Internal(_) | Error::Unavailable(_)) => json!({ "error": "Couldn't confirm the change. Check the sandbox status before trying again." }),
                Err(e) => json!({ "error": e.to_string() }),
            };
            let answer = json!({ "option": option, "text": text, "sandbox": result });
            code.db.sql().execute("UPDATE bot_requests SET answer = ? WHERE id = ? AND state = 'answered'", params![answer.to_string(), request])?;
            code.push_bot_session(&r.session);
            Ok::<_, Error>(())
        }).await.map_err(|_| Error::Unavailable("Couldn't confirm the sandbox change.".into()))??;
    } else {
        code.push_bot_session(&session);
    }
    code.wake_automations(&owner);
    // A parked routine's card answered: its routine stops waiting (or says it was declined), live.
    if let Some(t) = &platform_turn {
        code.push_routine_of(t);
    }
    if expired {
        return Err(Error::Coded(410, "expired", "This request expired before it was answered.".into()));
    }
    let r = by_id(&code, &id)?.ok_or_else(not_found)?;
    Ok(Json(request_json(&code, &r)))
}

/// Inside a write: a session's open requests (of `kind`, or all) are withdrawn (it stopped or
/// closed, or a newer plan replaces one). Not a paused routine's (`routine.confirm`), nor one no turn
/// of it asked for (`by_roll`): those wait on their person, not on the turn that's stopped.
pub(crate) fn withdraw(c: &Conn<'_>, promised: &mut Promises, session: &str, kind: Option<&str>) -> code_sql::Result<Vec<Kept>> {
    let open: Vec<(String, String)> =
        c.query("SELECT id, payload FROM bot_requests WHERE session_id = ?1 AND state = 'open' AND (CAST(?2 AS TEXT) IS NULL OR kind = ?2)", params![session, kind], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let stays = |payload: &str| {
        let p: Value = serde_json::from_str(payload).unwrap_or_default();
        p["data"]["for"] == super::parked::MANAGE && (p["data"]["action"] == "routine.confirm" || p["data"]["by_roll"] == true)
    };
    let ids: Vec<String> = open.into_iter().filter(|(_, payload)| !stays(payload)).map(|(id, _)| id).collect();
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
