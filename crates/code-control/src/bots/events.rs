//! A bot's events (docs/code/bots.md §9.1, §9.2): `bot` (a session opened, a turn queued, started,
//! held or finished, a session stopped or ended) and `bot_request` (a request opened, answered,
//! expired or withdrawn), as webhook events of the session's repo and on its feed.
//!
//! Each is promised in the write that changes the state ([`turn`], [`request`]: the outbox row
//! names the action and its ids, not the payload), and its payload is read once that write has
//! committed (`emit_comments`, or the outbox's recovery through [`data`]), so it's the state the
//! change made. Chats and test chats carry no texts (what was asked, the answer, a request's
//! words): a repo's webhooks hear that a chat with the bot ran, not what was said in it.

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

/// A promised event's payload, read now: `bot` is `{action, bot: PublicBot, session:
/// SessionSummary, turn: Turn | null}`, `bot_request` `{action, bot, session, request:
/// BotRequest}`. `None` once the session (or its bot) is gone.
pub(crate) fn data(code: &Code, kind: &str, subject: &str) -> Result<Option<Value>> {
    let s: Value = serde_json::from_str(subject).unwrap_or_default();
    let session = s["session"].as_str().unwrap_or_default();
    let Some((bot, summary)) = summary_of(code, session)? else { return Ok(None) };
    let chat = matches!(summary["subject"]["kind"].as_str(), Some("chat" | "test"));
    let mut out = json!({ "action": s["action"], "bot": public_bot_json(code, &Caller::Anonymous, &bot)?, "session": summary });
    // A chat's title is its first words: never out.
    if chat {
        out["session"]["subject"]["title"] = json!(if out["session"]["subject"]["kind"] == "test" { "Test chat" } else { "Chat" });
    }
    match kind {
        "bot" => {
            let turn = match s["turn"].as_str() {
                Some(t) => turns_json(code, session, Some(t))?.into_iter().next(),
                None => None,
            };
            out["turn"] = match turn {
                Some(mut t) if chat => {
                    for k in ["message", "reply"] {
                        t[k] = json!("");
                    }
                    t["steers"] = json!([]);
                    if t["report"].is_object() {
                        t["report"]["summary"] = json!("");
                        t["report"]["left"] = json!([]);
                    }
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
                v["body"] = json!("");
                if v["answer"].is_object() {
                    v["answer"]["text"] = Value::Null;
                }
            }
            out["request"] = v;
        }
    }
    Ok(Some(out))
}
