//! Every error that goes to a client passes here, and those that say something about the node are counted: whoever
//! runs it hears of them by a metric (docs/databases/README.md, "What to watch"), not from customers. What a client raised itself
//! isn't one of them: `SIGNAL … SET MYSQL_ERRNO = 1105` would wake somebody.

use crate::engine::SqlError;
use budget::cores::Took;
use mysql_proto::{Writer, response};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

static NO_PLACE: AtomicU64 = AtomicU64::new(0);
static NO_MEMORY: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static WRONG: AtomicU64 = AtomicU64::new(0);
static OLD: AtomicU64 = AtomicU64::new(0);
static BRAKED: AtomicU64 = AtomicU64::new(0);

/// How often clients of this process were told so, since it started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Told {
    /// 1040: too many connections, of the database, its owner or the node, or too many logins at once.
    pub no_place: u64,
    /// 1041: no memory for a statement.
    pub no_memory: u64,
    /// 1105 and 1030: roll's own fault. The database or its users couldn't be read just now, storage failed under a statement, or what
    /// should never happen did.
    pub failed: u64,
    /// 1045 for a wrong password, or a user or database that doesn't exist.
    pub wrong: u64,
    /// The same for a password that was right until lately.
    pub old: u64,
    /// Logins that waited, or were refused, after too many wrong passwords ([`crate::brake`]).
    pub braked: u64,
}

pub fn told_so_far() -> Told {
    Told { no_place: NO_PLACE.load(Relaxed), no_memory: NO_MEMORY.load(Relaxed), failed: FAILED.load(Relaxed), wrong: WRONG.load(Relaxed), old: OLD.load(Relaxed), braked: BRAKED.load(Relaxed) }
}

pub(crate) fn braked() {
    BRAKED.fetch_add(1, Relaxed);
}

pub(crate) fn an_old_password() {
    OLD.fetch_add(1, Relaxed);
}

static HELD: AtomicU64 = AtomicU64::new(0);
static READY: AtomicU64 = AtomicU64::new(0);

/// The worst of this process' commands, in milliseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Worst {
    /// So long one had its thread without a break: nothing else ran there.
    pub held_ms: u64,
    /// So long one could have gone on and had no thread.
    pub ready_ms: u64,
}

/// Since it was asked last.
pub fn worst_since_last() -> Worst {
    Worst { held_ms: HELD.swap(0, Relaxed), ready_ms: READY.swap(0, Relaxed) }
}

/// What took longer than this has a line in the node's log.
const SLOW: Duration = Duration::from_secs(1);
/// And what had its thread for longer without a break.
const LONG_STEP: Duration = Duration::from_millis(100);
/// So many lines of each kind in so long: somebody's every statement may be slow, and then the one that held a thread is to be seen too.
const LINES: (u32, Duration) = (30, Duration::from_secs(60));

/// Says which commands were slow, and where their time went. Never what they asked.
#[derive(Default)]
pub(crate) struct Slow {
    held: Lines,
    rest: Lines,
}

/// When the first was said, how many since then, and how many weren't.
#[derive(Default)]
struct Lines(parking_lot::Mutex<(Option<Instant>, u32, u64)>);

impl Slow {
    pub fn look(&self, db: &str, id: u32, what: &'static str, t: &Took) {
        HELD.fetch_max(t.longest.as_millis() as u64, Relaxed);
        READY.fetch_max(t.ready.as_millis() as u64, Relaxed);
        if t.all < SLOW && t.longest < LONG_STEP {
            return;
        }
        let kind = if t.longest < LONG_STEP { &self.rest } else { &self.held };
        let Some(left_out) = kind.may_say(Instant::now()) else { return };
        let ms = |d: Duration| d.as_millis() as u64;
        tracing::info!(db, id, what, ms = ms(t.all), place_ms = ms(t.place), computed_ms = ms(t.computed), commit_ms = ms(t.commit), memory_ms = ms(t.memory), ready_ms = ms(t.ready), other_ms = ms(t.other()), held_ms = ms(t.longest), busy_in = if t.piece_in.is_empty() { "other" } else { t.piece_in }, busy_ms = ms(t.piece), left_out, "mysql: a command was slow");
    }
}

impl Lines {
    /// Whether there may be one more line, and how many there were without one since the last.
    fn may_say(&self, now: Instant) -> Option<u64> {
        let mut s = self.0.lock();
        let (since, said, left_out) = &mut *s;
        if since.is_none_or(|at| now.saturating_duration_since(at) >= LINES.1) {
            (*since, *said) = (Some(now), 0);
        }
        if *said == LINES.0 {
            *left_out += 1;
            return None;
        }
        *said += 1;
        Some(std::mem::take(left_out))
    }
}

/// Says where passwords are guessed. No user and no address: people type passwords where the user's name belongs.
#[derive(Default)]
pub(crate) struct Guessed(Lines);

impl Guessed {
    /// `emptied`: what [`crate::brake::Try::wrong`] said.
    pub fn look(&self, db: &str, emptied: Option<(u32, bool)>) {
        WRONG.fetch_add(1, Relaxed);
        if let Some((wrong, was_right)) = emptied
            && let Some(left_out) = self.0.may_say(Instant::now())
        {
            // (What was sent as a database may be anything.)
            let db = if crate::login::is_id(db) && db.len() < 64 { db } else { "no id" };
            tracing::info!(db, wrong, was_right, left_out, "mysql: a network waits after too many wrong passwords for a user");
        }
    }
}

/// `state`: whether the client is far enough to understand one.
pub(crate) fn tell(w: &mut Writer, e: &SqlError, state: bool) {
    match e.code {
        _ if e.own => {}
        1040 => _ = NO_PLACE.fetch_add(1, Relaxed),
        1041 => _ = NO_MEMORY.fetch_add(1, Relaxed),
        1030 | 1105 => _ = FAILED.fetch_add(1, Relaxed),
        _ => {}
    }
    w.packet(|o| response::error(o, e.code, state.then_some(&*e.state), &e.message));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_are_so_many_lines_and_then_one_says_how_many_werent() {
        let (slow, began) = (Lines::default(), Instant::now());
        assert!((0..LINES.0).all(|_| slow.may_say(began) == Some(0)));
        assert!((0..5).all(|_| slow.may_say(began + LINES.1 / 2).is_none()));
        assert_eq!((slow.may_say(began + LINES.1), slow.may_say(began + LINES.1)), (Some(5), Some(0)));
    }
}
