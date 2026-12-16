//! The name patterns of an Elasticsearch role: its index names and its field security's fields,
//! read as Elasticsearch reads them (`Automatons`, `StringMatcher`; behaviour observed on 9.5.5,
//! `tests/fixtures/security/name_patterns.json`).
//!
//! - A pattern that starts with `/` is a Lucene regular expression between two slashes
//!   ([`search_codec::automaton::regexp`], every optional operator on: `&`, `~`, `#`, `@`,
//!   `<1-20>`), matched against the whole name. `^` and `$` are characters, there is no `(?i)`,
//!   `\x41` or `\p{L}`. One that doesn't end with `/`, or doesn't parse, matches nothing.
//! - Any other pattern is a wildcard: `*` is any run of characters, `?` any one character (a
//!   code point), and `\` takes the next character as written (a `\` at the end is itself).
//! - Names are compared as written: `A1` isn't `a1`. A role's names are never date math, lists
//!   or exclusions (`<logs-{now/d}>`, `a,b` and `-a` are characters).
//!
//! An index name that holds no `*` and no `?` is compared whole, its `\` a character
//! (`StringMatcher` keeps exact names in a set), so `a\1` names no index and `a\1*` names `a1`.
//! A field name is always the wildcard (`FieldPermissions` builds one automaton).
//!
//! An OpenSearch-flavor role's patterns aren't read here (`privileges::index_pattern_matches`).
//!
//! # Bounds
//!
//! A pattern is a tenant's: a role's, an API key's descriptors', a linked cluster's access
//! header's, the names `_has_privileges` is asked about. Elasticsearch 9.5.5 bounds little of
//! this and falls over where it doesn't (observed with a 1 GiB heap: a role whose regular
//! expression holds 10,000 alternatives or 5,000 nested groups ends the node with a
//! `StackOverflowError`, `/.{100000}/` with an `OutOfMemoryError`). Here every pattern is read
//! under these, and one past a bound **matches nothing**, wherever it comes from:
//!
//! | Bound | | From |
//! |---|---|---|
//! | [`MAX_PATTERN_BYTES`] | 32,766 bytes a pattern, checked before it is parsed, compiled or kept | Elasticsearch: a longer name or field pattern of a role is refused when the role is stored (its keyword field's term limit) |
//! | `WORK_LIMIT` | 10,000 | Elasticsearch: the work limit it determinizes a role's patterns under (`…would require more than 10000 effort`) |
//! | `regexp::MAX_NESTING` | 250 levels of nesting | roll's (Elasticsearch has none and overflows its stack) |
//! | `BUDGET` | 100,000 NFA states, 400,000 transitions and a 1 MiB table an automaton, each checked while it is built | roll's (Elasticsearch has none and runs out of heap) |
//! | `COVER_STEPS` | 2,000,000 steps one `_has_privileges` comparison of two patterns may take, out of the request's `privileges::REQUEST_PAIRS` | roll's |
//! | `MATCH_STEPS` | 4,194,304 steps one wildcard may take against one name (a name as long as an index's needs under 100,000) | roll's |
//!
//! A role or an API key with a pattern past the first or the third is refused when it is put
//! ([`too_long`], [`index_name_error`], [`field_is_valid`]), so none is stored.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};

use search_codec::automaton::{Automaton, Budget, Dfa, regexp};

/// The work limit Elasticsearch 9.5.5 determinizes a role's patterns under, as observed
/// (`/.*a.{10}/` is read, `/.*a.{15}/` and `*a????????????????????` are `too complex to
/// evaluate`: `would require more than 10000 effort`).
const WORK_LIMIT: u32 = 10_000;

/// The longest pattern read, in bytes. Elasticsearch 9.5.5 refuses a role whose index name or
/// field pattern is longer (`document_parsing_exception`: an immense term in `indices.names`,
/// longer than the max length 32766); an API key's descriptors have no limit there.
pub const MAX_PATTERN_BYTES: usize = 32_766;

/// What one pattern's automaton may take to build and hold, enforced while it is built
/// ([`Budget`]). Elasticsearch has no such bound (its roles are one tenant's): a pattern past
/// it matches nothing here. The NFA of any pattern of [`MAX_PATTERN_BYTES`] plain characters
/// fits (two states a character). The table is four bytes a state and a class of bytes the
/// pattern tells apart: a megabyte is a regular expression naming about a hundred indices one
/// by one (3,000 characters over forty distinct ones), or 30,000 repeats of one character. An
/// index name is at most 255 bytes, so a pattern that names indices by what they share needs
/// far less.
const BUDGET: Budget = Budget { states: 100_000, transitions: 400_000, table_bytes: 1 << 20 };

/// What the compiled regular expressions kept may hold, and how many: past either, the ones
/// used longest ago go.
const CACHE_BYTES: usize = 16 << 20;
const CACHE_ENTRIES: usize = 1024;

