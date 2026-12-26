//! Collations: which strings are equal, which comes first, and keys that sort as they do.

use crate::charset::Charset;
use crate::error::{Error, Result};
use crate::unicode::{BYTES, CaseVersion, Elements, Uca, Version, general};
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::LazyLock;

/// A collation (and with it a character set). Cheap to copy and compare.
#[derive(Clone, Copy)]
pub struct Collation(&'static Info);

struct Info {
    id: u16,
    name: &'static str,
    charset: Charset,
    order: Order,
    /// Spaces at the end don't count: 'a' = 'a  '.
    pad: bool,
    default: bool,
}

#[derive(Clone, Copy)]
enum Order {
    /// The bytes as they are: `binary`, and `_bin` where they sort as code points.
    Bytes,
    CodePoints,
    Weights(&'static [u8; 256]),
    General,
    /// Unicode's algorithm with one (`ai_ci`), two (`as_ci`) or three levels (`as_cs`).
    Uca(Version, u8),
}

const fn info(id: u16, name: &'static str, charset: Charset, order: Order, default: bool) -> Info {
    let pad = !matches!(id, 63 | 255 | 278 | 305 | 309);
    Info { id, name, charset, order, pad, default }
}

static UNICODE: [Info; 27] = [
    info(255, "utf8mb4_0900_ai_ci", Charset::Utf8mb4, Order::Uca(Version::V900, 1), true),
    info(63, "binary", Charset::Binary, Order::Bytes, true),
    info(46, "utf8mb4_bin", Charset::Utf8mb4, Order::Bytes, false),
    info(45, "utf8mb4_general_ci", Charset::Utf8mb4, Order::General, false),
    info(224, "utf8mb4_unicode_ci", Charset::Utf8mb4, Order::Uca(Version::V400, 1), false),
    info(246, "utf8mb4_unicode_520_ci", Charset::Utf8mb4, Order::Uca(Version::V520, 1), false),
    info(278, "utf8mb4_0900_as_cs", Charset::Utf8mb4, Order::Uca(Version::V900, 3), false),
    info(305, "utf8mb4_0900_as_ci", Charset::Utf8mb4, Order::Uca(Version::V900, 2), false),
    info(309, "utf8mb4_0900_bin", Charset::Utf8mb4, Order::Bytes, false),
    info(33, "utf8mb3_general_ci", Charset::Utf8mb3, Order::General, true),
    info(83, "utf8mb3_bin", Charset::Utf8mb3, Order::Bytes, false),
    info(192, "utf8mb3_unicode_ci", Charset::Utf8mb3, Order::Uca(Version::V400, 1), false),
    info(214, "utf8mb3_unicode_520_ci", Charset::Utf8mb3, Order::Uca(Version::V520, 1), false),
    info(35, "ucs2_general_ci", Charset::Ucs2, Order::General, true),
    info(90, "ucs2_bin", Charset::Ucs2, Order::Bytes, false),
    info(128, "ucs2_unicode_ci", Charset::Ucs2, Order::Uca(Version::V400, 1), false),
    info(150, "ucs2_unicode_520_ci", Charset::Ucs2, Order::Uca(Version::V520, 1), false),
    info(54, "utf16_general_ci", Charset::Utf16, Order::General, true),
    info(55, "utf16_bin", Charset::Utf16, Order::CodePoints, false),
    info(101, "utf16_unicode_ci", Charset::Utf16, Order::Uca(Version::V400, 1), false),
    info(123, "utf16_unicode_520_ci", Charset::Utf16, Order::Uca(Version::V520, 1), false),
    info(56, "utf16le_general_ci", Charset::Utf16le, Order::General, true),
    info(62, "utf16le_bin", Charset::Utf16le, Order::CodePoints, false),
    info(60, "utf32_general_ci", Charset::Utf32, Order::General, true),
    info(61, "utf32_bin", Charset::Utf32, Order::Bytes, false),
    info(160, "utf32_unicode_ci", Charset::Utf32, Order::Uca(Version::V400, 1), false),
    info(182, "utf32_unicode_520_ci", Charset::Utf32, Order::Uca(Version::V520, 1), false),
];

/// Every collation, by id.
static ALL: LazyLock<Vec<Collation>> = LazyLock::new(|| {
    let bytes: &'static [Info] = Vec::leak(BYTES.1.iter().map(|c| {
        Info { id: c.id, name: &c.name, charset: Charset::Byte(c.set), order: Order::Weights(&c.weights), pad: true, default: c.default }
    }).collect());
    let mut all: Vec<Collation> = UNICODE.iter().chain(bytes).map(Collation).collect();
    all.sort_by_key(|c| c.id());
    all
});

