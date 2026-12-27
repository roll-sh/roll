//! Lucene's `RegExp` syntax, compiled to a byte [`Dfa`].
//!
//! The grammar and its quirks follow Lucene 10's recursive-descent parser exactly (operators
//! `|`, `&` (with `INTERSECTION`), concatenation, `? * + {n} {n,} {n,m}`, character classes with
//! `^` negation and `\d \D \s \S \w \W`, `.`, `#` (with `EMPTY`), `@` (with `ANYSTRING`),
//! `"literal"`, `()`, `<n-m>` numeric intervals (with `INTERVAL`) and `<name>` (with `AUTOMATON`,
//! which Elasticsearch never provides)). Error texts and positions (UTF-16 offsets, as in Java)
//! match Lucene's `IllegalArgumentException`s, so `search-es` can wrap them unchanged.
//! `~` complement (with `COMPLEMENT`, part of `ALL`) is supported as Elasticsearch 9 still
//! accepts it: it complements against every valid string (`~a` matches everything but `a`).
//!
//! The AST compiles to a code point NFA (Thompson construction); intersections and complements
//! determinize their operands per code point and embed the product or complement. The result is
//! determinized under the caller's work limit, per code point and then per byte.
//!
//! Counted repetitions unroll (`a{1000}` is a thousand copies of `a`), so a few bytes of pattern
//! can describe billions of states (`a{0,2147483647}`, `((a{1000}){1000}){1000}`). The work limit
//! only applies when determinizing, too late to bound memory, and a deterministic chain costs no
//! effort at all (Lucene). So construction itself is budgeted: an NFA (or an intersection
//! product) past [`MAX_STATES`], or past four transitions for each of them, fails at once with
//! [`TooComplex`], before allocating more.
//! Elasticsearch has no equivalent limit; it accepts `a{100000}` and trips a memory circuit
//! breaker on `a{1000000}`, and the budget sits between the two. A caller with less to spend
//! (a role's name patterns) passes its own [`Budget`] to [`compile_within`].
//!
//! Patterns come from tenants, so nothing here recurses once a character. Lucene's parser and
//! its `toAutomaton` do (Elasticsearch 9.5.5 exits on the `StackOverflowError` of a role whose
//! regular expression holds 10,000 alternatives or 5,000 nested groups); here:
//! - runs of `|`, `&` and concatenation are lists ([`Node::Union`], [`Node::Intersection`],
//!   [`Node::Concat`]), parsed and built in loops;
//! - a tree is at most [`MAX_NESTING`] nodes high and a pattern holds at most that many open
//!   groups: past either, the pattern is refused as a syntax error, so the parser, the builder
//!   and everything derived for [`Node`] recurse that deep and no deeper;
//! - [`Node`] is dropped in a loop.

use std::cell::RefCell;

use super::cp::CpDfa;
use super::dfa::{Budget, Dfa, TooComplex};
use super::nfa::{MAX_CP, Nfa, regexp_case_variants};
use super::room::Meter;
use super::steps::{self, MADE};

/// Syntax flag: `&` intersection.
pub const INTERSECTION: u32 = 0x0001;
/// Syntax flag: `~` complement.
pub const COMPLEMENT: u32 = 0x0002;
/// Syntax flag: `#` empty language.
pub const EMPTY: u32 = 0x0004;
/// Syntax flag: `@` any string.
pub const ANYSTRING: u32 = 0x0008;
/// Syntax flag: `<name>` named automata.
pub const AUTOMATON: u32 = 0x0010;
/// Syntax flag: `<n-m>` numeric intervals.
pub const INTERVAL: u32 = 0x0020;
/// All optional syntax (Elasticsearch's default `flags: ALL`).
pub const ALL: u32 = 0xff;
pub const NONE: u32 = 0;

/// Most code point NFA states (about two per pattern character after unrolling repetitions) a
/// regexp may build, and most states of an intersection product; past it [`compile`] fails with
/// [`RegexpError::TooComplex`]. `a{100000}` (Elasticsearch accepts it) needs about 200k; at the
/// budget, building and determinizing a deterministic chain takes ~1 s and ~100 MB.
pub const MAX_STATES: usize = 400_000;

/// How high a pattern's tree may be, and how many groups it may hold open at once. Lucene has no
/// such number (its parser overflows the stack instead); 250 is the default of Rust's `regex`.
/// What recursion is left runs this deep at most: about 300 KiB of stack in a debug build.
pub const MAX_NESTING: usize = 250;

/// Why a regexp could not be compiled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegexpError {
    /// Lucene's `IllegalArgumentException` text.
    Syntax(String),
    /// Lucene's `TooComplexToDeterminizeException`.
    TooComplex(TooComplex),
}

impl std::fmt::Display for RegexpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RegexpError::Syntax(s) => f.write_str(s),
            RegexpError::TooComplex(t) => t.fmt(f),
        }
    }
}

impl std::error::Error for RegexpError {}

impl From<TooComplex> for RegexpError {
    fn from(t: TooComplex) -> RegexpError {
        RegexpError::TooComplex(t)
    }
}

/// Parsed regular expression. At most [`MAX_NESTING`] nodes high when [`parse`] made it.
#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    /// Two or more alternatives (`a|b|c`).
    Union(Vec<Node>),
    /// Two or more parts in a row (`abc`).
    Concat(Vec<Node>),
    /// Two or more operands of `&`.
    Intersection(Vec<Node>),
    Optional(Box<Node>),
    /// `min` or more (`max: None`) or `min..=max` repetitions.
    Repeat(Box<Node>, u32, Option<u32>),
    Char(u32),
    /// Inclusive code point ranges.
    Class(Vec<(u32, u32)>),
    AnyChar,
    Empty,
    AnyString,
    Str(String),
    Interval {
        min: u64,
        max: u64,
        digits: usize,
    },
    Named(String),
    Complement(Box<Node>),
}

/// Takes a node's children out of it, leaving it a leaf.
fn take_children(n: &mut Node, out: &mut Vec<Node>) {
    match n {
        Node::Union(v) | Node::Concat(v) | Node::Intersection(v) => out.append(v),
        Node::Optional(b) | Node::Repeat(b, ..) | Node::Complement(b) => out.push(std::mem::replace(&mut **b, Node::Empty)),
        Node::Char(_) | Node::Class(_) | Node::AnyChar | Node::Empty | Node::AnyString | Node::Str(_) | Node::Interval { .. } | Node::Named(_) => {}
    }
}

