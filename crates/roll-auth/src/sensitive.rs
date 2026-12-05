//! Sensitive data in text (docs/mcp.md, "Sensitive data in the gateway"), beside the credential
//! detector ([`crate::credentials`]), as Lasso's Presidio masking and Cloudflare's portal DLP
//! find it: payment card numbers, IBANs, email addresses in bulk, US Social Security numbers and
//! a few national ids with check digits.
//!
//! - **Deterministic, no model.** Each kind is a format and its own check (Luhn, mod 97, the
//!   SSA's rules, each id's check digit), so nothing a text says can talk a detector out of a
//!   finding, and the same text always finds the same.
//! - **Text only.** [`scan`] and [`mask`] read a JSON value's strings; a picture's or a blob's
//!   bytes (where a content block carries them: [`At`]) aren't scanned, and are counted as
//!   `unscanned`; a key named `data` anywhere else is text like any other. Object keys are names,
//!   never scanned.
//! - **Kinds and counts, never values.** A [`Findings`] holds how many of each kind were found;
//!   [`mask`] writes each value as roll's own words (`[card ••••1234]`, `[iban ••••]`).
//! - **One address isn't a finding.** Emails count only when an answer holds [`BULK_EMAILS`]
//!   distinct ones or more: a contact list, not a reply's signature.
//!
//! Every detector errs toward missing a value over finding one that isn't: separators where the
//! format has them (an SSN's dashes, a CPF's dots), boundaries on both sides (never inside a
//! longer number or word), and a check digit always.

use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

/// A kind of sensitive value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// A payment card number: 13 to 19 digits, spaces or dashes between groups allowed, a known
    /// issuer's prefix, Luhn-valid.
    Card,
    /// An IBAN: a country's length (ISO 13616's registry) and mod 97, electronic or in groups of 4.
    Iban,
    /// Email addresses, [`BULK_EMAILS`] distinct ones or more in one answer.
    Email,
    /// A US Social Security number, `AAA-GG-SSSS` (dashes or spaces), by the SSA's rules.
    Ssn,
    /// A national id with a check digit: Spain's DNI and NIE, Italy's codice fiscale, Brazil's CPF
    /// (written with its dots), Finland's henkilötunnus, Sweden's personnummer.
    NationalId,
}

impl Kind {
    pub const ALL: [Kind; 5] = [Kind::Card, Kind::Iban, Kind::Email, Kind::Ssn, Kind::NationalId];

    /// Its name in settings, audit rows and answers.
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Card => "card",
            Kind::Iban => "iban",
            Kind::Email => "email",
            Kind::Ssn => "ssn",
            Kind::NationalId => "national_id",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.as_str() == s)
    }

    /// What a masked value of this kind reads as: roll's words, the last four digits of a card
    /// alone kept (what a receipt shows).
    fn masked(self, value: &str) -> String {
        match self {
            Kind::Card => {
                let digits: String = value.chars().filter(char::is_ascii_digit).collect();
                format!("[card ••••{}]", &digits[digits.len().saturating_sub(4)..])
            }
            Kind::Iban => "[iban ••••]".into(),
            Kind::Email => "[email ••••]".into(),
            Kind::Ssn => "[ssn ••••]".into(),
            Kind::NationalId => "[national id ••••]".into(),
        }
    }
}

/// Distinct email addresses in one answer that make it a finding.
pub const BULK_EMAILS: usize = 20;

/// Where a value sits in an MCP answer, or in roll's gateway envelope of one: the one rule for
/// which strings are bytes (a picture's, a sound's, a resource's blob), never text. Only a
/// content block's (`content[]`, the envelope's `blocks[]`, a prompt's `messages[].content`: an
/// `image` or `audio` block's `data`, the envelope's `upstream_data`, an embedded resource's
/// `resource.blob`) and a resource's contents' (`contents[]`: `blob`, the envelope's
/// `upstream_blob`). A key named `data` or `blob` anywhere else (structured content) is text:
/// scanned, masked, shown to a hook and redacted like any other. A call's arguments aren't an
/// answer: they're walked from [`At::Inside`], so no shape in them is ever taken for a block.
/// Shared by this module, the gateway's hooks and its recordings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum At {
    /// The answer itself.
    Top,
    /// The answer's `content` or `blocks`.
    Blocks,
    /// The answer's `contents`.
    ContentsList,
    /// A prompt's `messages`.
    Messages,
    /// One prompt message.
    Message,
    /// A prompt message's `content`: one content block (or a list of them).
    MessageContent,
    /// One content block.
    Block,
    /// A resource's contents (an item of `contents`, or an embedded resource's `resource`).
    Contents,
    /// Anywhere else: text.
    Inside,
}

