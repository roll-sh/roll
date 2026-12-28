//! Dates and times: MySQL's calendar with its zero dates, and the text forms it reads.
//!
//! The calendar is proleptic Gregorian; day numbers count from year 0 as `TO_DAYS` does.

use std::fmt;

pub const MICROS: i64 = 1_000_000;
/// 838:59:59, TIME's end on both sides.
pub const MAX_TIME: i64 = (838 * 3600 + 59 * 60 + 59) * MICROS;

/// A date and a time of day. Year, month and day may be zero. A DATE's time is zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub micros: u32,
}

/// A TIME: microseconds, within [`MAX_TIME`] on both sides.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Time(pub i64);

pub fn is_leap(year: u32) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

pub fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        2 => 28 + is_leap(year) as u32,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// `TO_DAYS`: 0000-01-01 is day 1, and year 0 has no 29 February, as the server's answers show.
pub fn day_number(year: u32, month: u32, day: u32) -> i64 {
    if year == 0 && month == 0 {
        return 0;
    }
    let y = year as i64 - (month <= 2) as i64;
    let before = 365 * year as i64 + 31 * (month as i64 - 1) + day as i64;
    // Months before this one that are shorter than 31 days, from March on.
    let short = if month > 2 { (month as i64 * 4 + 23) / 10 } else { 0 };
    let leaps = if y < 0 { 0 } else { y / 4 - (y / 100 + 1) * 3 / 4 };
    before - short + leaps
}

/// The date of a day number; `None` outside years 0 to 9999.
pub fn date_of_day(n: i64) -> Option<DateTime> {
    if !(366..=3_652_424).contains(&n) {
        return None;
    }
    let mut year = (n * 100 / 36_525) as u32;
    while day_number(year + 1, 1, 1) <= n {
        year += 1;
    }
    while day_number(year, 1, 1) > n {
        year -= 1;
    }
    let mut left = (n - day_number(year, 1, 1)) as u32;
    let mut month = 1;
    while left >= days_in_month(year, month) {
        left -= days_in_month(year, month);
        month += 1;
    }
    Some(DateTime::date(year as u16, month as u8, left as u8 + 1))
}

impl DateTime {
    pub const ZERO: DateTime = DateTime { year: 0, month: 0, day: 0, hour: 0, minute: 0, second: 0, micros: 0 };

    pub fn date(year: u16, month: u8, day: u8) -> DateTime {
        DateTime { year, month, day, ..DateTime::ZERO }
    }

    pub fn is_zero(&self) -> bool {
        *self == DateTime::ZERO
    }

    pub fn is_zero_date(&self) -> bool {
        self.year == 0 && self.month == 0 && self.day == 0
    }

    /// The month or the day is zero.
    pub fn has_zero_part(&self) -> bool {
        self.month == 0 || self.day == 0
    }

    pub fn date_part(&self) -> DateTime {
        DateTime::date(self.year, self.month, self.day)
    }

    /// Microseconds since midnight.
    pub fn time_part(&self) -> i64 {
        (self.hour as i64 * 3600 + self.minute as i64 * 60 + self.second as i64) * MICROS + self.micros as i64
    }

    pub fn day_number(&self) -> i64 {
        day_number(self.year as u32, self.month as u32, self.day as u32)
    }

    /// Microseconds from day 0, for arithmetic.
    pub fn linear(&self) -> i64 {
        self.day_number() * 86_400 * MICROS + self.time_part()
    }

    /// `None` outside years 0 to 9999.
    pub fn from_linear(v: i64) -> Option<DateTime> {
        let day = v.div_euclid(86_400 * MICROS);
        let t = v.rem_euclid(86_400 * MICROS);
        Some(date_of_day(day)?.with_time(t))
    }

    /// The same date with a time of day in microseconds, which must be under a day.
    pub fn with_time(self, t: i64) -> DateTime {
        let s = t / MICROS;
        DateTime {
            hour: (s / 3600) as u8,
            minute: (s / 60 % 60) as u8,
            second: (s % 60) as u8,
            micros: (t % MICROS) as u32,
            ..self
        }
    }

    /// The day exists, or parts are zero (which `sql_mode` judges elsewhere).
    pub fn is_real(&self) -> bool {
        self.month <= 12 && self.day as u32 <= if self.month == 0 { 31 } else { days_in_month(self.year as u32, self.month as u32) }
    }

