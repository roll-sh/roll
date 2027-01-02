//! That a bot's turn read what someone outside wrote, and what (`bot_turns.read_outside`): for as long as its conversation goes on,
//! not for an hour as its token's mark (`crate::mcp_flow`). Whatever the turn makes or asks others for then carries it
//! ([`crate::mcp_flow::handing`]): a routine waits for its person and keeps it for its runs, and a bot it messages has it too.
//!
//! `bot_turns.untrusted` says less: with full access on, any answer that isn't roll's own words sets it, whoever wrote what's in it.
//!
//! What a turn is served by route is looked at here ([`note_answer`]): an answer that names an outsider's record, an event stream,
//! what git serves of a repo that holds an outsider's work which hasn't landed, and anything of a public repo of people the bot
//! doesn't work for. What tools bring is told by the flow guard.

use crate::model::RepoRow;
use crate::{Code, Error, Result};
use axum::body::Body;
use axum::http::header;
use axum::response::Response;
use code_sql::{Conn, OptionalExtension};
use http_body::Body as _;
use http_body_util::BodyExt;
use std::sync::Arc;

/// What a turn's token starts with when an earlier turn of its chat isn't known to have read nothing: no word of anybody's reading.
pub(crate) const CONVERSATION: &str = "the turn's conversation: an earlier turn of it read outside text, or ran before roll kept track";

/// Inside a write: turn `turn` read `what`. The first stays.
pub(crate) fn note(c: &Conn<'_>, turn: &str, what: &str) -> code_sql::Result<()> {
    if what != CONVERSATION {
        c.execute("UPDATE bot_turns SET read_outside = ? WHERE id = ? AND read_outside IS NULL", [what, turn])?;
    }
    Ok(())
}

/// What the turn behind a request read from outside, by its token's hash or its grant on roll's platform.
pub(crate) fn noted(c: &Conn<'_>, token: Option<&str>, grant: Option<&str>) -> code_sql::Result<Option<String>> {
    let of = |sql: &str, key: Option<&str>| -> code_sql::Result<Option<String>> {
        match key {
            Some(key) => Ok(c.query_row(sql, [key], |r| r.get::<_, Option<String>>(0)).optional()?.flatten()),
            None => Ok(None),
        }
    };
    Ok(match of("SELECT t.read_outside FROM owner_tokens o JOIN bot_turns t ON t.id = o.turn_id WHERE o.hash = ?", token)? {
        Some(what) => Some(what),
        None => of("SELECT t.read_outside FROM bot_platform_grants g JOIN bot_turns t ON t.id = g.turn_id WHERE g.grant_id = ?", grant)?,
    })
}

/// What a turn asked for by route.
pub(crate) struct Asked {
    pub method: axum::http::Method,
    /// Its pattern, and its path.
    pub route: String,
    pub path: String,
    /// A tool's call: what's in the answer is the flow guard's, which knows what lockdown withheld.
    pub tool: bool,
}

/// Routes that answer with what was said in a chat, whoever said it (the flow guard's `TRANSCRIPTS` by route).
const TRANSCRIPTS: &[(&str, &str)] = &[
    ("GET", "/v1/code/agents/{owner}/bots/{handle}/sessions"),
    ("POST", "/v1/code/agents/{owner}/bots/{handle}/sessions"),
    ("GET", "/v1/code/agents/{owner}/bots/{handle}/sessions/{id}"),
    ("POST", "/v1/code/agents/{owner}/bots/{handle}/sessions/{id}/stop"),
    ("GET", "/v1/code/agents/{owner}/bots/{handle}/chat"),
    ("POST", "/v1/code/agents/{owner}/bots/{handle}/chat/stop"),
    ("POST", "/v1/code/agents/{owner}/bots/{handle}/chat/fresh"),
    ("GET", "/v1/code/agents/{owner}/bots/{handle}/exchanges"),
];

