//! Who counts the memory automata take.
//!
//! How large an automaton gets follows from its pattern or word, and its table is only known
//! once it is made. A caller that keeps count of memory builds inside a [`Room`] ([`within`]):
//! every automaton asks it before it takes more, and holds what its tables take until it is
//! dropped. One that is refused isn't built further: a pattern fails with
//! [`TooComplex`](super::TooComplex), a fuzzy word matches nothing, and the room knows that it
//! refused. Outside a room nothing is asked.

use std::cell::RefCell;
use std::sync::Arc;

/// Where automata are counted.
pub trait Room: Send + Sync {
    /// The account of one automaton, holding nothing yet.
    fn open(&self) -> Box<dyn Account>;

    /// Whether it has refused an automaton.
    fn refused(&self) -> bool {
        false
    }
}

/// What one automaton holds, given back when dropped.
pub trait Account: Send + Sync {
    /// Holds `bytes` in all from now on. False when there is no room for them: it holds what it
    /// did before.
    fn hold(&mut self, bytes: usize) -> bool;
}

thread_local! {
    static ROOM: RefCell<Option<Arc<dyn Room>>> = const { RefCell::new(None) };
}

/// Runs `f`, whose automata (those built on this thread) are counted in `room`.
pub fn within<T>(room: Arc<dyn Room>, f: impl FnOnce() -> T) -> T {
    /// Puts the room before back, also when `f` panics.
    struct Before(Option<Arc<dyn Room>>);
    impl Drop for Before {
        fn drop(&mut self) {
            ROOM.set(self.0.take());
        }
    }
    let _before = Before(ROOM.replace(Some(room)));
    f()
}

/// Whether this thread builds inside a room.
pub fn is_open() -> bool {
    ROOM.with_borrow(Option::is_some)
}

/// Whether the room this thread builds in has refused an automaton: what was made of the others
/// isn't what it would be with room for all, so nothing of it is to be kept for later.
pub fn refused() -> bool {
    ROOM.with_borrow(|r| r.as_ref().is_some_and(|r| r.refused()))
}

/// The room this thread builds in, for work it hands to another one ([`within`] there).
pub fn current() -> Option<Arc<dyn Room>> {
    ROOM.with_borrow(Clone::clone)
}

/// What an automaton is given beyond what it takes, so it asks a few times and not at every
/// state: a quarter of what it took, and at least this many bytes.
const STEP: usize = 4 << 10;

/// What one build has taken so far.
#[derive(Default)]
pub(crate) struct Meter {
    account: Option<Box<dyn Account>>,
    used: usize,
    held: usize,
}

impl Meter {
    /// The meter of an automaton about to be built on this thread.
    pub(super) fn open() -> Meter {
        Meter { account: ROOM.with_borrow(|r| r.as_ref().map(|r| r.open())), used: 0, held: 0 }
    }

    /// Asks for `bytes` in all before anything is made: false when there is no room for them.
    #[must_use]
    pub(super) fn expect(&mut self, bytes: usize) -> bool {
        if bytes <= self.held {
            return true;
        }
        let Some(a) = &mut self.account else { return true };
        let ok = a.hold(bytes);
        if ok {
            self.held = bytes;
        }
        ok
    }

    /// Counts `bytes` about to be taken: false when there is no room for them.
    #[must_use]
    pub(super) fn take(&mut self, bytes: usize) -> bool {
        self.used = self.used.saturating_add(bytes);
        self.used <= self.held || self.expect(self.used.saturating_add((self.used / 4).max(STEP)))
    }

    /// Counts `bytes` as free again, for the same build to take.
    pub(super) fn free(&mut self, bytes: usize) {
        self.used = self.used.saturating_sub(bytes);
    }

    /// The build is over and `bytes` stay: what holds them.
    pub(super) fn keep(mut self, bytes: usize) -> Held {
        Held(self.account.take().and_then(|mut a| a.hold(bytes).then(|| Arc::from(a))))
    }
}