/// The steps one comparison of two patterns may take in [`covers`], out of the request's
/// budget (`privileges::REQUEST_PAIRS`).
const COVER_STEPS: u64 = 2_000_000;

/// The steps one wildcard may take against one name. A match costs the pattern's length plus,
/// at worst, the name's length squared: under 100,000 for a name as long as an index's (255
/// bytes) and the longest pattern, so only a name no index can have meets this.
const MATCH_STEPS: u64 = 1 << 22;

/// Whether `pattern` is longer than any pattern read ([`MAX_PATTERN_BYTES`]).
pub fn too_long(pattern: &str) -> bool {
    pattern.len() > MAX_PATTERN_BYTES
}

/// Why a pattern has no automaton.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Unreadable {
    /// Not a regular expression (no closing `/`, a syntax error, nested past the limit).
    Invalid,
    /// Past a bound: too long, or too much to build (Lucene's
    /// `TooComplexToDeterminizeException`, or roll's [`BUDGET`]). The words are the cause's.
    TooComplex(String),
}

/// The expression of a `/…/` pattern. `None`: the pattern doesn't end with a second `/`.
fn source(pattern: &str) -> Option<&str> {
    (pattern.len() > 1 && pattern.ends_with('/')).then(|| &pattern[1..pattern.len() - 1])
}

fn too_long_words(pattern: &str) -> Unreadable {
    Unreadable::TooComplex(format!("the pattern is {} bytes long, more than the {MAX_PATTERN_BYTES} a pattern may be", pattern.len()))
}

/// The automaton of the regular expression `pattern` (which starts with `/`), within the bounds.
fn compile(pattern: &str) -> Result<Dfa, Unreadable> {
    if too_long(pattern) {
        return Err(too_long_words(pattern));
    }
    let source = source(pattern).ok_or(Unreadable::Invalid)?;
    regexp::compile_within(source, regexp::ALL, false, WORK_LIMIT, &BUDGET).map_err(|e| match e {
        regexp::RegexpError::Syntax(_) => Unreadable::Invalid,
        regexp::RegexpError::TooComplex(t) => Unreadable::TooComplex(t.to_string()),
    })
}

/// One kept regular expression: compiled once, by whoever asks first, while the others wait.
struct Slot {
    /// The automaton, once it is compiled. Set under the cache's lock, in the same hold that
    /// counts it ([`Cache::keep`]): an entry of the cache never holds bytes the cache hasn't
    /// counted.
    dfa: OnceLock<Option<Dfa>>,
    /// Held by whoever compiles it: the others wait here rather than compile it too. Taken
    /// before the cache's lock, never under it.
    compiling: parking_lot::Mutex<()>,
    /// The tick it was last asked for.
    used: AtomicU64,
    /// What the cache counts for it (its key, and its automaton once that is compiled):
    /// written under the cache's lock, and what leaves the count when the entry goes.
    counted: AtomicUsize,
}

impl Slot {
    /// The automaton; `None`: the pattern matches nothing (not a regular expression, or past
    /// the bounds), or isn't compiled yet.
    fn dfa(&self) -> Option<&Dfa> {
        self.dfa.get().and_then(Option::as_ref)
    }
}

/// The most one entry holds: its key, and the automaton of the largest table with a byte a
/// state for each of `accept` and `always` (a state is four bytes of table at least). Less
/// than the cache may hold, so dropping every other entry always brings it within its bounds:
/// that is what lets [`Cache::evict`] keep them whatever it is asked to keep.
const MAX_ENTRY_BYTES: usize = MAX_PATTERN_BYTES + 64 + BUDGET.table_bytes + BUDGET.table_bytes / 2;
const _: () = assert!(MAX_ENTRY_BYTES <= CACHE_BYTES);

/// The kept regular expressions. **Whenever its lock isn't held**, it holds at most
/// [`CACHE_ENTRIES`] entries and [`CACHE_BYTES`] bytes, and `bytes` is exactly what its
/// entries hold: every change (an entry added, an automaton set) is made, counted and evicted
/// for in one hold of the lock, and nothing changes what an entry holds outside it.
#[derive(Default)]
struct Cache {
    map: HashMap<String, Arc<Slot>>,
    bytes: usize,
}

impl Cache {
    /// Counts `bytes` more for `slot`, an entry of the map.
    fn count(&mut self, slot: &Slot, bytes: usize) {
        slot.counted.fetch_add(bytes, Ordering::Relaxed);
        self.bytes += bytes;
    }

    /// Drops the entries used longest ago until the cache is within its bounds; never `keep`,
    /// which fits on its own ([`MAX_ENTRY_BYTES`]).
    fn evict(&mut self, keep: &Arc<Slot>) {
        while self.map.len() > CACHE_ENTRIES || self.bytes > CACHE_BYTES {
            let oldest = self.map.iter().filter(|(_, s)| !Arc::ptr_eq(s, keep)).min_by_key(|(_, s)| s.used.load(Ordering::Relaxed)).map(|(k, _)| k.clone());
            let Some(key) = oldest else { return };
            if let Some(slot) = self.map.remove(&key) {
                self.bytes -= slot.counted.load(Ordering::Relaxed);
            }
        }
    }

