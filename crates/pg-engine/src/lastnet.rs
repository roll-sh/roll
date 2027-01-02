//! The last net under the server's memory: a statement fails (53200) before the whole database is ended for it.
//!
//! roll's servers end a compute whose own pages are over its size, looked at once a second, and a container's kernel doesn't ask at all.
//! Caches, layouts and write buffers keep to shares of the memory, but a statement may still hold what has no bound (an array of a
//! million elements, a lock for each of its rows). So a thread watches what counts (`configuration::memory_and_used`). Close to the
//! size it first takes back what can be had again: the caches, the plans, freed memory. Is it still close then, the next statement that
//! holds something large fails, at a place where it might have been cancelled, and its memory comes back. One at a time, and a little
//! while between two: the next may fit then.
//!
//! - Who holds something large is known by the allocator: a block that grows past a megabyte (`grew`; rows, keys, strings and arrays are
//!   gathered in blocks that grow) counts for the statement of its thread. Ordinary statements have none: they never fail here, nor
//!   does a superuser's look at what is going on.
//! - COMMIT and ROLLBACK don't ask, nor recovery; the server's own sessions (autovacuum) are left alone.

use crate::error::{Error, Result, code};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// The next statement that holds something large is to fail.
static SHORT: AtomicBool = AtomicBool::new(false);
/// Somebody watches (`watch`): a server's memory, not a test's or a tool's.
static WATCHED: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// The largest block that grew in this thread's statement (0: none past `LARGE`).
    static LARGEST: Cell<usize> = const { Cell::new(0) };
}

/// A block from which on it counts as something large.
pub const LARGE: usize = 1 << 20;

/// A block of this thread grew to `bytes`, `LARGE` or more (the allocator's: nothing here may allocate).
#[cold]
pub fn grew(bytes: usize) {
    let _ = LARGEST.try_with(|l| l.set(l.get().max(bytes)));
}

/// A statement begins on this thread. (What an open transaction holds from the one before may still grow, and counts then.)
#[inline]
pub(crate) fn begins() {
    LARGEST.set(0);
}

/// Whether the statement of this thread, asked where it may be cancelled, is to fail.
#[inline]
pub(crate) fn check() -> Result<()> {
    if SHORT.load(Relaxed) { refuse() } else { Ok(()) }
}

#[cold]
fn refuse() -> Result<()> {
    if LARGEST.get() == 0 || !crate::exec::serves_client() || SHORT.compare_exchange(true, false, Relaxed, Relaxed).is_err() {
        return Ok(());
    }
    Err(error())
}

fn error() -> Error {
    let mb = crate::configuration::memory_and_used().0 >> 20;
    Error::new(code::OUT_OF_MEMORY, "out of memory")
        .detail(format!("The database may use {mb} MB, and this statement needs more than is left."))
        .hint("Do the work in smaller parts, or give the database more memory.")
}

/// A statement is about to take `bytes` at once: it fails now if they don't fit, as it couldn't once they are taken.
pub(crate) fn ask(bytes: usize) -> Result<()> {
    if !WATCHED.load(Relaxed) || bytes < LARGE || !crate::exec::serves_client() {
        return Ok(());
    }
    let fits = || {
        let (may, now) = crate::configuration::memory_and_used();
        now as u64 + bytes as u64 <= may - margin(may) / 2
    };
    if fits() {
        return Ok(());
    }
    give_back();
    if fits() { Ok(()) } else { Err(error()) }
}

/// So much is kept free: three percent of the server's memory, fourteen megabytes at least (a statement takes some 300 MB a second,
/// several together more), a tenth at most.
fn margin(may: u64) -> u64 {
    (may / 100 * 3).max(14 << 20).min(may / 10)
}

/// What a look at the memory says.
#[derive(Debug, PartialEq)]
enum Look {
    Fine,
    /// What can be had again is to go.
    Close,
    /// And if it is gone, a statement is to fail.
    Short,
}

fn look(may: u64, now: u64) -> Look {
    match margin(may) {
        m if now > may - m => Look::Short,
        m if now > may - m - m / 2 => Look::Close,
        _ => Look::Fine,
    }
}

/// The time to the next look: the closer, the sooner.
fn pause(may: u64, now: u64) -> Duration {
    Duration::from_millis(match now * 100 / may.max(1) {
        0..50 => 250,
        50..80 => 50,
        // (A look takes some 20 microseconds.)
        80..88 => 10,
        _ => 2,
    })
}

/// A server watches its memory from here on. `trim`: what gives the allocator's free memory back to the system.
pub fn watch(trim: fn()) {
    WATCHED.store(true, Relaxed);
    let watch = move || {
        let (mut gave, mut refused, mut armed) = (None::<Instant>, None::<Instant>, false);
        let read = || {
            let (may, now) = crate::configuration::memory_and_used();
            (may, now as u64)
        };
        loop {
            let (may, mut now) = read();
            if look(may, now) != Look::Fine && gave.is_none_or(|g| g.elapsed() > Duration::from_secs(2)) {
                give_back();
                trim();
                gave = Some(Instant::now());
                now = read().1;
            }
            // (One that failed has its memory to give back first.)
            if armed && !SHORT.load(Relaxed) {
                refused = Some(Instant::now());
            }
            armed = look(may, now) == Look::Short && refused.is_none_or(|r| r.elapsed() > Duration::from_millis(20));
            SHORT.store(armed, Relaxed);
            std::thread::sleep(pause(may, now));
        }
    };
    if let Err(e) = std::thread::Builder::new().name("roll-memory".into()).stack_size(256 << 10).spawn(watch) {
        tracing::warn!(error = %e, "nobody watches the server's memory");
    }
}

/// What can be had again goes: the blocks of files, trees of statements and compiled functions nobody uses just now, and what the C
/// library keeps of freed layouts.
fn give_back() {
    crate::storage::cache::let_all_go();
    crate::lru::let_all_go();
    crate::catalog::modelmem::give_back();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_and_short() {
        let mb = |n: u64| n << 20;
        for (may, close, short) in [(256, 235, 242), (128, 108, 115), (100, 85, 90), (1000, 955, 970)] {
            assert_eq!(look(mb(may), mb(close)), Look::Fine, "{may} MB");
            assert_eq!(look(mb(may), mb(close) + mb(1)), Look::Close, "{may} MB");
            assert_eq!(look(mb(may), mb(short) + mb(1)), Look::Short, "{may} MB");
        }
    }

    /// The first statement with something large fails, once, and only one that serves a client; the others go on.
    #[test]
    fn one_statement_fails() {
        let client = |on: bool| crate::exec::set_client_end(on.then(|| Box::new(|| None) as Box<dyn Fn() -> Option<crate::exec::ClientEnd>>));
        begins();
        SHORT.store(true, Relaxed);
        client(true);
        assert!(check().is_ok(), "nothing large");
        grew(3 * LARGE);
        client(false);
        assert!(check().is_ok(), "the server's own");
        client(true);
        assert_eq!(check().unwrap_err().code, "53200");
        assert!(check().is_ok(), "another has to be asked for");
        client(false);
        begins();
    }
}
