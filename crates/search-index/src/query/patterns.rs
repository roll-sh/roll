//! The automata of a search's patterns, each made once.
//!
//! A search asks for the same pattern many times: a query string for every field it looks in,
//! and every shard for a query of its own. In a [`Scope`] a pattern is compiled the first time
//! and kept for the others, and all of them take their [`steps`] from one total. Once it's used
//! up no pattern is compiled any more and [`check`] fails, so a search ends there, also when
//! its query leaves out the fields whose pattern failed. Outside a scope, and in one that keeps
//! them [apart](Scope::apart), every pattern has a total of its own.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use search_codec::automaton::dfa::DEFAULT_WORK_LIMIT;
use search_codec::automaton::regexp::{self, RegexpError};
use search_codec::automaton::{Dfa, TooComplex, room, steps};

use crate::error::{Error, Result};
use crate::util::regex_size;

/// This many of the steps a pattern takes count half: a small automaton is made in the
/// processor's cache, where they are the quicker ones, and a search may list many of them.
const QUICK: u64 = 1_000_000;

/// All an automaton depends on.
#[derive(PartialEq, Eq, Hash)]
enum Pattern {
    Wildcard { pattern: String, case_insensitive: bool },
    Regexp { pattern: String, flags: u32, case_insensitive: bool, max_determinized_states: u32 },
    Fuzzy { term: String, max_edits: u32, prefix_len: usize, transpositions: bool },
}

/// Why a pattern has no automaton, for everyone who asks for it (400).
#[derive(Clone)]
struct Refused {
    kind: &'static str,
    reason: String,
}

impl From<TooComplex> for Refused {
    fn from(e: TooComplex) -> Refused {
        Refused { kind: "too_complex_to_determinize_exception", reason: e.to_string() }
    }
}

impl From<RegexpError> for Refused {
    fn from(e: RegexpError) -> Refused {
        match e {
            RegexpError::TooComplex(e) => e.into(),
            RegexpError::Syntax(reason) => Refused { kind: "illegal_argument_exception", reason },
        }
    }
}

impl From<Refused> for Error {
    fn from(e: Refused) -> Error {
        Error::es(e.kind, e.reason, 400)
    }
}

/// What a search's patterns made so far.
struct Made {
    automata: HashMap<Pattern, Result<Arc<Dfa>, Refused>>,
    /// The steps the next ones may take.
    left: u64,
    /// The error of the pattern that found too few of them left.
    used_up: Option<Refused>,
}

impl Default for Made {
    fn default() -> Made {
        Made { automata: HashMap::new(), left: steps::REQUEST, used_up: None }
    }
}

impl Made {
    /// Compiles a pattern in the steps left.
    fn compile(&mut self, compile: impl FnOnce() -> Result<Dfa, Refused>) -> Result<Dfa, Refused> {
        if let Some(e) = &self.used_up {
            return Err(e.clone());
        }
        let before = self.left;
        let out = steps::within(&mut self.left, compile);
        match &out {
            Err(e) if self.left == 0 => self.used_up = Some(e.clone()),
            _ => self.left += (before - self.left).min(QUICK) / 2,
        }
        out
    }
}

/// What the threads of one search share: nothing in a scope that keeps its patterns apart.
#[derive(Clone)]
pub struct Shared(Option<Arc<Mutex<Made>>>);

thread_local! {
    /// The scope this thread is in.
    static SHARED: RefCell<Option<Shared>> = const { RefCell::new(None) };
}

/// While alive, the patterns compiled on this thread are one search's.
pub struct Scope(Option<Option<Shared>>);

impl Scope {
    /// A search begins, or a part of one: inside another scope nothing changes.
    pub fn enter() -> Scope {
        match SHARED.with_borrow(Option::is_some) {
            true => Scope(None),
            false => Scope::adopt(Some(Shared(Some(Arc::default())))),
        }
    }

    /// Queries begin that aren't the search's own, such as those a percolator has stored: every
    /// pattern of them is made for itself, in the parts of each too.
    pub fn apart() -> Scope {
        Scope::adopt(Some(Shared(None)))
    }

    /// The scope this thread is in, for [`Scope::adopt`].
    pub fn current() -> Option<Shared> {
        SHARED.with_borrow(Clone::clone)
    }

    /// Puts this thread in the scope another one was in ([`Scope::current`]); in none with
    /// `None`.
    pub fn adopt(shared: Option<Shared>) -> Scope {
        Scope(Some(SHARED.replace(shared)))
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            SHARED.set(before);
        }
    }
}

/// Fails once the patterns of the search this thread runs have used up their steps, with the
/// error of the one that did.
pub fn check() -> Result<()> {
    match Scope::current().and_then(|s| s.0?.lock().used_up.clone()) {
        Some(e) => Err(e.into()),
        None => Ok(()),
    }
}

/// The automaton of `pattern`, made with `make` unless the search has it already.
fn once(pattern: Pattern, make: impl FnOnce(&mut Made) -> Result<Dfa, Refused>) -> Result<Arc<Dfa>, Refused> {
    let Some(shared) = Scope::current().and_then(|s| s.0) else { return make(&mut Made::default()).map(Arc::new) };
    let mut made = shared.lock();
    if let Some(known) = made.automata.get(&pattern) {
        return known.clone();
    }
    let out = make(&mut made).map(Arc::new);
    // One there was no memory for isn't what it would be.
    if !room::refused() {
        made.automata.insert(pattern, out.clone());
    }
    out
}

