//! JSON functions.

use super::string::{bytes, given, made, small_int, utf8, word};
use super::{Arg, Call, Def, def};
use crate::cast;
use crate::collation::{Collation, Like};
use crate::env::Env;
use crate::error::{Error, Result};
use crate::json::{Doc, Json, Scalars, key_order, push, quoted_size};
use crate::json_path::{Edit, Path, edit};
use crate::types::{Kind, Type};
use crate::value::Value;
use crate::work::{Held, LARGE, Work, owned};
use std::collections::HashSet;
use std::sync::Arc;

pub(super) static DEFS: &[Def] = &[
    def("json_array", 0, usize::MAX, made_json, |c, a, e| {
        let mut held = e.work.nothing();
        let all = (0..a.len()).map(|i| scalar(c, a, i, &mut held, e)).collect::<Result<_>>()?;
        json(Json::Array(all), held)
    }).nulls(),
    def("json_object", 0, usize::MAX, object_type, object).nulls(),
    def("json_quote", 1, 1, |c, _| { let n = cast::text_width(c.arg(0)).saturating_mul(6).saturating_add(2); text_type(c, n) }, quote),
    def("json_unquote", 1, 1, |c, _| { let n = cast::text_width(c.arg(0)); text_type(c, n) }, unquote),
    def("json_extract", 2, usize::MAX, json_type, extract),
    def("->", 2, 2, json_type, extract),
    def("->>", 2, 2, |c, _| text_type(c, u32::MAX), |c, a, e| match extract(c, a, e)? { Value::Json(j) => unquoted(c, &j, e), v => Ok(v) }),
    def("json_contains", 2, 3, yes_or_no, contains),
    def("json_contains_path", 3, usize::MAX, yes_or_no, contains_path),
    def("json_keys", 1, 2, json_type, keys),
    def("json_length", 1, 2, small_int::<21>, |c, a, e| at(c, a, e, |j| match j {
        Json::Array(x) => x.len() as i64,
        Json::Object(x) => x.len() as i64,
        _ => 1,
    })),
    def("json_depth", 1, 1, small_int::<21>, |c, a, e| Ok(Value::Int(doc(c, a, 0, e)?.depth() as i64))),
    def("json_type", 1, 1, |c, _| { text_type(c, 17) }, |c, a, e| Ok(made(c, doc(c, a, 0, e)?.type_name()))),
    def("json_valid", 1, 1, yes_or_no, |c, a, e| Ok(Value::bool(match &a[0] {
        Value::Json(_) => true,
        Value::Bytes(_) if c.arg(0).is_binary() => false,
        Value::Bytes(_) => {
            let b = bytes(c, a, 0, e)?;
            let s = utf8(c, 0, &b, e)?;
            match Json::parse_in(&s, &mut e.work) {
                Err(e) if e.ends_statement() => return Err(e),
                read => read.is_ok(),
            }
        }
        _ => false,
    }))),
    def("json_search", 3, usize::MAX, json_type, search).nulls(),
    def("json_set", 3, usize::MAX, pairs_type, |c, a, e| edited(c, a, e, Edit::Set)).nulls(),
    def("json_insert", 3, usize::MAX, pairs_type, |c, a, e| edited(c, a, e, Edit::Insert)).nulls(),
    def("json_replace", 3, usize::MAX, pairs_type, |c, a, e| edited(c, a, e, Edit::Replace)).nulls(),
    def("json_array_append", 3, usize::MAX, pairs_type, |c, a, e| edited(c, a, e, Edit::ArrayAppend)).nulls(),
    def("json_array_insert", 3, usize::MAX, pairs_type, array_insert).nulls(),
    def("json_remove", 2, usize::MAX, json_type, remove),
    def("json_merge_preserve", 2, usize::MAX, json_type, merged),
    def("json_merge", 2, usize::MAX, json_type, |c, a, e| { e.warn(1287, "'JSON_MERGE' is deprecated and will be removed in a future release. Please use JSON_MERGE_PRESERVE/JSON_MERGE_PATCH instead"); merged(c, a, e) }),
    def("json_merge_patch", 2, usize::MAX, json_type, merge_patch).nulls(),
    def("json_pretty", 1, 1, |c, _| text_type(c, 1 << 24), |c, a, e| {
        let d = doc(c, a, 0, e)?;
        // Indented it may be a hundred times as long.
        let n = pretty_size(&d, 0, &mut e.work)?;
        e.work.build(n)?;
        let mut s = String::with_capacity(n);
        pretty(&d, 0, &mut s);
        given(c, s, e)
    }),
    def("json_overlaps", 2, 2, small_int::<1>, |c, a, e| { let (x, y) = (doc(c, a, 0, e)?, doc(c, a, 1, e)?); Ok(Value::bool(overlaps(&x, &y, &mut e.work)?)) }),
    def("member of", 2, 2, small_int::<1>, member_of),
    def("json_storage_free", 1, 1, small_int::<10>, |c, a, e| { doc(c, a, 0, e)?; Ok(Value::Int(0)) }),
];