/// MariaDB's collations of Unicode 14, as its dumps name them, are these of Unicode 9 here: the same rules
/// for the same characters, but for those that Unicode got since. (MariaDB's fill with spaces, unless
/// they are `nopad`.)
fn mariadbs(name: &str) -> Option<&'static str> {
    let rest = name.strip_prefix("utf8mb4_").unwrap_or(name).strip_prefix("uca1400_")?;
    match rest.strip_prefix("nopad_").unwrap_or(rest) {
        "ai_ci" => Some("utf8mb4_0900_ai_ci"),
        "as_ci" => Some("utf8mb4_0900_as_ci"),
        "as_cs" => Some("utf8mb4_0900_as_cs"),
        _ => None,
    }
}

impl Collation {
    /// `utf8mb4_0900_ai_ci`, 8.4's default.
    pub const DEFAULT: Collation = Collation(&UNICODE[0]);
    pub const BINARY: Collation = Collation(&UNICODE[1]);
    pub const UTF8MB4_BIN: Collation = Collation(&UNICODE[2]);
    /// What identifiers and metadata are in.
    pub const UTF8MB3_GENERAL_CI: Collation = Collation(&UNICODE[9]);

    pub fn all() -> &'static [Collation] {
        &ALL
    }

    /// The number clients know it by.
    pub fn id(self) -> u16 {
        self.0.id
    }

    pub fn by_id(id: u16) -> Option<Collation> {
        ALL.binary_search_by_key(&id, |c| c.id()).ok().map(|i| ALL[i])
    }

    pub fn name(self) -> &'static str {
        self.0.name
    }

    /// In any case. 1273 for a name that is none, 1235 for one of MySQL's that roll hasn't got.
    pub fn by_name(name: &str) -> Result<Collation> {
        let mut lower = name.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("utf8_") {
            lower = format!("utf8mb3_{rest}");
        }
        if let Some(own) = mariadbs(&lower) {
            lower = own.into();
        }
        ALL.iter().copied().find(|c| c.name() == lower).ok_or_else(|| {
            let set = lower.split('_').next().unwrap_or("");
            let shaped = lower.ends_with("_ci") || lower.ends_with("_cs") || lower.ends_with("_bin");
            match Charset::by_name(set) {
                Err(e) if e.code == 1115 => Error::new(1273, format!("Unknown collation: '{name}'")),
                _ if shaped => Error::unsupported(format_args!("collation {lower}")),
                _ => Error::new(1273, format!("Unknown collation: '{name}'")),
            }
        })
    }

    pub fn charset(self) -> Charset {
        self.0.charset
    }

    /// The character set's own collation, which `CHARACTER SET x` alone means.
    pub fn default_of(cs: Charset) -> Collation {
        ALL.iter().copied().find(|c| c.0.charset == cs && c.0.default).unwrap_or(Collation::DEFAULT)
    }

    /// The `_bin` collation of the character set (`binary` of `binary`).
    pub fn bin_of(cs: Charset) -> Collation {
        ALL.iter().copied().find(|c| c.0.charset == cs && c.name().ends_with("_bin") && c.id() != 309).unwrap_or(Collation::BINARY)
    }

    pub fn is_default(self) -> bool {
        self.0.default
    }

    /// `_bin`, or `binary`: equal means the same characters.
    pub fn is_bin(self) -> bool {
        self.id() == 63 || self.0.name.ends_with("_bin")
    }

    /// Spaces at the end don't count when comparing.
    pub fn pads(self) -> bool {
        self.0.pad
    }

    pub fn case_version(self) -> CaseVersion {
        if self.0.name.contains("_0900_") { CaseVersion::V9 } else { CaseVersion::V3 }
    }

    pub fn upper(self, b: &[u8]) -> Vec<u8> {
        self.charset().change_case(b, true, self.case_version())
    }

    pub fn lower(self, b: &[u8]) -> Vec<u8> {
        self.charset().change_case(b, false, self.case_version())
    }

    pub fn eq(self, a: &[u8], b: &[u8]) -> bool {
        a == b || self.compare(a, b) == Ordering::Equal
    }

    pub fn compare(self, a: &[u8], b: &[u8]) -> Ordering {
        let cs = self.charset();
        match self.0.order {
            Order::Bytes if !self.0.pad => a.cmp(b),
            Order::Bytes if cs.min_len() == 1 => {
                let n = a.len().min(b.len());
                a[..n].cmp(&b[..n]).then_with(|| {
                    let rest = |r: &[u8]| r.iter().find(|&&x| x != b' ').map_or(Ordering::Equal, |x| x.cmp(&b' '));
                    if a.len() > n { rest(&a[n..]) } else { rest(&b[n..]).reverse() }
                })
            }
            Order::Bytes | Order::CodePoints => by_weight(cs.iter(a).map(|c| c as u32), cs.iter(b).map(|c| c as u32), self.space()),
            Order::Weights(t) => by_weight(a.iter().map(|&x| t[x as usize] as u32), b.iter().map(|&x| t[x as usize] as u32), self.space()),
            Order::General => by_weight(cs.iter(a).map(general), cs.iter(b).map(general), self.space()),
            Order::Uca(v, levels) => {
                let uca = Uca::get(v);
                let (mut a, mut b) = (a, b);
                if cs == Charset::Utf8mb4 || cs == Charset::Utf8mb3 {
                    match ascii_start(uca, a, b) {
                        Ok(n) if levels == 1 => (a, b) = (&a[n..], &b[n..]),
                        Ok(_) => {}
                        Err(o) => return o,
                    }
                }
                (0..levels).map(|l| {
                    by_weight(Weights::new(uca, cs, a, l), Weights::new(uca, cs, b, l), if l == 0 { self.space() } else { None })
                }).find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
            }
        }
    }

    /// A space's weight, where spaces at the end don't count.
    fn space(self) -> Option<u32> {
        self.0.pad.then(|| match self.0.order {
            Order::Weights(t) => t[b' ' as usize] as u32,
            Order::Uca(v, _) => Uca::get(v).ascii[b' ' as usize] as u32,
            _ => b' ' as u32,
        })
    }

    /// Appends a key whose byte order is this collation's. Equal strings have equal keys. The key
    /// is no string of the collation: nothing gets the text back from it.
    pub fn sort_key(self, s: &[u8], out: &mut Vec<u8>) {
        let cs = self.charset();
        let space = self.space();
        let put1 = |w: u32, out: &mut Vec<u8>| out.push(w as u8);
        let put2 = |w: u32, out: &mut Vec<u8>| out.extend_from_slice(&(w as u16).to_be_bytes());
        let put3 = |w: u32, out: &mut Vec<u8>| out.extend_from_slice(&w.to_be_bytes()[1..]);
        match self.0.order {
            Order::Bytes if !self.0.pad => out.extend_from_slice(s),
            Order::Bytes if cs.min_len() == 1 => padded(s.iter().map(|&b| b as u32), space, put1, out),
            Order::Bytes | Order::CodePoints => padded(cs.iter(s).map(|c| c as u32), space, put3, out),
            Order::Weights(t) => padded(s.iter().map(|&b| t[b as usize] as u32), space, put1, out),
            Order::General => padded(cs.iter(s).map(general), space, put2, out),
            Order::Uca(v, levels) => {
                for l in 0..levels {
                    if l > 0 {
                        out.extend_from_slice(&[0, 0]);
                    }
                    padded(Weights::new(Uca::get(v), cs, s, l), if l == 0 { space } else { None }, put2, out);
                }
            }
        }
    }

    /// `WEIGHT_STRING(s)`: as [`Collation::sort_key`], without what makes padding sort.
    pub fn weight_string(self, s: &[u8]) -> Vec<u8> {
        let plain = Info { pad: false, ..*self.0 };
        let cs = self.charset();
        let mut out = Vec::new();
        match plain.order {
            Order::Bytes if cs.min_len() == 1 && (cs.max_len() == 1 || self.id() == 309) => out.extend_from_slice(s),
            Order::Bytes | Order::CodePoints => cs.iter(s).for_each(|c| out.extend_from_slice(&(c as u32).to_be_bytes()[1..])),
            Order::Weights(t) => out.extend(s.iter().map(|&b| t[b as usize])),
            Order::General => cs.iter(s).for_each(|c| out.extend_from_slice(&(general(c) as u16).to_be_bytes())),
            Order::Uca(v, levels) => for l in 0..levels {
                if l > 0 {
                    out.extend_from_slice(&[0, 0]);
                }
                Weights::new(Uca::get(v), cs, s, l).for_each(|w| out.extend_from_slice(&(w as u16).to_be_bytes()));
            },
        }
        out
    }

    /// The bytes WEIGHT_STRING of so many characters is said to have at most.
    pub(crate) fn weight_width(self, chars: u32) -> u32 {
        let wide = self.charset().max_len();
        let n = match self.0.order {
            Order::Uca(Version::V900, levels) => chars.saturating_mul(16 * wide * levels as u32).saturating_add(2 * (levels as u32 - 1)),
            Order::Uca(..) => chars.saturating_mul(32 * wide),
            Order::General => chars.saturating_mul(2 * wide),
            Order::Weights(_) => chars,
            Order::Bytes | Order::CodePoints if self.0.pad => chars.saturating_mul(3 * wide),
            Order::Bytes | Order::CodePoints => chars.saturating_mul(wide * wide),
        };
        if chars == 0 { 8 } else { n.max(8) }
    }

    /// Two characters are the same to it (LIKE, LOCATE, REPLACE's like).
    pub fn same_char(self, a: char, b: char) -> bool {
        if a == b {
            return true;
        }
        match self.0.order {
            Order::Bytes | Order::CodePoints => false,
            Order::Weights(t) => {
                let byte = |c: char| {
                    let mut v = Vec::with_capacity(1);
                    self.charset().push(c, &mut v).then(|| t[v[0] as usize])
                };
                byte(a).is_some() && byte(a) == byte(b)
            }
            Order::General => general(a) == general(b),
            Order::Uca(v, levels) => {
                let u = Uca::get(v);
                let (x, y) = (u.elements(a as u32), u.elements(b as u32));
                (0..levels as usize).all(|l| x.iter().map(|e| e[l]).filter(|&w| w != 0).eq(y.iter().map(|e| e[l]).filter(|&w| w != 0)))
            }
        }
    }

    /// Where `needle` is in `hay`, both counted in bytes: the start and the end of what matched.
    pub fn find(self, hay: &[u8], needle: &[u8], from: usize) -> Option<(usize, usize)> {
        let cs = self.charset();
        if from > hay.len() {
            return None;
        }
        if needle.is_empty() {
            return Some((from, from));
        }
        if self.is_bin() && cs.min_len() == 1 && (cs.max_len() == 1 || std::str::from_utf8(hay).is_ok()) {
            return memchr::memmem::find(&hay[from..], needle).map(|i| (from + i, from + i + needle.len()));
        }
        // As the server does: what stands at a character's start, as long as the needle in bytes.
        let mut start = from;
        while start + needle.len() <= hay.len() {
            let end = start + needle.len();
            if self.eq(&hay[start..end], needle) {
                return Some((start, end));
            }
            start += cs.step(&hay[start..]);
        }
        None
    }
}