    /// Rounded (or cut) to `fsp` digits; `None` when rounding passes year 9999.
    pub fn round(self, fsp: u8, truncate: bool) -> Option<DateTime> {
        let unit = 10u32.pow(6 - fsp.min(6) as u32);
        let cut = self.micros - self.micros % unit;
        if truncate || (self.micros % unit) * 2 < unit || unit == 1 {
            return Some(DateTime { micros: cut, ..self });
        }
        if cut + unit < MICROS as u32 {
            return Some(DateTime { micros: cut + unit, ..self });
        }
        let base = DateTime { micros: 0, ..self };
        if self.has_zero_part() {
            return None;
        }
        DateTime::from_linear(base.linear() + MICROS)
    }

    /// YYYYMMDDhhmmss.
    pub fn number(&self) -> u64 {
        self.date_number() * 1_000_000 + self.hour as u64 * 10_000 + self.minute as u64 * 100 + self.second as u64
    }

    /// YYYYMMDD.
    pub fn date_number(&self) -> u64 {
        self.year as u64 * 10_000 + self.month as u64 * 100 + self.day as u64
    }

    /// 0 for Monday to 6 for Sunday.
    pub fn weekday(&self) -> u32 {
        ((self.day_number() + 5) % 7) as u32
    }

    pub fn day_of_year(&self) -> u32 {
        (self.day_number() - day_number(self.year as u32, 1, 1) + 1) as u32
    }

    /// `WEEK(date, mode)` and the year that week belongs to (`YEARWEEK`).
    pub fn week(&self, mode: u8) -> (u32, u32) {
        let mode = mode & 7;
        let monday_first = mode & 1 != 0;
        // Bit 2 as the manual's table has it: modes with "1-53" number the last week of the year before.
        let range_1_53 = mode & 2 != 0;
        // Week 1 has four or more days of this year in modes 1, 3, 4, 6; else it has the first day of the week.
        let four_days = matches!(mode, 1 | 3 | 4 | 6);
        let mut year = self.year as u32;
        let day = self.day_number();
        let first_weekday = |y: u32| {
            let n = day_number(y, 1, 1);
            if monday_first { (n + 5) % 7 } else { (n + 6) % 7 }
        };
        // Day number of the first day of week 1 of `y`.
        let start = |y: u32| {
            let wd = first_weekday(y);
            let jan1 = day_number(y, 1, 1);
            let goes_back = if four_days { wd <= 3 } else { wd == 0 };
            if goes_back { jan1 - wd } else { jan1 + 7 - wd }
        };
        if day < start(year) {
            if !range_1_53 {
                return (0, year);
            }
            if year == 0 {
                return (0, 0);
            }
            year -= 1;
        } else if range_1_53 && day >= start(year + 1) {
            return (1, year + 1);
        }
        (((day - start(year)) / 7 + 1) as u32, year)
    }

    pub fn text(&self, fsp: u8) -> String {
        let mut s = self.date_text();
        s.push_str(&format!(" {:02}:{:02}:{:02}", self.hour, self.minute, self.second));
        push_fraction(&mut s, self.micros, fsp);
        s
    }

    pub fn date_text(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

fn push_fraction(s: &mut String, micros: u32, fsp: u8) {
    if fsp > 0 {
        let digits = format!("{micros:06}");
        s.push('.');
        s.push_str(&digits[..fsp.min(6) as usize]);
    }
}

impl Time {
    /// Hours past a million are a million: past the end all the same.
    pub fn new(neg: bool, hours: u32, minutes: u32, seconds: u32, micros: u32) -> Time {
        let t = (hours.min(1_000_000) as i64 * 3600 + minutes as i64 * 60 + seconds as i64) * MICROS + micros as i64;
        Time(if neg { -t } else { t })
    }

    /// (negative, hours, minutes, seconds, microseconds)
    pub fn parts(&self) -> (bool, u32, u32, u32, u32) {
        let a = self.0.unsigned_abs();
        let s = a / MICROS as u64;
        (self.0 < 0, (s / 3600) as u32, (s / 60 % 60) as u32, (s % 60) as u32, (a % MICROS as u64) as u32)
    }

    pub fn round(self, fsp: u8, truncate: bool) -> Time {
        let unit = 10i64.pow(6 - fsp.min(6) as u32);
        let a = self.0.abs();
        let r = if truncate { a - a % unit } else { (a + unit / 2) / unit * unit };
        Time(if self.0 < 0 { -r } else { r })
    }

    /// [-]hhmmss.
    pub fn number(&self) -> i64 {
        let (neg, h, m, s, _) = self.parts();
        let v = h as i64 * 10_000 + m as i64 * 100 + s as i64;
        if neg { -v } else { v }
    }

    pub fn text(&self, fsp: u8) -> String {
        let (neg, h, m, s, us) = self.parts();
        let mut t = format!("{}{h:02}:{m:02}:{s:02}", if neg { "-" } else { "" });
        push_fraction(&mut t, us, fsp);
        t
    }
}

impl fmt::Display for DateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text(6))
    }
}

