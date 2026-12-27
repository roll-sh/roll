//! Locations of fields in a JSON body, for the `[line:col]` prefixes of Elasticsearch's
//! `ObjectParser` errors (`[1:28] [index_template] unknown field [foo]`).
//!
//! Bodies are parsed into values without positions (keeping the hot path lean); when an error
//! needs a location, the raw body is scanned once more to find it. Columns are 1-based byte
//! offsets in the line, like Jackson's: a field name is located at its opening quote, a value
//! at its first byte.

/// One step of a path into a JSON document.
#[derive(Clone, Copy, Debug)]
pub enum Seg<'a> {
    Key(&'a str),
    Index(usize),
}

/// What to locate at the end of the path.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target {
    /// The field name of the last `Key`.
    Name,
    /// The value at the path.
    Value,
}

struct Scanner<'a> {
    s: &'a [u8],
    pos: usize,
    line: usize,
    row_start: usize,
}

impl<'a> Scanner<'a> {
    fn to(&self, (pos, line, row_start): At) -> Scanner<'a> {
        Scanner { s: self.s, pos, line, row_start }
    }

    fn at(&self) -> At {
        (self.pos, self.line, self.row_start)
    }

    fn loc(&self, at: usize) -> (usize, usize) {
        (self.line, at - self.row_start + 1)
    }

    fn ws(&mut self) {
        while self.pos < self.s.len() {
            match self.s[self.pos] {
                b' ' | b'\t' | b'\r' => self.pos += 1,
                b'\n' => {
                    self.pos += 1;
                    self.line += 1;
                    self.row_start = self.pos;
                }
                b'/' if self.s.get(self.pos + 1) == Some(&b'*') => {
                    self.pos += 2;
                    while self.pos + 1 < self.s.len() && !(self.s[self.pos] == b'*' && self.s[self.pos + 1] == b'/') {
                        if self.s[self.pos] == b'\n' {
                            self.line += 1;
                            self.row_start = self.pos + 1;
                        }
                        self.pos += 1;
                    }
                    self.pos = (self.pos + 2).min(self.s.len());
                }
                b'/' if self.s.get(self.pos + 1) == Some(&b'/') => {
                    while self.pos < self.s.len() && self.s[self.pos] != b'\n' {
                        self.pos += 1;
                    }
                }
                _ => return,
            }
        }
    }

    /// Whether the string starting here is `text`.
    fn is(&self, text: &str) -> bool {
        let (raw, text) = (self.s.get(self.pos + 1..).unwrap_or_default(), text.as_bytes());
        let plain = !text.contains(&b'"') && !text.contains(&b'\\');
        (plain && raw.starts_with(text) && raw.get(text.len()) == Some(&b'"')) || self.to(self.at()).string().is_some_and(|s| s.as_bytes() == text)
    }

    /// Reads a string starting at the quote; returns its unescaped text.
    fn string(&mut self) -> Option<String> {
        if self.s.get(self.pos) != Some(&b'"') {
            return None;
        }
        self.pos += 1;
        let mut out = Vec::new();
        while self.pos < self.s.len() {
            let c = self.s[self.pos];
            match c {
                b'"' => {
                    self.pos += 1;
                    return String::from_utf8(out).ok();
                }
                b'\\' => {
                    let e = *self.s.get(self.pos + 1)?;
                    self.pos += 2;
                    match e {
                        b'n' => out.push(b'\n'),
                        b't' => out.push(b'\t'),
                        b'r' => out.push(b'\r'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'u' => {
                            let hex = std::str::from_utf8(self.s.get(self.pos..self.pos + 4)?).ok()?;
                            let cp = u32::from_str_radix(hex, 16).ok()?;
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(char::from_u32(cp).unwrap_or('\u{FFFD}').encode_utf8(&mut buf).as_bytes());
                            self.pos += 4;
                        }
                        other => out.push(other),
                    }
                }
                _ => {
                    out.push(c);
                    self.pos += 1;
                }
            }
        }
        None
    }

    /// Skips one value.
    fn skip(&mut self) -> Option<()> {
        self.ws();
        match *self.s.get(self.pos)? {
            b'"' => {
                self.string()?;
            }
            b'{' => {
                self.pos += 1;
                loop {
                    self.ws();
                    if self.s.get(self.pos) == Some(&b'}') {
                        self.pos += 1;
                        return Some(());
                    }
                    self.string()?;
                    self.ws();
                    if self.s.get(self.pos) != Some(&b':') {
                        return None;
                    }
                    self.pos += 1;
                    crate::stack::maybe_grow(|| self.skip())?;
                    self.ws();
                    match self.s.get(self.pos)? {
                        b',' => self.pos += 1,
                        b'}' => {
                            self.pos += 1;
                            return Some(());
                        }
                        _ => return None,
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                loop {
                    self.ws();
                    if self.s.get(self.pos) == Some(&b']') {
                        self.pos += 1;
                        return Some(());
                    }
                    crate::stack::maybe_grow(|| self.skip())?;
                    self.ws();
                    match self.s.get(self.pos)? {
                        b',' => self.pos += 1,
                        b']' => {
                            self.pos += 1;
                            return Some(());
                        }
                        _ => return None,
                    }
                }
            }
            _ => {
                while self.pos < self.s.len() && !matches!(self.s[self.pos], b',' | b'}' | b']' | b' ' | b'\n' | b'\t' | b'\r') {
                    self.pos += 1;
                }
            }
        }
        Some(())
    }
}

/// Finds the location of a field name or value along `path`.
pub fn locate(src: &[u8], path: &[Seg], target: Target) -> Option<(usize, usize)> {
    Way::default().locate(src, path, target)
}

/// Location of the last byte of the value at `path` (where a parser that consumed the whole
/// value reports an error about it).
pub fn value_end(src: &[u8], path: &[Seg]) -> Option<(usize, usize)> {
    Way::default().value_end(src, path)
}

/// Where a scan stands: its position, its line and where that begins.
type At = (usize, usize, usize);

/// The way to the last place looked up in a body: the entry it takes in every object and array
/// (an element with its number) and where that begins. A body is read from its start to its
/// end, so the next look-up goes on from where its path leaves this way, and all of a body's
/// take one scan together.
#[derive(Debug, Default)]
pub struct Way(Vec<(Option<usize>, At)>);

impl Way {
    /// [`locate`], on from the last place.
    pub fn locate(&mut self, src: &[u8], path: &[Seg], target: Target) -> Option<(usize, usize)> {
        let sc = self.find(src, path, target)?;
        Some(sc.loc(sc.pos))
    }

    /// [`value_end`], on from the last place.
    pub fn value_end(&mut self, src: &[u8], path: &[Seg]) -> Option<(usize, usize)> {
        let mut sc = self.find(src, path, Target::Value)?;
        sc.skip()?;
        Some(sc.loc(sc.pos.checked_sub(1)?))
    }

    /// The byte range of the value at `path` (its raw text, e.g. a number's original digits).
    pub fn value_span(&mut self, src: &[u8], path: &[Seg]) -> Option<(usize, usize)> {
        let mut sc = self.find(src, path, Target::Value)?;
        let start = sc.pos;
        sc.skip()?;
        Some((start, sc.pos))
    }

    /// A scanner at the place of `path`.
    fn find<'a>(&mut self, src: &'a [u8], path: &[Seg], target: Target) -> Option<Scanner<'a>> {
        let start = Scanner { s: src, pos: 0, line: 1, row_start: 0 };
        let same = |((n, at), seg): &(&(Option<usize>, At), &Seg)| match seg {
            Seg::Key(k) => n.is_none() && start.to(*at).is(k),
            Seg::Index(i) => *n == Some(*i),
        };
        let same = self.0.iter().zip(path).take_while(same).count();
        // From the first entry that's another one, or the last there is of both.
        let from = same.min(path.len().saturating_sub(1)).min(self.0.len().saturating_sub(1));
        let entry = self.0.drain(from..).next();
        if let Some((n, at)) = entry
            && !path.is_empty()
            && let Some(sc) = follow(start.to(at), Some(n.unwrap_or(0)), &path[from..], target, &mut self.0)
        {
            return Some(sc);
        }
        // It's before that: from the body's start.
        self.0.clear();
        follow(start, None, path, target, &mut self.0)
    }
}

