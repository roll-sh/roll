//! ES|QL `JSON_EXTRACT(string, path)`, as Elasticsearch 9.5.5 answers it (every case checked
//! against the image, `tests/fixtures/rest/esql_json_extract.json`).
//!
//! The path is a subset of JSONPath: keys in dot notation (`a.b`), quoted keys and indices in
//! brackets (`['a.b']`, `[0]`), an optional `$`. A malformed path is a request error when the path
//! is a constant and a warning per row otherwise.
//!
//! The document is read the way Elasticsearch's streaming JSON parser reads it: lazily, so text
//! after the value found is never looked at (`{"a":1` gives `1` for `a`, and a syntax error after
//! it is no error), with the parser's settings (comments allowed, duplicate keys rejected when
//! they are read, nesting at most 1000 deep, numbers at most 1000 digits). Strings come back
//! decoded, numbers, objects and arrays as the bytes of the document (whitespace and comments
//! inside kept). Nothing is allocated from what the input claims: the walk is linear, iterative,
//! and keeps one set of keys per open object, all bounded by the input.

use std::collections::HashSet;

/// One step of a path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seg {
    Key(String),
    Index(u32),
}

/// `java.lang.IllegalArgumentException`'s text for a path that doesn't parse.
pub fn parse_path(path: &str) -> Result<Vec<Seg>, String> {
    let chars: Vec<char> = path.chars().collect();
    // Positions are Java's (UTF-16 units).
    let mut at16 = Vec::with_capacity(chars.len() + 1);
    let mut n = 0;
    for c in &chars {
        at16.push(n);
        n += c.len_utf16();
    }
    at16.push(n);
    let err = |reason: String, i: usize| format!("Invalid JSON path [{path}]: {reason} at position {}", at16[i]);
    let len = chars.len();
    let mut i = 0;
    if chars.first() == Some(&'$') {
        match chars.get(1) {
            None => return Ok(Vec::new()),
            Some('.') => i = 2,
            Some('[') => i = 1,
            Some(_) => return Err(err("expected [.] or [[] after [$]".into(), 1)),
        }
    }
    let mut segs = Vec::new();
    if i >= len {
        return Ok(segs);
    }
    if chars[i] == '.' {
        return Err(err("path cannot start with a dot".into(), i));
    }
    loop {
        if chars[i] == '[' {
            let (seg, next) = bracket(&chars, i, &err)?;
            segs.push(seg);
            i = next;
        } else {
            let start = i;
            while i < len && !matches!(chars[i], '.' | '[' | ']') {
                i += 1;
            }
            if i == start {
                return Err(err("empty key name".into(), start));
            }
            segs.push(Seg::Key(chars[start..i].iter().collect()));
        }
        if i == len {
            return Ok(segs);
        }
        match chars[i] {
            '.' => {
                if i + 1 == len {
                    return Err(err("path cannot end with a dot".into(), i));
                }
                if chars[i + 1] == '.' {
                    return Err(err("consecutive dots".into(), i));
                }
                i += 1;
                if chars[i] == '[' {
                    return Err(err("empty key name".into(), i));
                }
            }
            '[' => {}
            c => return Err(err(format!("expected [.] or [[] before [{c}]"), i)),
        }
    }
}

/// Java's `String.trim` whitespace.
fn blank(c: char) -> bool {
    c <= ' '
}

