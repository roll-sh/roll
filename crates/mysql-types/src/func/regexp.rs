//! REGEXP and its functions, on the `regex` crate: its time grows with the text's length, never
//! with the pattern's twists. MySQL's are ICU's; what only a matcher that tries can do (looking
//! around, back references, atomic groups) is [`super::look`]'s, which has a bound on its steps.

use super::look::{Budget, Look};
use super::op::boolean;
use super::pike::{NOWHERE, Pike, Small, small};
use super::string::{int, small_int, string, text, too_long};
use super::{Call, Def, def};
use crate::cast::{self, Utf8};
use crate::charset::Charset;
use crate::env::Env;
use crate::error::{Error, Result};
use crate::types::Kind;
use crate::value::Value;
use crate::work::{Held, Work};
use regex_automata::Input;
use regex_automata::meta::{Config, Regex};
use regex_automata::util::syntax;
use regex_syntax::hir::{Hir, HirKind};
use std::sync::{Arc, OnceLock};

pub(super) static DEFS: &[Def] = &[
    def("regexp", 2, 2, like_type, matches),
    def("rlike", 2, 2, like_type, matches),
    def("regexp_like", 2, 3, like_type, matches),
    def("regexp_instr", 2, 6, |c, e| { small_int::<21>(c, e)?; bind(c, 5, e) }, instr),
    def("regexp_substr", 2, 5, |c, e| { bind(c, 4, e)?; let (n, k) = (cast::text_width(c.arg(0)), c.collation); string(c, n, k) }, substr),
    def("regexp_replace", 3, 6, |c, e| { bind(c, 5, e)?; let k = c.collation; super::string::capped(c, u32::MAX, k) }, replace),
];

/// Bytes of a pattern, and what one may take compiled.
const PATTERN: usize = 64 << 10;
pub(super) const SIZE: usize = 8 << 20;
/// What the crate keeps beside a pattern of the states it met in texts, once for each direction.
const CACHE: usize = 256 << 10;

/// The crate's search can't be ended in the middle, and at its slowest it looks at each of a pattern's
/// places for each byte of the text, about 10 ns each (measured: `[ab]*a[ab]{30}c`, `\\w{100}z` in Greek).
/// Where that could be more than this, some 90 ms, [`Pike`] is asked, which counts its steps and finds the same.
const TOO_LONG: usize = 8 << 20;
/// For a pattern whose whole automaton is small it is one step a byte, however many places it has.
const FAR: usize = 32 << 20;

/// Runs `f`, which goes through a pattern, on stack enough for its groups in groups and repetitions of repetitions. The
/// crate takes up to 250 levels, each of them some 18 KB of its frames, unoptimised.
pub(super) fn roomy<T>(pattern: &str, f: impl FnOnce() -> T) -> T {
    let least = (128 << 10) + pattern.len().min(250) * if cfg!(debug_assertions) { 36 << 10 } else { 12 << 10 };
    stacker::maybe_grow(least, least + (64 << 10), f)
}

/// About how many places a pattern has.
fn states(h: &Hir) -> usize {
    match h.kind() {
        HirKind::Empty | HirKind::Look(_) => 1,
        HirKind::Literal(l) => l.0.len(),
        HirKind::Class(_) => 4,
        HirKind::Repetition(r) => states(&r.sub).saturating_mul(r.max.unwrap_or(r.min).max(1) as usize),
        HirKind::Capture(c) => states(&c.sub),
        HirKind::Concat(all) | HirKind::Alternation(all) => all.iter().map(states).fold(0, usize::saturating_add),
    }
}

fn like_type(c: &mut Call, env: &Env) -> Result<()> {
    c.ty = boolean();
    bind(c, 2, env)
}

