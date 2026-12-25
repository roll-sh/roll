//! A bot's events (docs/code/bots.md §9.1, §9.2): `bot` (a session opened, a turn queued, started,
//! held or finished, a session stopped or ended) and `bot_request` (a request opened, answered,
//! expired or withdrawn), as webhook events of the session's repo and on its feed.
//!
//! Each is promised in the write that changes the state ([`turn`], [`request`]: the outbox row
//! names the action and its ids, not the payload), and its payload is read once that write has
//! committed (`emit_comments`, or the outbox's recovery through [`data`]), so it's the state the
//! change made. A chat is its person's alone, and a repo's webhooks and event stream go to everyone
//! who reads the repo: they hear that a chat with the bot ran and that it asked its person
//! something, not what was said, asked or done in it ([`CHAT_BOT`], [`CHAT_TURN`], [`CHAT_REQUEST`]).

use super::api::{public_bot_json, summary_of, turns_json};
use super::comments::Kept;
use super::requests::{by_id, request_json};
use crate::webhooks::Promises;
use crate::{Caller, Code, Result};
use code_sql::{Conn, OptionalExtension};
use serde_json::{Value, json};

/// The `bot` webhook event's actions.
pub const BOT_ACTIONS: [&str; 7] = ["session.opened", "turn.queued", "turn.started", "turn.held", "turn.finished", "session.stopped", "session.ended"];
/// The `bot_request` webhook event's actions.
pub const REQUEST_ACTIONS: [&str; 4] = ["opened", "answered", "expired", "withdrawn"];

/// Inside a write: promise `bot` (`action` on `session`, about `turn`) to the session's repo. Emit
/// it after the write with [`emit_comments`](super::comments::emit_comments).
pub(crate) fn turn(c: &Conn<'_>, promised: &mut Promises, session: &str, action: &str, turn: Option<&str>) -> code_sql::Result<Option<Kept>> {
    add(c, promised, session, "bot", json!({ "action": action, "session": session, "turn": turn }))
}

/// Inside a write: promise `bot_request` (`action` on request `id`) to its session's repo.
pub(crate) fn request(c: &Conn<'_>, promised: &mut Promises, session: &str, action: &str, id: &str) -> code_sql::Result<Option<Kept>> {
    add(c, promised, session, "bot_request", json!({ "action": action, "session": session, "request": id }))
}

/// Inside a write, before it moves them: `bot_request` `action` for each request in `ids` (their
/// sessions read here).
pub(crate) fn requests(c: &Conn<'_>, promised: &mut Promises, ids: &[String], action: &str) -> code_sql::Result<Vec<Kept>> {
    let mut out = Vec::new();
    for id in ids {
        let session: Option<String> = c.query_row("SELECT session_id FROM bot_requests WHERE id = ?", [id.as_str()], |r| r.get(0)).optional()?;
        if let Some(session) = session {
            out.extend(request(c, promised, &session, action, id)?);
        }
    }
    Ok(out)
}

fn add(c: &Conn<'_>, promised: &mut Promises, session: &str, kind: &'static str, subject: Value) -> code_sql::Result<Option<Kept>> {
    let repo: Option<String> = c.query_row("SELECT repo_id FROM bot_sessions WHERE id = ?", [session], |r| r.get(0)).optional()?.flatten();
    let Some(repo) = repo else { return Ok(None) };
    let subject = subject.to_string();
    promised.promise(c, &repo, kind, &subject, None)?;
    Ok(Some(Kept::Bot(repo, kind, subject)))
}

/// What a chat's event says of its bot, its turn and its request. These are lists of what goes out,
/// so a field that's new is empty here until it's added.
const CHAT_BOT: [&str; 8] = ["id", "owner", "handle", "display_name", "avatar", "personal", "display", "created_at"];
const CHAT_TURN: [&str; 13] =
    ["id", "session", "seq", "origin", "asked_by", "principal", "attended", "state", "reason", "resume_at", "created_at", "started_at", "ended_at"];
const CHAT_REQUEST: [&str; 11] = ["id", "session", "turn", "kind", "state", "for_user", "answered_by", "deadline", "on_deadline", "created_at", "answered_at"];

/// Empties every field of `v` that isn't in `keep`. The keys stay: `""` for words, `[]` for a list,
/// null for the rest.
fn only(v: &mut Value, keep: &[&str]) {
    for (k, x) in v.as_object_mut().into_iter().flatten().filter(|(k, _)| !keep.contains(&k.as_str())) {
        *x = match k.as_str() {
            "title" | "body" | "message" | "reply" | "role" => json!(""),
            _ if x.is_array() => json!([]),
            _ => Value::Null,
        };
    }
}

/// A promised event's payload, read now: `bot` is `{action, bot: PublicBot, session:
/// SessionSummary, turn: Turn | null}`, `bot_request` `{action, bot, session, request:
/// BotRequest}`. `None` once the session (or its bot) is gone.
pub(crate) fn data(code: &Code, kind: &str, subject: &str) -> Result<Option<Value>> {
    let s: Value = serde_json::from_str(subject).unwrap_or_default();
    let session = s["session"].as_str().unwrap_or_default();
    let Some((bot, summary)) = summary_of(code, session)? else { return Ok(None) };
    let chat = summary["subject"]["kind"] == "chat";
    let mut out = json!({ "action": s["action"], "bot": public_bot_json(code, &Caller::Anonymous, &bot)?, "session": summary });
    if chat {
        only(&mut out["bot"], &CHAT_BOT);
        // Why it waits or stopped is a sentence about what the chat asked for: its `reason` says it in a word.
        for k in ["held", "halted"] {
            if out["session"][k].is_object() {
                out["session"][k]["text"] = json!("");
            }
        }
    }
    match kind {
        "bot" => {
            let turn = match s["turn"].as_str() {
                Some(t) => turns_json(code, session, Some(t))?.into_iter().next(),
                None => None,
            };
            out["turn"] = match turn {
                Some(mut t) if chat => {
                    only(&mut t, &CHAT_TURN);
                    t
                }
                Some(t) => t,
                None => Value::Null,
            };
        }
        _ => {
            let Some(r) = by_id(code, s["request"].as_str().unwrap_or_default())? else { return Ok(None) };
            let mut v = request_json(code, &r);
            if chat {
                only(&mut v, &CHAT_REQUEST);
            }
            out["request"] = v;
        }
    }
    Ok(Some(out))
}