impl At {
    /// Where the value of `key` sits, in an object here.
    pub fn child(self, key: &str) -> At {
        match (self, key) {
            (At::Top, "content" | "blocks") => At::Blocks,
            (At::Top, "contents") => At::ContentsList,
            (At::Top, "messages") => At::Messages,
            (At::Message, "content") => At::MessageContent,
            (At::Block | At::MessageContent, "resource") => At::Contents,
            _ => At::Inside,
        }
    }

    /// Where an item sits, in an array here.
    pub fn item(self) -> At {
        match self {
            At::Blocks | At::MessageContent => At::Block,
            At::ContentsList => At::Contents,
            At::Messages => At::Message,
            _ => At::Inside,
        }
    }

    /// Whether `o[key]` (`o` an object here) is bytes, never text.
    pub fn bytes(self, o: &serde_json::Map<String, Value>, key: &str) -> bool {
        if !o.get(key).is_some_and(Value::is_string) {
            return false;
        }
        match self {
            At::Block | At::MessageContent => matches!(o.get("type").and_then(Value::as_str), Some("image" | "audio")) && matches!(key, "data" | "upstream_data"),
            At::Contents => matches!(key, "blob" | "upstream_blob"),
            _ => false,
        }
    }
}

/// One value found in a text: its kind and where it is (byte offsets).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
}

/// What was found in a value: how many of each kind (emails: distinct addresses, and only in
/// bulk), and how many strings of bytes weren't scanned. Never a value.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Findings {
    pub counts: BTreeMap<Kind, usize>,
    pub unscanned: usize,
}

impl Findings {
    /// Nothing sensitive found (unscanned bytes aside).
    pub fn is_empty(&self) -> bool {
        self.counts.is_empty()
    }

    /// `{"card": 2, "iban": 1}`: kinds and counts, for an audit row or an answer.
    pub fn counts_json(&self) -> Value {
        Value::Object(self.counts.iter().map(|(k, n)| (k.as_str().to_string(), Value::from(*n))).collect())
    }
}

/// Every value in `text`, in order and never overlapping. Each email address is a hit here:
/// whether they're a finding is the whole answer's ([`scan`]).
pub fn find(text: &str) -> Vec<Hit> {
    let b = text.as_bytes();
    let mut hits = Vec::new();
    cards(b, &mut hits);
    ibans(b, &mut hits);
    ssns(b, &mut hits);
    national_ids(b, &mut hits);
    emails(b, &mut hits);
    hits.sort_by_key(|h| (h.start, std::cmp::Reverse(h.end)));
    let mut out: Vec<Hit> = Vec::with_capacity(hits.len());
    for h in hits {
        if out.last().is_none_or(|l| h.start >= l.end) {
            out.push(h);
        }
    }
    out
}

/// What an answer's strings hold.
pub fn scan(v: &Value) -> Findings {
    scan_at(v, At::Top)
}

/// What `v`'s strings hold, `v` sitting `at` ([`At::Top`] for an answer, [`At::Inside`] for a
/// call's arguments).
pub fn scan_at(v: &Value, at: At) -> Findings {
    let mut f = Findings::default();
    let mut addresses = HashSet::new();
    walk(v, at, &mut |s| {
        for h in find(s) {
            match h.kind {
                Kind::Email => {
                    addresses.insert(s[h.start..h.end].to_ascii_lowercase());
                }
                k => *f.counts.entry(k).or_default() += 1,
            }
        }
    }, &mut f.unscanned);
    if addresses.len() >= BULK_EMAILS {
        f.counts.insert(Kind::Email, addresses.len());
    }
    f
}

