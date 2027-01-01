//! An ALTER TABLE that rewrites holds its rows while they are few (`workmem::rewrite_memory`) and goes row by row past that (`Ddl::rewrite_streamed`): the
//! table is the same after it, row for row, place for place, and so is what it fails with.

mod common;

use pg_engine::session::Session;

fn one(s: &mut Session, q: &str) -> String {
    match s.query(q) {
        Ok(r) => r.last().map(|r| r.rows.iter().map(|r| format!("{r:?}")).collect::<Vec<_>>().join("\n")).unwrap_or_default(),
        Err(e) => {
            let e = e.into_data();
            format!("{} {} {:?} {:?}", e.code, e.message, e.detail, e.objects)
        }
    }
}

/// What a table is: its rows by place, what each index finds, sizes and statistics.
fn whole(s: &mut Session, t: &str) -> String {
    let mut out = vec![
        one(s, &format!("SELECT count(*), md5(string_agg(ctid::text || x::text, ',' ORDER BY ctid)) FROM {t} x")),
        one(s, &format!("SELECT relpages, reltuples, pg_relation_size(oid) FROM pg_class WHERE relname = '{t}' OR oid IN (SELECT indexrelid FROM pg_index WHERE indrelid = '{t}'::regclass) ORDER BY relname")),
        one(s, &format!("SELECT indexrelid::regclass::text, indisvalid, indisready FROM pg_index WHERE indrelid = '{t}'::regclass ORDER BY 1")),
    ];
    for q in ["id BETWEEN 40 AND 900", "k = 77", "lower(left(x, 3)) = 'r12'", "id > 8990"] {
        out.push(one(s, &format!("SET enable_seqscan = off; SELECT count(*), sum(id::int8), min(ctid::text) FROM {t} WHERE {q}; ")));
        out.push(one(s, &format!("RESET enable_seqscan; SET enable_indexscan = off; SET enable_bitmapscan = off; SELECT count(*), sum(id::int8), min(ctid::text) FROM {t} WHERE {q}")));
        one(s, "RESET enable_indexscan; RESET enable_bitmapscan");
    }
    out.join("\n")
}

const ROWS: i32 = 9000;

fn table(s: &mut Session, t: &str) {
    s.query(&format!("CREATE TABLE {t} (id int PRIMARY KEY, k int, x text, big text, d date, CONSTRAINT pos CHECK (id >= 0))")).unwrap();
    s.query(&format!("INSERT INTO {t} SELECT g, g % 100, repeat('r' || g || ' ', 1 + g % 7), CASE WHEN g % 900 = 5 THEN (SELECT string_agg(md5(g::text || h), '') FROM generate_series(1, 300) h) END, '2020-01-01'::date + g % 300 FROM generate_series(1, {ROWS}) g")).unwrap();
    s.query(&format!("CREATE INDEX {t}_k ON {t} (k, id DESC); CREATE INDEX {t}_x ON {t} (lower(left(x, 3))); CREATE INDEX {t}_p ON {t} (d) WHERE k < 10; DELETE FROM {t} WHERE id % 13 = 0; UPDATE {t} SET x = x || '!' WHERE id % 17 = 0; ANALYZE {t}")).unwrap();
}

