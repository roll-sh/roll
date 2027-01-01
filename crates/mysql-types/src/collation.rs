//! Collations: which strings are equal, which comes first, and keys that sort as they do.

use crate::charset::Charset;
use crate::error::{Error, Result};
use crate::unicode::{BYTES, CaseVersion, Elements, LANGUAGES, SEVERAL, Uca, Version, general};
use crate::work::{Held, Work};
use std::cmp::Ordering;
use std::fmt;
use std::hash::{BuildHasher, Hash, Hasher, RandomState};
use std::sync::{LazyLock, OnceLock};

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
    /// Unicode's algorithm with one (`ai_ci`), two (`as_ci`), three (`as_cs`) or four levels (`as_cs_ks`, where
    /// the last tells the kana apart).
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

/// Ids are less.
const IDS: usize = 512;

/// Every collation, by id.
static ALL: LazyLock<Vec<Collation>> = LazyLock::new(|| {
    let bytes: &'static [Info] = Vec::leak(BYTES.1.iter().map(|c| {
        Info { id: c.id, name: &c.name, charset: Charset::Byte(c.set), order: Order::Weights(&c.weights), pad: true, default: c.default }
    }).collect());
    let languages: &'static [Info] = Vec::leak(LANGUAGES.iter().flat_map(|l| {
        let new = l.base == Version::V900;
        let of = |which: usize, set: Charset, prefix: &str, end: &str, levels| Info {
            id: l.ids[which], name: format!("{prefix}_{}_{end}", l.name).leak(), charset: set, order: Order::Uca(Version::Of(l), levels), pad: !new, default: false,
        };
        if l.is_japanese() {
            [of(0, Charset::Utf8mb4, "utf8mb4", "0900_as_cs", 3), of(1, Charset::Utf8mb4, "utf8mb4", "0900_as_cs_ks", 4)]
        } else if new {
            [of(0, Charset::Utf8mb4, "utf8mb4", "0900_ai_ci", 1), of(1, Charset::Utf8mb4, "utf8mb4", "0900_as_cs", 3)]
        } else {
            [of(0, Charset::Utf8mb4, "utf8mb4", "ci", 1), of(1, Charset::Utf8mb3, "utf8mb3", "ci", 1)]
        }
    }).filter(|i| i.id != 0).collect());
    let mut all: Vec<Collation> = UNICODE.iter().chain(bytes).chain(languages).map(Collation).collect();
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

    /// `SORTLEN`: how much longer than a text the server says its sort key may be.
    pub fn sort_length(self) -> u64 {
        match self.0.order {
            Order::Uca(_, 4) => 24,
            Order::Uca(v, _) if Uca::get(v).version == Version::V900 => 0,
            Order::Uca(..) => 8,
            _ => 1,
        }
    }

    pub fn case_version(self) -> CaseVersion {
        match self.0.name {
            n if n.contains("_0900_") => CaseVersion::V9,
            n if n.contains("_520_") => CaseVersion::V5,
            n if n.ends_with("_turkish_ci") => CaseVersion::Turkish,
            _ => CaseVersion::V3,
        }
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

    /// Equal, and as many spaces at the end.
    pub fn same(self, a: &[u8], b: &[u8]) -> bool {
        self.compare_with(a, b, None).is_eq()
    }

    pub fn compare(self, a: &[u8], b: &[u8]) -> Ordering {
        self.compare_with(a, b, self.space())
    }

    /// `space`: the weight that the shorter one goes on with, if its end isn't the end.
    fn compare_with(self, a: &[u8], b: &[u8], space: Option<u32>) -> Ordering {
        // (Long texts that are the same would be weighed to their ends, at each level.)
        if a == b {
            return Ordering::Equal;
        }
        let cs = self.charset();
        match self.0.order {
            Order::Bytes if space.is_none() => a.cmp(b),
            Order::Bytes if cs.min_len() == 1 => {
                let n = a.len().min(b.len());
                a[..n].cmp(&b[..n]).then_with(|| {
                    let rest = |r: &[u8]| r.iter().find(|&&x| x != b' ').map_or(Ordering::Equal, |x| x.cmp(&b' '));
                    if a.len() > n { rest(&a[n..]) } else { rest(&b[n..]).reverse() }
                })
            }
            Order::Bytes | Order::CodePoints => by_weight(cs.iter(a).map(|c| c as u32), cs.iter(b).map(|c| c as u32), space),
            Order::Weights(t) => by_weight(a.iter().map(|&x| t[x as usize] as u32), b.iter().map(|&x| t[x as usize] as u32), space),
            Order::General => by_weight(cs.iter(a).map(general), cs.iter(b).map(general), space),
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
                    by_weight(Weights::new(uca, cs, a, l), Weights::new(uca, cs, b, l), if l == 0 { space } else { None })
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
        self.first_level(s, usize::MAX, true, out);
        if let Order::Uca(v, levels) = self.0.order {
            for l in 1..levels {
                out.extend_from_slice(&[0, 0]);
                Weights::new(Uca::get(v), self.charset(), s, l).for_each(|w| out.extend_from_slice(&(w as u16).to_be_bytes()));
            }
        }
    }

    /// Unicode's algorithm: a character may have several weights or none, and accents and cases count behind all letters.
    pub fn is_unicodes(self) -> bool {
        matches!(self.0.order, Order::Uca(..))
    }

    /// The key of a text's first `n` weights, of the first level alone.
    pub fn first_weights(self, s: &[u8], n: usize, out: &mut Vec<u8>) {
        self.first_level(s, n, true, out);
    }

    /// What the [`Collation::sort_key`] of every text begins with that begins with this, or with what LIKE takes
    /// for it: in another case, say. Less than its own key where what comes next may change its end. The same of
    /// [`Collation::first_weights`] with their `n`.
    pub fn prefix_key(self, prefix: &[u8], n: usize, out: &mut Vec<u8>) {
        self.first_level(&prefix[..self.settled(prefix)], n, false, out);
    }

    /// How much of a text's beginning has its weights whatever comes next, and however it's written: up to where a
    /// letter of several characters is or may begin.
    fn settled(self, s: &[u8]) -> usize {
        let Order::Uca(v, _) = self.0.order else { return s.len() };
        let uca = Uca::get(v);
        let cs = self.charset();
        let mut at = 0;
        while at < s.len() {
            let begins = |letter: &[u32]| cs.iter(&s[at..]).zip(letter).all(|(c, &l)| char::from_u32(l).is_some_and(|l| self.same_char(c, l)));
            if cs.iter(&s[at..]).next().is_some_and(|c| uca.may_begin(c as u32)) && uca.several().any(begins) {
                break;
            }
            at += cs.step(&s[at..]);
        }
        at.min(s.len())
    }

    /// The first `n` weights (bytes of a binary string). `whole`: with its end, where spaces at the end don't count.
    fn first_level(self, s: &[u8], n: usize, whole: bool, out: &mut Vec<u8>) {
        let cs = self.charset();
        let space = self.space();
        let padded = |weights: &mut dyn Iterator<Item = u32>, put: &dyn Fn(u32, &mut Vec<u8>), out: &mut Vec<u8>| padded(&mut weights.take(n), space, whole, put, out);
        let put1 = |w: u32, out: &mut Vec<u8>| out.push(w as u8);
        let put2 = |w: u32, out: &mut Vec<u8>| out.extend_from_slice(&(w as u16).to_be_bytes());
        let put3 = |w: u32, out: &mut Vec<u8>| out.extend_from_slice(&w.to_be_bytes()[1..]);
        match self.0.order {
            Order::Bytes if !self.0.pad => out.extend_from_slice(&s[..s.len().min(n)]),
            Order::Bytes if cs.min_len() == 1 => padded(&mut s.iter().map(|&b| b as u32), &put1, out),
            Order::Bytes | Order::CodePoints => padded(&mut cs.iter(s).map(|c| c as u32), &put3, out),
            Order::Weights(t) => padded(&mut s.iter().map(|&b| t[b as usize] as u32), &put1, out),
            Order::General => padded(&mut cs.iter(s).map(general), &put2, out),
            Order::Uca(v, _) => padded(&mut Weights::new(Uca::get(v), cs, s, 0), &put2, out),
        }
    }

    /// The bytes of a character's weight in a `_bin`: two are enough for the first plane.
    fn bin_width(self) -> usize {
        if matches!(self.charset(), Charset::Utf8mb3 | Charset::Ucs2) { 2 } else { 3 }
    }

    /// The bytes [`Collation::weight_string`] makes.
    pub fn weight_size(self, s: &[u8]) -> usize {
        let cs = self.charset();
        match self.0.order {
            Order::Bytes if cs.min_len() == 1 && (cs.max_len() == 1 || self.id() == 309) => s.len(),
            Order::Bytes | Order::CodePoints => cs.chars(s) * self.bin_width(),
            Order::Weights(_) => s.len(),
            Order::General => cs.chars(s) * 2,
            Order::Uca(v, levels) => (0..levels).map(|l| match Weights::new(Uca::get(v), cs, s, l).count() {
                0 if l as usize == KANA => 0,
                n => n * 2 + 2,
            }).sum::<usize>() - 2,
        }
    }

    /// `WEIGHT_STRING(s)`: as [`Collation::sort_key`], without what makes padding sort.
    pub fn weight_string(self, s: &[u8]) -> Vec<u8> {
        let plain = Info { pad: false, ..*self.0 };
        let cs = self.charset();
        let mut out = Vec::with_capacity(self.weight_size(s));
        match plain.order {
            Order::Bytes if cs.min_len() == 1 && (cs.max_len() == 1 || self.id() == 309) => out.extend_from_slice(s),
            Order::Bytes | Order::CodePoints => cs.iter(s).for_each(|c| out.extend_from_slice(&(c as u32).to_be_bytes()[4 - self.bin_width()..])),
            Order::Weights(t) => out.extend(s.iter().map(|&b| t[b as usize])),
            Order::General => cs.iter(s).for_each(|c| out.extend_from_slice(&(general(c) as u16).to_be_bytes())),
            Order::Uca(v, levels) => for l in 0..levels {
                let mut weights = Weights::new(Uca::get(v), cs, s, l).peekable();
                if l > 0 && (l as usize != KANA || weights.peek().is_some()) {
                    out.extend_from_slice(&[0, 0]);
                }
                weights.for_each(|w| out.extend_from_slice(&(w as u16).to_be_bytes()));
            },
        }
        out
    }

    /// The bytes WEIGHT_STRING of so many characters is said to have at most.
    pub(crate) fn weight_width(self, chars: u32) -> u32 {
        let wide = self.charset().max_len();
        let n = match self.0.order {
            Order::Uca(v, levels) if Uca::get(v).version == Version::V900 => chars.saturating_mul(16 * wide * levels as u32).saturating_add(2 * (levels as u32 - 1)),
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
        if a.is_ascii() && b.is_ascii() {
            let first = self.ascii();
            return first[a as usize] == first[b as usize];
        }
        a == b || self.same_weight(a, b)
    }

    /// Of each ASCII character the first one that is the same to it: what [`Collation::same_weight`] says of them, asked once.
    fn ascii(self) -> &'static [u8; 128] {
        static FIRST: [OnceLock<Box<[u8; 128]>>; IDS] = [const { OnceLock::new() }; IDS];
        FIRST[self.0.id as usize].get_or_init(|| {
            Box::new(std::array::from_fn(|c| (0..c as u8).find(|&first| self.same_weight(first as char, c as u8 as char)).unwrap_or(c as u8)))
        })
    }

    /// Two different characters.
    fn same_weight(self, a: char, b: char) -> bool {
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
                // (Not the kana's level: in MySQL 'あ' LIKE 'ア' there, too.)
                (0..(levels as usize).min(KANA)).all(|l| u.level(&x, l).eq(u.level(&y, l)))
            }
        }
    }

    /// Where `needle` is in `hay`, both counted in bytes: the start and the end of what matched. As the
    /// server does it: what stands at a character's start, as long as the needle in bytes, and equal, its
    /// spaces at the end too.
    pub fn find(self, hay: &[u8], needle: &[u8], from: usize, work: &mut Work) -> Result<Option<(usize, usize)>> {
        let cs = self.charset();
        if from > hay.len() {
            return Ok(None);
        }
        if needle.is_empty() {
            return Ok(Some((from, from)));
        }
        if self.is_bin() && cs.min_len() == 1 {
            // Equal as long as each other are the same bytes.
            let finder = memchr::memmem::Finder::new(needle);
            // In a text without broken characters one is only found at a character's start.
            let whole = cs.max_len() == 1 || std::str::from_utf8(needle).is_ok() && std::str::from_utf8(hay).is_ok();
            let (mut at, mut start) = (from, from);
            while let Some(i) = finder.find(&hay[at..]).map(|i| at + i) {
                while !whole && start < i {
                    start += cs.step(&hay[start..]);
                }
                if whole || start == i {
                    return Ok(Some((i, i + needle.len())));
                }
                work.step(1 + needle.len() / 64)?;
                at = i + 1;
            }
            return Ok(None);
        }
        self.search(hay, needle, from, PATIENCE, work)
    }

    /// At each place the first weights are compared, and all of them where those are the same. That is
    /// fast in a text, and takes the needle's length at each place of one that is made for it: when more
    /// than `patience` and some for each place went into that, [`Collation::search_by_sums`] goes on.
    fn search(self, hay: &[u8], needle: &[u8], from: usize, patience: usize, work: &mut Work) -> Result<Option<(usize, usize)>> {
        let cs = self.charset();
        let (mut start, mut compared) = (from, 0);
        while start + needle.len() <= hay.len() {
            let end = start + needle.len();
            let here = &hay[start..self.whole(hay, start, end)];
            if self.starts_alike(here, needle) {
                if self.compare_with(here, needle, None).is_eq() {
                    return Ok(Some((start, end)));
                }
                compared += needle.len();
                work.step(1 + needle.len() / 4)?;
                // (Not with letters of several characters: the sum of two places isn't their text's.)
                if compared > patience + 16 * (start - from) && self.adds_up() {
                    return self.search_by_sums(hay, needle, start, work);
                }
            }
            start += cs.step(&hay[start..]);
            work.step(1)?;
        }
        Ok(None)
    }

    /// Whether a text's weights are those of its characters, one after the other.
    fn adds_up(self) -> bool {
        !matches!(self.0.order, Order::Uca(v, _) if Uca::get(v).several().next().is_some())
    }

    /// Where a place that ends within a character ends: for Unicode's collations before that character.
    fn whole(self, hay: &[u8], start: usize, end: usize) -> usize {
        let within = |&at: &usize| hay.get(at).is_some_and(|b| b & 0xc0 == 0x80);
        if !matches!(self.0.order, Order::Uca(..)) || !self.charset().is_utf8() || !within(&end) {
            return end;
        }
        let first = (start..end).rev().find(|at| !within(at));
        first.filter(|&at| at + self.charset().step(&hay[at..]) > end).unwrap_or(end)
    }

    /// Whether the first weights are the same: they are of equal strings.
    fn starts_alike(self, a: &[u8], b: &[u8]) -> bool {
        const FIRST: usize = 8;
        fn same(a: impl Iterator<Item = u32>, b: impl Iterator<Item = u32>) -> bool {
            a.zip(b).take(FIRST).all(|(a, b)| a == b)
        }
        let cs = self.charset();
        match self.0.order {
            Order::Weights(t) => same(a.iter().map(|&x| t[x as usize] as u32), b.iter().map(|&x| t[x as usize] as u32)),
            Order::Bytes | Order::CodePoints => same(cs.iter(a).map(|c| c as u32), cs.iter(b).map(|c| c as u32)),
            Order::General => same(cs.iter(a).map(general), cs.iter(b).map(general)),
            Order::Uca(v, _) => {
                let uca = Uca::get(v);
                if cs == Charset::Utf8mb4 || cs == Charset::Utf8mb3 {
                    match ascii_start(uca, &a[..a.len().min(FIRST)], &b[..b.len().min(FIRST)]) {
                        Err(_) => return false,
                        Ok(FIRST) => return true,
                        Ok(_) => {}
                    }
                }
                same(Weights::new(uca, cs, a, 0), Weights::new(uca, cs, b, 0))
            }
        }
    }

    /// The same in as many steps as there is text, whatever it is. Not the strings are compared at each
    /// place but sums of their weights, and a place whose sum is the same is looked at.
    fn search_by_sums(self, hay: &[u8], needle: &[u8], from: usize, work: &mut Work) -> Result<Option<(usize, usize)>> {
        let cs = self.charset();
        let mut start = from;
        // `before` is of all weights before the place, `up_to` of those before `at`.
        let mut wanted = Sums::new();
        wanted.add(self, needle);
        let (mut before, mut up_to) = (Sums::new(), Sums::new());
        let mut at = from;
        while start + needle.len() <= hay.len() {
            let end = start + needle.len();
            while at < end {
                let n = cs.step(&hay[at..]);
                if at + n > end {
                    break;
                }
                up_to.add(self, &hay[at..at + n]);
                at += n;
            }
            let whole = self.whole(hay, start, end);
            let same = if at == whole {
                up_to.is_after(&before, &wanted)
            } else {
                // It ends within a character, whose first bytes are none.
                let mut cut = up_to;
                cut.add(self, &hay[at..end]);
                cut.is_after(&before, &wanted)
            };
            if same {
                work.step(needle.len())?;
                if self.compare_with(&hay[start..whole], needle, None).is_eq() {
                    return Ok(Some((start, end)));
                }
            }
            let n = cs.step(&hay[start..]);
            before.add(self, &hay[start..start + n]);
            start += n;
            work.step(4)?;
        }
        Ok(None)
    }

    fn levels(self) -> u8 {
        match self.0.order {
            Order::Uca(_, levels) => levels,
            _ => 1,
        }
    }

    /// The weights [`Collation::compare`] compares, of one level.
    fn weigh(self, s: &[u8], level: u8, mut f: impl FnMut(u32)) {
        let cs = self.charset();
        match self.0.order {
            Order::Weights(t) => s.iter().for_each(|&b| f(t[b as usize] as u32)),
            Order::Bytes | Order::CodePoints => cs.iter(s).for_each(|c| f(c as u32)),
            Order::General => cs.iter(s).for_each(|c| f(general(c))),
            Order::Uca(v, _) => Weights::new(Uca::get(v), cs, s, level).for_each(f),
        }
    }
}

