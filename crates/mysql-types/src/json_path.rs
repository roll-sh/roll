//! JSON paths: `$.a[0]`, `$[last]`, `$[1 to 3]`, `$.*`, `$**.b`.

use crate::error::{Error, Result};
use crate::json::{Json, MAX_DEPTH, key_order, push, too_deep};
use crate::work::{Held, Work};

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
    pub fn find<'a>(&self, doc: &'a Json, work: &mut Work) -> Result<Found<'a>> {
        let mut now = Found { places: vec![doc], held: work.nothing() };
        for leg in &self.legs {
            let mut next = Found { places: Vec::new(), held: work.nothing() };
            for j in &now.places {
                next.step(j, leg, work)?;
            }
            // Of places in one another the inner ones are found again.
            if *leg == Leg::Under && now.places.len() > 1 {
                let _held = work.take(next.places.len() * 32)?;
                let mut seen = std::collections::HashSet::with_capacity(next.places.len());
                next.places.retain(|j| seen.insert(std::ptr::from_ref::<Json>(j)));
            }
            now = next;
        }
        Ok(now)
    }
}

/// Places in a document.
pub struct Found<'a> {
    places: Vec<&'a Json>,
    held: Held,
}

impl<'a> std::ops::Deref for Found<'a> {
    type Target = [&'a Json];

    fn deref(&self) -> &[&'a Json] {
        &self.places
    }
}

impl<'a> Found<'a> {
    fn add(&mut self, places: impl ExactSizeIterator<Item = &'a Json>, work: &mut Work) -> Result<()> {
        work.step(1 + places.len() / 4)?;
        for j in places {
            push(&mut self.places, j, &mut self.held)?;
        }
        Ok(())
    }

