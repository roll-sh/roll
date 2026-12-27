//! Unicode's collation tables (UCA 4.0.0, 5.2.0 and 9.0.0), case data and the tables of 8-bit
//! character sets, unpacked on first use.
//!
//! `tools/languages.py` makes what each language changes of a table from CLDR's rules, checked the same way;
//! `data/ja.z` and `data/zh.z` are the lists of characters of Japanese and Chinese from CLDR 33.1.
//!
//! `tools/uca.py` makes the data from Unicode's `allkeys.txt` and `UnicodeData.txt` (Unicode-3.0),
//! the 8-bit ones from what a server answers (`tools/bytes.sh`). Checked against every code point
//! up to 0x30d40 of a MySQL 8.4.13.

use std::sync::{LazyLock, OnceLock};

/// A collation element's primary, secondary and tertiary weight.
pub type Ce = [u16; 3];

/// Code point to `u32` in pages of 256; pages without an entry share the first.
#[derive(Debug)]
struct Pages {
    index: Vec<u16>,
    blocks: Vec<[u32; 256]>,
}

const NONE: u32 = u32::MAX;

impl Pages {
    fn new() -> Pages {
        Pages { index: vec![0; 0x1100], blocks: vec![[NONE; 256]] }
    }

    fn set(&mut self, c: u32, v: u32) {
        let page = &mut self.index[(c >> 8) as usize];
        if *page == 0 {
            *page = self.blocks.len() as u16;
            self.blocks.push([NONE; 256]);
        }
        self.blocks[*page as usize][(c & 255) as usize] = v;
    }

    fn get(&self, c: u32) -> u32 {
        self.blocks[self.index[(c >> 8) as usize] as usize][(c & 255) as usize]
    }
}

fn unpack(z: &[u8]) -> Vec<u8> {
    miniz_oxide::inflate::decompress_to_vec_zlib(z).expect("data made by tools/uca.py")
}

struct Reader(Vec<u8>, usize);

impl Reader {
    fn take<const N: usize>(&mut self) -> [u8; N] {
        self.1 += N;
        self.0[self.1 - N..self.1].try_into().expect("N bytes")
    }

    fn u8(&mut self) -> u8 {
        u8::from_le_bytes(self.take())
    }

    fn u16(&mut self) -> u16 {
        u16::from_le_bytes(self.take())
    }

    fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.take())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    V400,
    V520,
    V900,
    /// One of these with a language's own letters.
    Of(&'static Language),
}

/// What a language changes of a table. Its collations are the old one's `_ci` for utf8mb4 and utf8mb3, or
/// 9.0's `_ai_ci` and `_as_cs`.
#[derive(Debug)]
pub struct Language {
    pub name: String,
    pub base: Version,
    /// 0 is none.
    pub ids: [u16; 2],
    /// What it changes, as `tools/languages.py` writes it: read when it's used.
    rules: Vec<u8>,
    uca: OnceLock<Uca>,
}

/// Where a script comes before others: primary weights from one to another are so much more (it wraps around), and
/// have one before them if that isn't 0.
#[derive(Clone, Copy, Debug)]
struct Move {
    from: u16,
    to: u16,
    by: u16,
    before: u16,
}

impl Language {
    /// Its collations tell hiragana from katakana, the second one on a fourth level.
    pub fn is_japanese(&self) -> bool {
        self.name == "ja"
    }

    /// The characters whose first weights follow one another, tens of thousands of Chinese ones.
    fn list(&self) -> Vec<u8> {
        match self.name.as_str() {
            "ja" => unpack(include_bytes!("data/ja.z")),
            "zh" => unpack(include_bytes!("data/zh.z")),
            _ => Vec::new(),
        }
    }
}

impl PartialEq for Language {
    fn eq(&self, o: &Language) -> bool {
        self.ids == o.ids
    }
}

impl Eq for Language {}