/// The level of the kana.
const KANA: usize = 3;

/// Hiragana comes before katakana, wide or narrow. 0 for all else.
fn kana(c: char) -> u16 {
    match c {
        '\u{3041}'..='\u{3096}' | '\u{309d}' | '\u{309e}' => 2,
        '\u{30a1}'..='\u{30fa}' | '\u{30fc}'..='\u{30fe}' | '\u{ff66}'..='\u{ff9d}' => 8,
        _ => 0,
    }
}

/// So many bytes of needles are compared before a search asks whether there is a better way.
const PATIENCE: usize = 64 << 10;

/// A string's weights as the coefficients of a polynomial, at a point nobody can choose: strings that
/// differ have the same value once in 2^40 times or so. Each of the levels has its own (a language with a fourth
/// one never gets here: [`Collation::adds_up`]).
#[derive(Clone, Copy)]
struct Sums {
    /// The value, and the point to the power of how many weights there were.
    levels: [(u64, u64); 3],
}

const PRIME: u64 = (1 << 61) - 1;

fn times(a: u64, b: u64) -> u64 {
    let x = a as u128 * b as u128;
    let r = (x as u64 & PRIME) + (x >> 61) as u64;
    if r >= PRIME { r - PRIME } else { r }
}

impl Sums {
    fn new() -> Sums {
        Sums { levels: [(0, 1); 3] }
    }

