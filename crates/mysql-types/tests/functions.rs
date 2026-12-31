//! What the functions answer that an index or a generated column may have. Both keep the answers: if one is another in a later release,
//! an index doesn't find its rows any more, or takes the same value twice (docs/databases/README.md, "What a release may write").
//!
//! `tests/functions/every.txt` has a sum of each function's answers to the values below, which never change either: new ones go to
//! a new list with sums of its own. `few.txt` has those of a part, which every pull request asks; the rest is in `pnpm test:mysql`.
//! `ROLL_ANSWERS=add` adds the functions that aren't there; `ROLL_ANSWERS=<file>` writes all answers into a file, to compare those of
//! two builds.

use mysql_types::codec::encode;
use mysql_types::func::{self, Arg, Call, Volatility};
use mysql_types::{Charset, Collation, DateTime, Decimal, Env, Json, Kind, Time, Type, Value, cast};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::PathBuf;
use std::sync::Arc;

type Given = (Type, Value);

fn text(s: &str) -> Given {
    (Type::varchar(60, Collation::DEFAULT), Value::bytes(s.as_bytes().to_vec()))
}

fn day() -> DateTime {
    DateTime::date(2024, 2, 29)
}

fn json(s: &str) -> Given {
    (Type::new(Kind::Json), Value::Json(Arc::new(Json::parse(s).unwrap().try_into().unwrap())))
}

/// All are asked by themselves; how many of the first also in pairs, in threes and in fours is [`EVERY`] or [`FEW`].
fn values() -> Vec<Given> {
    let int = |n| (Type::int(Kind::Int, false), Value::Int(n));
    let decimal = |n, scale| (Type::decimal(12, scale), Value::Decimal(Decimal::from_i128(n, scale)));
    let real = |r| (Type::double(), Value::Real(r));
    vec![
        int(2),
        text("Straße 1, été"),
        (Type::temporal(Kind::DateTime, 6), Value::DateTime(day().with_time(45_296_123_456))),
        text("a"),
        decimal(19_995, 3),
        real(4208670871.0 + 0.23828125),
        text("2024-02-29 12:34:56.789"),
        text("{\"a\": [1, 2.5, \"x\"]}"),
        text("$.a"),
        int(-7),
        text("%Y-%m-%d %H"),
        int(0),
        int(20_240_229),
        (Type::int(Kind::BigInt, true), Value::UInt(u64::MAX)),
        decimal(-5, 1),
        real(-1.2345678901234567e-10),
        real(2.5),
        (Type::new(Kind::Float), Value::Real(19.99f32 as f64)),
        text(""),
        text(" 12.5abc "),
        text("a,b,C"),
        text("192.168.1.10"),
        (Type::varchar(20, Collation::BINARY), Value::bytes(b"\0\xffAz".to_vec())),
        (Type::varchar(20, Collation::default_of(Charset::LATIN1)), Value::bytes(b"caf\xe9".to_vec())),
        (Type::new(Kind::Date), Value::DateTime(day())),
        (Type::temporal(Kind::Timestamp, 6), Value::Timestamp(1_709_210_096_123_456)),
        (Type::temporal(Kind::Time, 6), Value::Time(Time(-45_296_123_456))),
        (Type::new(Kind::Year), Value::UInt(2024)),
        (Type { length: 12, ..Type::new(Kind::Bit) }, Value::UInt(0xa41)),
        (Type::members(Kind::Enum, vec![b"x".to_vec(), b"Y".to_vec()], Collation::DEFAULT), Value::UInt(2)),
        (Type::members(Kind::Set, vec![b"x".to_vec(), b"y".to_vec()], Collation::DEFAULT), Value::UInt(3)),
        json("{\"b\": 1, \"a\": [1.5, \"é\", null]}"),
        json("[3, \"x\"]"),
        (Type::int(Kind::Int, false), Value::Null),
    ]
}

