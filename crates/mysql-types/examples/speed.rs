//! What a row costs in the loops scans are made of: `cargo run --release --example speed -p mysql-types`.

use bytes::Bytes;
use mysql_types::agg::{Aggregate, by_name};
use mysql_types::codec::{KeyPart, decode, encode, encode_key};
use mysql_types::func::{Arg, resolve};
use mysql_types::{Collation, Decimal, Env, Kind, Type, Value};
use std::hint::black_box;
use std::time::Instant;

/// What it is, the operator, the columns' type, and both columns.
type Case<'a> = (&'a str, &'a str, &'a Type, &'a [Value], &'a [Value]);

const ROWS: usize = 10_000;

/// The best of 30 runs, in nanoseconds a row.
fn time(what: &str, mut f: impl FnMut()) {
    let best = (0..30).map(|_| {
        let t = Instant::now();
        f();
        t.elapsed()
    }).min().unwrap();
    println!("{what:<46} {:>7.1} ns/row", best.as_nanos() as f64 / ROWS as f64);
}

fn main() {
    let mut env = Env::default();
    let int = Type::int(Kind::BigInt, false);
    let ints: Vec<Value> = (0..ROWS as i64).map(Value::Int).collect();
    let dec = Type::decimal(12, 2);
    let decs: Vec<Value> = (0..ROWS as i128).map(|i| Value::Decimal(Decimal::from_i128(i * 37, 2))).collect();
    let texts = |c: &str| Type::varchar(40, Collation::by_name(c).unwrap());
    let words: Vec<Value> = (0..ROWS).map(|i| Value::str(&format!("customer number {i}"))).collect();

    let cases: [Case<'_>; 5] = [
        ("int < constant", "<", &int, &ints, &[Value::Int(500)]),
        ("int + int", "+", &int, &ints, &ints),
        ("decimal * decimal", "*", &dec, &decs, &decs),
        ("decimal = decimal", "=", &dec, &decs, &decs),
        ("text (0900_ai_ci) = constant", "=", &texts("utf8mb4_0900_ai_ci"), &words, &[Value::str("Customer Number 77")]),
    ];
    let mut out = Vec::with_capacity(ROWS);
    for (what, op, t, a, b) in cases {
        let call = resolve(op, vec![Arg::column(t.clone(), true), Arg::column(t.clone(), true)], &env).unwrap();
        time(&format!("{what}, in batches"), || {
            out.clear();
            call.eval_batch(&[a, b], ROWS, &mut env, &mut out).unwrap();
            black_box(&out);
        });
        time(&format!("{what}, row by row"), || {
            for i in 0..ROWS {
                black_box(call.eval(&[a[i].clone(), b[i % b.len()].clone()], &mut env).unwrap());
            }
        });
    }
    let sum = Aggregate::new(by_name("sum").unwrap(), &[Arg::column(dec.clone(), true)], None, &env).unwrap();
    time("sum(decimal)", || {
        let mut s = sum.state();
        decs.iter().for_each(|v| s.add(&sum, std::slice::from_ref(v), &mut env).unwrap());
        black_box(&s);
    });
    for c in ["utf8mb4_0900_ai_ci", "utf8mb4_bin", "utf8mb4_general_ci"] {
        let part = KeyPart { ty: texts(c), prefix: None, desc: false };
        let mut k = Vec::new();
        time(&format!("index key of 20 characters, {c}"), || {
            for w in &words {
                k.clear();
                encode_key(w, &part, &mut k).unwrap();
                black_box(&k);
            }
        });
    }
    let types = [int, dec, texts("utf8mb4_0900_ai_ci"), Type::temporal(Kind::DateTime, 0)];
    let rows: Vec<Bytes> = (0..ROWS).map(|i| {
        let mut b = Vec::new();
        let day = Value::DateTime(mysql_types::DateTime::date(2024, 2, 29));
        encode(&[ints[i].clone(), decs[i].clone(), words[i].clone(), day], &types, &mut b);
        b.into()
    }).collect();
    println!("a row of BIGINT, DECIMAL(12,2), 20 characters and a DATETIME: {} bytes", rows[ROWS - 1].len());
    let mut got = Vec::new();
    for (what, wanted) in [("read all four columns of it", &[0, 1, 2, 3][..]), ("read its last column", &[3])] {
        time(what, || for r in &rows {
            got.clear();
            decode(r, &types, wanted, &mut got).unwrap();
            black_box(&got);
        });
    }
}