    fn add(&mut self, c: Collation, s: &[u8]) {
        static POINT: LazyLock<u64> = LazyLock::new(|| RandomState::new().hash_one(0) % (PRIME - 2) + 2);
        let point = *POINT;
        // Where spaces at the end don't count they are nothing, elsewhere no weight is.
        let nothing = c.space().map_or(PRIME - 1, |s| s as u64);
        for (l, (value, power)) in self.levels.iter_mut().enumerate().take(c.levels() as usize) {
            c.weigh(s, l as u8, |w| {
                *value = (*value + times((w as u64 + PRIME - nothing) % PRIME, *power)) % PRIME;
                *power = times(*power, point);
            });
        }
    }

    /// `self` is `before`'s string and then `wanted`'s.
    fn is_after(&self, before: &Sums, wanted: &Sums) -> bool {
        self.levels.iter().zip(&before.levels).zip(&wanted.levels).all(|((all, first), rest)| (first.0 + times(rest.0, first.1)) % PRIME == all.0)
    }
}

/// A `LIKE` pattern, read once and matched against many strings.
#[derive(Debug)]
pub struct Like {
    collation: Collation,
    items: Vec<Item>,
    /// What is between the `%`s, and before the first and after the last.
    parts: Vec<Part>,
    _held: Held,
}