/// The tables are made when one is used.
pub static LANGUAGES: LazyLock<Vec<Language>> = LazyLock::new(|| {
    let mut r = Reader(unpack(include_bytes!("data/languages.z")), 0);
    (0..r.u8()).map(|_| {
        let name = (0..r.u8()).map(|_| r.u8() as char).collect();
        let base = if r.u16() == 900 { Version::V900 } else { Version::V400 };
        let ids = [r.u16(), r.u16()];
        let size = r.u32() as usize;
        r.1 += size;
        Language { name, base, ids, rules: r.0[r.1 - size..r.1].to_vec(), uca: OnceLock::new() }
    }).collect()
});

/// In [`Uca::ascii`]: it has more weights than one.
pub const SEVERAL: u16 = u16::MAX;

#[derive(Debug)]
pub struct Uca {
    pub version: Version,
    /// `offset << 8 | count` into `ces`.
    single: Pages,
    ces: Vec<Ce>,
    /// Primary weights of ASCII, for the fast paths.
    pub ascii: [u16; 128],
    of: Option<Own>,
}

/// Of a language: whose table its changes are of, and where they are in [`Uca::ces`].
#[derive(Debug)]
struct Own {
    base: &'static Uca,
    /// Capital letters come before small ones, where nothing else differs.
    upper_first: bool,
    moves: Vec<Move>,
    /// The first weights of [`Language::list`].
    list: Pages,
    /// By code point.
    changed: Vec<(u32, u32)>,
    /// Letters of several characters, `ch`: by the first, and then the longest first.
    several: Vec<(Vec<u32>, u32)>,
    /// The first weights of the characters those begin with, sorted.
    starts: Vec<u16>,
}

static UCA400: LazyLock<Uca> = LazyLock::new(|| Uca::load(Version::V400, include_bytes!("data/uca400.z")));
static UCA520: LazyLock<Uca> = LazyLock::new(|| Uca::load(Version::V520, include_bytes!("data/uca520.z")));
static UCA900: LazyLock<Uca> = LazyLock::new(|| Uca::load(Version::V900, include_bytes!("data/uca900.z")));

/// A character's elements: a table's, or computed (Han, Hangul, unassigned).
pub enum Elements<'a> {
    Table(&'a [Ce]),
    Made([Ce; 3], usize),
    /// A language's own: as they are.
    Own(&'a [Ce]),
    Alone([Ce; 1]),
}

impl std::ops::Deref for Elements<'_> {
    type Target = [Ce];
    fn deref(&self) -> &[Ce] {
        match self {
            Elements::Table(t) | Elements::Own(t) => t,
            Elements::Alone(e) => e,
            Elements::Made(a, n) => &a[..*n],
        }
    }
}