/// `flags` is where the match type is among the arguments. A constant pattern is compiled once.
fn bind(c: &mut Call, flags: usize, env: &Env) -> Result<()> {
    c.mix_args(&[0, 1], env)?;
    // Bytes and text don't match each other; a BINARY(n) does.
    let bytes = |i: usize| c.arg(i).is_binary() && c.arg(i).kind != Kind::Char;
    if c.arg(0).is_string() && c.arg(1).is_string() && bytes(0) != c.arg(1).is_binary() && (bytes(0) || !c.arg(0).is_binary()) {
        let name = if c.def.name.contains('_') { c.def.name } else { "regexp_like" };
        return Err(Error::new(3995, format!("Character set '{}' cannot be used in conjunction with '{}' in call to {name}.", c.arg(0).charset().name(), c.arg(1).collation.name())));
    }
    let constant = |i: usize| c.args.get(i).is_none_or(|a| a.value.as_ref().is_some_and(|v| !v.is_null()));
    if !constant(1) || !constant(flags) {
        return Ok(());
    }
    let values: Vec<Value> = c.args.iter().map(|a| a.value.clone().unwrap_or_default()).collect();
    c.data = Some(Arc::new(compile(c, &values, flags, &mut env.clone())?));
    Ok(())
}

pub(super) struct Pattern {
    /// `None` for one only [`Look`] can do.
    plain: Option<Regex>,
    states: usize,
    text: String,
    fold: bool,
    dot: bool,
    multi: bool,
    look: Option<Look>,
    pike: OnceLock<Pike>,
    /// Asked when a text is long enough for it to matter.
    small: OnceLock<Small>,
    /// What it takes of its statement's memory.
    _held: Held,
}

