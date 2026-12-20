//! A bot's trusted turn that reads outside text drops to `auto_edit` (docs/code/bots.md, "Its own
//! sandbox"). The daemon is the truth of which threads are the turn's (`bot.start`'s `turn`,
//! `thread.create`'s and `thread.fork`'s `bot_turn`, inherited by its agents and forks) and lowers
//! them itself (`bot.lower`); roll only holds the outside text back until it has.
//!
//! - **Before the answer** ([`before_outside`], roll code's MCP server and roll's platform MCP
//!   alike): the turn holds outside text for good (`bot_turns.untrusted`), and a turn that may run
//!   threads in `full_access` (`bot_turns.full_on`, written before any thread could) and isn't
//!   lowered yet sends `bot.lower` to that machine, on the node holding its link. Only the
//!   daemon's Ok releases the answer, within [`WAIT`] for everything (the database too); anything
//!   else withholds it ([`roll_auth::lockdown::HELD`]).
//! - **Once lowered** (`bot_turns.lowered_at`): the daemon keeps the turn lowered for good, so its
//!   later threads, agents, forks and resumes start at `auto_edit` there; roll asks no more. The
//!   chat shows a receipt.

use crate::Code;
use crate::db::{now, now_ms};
use agent_proto::{Command, Reply};
use code_sql::{Conn, OptionalExtension, params};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

/// What the turn's receipt says.
pub(crate) const RECEIPT: &str = "read outside text: commands ask from now on";

/// How long an answer that brings outside text waits for its turn's threads to ask first: the
/// whole of it, the database and the daemon's answer included.
pub(crate) const WAIT: Duration = roll_auth::lockdown::HELD_WAIT;

/// The receipt's kind (`bot_actions.kind`).
const KIND: &str = "turn.lowered";

/// Once, at the upgrade: turns that had started and not ended (any of them may run threads in
/// `full_access`) get `full_on`, the machine they run on, so they're lowered like any other before
/// they're served anything ([`before_outside`]), never taken as having nothing to lower.
pub(crate) fn legacy_turns(c: &Conn<'_>) -> code_sql::Result<()> {
    c.execute(
        "UPDATE bot_turns SET full_on = (SELECT s.machine_id FROM bot_sessions s WHERE s.id = bot_turns.session_id) \
         WHERE full_on IS NULL AND lowered_at IS NULL AND started_at IS NOT NULL AND ended_at IS NULL",
        (),
    )?;
    Ok(())
}

/// Inside a write: turn `turn` read outside text. It holds it for good: `trusted_turn` is `false`
/// from now on (after the mark's hour too), and its chat's later turns that go on from it inherit
/// it.
pub(crate) fn mark(c: &Conn<'_>, turn: &str) -> code_sql::Result<()> {
    c.execute("UPDATE bot_turns SET untrusted = 1 WHERE id = ?", [turn])?;
    Ok(())
}

/// Before any thread of turn `turn` could run in `full_access` on `machine` (its `bot.start`, a
/// command its token sends there): an answer bringing outside text to it waits for `bot.lower`.
pub(crate) fn may_run_full(code: &Code, turn: &str, machine: &str) -> crate::Result<()> {
    code.db.sql().execute("UPDATE bot_turns SET full_on = ? WHERE id = ?", params![machine, turn])?;
    Ok(())
}

/// Whose answer it is: a roll code token's (its hash) or a grant's on roll's platform.
pub(crate) enum Holder {
    Token(String),
    Grant(String),
    /// The turn itself (a steer bringing outside text into it).
    Turn(String),
}

/// What the barrier found, in one read.
struct Found {
    turn: String,
    /// Where the turn may run threads in `full_access`, and that machine's owner: `None` when it
    /// never could (nothing to lower) or was lowered already.
    lower: Option<(String, String)>,
}

