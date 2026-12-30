//! Rows, keys and the collations' weights are what they were (docs/databases/README.md, "What a release may write"): a row that can't be
//! read is a table lost, and a key that comes out otherwise is a row its index doesn't find.

use bytes::Bytes;
use kept_formats::{Kept, kept};
use mysql_types::codec::{KeyPart, Prefix, decode, decode_key, encode, encode_key, encode_pieces, key_holds_value};
use mysql_types::temporal::{MICROS, parse_datetime};
use mysql_types::{Collation, DateTime, Decimal, Json, Kind, Time, Type, Value};
use std::sync::Arc;

fn of(name: &str) -> Kept {
    kept(env!("CARGO_MANIFEST_DIR"), name)
}

fn moment(s: &str) -> DateTime {
    parse_datetime(s.as_bytes()).unwrap().value
}

fn decimal(s: &str) -> Decimal {
    Decimal::parse(s.as_bytes()).unwrap().0
}

fn document() -> Json {
    let list = vec![
        Json::Null, Json::Bool(false), Json::Bool(true), Json::Int(-5), Json::UInt(u64::MAX), Json::Double(0.1), Json::Decimal(decimal("-12.340")),
        Json::string("é\0"), Json::Date(moment("2024-02-29")), Json::Time(Time(-1_500_000)), Json::DateTime(moment("2024-02-29 01:02:03.000004")),
        Json::Opaque(252, Bytes::from_static(&[0, 255])), Json::Array(Vec::new()), Json::object(Vec::new()),
    ];
    // (A text longer than one byte says.)
    Json::object(vec![("list".into(), Json::Array(list)), ("b".into(), Json::string("x".repeat(300))), ("aa".into(), Json::Int(1))])
}

