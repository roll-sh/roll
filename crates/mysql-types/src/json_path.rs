//! JSON paths: `$.a[0]`, `$[last]`, `$[1 to 3]`, `$.*`, `$**.b`.

use crate::error::{Error, Result};
use crate::json::Json;

#[derive(Clone, Debug, PartialEq)]
pub enum Leg {
    Key(String),
    AnyKey,
    Cell(Place),
    AnyCell,
    Range(Place, Place),
    /// `**`: this place and everything under it.
    Under,
}

/// A place in an array, from its start or (`last`) its end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place {
    Start(u32),
    End(u32),
}

impl Place {
    /// The index in an array of `n`; past the end it is `n` or more, before the start `None`.
    fn at(self, n: usize) -> Option<usize> {
        match self {
            Place::Start(i) => Some(i as usize),
            Place::End(i) => n.checked_sub(1 + i as usize),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Path {
    pub legs: Vec<Leg>,
}

impl Path {
    /// 3143 with the place of the error.
    pub fn parse(s: &str) -> Result<Path> {
        let mut p = PathParser { s, at: 0 };
        p.path().ok_or_else(|| Error::new(3143, format!("Invalid JSON path expression. The error is around character position {}.", s[..p.at.min(s.len())].chars().count())))
    }

    /// It can match more than one place.
    pub fn is_multiple(&self) -> bool {
        self.legs.iter().any(|l| matches!(l, Leg::AnyKey | Leg::AnyCell | Leg::Under | Leg::Range(..)))
    }

    /// Everything it matches, in the document's order, each once.
    pub fn find<'a>(&self, doc: &'a Json) -> Vec<&'a Json> {
        let mut now = vec![doc];
        for leg in &self.legs {
            let mut next: Vec<&'a Json> = Vec::new();
            for j in now {
                step(j, leg, &mut next);
            }
            if *leg == Leg::Under && next.len() > 1 {
                let mut seen = std::collections::HashSet::new();
                next.retain(|j| seen.insert(std::ptr::from_ref::<Json>(j)));
            }
            now = next;
        }
        now
    }
}

fn step<'a>(j: &'a Json, leg: &Leg, out: &mut Vec<&'a Json>) {
    match (leg, j) {
        (Leg::Key(k), _) => out.extend(j.get(k)),
        (Leg::AnyKey, Json::Object(m)) => out.extend(m.iter().map(|x| &x.1)),
        (Leg::Cell(p), Json::Array(a)) => out.extend(p.at(a.len()).and_then(|i| a.get(i))),
        // A value that is no array is an array of itself.
        (Leg::Cell(Place::Start(0) | Place::End(0)), _) => out.push(j),
        (Leg::AnyCell, Json::Array(a)) => out.extend(a),
        (Leg::Range(from, to), Json::Array(a)) => {
            let from = from.at(a.len()).unwrap_or(0);
            if let Some(to) = to.at(a.len()) {
                out.extend(a.iter().take(to.saturating_add(1)).skip(from));
            }
        }
        (Leg::Range(from, to), _) if from.at(1).unwrap_or(0) == 0 && to.at(1).is_some() => out.push(j),
        (Leg::Under, _) => {
            out.push(j);
            match j {
                Json::Array(a) => a.iter().for_each(|x| step(x, leg, out)),
                Json::Object(m) => m.iter().for_each(|x| step(&x.1, leg, out)),
                _ => {}
            }
        }
        _ => {}
    }
}

struct PathParser<'a> {
    s: &'a str,
    at: usize,
}