fn json(j: Json, held: Held) -> Result<Value> {
    Ok(Value::Json(Arc::new(Doc::new(j, held)?)))
}

/// A part of a document, for another one.
fn copy(j: &Json, held: &mut Held, work: &mut Work) -> Result<Json> {
    let n = j.heap_size() + size_of::<Json>();
    work.step(1 + n / 32)?;
    held.grow(n)?;
    Ok(j.clone())
}

/// A document's text without the quotes a string has.
fn unquoted(c: &Call, j: &Json, env: &mut Env) -> Result<Value> {
    let (s, held) = j.unquoted_text(&mut env.work)?;
    env.work.build(s.len())?;
    drop(held);
    given(c, s, env)
}

pub(super) fn json_type(c: &mut Call, _: &Env) -> Result<()> {
    c.ty = Type { collation: Collation::UTF8MB4_BIN, ..Type::new(Kind::Json) };
    c.coercibility = crate::compare::Coercibility::Implicit;
    c.nullable = true;
    // Constant paths are read once.
    let first = match c.def.name {
        "json_extract" | "->" | "->>" | "json_keys" | "json_length" | "json_remove" => 1,
        _ => return Ok(()),
    };
    paths(c, first..c.args.len())
}

fn made_json(c: &mut Call, env: &Env) -> Result<()> {
    json_type(c, env)
}

fn paths(c: &mut Call, which: impl Iterator<Item = usize>) -> Result<()> {
    let read: Vec<Option<Path>> = which.map(|i| match &c.args[i].value {
        Some(v @ Value::Bytes(b)) => {
            let _ = v;
            Path::parse(&c.arg(i).charset().decode_lossy(b)).map(Some)
        }
        _ => Ok(None),
    }).collect::<Result<_>>()?;
    c.data = Some(Arc::new(read));
    Ok(())
}

fn text_type(c: &mut Call, chars: u32) -> Result<()> {
    super::string::string(c, chars, Collation::UTF8MB4_BIN)?;
    if c.def.name == "->>" {
        paths(c, 1..2)?;
    }
    c.coercibility = crate::compare::Coercibility::Literal;
    Ok(())
}

fn yes_or_no(c: &mut Call, _: &Env) -> Result<()> {
    c.ty = Type { length: 21, ..Type::new(Kind::BigInt) };
    Ok(())
}

/// Argument `i` as a document: a text is parsed (3141), others can't be one (3146).
pub(super) fn doc(c: &Call, a: &[Value], i: usize, env: &mut Env) -> Result<Arc<Doc>> {
    let t = c.arg(i);
    match &a[i] {
        Value::Json(j) => Ok(j.clone()),
        Value::Bytes(b) if t.is_string() && !t.is_binary() => {
            let s = utf8(c, i, b, env)?;
            Json::parse_in(&s, &mut env.work).map(Arc::new).map_err(|mut e| {
                if e.code == 3140 {
                    e = Error::new(3141, e.message.replacen("Invalid JSON text:", &format!("Invalid JSON text in argument {} to function {}:", i + 1, c.def.name), 1));
                }
                e
            })
        }
        Value::Bytes(_) if t.is_binary() => Err(Error::new(3144, "Cannot create a JSON value from a string with CHARACTER SET 'binary'.")),
        _ => Err(no_document(c.def.name, i + 1)),
    }
}

pub(super) fn no_document(name: &str, argument: usize) -> Error {
    Error::new(3146, format!("Invalid data type for JSON data in argument {argument} to function {name}; a JSON string or JSON type is required."))
}