/// Each ALTER with what it leaves or fails with, and the table taken back after it in a savepoint.
fn history(mem: &str) -> Vec<(String, String)> {
    let dir = tempfile::tempdir().unwrap();
    let store = common::open_store(dir.path());
    let mut s = common::engine_session(store.clone(), "rewrites");
    s.query("SET maintenance_work_mem = '1MB'; CREATE SEQUENCE sq; CREATE TABLE ref (id int PRIMARY KEY); INSERT INTO ref SELECT generate_series(0, 99)").unwrap();
    s.query("CREATE FUNCTION fails_at(int, int) RETURNS int LANGUAGE plpgsql AS $$ BEGIN IF $1 = $2 THEN RAISE EXCEPTION 'at %', $1; END IF; RETURN $1; END $$").unwrap();
    s.query("CREATE FUNCTION key_of(int) RETURNS int IMMUTABLE LANGUAGE plpgsql AS $$ BEGIN IF $1 > 100000 THEN RAISE EXCEPTION 'no key of %', $1; END IF; RETURN $1 % 50; END $$").unwrap();
    // (It reads the table being rewritten.)
    s.query("CREATE FUNCTION sees(text, int) RETURNS text LANGUAGE plpgsql AS $$ DECLARE r text; BEGIN IF $2 % 40 <> 0 THEN RETURN $2; END IF; EXECUTE format('SELECT id || x FROM %I WHERE id = $1', $1) INTO r USING $2 + 1; IF $2 % 2000 = 0 THEN EXECUTE format('SELECT $1 || count(*) || '' '' || sum(k) FROM %I', $1) INTO r USING r; END IF; RETURN r; END $$").unwrap();
    s.query("CREATE FUNCTION puts(text, int) RETURNS text LANGUAGE plpgsql AS $$ DECLARE r text; BEGIN IF $2 % 1000 = 0 THEN EXECUTE format('INSERT INTO %I (id, k) VALUES ($1, 5)', $1) USING 20000 + $2; EXECUTE format('UPDATE %I SET k = 7 WHERE id = $1 + 3', $1) USING $2; EXECUTE format('SELECT count(*)::text FROM %I', $1) INTO r; END IF; RETURN r; END $$").unwrap();
    let mut said = Vec::new();
    for (i, alter) in [
        "ALTER COLUMN k TYPE bigint",
        "ALTER COLUMN id TYPE bigint, ALTER COLUMN x TYPE varchar(200)",
        "ADD COLUMN r bigint DEFAULT nextval('sq')",
        "ADD COLUMN r bigint DEFAULT nextval('sq') NOT NULL, ADD COLUMN g int GENERATED ALWAYS AS (id * 2) STORED, DROP COLUMN d",
        "ALTER COLUMN k TYPE text USING 'k' || k, ADD CONSTRAINT longer CHECK (length(x) > 0)",
        "ALTER COLUMN big TYPE bytea USING convert_to(big, 'UTF8')",
        "ADD COLUMN u int DEFAULT nextval('sq') UNIQUE",
        "ADD COLUMN w text DEFAULT repeat('w' || nextval('sq'), 150)",
        "ALTER COLUMN k TYPE smallint, ADD FOREIGN KEY (k) REFERENCES ref (id)",
        "SET UNLOGGED, ALTER COLUMN k TYPE bigint",
        // Failing: in a row's expression, in an index's, for a duplicate, for a NULL, in a CHECK.
        "ALTER COLUMN k TYPE bigint USING fails_at(id, 8707)",
        "ALTER COLUMN id TYPE int USING CASE WHEN id = 8800 THEN 100001 ELSE id END",
        "ALTER COLUMN id TYPE bigint USING id / 2",
        "ADD COLUMN n int DEFAULT nullif(nextval('sq'), 5000) NOT NULL",
        "ALTER COLUMN k TYPE bigint USING k - 1, ADD CONSTRAINT more CHECK (k >= 0)",
        "ALTER COLUMN big TYPE varchar USING sees('t15', id)",
        "ADD COLUMN w text DEFAULT sees('t16', nextval('sq')::int) || repeat('w', 900)",
        "ALTER COLUMN big TYPE varchar USING sees('t17', fails_at(id, 8707))",
        // What it writes there goes with the old rows.
        "ALTER COLUMN big TYPE varchar USING puts('t18', id)",
    ].into_iter().enumerate() {
        let t = format!("t{i}");
        table(&mut s, &t);
        if i == 11 {
            s.query(&format!("CREATE INDEX {t}_f ON {t} (key_of(id))")).unwrap();
        }
        s.query("SELECT setval('sq', 1, false)").unwrap();
        // First undone, then for good.
        s.query(&format!("BEGIN; SAVEPOINT a; UPDATE {t} SET k = k WHERE id < 50")).unwrap();
        let undone = one(&mut s, &format!("ALTER TABLE {t} {alter}"));
        s.query("ROLLBACK TO a; SELECT setval('sq', 1, false)").unwrap();
        said.push((format!("{alter}: undone"), whole(&mut s, &t) + &undone));
        s.query("ROLLBACK; SELECT setval('sq', 1, false)").unwrap();
        let r = one(&mut s, &format!("ALTER TABLE {t} {alter}"));
        said.push((alter.to_string(), whole(&mut s, &t) + &r));
        if alter.contains("sees") {
            said.push((format!("{alter}: seen"), one(&mut s, &format!("SELECT * FROM (SELECT left(to_jsonb({t})->>'w', 40) w, left(big, 40) b FROM {t}) q WHERE w LIKE '%8308%' OR b LIKE '%8308%' ORDER BY 1, 2"))));
        }
        // It goes on as a table.
        said.push((format!("{alter}: used after"), one(&mut s, &format!("UPDATE {t} SET x = 'r12 again' WHERE id = 12; DELETE FROM {t} WHERE id = 14; SELECT ctid, id, x FROM {t} WHERE id IN (12, 14, 16)"))));
    }
    // (In a store opened again.)
    let last: Vec<String> = (0..10).map(|i| whole(&mut s, &format!("t{i}"))).collect();
    drop((s, store));
    let mut s = common::engine_session(common::open_store(dir.path()), "rewrites");
    for (i, was) in last.iter().enumerate().filter(|(i, _)| *i != 9) {
        let lines = |x: &str| x.lines().next().unwrap().to_string();
        assert_eq!(lines(&whole(&mut s, &format!("t{i}"))), lines(was), "{mem}: t{i} opened again");
    }
    said
}