impl Uca {
    pub fn get(v: Version) -> &'static Uca {
        match v {
            Version::V400 => &UCA400,
            Version::V520 => &UCA520,
            Version::V900 => &UCA900,
            Version::Of(l) => l.uca.get_or_init(|| Uca::with(l)),
        }
    }

    fn with(l: &'static Language) -> Uca {
        let base = Uca::get(l.base);
        let mut u = Uca { version: l.base, single: Pages { index: vec![], blocks: vec![] }, ces: Vec::new(), ascii: base.ascii, of: None };
        let r = &mut Reader(l.rules.clone(), 0);
        let upper_first = r.u8() & 1 != 0;
        let first = r.u16() as u32;
        let moves = (0..r.u8()).map(|_| Move { from: r.u16(), to: r.u16(), by: r.u16(), before: r.u16() }).collect();
        let mut ces = |r: &mut Reader| {
            let (at, n) = (u.ces.len() as u32, r.u8());
            u.ces.extend((0..n).map(|_| [r.u16(), r.u16(), r.u16()]));
            at << 8 | n as u32
        };
        let changed = (0..r.u16()).map(|_| (r.u32(), ces(r))).collect();
        let mut several: Vec<(Vec<u32>, u32)> = (0..r.u16()).map(|_| ((0..r.u8()).map(|_| r.u32()).collect(), ces(r))).collect();
        several.sort_by_key(|(s, _)| (s[0], std::cmp::Reverse(s.len())));
        let mut list = Pages::new();
        let units = l.list();
        let characters = char::decode_utf16(units.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])));
        (first..).zip(characters).for_each(|(w, c)| list.set(c.expect("data made by tools/languages.py") as u32, w));
        let firsts: Vec<u32> = several.iter().map(|(s, _)| s[0]).collect();
        u.of = Some(Own { base, upper_first, moves, list, changed, several, starts: Vec::new() });
        let mut starts: Vec<u16> = firsts.into_iter().map(|c| u.first(c)).collect();
        starts.sort();
        starts.dedup();
        u.of.as_mut().expect("just made").starts = starts;
        u.ascii = std::array::from_fn(|c| {
            let its = u.elements(c as u32);
            let mut weights = u.level(&its, 0);
            match (weights.next(), weights.next()) {
                (one, None) if !u.several().any(|s| s[0] == c as u32) => one.unwrap_or(0),
                _ => SEVERAL,
            }
        });
        u
    }

    fn load(version: Version, z: &[u8]) -> Uca {
        let mut r = Reader(unpack(z), 0);
        let mut u = Uca { version, single: Pages::new(), ces: Vec::new(), ascii: [0; 128], of: None };
        for _ in 0..r.u32() {
            let c = r.u32();
            let at = u.ces.len() as u32;
            let n = r.u8();
            for _ in 0..n {
                let ce = [r.u16(), r.u16(), r.u8() as u16];
                // Only U+FDFA has more, 18: MySQL keeps eight, and in the oldest table none at all.
                if u.ces.len() < at as usize + 8 {
                    u.ces.push(ce);
                }
            }
            if n > 8 && version == Version::V400 {
                continue;
            }
            u.single.set(c, at << 8 | (u.ces.len() as u32 - at));
        }
        for c in 0..128 {
            u.ascii[c as usize] = u.elements(c).iter().map(|e| e[0]).find(|&p| p != 0).unwrap_or(0);
        }
        u
    }

    fn at(&self, place: u32) -> &[Ce] {
        let from = (place >> 8) as usize;
        &self.ces[from..from + (place & 255) as usize]
    }

    /// The weight of one level of a character's `i`th element, and one that comes before it. 0 is none.
    pub fn weights(&self, its: &Elements<'_>, i: usize, level: usize) -> [u16; 2] {
        let w = its[i][level];
        let own = match (&self.of, its) {
            (Some(own), Elements::Table(_) | Elements::Made(..)) if w != 0 => own,
            _ => return [0, w],
        };
        match level {
            // (The second half of a computed weight is a number, whatever weight it looks like.)
            0 if i == 0 || its[i - 1][0] < 0xfb00 => match own.moves.iter().find(|m| (m.from..=m.to).contains(&w)) {
                Some(m) => [m.before, w.wrapping_add(m.by)],
                None => [0, w],
            },
            2 if own.upper_first => [0, w | if matches!(w, 8..=12 | 14 | 17 | 18 | 29) { 0x100 } else { 0x300 }],
            _ => [0, w],
        }
    }

    /// All weights of one level that a character's elements have.
    pub fn level<'a>(&'a self, its: &'a Elements<'_>, level: usize) -> impl Iterator<Item = u16> + 'a {
        (0..its.len()).flat_map(move |i| self.weights(its, i, level)).filter(|&w| w != 0)
    }

    fn first(&self, c: u32) -> u16 {
        self.level(&self.elements(c), 0).next().unwrap_or(0)
    }

    /// Whether a letter of several characters may begin with this one, or one that is equal to it.
    pub fn may_begin(&self, c: u32) -> bool {
        self.of.as_ref().is_some_and(|o| !o.starts.is_empty() && o.starts.binary_search(&self.first(c)).is_ok())
    }

    /// The letters of several characters.
    pub fn several(&self) -> impl Iterator<Item = &[u32]> {
        self.of.iter().flat_map(|o| o.several.iter().map(|s| &s.0[..]))
    }

    /// The letter that `c` begins with what comes next: its elements, and how many of those it takes.
    pub fn letter(&self, c: u32, mut next: impl FnMut(usize) -> Option<u32>) -> Option<(Elements<'_>, usize)> {
        let several = &self.of.as_ref()?.several;
        let from = several.partition_point(|(s, _)| s[0] < c);
        let mut its = several[from..].iter().take_while(|(s, _)| s[0] == c);
        let (s, place) = its.find(|(s, _)| s[1..].iter().enumerate().all(|(n, x)| next(n) == Some(*x)))?;
        Some((Elements::Own(self.at(*place)), s.len() - 1))
    }

    pub fn elements(&self, c: u32) -> Elements<'_> {
        if let Some(own) = &self.of {
            return match own.changed.binary_search_by_key(&c, |o| o.0) {
                Ok(i) => Elements::Own(self.at(own.changed[i].1)),
                Err(_) => match own.list.get(c) {
                    NONE => own.base.elements(c),
                    w => Elements::Alone([[w as u16, 0x20, 2]]),
                },
            };
        }
        // The oldest table's collations know only the first plane.
        if self.version == Version::V400 && c > 0xffff {
            return Elements::Made([[0xfffd, 0, 0], [0; 3], [0; 3]], 1);
        }
        match self.single.get(c) {
            // MySQL's collations know no contractions: a character's elements are its own.
            NONE if self.version == Version::V900 && (0xac00..=0xd7af).contains(&c) => self.hangul(c),
            NONE => self.implicit(c),
            place => Elements::Table(self.at(place)),
        }
    }

    /// A syllable's jamos. The server goes on twelve code points past the last syllable.
    fn hangul(&self, c: u32) -> Elements<'_> {
        let s = c - 0xac00;
        let jamo = [0x1100 + s / 588, 0x1161 + s % 588 / 28, 0x11a7 + s % 28];
        let n = if s.is_multiple_of(28) { 2 } else { 3 };
        let mut out = [[0; 3]; 3];
        for (o, j) in out.iter_mut().zip(jamo).take(n) {
            *o = self.elements(j).first().copied().unwrap_or_default();
            // What the server has; the others keep their jamos' weight.
            if c >= 0xd700 {
                o[2] = 3;
            }
        }
        Elements::Made(out, n)
    }

    fn implicit(&self, c: u32) -> Elements<'_> {
        let v9 = self.version == Version::V900;
        let compat = matches!(c, 0xfa0e | 0xfa0f | 0xfa11 | 0xfa13 | 0xfa14 | 0xfa1f | 0xfa21 | 0xfa23 | 0xfa24 | 0xfa27..=0xfa29);
        let extended = matches!(c, 0x3400..=0x4db5) || v9 && matches!(c, 0x20000..=0x2a6d6 | 0x2a700..=0x2b734 | 0x2b740..=0x2b81d | 0x2b820..=0x2cea1);
        let (first, second) = if v9 && matches!(c, 0x17000..=0x18aff) {
            (0xfb00, c - 0x17000)
        } else {
            let base = if (0x4e00..=if v9 { 0x9fd5 } else { 0x9fa5 }).contains(&c) || compat && self.version != Version::V400 {
                0xfb40
            } else if extended {
                0xfb80
            } else {
                0xfbc0
            };
            (base + (c >> 15), c & 0x7fff)
        };
        Elements::Made([[first as u16, 0x20, 2], [second as u16 | 0x8000, 0, 0], [0; 3]], 2)
    }
}

