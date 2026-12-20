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
    pub(crate) fn own_turn(&self, thread: &ThreadId, bot_turn: Option<&str>) -> Res<()> {
        let Some(turn) = bot_turn else { return Ok(()) };
        let theirs = self.store.thread_state::<Private>(thread)?.and_then(|p| p.bot_turn);
        if theirs.as_deref() != Some(turn) {
            return Err(Fail::Invalid("a bot's turn sends messages and settings only to its own threads".into()));
        }
        Ok(())
    }

    /// `bot.lower`: the turn is lowered for good, and every thread of it (and every agent of one)
    /// runs in `auto_edit` at most before this answers Ok, a running one in its live session.
    pub(crate) async fn bot_lower(&self, turn: &str) -> Res<Reply> {
        if turn.is_empty() {
            return Err(Fail::Invalid("bot.lower needs a turn".into()));
        }
        self.store.put_setting(&key(turn), &true)?;
        let mut todo: Vec<ThreadId> = Vec::new();
        for e in self.store.list(EntityKind::Thread)? {
            let agent_proto::Entity::Thread(t) = e else { continue };
            if self.store.thread_state::<Private>(&t.id)?.is_some_and(|p| p.bot_turn.as_deref() == Some(turn)) {
                todo.push(t.id);
            }
        }
        let mut seen = std::collections::HashSet::new();
        while let Some(id) = todo.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            // A thread deleted meanwhile has nothing left to lower.
            let Ok(mut rt) = self.lock(&id).await else { continue };
            rt.private.lowered = true;
            self.hold_lowered(&mut rt)?;
            self.lower_running(&mut rt).await?;
            // A session whose stop its provider never confirmed: no Ok until it does.
            if rt.private.unresolved_stop {
                return Err(Fail::Provider("a session of the turn hasn't said it stopped yet".into()));
            }
            drop(rt);
            todo.extend(self.children_of(&id)?.into_iter().map(|c| c.id));
        }
        Ok(Reply::Ok)
    }
}