#[test]
fn a_rewrite_leaves_the_same_whether_its_rows_fit_into_memory() {
    use pg_engine::exec::{dml::{REWRITES_STREAMED, REWRITES_SWITCHED}, sizing::with_max_versions, workmem::with_rewrite_memory};
    use std::sync::atomic::Ordering::Relaxed;
    // (The heaps modelled, which gives the rows an order of their own after the UPDATE, and too big for it. All rows held; next to none;
    // the old ones and some of the new ones, which go on row by row.)
    let run = |most, mem| std::thread::scope(|s| s.spawn(move || with_max_versions(most, || with_rewrite_memory(mem, || history(&format!("{mem}, {most}"))))).join().unwrap());
    for most in [0, 2000] {
        let before = REWRITES_STREAMED.load(Relaxed);
        let fits = run(most, 1 << 30);
        assert_eq!(REWRITES_STREAMED.load(Relaxed), before, "rows that fit were streamed");
        for (mem, switched) in [(1 << 20, false), (5 << 20, true)] {
            let (before, turned) = (REWRITES_STREAMED.load(Relaxed), REWRITES_SWITCHED.load(Relaxed));
            let streamed = run(most, mem);
            let (n, turned) = (REWRITES_STREAMED.load(Relaxed) - before, REWRITES_SWITCHED.load(Relaxed) - turned);
            assert!(if switched { turned >= 4 } else { n >= 28 && turned == 0 }, "{mem}: {n} streamed, {turned} of them after they had begun");
            // (What fails for an index or a CHECK, with all rows made: the held way has the heap laid out again then, without its dead rows.
            // The other one has its layout back, as if nothing had been.)
            let late = |alter: &str| most == 0 && (alter.contains("100001") || alter.contains("more CHECK"));
            let rows = |said: &str| said.split(',').next().map(String::from);
            let same = |a: &(String, String), b: &(String, String)| a == b || late(&a.0) && (a.0.ends_with("used after") || rows(&a.1) == rows(&b.1));
            let wrong: Vec<String> = fits.iter().zip(&streamed).filter(|(a, b)| !same(a, b)).map(|(a, b)| format!("== {}\n-- held\n{}\n-- streamed\n{}", a.0, a.1, b.1)).collect();
            assert!(wrong.is_empty(), "{mem}, {most}: {} of {} differ\n{}", wrong.len(), fits.len(), wrong.join("\n"));
        }
        // (ROWS less every thirteenth.)
        let (_, seen) = fits.iter().find(|(a, _)| a.starts_with("ADD COLUMN w text DEFAULT sees") && a.ends_with("seen")).expect("what was seen");
        assert!(seen.contains("6001r6001") && seen.contains("8308 411186"), "{seen}");
        let failed = |w: &str| fits.iter().any(|(_, said)| said.contains(w));
        for w in ["at 8707", "no key of 100001", "23505", "23502", "23514"] {
            assert!(failed(w), "nothing failed with {w}");
        }
    }
}