/// Which Unicode a collation's case mapping is: 9.0 for the `_0900_` ones, 5.2 for the `_520_`, 3.0 for the others.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaseVersion {
    V3,
    /// With the Turks' two letters: the I without a dot and the İ with one.
    Turkish,
    V5,
    V9,
}

impl CaseVersion {
    /// Where a row of [`Case`] has its upper case; the lower one is beside it.
    fn place(self) -> usize {
        match self {
            CaseVersion::V9 => 0,
            CaseVersion::V3 | CaseVersion::Turkish => 2,
            CaseVersion::V5 => 4,
        }
    }
}

struct Case {
    pages: Pages,
    /// Upper and lower case in 9.0, in 3.0, in 5.2, and `general_ci`'s weight.
    rows: Vec<[u32; 7]>,
}

static CASE: LazyLock<Case> = LazyLock::new(|| {
    let mut r = Reader(unpack(include_bytes!("data/case.z")), 0);
    let mut case = Case { pages: Pages::new(), rows: Vec::new() };
    for i in 0..r.u32() {
        let c = r.u32();
        case.pages.set(c, i);
        case.rows.push(std::array::from_fn(|_| r.u32()));
    }
    case
});

fn case_row(c: char, which: usize) -> u32 {
    match CASE.pages.get(c as u32) {
        NONE => c as u32,
        i => CASE.rows[i as usize][which],
    }
}

