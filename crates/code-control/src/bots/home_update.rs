//! A turn whose home runs an older roll than the turn needs (docs/code/bots.md, "An older home").
//!
//! A daemon names what it does in its hello's `features` (`agent_proto::feature`); an older one
//! accepts `bot.start` and drops the fields it doesn't know, so a turn would run without its
//! platform tools or its `full_access` and nobody would know. Before `bot.start`, the turn asks
//! [`bring_up`] about every feature it would use that the home didn't name:
//!
//! - **The bot's own sandbox** moves to the server's current sandbox image, at once when nothing
//!   runs on it, else once its work is done (never under a running thread). An asleep one is woken
//!   as a command wakes it (it never says hello on its own). The turn is held ("Updating @rollie's
//!   sandbox…") until its daemon says hello with the feature. A terminal open on it is somebody's:
//!   the update waits until it's closed, and turns run without the feature until then.
//! - **A person's machine** (or another sandbox) is theirs to update: the turn runs without the
//!   feature and its prompt says, in one line, what to run there.
//! - **Nothing to move to** (the server's image is that old too), or an update that doesn't come
//!   back within [`UPDATE_WAIT`]: the turn runs without it and says so, and roll logs it for the
//!   operator.

use super::turn::TurnRow;
use super::{BotRow, parse_json};
use crate::agents::sandbox::Desired;
use crate::agents::store::{self as mirror, MachineRow};
use crate::db::now;
use crate::{Code, Result};
use agent_proto::feature;
use code_sql::{OptionalExtension, params};
use serde_json::{Value, json};
use std::time::Duration;

/// How long a turn waits for its sandbox's update before it runs without what it needed (s).
pub(crate) const UPDATE_WAIT: i64 = 10 * 60;
/// How long after asking for an update the old daemon's hello is still the old one's (s).
const RESTART_WAIT: i64 = 3 * 60;
/// The step state's key for what this module asked.
const STATE: &str = "home_update";

/// What the dispatch does about a home that lacks what the turn needs.
#[derive(Debug)]
pub(crate) enum OnHome {
    /// Held with this line until the home is up to date.
    Hold { text: String, after: Duration },
    /// Try again shortly, with nothing new to say (its daemon is reconnecting).
    Again(Duration),
    /// Run without the missing features; the line goes in the turn's prompt.
    Without(String),
}