/// Goes along `path` from a value, or from an entry of its object or array (`passed`: how many
/// elements are before it), and puts every entry it takes on `way`.
fn follow<'a>(mut sc: Scanner<'a>, mut passed: Option<usize>, path: &[Seg], target: Target, way: &mut Vec<(Option<usize>, At)>) -> Option<Scanner<'a>> {
    for (depth, seg) in path.iter().enumerate() {
        let last = depth + 1 == path.len();
        let before = passed.take();
        if before.is_none() {
            sc.ws();
            if sc.s.get(sc.pos) != Some(if matches!(seg, Seg::Key(_)) { &b'{' } else { &b'[' }) {
                return None;
            }
            sc.pos += 1;
        }
        match seg {
            Seg::Key(k) => loop {
                sc.ws();
                if sc.s.get(sc.pos) == Some(&b'}') {
                    return None;
                }
                // Jackson locates a field name at its opening quote.
                let name_at = sc.at();
                let name = sc.string()?;
                sc.ws();
                if sc.s.get(sc.pos) != Some(&b':') {
                    return None;
                }
                sc.pos += 1;
                sc.ws();
                if name == *k {
                    way.push((None, name_at));
                    if last && target == Target::Name {
                        return Some(sc.to(name_at));
                    }
                    break;
                }
                sc.skip()?;
                sc.ws();
                match sc.s.get(sc.pos)? {
                    b',' => sc.pos += 1,
                    _ => return None,
                }
            },
            Seg::Index(n) => {
                for _ in 0..n.checked_sub(before.unwrap_or(0))? {
                    sc.skip()?;
                    sc.ws();
                    if sc.s.get(sc.pos) != Some(&b',') {
                        return None;
                    }
                    sc.pos += 1;
                }
                sc.ws();
                way.push((Some(*n), sc.at()));
            }
        }
    }
    sc.ws();
    Some(sc)
}