/// A tree is dropped in a loop, never by recursion: one built by hand (not by [`parse`]) may be
/// as high as it is long.
impl Drop for Node {
    fn drop(&mut self) {
        let mut rest = Vec::new();
        take_children(self, &mut rest);
        while let Some(mut n) = rest.pop() {
            take_children(&mut n, &mut rest);
        }
    }
}

struct Parser<'a> {
    chars: Vec<char>,
    pos: usize,
    flags: u32,
    case_insensitive: bool,
    /// Groups open where the parser stands: how deep it has recursed.
    open: usize,
    _src: &'a str,
}

type PResult<T> = Result<T, RegexpError>;

/// A node and its height (a leaf's is 1).
type Tall = (Node, usize);

fn err<T>(msg: impl Into<String>) -> PResult<T> {
    Err(RegexpError::Syntax(msg.into()))
}

impl Parser<'_> {
    /// Position in UTF-16 code units, as Java reports it.
    fn jpos(&self) -> usize {
        self.chars[..self.pos.min(self.chars.len())]
            .iter()
            .map(|c| c.len_utf16())
            .sum()
    }
    fn more(&self) -> bool {
        self.pos < self.chars.len()
    }
    fn peek(&self, set: &str) -> bool {
        self.more() && set.contains(self.chars[self.pos])
    }
    fn matches(&mut self, c: char) -> bool {
        if self.more() && self.chars[self.pos] == c {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn next(&mut self) -> PResult<char> {
        if !self.more() {
            return err("unexpected end-of-string");
        }
        self.pos += 1;
        Ok(self.chars[self.pos - 1])
    }
    fn check(&self, flag: u32) -> bool {
        self.flags & flag != 0
    }

    fn too_deep<T>(&self) -> PResult<T> {
        err(format!("regular expression nests more than {MAX_NESTING} levels at position {}", self.jpos()))
    }

    /// The height of a node over children `below` high.
    fn over(&self, below: usize) -> PResult<usize> {
        if below >= MAX_NESTING {
            return self.too_deep();
        }
        Ok(below + 1)
    }

    /// One operand, or the list `more` operands make with it (`list` wraps them).
    fn run(&mut self, operand: fn(&mut Self) -> PResult<Tall>, more: fn(&mut Self) -> bool, list: fn(Vec<Node>) -> Node) -> PResult<Tall> {
        let (first, mut height) = operand(self)?;
        if !more(self) {
            return Ok((first, height));
        }
        let mut all = vec![first];
        loop {
            let (e, h) = operand(self)?;
            all.push(e);
            height = height.max(h);
            if !more(self) {
                break;
            }
        }
        Ok((list(all), self.over(height)?))
    }

    fn union(&mut self) -> PResult<Tall> {
        self.run(Self::inter, |p| p.matches('|'), Node::Union)
    }

    fn inter(&mut self) -> PResult<Tall> {
        self.run(Self::concat, |p| p.check(INTERSECTION) && p.matches('&'), Node::Intersection)
    }

    fn concat(&mut self) -> PResult<Tall> {
        self.run(Self::repeat, |p| p.more() && !p.peek(")|") && (!p.check(INTERSECTION) || !p.peek("&")), Node::Concat)
    }

    fn integer(&mut self) -> PResult<Option<u32>> {
        let start = self.pos;
        while self.peek("0123456789") {
            self.pos += 1;
        }
        if start == self.pos {
            return Ok(None);
        }
        let s: String = self.chars[start..self.pos].iter().collect();
        // Java's Integer.parseInt overflows into a NumberFormatException.
        s.parse::<u32>()
            .ok()
            .filter(|&v| v <= i32::MAX as u32)
            .map(Some)
            .ok_or_else(|| RegexpError::Syntax(format!("For input string: \"{s}\"")))
    }

    fn compl(&mut self) -> PResult<Tall> {
        let mut tildes = 0usize;
        while self.check(COMPLEMENT) && self.matches('~') {
            tildes += 1;
            if tildes > MAX_NESTING {
                return self.too_deep();
            }
        }
        let (mut e, mut height) = self.char_class_exp()?;
        for _ in 0..tildes {
            height = self.over(height)?;
            e = Node::Complement(Box::new(e));
        }
        Ok((e, height))
    }

    fn repeat(&mut self) -> PResult<Tall> {
        let (mut e, mut height) = self.compl()?;
        while self.peek("?*+{") {
            // Every operator wraps what is to its left: `a??…` is as high as it is long.
            height = self.over(height)?;
            if self.matches('?') {
                e = Node::Optional(Box::new(e));
            } else if self.matches('*') {
                e = Node::Repeat(Box::new(e), 0, None);
            } else if self.matches('+') {
                e = Node::Repeat(Box::new(e), 1, None);
            } else if self.matches('{') {
                let Some(n) = self.integer()? else {
                    return err(format!("integer expected at position {}", self.jpos()));
                };
                let m = if self.matches(',') {
                    self.integer()?
                } else {
                    Some(n)
                };
                if !self.matches('}') {
                    return err(format!("expected '}}' at position {}", self.jpos()));
                }
                if let Some(m) = m
                    && n > m
                {
                    return err(format!("invalid repetition range(out of order): {n}..{m}"));
                }
                e = Node::Repeat(Box::new(e), n, m);
            }
        }
        Ok((e, height))
    }

    fn char_class_exp(&mut self) -> PResult<Tall> {
        if self.matches('[') {
            let negate = self.matches('^');
            let ranges = self.char_classes()?;
            if !self.matches(']') {
                return err(format!("expected ']' at position {}", self.jpos()));
            }
            if negate {
                // A class of one character becomes Lucene's single-char node, which case
                // folding applies to (even when it was escaped or written as a range `a-a`).
                let ranges = match ranges.as_slice() {
                    [(a, b)] if a == b && self.case_insensitive => {
                        regexp_case_variants(*a).into_iter().map(|v| (v, v)).collect()
                    }
                    _ => ranges,
                };
                return Ok((Node::Class(complement(&ranges)), 1));
            }
            let node = if ranges.len() == 1 && ranges[0].0 == ranges[0].1 { Node::Char(ranges[0].0) } else { Node::Class(ranges) };
            Ok((node, 1))
        } else {
            self.simple()
        }
    }

    fn char_classes(&mut self) -> PResult<Vec<(u32, u32)>> {
        let mut ranges = Vec::new();
        loop {
            if self.matches('\\') {
                if self.peek("\\ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz") {
                    self.predefined(&mut ranges)?;
                } else {
                    let c = self.next()? as u32;
                    ranges.push((c, c));
                }
            } else {
                let c = self.char_exp()? as u32;
                if self.matches('-') {
                    let d = self.char_exp()? as u32;
                    if c > d {
                        return err(format!("invalid range: from ({c}) cannot be > to ({d})"));
                    }
                    ranges.push((c, d));
                } else if self.case_insensitive {
                    for v in regexp_case_variants(c) {
                        ranges.push((v, v));
                    }
                } else {
                    ranges.push((c, c));
                }
            }
            if !(self.more() && !self.peek("]")) {
                break;
            }
        }
        Ok(ranges)
    }

    fn predefined(&mut self, r: &mut Vec<(u32, u32)>) -> PResult<()> {
        let max = MAX_CP;
        let c = self.chars[self.pos];
        let push = |r: &mut Vec<(u32, u32)>, v: &[(u32, u32)]| r.extend_from_slice(v);
        match c {
            '\\' => push(r, &[('\\' as u32, '\\' as u32)]),
            'd' => push(r, &[('0' as u32, '9' as u32)]),
            'D' => push(r, &[(0, '0' as u32 - 1), ('9' as u32 + 1, max)]),
            's' => push(
                r,
                &[
                    ('\t' as u32, '\n' as u32),
                    ('\r' as u32, '\r' as u32),
                    (' ' as u32, ' ' as u32),
                ],
            ),
            'S' => push(
                r,
                &[
                    (0, '\t' as u32 - 1),
                    ('\n' as u32 + 1, '\r' as u32 - 1),
                    ('\r' as u32 + 1, ' ' as u32 - 1),
                    (' ' as u32 + 1, max),
                ],
            ),
            'w' => push(
                r,
                &[
                    ('0' as u32, '9' as u32),
                    ('A' as u32, 'Z' as u32),
                    ('_' as u32, '_' as u32),
                    ('a' as u32, 'z' as u32),
                ],
            ),
            'W' => push(
                r,
                &[
                    (0, '0' as u32 - 1),
                    ('9' as u32 + 1, 'A' as u32 - 1),
                    ('Z' as u32 + 1, '_' as u32 - 1),
                    ('_' as u32 + 1, 'a' as u32 - 1),
                    ('z' as u32 + 1, max),
                ],
            ),
            _ => {
                self.pos += 1;
                // Java appends the code point as a decimal int.
                return err(format!("invalid character class \\{}", c as u32));
            }
        }
        self.pos += 1;
        Ok(())
    }

    /// A leaf, or a group: the one place the parser recurses.
    fn simple(&mut self) -> PResult<Tall> {
        Ok(match self.leaf()? {
            Some(leaf) => (leaf, 1),
            None => self.group()?,
        })
    }

    /// What follows an open parenthesis, to its closing one.
    fn group(&mut self) -> PResult<Tall> {
        if self.matches(')') {
            return Ok((Node::Str(String::new()), 1));
        }
        if self.open >= MAX_NESTING {
            return self.too_deep();
        }
        self.open += 1;
        let e = self.union()?;
        self.open -= 1;
        if !self.matches(')') {
            return err(format!("expected ')' at position {}", self.jpos()));
        }
        Ok(e)
    }

    /// A leaf; `None` after an open parenthesis (a group follows).
    fn leaf(&mut self) -> PResult<Option<Node>> {
        if self.matches('.') {
            return Ok(Some(Node::AnyChar));
        }
        if self.check(EMPTY) && self.matches('#') {
            return Ok(Some(Node::Empty));
        }
        if self.check(ANYSTRING) && self.matches('@') {
            return Ok(Some(Node::AnyString));
        }
        if self.matches('"') {
            let start = self.pos;
            while self.more() && !self.peek("\"") {
                self.pos += 1;
            }
            if !self.matches('"') {
                return err(format!("expected '\"' at position {}", self.jpos()));
            }
            return Ok(Some(Node::Str(self.chars[start..self.pos - 1].iter().collect())));
        }
        if self.matches('(') {
            return Ok(None);
        }
        if (self.check(AUTOMATON) || self.check(INTERVAL)) && self.matches('<') {
            let start = self.pos;
            while self.more() && !self.peek(">") {
                self.pos += 1;
            }
            if !self.matches('>') {
                return err(format!("expected '>' at position {}", self.jpos()));
            }
            let s: String = self.chars[start..self.pos - 1].iter().collect();
            let at = self.jpos() - 1;
            return match s.find('-') {
                None => {
                    if !self.check(AUTOMATON) {
                        return err(format!("interval syntax error at position {at}"));
                    }
                    Ok(Some(Node::Named(s)))
                }
                Some(i) => {
                    if !self.check(INTERVAL) {
                        return err(format!("illegal identifier at position {at}"));
                    }
                    let bad =
                        || RegexpError::Syntax(format!("interval syntax error at position {at}"));
                    if i == 0 || i == s.len() - 1 || Some(i) != s.rfind('-') {
                        return Err(bad());
                    }
                    let (smin, smax) = (&s[..i], &s[i + 1..]);
                    let parse = |x: &str| -> Option<u64> {
                        // Java's Integer.parseInt: optional sign, ASCII digits, fits in int.
                        let v: i64 = x.parse().ok()?;
                        (0..=i32::MAX as i64).contains(&v).then_some(v as u64)
                    };
                    let (Some(mut a), Some(mut b)) = (parse(smin), parse(smax)) else {
                        return Err(bad());
                    };
                    let digits = if smin.len() == smax.len() {
                        smin.len()
                    } else {
                        0
                    };
                    if a > b {
                        std::mem::swap(&mut a, &mut b);
                    }
                    Ok(Some(Node::Interval { min: a, max: b, digits }))
                }
            };
        }
        // Predefined class outside brackets; note Lucene consumes the backslash either way.
        if self.matches('\\') && self.peek("\\ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz")
        {
            let mut r = Vec::new();
            self.predefined(&mut r)?;
            return Ok(Some(Node::Class(r)));
        }
        let c = self.char_exp()?;
        Ok(Some(Node::Char(c as u32)))
    }

    fn char_exp(&mut self) -> PResult<char> {
        self.matches('\\');
        self.next()
    }
}

fn complement(ranges: &[(u32, u32)]) -> Vec<(u32, u32)> {
    let mut v = ranges.to_vec();
    v.sort_unstable();
    let mut out = Vec::new();
    let mut next = 0u32;
    for (a, b) in v {
        if a > next {
            out.push((next, a - 1));
        }
        next = next.max(b.saturating_add(1));
    }
    if next <= MAX_CP {
        out.push((next, MAX_CP));
    }
    out
}

/// Collapses runs of repetition operators (`+`, `*`, `?`) outside escapes, character classes and
/// quoted strings into one equivalent operator (equal ones stay, mixed ones become `*`), as
/// Elasticsearch does to every `regexp` query on string fields before Lucene parses it (stacked
/// quantifiers only add states). Error positions refer to the collapsed pattern, so call this
/// before [`compile`] when Elasticsearch's messages must match.
pub fn collapse_consecutive_quantifiers(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars().peekable();
    let (mut in_class, mut in_quote, mut prev_quantifier) = (false, false, false);
    while let Some(c) = chars.next() {
        let quantifier = matches!(c, '+' | '*' | '?');
        if c == '\\' && chars.peek().is_some() {
            out.push(c);
            out.push(chars.next().unwrap_or('\\'));
        } else if in_quote {
            out.push(c);
            in_quote = c != '"';
        } else if in_class {
            out.push(c);
            in_class = c != ']';
        } else if c == '"' {
            out.push(c);
            in_quote = true;
        } else if c == '[' {
            out.push(c);
            in_class = true;
        } else if quantifier && prev_quantifier {
            let last = out.pop().unwrap_or(c);
            out.push(if last == c { c } else { '*' });
            continue;
        } else {
            out.push(c);
            prev_quantifier = quantifier;
            continue;
        }
        prev_quantifier = false;
    }
    out
}

/// Parses `pattern` with Lucene's syntax flags; `case_insensitive` is the `CASE_INSENSITIVE`
/// match flag (Elasticsearch's `case_insensitive: true`).
pub fn parse(pattern: &str, flags: u32, case_insensitive: bool) -> Result<Node, RegexpError> {
    if flags > ALL {
        return err("Illegal syntax flag");
    }
    if pattern.is_empty() {
        return Ok(Node::Str(String::new()));
    }
    let mut p = Parser {
        chars: pattern.chars().collect(),
        pos: 0,
        flags,
        case_insensitive,
        open: 0,
        _src: pattern,
    };
    let (e, _) = p.union()?;
    if p.more() {
        return err(format!("end-of-string expected at position {}", p.jpos()));
    }
    Ok(e)
}

/// Parses and determinizes `pattern` under `work_limit` (Elasticsearch's
/// `max_determinized_states`, default [`super::dfa::DEFAULT_WORK_LIMIT`]), with a query's
/// construction budget ([`Budget::QUERY`]).
pub fn compile(
    pattern: &str,
    flags: u32,
    case_insensitive: bool,
    work_limit: u32,
) -> Result<Dfa, RegexpError> {
    compile_within(pattern, flags, case_insensitive, work_limit, &Budget::QUERY)
}

/// [`compile`] within `budget`: what the NFA, an intersection's product, the code point
/// automata and the finished table may hold. Each is checked as it grows, so a pattern past the
/// budget fails with [`RegexpError::TooComplex`] before more is allocated for it.
pub fn compile_within(
    pattern: &str,
    flags: u32,
    case_insensitive: bool,
    work_limit: u32,
    budget: &Budget,
) -> Result<Dfa, RegexpError> {
    compile_node(&parse(pattern, flags, case_insensitive)?, case_insensitive, work_limit, budget)
}

/// [`compile_within`] of a pattern [`parse`] has read, or of a tree made of several. The budget
/// is for each automaton on the way; [`within`](super::steps::within) bounds them together.
pub fn compile_node(node: &Node, case_insensitive: bool, work_limit: u32, budget: &Budget) -> Result<Dfa, RegexpError> {
    let meter = RefCell::new(Meter::open());
    let cx = Cx { ci: case_insensitive, limit: work_limit, budget: *budget, meter: &meter };
    let mut nfa = Nfa::new();
    let (s, e) = build(node, &mut nfa, &cx)?;
    check_size(&mut nfa, &cx)?;
    nfa.set_start(s);
    nfa.set_accept(e, true);
    Ok(Dfa::metered(&nfa, work_limit, budget, meter.into_inner())?)
}

/// What a build carries down the tree.
#[derive(Clone, Copy)]
struct Cx<'a> {
    ci: bool,
    limit: u32,
    budget: Budget,
    /// What the whole build has taken.
    meter: &'a RefCell<Meter>,
}

