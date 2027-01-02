//! Decimals whose scales are far apart: a few letters that stand for millions of digits.

use search_painless::{Context, Engine, NoHost, Settings};
use std::time::{Duration, Instant};

fn run(src: &str) -> Result<String, String> {
    let engine = Engine::new(Settings { max_compilations_rate: None, ..Settings::default() });
    let search_painless::Compiled::Painless(script) = engine.compile_stored(search_painless::Lang::Painless, src, Context::PainlessTest, &[]).map_err(|e| format!("{:?}", e.to_response()))? else { unreachable!() };
    script.instance().execute(&mut NoHost).map(|v| v.to_java_string()).map_err(|e| e.to_response()["error"]["caused_by"].to_string())
}

/// As Java answers, where the answer needs no zeros.
#[test]
fn far_apart_scales_are_told_apart_without_their_zeros() {
    for (src, want) in [
        ("new BigDecimal('1E-300000000').compareTo(BigDecimal.ONE)", "-1"),
        ("new BigDecimal('1E+300000000').compareTo(BigDecimal.ONE)", "1"),
        ("new BigDecimal('-1E+300000000').compareTo(new BigDecimal('-1E-300000000'))", "-1"),
        ("new BigDecimal('0E-300000000').compareTo(BigDecimal.ZERO)", "0"),
        ("new BigDecimal('10E-200').compareTo(new BigDecimal('1E-199'))", "0"),
        ("new BigDecimal('11E-200').compareTo(new BigDecimal('1E-199'))", "1"),
        ("new BigDecimal('1E-300000000').setScale(2, RoundingMode.HALF_UP)", "0.00"),
        ("new BigDecimal('-1E-300000000').setScale(1, RoundingMode.FLOOR)", "-0.1"),
        ("new BigDecimal('5E-3').setScale(2, RoundingMode.HALF_UP)", "0.01"),
        ("new BigDecimal('49E-4').setScale(2, RoundingMode.HALF_UP)", "0.00"),
        ("new BigDecimal('99E-2').setScale(0, RoundingMode.HALF_UP)", "1"),
        ("new BigDecimal('1E-300000000').toBigInteger()", "0"),
        ("new BigDecimal('123456E-3').toBigInteger()", "123"),
        ("new BigDecimal('1E-300000000').divide(BigDecimal.ONE, new MathContext(3)).scale()", "300000000"),
        ("new BigDecimal('1E-200000').divideToIntegralValue(new BigDecimal('1E-200000'))", "1"),
        ("new BigDecimal('1E-100').add(BigDecimal.ONE).precision()", "101"),
        ("new BigDecimal('7.5').divideToIntegralValue(new BigDecimal('0.02'))", "375"),
        ("new BigDecimal('7.5').remainder(new BigDecimal('0.04'))", "0.02"),
    ] {
        assert_eq!(run(&format!("return {src}")).as_deref(), Ok(want), "{src}");
    }
}

/// Where it needs more of them than any sum does, it's Java's range error.
#[test]
fn far_apart_scales_dont_add_up() {
    let began = Instant::now();
    for src in ["new BigDecimal('1E-300000000').add(BigDecimal.ONE)", "new BigDecimal('1E+300000000').subtract(BigDecimal.ONE)", "new BigDecimal('1E+300000000').toBigInteger()", "BigDecimal.ONE.setScale(300000000)"] {
        let e = run(&format!("return {src}.signum()")).unwrap_err();
        assert!(e.contains("arithmetic_exception") && e.contains("BigInteger would overflow supported range"), "{src}: {e}");
    }
    assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
}
