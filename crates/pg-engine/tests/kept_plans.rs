//! Simple queries that differ only in their literals run with a plan kept for their template
//! (`session::litplan`): the same rows and errors as planning each alone, while the plan
//! fits (debug builds check every use against the query's own plan).

mod common;

use common::{engine_session, open_store};
use pg_engine::session::Session;
use pg_engine::types::Value;

fn one(s: &mut pg_engine::session::Session, sql: &str) -> Option<Value> {
    let r = s.query(sql).unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    r.last().and_then(|q| q.rows.first()).map(|row| row[0].clone())
}

#[test]
fn kept_plans_follow_values_sizes_and_ddl() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "kept");
    s.query("CREATE TABLE t (id int PRIMARY KEY, v int NOT NULL DEFAULT 0, c int)").unwrap();
    s.query("INSERT INTO t SELECT g, 0, g % 7 FROM generate_series(1, 50) g").unwrap();
    for i in 1..=50 {
        s.query(&format!("UPDATE t SET v = v + {i} WHERE id = {i}")).unwrap();
        s.query(&format!("UPDATE t SET v = v + -{i} WHERE id = {}", 51 - i)).unwrap();
    }
    for i in 1..=50 {
        assert_eq!(one(&mut s, &format!("SELECT v FROM t WHERE id = {i}")), Some(Value::Int4(2 * i - 51)));
    }
    let used = s.kept_plan_uses();
    assert!(used > 100, "kept plans used {used} times");
    // A growing table: planned again as its size changes.
    for i in 51..=2000 {
        s.query(&format!("INSERT INTO t (id, c) VALUES ({i}, {})", i % 7)).unwrap();
    }
    assert_eq!(one(&mut s, "SELECT v FROM t WHERE id = 1999"), Some(Value::Int4(0)));
    // Errors as each query alone gives them.
    assert!(s.query("UPDATE t SET v = v + 2147483000 WHERE id = 1").is_ok());
    let e = s.query("UPDATE t SET v = v + 2147483001 WHERE id = 1").unwrap_err();
    assert!(e.message.contains("integer out of range"), "{e:?}");
    // DDL: no unique index any more.
    s.query("ALTER TABLE t DROP CONSTRAINT t_pkey").unwrap();
    assert_eq!(one(&mut s, "SELECT v FROM t WHERE id = 7"), Some(Value::Int4(-37)));
    assert_eq!(one(&mut s, "SELECT v FROM t WHERE id = 8"), Some(Value::Int4(-35)));
}

/// A string stored in a text column, or compared with one, is a parameter as a number is.
#[test]
fn kept_plans_serve_any_text() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "kept");
    s.query("CREATE TABLE t (id int PRIMARY KEY, b text UNIQUE, c varchar(4), d date)").unwrap();
    for i in 0..60 {
        s.query(&format!("INSERT INTO t (b, id, c) VALUES ('it''s {i}', {i}, 'v')")).unwrap();
        s.query(&format!("UPDATE t SET b = 'x{i} ' WHERE b = 'it''s {i}'")).unwrap();
        assert_eq!(one(&mut s, &format!("SELECT id FROM t WHERE b = 'x{i} '")), Some(Value::Int4(i)));
        assert_eq!(one(&mut s, &format!("SELECT id FROM t WHERE b = 'x{i}'")), None);
    }
    assert!(s.kept_plan_uses() > 220, "used {} times", s.kept_plan_uses());
    // Another type's string is read as that type, and says so when it can't be.
    for i in 1..9 {
        s.query(&format!("INSERT INTO t VALUES ({}, 'd{i}', 'ab{i}', '2026-12-0{i}')", 100 + i)).unwrap();
    }
    let e = s.query("INSERT INTO t VALUES (200, 'e', 'abcde', '2026-12-01')").unwrap_err();
    assert!(e.message.contains("too long"), "{e:?}");
    let e = s.query("INSERT INTO t VALUES (200, 'e', 'a', '2026-13-01')").unwrap_err();
    assert!(e.message.contains("out of range"), "{e:?}");
    assert_eq!(one(&mut s, "SELECT count(*) FROM t WHERE d = '2026-12-08' AND c = 'ab8' AND b = 'd8'"), Some(Value::Int8(1)));
}

/// A string for a column of any plain type too: it is read as that type first, with its length, under the settings and at the time of
/// its own statement. One the type refuses is refused as it always was, and the plan is still there after it.
#[test]
fn kept_plans_serve_strings_of_other_types() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "kept");
    let day = |i: i32| format!("2026-01-{:02}", 1 + i % 28);
    type Make = fn(i32) -> String;
    // (Type, a value by number, one it refuses and what it says.)
    let kinds: [(&str, Make, &str, &str); 9] = [
        ("varchar", |i| format!("x{i} "), "", ""),
        ("varchar(6)", |i| format!("x{i}"), "toolong", "22001"),
        ("char(6)", |i| format!("x{i}"), "toolong", "22001"),
        ("date", |i| format!("{}-02-03", 2000 + i), "2026-02-30", "22008"),
        ("timestamptz(0)", |i| format!("2026-01-02 03:00:{:02}.4+00", i % 60), "soon", "22007"),
        ("uuid", |i| format!("00000000-0000-0000-0000-{i:012}"), "0-0", "22P02"),
        ("numeric(6,2)", |i| format!("{i}.004"), "10000", "22003"),
        ("jsonb", |i| format!("{{\"a\": {i}}}"), "{a}", "22P02"),
        ("boolean", |i| ["yes", "off"][i as usize % 2].into(), "maybe", "22P02"),
    ];
    for (n, (ty, make, bad, says)) in kinds.iter().enumerate() {
        s.query(&format!("CREATE TABLE k{n} (id int PRIMARY KEY, v {ty}); CREATE TABLE r{n} (LIKE k{n})")).unwrap();
        let before = s.kept_plan_uses();
        for i in 0..40 {
            s.query(&format!("INSERT INTO k{n} VALUES ({i}, '{}')", make(i))).unwrap();
            s.query(&format!("UPDATE k{n} SET v = '{}' WHERE id = {}", make(i + 1), i / 2)).unwrap();
            if i == 20 && !bad.is_empty() {
                for q in [format!("INSERT INTO k{n} VALUES (99, '{bad}')"), format!("UPDATE k{n} SET v = '{bad}' WHERE id = 1")] {
                    assert_eq!(s.query(&q).unwrap_err().code, *says, "{ty}: {q}");
                }
            }
        }
        let used = s.kept_plan_uses() - before;
        assert!(used > 65, "{ty}: used {used} times");
        // (The same through a cast that was written, which no plan is kept for.)
        for i in 0..40 {
            let last = if 2 * i + 1 < 40 { 2 * i + 2 } else { i };
            s.query(&format!("INSERT INTO r{n} SELECT {i}, CAST(CAST('{}' AS text) AS {ty})", make(last))).unwrap();
        }
        assert_eq!(one(&mut s, &format!("SELECT count(*) FROM k{n} JOIN r{n} USING (id) WHERE k{n}.v::text = r{n}.v::text")), Some(Value::Int8(40)), "{ty}");
    }
    // The settings and the clock of each statement.
    s.query("CREATE TABLE c (id int, at timestamptz, d date)").unwrap();
    for i in 0..20 {
        s.query(&format!("INSERT INTO c VALUES ({i}, 'now', '{}')", day(i))).unwrap();
    }
    assert_eq!(one(&mut s, "SELECT count(DISTINCT at) FROM c"), Some(Value::Int8(20)));
    s.query("SET datestyle = 'sql, dmy'; INSERT INTO c VALUES (50, 'now', '2/1/2026')").unwrap();
    assert_eq!(one(&mut s, "SELECT count(*) FROM c WHERE id = 50 AND d = make_date(2026, 1, 2)"), Some(Value::Int8(1)));
}

/// A literal stored in a column of another type is a parameter of that type too: a number (also through a cast to the type), an array's
/// text, in every row of an INSERT and in an ON CONFLICT's SET. What the type refuses is refused as it always was; a number that is
/// compared keeps its own type.
#[test]
fn kept_plans_serve_stored_literals_of_every_form() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "kept");
    type Make = fn(i32) -> String;
    // (Type, a literal by number, one it refuses and what it says.)
    let kinds: [(&str, Make, &str, &str); 16] = [
        ("bigint", |i| format!("{}", i64::from(i) * 3_000_000_000 - 9), "9223372036854775808", "22003"),
        ("bigint", |i| format!("{i}.5"), "1e30", "22003"),
        ("smallint", |i| format!("-{i}"), "40000", "22003"),
        ("integer", |i| format!("{i}.5"), "3000000000", "22003"),
        ("real", |i| format!("{i}.1"), "1e50", "22003"),
        ("double precision", |i| format!("{i}"), "1e400", "22003"),
        ("numeric", |i| format!("{i}"), "", ""),
        ("numeric(6,2)", |i| format!("{i}.005"), "10000", "22003"),
        ("numeric(6,2)", |i| format!("-{i}"), "-9999.999", "22003"),
        ("bigint", |i| format!("{i}::bigint"), "'x'::bigint", "22P02"),
        ("jsonb", |i| format!("'[{i}]'::jsonb"), "'['::jsonb", "22P02"),
        ("date", |i| format!("'{}-02-03'::date", 2000 + i), "'2026-02-30'::date", "22008"),
        ("varchar(4)", |i| format!("'x{i}'::varchar"), "'toolong'::varchar", "22001"),
        ("integer[]", |i| format!("'{{1,{i},null}}'"), "'{1,x}'", "22P02"),
        ("text[]", |i| format!("'{{\"a {i}\",b}}'::text[]"), "'{a'::text[]", "22P02"),
        ("numeric[]", |i| format!("'{{{i}.50}}'"), "", ""),
    ];
    for (n, (ty, make, bad, says)) in kinds.iter().enumerate() {
        s.query(&format!("CREATE TABLE k{n} (id bigint PRIMARY KEY, v {ty}); CREATE TABLE r{n} (LIKE k{n})")).unwrap();
        let before = s.kept_plan_uses();
        for i in 0..40 {
            let (a, b, c) = (make(i), make(i + 1), make(i + 2));
            s.query(&format!("INSERT INTO k{n} VALUES ({i}, {a})")).unwrap();
            s.query(&format!("UPDATE k{n} SET v = {b} WHERE id = {i}")).unwrap();
            s.query(&format!("INSERT INTO k{n} (v, id) VALUES ({a}, {}), ({b}, {}), ({c}, {})", 100 + i, 200 + i, 300 + i)).unwrap();
            s.query(&format!("INSERT INTO k{n} VALUES ({}, {a}) ON CONFLICT DO NOTHING", 100 + i)).unwrap();
            s.query(&format!("INSERT INTO k{n} VALUES ({}, {a}) ON CONFLICT (id) DO UPDATE SET v = {c}", 200 + i)).unwrap();
            if i == 20 && !bad.is_empty() {
                let refused = [
                    format!("INSERT INTO k{n} VALUES (999, {bad})"),
                    format!("UPDATE k{n} SET v = {bad} WHERE id = 1"),
                    format!("INSERT INTO k{n} (v, id) VALUES ({a}, 997), ({bad}, 998), ({c}, 999)"),
                    format!("INSERT INTO k{n} VALUES (200, {a}) ON CONFLICT (id) DO UPDATE SET v = {bad}"),
                ];
                for q in refused {
                    assert_eq!(s.query(&q).unwrap_err().code, *says, "{ty}: {q}");
                }
            }
        }
        let used = s.kept_plan_uses() - before;
        assert!(used >= 180, "{ty}: used {used} times");
        // (The same by a SELECT, which no plan is kept for.)
        for (from, by) in [(0, 1), (100, 0), (200, 2), (300, 2)] {
            for i in 0..40 {
                s.query(&format!("INSERT INTO r{n} SELECT {}, {}", from + i, make(i + by))).unwrap();
            }
        }
        let same = format!("SELECT count(*) FROM k{n} k FULL JOIN r{n} r USING (id) WHERE k.v::text = r.v::text");
        assert_eq!(one(&mut s, &same), Some(Value::Int8(160)), "{ty}");
        assert_eq!(one(&mut s, &format!("SELECT count(*) FROM k{n}")), Some(Value::Int8(160)), "{ty}");
    }
    s.query("CREATE TABLE c (a int PRIMARY KEY, b bigint); INSERT INTO c SELECT g, g FROM generate_series(1, 50) g").unwrap();
    for i in 1..20 {
        s.query(&format!("UPDATE c SET b = {i}.6 WHERE a = {i}")).unwrap();
        assert_eq!(one(&mut s, &format!("SELECT b FROM c WHERE a = {i}")), Some(Value::Int8(i + 1)));
    }
    s.query("UPDATE c SET b = 0 WHERE a = 5.4; UPDATE c SET b = 0 WHERE a = 5000000000").unwrap();
    assert_eq!(one(&mut s, "SELECT count(*) FROM c WHERE b = 0"), Some(Value::Int8(0)));
}

/// A row of ten values and more, and ten rows and more, keep a plan as others do. (Before, the first parameter was found in the tenth's
/// name, and no plan was ever the same as the query's.) INSERTs of ever other numbers of rows too, as many as there is
/// room for.
#[test]
fn kept_plans_have_ten_parameters_and_more() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "kept");
    let cols = |f: &dyn Fn(usize) -> String| (0..14).map(f).collect::<Vec<_>>().join(", ");
    s.query(&format!("CREATE TABLE w ({}); CREATE TABLE m (a bigint, b text)", cols(&|i| format!("c{i} {}", if i % 2 == 0 { "int" } else { "text" })))).unwrap();
    let before = s.kept_plan_uses();
    for k in 0..30usize {
        s.query(&format!("INSERT INTO w VALUES ({})", cols(&|i| if i % 2 == 0 { format!("{}", k * 100 + i) } else { format!("'${i} {k}'") }))).unwrap();
    }
    assert!(s.kept_plan_uses() - before >= 27, "used {} times", s.kept_plan_uses() - before);
    assert_eq!(one(&mut s, "SELECT count(*) FROM w WHERE c12 = c0 + 12 AND c13 = '$13 ' || c0 / 100 AND c1 = '$1 ' || c0 / 100"), Some(Value::Int8(30)));
    let mut n = 0;
    let mut insert = |s: &mut pg_engine::session::Session, size: usize| {
        let rows: Vec<String> = (n..n + size).map(|i| format!("({i}, 'r{i}')")).collect();
        s.query(&format!("INSERT INTO m VALUES {}", rows.join(", "))).unwrap();
        n += size;
    };
    // (Sizes that have room together; then more than that, of which those that came first stay and no others are made for nothing.)
    for (sizes, used, made) in [(10..40, 85, 30), (10..120, 160, 20)] {
        let before = (s.kept_plan_uses(), s.kept_plans_made());
        for _ in 0..5 {
            sizes.clone().for_each(|size| insert(&mut s, size));
        }
        let (u, m) = (s.kept_plan_uses() - before.0, s.kept_plans_made() - before.1);
        assert!(u >= used && m <= made, "{sizes:?}: used {u} times, made {m}");
    }
    // (Those not used any more go in time.)
    (0..2100).for_each(|_| insert(&mut s, 1));
    let before = s.kept_plan_uses();
    (0..8).for_each(|_| insert(&mut s, 110));
    assert!(s.kept_plan_uses() >= before + 5, "a size that came late: used {} times", s.kept_plan_uses() - before);
    assert_eq!(one(&mut s, "SELECT count(*) FROM m"), Some(Value::Int8(n as i64)));
    assert_eq!(one(&mut s, "SELECT count(*) FROM m WHERE b = 'r' || a"), Some(Value::Int8(n as i64)));
    assert_eq!(one(&mut s, "SELECT count(DISTINCT a) FROM m"), Some(Value::Int8(n as i64)));
}

/// A cast to a type of another schema with a built-in one's name is to that one; a value for an array's element is no array.
#[test]
fn a_cast_by_name_is_to_the_type_it_names() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "kept");
    s.query("CREATE SCHEMA o; CREATE DOMAIN o.date AS text; CREATE TABLE d (v date, t text); CREATE TABLE a (v int[])").unwrap();
    for i in 1..9 {
        s.query(&format!("INSERT INTO d VALUES ('2026-01-0{i}'::date, 'x'::date::text)")).unwrap_err();
        s.query(&format!("INSERT INTO d VALUES ('2026-01-0{i}'::date, 'a')")).unwrap();
        s.query(&format!("INSERT INTO d (t) VALUES ('{i}'::o.date)")).unwrap();
        s.query(&format!("INSERT INTO a (v[2]) VALUES ({i})")).unwrap();
    }
    assert_eq!(one(&mut s, "SELECT count(DISTINCT v) FROM d"), Some(Value::Int8(8)));
    assert_eq!(one(&mut s, "SELECT count(*) FROM d WHERE t BETWEEN '1' AND '8'"), Some(Value::Int8(8)));
    assert_eq!(one(&mut s, "SELECT sum(v[2]) FROM a"), Some(Value::Int8(36)));
}