/// An answer with every value of `kinds` that's a finding written as roll's words (emails only
/// when they're in bulk), and what it held before.
pub fn mask(v: &mut Value, kinds: &[Kind]) -> Findings {
    mask_at(v, kinds, At::Top)
}

/// [`mask`] for `v` sitting `at` ([`At::Inside`] for a call's arguments).
pub fn mask_at(v: &mut Value, kinds: &[Kind], at: At) -> Findings {
    let found = scan_at(v, at);
    let masked: Vec<Kind> = kinds.iter().copied().filter(|k| found.counts.contains_key(k)).collect();
    if !masked.is_empty() {
        walk_mut(v, at, &mut |s| {
            let hits: Vec<Hit> = find(s).into_iter().filter(|h| masked.contains(&h.kind)).collect();
            if hits.is_empty() {
                return;
            }
            let mut out = String::with_capacity(s.len());
            let mut at = 0;
            for h in hits {
                out.push_str(&s[at..h.start]);
                out.push_str(&h.kind.masked(&s[h.start..h.end]));
                at = h.end;
            }
            out.push_str(&s[at..]);
            *s = out;
        });
    }
    found
}

fn walk(v: &Value, at: At, f: &mut dyn FnMut(&str), unscanned: &mut usize) {
    match v {
        Value::String(s) => f(s),
        Value::Array(a) => a.iter().for_each(|x| walk(x, at.item(), f, unscanned)),
        Value::Object(o) => {
            for (k, x) in o {
                if at.bytes(o, k) {
                    *unscanned += 1;
                } else {
                    walk(x, at.child(k), f, unscanned);
                }
            }
        }
        _ => {}
    }
}

fn walk_mut(v: &mut Value, at: At, f: &mut dyn FnMut(&mut String)) {
    match v {
        Value::String(s) => f(s),
        Value::Array(a) => a.iter_mut().for_each(|x| walk_mut(x, at.item(), f)),
        Value::Object(o) => {
            let bytes: Vec<String> = o.keys().filter(|k| at.bytes(o, k)).cloned().collect();
            for (k, x) in o.iter_mut() {
                if !bytes.contains(k) {
                    walk_mut(x, at.child(k), f);
                }
            }
        }
        _ => {}
    }
}

fn word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// Whether a value may start at `i`: not inside a word, nor after a number's `.` or `,`
/// (`3.4111…` is a number).
fn starts(b: &[u8], i: usize) -> bool {
    i == 0 || !(word(b[i - 1]) || (matches!(b[i - 1], b'.' | b',') && i >= 2 && b[i - 2].is_ascii_digit()))
}

/// Whether a value may end at `e` (exclusive): not inside a word, nor before a number's `.` or
/// `,` (`…1111.50`).
fn ends(b: &[u8], e: usize) -> bool {
    e >= b.len() || !(word(b[e]) || (matches!(b[e], b'.' | b',') && e + 1 < b.len() && b[e + 1].is_ascii_digit()))
}

fn digits(b: &[u8]) -> impl Iterator<Item = u32> + '_ {
    b.iter().filter(|c| c.is_ascii_digit()).map(|c| u32::from(c - b'0'))
}

fn luhn(b: &[u8]) -> bool {
    let d: Vec<u32> = digits(b).collect();
    let sum: u32 = d.iter().rev().enumerate().map(|(i, &x)| if i % 2 == 1 { if x * 2 > 9 { x * 2 - 9 } else { x * 2 } } else { x }).sum();
    sum.is_multiple_of(10)
}

/// Groups of digits in a card number, at most (`4111 1111 1111 1111` is 4; a run of more is
/// searched for a card within).
const CARD_GROUPS: usize = 24;

