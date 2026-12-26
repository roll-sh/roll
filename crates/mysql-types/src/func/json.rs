//! JSON functions.

use super::string::{made, small_int, utf8};
use super::{Arg, Call, Def, def};
use crate::cast;
use crate::collation::{Collation, Like};
use crate::env::Env;
use crate::error::{Error, Result};
use crate::json::Json;
use crate::json_path::{Edit, Path, edit};
use crate::types::{Kind, Type};
use crate::value::Value;
use std::sync::Arc;

pub(super) static DEFS: &[Def] = &[
    def("json_array", 0, usize::MAX, made_json, |c, a, e| Ok(json(Json::Array((0..a.len()).map(|i| scalar(c, a, i, e)).collect::<Result<_>>()?)))).nulls(),
    def("json_object", 0, usize::MAX, object_type, object).nulls(),
    def("json_quote", 1, 1, |c, _| { let n = cast::text_width(c.arg(0)).saturating_mul(6).saturating_add(2); text_type(c, n) }, quote),
    def("json_unquote", 1, 1, |c, _| { let n = cast::text_width(c.arg(0)); text_type(c, n) }, unquote),
    def("json_extract", 2, usize::MAX, json_type, extract),
    def("->", 2, 2, json_type, extract),
    def("->>", 2, 2, |c, _| text_type(c, u32::MAX), |c, a, e| Ok(match extract(c, a, e)? { Value::Json(j) => made(c, &j.unquoted()), v => v })),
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
        Value::Bytes(_) => Json::parse(&utf8(c, a, 0, e)).is_ok(),
        _ => false,
    }))),
    def("json_search", 3, usize::MAX, json_type, search).nulls(),
    def("json_set", 3, usize::MAX, pairs_type, |c, a, e| edited(c, a, e, Edit::Set)).nulls(),
    def("json_insert", 3, usize::MAX, pairs_type, |c, a, e| edited(c, a, e, Edit::Insert)).nulls(),
    def("json_replace", 3, usize::MAX, pairs_type, |c, a, e| edited(c, a, e, Edit::Replace)).nulls(),
    def("json_array_append", 3, usize::MAX, pairs_type, |c, a, e| edited(c, a, e, Edit::ArrayAppend)).nulls(),
    def("json_array_insert", 3, usize::MAX, pairs_type, array_insert).nulls(),
    def("json_remove", 2, usize::MAX, json_type, remove),
    def("json_merge_preserve", 2, usize::MAX, json_type, |c, a, e| merged(c, a, e, preserve)),
    def("json_merge", 2, usize::MAX, json_type, |c, a, e| { e.warn(1287, "'JSON_MERGE' is deprecated and will be removed in a future release. Please use JSON_MERGE_PRESERVE/JSON_MERGE_PATCH instead"); merged(c, a, e, preserve) }),
    def("json_merge_patch", 2, usize::MAX, json_type, merge_patch).nulls(),
    def("json_pretty", 1, 1, |c, _| text_type(c, 1 << 24), |c, a, e| { let mut s = String::new(); pretty(&*doc(c, a, 0, e)?, 0, &mut s); Ok(made(c, &s)) }),
    def("json_overlaps", 2, 2, small_int::<1>, |c, a, e| Ok(Value::bool(overlaps(&*doc(c, a, 0, e)?, &*doc(c, a, 1, e)?)))),
    def("member of", 2, 2, small_int::<1>, member_of),
    def("json_storage_free", 1, 1, small_int::<10>, |c, a, e| { doc(c, a, 0, e)?; Ok(Value::Int(0)) }),
];