/// Fails once `nfa` has grown past the budget ([`MAX_STATES`] for a query) or what there is
/// room for. Every [`build`] call checks first, so unrolling stops within one fragment of the
/// budget.
fn check_size(nfa: &mut Nfa, cx: &Cx) -> Result<(), RegexpError> {
    let bytes = nfa.heap_bytes();
    let grown = bytes.saturating_sub(nfa.counted);
    nfa.counted = bytes;
    if nfa.len() > cx.budget.states || nfa.edges() > cx.budget.transitions || !cx.meter.borrow_mut().take(grown) {
        // Determinizing takes these. It doesn't come to that, but they were made.
        let _ = steps::take((nfa.len() + nfa.edges()) * MADE);
        return Err(too_large(nfa.len(), nfa.transition_count(), cx.limit));
    }
    Ok(())
}

fn too_large(states: usize, transitions: usize, limit: u32) -> RegexpError {
    RegexpError::TooComplex(TooComplex { states, transitions, limit })
}

/// Builds `n` into `nfa`: its entry and exit states. Recurses once a level of the tree (at most
/// [`MAX_NESTING`] for a parsed one), never once an element of a list.
fn build(n: &Node, nfa: &mut Nfa, cx: &Cx) -> Result<(u32, u32), RegexpError> {
    check_size(nfa, cx)?;
    let ci = cx.ci;
    if let Node::Concat(parts) = n
        && let Some((first, rest)) = parts.split_first()
    {
        // No wrapper states: chains of concatenations (unrolled repeats) stay lean.
        let (start, mut end) = build(first, nfa, cx)?;
        for part in rest {
            let (p1, p2) = build(part, nfa, cx)?;
            nfa.add_epsilon(end, p1);
            end = p2;
        }
        return Ok((start, end));
    }
    let s = nfa.add_state();
    let e = nfa.add_state();
    match n {
        Node::Char(c) => {
            if ci {
                for v in regexp_case_variants(*c) {
                    nfa.add_char(s, v, e);
                }
            } else {
                nfa.add_char(s, *c, e);
            }
        }
        Node::Class(ranges) => {
            for &(a, b) in ranges {
                nfa.add_range(s, a, b, e);
            }
        }
        Node::AnyChar => nfa.add_any(s, e),
        Node::Empty => {}
        Node::AnyString => {
            nfa.add_any(s, s);
            nfa.add_epsilon(s, e);
        }
        Node::Str(text) => {
            let mut cur = s;
            for c in text.chars() {
                let n2 = nfa.add_state();
                if ci {
                    for v in regexp_case_variants(c as u32) {
                        nfa.add_char(cur, v, n2);
                    }
                } else {
                    nfa.add_char(cur, c as u32, n2);
                }
                cur = n2;
            }
            nfa.add_epsilon(cur, e);
        }
        // An empty list (the parser makes none): the empty string.
        Node::Concat(_) => nfa.add_epsilon(s, e),
        Node::Union(alternatives) => {
            for x in alternatives {
                let (x1, x2) = build(x, nfa, cx)?;
                nfa.add_epsilon(s, x1);
                nfa.add_epsilon(x2, e);
            }
        }
        Node::Optional(a) => {
            let (a1, a2) = build(a, nfa, cx)?;
            nfa.add_epsilon(s, a1);
            nfa.add_epsilon(a2, e);
            nfa.add_epsilon(s, e);
        }
        Node::Repeat(a, min, max) => {
            let mut cur = s;
            for _ in 0..*min {
                let (a1, a2) = build(a, nfa, cx)?;
                nfa.add_epsilon(cur, a1);
                cur = a2;
            }
            match max {
                None => {
                    let base = nfa.len();
                    let (a1, a2) = build(a, nfa, cx)?;
                    // Lucene's `Operations.repeat` returns an empty-language operand unchanged:
                    // `#*` matches nothing, not the empty string.
                    if *min == 0 && !reachable(nfa, base, a1, a2) {
                        return Ok((s, e));
                    }
                    let hub = nfa.add_state();
                    nfa.add_epsilon(cur, hub);
                    nfa.add_epsilon(hub, a1);
                    nfa.add_epsilon(a2, hub);
                    nfa.add_epsilon(hub, e);
                }
                Some(m) => {
                    nfa.add_epsilon(cur, e);
                    for _ in *min..*m {
                        let (a1, a2) = build(a, nfa, cx)?;
                        nfa.add_epsilon(cur, a1);
                        nfa.add_epsilon(a2, e);
                        cur = a2;
                    }
                }
            }
        }
        Node::Intersection(operands) => {
            // The product of them all, one operand at a time.
            let mut product: Option<CpDfa> = None;
            for operand in operands {
                let y = sub_dfa(operand, cx, cx.limit)?;
                product = Some(match product {
                    None => y,
                    Some(x) => {
                        let room = cx.budget.states.saturating_sub(nfa.len());
                        match x.intersection(&y, room, &mut cx.meter.borrow_mut()) {
                            Some(p) => p,
                            None => {
                                let transitions = |d: &CpDfa| d.trans.iter().map(Vec::len).sum::<usize>();
                                return Err(too_large(x.accept.len() * y.accept.len(), transitions(&x) + transitions(&y), cx.limit));
                            }
                        }
                    }
                });
            }
            if let Some(start) = product.and_then(|p| p.embed(nfa, e)) {
                nfa.add_epsilon(s, start);
            }
        }
        Node::Interval { min, max, digits } => interval(nfa, s, e, *min, *max, *digits),
        Node::Named(name) => return err(format!("'{name}' not found")),
        Node::Complement(a) => {
            // Lucene bounds `~` (DEPRECATED_COMPLEMENT) by the default limit, whatever the
            // query's max_determinized_states.
            let d = sub_dfa(a, cx, super::dfa::DEFAULT_WORK_LIMIT)?;
            let d = d.complement(&mut cx.meter.borrow_mut()).ok_or_else(|| too_large(d.accept.len(), d.trans.iter().map(Vec::len).sum(), cx.limit))?;
            if let Some(start) = d.embed(nfa, e) {
                nfa.add_epsilon(s, start);
            }
        }
    }
    Ok((s, e))
}

