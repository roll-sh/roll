//! What a search structure may be made of (`exec::derive`): PostgreSQL's own IMMUTABLE functions and casts, computed again
//! by whoever reads first. So each of them has to give every session the same value, whatever its settings, though
//! pg_proc's IMMUTABLE doesn't promise that (age(timestamptz, timestamptz) counts days in the session's TimeZone). This
//! runs every one over sample values in two sessions with other settings; one that differs belongs in
//! `derive::FOLLOW_SETTINGS`, or its cast out of `derive::converts`.

mod common;

use common::{engine_session, open_store};
use pg_engine::exec::derive;
use pg_engine::session::Session;
use pg_engine::types::{DataType, Value};

/// A type and three of its values.
const SAMPLES: &[(&str, [&str; 3])] = &[
    ("boolean", ["true", "false", "true"]),
    ("smallint", ["1", "2", "3"]),
    ("integer", ["1", "2", "7"]),
    ("bigint", ["1", "2", "9"]),
    ("real", ["0.1", "2.5", "3"]),
    ("double precision", ["0.30000000000000004", "1.5", "2"]),
    ("numeric", ["1.5", "2.25", "100"]),
    ("oid", ["25", "1259", "11"]),
    ("text", ["word", "IST", "a\"B c"]),
    ("character varying", ["word", "UTC", "x y"]),
    ("character", ["ab", "IST", "q"]),
    ("name", ["word", "Abc", "IST"]),
    ("\"char\"", ["a", "b", "c"]),
    ("bytea", ["\\x0161", "\\x41", "\\x00ff"]),
    ("bit", ["1", "0", "1"]),
    ("bit varying", ["101", "1", "0011"]),
    ("date", ["2026-03-31", "2026-01-01", "2024-02-29"]),
    ("time without time zone", ["10:00", "23:59:59.5", "00:00"]),
    ("time with time zone", ["10:00+01", "23:00-05", "00:00+00"]),
    ("timestamp without time zone", ["2026-03-31 20:00", "2026-01-01 00:00", "2024-02-29 12:00"]),
    ("timestamp with time zone", ["2026-03-31 20:00+00", "2026-02-28 19:00+00", "2024-07-01 03:30+00"]),
    ("interval", ["1 day 02:03:04", "1 mon", "25:00:00"]),
    ("uuid", ["a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11", "018f4e5a-7b1c-7def-8a3b-1234567890ab", "00000000-0000-0000-0000-000000000000"]),
    ("json", ["{\"a\":1.5}", "[1,2]", "\"2026-01-01\""]),
    ("jsonb", ["{\"a\":1.5,\"d\":\"2026-01-01 10:00:00\"}", "[1,\"b\"]", "\"x\""]),
    ("jsonpath", ["$.a", "$.d.datetime().string()", "$[*] ? (@ > 1)"]),
    ("inet", ["10.0.0.1/24", "::1", "192.168.1.5"]),
    ("cidr", ["10.0.0.0/24", "::1/128", "192.168.0.0/16"]),
    ("macaddr", ["08:00:2b:01:02:03", "08:00:2b:01:02:04", "00:00:00:00:00:00"]),
    ("macaddr8", ["08:00:2b:01:02:03:04:05", "08:00:2b:01:02:04:04:05", "00:00:00:00:00:00:00:00"]),
    ("tsvector", ["'a':1 'b':2A", "'word':3", "'x':1,2"]),
    ("tsquery", ["a", "word & x", "b | c"]),
    ("point", ["(0.30000000000000004,1)", "(2,3)", "(0,0)"]),
    ("lseg", ["[(0,0),(1,1)]", "[(1,0),(2,5)]", "[(0,1),(1,0)]"]),
    ("path", ["((0,0),(1,1),(2,0))", "[(1,1),(2,2)]", "((0,0),(4,0),(4,4))"]),
    ("box", ["(1,1),(0,0)", "(3,3),(1,1)", "(9,9),(8,8)"]),
    ("polygon", ["((0,0),(1,1),(2,0))", "((0,0),(4,0),(4,4))", "((1,1),(2,2),(3,1))"]),
    ("line", ["{1,2,3}", "{0,1,2}", "{1,0,1}"]),
    ("circle", ["<(0,0),1>", "<(1,1),2>", "<(5,5),0.3>"]),
    ("int4range", ["[1,5)", "[3,9)", "empty"]),
    ("int8range", ["[1,5)", "[3,9)", "empty"]),
    ("numrange", ["[1.5,5)", "[3,9)", "empty"]),
    ("daterange", ["[2026-01-01,2026-02-01)", "[2026-01-15,)", "empty"]),
    ("tsrange", ["[2026-01-01 00:00,2026-02-01 00:00)", "[2026-01-15 00:00,)", "empty"]),
    ("tstzrange", ["[2026-01-01 00:00+00,2026-02-01 00:00+00)", "[2026-01-15 00:00+00,)", "empty"]),
    ("int4multirange", ["{[1,5)}", "{[3,9),[12,13)}", "{}"]),
    ("datemultirange", ["{[2026-01-01,2026-02-01)}", "{[2026-01-15,)}", "{}"]),
    ("tstzmultirange", ["{[2026-01-01 00:00+00,2026-02-01 00:00+00)}", "{}", "{[2026-01-15 00:00+00,)}"]),
    ("text[]", ["{a,b}", "{\"IST\",c}", "{}"]),
    ("integer[]", ["{1,2}", "{2,3}", "{}"]),
    ("timestamp with time zone[]", ["{2026-03-31 20:00+00}", "{}", "{2024-07-01 03:30+00}"]),
    ("double precision[]", ["{0.30000000000000004}", "{1}", "{}"]),
    ("regconfig", ["english", "simple", "german"]),
    ("regdictionary", ["simple", "english_stem", "simple"]),
    // (What stands for the polymorphic ones: types whose text or arithmetic follows a setting.)
    ("anyelement", ["2026-03-31 20:00+00", "2026-02-28 19:00+00", "2024-07-01 03:30+00"]),
    ("anyarray", ["{2026-03-31 20:00+00}", "{}", "{2024-07-01 03:30+00}"]),
    ("anyrange", ["[2026-01-01 00:00+00,2026-02-01 00:00+00)", "[2026-01-15 00:00+00,)", "empty"]),
    ("anymultirange", ["{[2026-01-01 00:00+00,2026-02-01 00:00+00)}", "{}", "{[2026-01-15 00:00+00,)}"]),
];

