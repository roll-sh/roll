//! Replays what a MySQL 8.4.13 answered to the expressions of `tests/cases` (tools/record.py):
//! values, types, warnings and errors.
//!
//! `known.txt` lists what differs, a line each: `value|type|warning <tab> expression <tab> why`. It
//! may only shrink: a listed case that is right fails the test too. `ROLL_CASES=write` rewrites it, and
//! `ROLL_CASES=lengths` prints the column lengths that differ.

mod sql;

use mysql_types::agg::{self, Aggregate};
use mysql_types::env::SqlMode;
use mysql_types::func::Arg;
use mysql_types::{Env, Result, Type, Value};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

/// One case's outcome in the recording's words.
struct Outcome {
    /// `code flags collation length decimals`, or empty for an error.
    ty: String,
    value: String,
    warnings: String,
}

fn escape(b: &[u8]) -> String {
    let mut s = String::new();
    for &c in b {
        match c {
            b'\t' => s.push_str("\\t"),
            b'\n' => s.push_str("\\n"),
            b'\\' => s.push_str("\\\\"),
            32..127 => s.push(c as char),
            _ => write!(s, "\\x{c:02x}").unwrap(),
        }
    }
    s
}

/// The session tools/record.py makes.
fn session() -> Env {
    Env {
        zone: mysql_types::Zone::parse("+02:00").unwrap(),
        now_utc: 1_709_210_096_123_456,
        table: "t".into(),
        info: mysql_types::env::SessionInfo { version: "8.4.13".into(), user: "root@localhost".into(), ..Default::default() },
        ..Default::default()
    }
}

/// A case's value, its type, and whether it may be NULL.
fn run(expr: &str, env: &mut Env) -> Result<(Value, Type, bool)> {
    if let Some((over, column)) = expr.split_once(" @ ") {
        let (v, t, _) = run(column, env)?;
        env.warnings.clear();
        env.writing = false;
        let e = sql::parse_over(over, Some((v, t)), env)?;
        return Ok((e.eval(env)?, e.ty().clone(), e.nullable()));
    }
    let Some((what, from)) = expr.split_once(" <- ") else {
        let e = sql::parse(expr, env)?;
        return Ok((e.eval(env)?, e.ty().clone(), e.nullable()));
    };
    if let Some((call, ty)) = what.split_once("(c) ").or_else(|| what.split_once("(c,c) ")) {
        // An aggregate over values cast to a type.
        let rows = from.split(" | ").map(|v| sql::parse(&format!("cast({v} as {ty})"), env)).collect::<Result<Vec<_>>>()?;
        let mut arg = Arg::of(rows[0].ty().clone());
        // A UNION's column: strings as wide as the widest.
        arg.ty.length = rows.iter().map(|r| r.ty().length).max().unwrap();
        let args = vec![arg; if what.contains(",") && call == "json_objectagg" { 2 } else { 1 }];
        let f = Aggregate::new(agg::by_name(call).unwrap(), &args, None, env)?;
        let mut state = f.state();
        for r in &rows {
            let v = r.eval(env)?;
            state.add(&f, &vec![v; args.len()], env)?;
        }
        return Ok((state.finish(&f, env)?, f.ty.clone(), f.nullable));
    }
    // A value stored in a column.
    let column = sql::column_type(what.strip_prefix("loose ").unwrap_or(what))?;
    if what.starts_with("loose ") {
        env.mode = SqlMode { strict: false, no_zero_date: false, no_zero_in_date: false, error_for_division_by_zero: false, ..env.mode };
    }
    let e = sql::parse(from, env)?;
    env.writing = true;
    let v = e.eval(env)?;
    Ok((mysql_types::cast::store(&v, e.ty(), &column, "c", env)?, column, true))
}

fn ours(expr: &str) -> Outcome {
    let mut env = session();
    match run(expr, &mut env) {
        Err(e) => Outcome { ty: String::new(), value: format!("! {} {} {}", e.code, e.sqlstate(), escape(e.message.as_bytes())), warnings: String::new() },
        Ok((v, ty, nullable)) => {
            let w = if expr.contains(" <- ") && !expr.contains("(c") && !expr.contains(" @ ") { ty.column_wire(None) } else { ty.wire(None) };
            let flags = w.flags | !nullable as u16;
            let value = mysql_types::value::text(&v, &ty, &env.zone).map_or("NULL".into(), |b| format!("'{}'", escape(&b)));
            let warnings: Vec<String> = env.warnings.kept.iter().map(|w| format!("{:?} {} {}", w.level, w.code, escape(w.message.as_bytes()))).collect();
            Outcome { ty: format!("{} {} {} {} {}", w.code, flags, w.collation, w.length, w.decimals), value, warnings: warnings.join("; ") }
        }
    }
}