/// Whether `to` can be reached from `from` (a fragment's language is empty when its end
/// cannot be reached from its start).
/// The fragment's states are those from `base` on (it was built last), so the search holds
/// only as much as the fragment: an unrolled `(a*){50000}` asks this once a copy.
fn reachable(nfa: &Nfa, base: usize, from: u32, to: u32) -> bool {
    let mut seen = vec![false; nfa.states.len() - base];
    let mut stack = vec![from];
    while let Some(x) = stack.pop() {
        if x == to {
            return true;
        }
        // A fragment's transitions stay inside it.
        let Some(slot) = (x as usize).checked_sub(base).and_then(|i| seen.get_mut(i)) else { continue };
        if std::mem::replace(slot, true) {
            continue;
        }
        let st = &nfa.states[x as usize];
        stack.extend(st.eps.iter().copied());
        stack.extend(st.ranges.iter().map(|r| r.2));
        stack.extend(st.bytes.iter().map(|r| r.2));
    }
    false
}

/// A sub-expression determinized per code point (operands of `&` and `~`) under `limit`.
fn sub_dfa(n: &Node, cx: &Cx, limit: u32) -> Result<CpDfa, RegexpError> {
    let mut nfa = Nfa::new();
    let (s, e) = build(n, &mut nfa, cx)?;
    check_size(&mut nfa, cx)?;
    nfa.set_start(s);
    nfa.set_accept(e, true);
    let mut meter = cx.meter.borrow_mut();
    let dfa = CpDfa::determinize(&nfa, limit, cx.budget.dfa_states(), &mut meter)?;
    meter.free(nfa.counted);
    Ok(dfa)
}

