//! DECIMAL: up to 65 digits, 30 of them after the point, exact.
//!
//! A magnitude of 256 bits, a sign and a scale. 65 digits need 216 bits, so an aligned sum never
//! overflows; products and quotients go through 512 bits.

use std::cmp::Ordering;
use std::fmt;

pub const MAX_PRECISION: u32 = 65;
pub const MAX_SCALE: u8 = 30;

type U256 = [u64; 4];
type U512 = [u64; 8];

/// 36 bytes, aligned to four of them: so a [`crate::Value`] has room for what a text needs beside it (there).
#[derive(Clone, Copy)]
#[repr(C, packed(4))]
pub struct Decimal {
    mag: U256,
    neg: bool,
    scale: u8,
}

/// A result past 65 digits before the point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Overflow;

fn is_zero(a: &[u64]) -> bool {
    a.iter().all(|&l| l == 0)
}

fn mul_small(a: &mut [u64], m: u64) -> u64 {
    let mut carry = 0u128;
    for l in a.iter_mut() {
        let v = *l as u128 * m as u128 + carry;
        *l = v as u64;
        carry = v >> 64;
    }
    carry as u64
}

fn add_small(a: &mut [u64], mut m: u64) {
    for l in a.iter_mut() {
        let (v, o) = l.overflowing_add(m);
        *l = v;
        if !o {
            return;
        }
        m = 1;
    }
}

/// Divides in place, returns the remainder.
fn div_small(a: &mut [u64], d: u64) -> u64 {
    let mut rem = 0u128;
    for l in a.iter_mut().rev() {
        let v = (rem << 64) | *l as u128;
        *l = (v / d as u128) as u64;
        rem = v % d as u128;
    }
    rem as u64
}

fn cmp_mag(a: &[u64], b: &[u64]) -> Ordering {
    a.iter().rev().cmp(b.iter().rev())
}

const fn pow10_u64(n: u32) -> u64 {
    10u64.pow(n)
}

/// Multiplies by `10^n`, false when it doesn't fit.
fn scale_up(a: &mut [u64], mut n: u32) -> bool {
    while n > 0 {
        let step = n.min(19);
        if mul_small(a, pow10_u64(step)) != 0 {
            return false;
        }
        n -= step;
    }
    true
}

/// Divides by `10^n`, rounding half away from zero (or toward zero).
fn scale_down(a: &mut [u64], n: u32, round: bool) {
    if n == 0 {
        return;
    }
    let mut left = n - 1;
    while left > 0 {
        let step = left.min(19);
        div_small(a, pow10_u64(step));
        left -= step;
    }
    let digit = div_small(a, 10);
    if round && digit >= 5 {
        add_small(a, 1);
    }
}

fn mul_wide(a: &U256, b: &U256) -> U512 {
    let mut out = [0u64; 8];
    for (i, &x) in a.iter().enumerate() {
        if x == 0 {
            continue;
        }
        let mut carry = 0u128;
        for (j, &y) in b.iter().enumerate() {
            let v = x as u128 * y as u128 + out[i + j] as u128 + carry;
            out[i + j] = v as u64;
            carry = v >> 64;
        }
        out[i + 4] = carry as u64;
    }
    out
}

/// `n / d` and `n % d` by shift and subtract, with short cuts for small divisors.
fn div_wide(n: &U512, d: &U256) -> (U512, U256) {
    if d[1..] == [0; 3] {
        let mut q = *n;
        let r = div_small(&mut q, d[0]);
        return (q, [r, 0, 0, 0]);
    }
    let bits = 512 - n.iter().rev().take_while(|&&l| l == 0).count() * 64;
    let mut q = [0u64; 8];
    let mut r = [0u64; 5];
    let d5 = [d[0], d[1], d[2], d[3], 0];
    for i in (0..bits).rev() {
        for k in (1..5).rev() {
            r[k] = r[k] << 1 | r[k - 1] >> 63;
        }
        r[0] = r[0] << 1 | (n[i / 64] >> (i % 64) & 1);
        if cmp_mag(&r, &d5) != Ordering::Less {
            let mut borrow = false;
            for k in 0..5 {
                let (v, b1) = r[k].overflowing_sub(d5[k]);
                let (v, b2) = v.overflowing_sub(borrow as u64);
                r[k] = v;
                borrow = b1 || b2;
            }
            q[i / 64] |= 1 << (i % 64);
        }
    }
    (q, [r[0], r[1], r[2], r[3]])
}