fn cards(b: &[u8], out: &mut Vec<Hit>) {
    let mut i = 0;
    while i < b.len() {
        if !b[i].is_ascii_digit() || !starts(b, i) {
            // Past the rest of a number this can't start in.
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            i += 1;
            continue;
        }
        // Digit groups joined by one space or dash.
        let mut groups: Vec<(usize, usize)> = Vec::new();
        let mut j = i;
        loop {
            let s = j;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            groups.push((s, j));
            if groups.len() < CARD_GROUPS && j + 1 < b.len() && matches!(b[j], b' ' | b'-') && b[j + 1].is_ascii_digit() {
                j += 1;
                continue;
            }
            break;
        }
        let last = groups.len() - 1;
        let mut g = 0;
        while g <= last {
            let mut best = None;
            let mut n = 0;
            for (h, &(s, e)) in groups.iter().enumerate().skip(g) {
                n += e - s;
                if n > 19 {
                    break;
                }
                let (start, end) = (groups[g].0, e);
                if n >= 13 && (h < last || ends(b, end)) && card(&b[start..end]) {
                    best = Some((h, start, end));
                }
            }
            match best {
                Some((h, start, end)) => {
                    out.push(Hit { kind: Kind::Card, start, end });
                    g = h + 1;
                }
                None => g += 1,
            }
        }
        i = j + 1;
    }
}

/// Whether digits (with their separators) are a card number: an issuer's prefix at its lengths,
/// not one digit over and over, Luhn-valid.
fn card(b: &[u8]) -> bool {
    let d: Vec<u32> = digits(b).collect();
    let n = d.len();
    if d.iter().all(|x| *x == d[0]) {
        return false;
    }
    let p = |k: usize| d[..k].iter().fold(0, |a, x| a * 10 + x);
    let issued = match d[0] {
        4 => matches!(n, 13 | 16 | 19),
        5 => ((51..=55).contains(&p(2)) && n == 16) || (matches!(p(2), 50 | 56..=59) && n >= 13),
        2 => (2221..=2720).contains(&p(4)) && n == 16,
        3 => (matches!(p(2), 34 | 37) && n == 15) || ((3528..=3589).contains(&p(4)) && n >= 16) || (((300..=305).contains(&p(3)) || matches!(p(2), 36 | 38 | 39)) && n >= 14),
        6 => p(4) == 6011 || (644..=649).contains(&p(3)) || matches!(p(2), 62 | 63 | 65 | 67),
        _ => false,
    };
    issued && luhn(b)
}

/// IBAN lengths by country (ISO 13616's registry).
const IBAN_LENGTHS: &[(&str, usize)] = &[
    ("AD", 24), ("AE", 23), ("AL", 28), ("AT", 20), ("AZ", 28), ("BA", 20), ("BE", 16), ("BG", 22), ("BH", 22), ("BR", 29),
    ("BY", 28), ("CH", 21), ("CR", 22), ("CY", 28), ("CZ", 24), ("DE", 22), ("DK", 18), ("DO", 28), ("EE", 20), ("EG", 29),
    ("ES", 24), ("FI", 18), ("FO", 18), ("FR", 27), ("GB", 22), ("GE", 22), ("GI", 23), ("GL", 18), ("GR", 27), ("GT", 28),
    ("HR", 21), ("HU", 28), ("IE", 22), ("IL", 23), ("IQ", 23), ("IS", 26), ("IT", 27), ("JO", 30), ("KW", 30), ("KZ", 20),
    ("LB", 28), ("LC", 32), ("LI", 21), ("LT", 20), ("LU", 20), ("LV", 21), ("LY", 25), ("MC", 27), ("MD", 24), ("ME", 22),
    ("MK", 19), ("MR", 27), ("MT", 31), ("MU", 30), ("NL", 18), ("NO", 15), ("PK", 24), ("PL", 28), ("PS", 29), ("PT", 25),
    ("QA", 29), ("RO", 24), ("RS", 22), ("SA", 24), ("SC", 31), ("SD", 18), ("SE", 24), ("SI", 19), ("SK", 24), ("SM", 27),
    ("ST", 25), ("SV", 28), ("TL", 23), ("TN", 24), ("TR", 26), ("UA", 29), ("VA", 22), ("VG", 24), ("XK", 20),
];