/// 'now' and its like are read by the clock: by each simple statement and each Parse, however often its text comes.
#[test]
fn a_literal_read_by_the_clock_is_in_no_kept_plan() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "kept");
    s.query("CREATE DOMAIN dt AS timestamptz; CREATE TABLE c (at timestamptz, k int, a timestamptz[], r tstzrange, d dt)").unwrap();
    let wait = || std::thread::sleep(std::time::Duration::from_millis(2));
    let times = |s: &mut pg_engine::session::Session, what: &str, want: i64, run: &mut dyn FnMut(&mut pg_engine::session::Session, usize)| {
        s.query("TRUNCATE c").unwrap();
        for i in 0..12 {
            run(s, i);
            wait();
        }
        let n = one(s, "SELECT count(DISTINCT coalesce(at, a[1], lower(r), d)) FROM c");
        assert_eq!(n, Some(Value::Int8(want)), "{what}");
    };
    let values = [
        ("at", "'now'"), ("at", "'now'::timestamptz"), ("at", "CAST(' NOW ' AS timestamptz)"), ("at", "timestamptz 'now'"), ("a", "'{now}'"), ("a", "'{now}'::timestamptz[]"),
        ("r", "'[now,]'"), ("d", "'now'"), ("d", "'now'::dt"),
    ];
    for (col, v) in values {
        times(&mut s, &format!("simple, {v}"), 12, &mut |s, i| drop(s.query(&format!("INSERT INTO c (k, {col}) VALUES ({i}, {v})")).unwrap()));
        let sql = format!("INSERT INTO c (k, {col}) VALUES ($1, {v})");
        times(&mut s, &format!("each Parse, {v}"), 12, &mut |s, i| drop(ext(s, "", &sql, &[Some(&i.to_string())]).unwrap()));
    }
    s.query("INSERT INTO c (k) VALUES (1)").unwrap();
    times(&mut s, "UPDATE", 12, &mut |s, i| {
        s.query(&format!("INSERT INTO c (k) VALUES ({i})")).unwrap();
        s.query(&format!("UPDATE c SET at = 'now'::timestamptz WHERE k = {i}")).unwrap();
    });
}

/// A text prepared twice, under two settings: each statement keeps the date it read.
#[test]
fn a_text_prepared_twice_has_its_own_dates_each_time() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "kept");
    s.query("CREATE TABLE n (d date, k int)").unwrap();
    let sql = "INSERT INTO n VALUES ('2/1/2026', $1)";
    for other in ["b", ""] {
        s.query("TRUNCATE n; SET datestyle = 'iso, mdy'").unwrap();
        ext(&mut s, "a", sql, &[Some("1")]).unwrap();
        s.query("SET datestyle = 'iso, dmy'").unwrap();
        for _ in 0..8 {
            ext(&mut s, other, sql, &[Some("2")]).unwrap();
            ext(&mut s, "a", "", &[Some("1")]).unwrap();
        }
        assert_eq!(one(&mut s, "SELECT count(*) FROM n WHERE d = CASE k WHEN 1 THEN date '2026-02-01' ELSE date '2026-01-02' END"), Some(Value::Int8(17)), "beside {other:?}");
        s.query("DEALLOCATE ALL").unwrap();
    }
}

/// Around a clock change a local time isn't in the order of its instant: a comparison with a timestamptz leaves out no partition that has
/// a row for it. (18.6 does lose some: its bounds are instants, and a skipped local time is one after the change.)
#[test]
fn no_partition_with_a_matching_row_goes_around_a_clock_change() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "kept");
    // The zone, the day it changes, and the local hours the partitions begin at.
    for (zone, day) in [("America/New_York", "2026-03-08"), ("America/New_York", "2026-11-01"), ("America/Havana", "2026-03-08"), ("America/Havana", "2026-11-01"),
        ("Australia/Lord_Howe", "2026-10-04"), ("Pacific/Apia", "2011-12-30"), ("Pacific/Apia", "2011-12-31"), ("UTC", "2026-01-01")] {
        for ty in ["timestamp", "timestamptz", "date"] {
            let hours = if ty == "date" { "-48, -24, 0, 24, 48" } else { "-48, -24, 0, 1, 2, 3, 24, 48" };
            s.query(&format!("DROP TABLE IF EXISTS p; SET timezone = '{zone}'; CREATE TABLE p (at {ty}) PARTITION BY RANGE (at); CREATE TABLE pd PARTITION OF p DEFAULT")).unwrap();
            // (Two hours can be one instant.)
            let r = s.query(&format!("SELECT at::text FROM (SELECT DISTINCT (timestamp '{day}' + h * interval '1 hour')::{ty} AS at FROM unnest(ARRAY[{hours}]) h) q ORDER BY q.at")).unwrap();
            let bounds: Vec<String> = r.last().unwrap().rows.iter().map(|r| if let Value::Text(t) = &r[0] { t.to_string() } else { panic!("a bound: {:?}", r[0]) }).collect();
            for (i, w) in bounds.windows(2).enumerate() {
                s.query(&format!("CREATE TABLE p{i} PARTITION OF p FOR VALUES FROM ('{}') TO ('{}')", w[0], w[1])).unwrap();
            }
            s.query(&format!("INSERT INTO p SELECT (timestamp '{day}' + g * interval '30 minutes')::{ty} FROM generate_series(-100, 100) g")).unwrap();
            for h in [-25, -24, -2, -1, 0, 1, 2, 3, 4, 23, 24, 25] {
                for op in ["<", "<=", "=", ">=", ">"] {
                    for other in ["timestamptz", "date", "timestamp"] {
                        let mut count = |on: &str| one(&mut s, &format!("SET enable_partition_pruning = {on}; SELECT count(*) FROM p WHERE at {op} (timestamp '{day}' + interval '{h} hours')::{other}"));
                        assert_eq!(count("on"), count("off"), "{ty} {op} {other} of {day} and {h} h in {zone}");
                    }
                }
            }
        }
    }
}

/// A text that differs in every query makes few plans to keep, not one each; a text that comes again finds its plan again soon, and
/// one that comes in between keeps its own.
#[test]
fn texts_that_never_come_again_keep_no_plans() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "kept");
    // (A string for a domain is a constant of the plan.)
    s.query("CREATE DOMAIN d AS varchar; CREATE TABLE t (id int, b d)").unwrap();
    let mut n = 0;
    // How many of `k` queries ran a kept plan, and how many plans were made meanwhile.
    let mut run = |k: usize, text: &dyn Fn(usize) -> String| {
        let (used, made) = (s.kept_plan_uses(), s.kept_plans_made());
        for i in 0..k {
            n += 1;
            s.query(&format!("INSERT INTO t VALUES ({n}, '{}')", text(i))).unwrap();
        }
        (s.kept_plan_uses() - used, s.kept_plans_made() - made)
    };
    for round in 0..4 {
        let (used, made) = run(300, &|_| "same".into());
        assert!(used >= 285 && made <= 2, "one text, round {round}: {used} used, {made} made");
        let (used, made) = run(600, &|i| format!("text {round} {i}"));
        assert!(used == 0 && made < 20, "texts that differ, round {round}: {used} used, {made} made");
        let (used, made) = run(600, &|i| if i % 2 == 0 { "same".into() } else { format!("other {round} {i}") });
        assert!(used >= 285 && made < 20, "in turn, round {round}: {used} used, {made} made");
    }
    for k in [2, 3, 4] {
        run(600, &|i| format!("before {k} {i}"));
        let (used, _) = run(2400, &|i| format!("of {k}: {}", i % k));
        assert!(used > 900, "{k} texts in turn: {used} used");
    }
    assert_eq!(one(&mut s, "SELECT count(*) FROM t WHERE b = 'same'"), Some(Value::Int8(4 * 600)));
    // What else differs each time: a text for two queries, a number that is no parameter, a setting.
    let mut made = |what: &str, each: &dyn Fn(usize) -> String| {
        let was = s.kept_plans_made();
        (0..600).for_each(|i| drop(s.query(&each(i)).unwrap()));
        let made = s.kept_plans_made() - was;
        assert!(made < 30, "{what}: {made} plans made");
    };
    made("two of each", &|i| format!("INSERT INTO t (b) VALUES ('two {}')", i / 2));
    made("a LIMIT", &|i| format!("SELECT b FROM t WHERE id = 5 LIMIT {}", i + 1));
    made("a setting", &|i| format!("SET application_name = 'a{i}'; INSERT INTO t (b, id) VALUES ('one', {i})"));
}

/// One extended-protocol round (Parse, Bind, Execute, Sync) of `sql` with text parameters
/// (None: null), named `name` ("": unnamed): the first column of its first row, or the tag.
fn ext(s: &mut pg_engine::session::Session, name: &str, sql: &str, params: &[Option<&str>]) -> Result<String, String> {
    use pg_engine::session::Outcome;
    let r = (|| {
        if name.is_empty() || !s.prepared.contains_key(name) {
            s.parse_message(name, sql, &[])?;
        }
        let vals = params.iter().map(|p| p.map(|v| v.as_bytes().to_vec())).collect();
        s.bind_message("", name, vals, &[], Vec::new(), false)?;
        match s.execute_portal("", 0)?.0 {
            Outcome::Done(q) => Ok(match q.rows.first() {
                Some(row) => format!("{:?}", row[0]),
                None => q.tag,
            }),
            _ => Ok(String::new()),
        }
    })();
    let r = r.map_err(|e: pg_engine::Error| e.into_data().message);
    s.sync().unwrap();
    r
}

/// A parameter's 'now', 'today', 'tomorrow' and 'yesterday' are of the transaction that binds it: one that begins with the Bind, or one that
/// is open; also in an array, a range, a domain and a condition.
#[test]
fn a_clock_word_in_a_parameter_is_of_its_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "kept");
    s.query("CREATE DOMAIN dt AS timestamptz; CREATE TABLE w (k int, at timestamptz, ts timestamp, d date, t time, tz timetz, a date[], r tstzrange, x dt)").unwrap();
    s.query("CREATE TABLE days AS SELECT current_date + g AS d FROM generate_series(-5, 5) g").unwrap();
    let ins = "INSERT INTO w VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) RETURNING (at, ts, t, tz, lower(r), x) = (now(), localtimestamp, localtime, current_time, now(), now()) AND d = current_date AND a = ARRAY[current_date - 1, current_date + 1]";
    let words = ["now", " NOW ", "today", "now", "now", "{yesterday,tomorrow}", "[now,]", "now"];
    for (i, name) in ["", "", "named", "named", "named"].into_iter().enumerate() {
        let k = i.to_string();
        let params: Vec<Option<&str>> = std::iter::once(Some(k.as_str())).chain(words.iter().map(|w| Some(*w))).collect();
        assert_eq!(ext(&mut s, name, ins, &params).unwrap(), "Bool(true)", "{i}");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(one(&mut s, "SELECT count(DISTINCT at) FROM w"), Some(Value::Int8(5)));
    s.query("BEGIN").unwrap();
    for _ in 0..3 {
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert_eq!(ext(&mut s, "", "SELECT now() = $1", &[Some("now")]).unwrap(), "Bool(true)");
    }
    s.query("COMMIT").unwrap();
    for (sql, word, n) in [("DELETE FROM days WHERE d > $1", "tomorrow", 4), ("DELETE FROM days WHERE d < $1", "yesterday", 4), ("DELETE FROM days WHERE d = $1", "today", 1)] {
        assert_eq!(ext(&mut s, "", sql, &[Some(word)]).unwrap(), format!("DELETE {n}"), "{sql}, {word}");
    }
}

#[test]
fn extended_custom_plans_run_the_generic_binding() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "kept");
    s.query("CREATE TABLE t (id int PRIMARY KEY, v int NOT NULL DEFAULT 0, c int)").unwrap();
    s.query("CREATE INDEX ON t (c)").unwrap();
    s.query("INSERT INTO t SELECT g, 0, g % 7 FROM generate_series(1, 50) g").unwrap();
    let upd = "UPDATE t SET v = v + $1 WHERE id = $2";
    for i in 1..=50 {
        assert_eq!(ext(&mut s, "", upd, &[Some(&i.to_string()), Some(&i.to_string())]).unwrap(), "UPDATE 1");
    }
    let used = s.generic_custom_uses();
    assert!(used > 40, "custom plans as the generic binding: {used}");
    for i in [1, 7, 50] {
        let v = ext(&mut s, "", "SELECT v FROM t WHERE id = $1", &[Some(&i.to_string())]).unwrap();
        assert_eq!(v, format!("{:?}", Value::Int4(i)));
    }
    // A null value: its own custom plan (the comparison folds to null).
    assert_eq!(ext(&mut s, "", upd, &[Some("1"), None]).unwrap(), "UPDATE 0");
    // Errors as each custom plan gives them.
    assert!(ext(&mut s, "", upd, &[Some("2147483000"), Some("3")]).is_ok());
    let e = ext(&mut s, "", upd, &[Some("2147483000"), Some("3")]).unwrap_err();
    assert!(e.contains("integer out of range"), "{e}");
    // A column without a unique index or a most-common-values list: one estimate for every
    // value, so its plan is kept too (debug builds check each use against its own plan).
    let kept = s.kept_plan_uses();
    for c in 0..7 {
        let want = (1..=50).filter(|g| g % 7 == c).count() as i64;
        let n = ext(&mut s, "", "SELECT count(*) FROM t WHERE c = $1", &[Some(&c.to_string())]).unwrap();
        assert_eq!(n, format!("{:?}", Value::Int8(want)));
        assert_eq!(one(&mut s, &format!("SELECT count(*) FROM t WHERE c = {c}")), Some(Value::Int8(want)));
    }
    assert!(s.kept_plan_uses() > kept, "count(*) by a non-unique column kept no plan");
    // ANALYZE gives it one: planned with each value again.
    s.query("ANALYZE t").unwrap();
    for c in 0..7 {
        let want = (1..=50).filter(|g| g % 7 == c).count() as i64;
        assert_eq!(one(&mut s, &format!("SELECT count(*) FROM t WHERE c = {c}")), Some(Value::Int8(want)));
        let n = ext(&mut s, "", "SELECT count(*) FROM t WHERE c = $1", &[Some(&c.to_string())]).unwrap();
        assert_eq!(n, format!("{:?}", Value::Int8(want)));
    }
    // A named statement: five custom plans, then the generic one, as PostgreSQL counts them.
    for i in 1..=8 {
        ext(&mut s, "q", "SELECT v FROM t WHERE id = $1", &[Some(&i.to_string())]).unwrap();
    }
    let counts = s
        .query("SELECT generic_plans, custom_plans FROM pg_prepared_statements WHERE name = 'q'")
        .unwrap();
    let row = &counts.last().unwrap().rows[0];
    assert_eq!((row[0].clone(), row[1].clone()), (Value::Int8(3), Value::Int8(5)));
    // A growing table: kept data-modifying plans planned again (debug builds check each
    // against binding the statement again).
    // A named statement (no Parse again) too: its custom plans are the binding planned again
    // at the sizes that changed.
    s.query("SET plan_cache_mode = force_custom_plan").unwrap();
    let used = s.generic_custom_uses();
    for i in 51..=1500 {
        s.query(&format!("INSERT INTO t (id, c) VALUES ({i}, {})", i % 7)).unwrap();
        if i % 10 == 0 {
            s.query(&format!("UPDATE t SET v = v + 1 WHERE id = {}", i - 5)).unwrap();
            assert_eq!(ext(&mut s, "", upd, &[Some("1"), Some(&(i - 5).to_string())]).unwrap(), "UPDATE 1");
            assert_eq!(ext(&mut s, "n", upd, &[Some("1"), Some(&(i - 4).to_string())]).unwrap(), "UPDATE 1");
        }
    }
    // (All but the unnamed statement's first, bound afresh under the settings SET changed.)
    assert!(s.generic_custom_uses() >= used + 2 * 145 - 1, "custom plans as the binding: {}", s.generic_custom_uses() - used);
    s.query("RESET plan_cache_mode").unwrap();
    assert_eq!(one(&mut s, "SELECT v FROM t WHERE id = 1495"), Some(Value::Int4(2)));
    assert_eq!(one(&mut s, "SELECT v FROM t WHERE id = 1496"), Some(Value::Int4(1)));
}

