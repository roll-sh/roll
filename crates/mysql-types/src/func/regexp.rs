//! REGEXP and its functions, on the `regex` crate: its time grows with the text's length, never
//! with the pattern's twists. MySQL's are ICU's; what only a matcher that tries can do (looking
//! around, back references, atomic groups) is [`super::look`]'s, which has a bound on its steps.

use super::look::{Budget, Look};
use super::op::boolean;
use super::string::{int, small_int, string, text, too_long};
use super::{Call, Def, def};
use crate::cast::{self, Utf8};
use crate::charset::Charset;
use crate::env::Env;
use crate::error::{Error, Result};
use crate::types::Kind;
use crate::value::Value;
use regex::{Regex, RegexBuilder};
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

/// A compiled pattern takes this much memory at most.
const SIZE: usize = 8 << 20;

/// The crate's search can't be ended in the middle, and at its slowest it looks at each of a pattern's
/// places for each byte of the text. Where that would be more than this (a few seconds), the matcher that
/// counts its steps is asked.
pub(super) const TOO_LONG: usize = 1 << 30;

/// About how many places a pattern has.
pub(super) fn states(pattern: &str) -> usize {
    fn of(h: &Hir) -> usize {
        match h.kind() {
            HirKind::Empty | HirKind::Look(_) => 1,
            HirKind::Literal(l) => l.0.len(),
            HirKind::Class(_) => 4,
            HirKind::Repetition(r) => of(&r.sub).saturating_mul(r.max.unwrap_or(r.min).max(1) as usize),
            HirKind::Capture(c) => of(&c.sub),
            HirKind::Concat(all) | HirKind::Alternation(all) => all.iter().map(of).fold(0, usize::saturating_add),
        }
    }
    regex_syntax::parse(pattern).map_or(usize::MAX, |h| of(&h))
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

struct Pattern {
    /// `None` for one only the other matcher can do.
    plain: Option<Regex>,
    states: usize,
    text: String,
    fold: bool,
    dot: bool,
    multi: bool,
    look: OnceLock<Look>,
}

/// The matcher for one text.
#[derive(Clone, Copy)]
enum Matcher<'a> {
    Plain(&'a Regex),
    Look(&'a Look),
}

/// Where the whole match and each group is.
type Groups = Vec<Option<(usize, usize)>>;

impl Pattern {
    fn of(&self, s: &str) -> Result<Matcher<'_>> {
        if let Some(r) = self.plain.as_ref().filter(|_| self.states.saturating_mul(s.len()) <= TOO_LONG) {
            return Ok(Matcher::Plain(r));
        }
        if self.look.get().is_none() {
            let _ = self.look.set(Look::new(&self.text, self.fold, self.dot, self.multi)?);
        }
        Ok(Matcher::Look(self.look.get().expect("it was just made")))
    }
}

impl Matcher<'_> {
    /// The first match from `at` on.
    fn find(self, s: &str, at: usize, budget: &mut Budget) -> Result<Option<(usize, usize)>> {
        Ok(match self {
            Matcher::Plain(r) => {
                budget.pass(s.len() - at)?;
                r.find_at(s, at).map(|m| (m.start(), m.end()))
            }
            Matcher::Look(l) => l.find(s, at, budget)?.and_then(|g| g[0]),
        })
    }

    fn groups(self, s: &str, at: usize, budget: &mut Budget) -> Result<Option<Groups>> {
        Ok(match self {
            Matcher::Plain(r) => {
                budget.pass(s.len() - at)?;
                r.captures_at(s, at).map(|c| c.iter().map(|g| g.map(|g| (g.start(), g.end()))).collect())
            }
            Matcher::Look(l) => l.find(s, at, budget)?,
        })
    }

    /// The `n`th match from `from` on, the first being 1. The pattern sees what is before it.
    fn nth(self, s: &str, from: usize, n: usize, env: &Env) -> Result<Option<(usize, usize)>> {
        let mut budget = Budget::new(s, env);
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

fn bad(e: &regex::Error, pattern: &str) -> Error {
    let text = e.to_string();
    let says = |w: &str| text.contains(w);
    if let regex::Error::CompiledTooBig(_) = e {
        return Error::new(3698, "Overflow in the regular expression backtrack stack.");
    }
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
        return Error::new(3688, format!("Syntax error in regular expression on line {line}, character {}.", place(&text)));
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
    let mut b = RegexBuilder::new(&pattern);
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
    b.case_insensitive(fold).dot_matches_new_line(dot).multi_line(multi).size_limit(SIZE).dfa_size_limit(SIZE);
    let made = |plain: Option<Regex>, look: OnceLock<Look>| Pattern { states: if plain.is_some() { states(&pattern) } else { 0 }, plain, text: pattern.to_string(), fold, dot, multi, look };
    b.build().map(|r| made(Some(r), OnceLock::new())).or_else(|e| {
        let text = e.to_string();
        let tries = text.contains("look-around") || text.contains("backreferences") || text.contains("unrecognized flag") && pattern.contains("(?>");
        if tries { Look::new(&pattern, fold, dot, multi).map(|l| made(None, l.into())) } else { Err(bad(&e, &pattern)) }
    })
}

fn with<T>(c: &Call, a: &[Value], flags: usize, env: &mut Env, f: impl FnOnce(&Pattern, &mut Env) -> Result<T>) -> Result<T> {
    match c.data::<Pattern>() {
        Some(r) => f(r, env),
        None => {
            let r = compile(c, a, flags, env)?;
            f(&r, env)
        }
    }
}

fn matches(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let b = text(c, a, 0, env)?;
    let s = as_utf8(c, &b, env)?;
    with(c, a, 2, env, |r, env| Ok(Value::bool(match r.of(&s)? {
        Matcher::Plain(r) => {
            env.work.step(1 + s.len() / 16)?;
            r.is_match(&s)
        }
        r => r.find(&s, 0, &mut Budget::new(&s, env))?.is_some(),
    })))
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
        let hit = r.of(&s)?.nth(&s[from..], 0, n, env)?;
        Ok(Value::Int(hit.map_or(0, |m| s[..from + if end == 1 { m.1 } else { m.0 }].chars().count() as i64 + 1)))
    })
}