/// What reading a text gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Parsed<T> {
    pub value: T,
    /// Something after the value was ignored.
    pub truncated: bool,
    /// Digits of fraction it was written with, up to 6.
    pub fsp: u8,
    /// The text had a time part.
    pub has_time: bool,
    /// Seconds east of UTC, when the text named an offset.
    pub offset: Option<i32>,
    /// The first delimiter that isn't the standard one: where it is, what it is, what it should be.
    pub odd: Option<(usize, char, char)>,
}

fn two_digit_year(y: u32) -> u32 {
    if y < 70 { y + 2000 } else if y < 100 { y + 1900 } else { y }
}

fn space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// Digits of a fraction as microseconds: (micros, digits read, whether it rounds up a microsecond).
fn fraction(s: &[u8]) -> (u32, usize, bool) {
    let n = s.iter().take_while(|b| b.is_ascii_digit()).count();
    let v = s[..n].iter().map(|d| (d - b'0') as u32).chain(std::iter::repeat(0)).take(6).fold(0, |v, d| v * 10 + d);
    (v, n, n > 6 && s[6] >= b'5')
}

/// Reads a DATE or DATETIME: `YYYY-MM-DD hh:mm:ss.ffffff` with any punctuation between the parts,
/// `YYYYMMDDhhmmss` and `YYMMDD…`, two-digit years, an offset `+hh:mm` at the end. `None` when it
/// isn't one, or a part is out of range.
pub fn parse_datetime(s: &[u8]) -> Option<Parsed<DateTime>> {
    let mut i = s.iter().take_while(|b| space(**b)).count();
    // Without marks between its parts it is digits, and a `T`, up to the end or a point. Anything else behind them,
    // a space too, makes it no date. How many they are says how long the year is.
    let run = s[i..].iter().take_while(|b| b.is_ascii_digit() || **b == b'T').count();
    let solid = matches!(s.get(i + run), None | Some(b'.'));
    let s = &s[..s.len() - s[i..].iter().rev().take_while(|b| space(**b)).count()];
    if !s.get(i)?.is_ascii_digit() {
        return None;
    }
    let mut p = [0u32; 6];
    let mut parts = 0;
    let mut odd = None;
    let four = !solid && run >= 3 || solid && (run == 4 || run == 8 || run >= 14);
    if solid {
        // Fixed widths: the year's 2 or 4 digits, then pairs, with points between them or not.
        for (k, slot) in p.iter_mut().enumerate() {
            if k == 3 && s.get(i) == Some(&b'T') && s.get(i + 1).is_some_and(|b| b.is_ascii_digit()) {
                i += 1;
            }
            if k > 0 && s.get(i) == Some(&b'.') {
                if k != 3 {
                    odd.get_or_insert((i, '.', if k < 3 { '-' } else { ':' }));
                }
                i += s[i..].iter().take_while(|b| **b == b'.').count();
            }
            let w = if k == 0 && four { 4 } else { 2 };
            let n = s[i..].iter().take(w).take_while(|b| b.is_ascii_digit()).count();
            if n == 0 {
                break;
            }
            *slot = s[i..i + n].iter().fold(0, |v, b| v * 10 + (b - b'0') as u32);
            i += n;
            parts += 1;
        }
    } else {
        while parts < 3 {
            let n = s[i..].iter().take(if parts == 0 { 4 } else { 2 }).take_while(|b| b.is_ascii_digit()).count();
            if n == 0 {
                break;
            }
            p[parts] = s[i..i + n].iter().fold(0, |v, b| v * 10 + (b - b'0') as u32);
            i += n;
            parts += 1;
            if parts < 3 {
                let d = s[i..].iter().take_while(|b| b.is_ascii_punctuation()).count();
                if d == 0 {
                    break;
                }
                if s[i] != b'-' {
                    odd.get_or_insert((i, s[i] as char, '-'));
                }
                i += d;
            }
        }
        if parts == 3 && i < s.len() && (s[i] == b'T' || space(s[i]) || s[i].is_ascii_punctuation()) {
            return parse_time_of_day(s, i, p, four, odd);
        }
    }
    if parts < 3 {
        return None;
    }
    finish_datetime(s, i, p, four, parts > 3, odd)
}