/// The matcher for one text.
#[derive(Clone, Copy)]
enum Matcher<'a> {
    /// With its states.
    Plain(&'a Regex, usize),
    Pike(&'a Pike),
    Look(&'a Look),
}

/// Where the whole match and each group is.
type Groups = Vec<Option<(usize, usize)>>;

impl Pattern {
    /// One of the crate's own syntax, or what the crate says is wrong with it. 3698 for a pattern longer than
    /// [`PATTERN`], or that takes more than `room` compiled.
    pub fn plain(pattern: &str, flags: (bool, bool, bool), room: usize, work: &Work) -> Result<Result<Pattern, String>> {
        roomy(pattern, || Pattern::plain_here(pattern, flags, room, work))
    }

    fn plain_here(pattern: &str, (fold, dot, multi): (bool, bool, bool), room: usize, work: &Work) -> Result<Result<Pattern, String>> {
        if pattern.len() > PATTERN {
            return Err(too_large());
        }
        let _tree = work.take(pattern.len() * 128)?;
        let syntax = syntax::Config::new().case_insensitive(fold).dot_matches_new_line(dot).multi_line(multi);
        let tree = match syntax::parse_with(pattern, &syntax) {
            Ok(t) => t,
            Err(e) => return Ok(Err(e.to_string())),
        };
        // One near the limit takes some hundred milliseconds.
        if states(&tree) > 64 {
            work.aside()?;
        }
        let config = Config::new().nfa_size_limit(Some(room)).hybrid_cache_capacity(CACHE);
        let r = Regex::builder().configure(config).build_from_hir(&tree).map_err(|_| too_large())?;
        let _held = work.take(pattern.len() + r.memory_usage() + 2 * CACHE)?;
        Ok(Ok(Pattern { plain: Some(r), states: states(&tree), text: pattern.into(), fold, dot, multi, look: None, pike: OnceLock::new(), small: OnceLock::new(), _held }))
    }

    pub fn is_match(&self, s: &str, work: &mut Work) -> Result<bool> {
        match self.of(s, false)? {
            Matcher::Plain(r, states) => {
                work.step(1 + states.saturating_mul(s.len()))?;
                Ok(r.is_match(s))
            }
            Matcher::Pike(p) => Ok(p.find(s, 0, 0, work)?.is_some()),
            r => Ok(r.find(s, 0, &mut Budget::new(s, work))?.is_some()),
        }
    }

    /// `groups`: they are asked for too, and not only where a match is.
    fn of(&self, s: &str, groups: bool) -> Result<Matcher<'_>> {
        if let Some(l) = &self.look {
            return Ok(Matcher::Look(l));
        }
        if let Some(r) = &self.plain {
            let walks = || (!groups || r.captures_len() == 1) && s.len() <= FAR && match self.small.get_or_init(|| small(&self.text, (self.fold, self.dot, self.multi))) {
                Small::Never => false,
                Small::InAscii => s.is_ascii(),
                Small::Always => true,
            };
            if self.states.saturating_mul(s.len()) <= TOO_LONG || walks() {
                return Ok(Matcher::Plain(r, self.states));
            }
        }
        if self.pike.get().is_none() {
            let _ = self.pike.set(Pike::new(&self.text, self.fold, self.dot, self.multi)?);
        }
        Ok(Matcher::Pike(self.pike.get().expect("it was just made")))
    }
}

impl Matcher<'_> {
    /// The first match from `at` on.
    fn find(self, s: &str, at: usize, budget: &mut Budget<'_>) -> Result<Option<(usize, usize)>> {
        Ok(match self {
            Matcher::Plain(r, states) => {
                budget.work.step(1 + states.saturating_mul(s.len() - at))?;
                r.find(Input::new(s).range(at..)).map(|m| (m.start(), m.end()))
            }
            Matcher::Pike(p) => p.find(s, at, 2, budget.work)?.map(|m| (m[0], m[1])),
            Matcher::Look(l) => l.find(s, at, budget)?.and_then(|g| g[0]),
        })
    }

    fn groups(self, s: &str, at: usize, budget: &mut Budget<'_>) -> Result<Option<Groups>> {
        Ok(match self {
            Matcher::Plain(r, states) => {
                if r.captures_len() == 1 {
                    return Ok(self.find(s, at, budget)?.map(|m| vec![Some(m)]));
                }
                budget.work.step(1 + states.saturating_mul(s.len() - at))?;
                let mut c = r.create_captures();
                // The crate may keep all groups for each of its states.
                let _held = budget.work.take(r.memory_usage().saturating_mul(c.group_info().slot_len()))?;
                r.captures(Input::new(s).range(at..), &mut c);
                c.is_match().then(|| c.iter().map(|g| g.map(|g| (g.start, g.end))).collect())
            }
            Matcher::Pike(p) => p.find(s, at, p.slots(), budget.work)?.map(|m| m.chunks(2).map(|g| (g[1] != NOWHERE).then_some((g[0], g[1]))).collect()),
            Matcher::Look(l) => l.find(s, at, budget)?,
        })
    }

    /// The `n`th match from `from` on, the first being 1. The pattern sees what is before it.
    fn nth(self, s: &str, from: usize, n: usize, work: &mut Work) -> Result<Option<(usize, usize)>> {
        let mut budget = Budget::new(s, work);
        let mut at = from;
        for i in 1.. {
            let Some(m) = self.find(s, at, &mut budget)? else { break };
            if i == n {
                return Ok(Some(m));
            }
            match after(s, m) {
                Some(next) => at = next,
                None => break,
            }
        }
        Ok(None)
    }
}

/// Where to look on: past a match of nothing by a character. `None` at the end.
fn after(s: &str, m: (usize, usize)) -> Option<usize> {
    if m.1 > m.0 { Some(m.1) } else { s[m.1..].chars().next().map(|c| m.1 + c.len_utf8()) }
}

fn too_large() -> Error {
    Error::new(3698, "Overflow in the regular expression backtrack stack.")
}

/// `text` is what the crate says of a pattern it can't read.
fn bad(text: &str, pattern: &str) -> Error {
    let says = |w: &str| text.contains(w);
    let (code, message): (u16, &str) = if says("unclosed group") || says("unopened group") {
        (3691, "Mismatched parenthesis in regular expression.")
    } else if says("unclosed character class") {
        (3696, "The regular expression contains an unclosed bracket expression.")
    } else if says("unrecognized escape") || says("incomplete escape") {
        (3689, "Unrecognized escape sequence in regular expression.")
    } else if says("invalid repetition count range") {
        (3693, "The maximum is less than the minumum in a {min,max} interval.")
    } else if says("invalid character class range") {
        (3697, "The regular expression contains an [x-y] character range where x comes after y.")
    } else if says("repetition") && says("too big") {
        (3694, "Number is too big in regular expression.")
    } else {
        let line = pattern.matches('\n').count() + 1;
        return Error::new(3688, format!("Syntax error in regular expression on line {line}, character {}.", place(text)));
    };
    Error::new(code, message)
}

