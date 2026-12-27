//! JSON_SCHEMA_VALID and JSON_SCHEMA_VALIDATION_REPORT: JSON Schema's draft 4, which is what the
//! manual says MySQL follows. References go to places in the schema itself and nowhere else.

use super::json::{doc, json_type};
use super::regexp::Pattern;
use super::string::small_int;
use super::{Call, Def, def};
use crate::env::Env;
use crate::error::{Error, Result};
use crate::json::{Doc, Json, Number};
use crate::value::Value;
use crate::work::Work;
use std::collections::HashMap;
use std::sync::Arc;

pub(super) static DEFS: &[Def] = &[
    def("json_schema_valid", 2, 2, |c, e| { small_int::<1>(c, e)?; bind(c, e) }, |c, a, e| Ok(Value::bool(check(c, a, e)?.is_none()))),
    def("json_schema_validation_report", 2, 2, |c, e| { json_type(c, e)?; bind(c, e) }, |c, a, e| Ok(Value::Json(Arc::new(report(check(c, a, e)?).try_into()?)))),
];

/// Schemas in schemas, and references to references: a schema that goes deeper goes round in circles.
const DEEPEST: usize = 200;
/// Schemas applied to values. `anyOf` over references can ask for more than anybody waits for.
const STEPS: usize = 1_000_000;
/// All patterns of a schema compiled.
const PATTERNS: usize = 8 << 20;

struct Schema {
    root: Arc<Doc>,
    patterns: HashMap<Box<str>, Pattern>,
}

/// The first thing that isn't as the schema says.
struct Failure {
    keyword: &'static str,
    /// Where in each document, as a pointer.
    schema: String,
    document: String,
}

fn bind(c: &mut Call, env: &Env) -> Result<()> {
    if let Some(v @ (Value::Bytes(_) | Value::Json(_))) = &c.args[0].value {
        let s = Schema::new(doc(c, std::slice::from_ref(v), 0, &mut env.clone())?, c.def.name, &env.work)?;
        c.data = Some(Arc::new(s));
    }
    Ok(())
}

fn check(c: &Call, a: &[Value], env: &mut Env) -> Result<Option<Failure>> {
    let made;
    let schema = match c.data::<Schema>() {
        Some(s) => s,
        None => {
            made = Schema::new(doc(c, a, 0, env)?, c.def.name, &env.work)?;
            &made
        }
    };
    let document = doc(c, a, 1, env)?;
    let mut v = Validator { schema, env, left: STEPS, at: Vec::new(), document: Vec::new() };
    v.apply(&schema.root, &document, 0)
}

fn report(f: Option<Failure>) -> Json {
    let text = |s: &str| Json::string(s);
    let Some(f) = f else { return Json::object(vec![("valid".into(), Json::Bool(true))]) };
    let reason = format!("The JSON document location '{}' failed requirement '{}' at JSON Schema location '{}'", f.document, f.keyword, f.schema);
    Json::object(vec![
        ("valid".into(), Json::Bool(false)),
        ("reason".into(), text(&reason)),
        ("schema-location".into(), text(&f.schema)),
        ("document-location".into(), text(&f.document)),
        ("schema-failed-keyword".into(), text(f.keyword)),
    ])
}

impl Schema {
    fn new(root: Arc<Doc>, name: &str, work: &Work) -> Result<Schema> {
        if !matches!(&**root, Json::Object(_)) {
            return Err(Error::new(3853, format!("Invalid JSON type in argument 1 to function {name}; an object is required.")));
        }
        let mut patterns = HashMap::new();
        let mut room = PATTERNS;
        compile(&root, &mut patterns, &mut room, work)?;
        Ok(Schema { root, patterns })
    }

    /// `#/definitions/a`
    fn at(&self, reference: &str) -> Result<Option<&Json>> {
        let Some(path) = reference.strip_prefix('#') else {
            return Err(Error::unsupported("references in JSON Schema"));
        };
        let mut j: &Json = &self.root;
        for part in path.split('/').skip(1) {
            let name = percent(part).replace("~1", "/").replace("~0", "~");
            let next = match j {
                Json::Array(list) => name.parse::<usize>().ok().and_then(|n| list.get(n)),
                j => j.get(&name),
            };
            match next {
                Some(n) => j = n,
                None => return Ok(None),
            }
        }
        Ok(Some(j))
    }
}