pub fn upper(c: char, v: CaseVersion) -> char {
    if c == 'i' && v == CaseVersion::Turkish {
        return '\u{130}';
    }
    if c.is_ascii() {
        return c.to_ascii_uppercase();
    }
    char::from_u32(case_row(c, v.place())).unwrap_or(c)
}

pub fn lower(c: char, v: CaseVersion) -> char {
    if c == 'I' && v == CaseVersion::Turkish {
        return '\u{131}';
    }
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    char::from_u32(case_row(c, v.place() + 1)).unwrap_or(c)
}

/// `general_ci`'s weight.
pub fn general(c: char) -> u32 {
    match c as u32 {
        u if u < 128 => c.to_ascii_uppercase() as u32,
        u if u > 0xffff => 0xfffd,
        _ => case_row(c, 6),
    }
}

/// An 8-bit character set.
pub struct ByteSet {
    pub name: String,
    /// 0xffff where the byte is no character.
    pub chars: [u16; 256],
    /// Back from characters past ASCII, sorted.
    back: Vec<(u16, u8)>,
    pub upper: [u8; 256],
    pub lower: [u8; 256],
}

impl ByteSet {
    pub fn byte(&self, c: char) -> Option<u8> {
        if c.is_ascii() {
            return Some(c as u8);
        }
        let c = u16::try_from(c as u32).ok()?;
        self.back.binary_search_by_key(&c, |x| x.0).ok().map(|i| self.back[i].1)
    }
}

pub struct ByteCollation {
    pub id: u16,
    pub name: String,
    pub set: u8,
    pub default: bool,
    pub weights: [u8; 256],
}

pub static BYTES: LazyLock<(Vec<ByteSet>, Vec<ByteCollation>)> = LazyLock::new(|| {
    let mut r = Reader(unpack(include_bytes!("data/bytes.z")), 0);
    let name = |r: &mut Reader| (0..r.u8()).map(|_| r.u8() as char).collect::<String>();
    let sets = (0..r.u8()).map(|_| {
        let name = name(&mut r);
        let chars: [u16; 256] = std::array::from_fn(|_| r.u16());
        let mut back: Vec<(u16, u8)> = (128..=255).map(|b: u8| (chars[b as usize], b)).filter(|x| x.0 >= 128 && x.0 != 0xffff).collect();
        back.sort();
        back.dedup_by_key(|x| x.0);
        ByteSet { name, chars, back, upper: r.take(), lower: r.take() }
    }).collect();
    let collations = (0..r.u8()).map(|_| {
        ByteCollation { id: r.u16(), name: name(&mut r), set: r.u8(), default: r.u8() == 1, weights: r.take() }
    }).collect();
    (sets, collations)
});