/// Queries whose literals have other lengths are one shape (`literals::Scan::shape`): one
/// plan kept for them all, and each query's errors at its own positions.
#[test]
fn kept_plans_serve_literals_of_any_length() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "shapes");
    s.query("CREATE TABLE t (id int PRIMARY KEY, v int NOT NULL DEFAULT 0)").unwrap();
    s.query("INSERT INTO t SELECT g, g * 2 FROM generate_series(1, 20000) g").unwrap();
    // (Learned the second time the shape is seen.)
    assert_eq!(one(&mut s, "SELECT v FROM t WHERE id = 1"), Some(Value::Int4(2)));
    assert_eq!(one(&mut s, "SELECT v FROM t WHERE id = 22"), Some(Value::Int4(44)));
    let used = s.kept_plan_uses();
    for i in [333, 4444, 7, 19999, 55] {
        assert_eq!(one(&mut s, &format!("SELECT v FROM t WHERE id = {i}")), Some(Value::Int4(2 * i)));
        s.query(&format!("UPDATE t SET v = v + {} WHERE id = {i}", -i)).unwrap();
        s.query(&format!("UPDATE t SET v = v + {i} WHERE id = {i}")).unwrap();
    }
    // (Each UPDATE shape is learned the second time it is seen and kept from the third: 5 + 3 + 3.)
    assert!(s.kept_plan_uses() >= used + 11, "kept plans used {} times", s.kept_plan_uses() - used);
    for (id, want) in [(1, 38), (22222, 42)] {
        let q = format!("SELECT v FROM t WHERE id = {id} AND v = 'x'");
        let e = s.query(&q).unwrap_err();
        assert_eq!(e.position, Some(want), "{q}: {e:?}");
    }
}

#[test]
fn kept_plans_follow_size_changes_across_sessions() {
    use pg_engine::session::state::SessionState;

    let dir = tempfile::tempdir().unwrap();
    let mut a = engine_session(open_store(dir.path()), "shared");
    let mut b = Session::new(SessionState::new(a.state.db.clone(), a.state.cluster.clone(), "postgres", 4243));
    a.query("CREATE TABLE t (id int PRIMARY KEY, v int)").unwrap();
    a.query("INSERT INTO t SELECT g, g * 2 FROM generate_series(1, 50) g").unwrap();
    for s in [&mut a, &mut b] {
        assert_eq!(one(s, "SELECT v FROM t WHERE id = 1"), Some(Value::Int4(2)));
        assert_eq!(one(s, "SELECT v FROM t WHERE id = 22"), Some(Value::Int4(44)));
    }
    // Each growth invalidates both sessions' plans. The first replan can be shared with
    // the second session, whose literals have different lengths.
    for end in [5000, 10000] {
        let start = if end == 5000 { 51 } else { 5001 };
        a.query(&format!("INSERT INTO t SELECT g, g * 2 FROM generate_series({start}, {end}) g")).unwrap();
        assert_eq!(one(&mut a, &format!("SELECT v FROM t WHERE id = {end}")), Some(Value::Int4(end * 2)));
        assert_eq!(one(&mut b, "SELECT v FROM t WHERE id = 7"), Some(Value::Int4(14)));
    }
    b.query("SET enable_indexscan = off").unwrap();
    assert_eq!(one(&mut b, "SELECT v FROM t WHERE id = 9999"), Some(Value::Int4(19998)));
    b.query("RESET enable_indexscan").unwrap();
    b.query("CREATE TEMP TABLE t (id int PRIMARY KEY, v int)").unwrap();
    b.query("INSERT INTO t VALUES (7, 777)").unwrap();
    for _ in 0..3 {
        assert_eq!(one(&mut b, "SELECT v FROM t WHERE id = 7"), Some(Value::Int4(777)));
        assert_eq!(one(&mut a, "SELECT v FROM t WHERE id = 7"), Some(Value::Int4(14)));
    }
    a.query("ALTER TABLE t ALTER COLUMN v TYPE bigint").unwrap();
    assert_eq!(one(&mut a, "SELECT v FROM t WHERE id = 7"), Some(Value::Int8(14)));
    b.query("DROP TABLE t").unwrap();
    assert_eq!(one(&mut b, "SELECT v FROM t WHERE id = 7"), Some(Value::Int8(14)));
}

/// Key joins that differ only in the key run a kept plan too, while the ends of the columns
/// merge joins are estimated from read the same; pg_stat counts those reads as 18.6 does.
#[test]
fn kept_plans_serve_key_joins() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "joins");
    for q in [
        "SET max_parallel_workers_per_gather = 0",
        "CREATE TABLE n (id int PRIMARY KEY, name text)",
        "CREATE TABLE c (id int PRIMARY KEY, nid int, name text)",
        "CREATE TABLE o (id int PRIMARY KEY, cid int, d date)",
        "INSERT INTO n SELECT g, 'n'||g FROM generate_series(1, 25) g",
        "INSERT INTO c SELECT g, 1 + g % 25, 'c'||g FROM generate_series(1, 5000) g",
        "INSERT INTO o SELECT g, 1 + (g * 7) % 5000, date '2020-01-01' + g % 1000 FROM generate_series(1, 20000) g",
        "VACUUM ANALYZE n",
        "VACUUM ANALYZE c",
        "VACUUM ANALYZE o",
    ] {
        s.query(q).unwrap_or_else(|e| panic!("{q}: {e:?}"));
    }
    fn scans(s: &mut Session, ix: &str) -> i64 {
        s.query("SELECT pg_stat_force_next_flush()").unwrap();
        match one(s, &format!("SELECT idx_scan FROM pg_stat_user_indexes WHERE indexrelname = '{ix}'")) {
            Some(Value::Int8(n)) => n,
            v => panic!("{ix}: {v:?}"),
        }
    }
    let two = |i: i32| format!("SELECT n.name FROM c JOIN n ON c.nid = n.id WHERE c.id = {i}");
    let three = |i: i32| format!("SELECT n.name FROM o JOIN c ON o.cid = c.id LEFT JOIN n ON n.id = c.id WHERE o.id = {i}");
    let text = |s: String| Some(Value::Text(s.into()));
    let used = s.kept_plan_uses();
    for i in 5..=9 {
        assert_eq!(one(&mut s, &two(i)), text(format!("n{}", 1 + i % 25)));
    }
    assert_eq!(s.kept_plan_uses() - used, 3);
    // (18.6's: a scan of c_pkey and two reads of n_pkey's ends a query.)
    assert_eq!((scans(&mut s, "c_pkey"), scans(&mut s, "n_pkey")), (5, 10));
    // Another greatest id: read as each query is planned, and the plan made again.
    s.query("INSERT INTO n VALUES (100000, 'far')").unwrap();
    s.query("UPDATE c SET nid = 100000 WHERE id = 11").unwrap();
    for i in 11..=13 {
        assert_eq!(one(&mut s, &two(i)), text(if i == 11 { "far".into() } else { format!("n{}", 1 + i % 25) }));
    }
    assert_eq!(scans(&mut s, "n_pkey"), 16);
    assert_eq!(s.kept_plan_uses() - used, 6);
    let before = s.kept_plan_uses();
    for i in 1..=5 {
        let c = 1 + (i * 7) % 5000;
        let want = if c <= 25 { text(format!("n{c}")) } else { Some(Value::Null) };
        assert_eq!(one(&mut s, &three(i)), want, "{i}");
        assert_eq!(one(&mut s, &format!("{} ORDER BY o.d LIMIT 1", three(i))), want, "{i}");
    }
    assert_eq!(s.kept_plan_uses() - before, 6);
    // (A USING's column, unqualified: every relation's of the name.)
    let before = s.kept_plan_uses();
    for i in 20..=30 {
        let want = if i <= 25 { text(format!("n{i}")) } else { Some(Value::Null) };
        assert_eq!(one(&mut s, &format!("SELECT n.name FROM c LEFT JOIN n USING (id) WHERE id = {i}")), want, "{i}");
    }
    assert_eq!(s.kept_plan_uses() - before, 9);
    // The extended protocol: a Parse's binding, kept, is each Bind's custom plan, its ends
    // read (and counted) by each execution. A named statement's too.
    s.query("SET plan_cache_mode = force_custom_plan").unwrap();
    let sql = "SELECT n.name FROM c JOIN n ON c.nid = n.id WHERE c.id = $1";
    let got = |i: i32| format!("{:?}", Value::Text(format!("n{}", 1 + i % 25).into()));
    for name in ["", "q"] {
        let (used, c, n) = (s.generic_custom_uses(), scans(&mut s, "c_pkey"), scans(&mut s, "n_pkey"));
        for i in 40..=47 {
            assert_eq!(ext(&mut s, name, sql, &[Some(&i.to_string())]).unwrap(), got(i));
        }
        assert!(s.generic_custom_uses() - used >= 7, "{name:?}: {}", s.generic_custom_uses() - used);
        assert_eq!((scans(&mut s, "c_pkey") - c, scans(&mut s, "n_pkey") - n), (8, 16), "{name:?}");
    }
    // An end that moved: planned again, once.
    s.query("DELETE FROM n WHERE id > 25").unwrap();
    s.query("INSERT INTO n VALUES (200000, 'farther')").unwrap();
    s.query("UPDATE c SET nid = 200000 WHERE id = 50").unwrap();
    for name in ["", "q"] {
        let n = scans(&mut s, "n_pkey");
        assert_eq!(ext(&mut s, name, sql, &[Some("50")]).unwrap(), format!("{:?}", Value::Text("farther".into())));
        assert_eq!(ext(&mut s, name, sql, &[Some("51")]).unwrap(), got(51));
        assert_eq!(scans(&mut s, "n_pkey") - n, 4, "{name:?}");
    }
}

/// A kept plan whose choice hangs on the end of a column is another plan once that moved: a
/// merge join reads its inner index only as far as the outer's greatest key, estimated from the
/// inner's histogram with its first bound the least value there is now.
#[test]
fn kept_plans_follow_the_ends_they_read() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "ends");
    for q in [
        "SET enable_hashjoin = off",
        "SET enable_nestloop = off",
        "SET effective_cache_size = '1MB'",
        "SET max_parallel_workers_per_gather = 0",
        "CREATE TABLE few (id int PRIMARY KEY, g int)",
        "ALTER TABLE few ALTER g SET STATISTICS 0",
        "CREATE TABLE many (id int PRIMARY KEY, x int)",
        "ALTER TABLE many ALTER id SET STATISTICS 2",
        "INSERT INTO few SELECT g, g % 100 FROM generate_series(1, 500) g",
        "INSERT INTO many SELECT (g * 7919::bigint) % 100000, g FROM generate_series(0, 99999) g",
        "VACUUM ANALYZE few",
        "VACUUM ANALYZE many",
    ] {
        s.query(q).unwrap_or_else(|e| panic!("{q}: {e:?}"));
    }
    let sql = |v: &str| format!("SELECT count(many.x) FROM few JOIN many ON many.id = few.id WHERE few.g = {v}");
    fn sorts(s: &mut Session, q: &str) -> usize {
        let r = s.query(&format!("EXPLAIN (COSTS OFF) {q}")).unwrap();
        r.last().unwrap().rows.iter().filter(|r| format!("{:?}", r[0]).contains("Sort Key: many.id")).count()
    }
    let five = Some(Value::Int8(5));
    let force = |s: &mut Session| s.query("SET plan_cache_mode = force_custom_plan").map(|_| ()).unwrap();
    force(&mut s);
    assert_eq!(sorts(&mut s, &sql("3")), 0);
    let (used, custom) = (s.kept_plan_uses(), s.generic_custom_uses());
    for v in 1..=4 {
        assert_eq!(one(&mut s, &sql(&v.to_string())), five);
        assert_eq!(ext(&mut s, "", &sql("$1"), &[Some(&v.to_string())]).unwrap(), format!("{:?}", Value::Int8(5)));
    }
    assert!(s.kept_plan_uses() > used && s.generic_custom_uses() > custom, "{} {}", s.kept_plan_uses(), s.generic_custom_uses());
    // (Debug builds compare each use with the query's own plan.)
    s.query("INSERT INTO many VALUES (-5000000, 0)").unwrap();
    assert_eq!(sorts(&mut s, &sql("3")), 1);
    let (used, custom) = (s.kept_plan_uses(), s.generic_custom_uses());
    for v in 1..=4 {
        assert_eq!(one(&mut s, &sql(&v.to_string())), five);
        assert_eq!(ext(&mut s, "", &sql("$1"), &[Some(&v.to_string())]).unwrap(), format!("{:?}", Value::Int8(5)));
    }
    assert_eq!((s.kept_plan_uses() - used, s.generic_custom_uses() - custom), (4, 4));
}

/// No plan is kept for a value that estimates or access paths depend on: compared with a
/// column, or one the conditions make equal to it, that has common values; one that a partial
/// index's predicate reads; or one of two an equivalence class would have.
#[test]
fn no_plan_is_kept_where_the_value_matters() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "matters");
    for q in [
        "CREATE TABLE a (id int PRIMARY KEY, b int)",
        "CREATE TABLE d (aid int, x int)",
        "CREATE TABLE p (id int PRIMARY KEY, x int)",
        "INSERT INTO a SELECT g, g FROM generate_series(1, 3000) g",
        // (30 rows of 3,029 have 1: every other value's estimate is one row, and so is a value's
        // that isn't known.)
        "INSERT INTO d SELECT greatest(g - 29, 1), g FROM generate_series(1, 3029) g",
        "CREATE TABLE u (id int, x int)",
        "INSERT INTO u SELECT * FROM d",
        "CREATE INDEX u_id ON u (id)",
        "INSERT INTO p SELECT g, g FROM generate_series(1, 60000) g",
        "CREATE TABLE k (id int PRIMARY KEY, x int, CHECK (id < 7000))",
        "INSERT INTO k SELECT g, g FROM generate_series(1, 6000) g",
        "SET constraint_exclusion = on",
        "CREATE INDEX d_aid ON d (aid)",
        "CREATE INDEX p_part ON p (id) WHERE id > 55000",
        "VACUUM ANALYZE a",
        "VACUUM ANALYZE d",
        "VACUUM ANALYZE u",
        "VACUUM ANALYZE p",
        "VACUUM ANALYZE k",
    ] {
        s.query(q).unwrap_or_else(|e| panic!("{q}: {e:?}"));
    }
    let used = s.kept_plan_uses();
    for (q, vals) in [
        ("SELECT x FROM k WHERE id = $", [5, 6, 8000, 8001]),
        ("SELECT count(*) FROM a JOIN d ON d.aid = a.id WHERE a.id = $", [7, 9, 1, 1]),
        ("SELECT count(*) FROM a JOIN d ON d.aid = a.b WHERE a.id = a.b AND a.id = $", [7, 9, 1, 1]),
        ("SELECT count(*) FROM a JOIN u USING (id) WHERE a.id = $", [7, 9, 1, 1]),
        ("SELECT count(*) FROM a, a a2 WHERE a.id = a2.id AND a.id = $ AND a2.id = 7", [7, 7, 9, 7]),
        ("SELECT count(*) FROM a AS u (b, id) JOIN p ON p.x = u.b WHERE u.id = $", [7, 9, 1, 1]),
        ("SELECT x FROM p WHERE id = $", [5, 6, 56000, 56001]),
    ] {
        for v in vals {
            s.query(&q.replace('$', &v.to_string())).unwrap_or_else(|e| panic!("{q} {v}: {e:?}"));
        }
        assert_eq!(s.kept_plan_uses(), used, "{q}");
    }
    s.query("SELECT pg_stat_force_next_flush()").unwrap();
    // (18.6's: the partial index for the keys it holds.)
    assert_eq!(one(&mut s, "SELECT idx_scan FROM pg_stat_user_indexes WHERE indexrelname = 'p_part'"), Some(Value::Int8(2)));
}

/// Bind makes the custom plan (GetCachedPlan) before it checks the result formats
/// (PortalSetResultFormat): a parameter that fails to fold is that error, not 08P01.
#[test]
fn bind_plans_before_checking_result_formats() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "bindfmt");
    let q = "SELECT $1::int8 + 1, $2::int2, $3::int8 * 2";
    let vals = |v: &str| vec![Some(b"1".to_vec()), Some(b"2".to_vec()), Some(v.as_bytes().to_vec())];
    s.parse_message("", q, &[]).unwrap();
    let e = s.bind_message("", "", vals("-9223372036854775808"), &[], vec![0, 0], false).unwrap_err();
    assert_eq!(e.code, "22003", "{e:?}");
    s.sync().unwrap();
    s.parse_message("", q, &[]).unwrap();
    let e = s.bind_message("", "", vals("5"), &[], vec![0, 0], false).unwrap_err();
    assert_eq!(e.code, "08P01", "{e:?}");
    s.sync().unwrap();
}