/// Decimal strings whose value is in `[min, max]`: exactly `digits` long (zero padded) when
/// `digits > 0`, otherwise with any number of leading zeros.
fn interval(nfa: &mut Nfa, s: u32, e: u32, min: u64, max: u64, digits: usize) {
    if digits > 0 {
        let lo = format!("{min:0digits$}");
        let hi = format!("{max:0digits$}");
        if lo.len() == digits && hi.len() == digits {
            fixed_range(nfa, s, e, lo.as_bytes(), hi.as_bytes());
        }
        return;
    }
    let zeros = nfa.add_state();
    nfa.add_epsilon(s, zeros);
    nfa.add_char(zeros, '0' as u32, zeros);
    let width = max.to_string().len();
    for len in 1..=width {
        let lo_len = if len == 1 {
            0
        } else {
            10u64.pow(len as u32 - 1)
        };
        let hi_len = 10u64.pow(len as u32) - 1;
        let (a, b) = (min.max(lo_len), max.min(hi_len));
        if a > b {
            continue;
        }
        let lo = format!("{a:0len$}");
        let hi = format!("{b:0len$}");
        fixed_range(nfa, zeros, e, lo.as_bytes(), hi.as_bytes());
    }
}

/// Equal-length digit strings between `lo` and `hi` inclusive. Linear in the length for each
/// boundary path (full `0..9` tails become a plain chain), so quadratic overall.
fn fixed_range(nfa: &mut Nfa, s: u32, e: u32, lo: &[u8], hi: &[u8]) {
    if lo.is_empty() {
        nfa.add_epsilon(s, e);
        return;
    }
    if lo.iter().all(|&b| b == b'0') && hi.iter().all(|&b| b == b'9') {
        let mut cur = s;
        for _ in 0..lo.len() {
            let m = nfa.add_state();
            nfa.add_range(cur, '0' as u32, '9' as u32, m);
            cur = m;
        }
        nfa.add_epsilon(cur, e);
        return;
    }
    let (l, h) = (lo[0] as u32, hi[0] as u32);
    let rest = lo.len() - 1;
    if l == h {
        let m = nfa.add_state();
        nfa.add_char(s, l, m);
        fixed_range(nfa, m, e, &lo[1..], &hi[1..]);
        return;
    }
    let nines = vec![b'9'; rest];
    let zeros = vec![b'0'; rest];
    let m = nfa.add_state();
    nfa.add_char(s, l, m);
    fixed_range(nfa, m, e, &lo[1..], &nines);
    if l + 1 < h {
        let m = nfa.add_state();
        nfa.add_range(s, l + 1, h - 1, m);
        fixed_range(nfa, m, e, &zeros, &nines);
    }
    let m = nfa.add_state();
    nfa.add_char(s, h, m);
    fixed_range(nfa, m, e, &zeros, &hi[1..]);
}