fn digits_of(a: &[u64]) -> u32 {
    let mut a: U512 = std::array::from_fn(|i| a.get(i).copied().unwrap_or(0));
    let mut n = 0;
    while !is_zero(&a[1..]) {
        div_small(&mut a, pow10_u64(19));
        n += 19;
    }
    n + if a[0] == 0 { 0 } else { a[0].ilog10() + 1 }
}

impl Decimal {
    pub const ZERO: Decimal = Decimal { mag: [0; 4], neg: false, scale: 0 };

    /// (A copy: it isn't aligned for a reference.)
    #[inline]
    fn mag(&self) -> U256 {
        self.mag
    }

    fn make(mag: U256, neg: bool, scale: u8) -> Decimal {
        Decimal { neg: neg && !is_zero(&mag), mag, scale }
    }

    /// `v / 10^scale`.
    pub fn from_i128(v: i128, scale: u8) -> Decimal {
        let m = v.unsigned_abs();
        Decimal::make([m as u64, (m >> 64) as u64, 0, 0], v < 0, scale)
    }

    pub fn scale(&self) -> u8 {
        self.scale
    }

    pub fn is_zero(&self) -> bool {
        is_zero(&self.mag())
    }

    pub fn is_negative(&self) -> bool {
        self.neg
    }

    pub fn abs(self) -> Decimal {
        Decimal { neg: false, ..self }
    }

    /// Digits it has before the point (0 for 0.5).
    pub fn int_digits(&self) -> u32 {
        digits_of(&self.mag()).saturating_sub(self.scale as u32)
    }

    /// The largest value of `DECIMAL(precision, scale)`.
    pub fn max(precision: u32, scale: u8) -> Decimal {
        let mut mag = [1, 0, 0, 0];
        scale_up(&mut mag, precision.min(MAX_PRECISION));
        for l in mag.iter_mut() {
            let (v, borrow) = l.overflowing_sub(1);
            *l = v;
            if !borrow {
                break;
            }
        }
        Decimal { mag, neg: false, scale }
    }

    /// Whether it fits `DECIMAL(precision, scale)` at its own scale.
    pub fn fits(&self, precision: u32, scale: u8) -> bool {
        self.int_digits() <= precision.saturating_sub(scale as u32)
    }

    /// With zeros up to `scale` digits after the point, if they fit.
    pub fn padded(self, scale: u8) -> Decimal {
        if self.scale < scale { self.rescale(scale, true).unwrap_or(self) } else { self }
    }

    /// Rounded half away from zero to `scale` digits after the point. Padding that doesn't fit
    /// 65 digits is an overflow.
    pub fn round(&self, scale: u8) -> Result<Decimal, Overflow> {
        self.rescale(scale, true)
    }

    pub fn truncate(&self, scale: u8) -> Result<Decimal, Overflow> {
        self.rescale(scale, false)
    }

    fn rescale(&self, scale: u8, round: bool) -> Result<Decimal, Overflow> {
        let mut mag = self.mag();
        if scale >= self.scale {
            if !scale_up(&mut mag, (scale - self.scale) as u32) {
                return Err(Overflow);
            }
        } else {
            scale_down(&mut mag, (self.scale - scale) as u32, round);
        }
        Ok(Decimal::make(mag, self.neg, scale))
    }

    /// Rounds to `10^n` (ROUND's negative argument): the result has no digits after the point.
    pub fn round_tens(&self, n: u32, round: bool) -> Result<Decimal, Overflow> {
        let mut mag = self.mag();
        let down = self.scale as u32 + n;
        if down > 90 {
            return Ok(Decimal::ZERO);
        }
        scale_down(&mut mag, down, round);
        if !scale_up(&mut mag, n) || digits_of(&mag) > MAX_PRECISION {
            return Err(Overflow);
        }
        Ok(Decimal::make(mag, self.neg, 0))
    }

