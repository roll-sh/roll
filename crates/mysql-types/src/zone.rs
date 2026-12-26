//! `time_zone`: an offset, or a named zone of the IANA database.

use crate::error::{Error, Result};
use crate::temporal::{DateTime, MICROS, day_number, parse_offset};
use chrono::{Offset, TimeZone};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    /// Seconds east of UTC, and whether it is called `SYSTEM` (roll's servers run in UTC).
    Fixed(i32, bool),
    Named(chrono_tz::Tz),
}

impl Zone {
    pub fn utc() -> Zone {
        Zone::Fixed(0, true)
    }

    /// `SYSTEM`, `+hh:mm`, or a zone's name in any case; 1298 for others.
    pub fn parse(s: &str) -> Result<Zone> {
        if s.eq_ignore_ascii_case("system") {
            return Ok(Zone::utc());
        }
        if let Some(o) = parse_offset(s.as_bytes()) {
            return Ok(Zone::Fixed(o, false));
        }
        s.parse().ok()
            .or_else(|| chrono_tz::TZ_VARIANTS.iter().copied().find(|z| z.name().eq_ignore_ascii_case(s)))
            .map(Zone::Named)
            .ok_or_else(|| Error::new(1298, format!("Unknown or incorrect time zone: '{s}'")))
    }

    /// As `@@time_zone` shows it.
    pub fn name(&self) -> String {
        match self {
            Zone::Fixed(_, true) => "SYSTEM".into(),
            Zone::Fixed(o, _) => format!("{}{:02}:{:02}", if *o < 0 { '-' } else { '+' }, o.abs() / 3600, o.abs() / 60 % 60),
            Zone::Named(z) => z.name().into(),
        }
    }

    /// Seconds east of UTC at a moment (microseconds since 1970).
    pub fn offset_at(&self, utc: i64) -> i32 {
        match self {
            Zone::Fixed(o, _) => *o,
            Zone::Named(z) => chrono::DateTime::from_timestamp(utc.div_euclid(MICROS), 0)
                .map_or(0, |t| z.offset_from_utc_datetime(&t.naive_utc()).fix().local_minus_utc()),
        }
    }

    /// Microseconds since 1970 in UTC as a local date and time. Clamped to the calendar's ends.
    pub fn to_local(&self, utc: i64) -> DateTime {
        let v = utc + self.offset_at(utc) as i64 * MICROS + EPOCH;
        DateTime::from_linear(v).unwrap_or(DateTime::ZERO)
    }

    /// A local date and time in UTC, microseconds since 1970, and whether it exists. One that
    /// occurs twice is the first; one that a change of clocks skips is the moment of the change.
    pub fn to_utc(&self, local: &DateTime) -> (i64, bool) {
        let v = local.linear() - EPOCH;
        let Zone::Named(_) = self else {
            return (v - self.offset_at(0) as i64 * MICROS, true);
        };
        // The offsets in force a day either side are the only candidates.
        let day = 86_400 * MICROS;
        let (before, after) = (self.offset_at(v - day) as i64 * MICROS, self.offset_at(v + day) as i64 * MICROS);
        for o in [before, after] {
            if self.offset_at(v - o) as i64 * MICROS == o {
                return (v - o, true);
            }
        }
        // In the gap: search for the change between the two readings.
        let (mut lo, mut hi) = ((v - before.max(after)).div_euclid(MICROS), (v - before.min(after)).div_euclid(MICROS) + 1);
        let old = self.offset_at(lo * MICROS);
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if self.offset_at(mid * MICROS) == old { lo = mid } else { hi = mid }
        }
        (hi * MICROS, false)
    }
}

const EPOCH: i64 = 719_528 * 86_400 * MICROS;

/// Microseconds since 1970 of a local time read as UTC.
pub fn unix_micros(d: &DateTime) -> i64 {
    (d.day_number() - day_number(1970, 1, 1)) * 86_400 * MICROS + d.time_part()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::temporal::parse_datetime;

    #[test]
    fn local_times_and_back() {
        let at = |s: &str| parse_datetime(s.as_bytes()).unwrap().value;
        let z = Zone::parse("Europe/Budapest").unwrap();
        let (utc, ok) = z.to_utc(&at("2024-07-01 12:00:00"));
        assert_eq!((utc, ok), (unix_micros(&at("2024-07-01 10:00:00")), true));
        assert_eq!(z.to_local(utc).text(0), "2024-07-01 12:00:00");
        // Skipped: clocks went from 02:00 to 03:00.
        let (utc, ok) = z.to_utc(&at("2024-03-31 02:30:00"));
        assert_eq!((z.to_local(utc).text(0).as_str(), ok), ("2024-03-31 03:00:00", false));
        assert_eq!(Zone::parse("-05:30").unwrap().name(), "-05:30");
        assert_eq!(Zone::parse("Nowhere/Land").unwrap_err().code, 1298);
    }
}