/// An SQL value put into a document.
fn scalar(c: &Call, a: &[Value], i: usize, held: &mut Held, env: &mut Env) -> Result<Json> {
    let (j, its) = owned(cast::to_json_scalar(&a[i], c.arg(i), env)?, &env.work)?;
    held.join(its);
    held.grow(size_of::<Json>())?;
    Ok(j)
}

/// A document to be changed: argument `i`'s, or a copy of it.
fn to_change(c: &Call, a: &[Value], i: usize, env: &mut Env) -> Result<(Json, Held)> {
    let d = doc(c, a, i, env)?;
    owned(d, &env.work)
}

fn path(c: &Call, a: &[Value], i: usize, first: usize, env: &mut Env) -> Result<Path> {
    if let Some(Some(p)) = c.data::<Vec<Option<Path>>>().and_then(|d| d.get(i - first)) {
        return Ok(p.clone());
    }
    read_path(c, a, i, env)
}

fn read_path(c: &Call, a: &[Value], i: usize, env: &mut Env) -> Result<Path> {
    let b = bytes(c, a, i, env)?;
    // A leg of two or three characters is one of 32 bytes.
    let _held = env.work.take(b.len() * 12)?;
    Path::parse(&utf8(c, i, &b, env)?)
}

/// A path that names one place at most; 3149 for others.
fn one_path(c: &Call, a: &[Value], i: usize, first: usize, env: &mut Env) -> Result<Path> {
    let p = path(c, a, i, first, env)?;
    if p.is_multiple() {
        return Err(Error::new(3149, "In this situation, path expressions may not contain the * and ** tokens or an array range."));
    }
    Ok(p)
}

fn object_type(c: &mut Call, env: &Env) -> Result<()> {
    if c.args.len() % 2 == 1 {
        return Err(Error::new(1582, "Incorrect parameter count in the call to native function 'json_object'"));
    }
    made_json(c, env)
}

fn object(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let mut m = Vec::with_capacity(a.len() / 2);
    let mut held = env.work.nothing();
    for i in (0..a.len()).step_by(2) {
        if a[i].is_null() {
            return Err(Error::new(3158, "JSON documents may not contain NULL member names."));
        }
        let name = bytes(c, a, i, env)?;
        held.grow(name.len())?;
        m.push(((*utf8(c, i, &name, env)?).into(), scalar(c, a, i + 1, &mut held, env)?));
    }
    json(Json::object(m), held)
}

fn quote(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if c.arg(0).is_binary() {
        return Err(Error::new(3144, "Cannot create a JSON value from a string with CHARACTER SET 'binary'."));
    }
    if !c.arg(0).is_string() {
        return Err(Error::new(3064, "Incorrect type for argument 1 in function json_quote."));
    }
    let b = bytes(c, a, 0, env)?;
    let s = utf8(c, 0, &b, env)?;
    let n = quoted_size(&s, &mut env.work)?;
    env.work.build(n)?;
    let mut out = String::with_capacity(n);
    crate::json::quote(&s, &mut out);
    given(c, out, env)
}

fn unquote(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if let Value::Json(j) = &a[0] {
        return unquoted(c, j, env);
    }
    let b = bytes(c, a, 0, env)?;
    let s = utf8(c, 0, &b, env)?;
    if s.len() < 2 || !s.starts_with('"') || !s.ends_with('"') {
        env.work.build(s.len())?;
        return given(c, s.to_string(), env);
    }
    let d = doc(c, a, 0, env)?;
    unquoted(c, &d, env)
}

fn extract(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let d = doc(c, a, 0, env)?;
    let mut found: Vec<Json> = Vec::new();
    let mut held = env.work.nothing();
    let mut many = a.len() > 2;
    for i in 1..a.len() {
        let p = path(c, a, i, 1, env)?;
        many |= p.is_multiple();
        for &j in p.find(&d, &mut env.work)?.iter() {
            let j = copy(j, &mut held, &mut env.work)?;
            push(&mut found, j, &mut held)?;
        }
    }
    one_or_all(found, many, held)
}

fn one_or_all(mut found: Vec<Json>, many: bool, held: Held) -> Result<Value> {
    match found.len() {
        0 => Ok(Value::Null),
        1 if !many => json(found.remove(0), held),
        _ => json(Json::Array(found), held),
    }
}