fn json(j: Json) -> Value {
    Value::Json(Arc::new(j))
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
pub(super) fn doc(c: &Call, a: &[Value], i: usize, env: &mut Env) -> Result<Arc<Json>> {
    let t = c.arg(i);
    match &a[i] {
        Value::Json(j) => Ok(j.clone()),
        Value::Bytes(_) if t.is_string() && !t.is_binary() => Json::parse(&utf8(c, a, i, env)).map(Arc::new).map_err(|mut e| {
            if e.code == 3140 {
                e = Error::new(3141, e.message.replacen("Invalid JSON text:", &format!("Invalid JSON text in argument {} to function {}:", i + 1, c.def.name), 1));
            }
            e
        }),
        Value::Bytes(_) if t.is_binary() => Err(Error::new(3144, "Cannot create a JSON value from a string with CHARACTER SET 'binary'.")),
        _ => Err(no_document(c.def.name, i + 1)),
    }
}

pub(super) fn no_document(name: &str, argument: usize) -> Error {
    Error::new(3146, format!("Invalid data type for JSON data in argument {argument} to function {name}; a JSON string or JSON type is required."))
}

/// An SQL value put into a document.
fn scalar(c: &Call, a: &[Value], i: usize, env: &mut Env) -> Result<Json> {
    cast::to_json_scalar(&a[i], c.arg(i), env).map(Arc::unwrap_or_clone)
}

fn path(c: &Call, a: &[Value], i: usize, first: usize, env: &mut Env) -> Result<Path> {
    if let Some(Some(p)) = c.data::<Vec<Option<Path>>>().and_then(|d| d.get(i - first)) {
        return Ok(p.clone());
    }
    Path::parse(&utf8(c, a, i, env))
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
    for i in (0..a.len()).step_by(2) {
        if a[i].is_null() {
            return Err(Error::new(3158, "JSON documents may not contain NULL member names."));
        }
        m.push((utf8(c, a, i, env).into(), scalar(c, a, i + 1, env)?));
    }
    Ok(json(Json::object(m)))
}

fn quote(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if c.arg(0).is_binary() {
        return Err(Error::new(3144, "Cannot create a JSON value from a string with CHARACTER SET 'binary'."));
    }
    if !c.arg(0).is_string() {
        return Err(Error::new(3064, "Incorrect type for argument 1 in function json_quote."));
    }
    let mut s = String::new();
    crate::json::quote(&utf8(c, a, 0, env), &mut s);
    Ok(made(c, &s))
}

fn unquote(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if let Value::Json(j) = &a[0] {
        return Ok(made(c, &j.unquoted()));
    }
    let s = utf8(c, a, 0, env);
    if s.len() < 2 || !s.starts_with('"') || !s.ends_with('"') {
        return Ok(made(c, &s));
    }
    Ok(made(c, &doc(c, a, 0, env)?.unquoted()))
}

fn extract(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let d = doc(c, a, 0, env)?;
    let mut found: Vec<Json> = Vec::new();
    let mut many = a.len() > 2;
    for i in 1..a.len() {
        let p = path(c, a, i, 1, env)?;
        many |= p.is_multiple();
        found.extend(p.find(&d).into_iter().cloned());
    }
    Ok(match found.len() {
        0 => Value::Null,
        1 if !many => json(found.remove(0)),
        _ => json(Json::Array(found)),
    })
}

/// Applies `f` to the document, or to what the second argument's path finds in it.
fn at(c: &Call, a: &[Value], env: &mut Env, f: fn(&Json) -> i64) -> Result<Value> {
    let d = doc(c, a, 0, env)?;
    if a.len() == 1 {
        return Ok(Value::Int(f(&d)));
    }
    let p = Path::parse(&utf8(c, a, 1, env))?;
    if p.is_multiple() {
        return Err(Error::new(3149, "In this situation, path expressions may not contain the * and ** tokens or an array range."));
    }
    Ok(p.find(&d).first().map_or(Value::Null, |j| Value::Int(f(j))))
}

fn keys(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let d = doc(c, a, 0, env)?;
    let at = if a.len() == 2 { one_path(c, a, 1, 1, env)? } else { Path { legs: Vec::new() } };
    Ok(match at.find(&d).first() {
        Some(Json::Object(m)) => json(Json::Array(m.iter().map(|x| Json::String(x.0.clone())).collect())),
        _ => Value::Null,
    })
}

fn holds(doc: &Json, what: &Json) -> bool {
    match (doc, what) {
        (Json::Array(a), Json::Array(b)) => b.iter().all(|y| a.iter().any(|x| holds(x, y))),
        (Json::Array(a), _) => a.iter().any(|x| holds(x, what)),
        (Json::Object(_), Json::Object(b)) => b.iter().all(|(k, y)| doc.get(k).is_some_and(|x| holds(x, y))),
        _ => doc == what,
    }
}

fn contains(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (d, what) = (doc(c, a, 0, env)?, doc(c, a, 1, env)?);
    if a.len() == 2 {
        return Ok(Value::bool(holds(&d, &what)));
    }
    let p = one_path(c, a, 2, 2, env)?;
    Ok(p.find(&d).first().map_or(Value::Null, |x| Value::bool(holds(x, &what))))
}

/// `'one'` is false, `'all'` true; 3154 for others.
fn all_or_one(c: &Call, a: &[Value], env: &mut Env) -> Result<bool> {
    match utf8(c, a, 1, env).to_ascii_lowercase().as_str() {
        "one" => Ok(false),
        "all" => Ok(true),
        _ => Err(Error::new(3154, format!("The oneOrAll argument to {} may take these values: 'one' or 'all'.", c.def.name))),
    }
}

fn contains_path(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let d = doc(c, a, 0, env)?;
    let all = all_or_one(c, a, env)?;
    for i in 2..a.len() {
        let found = !Path::parse(&utf8(c, a, i, env))?.find(&d).is_empty();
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
            let s = utf8(c, a, 3, env);
            let mut it = s.chars();
            let e = it.next();
            if it.next().is_some() {
                return Err(Error::new(1210, "Incorrect arguments to ESCAPE"));
            }
            e.or(Some('\\'))
        }
        _ => Some('\\'),
    };
    let like = Like::new(utf8(c, a, 2, env).as_bytes(), escape, Collation::UTF8MB4_BIN);
    let mut under = Vec::new();
    if a.len() > 4 {
        for i in 4..a.len() {
            under.push(Path::parse(&utf8(c, a, i, env))?);
        }
    }
    let mut hits = Vec::new();
    walk(&d, &mut String::from("$"), &mut |j, at| {
        if let Json::String(s) = j
            && (all || hits.is_empty()) && like.matches(s.as_bytes()) {
                hits.push((std::ptr::from_ref(j), at.to_string()));
            }
    });
    if !under.is_empty() {
        // Only what a path finds, or is inside of what it finds.
        let mut inside = std::collections::HashSet::new();
        for p in &under {
            for root in p.find(&d) {
                walk(root, &mut String::new(), &mut |j, _| { inside.insert(std::ptr::from_ref(j)); });
            }
        }
        hits.clear();
        walk(&d, &mut String::from("$"), &mut |j, at| {
            if let Json::String(s) = j
                && (all || hits.is_empty()) && inside.contains(&std::ptr::from_ref(j)) && like.matches(s.as_bytes()) {
                    hits.push((std::ptr::from_ref(j), at.to_string()));
                }
        });
    }
    let mut found: Vec<Json> = hits.into_iter().map(|h| Json::string(h.1)).collect();
    Ok(match found.len() {
        0 => Value::Null,
        1 => json(found.remove(0)),
        _ => json(Json::Array(found)),
    })
}