fn ibans(b: &[u8], out: &mut Vec<Hit>) {
    for i in 0..b.len().saturating_sub(4) {
        if !(b[i].is_ascii_uppercase() && b[i + 1].is_ascii_uppercase() && b[i + 2].is_ascii_digit() && b[i + 3].is_ascii_digit() && starts(b, i)) {
            continue;
        }
        let Some(&(_, len)) = IBAN_LENGTHS.iter().find(|(c, _)| c.as_bytes() == &b[i..i + 2]) else { continue };
        // Its characters, with one space allowed after each group of 4 (the printed form).
        let mut chars = Vec::with_capacity(len);
        let mut j = i;
        while chars.len() < len && j < b.len() {
            let c = b[j];
            if c.is_ascii_uppercase() || c.is_ascii_digit() {
                chars.push(c);
                j += 1;
            } else if c == b' ' && chars.len().is_multiple_of(4) && j + 1 < b.len() && b[j + 1].is_ascii_alphanumeric() {
                j += 1;
            } else {
                break;
            }
        }
        if chars.len() == len && ends(b, j) && mod97(&chars) == 1 {
            out.push(Hit { kind: Kind::Iban, start: i, end: j });
        }
    }
}

/// ISO 7064 mod 97-10 of an IBAN: its first four characters moved to the end, letters as 10–35.
fn mod97(chars: &[u8]) -> u32 {
    chars[4..].iter().chain(&chars[..4]).fold(0u32, |r, &c| {
        let v = if c.is_ascii_digit() { u32::from(c - b'0') } else { u32::from(c - b'A') + 10 };
        if v >= 10 { (r * 100 + v) % 97 } else { (r * 10 + v) % 97 }
    })
}

/// SSNs that were never anyone's: the Woolworth wallet card's, an advertisement's, the usual
/// example.
const SSN_EXAMPLES: [&[u8]; 3] = [b"078051120", b"219099999", b"123456789"];

fn ssns(b: &[u8], out: &mut Vec<Hit>) {
    if b.len() < 11 {
        return;
    }
    for i in 0..=b.len() - 11 {
        let s = &b[i..i + 11];
        let sep = s[3];
        let shaped = matches!(sep, b'-' | b' ') && s[6] == sep && [0, 1, 2, 4, 5, 7, 8, 9, 10].iter().all(|&k| s[k].is_ascii_digit());
        // Not part of a longer run of groups (`555-123-45-6789`, a date with more after it).
        let alone = starts(b, i) && ends(b, i + 11) && !(i >= 2 && matches!(b[i - 1], b'-' | b' ') && b[i - 2].is_ascii_digit()) && !(i + 12 < b.len() && matches!(b[i + 11], b'-' | b' ') && b[i + 12].is_ascii_digit());
        if !shaped || !alone {
            continue;
        }
        let d: Vec<u8> = s.iter().copied().filter(u8::is_ascii_digit).collect();
        let (area, group, serial) = (&d[..3], &d[3..5], &d[5..]);
        let valid = area != b"000" && area != b"666" && area[0] != b'9' && group != b"00" && serial != b"0000" && !SSN_EXAMPLES.contains(&d.as_slice());
        if valid {
            out.push(Hit { kind: Kind::Ssn, start: i, end: i + 11 });
        }
    }
}

fn national_ids(b: &[u8], out: &mut Vec<Hit>) {
    for i in 0..b.len() {
        if !starts(b, i) || !b[i].is_ascii_alphanumeric() {
            continue;
        }
        let rest = &b[i..];
        let found = spanish(rest).or_else(|| italian(rest)).or_else(|| brazilian(rest)).or_else(|| finnish(rest)).or_else(|| swedish(rest));
        if let Some(n) = found
            && ends(b, i + n)
        {
            out.push(Hit { kind: Kind::NationalId, start: i, end: i + n });
        }
    }
}

fn all_digits(b: &[u8]) -> bool {
    b.iter().all(u8::is_ascii_digit)
}