fn parse_time_of_day(s: &[u8], at: usize, mut p: [u32; 6], four: bool, mut odd: Option<(usize, char, char)>) -> Option<Parsed<DateTime>> {
    let mut i = at;
    if s[i] == b'T' {
        i += 1;
    } else {
        if s[i] != b' ' {
            odd.get_or_insert((i, s[i] as char, ' '));
        }
        while i < s.len() && (space(s[i]) || s[i].is_ascii_punctuation()) {
            i += 1;
        }
    }
    let mut parts = 3;
    while parts < 6 {
        let n = s[i..].iter().take(2).take_while(|b| b.is_ascii_digit()).count();
        if n == 0 {
            break;
        }
        p[parts] = s[i..i + n].iter().fold(0, |v, b| v * 10 + (b - b'0') as u32);
        i += n;
        parts += 1;
        if parts < 6 {
            let d = s[i..].iter().take_while(|b| b.is_ascii_punctuation() && !matches!(b, b'+' | b'-')).count();
            if d == 0 || !s.get(i + d).is_some_and(|b| b.is_ascii_digit()) {
                break;
            }
            if s[i] != b':' {
                odd.get_or_insert((i, s[i] as char, ':'));
            }
            i += d;
        }
    }
    finish_datetime(s, i, p, four, parts > 3, odd)
}

fn finish_datetime(s: &[u8], mut i: usize, p: [u32; 6], four: bool, has_time: bool, odd: Option<(usize, char, char)>) -> Option<Parsed<DateTime>> {
    let (mut micros, mut fsp, mut up) = (0, 0, false);
    if has_time && s.get(i) == Some(&b'.') {
        let (v, n, u) = fraction(&s[i + 1..]);
        (micros, fsp, up) = (v, n.min(6) as u8, u);
        i += 1 + n;
    }
    let mut offset = None;
    if has_time && matches!(s.get(i), Some(b'+' | b'-'))
        && let Some(o) = parse_offset(&s[i..]) {
            offset = Some(o);
            i = s.len();
        }
    let year = if four { p[0] } else { two_digit_year(p[0]) };
    // 00-00-00 is the zero date, not the year 2000.
    let year = if !four && p[0] == 0 && p[1] == 0 && p[2] == 0 { 0 } else { year };
    if p[1] > 12 || p[2] > 31 || p[3] > 23 || p[4] > 59 || p[5] > 59 {
        return None;
    }
    let mut value = DateTime { year: year as u16, month: p[1] as u8, day: p[2] as u8, hour: p[3] as u8, minute: p[4] as u8, second: p[5] as u8, micros };
    if up {
        value.micros += 1;
        if value.micros == MICROS as u32 {
            value.micros = 0;
            value = DateTime::from_linear(value.linear() + MICROS)?;
        }
    }
    Some(Parsed { value, truncated: i < s.len(), fsp, has_time, offset, odd })
}

/// `+hh:mm` or `-hh:mm`, from -13:59 to +14:00, as seconds.
pub fn parse_offset(s: &[u8]) -> Option<i32> {
    let neg = match s.first()? {
        b'+' => false,
        b'-' => true,
        _ => return None,
    };
    let (h, m) = std::str::from_utf8(&s[1..]).ok()?.split_once(':')?;
    let ok = |t: &str, min: usize| (min..=2).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_digit());
    if !ok(h, 1) || !ok(m, 2) {
        return None;
    }
    let (h, m): (i32, i32) = (h.parse().ok()?, m.parse().ok()?);
    let v = (h * 60 + m) * 60;
    if m > 59 || v > 14 * 3600 || neg && v > 14 * 3600 - 60 {
        return None;
    }
    Some(if neg { -v } else { v })
}

