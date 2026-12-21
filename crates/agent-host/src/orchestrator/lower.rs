//! A roll bot's turn that read outside text (`bot.lower`; docs/code/bots.md, "Its own sandbox"):
//! this daemon is the truth of which threads are the turn's, and lowers them itself.
//!
//! - Every thread knows its turn (`Private::bot_turn`: `bot.start`'s `turn`, `thread.create`'s and
//!   `thread.fork`'s `bot_turn`; an agent a thread delegates to and a fork of it inherit it).
//! - `bot.lower` keeps the turn lowered for good (a setting in `agent.db`), then lowers every
//!   thread of the turn, and the agents of each, to `auto_edit` at most, a running one in its live
//!   session ([`Host::lower_running`]), and answers Ok only once each holds.
//! - From then on a thread of a lowered turn (or a lowered thread, whichever turn goes on in it)
//!   never starts, resumes or forks above `auto_edit`: every session starts through
//!   [`Host::hold_lowered`]. Set before the threads are read, so a thread made meanwhile is either
//!   among them or finds the turn lowered as its session starts.

use super::{Fail, Host, Private, Res, Rt};
use agent_proto::{EntityKind, Reply, RuntimeMode, ThreadId};

/// The setting that keeps a turn lowered.
fn key(turn: &str) -> String {
    format!("bot_lowered:{turn}")
}

/// The most a lowered thread runs in.
const LOWERED: RuntimeMode = RuntimeMode::AutoEdit;

impl Host {
    /// Lowers every bot turn here together, as a daemon whose agents run as a user of their own
    /// does (tests: what's ended stays a real agent user's alone).
    #[doc(hidden)]
    pub fn lower_sandbox_wide(&self, on: bool) {
        self.sandbox_wide.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether the thread with `private` must run in `auto_edit` at most: it was lowered, or its
    /// turn is. Unknown (the setting can't be read) counts as lowered.
    pub(crate) fn is_lowered(&self, private: &Private) -> bool {
        private.lowered || private.bot_turn.as_deref().is_some_and(|t| self.store.setting::<bool>(&key(t)).map_or(true, |v| v.unwrap_or(false)))
    }

    /// Before a session starts (and when a lowered turn's thread is found): a thread that must run
    /// in `auto_edit` at most does, for good.
    pub(crate) fn hold_lowered(&self, rt: &mut Rt) -> Res<()> {
        if !self.is_lowered(&rt.private) {
            return Ok(());
        }
        let capped = super::tasks::runtime_rank(rt.thread.runtime_mode) > super::tasks::runtime_rank(LOWERED);
        if rt.private.lowered && !capped {
            return Ok(());
        }
        rt.private.lowered = true;
        if capped {
            rt.thread.runtime_mode = LOWERED;
        }
        self.save_private(rt)?;
        if capped {
            self.put_thread(rt)?;
        }
        Ok(())
    }

    /// A roll bot's turn's words go only to its own threads (`message.*`'s `bot_turn`, the relay's):
    /// never into another turn's thread, or one that's no turn's.
    /// Read from the thread's own state under its lock, by the command that changes it.
    pub(crate) fn own_turn(private: &Private, bot_turn: Option<&str>) -> Res<()> {
        let Some(turn) = bot_turn else { return Ok(()) };
        if private.bot_turn.as_deref() != Some(turn) {
            return Err(Fail::Invalid("a bot's turn works only in its own threads".into()));
        }
        Ok(())
    }

    /// `bot.lower`: the turn is lowered for good, and every thread of it (and every agent of one)
    /// runs in `auto_edit` at most before this answers Ok, a running one in its live session.
    ///
    /// Where agents run as a user of their own (a bot's own sandbox), trust is the sandbox's: every
    /// turn of it runs as that one user, so one turn's lowering lowers every bot turn here with it,
    /// and then ends whatever of the agent user's started before (a watcher left behind with setsid
    /// or nohup, a subagent of a session), people's terminals left be; the sessions it restarts
    /// start after. A repeat that finds nothing left raised ends nothing. A process it can't end,
    /// or `/proc` it can't read, is an error: no Ok.
    pub(crate) async fn bot_lower(&self, turn: &str) -> Res<Reply> {
        if turn.is_empty() {
            return Err(Fail::Invalid("bot.lower needs a turn".into()));
        }
        let agent = crate::user::agent();
        let wide = self.sandbox_wide.load(std::sync::atomic::Ordering::SeqCst);
        let above = |m: RuntimeMode| super::tasks::runtime_rank(m) > super::tasks::runtime_rank(LOWERED);
        let mut threads: Vec<(ThreadId, Option<String>, bool)> = Vec::new();
        for e in self.store.list(EntityKind::Thread)? {
            let agent_proto::Entity::Thread(t) = e else { continue };
            if let Some(p) = self.store.thread_state::<Private>(&t.id)? {
                threads.push((t.id, p.bot_turn, above(t.runtime_mode)));
            }
        }
        let mut turns: std::collections::BTreeSet<String> = std::collections::BTreeSet::from([turn.to_string()]);
        if wide {
            turns.extend(threads.iter().filter_map(|(_, t, _)| t.clone()));
        }
        // Raised: a turn not lowered yet, or a thread of one above auto_edit.
        let raised = turns.iter().any(|t| !self.store.setting::<bool>(&key(t)).is_ok_and(|v| v.unwrap_or(false)))
            || threads.iter().any(|(_, t, up)| *up && t.as_ref().is_some_and(|t| turns.contains(t)));
        for t in &turns {
            self.store.put_setting(&key(t), &true)?;
        }
        let since = agent.map(|_| crate::user::boot_ticks_now());
        // Every live session of these turns starts again after `since` (a sandbox-wide lowering
        // that ends what's older), so the ending spares them.
        let restart = raised && wide;
        let mut todo: Vec<ThreadId> = threads.into_iter().filter(|(_, t, _)| t.as_ref().is_some_and(|t| turns.contains(t))).map(|(id, _, _)| id).collect();
        let mut seen = std::collections::HashSet::new();
        while let Some(id) = todo.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            // A thread deleted meanwhile has nothing left to lower.
            let Ok(mut rt) = self.lock(&id).await else { continue };
            rt.private.lowered = true;
            self.hold_lowered(&mut rt)?;
            self.lower_running_with(&mut rt, restart).await?;
            // A session whose stop its provider never confirmed: no Ok until it does.
            if rt.private.unresolved_stop.is_some() {
                return Err(Fail::Provider("a session of the turn hasn't said it stopped yet".into()));
            }
            drop(rt);
            todo.extend(self.children_of(&id)?.into_iter().map(|c| c.id));
        }
        if raised && let (Some(before), Some(agent)) = (since, agent) {
            let killed = crate::user::kill_started_before(agent.uid, before, &self.terminal_groups())
                .map_err(|e| Fail::Provider(format!("what the agent user ran before the lowering couldn't all be ended: {e}")))?;
            if killed > 0 {
                tracing::info!(turn, turns = turns.len(), killed, "ended what the agent user ran before the lowering");
            }
        }
        Ok(Reply::Ok)
    }
}