#[cfg(test)]
mod tests {
    use super::super::Automaton;
    use super::super::dfa::DEFAULT_WORK_LIMIT;
    use super::*;

    fn re(p: &str) -> Dfa {
        compile(p, ALL, false, DEFAULT_WORK_LIMIT).unwrap_or_else(|e| panic!("{p}: {e}"))
    }

    fn syntax_err(p: &str, flags: u32) -> String {
        match compile(p, flags, false, DEFAULT_WORK_LIMIT) {
            Err(RegexpError::Syntax(s)) => s,
            other => panic!("expected syntax error for {p:?}, got {other:?}"),
        }
    }

    #[test]
    fn basics() {
        let d = re("ab+c?");
        assert!(d.matches(b"ab"));
        assert!(d.matches(b"abbbc"));
        assert!(!d.matches(b"ac"));
        let d = re("a.c");
        assert!(d.matches("a日c".as_bytes()));
        assert!(!d.matches(b"ac"));
        let d = re("(foo|bar)baz");
        assert!(d.matches(b"foobaz") && d.matches(b"barbaz") && !d.matches(b"baz"));
        let d = re("a{2,3}");
        assert!(!d.matches(b"a") && d.matches(b"aa") && d.matches(b"aaa") && !d.matches(b"aaaa"));
        let d = re("a{2,}");
        assert!(!d.matches(b"a") && d.matches(b"aaaaa"));
        let d = re("a{0}");
        assert!(d.matches(b"") && !d.matches(b"a"));
        let d = re("[a-c]x[^a-c]");
        assert!(d.matches(b"bxd") && !d.matches(b"bxa") && d.matches("bx日".as_bytes()));
        let d = re(r"\d+\.\w");
        assert!(d.matches(b"12.a") && !d.matches(b"12xa"));
        let d = re("\"a.b\"");
        assert!(d.matches(b"a.b") && !d.matches(b"axb"));
        let d = re("@");
        assert!(d.matches(b"") && d.matches(b"anything"));
        assert!(re("#").is_empty_language());
        let d = re("@&.*b.*&.{2}");
        assert!(d.matches(b"ab") && d.matches(b"bb") && !d.matches(b"abc") && !d.matches(b"aa"));
        assert!(re("").matches(b""));
        assert!(re("()").matches(b""));
        // Like Lucene, an empty alternative is a syntax error.
        assert_eq!(syntax_err("a|", ALL), "unexpected end-of-string");
    }

    #[test]
    fn intervals() {
        let d = re("<5-100>");
        for (s, want) in [
            ("5", true),
            ("05", true),
            ("100", true),
            ("0100", true),
            ("4", false),
            ("101", false),
            ("50", true),
            ("", false),
        ] {
            assert_eq!(d.matches(s.as_bytes()), want, "{s}");
        }
        let d = re("<010-120>");
        for (s, want) in [
            ("010", true),
            ("10", false),
            ("099", true),
            ("120", true),
            ("121", false),
            ("0010", false),
        ] {
            assert_eq!(d.matches(s.as_bytes()), want, "{s}");
        }
        let d = re("x<9-1>");
        assert!(d.matches(b"x5"));
    }

    #[test]
    fn collapses_stacked_quantifiers_like_elasticsearch() {
        for (a, b) in [
            ("a+*", "a*"),
            ("a++", "a+"),
            ("a??", "a?"),
            ("a+?+", "a*"),
            ("a*b?+c", "a*b*c"),
            ("\\+*", "\\+*"),
            ("\\**", "\\**"),
            ("[+*?]+*", "[+*?]*"),
            ("\"a++\"?*", "\"a++\"*"),
            ("(ab)+*?", "(ab)*"),
            ("a\\", "a\\"),
            ("", ""),
            ("日+?", "日*"),
        ] {
            assert_eq!(collapse_consecutive_quantifiers(a), b, "{a}");
        }
    }

    #[test]
    fn case_insensitive() {
        let d = compile("Ab[c]\"dE\"", ALL, true, DEFAULT_WORK_LIMIT).unwrap();
        assert!(d.matches(b"aBCde") && d.matches(b"ABcDE"));
    }