/// Reads a TIME: `[-][D ]hh:mm:ss.ffffff`, `hh:mm`, `hhmmss`, or the time of a DATETIME. Hours
/// may pass 838: the caller clamps to [`MAX_TIME`].
pub fn parse_time(text: &[u8]) -> Option<Parsed<Time>> {
    let start = text.iter().take_while(|b| space(**b)).count();
    let s = &text[..text.len() - text[start..].iter().rev().take_while(|b| space(**b)).count()];
    let mut i = start;
    let neg = s.get(i) == Some(&b'-');
    if neg {
        i += 1;
    }
    if !s.get(i).is_some_and(|b| b.is_ascii_digit()) && !(s.get(i) == Some(&b'.') || s.get(i) == Some(&b':')) {
        return None;
    }
    // Long enough to be a DATETIME, and it is one.
    if !neg && s.len() - i >= 12
        && let Some(p) = parse_datetime(&s[i..]).filter(|p| p.has_time) {
            return Some(Parsed { value: Time(p.value.time_part()), truncated: p.truncated, fsp: p.fsp, has_time: true, offset: p.offset, odd: p.odd });
        }
    let number = |i: &mut usize| {
        let n = s[*i..].iter().take_while(|b| b.is_ascii_digit()).count();
        let v = s[*i..*i + n].iter().fold(0u64, |v, b| (v * 10 + (b - b'0') as u64).min(u32::MAX as u64));
        *i += n;
        (v as u32, n)
    };
    let (first, _) = number(&mut i);
    let (h, m, sec);
    let day_after = s.get(i).is_some_and(|b| space(*b)) && s[i..].iter().find(|b| !space(**b)).is_some_and(|b| b.is_ascii_digit());
    if day_after {
        i += s[i..].iter().take_while(|b| space(**b)).count();
        let (hh, _) = number(&mut i);
        let (mut mm, mut ss) = (0, 0);
        if s.get(i) == Some(&b':') {
            i += 1;
            mm = number(&mut i).0;
            if s.get(i) == Some(&b':') {
                i += 1;
                ss = number(&mut i).0;
            }
        }
        (h, m, sec) = (first.saturating_mul(24).saturating_add(hh), mm, ss);
    } else if s.get(i) == Some(&b':') && s.get(i + 1).is_some_and(|b| b.is_ascii_digit()) {
        i += 1;
        let mm = number(&mut i).0;
        let mut ss = 0;
        if s.get(i) == Some(&b':') {
            i += 1;
            ss = number(&mut i).0;
        }
        (h, m, sec) = (first, mm, ss);
    } else {
        (h, m, sec) = (first / 10_000, first / 100 % 100, first % 100);
    }
    let (mut micros, mut fsp, mut up) = (0, 0, false);
    if s.get(i) == Some(&b'.') {
        let (v, n, u) = fraction(&s[i + 1..]);
        (micros, fsp, up) = (v, n.min(6) as u8, u);
        i += 1 + n;
    }
    if m > 59 || sec > 59 {
        return None;
    }
    let t = Time::new(false, h, m, sec, micros).0 + up as i64;
    Some(Parsed { value: Time(if neg { -t } else { t }), truncated: i < s.len(), fsp, has_time: true, offset: None, odd: None })
}

/// Whether a number is a day where one is looked for: as [`datetime_of_number`], but a month or a day may be 0.
pub fn is_a_day(n: i128) -> bool {
    let (date, time) = match n {
        0 => return true,
        101..=99_999_999 => (n, 0),
        101_000_000..=99_999_999_999_999 => (n / 1_000_000, n % 1_000_000),
        _ => return false,
    };
    let date = match date {
        ..=691_231 => date + 20_000_000,
        691_232..=700_100 => return false,
        700_101..=991_231 => date + 19_000_000,
        _ => date,
    };
    let (year, month, day) = (date / 10_000, date / 100 % 100, date % 100);
    let days = if month == 0 { 31 } else { days_in_month(year as u32, month.min(12) as u32) as i128 };
    month <= 12 && day <= days && time / 10_000 < 24 && time / 100 % 100 < 60 && time % 100 < 60
}

/// The date a number means: `YYMMDD`, `YYYYMMDD`, `YYMMDDhhmmss` or `YYYYMMDDhhmmss`.
pub fn datetime_of_number(n: u64) -> Option<DateTime> {
    if n == 0 {
        return Some(DateTime::ZERO);
    }
    let (date, time) = match n {
        0..=100 => return None,
        101..=691_231 => (n + 20_000_000, 0),
        691_232..=700_100 => return None,
        700_101..=991_231 => (n + 19_000_000, 0),
        991_232..=99_991_231 if n < 10_000_101 && n > 991_231 => return None,
        10_000_101..=99_991_231 => (n, 0),
        101_000_000..=691_231_235_959 => (n / 1_000_000 + 20_000_000, n % 1_000_000),
        700_101_000_000..=991_231_235_959 => (n / 1_000_000 + 19_000_000, n % 1_000_000),
        10_000_101_000_000..=99_991_231_235_959 => (n / 1_000_000, n % 1_000_000),
        _ => return None,
    };
    let d = DateTime {
        year: (date / 10_000) as u16,
        month: (date / 100 % 100) as u8,
        day: (date % 100) as u8,
        hour: (time / 10_000) as u8,
        minute: (time / 100 % 100) as u8,
        second: (time % 100) as u8,
        micros: 0,
    };
    (d.month <= 12 && d.day <= 31 && d.hour < 24 && d.minute < 60 && d.second < 60).then_some(d)
}