fn percent(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut at = 0;
    while at < b.len() {
        let hex = (b[at] == b'%').then(|| s.get(at + 1..at + 3)).flatten().and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(b[at]));
        at += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Every pattern once. One that isn't a regular expression says nothing of any text.
fn compile(j: &Json, out: &mut HashMap<Box<str>, Pattern>, room: &mut usize, work: &Work) -> Result<()> {
    let mut one = |p: &str| -> Result<()> {
        if !out.contains_key(p) {
            match Pattern::plain(p, (false, false, false), *room, work) {
                Ok(Ok(r)) => drop(out.insert(p.into(), r)),
                Ok(Err(_)) => {}
                Err(e) if e.code == 3698 => return Err(Error::unsupported("a JSON schema with patterns this large")),
                Err(e) => return Err(e),
            }
            // An estimate: the crate doesn't say what one took.
            *room = room.saturating_sub(p.len() * 64 + 4096);
        }
        Ok(())
    };
    match j {
        Json::Object(m) => {
            if let Some(Json::String(p)) = j.get("pattern") {
                one(p)?;
            }
            if let Some(Json::Object(p)) = j.get("patternProperties") {
                p.iter().try_for_each(|(p, _)| one(p))?;
            }
            m.iter().try_for_each(|(_, v)| compile(v, out, room, work))
        }
        Json::Array(a) => a.iter().try_for_each(|v| compile(v, out, room, work)),
        _ => Ok(()),
    }
}

struct Validator<'a> {
    schema: &'a Schema,
    env: &'a mut Env,
    left: usize,
    /// Where it is, in the schema and in the document.
    at: Vec<String>,
    document: Vec<String>,
}

type Checked = Result<Option<Failure>>;

impl<'a> Validator<'a> {
    fn failure(&self, keyword: &'static str) -> Failure {
        let pointer = |parts: &[String]| parts.iter().fold(String::from("#"), |p, x| p + "/" + &x.replace('~', "~0").replace('/', "~1"));
        Failure { keyword, schema: pointer(&self.at), document: pointer(&self.document) }
    }

    /// Of a member or an element itself.
    fn failure_of(&mut self, member: &str, keyword: &'static str) -> Failure {
        self.document.push(member.into());
        let f = self.failure(keyword);
        self.document.pop();
        f
    }

    fn inside(&mut self, path: &[&str], member: Option<String>, schema: &'a Json, value: &Json, depth: usize) -> Checked {
        let (at, document) = (self.at.len(), self.document.len());
        self.at.extend(path.iter().map(|p| p.to_string()));
        self.document.extend(member);
        let out = self.apply(schema, value, depth + 1);
        self.at.truncate(at);
        self.document.truncate(document);
        out
    }

    /// (The deepest document needs more than a function is given: a megabyte unoptimised.)
    fn apply(&mut self, schema: &'a Json, value: &Json, depth: usize) -> Checked {
        stacker::maybe_grow(256 << 10, 2 << 20, || self.apply_here(schema, value, depth))
    }

    fn apply_here(&mut self, schema: &'a Json, value: &Json, depth: usize) -> Checked {
        self.left = self.left.saturating_sub(1);
        if self.left == 0 || depth > DEEPEST {
            return Err(Error::unsupported("a JSON schema that takes this many steps"));
        }
        self.env.work.step(64)?;
        if let Some(Json::String(r)) = schema.get("$ref") {
            self.env.work.step(r.len())?;
            // Nothing beside it counts. One that leads nowhere says nothing.
            let Some(to) = self.schema.at(r)? else { return Ok(None) };
            let before = std::mem::replace(&mut self.at, r.split('/').skip(1).map(String::from).collect());
            let out = self.apply(to, value, depth + 1);
            self.at = before;
            return out;
        }
        if let Some(k) = self.wrong(schema, value)? {
            return Ok(Some(self.failure(k)));
        }
        if let Some(f) = self.members(schema, value, depth)? {
            return Ok(Some(f));
        }
        self.combined(schema, value, depth)
    }