/// A `LIKE` pattern, read once and matched against many strings.
#[derive(Clone, Debug)]
pub struct Like {
    collation: Collation,
    items: Vec<Item>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Item {
    Char(char),
    One,
    Many,
}

impl Like {
    /// `escape` is `\` unless the statement says otherwise, `None` for `ESCAPE ''`.
    pub fn new(pattern: &[u8], escape: Option<char>, collation: Collation) -> Like {
        let mut items = Vec::new();
        let mut chars = collation.charset().iter(pattern);
        while let Some(c) = chars.next() {
            items.push(match c {
                _ if Some(c) == escape => Item::Char(chars.next().unwrap_or(c)),
                '%' if items.last() == Some(&Item::Many) => continue,
                '%' => Item::Many,
                '_' => Item::One,
                _ => Item::Char(c),
            });
        }
        Like { collation, items }
    }

    /// The text every match starts with, in the collation's character set, and whether the pattern
    /// is nothing else (`exact`) or that and one `%` at its end.
    pub fn prefix(&self) -> (Vec<u8>, bool) {
        let mut out = Vec::new();
        for i in &self.items {
            let Item::Char(c) = i else { return (out, false) };
            self.collation.charset().push(*c, &mut out);
        }
        (out, true)
    }

    /// Takes at most (characters of text) × (items) steps.
    pub fn matches(&self, text: &[u8]) -> bool {
        let cs = self.collation.charset();
        let (mut at, mut item) = (0, 0);
        // Where the last % was, and the text it has taken so far.
        let mut retry: Option<(usize, usize)> = None;
        loop {
            match self.items.get(item) {
                Some(Item::Many) => {
                    if item + 1 == self.items.len() {
                        return true;
                    }
                    item += 1;
                    retry = Some((item, at));
                    continue;
                }
                Some(i) if at < text.len() => {
                    let (c, n) = cs.next(&text[at..]).unwrap_or(('\u{fffd}', cs.step(&text[at..])));
                    if *i == Item::One || matches!(i, Item::Char(p) if self.collation.same_char(*p, c)) {
                        at += n;
                        item += 1;
                        continue;
                    }
                }
                None if at == text.len() => return true,
                _ => {}
            }
            let Some((back, from)) = retry else { return false };
            if from >= text.len() {
                return false;
            }
            at = from + cs.step(&text[from..]);
            item = back;
            retry = Some((back, at));
        }
    }
}

impl PartialEq for Collation {
    fn eq(&self, o: &Collation) -> bool {
        self.id() == o.id()
    }
}

impl Eq for Collation {}

impl Hash for Collation {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.id().hash(h);
    }
}