/// The TIME a number means, `[-]hhmmss`. `None` when minutes or seconds pass 59.
pub fn time_of_number(n: i64) -> Option<Time> {
    let a = n.unsigned_abs();
    if a > 9_999_999 {
        // A DATETIME as a number: its time.
        return datetime_of_number(a).filter(|d| n > 0 && a >= 10_000_000_000 && !d.has_zero_part()).map(|d| Time(d.time_part()));
    }
    let (h, m, s) = ((a / 10_000) as u32, (a / 100 % 100) as u32, (a % 100) as u32);
    (m < 60 && s < 60).then(|| Time::new(n < 0, h, m, s, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn day_numbers_go_both_ways() {
        assert_eq!(day_number(1970, 1, 1), 719_528);
        assert_eq!(day_number(2007, 10, 7), 733_321);
        assert_eq!((day_number(0, 1, 1), day_number(0, 3, 1)), (1, 60));
        for n in (366..3_652_424).step_by(97) {
            let d = date_of_day(n).unwrap();
            assert_eq!(d.day_number(), n, "{d}");
        }
        assert_eq!(date_of_day(3_652_424).unwrap().date_text(), "9999-12-31");
        assert_eq!(date_of_day(3_652_425), None);
    }

    #[test]
    fn texts_are_read_as_dates() {
        let t = |s: &str| parse_datetime(s.as_bytes()).map(|p| p.value.text(p.fsp));
        for (s, want) in [
            ("2024-01-02", "2024-01-02 00:00:00"),
            ("24-1-2", "2024-01-02 00:00:00"),
            ("70-1-2", "1970-01-02 00:00:00"),
            ("2024-01-02 03:04:05.678", "2024-01-02 03:04:05.678"),
            ("2024-01-02T03:04:05", "2024-01-02 03:04:05"),
            ("20240102030405", "2024-01-02 03:04:05"),
            ("240102", "2024-01-02 00:00:00"),
            ("20240102T030405.5", "2024-01-02 03:04:05.5"),
            ("240102T03", "2024-01-02 03:00:00"),
            ("20240102.5", "2024-01-02 05:00:00"),
            ("2401020304.5x", "2024-01-02 03:04:05"),
            ("2401020T4", "2024-01-02 00:00:00"),
            ("2024/1/2 3:4", "2024-01-02 03:04:00"),
            ("2024-12-31 23:59:59.9999999", "2025-01-01 00:00:00.000000"),
            ("0000-00-00", "0000-00-00 00:00:00"),
        ] {
            assert_eq!(t(s).as_deref(), Some(want), "{s}");
        }
        for s in ["", "abc", "2024-13-01", "2024-01-02 25:00:00", "2024", "20240102x", "20240102 ", "20240102-", "20240102 030405", "20240102T03", "20240102T030405x"] {
            assert_eq!(t(s), None, "{s}");
        }
        assert_eq!(parse_datetime(b"2024-01-02 03:04:05+05:30").unwrap().offset, Some(19_800));
    }

    #[test]
    fn texts_are_read_as_times() {
        let t = |s: &str| parse_time(s.as_bytes()).map(|p| p.value.text(p.fsp));
        for (s, want) in [("10:11:12", "10:11:12"), ("10:11", "10:11:00"), ("1011", "00:10:11"), ("-1 2:3:4", "-26:03:04"), ("12.5", "00:00:12.5"), ("2024-01-02 03:04:05", "03:04:05"), ("1 2", "26:00:00")] {
            assert_eq!(t(s).as_deref(), Some(want), "{s}");
        }
        assert_eq!(t("10:70:00"), None);
    }

    #[test]
    fn weeks_by_mode() {
        let d = DateTime::date(2008, 2, 20);
        assert_eq!((d.week(0).0, d.week(1).0), (7, 8));
        assert_eq!(DateTime::date(2008, 12, 31).week(1).0, 53);
        assert_eq!(DateTime::date(1987, 1, 1).week(2), (52, 1986));
        assert_eq!(DateTime::date(2000, 1, 1).week(0).0, 0);
    }
}