    pub fn floor(&self) -> Decimal {
        self.whole(self.neg)
    }

    pub fn ceil(&self) -> Decimal {
        self.whole(!self.neg)
    }

    fn whole(&self, away: bool) -> Decimal {
        let t = self.rescale(0, false).unwrap_or(Decimal::ZERO);
        if !away || t.cmp(self) == Ordering::Equal {
            return t;
        }
        let mut mag = t.mag();
        add_small(&mut mag, 1);
        Decimal::make(mag, self.neg, 0)
    }

    pub fn add(&self, o: &Decimal) -> Result<Decimal, Overflow> {
        let scale = self.scale.max(o.scale);
        let (a, b) = (self.rescale(scale, false)?, o.rescale(scale, false)?);
        let mut mag = a.mag();
        
        let neg = if a.neg == b.neg {
            let mut carry = false;
            for (l, r) in mag.iter_mut().zip(b.mag()) {
                let (v, c1) = l.overflowing_add(r);
                let (v, c2) = v.overflowing_add(carry as u64);
                *l = v;
                carry = c1 || c2;
            }
            a.neg
        } else {
            let (big, small, sign) = if cmp_mag(&a.mag(), &b.mag()) == Ordering::Less { (b.mag(), a.mag(), b.neg) } else { (a.mag(), b.mag(), a.neg) };
            mag = big;
            let mut borrow = false;
            for (l, r) in mag.iter_mut().zip(small) {
                let (v, b1) = l.overflowing_sub(r);
                let (v, b2) = v.overflowing_sub(borrow as u64);
                *l = v;
                borrow = b1 || b2;
            }
            sign
        };
        let d = Decimal::make(mag, neg, scale);
        if d.int_digits() > MAX_PRECISION { Err(Overflow) } else { Ok(d) }
    }

    pub fn sub(&self, o: &Decimal) -> Result<Decimal, Overflow> {
        self.add(&-*o)
    }

    /// The exact product, rounded to 30 digits after the point.
    pub fn mul(&self, o: &Decimal) -> Result<Decimal, Overflow> {
        let mag = mul_wide(&self.mag(), &o.mag());
        Decimal::narrow(mag, self.neg != o.neg, self.scale as u32 + o.scale as u32, MAX_SCALE as u32, true)
    }

    /// The quotient cut to `scale` digits after the point; `None` when dividing by zero.
    pub fn div(&self, o: &Decimal, scale: u8) -> Option<Result<Decimal, Overflow>> {
        if o.is_zero() {
            return None;
        }
        // self/10^s1 / (o/10^s2) at `scale`: self * 10^(scale + s2 - s1) / o
        let mut n = widen(&self.mag());
        let mut d = o.mag();
        let up = scale as i32 + o.scale as i32 - self.scale as i32;
        let ok = if up >= 0 { scale_up(&mut n, up as u32) } else { scale_up(&mut d, -up as u32) };
        if !ok {
            return Some(Err(Overflow));
        }
        let (q, _) = div_wide(&n, &d);
        Some(Decimal::narrow(q, self.neg != o.neg, scale as u32, scale as u32, false))
    }

    /// The remainder, with the dividend's sign; `None` when dividing by zero.
    pub fn rem(&self, o: &Decimal) -> Option<Result<Decimal, Overflow>> {
        if o.is_zero() {
            return None;
        }
        let scale = self.scale.max(o.scale);
        let (a, b) = match (self.rescale(scale, false), o.rescale(scale, false)) {
            (Ok(a), Ok(b)) => (a, b),
            _ => return Some(Err(Overflow)),
        };
        let (_, r) = div_wide(&widen(&a.mag()), &b.mag());
        Some(Ok(Decimal::make(r, self.neg, scale)))
    }

    fn narrow(mut mag: U512, neg: bool, mut scale: u32, max_scale: u32, round: bool) -> Result<Decimal, Overflow> {
        if scale > max_scale {
            scale_down(&mut mag, scale - max_scale, round);
            scale = max_scale;
        }
        if digits_of(&mag).saturating_sub(scale) > MAX_PRECISION || !is_zero(&mag[4..]) {
            return Err(Overflow);
        }
        Ok(Decimal::make([mag[0], mag[1], mag[2], mag[3]], neg, scale as u8))
    }