    /// The entry of `pattern`, added (asked for at `tick`) if it has none. The entry it makes
    /// one too many is dropped before the lock is let go.
    fn entry(&mut self, pattern: &str, tick: u64) -> Arc<Slot> {
        if let Some(slot) = self.map.get(pattern) {
            return slot.clone();
        }
        let slot = Arc::new(Slot { dfa: OnceLock::new(), compiling: parking_lot::Mutex::new(()), used: AtomicU64::new(tick), counted: AtomicUsize::new(0) });
        self.count(&slot, pattern.len() + 64);
        self.map.insert(pattern.to_string(), slot.clone());
        self.evict(&slot);
        slot
    }

    /// Gives `slot` its automaton and, while it is still the entry of `pattern` (it may have
    /// been dropped while it compiled), counts it and makes room for it.
    fn keep(&mut self, pattern: &str, slot: &Arc<Slot>, dfa: Option<Dfa>) {
        let bytes = dfa.as_ref().map_or(0, Dfa::heap_bytes);
        if slot.dfa.set(dfa).is_ok() && self.map.get(pattern).is_some_and(|kept| Arc::ptr_eq(kept, slot)) {
            self.count(slot, bytes);
            self.evict(slot);
        }
    }
}

static CACHE: LazyLock<parking_lot::RwLock<Cache>> = LazyLock::new(Default::default);
static TICK: AtomicU64 = AtomicU64::new(0);

/// The kept automaton of a role's regular expression `pattern` (which starts with `/` and is
/// no longer than [`MAX_PATTERN_BYTES`]). Compiled once: a second asker of a pattern being
/// compiled waits for it rather than compile it too. The compile runs outside the cache's
/// lock; its result enters the cache under it ([`Cache::keep`]).
fn regexp_of(pattern: &str) -> Arc<Slot> {
    let tick = TICK.fetch_add(1, Ordering::Relaxed);
    let kept = CACHE.read().map.get(pattern).cloned();
    let slot = kept.unwrap_or_else(|| CACHE.write().entry(pattern, tick));
    slot.used.fetch_max(tick, Ordering::Relaxed);
    if slot.dfa.get().is_none() {
        let _compiling = slot.compiling.lock();
        // Unless whoever held it compiled it meanwhile.
        if slot.dfa.get().is_none() {
            #[cfg(test)]
            tests::note_compile(pattern);
            let dfa = compile(pattern).ok();
            CACHE.write().keep(pattern, &slot, dfa);
        }
    }
    slot
}

fn regexp_matches(pattern: &str, name: &str) -> bool {
    regexp_of(pattern).dfa().is_some_and(|d| d.matches(name.as_bytes()))
}

enum Tok {
    Many,
    One,
    Lit(char),
}

/// The wildcard token at byte `at` of `pattern` and where the next one starts.
fn token(pattern: &str, at: usize) -> Option<(Tok, usize)> {
    let mut chars = pattern[at..].chars();
    let c = chars.next()?;
    let mut next = at + c.len_utf8();
    let tok = match c {
        '*' => Tok::Many,
        '?' => Tok::One,
        '\\' => match chars.next() {
            Some(escaped) => {
                next += escaped.len_utf8();
                Tok::Lit(escaped)
            }
            None => Tok::Lit('\\'),
        },
        c => Tok::Lit(c),
    };
    Some((tok, next))
}

/// Elasticsearch's wildcard (`Automatons.wildcard`) against the whole of `name`: `*` any run of
/// characters, `?` any one, `\` the next character as written. Nothing is allocated, and the
/// match backtracks to the last `*` only: at most the pattern's length plus the name's squared,
/// and never more than [`MATCH_STEPS`] (past them: no match).
pub fn wildcard(pattern: &str, name: &str) -> bool {
    let mut steps = MATCH_STEPS;
    wildcard_within(pattern, name, &mut steps).unwrap_or(false)
}

/// [`wildcard`] with `steps` to spend, one a token it reads: `None` once they are spent. What
/// it spent is taken from `steps`.
fn wildcard_within(pattern: &str, name: &str, steps: &mut u64) -> Option<bool> {
    let (mut pi, mut ni) = (0, 0);
    // Where the pattern resumes after the last `*`, and how much of the name that `*` took.
    let mut back: Option<(usize, usize)> = None;
    loop {
        *steps = steps.checked_sub(1)?;
        let c = name[ni..].chars().next();
        match (token(pattern, pi), c) {
            (Some((Tok::Many, next)), _) => {
                back = Some((next, ni));
                pi = next;
            }
            (Some((Tok::One, next)), Some(c)) => {
                pi = next;
                ni += c.len_utf8();
            }
            (Some((Tok::Lit(l), next)), Some(c)) if l == c => {
                pi = next;
                ni += c.len_utf8();
            }
            (None, None) => return Some(true),
            _ => {
                // The last `*` takes one character more, while the name has one.
                let Some((bp, bn)) = back else { return Some(false) };
                let Some(taken) = name[bn..].chars().next() else { return Some(false) };
                back = Some((bp, bn + taken.len_utf8()));
                pi = bp;
                ni = bn + taken.len_utf8();
            }
        }
    }
}

