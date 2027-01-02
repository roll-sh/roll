//! Whether a cron pattern ever comes. croner looks for its next time day by day up to the year 5000,
//! so a pattern that no date matches (`0 0 30 2 *`, the 30th of February) costs it three thousand
//! years each time it's asked. Who takes a pattern from somebody asks here first.

use chrono::TimeZone;
use croner::Cron;

/// Where a search for any time at all begins (the year 4600, in Unix seconds): the calendar repeats
/// every 400 years, weekdays too, and croner looks no further than the year 5000.
const LAST_ROUND: i64 = 82_994_803_200;

/// Whether any date from `from` on (Unix milliseconds) matches `cron` in zone `tz`. That only matters to one that names its years: a run
/// that was due in the last of them may still be made up for.
pub fn comes(cron: &Cron, tz: chrono_tz::Tz, from: i64) -> bool {
    let from = if !cron.pattern.years.is_all_set() {
        // A seventh field names its years: no other round says anything about them, and croner steps over the ones it doesn't name.
        from.div_euclid(1000)
    } else if cron.pattern.days.is_all_set() {
        // On any day of the month: that's nearly all of them.
        return true;
    } else {
        LAST_ROUND
    };
    steps::aside(|| tz.timestamp_opt(from, 0).single().is_none_or(|from| cron.find_next_occurrence(&from, true).is_ok()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use croner::parser::{CronParser, Seconds};

    fn of(s: &str) -> Cron {
        CronParser::builder().seconds(Seconds::Optional).build().parse(s).unwrap()
    }

    #[test]
    fn whether_a_pattern_comes_at_all() {
        for s in ["0 0 30 2 *", "0 0 31 2,4,6,9,11 *", "0 0 31W 2 *", "30 0 0 30 2 *"] {
            assert!(!comes(&of(s), chrono_tz::America::New_York, 0), "{s}");
        }
        for s in ["* * * * *", "0 0 29 2 *", "0 0 L 2 *", "0 0 30 2 MON", "0 0 * 2 MON#5", "30 2 14 3 *", "0 0 31 1-12 *", "@yearly", "0 0 15W * *", "0 0 * 2 FRI#L", "*/30 * * 29 2 *"] {
            assert!(comes(&of(s), chrono_tz::America::New_York, 0), "{s}");
        }
        // With a year it's that one that counts.
        let year = chrono::Datelike::year(&chrono::Utc::now());
        for (s, does) in [(format!("0 0 9 1 6 * {}", year + 1), true), (format!("0 0 9 1 6 * {}-{}", year + 1, year + 3), true), ("0 0 9 * * * 2020".into(), false), ("0 0 9 30 2 * 2027-5000".into(), false)] {
            assert_eq!(comes(&of(&s), chrono_tz::UTC, chrono::Utc::now().timestamp_millis()), does, "{s}");
        }
        // The year that's asked from is one of 400 that come again: whether any matches doesn't hang on it.
        let now = chrono_tz::UTC.timestamp_opt(1_800_000_000, 0).unwrap();
        for day in ["28", "29", "30", "31", "29W", "30W", "L", "30,31"] {
            for month in ["2", "4", "2,4", "1"] {
                let c = of(&format!("0 0 {day} {month} *"));
                assert_eq!(comes(&c, chrono_tz::UTC, now.timestamp_millis()), c.find_next_occurrence(&now, false).is_ok(), "{day} {month}");
            }
        }
    }
}