/// Applies `f` to the document, or to what the second argument's path finds in it.
fn at(c: &Call, a: &[Value], env: &mut Env, f: fn(&Json) -> i64) -> Result<Value> {
    let d = doc(c, a, 0, env)?;
    if a.len() == 1 {
        return Ok(Value::Int(f(&d)));
    }
    let p = read_path(c, a, 1, env)?;
    if p.is_multiple() {
        return Err(Error::new(3149, "In this situation, path expressions may not contain the * and ** tokens or an array range."));
    }
    Ok(p.find(&d, &mut env.work)?.first().map_or(Value::Null, |j| Value::Int(f(j))))
}

fn keys(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let d = doc(c, a, 0, env)?;
    let at = if a.len() == 2 { one_path(c, a, 1, 1, env)? } else { Path { legs: Vec::new() } };
    let found = at.find(&d, &mut env.work)?;
    let Some(Json::Object(m)) = found.first() else { return Ok(Value::Null) };
    let mut held = env.work.nothing();
    held.grow(m.iter().map(|x| x.0.len() + size_of::<Json>()).sum())?;
    json(Json::Array(m.iter().map(|x| Json::String(x.0.clone())).collect()), held)
}

/// Lists shorter than this are gone through for each value that is looked for.
const FEW: usize = 8;