impl PathParser<'_> {
    fn peek(&self) -> Option<char> {
        self.s[self.at..].chars().next()
    }

    fn space(&mut self) {
        while let Some(c) = self.peek().filter(|c| c.is_ascii_whitespace()) {
            self.at += c.len_utf8();
        }
    }

    fn eat(&mut self, t: &str) -> bool {
        let hit = self.s[self.at..].starts_with(t);
        if hit {
            self.at += t.len();
        }
        hit
    }

    fn path(&mut self) -> Option<Path> {
        self.space();
        if !self.eat("$") {
            return None;
        }
        let mut legs = Vec::new();
        loop {
            self.space();
            match self.peek() {
                None => break,
                Some('.') => {
                    self.at += 1;
                    self.space();
                    legs.push(if self.eat("*") { Leg::AnyKey } else { Leg::Key(self.key()?) });
                }
                Some('[') => {
                    self.at += 1;
                    self.space();
                    if self.eat("*") {
                        legs.push(Leg::AnyCell);
                    } else {
                        let from = self.place()?;
                        let had_space = self.peek().is_some_and(|c| c.is_ascii_whitespace());
                        self.space();
                        if had_space && self.eat("to") {
                            if !self.peek().is_some_and(|c| c.is_ascii_whitespace()) {
                                return None;
                            }
                            self.space();
                            let to = self.place()?;
                            // A range that ends before it starts is an error, not empty.
                            let backwards = match (from, to) {
                                (Place::Start(a), Place::Start(b)) => a > b,
                                (Place::End(a), Place::End(b)) => a < b,
                                _ => false,
                            };
                            if backwards {
                                return None;
                            }
                            legs.push(Leg::Range(from, to));
                        } else {
                            legs.push(Leg::Cell(from));
                        }
                    }
                    self.space();
                    if !self.eat("]") {
                        return None;
                    }
                }
                Some('*') if self.eat("**") => {
                    // `**` needs something after it.
                    if self.at >= self.s.len() || self.peek() == Some('*') {
                        return None;
                    }
                    legs.push(Leg::Under);
                }
                _ => return None,
            }
        }
        Some(Path { legs })
    }

    fn key(&mut self) -> Option<String> {
        if self.peek() == Some('"') {
            let rest = &self.s[self.at..];
            let mut end = 1;
            while !matches!(rest.as_bytes().get(end)?, b'"') {
                end += if rest.as_bytes()[end] == b'\\' { 2 } else { 1 };
            }
            let Ok(Json::String(k)) = Json::parse(rest.get(..=end)?) else { return None };
            self.at += end + 1;
            return Some(k.into());
        }
        let from = self.at;
        while let Some(c) = self.peek() {
            let ok = c.is_alphabetic() || c == '_' || c == '$' || self.at > from && c.is_alphanumeric();
            if !ok {
                break;
            }
            self.at += c.len_utf8();
        }
        (self.at > from).then(|| self.s[from..self.at].to_string())
    }

    fn number(&mut self) -> Option<u32> {
        let n = self.s[self.at..].bytes().take_while(u8::is_ascii_digit).count();
        let v = self.s[self.at..self.at + n].parse().ok()?;
        self.at += n;
        Some(v)
    }

    fn place(&mut self) -> Option<Place> {
        if self.eat("last") {
            self.space();
            if self.eat("-") {
                self.space();
                return self.number().map(Place::End);
            }
            return Some(Place::End(0));
        }
        self.number().map(Place::Start)
    }
}

/// What to do at the place a path (without wildcards) names.
pub enum Edit {
    /// Replace what's there, add what isn't.
    Set(Json),
    Insert(Json),
    Replace(Json),
    Remove,
    ArrayAppend(Json),
    /// The path ends in a cell: the value goes before what's there.
    ArrayInsert(Json),
}