/// The bracket opening at `b`: its step and the index after it.
fn bracket(chars: &[char], b: usize, err: &dyn Fn(String, usize) -> String) -> Result<(Seg, usize), String> {
    let len = chars.len();
    let mut k = b + 1;
    while k < len && blank(chars[k]) {
        k += 1;
    }
    if k >= len {
        return Err(err("unterminated bracket".into(), b));
    }
    if let q @ ('\'' | '"') = chars[k] {
        let mut key = String::new();
        k += 1;
        loop {
            match chars.get(k) {
                None => return Err(err("unterminated quoted key".into(), b)),
                Some('\\') => match chars.get(k + 1) {
                    None => return Err(err("unterminated quoted key".into(), b)),
                    Some(c) => {
                        key.push(*c);
                        k += 2;
                    }
                },
                Some(c) if *c == q => {
                    k += 1;
                    break;
                }
                Some(c) => {
                    key.push(*c);
                    k += 1;
                }
            }
        }
        while k < len && blank(chars[k]) {
            k += 1;
        }
        if chars.get(k) != Some(&']') {
            return Err(err("expected closing bracket after quoted key".into(), b));
        }
        return Ok((Seg::Key(key), k + 1));
    }
    let Some(close) = chars[b + 1..].iter().position(|c| *c == ']').map(|p| p + b + 1) else {
        return Err(err("missing closing bracket for array index".into(), b));
    };
    let content: String = chars[b + 1..close].iter().collect::<String>().trim_matches(blank).to_string();
    if content.is_empty() {
        return Err(err("empty brackets".into(), b));
    }
    let Some(n) = parse_int(&content) else {
        return Err(err(format!("expected integer array index, got [{content}]"), b));
    };
    if content.len() > 1 && content.starts_with('0') {
        return Err(err(format!("leading zeros are not allowed in array index [{content}]"), b));
    }
    if n < 0 {
        return Err("array index out of bounds".into());
    }
    Ok((Seg::Index(n as u32), close + 1))
}

/// `Integer.parseInt(s)`: an optional sign, then decimal digits of any script in the basic plane.
pub(crate) fn parse_int(s: &str) -> Option<i32> {
    let (neg, digits) = match s.as_bytes().first()? {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    if digits.is_empty() {
        return None;
    }
    let mut n: i64 = 0;
    // Java reads UTF-16 units: a digit outside the basic plane is two units, neither a digit.
    for u in digits.encode_utf16() {
        let d = search_painless::java_digit(u as i32, 10);
        if d < 0 {
            return None;
        }
        n = n * 10 + d as i64;
        if n > i32::MAX as i64 + 1 {
            return None;
        }
    }
    let n = if neg { -n } else { n };
    i32::try_from(n).ok()
}

/// Why a row's extraction gave no value (each a warning; JSON `null` is not one of them).
#[derive(Debug, PartialEq, Eq)]
pub enum Miss {
    Empty,
    Invalid,
    Missing,
    OutOfBounds,
}

impl Miss {
    /// The warning's exception text.
    pub fn message(&self, path: &str) -> String {
        match self {
            Miss::Empty => "java.lang.IllegalArgumentException: empty JSON input".into(),
            Miss::Invalid => "java.lang.IllegalArgumentException: invalid JSON input".into(),
            Miss::Missing => format!("java.lang.IllegalArgumentException: path [{path}] does not exist"),
            Miss::OutOfBounds => "java.lang.IllegalArgumentException: array index out of bounds".into(),
        }
    }
}

/// The value at `segs` in `json`: `None` for JSON `null`.
pub fn extract(json: &str, segs: &[Seg]) -> Result<Option<String>, Miss> {
    let mut p = Parser::new(json);
    if p.ws().map_err(|_| Miss::Invalid)?.is_none() {
        return Err(Miss::Empty);
    }
    let mut v = p.value(true)?;
    for seg in segs {
        v = match (seg, v) {
            (Seg::Key(k), Val::Obj(_)) => {
                let mut seen = Names::default();
                let mut first = true;
                loop {
                    let Some(name) = p.field(&mut first, &mut seen)? else { return Err(Miss::Missing) };
                    let val = p.value(false)?;
                    if name == *k {
                        break val;
                    }
                    p.skip(val)?;
                }
            }
            (Seg::Index(n), Val::Arr(_)) => {
                let mut first = true;
                let mut i = 0;
                loop {
                    let Some(val) = p.element(&mut first)? else { return Err(Miss::OutOfBounds) };
                    if i == *n {
                        break val;
                    }
                    p.skip(val)?;
                    i += 1;
                }
            }
            _ => return Err(Miss::Missing),
        };
    }
    Ok(match v {
        Val::Null => None,
        Val::True => Some("true".into()),
        Val::False => Some("false".into()),
        Val::Num(start) => Some(json[start..p.i].to_string()),
        Val::Str => Some(p.string()?),
        Val::Obj(start) | Val::Arr(start) => {
            p.skip(v)?;
            Some(json[start..p.i].to_string())
        }
    })
}

/// The first token of a value (a string's content is read or skipped later, as Jackson's is).
#[derive(Clone, Copy)]
enum Val {
    Null,
    True,
    False,
    /// Started at this offset; the parser stands after it.
    Num(usize),
    /// The parser stands after the opening quote.
    Str,
    /// Opened at this offset; the parser stands after the bracket.
    Obj(usize),
    Arr(usize),
}

/// Jackson's `StreamReadConstraints` defaults.
const MAX_DEPTH: usize = 1000;
const MAX_NUMBER: usize = 1000;

/// An object's keys so far, for duplicate detection.
#[derive(Default)]
struct Names(HashSet<String>);

struct Parser<'a> {
    s: &'a str,
    b: &'a [u8],
    i: usize,
    depth: usize,
}