fn any<'a>(all: impl IntoIterator<Item = &'a Json>, work: &mut Work, mut f: impl FnMut(&'a Json, &mut Work) -> Result<bool>) -> Result<bool> {
    for j in all {
        if f(j, work)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_scalar(j: &Json) -> bool {
    !matches!(j, Json::Array(_) | Json::Object(_))
}

fn holds(doc: &Json, what: &Json, work: &mut Work) -> Result<bool> {
    work.step(1)?;
    match (doc, what) {
        (Json::Array(a), Json::Array(b)) => {
            // A scalar is held by the array and by every array right in it, however deep.
            let mut held = work.nothing();
            let mut flat = Vec::new();
            let scalars = if a.len() > FEW && b.iter().filter(|y| is_scalar(y)).nth(FEW).is_some() {
                flatten(a, &mut flat, &mut held, work)?;
                Some(Scalars::of(flat.iter().copied(), work)?)
            } else {
                None
            };
            for y in b {
                let there = match &scalars {
                    Some(s) if is_scalar(y) => s.has(y, work)?,
                    _ => any(a, work, |x, work| holds(x, y, work))?,
                };
                if !there {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        (Json::Array(a), _) => any(a, work, |x, work| holds(x, what, work)),
        (Json::Object(_), Json::Object(b)) => {
            for (k, y) in b {
                match doc.get(k) {
                    Some(x) if holds(x, y, work)? => {}
                    _ => return Ok(false),
                }
            }
            Ok(true)
        }
        _ => doc.is(what, work),
    }
}

/// The scalars of an array and of those in it.
fn flatten<'a>(a: &'a [Json], out: &mut Vec<&'a Json>, held: &mut Held, work: &mut Work) -> Result<()> {
    work.step(a.len())?;
    for x in a {
        match x {
            Json::Array(b) => flatten(b, out, held, work)?,
            x if is_scalar(x) => push(out, x, held)?,
            _ => {}
        }
    }
    Ok(())
}

fn contains(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (d, what) = (doc(c, a, 0, env)?, doc(c, a, 1, env)?);
    if a.len() == 2 {
        return Ok(Value::bool(holds(&d, &what, &mut env.work)?));
    }
    let p = one_path(c, a, 2, 2, env)?;
    match p.find(&d, &mut env.work)?.first() {
        Some(x) => Ok(Value::bool(holds(x, &what, &mut env.work)?)),
        None => Ok(Value::Null),
    }
}

/// `'one'` is false, `'all'` true; 3154 for others.
fn all_or_one(c: &Call, a: &[Value], env: &mut Env) -> Result<bool> {
    match word(c, a, 1, env)?.to_ascii_lowercase().as_str() {
        "one" => Ok(false),
        "all" => Ok(true),
        _ => Err(Error::new(3154, format!("The oneOrAll argument to {} may take these values: 'one' or 'all'.", c.def.name))),
    }
}

fn contains_path(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let d = doc(c, a, 0, env)?;
    let all = all_or_one(c, a, env)?;
    for i in 2..a.len() {
        let found = !read_path(c, a, i, env)?.find(&d, &mut env.work)?.is_empty();
        if found != all {
            return Ok(Value::bool(found));
        }
    }
    Ok(Value::bool(all))
}

fn search(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if a.iter().enumerate().any(|(i, v)| v.is_null() && i != 3) {
        return Ok(Value::Null);
    }
    let d = doc(c, a, 0, env)?;
    let all = all_or_one(c, a, env)?;
    let escape = match a.get(3) {
        Some(v) if !v.is_null() => {
            let s = word(c, a, 3, env)?;
            let mut it = s.chars();
            let e = it.next();
            if it.next().is_some() {
                return Err(Error::new(1210, "Incorrect arguments to ESCAPE"));
            }
            e.or(Some('\\'))
        }
        _ => Some('\\'),
    };
    let pattern = bytes(c, a, 2, env)?;
    let like = Like::new_in(utf8(c, 2, &pattern, env)?.as_bytes(), escape, Collation::UTF8MB4_BIN, &mut env.work)?;
    let mut held = env.work.nothing();
    // Only what a path finds, or is inside of what it finds.
    let mut under = HashSet::new();
    for i in 4..a.len() {
        for &j in read_path(c, a, i, env)?.find(&d, &mut env.work)?.iter() {
            held.grow(32)?;
            under.insert(std::ptr::from_ref(j));
        }
    }
    let mut s = Search { like, all, under, found: Vec::new(), held, work: &mut env.work };
    s.walk(&d, &mut String::from("$"), a.len() <= 4)?;
    let (found, held) = (s.found, s.held);
    one_or_all(found, false, held)
}

/// JSON_SEARCH on its way through a document.
struct Search<'a> {
    like: Like,
    all: bool,
    under: HashSet<*const Json>,
    /// Paths, as strings.
    found: Vec<Json>,
    held: Held,
    work: &'a mut Work,
}

impl Search<'_> {
    /// `at` is the path of `j`, `inside` whether it is where to look. (A level takes 2 KB unoptimised, and nobody knows what is
    /// left where a function is called.)
    fn walk(&mut self, j: &Json, at: &mut String, inside: bool) -> Result<()> {
        if matches!(j, Json::Array(_) | Json::Object(_)) {
            return stacker::maybe_grow(64 << 10, 512 << 10, || self.walk_here(j, at, inside));
        }
        self.walk_here(j, at, inside)
    }

    fn walk_here(&mut self, j: &Json, at: &mut String, inside: bool) -> Result<()> {
        self.work.step(4)?;
        let inside = inside || self.under.contains(&std::ptr::from_ref(j));
        let len = at.len();
        match j {
            Json::String(s) if inside && self.like.matches_in(s.as_bytes(), self.work)? => {
                self.held.grow(at.len())?;
                push(&mut self.found, Json::string(at.as_str()), &mut self.held)?;
            }
            Json::Array(a) => for (i, x) in a.iter().enumerate() {
                at.push_str(&format!("[{i}]"));
                self.walk(x, at, inside)?;
                at.truncate(len);
                if self.is_done() {
                    break;
                }
            },
            Json::Object(m) => for (k, x) in m {
                if k.len() >= LARGE {
                    self.held.grow(k.len())?;
                }
                at.push('.');
                let plain = k.starts_with(|c: char| c.is_alphabetic() || c == '_' || c == '$') && k.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$');
                if plain { at.push_str(k) } else { crate::json::quote(k, at) }
                self.walk(x, at, inside)?;
                at.truncate(len);
                if self.is_done() {
                    break;
                }
            },
            _ => {}
        }
        Ok(())
    }

    fn is_done(&self) -> bool {
        !self.all && !self.found.is_empty()
    }
}

fn pairs_type(c: &mut Call, env: &Env) -> Result<()> {
    if c.args.len().is_multiple_of(2) {
        return Err(Error::new(1582, format!("Incorrect parameter count in the call to native function '{}'", c.def.name)));
    }
    json_type(c, env)
}

fn edited(c: &Call, a: &[Value], env: &mut Env, how: fn(Json) -> Edit) -> Result<Value> {
    if a[0].is_null() || (1..a.len()).step_by(2).any(|i| a[i].is_null()) {
        return Ok(Value::Null);
    }
    let (mut d, mut held) = to_change(c, a, 0, env)?;
    for i in (1..a.len()).step_by(2) {
        let p = one_path(c, a, i, usize::MIN, env)?;
        let v = scalar(c, a, i + 1, &mut held, env)?;
        // A name that wasn't there, and an array around a value that was none.
        held.grow(p.legs.last().map_or(0, |l| if let crate::json_path::Leg::Key(k) = l { k.len() + 64 } else { 64 }))?;
        edit(&mut d, &p, how(v), &mut env.work)?;
    }
    json(d, held)
}

fn array_insert(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    for i in (1..a.len()).step_by(2).filter(|i| !a[*i].is_null()) {
        if !matches!(one_path(c, a, i, 0, env)?.legs.last(), Some(crate::json_path::Leg::Cell(_))) {
            return Err(Error::new(3165, "A path expression is not a path to a cell in an array."));
        }
    }
    edited(c, a, env, Edit::ArrayInsert)
}

fn remove(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (mut d, held) = to_change(c, a, 0, env)?;
    for i in 1..a.len() {
        let p = one_path(c, a, i, 1, env)?;
        if p.legs.is_empty() {
            return Err(Error::new(3153, "The path expression '$' is not allowed in this context."));
        }
        edit(&mut d, &p, Edit::Remove, &mut env.work)?;
    }
    json(d, held)
}

fn merged(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (mut d, mut held) = to_change(c, a, 0, env)?;
    for i in 1..a.len() {
        let (more, its) = to_change(c, a, i, env)?;
        held.join(its);
        held.grow(2 * size_of::<Json>())?;
        d = preserve(d, more, &mut env.work)?;
    }
    json(d, held)
}

fn preserve(a: Json, b: Json, work: &mut Work) -> Result<Json> {
    Ok(match (a, b) {
        (Json::Object(mut out), Json::Object(b)) => {
            let had = out.len();
            work.step(had + b.len() * 8)?;
            for (k, v) in b {
                match out[..had].binary_search_by(|x| key_order(&x.0, &k)) {
                    Ok(i) => {
                        let old = std::mem::take(&mut out[i].1);
                        out[i].1 = preserve(old, v, work)?;
                    }
                    Err(_) => out.push((k, v)),
                }
            }
            Json::object(out)
        }
        (a, b) => {
            let list = |j| if let Json::Array(x) = j { x } else { vec![j] };
            let (mut out, more) = (list(a), list(b));
            work.step(1 + more.len() / 4)?;
            out.extend(more);
            Json::Array(out)
        }
    })
}

/// RFC 7396. NULL makes the result NULL unless something later replaces it whole.
fn merge_patch(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let mut held = env.work.nothing();
    let mut next = |i: usize, env: &mut Env| -> Result<Json> {
        let (j, its) = to_change(c, a, i, env)?;
        held.join(its);
        Ok(j)
    };
    let mut d: Option<Json> = if a[0].is_null() { None } else { Some(next(0, env)?) };
    for (i, v) in a.iter().enumerate().skip(1) {
        d = if v.is_null() {
            None
        } else {
            let p = next(i, env)?;
            match (d, p) {
                (d, p @ Json::Object(_)) => d.map(|d| patch(d, p, &mut env.work)).transpose()?,
                (_, p) => Some(p),
            }
        };
    }
    d.map_or(Ok(Value::Null), |d| json(d, held))
}

fn patch(d: Json, p: Json, work: &mut Work) -> Result<Json> {
    let Json::Object(p) = p else { return Ok(p) };
    let mut out = if let Json::Object(m) = d { m } else { Vec::new() };
    let had = out.len();
    work.step(had + p.len() * 8)?;
    // The members that go, in their order: the patch's are sorted as well.
    let mut gone = Vec::new();
    for (k, v) in p {
        let i = out[..had].binary_search_by(|x| key_order(&x.0, &k));
        match (i, v) {
            (Ok(i), Json::Null) => gone.push(i),
            (Err(_), Json::Null) => {}
            (Ok(i), v) => {
                let old = std::mem::take(&mut out[i].1);
                out[i].1 = patch(old, v, work)?;
            }
            (Err(_), v) => out.push((k, patch(Json::Null, v, work)?)),
        }
    }
    let (mut at, mut gone) = (0, gone.into_iter().peekable());
    out.retain(|_| {
        at += 1;
        gone.next_if_eq(&(at - 1)).is_none()
    });
    Ok(Json::object(out))
}

/// The bytes [`pretty`] writes at most.
fn pretty_size(j: &Json, depth: usize, work: &mut Work) -> Result<usize> {
    let line = |depth: usize| 2 + 2 * depth;
    let mut n = line(depth) + 2;
    match j {
        Json::Array(a) if !a.is_empty() => for x in a {
            n += line(depth + 1) + pretty_size(x, depth + 1, work)?;
        },
        Json::Object(m) if !m.is_empty() => for (k, x) in m {
            n += line(depth + 1) + quoted_size(k, work)? + 2 + pretty_size(x, depth + 1, work)?;
        },
        _ => n = j.text_size(work)?,
    }
    Ok(n)
}

fn pretty(j: &Json, depth: usize, out: &mut String) {
    let line = |out: &mut String, depth: usize| {
        out.push('\n');
        out.push_str(&"  ".repeat(depth));
    };
    match j {
        Json::Array(a) if !a.is_empty() => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                line(out, depth + 1);
                pretty(x, depth + 1, out);
            }
            line(out, depth);
            out.push(']');
        }
        Json::Object(m) if !m.is_empty() => {
            out.push('{');
            for (i, (k, x)) in m.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                line(out, depth + 1);
                crate::json::quote(k, out);
                out.push_str(": ");
                pretty(x, depth + 1, out);
            }
            line(out, depth);
            out.push('}');
        }
        _ => j.write(out),
    }
}