    /// What is asked of the value itself.
    fn wrong(&mut self, schema: &Json, value: &Json) -> Result<Option<&'static str>> {
        let number = |k: &str| schema.get(k).and_then(Json::number);
        let count = |k: &str| match schema.get(k) {
            Some(Json::Int(n)) => u64::try_from(*n).ok(),
            Some(Json::UInt(n)) => Some(*n),
            _ => None,
        };
        let yes = |k: &str| matches!(schema.get(k), Some(Json::Bool(true)));
        match schema.get("type") {
            Some(Json::String(t)) if !is_a(value, t) => return Ok(Some("type")),
            Some(Json::Array(list)) if !list.iter().any(|t| matches!(t, Json::String(t) if is_a(value, t))) => return Ok(Some("type")),
            _ => {}
        }
        if let Some(Json::Array(list)) = schema.get("enum") {
            let mut there = false;
            for v in list {
                there |= v.is(value, &mut self.env.work)?;
            }
            if !there {
                return Ok(Some("enum"));
            }
        }
        if let Some(n) = value.number() {
            if number("minimum").is_some_and(|m| if yes("exclusiveMinimum") { n.compare(&m).is_le() } else { n.compare(&m).is_lt() }) {
                return Ok(Some("minimum"));
            }
            if number("maximum").is_some_and(|m| if yes("exclusiveMaximum") { n.compare(&m).is_ge() } else { n.compare(&m).is_gt() }) {
                return Ok(Some("maximum"));
            }
            if number("multipleOf").is_some_and(|m| !divides(&m, &n)) {
                return Ok(Some("multipleOf"));
            }
        }
        match value {
            Json::String(s) => {
                let length = s.chars().count() as u64;
                match () {
                    _ if count("minLength").is_some_and(|n| length < n) => return Ok(Some("minLength")),
                    _ if count("maxLength").is_some_and(|n| length > n) => return Ok(Some("maxLength")),
                    _ => {}
                }
                self.env.work.step(s.len() / 16)?;
                if let Some(Json::String(p)) = schema.get("pattern")
                    && self.fits(p, s)? == Some(false)
                {
                    return Ok(Some("pattern"));
                }
            }
            Json::Array(a) => match () {
                _ if count("minItems").is_some_and(|n| (a.len() as u64) < n) => return Ok(Some("minItems")),
                _ if count("maxItems").is_some_and(|n| a.len() as u64 > n) => return Ok(Some("maxItems")),
                _ => {}
            },
            Json::Object(m) => {
                if let Some(Json::Array(names)) = schema.get("required")
                    && self.env.work.step(names.len() * 4).map(|_| true)?
                    && names.iter().any(|n| matches!(n, Json::String(n) if value.get(n).is_none()))
                {
                    return Ok(Some("required"));
                }
                match () {
                    _ if count("minProperties").is_some_and(|n| (m.len() as u64) < n) => return Ok(Some("minProperties")),
                    _ if count("maxProperties").is_some_and(|n| m.len() as u64 > n) => return Ok(Some("maxProperties")),
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(None)
    }

    /// Whether a pattern of the schema matches; `None` for one that is none.
    fn fits(&mut self, pattern: &str, s: &str) -> Result<Option<bool>> {
        self.schema.patterns.get(pattern).map(|p| p.is_match(s, &mut self.env.work)).transpose()
    }

    /// What is asked of what is in it.
    fn members(&mut self, schema: &'a Json, value: &Json, depth: usize) -> Checked {
        let more = |k: &str| schema.get(k);
        match value {
            Json::Object(m) => {
                let properties = more("properties");
                let by_pattern = match more("patternProperties") {
                    Some(Json::Object(p)) => &p[..],
                    _ => &[],
                };
                for (name, v) in m {
                    let mut known = false;
                    if let Some(s) = properties.and_then(|p| p.get(name)) {
                        known = true;
                        if let Some(f) = self.inside(&["properties", name], Some(name.to_string()), s, v, depth)? {
                            return Ok(Some(f));
                        }
                    }
                    for (p, s) in by_pattern {
                        if self.fits(p, name)? == Some(true) {
                            known = true;
                            if let Some(f) = self.inside(&["patternProperties", p], Some(name.to_string()), s, v, depth)? {
                                return Ok(Some(f));
                            }
                        }
                    }
                    match more("additionalProperties") {
                        Some(Json::Bool(false)) if !known => return Ok(Some(self.failure_of(name, "additionalProperties"))),
                        Some(s @ Json::Object(_)) if !known => {
                            if let Some(f) = self.inside(&["additionalProperties"], Some(name.to_string()), s, v, depth)? {
                                return Ok(Some(f));
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(Json::Object(d)) = more("dependencies") {
                    for (name, needs) in d.iter().filter(|(n, _)| value.get(n).is_some()) {
                        match needs {
                            Json::Array(names) if names.iter().any(|n| matches!(n, Json::String(n) if value.get(n).is_none())) => return Ok(Some(self.failure("dependencies"))),
                            Json::Object(_) => if let Some(f) = self.inside(&["dependencies", name], None, needs, value, depth)? {
                                return Ok(Some(f));
                            },
                            _ => {}
                        }
                    }
                }
            }
            Json::Array(list) => {
                self.env.work.step(list.len() * 4)?;
                if matches!(more("uniqueItems"), Some(Json::Bool(true)))
                    && let Some(n) = again(list)
                {
                    return Ok(Some(self.failure_of(&n.to_string(), "uniqueItems")));
                }
                for (n, v) in list.iter().enumerate() {
                    let place = n.to_string();
                    let failed = match more("items") {
                        Some(s @ Json::Object(_)) => self.inside(&["items"], Some(place), s, v, depth)?,
                        Some(Json::Array(each)) => match (each.get(n), more("additionalItems")) {
                            (Some(s), _) => self.inside(&["items", &place], Some(place.clone()), s, v, depth)?,
                            (None, Some(Json::Bool(false))) => Some(self.failure("additionalItems")),
                            (None, Some(s @ Json::Object(_))) => self.inside(&["additionalItems"], Some(place), s, v, depth)?,
                            _ => None,
                        },
                        _ => None,
                    };
                    if failed.is_some() {
                        return Ok(failed);
                    }
                }
            }
            _ => {}
        }
        Ok(None)
    }

    fn combined(&mut self, schema: &'a Json, value: &Json, depth: usize) -> Checked {
        for (keyword, fits) in [("allOf", None), ("anyOf", Some(1..=usize::MAX)), ("oneOf", Some(1..=1))] {
            let Some(Json::Array(list)) = schema.get(keyword) else { continue };
            let mut good = 0;
            for (n, s) in list.iter().enumerate() {
                match self.inside(&[keyword, &n.to_string()], None, s, value, depth)? {
                    None => good += 1,
                    Some(_) if fits.is_none() => return Ok(Some(self.failure("allOf"))),
                    Some(_) => {}
                }
            }
            if fits.is_some_and(|f| !f.contains(&good)) {
                return Ok(Some(self.failure(keyword)));
            }
        }
        if let Some(s) = schema.get("not")
            && self.inside(&["not"], None, s, value, depth)?.is_none()
        {
            return Ok(Some(self.failure("not")));
        }
        Ok(None)
    }
}

/// The first element that was there before.
fn again(list: &[Json]) -> Option<usize> {
    let mut order: Vec<usize> = (0..list.len()).collect();
    order.sort_by(|a, b| list[*a].compare(&list[*b]).then(a.cmp(b)));
    order.windows(2).filter(|w| list[w[0]].compare(&list[w[1]]).is_eq()).map(|w| w[1]).min()
}

fn is_a(value: &Json, name: &str) -> bool {
    match name {
        "null" => matches!(value, Json::Null),
        "boolean" => matches!(value, Json::Bool(_)),
        "integer" => matches!(value, Json::Int(_) | Json::UInt(_)),
        "number" => value.number().is_some(),
        "array" => matches!(value, Json::Array(_)),
        "object" => matches!(value, Json::Object(_)),
        // SQL's dates and bytes are texts in JSON.
        "string" => !matches!(value, Json::Null | Json::Bool(_) | Json::Array(_) | Json::Object(_)) && value.number().is_none(),
        _ => false,
    }
}

fn divides(by: &Number, n: &Number) -> bool {
    match (by, n) {
        (Number::Decimal(m), Number::Decimal(n)) if !m.is_zero() => matches!(n.rem(m), Some(Ok(r)) if r.is_zero()),
        _ => {
            let (m, n) = (by.as_f64(), n.as_f64());
            // Of two doubles it can only be nearly so.
            let times = n / m;
            m != 0.0 && (times - times.round()).abs() < 1e-9 * times.abs().max(1.0)
        }
    }
}