impl fmt::Debug for Collation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Compares weight by weight; with `space`, the shorter one goes on with spaces.
fn by_weight(mut a: impl Iterator<Item = u32>, mut b: impl Iterator<Item = u32>, space: Option<u32>) -> Ordering {
    loop {
        let (x, y) = match (a.next(), b.next()) {
            (None, None) => return Ordering::Equal,
            (Some(x), Some(y)) => (x, y),
            (Some(x), None) => match space {
                Some(s) => (x, s),
                None => return Ordering::Greater,
            },
            (None, Some(y)) => match space {
                Some(s) => (s, y),
                None => return Ordering::Less,
            },
        };
        if x != y {
            return x.cmp(&y);
        }
    }
}

/// Writes weights so that a string sorts as if spaces without end followed it. Trailing spaces are
/// dropped; every other space is followed by a byte that says how what comes after its run compares
/// to a space (1 less, 3 more), and the end is a space with a 2.
fn padded(weights: impl Iterator<Item = u32>, space: Option<u32>, put: impl Fn(u32, &mut Vec<u8>), out: &mut Vec<u8>) {
    let Some(space) = space else {
        weights.for_each(|w| put(w, out));
        return;
    };
    let mut held = 0;
    for w in weights {
        if w == space {
            held += 1;
            continue;
        }
        for _ in 0..held {
            put(space, out);
            out.push(if w < space { 1 } else { 3 });
        }
        held = 0;
        put(w, out);
    }
    put(space, out);
    out.push(2);
}

