//! The one price rule for compute roll runs on a provider's hardware and passes on (sandboxes now,
//! roll CI's runner time next): what the provider charges roll, plus roll's markup (20% unless the
//! operator says otherwise).
//!
//! Money is integer nano-dollars (USD billionths). Rates are per hour and usage accrues at each
//! metering look (a sandbox's every 30 s): a look at a fraction of a cent an hour is a few dozen
//! micro-dollars, so micro-dollars would lose up to a percent to rounding at every look, where
//! nano-dollars lose at most half of one.

use serde::Serialize;

pub const NANOS_PER_USD: i64 = 1_000_000_000;
const MS_PER_HOUR: i128 = 3_600_000;

/// roll's markup on what a provider charges, in whole percent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Markup(pub u32);

impl Default for Markup {
    fn default() -> Self {
        Markup(20)
    }
}

impl Markup {
    /// `ROLL_…_MARKUP_PERCENT`: a whole number up to 1000.
    pub fn parse(s: &str) -> Option<Markup> {
        s.trim().parse::<u32>().ok().filter(|p| *p <= 1000).map(Markup)
    }
}

/// `n / d`, rounded half up (`n`, `d` not negative).
fn div_round(n: i128, d: i128) -> i64 {
    ((n + d / 2) / d).clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

/// What the provider charges for an hour (nano-dollars) and roll's markup on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rate {
    pub cost: i64,
    pub markup: Markup,
}

impl Rate {
    /// What roll charges for an hour: the cost plus the markup.
    pub fn price(self) -> i64 {
        div_round(self.cost.max(0) as i128 * (100 + self.markup.0 as i128), 100)
    }

    /// What `ms` at this rate come to. Each is rounded once, from the exact product, so the price
    /// is the cost × (1 + markup) to the nano-dollar however short the time.
    pub fn over(self, ms: i64) -> Amount {
        let exact = ms.max(0) as i128 * self.cost.max(0) as i128;
        Amount { cost: div_round(exact, MS_PER_HOUR), price: div_round(exact * (100 + self.markup.0 as i128), MS_PER_HOUR * 100) }
    }
}

/// What `ms` at `hourly` nano-dollars come to.
pub fn over(hourly: i64, ms: i64) -> i64 {
    div_round(ms.max(0) as i128 * hourly.max(0) as i128, MS_PER_HOUR)
}

/// An amount charged: the provider's cost and roll's price, in nano-dollars.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Amount {
    pub cost: i64,
    pub price: i64,
}

/// Nano-dollars as the API shows dollars: to the micro-dollar, so an hourly rate of a fraction of a
/// cent and a few minutes of it both read as more than nothing.
pub fn usd(nanos: i64) -> f64 {
    div_round(nanos as i128, 1000) as f64 / 1_000_000.0
}

/// A decimal amount (`0.0011`, `3`, `3.5`) of a unit worth `nanos_per_unit` nano-dollars, exactly:
/// one with more decimals than a nano-dollar holds, or negative, is refused.
pub fn parse_decimal(s: &str, nanos_per_unit: i64) -> Option<i64> {
    let s = s.trim();
    let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
    if whole.is_empty() && frac.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) || !frac.bytes().all(|b| b.is_ascii_digit()) || frac.len() > 18 {
        return None;
    }
    let whole: i64 = if whole.is_empty() { 0 } else { whole.parse().ok()? };
    let mut nanos = whole.checked_mul(nanos_per_unit)?;
    if !frac.is_empty() {
        let digits: i128 = frac.parse().ok()?;
        let scaled = digits * nanos_per_unit as i128;
        let den = 10i128.pow(frac.len() as u32);
        if scaled % den != 0 {
            return None;
        }
        nanos = nanos.checked_add(i64::try_from(scaled / den).ok()?)?;
    }
    Some(nanos)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prices_are_cost_plus_markup_to_the_nano_dollar() {
        // 0.36¢ an hour: 3,600,000 nano-dollars.
        let r = Rate { cost: 3_600_000, markup: Markup(20) };
        assert_eq!(r.price(), 4_320_000);
        // One 30-second look, an hour, and a 730-hour month: the price is the cost × 1.2 exactly.
        assert_eq!(r.over(30_000), Amount { cost: 30_000, price: 36_000 });
        assert_eq!(r.over(3_600_000), Amount { cost: 3_600_000, price: 4_320_000 });
        assert_eq!(r.over(730 * 3_600_000), Amount { cost: 2_628_000_000, price: 3_153_600_000 });
        // A rate a look doesn't divide evenly rounds once, from the exact product.
        let odd = Rate { cost: 7_013_699, markup: Markup(20) };
        assert_eq!(odd.over(30_000), Amount { cost: 58_447, price: 70_137 });
        assert_eq!(Rate { cost: 5, markup: Markup(0) }.over(-1), Amount::default());
        assert_eq!(usd(8_416_439), 0.008416);
        assert_eq!(Markup::parse("20"), Some(Markup(20)));
        assert_eq!(Markup::parse("-1"), None);
    }

    #[test]
    fn decimals_parse_exactly() {
        assert_eq!(parse_decimal("0.0011", NANOS_PER_USD), Some(1_100_000));
        assert_eq!(parse_decimal("3", NANOS_PER_USD / 100), Some(30_000_000));
        assert_eq!(parse_decimal("0.36", NANOS_PER_USD / 100), Some(3_600_000));
        assert_eq!(parse_decimal(".5", NANOS_PER_USD), Some(500_000_000));
        for bad in ["", ".", "-1", "1e3", "0.0000000001", "x"] {
            assert_eq!(parse_decimal(bad, NANOS_PER_USD), None, "{bad}");
        }
    }
}