    /// Rounded half away from zero.
    pub fn to_i128(&self) -> Option<i128> {
        let r = self.rescale(0, true).ok()?;
        if r.mag()[2] != 0 || r.mag()[3] != 0 || r.mag()[1] >> 63 != 0 {
            return None;
        }
        let m = (r.mag()[1] as i128) << 64 | r.mag()[0] as i128;
        Some(if r.neg { -m } else { m })
    }

    /// The value times `10^scale`, for a decimal that has no more digits after the point than that.
    pub fn to_scaled(&self, scale: u8) -> Option<i128> {
        let r = self.rescale(scale, true).ok()?;
        Decimal { scale: 0, ..r }.to_i128()
    }

    pub fn to_f64(&self) -> f64 {
        // Both exact as doubles, so that one division rounds once.
        if self.mag()[1..] == [0; 3] && self.mag()[0] < 1 << 53 && self.scale <= 22 {
            let v = self.mag()[0] as f64 / 10f64.powi(self.scale as i32);
            return if self.neg { -v } else { v };
        }
        self.to_string().parse().unwrap_or(0.0)
    }

    /// The nearest decimal to `v`'s shortest text; `None` when it isn't finite or is too large.
    pub fn from_f64(v: f64) -> Option<Decimal> {
        if !v.is_finite() || v.abs() >= 1e65 {
            return None;
        }
        let text = crate::value::shortest(v);
        Decimal::parse(text.as_bytes()).map(|(d, _)| d)
    }

    /// Reads `[+-]digits[.digits][e[+-]digits]` from the start of `s`: the value and the bytes it
    /// took. `None` when no digit is there, or when it's past 65 digits before the point (which
    /// [`Decimal::parse_clamped`] tells apart).
    pub fn parse(s: &[u8]) -> Option<(Decimal, usize)> {
        match Decimal::parse_clamped(s) {
            Some((d, n, false)) => Some((d, n)),
            _ => None,
        }
    }

    /// [`Decimal::parse`], with the largest decimal and `true` for what is too large.
    pub fn parse_clamped(s: &[u8]) -> Option<(Decimal, usize, bool)> {
        let mut i = 0;
        let neg = match s.first() {
            Some(b'-') => { i = 1; true }
            Some(b'+') => { i = 1; false }
            _ => false,
        };
        let start = i;
        while i < s.len() && s[i].is_ascii_digit() {
            i += 1;
        }
        let whole = &s[start..i];
        let mut frac: &[u8] = &[];
        if i < s.len() && s[i] == b'.' {
            let from = i + 1;
            let mut j = from;
            while j < s.len() && s[j].is_ascii_digit() {
                j += 1;
            }
            frac = &s[from..j];
            if !whole.is_empty() || !frac.is_empty() {
                i = j;
            }
        }
        if whole.is_empty() && frac.is_empty() {
            return None;
        }
        let mut exp = 0i64;
        if i < s.len() && (s[i] | 32) == b'e' {
            let mut j = i + 1;
            let eneg = j < s.len() && s[j] == b'-';
            if j < s.len() && (s[j] == b'-' || s[j] == b'+') {
                j += 1;
            }
            let from = j;
            while j < s.len() && s[j].is_ascii_digit() {
                exp = (exp * 10 + (s[j] - b'0') as i64).min(1_000_000);
                j += 1;
            }
            if j > from {
                i = j;
                if eneg {
                    exp = -exp;
                }
            } else {
                exp = 0;
            }
        }
        // The point's place among the digits, then the digits up to 30 after it.
        let digits = whole.iter().chain(frac).copied().skip_while(|&c| c == b'0');
        let total = whole.len() + frac.len();
        let zeros = whole.iter().chain(frac).take_while(|&&c| c == b'0').count();
        let point = whole.len() as i64 + exp - zeros as i64;
        let count = (total - zeros) as i64;
        if count == 0 {
            let scale = (frac.len() as i64 - exp).clamp(0, MAX_SCALE as i64) as u8;
            return Some((Decimal { scale, ..Decimal::ZERO }, i, false));
        }
        if point > MAX_PRECISION as i64 {
            return Some((Decimal { neg, ..Decimal::max(MAX_PRECISION, 0) }, i, true));
        }
        let scale = (count - point).clamp(0, MAX_SCALE as i64);
        // Digits kept: up to `scale` after the point, plus one to round by.
        let keep = point + scale;
        let mut mag = [0u64; 4];
        let mut taken = 0i64;
        let mut up = false;
        for c in digits {
            if taken >= keep {
                up = taken == keep && keep >= 0 && c >= b'5';
                break;
            }
            mul_small(&mut mag, 10);
            add_small(&mut mag, (c - b'0') as u64);
            taken += 1;
        }
        if keep > taken {
            scale_up(&mut mag, (keep - taken) as u32);
        }
        if up {
            add_small(&mut mag, 1);
        }
        Some((Decimal::make(mag, neg, scale as u8), i, false))
    }

