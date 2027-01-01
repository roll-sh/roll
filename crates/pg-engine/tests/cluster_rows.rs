//! CLUSTER holds its rows while they are few (`workmem::rewrite_memory`) and sorts them in runs past that (`exec::bytesort`): the table is the same after it,
//! row for row, place for place.

mod common;

use pg_engine::session::Session;

fn one(s: &mut Session, q: &str) -> String {
    match s.query(q) {
        Ok(r) => r.last().map(|r| r.rows.iter().map(|r| format!("{r:?}")).collect::<Vec<_>>().join("\n")).unwrap_or_default(),
        Err(e) => {
            let e = e.into_data();
            format!("{} {} {:?}", e.code, e.message, e.detail)
        }
    }
}

fn whole(s: &mut Session, t: &str) -> String {
    let mut out = vec![
        one(s, &format!("SELECT count(*), md5(string_agg(ctid::text || x::text, ',' ORDER BY ctid)) FROM {t} x")),
        one(s, &format!("SELECT count(DISTINCT xmin) FROM {t}")),
        one(s, &format!("SELECT relpages, reltuples, pg_relation_size(oid) FROM pg_class WHERE relname = '{t}' OR oid IN (SELECT indexrelid FROM pg_index WHERE indrelid = '{t}'::regclass) ORDER BY relname")),
        one(s, &format!("SELECT indexrelid::regclass::text, indisclustered, indisvalid FROM pg_index WHERE indrelid = '{t}'::regclass ORDER BY 1")),
    ];
    for q in ["id BETWEEN 40 AND 900", "k = 77", "k IS NULL", "x = 'same'"] {
        out.push(one(s, &format!("SET enable_seqscan = off; SELECT count(*), sum(id::int8), min(ctid::text) FROM {t} WHERE {q}")));
        out.push(one(s, &format!("RESET enable_seqscan; SELECT count(*), sum(id::int8) FROM {t} WHERE {q}")));
    }
    out.join("\n")
}

fn history(mem: &str) -> Vec<(String, String)> {
    let dir = tempfile::tempdir().unwrap();
    let store = common::open_store(dir.path());
    let mut s = common::engine_session(store.clone(), "clusters");
    s.query("SET maintenance_work_mem = '1MB'").unwrap();
    let mut said = Vec::new();
    // Rows that are copied as they are stored; rows of other types; some out of line; a fillfactor; many equal keys.
    let tables = [
        ("a", "id int, k int, x text", "g, nullif((g * 7919) % 9001, 5), CASE WHEN g % 3 = 0 THEN 'same' ELSE 'row ' || g || repeat('y', g % 50) END", ""),
        ("b", "id int, k numeric, x text, a int[]", "g, nullif((g * 7919) % 9001, 5) / 3.0, 'row ' || g, ARRAY[g, NULL]", ""),
        ("c", "id int, k int, x text, big text", "g, (g * 7919) % 9001, 'row ' || g, CASE WHEN g % 700 = 3 THEN (SELECT string_agg(md5(g::text || h), '') FROM generate_series(1, 300) h) END", ""),
        ("d", "id int, k int, x text", "g, g % 7, 'row ' || g", "WITH (fillfactor = 60)"),
        ("e", "id int, k int, x text, z int, v int GENERATED ALWAYS AS (id * 2) VIRTUAL", "g, (g * 31) % 500, 'row ' || g, g", ""),
    ];
    for (t, cols, vals, with) in tables {
        s.query(&format!("CREATE TABLE {t} ({cols}) {with}; INSERT INTO {t} SELECT {vals} FROM generate_series(1, 12000) g")).unwrap();
        s.query(&format!("CREATE UNIQUE INDEX {t}_id ON {t} (id); CREATE INDEX {t}_k ON {t} (k); CREATE INDEX {t}_d ON {t} (k DESC NULLS LAST, x); CREATE INDEX {t}_x ON {t} (x)")).unwrap();
        s.query(&format!("DELETE FROM {t} WHERE id % 10 = 0; UPDATE {t} SET x = x || '!' WHERE id % 19 = 0; ANALYZE {t}")).unwrap();
        s.query(&format!("BEGIN; UPDATE {t} SET x = 'own' WHERE id < 30; CLUSTER {t} USING {t}_d")).unwrap();
        said.push((format!("{t}: within a transaction"), whole(&mut s, t)));
        s.query("ROLLBACK").unwrap();
        said.push((format!("{t}: taken back"), whole(&mut s, t)));
        if t == "e" {
            s.query("ALTER TABLE e DROP COLUMN z").unwrap();
        }
        for ix in ["k", "d", "id"] {
            s.query(&format!("CLUSTER {t} USING {t}_{ix}")).unwrap();
            said.push((format!("{t} by {ix}"), whole(&mut s, t)));
        }
        said.push((format!("{t}: used after"), one(&mut s, &format!("INSERT INTO {t} (id, k, x) VALUES (20001, 1, 'new'); UPDATE {t} SET k = 2 WHERE id = 11; SELECT ctid, id, k, x FROM {t} WHERE id IN (11, 12, 20001) ORDER BY id"))));
    }
    let last: Vec<String> = tables.iter().map(|t| whole(&mut s, t.0)).collect();
    drop((s, store));
    let mut s = common::engine_session(common::open_store(dir.path()), "clusters");
    for (t, was) in tables.iter().zip(&last) {
        assert_eq!(whole(&mut s, t.0).lines().next(), was.lines().next(), "{mem}: {} opened again", t.0);
    }
    said
}

