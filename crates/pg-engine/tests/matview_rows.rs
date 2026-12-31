//! A materialized view's rows wait for the end of its query in memory up to maintenance_work_mem, and in a file past it
//! (`exec::heldrows`): what the view holds then, and where, is the same.

mod common;

use pg_engine::session::Session;

fn one(s: &mut Session, q: &str) -> String {
    let r = s.query(q).unwrap_or_else(|e| panic!("{q}: {e:?}"));
    r.last().unwrap().rows.iter().map(|r| format!("{r:?}")).collect::<Vec<_>>().join("\n")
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
    let mut said = Vec::new();
    for mem in ["64MB", "1MB"] {
        let dir = tempfile::tempdir().unwrap();
        let store = common::open_store(dir.path());
        let mut s = common::engine_session(store.clone(), "views");
        s.query("CREATE TABLE t (id int, x text, n numeric, d date, a int[])").unwrap();
        s.query("INSERT INTO t SELECT g, repeat('r' || g, 1 + g % 9), CASE WHEN g % 5 = 0 THEN NULL ELSE g / 7.0 END, '2020-01-01'::date + g % 400, ARRAY[g, NULL, g + 1] FROM generate_series(1, 9000) g").unwrap();
        // (A few values go out of line; the query reads the view itself while it is filled again.)
        s.query("CREATE TABLE seen (n bigint); CREATE FUNCTION before() RETURNS bigint LANGUAGE plpgsql VOLATILE AS $$ DECLARE c bigint; BEGIN IF to_regclass('public.mv') IS NULL THEN RETURN 0; END IF; EXECUTE 'SELECT count(*) FROM public.mv' INTO c; INSERT INTO public.seen VALUES (c); RETURN c; END $$").unwrap();
        s.query(&format!("SET maintenance_work_mem = '{mem}'")).unwrap();
        s.query("CREATE MATERIALIZED VIEW mv AS SELECT *, CASE WHEN id % 1000 = 7 THEN (SELECT string_agg(md5(id::text || h), '') FROM generate_series(1, 400) h) END AS big, CASE WHEN id = 8999 THEN before() END AS b FROM t ORDER BY id DESC; CREATE UNIQUE INDEX mv_id ON mv (id)").unwrap();
        let mut now = vec![whole(&mut s)];
        s.query("UPDATE t SET x = x || '!' WHERE id % 3 = 0; DELETE FROM t WHERE id % 11 = 0; REFRESH MATERIALIZED VIEW mv").unwrap();
        now.push(whole(&mut s));
        // Taken back whole, by an error late in its query too.
        s.query("BEGIN; DELETE FROM t WHERE id > 4500; REFRESH MATERIALIZED VIEW mv; ROLLBACK").unwrap();
        now.push(whole(&mut s));
        s.query("INSERT INTO t VALUES (0, 'last', 1, now(), NULL); CREATE FUNCTION bad(int) RETURNS int LANGUAGE sql VOLATILE AS 'SELECT 1 / $1'; CREATE MATERIALIZED VIEW mv2 AS SELECT id, x, 1 AS q FROM t").unwrap();
        let e = s.query("CREATE MATERIALIZED VIEW mv3 AS SELECT x, bad(id) FROM t ORDER BY id DESC").unwrap_err();
        assert_eq!(e.into_data().code, "22012");
        s.query("DELETE FROM t WHERE id = 0; REFRESH MATERIALIZED VIEW CONCURRENTLY mv").unwrap();
        now.push(whole(&mut s));
        now.push([one(&mut s, "SELECT n FROM seen"), String::new(), String::new(), String::new()]);
        said.push(now);
        // What was committed is there after the store is opened again.
        let last = whole(&mut s);
        drop((s, store));
        let mut s = common::engine_session(common::open_store(dir.path()), "views");
        assert_eq!(whole(&mut s)[..2], last[..2], "{mem}: opened again");
    }
    for (i, (fits, spilled)) in said[0].iter().zip(&said[1]).enumerate() {
        assert_eq!(fits, spilled, "step {i}");
    }
    assert!(said[0][4][0].contains("9000"), "the query read the view's old rows: {}", said[0][4][0]);
}