fn is_wildcard(pattern: &str) -> bool {
    pattern.contains(['*', '?'])
}

/// Whether a role's index name `pattern` names `name` (an index, an alias, a data stream).
pub fn index_name(pattern: &str, name: &str) -> bool {
    if too_long(pattern) {
        return false;
    }
    if pattern.starts_with('/') {
        return regexp_matches(pattern, name);
    }
    if is_wildcard(pattern) { wildcard(pattern, name) } else { pattern == name }
}

/// Whether a field security `pattern` names the field at `path`.
pub fn field(pattern: &str, path: &str) -> bool {
    if too_long(pattern) {
        return false;
    }
    if pattern.starts_with('/') { regexp_matches(pattern, path) } else { wildcard(pattern, path) }
}

/// Whether a field security pattern can be read: Elasticsearch refuses a role with one that
/// can't (`unable to compute field permissions`), so one stored anyway must hide, never show.
/// A pattern past the bounds can't be read.
pub fn field_is_valid(pattern: &str) -> bool {
    !too_long(pattern) && (!pattern.starts_with('/') || regexp_of(pattern).dfa().is_some())
}

/// Whether a field pattern could name a path that starts with `prefix`. `true` when in doubt
/// (it only saves a walk): for a regular expression, and for a wildcard past its literal start.
pub fn field_may_match_under(pattern: &str, prefix: &str) -> bool {
    if pattern.starts_with('/') {
        return true;
    }
    let lit = pattern.split(['*', '?', '\\']).next().unwrap_or_default();
    if lit.len() < pattern.len() { lit.starts_with(prefix) || prefix.starts_with(lit) } else { pattern.starts_with(prefix) }
}

/// Why Elasticsearch refuses `name` among a role's index names (`RoleDescriptorRequestValidator`,
/// as observed: one error a name), if it does. A regular expression is only parsed here, as
/// there: one that parses and can't be built (`<name>`, or past the work limit) is stored and
/// matches nothing. One nested past `regexp::MAX_NESTING` doesn't parse. A name that is
/// [`too_long`] is the caller's to refuse (it isn't parsed, and Elasticsearch refuses it later,
/// with other words).
pub fn index_name_error(name: &str) -> Option<String> {
    if name.contains("::") {
        return Some(format!("selectors [::] are not allowed in the index name expression [{name}]"));
    }
    if name.starts_with('/') {
        let parses = too_long(name) || source(name).is_some_and(|s| regexp::parse(s, regexp::ALL, false).is_ok());
        return (!parses).then(|| format!("invalid regular expression pattern [{name}]"));
    }
    name.contains(',').then(|| format!("commas [,] are not allowed in the index name expression [{name}]"))
}

/// The automaton of a pattern as `Automatons.pattern` builds it: a regular expression, or the
/// wildcard (an exact name too: this is what `_has_privileges` compares, where `a\1` is `a1`),
/// within the bounds. Not kept: it is the request's to pay for.
fn automaton(pattern: &str) -> Result<Dfa, Unreadable> {
    if pattern.starts_with('/') {
        return compile(pattern);
    }
    if too_long(pattern) {
        return Err(too_long_words(pattern));
    }
    Dfa::wildcard_within(pattern, false, WORK_LIMIT, &BUDGET).map_err(|t| Unreadable::TooComplex(t.to_string()))
}

/// A name asked about and its automaton, or why it has none.
type Asked = (String, Result<Arc<Dfa>, Unreadable>);

thread_local! {
    /// The name `_has_privileges` asked about last on this thread and its automaton: a request
    /// asks about one name once a privilege and once an entry of every role, in a row.
    /// [`forget_asked`] drops it when the request is answered.
    static ASKED: RefCell<Option<Asked>> = const { RefCell::new(None) };
}

fn asked_automaton(asked: &str) -> Result<Arc<Dfa>, Unreadable> {
    ASKED.with_borrow_mut(|memo| match memo {
        Some((name, automaton)) if name == asked => automaton.clone(),
        _ => {
            let automaton = automaton(asked).map(Arc::new);
            *memo = Some((asked.to_string(), automaton.clone()));
            automaton
        }
    })
}

/// Drops what [`covers`] kept for the request this thread answered (`privileges::within_budget`).
pub fn forget_asked() {
    ASKED.with_borrow_mut(|memo| *memo = None);
}