/// Some of the items, none of them a `%`.
#[derive(Debug)]
struct Part {
    from: usize,
    to: usize,
    /// Without a `_`: how many of its first characters are the ones before each place as well (Knuth,
    /// Morris and Pratt's table), so that no character of a text is read twice.
    again: Option<Vec<u32>>,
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
        Like::new_in(pattern, escape, collation, &mut Work::default()).expect("nobody counts")
    }

    /// The same, of a statement.
    pub fn new_in(pattern: &[u8], escape: Option<char>, collation: Collation, work: &mut Work) -> Result<Like> {
        let count = collation.charset().chars(pattern);
        let held = work.take(count * (size_of::<Item>() + size_of::<u32>()))?;
        let mut items = Vec::with_capacity(count);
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
        let mut parts = Vec::new();
        let mut from = 0;
        for to in 0..=items.len() {
            if to < items.len() && items[to] != Item::Many {
                continue;
            }
            // Only the middle ones are looked for.
            let middle = from > 0 && to < items.len();
            let again = if middle && !items[from..to].contains(&Item::One) { Some(again(&items[from..to], collation, work)?) } else { None };
            parts.push(Part { from, to, again });
            from = to + 1;
        }
        Ok(Like { collation, items, parts, _held: held })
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

    pub fn matches(&self, text: &[u8]) -> bool {
        self.matches_in(text, &mut Work::default()).expect("nobody ends it")
    }

    /// The same, of a statement. A part without a `_` takes as many steps as there is text, one with it
    /// that many times its length at most.
    pub fn matches_in(&self, text: &[u8], work: &mut Work) -> Result<bool> {
        let cs = self.collation.charset();
        let (first, rest) = self.parts.split_first().expect("one there always is");
        let Some(mut at) = self.stands(first, text, 0, work)? else { return Ok(false) };
        let Some((last, middle)) = rest.split_last() else { return Ok(at == text.len()) };
        for p in middle {
            match self.search(p, text, at, work)? {
                Some(end) => at = end,
                None => return Ok(false),
            }
        }
        // The last one can only be at the end.
        let n = last.to - last.from;
        if n == 0 {
            return Ok(true);
        }
        let left = cs.chars(&text[at..]);
        if left < n {
            return Ok(false);
        }
        at += cs.offset(&text[at..], left - n);
        Ok(self.stands(last, text, at, work)?.is_some())
    }

    fn next(&self, text: &[u8]) -> (char, usize) {
        let cs = self.collation.charset();
        cs.next(text).unwrap_or_else(|| ('\u{fffd}', cs.step(text)))
    }

    fn fits(&self, i: Item, c: char) -> bool {
        match i {
            Item::Char(p) => self.collation.same_char(p, c),
            _ => true,
        }
    }

    /// The part is at `at`: where it ends.
    fn stands(&self, p: &Part, text: &[u8], mut at: usize, work: &mut Work) -> Result<Option<usize>> {
        for (n, &i) in self.items[p.from..p.to].iter().enumerate() {
            if at == text.len() {
                return Ok(None);
            }
            let (c, size) = self.next(&text[at..]);
            if !self.fits(i, c) {
                work.step(n + 1)?;
                return Ok(None);
            }
            at += size;
        }
        work.step(p.to - p.from)?;
        Ok(Some(at))
    }

    /// Where the first one from `at` on ends.
    fn search(&self, p: &Part, text: &[u8], mut at: usize, work: &mut Work) -> Result<Option<usize>> {
        let Some(again) = &p.again else {
            while at < text.len() {
                if let Some(end) = self.stands(p, text, at, work)? {
                    return Ok(Some(end));
                }
                at += self.next(&text[at..]).1;
            }
            return Ok(None);
        };
        let items = &self.items[p.from..p.to];
        let mut have = 0;
        while at < text.len() {
            let (c, size) = self.next(&text[at..]);
            while have > 0 && !self.fits(items[have], c) {
                have = again[have - 1] as usize;
            }
            have += self.fits(items[have], c) as usize;
            at += size;
            if have == items.len() {
                return Ok(Some(at));
            }
            work.step(1)?;
        }
        Ok(None)
    }
}

