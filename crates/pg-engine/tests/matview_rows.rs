//! A materialized view's rows wait for the end of its query in memory while they are few, and in a file past that (`exec::heldrows`,
//! `workmem::rewrite_memory`); so do the first rows of a load. What the view holds then, and where, is the same.

mod common;

use pg_engine::session::Session;

fn one(s: &mut Session, q: &str) -> String {
    let r = s.query(q).unwrap_or_else(|e| panic!("{q}: {e:?}"));
    r.last().unwrap().rows.iter().map(|r| format!("{r:?}")).collect::<Vec<_>>().join("\n")
}

/// The view's rows, each with its place.
fn places(s: &mut Session) -> Vec<String> {
    one(s, "SELECT ctid::text || md5(v::text) || ' ' || id FROM mv v ORDER BY ctid").lines().map(String::from).collect()
}

/// Everything of a view: its rows by place, what its indexes find, its size.
fn whole(s: &mut Session) -> [String; 4] {
    [
        one(s, "SELECT count(*), md5(string_agg(ctid::text || v::text, ',' ORDER BY ctid)) FROM mv v"),
        one(s, "SET enable_seqscan = off; SELECT count(*), sum(id) FROM mv WHERE id BETWEEN 100 AND 4000; SELECT id, length(big), n FROM mv WHERE id IN (7, 5000, 8999) ORDER BY id"),
        one(s, "RESET enable_seqscan; SELECT relpages, reltuples, relallvisible FROM pg_class WHERE relname = 'mv'"),
        one(s, "SELECT pg_relation_size('mv'), pg_relation_size('mv_id')"),
    ]
}

#[test]
fn a_view_is_the_same_whether_its_rows_fit_into_memory() {
    use pg_engine::exec::{sizing::with_max_versions, workmem::with_rewrite_memory};
    let mut said = Vec::new();
    // (The view's heap modelled (0: as always) and too big for it; all of its rows held, and next to none.)
    for (most, mem) in [(0, 1 << 30), (0, 1 << 20), (2000, 1 << 30), (2000, 1 << 20)] {
        said.push(with_max_versions(most, || with_rewrite_memory(mem, || history(mem, most))));
    }
    for (i, (fits, spilled)) in said[0].iter().zip(&said[1]).chain(said[2].iter().zip(&said[3])).enumerate() {
        assert_eq!(fits, spilled, "step {i}");
    }
    assert!(said[0][4][0].contains("9000"), "the query read the view's old rows: {}", said[0][4][0]);
}

fn history(mem: usize, most: usize) -> Vec<[String; 4]> {
    let dir = tempfile::tempdir().unwrap();
    let store = common::open_store(dir.path());
    let mut s = common::engine_session(store.clone(), "views");
    s.query("CREATE TABLE t (id int, x text, n numeric, d date, a int[])").unwrap();
    s.query("INSERT INTO t SELECT g, repeat('r' || g, 1 + g % 9), CASE WHEN g % 5 = 0 THEN NULL ELSE g / 7.0 END, '2020-01-01'::date + g % 400, ARRAY[g, NULL, g + 1] FROM generate_series(1, 9000) g").unwrap();
    // (A few values go out of line; the query reads the view itself while it is filled again.)
    s.query("CREATE TABLE seen (n bigint); CREATE FUNCTION before() RETURNS bigint LANGUAGE plpgsql VOLATILE AS $$ DECLARE c bigint; BEGIN IF to_regclass('public.mv') IS NULL THEN RETURN 0; END IF; EXECUTE 'SELECT count(*) FROM public.mv' INTO c; INSERT INTO public.seen VALUES (c); RETURN c; END $$").unwrap();
    s.query("CREATE MATERIALIZED VIEW mv AS SELECT *, CASE WHEN id % 1000 = 7 THEN (SELECT string_agg(md5(id::text || h), '') FROM generate_series(1, 400) h) END AS big, CASE WHEN id = 8999 THEN before() END AS b FROM t ORDER BY id DESC; CREATE UNIQUE INDEX mv_id ON mv (id)").unwrap();
    let mut now = vec![whole(&mut s)];
    s.query("UPDATE t SET x = x || '!' WHERE id % 3 = 0; DELETE FROM t WHERE id % 11 = 0; REFRESH MATERIALIZED VIEW mv").unwrap();
    now.push(whole(&mut s));
    // Taken back whole, by an error late in its query too. (A heap too big to model gives the next new row a place of its own after that,
    // not one of the heap's, until the database is opened again.)
    if most == 0 {
        s.query("BEGIN; DELETE FROM t WHERE id > 4500; REFRESH MATERIALIZED VIEW mv; ROLLBACK").unwrap();
    }
    now.push(whole(&mut s));
    s.query("INSERT INTO t VALUES (0, 'last', 1, now(), NULL); CREATE FUNCTION bad(int) RETURNS int LANGUAGE sql VOLATILE AS 'SELECT 1 / $1'; CREATE MATERIALIZED VIEW mv2 AS SELECT id, x, 1 AS q FROM t").unwrap();
    let e = s.query("CREATE MATERIALIZED VIEW mv3 AS SELECT x, bad(id) FROM t ORDER BY id DESC").unwrap_err();
    assert_eq!(e.into_data().code, "22012");
    s.query("DELETE FROM t WHERE id = 0; REFRESH MATERIALIZED VIEW CONCURRENTLY mv").unwrap();
    now.push(whole(&mut s));
    now.push([one(&mut s, "SELECT n FROM seen"), String::new(), String::new(), String::new()]);
    // What was committed is there after the store is opened again.
    let last = (places(&mut s), whole(&mut s));
    drop((s, store));
    let mut s = common::engine_session(common::open_store(dir.path()), "views");
    // (Of a heap too big to model the rows alone: those of the last REFRESH have no place stored with them.)
    let rows = |l: Vec<String>| match most {
        0 => l,
        _ => {
            let mut l: Vec<String> = l.iter().map(|r| r.split_once(')').map_or("", |r| r.1).to_string()).collect();
            l.sort();
            l
        }
    };
    let (now_there, there) = (rows(places(&mut s)), rows(last.0));
    let unlike = now_there.iter().zip(&there).find(|(a, b)| a != b);
    assert!(now_there.len() == there.len() && unlike.is_none(), "{mem}, {most}: opened again, {} and {} rows, {unlike:?}", now_there.len(), there.len());
    let again = whole(&mut s);
    assert_eq!(again[usize::from(most > 0)..2], last.1[usize::from(most > 0)..2], "{mem}, {most}: opened again");
    now
}