/// What a finished automaton holds in the room it was built in, given back with it (the last
/// copy of it).
#[derive(Clone, Default)]
pub(super) struct Held(#[allow(dead_code)] Option<Arc<dyn Account>>);

impl std::fmt::Debug for Held {
    /// Nothing an automaton prints depends on where it was built.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Held")
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    use super::super::{Automaton, Dfa, regexp};
    use super::*;

    /// A room of `limit` bytes.
    struct Counted {
        limit: usize,
        now: AtomicUsize,
        most: AtomicUsize,
        refused: AtomicUsize,
    }

    struct Entry(Arc<Counted>, usize);

    impl Room for Arc<Counted> {
        fn open(&self) -> Box<dyn Account> {
            Box::new(Entry(self.clone(), 0))
        }
    }

    impl Account for Entry {
        fn hold(&mut self, bytes: usize) -> bool {
            let all = self.0.now.load(Relaxed) - self.1 + bytes;
            if all > self.0.limit {
                self.0.refused.fetch_add(1, Relaxed);
                return false;
            }
            self.0.now.store(all, Relaxed);
            self.0.most.fetch_max(all, Relaxed);
            self.1 = bytes;
            true
        }
    }

    impl Drop for Entry {
        fn drop(&mut self) {
            self.0.now.fetch_sub(self.1, Relaxed);
        }
    }

    fn room(limit: usize) -> Arc<Counted> {
        Arc::new(Counted { limit, now: AtomicUsize::new(0), most: AtomicUsize::new(0), refused: AtomicUsize::new(0) })
    }

    /// One automaton of each kind.
    fn each() -> Vec<Result<Dfa, String>> {
        vec![
            Ok(Dfa::levenshtein("elasticsearch", 2, 0, true)),
            Dfa::wildcard("elas*se?rch", false, 10_000).map_err(|e| e.to_string()),
            Dfa::term_case_insensitive("Elasticsearch", 10_000).map_err(|e| e.to_string()),
            Dfa::prefix_case_insensitive("Elastic", 10_000).map_err(|e| e.to_string()),
            regexp::compile("elastic(search|al)&~(.*l)", regexp::ALL, false, 10_000).map_err(|e| e.to_string()),
        ]
    }

    #[test]
    fn automata_hold_their_tables_until_they_are_dropped() {
        let r = room(usize::MAX);
        let made: Vec<Dfa> = within(Arc::new(r.clone()), || each().into_iter().map(Result::unwrap).collect());
        assert!(!is_open());
        assert!(made.iter().all(|d| d.matches(b"elasticsearch")));
        let tables: usize = made.iter().map(Dfa::heap_bytes).sum();
        assert_eq!(r.now.load(Relaxed), tables);
        assert!(r.most.load(Relaxed) > tables, "building takes more than what stays");
        // A copy holds with the one it was made from.
        let copy = made[0].clone();
        drop(made);
        assert_eq!(r.now.load(Relaxed), copy.heap_bytes());
        drop(copy);
        assert_eq!(r.now.load(Relaxed), 0);
        assert_eq!(r.refused.load(Relaxed), 0);
    }

    #[test]
    fn an_automaton_without_room_is_not_built() {
        let r = room(1000);
        let made = within(Arc::new(r.clone()), each);
        for (i, d) in made.iter().enumerate() {
            assert!(d.as_ref().map_or(true, Dfa::is_empty_language), "{i}");
        }
        // Each asked once and went no further.
        assert_eq!(r.refused.load(Relaxed), made.len());
        assert_eq!((r.now.load(Relaxed), r.most.load(Relaxed)), (0, 0));
    }

    /// A room inside a room, and one whose work panics, leave the one before in place.
    #[test]
    fn rooms_nest() {
        let (outer, inner) = (room(usize::MAX), room(usize::MAX));
        within(Arc::new(outer.clone()), || {
            let a = within(Arc::new(inner.clone()), || Dfa::levenshtein("a", 1, 0, true));
            let panicked = std::panic::catch_unwind(|| within(Arc::new(room(0)), || panic!("x")));
            assert!(panicked.is_err());
            let b = Dfa::levenshtein("a", 1, 0, true);
            assert_eq!((outer.now.load(Relaxed), inner.now.load(Relaxed)), (b.heap_bytes(), a.heap_bytes()));
        });
        assert!(!is_open());
    }
}