/// Edits `doc` at `path`. What the path doesn't find changes nothing.
pub fn edit(doc: &mut Json, path: &Path, e: Edit) {
    let Some((last, before)) = path.legs.split_last() else {
        match e {
            Edit::Set(v) | Edit::Replace(v) => *doc = v,
            Edit::ArrayAppend(v) => append(doc, v),
            _ => {}
        }
        return;
    };
    let mut at = doc;
    for leg in before {
        let Some(next) = place_mut(at, leg) else { return };
        at = next;
    }
    match e {
        Edit::ArrayAppend(v) => {
            if let Some(x) = place_mut(at, last) {
                append(x, v);
            }
        }
        Edit::ArrayInsert(v) => {
            if let (Json::Array(a), Leg::Cell(p)) = (at, last) {
                let i = p.at(a.len()).unwrap_or(0).min(a.len());
                a.insert(i, v);
            }
        }
        Edit::Remove => match (at, last) {
            (Json::Array(a), Leg::Cell(p)) => {
                if let Some(i) = p.at(a.len()).filter(|i| *i < a.len()) {
                    a.remove(i);
                }
            }
            (Json::Object(m), Leg::Key(k)) => m.retain(|x| *x.0 != **k),
            _ => {}
        },
        Edit::Set(v) => put(at, last, v, true, true),
        Edit::Insert(v) => put(at, last, v, false, true),
        Edit::Replace(v) => put(at, last, v, true, false),
    }
}

fn append(x: &mut Json, v: Json) {
    match x {
        Json::Array(a) => a.push(v),
        _ => *x = Json::Array(vec![std::mem::replace(x, Json::Null), v]),
    }
}

fn place_mut<'a>(j: &'a mut Json, leg: &Leg) -> Option<&'a mut Json> {
    match (leg, j) {
        (Leg::Key(k), Json::Object(m)) => m.iter_mut().find(|x| *x.0 == **k).map(|x| &mut x.1),
        (Leg::Cell(p), Json::Array(a)) => {
            let i = p.at(a.len())?;
            a.get_mut(i)
        }
        (Leg::Cell(Place::Start(0) | Place::End(0)), j) => Some(j),
        _ => None,
    }
}

fn put(at: &mut Json, last: &Leg, v: Json, replace: bool, add: bool) {
    if let Some(x) = place_mut(at, last) {
        if replace {
            *x = v;
        }
        return;
    }
    if !add {
        return;
    }
    match (at, last) {
        (Json::Object(m), Leg::Key(k)) => {
            let i = m.partition_point(|x| crate::json::key_order(&x.0, k).is_lt());
            m.insert(i, (k.as_str().into(), v));
        }
        // Past the end it goes to the end, before the start to the start.
        (Json::Array(a), Leg::Cell(Place::Start(_))) => a.push(v),
        (Json::Array(a), Leg::Cell(Place::End(_))) => a.insert(0, v),
        (x, Leg::Cell(p)) if !matches!(x, Json::Array(_)) => {
            let old = std::mem::replace(x, Json::Null);
            *x = Json::Array(if matches!(p, Place::Start(_)) { vec![old, v] } else { vec![v, old] });
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_find_and_edit() {
        let doc = Json::parse(r#"{"a":[1,{"b":2},[3,4]],"c d":{"b":5}}"#).unwrap();
        let find = |p: &str| Path::parse(p).unwrap().find(&doc).iter().map(|j| j.to_string()).collect::<Vec<_>>().join("|");
        assert_eq!(find("$.a[1].b"), "2");
        assert_eq!(find("$.a[last][last-1]"), "3");
        assert_eq!(find("$.a[0 to 1]"), r#"1|{"b": 2}"#);
        assert_eq!(find(r#"$."c d".b"#), "5");
        assert_eq!(find("$**.b"), "2|5");
        assert_eq!(find("$.a[0][0]"), "1");
        for bad in ["", "a", "$.", "$[", "$**", "$[1 to 0]", "$.1a"] {
            assert_eq!(Path::parse(bad).unwrap_err().code, 3143, "{bad}");
        }
        let mut d = doc.clone();
        edit(&mut d, &Path::parse("$.a[9]").unwrap(), Edit::Set(Json::Int(7)));
        edit(&mut d, &Path::parse("$.e").unwrap(), Edit::Insert(Json::Null));
        edit(&mut d, &Path::parse("$.\"c d\"").unwrap(), Edit::Remove);
        assert_eq!(d.to_string(), r#"{"a": [1, {"b": 2}, [3, 4], 7], "e": null}"#);
    }
}