    /// Digits before the point, `intg` of them and `scale` after it, as an order-preserving key:
    /// a sign byte, then the magnitude big-endian (inverted when negative).
    pub fn key(&self, precision: u32, out: &mut Vec<u8>) {
        let n = key_bytes(precision);
        let mut be = [0u8; 32];
        for (i, l) in self.mag().iter().rev().enumerate() {
            be[i * 8..i * 8 + 8].copy_from_slice(&l.to_be_bytes());
        }
        out.push(if self.neg { 0 } else { 1 });
        let flip = if self.neg { 0xff } else { 0 };
        out.extend(be[32 - n..].iter().map(|b| b ^ flip));
    }

    pub fn from_key(b: &[u8], precision: u32, scale: u8) -> Option<(Decimal, usize)> {
        let n = key_bytes(precision);
        let body = b.get(1..1 + n)?;
        let neg = b[0] == 0;
        let mut be = [0u8; 32];
        for (d, s) in be[32 - n..].iter_mut().zip(body) {
            *d = s ^ if neg { 0xff } else { 0 };
        }
        let mag = std::array::from_fn(|i| u64::from_be_bytes(be[24 - i * 8..32 - i * 8].try_into().unwrap()));
        Some((Decimal::make(mag, neg, scale), 1 + n))
    }
}

/// Bytes the magnitude of `precision` digits takes.
fn key_bytes(precision: u32) -> usize {
    // log2(10) / 8 = 0.41525…
    (precision as usize * 41_525 / 100_000 + 1).min(32)
}

fn widen(a: &U256) -> U512 {
    [a[0], a[1], a[2], a[3], 0, 0, 0, 0]
}

impl Ord for Decimal {
    fn cmp(&self, o: &Decimal) -> Ordering {
        if self.neg != o.neg {
            return if self.neg { Ordering::Less } else { Ordering::Greater };
        }
        let c = if self.scale == o.scale {
            cmp_mag(&self.mag(), &o.mag())
        } else {
            let scale = self.scale.max(o.scale);
            let (mut a, mut b) = (widen(&self.mag()), widen(&o.mag()));
            scale_up(&mut a, (scale - self.scale) as u32);
            scale_up(&mut b, (scale - o.scale) as u32);
            cmp_mag(&a, &b)
        };
        if self.neg { c.reverse() } else { c }
    }
}

impl std::ops::Neg for Decimal {
    type Output = Decimal;
    fn neg(self) -> Decimal {
        Decimal::make(self.mag(), !self.neg, self.scale)
    }
}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, o: &Decimal) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

/// By number: 1.0 = 1.00.
impl PartialEq for Decimal {
    fn eq(&self, o: &Decimal) -> bool {
        self.cmp(o) == Ordering::Equal
    }
}

impl Eq for Decimal {}

impl From<i64> for Decimal {
    fn from(v: i64) -> Decimal {
        Decimal::from_i128(v as i128, 0)
    }
}