/// The byte span of every number in `root`, keyed by the address of its [`Value`] node,
/// found by walking `src` (the body `root` was parsed from) alongside the tree in one pass:
/// Jackson's `text()` of a number is its original text (`1.10`, `1E5`, `-0`), which the parsed
/// value doesn't keep. `None` when the body and the tree don't line up.
///
/// [`Value`]: crate::json::Value
pub fn number_spans(src: &[u8], root: &crate::json::Value) -> Option<std::collections::HashMap<usize, (usize, usize)>> {
    let mut sc = Scanner { s: src, pos: 0, line: 1, row_start: 0 };
    let mut out = std::collections::HashMap::new();
    spans_of(&mut sc, root, &mut out)?;
    Some(out)
}

fn spans_of(sc: &mut Scanner<'_>, v: &crate::json::Value, out: &mut std::collections::HashMap<usize, (usize, usize)>) -> Option<()> {
    use crate::json::Value;
    sc.ws();
    let expect = |sc: &mut Scanner<'_>, b: u8| {
        sc.ws();
        if sc.s.get(sc.pos) == Some(&b) {
            sc.pos += 1;
            Some(())
        } else {
            None
        }
    };
    match v {
        Value::Obj(map) => {
            expect(sc, b'{')?;
            for (i, (k, child)) in map.iter().enumerate() {
                if i > 0 {
                    expect(sc, b',')?;
                }
                sc.ws();
                if sc.string()? != *k {
                    return None;
                }
                expect(sc, b':')?;
                crate::stack::maybe_grow(|| spans_of(sc, child, out))?;
            }
            expect(sc, b'}')
        }
        Value::Arr(items) => {
            expect(sc, b'[')?;
            for (i, child) in items.iter().enumerate() {
                if i > 0 {
                    expect(sc, b',')?;
                }
                crate::stack::maybe_grow(|| spans_of(sc, child, out))?;
            }
            expect(sc, b']')
        }
        Value::Num(_) => {
            let start = sc.pos;
            sc.skip()?;
            out.insert(v as *const Value as usize, (start, sc.pos));
            Some(())
        }
        _ => sc.skip(),
    }
}

