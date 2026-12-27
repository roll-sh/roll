//! The `regex` crate's own patterns, matched in steps that are counted.
//!
//! The crate's search can't be ended in the middle. So where one could take long, this simulates the
//! same automaton (Thompson's, as Pike's machine does it, with the groups of each thread): it gives the
//! same matches, takes at most as many steps as the automaton has states for each byte, and the statement is
//! asked between them.

use super::regexp::SIZE;
use crate::error::{Error, Result};
use crate::work::Work;
use regex_automata::dfa::{StartKind, dense};
use regex_automata::nfa::thompson::{Config, NFA, State, WhichCaptures};
use regex_automata::util::primitives::StateID;
use regex_automata::util::syntax;
use regex_automata::MatchKind;

pub struct Pike {
    nfa: NFA,
}

/// A deterministic automaton of so many bytes is small: the crate's own, which it makes as it goes, never
/// has to begin again then, and it takes one step for each byte of a text.
const SMALL: usize = 64 << 10;

fn compiled(pattern: &str, flags: (bool, bool, bool), config: Config) -> Option<NFA> {
    super::regexp::roomy(pattern, || compiled_here(pattern, flags, config))
}

fn compiled_here(pattern: &str, (fold, dot, multi): (bool, bool, bool), config: Config) -> Option<NFA> {
    let syntax = syntax::Config::new().case_insensitive(fold).dot_matches_new_line(dot).multi_line(multi);
    NFA::compiler().syntax(syntax).configure(config.nfa_size_limit(Some(SIZE))).build(pattern).ok()
}

/// The texts for which a pattern's whole automaton is small, forwards (which finds where a match ends) and backwards
/// (where it begins).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Small {
    Never,
    /// It asks about words (`\berror\b`): the crate gives up its automaton at the first letter that isn't ASCII.
    InAscii,
    Always,
}

pub fn small(pattern: &str, flags: (bool, bool, bool)) -> Small {
    let mut words = false;
    let plain = NFA::config().which_captures(WhichCaptures::None);
    let mut small = |config: Config, dfa: dense::Config| compiled(pattern, flags, config).is_some_and(|nfa| {
        words |= nfa.look_set_any().contains_word_unicode();
        let dfa = dfa.unicode_word_boundary(true).dfa_size_limit(Some(SMALL)).determinize_size_limit(Some(4 * SMALL));
        nfa.memory_usage() <= SMALL && dense::Builder::new().configure(dfa).build_from_nfa(&nfa).is_ok()
    });
    let both = small(plain.clone(), dense::Config::new().start_kind(StartKind::Unanchored))
        && small(plain.reverse(true), dense::Config::new().start_kind(StartKind::Anchored).match_kind(MatchKind::All));
    match (both, words) {
        (false, _) => Small::Never,
        (true, true) => Small::InAscii,
        (true, false) => Small::Always,
    }
}

/// A place in the text that a group began or ended at, or none.
pub const NOWHERE: usize = usize::MAX;

/// The states that are reached, those of the better match first; of each the places of its groups.
struct Threads {
    order: Vec<StateID>,
    /// Where in `order` a state is, if it is there.
    place: Vec<usize>,
    slots: Vec<usize>,
}

enum Way {
    Go(StateID),
    /// A slot as it was, on the way back.
    Was(usize, usize),
}

impl Threads {
    fn new(states: usize, slots: usize) -> Threads {
        Threads { order: Vec::with_capacity(states), place: vec![0; states], slots: vec![NOWHERE; states * slots] }
    }

    /// False if it was there.
    fn add(&mut self, s: StateID) -> bool {
        let there = self.order.get(self.place[s.as_usize()]) == Some(&s);
        if !there {
            self.place[s.as_usize()] = self.order.len();
            self.order.push(s);
        }
        !there
    }
}

impl Pike {
    pub fn new(pattern: &str, fold: bool, dot: bool, multi: bool) -> Result<Pike> {
        let nfa = compiled(pattern, (fold, dot, multi), NFA::config());
        nfa.map(|nfa| Pike { nfa }).ok_or_else(|| Error::new(3698, "Overflow in the regular expression backtrack stack."))
    }

    /// The slots of all groups: where each begins and ends, the whole match's first.
    pub fn slots(&self) -> usize {
        self.nfa.group_info().slot_len()
    }

    /// The first match from `at` on, with its first `slots` slots. Without any it ends where one is sure.
    pub fn find(&self, s: &str, at: usize, slots: usize, work: &mut Work) -> Result<Option<Vec<usize>>> {
        let (b, states) = (s.as_bytes(), self.nfa.states().len());
        let _held = work.take(2 * states * (size_of::<StateID>() + size_of::<usize>() * (1 + slots)))?;
        let (mut now, mut then) = (Threads::new(states, slots), Threads::new(states, slots));
        let (mut own, mut ways) = (vec![NOWHERE; slots], Vec::new());
        let mut found = None;
        for pos in at..=b.len() {
            if found.is_none() {
                if s.is_char_boundary(pos) {
                    own.fill(NOWHERE);
                    self.follow(self.nfa.start_anchored(), b, pos, &mut now, &mut own, &mut ways);
                }
            } else if now.order.is_empty() {
                break;
            }
            for n in 0..now.order.len() {
                let state = now.order[n];
                let next = match self.nfa.state(state) {
                    State::ByteRange { trans } => b.get(pos).filter(|x| trans.matches_byte(**x)).map(|_| trans.next),
                    State::Sparse(t) => b.get(pos).and_then(|x| t.matches_byte(*x)),
                    State::Dense(t) => b.get(pos).and_then(|x| t.matches_byte(*x)),
                    State::Match { .. } => {
                        let first = state.as_usize() * slots;
                        found = Some(now.slots[first..first + slots].to_vec());
                        if slots == 0 {
                            return Ok(found);
                        }
                        // Those after it would be worse ones.
                        break;
                    }
                    State::Look { .. } | State::Union { .. } | State::BinaryUnion { .. } | State::Capture { .. } | State::Fail => None,
                };
                if let Some(next) = next {
                    let first = state.as_usize() * slots;
                    own.copy_from_slice(&now.slots[first..first + slots]);
                    self.follow(next, b, pos + 1, &mut then, &mut own, &mut ways);
                }
            }
            work.step((1 + now.order.len()) * (1 + slots / 4))?;
            std::mem::swap(&mut now, &mut then);
            then.order.clear();
        }
        Ok(found)
    }