type R<T> = Result<T, Miss>;

impl<'a> Parser<'a> {
    fn new(s: &'a str) -> Self {
        // A byte order mark is skipped, as Jackson's bootstrapper does.
        let i = if s.starts_with('\u{FEFF}') { 3 } else { 0 };
        Parser { s, b: s.as_bytes(), i, depth: 0 }
    }

    /// Skips whitespace and comments; the next byte, if any.
    fn ws(&mut self) -> R<Option<u8>> {
        loop {
            let Some(&c) = self.b.get(self.i) else { return Ok(None) };
            match c {
                b' ' | b'\t' | b'\n' | b'\r' => self.i += 1,
                b'/' => match self.b.get(self.i + 1) {
                    Some(b'*') => {
                        let rest = &self.b[self.i + 2..];
                        let end = rest.windows(2).position(|w| w == b"*/").ok_or(Miss::Invalid)?;
                        self.i += 2 + end + 2;
                    }
                    Some(b'/') => {
                        self.i += 2;
                        while self.b.get(self.i).is_some_and(|c| !matches!(c, b'\n' | b'\r')) {
                            self.i += 1;
                        }
                    }
                    _ => return Err(Miss::Invalid),
                },
                c if c < 0x20 => return Err(Miss::Invalid),
                c => return Ok(Some(c)),
            }
        }
    }

    /// Reads a value's first token at the next non-blank byte.
    fn value(&mut self, root: bool) -> R<Val> {
        let c = self.ws()?.ok_or(Miss::Invalid)?;
        let start = self.i;
        match c {
            b'{' | b'[' => {
                self.depth += 1;
                if self.depth > MAX_DEPTH {
                    return Err(Miss::Invalid);
                }
                self.i += 1;
                Ok(if c == b'{' { Val::Obj(start) } else { Val::Arr(start) })
            }
            b'"' => {
                self.i += 1;
                Ok(Val::Str)
            }
            b't' => self.literal(b"true", Val::True),
            b'f' => self.literal(b"false", Val::False),
            b'n' => self.literal(b"null", Val::Null),
            b'-' | b'0'..=b'9' => {
                self.number()?;
                if root {
                    // Jackson wants whitespace after a number at the root and takes one blank
                    // (not a carriage return) with it.
                    match self.b.get(self.i) {
                        None | Some(b'\r') => {}
                        Some(b' ' | b'\t' | b'\n') => self.i += 1,
                        Some(_) => return Err(Miss::Invalid),
                    }
                }
                Ok(Val::Num(start))
            }
            _ => Err(Miss::Invalid),
        }
    }

