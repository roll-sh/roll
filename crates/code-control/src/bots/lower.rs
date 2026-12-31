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
pub(crate) const RECEIPT: &str = "read outside text: from now on its commands run without the internet, or ask first";

/// How long an answer that brings outside text waits for its turn's threads to ask first: the
/// whole of it, the database and the daemon's answer included.
pub(crate) const WAIT: Duration = roll_auth::lockdown::HELD_WAIT;

/// The receipt's kind (`bot_actions.kind`).
const KIND: &str = "turn.lowered";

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

/// Whose answer it is: a turn's grant on roll's platform, or the turn's own (its token, a command
/// it sends, a message into its threads).
pub(crate) enum Holder {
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
/// is withheld.
pub(crate) async fn before_outside(code: &Arc<Code>, holder: Holder) -> bool {
    let code2 = code.clone();
    let lowered = async move {
        let db = code2.clone();
        let f = tokio::task::spawn_blocking(move || find(&db, &holder)).await.map_err(|e| crate::Error::Internal(e.into()))??;
        let Some((machine, owner)) = f.lower else { return Ok::<bool, crate::Error>(true) };
        if !lower(&code2, &owner, &machine, &f.turn).await {
            return Ok(false);
        }
        let (db, turn) = (code2.clone(), f.turn.clone());
        // The receipt and the chat's push, off the runtime: the push reads the session again.
        tokio::task::spawn_blocking(move || -> crate::Result<()> {
            for s in lowered(&db, &turn)? {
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

/// The turn `holder` belongs to, now holding outside text; and what to lower. A turn's grant with
/// no turn, a turn that isn't there, or one whose machine's link can't be read is an error (held),
/// never "nothing to lower".
fn find(code: &Code, holder: &Holder) -> crate::Result<Found> {
    let sql = code.db.sql();
    let turn: String = match holder {
        // Only a turn's grant is asked about (roll-access's `is_turn`): one with no turn is held.
        Holder::Grant(grant) => sql
            .query_row("SELECT turn_id FROM bot_platform_grants WHERE grant_id = ?", [grant.as_str()], |r| r.get(0))
            .optional()?
            .ok_or_else(|| crate::Error::Internal(anyhow::anyhow!("a bot turn's grant {grant} has no turn")))?,
        Holder::Turn(turn) => turn.clone(),
    };
    let row = sql.write(|c| -> code_sql::Result<Option<TurnRow>> {
        let row: Option<TurnRow> = c
            .query_row(
                "SELECT t.full_on, t.lowered_at IS NOT NULL, m.owner_id FROM bot_turns t LEFT JOIN agent_machines m ON m.id = t.full_on WHERE t.id = ?",
                [turn.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        // Served past roll's own words: the turn holds outside text for good from here (never
        // full_access again, after the mark's hour too), whether or not it runs in it now. The
        // routes whose answers are roll's own words (a personal bot's profile of its person among
        // them) never come here (`SERVES_ROLLS_OWN`).
        if row.is_some() {
            mark(c, &turn)?;
        }
        Ok(row)
    })?;
    let lower = match row {
        None => return Err(crate::Error::Internal(anyhow::anyhow!("bot turn {turn} isn't there"))),
        Some((Some(machine), false, Some(owner))) => Some((machine, owner)),
        // Where it may run threads in full_access, with no machine to say so to: held.
        Some((Some(machine), false, None)) => return Err(crate::Error::Internal(anyhow::anyhow!("bot turn {turn}'s machine {machine} isn't there"))),
        // Never could, or lowered already.
        Some(_) => None,
    };
    Ok(Found { turn, lower })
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

/// What the chat of another turn on the same sandbox says ([`lowered`]).
pub(crate) const SANDBOX_RECEIPT: &str = "another turn on its sandbox read outside text: from now on its commands run without the internet, or ask first";

/// The daemon lowered the turn: roll asks no more for it, and its chat says so once. Every other
/// turn on its sandbox (they all run as its one agent user, and the daemon lowered the ones it
/// knows) holds outside text for good from here, its chat saying so once; it's recorded lowered
/// only once its own `bot.lower` is answered (the barrier sends one, as for any turn: the daemon
/// may not have had a turn whose `bot.start` was still on its way). Their sessions, for the chats.
fn lowered(code: &Code, turn: &str) -> crate::Result<Vec<String>> {
    Ok(code.db.sql().write(|c| -> code_sql::Result<Vec<String>> {
        let said_before = |c: &Conn<'_>, t: &str| c.query_row("SELECT 1 FROM bot_actions WHERE turn_id = ? AND kind = ?", params![t, KIND], |_| Ok(())).optional().map(|o| o.is_some());
        let mut said = Vec::new();
        if c.execute("UPDATE bot_turns SET lowered_at = ? WHERE id = ? AND lowered_at IS NULL", params![now_ms(), turn])? > 0
            && !said_before(c, turn)?
            && let Some(s) = note(c, turn, KIND, RECEIPT)?
        {
            said.push(s);
        }
        let others: Vec<String> = c.query(
            "SELECT id FROM bot_turns WHERE full_on = (SELECT full_on FROM bot_turns WHERE id = ?1) AND id <> ?1 AND lowered_at IS NULL AND COALESCE(untrusted, 0) = 0",
            [turn],
            |r| r.get(0),
        )?;
        for t in others {
            mark(c, &t)?;
            if !said_before(c, &t)?
                && let Some(s) = note(c, &t, KIND, SANDBOX_RECEIPT)?
            {
                said.push(s);
            }
        }
        said.sort();
        said.dedup();
        Ok(said)
    })?)
}

/// The kind of the chat's word that a bot moved to a sandbox of its own, or that its sandbox was
/// updated (`home_update::renewed`).
pub(crate) const MOVED: &str = "home.moved";

/// What the chat says once a bot moved from a home sandbox roll has no record of it making.
/// `one_user`: roll made it, but its agents run as the daemon's own user (an older sandbox), so
/// full access there could reach the daemon's data.
pub(crate) fn moved_text(old: &str, one_user: bool) -> String {
    let why = if one_user { format!("{old} runs its commands as roll's own user") } else { format!("roll can't tell who made {old}") };
    format!("moved to a sandbox of its own: {why}, so commands there would ask first. {old} is left as it was, and can be deleted")
}

/// What the move's word adds for a bot that runs on a plan's sign-in, which stays on the old
/// sandbox: how to sign in on the new one, or what to give it instead.
pub(crate) fn sign_in_again(provider: &str) -> String {
    let login = match provider {
        "codex" => "codex login",
        "claude" => "claude login",
        _ => "its provider's login",
    };
    format!(". Its sign-in stays on the old sandbox: to run on a plan here, sign in once in the new sandbox's terminal (`{login}`), or give it the model gateway or an endpoint in its settings")
}

/// Inside a write: a line of roll's in turn `turn`'s chat (`bot_actions`, of `kind`), audited.
/// Its session, for the chat to show it after the write.
pub(crate) fn note(c: &Conn<'_>, turn: &str, kind: &str, text: &str) -> code_sql::Result<Option<String>> {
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
        params![crate::new_id("bac"), owner, bot, turn, turn, root, principal, kind, turn, text, now()],
    )?;
    super::audit(c, &owner, Some(&bot), &bot, kind, &json!({ "person": principal, "turn": turn }))?;
    Ok(Some(session))
}

/// The routes a bot's turn's token reaches before its turn is lowered: those whose answer is only
/// roll's own words. Its report (an empty 204), the agents' command route for [`TURN_COMMANDS`]
/// (answered with an id or Ok; its handler lowers first for any other command), and a personal
/// bot's own profile of its person (`bots/profile.rs`: saving to it, reading it, forgetting an
/// entry; their answers are roll's words, the bot's own text and the person's own profile, and their
/// own rules hold: only the person's own bot, in their own chat, writing only from a trusted turn,
/// a secret only as a card). Every other route waits for the lowering ([`before_serving`]), by
/// route, never by what an answer holds.
pub(crate) const SERVES_ROLLS_OWN: &[(&str, &str)] = &[
    ("POST", "/v1/code/agents/{owner}/bots/{handle}/sessions/{id}/report"),
    ("POST", "/v1/code/agents/{owner}/machines/{machine}/commands"),
    ("GET", "/v1/code/agents/{owner}/bots/{handle}/profile"),
    ("POST", "/v1/code/agents/{owner}/bots/{handle}/profile"),
    ("DELETE", "/v1/code/agents/{owner}/bots/{handle}/profile/{id}"),
];

/// The commands a turn sends before it's lowered (their replies are an id or Ok).
pub(crate) const TURN_COMMANDS: &[&str] = &["thread.create", "thread.fork", "thread.configure", "message.send", "run.interrupt"];

/// What a turn's command in [`TURN_COMMANDS`] answers, before its turn is lowered: roll's own
/// words only. A daemon's error (a provider's text can be in it) is said again in roll's; any
/// answer but an id or Ok is one.
pub(crate) fn rolls_words(reply: Reply) -> Reply {
    let said = |code: agent_proto::ErrorCode| {
        let what = match code {
            agent_proto::ErrorCode::NotFound => "the thread or project isn't there",
            agent_proto::ErrorCode::Invalid => "the machine refused the command as given",
            agent_proto::ErrorCode::Conflict => "the thread is busy",
            agent_proto::ErrorCode::Provider => "the thread's provider couldn't run it",
            agent_proto::ErrorCode::MachineOffline => "the machine isn't connected",
            agent_proto::ErrorCode::Timeout => "the machine didn't answer in time",
            agent_proto::ErrorCode::Internal | agent_proto::ErrorCode::KeyGone => "the machine couldn't run it",
        };
        Reply::Error(agent_proto::ReplyError { code, message: format!("{what} (its own words wait until the turn's commands ask first)") })
    };
    match reply {
        Reply::Ok | Reply::Created { .. } => reply,
        Reply::Error(e) => said(e.code),
        _ => said(agent_proto::ErrorCode::Internal),
    }
}

/// Where a message or a setting goes, for [`turn_of`]: a thread, or the thread of a request.
pub(crate) enum Dest<'a> {
    Thread(&'a str),
    Request(&'a str),
}

/// The bot turn whose thread `dest` is, as the relay knows it, in one query: the turn's own
/// (`bot_turns`, indexed by thread), or one a turn made or forked, or an agent of either delegated
/// to (`bot_turn_threads`, kept as the mirror sees each). `None`: no bot turn's.
pub(crate) fn turn_of(code: &Code, owner: &str, dest: Dest<'_>) -> crate::Result<Option<String>> {
    const UNION: &str = "SELECT t FROM (SELECT id AS t, created_at AS at, 0 AS o FROM bot_turns WHERE thread_id = {T} \
         UNION ALL SELECT turn_id AS t, 0 AS at, 1 AS o FROM bot_turn_threads WHERE thread_id = {T}) q ORDER BY o, at DESC LIMIT 1";
    let sql = code.db.sql();
    Ok(match dest {
        Dest::Thread(t) => sql.query_row(&UNION.replace("{T}", "?1"), [t], |r| r.get(0)).optional()?,
        Dest::Request(id) => sql
            .query_row(&UNION.replace("{T}", "(SELECT thread FROM agent_entities WHERE owner_id = ?1 AND kind = 'request' AND id = ?2)"), [owner, id], |r| r.get(0))
            .optional()?,
    })
}

/// Inside the mirror's write: thread `thread`, an agent delegated to or a fork (`root` its lineage's
/// root), is the turn's its root is ([`turn_of`] reads it from here).
pub(crate) fn follows_root(c: &Conn<'_>, thread: &str, root: &str) -> code_sql::Result<()> {
    let turn: Option<String> = c
        .query_row(
            "SELECT t FROM (SELECT id AS t, created_at AS at, 0 AS o FROM bot_turns WHERE thread_id = ?1 \
             UNION ALL SELECT turn_id AS t, 0 AS at, 1 AS o FROM bot_turn_threads WHERE thread_id = ?1) q ORDER BY o, at DESC LIMIT 1",
            [root],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(turn) = turn {
        c.execute("INSERT INTO bot_turn_threads (thread_id, turn_id) VALUES (?, ?) ON CONFLICT (thread_id) DO NOTHING", params![thread, turn])?;
    }
    Ok(())
}

/// A turn made or forked `thread` (`thread.create`, `thread.fork` with its tag): the relay knows it's
/// the turn's ([`turn_of_thread`]).
pub(crate) fn made_thread(code: &Code, turn: &str, thread: &str) -> crate::Result<()> {
    code.db.sql().execute("INSERT INTO bot_turn_threads (thread_id, turn_id) VALUES (?, ?) ON CONFLICT (thread_id) DO NOTHING", params![thread, turn])?;
    Ok(())
}

/// Whether outside text would wait for turn `turn` now: it may run threads in `full_access`
/// (`full_on`) and wasn't lowered. Unknown: yes.
pub(crate) fn waits_turn(code: &Code, turn: &str) -> bool {
    let row: Result<Option<(Option<String>, bool)>, _> =
        code.db.sql().query_row("SELECT full_on, lowered_at IS NOT NULL FROM bot_turns WHERE id = ?", [turn], |r| Ok((r.get(0)?, r.get(1)?))).optional();
    !matches!(row, Ok(Some((None, _)) | Some((Some(_), true))))
}

/// Whether a bot turn's thread may be raised past `auto_edit` now: not once its turn read outside
/// text or was lowered, whoever asks.
pub(crate) fn may_raise(code: &Code, turn: &str) -> crate::Result<bool> {
    let row: Option<(bool, bool)> = code
        .db
        .sql()
        .query_row("SELECT COALESCE(untrusted, 0) != 0, lowered_at IS NOT NULL FROM bot_turns WHERE id = ?", [turn], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    Ok(matches!(row, Some((false, false))))
}

/// Whether roll's barrier runs now: full access is on (new turns may run in it), or some turn
/// may still run threads in it, not lowered yet (`full_on` and no `lowered_at`, whatever the
/// switch says now: a restart, a rollback or a node with the switch off never leaves such a turn
/// unguarded), or it's off here alone ([`seen_off`]). Off with no such turn, every path is as it was
/// before any of this. Unknown: yes.
pub(crate) fn active(code: &Code) -> bool {
    if code.full_access_enabled() {
        return true;
    }
    !matches!(
        code.db.sql().query_row("SELECT 1 FROM bot_turns WHERE full_on IS NOT NULL AND lowered_at IS NULL AND ended_at IS NULL LIMIT 1", (), |_| Ok(())).optional(),
        Ok(None)
    ) || !seen_off(code).unwrap_or(false)
}

/// The turns that may still run threads in full_access and weren't lowered (running ones).
fn unlowered(code: &Code) -> crate::Result<Vec<String>> {
    Ok(code.db.sql().query("SELECT id FROM bot_turns WHERE full_on IS NOT NULL AND lowered_at IS NULL AND ended_at IS NULL", (), |r| r.get(0))?)
}

/// With full access off (a restart, a rollback): every turn that may still run threads in it is
/// sent `bot.lower` once, at start (one Ok lowers every turn on its sandbox, [`lowered`]). One whose
/// daemon doesn't answer stays guarded: the barrier runs while it's there ([`active`]), so outside
/// text for it waits for its lowering, as with full access on.
fn lower_all_while_off(code: &Arc<Code>) {
    if code.full_access_enabled() {
        return;
    }
    let weak = Arc::downgrade(code);
    tokio::spawn(async move {
        let Some(code) = weak.upgrade() else { return };
        let turns = match unlowered(&code) {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(error = %e, "reading the turns to lower with full access off");
                return;
            }
        };
        for t in turns {
            // Lowered meanwhile with another turn on its sandbox: nothing more to send.
            if !waits_turn(&code, &t) {
                continue;
            }
            if !before_outside(&code, Holder::Turn(t.clone())).await {
                tracing::info!(turn = %t, "a turn that may run in full access isn't lowered (full access is off): outside text for it waits for its lowering");
            }
        }
    });
}

/// The migration that runs the first time roll starts with full access on: its time is when it
/// went on.
pub(crate) const ENABLED: &str = "bots_full_access_on";

/// [`ENABLED`]: every turn that started before holds outside text for good.
pub(crate) fn turns_before_enabled(c: &Conn<'_>) -> code_sql::Result<()> {
    c.execute("UPDATE bot_turns SET untrusted = 1 WHERE started_at IS NOT NULL AND COALESCE(untrusted, 0) = 0", ())?;
    Ok(())
}

/// When a node first started with full access off since it was last on (`code_migrations`' row of
/// this name; [`switch_seen`]).
pub(crate) const SEEN_OFF: &str = "bots_full_access_seen_off";

/// As a node opens the control database (after [`ENABLED`]): with full access off, the first time
/// since it was on is kept; on again, every turn that ran since then, whenever it started, holds
/// outside text for good (while off, what a turn read may not all have been kept), what it
/// remembered since is fenced ([`super::memory::fence_turns`]), and a chat that goes on from one
/// says that a fresh one runs in full access ([`fresh_note`], from now). A node that still runs
/// with it off keeps what its turns read from then on ([`seen_off`]). A replica leaves it to
/// its home.
pub(crate) fn switch_seen(db: &code_sql::Db, on: bool) -> code_sql::Result<()> {
    if db.is_read_only() {
        return Ok(());
    }
    db.write(|c| {
        if !on {
            c.execute("INSERT INTO code_migrations (name, at) VALUES (?, ?) ON CONFLICT (name) DO NOTHING", params![SEEN_OFF, now_ms()])?;
            return Ok(());
        }
        let Some(off) = c.query_row("SELECT at FROM code_migrations WHERE name = ?", [SEEN_OFF], |r| r.get::<_, i64>(0)).optional()? else { return Ok(()) };
        // (`ended_at` is in seconds, and a turn's token works for a while after it. One that got its token but whose start the daemon
        // hasn't answered yet has no `started_at`, but its `untrusted` is written.)
        let since = off / 1000 - super::TURN_TOKEN_GRACE_S;
        c.execute("UPDATE bot_turns SET untrusted = 1 WHERE (started_at IS NOT NULL OR untrusted IS NOT NULL) AND (ended_at IS NULL OR ended_at >= ?) AND COALESCE(untrusted, 0) = 0", [since])?;
        super::memory::fence_turns(c, Some(since))?;
        c.execute("UPDATE code_migrations SET at = ? WHERE name = ?", params![now_ms(), ENABLED])?;
        c.execute("DELETE FROM code_migrations WHERE name = ?", [SEEN_OFF])?;
        Ok(())
    })
}

/// The chat's word that full access starts with a fresh chat ([`fresh_note`]).
pub(crate) const FRESH: &str = "fresh.needed";

/// What it says.
pub(crate) const FRESH_TEXT: &str = "this chat began before full access on its own sandbox was on, so its commands ask first; Start fresh to run without asking";

/// Whether some node has full access off, as far as is kept ([`SEEN_OFF`]: written as one opens with
/// it off, gone as one opens with it on). A deploy, or a swap, has nodes of both kinds for a while: one
/// with it off then keeps what its turns read once this is gone ([`active`]), and one with it on starts
/// no turn in it while this is there (`agents::policy::may_start_full`).
pub(crate) fn seen_off(code: &Code) -> code_sql::Result<bool> {
    Ok(code.db.sql().query_row("SELECT 1 FROM code_migrations WHERE name = ?", [SEEN_OFF], |_| Ok(())).optional()?.is_some())
}

/// A chat's turn that goes on from one before full access went on ([`ENABLED`]): its chat says
/// once that a fresh one runs in it.
pub(crate) fn fresh_note(code: &Code, turn: &str, session: &str) -> crate::Result<()> {
    let sql = code.db.sql();
    let Some(since) = sql.query_row("SELECT at FROM code_migrations WHERE name = ?", [ENABLED], |r| r.get::<_, i64>(0)).optional()? else { return Ok(()) };
    let said = sql.write(|c| -> code_sql::Result<Option<String>> {
        let before = c
            .query_row("SELECT 1 FROM bot_turns WHERE session_id = ? AND id <> ? AND started_at IS NOT NULL AND created_at * 1000 < ? LIMIT 1", params![session, turn, since], |_| Ok(()))
            .optional()?
            .is_some();
        let noted = c
            .query_row("SELECT 1 FROM bot_actions WHERE kind = ? AND turn_id IN (SELECT id FROM bot_turns WHERE session_id = ?) LIMIT 1", params![FRESH, session], |_| Ok(()))
            .optional()?
            .is_some();
        if !before || noted {
            return Ok(None);
        }
        note(c, turn, FRESH, FRESH_TEXT)
    })?;
    if let Some(s) = said {
        code.push_bot_session(&s);
    }
    Ok(())
}

/// What a held request answers.
pub(crate) fn held() -> axum::response::Response {
    use axum::response::IntoResponse;
    (axum::http::StatusCode::CONFLICT, axum::Json(json!({ "error": roll_auth::lockdown::HELD, "code": "held" }))).into_response()
}

/// Before roll code serves a bot's turn's token anything but [`SERVES_ROLLS_OWN`] (or one of
/// roll code's tools whose answers are roll's own words, `mcp::ROLLS_OWN_TOOLS`): the turn holds
/// outside text for good, and a turn that may run threads in full_access is lowered on its
/// daemon first ([`before_outside`]); no word in time: held, before the route runs. Whatever form
/// the token comes in ([`crate::credential`]: a header's Bearer or Basic, git's too).
pub(crate) async fn before_serving(axum::extract::State(code): axum::extract::State<Arc<Code>>, req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    let route = req.extensions().get::<axum::extract::MatchedPath>().map(|m| m.as_str().to_string()).unwrap_or_default();
    if SERVES_ROLLS_OWN.iter().any(|(m, r)| *m == req.method().as_str() && *r == route) {
        return next.run(req).await;
    }
    // One of roll code's own tools (in process: a client can't send this), on the node it was
    // called on: those routes are never a repo's owner's (`mcp::tests`).
    if req.extensions().get::<roll_auth::mcp::McpCall>().is_some_and(|c| crate::mcp::ROLLS_OWN_TOOLS.contains(&&*c.tool)) {
        return next.run(req).await;
    }
    // Only what can be a turn's token is looked up (no lookup for anything else).
    let Some(token) = crate::credential(req.headers()).filter(|t| crate::may_be_owner_token(t)) else { return next.run(req).await };
    let hash = crate::hash_token(&token);
    // Only a turn's token waits (one indexed read, as resolving the caller does); unknown holds.
    let turn: String = match code.db.sql().query_row("SELECT turn_id FROM owner_tokens WHERE hash = ? AND turn_id IS NOT NULL", [hash.as_str()], |r| r.get(0)).optional() {
        Ok(None) => return next.run(req).await,
        Ok(Some(t)) => t,
        Err(_) if !active(&code) => return next.run(req).await,
        // Whose it is can't be told just now: it isn't served either, and is to be tried again.
        Err(e) if e.is_unavailable() => return axum::response::IntoResponse::into_response(crate::Error::from(e)),
        Err(_) => return held(),
    };
    // Nothing to lower anywhere (full access off, no turn that may run in it): served as it always
    // was (full access going on again trusts nothing that ran meanwhile: [`switch_seen`]).
    if active(&code) && !before_outside(&code, Holder::Turn(turn.clone())).await {
        return held();
    }
    // What it's served of an outsider's is kept on its row, full access on or off.
    let asked = super::outside::Asked {
        method: req.method().clone(),
        route,
        path: req.uri().path().to_string(),
        tool: req.extensions().get::<roll_auth::mcp::McpCall>().is_some(),
    };
    super::outside::note_answer(&code, &turn, &token, asked, next.run(req).await).await
}

/// What the chat says when a message bringing outside text into the running turn is held.
pub(crate) const STEER_HELD: &str = "held a message that brings outside text: commands on the sandbox couldn't be made to ask first yet; it goes on once they can";

/// A steer bringing outside text into `turn` was held ([`before_outside`]): its chat says so.
pub(crate) fn steer_held(code: &Code, turn: &str) -> crate::Result<()> {
    let session = code.db.sql().write(|c| note(c, turn, "steer.held", STEER_HELD))?;
    if let Some(s) = session {
        code.push_bot_session(&s);
    }
    Ok(())
}

/// Whether outside text would wait for the turn of grant `grant` now: it may run threads in
/// `full_access` (`full_on`) and wasn't lowered. A grant with no turn, or anything unknown: yes.
fn waits(code: &Code, grant: &str) -> crate::Result<bool> {
    let sql = code.db.sql();
    let Some(turn) = sql.query_row("SELECT turn_id FROM bot_platform_grants WHERE grant_id = ?", [grant], |r| r.get::<_, String>(0)).optional()? else { return Ok(true) };
    let row: Option<(Option<String>, bool)> = sql.query_row("SELECT full_on, lowered_at IS NOT NULL FROM bot_turns WHERE id = ?", [turn.as_str()], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    Ok(match row {
        Some((full_on, lowered)) => full_on.is_some() && !lowered,
        None => true,
    })
}

impl Code {
    /// At boot: with full access off, every turn that may still run in it is lowered
    /// ([`lower_all_while_off`]); with it on, the turns before it hold outside text for good
    /// ([`super::full_access_since`]).
    pub fn start_bot_guards(self: &Arc<Self>) {
        lower_all_while_off(self);
    }

    /// Whether roll's barrier runs now ([`active`]): roll's platform holds, cuts and looks nothing
    /// up for a turn's grant otherwise.
    pub fn lowers_turns(&self) -> bool {
        active(self)
    }

    /// roll's platform MCP asks whether a turn's grant's answers are cut (its turn would wait for
    /// its lowering): [`waits`], off the runtime; unknown is yes.
    pub async fn platform_waits(self: &Arc<Self>, grant: &str) -> bool {
        if !active(self) {
            return false;
        }
        let (code, grant) = (self.clone(), grant.to_string());
        !matches!(tokio::task::spawn_blocking(move || waits(&code, &grant)).await, Ok(Ok(false)))
    }

    /// roll's platform MCP is about to answer `grant` with outside text: whether it may (a bot's
    /// turn's threads ask first, docs/code/bots.md "Its own sandbox"); `false` withholds it.
    pub async fn platform_before_outside(self: &Arc<Self>, grant: &str) -> bool {
        if !active(self) {
            return true;
        }
        before_outside(self, Holder::Grant(grant.to_string())).await
    }
}

#[cfg(test)]
mod tests {
    /// Full access on for the first time: every turn that started before holds outside text for
    /// good, so a chat that goes on from one inherits it; one that never started keeps what it had.
    #[test]
    fn the_turns_before_full_access_went_on_hold_outside_text() {
        let dir = tempfile::tempdir().unwrap();
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("control.db")), "enabled").unwrap();
        db.write(|c| -> code_sql::Result<()> {
            c.execute_batch(
                "CREATE TABLE bot_turns (id TEXT PRIMARY KEY, started_at INTEGER, untrusted INTEGER);
                 INSERT INTO bot_turns VALUES ('ran', 10, 0), ('read', 10, 1), ('waiting', NULL, 0);",
            )?;
            Ok(())
        })
        .unwrap();
        db.migrate(super::ENABLED, super::turns_before_enabled).unwrap();
        let rows: Vec<(String, i64)> = db.query("SELECT id, untrusted FROM bot_turns ORDER BY id", (), |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(rows, [("ran".to_string(), 1), ("read".to_string(), 1), ("waiting".to_string(), 0)]);
    }

    /// Off, then on again: the turns that ran while it was off hold outside text for good (what they
    /// read wasn't all kept), and what they remembered since is fenced; one from before stays as it
    /// was, and the next time off is kept afresh.
    #[test]
    fn full_access_on_again_trusts_nothing_that_ran_while_it_was_off() {
        let dir = tempfile::tempdir().unwrap();
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("control.db")), "seen").unwrap();
        db.ensure_schema("CREATE TABLE bot_turns (id TEXT PRIMARY KEY, session_id TEXT, started_at INTEGER, ended_at INTEGER, untrusted INTEGER);
             CREATE TABLE bot_sessions (id TEXT PRIMARY KEY, repo_id TEXT);
             CREATE TABLE bot_memory (id TEXT PRIMARY KEY, repo_id TEXT, source TEXT, created_at INTEGER, untrusted INTEGER, confirmed_by TEXT);").unwrap();
        db.migrate(super::ENABLED, super::turns_before_enabled).unwrap();
        let now = code_sql::now_ms() / 1000;
        let turn = |id: &str, started: Option<i64>, ended: Option<i64>, untrusted: Option<i64>| {
            db.execute("INSERT INTO bot_turns VALUES (?, 'chat', ?, ?, ?)", code_sql::params![id, started, ended, untrusted]).unwrap();
        };
        db.execute("INSERT INTO bot_sessions VALUES ('chat', 'repo')", ()).unwrap();
        turn("before", Some(now - 1000), Some(now - 900), Some(0));
        turn("through", Some(now - 100), None, Some(0));
        turn("starting", None, None, Some(0));
        turn("waiting", None, None, None);
        super::switch_seen(&db, false).unwrap();
        super::switch_seen(&db, false).unwrap();
        // (By the clock as it is then: getting here may have taken more than a second.)
        let then = code_sql::now_ms() / 1000 + 1;
        turn("while_off", Some(then), Some(then), Some(0));
        // What they remembered: before it went off, since, since and confirmed by an admin; and a person's own.
        for (id, of, at, confirmed) in [("early", "through", now - 900, None), ("late", "through", then, None), ("theirs", "through", then, Some("ada")), ("old", "before", now - 900, None)] {
            let source = serde_json::json!({ "kind": "turn", "turn": of }).to_string();
            db.execute("INSERT INTO bot_memory VALUES (?, NULL, ?, ?, 0, ?)", code_sql::params![id, source, at, confirmed]).unwrap();
        }
        db.execute("INSERT INTO bot_memory VALUES ('person', NULL, '{\"kind\":\"person\"}', ?, 0, NULL)", [then]).unwrap();
        super::switch_seen(&db, true).unwrap();
        let fenced: Vec<(String, Option<String>)> = db.query("SELECT id, repo_id FROM bot_memory WHERE untrusted = 1", (), |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(fenced, [("late".to_string(), Some("repo".to_string()))]);
        let rows: Vec<(String, Option<i64>)> = db.query("SELECT id, untrusted FROM bot_turns ORDER BY id", (), |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        let rows: Vec<(&str, Option<i64>)> = rows.iter().map(|(id, u)| (id.as_str(), *u)).collect();
        assert_eq!(rows, [("before", Some(0)), ("starting", Some(1)), ("through", Some(1)), ("waiting", None), ("while_off", Some(1))]);
        let seen: i64 = db.query_row("SELECT COUNT(*) FROM code_migrations WHERE name = ?", [super::SEEN_OFF], |r| r.get(0)).unwrap();
        assert_eq!(seen, 0, "kept afresh the next time it's off");
    }
}
