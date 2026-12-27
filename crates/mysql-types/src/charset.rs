//! Character sets: how a string's bytes are characters.

use crate::error::{Error, Result};
use crate::unicode::{BYTES, ByteSet, CaseVersion, lower, upper};
use std::borrow::Cow;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Charset {
    Binary,
    /// One of the 8-bit sets, by its place in [`BYTES`].
    Byte(u8),
    Utf8mb3,
    Utf8mb4,
    Ucs2,
    Utf16,
    Utf16le,
    Utf32,
}

impl Charset {
    pub const ASCII: Charset = Charset::Byte(1);
    /// Windows code page 1252, with the five bytes it leaves open as control characters.
    pub const LATIN1: Charset = Charset::Byte(17);

    pub fn all() -> impl Iterator<Item = Charset> {
        use Charset::*;
        [Binary, Utf8mb3, Utf8mb4, Ucs2, Utf16, Utf16le, Utf32].into_iter().chain((0..BYTES.0.len() as u8).map(Byte))
    }

    fn set(i: u8) -> &'static ByteSet {
        &BYTES.0[i as usize]
    }

    pub fn name(self) -> &'static str {
        match self {
            Charset::Binary => "binary",
            Charset::Byte(i) => &Charset::set(i).name,
            Charset::Utf8mb3 => "utf8mb3",
            Charset::Utf8mb4 => "utf8mb4",
            Charset::Ucs2 => "ucs2",
            Charset::Utf16 => "utf16",
            Charset::Utf16le => "utf16le",
            Charset::Utf32 => "utf32",
        }
    }

    /// In any case; `utf8` is `utf8mb3`. 1115 for a name that is none, 1235 for one roll hasn't got.
    pub fn by_name(name: &str) -> Result<Charset> {
        let lower = name.to_ascii_lowercase();
        if lower == "utf8" {
            return Ok(Charset::Utf8mb3);
        }
        Charset::all().find(|c| c.name() == lower).ok_or_else(|| match lower.as_str() {
            "big5" | "cp932" | "eucjpms" | "euckr" | "gb18030" | "gb2312" | "gbk" | "sjis" | "swe7" | "tis620" | "ujis" => {
                Error::unsupported(format_args!("character set {lower}"))
            }
            _ => Error::new(1115, format!("Unknown character set: '{name}'")),
        })
    }

    /// The most bytes a character takes.
    pub fn max_len(self) -> u32 {
        match self {
            Charset::Binary | Charset::Byte(_) => 1,
            Charset::Ucs2 => 2,
            Charset::Utf8mb3 => 3,
            _ => 4,
        }
    }

    /// The fewest bytes a character takes.
    pub fn min_len(self) -> usize {
        match self {
            Charset::Ucs2 | Charset::Utf16 | Charset::Utf16le => 2,
            Charset::Utf32 => 4,
            _ => 1,
        }
    }

    /// Text in it is ASCII where its bytes are.
    pub fn is_ascii_based(self) -> bool {
        self.min_len() == 1
    }

    pub(crate) fn is_utf8(self) -> bool {
        matches!(self, Charset::Utf8mb3 | Charset::Utf8mb4)
    }

    /// The first character of `b` and its bytes; `None` when `b` is empty or doesn't start with one.
    /// A byte of `binary` is the character of its number.
    pub fn next(self, b: &[u8]) -> Option<(char, usize)> {
        let one = *b.first()?;
        match self {
            Charset::Binary => Some((one as char, 1)),
            Charset::Byte(_) if one < 128 => Some((one as char, 1)),
            Charset::Byte(i) => Some((char::from_u32(Charset::set(i).chars[one as usize] as u32).filter(|&c| c != '\u{ffff}')?, 1)),
            Charset::Utf8mb3 | Charset::Utf8mb4 => {
                if one < 128 {
                    return Some((one as char, 1));
                }
                let n = match one {
                    0xc2..=0xdf => 2,
                    0xe0..=0xef => 3,
                    0xf0..=0xf4 if self == Charset::Utf8mb4 => 4,
                    _ => return None,
                };
                let c = std::str::from_utf8(b.get(..n)?).ok()?.chars().next()?;
                Some((c, n))
            }
            Charset::Ucs2 => Some((char::from_u32(u16::from_be_bytes(b.get(..2)?.try_into().ok()?) as u32)?, 2)),
            Charset::Utf16 | Charset::Utf16le => {
                let unit = |at: usize| {
                    let two: [u8; 2] = b.get(at..at + 2)?.try_into().ok()?;
                    Some(if self == Charset::Utf16 { u16::from_be_bytes(two) } else { u16::from_le_bytes(two) } as u32)
                };
                let a = unit(0)?;
                if !(0xd800..0xdc00).contains(&a) {
                    return Some((char::from_u32(a)?, 2));
                }
                let low = unit(2).filter(|l| (0xdc00..0xe000).contains(l))?;
                Some((char::from_u32(0x10000 + ((a - 0xd800) << 10) + (low - 0xdc00))?, 4))
            }
            Charset::Utf32 => Some((char::from_u32(u32::from_be_bytes(b.get(..4)?.try_into().ok()?))?, 4)),
        }
    }

    /// Appends a character; false (and nothing appended) when the character set hasn't got it.
    pub fn push(self, c: char, out: &mut Vec<u8>) -> bool {
        let u = c as u32;
        match self {
            Charset::Binary if u < 256 => out.push(u as u8),
            Charset::Byte(i) => match Charset::set(i).byte(c) {
                Some(b) => out.push(b),
                None => return false,
            },
            Charset::Utf8mb3 if u > 0xffff => return false,
            Charset::Utf8mb3 | Charset::Utf8mb4 => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
            Charset::Ucs2 if u < 0x10000 => out.extend_from_slice(&(u as u16).to_be_bytes()),
            Charset::Utf16 => c.encode_utf16(&mut [0; 2]).iter().for_each(|x| out.extend_from_slice(&x.to_be_bytes())),
            Charset::Utf16le => c.encode_utf16(&mut [0; 2]).iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes())),
            Charset::Utf32 => out.extend_from_slice(&u.to_be_bytes()),
            _ => return false,
        }
        true
    }

    /// Bytes the character at the start of `b` takes; what isn't one counts as the shortest there is.
    pub fn step(self, b: &[u8]) -> usize {
        self.next(b).map_or(self.min_len().min(b.len()), |(_, n)| n)
    }

    /// The characters of `b`; what isn't one is U+FFFD.
    pub fn iter(self, mut b: &[u8]) -> impl Iterator<Item = char> {
        std::iter::from_fn(move || {
            if b.is_empty() {
                return None;
            }
            let (c, n) = self.next(b).unwrap_or(('\u{fffd}', self.min_len().min(b.len())));
            b = &b[n..];
            Some(c)
        })
    }

    /// How many characters `b` has.
    pub fn chars(self, b: &[u8]) -> usize {
        if self.max_len() == 1 {
            return b.len();
        }
        if self.is_utf8() && std::str::from_utf8(b).is_ok() {
            // Every byte that doesn't continue a character starts one.
            return b.iter().filter(|&&x| x & 0xc0 != 0x80).count();
        }
        let (mut at, mut n) = (0, 0);
        while at < b.len() {
            at += self.step(&b[at..]);
            n += 1;
        }
        n
    }

    /// Where the character number `n` starts, or `b`'s end.
    pub fn offset(self, b: &[u8], n: usize) -> usize {
        if self.max_len() == 1 {
            return n.min(b.len());
        }
        let mut at = 0;
        for _ in 0..n {
            if at >= b.len() {
                break;
            }
            at += self.step(&b[at..]);
        }
        at.min(b.len())
    }

    /// Bytes from the start that are whole characters of it.
    pub fn valid_len(self, b: &[u8]) -> usize {
        match self {
            Charset::Binary => return b.len(),
            Charset::Utf8mb4 => return std::str::from_utf8(b).map_or_else(|e| e.valid_up_to(), |_| b.len()),
            _ => {}
        }
        let mut at = 0;
        while let Some((_, n)) = self.next(&b[at..]) {
            at += n;
        }
        at
    }

    pub fn decode_lossy(self, b: &[u8]) -> Cow<'_, str> {
        if self.is_utf8() || self.is_ascii_based() && b.is_ascii() { String::from_utf8_lossy(b) } else { Cow::Owned(self.iter(b).collect()) }
    }

    /// `s` in this character set, `?` for what it hasn't got.
    pub fn encode(self, s: &str) -> Vec<u8> {
        if self == Charset::Utf8mb4 {
            return s.as_bytes().to_vec();
        }
        let mut out = Vec::with_capacity(s.len());
        for c in s.chars() {
            if !self.push(c, &mut out) {
                self.push('?', &mut out);
            }
        }
        out
    }

    /// `b` in `to`, and whether something was lost: a character `to` hasn't got, or bytes that
    /// weren't one, is `?`. From or to `binary` the bytes stay, padded in front to whole characters.
    pub fn convert(self, b: &[u8], to: Charset) -> (Vec<u8>, bool) {
        if to == Charset::Binary || self == to {
            return (b.to_vec(), false);
        }
        if self == Charset::Binary {
            let short = (to.min_len() - b.len() % to.min_len()) % to.min_len();
            let mut out = vec![0; short];
            out.extend_from_slice(b);
            let lost = to.valid_len(&out) < out.len();
            return (out, lost);
        }
        if b.is_ascii() && self.is_ascii_based() && to.is_ascii_based() {
            return (b.to_vec(), false);
        }
        let mut out = Vec::with_capacity(self.size_in(b, to));
        let (mut at, mut lost) = (0, false);
        while at < b.len() {
            let got = self.next(&b[at..]);
            if !got.is_some_and(|(c, _)| to.push(c, &mut out)) {
                to.push('?', &mut out);
                lost = true;
            }
            at += got.map_or(self.min_len(), |(_, n)| n);
        }
        (out, lost)
    }

    /// The bytes [`Charset::convert`] makes of a long text; a short one's own length.
    pub fn size_in(self, b: &[u8], to: Charset) -> usize {
        if b.len() < crate::work::LARGE || to == Charset::Binary || self == to || self == Charset::Binary || b.is_ascii() && self.is_ascii_based() && to.is_ascii_based() {
            return b.len();
        }
        let mut one = Vec::with_capacity(4);
        self.iter(b).map(|c| {
            one.clear();
            if to.push(c, &mut one) { one.len() } else { to.min_len() }
        }).sum()
    }

    /// Upper (or lower) case, a character at a time; bytes of `binary` stay.
    pub fn change_case(self, b: &[u8], to_upper: bool, v: CaseVersion) -> Vec<u8> {
        match self {
            Charset::Binary => b.to_vec(),
            Charset::Byte(i) => {
                let t = if to_upper { &Charset::set(i).upper } else { &Charset::set(i).lower };
                b.iter().map(|&x| t[x as usize]).collect()
            }
            _ if self.is_utf8() && b.is_ascii() && v != CaseVersion::Turkish => if to_upper { b.to_ascii_uppercase() } else { b.to_ascii_lowercase() },
            _ => {
                let mut out = Vec::with_capacity(b.len());
                for c in self.iter(b) {
                    self.push(if to_upper { upper(c, v) } else { lower(c, v) }, &mut out);
                }
                out
            }
        }
    }
}
