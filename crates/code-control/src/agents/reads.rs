//! Who reads a conversation on an owner's agents: a thread and what's in it, a terminal opened in it,
//! a bot's session or chat. One question ([`reads`]), asked by the routes that name one (commands,
//! shares, claims) and by an open stream for everything live it's about to send (`api::Stream`), so
//! what is followed while it's written is never more than what is read once it's stored. A rule about
//! who reads a bot's answers goes in `bots::api::reads_session`, which this asks.

use super::store;
use crate::{Caller, Code, Result};

/// What is read.
#[derive(Clone, Copy, Debug)]
pub(crate) enum What<'a> {
    /// A thread of this machine, and the text and output written in it. Without a machine (a route
    /// that names the thread alone): every thread with this id, whichever machine says it has one.
    Thread(Option<&'a str>, &'a str),
    /// A terminal of this machine: its thread's, when it was opened in one.
    Terminal(&'a str, &'a str),
    /// A bot's session, whole: its turns, steps and requests.
    Session(&'a str),
    /// A bot's record, as its owner's members read it.
    Bot(&'a str),
    /// What the owner (a person) and this bot said last in their chat.
    Chat(&'a str),
    /// Whom a routine's run waits on, and for what.
    Waiting(&'a str),
}

/// Whether `caller`, who reads `owner_id`'s agents, reads this too, now. `None`: roll has no record of
/// it, so nobody knows whose it is.
pub(crate) fn reads(code: &Code, caller: &Caller, owner_id: &str, what: What<'_>) -> Result<Option<bool>> {
    let db = code.db.sql();
    let bot = |id: &str| -> Result<Option<bool>> { Ok(crate::bots::bot_by_id(db, id)?.map(|b| Code::bot_member(caller, &b.owner_id))) };
    match what {
        What::Thread(machine, id) => {
            let to = store::private_to(db, owner_id, machine, id)?;
            Ok((!to.is_empty()).then(|| to.iter().all(|to| super::api::sees(caller, to.as_deref()))))
        }
        What::Terminal(machine, id) => match store::thread_with(db, owner_id, machine, agent_proto::EntityKind::Terminal, id)? {
            Some(Some(thread)) => reads(code, caller, owner_id, What::Thread(Some(machine), &thread)),
            found => Ok(found.map(|_| true)),
        },
        What::Session(id) => crate::bots::api::may_read_session(code, caller, id),
        What::Bot(id) => bot(id),
        What::Waiting(id) => crate::bots::schedules::may_see_waiting(code, caller, id),
        What::Chat(id) => Ok(bot(id)?.map(|member| member && crate::bots::api::reads_chat_with(caller, owner_id, id))),
    }
}