fn overlaps(a: &Json, b: &Json, work: &mut Work) -> Result<bool> {
    match (a, b) {
        (Json::Array(x), Json::Array(y)) if x.len() > FEW && y.len() > FEW => {
            let scalars = Scalars::of(y.iter(), work)?;
            any(x, work, |x, work| if is_scalar(x) { scalars.has(x, work) } else { any(y, work, |y, work| y.is(x, work)) })
        }
        (Json::Array(x), Json::Array(y)) => any(x, work, |x, work| any(y, work, |y, work| y.is(x, work))),
        (Json::Array(x), y) | (y, Json::Array(x)) => any(x, work, |x, work| x.is(y, work)),
        (Json::Object(x), Json::Object(_)) => {
            for (k, v) in x {
                if let Some(o) = b.get(k)
                    && o.is(v, work)?
                {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => a.is(b, work),
    }
}

fn member_of(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (x, d) = (cast::to_json_scalar(&a[0], c.arg(0), env)?, doc(c, a, 1, env)?);
    let work = &mut env.work;
    Ok(Value::bool(match &**d {
        Json::Array(m) => any(m, work, |j, work| j.is(&x, work))?,
        j => j.is(&x, work)?,
    }))
}

/// `JSON_VALUE(doc, path RETURNING type)` without its ON EMPTY and ON ERROR, which are the
/// engine's: `Ok(None)` when nothing (or more than one thing) is there.
pub fn json_value(doc: &Json, path: &Path, to: &Type, env: &mut Env) -> Result<Option<Value>> {
    let found = path.find(doc, &mut env.work)?;
    let mut held = env.work.nothing();
    let [one] = found[..] else { return Ok(None) };
    if matches!(one, Json::Array(_) | Json::Object(_)) && to.kind != Kind::Json && !to.is_string() {
        return Err(Error::new(3966, "Can't store an array or an object in the scalar JSON_VALUE returns."));
    }
    let (v, from) = match one {
        Json::Null => return Ok(Some(Value::Null)),
        j if to.kind == Kind::Json => (json(copy(j, &mut held, &mut env.work)?, held)?, Arg::of(Type::new(Kind::Json)).ty),
        j if to.is_string() => ({
            let (s, held) = j.unquoted_text(&mut env.work)?;
            Value::Bytes(env.work.keep(s.into(), held)?)
        }, Type::varchar(0, Collation::DEFAULT)),
        j => (json(copy(j, &mut held, &mut env.work)?, held)?, Type::new(Kind::Json)),
    };
    cast::cast(&v, &from, to, env).map(Some)
}
