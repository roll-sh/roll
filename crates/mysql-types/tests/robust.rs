//! Whatever a tenant puts in: no panic, no value that isn't of the type that was promised, and
//! what a column keeps can be written and read back. Values and calls are made from a fixed seed.

use bytes::Bytes;
use mysql_types::agg::{Aggregate, by_name};
use mysql_types::codec::{KeyPart, decode, decode_key, encode, encode_key, key_holds_value};
use mysql_types::func::{self, Arg};
use mysql_types::{Charset, Collation, DateTime, Decimal, Env, Json, Kind, Time, Type, Value, cast};
use std::sync::Arc;

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as usize % n
    }

    fn pick<'a, T>(&mut self, of: &'a [T]) -> &'a T {
        &of[self.below(of.len())]
    }

    fn text(&mut self) -> Vec<u8> {
        const PIECES: [&[u8]; 34] = [b"", b" ", b"a", b"B", b"0", b"1", b"9", b"-", b".", b":", b",", b"%", b"_", b"\\", b"'", b"\"", b"{", b"}", b"[", b"]", b"$", b"e", b"\0", b"\xff", b"\xc3", "é".as_bytes(), "中".as_bytes(), "😀".as_bytes(),
            b"2024-02-29", b"12:34:56", b"99999999999999999999", b"DAY", b"last", b"+02:00"];
        (0..self.below(6)).flat_map(|_| self.pick(&PIECES).to_vec()).collect()
    }

    /// A type and a value of it, now and then NULL.
    fn value(&mut self) -> (Type, Value) {
        let ints = [i64::MIN, -1_000_000, -1, 0, 1, 2, 7, 31, 100, 20_240_229, i64::MAX];
        let reals = [0.0, -0.0, 0.5, -2.5, 1e-300, 1e15, 1e300, f64::MAX, f64::MIN_POSITIVE];
        let dates = [DateTime::ZERO, DateTime::date(1, 1, 1), DateTime::date(2024, 2, 29), DateTime::date(2024, 0, 0), DateTime::date(9999, 12, 31)];
        let clock = [0, 1, 86_399_999_999, 45_296_123_456];
        let (t, v) = match self.below(17) {
            0 => (Type::int(Kind::BigInt, false), Value::Int(*self.pick(&ints))),
            1 => (Type::int(Kind::BigInt, true), Value::UInt(*self.pick(&ints) as u64)),
            2 => (Type::int(Kind::TinyInt, false), Value::Int(self.below(256) as i64 - 128)),
            3 => (Type::double(), Value::Real(*self.pick(&reals))),
            4 => (Type::new(Kind::Float), Value::Real(*self.pick(&reals[..6]) as f32 as f64)),
            5 => (Type::decimal(65, 0), Value::Decimal(if self.below(2) == 0 { Decimal::max(65, 0) } else { -Decimal::max(65, 0) })),
            6 => (Type::decimal(20, 4), Value::Decimal(Decimal::from_i128(*self.pick(&ints) as i128, 4))),
            7 => (Type::new(Kind::Date), Value::DateTime(*self.pick(&dates))),
            8 => {
                let d = self.pick(&dates).with_time(*self.pick(&clock));
                (Type::temporal(Kind::DateTime, 6), Value::DateTime(d))
            }
            9 => (Type::temporal(Kind::Timestamp, 6), Value::Timestamp(*self.pick(&[0, 1_000_000, 1_709_210_096_123_456, 2_147_483_647_000_000]))),
            10 => (Type::temporal(Kind::Time, 6), Value::Time(Time(*self.pick(&[0, -1, mysql_types::temporal::MAX_TIME, -mysql_types::temporal::MAX_TIME, 3_600_000_000])))),
            11 => (Type { length: 12, ..Type::new(Kind::Bit) }, Value::UInt(self.below(4096) as u64)),
            12 => (Type::members(Kind::Set, vec![b"x".to_vec(), b"y".to_vec()], Collation::DEFAULT), Value::UInt(self.below(4) as u64)),
            13 => {
                let j = Json::parse(self.pick(&["null", "[]", r#"{"a":[1,{"b":"x"}],"é":true}"#, "1.5", "\"12\""])).unwrap();
                (Type::new(Kind::Json), Value::Json(Arc::new(j.try_into().unwrap())))
            }
            14 => {
                let b = self.text();
                (Type::varchar(b.len() as u32, Collation::BINARY), Value::bytes(b))
            }
            15 => {
                let c = *self.pick(Collation::all());
                let s = c.charset().encode(&String::from_utf8_lossy(&self.text()));
                (Type::varchar(s.len() as u32, c), Value::bytes(s))
            }
            _ => {
                // What a client sends may be cut in the middle of a character.
                let s = self.text();
                (Type::varchar(s.len() as u32, Collation::DEFAULT), Value::bytes(s))
            }
        };
        if self.below(12) == 0 { (t, Value::Null) } else { (t, v) }
    }
}

fn env() -> Env {
    Env { max_allowed_packet: 1 << 16, now_utc: 1_709_210_096_123_456, ..Env::default() }
}

/// One call; whether it gave a value.
fn call(name: &str, given: &[(Type, Value)], known: usize) -> bool {
    let args = given.iter().enumerate().map(|(i, (t, v))| match known >> (2 * i) & 3 {
        0 => Arg::constant(v.clone(), t.clone()),
        1 => Arg::column(t.clone(), true),
        _ => Arg::of(t.clone()),
    }).collect();
    let mut env = env();
    let Ok(call) = func::resolve(name, args, &env) else { return false };
    let values: Vec<Value> = given.iter().map(|g| g.1.clone()).collect();
    let Ok(v) = call.eval(&values, &mut env) else { return false };
    assert!(v.is_of(&call.ty), "gave {v:?}, not a {:?}", call.ty);
    assert!(call.nullable || !v.is_null(), "promised not to be NULL");
    assert!(v.heap_size() <= 4 << 16, "passes max_allowed_packet");
    if call.volatility() == func::Volatility::Immutable {
        let columns: Vec<&[Value]> = values.iter().map(std::slice::from_ref).collect();
        let mut out = Vec::new();
        call.eval_batch(&columns, 1, &mut env, &mut out).unwrap();
        assert_eq!(format!("{out:?}"), format!("{:?}", [v]), "in a batch");
    }
    true
}

/// A thousand calls of each function: how many gave a value, and the first failure of each.
fn calls(at: usize, functions: &[(&str, usize, usize)]) -> (usize, Vec<String>) {
    let mut r = Random(at as u64 + 1);
    let (mut evaluated, mut failures) = (0, Vec::new());
    for &(name, min, max) in functions {
        // These are bound by functions of their own.
        if matches!(name, "cast" | "convert using") {
            continue;
        }
        for _ in 0..1000 {
            let n = min + r.below(max.min(min + 4) - min + 1);
            let given: Vec<(Type, Value)> = (0..n).map(|_| r.value()).collect();
            let known = r.below(1 << 16);
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| call(name, &given, known))) {
                Ok(gave) => evaluated += gave as usize,
                Err(e) => {
                    let why = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                    let args: Vec<String> = given.iter().map(|(t, v)| format!("{v:?} {:?}", t.kind)).collect();
                    failures.push(format!("{name}({}): {why}", args.join(", ")));
                    break;
                }
            }
        }
    }
    (evaluated, failures)
}