    /// `true`, `false` or `null`, not followed by a character that could continue a Java
    /// identifier (Jackson's `_matchToken`).
    fn literal(&mut self, word: &[u8], v: Val) -> R<Val> {
        if !self.b[self.i..].starts_with(word) {
            return Err(Miss::Invalid);
        }
        self.i += word.len();
        if let Some(&c) = self.b.get(self.i)
            && c >= b'0'
            && c != b']'
            && c != b'}'
            && self.s[self.i..].chars().next().is_some_and(|c| search_painless::java_identifier_part(c as i32))
        {
            return Err(Miss::Invalid);
        }
        Ok(v)
    }

    /// A number: no leading zeros or plus sign, digits after `.` and `e`, at most
    /// [`MAX_NUMBER`] digits in all.
    fn number(&mut self) -> R<()> {
        let digits = |p: &mut Self| {
            let s = p.i;
            while p.b.get(p.i).is_some_and(u8::is_ascii_digit) {
                p.i += 1;
            }
            p.i - s
        };
        if self.b[self.i] == b'-' {
            self.i += 1;
        }
        let int_start = self.i;
        let int = digits(self);
        if int == 0 || (int > 1 && self.b[int_start] == b'0') {
            return Err(Miss::Invalid);
        }
        let mut total = int;
        if self.b.get(self.i) == Some(&b'.') {
            self.i += 1;
            let frac = digits(self);
            if frac == 0 {
                return Err(Miss::Invalid);
            }
            total += frac;
        }
        if matches!(self.b.get(self.i), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.b.get(self.i), Some(b'+' | b'-')) {
                self.i += 1;
            }
            let exp = digits(self);
            if exp == 0 {
                return Err(Miss::Invalid);
            }
            total += exp;
        }
        if total > MAX_NUMBER {
            return Err(Miss::Invalid);
        }
        Ok(())
    }

    /// The next key of the object being read (`None` at its end); the parser then stands
    /// before the key's value.
    fn field(&mut self, first: &mut bool, seen: &mut Names) -> R<Option<String>> {
        let c = self.ws()?.ok_or(Miss::Invalid)?;
        if c == b'}' && *first {
            self.close();
            return Ok(None);
        }
        if !*first {
            match c {
                b'}' => {
                    self.close();
                    return Ok(None);
                }
                b',' => {
                    self.i += 1;
                    if self.ws()? != Some(b'"') {
                        return Err(Miss::Invalid);
                    }
                }
                _ => return Err(Miss::Invalid),
            }
        } else if c != b'"' {
            return Err(Miss::Invalid);
        }
        *first = false;
        self.i += 1;
        let name = self.string()?;
        if !seen.0.insert(name.clone()) {
            return Err(Miss::Invalid);
        }
        if self.ws()? != Some(b':') {
            return Err(Miss::Invalid);
        }
        self.i += 1;
        Ok(Some(name))
    }

    /// The next element of the array being read (`None` at its end).
    fn element(&mut self, first: &mut bool) -> R<Option<Val>> {
        let c = self.ws()?.ok_or(Miss::Invalid)?;
        if c == b']' {
            self.close();
            return Ok(None);
        }
        if !*first {
            if c != b',' {
                return Err(Miss::Invalid);
            }
            self.i += 1;
        }
        *first = false;
        self.value(false).map(Some)
    }

    fn close(&mut self) {
        self.i += 1;
        self.depth -= 1;
    }

    /// Reads past a value whose first token was read, checking it as the parser would.
    fn skip(&mut self, v: Val) -> R<()> {
        // One entry per open container: its keys (objects) and whether it's still empty.
        let mut stack: Vec<(Option<Names>, bool)> = Vec::new();
        let open = |v: Val, stack: &mut Vec<(Option<Names>, bool)>, p: &mut Self| -> R<()> {
            match v {
                Val::Str => {
                    p.skip_string()?;
                }
                Val::Obj(_) => stack.push((Some(Names::default()), true)),
                Val::Arr(_) => stack.push((None, true)),
                _ => {}
            }
            Ok(())
        };
        open(v, &mut stack, self)?;
        while let Some((names, first)) = stack.last_mut() {
            let next = match names {
                Some(seen) => match self.field(first, seen)? {
                    Some(_) => Some(self.value(false)?),
                    None => None,
                },
                None => self.element(first)?,
            };
            match next {
                Some(v) => open(v, &mut stack, self)?,
                None => {
                    stack.pop();
                }
            }
        }
        Ok(())
    }

    /// Reads past a string's content (the opening quote was read).
    fn skip_string(&mut self) -> R<()> {
        self.string_with(|_| {}).map(|_| ())
    }

    /// A string's content, decoded (the opening quote was read). Unpaired surrogates become
    /// U+FFFD, as UTF-8 conversion of Java's strings makes them.
    fn string(&mut self) -> R<String> {
        let mut out = String::new();
        self.string_with(|c| out.push(c))?;
        Ok(out)
    }

    fn string_with(&mut self, mut push: impl FnMut(char)) -> R<()> {
        let mut high: Option<u16> = None;
        let emit = |unit: Option<u16>, c: Option<char>, high: &mut Option<u16>, push: &mut dyn FnMut(char)| {
            if let Some(u) = unit {
                if (0xDC00..0xE000).contains(&u)
                    && let Some(h) = high.take()
                {
                    let cp = 0x10000 + (((h as u32) - 0xD800) << 10) + (u as u32 - 0xDC00);
                    push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                    return;
                }
                if high.take().is_some() {
                    push('\u{FFFD}');
                }
                if (0xD800..0xDC00).contains(&u) {
                    *high = Some(u);
                } else {
                    push(char::from_u32(u as u32).unwrap_or('\u{FFFD}'));
                }
            } else {
                if high.take().is_some() {
                    push('\u{FFFD}');
                }
                if let Some(c) = c {
                    push(c);
                }
            }
        };
        loop {
            let Some(&c) = self.b.get(self.i) else { return Err(Miss::Invalid) };
            match c {
                b'"' => {
                    self.i += 1;
                    emit(None, None, &mut high, &mut push);
                    return Ok(());
                }
                b'\\' => {
                    let e = *self.b.get(self.i + 1).ok_or(Miss::Invalid)?;
                    self.i += 2;
                    let simple = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let hex = self.b.get(self.i..self.i + 4).ok_or(Miss::Invalid)?;
                            let s = std::str::from_utf8(hex).map_err(|_| Miss::Invalid)?;
                            if !s.bytes().all(|b| b.is_ascii_hexdigit()) {
                                return Err(Miss::Invalid);
                            }
                            let unit = u16::from_str_radix(s, 16).map_err(|_| Miss::Invalid)?;
                            self.i += 4;
                            emit(Some(unit), None, &mut high, &mut push);
                            continue;
                        }
                        _ => return Err(Miss::Invalid),
                    };
                    emit(None, Some(simple), &mut high, &mut push);
                }
                c if c < 0x20 => return Err(Miss::Invalid),
                c if c < 0x80 => {
                    self.i += 1;
                    emit(None, Some(c as char), &mut high, &mut push);
                }
                _ => {
                    // Every token ends on a character boundary, so one starts here.
                    let ch = self.s[self.i..].chars().next().ok_or(Miss::Invalid)?;
                    self.i += ch.len_utf8();
                    emit(None, Some(ch), &mut high, &mut push);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_and_wide_input_is_bounded() {
        // Nesting past the limit is invalid, and walking it doesn't recurse.
        let deep = format!("{}{}", "[".repeat(200_000), "]".repeat(200_000));
        assert_eq!(extract(&deep, &[Seg::Index(0)]), Err(Miss::Invalid));
        let ok = format!("{}{}", "[".repeat(1000), "]".repeat(1000));
        assert_eq!(extract(&ok, &[]).unwrap().unwrap().len(), 2000);
        // A huge claimed index allocates nothing.
        assert_eq!(extract("[1]", &parse_path("[2147483647]").unwrap()), Err(Miss::OutOfBounds));
    }
}