/// What functions are asked besides: those that take a word where the values above have none, a unit of time or how much of a document to
/// search; and those that hand on a number, as its text depends on where it's from.
fn asked_besides() -> Vec<(&'static str, As, Vec<Given>)> {
    let int = |n| (Type::int(Kind::Int, false), Value::Int(n));
    let units = "MICROSECOND SECOND MINUTE HOUR DAY WEEK MONTH QUARTER YEAR SECOND_MICROSECOND MINUTE_MICROSECOND MINUTE_SECOND HOUR_MICROSECOND \
        HOUR_SECOND HOUR_MINUTE DAY_MICROSECOND DAY_SECOND DAY_MINUTE DAY_HOUR YEAR_MONTH";
    let times = [
        (Type::temporal(Kind::DateTime, 6), Value::DateTime(day().with_time(45_296_123_456))), (Type::new(Kind::Date), Value::DateTime(day())),
        (Type::temporal(Kind::Time, 6), Value::Time(Time(-45_296_123_456))), text("2023-12-31 23:59:58.5"), int(20_240_131),
    ];
    let amounts = [int(-3), text("1 2:3"), (Type::decimal(5, 2), Value::Decimal(Decimal::from_i128(150, 2)))];
    let mut out = Vec::new();
    for unit in units.split_whitespace().map(text) {
        for at in &times {
            out.push(("extract", As::Constants, vec![unit.clone(), at.clone()]));
            out.extend(times.iter().map(|to| ("timestampdiff", As::Constants, vec![unit.clone(), at.clone(), to.clone()])));
            for n in &amounts {
                out.push(("date_add", As::Constants, vec![at.clone(), n.clone(), unit.clone()]));
                out.push(("date_sub", As::Constants, vec![at.clone(), n.clone(), unit.clone()]));
                out.push(("timestampadd", As::Constants, vec![unit.clone(), n.clone(), at.clone()]));
            }
        }
    }
    let documents = [json("{\"b\": 1, \"a\": [1.5, \"é\", null]}"), text("{\"a\": [\"x\", {\"b\": \"x\"}]}")];
    for d in &documents {
        for how in ["one", "all"].map(text) {
            out.extend(["x", "é", "%"].map(|w| ("json_search", As::Constants, vec![d.clone(), how.clone(), text(w)])));
            out.push(("json_contains_path", As::Constants, vec![d.clone(), how.clone(), text("$.a"), text("$.c")]));
        }
        for name in ["json_set", "json_insert", "json_replace", "json_array_append"] {
            out.extend(["$.a[0]", "$.c"].map(|at| (name, As::Constants, vec![d.clone(), text(at), int(5)])));
        }
        out.extend(["$.a[0]", "$.a[9]", "$.b[0]"].map(|at| ("json_array_insert", As::Constants, vec![d.clone(), text(at), int(5)])));
    }
    let (yes, no, null) = (int(1), int(0), (Type::int(Kind::Int, false), Value::Null));
    for number in [(Type::new(Kind::Float), Value::Real(19.99f32 as f64)), (Type::double(), Value::Real(-1.2345678901234567e-100))] {
        for beside in [&yes, &number, &null] {
            for name in ["if", "case"] {
                out.push((name, As::Columns, vec![yes.clone(), number.clone(), beside.clone()]));
                out.push((name, As::Columns, vec![no.clone(), beside.clone(), number.clone()]));
            }
            for name in ["ifnull", "coalesce", "greatest", "least", "nullif"] {
                out.push((name, As::Columns, vec![number.clone(), beside.clone()]));
            }
        }
    }
    out
}

/// These come from the system's library, whose last digits aren't the same on every machine: they are kept with 12.
const OF_THE_SYSTEM: &str = "sin cos tan cot asin acos atan atan2 exp ln log log2 log10 pow power degrees radians";

fn env() -> Env {
    Env { max_allowed_packet: 1 << 12, now_utc: 1_709_210_096_123_456, ..Env::default() }
}

/// What is kept of the call's answer, with its type, and as the text that another function makes of it: `CONCAT(NULLIF(d, 9))` can change
/// though NULLIF gives the same number. Or that there is none.
fn answer(call: Result<Call, mysql_types::Error>, given: &[&Given], rounds: bool) -> String {
    let its = call.and_then(|c| Ok((c.eval(&given.iter().map(|g| g.1.clone()).collect::<Vec<_>>(), &mut env())?, c.ty)));
    let Ok((v, ty)) = its else { return "error".into() };
    if let (true, Value::Real(r)) = (rounds, &v) {
        return format!("{:?} {r:.11e}", ty.kind);
    }
    let mut kept = Vec::new();
    if !ty.is_string() && !v.is_null() {
        kept.extend_from_slice(&cast::to_text(&v, &ty, &env()));
    }
    encode(&[v], std::slice::from_ref(&ty), &mut kept);
    kept.iter().fold(format!("{:?} {} {} ", ty.kind, ty.scale, ty.collation.name()), |mut s, b| { write!(s, "{b:02x}").unwrap(); s })
}