/// Whether an answer bringing outside text may reach `holder` now. A bot turn's: once its threads
/// ask first (`bot.lower` answered Ok), at most [`WAIT`]; anything else is `false` and the answer
/// is withheld. Not a turn's: `true`.
pub(crate) async fn before_outside(code: &Arc<Code>, holder: Holder) -> bool {
    let code2 = code.clone();
    let lowered = async move {
        let db = code2.clone();
        let found = tokio::task::spawn_blocking(move || find(&db, &holder)).await.map_err(|e| crate::Error::Internal(e.into()))??;
        let Some(f) = found else { return Ok::<bool, crate::Error>(true) };
        let Some((machine, owner)) = f.lower else { return Ok(true) };
        if !lower(&code2, &owner, &machine, &f.turn).await {
            return Ok(false);
        }
        let (db, turn) = (code2.clone(), f.turn.clone());
        // The receipt and the chat's push, off the runtime: the push reads the session again.
        tokio::task::spawn_blocking(move || -> crate::Result<()> {
            if let Some(s) = lowered(&db, &turn)? {
                db.push_bot_session(&s);
            }
            Ok(())
        })
        .await
        .map_err(|e| crate::Error::Internal(e.into()))??;
        Ok(true)
    };
    match tokio::time::timeout(WAIT, lowered).await {
        Ok(Ok(release)) => release,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "holding outside text back: its bot turn's threads weren't lowered");
            false
        }
        Err(_) => {
            tracing::warn!("holding outside text back: its bot turn's threads weren't lowered in time");
            false
        }
    }
}

/// A turn's row for the barrier: where it may run threads in `full_access`, whether it was
/// lowered, and that machine's owner.
type TurnRow = (Option<String>, bool, Option<String>);

