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

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use search_codec::automaton::{Automaton, Dfa, regexp};

/// `xpack.security.automata.max_determinized_states`.
const WORK_LIMIT: u32 = 100_000;

/// The largest automaton a regular expression may compile to. Elasticsearch has no such bound
/// (its roles are one tenant's); a larger one matches nothing here.
const MAX_AUTOMATON_BYTES: usize = 1 << 20;

/// What the compiled regular expressions kept may hold, and how many: past either, all are
/// dropped and compiled again as they are asked for.
const CACHE_BYTES: usize = 16 << 20;
const CACHE_ENTRIES: usize = 1024;

/// The most states of a product compared in [`covers`]: past it, not covered.
const MAX_PRODUCT_STATES: usize = 50_000;

#[derive(Default)]
struct Cache {
    map: HashMap<String, Arc<Option<Dfa>>>,
    bytes: usize,
}

static CACHE: LazyLock<parking_lot::RwLock<Cache>> = LazyLock::new(Default::default);

/// The expression of a `/…/` pattern. `None`: the pattern doesn't end with a second `/`.
fn source(pattern: &str) -> Option<&str> {
    (pattern.len() > 1 && pattern.ends_with('/')).then(|| &pattern[1..pattern.len() - 1])
}

fn compile(pattern: &str) -> Option<Dfa> {
    let dfa = regexp::compile(source(pattern)?, regexp::ALL, false, WORK_LIMIT).ok()?;
    (dfa.heap_bytes() <= MAX_AUTOMATON_BYTES).then_some(dfa)
}

/// The automaton of the regular expression `pattern` (which starts with `/`), compiled once.
/// `None`: it matches nothing (not a regular expression, or past roll's bounds).
fn regexp_of(pattern: &str) -> Arc<Option<Dfa>> {
    if let Some(d) = CACHE.read().map.get(pattern) {
        return d.clone();
    }
    let d = Arc::new(compile(pattern));
    let size = pattern.len() + (*d).as_ref().map_or(0, Dfa::heap_bytes) + 64;
    let mut c = CACHE.write();
    if c.map.len() >= CACHE_ENTRIES || c.bytes + size > CACHE_BYTES {
        c.map.clear();
        c.bytes = 0;
    }
    if c.map.insert(pattern.to_string(), d.clone()).is_none() {
        c.bytes += size;
    }
    d
}

fn regexp_matches(pattern: &str, name: &str) -> bool {
    (*regexp_of(pattern)).as_ref().is_some_and(|d| d.matches(name.as_bytes()))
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
/// match backtracks to the last `*` only: O(pattern × name).
pub fn wildcard(pattern: &str, name: &str) -> bool {
    let (mut pi, mut ni) = (0, 0);
    // Where the pattern resumes after the last `*`, and how much of the name that `*` took.
    let mut back: Option<(usize, usize)> = None;
    loop {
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
            (None, None) => return true,
            _ => {
                // The last `*` takes one character more, while the name has one.
                let Some((bp, bn)) = back else { return false };
                let Some(taken) = name[bn..].chars().next() else { return false };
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
    if pattern.starts_with('/') {
        return regexp_matches(pattern, name);
    }
    if is_wildcard(pattern) { wildcard(pattern, name) } else { pattern == name }
}

/// Whether a field security `pattern` names the field at `path`.
pub fn field(pattern: &str, path: &str) -> bool {
    if pattern.starts_with('/') { regexp_matches(pattern, path) } else { wildcard(pattern, path) }
}

/// Whether a field security pattern can be read: Elasticsearch refuses a role with one that
/// can't (`unable to compute field permissions`), so one stored anyway must hide, never show.
pub fn field_is_valid(pattern: &str) -> bool {
    !pattern.starts_with('/') || (*regexp_of(pattern)).is_some()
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
/// there: one that parses and can't be built (`<name>`) is stored and matches nothing.
pub fn index_name_error(name: &str) -> Option<String> {
    if name.contains("::") {
        return Some(format!("selectors [::] are not allowed in the index name expression [{name}]"));
    }
    if name.starts_with('/') {
        let parses = source(name).is_some_and(|s| regexp::parse(s, regexp::ALL, false).is_ok());
        return (!parses).then(|| format!("invalid regular expression pattern [{name}]"));
    }
    name.contains(',').then(|| format!("commas [,] are not allowed in the index name expression [{name}]"))
}

/// The automaton of a pattern as `Automatons.pattern` builds it: a regular expression, or the
/// wildcard (an exact name too: this is what `_has_privileges` compares, where `a\1` is `a1`).
fn automaton(pattern: &str) -> Option<Dfa> {
    if pattern.starts_with('/') {
        return (*regexp_of(pattern)).clone();
    }
    Dfa::wildcard(pattern, false, WORK_LIMIT).ok()
}

/// Whether every name `asked` stands for is named by one of `held` (`_has_privileges` asked
/// about an index name: Elasticsearch asks whether the asked pattern's automaton is a subset of
/// the entry's, `Automatons.subsetOf`). An `asked` that names nothing (the empty name, a regular
/// expression of no string) isn't held. `false` past roll's bounds: never held by a guess.
pub fn covers(held: &[&str], asked: &str) -> bool {
    if asked.is_empty() {
        return false;
    }
    // A name asked as written: no automaton to build.
    if !asked.starts_with('/') && !asked.contains(['*', '?', '\\']) {
        return held.iter().any(|h| field(h, asked));
    }
    let Some(mut left) = automaton(asked) else { return false };
    if left.is_empty_language() {
        return false;
    }
    // What `asked` names and no entry seen so far does.
    for h in held {
        let Some(h) = automaton(h) else { continue };
        left = Dfa::intersection(&left, &h.complement());
        if left.is_empty_language() {
            return true;
        }
        if left.num_states() > MAX_PRODUCT_STATES {
            return false;
        }
    }
    false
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

    /// The kept automata stay within their bounds, whatever is asked.
    #[test]
    fn kept_regular_expressions_are_bounded() {
        for i in 0..(CACHE_ENTRIES + 10) {
            assert!(index_name(&format!("/n{i}.*/"), &format!("n{i}x")));
        }
        let c = CACHE.read();
        assert!(c.map.len() <= CACHE_ENTRIES && c.bytes <= CACHE_BYTES);
    }
}