fn substr(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let b = text(c, a, 0, env)?;
    let s = as_utf8(c, &b, env)?;
    let from = start(c, a, 2, &s, env)?;
    let n = occurrence(c, a, 3, 1, env)?;
    with(c, a, 4, env, |r, env| Ok(r.of(&s)?.nth(&s, from, n, env)?.map_or(Value::Null, |m| Value::bytes(c.collation.charset().encode(&s[m.0..m.1])))))
}

fn replace(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (b, to) = (text(c, a, 0, env)?, text(c, a, 2, env)?);
    let (s, to) = (as_utf8(c, &b, env)?, as_utf8(c, &to, env)?);
    let from = start(c, a, 3, &s, env)?;
    // 0 is every occurrence.
    let only = occurrence(c, a, 4, 0, env)?;
    let out = with(c, a, 5, env, |r, env| {
        let r = r.of(&s)?;
        let mut out = String::new();
        grow(&mut out, &s[..from], env)?;
        let mut done = from;
        let mut budget = Budget::new(&s, env);
        let mut next = Some(from);
        for i in 1.. {
            let Some(m) = next.map(|at| r.groups(&s, at, &mut budget)).transpose()?.flatten() else { break };
            let whole = m[0].expect("a match is somewhere");
            next = after(&s, whole);
            if only != 0 && i != only {
                continue;
            }
            grow(&mut out, &s[done..whole.0], env)?;
            expand(&to, &s, &m, &mut out, env)?;
            done = whole.1;
            if out.len() > env.max_allowed_packet || only != 0 {
                break;
            }
        }
        grow(&mut out, &s[done..], env)?;
        Ok(out)
    })?;
    // Its own character set's bytes count.
    let cs = c.collation.charset();
    let _held = env.work.take(out.len())?;
    let out = if cs == Charset::Utf8mb4 { out.into_bytes() } else { cs.encode(&out) };
    Ok(if too_long(c, out.len(), env)? { Value::Null } else { Value::bytes(out) })
}

/// More of the result.
fn grow(out: &mut String, more: &str, env: &mut Env) -> Result<()> {
    out.reserve_exact(env.work.room(out.len(), out.capacity(), more.len())?);
    out.push_str(more);
    Ok(())
}

fn as_utf8<'a>(c: &Call, b: &'a [u8], env: &Env) -> Result<Utf8<'a>> {
    cast::in_utf8(b, c.collation.charset(), env)
}

/// `$1` is a group, `\$` a dollar sign.
fn expand(to: &str, s: &str, m: &Groups, out: &mut String, env: &mut Env) -> Result<()> {
    // What isn't a group is no longer than it stands there.
    out.reserve_exact(env.work.room(out.len(), out.capacity(), to.len())?);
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
                grow(out, m[n].map_or("", |g| &s[g.0..g.1]), env)?;
                out.reserve_exact(env.work.room(out.len(), out.capacity(), chars.size_hint().0)?);
            }
            c => out.push(c),
        }
    }
    Ok(())
}