/// How long the longest start of `items` is that also ends at each of them.
fn again(items: &[Item], collation: Collation, work: &mut Work) -> Result<Vec<u32>> {
    let same = |a: Item, b: Item| matches!((a, b), (Item::Char(a), Item::Char(b)) if collation.same_char(a, b));
    let mut out: Vec<u32> = Vec::with_capacity(items.len());
    let mut have = 0;
    for (n, &i) in items.iter().enumerate() {
        while have > 0 && !same(items[have], i) {
            have = out[have - 1] as usize;
        }
        have += (n > 0 && same(items[have], i)) as usize;
        out.push(have as u32);
        work.step(1)?;
    }
    Ok(out)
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
/// to a space (1 less, 3 more), and the end is a space with a 2 (`whole`).
fn padded(weights: impl Iterator<Item = u32>, space: Option<u32>, whole: bool, put: impl Fn(u32, &mut Vec<u8>), out: &mut Vec<u8>) {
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
    if whole {
        put(space, out);
        out.push(2);
    }
}

/// Compares the ASCII both begin with: how much of it has equal primary weights, or the order when
/// one differs. Every such character has one weight of its own (or none, or several: there it stops).
fn ascii_start(uca: &Uca, a: &[u8], b: &[u8]) -> Result<usize, Ordering> {
    let weight = |x: u8| uca.ascii.get(x as usize).copied().unwrap_or(0);
    let n = a.len().min(b.len());
    for i in 0..n {
        let (x, y) = (weight(a[i]), weight(b[i]));
        if x == 0 || y == 0 || x == SEVERAL || y == SEVERAL {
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
    /// The weight that comes next, and how many times: the second of two that one element has, or a kana's.
    next: (u16, usize),
    level: usize,
}

impl<'a> Weights<'a> {
    fn new(uca: &'static Uca, charset: Charset, s: &'a [u8], level: u8) -> Weights<'a> {
        Weights { uca, charset, rest: s, elements: Elements::Table(&[]), at: 0, next: (0, 0), level: level as usize }
    }
}

impl Iterator for Weights<'_> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        loop {
            if self.next.1 > 0 {
                self.next.1 -= 1;
                return Some(self.next.0 as u32);
            }
            while self.at < self.elements.len() {
                let [before, w] = self.uca.weights(&self.elements, self.at, self.level);
                self.at += 1;
                if before != 0 {
                    self.next = (w, 1);
                    return Some(before as u32);
                }
                if w != 0 {
                    return Some(w as u32);
                }
            }
            let &first = self.rest.first()?;
            if first < 128 && self.level == 0 && self.charset.is_ascii_based() && self.uca.ascii[first as usize] != SEVERAL {
                self.rest = &self.rest[1..];
                match self.uca.ascii[first as usize] {
                    0 => continue,
                    w => return Some(w as u32),
                }
            }
            let (c, n) = self.charset.next(self.rest).unwrap_or(('\u{fffd}', self.charset.step(self.rest)));
            self.rest = &self.rest[n..];
            self.at = 0;
            let mut ahead = self.charset.iter(self.rest);
            let mut next = Vec::new();
            let letter = self.uca.letter(c as u32, |n| {
                while next.len() <= n {
                    next.push(ahead.next().map(u32::from));
                }
                next[n]
            });
            let more = letter.as_ref().map_or(0, |l| l.1);
            self.rest = &self.rest[self.charset.offset(self.rest, more)..];
            if self.level == KANA {
                // (A mark that makes the kana before it longer is one like it.)
                self.next = (kana(c), if kana(c) == 0 { 0 } else { 1 + more });
                continue;
            }
            self.elements = letter.map_or_else(|| self.uca.elements(c as u32), |l| l.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// xorshift: the same numbers each time.
    struct Dice(u64);

    impl Dice {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    const NAMES: [&str; 8] = [
        "utf8mb4_0900_ai_ci", "utf8mb4_0900_as_cs", "utf8mb4_unicode_ci", "utf8mb4_general_ci", "utf8mb4_bin", "latin1_swedish_ci", "utf16_unicode_ci", "utf16_bin",
    ];
    /// Letters that are equal to one another in some collations, a space, and two that weigh nothing.
    const LETTERS: [char; 8] = ['a', 'A', '\u{e1}', 'b', ' ', '\u{301}', '\u{1f600}', '\0'];

    /// Mostly the first letters, so that much is equal; now and then with a character cut in the middle.
    fn text(d: &mut Dice, c: Collation, n: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for _ in 0..n {
            let most = if d.below(4) == 0 { LETTERS.len() } else { 2 };
            c.charset().push(LETTERS[d.below(most)], &mut out);
            if d.below(40) == 0 {
                out.pop();
            }
        }
        out
    }

    #[test]
    fn a_needle_is_found_where_comparing_at_each_place_finds_it() {
        let (mut d, mut found) = (Dice(7), 0);
        for round in 0..6000 {
            let c = Collation::by_name(NAMES[round % NAMES.len()]).unwrap();
            let hay = { let n = 20 + d.below(120); text(&mut d, c, n) };
            // Half of them are a part of the text, with some letters in the other case.
            let needle = if d.below(2) == 0 {
                let from = d.below(hay.len());
                let mut n = hay[from..hay.len().min(from + 1 + d.below(45))].to_vec();
                n.iter_mut().filter(|b| b.is_ascii_alphabetic()).for_each(|b| if d.below(2) == 0 { *b ^= 0x20 });
                n
            } else {
                let n = 1 + d.below(25);
                text(&mut d, c, n)
            };
            // (An empty one is everywhere.)
            if needle.is_empty() {
                continue;
            }
            let from = c.charset().offset(&hay, d.below(5));
            let mut start = from;
            let mut wanted = None;
            while start + needle.len() <= hay.len() {
                if c.compare_with(&hay[start..c.whole(&hay, start, start + needle.len())], &needle, None).is_eq() {
                    wanted = Some((start, start + needle.len()));
                    break;
                }
                start += c.charset().step(&hay[start..]);
            }
            found += wanted.is_some() as usize;
            let work = &mut Work::default();
            assert_eq!(c.find(&hay, &needle, from, work).unwrap(), wanted, "{c:?} {hay:?} {needle:?} from {from}");
            // Both ways, and one after the other.
            assert_eq!(c.search(&hay, &needle, from, 0, work).unwrap(), wanted, "{c:?} {hay:?} {needle:?} from {from}, impatient");
            assert_eq!(c.search_by_sums(&hay, &needle, from, work).unwrap(), wanted, "{c:?} {hay:?} {needle:?} from {from}, by sums");
        }
        assert!((1000..5000).contains(&found), "{found} were there");
    }

    /// The pattern tried from the end of its items, at every place.
    fn slowly(l: &Like, item: usize, text: &[u8]) -> bool {
        let Some(&i) = l.items.get(item) else { return text.is_empty() };
        if i == Item::Many && slowly(l, item + 1, text) {
            return true;
        }
        if text.is_empty() {
            return false;
        }
        let (c, n) = l.next(text);
        match i {
            Item::Many => slowly(l, item, &text[n..]),
            i => l.fits(i, c) && slowly(l, item + 1, &text[n..]),
        }
    }

    #[test]
    fn ascii_characters_are_the_same_as_their_weights_say() {
        for &c in Collation::all() {
            // (Two by two, all of them: letters in both cases, digits, signs, and those that weigh nothing.)
            for a in (0..128u8).step_by(if c.id() % 8 == 0 { 1 } else { 7 }) {
                for b in 0..128u8 {
                    let (x, y) = (a as char, b as char);
                    assert_eq!(c.same_char(x, y), x == y || c.same_weight(x, y), "{c:?} {x:?} {y:?}");
                }
            }
        }
        let is = |name: &str, a, b| Collation::by_name(name).unwrap().same_char(a, b);
        assert!(is("utf8mb4_0900_ai_ci", 'k', 'K') && !is("utf8mb4_0900_as_cs", 'k', 'K') && !is("utf8mb4_bin", 'k', 'K'));
        assert!(is("utf8mb4_0900_ai_ci", 'e', 'é') && !is("utf8mb4_0900_as_ci", 'e', 'é') && !is("utf8mb4_tr_0900_ai_ci", 'i', 'I'));
    }

    #[test]
    fn like_says_what_trying_everything_says() {
        let (mut d, mut yes) = (Dice(11), 0);
        for round in 0..6000 {
            let c = Collation::by_name(NAMES[round % NAMES.len()]).unwrap();
            let s = { let n = d.below(25); text(&mut d, c, n) };
            let mut pattern = Vec::new();
            for _ in 0..d.below(12) {
                c.charset().push(['a', 'A', 'a', 'b', '%', '%', '_'][d.below(7)], &mut pattern);
            }
            let l = Like::new(&pattern, Some('\\'), c);
            let wanted = slowly(&l, 0, &s);
            yes += wanted as usize;
            assert_eq!(l.matches(&s), wanted, "{c:?} {s:?} {:?}", c.charset().decode_lossy(&pattern));
        }
        assert!(yes > 500, "{yes} matched");
    }
}