#[test]
fn a_table_is_clustered_the_same_whether_its_rows_fit_into_memory() {
    use pg_engine::exec::{dml::CLUSTERS_SORTED, sizing::with_max_versions, workmem::with_rewrite_memory};
    let sorted = || CLUSTERS_SORTED.load(std::sync::atomic::Ordering::Relaxed);
    // (The heaps modelled and too big for it.)
    for most in [0, 2000] {
        let before = sorted();
        let fits = with_max_versions(most, || with_rewrite_memory(1 << 30, || history("held")));
        assert_eq!(sorted(), before, "rows that fit were sorted in runs");
        let runs = with_max_versions(most, || with_rewrite_memory(1 << 20, || history("in runs")));
        assert_eq!(sorted(), before + 20, "CLUSTERs sorted in runs");
        let wrong: Vec<String> = fits.iter().zip(&runs).filter(|(a, b)| a != b).map(|(a, b)| format!("== {}\n-- held\n{}\n-- in runs\n{}", a.0, a.1, b.1)).collect();
        assert!(wrong.is_empty(), "{most}: {} of {} differ\n{}", wrong.len(), fits.len(), wrong.join("\n"));
    }
    // (Here, for the count above is the process's.)
    rows_come_out_of_the_runs_in_order();
}

/// More rows than one run holds, some longer than a block of its file.
fn rows_come_out_of_the_runs_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = common::engine_session(common::open_store(dir.path()), "runs");
    s.query("SET maintenance_work_mem = '1MB'; CREATE TABLE t (id int, x text); INSERT INTO t SELECT (g * 7919) % 60013, repeat(md5(g::text), CASE WHEN g % 5000 = 0 THEN 9000 ELSE 5 END) FROM generate_series(1, 60000) g; CREATE UNIQUE INDEX i ON t (id)").unwrap();
    let was = one(&mut s, "SELECT count(*), sum(hashtext(x)::int8), sum(length(x)) FROM t");
    pg_engine::exec::workmem::with_rewrite_memory(1 << 20, || s.query("CLUSTER t USING i").map(|_| ())).unwrap();
    assert_eq!(one(&mut s, "SELECT count(*), sum(hashtext(x)::int8), sum(length(x)) FROM t"), was);
    assert_eq!(one(&mut s, "SELECT count(*) FROM (SELECT id < lag(id) OVER (ORDER BY ctid) AS b FROM t) q WHERE b"), "[Int8(0)]");
}