/// PL/pgSQL statements whose variables can't change their plan run the generic plan as
/// their first five custom plans (debug builds bind each custom plan too and assert it is
/// that plan); others, and variables that are also column names, bind each custom plan.
#[test]
fn plpgsql_custom_plans_as_the_generic_plan() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "plcustom");
    s.query("CREATE TABLE t (id int PRIMARY KEY, v int NOT NULL DEFAULT 0, c int)").unwrap();
    s.query("INSERT INTO t SELECT g, 0, g % 3 FROM generate_series(1, 300) g").unwrap();
    s.query("ANALYZE t").unwrap();
    s.query(
        "CREATE FUNCTION bump(k int, d int) RETURNS int LANGUAGE plpgsql AS $$
         DECLARE r int; n bigint; c int := 1;
         BEGIN
           UPDATE t SET v = v + d WHERE id = k;
           SELECT v INTO r FROM t WHERE id = k;
           SELECT count(*) INTO n FROM t WHERE t.c = (k % 3);
           RETURN r + n::int;
         END $$",
    )
    .unwrap();
    for mode in ["auto", "force_custom_plan"] {
        s.query(&format!("SET plan_cache_mode = {mode}")).unwrap();
        for k in 1..=12 {
            let want = s.query(&format!("SELECT v + {k} FROM t WHERE id = {k}")).unwrap().last().unwrap().rows[0][0].clone();
            let n = (1..=300).filter(|g| g % 3 == k % 3).count() as i32;
            let Value::Int4(w) = want else { panic!() };
            assert_eq!(one(&mut s, &format!("SELECT bump({k}, {k})")), Some(Value::Int4(w + n)), "{mode} {k}");
        }
    }
    // A null value folds the comparison: planned with it.
    assert_eq!(one(&mut s, "SELECT bump(NULL, 1)"), Some(Value::Null));
}

/// Custom plans made from the Parse's analysis with the values put in
/// (`Analyzed::bind_values`), as PostgreSQL plans its cached query tree: the range read
/// whose estimates follow its values, quals ordered by their folded cost, and what binding
/// the values would fold otherwise (an overflow, a null, two constants for one key) bound
/// afresh. Debug builds check each against binding the values.
#[test]
fn custom_plans_from_the_analysis() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "values");
    s.query("CREATE TABLE t (id int PRIMARY KEY, v int NOT NULL, w int)").unwrap();
    s.query("INSERT INTO t SELECT g, g % 13, g % 5 FROM generate_series(1, 2000) g").unwrap();
    s.query("ANALYZE t").unwrap();
    let sum = |lo: i64, hi: i64| (lo..=hi.min(2000)).map(|g| g % 13).sum::<i64>();
    let used = s.analysis_custom_uses();
    let range = "SELECT sum(v) FROM t WHERE id BETWEEN $1 AND $2 + 99";
    for lo in [1, 17, 400, 1950] {
        let got = ext(&mut s, "", range, &[Some(&lo.to_string()), Some(&lo.to_string())]).unwrap();
        assert_eq!(got, format!("{:?}", Value::Int8(sum(lo, lo + 99))));
    }
    assert!(s.analysis_custom_uses() >= used + 3, "{}", s.analysis_custom_uses() - used);
    // Written with the folded bound first: the quals ordered by their custom costs.
    let rev = "SELECT count(*) FROM t WHERE id <= $1 + 9 AND id >= $1 AND w <> $2";
    for lo in [3, 900] {
        let want = (lo..=lo + 9).filter(|g| g % 5 != 1).count() as i64;
        let got = ext(&mut s, "", rev, &[Some(&lo.to_string()), Some("1")]).unwrap();
        assert_eq!(got, format!("{:?}", Value::Int8(want)));
    }
    // An overflow folding the bound: the custom plan's error.
    let e = ext(&mut s, "", range, &[Some("1"), Some("2147483600")]).unwrap_err();
    assert!(e.contains("integer out of range"), "{e}");
    // A null: the comparison folds away.
    assert_eq!(ext(&mut s, "", range, &[None, Some("5")]).unwrap(), format!("{:?}", Value::Null));
    // Two constants for one key: no rows (const_conflict).
    let two = "SELECT count(*) FROM t WHERE id = $1 AND id = $2";
    assert_eq!(ext(&mut s, "", two, &[Some("4"), Some("5")]).unwrap(), format!("{:?}", Value::Int8(0)));
    assert_eq!(ext(&mut s, "", two, &[Some("4"), Some("4")]).unwrap(), format!("{:?}", Value::Int8(1)));
    // The value in the select list too, and a named statement's plans counted as
    // PostgreSQL counts them.
    let named = "SELECT $1 + max(v) FROM t WHERE id BETWEEN $2 AND $2 + 30";
    for i in 1..=8 {
        let got = ext(&mut s, "r", named, &[Some("1000"), Some(&(i * 100).to_string())]).unwrap();
        assert_eq!(got, format!("{:?}", Value::Int4(1012)));
    }
    let counts = s
        .query("SELECT generic_plans + custom_plans, custom_plans >= 5 FROM pg_prepared_statements WHERE name = 'r'")
        .unwrap();
    let row = &counts.last().unwrap().rows[0];
    assert_eq!((row[0].clone(), row[1].clone()), (Value::Int8(8), Value::Bool(true)));
    // DDL since: the next Parse's analysis.
    s.query("CREATE INDEX ON t (w)").unwrap();
    let got = ext(&mut s, "", range, &[Some("101"), Some("101")]).unwrap();
    assert_eq!(got, format!("{:?}", Value::Int8(sum(101, 200))));
    // Simple queries: their template's analysis with each query's literals put in; a
    // LIMIT's literal stays a constant, a negative one is its value.
    let used = s.analysis_query_uses();
    for lo in [7, 70, 700, 1500, -40] {
        let q = format!("SELECT sum(v) FROM t WHERE id BETWEEN {lo} AND {lo} + 99");
        assert_eq!(one(&mut s, &q), Some(Value::Int8(sum(lo.max(1), lo + 99))));
        let q = format!("SELECT id FROM t WHERE id > {lo} AND w = 2 ORDER BY id LIMIT 3");
        let want = (lo.max(0) + 1..).find(|g| g % 5 == 2).unwrap() as i32;
        assert_eq!(one(&mut s, &q), Some(Value::Int4(want)));
    }
    assert!(s.analysis_query_uses() >= used + 4, "{}", s.analysis_query_uses() - used);
    // An overflow folding a bound: the query's own error.
    let e = s.query("SELECT sum(v) FROM t WHERE id BETWEEN 1 AND 2147483600 + 99").unwrap_err();
    assert!(e.message.contains("integer out of range"), "{}", e.message);
}


#[test]
fn generic_cost_uses_choice_context_after_parse() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "choice_context");
    s.query("CREATE TABLE t (a int, b text); INSERT INTO t SELECT g, g::text FROM generate_series(1,100) g; ANALYZE t").unwrap();
    s.query("SET seq_page_cost = 500").unwrap();
    s.parse_message("choice_context", "SELECT b FROM t WHERE a = $1", &[]).unwrap();
    s.sync().unwrap();
    s.query("RESET seq_page_cost").unwrap();
    for _ in 0..6 {
        assert_eq!(ext(&mut s, "choice_context", "SELECT b FROM t WHERE a = $1", &[Some("1")]).unwrap(), format!("{:?}", Value::Text("1".into())));
    }
    let counts = s.query("SELECT generic_plans, custom_plans FROM pg_prepared_statements WHERE name = 'choice_context'").unwrap();
    let row = &counts.last().unwrap().rows[0];
    println!("Parse seq_page_cost=500; six Binds after RESET: {row:?}");
    assert_eq!((row[0].clone(), row[1].clone()), (Value::Int8(1), Value::Int8(5)));
}

/// Rechosen custom scans return every ordered row and value, including after parameter,
/// data, snapshot and planning-environment changes. Counters only establish reuse coverage.
#[test]
fn custom_plans_choose_the_scan_again() {
    use pg_engine::session::{Outcome, QueryResult, Session, state::SessionState};
    use std::collections::BTreeMap;

    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "rechoose");
    s.query("CREATE TABLE t (id int PRIMARY KEY, v int NOT NULL)").unwrap();
    s.query("INSERT INTO t SELECT g, g % 13 FROM generate_series(1, 5000) g").unwrap();
    s.query("ANALYZE t").unwrap();
    let mut data: BTreeMap<i32, i32> = (1..=5000).map(|id| (id, id % 13)).collect();
    let range = "SELECT id, v FROM t WHERE id BETWEEN $1 AND $2 ORDER BY id";
    let check = |q: QueryResult, data: &BTreeMap<i32, i32>, lo: Option<i32>, hi: Option<i32>| {
        let want: Vec<Vec<Value>> = data.iter().filter(|&(&id, _)| {
            lo.is_some_and(|lo| id >= lo) && hi.is_some_and(|hi| id <= hi)
        }).map(|(&id, &v)| vec![Value::Int4(id), Value::Int4(v)]).collect();
        assert_eq!(q.rows, want, "complete ordered result for {lo:?}..={hi:?}");
        assert_eq!(q.tag, format!("SELECT {}", want.len()));
    };
    // Parse once; every later call binds new values to the same named statement.
    s.parse_message("rr", range, &[]).unwrap();
    s.sync().unwrap();
    let run = |s: &mut Session, data: &BTreeMap<i32, i32>, lo: Option<i32>, hi: Option<i32>| {
        let params = [lo, hi].into_iter().map(|v| v.map(|v| v.to_string().into_bytes())).collect();
        s.bind_message("", "rr", params, &[], Vec::new(), false).unwrap();
        let Outcome::Done(q) = s.execute_portal("", 0).unwrap().0 else { panic!("expected SELECT") };
        s.sync().unwrap();
        check(q, data, lo, hi);
    };
    let used = s.rechosen_custom_uses();
    for (lo, hi) in [(1, 100), (17, 116), (400, 499), (4950, 5049), (30, 129)] {
        run(&mut s, &data, Some(lo), Some(hi));
    }
    assert!(s.rechosen_custom_uses() >= used + 3, "{}", s.rechosen_custom_uses() - used);
    s.query("SET plan_cache_mode = force_custom_plan").unwrap();
    // A whole-table path, clipped/negative bounds, reversed bounds, then nonempty again.
    for (lo, hi) in [(1, 5000), (2, 101), (-50, 3), (100, 99), (2500, 2600)] {
        run(&mut s, &data, Some(lo), Some(hi));
    }
    let counts = s.query("SELECT generic_plans, custom_plans FROM pg_prepared_statements WHERE name = 'rr'").unwrap();
    assert_eq!(counts.last().unwrap().rows[0], vec![Value::Int8(0), Value::Int8(10)]);
    for (lo, hi) in [(None, Some(100)), (Some(1), None), (None, None), (Some(5001), Some(5100)), (Some(45), Some(145))] {
        run(&mut s, &data, lo, hi);
    }
    s.query("PREPARE rx (int, int) AS SELECT id, v FROM t WHERE id BETWEEN $1 AND $2 ORDER BY id").unwrap();
    for (lo, hi) in [(5, 104), (50, 149), (500, 599), (100, 99), (4998, 5100), (1, 5000)] {
        let q = s.query(&format!("EXECUTE rx({lo}, {hi})")).unwrap().pop().unwrap();
        check(q, &data, Some(lo), Some(hi));
    }
    let plan = s.query("EXPLAIN (COSTS OFF) EXECUTE rx(7, 106)").unwrap();
    let text: Vec<String> = plan.last().unwrap().rows.iter().map(|r| format!("{:?}", r[0])).collect();
    assert!(text.iter().any(|l| l.contains("(id >= 7) AND (id <= 106)")), "{text:?}");
    run(&mut s, &data, Some(7), Some(106));
    // Size, statistics, DDL and settings invalidate retained planning assumptions.
    s.query("INSERT INTO t SELECT g, g % 13 FROM generate_series(5001, 9000) g").unwrap();
    data.extend((5001..=9000).map(|id| (id, id % 13)));
    run(&mut s, &data, Some(8990), Some(9089));
    for sql in ["ANALYZE t", "CREATE INDEX ON t (v)", "SET enable_indexscan = off", "RESET enable_indexscan"] {
        s.query(sql).unwrap();
        run(&mut s, &data, Some(3), Some(102));
        run(&mut s, &data, Some(4), Some(103));
    }
    let q = s.query("EXECUTE rx(8990, 9089)").unwrap().pop().unwrap();
    check(q, &data, Some(8990), Some(9089));

    let mut writer = Session::new(SessionState::new(s.state.db.clone(), s.state.cluster.clone(), "postgres", 4243));
    for level in ["READ COMMITTED", "REPEATABLE READ"] {
        let used = s.rechosen_custom_uses();
        s.query(&format!("BEGIN ISOLATION LEVEL {level}")).unwrap();
        // Start a reusable entry in this environment after the invalidation cases.
        s.close_statement("rr");
        s.parse_message("rr", range, &[]).unwrap();
        s.sync().unwrap();
        run(&mut s, &data, Some(40), Some(45)); // establish the transaction snapshot
        run(&mut s, &data, Some(9001), Some(9003)); // empty before the writer's insert
        writer.query("BEGIN; UPDATE t SET v = -4200 WHERE id = 42; DELETE FROM t WHERE id = 43; INSERT INTO t VALUES (9002, -9002)").unwrap();
        // Neither isolation level sees another transaction's uncommitted changes.
        run(&mut s, &data, Some(40), Some(45));
        run(&mut s, &data, Some(9001), Some(9003));
        writer.query("COMMIT").unwrap();
        let mut committed = data.clone();
        committed.insert(42, -4200);
        committed.remove(&43);
        committed.insert(9002, -9002);
        let visible = if level == "READ COMMITTED" { &committed } else { &data };
        run(&mut s, visible, Some(40), Some(45));
        run(&mut s, visible, Some(9001), Some(9003));
        s.query("COMMIT").unwrap();
        run(&mut s, &committed, Some(40), Some(45));
        run(&mut s, &committed, Some(9001), Some(9003));
        // Own writes are visible to reuse, and rollback restores complete results.
        s.query("BEGIN; UPDATE t SET v = -4400 WHERE id = 44; DELETE FROM t WHERE id = 9002").unwrap();
        let mut own = committed.clone();
        own.insert(44, -4400);
        own.remove(&9002);
        run(&mut s, &own, Some(40), Some(45));
        run(&mut s, &own, Some(9001), Some(9003));
        s.query("ROLLBACK").unwrap();
        run(&mut s, &committed, Some(40), Some(45));
        run(&mut s, &committed, Some(9001), Some(9003));
        writer.query("UPDATE t SET v = 3 WHERE id = 42; INSERT INTO t VALUES (43, 4); DELETE FROM t WHERE id = 9002").unwrap();
        run(&mut s, &data, Some(40), Some(45));
        run(&mut s, &data, Some(9001), Some(9003));
        assert!(s.rechosen_custom_uses() > used, "no custom-plan reuse during {level}");
    }
    s.query("ALTER TABLE t DROP CONSTRAINT t_pkey").unwrap();
    run(&mut s, &data, Some(3), Some(102));
    run(&mut s, &data, Some(4), Some(103));
}

/// A prepared statement's executor tree, run to its end, restarts at its next execution
/// (`exec::collect_kept`): each execution's rows, statement triggers, unique checks and
/// errors as opening it again gives them, across transactions, rollbacks and DDL.
#[test]
fn prepared_statements_restart_their_trees() {
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "kept");
    s.query("CREATE TABLE a (id int PRIMARY KEY, bal bigint NOT NULL)").unwrap();
    s.query("INSERT INTO a SELECT g, 0 FROM generate_series(1, 10) g").unwrap();
    s.query("CREATE TABLE ev (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, account int NOT NULL, delta int NOT NULL)").unwrap();
    s.query("CREATE INDEX ON ev (account)").unwrap();
    s.query("CREATE TABLE fired (n int)").unwrap();
    s.query("CREATE FUNCTION f() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO fired VALUES (1); RETURN NULL; END $$").unwrap();
    s.query("CREATE TRIGGER t BEFORE UPDATE ON a FOR EACH STATEMENT EXECUTE FUNCTION f()").unwrap();
    let (upd, sel, ins) = (
        "UPDATE a SET bal = bal + $2 WHERE id = $1",
        "SELECT bal FROM a WHERE id = $1",
        "INSERT INTO ev (account, delta) VALUES ($1, $2)",
    );
    let restarts = pg_engine::exec::TREE_RESTARTS.load(Relaxed);
    let mut bal = [0i64; 11];
    for i in 1..=40i64 {
        let id = (i % 10 + 1).to_string();
        s.query("BEGIN").unwrap();
        assert_eq!(ext(&mut s, "u", upd, &[Some(&id), Some(&i.to_string())]).unwrap(), "UPDATE 1");
        let rolled_back = i % 9 == 0;
        if !rolled_back {
            bal[i as usize % 10 + 1] += i;
        }
        let want = bal[i as usize % 10 + 1] + if rolled_back { i } else { 0 };
        assert_eq!(ext(&mut s, "s", sel, &[Some(&id)]).unwrap(), format!("{:?}", Value::Int8(want)));
        assert_eq!(ext(&mut s, "i", ins, &[Some(&id), Some(&i.to_string())]).unwrap(), "INSERT 0 1");
        s.query(if rolled_back { "ROLLBACK" } else { "COMMIT" }).unwrap();
    }
    assert!(pg_engine::exec::TREE_RESTARTS.load(Relaxed) >= restarts + 80);
    for (id, b) in bal.iter().enumerate().skip(1) {
        assert_eq!(one(&mut s, &format!("SELECT bal FROM a WHERE id = {id}")), Some(Value::Int8(*b)));
    }
    // One statement trigger per execution; a rolled-back one's row went with it.
    assert_eq!(one(&mut s, "SELECT count(*) FROM fired"), Some(Value::Int8(36)));
    assert_eq!(one(&mut s, "SELECT count(*) FROM ev"), Some(Value::Int8(36)));
    // An error mid-statement, then the next execution; a unique violation from a key the
    // sequence will hand out.
    let e = ext(&mut s, "u", upd, &[Some("1"), Some("9223372036854775807")]).unwrap_err();
    assert!(e.contains("bigint out of range"), "{e}");
    s.query("INSERT INTO ev (id, account, delta) OVERRIDING SYSTEM VALUE VALUES (41, 1, 0)").unwrap();
    let e = ext(&mut s, "i", ins, &[Some("1"), Some("1")]).unwrap_err();
    assert_eq!(e, "duplicate key value violates unique constraint \"ev_pkey\"");
    assert_eq!(ext(&mut s, "i", ins, &[Some("1"), Some("1")]).unwrap(), "INSERT 0 1");
    assert_eq!(ext(&mut s, "u", upd, &[Some("1"), Some("1")]).unwrap(), "UPDATE 1");
    // DDL: the trigger gone, a column added.
    s.query("DROP TRIGGER t ON a").unwrap();
    s.query("ALTER TABLE a ADD COLUMN note text").unwrap();
    assert_eq!(ext(&mut s, "u", upd, &[Some("2"), Some("5")]).unwrap(), "UPDATE 1");
    assert_eq!(ext(&mut s, "s", sel, &[Some("2")]).unwrap(), format!("{:?}", Value::Int8(bal[2] + 5)));
    assert_eq!(one(&mut s, "SELECT count(*) FROM fired"), Some(Value::Int8(37)));
}

