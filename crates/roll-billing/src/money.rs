//! Money: integer nano-dollars (10⁻⁹ USD). An amount is computed from exact integers (rates are
//! whole nano-dollars per unit, quantities whole milliseconds and megabytes) and rounded once, half
//! away from zero, when it becomes a line ([`div_round`]). Answers carry amounts as decimal strings
//! with nine places (`"370.688000000"`), which a JavaScript number couldn't hold exactly.

/// Nano-dollars.
pub type Nanos = i64;

pub const NANOS_PER_USD: Nanos = 1_000_000_000;
/// Nano-dollars in a cent: Stripe charges whole cents.
pub const NANOS_PER_CENT: Nanos = 10_000_000;

/// `num / den` rounded half away from zero. `den` is positive.
pub fn div_round(num: i128, den: i128) -> Nanos {
    debug_assert!(den > 0);
    let q = if num >= 0 {
        (num + den / 2) / den
    } else {
        -((-num + den / 2) / den)
    };
    q.clamp(i64::MIN as i128, i64::MAX as i128) as Nanos
}

/// `"12.000000000"`, `"-0.500000000"`.
pub fn usd(n: Nanos) -> String {
    let sign = if n < 0 { "-" } else { "" };
    let a = n.unsigned_abs();
    format!(
        "{sign}{}.{:09}",
        a / NANOS_PER_USD as u64,
        a % NANOS_PER_USD as u64
    )
}

/// A dollar amount as a person writes it (`"20"`, `"19.5"`, `"0.000000001"`), or a JSON number.
/// At most nine places; never negative.
pub fn parse_usd(s: &str) -> Result<Nanos, String> {
    let s = s.trim().trim_start_matches('$');
    let bad = || format!("{s:?} isn't an amount in US dollars (up to nine decimal places)");
    let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
    if whole.is_empty() && frac.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !frac.bytes().all(|b| b.is_ascii_digit())
        || frac.len() > 9
        || whole.len() > 9
    {
        return Err(bad());
    }
    let whole: i64 = if whole.is_empty() {
        0
    } else {
        whole.parse().map_err(|_| bad())?
    };
    let frac: i64 = if frac.is_empty() {
        0
    } else {
        format!("{frac:0<9}").parse().map_err(|_| bad())?
    };
    Ok(whole * NANOS_PER_USD + frac)
}

/// An amount from a JSON body: a string or a number.
pub fn usd_from_json(v: &serde_json::Value) -> Result<Nanos, String> {
    match v {
        serde_json::Value::String(s) => parse_usd(s),
        serde_json::Value::Number(n) => parse_usd(&n.to_string()),
        _ => Err("an amount is a string or a number of US dollars".into()),
    }
}

/// Whole cents, rounded once (half up) from nano-dollars: what Stripe is asked to charge.
pub fn to_cents(n: Nanos) -> i64 {
    div_round(n as i128, NANOS_PER_CENT as i128)
}

/// A price per unit as an exact fraction: `amount(q) = round(num × q / den)` nano-dollars.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rate {
    pub num: i64,
    pub den: i64,
}

impl Rate {
    pub fn amount(&self, quantity: i64) -> Nanos {
        div_round(self.num as i128 * quantity as i128, self.den as i128)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts_print_and_parse_exactly() {
        assert_eq!(usd(370_688_000_000), "370.688000000");
        assert_eq!(usd(-1), "-0.000000001");
        assert_eq!(parse_usd("20").unwrap(), 20 * NANOS_PER_USD);
        assert_eq!(parse_usd("0.000000001").unwrap(), 1);
        assert_eq!(parse_usd("$19.5").unwrap(), 19_500_000_000);
        assert!(
            parse_usd("-1").is_err()
                && parse_usd("1.0000000001").is_err()
                && parse_usd(".").is_err()
                && parse_usd("1e3").is_err()
        );
        assert_eq!(div_round(5, 2), 3);
        assert_eq!(div_round(-5, 2), -3);
        assert_eq!(to_cents(4_995_000), 0);
        assert_eq!(to_cents(5_000_000), 1);
    }
}