/// Where the crate's message points its caret.
fn place(text: &str) -> usize {
    text.lines().find(|l| l.trim_start().starts_with('^')).map_or(1, |l| l.len() - l.trim_start().len() - 3)
}

fn compile(c: &Call, a: &[Value], flags: usize, env: &mut Env) -> Result<Pattern> {
    let b = text(c, a, 1, env)?;
    let pattern = as_utf8(c, &b, env)?;
    if pattern.is_empty() {
        return Err(Error::new(3685, "Illegal argument to a regular expression."));
    }
    let name = c.collation.name();
    let (mut fold, mut dot, mut multi) = (name.ends_with("_ci"), false, false);
    if a.len() > flags {
        for f in String::from_utf8_lossy(&cast::text_of(&a[flags], c.arg(flags), env)?).chars() {
            match f {
                'c' => fold = false,
                'i' => fold = true,
                'm' => multi = true,
                'n' => dot = true,
                'u' => {}
                _ => return Err(Error::new(1210, format!("Incorrect arguments to {}", if c.def.name.contains('_') { c.def.name } else { "regexp_like" }))),
            }
        }
    }
    let e = match Pattern::plain(&pattern, (fold, dot, multi), SIZE, &env.work)? {
        Ok(p) => return Ok(p),
        Err(e) => e,
    };
    let tries = e.contains("look-around") || e.contains("backreferences") || e.contains("unrecognized flag") && pattern.contains("(?>");
    if !tries {
        return Err(bad(&e, &pattern));
    }
    let look = Look::new(&pattern, fold, dot, multi)?;
    let _held = env.work.take(look.size())?;
    Ok(Pattern { plain: None, states: 0, text: String::new(), fold, dot, multi, look: Some(look), pike: OnceLock::new(), small: OnceLock::new(), _held })
}

fn with<T>(c: &Call, a: &[Value], flags: usize, env: &mut Env, f: impl FnOnce(&Pattern, &mut Env) -> Result<T>) -> Result<T> {
    match c.data::<Pattern>() {
        Some(r) => f(r, env),
        None => {
            let r = compile(c, a, flags, env)?;
            // (Compiling isn't in steps, and may be done for each row.)
            env.work.ask()?;
            f(&r, env)
        }
    }
}

fn matches(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let b = text(c, a, 0, env)?;
    let s = as_utf8(c, &b, env)?;
    with(c, a, 2, env, |r, env| r.is_match(&s, &mut env.work).map(Value::bool))
}

/// The start position (argument `i`) as a byte offset; 3686 past the text.
fn start(c: &Call, a: &[Value], i: usize, s: &str, env: &mut Env) -> Result<usize> {
    if a.len() <= i {
        return Ok(0);
    }
    let n = int(c, a, i, env)?;
    let bounds = || Error::new(3686, "Index out of bounds in regular expression search.");
    if n < 1 {
        return Err(if n == 0 { bounds() } else { Error::new(1210, format!("Incorrect arguments to {}", c.def.name)) });
    }
    if n == 1 {
        return Ok(0);
    }
    s.char_indices().map(|x| x.0).chain([s.len()]).nth(n as usize - 1).ok_or_else(bounds)
}

fn occurrence(c: &Call, a: &[Value], i: usize, least: i64, env: &mut Env) -> Result<usize> {
    Ok(if a.len() > i { int(c, a, i, env)?.max(least) as usize } else { least as usize })
}

fn instr(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let b = text(c, a, 0, env)?;
    let s = as_utf8(c, &b, env)?;
    let from = start(c, a, 2, &s, env)?;
    let n = occurrence(c, a, 3, 1, env)?;
    let end = if a.len() > 4 { int(c, a, 4, env)? } else { 0 };
    if !(0..=1).contains(&end) {
        return Err(Error::new(1210, "Incorrect arguments to regexp_instr: return_option must be 1 or 0."));
    }
    with(c, a, 5, env, |r, env| {
        // Of the three only this one takes the text to begin at the position.
        let hit = r.of(&s, false)?.nth(&s[from..], 0, n, &mut env.work)?;
        Ok(Value::Int(hit.map_or(0, |m| s[..from + if end == 1 { m.1 } else { m.0 }].chars().count() as i64 + 1)))
    })
}