#[test]
fn restarted_single_insert_assigns_defaults_and_command_ids() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "kept");
    s.query("CREATE TABLE hist (i int CHECK (i > 0), n serial, x int DEFAULT 7, y text)").unwrap();
    s.query("SET plan_cache_mode = force_generic_plan").unwrap();
    let sql = "INSERT INTO hist(i) VALUES ($1)";
    s.query("BEGIN").unwrap();
    for i in 1..=12 {
        assert_eq!(ext(&mut s, "hist", sql, &[Some(&i.to_string())]).unwrap(), "INSERT 0 1");
        assert_eq!(one(&mut s, "SELECT count(*) FROM hist WHERE i = n AND x = 7 AND y IS NULL"), Some(Value::Int8(i)));
    }
    s.query("COMMIT").unwrap();
    assert!(ext(&mut s, "hist", sql, &[Some("-1")]).unwrap_err().contains("violates check constraint"));
    assert_eq!(ext(&mut s, "hist", sql, &[Some("14")]).unwrap(), "INSERT 0 1");
    assert_eq!(one(&mut s, "SELECT n FROM hist WHERE i = 14"), Some(Value::Int4(14)));
    s.query("ALTER TABLE hist ALTER x SET DEFAULT 9").unwrap();
    assert_eq!(ext(&mut s, "hist", sql, &[Some("15")]).unwrap(), "INSERT 0 1");
    assert_eq!(one(&mut s, "SELECT x FROM hist WHERE i = 15"), Some(Value::Int4(9)));
}

#[test]
fn restarted_inserts_recheck_deferrable_keys() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "kept");
    s.query("CREATE TABLE u (i int CONSTRAINT u_key UNIQUE DEFERRABLE)").unwrap();
    s.query("SET plan_cache_mode = force_generic_plan").unwrap();
    let sql = "INSERT INTO u VALUES ($1)";
    let insert = |s: &mut pg_engine::session::Session, i| ext(s, "ins", sql, &[Some(i)]);
    for i in ["1", "2", "3"] {
        assert_eq!(insert(&mut s, i).unwrap(), "INSERT 0 1");
    }
    s.query("BEGIN").unwrap();
    s.query("SET CONSTRAINTS u_key DEFERRED").unwrap();
    assert_eq!(insert(&mut s, "2").unwrap(), "INSERT 0 1");
    assert_eq!(one(&mut s, "SELECT count(*) FROM u WHERE i = 2"), Some(Value::Int8(2)));
    s.query("ROLLBACK").unwrap();
    // After rollback the very next execution must fail at statement end.
    s.query("BEGIN").unwrap();
    assert!(insert(&mut s, "2").unwrap_err().contains("duplicate key value"));
    s.query("ROLLBACK").unwrap();
    assert_eq!(insert(&mut s, "4").unwrap(), "INSERT 0 1");
    assert_eq!(one(&mut s, "SELECT count(*) FROM u"), Some(Value::Int8(4)));
}

/// A prepared range read bound again and again as its range widens and narrows: each custom
/// plan is the scan of the plan before chosen again (`Analyzed::rechosen`, run over the tree
/// the plan before ran: `Node::adopt`) while the same path wins, and planned afresh when
/// another does (an index scan, a bitmap scan, a sequential scan). Debug builds plan every
/// rechosen plan afresh too and require the same plan and cost; every step's rows are
/// checked.
#[test]
fn rechosen_plans_follow_the_range_width() {
    use pg_engine::session::Outcome;
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "sweep");
    s.query("CREATE TABLE t (id int PRIMARY KEY, v int NOT NULL, pad text)").unwrap();
    s.query("INSERT INTO t SELECT g, (g * 7919) % 20000, repeat('x', 40) FROM generate_series(1, 20000) g").unwrap();
    s.query("CREATE INDEX t_v ON t (v)").unwrap();
    s.query("ANALYZE t").unwrap();
    // (Custom plans every time: the generic plan's estimate could win the average.)
    s.query("SET plan_cache_mode = force_custom_plan").unwrap();
    let sql = "SELECT id, v FROM t WHERE v BETWEEN $1 AND $2";
    s.parse_message("w", sql, &[]).unwrap();
    s.sync().unwrap();
    let (used, restarts) = (s.rechosen_custom_uses(), pg_engine::exec::TREE_RESTARTS.load(Relaxed));
    let mut widths: Vec<i32> = [0, 1, 2, 3, 5, 8, 13, 20, 30, 50, 80, 120, 200, 300, 500, 800, 1200, 2000, 3000, 5000, 8000, 12000, 20000].into();
    widths.extend(widths.clone().into_iter().rev());
    let mut ranges = Vec::new();
    // (Each bind's way to its plan: r rechosen, a from the analysis, g the generic binding, b bound afresh.)
    let mut trace = String::new();
    // (A sweep at the low end of the column, then one in its middle: a range near an end reads
    // the column's actual end from the index, and may take another path than one in the middle.)
    for (i, (base, w)) in [300, 5000].into_iter().flat_map(|b| widths.iter().map(move |&w| (b, w))).enumerate() {
        let lo = base + 7 * (i as i32 % 13);
        let hi = lo + w;
        let params = [lo, hi].iter().map(|v| Some(v.to_string().into_bytes())).collect();
        let before = (s.rechosen_custom_uses(), s.analysis_custom_uses(), s.generic_custom_uses());
        s.bind_message("", "w", params, &[], Vec::new(), false).unwrap();
        let Outcome::Done(q) = s.execute_portal("", 0).unwrap().0 else { panic!("expected SELECT") };
        let after = (s.rechosen_custom_uses(), s.analysis_custom_uses(), s.generic_custom_uses());
        trace.push(if after.0 > before.0 { 'r' } else if after.1 > before.1 { 'a' } else if after.2 > before.2 { 'g' } else { 'b' });
        s.sync().unwrap();
        let mut got: Vec<i32> = q.rows.iter().map(|r| match r[1] { Value::Int4(v) => v, ref x => panic!("{x:?}") }).collect();
        got.sort_unstable();
        let mut want: Vec<i32> = (1..=20000).map(|g: i32| (g * 7919) % 20000).filter(|v| (lo..=hi).contains(v)).collect();
        want.sort_unstable();
        assert_eq!(got, want, "rows of {lo}..={hi}");
        ranges.push((lo, hi));
    }
    let (rechosen, restarted) = (s.rechosen_custom_uses() - used, pg_engine::exec::TREE_RESTARTS.load(Relaxed) - restarts);
    // (The sweep crosses from index scans to bitmap scans to a sequential scan and back.)
    let mut kinds = std::collections::BTreeSet::new();
    for (lo, hi) in ranges {
        let plan = s.query(&format!("EXPLAIN (COSTS OFF) SELECT id, v FROM t WHERE v BETWEEN {lo} AND {hi}")).unwrap();
        let top = format!("{:?}", plan.last().unwrap().rows[0][0]);
        kinds.insert(["Index Scan", "Bitmap Heap Scan", "Seq Scan"].into_iter().find(|k| top.contains(k)).unwrap_or("other"));
    }
    assert_eq!(kinds.into_iter().collect::<Vec<_>>(), ["Bitmap Heap Scan", "Index Scan", "Seq Scan"]);
    // (This shape, a non-unique index's range with no ORDER BY, has its index and bitmap scans
    // planned afresh at every bind; its sequential scans are rechosen.)
    eprintln!("rechosen {rechosen} of 92, trees restarted {restarted}: {trace}");
    // The benchmark's shape, a key range in key order: each bind's plan is the one before's
    // scan chosen again, run over the tree the one before ran.
    s.parse_message("k", "SELECT id, v FROM t WHERE id BETWEEN $1 AND $1 + 99 ORDER BY id", &[]).unwrap();
    s.sync().unwrap();
    let (used, restarts) = (s.rechosen_custom_uses(), pg_engine::exec::TREE_RESTARTS.load(Relaxed));
    for i in 0..20 {
        let lo = 1 + (i * 7919) % 19900;
        s.bind_message("", "k", vec![Some(lo.to_string().into_bytes())], &[], Vec::new(), false).unwrap();
        let Outcome::Done(q) = s.execute_portal("", 0).unwrap().0 else { panic!("expected SELECT") };
        s.sync().unwrap();
        let ids: Vec<i32> = q.rows.iter().map(|r| match r[0] { Value::Int4(v) => v, ref x => panic!("{x:?}") }).collect();
        assert_eq!(ids, (lo..lo + 100).collect::<Vec<_>>());
    }
    let (rechosen, restarted) = (s.rechosen_custom_uses() - used, pg_engine::exec::TREE_RESTARTS.load(Relaxed) - restarts);
    assert!(rechosen >= 15, "{rechosen} of 20 key ranges rechosen");
    assert!(restarted >= 15, "{restarted} trees restarted");
}

/// Prepared statements whose trees restart (`Session::kept_tree`) while another session
/// changes their tables: each execution after the change runs what PostgreSQL 18.6 runs
/// (the index the UPDATE's plan read dropped and made again, a column added, a BEFORE ROW
/// trigger on the INSERT's table, the SELECT's result type changed, the table dropped).
#[test]
fn restarted_trees_follow_another_sessions_ddl() {
    use pg_engine::session::{Session, state::SessionState};
    let dir = tempfile::tempdir().unwrap();
    let mut a = engine_session(open_store(dir.path()), "kept");
    let mut b = Session::new(SessionState::new(a.state.db.clone(), a.state.cluster.clone(), "postgres", 4244));
    a.query("CREATE TABLE acc (id int PRIMARY KEY, bal int NOT NULL)").unwrap();
    a.query("INSERT INTO acc SELECT g, 0 FROM generate_series(1, 20) g").unwrap();
    a.query("CREATE TABLE hist (id int NOT NULL, d int NOT NULL)").unwrap();
    let (upd, sel, ins) = (
        "UPDATE acc SET bal = bal + $2 WHERE id = $1",
        "SELECT bal FROM acc WHERE id = $1",
        "INSERT INTO hist (id, d) VALUES ($1, $2)",
    );
    let run = |s: &mut Session, id: i32, d: i32| -> Result<String, String> {
        let (id, d) = (id.to_string(), d.to_string());
        s.query("BEGIN").unwrap();
        let r = (|| {
            ext(s, "u", upd, &[Some(&id), Some(&d)])?;
            ext(s, "i", ins, &[Some(&id), Some(&d)])?;
            ext(s, "s", sel, &[Some(&id)])
        })();
        s.query(if r.is_ok() { "COMMIT" } else { "ROLLBACK" }).unwrap();
        r
    };
    for i in 1..=10 {
        assert_eq!(run(&mut a, i, i).unwrap(), format!("{:?}", Value::Int4(i)));
    }
    // The primary key the UPDATE and SELECT read, dropped; a unique index made in its place.
    b.query("ALTER TABLE acc DROP CONSTRAINT acc_pkey").unwrap();
    assert_eq!(run(&mut a, 3, 10).unwrap(), format!("{:?}", Value::Int4(13)));
    b.query("CREATE UNIQUE INDEX acc_id ON acc (id)").unwrap();
    assert_eq!(run(&mut a, 3, 10).unwrap(), format!("{:?}", Value::Int4(23)));
    // A column added; a BEFORE ROW trigger on the INSERT's table changes its rows.
    b.query("ALTER TABLE acc ADD COLUMN note text DEFAULT 'n'").unwrap();
    b.query("CREATE FUNCTION tenfold() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.d := NEW.d * 10; RETURN NEW; END $$").unwrap();
    b.query("CREATE TRIGGER tenfold BEFORE INSERT ON hist FOR EACH ROW EXECUTE FUNCTION tenfold()").unwrap();
    assert_eq!(run(&mut a, 4, 1).unwrap(), format!("{:?}", Value::Int4(5)));
    assert_eq!(one(&mut a, "SELECT d FROM hist WHERE id = 4 ORDER BY d DESC LIMIT 1"), Some(Value::Int4(10)));
    assert_eq!(one(&mut a, "SELECT sum(d) FROM hist"), Some(Value::Int8(55 + 20 + 10)));
    // The SELECT's result type changed under its cached plan; the INSERT's table dropped.
    b.query("ALTER TABLE acc ALTER COLUMN bal TYPE bigint").unwrap();
    assert_eq!(run(&mut a, 5, 1).unwrap_err(), "cached plan must not change result type");
    b.query("DROP TABLE hist").unwrap();
    assert_eq!(run(&mut a, 5, 1).unwrap_err(), "relation \"hist\" does not exist");
    assert_eq!(one(&mut a, "SELECT bal FROM acc WHERE id = 5"), Some(Value::Int8(5)));
}