    #[test]
    fn flags_disable_operators() {
        let d = compile("a&b", NONE, false, DEFAULT_WORK_LIMIT);
        // Without INTERSECTION, '&' is an ordinary character.
        assert!(d.unwrap().matches(b"a&b"));
        assert!(
            compile("@", NONE, false, DEFAULT_WORK_LIMIT)
                .unwrap()
                .matches(b"@")
        );
    }

    #[test]
    fn errors_match_lucene() {
        assert_eq!(syntax_err("(a", ALL), "expected ')' at position 2");
        assert_eq!(
            syntax_err("a)", ALL),
            "end-of-string expected at position 1"
        );
        assert_eq!(syntax_err("[ab", ALL), "expected ']' at position 3");
        assert_eq!(syntax_err("a{", ALL), "integer expected at position 2");
        assert_eq!(syntax_err("a{2", ALL), "expected '}' at position 3");
        assert_eq!(
            syntax_err("a{3,2}", ALL),
            "invalid repetition range(out of order): 3..2"
        );
        assert_eq!(
            syntax_err("[z-a]", ALL),
            "invalid range: from (122) cannot be > to (97)"
        );
        assert_eq!(syntax_err(r"\p", ALL), "invalid character class \\112");
        assert_eq!(syntax_err("\\", ALL), "unexpected end-of-string");
        assert_eq!(syntax_err("<foo>", ALL), "'foo' not found");
        assert_eq!(
            syntax_err("<1-x>", ALL),
            "interval syntax error at position 4"
        );
        assert_eq!(syntax_err("\"ab", ALL), "expected '\"' at position 3");
        assert_eq!(syntax_err("日(", ALL), "unexpected end-of-string");
    }

    #[test]
    fn too_complex() {
        let e = compile("[ac]*a[ac]{50,200}", ALL, false, DEFAULT_WORK_LIMIT).unwrap_err();
        assert!(matches!(e, RegexpError::TooComplex(_)), "{e:?}");
    }

    /// Huge counted repetitions fail during construction, before allocating the unrolled NFA
    /// (a{0,2147483647} used to exhaust memory and abort the process).
    #[test]
    fn huge_repetitions_fail_fast() {
        for p in [
            "a{0,2147483647}",
            "a{2147483647}",
            "a{2000000}",
            "a{1000000}",
            "((a{1000}){1000}){1000}",
            "(a|b){1000}{1000}",
            "[a-z]{100}{100}{100}{100}",
            "(\"abcdefghij\"{100000})",
            "(a{1000}){1000}&b",
            // Independent cycles: each operand is small, the product is a billion states.
            "(.{1009})*&(.{1013})*&(.{1019})*",
        ] {
            let (e, cpu) = search_test_support::cpu_time(|| compile(p, ALL, false, DEFAULT_WORK_LIMIT).unwrap_err());
            assert!(matches!(e, RegexpError::TooComplex(_)), "{p}: {e:?}");
            assert!(e.to_string().starts_with("Determinizing automaton with "), "{e}");
            // A guard against unbounded work (minutes before the work limit), not a benchmark:
            // CPU time, which a loaded host doesn't stretch (6.2 s of wall time at load 35).
            assert!(cpu.as_secs() < 30, "{p} took {cpu:?} of CPU");
        }
    }

    /// Long deterministic chains cost Lucene no determinization effort (`determinize` returns
    /// deterministic automata unchanged), so Elasticsearch accepts them whatever the work limit.
    #[test]
    fn long_deterministic_repeats_are_not_too_complex() {
        for (p, len) in [("a{100000}", 100_000usize), ("(ab){50000}", 100_000)] {
            let d = compile(p, ALL, false, DEFAULT_WORK_LIMIT).unwrap_or_else(|e| panic!("{p}: {e}"));
            let s: String = "ab".chars().cycle().take(len).collect();
            let s = if p.starts_with('a') { "a".repeat(len) } else { s };
            assert!(d.matches(s.as_bytes()), "{p}");
            assert!(!d.matches(format!("{s}a").as_bytes()) || p == "a{0,100000}", "{p}");
        }
        let d = compile("a{0,100000}", ALL, false, DEFAULT_WORK_LIMIT).unwrap();
        assert!(d.matches(b"") && d.matches("a".repeat(100_000).as_bytes()));
        assert!(!d.matches("a".repeat(100_001).as_bytes()));
        // Nondeterminism anywhere still pays for every state (Lucene's whole-automaton check).
        let e = compile("a{100000}|ab", ALL, false, DEFAULT_WORK_LIMIT).unwrap_err();
        assert!(matches!(e, RegexpError::TooComplex(_)), "{e:?}");
        // The work limit still applies to the deterministic part's neighbours below the budget.
        assert!(compile("a{40000}|ab", ALL, false, DEFAULT_WORK_LIMIT).is_ok());
    }