impl From<u64> for Decimal {
    fn from(v: u64) -> Decimal {
        Decimal::from_i128(v as i128, 0)
    }
}

impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut buf = [b'0'; 80];
        let mut at = buf.len();
        let mut mag = self.mag();
        while !is_zero(&mag) {
            let mut chunk = div_small(&mut mag, pow10_u64(19));
            let last = is_zero(&mag);
            for _ in 0..19 {
                if last && chunk == 0 {
                    break;
                }
                at -= 1;
                buf[at] = b'0' + (chunk % 10) as u8;
                chunk /= 10;
            }
        }
        let scale = self.scale as usize;
        at = at.min(buf.len() - scale - 1);
        let text = std::str::from_utf8(&buf[at..]).unwrap_or("0");
        let (whole, frac) = text.split_at(text.len() - scale);
        if self.neg {
            f.write_str("-")?;
        }
        f.write_str(whole)?;
        if scale > 0 {
            write!(f, ".{frac}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        Decimal::parse(s.as_bytes()).unwrap().0
    }

    #[test]
    fn text_goes_in_and_out() {
        for s in ["0", "0.00", "1", "-1.50", "0.000000000000000000000000000001", "99999999999999999999999999999999999.999999999999999999999999999999"] {
            assert_eq!(d(s).to_string(), s);
        }
        assert_eq!(d("1.5e3").to_string(), "1500");
        assert_eq!(d("15e-3").to_string(), "0.015");
        assert_eq!(d("-0").to_string(), "0");
        assert_eq!(d(".5").to_string(), "0.5");
        assert!(Decimal::parse(b"abc").is_none());
        assert!(Decimal::parse_clamped(b"1e70").unwrap().2);
        assert_eq!(Decimal::parse(b"12ab").unwrap().1, 2);
    }

    #[test]
    fn arithmetic_is_exact() {
        assert_eq!(d("0.1").add(&d("0.2")).unwrap().to_string(), "0.3");
        assert_eq!(d("1").sub(&d("1.01")).unwrap().to_string(), "-0.01");
        assert_eq!(d("1.5").mul(&d("-1.5")).unwrap().to_string(), "-2.25");
        assert_eq!(d("10").div(&d("3"), 4).unwrap().unwrap().to_string(), "3.3333");
        assert_eq!(d("-7.5").rem(&d("2")).unwrap().unwrap().to_string(), "-1.5");
        let big = Decimal::max(65, 0);
        assert_eq!(big.to_string(), "9".repeat(65));
        assert_eq!(big.mul(&big), Err(Overflow));
        assert_eq!(big.div(&d("99999999999999999999999"), 4).unwrap().unwrap().to_string().len(), 48);
        assert_eq!(d("2.5").round(0).unwrap().to_string(), "3");
        assert_eq!(d("-2.5").round(0).unwrap().to_string(), "-3");
        assert_eq!(d("1250").round_tens(2, true).unwrap().to_string(), "1300");
        assert_eq!(d("-1.1").floor().to_string(), "-2");
        assert_eq!(d("-1.1").ceil().to_string(), "-1");
        for s in ["-0.1", "123456.789", "9007199254740991", "9007199254740993", "0.3333333333333333333333333"] {
            assert_eq!(d(s).to_f64(), s.parse::<f64>().unwrap());
        }
    }

    #[test]
    fn keys_sort_as_numbers() {
        let mut v: Vec<Decimal> = ["-99.99", "-1.00", "-0.01", "0.00", "0.01", "1.00", "99.99"].iter().map(|s| d(s)).collect();
        let keys: Vec<Vec<u8>> = v.iter().map(|x| { let mut k = vec![]; x.key(4, &mut k); k }).collect();
        assert!(keys.windows(2).all(|w| w[0] < w[1]));
        for (k, x) in keys.iter().zip(v.drain(..)) {
            assert_eq!(Decimal::from_key(k, 4, 2).unwrap().0, x);
        }
        assert_eq!(Decimal::max(65, 0).to_string(), { let mut k = vec![]; Decimal::max(65, 0).key(65, &mut k); Decimal::from_key(&k, 65, 0).unwrap().0.to_string() });
    }
}