/// Every type a column can have, with values at its ends.
fn samples() -> Vec<(&'static str, Type, Vec<Value>)> {
    let ints = |v: &[i64]| v.iter().map(|&n| Value::Int(n)).collect::<Vec<_>>();
    let uints = |v: &[u64]| v.iter().map(|&n| Value::UInt(n)).collect::<Vec<_>>();
    let reals = |v: &[f64]| v.iter().map(|&n| Value::Real(n)).collect::<Vec<_>>();
    let decimals = |v: &[&str]| v.iter().map(|s| Value::Decimal(decimal(s))).collect::<Vec<_>>();
    let moments = |v: &[&str]| v.iter().map(|s| Value::DateTime(moment(s))).collect::<Vec<_>>();
    let texts = |v: &[&str]| v.iter().map(|s| Value::str(s)).collect::<Vec<_>>();
    let words = || texts(&["", " ", "a", "A ", "a\0", "\0\0", "Äß", "z e\u{301}", "中文", "😀"]);
    let collated = |name: &str| Collation::by_name(name).unwrap();
    let days = ["0000-00-00", "2024-00-00", "1000-01-01", "2024-02-29", "9999-12-31"];
    let seconds = ["0000-00-00 00:00:00", "2024-02-29 01:02:03", "9999-12-31 23:59:59"];
    let parts = ["2024-02-29 01:02:03.000001", "9999-12-31 23:59:59.999999"];
    let bit = |length| Type { length, ..Type::new(Kind::Bit) };
    let members = || (0..64).map(|i| format!("m{i}").into_bytes()).collect::<Vec<_>>();
    let mut all = vec![
        ("tinyint", Type::int(Kind::TinyInt, false), ints(&[-128, -1, 0, 127])),
        ("tinyint unsigned", Type::int(Kind::TinyInt, true), uints(&[0, 255])),
        ("smallint", Type::int(Kind::SmallInt, false), ints(&[-32_768, 32_767])),
        ("smallint unsigned", Type::int(Kind::SmallInt, true), uints(&[0, 65_535])),
        ("mediumint", Type::int(Kind::MediumInt, false), ints(&[-8_388_608, 8_388_607])),
        ("mediumint unsigned", Type::int(Kind::MediumInt, true), uints(&[0, 16_777_215])),
        ("int", Type::int(Kind::Int, false), ints(&[-2_147_483_648, 1, 2_147_483_647])),
        ("int unsigned", Type::int(Kind::Int, true), uints(&[0, 4_294_967_295])),
        ("bigint", Type::int(Kind::BigInt, false), ints(&[i64::MIN, -1, i64::MAX])),
        ("bigint unsigned", Type::int(Kind::BigInt, true), uints(&[0, u64::MAX])),
        ("float", Type::new(Kind::Float), reals(&[-1.5, 0.0, f64::from(0.1f32), f64::from(f32::MAX)])),
        ("double", Type::double(), reals(&[f64::MIN, -0.5, 0.0, 5e-324, 0.1, f64::MAX])),
        ("decimal(1,0)", Type::decimal(1, 0), decimals(&["-9", "0", "9"])),
        ("decimal(10,2)", Type::decimal(10, 2), decimals(&["-99999999.99", "-0.01", "0.00", "12.30"])),
        ("decimal(65,30)", Type::decimal(65, 30), decimals(&["-99999999999999999999999999999999999.999999999999999999999999999999", "0.000000000000000000000000000001"])),
        ("bit(1)", bit(1), uints(&[0, 1])),
        ("bit(17)", bit(17), uints(&[0, 0x1_ffff])),
        ("bit(64)", bit(64), uints(&[1, u64::MAX])),
        ("year", Type::new(Kind::Year), uints(&[0, 1901, 2155])),
        ("date", Type::new(Kind::Date), moments(&days)),
        ("time", Type::temporal(Kind::Time, 0), [-3_020_399, 0, 3_020_399].map(|s| Value::Time(Time(s * MICROS))).to_vec()),
        ("time(6)", Type::temporal(Kind::Time, 6), [-1, 1, 3_020_398_999_999].map(|t| Value::Time(Time(t))).to_vec()),
        ("datetime", Type::temporal(Kind::DateTime, 0), moments(&seconds)),
        ("datetime(6)", Type::temporal(Kind::DateTime, 6), moments(&parts)),
        ("timestamp", Type::temporal(Kind::Timestamp, 0), [0, 1, 2_147_483_647].map(|s| Value::Timestamp(s * MICROS)).to_vec()),
        ("timestamp(3)", Type::temporal(Kind::Timestamp, 3), [1_000, 1_700_000_000_123_000].map(Value::Timestamp).to_vec()),
        ("binary(3)", Type::string(Kind::Char, 3, Collation::BINARY), texts(&["\0\0\0", "ab\0"])),
        ("varbinary(300)", Type::varchar(300, Collation::BINARY), [words(), vec![Value::bytes(vec![255; 300])]].concat()),
        ("blob", Type::new(Kind::Text), texts(&["", "a\0b"])),
        ("enum", Type::members(Kind::Enum, members(), Collation::DEFAULT), uints(&[0, 1, 64])),
        ("set", Type::members(Kind::Set, members(), Collation::DEFAULT), uints(&[0, 5, u64::MAX])),
        ("latin1_swedish_ci", Type::varchar(20, collated("latin1_swedish_ci")), [&b""[..], b"a ", b"\xe9\xff", b"\0"].map(Value::bytes).to_vec()),
        ("utf16_general_ci", Type::varchar(20, collated("utf16_general_ci")), [&b""[..], b"\0a\0 ", b"\xd8\x3d\xde\0"].map(Value::bytes).to_vec()),
        ("json", Type::new(Kind::Json), vec![Value::Json(Arc::new(document().try_into().unwrap()))]),
    ];
    let collations = [
        "utf8mb4_0900_ai_ci", "utf8mb4_0900_as_ci", "utf8mb4_0900_as_cs", "utf8mb4_0900_bin", "utf8mb4_bin", "utf8mb4_general_ci", "utf8mb4_unicode_ci",
        "utf8mb4_unicode_520_ci", "utf8mb4_ja_0900_as_cs_ks",
    ];
    all.extend(collations.map(|c| (c, Type::varchar(20, collated(c)), words())));
    all
}