fn number(b: &[u8]) -> u64 {
    b.iter().fold(0, |a, c| a * 10 + u64::from(c - b'0'))
}

/// Spain's DNI (`12345678Z`) or NIE (`X1234567L`), a dash before the letter allowed: the letter is
/// the number mod 23.
fn spanish(b: &[u8]) -> Option<usize> {
    const LETTERS: &[u8; 23] = b"TRWAGMYFPDXBNJZSQVHLCKE";
    let (n, at) = match b.first()? {
        b'X' | b'Y' | b'Z' if b.len() >= 9 && all_digits(&b[1..8]) => (u64::from(b[0] - b'X') * 10_000_000 + number(&b[1..8]), 8),
        c if c.is_ascii_digit() && b.len() >= 9 && all_digits(&b[..8]) => (number(&b[..8]), 8),
        _ => return None,
    };
    let at = if b.get(at) == Some(&b'-') { at + 1 } else { at };
    (b.get(at) == Some(&LETTERS[(n % 23) as usize])).then_some(at + 1)
}

/// Italy's codice fiscale (`RSSMRA85T10A562S`): its shape and its check letter.
fn italian(b: &[u8]) -> Option<usize> {
    const ODD: [u32; 36] = [1, 0, 5, 7, 9, 13, 15, 17, 19, 21, 1, 0, 5, 7, 9, 13, 15, 17, 19, 21, 2, 4, 18, 20, 11, 3, 6, 8, 12, 14, 16, 10, 22, 25, 24, 23];
    let s = b.get(..16)?;
    let shape = "LLLLLLDDLDDLDDDL";
    if !shape.bytes().zip(s).all(|(k, c)| if k == b'L' { c.is_ascii_uppercase() } else { c.is_ascii_digit() }) {
        return None;
    }
    let index = |c: u8| if c.is_ascii_digit() { usize::from(c - b'0') } else { usize::from(c - b'A') + 10 };
    let value = |c: u8| if c.is_ascii_digit() { u32::from(c - b'0') } else { u32::from(c - b'A') };
    let sum: u32 = s[..15].iter().enumerate().map(|(i, &c)| if i % 2 == 0 { ODD[index(c)] } else { value(c) }).sum();
    (s[15] == b'A' + (sum % 26) as u8).then_some(16)
}

/// Brazil's CPF written as it's printed (`111.444.777-35`): two mod 11 check digits.
fn brazilian(b: &[u8]) -> Option<usize> {
    let s = b.get(..14)?;
    if !(s[3] == b'.' && s[7] == b'.' && s[11] == b'-') {
        return None;
    }
    let d: Vec<u32> = s.iter().filter(|c| c.is_ascii_digit()).map(|c| u32::from(c - b'0')).collect();
    if d.len() != 11 || d.iter().all(|x| *x == d[0]) {
        return None;
    }
    let check = |k: usize| (d[..k].iter().enumerate().map(|(i, x)| x * (k as u32 + 1 - i as u32)).sum::<u32>() * 10 % 11) % 10;
    (check(9) == d[9] && check(10) == d[10]).then_some(14)
}

/// Whether `dd`/`mm` read as a day of a month.
fn date(dd: u64, mm: u64) -> bool {
    (1..=31).contains(&dd) && (1..=12).contains(&mm)
}

/// Finland's henkilötunnus (`131052-308T`): a date, the century sign, the number, and its check
/// character (mod 31).
fn finnish(b: &[u8]) -> Option<usize> {
    const CHECK: &[u8; 31] = b"0123456789ABCDEFHJKLMNPRSTUVWXY";
    let s = b.get(..11)?;
    if !(all_digits(&s[..6]) && b"+-ABCDEFUVWXY".contains(&s[6]) && all_digits(&s[7..10]) && date(number(&s[..2]), number(&s[2..4]))) {
        return None;
    }
    let n = number(&s[..6]) * 1000 + number(&s[7..10]);
    (s[10] == CHECK[(n % 31) as usize]).then_some(11)
}