/// What of `needs` the home's daemon didn't name in its last hello.
pub(crate) fn missing(m: &MachineRow, needs: &[&'static str]) -> Vec<&'static str> {
    needs.iter().copied().filter(|f| !m.info.as_ref().is_some_and(|i| i.has(f))).collect()
}

/// What a home's daemon must name for a turn's `full_access` on it: `bot.start`'s mode, and a
/// running thread lowered when the turn reads outside text (`bots::lower`).
pub(crate) const FULL_ACCESS: [&str; 2] = [feature::BOT_RUNTIME_MODE, feature::BOT_LOWER];

/// Whether `m`'s daemon can take a turn's `full_access` ([`FULL_ACCESS`]), and runs its agents as
/// a user of their own (`isolated`: no image update makes an older sandbox so; the turn's home
/// moves to a new one, `turn::home`).
pub(crate) fn takes_full_access(m: &MachineRow) -> bool {
    missing(m, &FULL_ACCESS).is_empty() && m.info.as_ref().is_some_and(|i| i.has(feature::ISOLATED))
}

/// The features the turn would use: roll's platform, `full_access` on its own sandbox (with roll
/// lowering turns, `lowers`, its daemon lowers a running thread too; without, it's the mode alone),
/// and always the daemon holding an agent's fork, message or edit to `auto_edit`, and keeping a
/// checkout's own settings out of the threads a bot starts (the relay refuses those to a daemon
/// that can't, so the home is brought up to it first). A turn no one waits on (`alone`) on its own
/// sandbox needs its commands sealed, or it would stop at the first.
pub(crate) fn needs(platform: bool, full_access: bool, lowers: bool, alone: bool) -> Vec<&'static str> {
    let full: &[&str] = match (full_access, lowers) {
        (false, _) => &[],
        (true, true) => &FULL_ACCESS[..],
        (true, false) => &[feature::BOT_RUNTIME_MODE],
    };
    platform.then_some(feature::BOT_MORE_MCP).into_iter().chain(full.iter().copied()).chain([feature::AGENT_CEILING, feature::BOT_NO_PROJECT_CONFIG]).chain(alone.then_some(feature::BOT_SEALED)).collect()
}

/// What the person would miss, in words.
fn what(missing: &[&str]) -> String {
    let mut words: Vec<&str> = missing
        .iter()
        .map(|f| match *f {
            feature::BOT_MORE_MCP => "roll's platform tools (databases, Redis, storage and the rest)",
            feature::BOT_RUNTIME_MODE | feature::BOT_LOWER => "full access on its own sandbox",
            feature::AGENT_CEILING => "agents held to auto_edit in others' threads",
            feature::BOT_NO_PROJECT_CONFIG => "threads a bot starts in a checkout",
            feature::BOT_SEALED => "commands that run with no one there to approve them",
            other => other,
        })
        .collect();
    words.dedup();
    words.join(" and ")
}

/// How a person's own computer gets a newer roll. `roll agent up` refuses while the agent runs in
/// the background, as Connect your computer sets it up: installing the service again restarts it.
pub(crate) const UPDATE_COMPUTER: &str = "once a newer roll is out, run its install line there again, then restart the agent: `roll agent service install`, or `roll agent up` again if it runs in a terminal";

/// Decide what the turn does about `missing` on `m` (see the module doc). `state` is the dispatch
/// step's own, kept across its waits.
pub(crate) async fn bring_up(code: &Code, bot: &BotRow, m: &MachineRow, missing: &[&str], state: &mut Value) -> Result<OnHome> {
    let handle = &bot.handle;
    let what = what(missing);
    if m.sandbox.is_none() {
        return Ok(OnHome::Without(format!("{}, @{handle}'s home, runs an older roll without {what}: {UPDATE_COMPUTER}.", m.name)));
    }
    if !super::own_sandbox(code, &bot.id, m)? {
        return Ok(OnHome::Without(format!("The sandbox {} runs an older roll without {what}: choose Update in its ⋯ menu.", m.name)));
    }
    let db = code.db.sql();
    let (Some(s), Some(b)) = (crate::agents::sandbox::store::by_machine(db, &m.id)?, code.sandboxes.backend.as_deref()) else {
        return Ok(OnHome::Without(format!("@{handle}'s sandbox runs an older roll without {what}.")));
    };
    let at = now();
    let since = state[STATE]["since"].as_i64().unwrap_or(at);
    state[STATE]["since"] = json!(since);
    let asked = state[STATE]["asked"].as_i64();
    if at - since > UPDATE_WAIT {
        tracing::warn!(sandbox = %s.id, bot = %bot.id, "a bot's sandbox didn't come back updated in time; its turn runs without {what}");
        return Ok(OnHome::Without(format!("@{handle}'s sandbox didn't finish updating in time, so this turn runs without {what}.")));
    }
    let updating = OnHome::Hold { text: format!("Updating @{handle}'s sandbox to roll's current version. The turn starts once it's back."), after: Duration::from_secs(3) };
    let online = code.agents.online(&m.id);
    if s.update_available(b) && !s.image_pending() {
        // It may stay open for days, so the turn doesn't wait for it. A stopped sandbox has none,
        // though the mirror may still name one from before it slept.
        if s.desired != Desired::Stopped && mirror::terminal_open(db, &m.id)? {
            return Ok(OnHome::Without(format!("@{handle}'s sandbox runs an older roll without {what}. It updates once the terminal open on it is closed.")));
        }
        // Never under work: a running thread (another turn's agents, the person's own) or a pool
        // turn it hosts.
        let busy = (online && mirror::machine_busy(db, &m.id).unwrap_or(true)) || super::pool::hosts_live_pool(code, &m.id).unwrap_or(true);
        if busy {
            return Ok(OnHome::Hold {
                text: format!("@{handle}'s sandbox updates to roll's current version once the work on it is done. The turn starts then."),
                after: Duration::from_secs(15),
            });
        }
        let image = b.image().unwrap_or_default().to_string();
        match crate::agents::sandbox::api::update_image(code, &s.owner_id, &s.id, Some(&image), None).await {
            Ok(_) => {
                state[STATE]["asked"] = json!(at);
                tracing::info!(sandbox = %s.id, bot = %bot.id, image, "updating a bot's sandbox for its turn");
                let detail = json!({ "sandbox": s.id, "image": image, "for": missing });
                if let Err(e) = db.write(|c| super::audit(c, &bot.owner_id, Some(&bot.id), "roll", "sandbox.updated", &detail)) {
                    tracing::warn!(error = %e, "auditing a bot's sandbox update");
                }
                // Held first, so the person sees why; the next look wakes it if it's asleep.
                return Ok(updating);
            }
            // Changing state (a stop, a wake): the next look tries again.
            Err(crate::Error::Conflict(_)) => return Ok(updating),
            Err(e) => {
                tracing::warn!(sandbox = %s.id, error = %e, "updating a bot's sandbox for its turn");
                return Ok(OnHome::Without(format!("@{handle}'s sandbox couldn't update to roll's current version, so this turn runs without {what}.")));
            }
        }
    }
    // On its way to the new image, or just moved: wait for the new daemon's hello. An asleep one
    // boots the new image only once something wakes it.
    if s.image_pending() || asked.is_some_and(|a| at - a < RESTART_WAIT) {
        // Moved while it slept: held first here too, since the wake can take a while.
        if !online && asked.is_none() && state[STATE]["held"].is_null() {
            state[STATE]["held"] = json!(true);
            return Ok(updating);
        }
        wake(code, &s.id, m, online).await;
        return Ok(updating);
    }
    // Asleep on what may be the new image, with an older hello on record: wake it and look again.
    if !online && s.desired != Desired::Deleted {
        wake(code, &s.id, m, online).await;
        return Ok(OnHome::Again(Duration::from_secs(1)));
    }
    tracing::warn!(sandbox = %s.id, image = b.image().unwrap_or_default(), "the sandbox image's roll is older than this server: its bots run without {what} until a newer image is set");
    Ok(OnHome::Without(format!("@{handle}'s sandbox runs an older roll without {what}, and roll has no newer sandbox image for it yet.")))
}

/// What a chat says once its bot's sandbox moved to a newer image: a boot from nothing.
const RENEWED: &str = "its sandbox was updated: its files are still there, but programs it had running have stopped and /tmp is empty";

/// `by`, a person, moved sandbox `s` to `image` (its **Update**, or the card a bot asked with). When
/// it's a bot's own, that goes in the bot's audit as roll's own updates do, so [`renewed`] tells
/// its next turns.
pub(crate) fn updated_by(code: &Code, by: &str, s: &crate::agents::sandbox::store::SandboxRow, image: &str) {
    let db = code.db.sql();
    let record = || -> code_sql::Result<()> {
        let Some(m) = mirror::machine(db, &s.machine_id)? else { return Ok(()) };
        let Some(bot) = super::whose_sandbox(code, &s.id, &m)? else { return Ok(()) };
        db.write(|c| super::audit(c, &bot.owner_id, Some(&bot.id), by, "sandbox.updated", &json!({ "sandbox": s.id, "image": image })))
    };
    if let Err(e) = record() {
        tracing::warn!(sandbox = %s.id, error = %e, "auditing a bot's sandbox update");
    }
}

/// Whether `m`, the bot's own sandbox, moved to a newer image since this conversation's last turn
/// started (before a turn, while it slept, or by a person's Update). The turn is told what went,
/// and the chat says it once.
pub(crate) fn renewed(code: &Code, bot: &BotRow, t: &TurnRow, m: &MachineRow) -> code_sql::Result<bool> {
    let db = code.db.sql();
    let Some(s) = crate::agents::sandbox::store::by_machine(db, &m.id)? else { return Ok(false) };
    let last: Option<i64> = db.query_row("SELECT MAX(started_at) FROM bot_turns WHERE session_id = ? AND id <> ?", [t.session.as_str(), t.id.as_str()], |r| r.get(0))?;
    let Some(last) = last else { return Ok(false) };
    let updates: Vec<String> = db.query("SELECT detail FROM bot_audit WHERE action = 'sandbox.updated' AND bot_id = ? AND at > ?", params![bot.id, last], |r| r.get(0))?;
    if !updates.iter().any(|d| parse_json(d, Value::Null)["sandbox"] == s.id.as_str()) {
        return Ok(false);
    }
    let said = db.write(|c| -> code_sql::Result<Option<String>> {
        let before = c.query_row("SELECT 1 FROM bot_actions WHERE turn_id = ? AND text = ?", [t.id.as_str(), RENEWED], |_| Ok(())).optional()?;
        if before.is_some() { Ok(None) } else { super::lower::note(c, &t.id, super::lower::MOVED, RENEWED) }
    })?;
    if let Some(session) = said {
        code.push_bot_session(&session);
    }
    Ok(true)
}

/// Wake the sandbox when it isn't connected (asleep, or stopped), through the path a command to it
/// takes (`sandbox/wake.rs`), and wait for its daemon's link: an asleep sandbox never says hello
/// on its own, whatever image it was moved to.
async fn wake(code: &Code, sandbox: &str, m: &MachineRow, online: bool) {
    if online {
        return;
    }
    if let Err(why) = code.wake_for_stream(m).await {
        tracing::info!(sandbox, why, "waking a bot's sandbox to read its hello");
    }
}
