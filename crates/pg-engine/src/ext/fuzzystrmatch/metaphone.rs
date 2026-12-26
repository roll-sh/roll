//! Metaphone (Lawrence Philips' algorithm), for fuzzystrmatch's `metaphone(text, int)`: from Apache
//! Commons Codec 1.15's `Metaphone` (Apache-2.0, https://commons.apache.org/codec), by way of roll
//! search's port of it (crates/search-analysis/src/phonetic/metaphone.rs on main), over bytes.
//!
//! PostgreSQL 18.6 answers otherwise in many cases (GH is an F, or silent after B, D or H; CH, TCH,
//! SCHW, GN, DG, a B after an M, the beginnings). Those rules are written from the server's answers
//! alone (1.5 million words, real and random, compared), not from its source: fuzzystrmatch.c's
//! metaphone comes from a Perl module under Perl's licence, so don't port from it here.

use crate::Result;
use crate::error::{Error, code};
use crate::sql::func::{FnCtx, text_arg};
use crate::types::Value;

/// The longest word and the longest code, in bytes.
const MAX: usize = 255;

pub(super) fn metaphone(a: &[Value], _: &FnCtx) -> Result<Value> {
    let word = text_arg(&a[0]);
    if word.is_empty() {
        return Ok(Value::text(String::new()));
    }
    if word.len() > MAX {
        return Err(Error::new(code::INVALID_PARAMETER_VALUE, format!("argument exceeds the maximum length of {MAX} bytes")));
    }
    let max = a[1].as_i64().unwrap_or(0);
    if max > MAX as i64 {
        return Err(Error::new(code::INVALID_PARAMETER_VALUE, format!("output exceeds the maximum length of {MAX} bytes")));
    }
    if max <= 0 {
        return Err(Error::new(code::ZERO_LENGTH_CHARACTER_STRING, "output cannot be empty string"));
    }
    Ok(Value::text(metaphone_code(word.as_bytes(), max as usize)))
}

/// The code of `word`, at most `max` letters.
fn metaphone_code(word: &[u8], max: usize) -> String {
    // What comes before the first letter doesn't count.
    let Some(start) = word.iter().position(|c| c.is_ascii_alphabetic()) else {
        return String::new();
    };
    let w = word[start..].to_ascii_uppercase();
    let at = |i: usize| w.get(i).copied().unwrap_or(0);
    let vowel = |c: u8| matches!(c, b'A' | b'E' | b'I' | b'O' | b'U');
    let front = |c: u8| matches!(c, b'E' | b'I' | b'Y');
    let region = |i: usize, t: &[u8]| w[i..].starts_with(t);
    let before = |i: usize, back: usize, of: &[u8]| i >= back && of.contains(&w[i - back]);
    let mut code = String::new();
    // The beginnings that are written otherwise than they sound: their code, and their length.
    let mut n = match (w[0], at(1)) {
        (b'K' | b'G' | b'P', b'N') | (b'A', b'E') | (b'W', b'R' | b'H') => {
            code.push(w[1].into());
            2
        }
        (b'X', _) => {
            code.push('S');
            1
        }
        (c, _) if vowel(c) => {
            code.push(c.into());
            1
        }
        _ => 0,
    };
    while code.len() < max && n < w.len() {
        let c = w[n];
        let prev = if n > 0 { w[n - 1] } else { 0 };
        let next = at(n + 1);
        if c != b'C' && prev == c {
            n += 1;
            continue;
        }
        match c {
            b'B' if prev != b'M' => code.push('B'),
            b'C' => {
                if region(n, b"CIA") {
                    code.push('X');
                } else if prev == b'S' && front(next) {
                } else if front(next) {
                    code.push('S');
                } else if prev == b'S' && next == b'H' {
                    code.push('K');
                } else if next == b'H' {
                    code.push(if at(n + 2) == b'R' { 'K' } else { 'X' });
                } else {
                    code.push('K');
                }
            }
            b'D' => {
                if next == b'G' && front(at(n + 2)) {
                    code.push('J');
                    n += 1;
                } else {
                    code.push('T');
                }
            }
            b'G' => {
                if next == b'H' {
                    if !(before(n, 3, b"BDH") || before(n, 4, b"H")) {
                        code.push('F');
                    }
                } else if next == b'N' && (!at(n + 2).is_ascii_alphabetic() || region(n, b"GNED")) {
                } else {
                    code.push(if front(next) && prev != b'G' { 'J' } else { 'K' });
                }
            }
            b'H' if vowel(next) && !matches!(prev, b'C' | b'S' | b'P' | b'T' | b'G') => code.push('H'),
            b'F' | b'J' | b'L' | b'M' | b'N' | b'R' => code.push(c.into()),
            b'K' if prev != b'C' => code.push('K'),
            b'P' => code.push(if next == b'H' { 'F' } else { 'P' }),
            b'Q' => code.push('K'),
            b'S' => {
                if region(n, b"SCHW") {
                    code.push('X');
                    n += 2;
                } else if region(n, b"SH") || region(n, b"SIO") || region(n, b"SIA") {
                    code.push('X');
                } else {
                    code.push('S');
                }
            }
            b'T' => {
                if region(n, b"TIA") || region(n, b"TIO") {
                    code.push('X');
                } else if next == b'H' {
                    code.push('0');
                } else {
                    code.push('T');
                }
            }
            b'V' => code.push('F'),
            b'W' | b'Y' if vowel(next) => code.push(c.into()),
            b'X' => code.push_str("KS"),
            b'Z' => code.push('S'),
            _ => {}
        }
        n += 1;
    }
    code.truncate(max);
    code
}