/// Location of the field name `key` inside the object at `parent`.
pub fn key_location(src: &[u8], parent: &[Seg], key: &str) -> Option<(usize, usize)> {
    let mut path = parent.to_vec();
    path.push(Seg::Key(key));
    locate(src, &path, Target::Name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_names() {
        let body = br#"{"index_patterns":["q-*"],"foo":1}"#;
        assert_eq!(key_location(body, &[], "foo"), Some((1, 27)));
        let body = b"{\n  \"a\": {\n    \"b\": [1, {\"c\": 2}]\n  }\n}";
        assert_eq!(key_location(body, &[Seg::Key("a")], "b"), Some((3, 5)));
        assert_eq!(locate(body, &[Seg::Key("a"), Seg::Key("b"), Seg::Index(1)], Target::Value), Some((3, 14)));
        assert_eq!(value_end(body, &[Seg::Key("a")]), Some((4, 3)));
        assert_eq!(key_location(body, &[Seg::Key("a"), Seg::Key("b"), Seg::Index(1)], "c"), Some((3, 15)));
        assert_eq!(key_location(body, &[], "zzz"), None);
        let body = br#"{"mappings":{"_doc":{"properties":{}}}}"#;
        assert_eq!(value_end(body, &[Seg::Key("mappings")]), Some((1, 38)));
        assert_eq!(value_end(br#"{"a":"xyz","b":1}"#, &[Seg::Key("a")]), Some((1, 10)));
    }

    #[test]
    fn a_look_up_goes_on_from_the_last_one() {
        use crate::json::Value;
        fn paths<'a>(v: &'a Value, path: Vec<Seg<'a>>, out: &mut Vec<Vec<Seg<'a>>>) {
            let below: Vec<(Seg<'a>, &Value)> = match v {
                Value::Obj(m) => m.iter().map(|(k, v)| (Seg::Key(k), v)).collect(),
                Value::Arr(a) => a.iter().enumerate().map(|(i, v)| (Seg::Index(i), v)).collect(),
                _ => Vec::new(),
            };
            out.push(path.clone());
            for (seg, v) in below {
                paths(v, [&path[..], &[seg]].concat(), out);
            }
        }
        let body = b"{\"a\": [1, {\"b\": 2,\n\"a\": [[], {\"b\":\n\"}\"}]}, 3],\n \"b\": {\"a\": {}, \"c\": [4, 5]}, \"c\": 6}";
        let value = crate::json::parse(body).unwrap().unwrap();
        let mut all = Vec::new();
        paths(&value, Vec::new(), &mut all);
        // In the body's order and against it.
        let mut way = Way::default();
        for path in all.iter().chain(all.iter().rev()) {
            for target in [Target::Name, Target::Value] {
                assert_eq!(way.locate(body, path, target), locate(body, path, target), "{path:?}");
            }
            assert_eq!(way.value_end(body, path), value_end(body, path), "{path:?}");
        }
        // What's before the last one isn't read again.
        way.locate(br#"{"a":[1,2,3]}"#, &[Seg::Key("a"), Seg::Index(1)], Target::Value).unwrap();
        let (body, path) = (br#"{"a":[},2,3]}"#, [Seg::Key("a"), Seg::Index(2)]);
        assert_eq!(way.locate(body, &path, Target::Value), Some((1, 11)));
        assert_eq!(locate(body, &path, Target::Value), None);
    }
}