/// `resp` is roll code's answer for a turn's `token`: noted first, if it holds what someone outside wrote. When it can't be noted, the
/// turn doesn't get it.
pub(crate) async fn note_answer(code: &Arc<Code>, turn: &str, token: &str, asked: Asked, resp: Response) -> Response {
    if !resp.status().is_success() {
        return resp;
    }
    let (resp, brings) = if asked.tool { (resp, None) } else { brings(resp, &asked).await };
    let (of, turn, token) = (code.clone(), turn.to_string(), token.to_string());
    let noted = tokio::task::spawn_blocking(move || -> Result<()> {
        let (repo, theirs) = of_repo(&of, &token, &asked.path)?;
        let what = match (brings, theirs) {
            (_, Some(theirs)) => theirs.to_string(),
            (Some(brings), None) => format!("{}{}, {brings}", kind(&asked.route), repo.map(|r| format!(" in {r}")).unwrap_or_default()),
            (None, None) => return Ok(()),
        };
        Ok(of.db.sql().write(|c| note(c, &turn, &what))?)
    });
    match noted.await {
        Ok(Ok(())) => resp,
        _ => axum::response::IntoResponse::into_response(Error::Unavailable("roll couldn't keep what this turn reads just now: try again".into())),
    }
}

/// What a route answers with, in a word for the person who is asked.
fn kind(route: &str) -> &'static str {
    let has = |part: &str| route.contains(part);
    match () {
        _ if route.ends_with("/events") => "the events",
        _ if TRANSCRIPTS.iter().any(|(_, r)| *r == route) => "a bot's chat",
        _ if has("/threads") => "a review thread",
        _ if has("/changes/") || route.ends_with("/changes") => "a change",
        _ if has("/work") => "an issue",
        _ if has("/archive") => "an archive",
        _ if has("/blob/") || has("/raw/") => "a file",
        _ if has("/compare/") || has("/changesets") => "a diff",
        _ => "an answer of roll code's",
    }
}

/// What of an outsider's `resp` brings, by itself.
async fn brings(resp: Response, asked: &Asked) -> (Response, Option<&'static str>) {
    const OUTSIDE: &str = "text by someone outside";
    if resp.headers().contains_key(roll_auth::lockdown::OUTSIDE_HEADER) {
        return (resp, Some(OUTSIDE));
    }
    if TRANSCRIPTS.contains(&(asked.method.as_str(), asked.route.as_str())) {
        return (resp, Some("which holds what others said"));
    }
    let kind = resp.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    if kind.starts_with("text/event-stream") {
        return (resp, Some("which hold what others write"));
    }
    // (An answer in JSON is all there already.)
    if !kind.starts_with("application/json") || resp.body().size_hint().exact().is_none() {
        return (resp, None);
    }
    let (parts, body) = resp.into_parts();
    let Ok(bytes) = body.collect().await.map(|b| b.to_bytes()) else {
        let broken = Error::Internal(anyhow::anyhow!("an answer broke off"));
        return (axum::response::IntoResponse::into_response(broken), None);
    };
    // (In a text the quotes would be escaped.)
    let outside = memchr::memmem::find(&bytes, br#""outside":true"#).is_some();
    (Response::from_parts(parts, Body::from(bytes)), outside.then_some(OUTSIDE))
}

/// The repo `path` names, and what of an outsider's it serves because of that repo. (Nothing that an outsider named is said.)
fn of_repo(code: &Code, token: &str, path: &str) -> Result<(Option<String>, Option<String>)> {
    let Some(repo) = code.repo_named_by(path)? else { return Ok((None, None)) };
    let Some(r) = code.db.repo_by_id(&repo)? else { return Ok((None, None)) };
    if Code::permission_on(&code.caller(Some(token))?, &r).is_none() {
        return Ok((None, Some("a public repo of people it doesn't work for".into())));
    }
    if path.starts_with("/git/") && holds_outside(code, &r)? {
        return Ok((None, Some(format!("{} by git, which holds work from outside that hasn't landed", r.full_name()))));
    }
    Ok((Some(r.full_name()), None))
}

/// So long a request looks for that at most. Past it, what it hasn't looked at counts as work from outside.
const LOOKS: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether a ref that git serves of `r` is work from outside that isn't on its default branch: by its newest commit.
fn holds_outside(code: &Code, r: &RepoRow) -> Result<bool> {
    let at: Vec<_> = code.store.refs(&r.id)?.into_iter().map(|i| i.changeset).collect();
    let outside = code.db.outside_of(&r.id, &at.iter().map(crate::cs_id).collect::<Vec<_>>())?;
    let began = std::time::Instant::now();
    Ok(!outside.is_empty() && at.iter().any(|cs| outside.contains(&crate::cs_id(cs)) && (began.elapsed() > LOOKS || code.apart_now(r, cs).map_or(true, |a| a.lacks(cs)))))
}