/// A prepared statement keeps its plan when others' DDL changes nothing it reads, a temporary table of
/// another session say, and is planned again after everything else. (Debug builds bind it again each
/// time it stays and compare.)
#[test]
fn prepared_plans_stay_beside_ddl_that_is_not_theirs() {
    use pg_engine::session::{Session, state::SessionState};
    let dir = tempfile::tempdir().unwrap();
    let mut a = engine_session(open_store(dir.path()), "kept");
    let mut b = Session::new(SessionState::new(a.state.db.clone(), a.state.cluster.clone(), "postgres", 4245));
    b.query("CREATE TABLE t (id int PRIMARY KEY, v int, c text); INSERT INTO t SELECT g, g, 'c' FROM generate_series(1, 20) g;
        CREATE TABLE other (i int, j text); CREATE TABLE par (i int) PARTITION BY RANGE (i); CREATE SEQUENCE sq; CREATE ROLE r").unwrap();
    a.query("PREPARE s AS SELECT v FROM t WHERE id = 7; PREPARE q AS SELECT nextval('sq') > 0").unwrap();
    // (Whether the plan stays; `mine`: the session's own change.)
    let mut after = |mine: bool, ddl: &str, stays: bool| {
        a.query("EXECUTE s; EXECUTE q").unwrap();
        if mine { a.query(ddl) } else { b.query(ddl) }.unwrap_or_else(|e| panic!("{ddl}: {e:?}"));
        let was = a.passed_over_uses();
        assert_eq!(one(&mut a, "EXECUTE s"), Some(Value::Int4(7)), "{ddl}");
        assert_eq!(a.passed_over_uses() > was, stays, "{ddl}");
        assert_eq!(one(&mut a, "EXECUTE q"), Some(Value::Bool(true)), "{ddl}");
    };
    for (ddl, stays) in [
        ("CREATE TABLE n (a int PRIMARY KEY, b text UNIQUE)", true),
        ("ALTER TABLE n ALTER b SET DEFAULT 'x'", true),
        ("CREATE INDEX ni ON n (b)", true),
        ("ANALYZE n", true),
        ("COMMENT ON TABLE t IS 'x'", true),
        ("DROP TABLE n", true),
        ("CREATE VIEW w AS SELECT 1 AS a", true),
        ("CREATE SEQUENCE sq2", true),
        // Something of the statement's.
        ("CREATE INDEX ti ON t (v)", false),
        ("ALTER INDEX ti RENAME TO tj", false),
        ("ALTER INDEX tj SET (fillfactor = 50)", false),
        ("ANALYZE t", false),
        ("ALTER TABLE t ALTER c SET DEFAULT 'x'", false),
        ("CREATE TABLE k (t int REFERENCES t)", false),
        ("CREATE TABLE kid () INHERITS (t)", false),
        ("DROP TABLE kid", false),
        ("CREATE TRIGGER g BEFORE UPDATE ON t FOR EACH ROW EXECUTE FUNCTION suppress_redundant_updates_trigger()", false),
        // Rights and whom they are of, on whatever.
        ("GRANT SELECT ON t TO r", false),
        ("REVOKE SELECT ON t FROM r", false),
        ("GRANT SELECT ON other TO r", false),
        ("CREATE ROLE m; GRANT r TO m", false),
        ("ALTER ROLE r BYPASSRLS", false),
        ("REVOKE r FROM m", false),
        ("ALTER TABLE other OWNER TO r", false),
        ("CREATE POLICY p ON other USING (true)", false),
        ("ALTER TABLE other ENABLE ROW LEVEL SECURITY", false),
        ("ALTER TABLE other FORCE ROW LEVEL SECURITY", false),
        ("ALTER TABLE other NO FORCE ROW LEVEL SECURITY; ALTER TABLE other DISABLE ROW LEVEL SECURITY; DROP POLICY p ON other", false),
        ("CREATE POLICY p ON t USING (true); DROP POLICY p ON t", false),
        ("ALTER TABLE t ENABLE ROW LEVEL SECURITY; ALTER TABLE t DISABLE ROW LEVEL SECURITY", false),
        // Something any statement may read.
        ("CREATE TABLE par1 PARTITION OF par FOR VALUES FROM (0) TO (9)", false),
        ("CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 1'", false),
        ("CREATE OR REPLACE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 2'", false),
        ("ALTER FUNCTION f() SECURITY DEFINER", false),
        ("CREATE TYPE e AS ENUM ('a')", false),
        ("ALTER TABLE other ADD k int", false),
        // A name something else has.
        ("ALTER TABLE other RENAME TO int4", false),
        ("CREATE SCHEMA ns", false),
        ("CREATE TABLE ns.t (id int)", false),
        ("DROP TABLE ns.t", false),
    ] {
        after(false, ddl, stays);
    }
    after(true, "SET search_path = ns, public", false);
    after(true, "RESET search_path", false);
    after(true, "SET ROLE postgres", false);
    // Two sessions' temporary tables of one name; one with a table's name is found before that.
    after(false, "CREATE TEMP TABLE tmp (a int)", false);
    after(false, "CREATE TEMP TABLE tmp2 (a int)", true);
    after(true, "CREATE TEMP TABLE tmp2 (a int)", false);
    after(true, "CREATE TEMP TABLE tmp (a int)", true);
    // (Over changes of the transaction's own, which may be undone, it is bound: `perms::Bound`. Published as they are, theirs is
    // the plan's catalog.)
    after(true, "BEGIN; CREATE TEMP TABLE own (a int)", false);
    after(true, "COMMIT", false);
    a.query("CREATE TEMP TABLE t AS SELECT 7 AS id, 70 AS v").unwrap();
    assert_eq!(one(&mut a, "EXECUTE s"), Some(Value::Int4(70)));
    // A table whose row type it names, which is none of its relations.
    b.query("CREATE TABLE rt (i int); CREATE TABLE rt2 (i int)").unwrap();
    a.query("PREPARE w AS SELECT NULL::rt; EXECUTE w").unwrap();
    b.query("DROP TABLE rt").unwrap();
    assert!(a.query("EXECUTE w").is_err());
    // An index that a statement only fills.
    a.query("PREPARE i AS INSERT INTO public.t VALUES (0, 0, 'i') ON CONFLICT DO NOTHING; EXECUTE i").unwrap();
    let was = a.passed_over_uses();
    b.query("ALTER INDEX tj SET (fillfactor = 60)").unwrap();
    a.query("EXECUTE i").unwrap();
    assert_eq!(a.passed_over_uses(), was);
    b.query("ALTER TABLE rt2 ADD j int").unwrap();
    a.query("EXECUTE i").unwrap();
    b.query("ANALYZE rt2").unwrap();
    a.query("EXECUTE i").unwrap();
    assert_eq!(a.passed_over_uses(), was + 1);
    // The sequence of a constant, made again.
    a.query("DROP TABLE t; EXECUTE q; DROP SEQUENCE sq; CREATE SEQUENCE sq MINVALUE -9").unwrap();
    assert_eq!(one(&mut a, "EXECUTE q"), Some(Value::Bool(false)));
}

/// So do the bindings kept for a text sent again (an unnamed statement) and the plans kept for a simple
/// query's template: another session's temporary table costs neither a new plan, and what does change
/// their table is seen. (Debug builds plan each kept template's query again and compare.)
#[test]
fn kept_bindings_and_templates_stay_beside_ddl_that_is_not_theirs() {
    use pg_engine::session::{Session, state::SessionState};
    let dir = tempfile::tempdir().unwrap();
    let mut a = engine_session(open_store(dir.path()), "kept");
    let mut b = Session::new(SessionState::new(a.state.db.clone(), a.state.cluster.clone(), "postgres", 4246));
    b.query("CREATE TABLE t (id int PRIMARY KEY, v int NOT NULL); INSERT INTO t SELECT g, g FROM generate_series(1, 50) g; CREATE TABLE other (i int)").unwrap();
    // (A session's first one makes its schema, which any plan may rest on.)
    b.query("CREATE TEMP TABLE tmp (i int); DROP TABLE tmp").unwrap();
    let (sel, upd) = ("SELECT v FROM t WHERE id = $1", "UPDATE t SET v = v + 1 WHERE id = $1");
    let round = |a: &mut Session, i: i32| {
        let id = i.to_string();
        let v = ext(a, "", sel, &[Some(&id)]).unwrap();
        ext(a, "", upd, &[Some(&id)]).unwrap();
        ext(a, "", &upd.replace("+ 1", "- 1"), &[Some(&id)]).unwrap();
        assert_eq!(v, format!("{:?}", Value::Int4(i)));
        assert_eq!(one(a, &format!("SELECT v FROM t WHERE id = {i}")), Some(Value::Int4(i)));
    };
    for i in 1..=12 {
        round(&mut a, i);
    }
    let was = (a.passed_over_uses(), a.kept_plan_uses(), a.generic_custom_uses());
    for i in 13..=22 {
        b.query(if i % 2 == 0 { "DROP TABLE pg_temp.tmp" } else { "CREATE TEMP TABLE tmp (i int)" }).unwrap();
        b.query(&format!("ALTER TABLE other ALTER i SET DEFAULT {i}")).unwrap();
        round(&mut a, i);
    }
    let now = (a.passed_over_uses(), a.kept_plan_uses(), a.generic_custom_uses());
    // (Three texts and a template a round.)
    assert!(now.0 - was.0 >= 30 && now.1 - was.1 >= 10 && now.2 - was.2 >= 30, "{was:?} {now:?}");
    // Its own table: a column's type, a new column before the row's end, the key gone.
    b.query("ALTER TABLE t ALTER v TYPE bigint").unwrap();
    assert_eq!(ext(&mut a, "", sel, &[Some("7")]).unwrap(), format!("{:?}", Value::Int8(7)));
    assert_eq!(one(&mut a, "SELECT v FROM t WHERE id = 7"), Some(Value::Int8(7)));
    b.query("ALTER TABLE t DROP CONSTRAINT t_pkey; INSERT INTO t VALUES (7, 70); DELETE FROM t WHERE v = 7").unwrap();
    assert_eq!(ext(&mut a, "", sel, &[Some("7")]).unwrap(), format!("{:?}", Value::Int8(70)));
    assert_eq!(one(&mut a, "SELECT v FROM t WHERE id = 7"), Some(Value::Int8(70)));
    b.query("DROP TABLE t").unwrap();
    assert_eq!(ext(&mut a, "", sel, &[Some("7")]).unwrap_err(), "relation \"t\" does not exist");
}

/// An execution bound again counts its plan once (`Session::planned_again`), as PostgreSQL's
/// GetCachedPlan does: a prepared statement that waits for its table's lock while another
/// transaction changes the table is bound under the catalog it finds when it has the lock.
/// Counted at both bindings, the fifth execution was a sixth plan: it chose with five custom
/// plans behind it, took the generic one, and pg_prepared_statements read 1 and 5 where
/// PostgreSQL reads 0 and 5 (regress's plancache beside other sessions' DDL). The generic
/// plan's count the same way. And the plan's cost goes with its count: a statement whose
/// generic plan costs 13.86 and whose custom plans cost 13.30 each (8.30 and planning) makes
/// custom plans for good in PostgreSQL; with one plan's cost too many in five plans' total
/// their average read 15.96, and the sixth execution took the generic plan and kept it
/// (generic_plans 2, custom_plans 5 after seven executions, where PostgreSQL 18.6 reads 0
/// and 7).
#[test]
fn an_execution_bound_again_counts_one_plan() {
    use pg_engine::session::{Session, state::SessionState};
    let dir = tempfile::tempdir().unwrap();
    let mut a = engine_session(open_store(dir.path()), "kept");
    a.query("CREATE TABLE pc (id int PRIMARY KEY, c int)").unwrap();
    a.query("INSERT INTO pc SELECT g, CASE WHEN g <= 1000 THEN 1 ELSE 2 END FROM generate_series(1, 1001) g").unwrap();
    a.query("CREATE INDEX pc_c ON pc (c)").unwrap();
    a.query("ANALYZE pc").unwrap();
    a.query("PREPARE q (int) AS SELECT count(*) FROM pc WHERE c = $1").unwrap();
    let counts_of = |s: &mut Session, name: &str| {
        let r = s.query(&format!("SELECT generic_plans, custom_plans FROM pg_prepared_statements WHERE name = '{name}'")).unwrap();
        let row = &r.last().unwrap().rows[0];
        (row[0].clone(), row[1].clone())
    };
    let counts = |s: &mut Session| counts_of(s, "q");
    // `a` runs `sql` while another transaction, which has changed `table`, holds its lock,
    // and commits once `a` waits for it.
    let mut step = 0;
    let mut waits_on = |a: &mut Session, table: &str, sql: &str| {
        step += 1;
        let (db, cluster, ddl) = (a.state.db.clone(), a.state.cluster.clone(), format!("ALTER TABLE {table} ADD COLUMN z{step} int"));
        let (locked, is_locked) = std::sync::mpsc::channel();
        let other = std::thread::spawn(move || {
            let mut b = Session::new(SessionState::new(db, cluster, "postgres", 4250));
            b.query("BEGIN").unwrap();
            b.query(&ddl).unwrap();
            locked.send(()).unwrap();
            let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while one(&mut b, "SELECT count(*) FROM pg_locks WHERE NOT granted") != Some(Value::Int8(1)) {
                assert!(std::time::Instant::now() < until, "the statement never waited for the lock");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            b.query("COMMIT").unwrap();
        });
        is_locked.recv().unwrap();
        let r = a.query(sql).map(|_| ()).map_err(|e| e.message.clone());
        other.join().unwrap();
        r
    };
    let mut waits = |a: &mut Session, sql: &str| waits_on(a, "pc", sql);
    // Four custom plans, the fourth bound twice.
    for _ in 0..3 {
        a.query("EXECUTE q(1)").unwrap();
    }
    waits(&mut a, "EXECUTE q(1)").unwrap();
    assert_eq!(counts(&mut a), (Value::Int8(0), Value::Int8(4)));
    // The fifth, bound twice, is the fifth custom plan: not a sixth plan's choice.
    waits(&mut a, "EXECUTE q(1)").unwrap();
    assert_eq!(counts(&mut a), (Value::Int8(0), Value::Int8(5)));
    // A generic plan bound twice.
    a.query("SET plan_cache_mode = force_generic_plan").unwrap();
    waits(&mut a, "EXECUTE q(1)").unwrap();
    assert_eq!(counts(&mut a), (Value::Int8(1), Value::Int8(5)));
    a.query("EXECUTE q(2)").unwrap();
    assert_eq!(counts(&mut a), (Value::Int8(2), Value::Int8(5)));
    assert_eq!(one(&mut a, "SELECT count(*) FROM pc WHERE c = 1"), Some(Value::Int8(1000)));
    // The cost with the count. A value one row has (a custom plan's index scan of 1 row,
    // 8.30) where the column's values have three rows on average (the generic plan's, 13.86):
    // dearer than the custom plans with their planning (13.30), by less than a fifth.
    a.query("CREATE TABLE band (id int PRIMARY KEY, c int, pad text)").unwrap();
    a.query("INSERT INTO band SELECT i, CASE WHEN i % 3 = 0 THEN i / 3 ELSE 0 END, repeat('x', 60) FROM generate_series(1, 3000) i").unwrap();
    a.query("CREATE INDEX band_c ON band (c)").unwrap();
    a.query("ANALYZE band").unwrap();
    a.query("RESET plan_cache_mode").unwrap();
    a.query("PREPARE b (int) AS SELECT id FROM band WHERE c = $1").unwrap();
    let cost = |s: &mut Session, mode: &str| {
        s.query(&format!("SET plan_cache_mode = {mode}")).unwrap();
        let r = s.query("EXPLAIN EXECUTE b(500)").unwrap();
        s.query("RESET plan_cache_mode").unwrap();
        format!("{:?}", r.last().unwrap().rows[0][0])
    };
    let mut c = Session::new(SessionState::new(a.state.db.clone(), a.state.cluster.clone(), "postgres", 4251));
    c.query("PREPARE b (int) AS SELECT id FROM band WHERE c = $1").unwrap();
    let (custom, generic) = (cost(&mut c, "force_custom_plan"), cost(&mut c, "force_generic_plan"));
    assert!(custom.contains("(cost=0.28..8.30 rows=1 ") && generic.contains("(cost=0.28..13.86 rows=3 "), "{custom} {generic}");
    drop(c);
    for _ in 0..2 {
        a.query("EXECUTE b(500)").unwrap();
    }
    drop(waits);
    waits_on(&mut a, "band", "EXECUTE b(500)").unwrap();
    assert_eq!(counts_of(&mut a, "b"), (Value::Int8(0), Value::Int8(3)));
    for _ in 0..4 {
        a.query("EXECUTE b(500)").unwrap();
    }
    assert_eq!(counts_of(&mut a, "b"), (Value::Int8(0), Value::Int8(7)));
    // The same when the plan bound twice is the statement's first (its cost not found yet).
    a.query("PREPARE b1 (int) AS SELECT id FROM band WHERE c = $1").unwrap();
    waits_on(&mut a, "band", "EXECUTE b1(500)").unwrap();
    assert_eq!(counts_of(&mut a, "b1"), (Value::Int8(0), Value::Int8(1)));
    for _ in 0..6 {
        a.query("EXECUTE b1(500)").unwrap();
    }
    assert_eq!(counts_of(&mut a, "b1"), (Value::Int8(0), Value::Int8(7)));
    // EXPLAIN EXECUTE's plan, custom and generic, and a SQL function's.
    a.query("PREPARE b2 (int) AS SELECT id FROM band WHERE c = $1").unwrap();
    waits_on(&mut a, "band", "EXPLAIN EXECUTE b2(500)").unwrap();
    waits_on(&mut a, "band", "EXPLAIN ANALYZE EXECUTE b2(500)").unwrap();
    a.query("SET plan_cache_mode = force_generic_plan").unwrap();
    waits_on(&mut a, "band", "EXPLAIN EXECUTE b2(500)").unwrap();
    a.query("RESET plan_cache_mode").unwrap();
    assert_eq!(counts_of(&mut a, "b2"), (Value::Int8(1), Value::Int8(2)));
    a.query("CREATE FUNCTION two(i int) RETURNS SETOF int LANGUAGE sql AS 'SELECT 1; SELECT id FROM band WHERE c = i'").unwrap();
    for n in 1..=3 {
        waits_on(&mut a, "band", "SELECT two(500)").unwrap();
        let plans = a.state.sql_fn_plans.borrow();
        assert_eq!(plans.iter().filter(|(k, _)| k.1 == 1).map(|(_, p)| p.custom).collect::<Vec<_>>(), [n]);
    }
    // And PL/pgSQL's.
    a.query("CREATE FUNCTION pl(i int) RETURNS int LANGUAGE plpgsql AS 'DECLARE x int; BEGIN SELECT id INTO x FROM band WHERE c = i; RETURN x; END'").unwrap();
    for n in 1..=3 {
        waits_on(&mut a, "band", "SELECT pl(500)").unwrap();
        assert_eq!(a.state.pl_plans.borrow().values().map(|p| p.custom).max(), Some(n));
    }
}

/// The same beside sessions that commit DDL without a pause, on tables of their own: each execution
/// counts one plan, five custom ones and then, as cheap, the generic one.
#[test]
fn executions_beside_ddl_without_a_pause_count_one_plan_each() {
    use pg_engine::session::{Session, state::SessionState};
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let mut a = engine_session(open_store(dir.path()), "kept");
    a.query("CREATE TABLE pc (id int PRIMARY KEY, c int)").unwrap();
    a.query("INSERT INTO pc SELECT g, g FROM generate_series(1, 1000) g").unwrap();
    a.query("ANALYZE pc").unwrap();
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        for k in 0..3 {
            let (db, cluster, stop) = (a.state.db.clone(), a.state.cluster.clone(), &stop);
            scope.spawn(move || {
                let mut b = Session::new(SessionState::new(db, cluster, "postgres", 4260 + k));
                while !stop.load(Ordering::Relaxed) {
                    b.query(&format!("CREATE TABLE made{k} (i int)")).unwrap();
                    b.query(&format!("DROP TABLE made{k}")).unwrap();
                }
            });
        }
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for (name, run) in [("q", "EXECUTE q(7)"), ("e", "EXPLAIN EXECUTE e(7)"), ("x", "")] {
                let sql = "SELECT c FROM pc WHERE id = $1";
                if !run.is_empty() {
                    a.query(&format!("PREPARE {name} (int) AS {sql}")).unwrap();
                }
                for n in 1..=8 {
                    match run {
                        "" => drop(ext(&mut a, name, "SELECT c FROM pc WHERE id = $1::int", &[Some("7")]).unwrap()),
                        run => drop(a.query(run).unwrap()),
                    }
                    let r = a.query(&format!("SELECT custom_plans, generic_plans FROM pg_prepared_statements WHERE name = '{name}'")).unwrap();
                    assert_eq!(r.last().unwrap().rows[0], [Value::Int8(n.min(5)), Value::Int8((n - 5).max(0))], "{name}, execution {n}");
                }
            }
        }));
        stop.store(true, Ordering::Relaxed);
        done.unwrap_or_else(|e| std::panic::resume_unwind(e));
    });
}