fn substr(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let b = text(c, a, 0, env)?;
    let s = as_utf8(c, &b, env)?;
    let from = start(c, a, 2, &s, env)?;
    let n = occurrence(c, a, 3, 1, env)?;
    with(c, a, 4, env, |r, env| Ok(r.of(&s, false)?.nth(&s, from, n, &mut env.work)?.map_or(Value::Null, |m| Value::bytes(c.collation.charset().encode(&s[m.0..m.1])))))
}

fn replace(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (b, to) = (text(c, a, 0, env)?, text(c, a, 2, env)?);
    let (s, to) = (as_utf8(c, &b, env)?, as_utf8(c, &to, env)?);
    let from = start(c, a, 3, &s, env)?;
    // 0 is every occurrence.
    let only = occurrence(c, a, 4, 0, env)?;
    let out = with(c, a, 5, env, |r, env| {
        let r = r.of(&s, true)?;
        let most = env.max_allowed_packet;
        let mut budget = Budget::new(&s, &mut env.work);
        let mut out = String::new();
        grow(&mut out, &s[..from], budget.work)?;
        let mut done = from;
        let mut next = Some(from);
        for i in 1.. {
            let Some(m) = next.map(|at| r.groups(&s, at, &mut budget)).transpose()?.flatten() else { break };
            let whole = m[0].expect("a match is somewhere");
            next = after(&s, whole);
            if only != 0 && i != only {
                continue;
            }
            grow(&mut out, &s[done..whole.0], budget.work)?;
            expand(&to, &s, &m, &mut out, budget.work)?;
            done = whole.1;
            if out.len() > most || only != 0 {
                break;
            }
        }
        grow(&mut out, &s[done..], budget.work)?;
        Ok(out)
    })?;
    // Its own character set's bytes count.
    let cs = c.collation.charset();
    let _held = env.work.take(out.len())?;
    let out = if cs == Charset::Utf8mb4 { out.into_bytes() } else { cs.encode(&out) };
    Ok(if too_long(c, out.len(), env)? { Value::Null } else { Value::bytes(out) })
}

/// More of the result.
fn grow(out: &mut String, more: &str, work: &mut Work) -> Result<()> {
    out.reserve_exact(work.room(out.len(), out.capacity(), more.len())?);
    out.push_str(more);
    Ok(())
}

fn as_utf8<'a>(c: &Call, b: &'a [u8], env: &Env) -> Result<Utf8<'a>> {
    cast::in_utf8(b, c.collation.charset(), env)
}

/// `$1` is a group, `\$` a dollar sign.
fn expand(to: &str, s: &str, m: &Groups, out: &mut String, work: &mut Work) -> Result<()> {
    // What isn't a group is no longer than it stands there.
    out.reserve_exact(work.room(out.len(), out.capacity(), to.len())?);
    let mut chars = to.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => out.extend(chars.next()),
            '$' => {
                let Some(d) = chars.peek().and_then(|c| c.to_digit(10)) else {
                    return Err(Error::new(3700, "A capture group has an invalid name."));
                };
                chars.next();
                let mut n = d as usize;
                if n >= m.len() {
                    return Err(Error::new(3686, "Index out of bounds in regular expression search."));
                }
                // As many digits as still name a group.
                while let Some(d) = chars.peek().and_then(|c| c.to_digit(10)).filter(|d| n * 10 + (*d as usize) < m.len()) {
                    n = n * 10 + d as usize;
                    chars.next();
                }
                grow(out, m[n].map_or("", |g| &s[g.0..g.1]), work)?;
                out.reserve_exact(work.room(out.len(), out.capacity(), chars.size_hint().0)?);
            }
            c => out.push(c),
        }
    }
    Ok(())
}
