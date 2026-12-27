//! What a machine isn't sent because a checkout's own settings and hooks would run in a bot's
//! thread there (docs/code/bots.md §7.1). A bot works on code people outside the owner can have
//! written, so its threads run without the checkout's own config: only on an agent that can leave
//! it out ([`ProviderId::leaves_checkout_config`]), and only where the daemon keeps it out of the
//! threads a bot starts and their forks (`feature::BOT_NO_PROJECT_CONFIG`).
//!
//! The link asks as a command leaves, with the hello of the daemon it goes to
//! (`agents/link.rs`); the commands route asks first, so the caller hears it at once.

use crate::Code;
use agent_proto::{Command, MachineInfo, ProviderId, feature};
use code_sql::{OptionalExtension, params};

/// Why `command` by `by` doesn't go to `machine`'s daemon, which said `info`, if it doesn't.
pub(crate) fn refused(code: &Code, machine: &str, by: &str, command: &Command, info: Option<&MachineInfo>) -> Option<String> {
    wrong_agent(by, command).or_else(|| {
        let older = !info.is_some_and(|i| i.has(feature::BOT_NO_PROJECT_CONFIG));
        (older && needs_the_word(code, machine, by, command)).then(|| {
            format!(
                "this machine runs an older roll that can't keep a checkout's own settings and hooks out of the threads bots start. \
                 A sandbox: choose Update in its ⋯ menu. A computer: {}",
                super::home_update::UPDATE_COMPUTER
            )
        })
    })
}

/// Why a bot's thread doesn't run on the agent `command` names, whatever the daemon says of itself.
pub(crate) fn wrong_agent(by: &str, command: &Command) -> Option<String> {
    let provider = match command {
        // A turn with no checkout runs on any agent.
        Command::BotStart { project: Some(_), provider, .. } => provider,
        Command::ThreadCreate { provider, .. } | Command::ThreadConfigure { provider: Some(provider), .. } if by_bot(by) => provider,
        _ => return None,
    };
    (!provider.leaves_checkout_config()).then(|| format!("a bot's thread doesn't run on {}, which can't leave a checkout's own settings and hooks out: use Claude Code or Codex (`claude`, `codex`)", provider.0))
}

/// Why a turn that works in a checkout doesn't run on `provider`: whose turn it is chooses another.
pub(crate) fn turn_refused(handle: &str, provider: &ProviderId, fixer: &str) -> Option<String> {
    (!provider.leaves_checkout_config()).then(|| {
        format!("@{handle} runs on {}, which can't leave a checkout's own settings and hooks out, so it gets no checkout from roll. {fixer} can choose Claude Code or Codex in @{handle}'s settings.", provider.0)
    })
}

fn by_bot(by: &str) -> bool {
    by.starts_with("agent:")
}

/// Whether only a daemon that names the feature keeps the checkout's config out of what `command`
/// starts. A bot's own turn (`bot.start`) isn't here: every daemon runs it without.
fn needs_the_word(code: &Code, machine: &str, by: &str, command: &Command) -> bool {
    match command {
        Command::ThreadCreate { .. } => by_bot(by),
        // A person's fork of a bot's thread goes on from what the bot has checked out.
        Command::ThreadFork { thread, .. } => by_bot(by) || of_a_bot(code, thread.as_str(), true),
        // A person's words go on in the turn's own thread as the turn does; in one it started, not.
        Command::MessageSend { thread, .. } | Command::MessageEdit { thread, .. } | Command::MessagePromote { thread, .. } => by_bot(by) || of_a_bot(code, thread.as_str(), false),
        // After the daemon started again these start the thread's session again. (A finished agent of
        // the thread can wake it there too: that's the daemon's own doing, no command of roll's.) A run
        // waiting on its answer keeps waiting, over an update of the daemon too.
        Command::RequestRespond { request, .. } => thread_of(code, machine, request.as_str()).is_none_or(|t| of_a_bot(code, &t, false)),
        Command::CheckpointRollback { thread, .. } => of_a_bot(code, thread.as_str(), false),
        _ => false,
    }
}

/// The thread `machine`'s request `id` is in, as the mirror has it.
fn thread_of(code: &Code, machine: &str, id: &str) -> Option<String> {
    let found = code.db.sql().query_row("SELECT thread FROM agent_entities WHERE machine_id = ? AND kind = 'request' AND id = ?", [machine, id], |r| r.get::<_, Option<String>>(0));
    match found.optional() {
        Ok(thread) => Some(thread.flatten().unwrap_or_default()),
        Err(e) => {
            tracing::warn!(request = id, error = %e, "looking up whose request an answer goes to");
            None
        }
    }
}

/// Whether `thread` is one a bot's turn started, or (`own`) a turn's own. Unknown: yes. What a turn
/// started is only recorded with full access on (`lower::made_thread`).
fn of_a_bot(code: &Code, thread: &str, own: bool) -> bool {
    let found: code_sql::Result<bool> = code.db.sql().query_row(
        "SELECT EXISTS (SELECT 1 FROM bot_turn_threads WHERE thread_id = ?1) OR (?2 = 1 AND EXISTS (SELECT 1 FROM bot_turns WHERE thread_id = ?1))",
        params![thread, own as i64],
        |r| r.get(0),
    );
    found.unwrap_or_else(|e| {
        tracing::warn!(thread, error = %e, "looking up whose thread a command goes to");
        true
    })
}