/// How an argument is given: as a column, or as a constant that the function knows from the beginning.
#[derive(Clone, Copy, PartialEq)]
enum As {
    Columns,
    /// The first a column, as in most indexes.
    ConstantsBeside,
    Constants,
}

fn args(given: &[&Given], how: As) -> Vec<Arg> {
    let constant = |i| how == As::Constants || how == As::ConstantsBeside && i > 0;
    given.iter().enumerate().map(|(i, (ty, v))| if constant(i) { Arg::constant(v.clone(), ty.clone()) } else { Arg::column(ty.clone(), true) }).collect()
}

fn ask(out: &mut String, name: &str, given: &[&Given], how: As, bound: &dyn Fn(Vec<Arg>) -> Result<Call, mysql_types::Error>) {
    let what: Vec<String> = given.iter().map(|g| format!("{:?}", g.1)).collect();
    let of = match how { As::Columns => "columns ", As::ConstantsBeside => "", As::Constants => "constants " };
    let rounds = OF_THE_SYSTEM.split_whitespace().any(|n| n == name);
    writeln!(out, "({of}{}) = {}", what.join(", "), answer(bound(args(given, how)), given, rounds)).unwrap();
}

/// All ways to take `n` of the first `of` values.
fn taken(all: &[Given], of: usize, n: usize) -> Vec<Vec<&Given>> {
    (0..n).fold(vec![vec![]], |done, _| done.into_iter().flat_map(|d| all[..of].iter().map(move |v| { let mut d = d.clone(); d.push(v); d })).collect())
}

const EVERY: [usize; 3] = [34, 9, 4];
const FEW: [usize; 3] = [9, 3, 2];

/// Every function that a definition takes, and every CAST, with a line for each answer.
fn answers(all: &[Given], [pairs, threes, fours]: [usize; 3]) -> BTreeMap<String, String> {
    let mut names: Vec<_> = func::all().filter(|(n, ..)| func::volatility(n) == Some(Volatility::Immutable) && !matches!(*n, "cast" | "convert using")).collect();
    names.sort();
    let besides = asked_besides();
    let of_function = |&(name, min, max): &(&str, usize, usize)| {
        let mut out = String::new();
        let bound = |args| func::resolve(name, args, &env());
        for n in min..=max.min(3.max(min)) {
            for given in taken(all, match n { 0 | 1 => all.len(), 2 => pairs, 3 => threes, _ => fours }, n) {
                ask(&mut out, name, &given, As::ConstantsBeside, &bound);
                if n == 2 {
                    ask(&mut out, name, &given, As::Columns, &bound);
                }
            }
        }
        let its_own: Vec<_> = besides.iter().filter(|(n, ..)| *n == name).collect();
        for (_, how, given) in its_own.iter().step_by(if pairs < all.len() { its_own.len().div_ceil(12).max(1) } else { 1 }) {
            ask(&mut out, name, &given.iter().collect::<Vec<_>>(), *how, &bound);
        }
        (name.to_string(), out)
    };
    let mut its: BTreeMap<String, String> = std::thread::scope(|s| {
        let parts: Vec<_> = names.chunks(names.len().div_ceil(8)).map(|part| s.spawn(move || part.iter().map(of_function).collect::<Vec<_>>())).collect();
        parts.into_iter().flat_map(|p| p.join().unwrap()).collect()
    });
    let char = |n, c| Type { length: n, ..Type::string(Kind::Char, n, c) };
    let types = [
        ("signed", Type::int(Kind::BigInt, false)), ("unsigned", Type::int(Kind::BigInt, true)), ("decimal(12, 3)", Type::decimal(12, 3)), ("double", Type::double()),
        ("float", Type::new(Kind::Float)), ("char", char(u32::MAX, Collation::DEFAULT)), ("char(5)", char(5, Collation::DEFAULT)), ("binary(5)", char(5, Collation::BINARY)),
        ("date", Type::new(Kind::Date)), ("datetime(3)", Type::temporal(Kind::DateTime, 3)), ("time(3)", Type::temporal(Kind::Time, 3)), ("year", Type::new(Kind::Year)), ("json", Type::new(Kind::Json)),
    ];
    for (name, ty) in types {
        let out = its.entry(format!("cast as {name}")).or_default();
        for v in all {
            ask(out, "cast", &[v], As::Columns, &|mut args| func::cast_to(args.remove(0), ty.clone(), &env()));
        }
    }
    for cs in [Charset::LATIN1, Charset::Utf8mb4, Charset::Utf16, Charset::Binary] {
        let out = its.entry(format!("convert using {}", cs.name())).or_default();
        for v in all {
            ask(out, "convert using", &[v], As::Columns, &|mut args| func::using(args.remove(0), cs, &env()));
        }
    }
    its
}