/// What of a column definition is compared: the code, UNSIGNED, the collation, the decimals.
/// Lengths and NOT NULL are counted, not demanded.
fn same_type(ours: &str, theirs: &str) -> bool {
    let numbers = |t: &str| t.split(' ').filter_map(|x| x.parse().ok()).collect::<Vec<u32>>();
    let (a, b) = (numbers(ours), numbers(theirs));
    // The server calls some texts of numbers, and dates, latin1 (8), which means nothing.
    a[0] == b[0] && a[1] & 32 == b[1] & 32 && (a[2] == b[2] || b[2] == 8) && a[4] == b[4]
}

/// JSON's conversion warnings name the column, which the engine knows and this test doesn't.
fn anonymous(warnings: &str) -> String {
    warnings.replace("from column cast_as_json at", "from column json at").replace("from column c at", "from column json at")
}

#[test]
fn answers_are_the_servers() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/cases");
    let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().path()).filter(|p| p.file_name().unwrap() != "known.txt").collect();
    files.sort();
    let known_path = dir.join("known.txt");
    let known: BTreeMap<(String, String), String> = std::fs::read_to_string(&known_path).unwrap_or_default().lines().filter(|l| !l.starts_with('#') && !l.is_empty()).map(|l| {
        let mut f = l.split('\t');
        let mut next = || f.next().unwrap_or("").to_string();
        ((next(), next()), next())
    }).collect();
    let mode = std::env::var("ROLL_CASES").unwrap_or_default();
    let (mut total, mut lengths, mut not_null) = (0, 0, 0);
    let mut off: Vec<(&str, String, String)> = Vec::new();
    let mut by_file = String::new();
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    for f in &files {
        let text = std::fs::read_to_string(f).unwrap();
        let cases: Vec<&str> = text.lines().filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
        let got: Vec<Outcome> = std::thread::scope(|s| {
            let parts: Vec<_> = cases.chunks(cases.len().div_ceil(threads).max(1)).map(|c| s.spawn(|| c.iter().map(|l| ours(l.split('\t').next().unwrap())).collect::<Vec<_>>())).collect();
            parts.into_iter().flat_map(|p| p.join().unwrap()).collect()
        });
        let before = off.len();
        for (line, o) in cases.iter().zip(got) {
            total += 1;
            let mut parts = line.split('\t');
            let (expr, answer) = (parts.next().unwrap(), parts.next().unwrap_or(""));
            if answer.starts_with('!') || answer.is_empty() {
                if o.value != anonymous(answer) {
                    off.push(("value", expr.into(), format!("theirs {answer} ours {}", o.value)));
                }
                continue;
            }
            let (value, warnings) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            let ty = &answer[2..];
            if o.value != value {
                off.push(("value", expr.into(), format!("theirs {value} ours {}", o.value)));
            }
            if o.ty.is_empty() {
                continue;
            }
            if !same_type(&o.ty, ty) {
                off.push(("type", expr.into(), format!("theirs {ty} ours {}", o.ty)));
            } else if o.ty.split(' ').nth(3) != ty.split(' ').nth(3) {
                lengths += 1;
                if mode == "lengths" {
                    println!("length: {expr}: theirs {ty} ours {}", o.ty);
                }
            }
            let null = |t: &str| t.split(' ').nth(1).and_then(|f| f.parse::<u32>().ok()).unwrap_or(0) & 1;
            not_null += (null(&o.ty) != null(ty)) as usize;
            // Only a claim of NOT NULL that is wrong can hurt.
            if null(&o.ty) == 1 && value == "NULL" {
                off.push(("type", expr.into(), "ours says NOT NULL of a NULL".into()));
            }
            if o.warnings != anonymous(warnings) {
                off.push(("warning", expr.into(), format!("theirs {warnings} ours {}", o.warnings)));
            }
        }
        let count = |k: &str| off[before..].iter().filter(|x| x.0 == k).count();
        writeln!(by_file, "{:<18} {:>5} cases, off: {:>4} values {:>4} types {:>4} warnings", f.file_name().unwrap().to_string_lossy(), cases.len(), count("value"), count("type"), count("warning")).unwrap();
    }
    println!("{by_file}{total} cases; besides: {lengths} lengths and {not_null} NOT NULL flags differ");
    if mode == "write" {
        let mut s = String::from("# What differs from the server's answers (tests/server.rs): kind, expression, how. It may only shrink.\n");
        for (k, e, how) in &off {
            writeln!(s, "{k}\t{e}\t{how}").unwrap();
        }
        std::fs::write(&known_path, s).unwrap();
        return;
    }
    let mut fresh = 0;
    for (k, e, how) in &off {
        if !known.contains_key(&(k.to_string(), e.clone())) {
            fresh += 1;
            if fresh <= 60 {
                println!("{k}: {e}\n    {how}");
            }
        }
    }
    let gone: Vec<_> = known.keys().filter(|(k, e)| !off.iter().any(|(a, b, _)| a == k && b == e)).collect();
    assert!(fresh == 0 && gone.is_empty(), "{fresh} cases differ; {} listed in known.txt don't any more: {:?}", gone.len(), gone.iter().take(20).collect::<Vec<_>>());
}