    fn step(&mut self, j: &'a Json, leg: &Leg, work: &mut Work) -> Result<()> {
        match (leg, j) {
            (Leg::Key(k), _) => self.add(j.get(k).into_iter(), work),
            (Leg::AnyKey, Json::Object(m)) => self.add(m.iter().map(|x| &x.1), work),
            (Leg::Cell(p), Json::Array(a)) => self.add(p.at(a.len()).and_then(|i| a.get(i)).into_iter(), work),
            // A value that is no array is an array of itself.
            (Leg::Cell(Place::Start(0) | Place::End(0)), _) => self.add([j].into_iter(), work),
            (Leg::AnyCell, Json::Array(a)) => self.add(a.iter(), work),
            (Leg::Range(from, to), Json::Array(a)) => {
                let from = from.at(a.len()).unwrap_or(0).min(a.len());
                match to.at(a.len()) {
                    Some(to) => self.add(a[..to.saturating_add(1).min(a.len())].get(from..).unwrap_or(&[]).iter(), work),
                    None => Ok(()),
                }
            }
            (Leg::Range(from, to), _) if from.at(1).unwrap_or(0) == 0 && to.at(1).is_some() => self.add([j].into_iter(), work),
            (Leg::Under, _) => {
                self.add([j].into_iter(), work)?;
                match j {
                    Json::Array(a) => a.iter().try_for_each(|x| self.step(x, leg, work)),
                    Json::Object(m) => m.iter().try_for_each(|x| self.step(&x.1, leg, work)),
                    _ => Ok(()),
                }
            }
            _ => Ok(()),
        }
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

/// Edits `doc` at `path`. What the path doesn't find changes nothing. 3157 when the document is too deep now: only
/// where it was changed is looked at, and each edit is, so that many don't add up.
pub fn edit(doc: &mut Json, path: &Path, e: Edit, work: &mut Work) -> Result<()> {
    if edited(doc, path, e, work)? > MAX_DEPTH { Err(too_deep()) } else { Ok(()) }
}

/// How many arrays and objects are in one another now where it was changed.
fn edited(doc: &mut Json, path: &Path, e: Edit, work: &mut Work) -> Result<usize> {
    let Some((last, before)) = path.legs.split_last() else {
        return Ok(match e {
            Edit::Set(v) | Edit::Replace(v) => {
                *doc = v;
                doc.nested()
            }
            Edit::ArrayAppend(v) => append(doc, v, work)?,
            _ => 0,
        });
    };
    let mut at = doc;
    // Arrays and objects around it.
    let mut around = 0;
    for leg in before {
        work.step(1)?;
        around += goes_in(at, leg) as usize;
        let Some(next) = place_mut(at, leg) else { return Ok(0) };
        at = next;
    }
    // What stands behind it moves.
    let moved = |list: usize, i: usize| (list - i) / 4;
    let under = match e {
        Edit::ArrayAppend(v) => {
            around += goes_in(at, last) as usize;
            match place_mut(at, last) {
                Some(x) => append(x, v, work)?,
                None => return Ok(0),
            }
        }
        Edit::ArrayInsert(v) => match (at, last) {
            (Json::Array(a), Leg::Cell(p)) => {
                let i = p.at(a.len()).unwrap_or(0).min(a.len());
                work.step(moved(a.len(), i))?;
                let under = 1 + v.nested();
                a.insert(i, v);
                under
            }
            _ => 0,
        },
        Edit::Remove => {
            match (at, last) {
                (Json::Array(a), Leg::Cell(p)) => {
                    if let Some(i) = p.at(a.len()).filter(|i| *i < a.len()) {
                        work.step(moved(a.len(), i))?;
                        a.remove(i);
                    }
                }
                (Json::Object(m), Leg::Key(k)) => {
                    if let Ok(i) = m.binary_search_by(|x| key_order(&x.0, k)) {
                        work.step(moved(m.len(), i))?;
                        m.remove(i);
                    }
                }
                _ => {}
            }
            0
        }
        Edit::Set(v) => put(at, last, v, true, true, work)?,
        Edit::Insert(v) => put(at, last, v, false, true, work)?,
        Edit::Replace(v) => put(at, last, v, true, false, work)?,
    };
    Ok(if under == 0 { 0 } else { around + under })
}

fn append(x: &mut Json, v: Json, work: &mut Work) -> Result<usize> {
    let under = 1 + v.nested();
    match x {
        Json::Array(a) => {
            a.push(v);
            Ok(under)
        }
        _ => {
            work.step(x.heap_size() / 32)?;
            let old = std::mem::take(x);
            let under = under.max(1 + old.nested());
            *x = Json::Array(vec![old, v]);
            Ok(under)
        }
    }
}

/// Not for `[0]` of what is no array: that is the value itself.
fn goes_in(at: &Json, leg: &Leg) -> bool {
    matches!(leg, Leg::Key(_)) || matches!(at, Json::Array(_))
}

fn place_mut<'a>(j: &'a mut Json, leg: &Leg) -> Option<&'a mut Json> {
    match (leg, j) {
        (Leg::Key(k), Json::Object(m)) => m.binary_search_by(|x| key_order(&x.0, k)).ok().map(|i| &mut m[i].1),
        (Leg::Cell(p), Json::Array(a)) => {
            let i = p.at(a.len())?;
            a.get_mut(i)
        }
        (Leg::Cell(Place::Start(0) | Place::End(0)), j) => Some(j),
        _ => None,
    }
}

fn put(at: &mut Json, last: &Leg, v: Json, replace: bool, add: bool, work: &mut Work) -> Result<usize> {
    let under = 1 + v.nested();
    let inside = goes_in(at, last);
    if let Some(x) = place_mut(at, last) {
        if replace {
            *x = v;
        }
        // (`$.a[0]` of what is no array is `$.a`.)
        return Ok(if replace { under - !inside as usize } else { 0 });
    }
    if !add {
        return Ok(0);
    }
    match (at, last) {
        (Json::Object(m), Leg::Key(k)) => {
            let i = m.partition_point(|x| key_order(&x.0, k).is_lt());
            work.step((m.len() - i) / 4)?;
            m.insert(i, (k.as_str().into(), v));
        }
        // Past the end it goes to the end, before the start to the start.
        (Json::Array(a), Leg::Cell(Place::Start(_))) => a.push(v),
        (Json::Array(a), Leg::Cell(Place::End(_))) => {
            work.step(a.len() / 4)?;
            a.insert(0, v);
        }
        (x, Leg::Cell(p)) if !matches!(x, Json::Array(_)) => {
            work.step(x.heap_size() / 32)?;
            let old = std::mem::take(x);
            let under = under.max(1 + old.nested());
            *x = Json::Array(if matches!(p, Place::Start(_)) { vec![old, v] } else { vec![v, old] });
            return Ok(under);
        }
        _ => return Ok(0),
    }
    Ok(under)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_find_and_edit() {
        let doc = Json::parse(r#"{"a":[1,{"b":2},[3,4]],"c d":{"b":5}}"#).unwrap();
        let find = |p: &str| Path::parse(p).unwrap().find(&doc, &mut Work::default()).unwrap().iter().map(|j| j.to_string()).collect::<Vec<_>>().join("|");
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
        edit(&mut d, &Path::parse("$.a[9]").unwrap(), Edit::Set(Json::Int(7)), &mut Work::default()).unwrap();
        edit(&mut d, &Path::parse("$.e").unwrap(), Edit::Insert(Json::Null), &mut Work::default()).unwrap();
        edit(&mut d, &Path::parse("$.\"c d\"").unwrap(), Edit::Remove, &mut Work::default()).unwrap();
        assert_eq!(d.to_string(), r#"{"a": [1, {"b": 2}, [3, 4], 7], "e": null}"#);
    }
}