fn walk(j: &Json, at: &mut String, f: &mut impl FnMut(&Json, &str)) {
    f(j, at);
    let len = at.len();
    match j {
        Json::Array(a) => for (i, x) in a.iter().enumerate() {
            at.push_str(&format!("[{i}]"));
            walk(x, at, f);
            at.truncate(len);
        },
        Json::Object(m) => for (k, x) in m {
            at.push('.');
            let plain = k.starts_with(|c: char| c.is_alphabetic() || c == '_' || c == '$') && k.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$');
            if plain { at.push_str(k) } else { crate::json::quote(k, at) }
            walk(x, at, f);
            at.truncate(len);
        },
        _ => {}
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
    let mut d = Arc::unwrap_or_clone(doc(c, a, 0, env)?);
    for i in (1..a.len()).step_by(2) {
        let p = one_path(c, a, i, usize::MIN, env)?;
        let v = scalar(c, a, i + 1, env)?;
        edit(&mut d, &p, how(v));
        if d.depth() > crate::json::MAX_DEPTH {
            return Err(Error::new(3157, "The JSON document exceeds the maximum depth."));
        }
    }
    Ok(json(d))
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
    let mut d = Arc::unwrap_or_clone(doc(c, a, 0, env)?);
    for i in 1..a.len() {
        let p = one_path(c, a, i, 1, env)?;
        if p.legs.is_empty() {
            return Err(Error::new(3153, "The path expression '$' is not allowed in this context."));
        }
        edit(&mut d, &p, Edit::Remove);
    }
    Ok(json(d))
}

fn merged(c: &Call, a: &[Value], env: &mut Env, f: fn(Json, Json) -> Json) -> Result<Value> {
    let mut d = Arc::unwrap_or_clone(doc(c, a, 0, env)?);
    for i in 1..a.len() {
        d = f(d, Arc::unwrap_or_clone(doc(c, a, i, env)?));
    }
    if d.depth() > crate::json::MAX_DEPTH {
        return Err(Error::new(3157, "The JSON document exceeds the maximum depth."));
    }
    Ok(json(d))
}

fn preserve(a: Json, b: Json) -> Json {
    match (a, b) {
        (Json::Object(a), Json::Object(b)) => {
            let mut out = a;
            for (k, v) in b {
                match out.iter().position(|x| x.0 == k) {
                    Some(i) => {
                        let old = std::mem::replace(&mut out[i].1, Json::Null);
                        out[i].1 = preserve(old, v);
                    }
                    None => out.push((k, v)),
                }
            }
            Json::object(out)
        }
        (a, b) => {
            let list = |j| if let Json::Array(x) = j { x } else { vec![j] };
            let mut out = list(a);
            out.extend(list(b));
            Json::Array(out)
        }
    }
}

/// RFC 7396. NULL makes the result NULL unless something later replaces it whole.
fn merge_patch(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let mut d: Option<Json> = if a[0].is_null() { None } else { Some(Arc::unwrap_or_clone(doc(c, a, 0, env)?)) };
    for i in 1..a.len() {
        d = if a[i].is_null() {
            None
        } else {
            let p = Arc::unwrap_or_clone(doc(c, a, i, env)?);
            match (d, p) {
                (d, p @ Json::Object(_)) => d.map(|d| patch(d, p)),
                (_, p) => Some(p),
            }
        };
    }
    Ok(d.map_or(Value::Null, json))
}

fn patch(d: Json, p: Json) -> Json {
    let Json::Object(p) = p else { return p };
    let mut out = if let Json::Object(m) = d { m } else { Vec::new() };
    for (k, v) in p {
        let i = out.iter().position(|x| x.0 == k);
        match (i, v) {
            (Some(i), Json::Null) => { out.remove(i); }
            (None, Json::Null) => {}
            (Some(i), v) => {
                let old = std::mem::replace(&mut out[i].1, Json::Null);
                out[i].1 = patch(old, v);
            }
            (None, v) => out.push((k, patch(Json::Null, v))),
        }
    }
    Json::object(out)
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

fn overlaps(a: &Json, b: &Json) -> bool {
    match (a, b) {
        (Json::Array(x), Json::Array(y)) => x.iter().any(|x| y.contains(x)),
        (Json::Array(x), y) | (y, Json::Array(x)) => x.contains(y),
        (Json::Object(x), Json::Object(_)) => x.iter().any(|(k, v)| b.get(k) == Some(v)),
        _ => a == b,
    }
}

fn member_of(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (x, d) = (scalar(c, a, 0, env)?, doc(c, a, 1, env)?);
    Ok(Value::bool(match &*d {
        Json::Array(m) => m.contains(&x),
        j => *j == x,
    }))
}

/// `JSON_VALUE(doc, path RETURNING type)` without its ON EMPTY and ON ERROR, which are the
/// engine's: `Ok(None)` when nothing (or more than one thing) is there.
pub fn json_value(doc: &Json, path: &Path, to: &Type, env: &mut Env) -> Result<Option<Value>> {
    let found = path.find(doc);
    let [one] = found[..] else { return Ok(None) };
    if matches!(one, Json::Array(_) | Json::Object(_)) && to.kind != Kind::Json && !to.is_string() {
        return Err(Error::new(3966, "Can't store an array or an object in the scalar JSON_VALUE returns."));
    }
    let (v, from) = match one {
        Json::Null => return Ok(Some(Value::Null)),
        j if to.kind == Kind::Json => (Value::Json(Arc::new(j.clone())), Arg::of(Type::new(Kind::Json)).ty),
        j if to.is_string() => (Value::str(&j.unquoted()), Type::varchar(0, Collation::DEFAULT)),
        j => (Value::Json(Arc::new(j.clone())), Type::new(Kind::Json)),
    };
    cast::cast(&v, &from, to, env).map(Some)
}