/// Compares the ASCII both begin with: how much of it has equal primary weights, or the order when
/// one differs. Every such character has one weight of its own (or none: there it stops).
fn ascii_start(uca: &Uca, a: &[u8], b: &[u8]) -> Result<usize, Ordering> {
    let weight = |x: u8| uca.ascii.get(x as usize).copied().unwrap_or(0);
    let n = a.len().min(b.len());
    for i in 0..n {
        let (x, y) = (weight(a[i]), weight(b[i]));
        if x == 0 || y == 0 {
            return Ok(i);
        }
        if x != y {
            return Err(x.cmp(&y));
        }
    }
    Ok(n)
}

/// A string's weights of one level under Unicode's algorithm, those that aren't zero.
struct Weights<'a> {
    uca: &'static Uca,
    charset: Charset,
    rest: &'a [u8],
    elements: Elements<'static>,
    at: usize,
    level: usize,
}

impl<'a> Weights<'a> {
    fn new(uca: &'static Uca, charset: Charset, s: &'a [u8], level: u8) -> Weights<'a> {
        Weights { uca, charset, rest: s, elements: Elements::Table(&[]), at: 0, level: level as usize }
    }
}

impl Iterator for Weights<'_> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        loop {
            while let Some(e) = self.elements.get(self.at) {
                self.at += 1;
                if e[self.level] != 0 {
                    return Some(e[self.level] as u32);
                }
            }
            let &first = self.rest.first()?;
            if first < 128 && self.level == 0 && self.charset.is_ascii_based() {
                self.rest = &self.rest[1..];
                match self.uca.ascii[first as usize] {
                    0 => continue,
                    w => return Some(w as u32),
                }
            }
            let (c, n) = self.charset.next(self.rest).unwrap_or(('\u{fffd}', self.charset.step(self.rest)));
            self.rest = &self.rest[n..];
            self.at = 0;
            self.elements = self.uca.elements(c as u32);
        }
    }
}