/// Whether `asked` holds a pattern character: it stands for a set of names, compared as an
/// automaton. Any other is one name, matched as written.
fn is_pattern(asked: &str) -> bool {
    asked.starts_with('/') || asked.contains(['*', '?', '\\'])
}

/// Why `_has_privileges` can't be answered about the name `asked`: it is longer than a pattern
/// may be, or a pattern whose automaton is past the bounds. Elasticsearch's words for the
/// second (400 `the provided index pattern [/.*a.{17}/] is too complex to be evaluated`, its
/// cause a `too_complex_to_determinize_exception`); it has no limit on the first. `(the
/// reason, its cause)`.
pub fn asked_error(asked: &str) -> Option<(String, String)> {
    let cause = match (too_long(asked), is_pattern(asked)) {
        (true, _) => too_long_words(asked),
        (false, true) => asked_automaton(asked).err()?,
        (false, false) => return None,
    };
    let Unreadable::TooComplex(cause) = cause else { return None };
    // A pattern's first characters name it: it may be megabytes.
    let shown: String = asked.chars().take(80).collect();
    let more = if shown.len() < asked.len() { "..." } else { "" };
    Some((format!("the provided index pattern [{shown}{more}] is too complex to be evaluated"), cause))
}

/// Whether every name `asked` stands for is named by one of `held` (`_has_privileges` asked
/// about an index name: Elasticsearch asks whether the asked pattern's automaton is a subset of
/// the entry's, `Automatons.subsetOf`). An `asked` that names nothing (the empty name, a regular
/// expression of no string) isn't held, and neither is one past the bounds ([`asked_error`]
/// says so first). No product automaton is built: the answer is searched for
/// (`Dfa::within_union`) with the steps the request has left (`privileges::allowance`), at most
/// [`COVER_STEPS`] a comparison, and a comparison that runs out of them refuses the request
/// (`privileges::spent`) rather than answer by a guess.
pub fn covers(held: &[&str], asked: &str) -> bool {
    if asked.is_empty() || too_long(asked) {
        return false;
    }
    let allowance = super::privileges::allowance(COVER_STEPS);
    let mut steps = allowance;
    let answer = if is_pattern(asked) { covers_pattern(held, asked, &mut steps) } else { covers_name(held, asked, &mut steps) };
    super::privileges::spent(allowance - steps, answer.is_none());
    answer.unwrap_or(false)
}

/// [`covers`] for one name asked as written: no automaton of it to build.
fn covers_name(held: &[&str], name: &str, steps: &mut u64) -> Option<bool> {
    for h in held.iter().filter(|h| !too_long(h)) {
        let named = if h.starts_with('/') {
            *steps = steps.checked_sub(name.len() as u64)?;
            regexp_matches(h, name)
        } else {
            wildcard_within(h, name, steps)?
        };
        if named {
            return Some(true);
        }
    }
    Some(false)
}