/// The turn `holder` belongs to (none: not a turn's), now holding outside text; and what to lower.
fn find(code: &Code, holder: &Holder) -> crate::Result<Option<Found>> {
    let sql = code.db.sql();
    let turn: Option<String> = match holder {
        Holder::Token(hash) => sql.query_row("SELECT turn_id FROM owner_tokens WHERE hash = ? AND turn_id IS NOT NULL", [hash.as_str()], |r| r.get(0)).optional()?,
        Holder::Grant(grant) => sql.query_row("SELECT turn_id FROM bot_platform_grants WHERE grant_id = ?", [grant.as_str()], |r| r.get(0)).optional()?,
        Holder::Turn(turn) => Some(turn.clone()),
    };
    let Some(turn) = turn else { return Ok(None) };
    let row = sql.write(|c| -> code_sql::Result<Option<TurnRow>> {
        let row: Option<TurnRow> = c
            .query_row(
                "SELECT t.full_on, t.lowered_at IS NOT NULL, m.owner_id FROM bot_turns t LEFT JOIN agent_machines m ON m.id = t.full_on WHERE t.id = ?",
                [turn.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        // A turn that may run threads in full_access, about to be lowered: it holds outside text
        // for good from here (never full_access again, after the mark's hour too).
        if row.as_ref().is_some_and(|(full_on, lowered, _)| full_on.is_some() && !lowered) {
            mark(c, &turn)?;
        }
        Ok(row)
    })?;
    let lower = match row {
        Some((Some(machine), false, Some(owner))) => Some((machine, owner)),
        // A machine that's gone has no threads to lower.
        _ => None,
    };
    Ok(Some(Found { turn, lower }))
}

/// `bot.lower {turn}` to `machine`, from the node holding its link (`agents:<owner>`): whether its
/// daemon answered Ok.
async fn lower(code: &Arc<Code>, owner: &str, machine: &str, turn: &str) -> bool {
    if code.cluster().is_none() {
        return lower_here(code, machine, turn).await;
    }
    let body = json!({ "machine": machine, "turn": turn }).to_string();
    let key = format!("{}{owner}", crate::cluster::AGENTS_KEY);
    code.to_owner(&key, "lower", body.into()).await.status().is_success()
}

/// `bot.lower {turn}` over `machine`'s link on this node: whether its daemon answered Ok.
pub(crate) async fn lower_here(code: &Code, machine: &str, turn: &str) -> bool {
    if !code.agents.online(machine) {
        return false;
    }
    // A fresh id each time: the daemon's lowering re-checks every thread's live session.
    let id = format!("lower_{turn}_{}", now_ms());
    let cmd = Command::BotLower { turn: turn.to_string() };
    // The relay's own wait: the caller's [`WAIT`] bounds the answer, whatever this does.
    match code.agents.command(machine, id, "roll".into(), cmd, None, code.agents.command_timeout()).await {
        Reply::Ok => true,
        Reply::Error(e) => {
            tracing::warn!(machine, turn, error = %e.message, "lowering a bot's turn after outside text");
            false
        }
        _ => false,
    }
}

/// The daemon lowered the turn: roll asks no more, and its chat says so once. Its session, for
/// the chat to show it.
fn lowered(code: &Code, turn: &str) -> crate::Result<Option<String>> {
    Ok(code.db.sql().write(|c| -> code_sql::Result<Option<String>> {
        if c.execute("UPDATE bot_turns SET lowered_at = ? WHERE id = ? AND lowered_at IS NULL", params![now_ms(), turn])? == 0 {
            return Ok(None);
        }
        let row: Option<(String, String, String, String)> = c
            .query_row(
                "SELECT t.principal, s.bot_id, b.owner_id, t.session_id FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id JOIN bots b ON b.id = s.bot_id WHERE t.id = ?",
                [turn],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((principal, bot, owner, session)) = row else { return Ok(None) };
        let root = super::exchanges::chain_of(c, turn)?.0;
        c.execute(
            "INSERT INTO bot_actions (id, owner_id, bot_id, turn_id, seq, root_turn, principal, kind, target, text, undo, at) \
             VALUES (?, ?, ?, ?, (SELECT COUNT(*) + 1 FROM bot_actions WHERE turn_id = ?), ?, ?, ?, ?, ?, '{}', ?)",
            params![crate::new_id("bac"), owner, bot, turn, turn, root, principal, KIND, turn, RECEIPT, now()],
        )?;
        super::audit(c, &owner, Some(&bot), &bot, KIND, &json!({ "person": principal, "turn": turn }))?;
        Ok(Some(session))
    })?)
}

/// The routes a bot's turn's token reaches before its turn is lowered: those whose answer is only
/// roll's own words. Its report (an empty 204), and the agents' command route for
/// [`TURN_COMMANDS`] (answered with an id or Ok; its handler lowers first for any other command).
/// Every other route waits for the lowering ([`before_serving`]), by route, never by what an answer
/// holds.
pub(crate) const SERVES_ROLLS_OWN: &[(&str, &str)] = &[
    ("POST", "/v1/code/agents/{owner}/bots/{handle}/sessions/{id}/report"),
    ("POST", "/v1/code/agents/{owner}/machines/{machine}/commands"),
];

/// The commands a turn sends before it's lowered (their replies are an id or Ok).
pub(crate) const TURN_COMMANDS: &[&str] = &["thread.create", "thread.fork", "thread.configure", "message.send", "run.interrupt"];

/// What a held request answers.
pub(crate) fn held() -> axum::response::Response {
    use axum::response::IntoResponse;
    (axum::http::StatusCode::CONFLICT, axum::Json(json!({ "error": roll_auth::lockdown::HELD, "code": "held" }))).into_response()
}

/// Before roll code serves a bot's turn's token anything but [`SERVES_ROLLS_OWN`]: the turn holds
/// outside text for good, and a turn that may run threads in full_access is lowered on its
/// daemon first ([`before_outside`]); no word in time: held, before the route runs.
pub(crate) async fn before_serving(axum::extract::State(code): axum::extract::State<Arc<Code>>, req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    let route = req.extensions().get::<axum::extract::MatchedPath>().map(|m| m.as_str().to_string()).unwrap_or_default();
    if SERVES_ROLLS_OWN.iter().any(|(m, r)| *m == req.method().as_str() && *r == route) {
        return next.run(req).await;
    }
    let Some(bearer) = crate::mcp::bearer(req.headers()) else { return next.run(req).await };
    let hash = crate::hash_token(&bearer);
    // Only a turn's token waits (one indexed read, as resolving the caller does); unknown holds.
    match code.db.sql().query_row("SELECT 1 FROM owner_tokens WHERE hash = ? AND turn_id IS NOT NULL", [hash.as_str()], |_| Ok(())).optional() {
        Ok(None) => return next.run(req).await,
        Ok(Some(())) => {}
        Err(_) => return held(),
    }
    if !before_outside(&code, Holder::Token(hash)).await {
        return held();
    }
    next.run(req).await
}

/// What the chat says when a message bringing outside text into the running turn is held.
pub(crate) const STEER_HELD: &str = "held a message that brings outside text: commands on the sandbox couldn't be made to ask first yet; it goes on once they can";

/// A steer bringing outside text into `turn` was held ([`before_outside`]): its chat says so.
pub(crate) fn steer_held(code: &Code, turn: &str) -> crate::Result<()> {
    let session: Option<String> = code.db.sql().write(|c| -> code_sql::Result<Option<String>> {
        let row: Option<(String, String, String, String)> = c
            .query_row(
                "SELECT t.principal, s.bot_id, b.owner_id, t.session_id FROM bot_turns t JOIN bot_sessions s ON s.id = t.session_id JOIN bots b ON b.id = s.bot_id WHERE t.id = ?",
                [turn],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((principal, bot, owner, session)) = row else { return Ok(None) };
        let root = super::exchanges::chain_of(c, turn)?.0;
        c.execute(
            "INSERT INTO bot_actions (id, owner_id, bot_id, turn_id, seq, root_turn, principal, kind, target, text, undo, at) \
             VALUES (?, ?, ?, ?, (SELECT COUNT(*) + 1 FROM bot_actions WHERE turn_id = ?), ?, ?, 'steer.held', ?, ?, '{}', ?)",
            params![crate::new_id("bac"), owner, bot, turn, turn, root, principal, turn, STEER_HELD, now()],
        )?;
        Ok(Some(session))
    })?;
    if let Some(s) = session {
        code.push_bot_session(&s);
    }
    Ok(())
}

impl Code {
    /// roll's platform MCP is about to answer `grant` with outside text: whether it may (a bot's
    /// turn's threads ask first, docs/code/bots.md "Its own sandbox"); `false` withholds it.
    pub async fn platform_before_outside(self: &Arc<Self>, grant: &str) -> bool {
        before_outside(self, Holder::Grant(grant.to_string())).await
    }
}

#[cfg(test)]
mod tests {
    /// Turns running at the upgrade are lowered like any other before they're served anything:
    /// each gets the machine it runs on; one that never started, one that ended and one already
    /// lowered keep what they had.
    #[test]
    fn running_turns_at_the_upgrade_get_their_machine() {
        let dir = tempfile::tempdir().unwrap();
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("control.db")), "legacy").unwrap();
        db.write(|c| -> code_sql::Result<()> {
            c.execute_batch(
                "CREATE TABLE bot_sessions (id TEXT PRIMARY KEY, machine_id TEXT);
                 CREATE TABLE bot_turns (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, started_at INTEGER, ended_at INTEGER, lowered_at INTEGER, full_on TEXT);
                 INSERT INTO bot_sessions VALUES ('s1', 'mch_1');
                 INSERT INTO bot_turns VALUES ('running', 's1', 10, NULL, NULL, NULL), ('waiting', 's1', NULL, NULL, NULL, NULL),
                     ('ended', 's1', 10, 20, NULL, NULL), ('lowered', 's1', 10, NULL, 15, NULL);",
            )?;
            super::legacy_turns(c)
        })
        .unwrap();
        let rows: Vec<(String, Option<String>)> = db.query("SELECT id, full_on FROM bot_turns ORDER BY id", (), |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        let on = |id: &str| rows.iter().find(|(t, _)| t == id).unwrap().1.clone();
        assert_eq!(on("running").as_deref(), Some("mch_1"));
        assert_eq!((on("waiting"), on("ended"), on("lowered")), (None, None, None));
    }
}