/// A statement kept, run in a transaction with DDL of its own that is none of the statement's, then once more after that
/// was undone, or committed: it ends, with the right answer. (Kept as bound over a catalog that is no more, it was bound
/// again without an end, and no cancel was seen.)
#[test]
fn a_kept_statement_ends_after_ddl_that_was_undone() {
    const MID: [(&str, &str); 9] = [
        ("CREATE TABLE q (i int)", "ROLLBACK"),
        ("CREATE TEMP TABLE q (i int)", "ROLLBACK"),
        ("CREATE INDEX ui ON u (i)", "ROLLBACK"),
        ("ANALYZE u", "ROLLBACK"),
        ("CREATE INDEX ti ON t (b)", "ROLLBACK"),
        ("SAVEPOINT s; CREATE TABLE q (i int)", "ROLLBACK TO s"),
        ("CREATE TABLE q0 (i int); SAVEPOINT s; CREATE INDEX ui ON u (i)", "ROLLBACK TO s"),
        ("CREATE TABLE q (i int); SAVEPOINT s; DROP TABLE q", "RELEASE s"),
        ("CREATE TABLE q (i int)", "COMMIT"),
    ];
    let (done, ended) = std::sync::mpsc::channel();
    let at = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let now = at.clone();
    std::thread::spawn(move || {
        for (mid, undo) in MID {
            for write in [false, true] {
                for how in ["EXECUTE", "named", "unnamed", "simple"] {
                    *now.lock().unwrap() = format!("{mid}; {undo}; {how}, a write: {write}");
                    let dir = tempfile::tempdir().unwrap();
                    let mut s = engine_session(open_store(dir.path()), "kept");
                    s.query("CREATE TABLE t (a int PRIMARY KEY, b int); INSERT INTO t VALUES (1, 0); CREATE TABLE u (i int); INSERT INTO u VALUES (1)").unwrap();
                    let sql = if write { "UPDATE t SET b = b + 1 WHERE a = 1 RETURNING b" } else { "SELECT b FROM t WHERE a = 1" };
                    s.query(&format!("PREPARE k AS {sql}")).unwrap();
                    let run = |s: &mut Session, n: i32| {
                        let want = Value::Int4(if write { n } else { 0 });
                        match how {
                            "EXECUTE" => assert_eq!(one(s, "EXECUTE k"), Some(want), "{}", now.lock().unwrap()),
                            "simple" => assert_eq!(one(s, sql), Some(want), "{}", now.lock().unwrap()),
                            how => assert_eq!(ext(s, if how == "named" { "n" } else { "" }, sql, &[]).unwrap(), format!("{want:?}"), "{}", now.lock().unwrap()),
                        }
                    };
                    for n in 1..=3 {
                        run(&mut s, n);
                    }
                    s.query(&format!("BEGIN; {mid}")).unwrap();
                    run(&mut s, 4);
                    s.query(undo).unwrap();
                    let kept = if undo == "ROLLBACK" || undo.contains("TO s") { 3 } else { 4 };
                    run(&mut s, kept + 1);
                    run(&mut s, kept + 2);
                }
            }
        }
        done.send(()).unwrap();
    });
    if let Err(e) = ended.recv_timeout(std::time::Duration::from_secs(120)) {
        panic!("{e:?} at {}", at.lock().unwrap_or_else(|e| e.into_inner()));
    }
}

/// Writers in transactions of many statements, whose locks are held already, while other sessions make and drop tables
/// that are none of theirs: a plan several sessions share is moved on to a newer catalog by one while another is still in
/// the older; and a transaction with changes of its own follows theirs, its catalog getting a new version. No statement is
/// refused for that, nor (a debug build) taken for one bound before its locks.
#[test]
fn others_ddl_refuses_no_write() {
    use pg_engine::session::{Session, state::SessionState};
    let dir = tempfile::tempdir().unwrap();
    let mut a = engine_session(open_store(dir.path()), "kept");
    a.query("CREATE TABLE t (k int PRIMARY KEY, n int); INSERT INTO t SELECT g, 0 FROM generate_series(1, 40) g; CREATE TABLE grows (i int)").unwrap();
    // What each transaction does first: nothing; a temporary table; a change of a table of its own; one undone; both.
    const FIRST: [&str; 5] = [
        "",
        "CREATE TEMP TABLE mine (i int) ON COMMIT DROP",
        "ALTER TABLE ownJ ADD c int; ALTER TABLE ownJ DROP c",
        "SAVEPOINT s; CREATE TABLE goneJ (i int); ROLLBACK TO s",
        "CREATE TEMP TABLE mine (i int) ON COMMIT DROP; SAVEPOINT s; ALTER TABLE ownJ ADD c int; ROLLBACK TO s",
    ];
    let end = std::time::Instant::now() + std::time::Duration::from_secs(6);
    let going = || std::time::Instant::now() < end;
    let ran = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for (j, first) in (1..).zip(FIRST) {
            let (db, cluster, ran) = (a.state.db.clone(), a.state.cluster.clone(), &ran);
            scope.spawn(move || {
                let mut s = Session::new(SessionState::new(db, cluster, "postgres", 4270 + j));
                s.query(&format!("CREATE TABLE own{j} (i int); PREPARE u(int) AS UPDATE t SET n = n + 1 WHERE k = $1")).unwrap();
                let first = first.replace('J', &j.to_string());
                let mut n = 0;
                while going() {
                    s.query(&format!("BEGIN; {first}")).unwrap();
                    for i in 0..20 {
                        let sql = match i % 4 {
                            0 => format!("EXECUTE u({j})"),
                            1 => format!("INSERT INTO grows VALUES ({j})"),
                            2 => format!("SELECT n FROM t WHERE k = {j} FOR UPDATE"),
                            _ => format!("UPDATE t SET n = n + 1 WHERE k = {j}"),
                        };
                        s.query(&sql).unwrap_or_else(|e| panic!("{first}; {sql}: {} {}", e.code, e.message));
                        ran.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    s.query("COMMIT").unwrap();
                    n += 10;
                }
                assert_eq!(one(&mut s, &format!("SELECT n FROM t WHERE k = {j}")), Some(Value::Int4(n)), "{first}");
            });
        }
        for j in 0..3 {
            let (db, cluster) = (a.state.db.clone(), a.state.cluster.clone());
            scope.spawn(move || {
                let mut s = Session::new(SessionState::new(db, cluster, "postgres", 4280 + j));
                while going() {
                    s.query(&format!("CREATE TABLE z{j} (i int)")).unwrap();
                    s.query(&format!("BEGIN; ALTER TABLE z{j} ADD x int; ROLLBACK")).unwrap();
                    s.query(&format!("DROP TABLE z{j}")).unwrap();
                }
            });
        }
    });
    assert!(ran.into_inner() > 100);
}

/// Transactions with DDL of their own again and again, kept, undone and released in any order, with kept statements of every
/// kind between, beside sessions whose DDL commits all the time: each statement ends, with the right answer.
#[test]
fn kept_statements_among_own_ddl_undone_and_not() {
    use pg_engine::session::{Session, state::SessionState};
    let dir = tempfile::tempdir().unwrap();
    let mut a = engine_session(open_store(dir.path()), "kept");
    a.query("CREATE TABLE a (w int, k int, n int DEFAULT 0, PRIMARY KEY (w, k)); INSERT INTO a SELECT w, k, 0 FROM generate_series(1, 4) w, generate_series(1, 5) k; CREATE TABLE o (i int); INSERT INTO o VALUES (1), (2), (3);
        CREATE FUNCTION f(int) RETURNS int LANGUAGE sql STABLE AS 'SELECT $1 + count(*)::int FROM o'; CREATE FUNCTION pl(int, int) RETURNS int LANGUAGE plpgsql AS 'BEGIN UPDATE a SET n = n + 1 WHERE w = $1 AND k = $2; RETURN f(0); END';
        CREATE FUNCTION pd(int) RETURNS int LANGUAGE plpgsql AS 'DECLARE r int; BEGIN BEGIN CREATE TABLE pdt (i int); PERFORM count(*) FROM a WHERE w = $1; RAISE EXCEPTION ''x''; EXCEPTION WHEN raise_exception THEN NULL; END; SELECT count(*) INTO r FROM a WHERE w = $1; RETURN r; END'").unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(8);
    let going = move || std::time::Instant::now() < end;
    let (done, ended) = std::sync::mpsc::channel();
    let start = |n: i32| (a.state.db.clone(), a.state.cluster.clone(), 4290 + n);
    for w in 1..=4 {
        let ((db, cluster, pid), done) = (start(w), done.clone());
        std::thread::spawn(move || {
            let mut s = Session::new(SessionState::new(db, cluster, "postgres", pid));
            let mut seed = (w as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let mut r = move |n: u64| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed % n
            };
            s.query(&format!("PREPARE u(int) AS UPDATE a SET n = n + 1 WHERE w = {w} AND k = $1; PREPARE s AS SELECT count(*)::int FROM a WHERE w = {w}")).unwrap();
            let (mut want, mut made) = (0, 0);
            while going() {
                s.query("BEGIN").unwrap();
                let (mut add, mut points, mut said) = (0, Vec::new(), Vec::new());
                for _ in 0..2 + r(12) {
                    made += 1;
                    let k = 1 + r(5);
                    let (sql, answer, more) = match r(20) {
                        0 => (format!("CREATE TABLE m{w}_{made} (i int)"), None, 0),
                        1 => (format!("CREATE TEMP TABLE tm{w}_{made} (i int)"), None, 0),
                        2 => (format!("CREATE TABLE m{w}_{made} (i int); DROP TABLE m{w}_{made}"), None, 0),
                        3 => (format!("CREATE VIEW v{w}_{made} AS SELECT 1"), None, 0),
                        4 | 5 => {
                            points.push(add);
                            (format!("SAVEPOINT s{}", points.len() - 1), None, 0)
                        }
                        6 | 7 if !points.is_empty() => {
                            let to = r(points.len() as u64) as usize;
                            add = points[to];
                            points.truncate(to + 1);
                            (format!("ROLLBACK TO s{to}"), None, 0)
                        }
                        8 if !points.is_empty() => {
                            points.pop();
                            (format!("RELEASE s{}", points.len()), None, 0)
                        }
                        9..=11 => (format!("EXECUTE u({k})"), None, 1),
                        12 | 13 => (format!("UPDATE a SET n = n + 1 WHERE w = {w} AND k = {k}"), None, 1),
                        14 => (format!("SELECT pl({w}, {k})"), Some(3), 1),
                        15 => (format!("SELECT pd({w})"), Some(5), 0),
                        16 => (format!("SELECT count(*)::int FROM a WHERE w = {w}"), Some(5), 0),
                        17 => (format!("CREATE TEMP TABLE ct{made} AS EXECUTE s; SELECT count FROM ct{made}"), Some(5), 0),
                        _ => ("EXECUTE s".to_string(), Some(5), 0),
                    };
                    said.push(sql.clone());
                    let got = s.query(&sql).unwrap_or_else(|e| panic!("{said:?}: {} {}", e.code, e.message));
                    if let Some(answer) = answer {
                        assert_eq!(got.last().unwrap().rows[0][0], Value::Int4(answer), "{said:?}");
                    }
                    add += more;
                }
                assert_eq!(one(&mut s, &format!("SELECT sum(n)::int FROM a WHERE w = {w}")), Some(Value::Int4(want + add)), "{said:?}");
                match r(10) {
                    0..=6 => {
                        s.query("COMMIT").unwrap();
                        want += add;
                    }
                    _ => drop(s.query("ROLLBACK").unwrap()),
                }
            }
            assert!(want > 0);
            done.send(w).unwrap();
        });
    }
    for j in 0..2 {
        let (db, cluster, pid) = start(10 + j);
        std::thread::spawn(move || {
            let mut s = Session::new(SessionState::new(db, cluster, "postgres", pid));
            while going() {
                s.query(&format!("CREATE TABLE z{j} (i int); DROP TABLE z{j}")).unwrap();
                s.query(&format!("CREATE OR REPLACE FUNCTION h{j}() RETURNS int LANGUAGE sql AS 'SELECT 1'; COMMENT ON TABLE o IS '{j}'")).unwrap();
                s.query(&format!("BEGIN; CREATE TABLE y{j} (i int); ROLLBACK")).unwrap();
            }
        });
    }
    drop(done);
    let all: std::collections::BTreeSet<i32> = (0..4).filter_map(|_| ended.recv_timeout(std::time::Duration::from_secs(90)).ok()).collect();
    assert_eq!(all, (1..=4).collect(), "the writers that ended well");
}

/// A subquery's row descriptor survives both custom and cached plans.
/// A base value cannot fill a domain field, even when it meets the check.
#[test]
fn returned_subqueries_keep_their_declared_field_types() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "kept");
    s.query("CREATE DOMAIN ud AS int CHECK (VALUE > 0)").unwrap();
    s.query("CREATE TYPE uct AS (f ud, g text)").unwrap();
    s.query("CREATE FUNCTION un(i int) RETURNS SETOF uct LANGUAGE plpgsql AS $$ BEGIN RETURN NEXT (SELECT ROW(i, 'x'::text)); END $$").unwrap();
    s.query("CREATE FUNCTION ur(i int) RETURNS uct LANGUAGE plpgsql AS $$ BEGIN RETURN (SELECT ROW(i, 'x'::text)); END $$").unwrap();
    for i in 0..8 {
        for (sql, at) in [
            (format!("SELECT * FROM un({i})"), "at RETURN NEXT"),
            (format!("SELECT ur({i})"), "while casting return value to function's return type"),
        ] {
            let e = s.query(&sql).map(|_| ()).unwrap_err();
            assert_eq!(e.code, "42804", "{sql}: {e:?}");
            assert!(format!("{:?}", e.context).contains(at), "{sql}: raised in the function, {at}: {e:?}");
        }
    }
    s.query("CREATE FUNCTION ok(i ud) RETURNS uct LANGUAGE plpgsql AS $$ BEGIN RETURN (SELECT ROW(i, 'x'::text)); END $$").unwrap();
    for i in 1..=8 {
        assert_eq!(one(&mut s, &format!("SELECT (ok({i})).f")), Some(Value::Int4(i)));
    }
    assert_eq!(s.query("SELECT ok(0)").map(|_| ()).unwrap_err().code, "23514");
}

/// The unnamed portal (`session::Portals`' slot): each Bind replaces it, a named portal stays
/// beside it until a Close ends it.
#[test]
fn each_bind_replaces_the_unnamed_portal() {
    use pg_engine::session::Outcome;
    let dir = tempfile::tempdir().unwrap();
    let mut a = engine_session(open_store(dir.path()), "kept");
    a.query("CREATE TABLE acc (id int PRIMARY KEY, bal bigint NOT NULL)").unwrap();
    a.query("INSERT INTO acc VALUES (1, 1)").unwrap();
    let rows = |o: (Outcome, bool)| match o.0 {
        Outcome::Done(q) => format!("{:?}", q.rows),
        _ => String::new(),
    };
    a.query("BEGIN").unwrap();
    a.parse_message("q", "SELECT bal + $1 FROM acc WHERE id = 1", &[]).unwrap();
    a.bind_message("", "q", vec![Some(b"100".to_vec())], &[], Vec::new(), false).unwrap();
    a.bind_message("p", "q", vec![Some(b"200".to_vec())], &[], Vec::new(), false).unwrap();
    a.bind_message("", "q", vec![Some(b"300".to_vec())], &[], Vec::new(), false).unwrap();
    assert_eq!(rows(a.execute_portal("", 0).unwrap()), format!("{:?}", [[Value::Int8(301)]]));
    assert_eq!(rows(a.execute_portal("p", 0).unwrap()), format!("{:?}", [[Value::Int8(201)]]));
    a.close_portal("p").unwrap();
    let Err(e) = a.execute_portal("p", 0) else { panic!("portal p ran after its Close") };
    assert_eq!(e.into_data().message, "portal \"p\" does not exist");
    a.sync().unwrap();
    a.query("COMMIT").unwrap();
}