/// [`covers`] for a pattern asked: its automaton against the entries'.
fn covers_pattern(held: &[&str], asked: &str, steps: &mut u64) -> Option<bool> {
    let Ok(asked) = asked_automaton(asked) else { return Some(false) };
    if asked.is_empty_language() {
        return Some(false);
    }
    // The entries' automata: a kept one for a regular expression, a wildcard's built for the
    // comparison and paid for by its size. One that can't be read names nothing.
    let mut kept: Vec<Arc<Slot>> = Vec::new();
    let mut built: Vec<Dfa> = Vec::new();
    for h in held.iter().filter(|h| !too_long(h)) {
        if h.starts_with('/') {
            kept.push(regexp_of(h));
        } else {
            *steps = steps.checked_sub(h.len() as u64 + 1)?;
            if let Ok(d) = automaton(h) {
                *steps = steps.checked_sub((d.heap_bytes() / 4) as u64)?;
                built.push(d);
            }
        }
    }
    let others: Vec<&Dfa> = kept.iter().filter_map(|s| s.dfa()).chain(&built).collect();
    asked.within_union(&others, steps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::{Value, parse};

    fn strs(v: Option<&Value>) -> Vec<String> {
        v.and_then(Value::as_array).into_iter().flatten().map(Value::to_es_string).collect()
    }

    fn fixture() -> Value {
        parse(include_bytes!("../../../tests/fixtures/security/name_patterns.json")).unwrap().unwrap()
    }

    /// Every role index name pattern the fixture holds reaches exactly the names Elasticsearch
    /// 9.5.5 let its user count (`GET /<name>/_count`, indices and aliases), and a role put with
    /// it is refused when Elasticsearch refused it, with its words.
    #[test]
    fn index_names_reach_what_elasticsearch_reaches() {
        let f = fixture();
        let names = strs(f.get("names"));
        let rows = f.get("index_names").and_then(Value::as_array).unwrap();
        assert!(rows.len() > 150 && names.len() > 30);
        for row in rows {
            let pattern = row.get("pattern").and_then(Value::as_str).unwrap();
            match row.get("error").and_then(Value::as_str) {
                Some(error) => assert_eq!(index_name_error(pattern).map(|e| format!("Validation Failed: 1: {e};")).as_deref(), Some(error), "{pattern:?}"),
                None => {
                    assert_eq!(index_name_error(pattern), None, "{pattern:?} is a role's name on Elasticsearch");
                    let granted = strs(row.get("granted"));
                    let got: Vec<String> = names.iter().filter(|n| index_name(pattern, n)).cloned().collect();
                    assert_eq!(got, granted, "{pattern:?}");
                }
            }
        }
    }

    /// `_has_privileges` about an index name, as Elasticsearch answered for a role of `held`.
    #[test]
    fn asked_names_are_held_as_on_elasticsearch() {
        let f = fixture();
        let rows = f.get("has_privileges").and_then(Value::as_array).unwrap();
        assert!(rows.len() >= 12);
        for row in rows {
            let held = strs(row.get("held"));
            let held: Vec<&str> = held.iter().map(String::as_str).collect();
            for (asked, has) in row.get("has").and_then(Value::as_object).unwrap() {
                assert_eq!(covers(&held, asked), has.as_bool().unwrap(), "{held:?} asked {asked:?}");
            }
        }
    }

    /// A field security's `grant` and `except` show exactly the fields Elasticsearch showed of
    /// one document, and a pattern it refused can't be read here either.
    #[test]
    fn field_patterns_show_what_elasticsearch_shows() {
        let f = fixture();
        let fields = strs(f.get("fields"));
        let rows = f.get("field_security").and_then(Value::as_array).unwrap();
        assert!(rows.len() > 30);
        for row in rows {
            let (grant, except) = (strs(row.get("grant")), strs(row.get("except")));
            if row.get("error").is_some_and(|e| e.as_str().is_some_and(|e| e.contains("unable to compute field permissions"))) {
                assert!(!grant.iter().chain(&except).all(|p| field_is_valid(p)), "{grant:?} except {except:?} is refused on Elasticsearch");
                continue;
            }
            // Refused for another reason (an exception that isn't a subset of the grant).
            if row.get("error").is_some() {
                continue;
            }
            assert!(grant.iter().chain(&except).all(|p| field_is_valid(p)), "{grant:?} except {except:?}");
            let mut sees = strs(row.get("sees"));
            sees.sort();
            let mut got: Vec<String> = fields.iter().filter(|p| grant.iter().any(|g| field(g, p)) && !except.iter().any(|e| field(e, p))).cloned().collect();
            got.sort();
            assert_eq!(got, sees, "{grant:?} except {except:?}");
        }
    }

    #[test]
    fn wildcards() {
        for (p, n, want) in [
            ("", "", true),
            ("", "a", false),
            ("*", "", true),
            ("?", "", false),
            ("a*b*c", "aXbYbZc", true),
            ("a*b*c", "aXbYbZ", false),
            ("*a", "ba", true),
            ("*a", "ab", false),
            ("a?", "aé", true),
            ("a?", "a😀", true),
            ("a??", "a😀", false),
            ("a\\*", "a*", true),
            ("a\\*", "ab", false),
            ("a\\", "a\\", true),
            ("*\\", "x\\", true),
            ("**?**", "x", true),
            ("**?**", "", false),
        ] {
            assert_eq!(wildcard(p, n), want, "{p:?} {n:?}");
        }
        // Linear in the stars: no blow-up on a name that almost matches.
        let (p, n) = ("*a".repeat(40) + "b", "a".repeat(4000));
        assert!(!wildcard(&p, &n));
    }

    /// Where a pattern could still match under an object: never `false` for a path it matches.
    #[test]
    fn prefixes_a_field_pattern_may_match_under() {
        for (p, prefix, want) in [("o.s1", "o.", true), ("o.s1", "p.", false), ("o.*", "o.", true), ("o?s1", "o.", true), ("?.s1", "o.", true), ("/o\\..*/", "p.", true), ("a\\.b", "a.", true), ("ab*", "o.", false), ("*", "o.", true)] {
            assert_eq!(field_may_match_under(p, prefix), want, "{p:?} under {prefix:?}");
        }
    }

    static COMPILES: LazyLock<parking_lot::Mutex<HashMap<String, usize>>> = LazyLock::new(Default::default);

    /// Counts a compile of a kept pattern ([`regexp_of`]).
    pub(super) fn note_compile(pattern: &str) {
        *COMPILES.lock().entry(pattern.to_string()).or_default() += 1;
    }

    fn compiles(pattern: &str) -> usize {
        COMPILES.lock().get(pattern).copied().unwrap_or(0)
    }

    /// Runs `f` on a thread with the stack rolld's workers have (tokio's 2 MiB): a pattern
    /// that overflowed it aborted the process, which no test harness catches, so this passing
    /// is the proof.
    fn on_a_worker_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        std::thread::Builder::new().stack_size(2 << 20).spawn(f).unwrap().join().unwrap()
    }

    /// The kept automata are within their bounds whenever the cache is looked at, whatever is
    /// asked and whoever else is asking (every other test of this binary shares the cache, and
    /// eight threads here add to it while it is looked at): the ones used longest ago go, one
    /// at a time, and a pattern still in use is never compiled twice. What the cache counts is
    /// exactly what its entries hold. Sixteen askers of one cold pattern compile it once.
    #[test]
    fn kept_regular_expressions_are_bounded() {
        let busy = "/busy-(a|b){1,40}c.*/";
        assert!(index_name(busy, "busy-abc1"));
        for i in 0..(2 * CACHE_ENTRIES) {
            assert!(index_name(&format!("/n{i}.*/"), &format!("n{i}x")));
            if i % 100 == 0 {
                assert!(index_name(busy, "busy-bac"));
            }
            within_bounds();
        }
        let others: Vec<_> = (0..8)
            .map(|t| {
                std::thread::spawn(move || {
                    for i in 0..400 {
                        assert!(index_name(&format!("/t{t}-{i}(a{{200}}|b)*/"), &format!("t{t}-{i}b")));
                    }
                })
            })
            .collect();
        while !others.iter().all(|t| t.is_finished()) {
            within_bounds();
        }
        others.into_iter().for_each(|t| t.join().unwrap());
        within_bounds();
        assert_eq!(compiles(busy), 1, "a pattern in use was dropped for patterns asked once");
        assert!(compiles("/n0.*/") == 1 && !CACHE.read().map.contains_key("/n0.*/"));
        let cold = "/cold-(a{300}|b{300})*c/";
        let askers: Vec<_> = (0..16).map(|_| std::thread::spawn(move || index_name(cold, "cold-c"))).collect();
        assert!(askers.into_iter().all(|t| t.join().unwrap()));
        assert_eq!(compiles(cold), 1);
        within_bounds();
        assert!(CACHE.read().map.get(cold).is_some_and(|s| s.counted.load(Ordering::Relaxed) > cold.len() + 64));
    }

    /// The cache as anyone finds it: within its bounds, and counting exactly what its entries
    /// hold.
    fn within_bounds() {
        let c = CACHE.read();
        assert!(c.map.len() <= CACHE_ENTRIES && c.bytes <= CACHE_BYTES, "{} entries, {} bytes", c.map.len(), c.bytes);
        let held: usize = c.map.iter().map(|(k, s)| k.len() + 64 + s.dfa().map_or(0, Dfa::heap_bytes)).sum();
        let counted: usize = c.map.values().map(|s| s.counted.load(Ordering::Relaxed)).sum();
        assert_eq!((c.bytes, c.bytes), (held, counted), "the bytes counted, against those held and those of the entries");
    }

    /// A pattern past a bound is refused when a role or a key is put, and one stored anyway
    /// (before the bounds, or sent in a linked cluster's access header) names nothing, on the
    /// stack a worker has. Each of these aborted the node, or took seconds and gigabytes.
    #[test]
    fn a_pattern_past_a_bound_names_nothing_and_never_aborts() {
        on_a_worker_stack(|| {
            let nested = format!("/{}a{}/", "(".repeat(5_000), ")".repeat(5_000));
            let complements = format!("/{}a/", "~".repeat(20_000));
            let stacked = format!("/a{}/", "?".repeat(20_000));
            let long_regexp = format!("/{}/", "a".repeat(100_000));
            let long_wildcard = format!("{}*", "a".repeat(100_000));
            let long_name = "a".repeat(100_000);
            let heavy = ["/.{190000}/", "/.*a.{15}/", "/(a{600})*&(a{601})*/", "/~(a{50000})/", "/a{60000}/"];
            let (out, cpu) = search_test_support::cpu_time(move || {
                // Refused at put, in Elasticsearch's words for what it refuses.
                for p in [&nested, &complements, &stacked] {
                    assert_eq!(index_name_error(p), Some(format!("invalid regular expression pattern [{p}]")));
                    assert!(!field_is_valid(p));
                }
                for p in [&long_regexp, &long_wildcard, &long_name] {
                    assert!(too_long(p) && index_name_error(p).is_none() && !field_is_valid(p));
                }
                assert!(!too_long(&"a".repeat(MAX_PATTERN_BYTES)) && too_long(&"a".repeat(MAX_PATTERN_BYTES + 1)));
                // Stored anyway: a role read as it is kept (`Permission::of_descriptor`), asked
                // about names and by `_has_privileges`.
                let mut names: Vec<&str> = vec![nested.as_str(), complements.as_str(), stacked.as_str(), long_regexp.as_str(), long_wildcard.as_str(), long_name.as_str()];
                names.extend(heavy);
                for name in names {
                    let role = crate::obj! { "indices" => crate::arr![crate::obj! {
                        "names" => crate::arr![name],
                        "privileges" => crate::arr!["read"],
                        "field_security" => crate::obj! { "grant" => crate::arr!["*"], "except" => crate::arr![name] },
                    }] };
                    let p = super::super::privileges::Permission::of_descriptor(&role);
                    for index in ["a", "aa", "", &"a".repeat(300), &long_name] {
                        assert!(!p.allows_index("indices:data/read/search", index, false), "{} bytes of pattern name {index:.20}", name.len());
                        assert!(!index_name(name, index) && !field(name, index));
                    }
                    for asked in ["a", "a*", "/a.*/", name] {
                        assert!(!p.has_index_privilege("read", asked), "{} bytes of pattern hold {asked:.20}", name.len());
                    }
                }
                // At the bounds, a pattern is read: the longest one, and one as nested as may be.
                let longest = format!("/{}/", "a".repeat(MAX_PATTERN_BYTES - 2));
                assert!(index_name(&longest, &"a".repeat(MAX_PATTERN_BYTES - 2)) && !index_name(&longest, "a"));
                let deepest = format!("/{}logs-.*{}/", "(".repeat(regexp::MAX_NESTING), ")".repeat(regexp::MAX_NESTING));
                assert!(index_name(&deepest, "logs-1") && index_name_error(&deepest).is_none());
                let alternatives = format!("/{}/", (0..5_000).map(|i| format!("n{i}")).collect::<Vec<_>>().join("|"));
                assert!(index_name(&alternatives, "n4999") && !index_name(&alternatives, "n5000"));
                // A name no index can have, against a pattern that would compare it for hours.
                let tail = format!("*{}b", "a".repeat(30_000));
                assert!(!wildcard(&tail, &"a".repeat(3_000_000)));
            });
            let () = out;
            assert!(cpu.as_secs() < 60, "{cpu:?} of CPU");
        });
    }

    /// `_has_privileges` compares two patterns without building their product, within the
    /// steps its request has: an answer is never a guess, and a pattern it can't compare is
    /// named as Elasticsearch names it.
    #[test]
    fn a_comparison_of_patterns_is_bounded() {
        use super::super::privileges::{REQUEST_PAIRS, within_budget};
        on_a_worker_stack(|| {
            let ((), cpu) = search_test_support::cpu_time(|| {
                // The products that were built whole (25 million states, 48 million).
                assert_eq!(within_budget(REQUEST_PAIRS, || covers(&["/(a{5001})*/"], "/(a{5000})*/")), (false, false));
                let q = "?".repeat(6);
                assert_eq!(within_budget(REQUEST_PAIRS, || covers(&[&format!("*a{q}")], &format!("*b{q}"))), (false, false));
                assert_eq!(within_budget(REQUEST_PAIRS, || covers(&[&format!("*a{q}")], &format!("*a{q}"))), (true, false));
                // Without the steps for it, a comparison refuses its request and holds nothing.
                assert_eq!(within_budget(1_000, || covers(&[&format!("*a{q}")], &format!("*a{q}"))), (false, true));
                assert_eq!(within_budget(1_000, || covers(&["a*"], "a1")), (true, false));
                // One name asked as written against a wildcard that would compare it for hours.
                let (tail, name) = (format!("*{}b", "a".repeat(30_000)), "a".repeat(30_000));
                assert_eq!(within_budget(REQUEST_PAIRS, || covers(&[&tail], &name)), (false, true));
                // Past a comparison's own steps (`COVER_STEPS`), whatever the request has left.
                assert_eq!(within_budget(u64::MAX, || covers(&[&tail], &name)), (false, true));
                // A pattern asked that can't be read is the request's 400, in Elasticsearch's words.
                assert_eq!(asked_error("/.*a.{17}/").map(|(reason, _)| reason).as_deref(), Some("the provided index pattern [/.*a.{17}/] is too complex to be evaluated"));
                assert!(asked_error("/.*a.{17}/").is_some_and(|(_, cause)| cause.ends_with(" would require more than 10000 effort.")));
                let wide = format!("*a{}", "?".repeat(20));
                assert!(asked_error(&wide).is_some() && !covers(&["*"], &wide));
                let long = "a".repeat(MAX_PATTERN_BYTES + 1);
                assert!(asked_error(&long).is_some_and(|(reason, _)| reason.len() < 200) && !covers(&["*"], &long));
                for readable in ["/a[0-9]/", "a?", "a1", "/a(/", "", &"a".repeat(MAX_PATTERN_BYTES)] {
                    assert_eq!(asked_error(readable), None, "{readable:.20}");
                }
                forget_asked();
            });
            assert!(cpu.as_secs() < 60, "{cpu:?} of CPU");
        });
    }
}