#[test]
fn a_row_with_every_type() {
    let with_null = |(_, t, all): (_, Type, Vec<Value>)| all.into_iter().chain([Value::Null]).map(move |v| (t.clone(), v));
    let (types, values): (Vec<_>, Vec<_>) = samples().into_iter().flat_map(with_null).unzip();
    let mut row = Vec::new();
    encode(&values, &types, &mut row);
    of("row").same(1, &row);
    assert_eq!(encode_pieces(&values, &types, 100).concat(), row);
    for (version, row) in of("row").all() {
        let (mut read, mut again) = (Vec::new(), Vec::new());
        // (With a column more than it was written with.)
        let longer: Vec<_> = types.iter().cloned().chain([Type::double()]).collect();
        decode(&row.clone().into(), &longer, &(0..longer.len()).collect::<Vec<_>>(), &mut read).unwrap();
        assert_eq!(read.pop(), Some(None));
        let read: Vec<Value> = read.into_iter().map(Option::unwrap).collect();
        assert_eq!(read, values, "version {version}");
        // Equal isn't the same: 1 and 1.0 are, in a document.
        encode(&read, &types, &mut again);
        assert!(version > 1 || again == row);
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// A line for each type and value: its key, and its key in a falling index; and a text's in an index of its first characters.
#[test]
fn keys_of_every_type() {
    let mut lines = Vec::new();
    for (name, ty, all) in samples().into_iter().filter(|(_, t, _)| t.kind != Kind::Json) {
        let text = matches!(ty.kind, Kind::Char | Kind::VarChar | Kind::Text);
        let prefixes = [Some(Prefix::Characters(2)), Some(Prefix::Weights(3))];
        for prefix in [None].into_iter().chain(prefixes.into_iter().filter(|_| text)) {
            for desc in [false, true] {
                let part = KeyPart { ty: ty.clone(), prefix, desc };
                for (n, v) in all.iter().chain([&Value::Null]).enumerate() {
                    let mut key = Vec::new();
                    encode_key(v, &part, &mut key).unwrap();
                    let which = match prefix {
                        None => "",
                        Some(Prefix::Characters(_)) => ", its first characters",
                        Some(Prefix::Weights(_)) => ", its first weights",
                    };
                    // Whether a query may take the column's value from the index: then no other release may have left it out.
                    let holds = if key_holds_value(&part) { ", held" } else { "" };
                    lines.push(format!("{name}{which}{holds}{}: value {n}: {}", if desc { ", falling" } else { "" }, hex(&key)));
                    if key_holds_value(&part) {
                        assert_eq!(decode_key(&mut &key[..], &part).unwrap().as_ref(), Some(v), "{name}");
                    }
                }
            }
        }
    }
    of("keys").same(1, lines.join("\n").as_bytes());
}

/// What of Unicode is asked: every letter and sign but the great blocks of the Chinese and the Korean, of which it's one in 61; and
/// pairs, as some languages have letters of two characters.
fn characters(all_chinese: bool) -> impl Iterator<Item = String> {
    let great = move |c: u32| match c {
        0x3400..0xa000 => !all_chinese,
        0xac00..0xd800 | 0x1_0000.. => true,
        _ => false,
    };
    let ones = (0..0x11_0000).filter(move |&c| !great(c) || c % 61 == 0).filter_map(char::from_u32).map(String::from);
    let letters = || ('a'..='z').chain("ʼ·łåñаеиоуыяґї".chars());
    let pairs = letters().flat_map(move |a| letters().map(move |b| format!("{a}{b}")));
    ones.chain(pairs).chain(["dzs", "DZS", "ddzs", "ccs", "かー", "カヽ", "e\u{301}\u{323}", "각", "क्ष"].map(String::from))
}

/// Every collation's keys, as a sum over all of them. A weight that changes is an index that doesn't find its rows, or has two of what is one.
#[test]
fn what_every_collation_weighs() {
    let all = Collation::all();
    let sum = |c: &Collation| {
        let mut sum = crc32fast::Hasher::new();
        let mut key = Vec::new();
        let chinese = ["_zh_", "_ja_"].iter().any(|l| c.name().contains(l));
        for text in characters(chinese) {
            key.clear();
            // (What the character set hasn't got is left out.)
            let mut bytes = Vec::new();
            if !text.chars().all(|ch| c.charset().push(ch, &mut bytes)) {
                continue;
            }
            c.sort_key(&bytes, &mut key);
            sum.update(&(key.len() as u32).to_le_bytes());
            sum.update(&key);
        }
        format!("{} {} {:08x}", c.id(), c.name(), sum.finalize())
    };
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut lines: Vec<(usize, String)> = std::thread::scope(|s| {
        let work = || std::iter::from_fn(|| Some(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)).filter(|i| *i < all.len())).map(|i| (i, sum(&all[i]))).collect::<Vec<_>>();
        let threads: Vec<_> = (0..threads).map(|_| s.spawn(work)).collect();
        threads.into_iter().flat_map(|t| t.join().unwrap()).collect()
    });
    lines.sort();
    of("collations").same(1, lines.into_iter().map(|l| l.1).collect::<Vec<_>>().join("\n").as_bytes());
}