/// A value compared with a virtual generated column or with a column cast to the value's type
/// is estimated from another expression's statistics; one that is a LIMIT too decides how many
/// rows the plan is made for.
#[test]
fn no_plan_is_kept_for_a_value_estimated_elsewhere() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "elsewhere");
    for q in [
        "SET max_parallel_workers_per_gather = 0",
        "CREATE TABLE a (id int PRIMARY KEY, b int)",
        "CREATE TABLE d (aid int, x int, v int GENERATED ALWAYS AS (aid) VIRTUAL)",
        "CREATE TABLE e (aid int, x int)",
        "CREATE TABLE l (aid bigint, x int)",
        "ALTER TABLE e ALTER aid SET STATISTICS 0",
        "ALTER TABLE l ALTER aid SET STATISTICS 0",
        "INSERT INTO a SELECT g, g FROM generate_series(1, 30000) g",
        "INSERT INTO d SELECT CASE WHEN g % 10 = 0 THEN 1 ELSE g END, g FROM generate_series(1, 30000) g",
        "INSERT INTO e SELECT aid, x FROM d",
        "INSERT INTO l SELECT 1 + g % 30, g FROM generate_series(1, 9000) g",
        "CREATE INDEX d_aid ON d (aid)",
        "CREATE INDEX e_num ON e ((aid::numeric))",
        "CREATE INDEX l_aid ON l (aid)",
        "CREATE INDEX l_x ON l (x)",
        "VACUUM ANALYZE a",
        "VACUUM ANALYZE d",
        "VACUUM ANALYZE e",
        "VACUUM ANALYZE l",
        "SET plan_cache_mode = force_custom_plan",
    ] {
        s.query(q).unwrap_or_else(|e| panic!("{q}: {e:?}"));
    }
    let (kept, custom) = (s.kept_plan_uses(), s.generic_custom_uses());
    let v = |v: &str| format!("SELECT count(a.b) FROM a JOIN d ON d.x = a.id WHERE d.v = {v}");
    let e = |v: &str| format!("SELECT count(a.b) FROM a JOIN e ON e.x = a.id WHERE e.aid = {v}");
    for k in [7, 8, 11, 1] {
        let want = Some(Value::Int8(if k == 1 { 3001 } else { 1 }));
        assert_eq!(one(&mut s, &v(&k.to_string())), want);
        assert_eq!(one(&mut s, &e(&format!("{k}.0"))), want);
        ext(&mut s, "", &v("$1"), &[Some(&k.to_string())]).unwrap();
        ext(&mut s, "", &e("$1::numeric"), &[Some(&k.to_string())]).unwrap();
    }
    // (One key twice is one row: 18.6 removes the self join.)
    for (i, j) in [(1, 2), (3, 4), (5, 6), (7, 7)] {
        let q = |i: &str, j: &str| format!("SELECT p.b, q.b FROM a p JOIN a q ON p.b = q.b WHERE p.id = {i} AND q.id = {j}");
        assert_eq!(s.query(&q(&i.to_string(), &j.to_string())).unwrap().last().unwrap().rows.len(), (i == j) as usize);
        ext(&mut s, "", &q("$1", "$2"), &[Some(&i.to_string()), Some(&j.to_string())]).ok();
    }
    for k in ["2", "3", "3000"] {
        ext(&mut s, "", "SELECT x FROM l WHERE aid = $1 ORDER BY x LIMIT $1", &[Some(k)]).unwrap();
    }
    assert_eq!((s.kept_plan_uses() - kept, s.generic_custom_uses() - custom), (0, 0));
}

/// A sub-select run for each row of the query around it asks the planner about its own nodes
/// once, not once a row: as many EXPLAIN trees are built for 200 outer rows as for 20.
#[test]
fn a_sub_select_asks_its_plan_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "once");
    for q in [
        "CREATE TABLE o (id int PRIMARY KEY, x int, y int)",
        "INSERT INTO o SELECT i, i % 40, i FROM generate_series(1, 200) i",
        "CREATE TABLE t (id int PRIMARY KEY, a int, b int, s text, n numeric)",
        "INSERT INTO t SELECT i, i % 37, i % 200 + 1, 's' || i % 11, i % 5 FROM generate_series(1, 8000) i",
        "CREATE INDEX ON t (b)",
        "CREATE TABLE u (id int PRIMARY KEY, a int, b int)",
        "INSERT INTO u SELECT i, i % 41, i % 200 + 1 FROM generate_series(1, 8000) i",
        "CREATE INDEX ON u (b)",
        "VACUUM ANALYZE o",
        "VACUUM ANALYZE t",
        "VACUUM ANALYZE u",
        "SET max_parallel_workers_per_gather = 0",
    ] {
        s.query(q).unwrap_or_else(|e| panic!("{q}: {e:?}"));
    }
    let t = "FROM t WHERE t.b = o.y";
    let u = "FROM u WHERE u.b = o.y";
    let mut per_row = Vec::new();
    for hashagg in ["on", "off"] {
        s.query(&format!("SET enable_hashagg = {hashagg}")).unwrap();
        for sub in [
            format!("SELECT DISTINCT a, s {t}"),
            format!("SELECT DISTINCT n {t}"),
            format!("SELECT DISTINCT a {t} LIMIT 3"),
            format!("SELECT DISTINCT a {t} ORDER BY a DESC LIMIT 3"),
            format!("SELECT DISTINCT n, s {t} ORDER BY n"),
            format!("SELECT a {t} UNION SELECT a {u}"),
            format!("SELECT a {t} INTERSECT SELECT a {u}"),
            format!("SELECT a {t} EXCEPT ALL SELECT a {u}"),
            format!("SELECT a {t} EXCEPT SELECT a {u} ORDER BY 1 LIMIT 3"),
            format!("SELECT a, s, count(*) {t} GROUP BY a, s"),
            format!("SELECT a, count(DISTINCT s) {t} GROUP BY a"),
            format!("SELECT a, s, count(*) {t} GROUP BY ROLLUP (a, s)"),
            format!("SELECT a, s, count(*) {t} GROUP BY GROUPING SETS ((a), (s))"),
        ] {
            let mut run = |n: u32| {
                let q = format!("SELECT sum((SELECT count(*) FROM ({sub}) s)) FROM o WHERE o.id <= {n}");
                let before = pg_engine::sql::explain::levels_made();
                one(&mut s, &q);
                pg_engine::sql::explain::levels_made() - before
            };
            let (few, many) = (run(20), run(200));
            if many > few + 20 {
                per_row.push(format!("hashagg {hashagg}: {few} trees for 20 rows, {many} for 200: {sub}"));
            }
        }
    }
    assert!(per_row.is_empty(), "{}", per_row.join("\n"));
}

/// `bodies_of_functions_forget_what_was_undone` of plans that are made in the transaction that is undone: those before were there,
/// and only followed it. The body of a function in such a plan is planned over the undone catalog, whose version is the higher one.
/// (Two things prevent that, and either is enough: `planepoch::note_sql_body` and `perms::Undone`. This is red without both.)
#[test]
fn plans_made_over_what_was_undone_are_gone_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "made");
    s.query("CREATE TABLE o (i int); INSERT INTO o VALUES (1);
        CREATE FUNCTION n(int) RETURNS int LANGUAGE sql STABLE AS 'SELECT $1 + count(*)::int FROM o';
        CREATE FUNCTION many(int) RETURNS bool LANGUAGE sql STABLE AS 'SELECT count(*) < 2 FROM o';
        CREATE FUNCTION step(int, int) RETURNS int LANGUAGE sql STABLE AS 'SELECT $1 + $2 + count(*)::int FROM o';
        CREATE FUNCTION rows() RETURNS SETOF int LANGUAGE sql VOLATILE AS 'SELECT count(*)::int FROM o';
        CREATE TYPE c AS (a int); CREATE FUNCTION f(c) RETURNS int LANGUAGE sql STABLE AS 'SELECT $1.a + count(*)::int FROM o';
        CREATE OPERATOR ### (RIGHTARG = int, FUNCTION = n); CREATE CAST (c AS int) WITH FUNCTION f(c);
        CREATE AGGREGATE g(int) (SFUNC = step, STYPE = int, INITCOND = '0');
        CREATE TABLE def (a int, b int DEFAULT n(0));
        CREATE TABLE trg (a int); CREATE FUNCTION tf() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN NEW.a := -1; RETURN NEW; END';
        CREATE TRIGGER t BEFORE INSERT ON trg FOR EACH ROW WHEN (NOT many(NEW.a)) EXECUTE FUNCTION tf();
        CREATE VIEW v AS SELECT ### 1 AS a").unwrap();
    // (`@`: a statement of its own each time.)
    let cases = [
        ("INSERT INTO def(a) VALUES (1) RETURNING b AS x@", 1, 3),
        ("INSERT INTO trg VALUES (1) RETURNING a AS x@", 1, -1),
        ("SELECT ### 1 AS x@", 2, 4),
        ("SELECT a AS x@ FROM v", 2, 4),
        ("SELECT ROW(1)::c::int AS x@", 2, 4),
        ("SELECT g(v) AS x@ FROM (VALUES (1)) q(v)", 2, 4),
        ("SELECT n(1) AS x@", 2, 4),
        ("SELECT r AS x@ FROM rows() r", 1, 3),
    ];
    let other = "DROP TABLE o; CREATE TABLE o (i int); INSERT INTO o VALUES (1), (2), (3)";
    let ends = [("BEGIN", "ROLLBACK"), ("BEGIN; SAVEPOINT y", "ROLLBACK TO y; COMMIT"), ("BEGIN; SAVEPOINT y", "ROLLBACK TO y")];
    for (n, (begin, end)) in ends.iter().enumerate() {
        let sql = |c: &str| c.replace('@', &n.to_string());
        for (k, c) in cases.iter().enumerate() {
            s.query(&format!("PREPARE m{n}_{k} AS {}", sql(c.0))).unwrap();
        }
        let round = |s: &mut pg_engine::session::Session, undone: bool| {
            for (k, (c, now, then)) in cases.iter().enumerate() {
                let want = Value::Int4(if undone { *now } else { *then });
                for how in [format!("EXECUTE m{n}_{k}"), sql(c)] {
                    assert_eq!(one(s, &how), Some(want.clone()), "{how}: {c}, {begin} .. {end}, undone {undone}");
                }
                assert_eq!(ext(s, "", &sql(c), &[]).unwrap(), format!("{want:?}"), "{c}, {begin} .. {end}, undone {undone}");
            }
        };
        s.query(&format!("{begin}; {other}")).unwrap();
        for _ in 0..3 {
            round(&mut s, false);
        }
        s.query(end).unwrap();
        for _ in 0..2 {
            round(&mut s, true);
        }
        s.query("ROLLBACK").unwrap();
    }
}

/// An SQL function's body is a plan within the statement's, wherever the call stands, and what the session undid of its
/// own DDL is gone from it: a function hidden in a default, a check, a domain, an operator, a cast, an aggregate, a
/// trigger's WHEN or a policy read the undone table on, and a row of what it said was stored. And a sequence read as a
/// table is read when the statement runs.
#[test]
fn bodies_of_functions_forget_what_was_undone() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "kept");
    s.query("CREATE TABLE o (i int); INSERT INTO o VALUES (1);
        CREATE FUNCTION n(int) RETURNS int LANGUAGE sql STABLE AS 'SELECT $1 + count(*)::int FROM o';
        CREATE FUNCTION many(int) RETURNS bool LANGUAGE sql STABLE AS 'SELECT count(*) < 2 FROM o';
        CREATE FUNCTION step(int, int) RETURNS int LANGUAGE sql STABLE AS 'SELECT $1 + $2 + count(*)::int FROM o';
        CREATE TYPE c AS (a int); CREATE FUNCTION f(c) RETURNS int LANGUAGE sql STABLE AS 'SELECT $1.a + count(*)::int FROM o';
        CREATE OPERATOR ### (RIGHTARG = int, FUNCTION = n); CREATE CAST (c AS int) WITH FUNCTION f(c);
        CREATE AGGREGATE g(int) (SFUNC = step, STYPE = int, INITCOND = '0'); CREATE DOMAIN d AS int CHECK (many(VALUE));
        CREATE TABLE def (a int, b int DEFAULT n(0)); CREATE TABLE chk (a int CHECK (many(a)));
        CREATE TABLE trg (a int); CREATE FUNCTION tf() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN NEW.a := -1; RETURN NEW; END';
        CREATE TRIGGER t BEFORE INSERT ON trg FOR EACH ROW WHEN (NOT many(NEW.a)) EXECUTE FUNCTION tf();
        CREATE TABLE sec (a int); INSERT INTO sec VALUES (1); CREATE POLICY p ON sec USING (many(a)); ALTER TABLE sec ENABLE ROW LEVEL SECURITY;
        ALTER TABLE sec FORCE ROW LEVEL SECURITY; CREATE ROLE reads; GRANT SELECT ON sec, o TO reads; CREATE VIEW v AS SELECT ### 1 AS a").unwrap();
    let cases = [
        ("INSERT INTO def(a) VALUES (1) RETURNING b", 1),
        ("INSERT INTO chk(a) VALUES (1) RETURNING a", 1),
        ("INSERT INTO trg VALUES (1) RETURNING a", 1),
        ("SELECT 1::d::int", 1),
        ("SELECT ### 1", 2),
        ("SELECT a FROM v", 2),
        ("SELECT ROW(1)::c::int", 2),
        ("SELECT g(v) FROM (VALUES (1)) q(v)", 2),
        ("SELECT n(1)", 2),
        ("SELECT count(*)::int FROM sec", 1),
    ];
    for (k, (sql, _)) in cases.iter().enumerate() {
        s.query(&format!("PREPARE k{k} AS {sql}")).unwrap();
    }
    let round = |s: &mut pg_engine::session::Session, when: &str| {
        for (k, (sql, want)) in cases.iter().enumerate() {
            let (before, after) = if sql.contains("sec") { ("SET ROLE reads", "RESET ROLE") } else { ("", "") };
            for how in [format!("EXECUTE k{k}"), sql.to_string()] {
                s.query(before).unwrap();
                let got = one(s, &how);
                s.query(after).unwrap();
                assert_eq!(got, Some(Value::Int4(*want)), "{how}: {sql} {when}");
            }
            let got = if before.is_empty() { ext(s, "", sql, &[]).unwrap() } else { continue };
            assert_eq!(got, format!("{:?}", Value::Int4(*want)), "{sql} {when}");
        }
    };
    for _ in 0..6 {
        round(&mut s, "at first");
    }
    let other = "DROP TABLE o; CREATE TABLE o (i int); INSERT INTO o VALUES (1), (2), (3)";
    // (Each run while the DDL stands, too: that is where the plans within were made.)
    let all: String = cases.iter().enumerate().filter(|(_, c)| !c.0.contains("chk") && !c.0.contains("::d")).map(|(k, _)| format!("EXECUTE k{k}; ")).collect();
    s.query(&format!("BEGIN; {other}; {all} ROLLBACK")).unwrap();
    round(&mut s, "after ROLLBACK");
    s.query(&format!("BEGIN; SAVEPOINT y; {other}; {all} ROLLBACK TO y; COMMIT")).unwrap();
    round(&mut s, "after ROLLBACK TO");
    s.query(&format!("BEGIN; SAVEPOINT y; {other}; {all} ROLLBACK TO y")).unwrap();
    round(&mut s, "in the transaction");
    s.query("ROLLBACK").unwrap();

    s.query("CREATE SEQUENCE sq; PREPARE sq AS SELECT last_value::int FROM sq WHERE is_called").unwrap();
    for i in 1..=8 {
        s.query("SELECT nextval('sq')").unwrap();
        for how in ["EXECUTE sq", "SELECT last_value::int FROM sq", "SELECT (SELECT last_value::int FROM sq WHERE log_cnt > 0)"] {
            assert_eq!(one(&mut s, how), Some(Value::Int4(i)), "{how}");
        }
        assert_eq!(ext(&mut s, "", "SELECT last_value::int FROM sq", &[]).unwrap(), format!("{:?}", Value::Int4(i)));
    }
}