    /// Runs `f` on a thread with the stack rolld's workers have (tokio's 2 MiB): a pattern that
    /// recursed once a character would overflow it and abort the process, which no test
    /// harness catches, so this passing is the proof.
    fn on_a_worker_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        std::thread::Builder::new().stack_size(2 << 20).spawn(f).unwrap().join().unwrap()
    }

    /// A pattern nested past [`MAX_NESTING`] is refused as a syntax error, whatever makes the
    /// nesting (groups, `~`, stacked operators) and however long it is: the parser and the
    /// builder never recurse deeper than the limit. Elasticsearch 9.5.5 exits on these.
    #[test]
    fn nesting_past_the_limit_is_refused_without_recursing() {
        on_a_worker_stack(|| {
            let n = 200_000;
            for (what, p) in [
                ("groups", format!("{}a{}", "(".repeat(n), ")".repeat(n))),
                ("groups never closed", "(".repeat(n)),
                ("complements", format!("{}a", "~".repeat(n))),
                ("optional operators", format!("a{}", "?".repeat(n))),
                ("counted operators", format!("a{}", "{1}".repeat(n))),
                ("mixed operators", format!("a{}", "+?*{2}".repeat(n))),
                ("groups and operators", format!("{}a{}", "(".repeat(MAX_NESTING), ")?".repeat(MAX_NESTING))),
                ("an operator over a tree at the limit", format!("{}a{}?", "(~".repeat(MAX_NESTING - 1), ")".repeat(MAX_NESTING - 1))),
            ] {
                let e = syntax_err(&p, ALL);
                assert!(e.starts_with(&format!("regular expression nests more than {MAX_NESTING} levels at position ")), "{what}: {e}");
            }
            // At the limit: parsed, built, matched, cloned, compared and dropped.
            let groups = format!("{}a{}", "(".repeat(MAX_NESTING), ")".repeat(MAX_NESTING));
            assert!(re(&groups).matches(b"a") && !re(&groups).matches(b"aa"));
            let high = format!("a{}", "?".repeat(MAX_NESTING - 1));
            assert!(re(&high).matches(b"a") && re(&high).matches(b""));
            let tree = parse(&high, ALL, false).unwrap();
            assert_eq!(tree.clone(), tree);
            let complements = format!("{}a", "~".repeat(MAX_NESTING - 1));
            assert_eq!(re(&complements).matches(b"a"), MAX_NESTING % 2 == 1);
            let alternating = format!("{}a{}", "(~".repeat(MAX_NESTING - 1), ")".repeat(MAX_NESTING - 1));
            assert!(parse(&alternating, ALL, false).is_ok());
        });
    }

    /// A run of `|`, `&` or plain characters is a list: as long as the budget lets it be, at no
    /// cost in stack. (Each was a tree as deep as it was long: 10,000 characters overflowed.)
    #[test]
    fn long_runs_are_parsed_built_and_dropped_in_loops() {
        on_a_worker_stack(|| {
            let literal = "a".repeat(150_000);
            let d = re(&literal);
            assert!(d.matches(literal.as_bytes()) && !d.matches(&literal.as_bytes()[1..]));
            let alternatives = vec!["ab"; 20_000].join("|");
            assert!(matches!(parse(&alternatives, ALL, false).unwrap(), Node::Union(ref v) if v.len() == 20_000));
            let d = re(&alternatives);
            assert!(d.matches(b"ab") && !d.matches(b"a"));
            let operands = vec!["a.*"; 2_000].join("&");
            assert!(matches!(parse(&operands, ALL, false).unwrap(), Node::Intersection(ref v) if v.len() == 2_000));
            assert!(re(&operands).matches(b"abc"));
            // Past the budget: refused, not overflowed.
            for p in ["a".repeat(2_000_000), vec!["a"; 500_000].join("|")] {
                assert!(matches!(compile(&p, ALL, false, DEFAULT_WORK_LIMIT), Err(RegexpError::TooComplex(_))), "{} characters", p.len());
            }
            // Half a million operands of `&` are one small product at a time: built, in a loop.
            let d = re(&vec!["a"; 500_000].join("&"));
            assert!(d.matches(b"a") && !d.matches(b"aa"));
            // A tree made by hand, a million nodes high, drops in a loop too.
            let mut tall = Node::Char('a' as u32);
            for _ in 0..1_000_000 {
                tall = Node::Optional(Box::new(tall));
            }
            drop(tall);
        });
    }

    /// A caller's own budget is enforced while the automaton is built, not once it is: each of
    /// these took seconds and hundreds of megabytes before it was measured and thrown away.
    #[test]
    fn a_callers_budget_stops_a_build_as_it_grows() {
        let small = Budget { states: 100_000, transitions: 400_000, table_bytes: 1 << 20 };
        // A class of forty ranges, 11,000 times: few states, 440,000 transitions.
        let ranges: String = (0..40).map(|i| char::from_u32(0x4E00 + 2 * i).unwrap()).collect();
        let wide = format!("[{ranges}]{{11000}}");
        for p in [".{190000}", "a{60000}", "(a{600})*&(a{601})*", "~(a{50000})", wide.as_str(), ".*a.{15}", "(a*){60000}"] {
            let (e, cpu) = search_test_support::cpu_time(|| compile_within(p, ALL, false, DEFAULT_WORK_LIMIT, &small).unwrap_err());
            assert!(matches!(e, RegexpError::TooComplex(_)), "{p}: {e:?}");
            assert!(cpu.as_secs() < 5, "{p} took {cpu:?} of CPU");
        }
        // The table is sized before it is allocated: 3,000 characters of three bytes each are
        // 9,000 states of dozens of byte classes.
        let cjk: String = (0..3_000).map(|i| char::from_u32(0x4E00 + i).unwrap()).collect();
        assert!(matches!(compile_within(&cjk, ALL, false, DEFAULT_WORK_LIMIT, &small), Err(RegexpError::TooComplex(_))));
        assert!(compile(&cjk, ALL, false, DEFAULT_WORK_LIMIT).is_ok());
        // What fits is built as before.
        for (p, yes, no) in [("a{1000}", "a".repeat(1000), "a".repeat(999)), ("(logs|metrics)-.*&~(.*-secret)", "logs-x".to_string(), "logs-secret".to_string())] {
            let d = compile_within(p, ALL, false, DEFAULT_WORK_LIMIT, &small).unwrap();
            assert!(d.matches(yes.as_bytes()) && !d.matches(no.as_bytes()), "{p}");
        }
        // The complement of a long chain is linear now (it was 22 s for 50,000 states).
        let (d, cpu) = search_test_support::cpu_time(|| compile("~(a{50000})", ALL, false, DEFAULT_WORK_LIMIT).unwrap());
        assert!(d.matches(b"a") && !d.matches("a".repeat(50_000).as_bytes()));
        assert!(cpu.as_secs() < 10, "{cpu:?} of CPU");
    }

    #[test]
    fn wide_intervals_stay_small() {
        let (d, cpu) = search_test_support::cpu_time(|| compile("<0-2147483647>", ALL, false, DEFAULT_WORK_LIMIT).unwrap());
        for (s, m) in [("0", true), ("2147483647", true), ("002147483647", true), ("2147483648", false), ("x", false)] {
            assert_eq!(d.matches(s.as_bytes()), m, "{s}");
        }
        let (d, cpu2) = search_test_support::cpu_time(|| compile("<0000000001-2147483647>", ALL, false, DEFAULT_WORK_LIMIT).unwrap());
        for (s, m) in [("0000000001", true), ("0999999999", true), ("1999999999", true), ("2147483647", true),
                       ("0000000000", false), ("2147483648", false), ("1", false)] {
            assert_eq!(d.matches(s.as_bytes()), m, "{s}");
        }
        assert!((cpu + cpu2).as_millis() < 2000, "{cpu:?} and {cpu2:?} of CPU");
    }
}
