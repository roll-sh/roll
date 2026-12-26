//! REGEXP and its functions, on the `regex` crate: its time grows with the text's length, never
//! with the pattern's twists. MySQL's are ICU's; what only a backtracking matcher can do (looking
//! around, back references) is refused.

use super::misc::{as_utf8, bounded};
use super::op::boolean;
use super::string::{int, small_int, string};
use super::{Call, Def, def};
use crate::cast;
use crate::env::Env;
use crate::error::{Error, Result};
use crate::types::Kind;
use crate::value::Value;
use regex::{Regex, RegexBuilder};
use std::sync::Arc;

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

fn bad(e: &regex::Error, pattern: &str) -> Error {
    let text = e.to_string();
    let says = |w: &str| text.contains(w);
    if let regex::Error::CompiledTooBig(_) = e {
        return Error::new(3698, "Overflow in the regular expression backtrack stack.");
    }
    let (code, message): (u16, &str) = if says("look-around") || says("backreferences") {
        return Error::unsupported("regular expressions that look around or refer back");
    } else if says("unclosed group") || says("unopened group") {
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

fn compile(c: &Call, a: &[Value], flags: usize, env: &mut Env) -> Result<Regex> {
    let pattern = as_utf8(c, a, 1, env)?;
    if pattern.is_empty() {
        return Err(Error::new(3685, "Illegal argument to a regular expression."));
    }
    let name = c.collation.name();
    let mut b = RegexBuilder::new(&pattern);
    let (mut fold, mut dot, mut multi) = (name.ends_with("_ci"), false, false);
    if a.len() > flags {
        for f in String::from_utf8_lossy(&cast::to_text(&a[flags], c.arg(flags), env)).chars() {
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
    b.build().map_err(|e| bad(&e, &pattern))
}

fn with<T>(c: &Call, a: &[Value], flags: usize, env: &mut Env, f: impl FnOnce(&Regex, &mut Env) -> Result<T>) -> Result<T> {
    match c.data::<Regex>() {
        Some(r) => f(r, env),
        None => {
            let r = compile(c, a, flags, env)?;
            f(&r, env)
        }
    }
}

fn matches(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let s = as_utf8(c, a, 0, env)?;
    with(c, a, 2, env, |r, _| Ok(Value::bool(r.is_match(&s))))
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
    let s = as_utf8(c, a, 0, env)?;
    let from = start(c, a, 2, &s, env)?;
    let n = occurrence(c, a, 3, 1, env)?;
    let end = if a.len() > 4 { int(c, a, 4, env)? } else { 0 };
    if !(0..=1).contains(&end) {
        return Err(Error::new(1210, "Incorrect arguments to regexp_instr: return_option must be 1 or 0."));
    }
    with(c, a, 5, env, |r, _| {
        let hit = r.find_iter(&s[from..]).nth(n - 1);
        Ok(Value::Int(hit.map_or(0, |m| s[..from + if end == 1 { m.end() } else { m.start() }].chars().count() as i64 + 1)))
    })
}

fn substr(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let s = as_utf8(c, a, 0, env)?;
    let from = start(c, a, 2, &s, env)?;
    let n = occurrence(c, a, 3, 1, env)?;
    with(c, a, 4, env, |r, _| Ok(r.find_iter(&s[from..]).nth(n - 1).map_or(Value::Null, |m| Value::bytes(c.collation.charset().encode(m.as_str())))))
}

fn replace(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (s, to) = (as_utf8(c, a, 0, env)?, as_utf8(c, a, 2, env)?);
    let from = start(c, a, 3, &s, env)?;
    // 0 is every occurrence.
    let only = occurrence(c, a, 4, 0, env)?;
    let out = with(c, a, 5, env, |r, env| {
        let mut out = String::from(&s[..from]);
        let mut done = from;
        for (i, m) in r.captures_iter(&s[from..]).enumerate() {
            if only != 0 && i + 1 != only {
                continue;
            }
            let Some(whole) = m.get(0) else { continue };
            out.push_str(&s[done..from + whole.start()]);
            expand(&to, &m, &mut out)?;
            done = from + whole.end();
            if out.len() > env.max_allowed_packet || only != 0 {
                break;
            }
        }
        out.push_str(&s[done..]);
        Ok(out)
    })?;
    Ok(bounded(c, c.collation.charset().encode(&out), env))
}

/// `$1` is a group, `\$` a dollar sign.
fn expand(to: &str, m: &regex::Captures<'_>, out: &mut String) -> Result<()> {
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
                out.push_str(m.get(n).map_or("", |g| g.as_str()));
            }
            c => out.push(c),
        }
    }
    Ok(())
}