fn md5(s: &str) -> String {
    let given = (Type::string(Kind::LongText, u32::MAX, Collation::BINARY), Value::bytes(s.as_bytes().to_vec()));
    let env = &mut Env { max_allowed_packet: 1 << 30, ..Env::default() };
    match func::resolve("md5", vec![Arg::of(given.0)], env).unwrap().eval(&[given.1], env).unwrap() {
        Value::Bytes(b) => String::from_utf8(b.to_vec()).unwrap(),
        v => panic!("{v:?}"),
    }
}

#[test]
fn a_few_answers_that_an_index_keeps_are_as_they_were() {
    are_as_they_were("few.txt", FEW);
}

#[test]
fn every_answer_that_an_index_keeps_is_as_it_was() {
    are_as_they_were("every.txt", EVERY);
}

fn are_as_they_were(sums: &str, many: [usize; 3]) {
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/functions").join(sums);
    let mode = std::env::var("ROLL_ANSWERS").unwrap_or_default();
    let mut kept = std::fs::read_to_string(&file).unwrap_or_default();
    let mut known: BTreeMap<String, String> = kept.lines().map(|l| l.rsplit_once(' ').unwrap()).map(|(n, k)| (n.into(), k.into())).collect();
    let all = answers(&values(), many);
    if many == EVERY && !matches!(&mode[..], "" | "add") {
        std::fs::write(&mode, all.iter().fold(String::new(), |out, (name, its)| its.lines().fold(out, |out, l| out + name + l + "\n"))).unwrap();
    }
    let silent: Vec<&String> = all.iter().filter(|(_, its)| its.lines().all(|l| l.ends_with("= error"))).map(|(name, _)| name).collect();
    assert!(silent.is_empty(), "{silent:?} take none of these values: give them some of their own (`asked_besides`)");
    let (mut changed, mut new) = (Vec::new(), Vec::new());
    for (name, its) in &all {
        let sum = md5(its);
        match known.remove(name) {
            Some(was) if was == sum => {}
            Some(_) => changed.push(name),
            None if mode == "add" => writeln!(kept, "{name} {sum}").unwrap(),
            None => new.push(name),
        }
    }
    assert!(changed.is_empty(), "\nThese functions answer something else than when their sums were taken:\n\n    {changed:?}\n\n\
        Indexes and generated columns that customers have keep the old answers: a changed one finds no row there, or takes the same value twice.\n\
        1. Look at what has changed: run `cargo test -p mysql-types --test functions` with ROLL_ANSWERS=/tmp/before on the commit before and with ROLL_ANSWERS=/tmp/after here, and diff the two.\n\
        2. If it wasn't meant, repair the function.\n\
        3. If it was, indexes and stored columns with the function need a new version, and those of the old one have to be made anew before anything reads them\n   \
           (docs/databases/README.md, \"What a release may write\"). Only then change the sum in tests/functions/{sums}.\n\
        Only if nothing has changed but that errors have become answers, the sum alone may change: no row was kept with an error. An answer that\n   \
           becomes an error isn't harmless: its row can't be changed or deleted any more, as its old entry has to be worked out for that.\n");
    assert!(new.is_empty(), "{new:?}: new here, ROLL_ANSWERS=add writes their sums");
    assert!(known.is_empty(), "{:?}: indexes may have them, and they are gone", known.keys());
    if mode == "add" {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, kept).unwrap();
    }
}