#[test]
fn no_call_panics_or_breaks_its_promise() {
    let mut names: Vec<_> = func::all().collect();
    names.sort();
    let parts: Vec<_> = std::thread::scope(|s| {
        let parts: Vec<_> = names.chunks(names.len().div_ceil(8)).enumerate().map(|(at, c)| s.spawn(move || calls(at, c))).collect();
        parts.into_iter().map(|p| p.join().unwrap()).collect()
    });
    let failures: Vec<&String> = parts.iter().flat_map(|p| &p.1).collect();
    assert!(failures.is_empty(), "{failures:#?}");
    let total: usize = parts.iter().map(|p| p.0).sum();
    assert!(total > 100_000, "only {total} calls got as far as a value");
}

#[test]
fn what_a_column_keeps_is_written_and_read() {
    let mut r = Random(99);
    let text = |k, n| Type::string(k, n, Collation::DEFAULT);
    let columns = [
        Type::int(Kind::TinyInt, false), Type::int(Kind::MediumInt, true), Type::int(Kind::BigInt, false), Type::int(Kind::BigInt, true), Type::decimal(65, 30), Type::decimal(5, 0),
        Type::new(Kind::Float), Type::double(), Type { length: 7, scale: 2, ..Type::double() }, Type { length: 64, ..Type::new(Kind::Bit) }, Type::new(Kind::Year), Type::new(Kind::Date),
        Type::temporal(Kind::DateTime, 0), Type::temporal(Kind::DateTime, 3), Type::temporal(Kind::Timestamp, 2), Type::temporal(Kind::Time, 1), text(Kind::Char, 4), text(Kind::VarChar, 6), text(Kind::TinyText, 255),
        Type::string(Kind::Char, 5, Collation::BINARY), Type::varchar(9, Collation::BINARY), Type::varchar(5, Collation::default_of(Charset::LATIN1)),
        Type::members(Kind::Enum, vec![b"a".to_vec(), b"1".to_vec()], Collation::DEFAULT), Type::members(Kind::Set, vec![b"a".to_vec(), b"b".to_vec()], Collation::DEFAULT), Type::new(Kind::Json),
    ];
    for i in 0..60_000 {
        let (from, v) = r.value();
        let to = r.pick(&columns).clone();
        let mut env = env();
        env.writing = true;
        env.mode.strict = i % 3 == 0;
        let _ = cast::cast(&v, &from, &to, &mut env);
        let Ok(kept) = cast::store(&v, &from, &to, "c", &mut env) else { continue };
        assert!(kept.is_of(&to), "{v:?} into {to:?} gave {kept:?}");
        if let (Value::Bytes(b), false) = (&kept, to.is_binary()) {
            assert_eq!(to.charset().valid_len(b), b.len(), "{v:?} into {to:?} kept what is no text");
        }
        let types = [to.clone()];
        let mut row = Vec::new();
        encode(std::slice::from_ref(&kept), &types, &mut row);
        let mut back = Vec::new();
        decode(&Bytes::from(row), &types, &[0], &mut back).unwrap();
        assert_eq!(back, [Some(kept.clone())], "{to:?}");
        let part = KeyPart { ty: to, prefix: None, desc: i % 2 == 0 };
        let mut key = Vec::new();
        if encode_key(&kept, &part, &mut key).is_ok() {
            let read = decode_key(&mut &key[..], &part).unwrap();
            if key_holds_value(&part) {
                assert_eq!(read, Some(kept));
            }
        }
    }
}

#[test]
fn aggregates_take_anything() {
    let mut r = Random(5);
    for name in ["count", "sum", "avg", "min", "max", "bit_and", "bit_or", "bit_xor", "std", "var_samp", "group_concat", "json_arrayagg", "json_objectagg", "any_value"] {
        for _ in 0..400 {
            let (t, first) = r.value();
            let mut env = env();
            let two = if name == "json_objectagg" { 2 } else { 1 };
            let f = Aggregate::new(by_name(name).unwrap(), &vec![Arg::column(t.clone(), true); two], None, &env).unwrap();
            let mut state = f.state();
            for _ in 0..r.below(5) {
                if state.add(&f, &vec![first.clone(); two], &mut env).is_err() {
                    break;
                }
            }
            if let Ok(v) = state.finish(&f, &mut env) {
                assert!(v.is_of(&f.ty), "{name} of {first:?} gave {v:?}, not a {:?}", f.ty);
            }
        }
    }
}