/// A wildcard pattern (`*`, `?`, `\` escapes), optionally ASCII case-insensitive.
pub fn wildcard(pattern: &str, case_insensitive: bool) -> Result<Arc<Dfa>> {
    let key = Pattern::Wildcard { pattern: pattern.to_string(), case_insensitive };
    Ok(once(key, |made| made.compile(|| Ok(Dfa::wildcard(pattern, case_insensitive, DEFAULT_WORK_LIMIT)?)))?)
}

/// A Lucene regular expression with `flags` (`regexp::ALL` = Elasticsearch's default).
pub fn regexp(pattern: &str, flags: u32, case_insensitive: bool, max_determinized_states: u32) -> Result<Arc<Dfa>> {
    let key = Pattern::Regexp { pattern: pattern.to_string(), flags, case_insensitive, max_determinized_states };
    Ok(once(key, |made| {
        // Bound the unrolled size before building anything (repetitions multiply).
        if regex_size::estimated_states(pattern) > regex_size::MAX_EXPANDED_STATES {
            return Err(Refused {
                kind: "too_complex_to_determinize_exception",
                reason: format!(
                    "Determinizing automaton would result in more than {max_determinized_states} states: the regular expression [{pattern}] expands to too many states"
                ),
            });
        }
        made.compile(|| Ok(regexp::compile(pattern, flags, case_insensitive, max_determinized_states)?))
    })?)
}

/// The words within `max_edits` of `term`. They take no steps: how large one gets follows from
/// its term, and one there's no memory for matches nothing.
pub fn fuzzy(term: &str, max_edits: u32, prefix_len: usize, transpositions: bool) -> Arc<Dfa> {
    let key = Pattern::Fuzzy { term: term.to_string(), max_edits, prefix_len, transpositions };
    once(key, |_| Ok(Dfa::levenshtein(term, max_edits, prefix_len, transpositions))).unwrap_or_else(|_| Arc::new(Dfa::empty()))
}

#[cfg(test)]
mod tests {
    use search_codec::automaton::Automaton;

    use super::*;

    #[test]
    fn a_search_makes_a_pattern_once() {
        let (a, b) = (wildcard("err*", false).unwrap(), wildcard("err*", false).unwrap());
        assert!(!Arc::ptr_eq(&a, &b));

        let _search = Scope::enter();
        let first = wildcard("err*", false).unwrap();
        {
            let _part = Scope::enter();
            assert!(Arc::ptr_eq(&first, &wildcard("err*", false).unwrap()));
        }
        let shared = Scope::current();
        std::thread::scope(|s| {
            s.spawn(|| {
                let _shard = Scope::adopt(shared);
                assert!(Arc::ptr_eq(&first, &wildcard("err*", false).unwrap()));
            });
        });
        {
            let _other = Scope::adopt(None);
            assert!(!Arc::ptr_eq(&first, &wildcard("err*", false).unwrap()));
        }
        assert!(Arc::ptr_eq(&first, &wildcard("err*", false).unwrap()));

        let any_case = wildcard("err*", true).unwrap();
        assert!(any_case.matches(b"ERROR") && !first.matches(b"ERROR"));
        let some = regexp("err~", regexp::ALL, false, 10_000).map(|d| d.matches(b"err~")).unwrap_or(false);
        let none = regexp("err~", regexp::NONE, false, 10_000).unwrap().matches(b"err~");
        assert!(!some && none);
        assert!(fuzzy("error", 2, 0, true).matches(b"eror") && fuzzy("error", 0, 0, true).matches(b"error"));
        assert!(!fuzzy("error", 0, 0, true).matches(b"eror"));
        assert!(Arc::ptr_eq(&fuzzy("error", 1, 0, true), &fuzzy("error", 1, 0, true)));
    }

    #[test]
    fn a_pattern_that_fails_leaves_the_others_theirs() {
        let _search = Scope::enter();
        for _ in 0..2 {
            assert_eq!(regexp("(", regexp::ALL, false, 10_000).map(|_| ()).unwrap_err().kind(), "illegal_argument_exception");
            assert_eq!(regexp("[ab]*a[ab]{9}", regexp::ALL, false, 10).map(|_| ()).unwrap_err().kind(), "too_complex_to_determinize_exception");
        }
        assert!(check().is_ok());
        assert!(regexp("[ab]*a[ab]{9}", regexp::ALL, false, 10_000).unwrap().matches(b"aaaaaaaaaaa"));
    }

    #[test]
    fn the_patterns_of_a_search_have_one_total() {
        let _search = Scope::enter();
        let shared = Scope::current().unwrap().0.unwrap();
        wildcard("*first*", false).unwrap();
        let one = steps::REQUEST - shared.lock().left;
        assert!(one > 0);
        wildcard("*first*", false).unwrap();
        assert_eq!(steps::REQUEST - shared.lock().left, one);

        shared.lock().left = one / 2;
        assert!(wildcard("*other*", false).is_err());
        assert!(regexp("a", regexp::ALL, false, 10_000).is_err());
        assert!(wildcard("*first*", false).unwrap().matches(b"the first"));
        assert_eq!(check().unwrap_err().kind(), "too_complex_to_determinize_exception");
        let _other = Scope::adopt(None);
        assert!(check().is_ok() && wildcard("*other*", false).is_ok());
    }

    #[test]
    fn patterns_kept_apart_have_a_total_each() {
        let _search = Scope::enter();
        let shared = Scope::current().unwrap().0.unwrap();
        shared.lock().left = 0;
        {
            let _stored = Scope::apart();
            let _part = Scope::enter();
            assert!(!Arc::ptr_eq(&wildcard("*first*", false).unwrap(), &wildcard("*first*", false).unwrap()));
            assert!(check().is_ok());
        }
        assert_eq!(shared.lock().left, 0);
        assert!(wildcard("*first*", false).is_err());
    }
}