/// Sweden's personnummer (`811218-9876`, or `19811218-9876`): a date (a co-ordination number's day
/// plus 60), a separator, and Luhn over its ten digits.
fn swedish(b: &[u8]) -> Option<usize> {
    let (s, n) = match b.get(..13) {
        Some(s) if all_digits(&s[..8]) && s[8] == b'-' && all_digits(&s[9..]) => (&s[2..], 13),
        _ => (b.get(..11)?, 11),
    };
    if !(all_digits(&s[..6]) && matches!(s[6], b'-' | b'+') && all_digits(&s[7..])) {
        return None;
    }
    let day = number(&s[4..6]);
    let day = if day > 60 { day - 60 } else { day };
    (date(day, number(&s[2..4])) && luhn(s)).then_some(n)
}

fn local(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"._%+-".contains(&c)
}

fn emails(b: &[u8], out: &mut Vec<Hit>) {
    let mut from = 0;
    for at in 0..b.len() {
        if b[at] != b'@' || at < from {
            continue;
        }
        let mut s = at;
        while s > from && local(b[s - 1]) {
            s -= 1;
        }
        while s < at && b[s] == b'.' {
            s += 1;
        }
        let mut e = at + 1;
        while e < b.len() && (b[e].is_ascii_alphanumeric() || b[e] == b'-' || b[e] == b'.') {
            e += 1;
        }
        while e > at + 1 && matches!(b[e - 1], b'.' | b'-') {
            e -= 1;
        }
        let domain = &b[at + 1..e];
        let labels: Vec<&[u8]> = domain.split(|c| *c == b'.').collect();
        let tld = labels.last().copied().unwrap_or_default();
        if s < at && labels.len() >= 2 && labels.iter().all(|l| !l.is_empty()) && tld.len() >= 2 && tld.iter().all(u8::is_ascii_alphabetic) {
            out.push(Hit { kind: Kind::Email, start: s, end: e });
            from = e;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn kinds(text: &str) -> Vec<(Kind, &str)> {
        find(text).into_iter().map(|h| (h.kind, &text[h.start..h.end])).collect()
    }

    fn none(texts: &[&str]) {
        for t in texts {
            assert_eq!(kinds(t), vec![], "{t:?}");
        }
    }

    #[test]
    fn cards_are_found_by_issuer_length_and_luhn() {
        for c in ["4111 1111 1111 1111", "4111-1111-1111-1111", "4111111111111111", "5555 5555 5555 4444", "3782 822463 10005", "6011111111111117", "3530111333300000"] {
            assert_eq!(kinds(&format!("paid with {c}.")), vec![(Kind::Card, c)], "{c}");
        }
        // Within a longer run of groups, the card is the run's part that is one.
        assert_eq!(kinds("ref 2024 4111 1111 1111 1111"), vec![(Kind::Card, "4111 1111 1111 1111")]);
        none(&[
            "4111 1111 1111 1112",       // Luhn fails
            "1234 5678 9012 3452",       // Luhn passes, no issuer starts with 1
            "1733270400000",             // a timestamp in milliseconds
            "4111111111111111111111",    // 22 digits: no card is that long
            "id4111111111111111",        // inside a word
            "4111111111111111.50",       // a number with decimals
            "4444 4444 4444 4444",       // one digit over and over
            "411111111111",              // 12 digits
        ]);
    }

    #[test]
    fn ibans_are_found_by_country_length_and_mod_97() {
        for i in ["DE89 3704 0044 0532 0130 00", "DE89370400440532013000", "GB82 WEST 1234 5698 7654 32", "NL91ABNA0417164300", "FR14 2004 1010 0505 0001 3M02 606"] {
            assert_eq!(kinds(&format!("to {i}, today")), vec![(Kind::Iban, i)], "{i}");
        }
        none(&[
            "DE89 3704 0044 0532 0130 01", // check digits wrong
            "DE89 3704 0044 0532 0130",    // too short for Germany
            "XX89 3704 0044 0532 0130 00", // no such country
            "de89370400440532013000",      // lower case
            "DE8937040044053201300012",    // longer than Germany's
            "DE89 37 04 0044 0532 0130 00", // spaces that aren't the printed form
        ]);
    }

    #[test]
    fn ssns_follow_the_ssas_rules() {
        for s in ["536-22-1847", "536 22 1847"] {
            assert_eq!(kinds(&format!("SSN: {s}")), vec![(Kind::Ssn, s)], "{s}");
        }
        none(&[
            "000-12-3456",     // area 000
            "666-12-3456",     // area 666
            "912-12-3456",     // area 9xx
            "536-00-1847",     // group 00
            "536-22-0000",     // serial 0000
            "078-05-1120",     // the Woolworth card's
            "123-45-6789",     // the usual example
            "536-22 1847",     // separators that differ
            "536221847",       // no separators
            "555-123-4567",    // a phone number
            "2026-12-03",      // a date
            "1-536-22-1847",   // within a longer run of groups
        ]);
    }

    #[test]
    fn national_ids_need_their_check_digits() {
        for id in ["12345678Z", "12345678-Z", "X1234567L", "Y7654321G", "RSSMRA85T10A562S", "111.444.777-35", "131052-308T", "811218-9876", "19811218-9876"] {
            assert_eq!(kinds(&format!("id {id} on file")), vec![(Kind::NationalId, id)], "{id}");
        }
        none(&[
            "12345678A",        // DNI letter wrong
            "X1234567A",        // NIE letter wrong
            "RSSMRA85T10A562T", // codice fiscale check letter wrong
            "111.444.777-36",   // CPF check digit wrong
            "111.111.111-11",   // CPF of one digit
            "11144477735",      // CPF without its dots
            "131052-308U",      // HETU check wrong
            "321352-308T",      // HETU date isn't one
            "811218-9875",      // personnummer Luhn fails
            "811318-9876",      // personnummer month 13
        ]);
    }

    #[test]
    fn emails_count_only_in_bulk_and_distinct() {
        assert_eq!(kinds("write to Ada.Lovelace+roll@example.co.uk."), vec![(Kind::Email, "Ada.Lovelace+roll@example.co.uk")]);
        none(&["a@b", "user@localhost", "@example.com", "x@example.c0m"]);
        let list = |n: usize| (0..n).map(|i| format!("person{i}@example.com")).collect::<Vec<_>>().join(", ");
        assert!(scan(&json!({ "text": list(BULK_EMAILS - 1) })).is_empty(), "under the bulk count");
        assert!(scan(&json!({ "text": "same@example.com ".repeat(50) })).is_empty(), "one address many times");
        assert_eq!(scan(&json!([list(10), { "more": list(BULK_EMAILS) }])).counts_json(), json!({ "email": BULK_EMAILS }));
    }

    #[test]
    fn a_value_is_scanned_as_text_and_masked_as_rolls_words() {
        let mut v = json!({
            "content": [{ "type": "text", "text": "card 4111 1111 1111 1111, iban DE89370400440532013000" }, { "type": "image", "data": "NDExMTExMTExMTExMTExMQ==" }],
            "structuredContent": { "ssn": "536-22-1847", "4111111111111111": "a key is a name", "data": [{ "type": "image", "data": "DE89370400440532013000" }] },
        });
        let found = scan(&v);
        assert_eq!((found.counts_json(), found.unscanned), (json!({ "card": 1, "iban": 2, "ssn": 1 }), 1), "a `data` key outside a content block is text");
        let before = v.clone();
        assert_eq!(mask(&mut v, &[]), found);
        assert_eq!(v, before, "nothing masked unless asked");
        mask(&mut v, &[Kind::Card, Kind::Iban]);
        assert_eq!(v["content"][0]["text"], "card [card ••••1111], iban [iban ••••]");
        assert_eq!(v["structuredContent"]["data"][0]["data"], "[iban ••••]");
        assert_eq!((&v["structuredContent"]["ssn"], &v["content"][1]["data"]), (&json!("536-22-1847"), &before["content"][1]["data"]));
        assert!(scan(&v).counts.keys().eq([&Kind::Ssn]));
    }
}