const SETTINGS: &str = "SET timezone = 'Asia/Kolkata'; SET intervalstyle = 'sql_standard'; SET extra_float_digits = -10; SET bytea_output = 'escape'; SET datestyle = 'German';
    SET timezone_abbreviations = 'India'; SET default_text_search_config = 'pg_catalog.german'; SET quote_all_identifiers = on; SET xmlbinary = 'hex'; SET xmloption = 'document'; SET array_nulls = off";

fn sample(ty: &str) -> Option<(&'static str, &'static [&'static str; 3])> {
    let as_ = match ty {
        "anynonarray" | "anycompatible" | "anycompatiblenonarray" => "anyelement",
        "anycompatiblearray" => "anyarray",
        "anycompatiblerange" => "anyrange",
        "anycompatiblemultirange" => "anymultirange",
        t => t,
    };
    let (name, vals) = SAMPLES.iter().find(|s| s.0 == as_)?;
    let of = match *name {
        "anyelement" => "timestamp with time zone",
        "anyarray" => "timestamp with time zone[]",
        "anyrange" => "tstzrange",
        "anymultirange" => "tstzmultirange",
        n => n,
    };
    Some((of, vals))
}

fn quoted(v: &str) -> String {
    format!("'{}'", v.replace('\'', "''"))
}

/// The values `sql` gives (not their text, which follows the settings), or its error's code.
fn values(s: &mut Session, sql: &str) -> String {
    match s.query(sql) {
        Ok(r) => format!("{:?}", r.last().map(|r| &r.rows)),
        Err(e) => e.code.to_string(),
    }
}

/// The rows of `sql`, whose columns are text.
fn listed(s: &mut Session, sql: &str) -> Vec<Vec<String>> {
    let text = |v: &Value| match v {
        Value::Text(t) => t.to_string(),
        v => panic!("{v:?}"),
    };
    let r = s.query(sql).unwrap_or_else(|e| panic!("{}", e.message));
    r.last().unwrap().rows.iter().map(|r| r.iter().map(text).collect()).collect()
}

fn on_thread(f: impl FnOnce() + Send + 'static) {
    let run = move || {
        pg_engine::stack::set_limit(60 << 20);
        f()
    };
    std::thread::Builder::new().stack_size(64 << 20).spawn(run).unwrap().join().unwrap();
}

/// Two sessions, one with other settings.
fn sessions(dirs: &[tempfile::TempDir; 2]) -> (Session, Session) {
    let [plain, mut other] = dirs.each_ref().map(|d| engine_session(open_store(d.path()), "b"));
    for q in SETTINGS.split(';') {
        other.query(q.trim()).unwrap_or_else(|e| panic!("{q}: {}", e.message));
    }
    (plain, other)
}

#[test]
fn an_immutable_function_a_structure_may_use_follows_no_setting() {
    on_thread(|| {
        let dirs = [(); 2].map(|_| tempfile::tempdir().unwrap());
        let (mut plain, mut other) = sessions(&dirs);
        let all = listed(
            &mut plain,
            "SELECT p.oid::text, quote_ident(p.proname), (p.provariadic <> 0)::text, array_to_string(array(SELECT format_type(x, NULL) FROM unnest(p.proargtypes) WITH ORDINALITY u(x, o) ORDER BY o), ';')
             FROM pg_proc p WHERE p.provolatile = 'i' AND p.prokind = 'f' AND p.pronamespace = 'pg_catalog'::regnamespace AND p.oid < 16384 AND p.pronargs > 0
               AND format_type(p.prorettype, NULL) NOT IN ('internal', 'cstring', 'trigger', 'void') ORDER BY p.oid",
        );
        let (mut follow, mut tried) = (Vec::new(), 0);
        for f in &all {
            let [oid, name, variadic, args] = &f[..] else { panic!("{f:?}") };
            let Some(args) = args.split(';').map(sample).collect::<Option<Vec<_>>>() else { continue };
            let mut ran = false;
            let differs = (0..9usize).any(|k| {
                let last = args.len() - 1;
                let arg = |(i, (ty, vals)): (usize, &(&str, &[&str; 3]))| {
                    let v = vals[if i % 2 == 0 { k % 3 } else { k / 3 }];
                    let spread = if i == last && variadic == "true" { "VARIADIC " } else { "" };
                    format!("{spread}{}::{ty}", quoted(v))
                };
                let list: Vec<String> = args.iter().enumerate().map(arg).collect();
                let sql = format!("SELECT pg_catalog.{name}({})", list.join(", "));
                let (a, b) = (values(&mut plain, &sql), values(&mut other, &sql));
                ran |= a.starts_with("Some");
                a != b
            });
            tried += usize::from(ran);
            if differs {
                follow.push((oid.parse::<u32>().unwrap(), name.clone(), args.iter().map(|a| a.0).collect::<Vec<_>>().join(", ")));
            }
        }
        // (So that a change of the list's query doesn't leave nothing to try.)
        assert!(tried > 1000, "{tried} of {} functions ran", all.len());
        let used: Vec<_> = follow.iter().filter(|f| derive::immutable_oid(f.0)).collect();
        assert!(used.is_empty(), "these follow a setting and may be used: {used:#?}");
        assert!(follow.iter().any(|f| f.0 == 1199), "age(timestamptz, timestamptz) follows TimeZone: {follow:?}");
    });
}

#[test]
fn a_cast_a_structure_may_use_follows_no_setting() {
    on_thread(|| {
        let dirs = [(); 2].map(|_| tempfile::tempdir().unwrap());
        let (mut plain, mut other) = sessions(&dirs);
        let ty = |n: &str| match n.strip_suffix("[]") {
            Some(e) => DataType::from_name(e).map(|e| DataType::Array(Box::new(e))),
            None => DataType::from_name(n.trim_matches('"')),
        };
        let (mut follow, mut tried) = (Vec::new(), 0);
        for (from, vals) in SAMPLES {
            for (to, _) in SAMPLES {
                let (Some(a), Some(b)) = (ty(from), ty(to)) else { continue };
                if from == to || !derive::converts(&a, &b) {
                    continue;
                }
                for v in *vals {
                    let sql = format!("SELECT ({}::{from})::{to}", quoted(v));
                    let (x, y) = (values(&mut plain, &sql), values(&mut other, &sql));
                    tried += usize::from(x.starts_with("Some"));
                    if x != y {
                        follow.push(format!("{sql}: {x}, {y}"));
                    }
                }
            }
        }
        assert!(tried > 150, "{tried} casts ran");
        assert!(follow.is_empty(), "{follow:#?}");
    });
}