    /// All states reached from one without a byte, the better way first.
    fn follow(&self, from: StateID, b: &[u8], pos: usize, into: &mut Threads, own: &mut [usize], ways: &mut Vec<Way>) {
        ways.push(Way::Go(from));
        while let Some(way) = ways.pop() {
            let mut at = match way {
                Way::Was(slot, place) => {
                    own[slot] = place;
                    continue;
                }
                Way::Go(s) => s,
            };
            while into.add(at) {
                at = match self.nfa.state(at) {
                    State::Look { look, next } if self.nfa.look_matcher().matches(*look, b, pos) => *next,
                    State::Union { alternates } => match alternates.split_first() {
                        Some((first, rest)) => {
                            ways.extend(rest.iter().rev().map(|s| Way::Go(*s)));
                            *first
                        }
                        None => break,
                    },
                    State::BinaryUnion { alt1, alt2 } => {
                        ways.push(Way::Go(*alt2));
                        *alt1
                    }
                    State::Capture { next, slot, .. } => {
                        if let Some(place) = own.get_mut(slot.as_usize()) {
                            ways.push(Way::Was(slot.as_usize(), std::mem::replace(place, pos)));
                        }
                        *next
                    }
                    State::ByteRange { .. } | State::Sparse(_) | State::Dense(_) | State::Match { .. } => {
                        let first = at.as_usize() * own.len();
                        into.slots[first..first + own.len()].copy_from_slice(own);
                        break;
                    }
                    State::Look { .. } | State::Fail => break,
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_can_grow_isnt_small() {
        let small = |p: &str| small(p, (true, false, false));
        for p in ["error", "error|warning|fatal", "timeout after [0-9]+ ms", "^.*disk.*full", "[a-z]+@[a-z]+[.]com"] {
            assert_eq!(small(p), Small::Always, "{p}");
        }
        assert_eq!(small(r"\berror\b"), Small::InAscii);
        // Forwards, backwards, and a class of all letters.
        for p in ["a[ab]{14}c", "c[ab]{14}a[ab]*", r"\w{30}"] {
            assert_eq!(small(p), Small::Never, "{p}");
        }
    }

    /// Against the crate itself, over texts of the patterns' own letters.
    #[test]
    fn it_finds_what_the_crate_finds() {
        let patterns = [
            "a", "a*", "a*?b", "(a|ab)(c|bcd)?", "(?:a?){5}a{3}", "^a|b$", r"\bab\b", r"(\w+)\s(\w*)", r"\W", "(a)|(b)|(é+)", "[^a]*b", "(a*)*b", "((a|b)*c)?", "a{2,4}?", "", "|a", r"\Bb", "(?i)É|x",
            ".", "(b?a)+?c", r"(?:\w\W?){3}", "(a(b)?)+",
        ];
        let mut seed = 5u64;
        let mut dice = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let mut hits = 0;
        for p in patterns {
            for (fold, dot, multi) in [(false, false, false), (true, false, true), (false, true, true)] {
                let syntax = syntax::Config::new().case_insensitive(fold).dot_matches_new_line(dot).multi_line(multi);
                let theirs = regex_automata::meta::Regex::builder().syntax(syntax).build(p).unwrap();
                let ours = Pike::new(p, fold, dot, multi).unwrap();
                for _ in 0..150 {
                    let s: String = (0..dice(14)).map(|_| ['a', 'b', 'c', 'é', ' ', '\n', 'A', 'd'][dice(8)]).collect();
                    let at = s.char_indices().map(|c| c.0).nth(dice(4)).unwrap_or(0);
                    let work = &mut Work::default();
                    let mut c = theirs.create_captures();
                    theirs.captures(regex_automata::Input::new(&s).range(at..), &mut c);
                    let wanted: Option<Vec<usize>> = c.is_match().then(|| c.iter().flat_map(|g| g.map_or([NOWHERE; 2], |g| [g.start, g.end])).collect());
                    let groups = ours.find(&s, at, ours.slots(), work).unwrap();
                    assert_eq!(groups, wanted, "{p:?} in {s:?} from {at}");
                    assert_eq!(ours.find(&s, at, 2, work).unwrap(), wanted.as_ref().map(|w| w[..2].to_vec()), "{p:?} in {s:?} from {at}");
                    assert_eq!(ours.find(&s, at, 0, work).unwrap().is_some(), wanted.is_some(), "{p:?} in {s:?} from {at}");
                    hits += wanted.is_some() as usize;
                }
            }
        }
        assert!(hits > 3000, "{hits} matched");
    }
}
